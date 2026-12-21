use sqlx::{PgPool, postgres::PgPoolOptions};
use std::time::Duration;

pub fn server_pool(url: &str) -> Result<PgPool, sqlx::Error> {
    options(10).connect_lazy(url)
}

pub fn reconcile_pool(url: &str) -> Result<PgPool, sqlx::Error> {
    options(2).connect_lazy(url)
}

fn options(max: u32) -> PgPoolOptions {
    PgPoolOptions::new()
        .min_connections(1)
        .max_connections(max)
        .acquire_timeout(Duration::from_secs(30))
        .max_lifetime(Duration::from_secs(3600))
        .idle_timeout(Duration::from_secs(600))
}

pub fn require_test_opt_in() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var("HR_ALLOW_TEST_TRUNCATE").as_deref() != Ok("1")
        || std::env::var_os("PGHOSTADDR").is_some()
        || std::env::var_os("PGSERVICE").is_some()
    {
        return Err("Set HR_ALLOW_TEST_TRUNCATE=1 and unset PGHOSTADDR and PGSERVICE".into());
    }
    Ok(())
}

pub async fn check_test_marker(conn: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query(include_str!("disposable.sql"))
        .execute(conn)
        .await?;
    Ok(())
}

#[cfg(test)]
pub async fn test_pool(url: &str) -> Result<PgPool, Box<dyn std::error::Error>> {
    use sqlx::{Connection, PgConnection};

    require_test_opt_in()?;
    let admin = std::env::var("ADMIN_DATABASE_URL")?;
    let app_url = reqwest::Url::parse(url)?;
    let admin_url = reqwest::Url::parse(&admin)?;
    if app_url.username() != "hr_app" || admin_url.username() != "hr_admin" {
        return Err("Expected hr_app and hr_admin test roles".into());
    }
    for dsn in [&app_url, &admin_url] {
        if !matches!(dsn.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            || matches!(dsn.port(), None | Some(5439))
            || dsn.query().is_some()
            || dsn.fragment().is_some()
            || !dsn.path().starts_with("/foundation_")
            || dsn.host_str() != app_url.host_str()
            || dsn.port() != app_url.port()
            || dsn.path() != app_url.path()
        {
            return Err("Expected matching local foundation test databases".into());
        }
    }
    let mut conn = PgConnection::connect(&admin).await?;
    check_test_marker(&mut conn).await?;
    conn.close().await?;
    // Check every app connection, including replacements. Never lend tests the admin pool.
    Ok(PgPoolOptions::new()
        .after_connect(|conn, _| Box::pin(check_test_marker(conn)))
        .connect(url)
        .await?)
}

/// The app and admin pools of a migrated, seeded test database. The ignored DB
/// tests share one new database (test-db.sh), so it is set up once per process.
#[cfg(test)]
pub async fn seeded_test_pools() -> Result<(PgPool, PgPool), Box<dyn std::error::Error>> {
    static SETUP: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    // Validate both destinations before migrating. Only fixture setup and
    // observers use the separate admin pool.
    let db = test_pool(&std::env::var("DATABASE_URL")?).await?;
    let admin = PgPoolOptions::new()
        .after_connect(|conn, _| Box::pin(check_test_marker(conn)))
        .connect(&std::env::var("ADMIN_DATABASE_URL")?)
        .await?;
    SETUP
        .get_or_try_init(async || {
            crate::migrate::run(None).await.map_err(|e| e.to_string())?;
            sqlx::raw_sql(include_str!("../../recording/seed.sql"))
                .execute(&admin)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(())
        })
        .await?;
    Ok((db, admin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pool_sizes_match_database_and_reconcile_job() -> Result<(), sqlx::Error> {
        // connect_lazy starts a background opener. Use a closed local port.
        let url = "postgresql://127.0.0.1:1/test";
        for (pool, max) in [(server_pool(url)?, 10), (reconcile_pool(url)?, 2)] {
            assert_eq!(pool.options().get_min_connections(), 1);
            assert_eq!(pool.options().get_max_connections(), max);
            pool.close().await;
        }
        Ok(())
    }
}
