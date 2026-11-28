// 公开字段白名单：post-dto.ts 的 Rust 移植。公开接口绝不返回
// openId / visitorId / wechatNo / source / aiVerdict / aiReason / status。
use serde_json::{json, Value};

pub struct PostRow {
    pub id: i64,
    pub content: String,
    pub author: Option<String>,
    pub target: Option<String>,
    pub tag: Option<String>,
    pub images: String,
    pub like_count: i64,
    pub pinned: bool,
    pub created_ms: i64,
}

pub fn safe_json_array(s: &str) -> Vec<String> {
    serde_json::from_str::<Vec<Value>>(s)
        .map(|v| {
            v.into_iter()
                .filter(|x| x.is_string())
                .map(|x| x.as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

pub fn to_public_post(p: &PostRow, liked: bool) -> Value {
    json!({
        "id": p.id,
        "content": p.content,
        "author": p.author,
        "target": p.target,
        "tag": p.tag,
        "images": p.images,
        "likeCount": p.like_count,
        "pinned": p.pinned,
        "createdAt": super::db::ms_to_json(p.created_ms),
        "imageList": safe_json_array(&p.images),
        "liked": liked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dto_does_not_leak_internal_fields() {
        let p = PostRow {
            id: 1,
            content: "hello".into(),
            author: Some("a".into()),
            target: None,
            tag: Some("表白".into()),
            images: r#"["/api/uploads/x.jpg"]"#.into(),
            like_count: 3,
            pinned: false,
            created_ms: 1795857387538,
        };
        let v = to_public_post(&p, true);
        let s = v.to_string();
        // 白名单字段在
        for key in ["id", "content", "author", "target", "tag", "images", "likeCount", "pinned", "createdAt", "imageList", "liked"] {
            assert!(v.get(key).is_some(), "missing {key}");
        }
        // 内部字段绝不出现
        for leak in ["openId", "visitorId", "wechatNo", "source", "aiVerdict", "aiReason", "status"] {
            assert!(v.get(leak).is_none(), "leaked {leak}");
            assert!(!s.contains(leak), "string leaked {leak}");
        }
        assert_eq!(v["imageList"][0], "/api/uploads/x.jpg");
        // 1795857387538 ms = 2026-11-28T09:16:27.538Z
        assert_eq!(v["createdAt"], "2026-11-28T09:16:27.538Z");
    }

    #[test]
    fn safe_json_array_tolerates_garbage() {
        assert!(safe_json_array("not json").is_empty());
        assert!(safe_json_array(r#"["a",1,"b"]"#) == vec!["a".to_string(), "b".to_string()]);
    }
}
