//! OAuth 2.1, Google sign-in and the Postgres-backed browser login.
pub mod access;
mod clients;
mod grants;
mod login;
mod oidc;
pub mod session;
#[cfg(test)]
mod tests;
mod urls;

use aws_lc_rs::{
    constant_time,
    digest::{SHA256, digest},
    rand,
};
use axum::http::StatusCode;
use chrono::{DateTime, Datelike, SubsecRound, TimeDelta, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

use crate::{
    pycompat::{
        json::{self as pyjson, Decoded},
        text::{lower, strip},
        web::{Pairs, urlencode},
    },
    quota::{Identity, Quotas, Traffic},
    settings::{Integer, Settings},
};
pub use login::{Callback, GoogleResult, GoogleStart, Start};
pub use urls::{host, is_loopback, safe_next};

// Measured with the reference uvicorn request stack and nested lists at
// /register, /token, Google token exchange and the CIMD fetch.
pub(crate) const JSON_DEPTH: usize = 9994;

pub type Result<T> = std::result::Result<T, OAuthError>;
#[derive(Debug)]
pub enum OAuthError {
    Protocol(StatusCode, &'static str, String),
    Form(String),
    Limited,
    Internal,
}
use OAuthError::Internal;
impl From<sqlx::Error> for OAuthError {
    fn from(_: sqlx::Error) -> Self {
        Internal
    }
}

pub fn bad(error: &'static str, description: impl Into<String>) -> OAuthError {
    OAuthError::Protocol(StatusCode::BAD_REQUEST, error, description.into())
}

fn invalid_client(description: &str) -> OAuthError {
    OAuthError::Protocol(
        StatusCode::UNAUTHORIZED,
        "invalid_client",
        description.into(),
    )
}

pub fn denied(description: &str) -> OAuthError {
    OAuthError::Protocol(StatusCode::FORBIDDEN, "access_denied", description.into())
}

pub struct Service {
    pub settings: Arc<Settings>,
    pub pool: PgPool,
    pub quotas: Option<Quotas>,
    pending: std::sync::Mutex<std::collections::HashMap<String, login::Pending>>,
    google_keys: tokio::sync::Mutex<Option<oidc::KeySet>>,
    used_assertions: std::sync::Mutex<oidc::UsedAssertions>,
}

impl Service {
    pub fn new(settings: Arc<Settings>, pool: PgPool) -> Self {
        Self {
            settings,
            pool,
            quotas: None,
            pending: Default::default(),
            google_keys: Default::default(),
            used_assertions: Default::default(),
        }
    }

    pub(crate) fn check_quota(&self, traffic: Traffic, identity: Identity) -> Result<()> {
        if self
            .quotas
            .as_ref()
            .is_some_and(|limits| !limits.allow(traffic, identity))
        {
            return Err(OAuthError::Limited);
        }
        Ok(())
    }

    pub fn dev_login(&self) -> bool {
        self.settings.dev_login_enabled
            && self.settings.google_client_id.is_empty()
            && !self.settings.session_cookie_secure
    }

    pub fn protected_resource_metadata(&self) -> Value {
        json!({
            "resource": self.settings.mcp_resource_url(),
            "authorization_servers": [self.settings.public_issuer()],
            "bearer_methods_supported": ["header"],
            "scopes_supported": [DEFAULT_SCOPE]
        })
    }

    pub fn authorization_server_metadata(&self) -> Value {
        let issuer = self.settings.public_issuer();
        let mut metadata = json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "registration_endpoint": format!("{issuer}/register"),
            "response_types_supported": ["code"],
            "grant_types_supported": GRANTS,
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": AUTH_METHODS,
            "token_endpoint_auth_signing_alg_values_supported": ["RS256","ES256"],
            "scopes_supported": [DEFAULT_SCOPE],
            "client_id_metadata_document_supported": true
        });
        if self.settings.oauth_clients.is_some()
            && let Some(fields) = metadata.as_object_mut()
        {
            fields.remove("registration_endpoint");
        }
        metadata
    }
}

const GRANTS: [&str; 2] = ["authorization_code", "refresh_token"];
const AUTH_METHODS: [&str; 4] = [
    "none",
    "client_secret_post",
    "client_secret_basic",
    "private_key_jwt",
];
const DEFAULT_SCOPE: &str = "mcp:employee";
fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

fn expiry(now: DateTime<Utc>, seconds: &Integer) -> Result<DateTime<Utc>> {
    let delta = TimeDelta::try_seconds(seconds.parse().map_err(|_| Internal)?).ok_or(Internal)?;
    now.checked_add_signed(delta)
        .filter(|dt| (1..=9999).contains(&dt.year()))
        .ok_or(Internal)
}

fn hash(raw: &str) -> String {
    digest(&SHA256, raw.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn equal(a: &str, b: &str) -> Result<bool> {
    if !a.is_ascii() || !b.is_ascii() {
        return Err(Internal);
    }
    Ok(constant_time::verify_slices_are_equal(a.as_bytes(), b.as_bytes()).is_ok())
}

fn random<const N: usize>(prefix: &str) -> Result<String> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut bytes = [0; N];
    rand::fill(&mut bytes).map_err(|_| Internal)?;
    Ok(format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes)))
}

fn string(v: Option<Decoded>) -> Result<Option<String>> {
    v.filter(|v| v.string_codes().is_some())
        .map(|v| pyjson::value_str(&v, JSON_DEPTH).map_err(|_| Internal))
        .transpose()
}

async fn transaction_audit(
    conn: &mut sqlx::PgConnection,
    source: &str,
    action: &str,
    actor: (Option<&str>, Option<&str>),
    ip: Option<&str>,
    target: Option<&str>,
    outcome: &str,
) -> Result<()> {
    crate::domain::service::insert_audit(
        conn, source, action, actor.0, actor.1, ip, target, outcome,
    )
    .await
    .map(|_| ())
    .map_err(|_| Internal)
}

// Standalone denials survive rollback.
async fn audit(
    pool: &PgPool,
    source: &str,
    action: &str,
    actor: (Option<&str>, Option<&str>),
    ip: Option<&str>,
    target: Option<&str>,
    outcome: &str,
) -> Result<()> {
    crate::domain::service::audit_standalone(
        pool, source, action, actor.0, actor.1, ip, target, outcome,
    )
    .await
    .map_err(|_| Internal)
}
