// 通知：notifications.ts 的 Rust 移植。创建通知后触发 Web Push（失败不影响主流程）。
use crate::db::Pool;
use crate::push::PushState;
use serde_json::{json, Value};

pub struct NotificationRow {
    pub id: i64,
    #[allow(dead_code)]
    pub audience: String,
    #[allow(dead_code)]
    pub visitor_id: Option<String>,
    pub ntype: String,
    pub post_id: Option<i64>,
    pub title: String,
    pub body: Option<String>,
    pub read: bool,
    pub created_ms: i64,
}

pub fn row_to_dto(n: &NotificationRow) -> Value {
    json!({
        "id": n.id,
        "type": n.ntype,
        "postId": n.post_id,
        "title": n.title,
        "body": n.body,
        "read": n.read,
        "createdAt": crate::db::ms_to_json(n.created_ms),
    })
}

/// listNotifications：take+1 探测 hasMore，cursor 分页（cursor id 之后 skip 1），createdAt desc。
pub fn list_notifications(
    conn: &rusqlite::Connection,
    audience: &str,
    visitor_id: Option<&str>,
    take: i64,
    cursor: Option<i64>,
) -> Vec<NotificationRow> {
    let mut sql = String::from(
        "SELECT id, audience, visitorId, type, postId, title, body, read, createdAt FROM Notification WHERE audience = ?1",
    );
    if audience == "visitor" {
        sql.push_str(" AND visitorId = ?2");
    }
    if cursor.is_some() {
        sql.push_str(if audience == "visitor" { " AND id > ?3" } else { " AND id > ?2" });
    }
    sql.push_str(" ORDER BY createdAt DESC, id DESC LIMIT ?");// 排序 tie-break 保证分页稳定
    let take_param = if cursor.is_some() && audience == "visitor" { 4 } else if cursor.is_some() { 3 } else if audience == "visitor" { 3 } else { 2 };
    let _ = take_param;
    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    // 参数按位置手工绑定
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(audience.to_string())];
    if audience == "visitor" {
        params.push(Box::new(visitor_id.map(|s| s.to_string())));
    }
    if let Some(c) = cursor {
        params.push(Box::new(c));
    }
    params.push(Box::new(take + 1));
    let iter = stmt.query_map(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())), |r| {
        Ok(NotificationRow {
            id: r.get(0)?,
            audience: r.get(1)?,
            visitor_id: r.get(2)?,
            ntype: r.get(3)?,
            post_id: r.get(4)?,
            title: r.get(5)?,
            body: r.get(6)?,
            read: r.get::<_, i64>(7)? != 0,
            created_ms: crate::db::read_ms(r.get(8)?),
        })
    });
    match iter {
        Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
        Err(_) => Vec::new(),
    }
}

pub fn unread_count(conn: &rusqlite::Connection, audience: &str, visitor_id: Option<&str>) -> i64 {
    if audience == "admin" {
        conn.query_row(
            "SELECT COUNT(*) FROM Notification WHERE audience='admin' AND read=0",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0)
    } else {
        conn.query_row(
            "SELECT COUNT(*) FROM Notification WHERE audience='visitor' AND visitorId=?1 AND read=0",
            [visitor_id.unwrap_or_default()],
            |r| r.get(0),
        )
        .unwrap_or(0)
    }
}

pub fn mark_read(
    conn: &rusqlite::Connection,
    audience: &str,
    visitor_id: Option<&str>,
    id: Option<i64>,
    all: bool,
) {
    if audience == "admin" {
        if all {
            let _ = conn.execute("UPDATE Notification SET read=1 WHERE audience='admin'", []);
        } else if let Some(id) = id {
            let _ = conn.execute(
                "UPDATE Notification SET read=1 WHERE audience='admin' AND id=?1",
                [id],
            );
        }
    } else {
        let vid = visitor_id.unwrap_or_default();
        if all {
            let _ = conn.execute(
                "UPDATE Notification SET read=1 WHERE audience='visitor' AND visitorId=?1",
                [vid],
            );
        } else if let Some(id) = id {
            let _ = conn.execute(
                "UPDATE Notification SET read=1 WHERE audience='visitor' AND visitorId=?1 AND id=?2",
                rusqlite::params![vid, id],
            );
        }
    }
}

pub struct NewNotification<'a> {
    pub audience: &'a str,
    pub visitor_id: Option<&'a str>,
    pub ntype: &'a str,
    pub post_id: Option<i64>,
    pub title: &'a str,
    pub body: Option<&'a str>,
}

/// createNotification：落库 + 触发 Web Push（失败不影响主流程）。
pub async fn create_notification(
    pool: &Pool,
    push: &PushState,
    data: NewNotification<'_>,
) -> Option<i64> {
    let id = {
        let Ok(conn) = pool.get() else { return None };
        let r = conn.execute(
            "INSERT INTO Notification (audience, visitorId, type, postId, title, body, read, createdAt) VALUES (?1,?2,?3,?4,?5,?6,0,?7)",
            rusqlite::params![
                data.audience,
                data.visitor_id,
                data.ntype,
                data.post_id,
                data.title,
                data.body,
                crate::db::now_ms()
            ],
        );
        r.ok().map(|_| conn.last_insert_rowid())
    }?;

    let url = if data.ntype == "approved" && data.post_id.is_some() {
        format!("/post/{}", data.post_id.unwrap())
    } else if data.audience == "admin" {
        "/admin".to_string()
    } else {
        "/notifications".to_string()
    };
    let payload = json!({
        "title": data.title,
        "body": data.body,
        "url": url,
        "tag": format!("bbq-{}", id),
    });
    push_to_quiet(push, pool, data.audience, data.visitor_id, &payload).await;
    Some(id)
}

async fn push_to_quiet(push: &PushState, pool: &Pool, audience: &str, visitor_id: Option<&str>, payload: &Value) {
    crate::push::push_to(push, pool, audience, visitor_id, payload).await;
}

pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        let t: String = s.chars().take(n).collect();
        format!("{}…", t)
    } else {
        s.to_string()
    }
}
