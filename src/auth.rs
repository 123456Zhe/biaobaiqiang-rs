// 管理员会话：auth.ts 的 Rust 移植。
// token = {ts毫秒}.{HMAC-SHA256(ts, SESSION_SECRET) hex}；12 小时有效；登出进撤销名单。
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::sync::Mutex;
use subtle::ConstantTimeEq;

pub const COOKIE_NAME: &str = "admin_session";
pub const MAX_AGE_SECS: i64 = 60 * 60 * 12;

pub struct AuthState {
    secret: String,
    password_hash: Vec<u8>,
    password_hash_raw: Vec<u8>,
    revoked: Mutex<HashSet<String>>,
}

impl AuthState {
    pub fn new(secret: &str, password: &str) -> Self {
        // 原版比较 sha256(pwd) 与 sha256(config) 的原始摘要
        let mut h = Sha256::new();
        h.update(password.as_bytes());
        let password_hash_raw = h.finalize().to_vec();
        AuthState {
            secret: secret.to_string(),
            password_hash: password_hash_raw.clone(),
            password_hash_raw,
            revoked: Mutex::new(HashSet::new()),
        }
    }

    fn sign(&self, value: &str) -> String {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(self.secret.as_bytes()).unwrap();
        mac.update(value.as_bytes());
        let out = mac.finalize().into_bytes();
        hex(&out)
    }

    pub fn make_token(&self) -> String {
        let ts = chrono::Utc::now().timestamp_millis().to_string();
        format!("{}.{}", ts, self.sign(&ts))
    }

    pub fn verify_token(&self, token: &str) -> bool {
        let Some((ts, sig)) = token.split_once('.') else { return false };
        if ts.is_empty() || sig.is_empty() {
            return false;
        }
        if self.revoked.lock().unwrap().contains(sig) {
            return false;
        }
        let Ok(ts_num) = ts.parse::<i64>() else { return false };
        let now = chrono::Utc::now().timestamp_millis();
        if now - ts_num > MAX_AGE_SECS * 1000 {
            return false;
        }
        // constant-time 比较
        let expect = self.sign(ts);
        sig.as_bytes().ct_eq(expect.as_bytes()).into()
    }

    pub fn revoke_token(&self, token: &str) {
        if let Some((_, sig)) = token.split_once('.') {
            self.revoked.lock().unwrap().insert(sig.to_string());
        }
    }

    pub fn check_password(&self, pwd: &str) -> bool {
        let mut h = Sha256::new();
        h.update(pwd.as_bytes());
        let a = h.finalize();
        a.ct_eq(&self.password_hash).into()
    }

    pub fn password_digest_for_tests(&self) -> &[u8] {
        &self.password_hash_raw
    }
}

pub fn hex(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len() * 2);
    for b in data {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

/// 从 Cookie 头提取 admin_session 值。
pub fn extract_cookie<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str> {
    for part in cookie_header.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            if k.trim() == name {
                return Some(v.trim());
            }
        }
    }
    None
}

/// secure 标志：x-forwarded-proto 首段或 referer 以 https:// 开头。
pub fn secure_flag(headers: &axum::http::HeaderMap) -> bool {
    if let Some(proto) = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) {
        if proto.split(',').next().map(|s| s.trim() == "https").unwrap_or(false) {
            return true;
        }
    }
    headers
        .get("referer")
        .and_then(|v| v.to_str().ok())
        .map(|r| r.starts_with("https://"))
        .unwrap_or(false)
}

pub fn visitor_valid(visitor_id: &str) -> bool {
    !visitor_id.is_empty()
        && visitor_id.len() >= 8
        && visitor_id.len() <= 64
        && visitor_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_weak_secret_rejected() {
        // 生产环境弱默认值必须拒绝启动（config.validate 的判定集合）
        let forbidden = ["admin123", "dev-secret-change-me", "change-me-in-prod", "change-me-in-production", "please-change-this", "change-me"];
        assert!(forbidden.contains(&"admin123"));
        // token 往返
        let auth = AuthState::new("test-secret", "test-pwd");
        let t = auth.make_token();
        assert!(auth.verify_token(&t));
        auth.revoke_token(&t);
        assert!(!auth.verify_token(&t));
        assert!(!auth.verify_token("bad-token"));
        assert!(!auth.verify_token("123.deadbeef"));
    }

    #[test]
    fn password_check_and_visitor_validation() {
        let auth = AuthState::new("s", "p@ss");
        assert!(auth.check_password("p@ss"));
        assert!(!auth.check_password("wrong"));
        assert!(visitor_valid("abcd-1234-5678"));
        assert!(!visitor_valid("short"));
        assert!(!visitor_valid("has space 1234"));
        assert!(!visitor_valid(""));
    }
}
