// 全部 HTTP 路由：公开 API + 管理 API + 页面静态托管。
use crate::ai::{self, Verdict};

use crate::auth::{self, COOKIE_NAME};
use crate::db;
use crate::notifications::{self, NewNotification};
use crate::post_dto::{self, PostRow};
use crate::ratelimit::get_client_ip;
use crate::wechat;
use axum::extract::{multipart::Multipart, ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use std::net::SocketAddr;
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{delete, get, post};
use axum::Router;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;

pub const TAGS: [&str; 5] = ["表白", "寻物", "吐槽", "交友", "其他"];
const MAX_IMAGES: usize = 9;
const MAX_SIZE: usize = 5 * 1024 * 1024;

fn json_response(status: StatusCode, v: Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        v.to_string(),
    )
        .into_response()
}

fn ok_json(v: Value) -> Response {
    json_response(StatusCode::OK, v)
}

fn err_json(status: StatusCode, msg: &str) -> Response {
    json_response(status, json!({ "error": msg }))
}

fn err_json_reason(status: StatusCode, msg: &str, reason: &str) -> Response {
    json_response(status, json!({ "error": msg, "reason": reason }))
}

fn unauthorized() -> Response {
    err_json(StatusCode::UNAUTHORIZED, "未登录")
}

fn get_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let v = headers.get(header::COOKIE)?.to_str().ok()?;
    auth::extract_cookie(v, name)
}

fn is_admin(state: &crate::AppState, headers: &HeaderMap) -> bool {
    get_cookie(headers, COOKIE_NAME)
        .map(|t| state.auth.verify_token(t))
        .unwrap_or(false)
}

fn visitor_from_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-visitor-id")
        .and_then(|v| v.to_str().ok())
        .filter(|v| auth::visitor_valid(v))
        .map(|v| v.to_string())
}

// ============ GET /api/posts ============
#[derive(serde::Deserialize)]
pub struct PostsQuery {
    cursor: Option<String>,
    take: Option<String>,
    q: Option<String>,
    tag: Option<String>,
}

pub async fn posts_list(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Query(q): Query<PostsQuery>,
) -> Response {
    let take = match &q.take {
        None => 20i64,
        Some(raw) => match raw.parse::<i64>() {
            Ok(n) if n >= 1 => n.min(50),
            _ => return err_json(StatusCode::BAD_REQUEST, "无效 take 参数"),
        },
    };
    let cursor = match &q.cursor {
        None => None,
        Some(raw) => {
            if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) || !raw.parse::<i64>().is_ok() {
                return err_json(StatusCode::BAD_REQUEST, "无效 cursor 参数");
            }
            raw.parse::<i64>().ok()
        }
    };
    let query = q.q.as_deref().unwrap_or_default().trim().to_string();
    let tag = q.tag.as_deref().unwrap_or_default().trim().to_string();
    let searching = !query.is_empty() || !tag.is_empty();

    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };

    let row_to_post = |r: &rusqlite::Row| -> rusqlite::Result<PostRow> {
        Ok(PostRow {
            id: r.get(0)?,
            content: r.get(1)?,
            author: r.get(2)?,
            target: r.get(3)?,
            tag: r.get(4)?,
            images: r.get(5)?,
            like_count: r.get(6)?,
            pinned: r.get::<_, i64>(7)? != 0,
            created_ms: db::read_ms(r.get(8)?),
        })
    };
    const COLS: &str = "id, content, author, target, tag, images, likeCount, pinned, createdAt";

    // 置顶（搜索时为空）
    let mut pinned: Vec<PostRow> = Vec::new();
    if !searching {
        let sql = format!(
            "SELECT {COLS} FROM Post WHERE status='approved' AND pinned=1 ORDER BY createdAt DESC, id DESC"
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(rows) = stmt.query_map([], row_to_post) {
                pinned = rows.filter_map(|r| r.ok()).collect();
            }
        }
    }

    // 普通分页列表（cursor 按 id > cursor 语义，等价 Prisma cursor skip 1 + createdAt desc id 兜底）
    let mut sql = format!(
        "SELECT {COLS} FROM Post WHERE status='approved' AND pinned=0"
    );
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if !tag.is_empty() && TAGS.contains(&tag.as_str()) {
        sql.push_str(&format!(" AND tag = ?{}", params.len() + 1));
        params.push(Box::new(tag.clone()));
    }
    if !query.is_empty() {
        sql.push_str(&format!(
            " AND (content LIKE ?{} OR target LIKE ?{} OR author LIKE ?{})",
            params.len() + 1,
            params.len() + 2,
            params.len() + 3
        ));
        let like = format!("%{}%", like_escape(&query));
        params.push(Box::new(like.clone()));
        params.push(Box::new(like.clone()));
        params.push(Box::new(like));
    }
    if let Some(c) = cursor {
        sql.push_str(&format!(" AND id < ?{}", params.len() + 1));
        params.push(Box::new(c));
    }
    sql.push_str(&format!(" ORDER BY createdAt DESC, id DESC LIMIT {}", take + 1));
    let items: Vec<PostRow> = {
        let mut stmt = match conn.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        let collected: Vec<PostRow> = match stmt.query_map(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())), row_to_post) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(e) => {
                eprintln!("[posts_list] query error: {}", e);
                return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误");
            }
        };
        collected
    };

    let has_more = items.len() as i64 > take;
    let items: Vec<PostRow> = items.into_iter().take(take as usize).collect();

    // liked 集合
    let visitor_id = visitor_from_header(&headers);
    let mut liked_set: std::collections::HashSet<i64> = Default::default();
    if let Some(vid) = &visitor_id {
        let all_ids: Vec<i64> = items.iter().chain(pinned.iter()).map(|p| p.id).collect();
        if !all_ids.is_empty() {
            let placeholders = all_ids.iter().map(|_| "?".to_string()).collect::<Vec<_>>().join(",");
            let sql = format!("SELECT postId FROM Like WHERE visitorId = ?1 AND postId IN ({placeholders})");
            if let Ok(mut stmt) = conn.prepare(&sql) {
                let mut bind: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(vid.clone())];
                for id in &all_ids {
                    bind.push(Box::new(*id));
                }
                if let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(bind.iter().map(|p| p.as_ref())), |r| r.get::<_, i64>(0)) {
                    for id in rows.filter_map(|r| r.ok()) {
                        liked_set.insert(id);
                    }
                }
            }
        }
    }

    // 公告
    let announcements: Vec<Value> = {
        let mut stmt = match conn.prepare("SELECT id, content, active, createdAt FROM Announcement WHERE active=1 ORDER BY createdAt DESC, id DESC LIMIT 5") {
            Ok(s) => s,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        let collected: Vec<Value> = match stmt.query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "content": r.get::<_, String>(1)?,
                "active": r.get::<_, i64>(2)? != 0,
                "createdAt": db::ms_to_json(db::read_ms(r.get(3)?)),
            }))
        }) {
            Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
            Err(_) => Vec::new(),
        };
        collected
    };

    let map_post = |p: &PostRow| post_dto::to_public_post(p, liked_set.contains(&p.id));
    ok_json(json!({
        "items": items.iter().map(map_post).collect::<Vec<_>>(),
        "pinned": pinned.iter().map(map_post).collect::<Vec<_>>(),
        "announcements": announcements,
        "nextCursor": if has_more { items.last().map(|p| p.id) } else { None },
    }))
}

fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

// ============ POST /api/posts（multipart 投稿） ============
pub async fn posts_create(State(state): State<crate::AppState>, headers: HeaderMap, req: axum::extract::Request) -> Response {
    // 限流：按 IP，10 分钟 3 次
    let ip = get_client_ip(&headers);
    if !state.limiter.allow(&ip) {
        return err_json(StatusCode::TOO_MANY_REQUESTS, "操作过于频繁，请稍后再试");
    }
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    if !content_type.starts_with("multipart/form-data") {
        return err_json(StatusCode::BAD_REQUEST, "内容不能为空");
    }
    let mut multipart = match Multipart::from_request(req, &()).await {
        Ok(m) => m,
        Err(_) => return err_json(StatusCode::BAD_REQUEST, "内容不能为空"),
    };

    let mut content = String::new();
    let mut author: Option<String> = None;
    let mut target: Option<String> = None;
    let mut visitor_id: Option<String> = None;
    let mut tag: Option<String> = None;
    let mut images: Vec<(String, Vec<u8>)> = Vec::new(); // (mime, bytes)

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "content" => {
                content = field.text().await.unwrap_or_default().trim().to_string();
            }
            "author" => {
                let v = field.text().await.unwrap_or_default().trim().to_string();
                if !v.is_empty() {
                    author = Some(v);
                }
            }
            "target" => {
                let v = field.text().await.unwrap_or_default().trim().to_string();
                if !v.is_empty() {
                    target = Some(v);
                }
            }
            "visitorId" => {
                let v = field.text().await.unwrap_or_default().trim().to_string();
                if !v.is_empty() {
                    visitor_id = Some(v);
                }
            }
            "tag" => {
                let v = field.text().await.unwrap_or_default().trim().to_string();
                if TAGS.contains(&v.as_str()) {
                    tag = Some(v);
                }
            }
            "images" => {
                let mime = field.content_type().unwrap_or_default().to_string();
                let mime = normalize_mime(&mime);
                let bytes = match field.bytes().await {
                    Ok(b) => b.to_vec(),
                    Err(_) => {
                        return err_json(StatusCode::BAD_REQUEST, "图片上传失败");
                    }
                };
                if !bytes.is_empty() {
                    images.push((mime, bytes));
                }
            }
            _ => {}
        }
    }

    if content.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "内容不能为空");
    }
    if content.chars().count() > 1000 {
        return err_json(StatusCode::BAD_REQUEST, "内容不能超过 1000 字");
    }
    if images.len() > MAX_IMAGES {
        return err_json(StatusCode::BAD_REQUEST, "最多上传 9 张图片");
    }

    // 敏感词
    if let Some(word) = state.dfa.matched_word(&content) {
        return err_json(StatusCode::BAD_REQUEST, &format!("内容包含敏感词：{}", word));
    }

    // AI 文本审核
    let ai = ai::moderate_text(state.cfg.clone(), content.clone()).await;
    if ai.verdict == Verdict::Rejected {
        return err_json_reason(StatusCode::BAD_REQUEST, "内容未通过审核", &ai.reason);
    }

    // 保存图片
    let mut saved: Vec<(String, std::path::PathBuf, String)> = Vec::new(); // (url, path, mime)
    for (mime, bytes) in &images {
        match save_image(&state, mime, bytes) {
            Ok(s) => saved.push(s),
            Err(e) => {
                for (_, p, _) in &saved {
                    let _ = std::fs::remove_file(p);
                }
                return err_json(StatusCode::BAD_REQUEST, &e);
            }
        }
    }

    // AI 图片审核（并行）
    let mut reasons: Vec<String> = Vec::new();
    if !ai.reason.is_empty() && ai.verdict != Verdict::Approved {
        reasons.push(format!("文本：{}", ai.reason));
    }
    let mut img_verdict = Verdict::Approved;
    if !saved.is_empty() {
        let inputs = saved
            .iter()
            .map(|(_, p, mime)| ai::ImageInput {
                bytes: std::fs::read(p).unwrap_or_default(),
                mime: mime.clone(),
            })
            .collect();
        let image_results = ai::moderate_images(state.cfg.clone(), inputs).await;
        for r in image_results.into_iter().flatten() {
            if r.verdict == Verdict::Rejected {
                for (_, p, _) in &saved {
                    let _ = std::fs::remove_file(p);
                }
                return err_json_reason(StatusCode::BAD_REQUEST, "图片未通过审核", &r.reason);
            }
            if r.verdict == Verdict::Uncertain {
                img_verdict = Verdict::Uncertain;
                reasons.push(format!("图片：{}", r.reason));
            } else if r.verdict == Verdict::Error && img_verdict == Verdict::Approved {
                img_verdict = Verdict::Error;
                reasons.push(format!("图片：{}", r.reason));
            }
        }
    }

    let final_verdict = if ai.verdict == Verdict::Uncertain || ai.verdict == Verdict::Error {
        ai.verdict
    } else {
        img_verdict
    };
    let status = if final_verdict == Verdict::Approved { "approved" } else { "pending" };

    // 第二阶段（与原版一致）：图片审核通过后上传对象存储（B2）；未配置则用本地地址。
    // B2 上传失败时回滚已传对象与本地文件，整帖不落库。
    let mut image_urls: Vec<String> = Vec::new();
    if crate::b2::configured(&state.cfg) {
        for (_, path, mime) in &saved {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let bytes = std::fs::read(path).unwrap_or_default();
            match crate::b2::upload(&state.cfg, &bytes, &name, mime).await {
                Ok(public_url) => image_urls.push(public_url),
                Err(e) => {
                    for u in &image_urls {
                        if let Some(k) = crate::b2::key_from_url(&state.cfg, u) {
                            crate::b2::delete_by_key(&state.cfg, &k).await;
                        }
                    }
                    for (_, p, _) in &saved {
                        let _ = std::fs::remove_file(p);
                    }
                    return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e);
                }
            }
        }
        for (_, p, _) in &saved {
            let _ = std::fs::remove_file(p);
        }
    } else {
        image_urls = saved.iter().map(|(u, _, _)| u.clone()).collect();
    }
    let images_json = serde_json::to_string(&image_urls).unwrap_or_else(|_| "[]".into());
    let ai_reason = if reasons.is_empty() {
        "正常".to_string()
    } else {
        reasons.join("；").chars().take(200).collect()
    };

    let post_id = {
        let conn = match state.pool.get() {
            Ok(c) => c,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        if let Err(e) = conn.execute(
            "INSERT INTO Post (content, author, target, tag, images, status, source, visitorId, likeCount, pinned, aiVerdict, aiReason, createdAt) VALUES (?1,?2,?3,?4,?5,?6,'web',?7,0,0,?8,?9,?10)",
            rusqlite::params![content, author, target, tag, images_json, status, visitor_id, final_verdict.as_str(), ai_reason, db::now_ms()],
        ) {
            eprintln!("post insert error: {e}");
            return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误");
        }
        conn.last_insert_rowid()
    };

    notifications::create_notification(
        &state.pool,
        &state.push,
        NewNotification {
            audience: "admin",
            visitor_id: None,
            ntype: "pending",
            post_id: Some(post_id),
            title: "有新投稿等待审核",
            body: Some(&notifications::truncate(&content, 60)),
        },
    )
    .await;

    ok_json(json!({ "ok": true, "id": post_id, "status": status }))
}

fn normalize_mime(mime: &str) -> String {
    let m = mime.split(';').next().unwrap_or_default().trim().to_lowercase();
    match m.as_str() {
        "image/jpg" => "image/jpeg".into(),
        other => other.to_string(),
    }
}

fn save_image(
    state: &crate::AppState,
    mime: &str,
    bytes: &[u8],
) -> Result<(String, std::path::PathBuf, String), String> {
    if bytes.len() > MAX_SIZE {
        return Err("图片不能超过 5MB".into());
    }
    if !["image/jpeg", "image/png", "image/webp"].contains(&mime) {
        return Err("仅支持 jpg/png/webp".into());
    }
    std::fs::create_dir_all(&state.cfg.upload_dir).map_err(|_| "图片上传失败".to_string())?;
    let ext = match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        _ => "webp",
    };
    use rand::RngCore;
    let mut rnd = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut rnd);
    let name = format!("{}-{}.{}", chrono::Utc::now().timestamp_millis(), auth::hex(&rnd), ext);
    let path = std::path::Path::new(&state.cfg.upload_dir).join(&name);
    std::fs::write(&path, bytes).map_err(|_| "图片上传失败".to_string())?;
    Ok((format!("/api/uploads/{}", name), path, mime.to_string()))
}

/// 删帖时同步清理图片：B2 地址删对象、本地地址删文件（与原版删帖行为一致）。
async fn cleanup_post_images(state: &crate::AppState, images_json: &str) {
    let urls: Vec<String> = serde_json::from_str(images_json).unwrap_or_default();
    for u in urls {
        if crate::b2::configured(&state.cfg) {
            if let Some(key) = crate::b2::key_from_url(&state.cfg, &u) {
                crate::b2::delete_by_key(&state.cfg, &key).await;
                continue;
            }
        }
        if let Some(name) = u.strip_prefix("/api/uploads/") {
            let _ = std::fs::remove_file(std::path::Path::new(&state.cfg.upload_dir).join(name));
        }
    }
}

use axum::extract::FromRequest;

// ============ GET /api/posts/{id} ============
pub async fn post_detail(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Ok(num_id) = id.parse::<i64>() else {
        return err_json(StatusCode::BAD_REQUEST, "无效 id");
    };
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let post = {
        let mut stmt = match conn.prepare(
            "SELECT id, content, author, target, tag, images, likeCount, pinned, createdAt FROM Post WHERE id = ?1 AND status='approved'",
        ) {
            Ok(s) => s,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        match stmt.query_row([num_id], |r| {
            Ok(PostRow {
                id: r.get(0)?,
                content: r.get(1)?,
                author: r.get(2)?,
                target: r.get(3)?,
                tag: r.get(4)?,
                images: r.get(5)?,
                like_count: r.get(6)?,
                pinned: r.get::<_, i64>(7)? != 0,
                created_ms: db::read_ms(r.get(8)?),
            })
        }) {
            Ok(p) => p,
            Err(_) => return err_json(StatusCode::NOT_FOUND, "帖子不存在或未通过审核"),
        }
    };
    let visitor_id = visitor_from_header(&headers);
    let liked = match &visitor_id {
        Some(vid) => conn
            .query_row(
                "SELECT COUNT(*) FROM Like WHERE postId=?1 AND visitorId=?2",
                rusqlite::params![num_id, vid],
                |r| r.get::<_, i64>(0),
            )
            .map(|c| c > 0)
            .unwrap_or(false),
        None => false,
    };
    // 评论 asc
    let comments: Vec<Value> = {
        let mut stmt = match conn.prepare(
            "SELECT id, name, content, visitorId, replyToId, replyToName, likeCount, createdAt FROM Comment WHERE postId=?1 AND status='approved' ORDER BY createdAt ASC, id ASC",
        ) {
            Ok(s) => s,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        let rows: Vec<(i64, Option<String>, String, Option<String>, Option<i64>, Option<String>, i64, rusqlite::types::Value)> = stmt
            .query_map([num_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
            })
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default();
        let liked_comment_ids: std::collections::HashSet<i64> = match &visitor_id {
            Some(vid) if !rows.is_empty() => {
                let ids: Vec<i64> = rows.iter().map(|c| c.0).collect();
                let placeholders = ids.iter().map(|_| "?".to_string()).collect::<Vec<_>>().join(",");
                let sql = format!("SELECT commentId FROM CommentLike WHERE visitorId=?1 AND commentId IN ({placeholders})");
                let mut set = std::collections::HashSet::new();
                if let Ok(mut stmt2) = conn.prepare(&sql) {
                    let mut bind: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(vid.clone())];
                    for cid in &ids {
                        bind.push(Box::new(*cid));
                    }
                    if let Ok(lrows) = stmt2.query_map(rusqlite::params_from_iter(bind.iter().map(|p| p.as_ref())), |r| r.get::<_, i64>(0)) {
                        for cid in lrows.filter_map(|r| r.ok()) {
                            set.insert(cid);
                        }
                    }
                }
                set
            }
            _ => Default::default(),
        };
        rows.iter()
            .map(|c| {
                json!({
                    "id": c.0,
                    "name": c.1,
                    "content": c.2,
                    "createdAt": db::ms_to_json(db::read_ms(c.7.clone())),
                    "mine": visitor_id.as_ref().map(|v| c.3.as_ref() == Some(v)).unwrap_or(false),
                    "replyToId": c.4,
                    "replyToName": c.5,
                    "likeCount": c.6,
                    "liked": liked_comment_ids.contains(&c.0),
                })
            })
            .collect()
    };
    ok_json(json!({
        "post": post_dto::to_public_post(&post, liked),
        "comments": comments,
    }))
}

// ============ POST /api/posts/{id}/like ============
pub async fn post_like(State(state): State<crate::AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let ip = get_client_ip(&headers);
    if !state.limiter.allow(&format!("like:{}", ip)) {
        return err_json(StatusCode::TOO_MANY_REQUESTS, "操作过于频繁，请稍后再试");
    }
    let Ok(num_id) = id.parse::<i64>() else {
        return err_json(StatusCode::BAD_REQUEST, "无效 id");
    };
    let Some(visitor_id) = visitor_from_header(&headers) else {
        return err_json(StatusCode::BAD_REQUEST, "无效访客标识");
    };
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM Post WHERE id=?1 AND status='approved'",
            [num_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if exists == 0 {
        return err_json(StatusCode::NOT_FOUND, "帖子不存在或未通过审核");
    }
    let inserted = conn.execute(
        "INSERT INTO Like (postId, visitorId, createdAt) VALUES (?1, ?2, ?3)",
        rusqlite::params![num_id, visitor_id, db::now_ms()],
    );
    if inserted.is_err() {
        // 唯一约束冲突：已点过赞
        return err_json(StatusCode::CONFLICT, "已经点过赞啦");
    }
    let _ = conn.execute("UPDATE Post SET likeCount = likeCount + 1 WHERE id = ?1", [num_id]);
    let like_count: i64 = conn
        .query_row("SELECT likeCount FROM Post WHERE id=?1", [num_id], |r| r.get(0))
        .unwrap_or(0);
    ok_json(json!({ "likeCount": like_count }))
}

// ============ POST /api/posts/{id}/comments ============
#[derive(serde::Deserialize, Default)]
pub struct CommentBody {
    name: Option<String>,
    content: Option<String>,
    #[serde(rename = "visitorId")]
    visitor_id: Option<String>,
    #[serde(rename = "replyToId")]
    reply_to_id: Option<Value>,
}

pub async fn comment_create(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: String,
) -> Response {
    let Ok(num_id) = id.parse::<i64>() else {
        return err_json(StatusCode::BAD_REQUEST, "无效 id");
    };
    let ip = get_client_ip(&headers);
    if !state.limiter.allow(&format!("comment:{}", ip)) {
        return err_json(StatusCode::TOO_MANY_REQUESTS, "操作过于频繁，请稍后再试");
    }
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let post_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM Post WHERE id=?1 AND status='approved'",
            [num_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if post_exists == 0 {
        return err_json(StatusCode::NOT_FOUND, "帖子不存在或未通过审核");
    }
    let parsed: Result<CommentBody, _> = serde_json::from_str(&body);
    let body = match parsed {
        Ok(b) => b,
        Err(_) => CommentBody::default(),
    };
    let name: Option<String> = body
        .name
        .map(|n| n.trim().chars().take(20).collect::<String>())
        .filter(|n| !n.is_empty());
    let content = body.content.unwrap_or_default().trim().to_string();
    let visitor_id = body.visitor_id.filter(|v| auth::visitor_valid(v));

    if content.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "评论不能为空");
    }
    if content.chars().count() > 500 {
        return err_json(StatusCode::BAD_REQUEST, "评论不能超过 500 字");
    }
    if let Some(word) = state.dfa.matched_word(&content) {
        return err_json(StatusCode::BAD_REQUEST, &format!("评论包含敏感词：{}", word));
    }
    let ai = ai::moderate_text(state.cfg.clone(), content.clone()).await;
    if ai.verdict == Verdict::Rejected {
        return err_json_reason(StatusCode::BAD_REQUEST, "评论未通过审核", &ai.reason);
    }
    if ai.verdict == Verdict::Error {
        // 评论特例：审核服务异常不落库
        return err_json(StatusCode::BAD_REQUEST, "审核服务暂时不可用，请稍后重试");
    }
    let status = if ai.verdict == Verdict::Approved { "approved" } else { "pending" };

    let mut reply_to_id: Option<i64> = None;
    let mut reply_to_name: Option<String> = None;
    if let Some(v) = &body.reply_to_id {
        if !v.is_null() {
            let rid = v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok()));
            if let Some(rid) = rid {
                let target: Option<(i64, Option<String>)> = conn
                    .query_row(
                        "SELECT id, name FROM Comment WHERE id=?1 AND postId=?2 AND status='approved'",
                        rusqlite::params![rid, num_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .ok();
                match target {
                    Some((tid, tname)) => {
                        reply_to_id = Some(tid);
                        reply_to_name = tname;
                    }
                    None => return err_json(StatusCode::BAD_REQUEST, "回复的评论不存在"),
                }
            }
        }
    }

    let comment_id = match conn.execute(
        "INSERT INTO Comment (postId, name, content, status, visitorId, replyToId, replyToName, likeCount, aiVerdict, aiReason, createdAt) VALUES (?1,?2,?3,?4,?5,?6,?7,0,?8,?9,?10)",
        rusqlite::params![num_id, name, content, status, visitor_id, reply_to_id, reply_to_name, ai.verdict.as_str(), ai.reason, db::now_ms()],
    ) {
        Ok(_) => conn.last_insert_rowid(),
        Err(e) => {
            eprintln!("comment insert error: {e}");
            return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误");
        }
    };
    if status == "pending" {
        notifications::create_notification(
            &state.pool,
            &state.push,
            NewNotification {
                audience: "admin",
                visitor_id: None,
                ntype: "pending_comment",
                post_id: Some(num_id),
                title: "有新评论等待审核",
                body: Some(&notifications::truncate(&content, 60)),
            },
        )
        .await;
    }
    ok_json(json!({ "ok": true, "id": comment_id, "status": status }))
}

// ============ GET /api/posts/mine ============
#[derive(serde::Deserialize)]
pub struct MineQuery {
    #[serde(rename = "visitorId")]
    visitor_id: Option<String>,
}

pub async fn posts_mine(State(state): State<crate::AppState>, Query(q): Query<MineQuery>) -> Response {
    let Some(visitor_id) = q.visitor_id.filter(|v| auth::visitor_valid(v)) else {
        return err_json(StatusCode::BAD_REQUEST, "无效访客标识");
    };
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let items: Vec<Value> = {
        let mut stmt = match conn.prepare("SELECT id, content, status, createdAt FROM Post WHERE visitorId=?1 ORDER BY createdAt DESC, id DESC LIMIT 50") {
            Ok(s) => s,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        stmt.query_map([&visitor_id], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "content": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "createdAt": db::ms_to_json(db::read_ms(r.get(3)?)),
            }))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    };
    let comments: Vec<Value> = {
        let mut stmt = match conn.prepare("SELECT id, postId, content, status, createdAt FROM Comment WHERE visitorId=?1 ORDER BY createdAt DESC, id DESC LIMIT 50") {
            Ok(s) => s,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        stmt.query_map([&visitor_id], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "postId": r.get::<_, i64>(1)?,
                "content": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?,
                "createdAt": db::ms_to_json(db::read_ms(r.get(4)?)),
            }))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    };
    ok_json(json!({ "items": items, "comments": comments }))
}

// ============ DELETE /api/comments/{id} ============
pub async fn comment_delete(State(state): State<crate::AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let Ok(num_id) = id.parse::<i64>() else {
        return err_json(StatusCode::BAD_REQUEST, "无效 id");
    };
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let comment: Option<(Option<String>,)> = conn
        .query_row("SELECT visitorId FROM Comment WHERE id=?1", [num_id], |r| Ok((r.get(0)?,)))
        .ok();
    let Some((comment_visitor,)) = comment else {
        return err_json(StatusCode::NOT_FOUND, "评论不存在");
    };
    if is_admin(&state, &headers) {
        let _ = conn.execute("DELETE FROM Comment WHERE id=?1", [num_id]);
        return ok_json(json!({ "ok": true }));
    }
    if let Some(vid) = visitor_from_header(&headers) {
        if let Some(cv) = &comment_visitor {
            if cv == &vid {
                let _ = conn.execute("DELETE FROM Comment WHERE id=?1", [num_id]);
                return ok_json(json!({ "ok": true }));
            }
        }
    }
    err_json(StatusCode::FORBIDDEN, "只能删除自己的评论")
}

// ============ POST /api/comments/{id}/like ============
pub async fn comment_like(State(state): State<crate::AppState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let Ok(num_id) = id.parse::<i64>() else {
        return err_json(StatusCode::BAD_REQUEST, "无效 id");
    };
    let ip = get_client_ip(&headers);
    if !state.limiter.allow(&format!("comment-like:{}", ip)) {
        return err_json(StatusCode::TOO_MANY_REQUESTS, "操作过于频繁，请稍后再试");
    }
    let Some(visitor_id) = visitor_from_header(&headers) else {
        return err_json(StatusCode::BAD_REQUEST, "无效访客标识");
    };
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM Comment WHERE id=?1 AND status='approved'",
            [num_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if exists == 0 {
        return err_json(StatusCode::NOT_FOUND, "评论不存在");
    }
    let inserted = conn.execute(
        "INSERT INTO CommentLike (commentId, visitorId, createdAt) VALUES (?1, ?2, ?3)",
        rusqlite::params![num_id, visitor_id, db::now_ms()],
    );
    if inserted.is_err() {
        return err_json(StatusCode::CONFLICT, "已经点过赞啦");
    }
    let _ = conn.execute("UPDATE Comment SET likeCount = likeCount + 1 WHERE id = ?1", [num_id]);
    let like_count: i64 = conn
        .query_row("SELECT likeCount FROM Comment WHERE id=?1", [num_id], |r| r.get(0))
        .unwrap_or(0);
    ok_json(json!({ "likeCount": like_count }))
}

// ============ 通知 ============
#[derive(serde::Deserialize, Default)]
pub struct NotifyQuery {
    #[serde(rename = "visitorId")]
    visitor_id: Option<String>,
    cursor: Option<String>,
}

fn resolve_audience(
    state: &crate::AppState,
    headers: &HeaderMap,
    q_visitor: Option<&str>,
) -> Option<(String, Option<String>)> {
    if is_admin(state, headers) {
        return Some(("admin".into(), None));
    }
    if let Some(v) = q_visitor.filter(|v| auth::visitor_valid(v)) {
        return Some(("visitor".into(), Some(v.to_string())));
    }
    None
}

pub async fn notifications_list(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Query(q): Query<NotifyQuery>,
) -> Response {
    let Some((audience, visitor_id)) = resolve_audience(&state, &headers, q.visitor_id.as_deref()) else {
        return unauthorized();
    };
    let cursor = match &q.cursor {
        Some(c) if !c.is_empty() => c.parse::<i64>().ok(),
        _ => None,
    };
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let items = notifications::list_notifications(&conn, &audience, visitor_id.as_deref(), 20, cursor);
    let has_more = items.len() > 20;
    let items: Vec<Value> = items.into_iter().take(20).map(|n| notifications::row_to_dto(&n)).collect();
    let unread = notifications::unread_count(&conn, &audience, visitor_id.as_deref());
    ok_json(json!({
        "items": items,
        "nextCursor": if has_more { Some(json!(null)) } else { None },
        "unread": unread,
    }))
}

pub async fn notifications_mark_read(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Query(q): Query<NotifyQuery>,
    body: String,
) -> Response {
    let Some((audience, visitor_id)) = resolve_audience(&state, &headers, q.visitor_id.as_deref()) else {
        return unauthorized();
    };
    #[derive(serde::Deserialize, Default)]
    struct MarkBody {
        id: Option<i64>,
        all: Option<bool>,
    }
    let parsed: MarkBody = serde_json::from_str(&body).unwrap_or_default();
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    notifications::mark_read(&conn, &audience, visitor_id.as_deref(), parsed.id, parsed.all.unwrap_or(false));
    ok_json(json!({ "ok": true }))
}

// ============ SSE ============
#[derive(Clone)]
pub struct SseHub;

impl SseHub {
    pub fn new() -> Self {
        SseHub
    }
}

pub async fn notifications_stream(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Query(q): Query<NotifyQuery>,
) -> Response {
    let (audience, visitor_id) = if is_admin(&state, &headers) {
        ("admin".to_string(), None)
    } else {
        match q.visitor_id.as_deref().filter(|v| auth::visitor_valid(v)) {
            Some(v) => ("visitor".to_string(), Some(v.to_string())),
            None => {
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    "unauthorized",
                )
                    .into_response()
            }
        }
    };
    let stream = futures_util::stream::unfold(
        (state, audience, visitor_id, String::new()),
        move |(state, audience, visitor_id, last_key)| async move {
            // 每 5 秒 tick：对比快照 key，变化发 snapshot，否则 ping
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let Ok(conn) = state.pool.get() else {
                let ev = axum::response::sse::Event::default().event("ping").data("{}");
                return Some((Ok::<_, Infallible>(ev), (state, audience, visitor_id, last_key)));
            };
            let items = notifications::list_notifications(&conn, &audience, visitor_id.as_deref(), 20, None);
            let unread = notifications::unread_count(&conn, &audience, visitor_id.as_deref());
            let key = format!(
                "{}:{}",
                unread,
                items
                    .iter()
                    .map(|n| format!("{}{}", n.id, if n.read { "r" } else { "u" }))
                    .collect::<Vec<_>>()
                    .join(",")
            );
            let ev = if key != last_key {
                axum::response::sse::Event::default()
                    .event("snapshot")
                    .data(
                        json!({
                            "unread": unread,
                            "items": items.iter().take(20).map(notifications::row_to_dto).collect::<Vec<_>>(),
                        })
                        .to_string(),
                    )
            } else {
                axum::response::sse::Event::default().event("ping").data("{}")
            };
            let next_last = if key != last_key { key } else { last_key };
            Some((Ok::<_, Infallible>(ev), (state, audience, visitor_id, next_last)))
        },
    );
    Sse::new(stream)
        .keep_alive(
            axum::response::sse::KeepAlive::new()
                .interval(std::time::Duration::from_secs(15))
                .text("ping"),
        )
        .into_response()
}


// ============ Push subscribe ============
pub async fn push_get_key(State(state): State<crate::AppState>) -> Response {
    let key = if state.push.enabled {
        json!(state.push.public_key_b64url)
    } else {
        json!(null)
    };
    ok_json(json!({ "key": key }))
}

#[derive(serde::Deserialize, Default)]
pub struct PushSubBody {
    subscription: Option<PushSubscriptionJson>,
    #[serde(rename = "visitorId")]
    visitor_id: Option<String>,
}

#[derive(serde::Deserialize, Default, Clone)]
pub struct PushSubscriptionJson {
    endpoint: Option<String>,
    keys: Option<PushKeysJson>,
}

#[derive(serde::Deserialize, Default, Clone)]
pub struct PushKeysJson {
    p256dh: Option<String>,
    auth: Option<String>,
}

pub async fn push_subscribe(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let parsed: PushSubBody = serde_json::from_str(&body).unwrap_or_default();
    let Some(sub) = parsed.subscription else {
        return err_json(StatusCode::BAD_REQUEST, "无效订阅");
    };
    let Some(keys) = sub.keys else {
        return err_json(StatusCode::BAD_REQUEST, "无效订阅");
    };
    let (Some(endpoint), Some(p256dh), Some(authk)) = (sub.endpoint, keys.p256dh, keys.auth) else {
        return err_json(StatusCode::BAD_REQUEST, "无效订阅");
    };
    let (audience, visitor_id): (String, Option<String>) = if is_admin(&state, &headers) {
        ("admin".into(), None)
    } else {
        match parsed.visitor_id.as_deref().filter(|v| auth::visitor_valid(v)) {
            Some(v) => ("visitor".into(), Some(v.to_string())),
            None => return err_json(StatusCode::UNAUTHORIZED, "缺少身份"),
        }
    };
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let updated = conn.execute(
        "UPDATE PushSubscription SET p256dh=?1, auth=?2, audience=?3, visitorId=?4 WHERE endpoint=?5",
        rusqlite::params![p256dh, authk, audience, visitor_id, endpoint],
    );
    if !matches!(updated, Ok(n) if n > 0) {
        let _ = conn.execute(
            "INSERT INTO PushSubscription (endpoint, p256dh, auth, audience, visitorId, createdAt) VALUES (?1,?2,?3,?4,?5,?6)",
            rusqlite::params![endpoint, p256dh, authk, audience, visitor_id, db::now_ms()],
        );
    }
    ok_json(json!({ "ok": true }))
}

#[derive(serde::Deserialize, Default)]
pub struct PushDelBody {
    endpoint: Option<String>,
    #[serde(rename = "visitorId")]
    visitor_id: Option<String>,
}

pub async fn push_unsubscribe(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let parsed: PushDelBody = serde_json::from_str(&body).unwrap_or_default();
    let Some(endpoint) = parsed.endpoint else {
        return err_json(StatusCode::BAD_REQUEST, "缺少 endpoint");
    };
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let sub: Option<(i64, String, Option<String>)> = conn
        .query_row(
            "SELECT id, audience, visitorId FROM PushSubscription WHERE endpoint=?1",
            [&endpoint],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    let Some((id, audience, sub_visitor)) = sub else {
        // 幂等：不存在仍 ok，不泄露存在性
        return ok_json(json!({ "ok": true }));
    };
    if is_admin(&state, &headers) {
        let _ = conn.execute("DELETE FROM PushSubscription WHERE id=?1", [id]);
        return ok_json(json!({ "ok": true }));
    }
    let req_visitor = parsed
        .visitor_id
        .or_else(|| visitor_from_header(&headers));
    if audience == "visitor" {
        if let (Some(sv), Some(rv)) = (sub_visitor, req_visitor) {
            if sv == rv {
                let _ = conn.execute("DELETE FROM PushSubscription WHERE id=?1", [id]);
                return ok_json(json!({ "ok": true }));
            }
        }
    }
    err_json(StatusCode::FORBIDDEN, "只能删除自己的订阅")
}

// ============ uploads ============
pub async fn uploads_get(State(state): State<crate::AppState>, Path(name): Path<String>) -> Response {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
    {
        return (StatusCode::BAD_REQUEST, "bad request").into_response();
    }
    let ext = name.rsplit('.').next().unwrap_or_default().to_lowercase();
    let mime = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        _ => return (StatusCode::NOT_FOUND, "not found").into_response(),
    };
    let path = std::path::Path::new(&state.cfg.upload_dir).join(&name);
    match std::fs::read(&path) {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, HeaderValue::from_static_case(mime)),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=31536000, immutable"),
                ),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

trait FromStaticCase {
    fn from_static_case(s: &str) -> HeaderValue;
}
impl FromStaticCase for HeaderValue {
    fn from_static_case(s: &str) -> HeaderValue {
        HeaderValue::from_str(s).unwrap_or(HeaderValue::from_static("application/octet-stream"))
    }
}

// ============ wechat ============
#[derive(serde::Deserialize, Default)]
pub struct WechatQuery {
    signature: Option<String>,
    timestamp: Option<String>,
    nonce: Option<String>,
    echostr: Option<String>,
}

pub async fn wechat_verify(State(state): State<crate::AppState>, Query(q): Query<WechatQuery>) -> Response {
    if state.cfg.wechat_token.is_empty() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "wechat token not configured").into_response();
    }
    let sig = q.signature.unwrap_or_default();
    let ts = q.timestamp.unwrap_or_default();
    let nonce = q.nonce.unwrap_or_default();
    if wechat::check_signature(&state.cfg.wechat_token, &sig, &ts, &nonce) {
        return (StatusCode::OK, [(header::CONTENT_TYPE, "text/plain")], q.echostr.unwrap_or_default()).into_response();
    }
    (StatusCode::FORBIDDEN, "invalid signature").into_response()
}

pub async fn wechat_message(
    State(state): State<crate::AppState>,
    Query(q): Query<WechatQuery>,
    body: String,
) -> Response {
    if state.cfg.wechat_token.is_empty() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "wechat token not configured").into_response();
    }
    let sig = q.signature.unwrap_or_default();
    let ts = q.timestamp.unwrap_or_default();
    let nonce = q.nonce.unwrap_or_default();
    if !wechat::check_signature(&state.cfg.wechat_token, &sig, &ts, &nonce) {
        return (StatusCode::FORBIDDEN, "invalid signature").into_response();
    }
    let Some(msg) = wechat::parse_incoming_xml(&body) else {
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain")],
            wechat::EMPTY_SUCCESS,
        )
            .into_response();
    };
    let result = wechat::handle_message(
        &state.wechat,
        state.cfg.clone(),
        state.pool.clone(),
        state.push.clone(),
        state.dfa.clone(),
        &msg,
    )
    .await;
    match result {
        None => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain")],
            wechat::EMPTY_SUCCESS,
        )
            .into_response(),
        Some(content) => {
            let reply = wechat::build_text_reply(&msg.from_user_name, &msg.to_user_name, &content);
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/xml")],
                reply,
            )
                .into_response()
        }
    }
}

// ============ 管理员 ============
pub async fn admin_login(State(state): State<crate::AppState>, headers: HeaderMap, body: String) -> Response {
    // 先解析：格式错误不计次
    #[derive(serde::Deserialize)]
    struct LoginBody {
        password: Option<Value>,
    }
    let parsed: Result<LoginBody, _> = serde_json::from_str(&body);
    let password = match &parsed {
        Ok(b) => b.password.as_ref().and_then(|v| v.as_str()).map(|s| s.to_string()),
        Err(_) => {
            return err_json(StatusCode::BAD_REQUEST, "请求格式错误");
        }
    };
    // 限流在密码校验前（失败也计次）
    let ip = get_client_ip(&headers);
    let key = format!("admin-login:{}", ip);
    if !state.limiter.allow_with(
        &key,
        crate::ratelimit::RateLimitOptions { limit: 5, window_ms: 10 * 60 * 1000 },
    ) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "600")],
            json!({ "error": "尝试过于频繁，请稍后再试" }).to_string(),
        )
            .into_response();
    }
    let valid = password
        .as_deref()
        .map(|p| state.auth.check_password(p))
        .unwrap_or(false);
    if !valid {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        return err_json(StatusCode::UNAUTHORIZED, "密码错误");
    }
    state.limiter.reset(&key);
    let token = state.auth.make_token();
    let secure = auth::secure_flag(&headers);
    let cookie = format!(
        "{}={}; HttpOnly; SameSite=Lax; {}Path=/; Max-Age={}",
        COOKIE_NAME,
        token,
        if secure { "Secure; " } else { "" },
        auth::MAX_AGE_SECS
    );
    (
        StatusCode::OK,
        [(header::SET_COOKIE, cookie)],
        json!({ "ok": true }).to_string(),
    )
        .into_response()
}

pub async fn admin_logout(State(state): State<crate::AppState>, headers: HeaderMap) -> Response {
    if let Some(t) = get_cookie(&headers, COOKIE_NAME) {
        state.auth.revoke_token(t);
    }
    let cookie = format!(
        "{}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0",
        COOKIE_NAME
    );
    (
        StatusCode::OK,
        [(header::SET_COOKIE, cookie)],
        json!({ "ok": true }).to_string(),
    )
        .into_response()
}

pub async fn admin_check(State(state): State<crate::AppState>, headers: HeaderMap) -> Response {
    ok_json(json!({ "admin": is_admin(&state, &headers) }))
}

// ============ 管理posts ============
#[derive(serde::Deserialize, Default)]
pub struct AdminListQuery {
    status: Option<String>,
    q: Option<String>,
}

pub async fn admin_posts_list(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Query(q): Query<AdminListQuery>,
) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let status = q.status.unwrap_or_else(|| "pending".into());
    let query = q.q.unwrap_or_default().trim().chars().take(100).collect::<String>();
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let mut sql = String::from(
        "SELECT id, content, author, target, tag, images, status, source, openId, visitorId, wechatNo, likeCount, pinned, aiVerdict, aiReason, createdAt FROM Post WHERE status = ?1",
    );
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(status)];
    if !query.is_empty() {
        sql.push_str(&format!(
            " AND (content LIKE ?{} OR author LIKE ?{} OR target LIKE ?{})",
            params.len() + 1,
            params.len() + 2,
            params.len() + 3
        ));
        let like = format!("%{}%", like_escape(&query));
        params.push(Box::new(like.clone()));
        params.push(Box::new(like.clone()));
        params.push(Box::new(like));
    }
    sql.push_str(" ORDER BY createdAt DESC, id DESC LIMIT 100");
    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let items: Vec<Value> = match stmt.query_map(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())), full_post_json) {
        Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
        Err(_) => Vec::new(),
    };
    ok_json(json!({ "items": items }))
}

fn full_post_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, i64>(0)?,
        "content": r.get::<_, String>(1)?,
        "author": r.get::<_, Option<String>>(2)?,
        "target": r.get::<_, Option<String>>(3)?,
        "tag": r.get::<_, Option<String>>(4)?,
        "images": r.get::<_, String>(5)?,
        "status": r.get::<_, String>(6)?,
        "source": r.get::<_, String>(7)?,
        "openId": r.get::<_, Option<String>>(8)?,
        "visitorId": r.get::<_, Option<String>>(9)?,
        "wechatNo": r.get::<_, Option<i64>>(10)?,
        "likeCount": r.get::<_, i64>(11)?,
        "pinned": r.get::<_, i64>(12)? != 0,
        "aiVerdict": r.get::<_, Option<String>>(13)?,
        "aiReason": r.get::<_, Option<String>>(14)?,
        "createdAt": db::ms_to_json(db::read_ms(r.get(15)?)),
    }))
}

fn full_comment_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, i64>(0)?,
        "postId": r.get::<_, i64>(1)?,
        "name": r.get::<_, Option<String>>(2)?,
        "content": r.get::<_, String>(3)?,
        "status": r.get::<_, String>(4)?,
        "visitorId": r.get::<_, Option<String>>(5)?,
        "replyToId": r.get::<_, Option<i64>>(6)?,
        "replyToName": r.get::<_, Option<String>>(7)?,
        "likeCount": r.get::<_, i64>(8)?,
        "aiVerdict": r.get::<_, Option<String>>(9)?,
        "aiReason": r.get::<_, Option<String>>(10)?,
        "createdAt": db::ms_to_json(db::read_ms(r.get(11)?)),
    }))
}

fn parse_ids(v: &Option<Value>) -> Result<Vec<i64>, &'static str> {
    let Some(arr) = v else { return Err("请选择 1-100 条") };
    let Some(list) = arr.as_array() else { return Err("请选择 1-100 条") };
    if list.is_empty() || list.len() > 100 {
        return Err("请选择 1-100 条");
    }
    let ids: Vec<i64> = list
        .iter()
        .filter_map(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
        .collect();
    // 去重（Prisma: [...new Set(...)]）
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<i64> = ids.into_iter().filter(|i| seen.insert(*i)).collect();
    if ids.is_empty() {
        return Err("无效 id");
    }
    Ok(ids)
}

#[derive(serde::Deserialize, Default)]
pub struct BatchBody {
    ids: Option<Value>,
    action: Option<String>,
}

#[axum::debug_handler]
pub async fn admin_posts_batch(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let parsed: BatchBody = serde_json::from_str(&body).unwrap_or_default();
    let ids = match parse_ids(&parsed.ids) {
        Ok(i) => i,
        Err(m) => return err_json(StatusCode::BAD_REQUEST, m),
    };
    let action = parsed.action.unwrap_or_default();
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    match action.as_str() {
        "delete" => {
            let olds: Vec<(i64, Option<String>, String, String)> = {
                let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
                let sql = format!("SELECT id, visitorId, content, images FROM Post WHERE id IN ({placeholders})");
                let mut stmt = conn.prepare(&sql).unwrap();
                let bind: Vec<Box<dyn rusqlite::ToSql>> = ids.iter().map(|i| Box::new(*i) as Box<dyn rusqlite::ToSql>).collect();
                let collected: Vec<(i64, Option<String>, String, String)> = stmt.query_map(rusqlite::params_from_iter(bind.iter().map(|p| p.as_ref())), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, Option<String>>(3)?.unwrap_or_default()))
                })
                .map(|rows| rows.filter_map(|r| r.ok()).collect())
                .unwrap_or_default();
                drop(stmt);
                drop(bind);
                {
                    let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
                    let sql = format!("DELETE FROM Post WHERE id IN ({placeholders})");
                    let bind2: Vec<Box<dyn rusqlite::ToSql>> = ids.iter().map(|i| Box::new(*i) as Box<dyn rusqlite::ToSql>).collect();
                    let _ = conn.execute(&sql, rusqlite::params_from_iter(bind2.iter().map(|p| p.as_ref())));
                }
                let detail = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
                let _ = conn.execute(
                    "INSERT INTO AdminLog (action, detail, createdAt) VALUES ('batch_delete', ?1, ?2)",
                    rusqlite::params![detail, db::now_ms()],
                );
                let id_list = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
                let sql = format!("UPDATE Notification SET read=1 WHERE audience='admin' AND postId IN ({id_list}) AND type='pending'");
                let bind3: Vec<Box<dyn rusqlite::ToSql>> = ids.iter().map(|i| Box::new(*i) as Box<dyn rusqlite::ToSql>).collect();
                let _ = conn.execute(&sql, rusqlite::params_from_iter(bind3.iter().map(|p| p.as_ref())));
                collected
            };
            for (pid, visitor, content, images_json) in olds {
                cleanup_post_images(&state, &images_json).await;
                if let Some(v) = visitor {
                    notifications::create_notification(
                        &state.pool,
                        &state.push,
                        NewNotification {
                            audience: "visitor",
                            visitor_id: Some(&v),
                            ntype: "rejected",
                            post_id: Some(pid),
                            title: "你的投稿未通过审核",
                            body: Some(&notifications::truncate(&content, 60)),
                        },
                    )
                    .await;
                }
            }
            ok_json(json!({ "ok": true, "count": ids.len() }))
        }
        "approve" | "reject" => {
            let new_status = if action == "approve" { "approved" } else { "rejected" };
            let (posts, count): (Vec<(i64, Option<String>, String)>, usize) = {
                let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
                let sql = format!("SELECT id, visitorId, content FROM Post WHERE id IN ({placeholders})");
                let mut stmt = conn.prepare(&sql).unwrap();
                let bind: Vec<Box<dyn rusqlite::ToSql>> = ids.iter().map(|i| Box::new(*i) as Box<dyn rusqlite::ToSql>).collect();
                let collected: Vec<(i64, Option<String>, String)> = stmt.query_map(rusqlite::params_from_iter(bind.iter().map(|p| p.as_ref())), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map(|rows| rows.filter_map(|r| r.ok()).collect())
                .unwrap_or_default();
                drop(stmt);
                drop(bind);
                {
                    let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
                    let sql = format!("UPDATE Post SET status=?1 WHERE id IN ({placeholders})");
                    let mut bind2: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(new_status.to_string())];
                    for i in &ids {
                        bind2.push(Box::new(*i));
                    }
                    let _ = conn.execute(&sql, rusqlite::params_from_iter(bind2.iter().map(|p| p.as_ref())));
                }
                let detail = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
                let _ = conn.execute(
                    "INSERT INTO AdminLog (action, detail, createdAt) VALUES (?1, ?2, ?3)",
                    rusqlite::params![format!("batch_{}", action), detail, db::now_ms()],
                );
                let id_list = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
                let sql = format!("UPDATE Notification SET read=1 WHERE audience='admin' AND postId IN ({id_list}) AND type='pending'");
                let bind3: Vec<Box<dyn rusqlite::ToSql>> = ids.iter().map(|i| Box::new(*i) as Box<dyn rusqlite::ToSql>).collect();
                let _ = conn.execute(&sql, rusqlite::params_from_iter(bind3.iter().map(|p| p.as_ref())));
                let n = collected.len();
                (collected, n)
            };
            for (pid, visitor, content) in posts {
                if let Some(v) = visitor {
                    notifications::create_notification(
                        &state.pool,
                        &state.push,
                        NewNotification {
                            audience: "visitor",
                            visitor_id: Some(&v),
                            ntype: if action == "approve" { "approved" } else { "rejected" },
                            post_id: Some(pid),
                            title: if action == "approve" { "你的投稿已通过审核" } else { "你的投稿未通过审核" },
                            body: Some(&notifications::truncate(&content, 60)),
                        },
                    )
                    .await;
                }
            }
            ok_json(json!({ "ok": true, "count": count }))
        }
        _ => err_json(StatusCode::BAD_REQUEST, "未知操作"),
    }
}

#[derive(serde::Deserialize, Default)]
pub struct SingleActionBody {
    action: Option<String>,
}

pub async fn admin_post_action(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: String,
) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let Ok(num_id) = id.parse::<i64>() else {
        return err_json(StatusCode::BAD_REQUEST, "无效 id");
    };
    let parsed: SingleActionBody = serde_json::from_str(&body).unwrap_or_default();
    let action = parsed.action.unwrap_or_default();
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    match action.as_str() {
        "approve" | "reject" => {
            let new_status = if action == "approve" { "approved" } else { "rejected" };
            if conn
                .execute("UPDATE Post SET status=?1 WHERE id=?2", rusqlite::params![new_status, num_id])
                .is_err()
            {
                return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误");
            }
            let _ = conn.execute(
                "INSERT INTO AdminLog (action, postId, createdAt) VALUES (?1, ?2, ?3)",
                rusqlite::params![action, num_id, db::now_ms()],
            );
            let _ = conn.execute(
                "UPDATE Notification SET read=1 WHERE audience='admin' AND postId=?1 AND type='pending'",
                [num_id],
            );
            let post: Option<(Option<String>, String)> = conn
                .query_row("SELECT visitorId, content FROM Post WHERE id=?1", [num_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .ok();
            if let Some((Some(v), content)) = post {
                notifications::create_notification(
                    &state.pool,
                    &state.push,
                    NewNotification {
                        audience: "visitor",
                        visitor_id: Some(&v),
                        ntype: if action == "approve" { "approved" } else { "rejected" },
                        post_id: Some(num_id),
                        title: if action == "approve" { "你的投稿已通过审核" } else { "你的投稿未通过审核" },
                        body: Some(&notifications::truncate(&content, 60)),
                    },
                )
                .await;
            }
            ok_json(json!({ "ok": true }))
        }
        "pin" | "unpin" => {
            let pinned = if action == "pin" { 1 } else { 0 };
            if conn
                .execute("UPDATE Post SET pinned=?1 WHERE id=?2", rusqlite::params![pinned, num_id])
                .is_err()
            {
                return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误");
            }
            let _ = conn.execute(
                "INSERT INTO AdminLog (action, postId, createdAt) VALUES (?1, ?2, ?3)",
                rusqlite::params![action, num_id, db::now_ms()],
            );
            ok_json(json!({ "ok": true }))
        }
        "delete" => {
            let old: Option<(Option<String>, String, String)> = conn
                .query_row("SELECT visitorId, content, images FROM Post WHERE id=?1", [num_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?.unwrap_or_default()))
                })
                .ok();
            let _ = conn.execute("DELETE FROM Post WHERE id=?1", [num_id]);
            if let Some((_, _, images_json)) = &old {
                cleanup_post_images(&state, images_json).await;
            }
            let _ = conn.execute(
                "INSERT INTO AdminLog (action, postId, createdAt) VALUES ('delete', ?1, ?2)",
                rusqlite::params![num_id, db::now_ms()],
            );
            let _ = conn.execute(
                "UPDATE Notification SET read=1 WHERE audience='admin' AND postId=?1 AND type='pending'",
                [num_id],
            );
            if let Some((Some(v), content, _)) = old {
                notifications::create_notification(
                    &state.pool,
                    &state.push,
                    NewNotification {
                        audience: "visitor",
                        visitor_id: Some(&v),
                        ntype: "rejected",
                        post_id: Some(num_id),
                        title: "你的投稿未通过审核",
                        body: Some(&notifications::truncate(&content, 60)),
                    },
                )
                .await;
            }
            ok_json(json!({ "ok": true }))
        }
        _ => err_json(StatusCode::BAD_REQUEST, "未知操作"),
    }
}

// ============ 管理comments ============
pub async fn admin_comments_list(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Query(q): Query<AdminListQuery>,
) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let status = q.status.unwrap_or_else(|| "pending".into());
    let query = q.q.unwrap_or_default().trim().chars().take(100).collect::<String>();
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let mut sql = String::from(
        "SELECT id, postId, name, content, status, visitorId, replyToId, replyToName, likeCount, aiVerdict, aiReason, createdAt FROM Comment WHERE status = ?1",
    );
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(status)];
    if !query.is_empty() {
        sql.push_str(&format!(
            " AND (content LIKE ?{} OR name LIKE ?{})",
            params.len() + 1,
            params.len() + 2
        ));
        let like = format!("%{}%", like_escape(&query));
        params.push(Box::new(like.clone()));
        params.push(Box::new(like));
    }
    sql.push_str(" ORDER BY createdAt DESC, id DESC LIMIT 100");
    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let items: Vec<Value> = match stmt.query_map(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())), full_comment_json) {
        Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
        Err(_) => Vec::new(),
    };
    ok_json(json!({ "items": items }))
}

pub async fn admin_comments_batch(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let parsed: BatchBody = serde_json::from_str(&body).unwrap_or_default();
    let ids = match parse_ids(&parsed.ids) {
        Ok(i) => i,
        Err(m) => return err_json(StatusCode::BAD_REQUEST, m),
    };
    let action = parsed.action.unwrap_or_default();
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let bind = || -> Vec<Box<dyn rusqlite::ToSql>> {
        ids.iter().map(|i| Box::new(*i) as Box<dyn rusqlite::ToSql>).collect()
    };
    match action.as_str() {
        "delete" => {
            let sql = format!("DELETE FROM Comment WHERE id IN ({placeholders})");
            let count = conn.execute(&sql, rusqlite::params_from_iter(bind().iter().map(|p| p.as_ref()))).unwrap_or(0);
            let detail = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
            let _ = conn.execute(
                "INSERT INTO AdminLog (action, detail, createdAt) VALUES ('batch_delete_comment', ?1, ?2)",
                rusqlite::params![detail, db::now_ms()],
            );
            ok_json(json!({ "ok": true, "count": count }))
        }
        "approve" | "reject" => {
            let new_status = if action == "approve" { "approved" } else { "rejected" };
            let sql = format!("UPDATE Comment SET status=?1 WHERE id IN ({placeholders})");
            let mut b: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(new_status.to_string())];
            for i in &ids {
                b.push(Box::new(*i));
            }
            let count = conn.execute(&sql, rusqlite::params_from_iter(b.iter().map(|p| p.as_ref()))).unwrap_or(0);
            let detail = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
            let _ = conn.execute(
                "INSERT INTO AdminLog (action, detail, createdAt) VALUES (?1, ?2, ?3)",
                rusqlite::params![format!("batch_{}_comment", action), detail, db::now_ms()],
            );
            ok_json(json!({ "ok": true, "count": count }))
        }
        _ => err_json(StatusCode::BAD_REQUEST, "未知操作"),
    }
}

pub async fn admin_comment_action(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: String,
) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let Ok(num_id) = id.parse::<i64>() else {
        return err_json(StatusCode::BAD_REQUEST, "无效 id");
    };
    let parsed: SingleActionBody = serde_json::from_str(&body).unwrap_or_default();
    let action = parsed.action.unwrap_or_default();
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    match action.as_str() {
        "approve" | "reject" => {
            let new_status = if action == "approve" { "approved" } else { "rejected" };
            let _ = conn.execute("UPDATE Comment SET status=?1 WHERE id=?2", rusqlite::params![new_status, num_id]);
            let _ = conn.execute(
                "INSERT INTO AdminLog (action, createdAt) VALUES (?1, ?2)",
                rusqlite::params![format!("{}_comment", action), db::now_ms()],
            );
            ok_json(json!({ "ok": true }))
        }
        "delete" => {
            let _ = conn.execute("DELETE FROM Comment WHERE id=?1", [num_id]);
            let _ = conn.execute(
                "INSERT INTO AdminLog (action, createdAt) VALUES ('delete_comment', ?1)",
                rusqlite::params![db::now_ms()],
            );
            ok_json(json!({ "ok": true }))
        }
        _ => err_json(StatusCode::BAD_REQUEST, "未知操作"),
    }
}

// ============ 词库 ============
pub async fn admin_words_list(State(state): State<crate::AppState>, headers: HeaderMap) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let mut stmt = match conn.prepare("SELECT word FROM SensitiveWord ORDER BY word ASC") {
        Ok(s) => s,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let items: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default();
    ok_json(json!({ "items": items }))
}

#[derive(serde::Deserialize, Default)]
pub struct WordBody {
    word: Option<String>,
}

pub async fn admin_words_add(State(state): State<crate::AppState>, headers: HeaderMap, body: String) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let parsed: WordBody = serde_json::from_str(&body).unwrap_or_default();
    let w = parsed.word.unwrap_or_default().trim().to_lowercase();
    if w.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "词不能为空");
    }
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let _ = conn.execute(
        "INSERT INTO SensitiveWord (word) VALUES (?1) ON CONFLICT(word) DO NOTHING",
        [&w],
    );
    crate::dfa::load_from_db(&conn, &state.dfa);
    ok_json(json!({ "ok": true }))
}

#[derive(serde::Deserialize)]
pub struct WordQuery {
    word: Option<String>,
}

pub async fn admin_words_delete(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Query(q): Query<WordQuery>,
) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let Some(word) = q.word else {
        return err_json(StatusCode::BAD_REQUEST, "word 必填");
    };
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let _ = conn.execute("DELETE FROM SensitiveWord WHERE word=?1", [&word]);
    crate::dfa::load_from_db(&conn, &state.dfa);
    ok_json(json!({ "ok": true }))
}

// ============ stats ============
pub async fn admin_stats(State(state): State<crate::AppState>, headers: HeaderMap) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let count = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> i64 {
        conn.query_row(sql, params, |r| r.get(0)).unwrap_or(0)
    };
    let now = chrono::Local::now();
    let start_of_today = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(now.timezone())
        .unwrap();
    let start_today_ms = start_of_today.timestamp_millis();
    let start7_ms = start_today_ms - 6 * 86400 * 1000;
    let start14 = (now.date_naive() - chrono::Duration::days(13)).and_hms_opt(0, 0, 0).unwrap();

    let totals = json!({
        "posts": count("SELECT COUNT(*) FROM Post", &[]),
        "pending": count("SELECT COUNT(*) FROM Post WHERE status='pending'", &[]),
        "approved": count("SELECT COUNT(*) FROM Post WHERE status='approved'", &[]),
        "rejected": count("SELECT COUNT(*) FROM Post WHERE status='rejected'", &[]),
        "comments": count("SELECT COUNT(*) FROM Comment", &[]),
        "pendingComments": count("SELECT COUNT(*) FROM Comment WHERE status='pending'", &[]),
        "likes": count("SELECT COUNT(*) FROM Like", &[]),
        "today": count("SELECT COUNT(*) FROM Post WHERE createdAt >= ?1", &[&start_today_ms]),
        "week": count("SELECT COUNT(*) FROM Post WHERE createdAt >= ?1", &[&start7_ms]),
    });

    // daily：最近 14 天（服务器本地时区）
    let mut daily: Vec<Value> = Vec::new();
    {
        let mut counts: HashMap<String, i64> = HashMap::new();
        let mut stmt = match conn.prepare("SELECT createdAt FROM Post WHERE createdAt >= ?1") {
            Ok(s) => s,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        let rows: Vec<i64> = stmt
            .query_map([start_today_ms - 13 * 86400 * 1000], |r| Ok(db::read_ms(r.get(0)?)))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default();
        for ms in rows {
            let d = chrono::DateTime::from_timestamp_millis(ms)
                .map(|dt| dt.with_timezone(&chrono::Local))
                .unwrap_or(now);
            let key = d.format("%Y-%m-%d").to_string();
            *counts.entry(key).or_default() += 1;
        }
        for i in 0..14 {
            let d = start14 + chrono::Duration::days(i);
            let key = d.format("%Y-%m-%d").to_string();
            daily.push(json!({ "date": key, "count": counts.get(&key).copied().unwrap_or(0) }));
        }
    }

    let sources: Vec<Value> = {
        let mut stmt = match conn.prepare("SELECT source, COUNT(*) FROM Post GROUP BY source") {
            Ok(s) => s,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        stmt.query_map([], |r| Ok(json!({ "name": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)? })))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    };
    let tags: Vec<Value> = {
        let mut stmt = match conn.prepare("SELECT tag, COUNT(*) FROM Post WHERE tag IS NOT NULL GROUP BY tag") {
            Ok(s) => s,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        stmt.query_map([], |r| {
            let tag: Option<String> = r.get(0)?;
            Ok(json!({ "name": tag.unwrap_or_else(|| "无".into()), "count": r.get::<_, i64>(1)? }))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    };
    let logs: Vec<Value> = {
        let mut stmt = match conn.prepare("SELECT id, action, postId, detail, createdAt FROM AdminLog ORDER BY createdAt DESC, id DESC LIMIT 10") {
            Ok(s) => s,
            Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
        };
        stmt.query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "action": r.get::<_, String>(1)?,
                "postId": r.get::<_, Option<i64>>(2)?,
                "detail": r.get::<_, Option<String>>(3)?,
                "createdAt": db::ms_to_json(db::read_ms(r.get(4)?)),
            }))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    };

    ok_json(json!({
        "totals": totals,
        "daily": daily,
        "sources": sources,
        "tags": tags,
        "logs": logs,
    }))
}

// ============ 公告 ============
pub async fn admin_announcements_list(State(state): State<crate::AppState>, headers: HeaderMap) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let mut stmt = match conn.prepare("SELECT id, content, active, createdAt FROM Announcement ORDER BY createdAt DESC, id DESC LIMIT 100") {
        Ok(s) => s,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    let items: Vec<Value> = stmt
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "content": r.get::<_, String>(1)?,
                "active": r.get::<_, i64>(2)? != 0,
                "createdAt": db::ms_to_json(db::read_ms(r.get(3)?)),
            }))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default();
    ok_json(json!({ "items": items }))
}

#[derive(serde::Deserialize, Default)]
pub struct AnnouncementBody {
    content: Option<String>,
}

pub async fn admin_announcement_create(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let parsed: AnnouncementBody = serde_json::from_str(&body).unwrap_or_default();
    let text = parsed.content.unwrap_or_default().trim().to_string();
    if text.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "内容不能为空");
    }
    if text.chars().count() > 200 {
        return err_json(StatusCode::BAD_REQUEST, "公告不能超过 200 字");
    }
    if let Some(word) = state.dfa.matched_word(&text) {
        return err_json(StatusCode::BAD_REQUEST, &format!("内容包含敏感词：{}", word));
    }
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    if conn
        .execute(
            "INSERT INTO Announcement (content, active, createdAt) VALUES (?1, 1, ?2)",
            rusqlite::params![text, db::now_ms()],
        )
        .is_err()
    {
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误");
    }
    let id = conn.last_insert_rowid();
    let detail: String = text.chars().take(50).collect();
    let _ = conn.execute(
        "INSERT INTO AdminLog (action, detail, createdAt) VALUES ('announcement.create', ?1, ?2)",
        rusqlite::params![detail, db::now_ms()],
    );
    ok_json(json!({
        "ok": true,
        "item": {
            "id": id,
            "content": text,
            "active": true,
            "createdAt": db::ms_to_json(db::now_ms()),
        }
    }))
}

pub async fn admin_announcement_action(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: String,
) -> Response {
    if !is_admin(&state, &headers) {
        return unauthorized();
    }
    let Ok(num_id) = id.parse::<i64>() else {
        return err_json(StatusCode::BAD_REQUEST, "无效 id");
    };
    let parsed: SingleActionBody = serde_json::from_str(&body).unwrap_or_default();
    let action = parsed.action.unwrap_or_default();
    let conn = match state.pool.get() {
        Ok(c) => c,
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "数据库错误"),
    };
    match action.as_str() {
        "toggle" => {
            let current: Option<i64> = conn
                .query_row("SELECT active FROM Announcement WHERE id=?1", [num_id], |r| r.get(0))
                .ok();
            let Some(active) = current else {
                return err_json(StatusCode::NOT_FOUND, "公告不存在");
            };
            let _ = conn.execute(
                "UPDATE Announcement SET active=?1 WHERE id=?2",
                rusqlite::params![if active != 0 { 0 } else { 1 }, num_id],
            );
            ok_json(json!({ "ok": true }))
        }
        "delete" => {
            let _ = conn.execute("DELETE FROM Announcement WHERE id=?1", [num_id]);
            ok_json(json!({ "ok": true }))
        }
        _ => err_json(StatusCode::BAD_REQUEST, "未知操作"),
    }
}

// ============ CORS（原版 proxy.ts：仅 /api/posts* 与 /api/uploads*） ============
pub fn cors_headers(headers: &mut axum::http::HeaderMap) {
    headers.insert("access-control-allow-origin", HeaderValue::from_static("*"));
    headers.insert("access-control-allow-methods", HeaderValue::from_static("GET, POST, OPTIONS"));
    headers.insert(
        "access-control-allow-headers",
        HeaderValue::from_static("Content-Type, x-visitor-id"),
    );
    headers.insert("access-control-max-age", HeaderValue::from_static("86400"));
}

async fn cors_preflight() -> Response {
    let mut resp = StatusCode::NO_CONTENT.into_response();
    cors_headers(resp.headers_mut());
    resp
}

/// 给公开接口响应补 CORS 头
async fn with_cors(fut: impl std::future::Future<Output = Response>) -> Response {
    let mut resp = fut.await;
    cors_headers(resp.headers_mut());
    resp
}

// ============ 静态页面 ============
async fn static_index() -> Response {
    serve_static("index.html").await
}

async fn static_submit() -> Response {
    serve_static("submit.html").await
}

async fn static_notifications() -> Response {
    serve_static("notifications.html").await
}

async fn static_mine() -> Response {
    serve_static("mine.html").await
}

async fn static_admin() -> Response {
    serve_static("admin.html").await
}

async fn static_admin_login() -> Response {
    serve_static("admin-login.html").await
}

async fn serve_static(name: &str) -> Response {
    match std::fs::read(format!("public/{}", name)) {
        Ok(bytes) => {
            let mime = match name.rsplit('.').next() {
                Some("html") => "text/html; charset=utf-8",
                Some("css") => "text/css; charset=utf-8",
                Some("js") => "application/javascript; charset=utf-8",
                Some("svg") => "image/svg+xml",
                Some("png") => "image/png",
                Some("ico") => "image/x-icon",
                _ => "application/octet-stream",
            };
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, mime)],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn post_page(Path(id): Path<String>) -> Response {
    if !id.chars().all(|c| c.is_ascii_digit()) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    serve_static("post.html").await
}

// ============ 路由表 ============
/// 直连（无反代在前）时，把对端 IP 填进 x-real-ip，限流才能按真实 IP 分桶；
/// 已有代理注入的头时不覆盖（与原版信任可信代理的语义一致）。
/// 修复：原实现只认代理头，裸跑时所有访客共用 "unknown" 一个限流桶（3 次/10 分钟全局）。
async fn fill_real_ip(mut req: axum::extract::Request, next: Next) -> Response {
    // 两个代理头都没有时才用对端 IP 补：若已在 Caddy 等反代之后，
    // 对端是 127.0.0.1，真实 IP 在 x-forwarded-for 里，不能覆盖它。
    if req.headers().get("x-real-ip").is_none() && req.headers().get("x-forwarded-for").is_none() {
        if let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
            if let Ok(v) = addr.ip().to_string().parse::<HeaderValue>() {
                req.headers_mut().insert("x-real-ip", v);
            }
        }
    }
    next.run(req).await
}

pub fn build_router(state: crate::AppState) -> Router {
    use axum::routing::options;
    Router::new()
        // 公开 posts
        .route("/api/posts", get(posts_list_cors).post(posts_create))
        .route("/api/posts/mine", get(posts_mine))
        .route("/api/posts/{id}", get(post_detail))
        .route("/api/posts/{id}/like", post(post_like))
        .route("/api/posts/{id}/comments", post(comment_create))
        .route("/api/comments/{id}", delete(comment_delete))
        .route("/api/comments/{id}/like", post(comment_like))
        // 通知
        .route("/api/notifications", get(notifications_list).post(notifications_mark_read))
        .route("/api/notifications/stream", get(notifications_stream))
        // push
        .route("/api/push/subscribe", get(push_get_key).post(push_subscribe).delete(push_unsubscribe))
        // uploads
        .route("/api/uploads/{name}", get(uploads_get))
        .route("/api/uploads/", options(cors_preflight))
        // wechat
        .route("/api/wechat", get(wechat_verify).post(wechat_message))
        // admin
        .route("/api/admin/auth", post(admin_login).delete(admin_logout).get(admin_check))
        .route("/api/admin/posts", get(admin_posts_list).post(admin_posts_batch))
        .route("/api/admin/posts/{id}", post(admin_post_action))
        .route("/api/admin/comments", get(admin_comments_list).post(admin_comments_batch))
        .route("/api/admin/comments/{id}", post(admin_comment_action))
        .route("/api/admin/words", get(admin_words_list).post(admin_words_add).delete(admin_words_delete))
        .route("/api/admin/stats", get(admin_stats))
        .route("/api/admin/announcements", get(admin_announcements_list).post(admin_announcement_create))
        .route("/api/admin/announcements/{id}", post(admin_announcement_action))
        // CORS preflight
        .route("/api/posts", options(cors_preflight))
        .route("/api/posts/mine", options(cors_preflight))
        .route("/api/posts/{id}/like", options(cors_preflight))
        .route("/api/posts/{id}/comments", options(cors_preflight))
        .route("/api/posts/{id}", options(cors_preflight))
        .route("/api/uploads/{name}", options(cors_preflight))
        // 页面
        .route("/", get(static_index))
        .route("/index.html", get(static_index))
        .route("/submit", get(static_submit))
        .route("/post/{id}", get(post_page))
        .route("/mine", get(static_mine))
        .route("/notifications", get(static_notifications))
        .route("/admin", get(static_admin))
        .route("/admin/login", get(static_admin_login))
        .route("/sw.js", get(|| async { serve_static("sw.js").await }))
        .route("/app.css", get(|| async { serve_static("app.css").await }))
        .route("/app.js", get(|| async { serve_static("app.js").await }))
        .route("/admin.js", get(|| async { serve_static("admin.js").await }))
        .fallback(get(fallback_get))
        .layer(middleware::from_fn(fill_real_ip))
        .with_state(state)
}

async fn posts_list_cors(state: State<crate::AppState>, headers: HeaderMap, q: Query<PostsQuery>) -> Response {
    with_cors(posts_list(state, headers, q)).await
}

async fn fallback_get(req: axum::extract::Request) -> Response {
    let path = req.uri().path();
    // 静态资源兜底（如 /favicon.ico 等 public/ 下的文件）
    let clean = path.trim_start_matches('/');
    if !clean.is_empty() && !clean.contains("..") {
        if let Ok(bytes) = std::fs::read(format!("public/{}", clean)) {
            let mime = match clean.rsplit('.').next() {
                Some("css") => "text/css; charset=utf-8",
                Some("js") => "application/javascript; charset=utf-8",
                Some("svg") => "image/svg+xml",
                Some("png") => "image/png",
                Some("ico") => "image/x-icon",
                Some("html") => "text/html; charset=utf-8",
                _ => "application/octet-stream",
            };
            return (StatusCode::OK, [(header::CONTENT_TYPE, mime)], bytes).into_response();
        }
    }
    (StatusCode::NOT_FOUND, "not found").into_response()
}
