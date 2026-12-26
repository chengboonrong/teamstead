//! Explicit production profile (ADR-117, ADR-143). Report setting names, never values.
use crate::{directory_reconcile, settings::Settings};
use std::{collections::HashSet, env, path::Path};

#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    Serve,
    Migrate,
    Reconcile,
    Seed,
}

fn require(condition: bool, name: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(format!("invalid production setting: {name}"))
    }
}

fn domain(host: &str) -> bool {
    host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && host
            .rsplit('.')
            .next()
            .is_some_and(|s| s.bytes().any(|b| b.is_ascii_lowercase()))
}

fn secret(value: &str) -> bool {
    value.len() == 64
        && value.bytes().all(|b| b.is_ascii_hexdigit())
        && !value[..32].eq_ignore_ascii_case(&value[32..])
}

fn database_password(dsn: &str, role: &str) -> Option<String> {
    let url = reqwest::Url::parse(dsn).ok()?;
    // In particular, reject query options which can override the login role.
    if url.scheme() != "postgresql"
        || url.username() != role
        || url.host().is_none()
        || url.path() != "/teamstead"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.password().filter(|p| secret(p)).map(str::to_owned)
}

fn https_origin(url: &str) -> bool {
    url.strip_prefix("https://").is_some_and(domain)
        && reqwest::Url::parse(url).is_ok_and(|parsed| parsed.origin().ascii_serialization() == url)
}

fn check_mail(s: &Settings, keys: &HashSet<String>) -> Result<(), String> {
    require(domain(&s.smtp_host), "SMTP_HOST")?;
    require(s.smtp_port.parse::<u16>().is_ok_and(|p| p > 0), "SMTP_PORT")?;
    require(
        keys.contains("SMTP_USE_TLS") && s.smtp_use_tls,
        "SMTP_USE_TLS",
    )?;
    require(!s.smtp_username.trim().is_empty(), "SMTP_USERNAME")?;
    require(
        keys.contains("SMTP_FROM_EMAIL") && s.smtp_from_email.parse::<lettre::Address>().is_ok(),
        "SMTP_FROM_EMAIL",
    )
}

/// None preserves the original migration-before-settings order outside production.
pub fn settings(role: Role) -> Result<Option<Settings>, String> {
    let mut selectors = env::vars_os().filter(|(name, _)| name.eq_ignore_ascii_case("APP_PROFILE"));
    let Some((_, profile)) = selectors.next() else {
        return Ok(None);
    };
    require(
        profile == "production" && selectors.next().is_none(),
        "APP_PROFILE",
    )?;
    if role == Role::Seed {
        return Err("seed is disabled in production".into());
    }
    let mut keys = HashSet::new();
    for key in env::vars_os().filter_map(|(k, _)| k.into_string().ok()) {
        require(
            keys.insert(key.to_ascii_uppercase()),
            "duplicate environment key",
        )?;
    }
    let mut s = Settings::from_env()?;
    let directory = [
        "GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON",
        "GOOGLE_DIRECTORY_DELEGATED_ADMIN",
    ];
    if role != Role::Reconcile {
        for key in directory {
            require(!keys.contains(key), key)?;
        }
    }
    if role == Role::Migrate {
        require(!keys.contains("DATABASE_URL"), "DATABASE_URL")?;
        require(
            env::var_os("ADMIN_DATABASE_URL").is_some()
                && database_password(&s.admin_database_url, "hr_admin").is_some(),
            "ADMIN_DATABASE_URL",
        )?;
        return Ok(Some(s));
    }
    require(!keys.contains("ADMIN_DATABASE_URL"), "ADMIN_DATABASE_URL")?;
    s.admin_database_url.clear();
    let password = database_password(&s.database_url, "hr_app")
        .ok_or("invalid production setting: DATABASE_URL")?;
    require(
        domain(&s.google_workspace_domain),
        "GOOGLE_WORKSPACE_DOMAIN",
    )?;
    // Production credentials may only go to the reviewed Google endpoints.
    let defaults = Settings::from_vars([])?;
    require(
        s.google_token_endpoint == defaults.google_token_endpoint,
        "GOOGLE_TOKEN_ENDPOINT",
    )?;
    if role == Role::Reconcile {
        // HR gets an email when the sync needs attention, with a link to the audit log.
        require(https_origin(&s.app_base_url), "APP_BASE_URL")?;
        check_mail(&s, &keys)?;
        require(
            !s.smtp_password.trim().is_empty() && s.smtp_password != password,
            "SMTP_PASSWORD",
        )?;
        require(
            s.google_directory_users_url == defaults.google_directory_users_url,
            "GOOGLE_DIRECTORY_USERS_URL",
        )?;
        require(
            s.google_directory_delegated_admin
                .parse::<lettre::Address>()
                .is_ok_and(|a| a.domain() == s.google_workspace_domain),
            "GOOGLE_DIRECTORY_DELEGATED_ADMIN",
        )?;
        require(
            directory_reconcile::build_directory_client_from_settings(&s)
                .validate_credentials()
                .is_ok(),
            "GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON",
        )?;
        return Ok(Some(s));
    }

    require(s.oauth_clients.is_some(), "OAUTH_CLIENTS")?;
    require(keys.contains("TIME_ZONE"), "TIME_ZONE")?;
    require(s.session_cookie_secure, "SESSION_COOKIE_SECURE")?;
    require(
        !s.session_cookie_name.is_empty()
            && s.session_cookie_name != "__Host-hr_login"
            && s.session_cookie_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "SESSION_COOKIE_NAME",
    )?;
    require(
        keys.contains("DEV_LOGIN_ENABLED") && !s.dev_login_enabled,
        "DEV_LOGIN_ENABLED",
    )?;
    require(
        secret(&s.token_secret) && !s.token_secret.eq_ignore_ascii_case(&password),
        "TOKEN_SECRET",
    )?;
    require(https_origin(&s.token_issuer), "TOKEN_ISSUER")?;
    require(s.app_base_url == s.token_issuer, "APP_BASE_URL")?;
    let audience = s.mcp_resource_url();
    require(
        !keys.contains("TOKEN_AUDIENCE") || s.token_audience == audience,
        "TOKEN_AUDIENCE",
    )?;
    s.token_audience = audience;
    require(
        s.google_authorization_endpoint == defaults.google_authorization_endpoint,
        "GOOGLE_AUTHORIZATION_ENDPOINT",
    )?;
    require(
        s.google_jwks_uri == defaults.google_jwks_uri,
        "GOOGLE_JWKS_URI",
    )?;
    require(!s.google_client_id.trim().is_empty(), "GOOGLE_CLIENT_ID")?;
    check_mail(&s, &keys)?;
    for (name, credential) in [
        ("GOOGLE_CLIENT_SECRET", &s.google_client_secret),
        ("SMTP_PASSWORD", &s.smtp_password),
    ] {
        require(
            !credential.trim().is_empty()
                && credential != &password
                && credential != &s.token_secret,
            name,
        )?;
    }
    require(s.google_client_secret != s.smtp_password, "SMTP_PASSWORD")?;
    require(
        Path::new(&s.storage_local_dir).is_absolute(),
        "STORAGE_LOCAL_DIR",
    )?;
    Ok(Some(s))
}
