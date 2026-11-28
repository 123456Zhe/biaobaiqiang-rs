// Backblaze B2 原生 API 客户端，与原版 src/lib/b2.ts 等价实现。
// 说明（同原版）：B2 的 S3 兼容端点在本服务器上 IPv6 路由不可达，
// 因此统一走 B2 原生 API 上传/删除；下载经 B2_PUBLIC_BASE（Cloudflare 分发）对外。
use crate::config::Config;
use base64::Engine;
use sha1::{Digest, Sha1};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

struct AuthCache {
    token: String,
    api_url: String,
    account_id: String,
    exp_ms: i64,
    bucket_id: Option<String>,
}

fn cache() -> &'static tokio::sync::Mutex<Option<AuthCache>> {
    static C: OnceLock<tokio::sync::Mutex<Option<AuthCache>>> = OnceLock::new();
    C.get_or_init(|| tokio::sync::Mutex::new(None))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn configured(cfg: &Config) -> bool {
    !cfg.b2_key_id.is_empty()
        && !cfg.b2_app_key.is_empty()
        && !cfg.b2_bucket.is_empty()
        && !cfg.b2_public_base.is_empty()
}

/// 由对外 URL 反推对象 key（URL 须以 PUBLIC_BASE + "/" 开头）；非 B2 地址返回 None。
pub fn key_from_url(cfg: &Config, url: &str) -> Option<String> {
    if cfg.b2_public_base.is_empty() {
        return None;
    }
    url.strip_prefix(&format!("{}/", cfg.b2_public_base))
        .filter(|k| !k.is_empty())
        .map(|k| k.to_string())
}

/// 拿（必要时刷新）授权并解析 bucketId，返回 (api_url, token, bucket_id)。
async fn session(
    cfg: &Config,
    client: &reqwest::Client,
) -> Result<(String, String, String), String> {
    {
        let guard = cache().lock().await;
        if let Some(a) = guard.as_ref() {
            if a.exp_ms > now_ms() {
                if let Some(b) = &a.bucket_id {
                    return Ok((a.api_url.clone(), a.token.clone(), b.clone()));
                }
            }
        }
    }

    // 授权（缓存 12h；token 本身 24h 有效）
    let (token, api_url, account_id) = {
        let guard = cache().lock().await;
        match guard.as_ref() {
            Some(a) if a.exp_ms > now_ms() => {
                (a.token.clone(), a.api_url.clone(), a.account_id.clone())
            }
            _ => {
                drop(guard);
                let basic = base64::engine::general_purpose::STANDARD
                    .encode(format!("{}:{}", cfg.b2_key_id, cfg.b2_app_key));
                let res = client
                    .get("https://api.backblazeb2.com/b2api/v3/b2_authorize_account")
                    .header("Authorization", format!("Basic {}", basic))
                    .send()
                    .await
                    .map_err(|e| format!("B2 授权失败：{}", e))?;
                if !res.status().is_success() {
                    return Err(format!("B2 授权失败：{}", res.status()));
                }
                let j: serde_json::Value =
                    res.json().await.map_err(|_| "B2 授权响应解析失败".to_string())?;
                let token = j["authorizationToken"].as_str().unwrap_or_default().to_string();
                let account_id = j["accountId"].as_str().unwrap_or_default().to_string();
                let api_url = j["apiInfo"]["storageApi"]["apiUrl"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if token.is_empty() || api_url.is_empty() {
                    return Err("B2 授权响应缺少字段".into());
                }
                let mut guard = cache().lock().await;
                *guard = Some(AuthCache {
                    token: token.clone(),
                    api_url: api_url.clone(),
                    account_id: account_id.clone(),
                    exp_ms: now_ms() + 12 * 3600_000,
                    bucket_id: None,
                });
                (token, api_url, account_id)
            }
        }
    };

    // 解析 bucketId
    let res = client
        .get(format!("{}/b2api/v3/b2_list_buckets", api_url))
        .query(&[("accountId", &account_id)])
        .header("Authorization", &token)
        .send()
        .await
        .map_err(|e| format!("B2 列桶失败：{}", e))?;
    if !res.status().is_success() {
        return Err(format!("B2 列桶失败：{}", res.status()));
    }
    let j: serde_json::Value = res.json().await.map_err(|_| "B2 列桶响应解析失败".to_string())?;
    let bucket_id = j["buckets"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|b| b["bucketName"].as_str() == Some(cfg.b2_bucket.as_str()))
        })
        .and_then(|b| b["bucketId"].as_str().map(|s| s.to_string()))
        .ok_or_else(|| format!("B2 找不到 bucket：{}", cfg.b2_bucket))?;
    {
        let mut guard = cache().lock().await;
        if let Some(a) = guard.as_mut() {
            a.bucket_id = Some(bucket_id.clone());
        }
    }
    Ok((api_url, token, bucket_id))
}

/// B2 要求 header 中文件名按段 URL 编码（保留 / 作为层级分隔），与 encodeURIComponent 等价。
fn encode_key(key: &str) -> String {
    use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
    const SET: &AsciiSet = &CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'#')
        .add(b'$')
        .add(b'%')
        .add(b'&')
        .add(b'+')
        .add(b',')
        .add(b':')
        .add(b';')
        .add(b'<')
        .add(b'=')
        .add(b'>')
        .add(b'?')
        .add(b'@')
        .add(b'[')
        .add(b'\\')
        .add(b']')
        .add(b'^')
        .add(b'`')
        .add(b'{')
        .add(b'|')
        .add(b'}');
    key.split('/')
        .map(|seg| utf8_percent_encode(seg, SET).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

/// 上传一个文件到 B2，返回对外分发 URL。
pub async fn upload(cfg: &Config, bytes: &[u8], name: &str, mime: &str) -> Result<String, String> {
    let client = reqwest::Client::new();
    let (api_url, token, bucket_id) = session(cfg, &client).await?;
    let key = format!("{}{}", cfg.b2_prefix, name);

    let res = client
        .get(format!("{}/b2api/v3/b2_get_upload_url", api_url))
        .query(&[("bucketId", &bucket_id)])
        .header("Authorization", &token)
        .send()
        .await
        .map_err(|e| format!("B2 获取上传地址失败：{}", e))?;
    if !res.status().is_success() {
        return Err(format!("B2 获取上传地址失败：{}", res.status()));
    }
    let up: serde_json::Value =
        res.json().await.map_err(|_| "B2 上传地址响应解析失败".to_string())?;
    let upload_url = up["uploadUrl"].as_str().unwrap_or_default().to_string();
    let up_token = up["authorizationToken"].as_str().unwrap_or_default().to_string();
    if upload_url.is_empty() || up_token.is_empty() {
        return Err("B2 上传地址响应缺少字段".into());
    }

    let mut hasher = Sha1::new();
    hasher.update(bytes);
    let sha1 = crate::auth::hex(&hasher.finalize());
    let res = client
        .post(&upload_url)
        .header("Authorization", &up_token)
        .header("X-Bz-File-Name", encode_key(&key))
        .header("Content-Type", mime)
        .header("X-Bz-Content-Sha1", sha1)
        .body(bytes.to_vec())
        .send()
        .await
        .map_err(|e| format!("B2 上传失败：{}", e))?;
    if !res.status().is_success() {
        let status = res.status();
        let detail = res.text().await.unwrap_or_default();
        return Err(format!("B2 上传失败：{} {}", status, detail.chars().take(200).collect::<String>()));
    }
    Ok(format!("{}/{}", cfg.b2_public_base, key))
}

/// 按对象 key 删除 B2 文件（先查 fileId 再删）；尽力而为，失败静默（与原版一致）。
pub async fn delete_by_key(cfg: &Config, key: &str) {
    let client = reqwest::Client::new();
    let Ok((api_url, token, bucket_id)) = session(cfg, &client).await else {
        return;
    };
    let res = client
        .get(format!("{}/b2api/v3/b2_list_file_names", api_url))
        .query(&[
            ("bucketId", bucket_id.as_str()),
            ("prefix", key),
            ("startFileName", key),
            ("maxFileCount", "1"),
        ])
        .header("Authorization", &token)
        .send()
        .await;
    let Ok(res) = res else { return };
    if !res.status().is_success() {
        return;
    }
    let Ok(j) = res.json::<serde_json::Value>().await else {
        return;
    };
    let Some(f) = j["files"]
        .as_array()
        .and_then(|arr| arr.iter().find(|f| f["fileName"].as_str() == Some(key)))
    else {
        return;
    };
    let Some(file_id) = f["fileId"].as_str() else {
        return;
    };
    let _ = client
        .post(format!("{}/b2api/v3/b2_delete_file_version", api_url))
        .header("Authorization", &token)
        .json(&serde_json::json!({ "fileName": key, "fileId": file_id }))
        .send()
        .await;
}
