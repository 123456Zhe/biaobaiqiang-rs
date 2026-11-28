// 启动配置：环境变量与原版 Next.js 同名同义。
use std::env;

pub const FORBIDDEN_VALUES: [&str; 6] = [
    "admin123",
    "dev-secret-change-me",
    "change-me-in-prod",
    "change-me-in-production",
    "please-change-this",
    "change-me",
];

pub struct Config {
    pub database_path: String,
    pub admin_password: Option<String>,
    pub session_secret: Option<String>,
    pub wechat_token: String,
    pub public_site_url: String,
    pub vapid_public_key: String,
    pub vapid_private_key: String,
    pub vapid_subject: String,
    pub openai_api_key: String,
    pub openai_base_url: String,
    pub openai_model: String,
    pub openai_vision_model: String,
    pub openai_reasoning_effort: String,
    pub text_timeout_ms: u64,
    pub text_retries: u32,
    pub vision_timeout_ms: u64,
    pub vision_retries: u32,
    pub image_concurrency: usize,
    pub upload_dir: String,
    pub port: u16,
    pub production: bool,
    pub b2_key_id: String,
    pub b2_app_key: String,
    pub b2_bucket: String,
    pub b2_prefix: String,
    pub b2_public_base: String,
}

fn read(name: &str) -> Option<String> {
    env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> Config {
        let database_url = env::var("DATABASE_URL").unwrap_or_default();
        // file:./prisma/dev.db -> ./prisma/dev.db；不带 file: 前缀时视为裸路径
        let database_path = database_url
            .strip_prefix("file:")
            .unwrap_or(&database_url)
            .to_string();
        let production = env::var("NODE_ENV")
            .or_else(|_| env::var("RUST_ENV"))
            .map(|v| v == "production")
            .unwrap_or(false);

        let parse_num = |name: &str, default: u64| -> u64 {
            env::var(name).ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(default)
        };

        let image_concurrency = parse_num("OPENAI_IMAGE_CONCURRENCY", 3).clamp(1, 9) as usize;

        Config {
            database_path,
            admin_password: read("ADMIN_PASSWORD"),
            session_secret: read("SESSION_SECRET"),
            wechat_token: env::var("WECHAT_TOKEN").unwrap_or_default(),
            public_site_url: env::var("PUBLIC_SITE_URL").unwrap_or_default(),
            vapid_public_key: env::var("VAPID_PUBLIC_KEY").unwrap_or_default(),
            vapid_private_key: env::var("VAPID_PRIVATE_KEY").unwrap_or_default(),
            vapid_subject: {
                let s = env::var("VAPID_SUBJECT").unwrap_or_default();
                if s.trim().is_empty() { "mailto:admin@example.com".into() } else { s }
            },
            openai_api_key: env::var("OPENAI_API_KEY").unwrap_or_default(),
            openai_base_url: {
                let b = env::var("OPENAI_BASE_URL").unwrap_or_default();
                let b = if b.is_empty() { "https://api.openai.com/v1".into() } else { b };
                b.trim_end_matches('/').to_string()
            },
            openai_model: {
                let m = env::var("OPENAI_MODEL").unwrap_or_default();
                if m.is_empty() { "gpt-4o-mini".into() } else { m }
            },
            openai_vision_model: {
                let m = env::var("OPENAI_VISION_MODEL").unwrap_or_default();
                if m.is_empty() { env::var("OPENAI_MODEL").unwrap_or_else(|_| "gpt-4o-mini".into()) } else { m }
            },
            openai_reasoning_effort: env::var("OPENAI_REASONING_EFFORT").unwrap_or_default(),
            text_timeout_ms: parse_num("OPENAI_MODERATION_TIMEOUT_MS", 15_000),
            text_retries: parse_num("OPENAI_MODERATION_RETRIES", 2) as u32,
            vision_timeout_ms: parse_num("OPENAI_VISION_TIMEOUT_MS", 30_000),
            vision_retries: parse_num("OPENAI_VISION_RETRIES", 0) as u32,
            image_concurrency,
            upload_dir: {
                let d = env::var("UPLOAD_DIR").unwrap_or_default();
                if d.is_empty() { "./public/uploads".into() } else { d }
            },
            port: parse_num("PORT", 3000) as u16,
            production,
            b2_key_id: env::var("B2_KEY_ID").unwrap_or_default(),
            b2_app_key: env::var("B2_APP_KEY").unwrap_or_default(),
            b2_bucket: env::var("B2_BUCKET").unwrap_or_default(),
            b2_prefix: {
                // 与原版 b2.ts 一致：默认 "bbq/"，去掉开头的 /
                let p = env::var("B2_PREFIX").unwrap_or_else(|_| "bbq/".into());
                p.trim_start_matches('/').to_string()
            },
            b2_public_base: {
                let b = env::var("B2_PUBLIC_BASE").unwrap_or_default();
                b.trim_end_matches('/').to_string()
            },
        }
    }

    /// 与原版 auth.ts validateAdminConfig 一致：生产环境弱密钥直接拒绝启动。
    pub fn validate(&self) -> Result<(), String> {
        if !self.production {
            for name in ["ADMIN_PASSWORD", "SESSION_SECRET"] {
                let v = if name == "ADMIN_PASSWORD" { &self.admin_password } else { &self.session_secret };
                match v {
                    None => eprintln!("[auth] {} 未设置，使用开发默认值，仅本地调试可用", name),
                    Some(s) if FORBIDDEN_VALUES.contains(&s.as_str()) => {
                        eprintln!("[auth] {} 为公开弱默认值，仅开发环境可用，生产环境会拒绝启动", name);
                    }
                    _ => {}
                }
            }
            return Ok(());
        }
        for name in ["ADMIN_PASSWORD", "SESSION_SECRET"] {
            let v = if name == "ADMIN_PASSWORD" { &self.admin_password } else { &self.session_secret };
            match v {
                None => {
                    return Err(format!(
                        "[auth] {} 未设置或为空：生产环境必须在 .env 中配置强随机值，服务拒绝启动",
                        name
                    ))
                }
                Some(s) if FORBIDDEN_VALUES.contains(&s.as_str()) => {
                    return Err(format!(
                        "[auth] {} 使用了公开的弱默认值：请在 .env 中改成强随机值，服务拒绝启动",
                        name
                    ))
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn password(&self) -> &str {
        self.admin_password.as_deref().unwrap_or("admin123")
    }

    pub fn secret(&self) -> &str {
        self.session_secret.as_deref().unwrap_or("dev-only-insecure-secret")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prod_cfg(admin: Option<&str>, secret: Option<&str>) -> Config {
        Config {
            database_path: ":memory:".into(),
            admin_password: admin.map(|s| s.into()),
            session_secret: secret.map(|s| s.into()),
            wechat_token: String::new(),
            public_site_url: String::new(),
            vapid_public_key: String::new(),
            vapid_private_key: String::new(),
            vapid_subject: String::new(),
            openai_api_key: String::new(),
            openai_base_url: String::new(),
            openai_model: String::new(),
            openai_vision_model: String::new(),
            openai_reasoning_effort: String::new(),
            text_timeout_ms: 15000,
            text_retries: 2,
            vision_timeout_ms: 30000,
            vision_retries: 0,
            image_concurrency: 3,
            upload_dir: "./public/uploads".into(),
            port: 3000,
            production: true,
            b2_key_id: String::new(),
            b2_app_key: String::new(),
            b2_bucket: String::new(),
            b2_prefix: "bbq/".into(),
            b2_public_base: String::new(),
        }
    }

    #[test]
    fn startup_weak_secret_rejected() {
        // 生产环境：缺失 / 空 / 公开弱默认值 → 拒绝启动
        assert!(prod_cfg(None, None).validate().is_err());
        assert!(prod_cfg(Some("admin123"), Some("strong-secret-xyz")).validate().is_err());
        assert!(prod_cfg(Some("S7fj2!kd93"), Some("change-me")).validate().is_err());
        assert!(prod_cfg(Some("change-me-in-prod"), Some("dev-secret-change-me")).validate().is_err());
        // 强随机值 → 通过
        assert!(prod_cfg(Some("S7fj2!kd93Lq"), Some("8dJ2mNp9xQw5RtZ1")).validate().is_ok());
        // 开发环境弱默认放行
        let mut dev = prod_cfg(Some("admin123"), Some("dev-secret-change-me"));
        dev.production = false;
        assert!(dev.validate().is_ok());
    }
}
