// Web Push（RFC 8291 aes128gcm + RFC 8292 VAPID JWT ES256）。
// 原版用 web-push npm 包；这里自实现：ECDH P-256 + HKDF + AES-128-GCM。
// VAPID 未配置 → 推送整体禁用（ensureConfigured=false）。
// fail-closed：访客推送缺 visitorId 时直接不发。
use crate::db::Pool;
use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use serde_json::json;

pub struct PushState {
    pub enabled: bool,
    pub subject: String,
    pub public_key_b64url: String,
    secret_key: Option<SecretKey>,
    signing: Option<SigningKey>,
}

impl PushState {
    /// 密钥为 base64url(65B 未压缩公钥) / base64url(32B 私钥) —— web-push 生成的格式。
    pub fn from_env(pub_b64: &str, priv_b64: &str, subject: &str) -> Self {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
        if pub_b64.is_empty() || priv_b64.is_empty() {
            return PushState {
                enabled: false,
                subject: subject.into(),
                public_key_b64url: String::new(),
                secret_key: None,
                signing: None,
            };
        }
        let pub_raw = match B64.decode(pub_b64) {
            Ok(v) => v,
            Err(_) => {
                eprintln!("[push] VAPID_PUBLIC_KEY 解析失败，推送禁用");
                return PushState { enabled: false, subject: subject.into(), public_key_b64url: String::new(), secret_key: None, signing: None };
            }
        };
        let priv_raw = match B64.decode(priv_b64) {
            Ok(v) => v,
            Err(_) => {
                eprintln!("[push] VAPID_PRIVATE_KEY 解析失败，推送禁用");
                return PushState { enabled: false, subject: subject.into(), public_key_b64url: String::new(), secret_key: None, signing: None };
            }
        };
        let secret = match SecretKey::from_slice(&priv_raw) {
            Ok(s) => s,
            Err(_) => {
                eprintln!("[push] VAPID 私钥长度非法，推送禁用");
                return PushState { enabled: false, subject: subject.into(), public_key_b64url: String::new(), secret_key: None, signing: None };
            }
        };
        let signing = SigningKey::from(secret.clone());
        let _ = pub_raw;
        PushState {
            enabled: true,
            subject: subject.into(),
            public_key_b64url: pub_b64.to_string(),
            secret_key: Some(secret),
            signing: Some(signing),
        }
    }
}

struct Subscription {
    id: i64,
    endpoint: String,
    p256dh: String,
    auth: String,
}

fn load_subscriptions(conn: &rusqlite::Connection, audience: &str, visitor_id: Option<&str>) -> Vec<Subscription> {
    let mut stmt = match conn.prepare(
        "SELECT id, endpoint, p256dh, auth FROM PushSubscription WHERE audience = ?1 AND (?2 IS NULL OR visitorId = ?2)",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let collected: Vec<Subscription> = match stmt.query_map(rusqlite::params![audience, visitor_id], |r| {
        Ok(Subscription { id: r.get(0)?, endpoint: r.get(1)?, p256dh: r.get(2)?, auth: r.get(3)? })
    }) {
        Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
        Err(_) => Vec::new(),
    };
    collected
}

fn b64url_nopad(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn b64url_flexible(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
    // 兼容带 pad / 不带 pad 两种输入
    let e = base64::engine::general_purpose::URL_SAFE;
    match e.decode(s) {
        Ok(v) => Ok(v),
        Err(_) => base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s),
    }
}

/// RFC 8291 aes128gcm 加密，返回 payload body 字节。
fn encrypt_payload(
    ua_public: &PublicKey,
    ua_private: &SecretKey,
    auth_secret: &[u8],
    payload: &[u8],
) -> Result<Vec<u8>, String> {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::Aes128Gcm;

    // 1. ecdh_secret = ECDH(ua_public, as_private)
    let shared_secret = p256::ecdh::diffie_hellman(ua_private.to_nonzero_scalar(), ua_public.as_affine());

    // 2. RFC 8291 §3.3：IKM = HKDF(salt=auth_secret, ikm=ecdh_secret, info="WebPush: info"||0x00||uaPub||asPub, 32)
    let as_public_bytes = ua_private.public_key().to_encoded_point(false);
    let ua_public_bytes = ua_public.to_encoded_point(false);
    let mut info = b"WebPush: info".to_vec();
    info.push(0u8);
    info.extend_from_slice(ua_public_bytes.as_bytes());
    info.extend_from_slice(as_public_bytes.as_bytes());
    let prk_key = hkdf::Hkdf::<sha2::Sha256>::new(Some(auth_secret), shared_secret.raw_secret_bytes());
    let mut ikm = [0u8; 32];
    prk_key.expand(&info, &mut ikm).map_err(|e| e.to_string())?;

    // 3. salt 随机 16B；CEK 与 nonce 从 PRK 派生
    let mut salt = [0u8; 16];
    use rand::RngCore;
    rand::thread_rng().fill_bytes(&mut salt);

    let prk = hkdf::Hkdf::<sha2::Sha256>::new(Some(&salt), &ikm);
    let mut cek = [0u8; 16];
    prk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|e| e.to_string())?;
    let mut nonce = [0u8; 12];
    prk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|e| e.to_string())?;

    // 4. 明文 = payload || 0x02（final record delimiter）
    let mut plaintext = payload.to_vec();
    plaintext.push(0x02);

    let cipher = Aes128Gcm::new_from_slice(&cek).map_err(|e| e.to_string())?;
    let encrypted = cipher.encrypt(&nonce.into(), plaintext.as_ref()).map_err(|e| e.to_string())?;

    // 5. body = header(5B: salt16 + rs4 + idlen1) || keyid(as public uncompressed, 65) || ciphertext
    let mut body = Vec::with_capacity(16 + 4 + 1 + 65 + encrypted.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&4096u32.to_be_bytes()); // record size
    body.push(65u8);
    body.extend_from_slice(as_public_bytes.as_bytes());
    body.extend_from_slice(&encrypted);
    Ok(body)
}

/// 生成 VAPID JWT（ES256）。
fn vapid_jwt(signing: &SigningKey, audience: &str, subject: &str, exp: i64, _public_b64url: &str) -> String {
    let header = b64url_nopad(json!({"typ": "JWT", "alg": "ES256"}).to_string().as_bytes());
    let claims = b64url_nopad(
        json!({"aud": audience, "exp": exp, "sub": subject}).to_string().as_bytes(),
    );
    let signing_input = format!("{}.{}", header, claims);
    let sig: Signature = signing.sign(signing_input.as_bytes());
    format!("{}.{}", signing_input, b64url_nopad(&sig.to_bytes()))
}

/// pushTo({audience, visitorId, payload})：给匹配订阅发送并按 404/410 清理。
pub async fn push_to(
    state: &PushState,
    pool: &Pool,
    audience: &str,
    visitor_id: Option<&str>,
    payload: &serde_json::Value,
) {
    if !state.enabled || state.secret_key.is_none() {
        return;
    }
    // fail-closed：访客推送缺 visitorId 时不发送
    if audience == "visitor" && visitor_id.map(|v| v.is_empty()).unwrap_or(true) {
        return;
    }
    let subs = {
        let Ok(conn) = pool.get() else { return };
        load_subscriptions(&conn, audience, visitor_id)
    };
    let body = payload.to_string();
    let exp = chrono::Utc::now().timestamp() + 12 * 3600;
    for sub in subs {
        let Ok(endpoint) = url::Endpoint::parse(&sub.endpoint) else { continue };
        let jwt = vapid_jwt(
            state.signing.as_ref().unwrap(),
            &endpoint.audience,
            &state.subject,
            exp,
            &state.public_key_b64url,
        );
        let send = async {
            let (ua_pub, ua_priv, auth_secret) = match derive_ua_keys(&sub.p256dh, &sub.auth) {
                Ok(v) => v,
                Err(_) => return Err(0u16),
            };
            let encrypted = match encrypt_payload(&ua_pub, &ua_priv, &auth_secret, body.as_bytes()) {
                Ok(v) => v,
                Err(_) => return Err(0u16),
            };
            let resp = crate::aihttp::client()
                .post(sub.endpoint.clone())
                .header("Content-Encoding", "aes128gcm")
                .header("TTL", "30")
                .header(
                    "Authorization",
                    format!("vapid t=\"{}\", k=\"{}\"", jwt, state.public_key_b64url),
                )
                .header("Content-Type", "application/octet-stream")
                .body(encrypted)
                .send()
                .await;
            match resp {
                Ok(r) => {
                    let status = r.status().as_u16();
                    if (200..300).contains(&status) {
                        Ok(())
                    } else {
                        Err(status)
                    }
                }
                Err(_) => Err(0),
            }
        };
        match send.await {
            Ok(()) => {}
            Err(status) if status == 404 || status == 410 => {
                if let Ok(conn) = pool.get() {
                    let _ = conn.execute("DELETE FROM PushSubscription WHERE id = ?1", [sub.id]);
                }
            }
            Err(_) => {}
        }
    }
}

mod url {
    pub struct Endpoint {
        pub audience: String,
    }
    impl Endpoint {
        pub fn parse(s: &str) -> Result<Endpoint, ()> {
            // audience = scheme://host[:port]
            let rest = s.split_once("://").ok_or(())?.1;
            let host = rest.split(['/']).next().ok_or(())?;
            Ok(Endpoint { audience: format!("https://{}", host) })
        }
    }
}

fn derive_ua_keys(p256dh_b64: &str, auth_b64: &str) -> Result<(PublicKey, SecretKey, Vec<u8>), String> {
    let ua_pub_bytes = b64url_flexible(p256dh_b64).map_err(|e| e.to_string())?;
    let ua_public = PublicKey::from_sec1_bytes(&ua_pub_bytes).map_err(|e| e.to_string())?;
    let auth_secret = b64url_flexible(auth_b64).map_err(|e| e.to_string())?;
    // 每次发送生成临时 AS 密钥对
    let mut seed = [0u8; 32];
    use rand::RngCore;
    rand::thread_rng().fill_bytes(&mut seed);
    let ua_private = SecretKey::random(&mut rand::rngs::OsRng);
    let _ = seed;
    Ok((ua_public, ua_private, auth_secret))
}
