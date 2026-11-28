// SQLite 访问层：连接池、时间戳兼容（Prisma 5.x 存毫秒整数）、建表与种子。
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::Connection;

pub type Pool = r2d2::Pool<SqliteConnectionManager>;

const SCHEMA_SQL: &str = include_str!("../migration/schema.sql");

pub fn init_pool(path: &str) -> Pool {
    if let Some(parent) = std::path::Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let manager = SqliteConnectionManager::file(path).with_init(|c: &mut Connection| {
        c.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=OFF; PRAGMA synchronous=NORMAL;",
        )
    });
    let pool = r2d2::Pool::builder()
        .max_size(8)
        .build(manager)
        .expect("failed to create sqlite pool");
    {
        let conn = pool.get().expect("failed to open database");
        // 幂等建表：已有生产库无操作，新库建出与 Prisma db push 相同结构
        conn.execute_batch(SCHEMA_SQL).expect("schema init failed");
    }
    pool
}

/// 读取 createdAt：兼容毫秒整数（Prisma 5.x）与字符串日期（旧数据 / CURRENT_TIMESTAMP 文本）。
/// 返回 Unix 毫秒。
pub fn read_ms(v: rusqlite::types::Value) -> i64 {
    use rusqlite::types::Value as V;
    match v {
        V::Integer(i) => i,
        V::Text(s) => parse_ts_text(&s).unwrap_or(0),
        V::Real(f) => f as i64,
        _ => 0,
    }
}

/// 解析 "YYYY-MM-DD HH:MM:SS(.sss)"（UTC，Prisma CURRENT_TIMESTAMP 语义）
pub fn parse_ts_text(s: &str) -> Option<i64> {
    let s = s.trim();
    // try formats: 2026-11-28 09:16:27.538 / 2026-11-28 09:16:27 / ISO T
    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, fmt) {
            return Some(dt.and_utc().timestamp_millis());
        }
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
    }
    s.parse::<i64>().ok()
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Unix 毫秒 → 原版 API 的 ISO 字符串（UTC，Z 后缀，毫秒零填充）。
pub fn iso(ms: i64) -> String {
    let dt = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
    format!("{}.{:03}Z", dt.format("%Y-%m-%dT%H:%M:%S"), dt.timestamp_subsec_millis())
}

pub fn ms_to_json(ms: i64) -> serde_json::Value {
    serde_json::Value::String(iso(ms))
}

#[cfg(test)]
mod like_debug_tests {
    use super::*;

    #[test]
    fn like_real_chain_boxed_minimal() {
        // 最小复现：Box<String> 参数 LIKE 是否失效
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, content TEXT)").unwrap();
        conn.execute("INSERT INTO t (content) VALUES ('今天天气不错呀')", []).unwrap();
        let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        let like = format!("%{}%", "今天");
        params.push(Box::new(like.clone()));
        params.push(Box::new(like.clone()));
        params.push(Box::new(like.clone()));
        let rows_boxed: Vec<i64> = conn
            .prepare("SELECT id FROM t WHERE content LIKE ?1 OR content LIKE ?2 OR content LIKE ?3")
            .unwrap()
            .query_map(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())), |r| r.get(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        eprintln!("minimal like value: {:?}", like);
        eprintln!("minimal boxed rows: {:?}", rows_boxed);
        let rows_macro: Vec<i64> = conn
            .prepare("SELECT id FROM t WHERE content LIKE ?1 OR content LIKE ?2 OR content LIKE ?3")
            .unwrap()
            .query_map(rusqlite::params![like.clone(), like.clone(), like], |r| r.get(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        eprintln!("minimal macro rows: {:?}", rows_macro);
        assert_eq!(rows_boxed, vec![1]);
    }

    #[test]
    fn like_real_chain_boxed() {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/verify.db");
        if !std::path::Path::new(p).exists() { return; }
        let conn = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut sql = String::from("SELECT id FROM Post WHERE status='approved' AND pinned=0");
        let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        sql.push_str(" AND (content LIKE ?1 OR target LIKE ?2 OR author LIKE ?3)");
        let like = format!("%{}%", "今天");
        params.push(Box::new(like.clone()));
        params.push(Box::new(like.clone()));
        params.push(Box::new(like.clone()));
        sql.push_str(" ORDER BY createdAt DESC, id DESC LIMIT 21");
        let mut stmt = conn.prepare(&sql).unwrap();
        let rows: Vec<i64> = stmt.query_map(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())), |r| r.get(0)).unwrap().filter_map(|r| r.ok()).collect();
        eprintln!("boxed chain rows: {:?}", rows);
        assert!(rows.contains(&19), "boxed 链路应命中 id=19，实际 {:?}", rows);
    }

    #[test]
    fn like_on_real_verify_db() {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/verify.db");
        if !std::path::Path::new(p).exists() {
            eprintln!("verify.db missing, skip");
            return;
        }
        let conn = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let sql = "SELECT id FROM Post WHERE status='approved' AND pinned=0 AND (content LIKE ?1 OR target LIKE ?2 OR author LIKE ?3) ORDER BY createdAt DESC, id DESC LIMIT 21";
        let mut stmt = conn.prepare(sql).unwrap();
        let rows: Vec<i64> = stmt
            .query_map(rusqlite::params!["%今天%", "%今天%", "%今天%"], |r| r.get(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        eprintln!("like_on_real rows: {:?}", rows);
        assert!(rows.contains(&19), "应命中 id=19，实际 {:?}", rows);
    }

    #[test]
    fn like_with_boxed_params() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE Post (id INTEGER PRIMARY KEY, content TEXT, author TEXT, target TEXT, tag TEXT, images TEXT DEFAULT '[]', status TEXT, pinned BOOLEAN, likeCount INTEGER DEFAULT 0, createdAt DATETIME)").unwrap();
        conn.execute("INSERT INTO Post (content, status, pinned, createdAt) VALUES ('今天天气不错呀','approved',0,123)", []).unwrap();
        let mut sql = String::from("SELECT id, content, author, target, tag, images, likeCount, pinned, createdAt FROM Post WHERE status='approved' AND pinned=0");
        let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        sql.push_str(" AND (content LIKE ?1 OR target LIKE ?2 OR author LIKE ?3)");
        let like = "%今天%";
        params.push(Box::new(like.to_string()));
        params.push(Box::new(like.to_string()));
        params.push(Box::new(like.to_string()));
        sql.push_str(" ORDER BY createdAt DESC, id DESC LIMIT 21");
        let mut stmt = conn.prepare(&sql).unwrap();
        let rows: Vec<i64> = stmt.query_map(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())), |r| r.get(0)).unwrap().filter_map(|r| r.ok()).collect();
        assert_eq!(rows, vec![1], "LIKE 参数化查询应命中");
    }
}

#[cfg(test)]
mod compat_tests {
    use super::*;

    /// 数据库兼容：用原版 Prisma 5.22 创建的真实 dev.db（副本），
    /// Rust 版必须能直接打开并读出数据（毫秒时间戳语义）。
    #[test]
    fn prisma_db_readable() {
        let src = concat!(env!("CARGO_MANIFEST_DIR"), "/migration/dev.db");
        if !std::path::Path::new(src).exists() {
            return; // 参考库缺失时跳过
        }
        let dir = std::env::temp_dir().join(format!("bbq-compat-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dst = dir.join("copy.db");
        std::fs::copy(src, &dst).unwrap();
        let pool = init_pool(dst.to_str().unwrap());
        let conn = pool.get().unwrap();
        let (cnt, first, created): (i64, String, i64) = conn
            .query_row(
                "SELECT COUNT(*), content, createdAt FROM Post LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, read_ms(r.get(2)?))),
            )
            .unwrap();
        assert!(cnt >= 1, "Post 表应有种子数据");
        assert!(!first.is_empty());
        // Prisma 5.x 写入的是毫秒时间戳，应在合理范围（>2020-01-01）
        assert!(created > 1_577_836_800_000, "createdAt 应为毫秒时间戳: {created}");
        // 词库也在
        let words: i64 = conn
            .query_row("SELECT COUNT(*) FROM SensitiveWord", [], |r| r.get(0))
            .unwrap();
        assert!(words >= 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 点赞去重：同 visitor 重复点赞 → 唯一约束拦截（like_deduped）。
    #[test]
    fn like_deduped() {
        let dir = std::env::temp_dir().join(format!("bbq-like-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db = dir.join("t.db");
        let _ = std::fs::remove_file(&db);
        let pool = init_pool(db.to_str().unwrap());
        let conn = pool.get().unwrap();
        conn.execute(
            "INSERT INTO Post (content, images, status, source, likeCount, pinned, createdAt) VALUES ('t','[]','approved','web',0,0,?)",
            [now_ms()],
        )
        .unwrap();
        let pid = conn.last_insert_rowid();
        conn.execute("INSERT INTO Like (postId, visitorId, createdAt) VALUES (?1,'v-visitor-ok',?2)", rusqlite::params![pid, now_ms()]).unwrap();
        conn.execute("UPDATE Post SET likeCount = likeCount + 1 WHERE id = ?1", [pid]).unwrap();
        // 第二次点赞：唯一约束冲突
        let second = conn.execute("INSERT INTO Like (postId, visitorId, createdAt) VALUES (?1,'v-visitor-ok',?2)", rusqlite::params![pid, now_ms()]);
        assert!(second.is_err(), "重复点赞应被 UNIQUE(postId,visitorId) 拦截");
        let lc: i64 = conn.query_row("SELECT likeCount FROM Post WHERE id=?1", [pid], |r| r.get(0)).unwrap();
        assert_eq!(lc, 1, "计数只加一次");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
