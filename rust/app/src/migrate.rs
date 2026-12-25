//! Adopt Alembic's version table without adding a second migration history.
use sqlx::{AssertSqlSafe, Connection, PgConnection};

const REVISIONS: &[(&str, &str)] = &[
    (
        "0001_initial_schema",
        include_str!("../migrations/0001_initial_schema.sql"),
    ),
    (
        "0002_oauth_flows_and_sessions",
        include_str!("../migrations/0002_oauth_flows_and_sessions.sql"),
    ),
    (
        "0003_leave_documents",
        include_str!("../migrations/0003_leave_documents.sql"),
    ),
    (
        "0004_leave_balance_invariants",
        include_str!("../migrations/0004_leave_balance_invariants.sql"),
    ),
    (
        "0005_preview_quotes",
        include_str!("../migrations/0005_preview_quotes.sql"),
    ),
    (
        "0006_employee_identity",
        include_str!("../migrations/0006_employee_identity.sql"),
    ),
    (
        "0008_leave_request_history",
        include_str!("../migrations/0008_leave_request_history.sql"),
    ),
    (
        "0009_import_reviews",
        include_str!("../migrations/0009_import_reviews.sql"),
    ),
    (
        "0010_audit_batch_members",
        include_str!("../migrations/0010_audit_batch_members.sql"),
    ),
    (
        "0011_oauth_code_family",
        include_str!("../migrations/0011_oauth_code_family.sql"),
    ),
];

// sqlx accepts arbitrary schemes and ignores unknown query keys. Alembic uses
// SQLAlchemy's case-sensitive dialect and the installed psycopg driver.
fn migration_url(raw: &str) -> Result<reqwest::Url, Box<dyn std::error::Error>> {
    let rest = raw
        .strip_prefix("postgresql://")
        .or_else(|| raw.strip_prefix("postgresql+psycopg://"))
        .ok_or("unsupported migration database URL scheme")?;
    // SQLAlchemy treats '#' as data and discards blank query values.
    let mut url = reqwest::Url::parse(&format!("postgresql://{}", rest.replace('#', "%23")))?;
    if url.query().is_none() {
        return Ok(url);
    }
    let mut pairs = Vec::new();
    let mut seen_sslmode = false;
    let mut hosts = 0;
    let mut has_port = false;
    for (key, value) in url.query_pairs().filter(|(_, v)| !v.is_empty()) {
        let valid = match key.as_ref() {
            "sslmode" => {
                let first = !seen_sslmode;
                seen_sslmode = true;
                first
                    && matches!(
                        value.as_ref(),
                        "disable" | "allow" | "prefer" | "require" | "verify-ca" | "verify-full"
                    )
            }
            "connect_timeout" => value.trim().parse::<f64>().is_ok_and(f64::is_finite),
            "keepalives"
            | "keepalives_idle"
            | "keepalives_interval"
            | "keepalives_count"
            | "tcp_user_timeout" => value.trim().parse::<i32>().is_ok(),
            "sslcertmode" => matches!(value.as_ref(), "disable" | "allow" | "require"),
            // sqlx 0.9.1 always sends SCRAM without channel binding. TLS
            // alone cannot satisfy a requirement for SCRAM-SHA-256-PLUS.
            "channel_binding" => matches!(value.as_ref(), "disable" | "prefer"),
            "sslnegotiation" => matches!(value.as_ref(), "postgres" | "direct"),
            "load_balance_hosts" => matches!(value.as_ref(), "disable" | "random"),
            "host" => {
                hosts += 1;
                hosts == 1 || !has_port
            }
            "port" => {
                has_port = true;
                hosts < 2
            }
            "autocommit" => true,
            _ => LIBPQ_KEYS.split_ascii_whitespace().any(|name| name == key),
        };
        if !valid {
            return Err("invalid migration database URL parameter".into());
        }
        pairs.push((key.into_owned(), value.into_owned()));
    }
    url.query_pairs_mut().clear().extend_pairs(pairs);
    Ok(url)
}

// Remaining connection parameters from psycopg.pq.Conninfo.get_defaults().
const LIBPQ_KEYS: &str = "
    user password passfile dbname hostaddr
    client_encoding options application_name fallback_application_name
    sslcompression sslcert sslkey sslpassword sslrootcert sslcrl sslcrldir sslsni
    requirepeer require_auth min_protocol_version max_protocol_version
    ssl_min_protocol_version ssl_max_protocol_version gssencmode krbsrvname gsslib
    gssdelegation replication target_session_attrs scram_client_key
    scram_server_key oauth_issuer oauth_client_id oauth_client_secret oauth_scope sslkeylogfile";

// libpq checks these against the selected server. sqlx ignores the parameters,
// so check before any DDL, leaving the ordinary connection path unchanged.
async fn check_session(
    conn: &mut PgConnection,
    url: &reqwest::Url,
) -> Result<(), Box<dyn std::error::Error>> {
    for (key, value) in url.query_pairs() {
        let matches = match (key.as_ref(), value.as_ref()) {
            ("target_session_attrs", "any" | "prefer-standby") => true,
            ("target_session_attrs", target) => {
                let (read_only, standby): (bool, bool) = sqlx::query_as(
                    "SELECT current_setting('transaction_read_only')::boolean,
                            pg_is_in_recovery()",
                )
                .fetch_one(&mut *conn)
                .await?;
                match target {
                    "read-write" => !read_only && !standby,
                    "read-only" => read_only || standby,
                    "primary" => !standby,
                    "standby" => standby,
                    _ => false,
                }
            }
            ("client_encoding", encoding) => {
                sqlx::query_scalar("SELECT pg_char_to_encoding($1) >= 0")
                    .bind(encoding)
                    .fetch_one(&mut *conn)
                    .await?
            }
            ("sslcertmode", "require") => {
                sqlx::query_scalar(
                    "SELECT client_dn IS NOT NULL
                     FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
                )
                .fetch_one(&mut *conn)
                .await?
            }
            _ => true,
        };
        if !matches {
            return Err("database session does not satisfy migration URL".into());
        }
    }
    Ok(())
}

pub async fn check_schema(pool: &sqlx::PgPool) -> Result<(), &'static str> {
    let versions: Vec<String> =
        sqlx::query_scalar("SELECT version_num FROM public.alembic_version LIMIT 2")
            .fetch_all(pool)
            .await
            .map_err(|_| "production schema unavailable")?;
    if versions.len() != 1 || REVISIONS.last().map(|r| r.0) != Some(versions[0].as_str()) {
        return Err("production schema mismatch");
    }
    Ok(())
}

pub async fn run(production_admin: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    // Only expose fixed messages in production. The original migration errors
    // can contain connection details, database values or SQL.
    let mut failure = "production migration: database unreachable";
    let result = upgrade(production_admin, &mut failure).await;
    if production_admin.is_some() {
        result.map_err(|_| failure.into())
    } else {
        result
    }
}

async fn upgrade(
    production_admin: Option<&str>,
    failure: &mut &'static str,
) -> Result<(), Box<dyn std::error::Error>> {
    const TEST_FAILURE: &str = "production migration: test database check failed";
    let test = cfg!(test)
        || std::env::var_os("RECORDING_POSTGRES_PORT").is_some()
        || std::env::var_os("HR_ALLOW_TEST_TRUNCATE").is_some();
    if test {
        crate::db::require_test_opt_in().inspect_err(|_| *failure = TEST_FAILURE)?;
    }
    let url = if let Some(admin) = production_admin {
        admin.to_string()
    } else {
        // migrations/env.py reads these case-sensitively and skips empty strings.
        let url = ["ADMIN_DATABASE_URL", "DATABASE_URL"]
            .into_iter()
            .find_map(|key| std::env::var_os(key).filter(|s| !s.is_empty()));
        if test && url.is_none() {
            return Err("Missing test migration database URL".into());
        }
        url.unwrap_or_else(|| crate::settings::DEFAULT_ADMIN_URL.into())
            .into_string()
            .map_err(|_| "invalid UTF-8 in migration URL")?
    };
    let url = migration_url(&url)?;
    let mut conn = PgConnection::connect(url.as_str()).await?;
    // Test servers and the comparison driver use this same connection for DDL.
    if test {
        crate::db::check_test_marker(&mut conn)
            .await
            .inspect_err(|_| *failure = TEST_FAILURE)?;
    }
    check_session(&mut conn, &url).await?;
    let mut tx = conn.begin().await?;
    *failure = "production migration: revision failed";
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('alembic_version') IS NOT NULL")
        .fetch_one(&mut *tx)
        .await?;
    if !exists {
        sqlx::query(
            "CREATE TABLE alembic_version (
            version_num VARCHAR(32) NOT NULL,
            CONSTRAINT alembic_version_pkc PRIMARY KEY (version_num)
        )",
        )
        .execute(&mut *tx)
        .await?;
    }
    let rows: Vec<String> = sqlx::query_scalar("SELECT version_num FROM alembic_version LIMIT 2")
        .fetch_all(&mut *tx)
        .await?;
    let start = match rows.as_slice() {
        [] => 0,
        [version] => {
            REVISIONS
                .iter()
                .position(|(id, _)| id == version)
                .ok_or_else(|| {
                    *failure = "production migration: unknown version stamp";
                    format!("unknown alembic version: {version}")
                })?
                + 1
        }
        _ => {
            *failure = "production migration: multiple version stamps";
            return Err("multiple rows in alembic_version".into());
        }
    };
    let mut previous = rows.first().map(String::as_str);
    for &(id, sql) in &REVISIONS[start..] {
        sqlx::raw_sql(sql).execute(&mut *tx).await?;
        let stamp = match previous {
            None => sqlx::query("INSERT INTO alembic_version (version_num) VALUES ($1)").bind(id),
            Some(prev) => {
                sqlx::query("UPDATE alembic_version SET version_num = $1 WHERE version_num = $2")
                    .bind(id)
                    .bind(prev)
            }
        };
        if stamp.execute(&mut *tx).await?.rows_affected() != 1 {
            return Err("alembic version changed during upgrade".into());
        }
        previous = Some(id);
    }
    if production_admin.is_some() {
        // Existing Python deployments did not grant the app access to the stamp.
        *failure = "production migration: grant failed";
        sqlx::query("GRANT SELECT ON public.alembic_version TO hr_app")
            .execute(&mut *tx)
            .await?;
    }
    // B2 (ADR-124): report, never repair, balances that disagree with live leave, then
    // validate each check that no row breaks any more.
    *failure = "production migration: revision failed";
    let discrepancies: i64 = sqlx::query_scalar("SELECT count(*) FROM leave_balance_discrepancies")
        .fetch_one(&mut *tx)
        .await?;
    if discrepancies > 0 {
        eprintln!(
            "migrate: {discrepancies} leave balances need HR repair; see leave_balance_discrepancies"
        );
    }
    for (check, broken) in [
        (
            "leave_balances_nonnegative",
            "used_days < 0 OR held_days < 0",
        ),
        (
            "leave_balances_within_entitlement",
            "used_days + held_days > entitled_days",
        ),
    ] {
        let pending: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT NOT convalidated AND NOT EXISTS (SELECT 1 FROM leave_balances WHERE {broken})
             FROM pg_constraint WHERE conrelid = 'leave_balances'::regclass AND conname = '{check}'"
        )))
        .fetch_one(&mut *tx)
        .await?;
        if pending {
            sqlx::query(AssertSqlSafe(format!(
                "ALTER TABLE leave_balances VALIDATE CONSTRAINT {check}"
            )))
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    conn.close().await?;
    Ok(())
}
