// 限流：内存滑动窗口，ratelimit.ts 的 Rust 移植。
// 默认 10 分钟 3 次（投稿/点赞/评论）；管理登录 10 分钟 5 次（失败也计次）。
use std::collections::HashMap;
use std::sync::Mutex;

const WINDOW_MS: i64 = 10 * 60 * 1000;
const MAX: usize = 3;
const MAX_BUCKETS: usize = 10000;

#[derive(Default)]
pub struct RateLimiter {
    buckets: Mutex<HashMap<String, Vec<i64>>>,
}

pub struct RateLimitOptions {
    pub limit: usize,
    pub window_ms: i64,
}

impl Default for RateLimitOptions {
    fn default() -> Self {
        RateLimitOptions { limit: MAX, window_ms: WINDOW_MS }
    }
}

/// 客户端 IP：只信 X-Real-IP，否则取 X-Forwarded-For 末跳（可信代理注入）。
/// 绝不取 XFF 首项——客户端自填的首项可伪造。
pub fn get_client_ip(headers: &axum::http::HeaderMap) -> String {
    if let Some(v) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
        let v = v.trim();
        if !v.is_empty() {
            return v.to_string();
        }
    }
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        let hops: Vec<&str> = xff.split(',').map(|h| h.trim()).filter(|h| !h.is_empty()).collect();
        if let Some(last) = hops.last() {
            return last.to_string();
        }
    }
    "unknown".to_string()
}

impl RateLimiter {
    pub fn new() -> Self {
        RateLimiter::default()
    }

    /// 记一次尝试；超出限制返回 false，且不记录本次（allow(key) 语义）。
    pub fn allow(&self, key: &str) -> bool {
        self.allow_with(key, RateLimitOptions::default())
    }

    pub fn allow_with(&self, key: &str, opts: RateLimitOptions) -> bool {
        let mut buckets = self.buckets.lock().unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let arr = buckets.entry(key.to_string()).or_default();
        arr.retain(|t| now - t < opts.window_ms);
        if arr.len() >= opts.limit {
            return false;
        }
        arr.push(now);
        if buckets.len() > MAX_BUCKETS {
            evict_expired(&mut buckets, now, opts.window_ms);
        }
        true
    }

    /// 清空某个 key（登录成功即归零）。
    pub fn reset(&self, key: &str) {
        self.buckets.lock().unwrap().remove(key);
    }
}

fn evict_expired(buckets: &mut HashMap<String, Vec<i64>>, now: i64, window_ms: i64) {
    // 只淘汰整桶过期的：避免攻击者用大量 key 清空他人限流记录
    buckets.retain(|_, v| {
        v.last().map(|last| now - last < window_ms).unwrap_or(false)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_exceeded() {
        let rl = RateLimiter::new();
        for _ in 0..3 {
            assert!(rl.allow("ip1"));
        }
        assert!(!rl.allow("ip1")); // 第 4 次被拒
        assert!(rl.allow("ip2")); // 其他 key 不受影响
        // 被拒的尝试不计数：reset 后立即可用
        rl.reset("ip1");
        assert!(rl.allow("ip1"));
    }

    #[test]
    fn client_ip_prefers_real_ip_and_last_xff_hop() {
        let mut h = axum::http::HeaderMap::new();
        h.insert("x-real-ip", "1.2.3.4".parse().unwrap());
        h.insert("x-forwarded-for", "9.9.9.9, 5.6.7.8".parse().unwrap());
        assert_eq!(get_client_ip(&h), "1.2.3.4");
        let mut h2 = axum::http::HeaderMap::new();
        h2.insert("x-forwarded-for", "9.9.9.9, 5.6.7.8".parse().unwrap());
        assert_eq!(get_client_ip(&h2), "5.6.7.8");
        assert_eq!(get_client_ip(&axum::http::HeaderMap::new()), "unknown");
    }
}
