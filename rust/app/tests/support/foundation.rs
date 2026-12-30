//! Standalone test entry point for tests/foundation.py.
#[path = "../../src/audit.rs"]
pub mod audit;
#[path = "../../src/db.rs"]
pub mod db;
#[path = "../../src/domain/mod.rs"]
mod domain;
#[path = "../../src/units/foundation.rs"]
pub mod foundation;
#[path = "../../src/migrate.rs"]
pub mod migrate;
#[path = "../../src/notifications.rs"]
pub mod notifications;
#[path = "../../src/oauth/mod.rs"]
pub mod oauth;
#[path = "../../src/page.rs"]
pub mod page;
#[path = "../../src/pycompat/mod.rs"]
pub mod pycompat;
#[path = "../../src/quota.rs"]
pub mod quota;
#[path = "../../src/seed.rs"]
pub mod seed;
#[path = "../../src/settings.rs"]
pub mod settings;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    db::require_test_opt_in()?;
    let settings = settings::Settings::from_env()?;
    let action = std::env::args().nth(1);
    if matches!(action.as_deref(), Some("seed" | "serve")) {
        use sqlx::{Connection, PgConnection};
        for key in ["ADMIN_DATABASE_URL", "DATABASE_URL"] {
            let mut conn = PgConnection::connect(&std::env::var(key)?).await?;
            db::check_test_marker(&mut conn).await?;
        }
    }
    match action.as_deref() {
        Some("migrate") => migrate::run(None).await?,
        Some("seed") => seed::run(&settings).await?,
        Some("serve") => {
            let pool = db::server_pool(&settings.database_url)?;
            let routes: axum::Router = foundation::router(foundation::IndexState {
                pool: pool.clone(),
                mcp_url: settings.mcp_resource_url(),
                session_cookie_name: settings.session_cookie_name,
            })
            .route_layer(axum::middleware::from_fn_with_state(pool, audit::observe));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            println!("{}", listener.local_addr()?);
            axum::serve(
                listener,
                routes.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await?;
        }
        _ => return Err("expected migrate, seed or serve".into()),
    }
    Ok(())
}
