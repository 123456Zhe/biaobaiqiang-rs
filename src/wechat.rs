// 微信公众号：sign.ts / xml.ts / handlers.ts 的 Rust 移植。
// GET 验签 sha1(sort(token,timestamp,nonce))；POST 解析 XML → 被动回复。
// 消息去重（MsgId 10 分钟窗口）；微信投稿先落库 pending，AI 审核异步执行。
use crate::ai::{self, Verdict};
use crate::config::Config;
use crate::db::Pool;
use crate::notifications::{create_notification, truncate, NewNotification};
use crate::push::PushState;
use serde_json::json;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub fn check_signature(token: &str, signature: &str, timestamp: &str, nonce: &str) -> bool {
    let mut arr = vec![token, timestamp, nonce];
    arr.sort();
    let mut h = Sha1::new();
    h.update(arr.join(""));
    let digest = h.finalize();
    crate::auth::hex(&digest) == signature.to_lowercase()
}

pub struct IncomingMessage {
    pub to_user_name: String,
    pub from_user_name: String,
    #[allow(dead_code)]
    pub create_time: String,
    pub msg_type: String,
    pub content: Option<String>,
    pub msg_id: Option<String>,
    pub event: Option<String>,
    #[allow(dead_code)]
    pub event_key: Option<String>,
}

/// 极简 XML 解析（微信消息为单层 <xml><Tag>value</tag>...</xml>，无嵌套）。
pub fn parse_incoming_xml(xml: &str) -> Option<IncomingMessage> {
    let mut map: HashMap<String, String> = HashMap::new();
    let mut rest = xml.trim();
    // 定位 <xml> 根
    let start = rest.find('<')?;
    let end = rest.find('>')?;
    let root_tag = rest[start + 1..end].trim();
    if root_tag != "xml" {
        // 容错：不是 xml 根则尝试直接扫描标签对
    }
    rest = &rest[end + 1..];
    while let Some(lt) = rest.find('<') {
        let gt = rest.find('>')?;
        let tag = rest[lt + 1..gt].trim().to_string();
        if tag.starts_with('/') || tag.starts_with('?') {
            rest = &rest[gt + 1..];
            continue;
        }
        let close = format!("</{}>", tag);
        if let Some(close_pos) = rest[gt + 1..].find(&close) {
            let value = rest[gt + 1..gt + 1 + close_pos].to_string();
            map.insert(xml_unescape_tag(&tag), xml_unescape(&value));
            rest = &rest[gt + 1 + close_pos + close.len()..];
        } else {
            rest = &rest[gt + 1..];
        }
    }
    if map.is_empty() {
        return None;
    }
    Some(IncomingMessage {
        to_user_name: map.get("ToUserName").cloned().unwrap_or_default(),
        from_user_name: map.get("FromUserName").cloned().unwrap_or_default(),
        create_time: map.get("CreateTime").cloned().unwrap_or_default(),
        msg_type: map.get("MsgType").cloned().unwrap_or_default(),
        content: map.get("Content").cloned(),
        msg_id: map.get("MsgId").cloned(),
        event: map.get("Event").cloned(),
        event_key: map.get("EventKey").cloned(),
    })
}

fn xml_unescape_tag(s: &str) -> String {
    s.to_string()
}

fn xml_unescape(s: &str) -> String {
    // 先剥 CDATA 包裹（微信消息值为 <![CDATA[...]]> 形式）
    let v = s.trim();
    let stripped = if let Some(inner) = v.strip_prefix("<![CDATA[") {
        inner.strip_suffix("]]>").unwrap_or(inner).to_string()
    } else {
        v.to_string()
    };
    stripped
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn build_text_reply(to_user: &str, from_user: &str, content: &str) -> String {
    // 与原版 fast-xml-builder 一致：CDATA 包裹，内容不做实体转义（含 ]]> 时按原版行为分段）
    let safe = |v: &str| v.replace("]]>", "]]]]><![CDATA[>");
    format!(
        "<xml><ToUserName><![CDATA[{}]]></ToUserName><FromUserName><![CDATA[{}]]></FromUserName><CreateTime>{}</CreateTime><MsgType><![CDATA[text]]></MsgType><Content><![CDATA[{}]]></Content></xml>",
        safe(to_user),
        safe(from_user),
        chrono::Utc::now().timestamp(),
        safe(content)
    )
}

pub const EMPTY_SUCCESS: &str = "success";

// ===== 消息去重（5 秒重试保护，10 分钟窗口） =====
pub struct Dedupe {
    pub seen: Mutex<HashMap<String, i64>>,
}
const DEDUPE_WINDOW_MS: i64 = 10 * 60 * 1000;

impl Dedupe {
    fn new() -> Self {
        Dedupe { seen: Mutex::new(HashMap::new()) }
    }
    fn is_duplicate(&self, msg_id: Option<&String>) -> bool {
        let Some(id) = msg_id else { return false };
        let now = chrono::Utc::now().timestamp_millis();
        let mut seen = self.seen.lock().unwrap();
        if let Some(last) = seen.get(id) {
            if now - last < DEDUPE_WINDOW_MS {
                return true;
            }
        }
        seen.insert(id.clone(), now);
        if seen.len() > 1000 {
            seen.retain(|_, t| now - *t < DEDUPE_WINDOW_MS);
        }
        false
    }
}

pub struct WechatState {
    pub dedupe: Dedupe,
}

impl WechatState {
    pub fn new() -> Self {
        WechatState { dedupe: Dedupe::new() }
    }
}

const SITE_FALLBACK: &str = "https://qiang.zhezhe.online/";

fn site(cfg: &Config) -> String {
    if cfg.public_site_url.is_empty() {
        SITE_FALLBACK.to_string()
    } else {
        cfg.public_site_url.clone()
    }
}

fn welcome(cfg: &Config) -> String {
    let site = {
        let s = &cfg.public_site_url;
        if s.is_empty() { "（请在公众号菜单点「逛一逛」）".to_string() } else { s.clone() }
    };
    format!(
        "欢迎来到珠市外国语表白墙 🕊\n这里是校园表白墙，匿名的或署名的，都可以。\n\n· 直接发消息：视为投稿\n· 投稿先 AI 审核：通过即上墙，存疑/异常转人工审核\n· 回复「我的」：查看投稿进度\n· 回复「墙」：看最新留言\n· 回复「网站/网址/网页/地址」：获取网站链接\n· 浏览更多：{}",
        site
    )
}

const HELP: &str = "白墙使用说明\n· 直接发文字：投稿（最多 1000 字）\n· 审核：AI 先审，通过即上墙，存疑/异常转人工\n· 回复「我的」：查投稿进度\n· 回复「墙」：看最近 3 条\n· 回复「网站/网址/网页/地址」：获取网站链接\n· 上限 1000 字，太多会被截断\n· 收到后先人工审核，通过后展示";

const SENSITIVE_REPLY: &str = "内容包含敏感词，未能提交。如有疑问请联系管理员。";
const TOO_LONG_REPLY: &str = "内容超出 1000 字，请精简后再发。";
const EMPTY_REPLY: &str = "请说点什么。";

/// handleMessage：返回 Some(回复内容) 或 None（回 success）。
pub async fn handle_message(
    state: &WechatState,
    cfg: Arc<Config>,
    pool: Pool,
    push: Arc<PushState>,
    dfa: Arc<crate::dfa::Dfa>,
    msg: &IncomingMessage,
) -> Option<String> {
    if msg.msg_type == "event" && msg.event.as_deref() == Some("subscribe") {
        return Some(welcome(&cfg));
    }
    if msg.msg_type == "event" && msg.event.as_deref() == Some("unsubscribe") {
        return None;
    }
    if msg.msg_type == "text" {
        if state.dedupe.is_duplicate(msg.msg_id.as_ref()) {
            return None;
        }
        let text = msg.content.clone().unwrap_or_default().trim().to_string();
        if text.is_empty() {
            return Some(EMPTY_REPLY.into());
        }
        let lower = text.to_lowercase();
        if lower == "帮助" || lower == "help" || lower == "?" || lower == "？" {
            return Some(HELP.into());
        }
        if lower == "我的" || lower == "进度" {
            return Some(list_my_posts(&pool, &msg.from_user_name));
        }
        if lower == "墙" || lower == "看" || lower == "最新" || lower == "看看" {
            return Some(list_latest(&cfg, &pool));
        }
        if lower == "网站" || lower == "网址" || lower == "网页" || lower == "地址" {
            return Some(format!("白墙网站：\n{}", site(&cfg)));
        }
        return Some(submit_post(cfg, pool, push, dfa, &msg.from_user_name, &text).await);
    }
    Some("暂时只支持文字消息哦。直接发送文字即可投稿。".into())
}

fn list_my_posts(pool: &Pool, open_id: &str) -> String {
    let conn = match pool.get() {
        Ok(c) => c,
        Err(_) => return "服务器打了个盹，请稍后再试。".into(),
    };
    let mut stmt = match conn.prepare(
        "SELECT content, status, wechatNo, id FROM Post WHERE openId = ?1 ORDER BY createdAt DESC, id DESC LIMIT 5",
    ) {
        Ok(s) => s,
        Err(_) => return "服务器打了个盹，请稍后再试。".into(),
    };
    let rows: Vec<(String, String, Option<i64>, i64)> = stmt
        .query_map([open_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default();
    if rows.is_empty() {
        return "你还没有投稿过。直接发消息即可。".into();
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|(content, status, wechat_no, id)| {
            let no = wechat_no.unwrap_or(*id);
            let mut preview: String = content.chars().take(14).collect();
            if content.chars().count() > 14 {
                preview.push('…');
            }
            let status_text = match status.as_str() {
                "approved" => "已上墙",
                "rejected" => "未通过",
                _ => "审核中",
            };
            format!("#{} {} — {}", no, status_text, preview)
        })
        .collect();
    format!("最近的投稿：\n{}", lines.join("\n"))
}

fn list_latest(cfg: &Config, pool: &Pool) -> String {
    let conn = match pool.get() {
        Ok(c) => c,
        Err(_) => return "服务器打了个盹，请稍后再试。".into(),
    };
    let mut stmt = match conn.prepare(
        "SELECT content, wechatNo, id FROM Post WHERE status='approved' ORDER BY createdAt DESC, id DESC LIMIT 3",
    ) {
        Ok(s) => s,
        Err(_) => return "服务器打了个盹，请稍后再试。".into(),
    };
    let rows: Vec<(String, Option<i64>, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default();
    if rows.is_empty() {
        return format!("墙上还很安静。\n{}", site(cfg));
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|(content, wechat_no, id)| {
            let no = wechat_no.unwrap_or(*id);
            let mut preview: String = content.chars().take(24).collect();
            if content.chars().count() > 24 {
                preview.push('…');
            }
            format!("#{} {}", no, preview)
        })
        .collect();
    format!("墙上最新 3 条：\n{}\n{}", lines.join("\n"), site(cfg))
}

async fn submit_post(
    cfg: Arc<Config>,
    pool: Pool,
    push: Arc<PushState>,
    dfa: Arc<crate::dfa::Dfa>,
    open_id: &str,
    text: &str,
) -> String {
    if text.chars().count() > 1000 {
        return TOO_LONG_REPLY.into();
    }
    if dfa.matched_word(text).is_some() {
        return SENSITIVE_REPLY.into();
    }
    let post_id = {
        let conn = match pool.get() {
            Ok(c) => c,
            Err(_) => return "服务器打了个盹，请稍后再试。".into(),
        };
        // wechatNo = max+1；先落库 pending，AI 异步审核
        let max: Option<i64> = conn
            .query_row(
                "SELECT MAX(wechatNo) FROM Post WHERE wechatNo IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        let next_no = max.unwrap_or(0) + 1;
        if let Err(e) = conn.execute(
            "INSERT INTO Post (content, images, status, source, openId, wechatNo, likeCount, pinned, createdAt) VALUES (?1,'[]','pending','wechat',?2,?3,0,0,?4)",
            rusqlite::params![text, open_id, next_no, crate::db::now_ms()],
        ) {
            eprintln!("wechat submit insert error: {e}");
            return "服务器打了个盹，请稍后再试。".into();
        }
        let id = conn.last_insert_rowid();
        let _ = create_notification(
            &pool,
            &push,
            NewNotification {
                audience: "admin",
                visitor_id: None,
                ntype: "pending",
                post_id: Some(id),
                title: &format!("有新投稿等待审核（微信 #{next_no}）"),
                body: Some(&truncate(text, 60)),
            },
        )
        .await;
        (id, next_no)
    };
    // 异步 AI 审核（不阻塞微信 5 秒回复窗口）
    let cfg2 = cfg.clone();
    let pool2 = pool.clone();
    let text2 = text.to_string();
    let post_id2 = post_id.0;
    tokio::spawn(async move {
        let r = ai::moderate_text(cfg2.clone(), text2).await;
        if let Ok(conn) = pool2.get() {
            match r.verdict {
                Verdict::Rejected => {
                    let _ = conn.execute(
                        "UPDATE Post SET status='rejected', aiVerdict=?1, aiReason=?2 WHERE id=?3",
                        rusqlite::params![r.verdict.as_str(), r.reason, post_id2],
                    );
                }
                v => {
                    let status = if v == Verdict::Approved { "approved" } else { "pending" };
                    let _ = conn.execute(
                        "UPDATE Post SET status=?1, aiVerdict=?2, aiReason=?3 WHERE id=?4",
                        rusqlite::params![status, r.verdict.as_str(), r.reason, post_id2],
                    );
                }
            }
        }
    });
    format!(
        "已收到投稿，编号 #{} 🕊\nAI 审核中，通过后自动上墙。\n回复「我的」查进度。",
        post_id.1
    )
}

// 供 json 宏引用，避免 unused 警告
#[allow(dead_code)]
fn unused(_: serde_json::Value) {
    let _ = json!({});
}
