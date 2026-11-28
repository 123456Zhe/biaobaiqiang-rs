mod ai;
mod aihttp;
mod auth;
mod b2;
mod config;
mod db;
mod dfa;
mod notifications;
mod post_dto;
mod push;
mod ratelimit;
mod routes;
mod wechat;

use config::Config;
use dfa::Dfa;
use push::PushState;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub pool: db::Pool,
    pub limiter: Arc<ratelimit::RateLimiter>,
    pub auth: Arc<auth::AuthState>,
    pub dfa: Arc<Dfa>,
    pub push: Arc<PushState>,
    pub wechat: Arc<wechat::WechatState>,
    pub sse: Arc<routes::SseHub>,
}

fn main() {
    let cfg = Config::from_env();
    if let Err(e) = cfg.validate() {
        eprintln!("{}", e);
        std::process::exit(1);
    }
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    runtime.block_on(async_main(cfg));
}

async fn async_main(cfg: Config) {
    let cfg = Arc::new(cfg);
    eprintln!("database: {}", cfg.database_path);
    let pool = db::init_pool(&cfg.database_path);
    {
        let conn = pool.get().expect("db");
        dfa::seed_if_empty(&conn);
    }
    let dfa = Arc::new(Dfa::new());
    dfa::load_from_db(&pool.get().expect("db"), &dfa);
    let auth = Arc::new(auth::AuthState::new(cfg.secret(), cfg.password()));
    let push = Arc::new(PushState::from_env(
        &cfg.vapid_public_key,
        &cfg.vapid_private_key,
        &cfg.vapid_subject,
    ));
    if !push.enabled {
        eprintln!("[push] VAPID 未配置，Web Push 禁用（订阅接口仍可用）");
    }
    let state = AppState {
        cfg: cfg.clone(),
        pool,
        limiter: Arc::new(ratelimit::RateLimiter::new()),
        auth,
        dfa,
        push,
        wechat: Arc::new(wechat::WechatState::new()),
        sse: Arc::new(routes::SseHub::new()),
    };

    let app = routes::build_router(state.clone());
    // 启动时同步 uploads 目录里的静态路由不存在的问题：uploads 走 /api/uploads/{name}
    let addr = format!("0.0.0.0:{}", cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind 3000");
    eprintln!("白墙 Rust 版启动：http://{}", addr);
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("server");
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
