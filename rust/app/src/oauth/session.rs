use super::*;
pub use crate::domain::Actor;
use axum::{
    extract::{ConnectInfo, Request},
    http::{HeaderMap, HeaderValue, header},
};
use std::net::{IpAddr, SocketAddr};

pub(crate) fn latin1(value: &HeaderValue) -> String {
    value.as_bytes().iter().copied().map(char::from).collect()
}

/// Set only by the front door, after checking the actual socket peer.
#[derive(Clone, Copy)]
pub struct ClientIp(pub IpAddr);

pub fn client_ip(request: &Request) -> Option<String> {
    let extensions = request.extensions();
    if let Some(client) = extensions.get::<ClientIp>() {
        return Some(client.0.to_string());
    }
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.ip().to_canonical().to_string())
}

// Starlette reads every Cookie header as Latin-1. The last occurrence wins.
pub fn session_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut result = None;
    for value in headers.get_all(header::COOKIE) {
        let line = latin1(value);
        for part in line.split(';') {
            let (key, value) = part.split_once('=').unwrap_or(("", part));
            if strip(key) == name && (!name.is_empty() || !strip(value).is_empty()) {
                result = Some(unquote(strip(value)));
            }
        }
    }
    result.filter(|v| !v.is_empty())
}

fn unquote(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return value.to_owned();
    };
    let mut chars = inner.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let mut octal = chars.clone();
            if let (Some(a @ '0'..='3'), Some(b @ '0'..='7'), Some(d @ '0'..='7')) =
                (octal.next(), octal.next(), octal.next())
            {
                out.push(char::from(
                    (a as u8 - b'0') * 64 + (b as u8 - b'0') * 8 + (d as u8 - b'0'),
                ));
                chars = octal;
            } else {
                out.push(chars.next().unwrap_or(c));
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) async fn employee(conn: &mut sqlx::PgConnection, id: &str) -> Result<Option<Actor>> {
    crate::domain::service::load_actor(conn, id)
        .await
        .map_err(|_| Internal)
}

// The hash covers the entire opaque credential, including its version.
// Existing unversioned credentials belong to the original identity only.
pub(super) fn versioned(token: String, generation: i64) -> String {
    if generation == 0 {
        token
    } else {
        format!("{token}.{generation}")
    }
}

pub(super) fn version(token: &str) -> i64 {
    token
        .rsplit_once('.')
        .map_or(0, |(_, v)| v.parse().unwrap_or(-1))
}

/// B7 (ADR-132): the (generation, consent epoch) a new access token carries; no row is (0, 0).
pub(crate) async fn versions(conn: &mut sqlx::PgConnection, id: &str) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT generation, consent_epoch FROM employee_credential_versions WHERE employee_id=$1",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?
    .unwrap_or((0, 0)))
}

pub(crate) async fn generation(conn: &mut sqlx::PgConnection, id: &str) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT generation FROM employee_credential_versions WHERE employee_id=$1",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?
    .unwrap_or(0))
}

// A quota lookup neither authenticates the request nor records a session visit.
pub async fn quota_employee_id(pool: &PgPool, token: &str) -> Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT b.employee_id FROM browser_sessions b LEFT JOIN employee_credential_versions v USING(employee_id)
         WHERE session_hash=$1 AND revoked_at IS NULL AND expires_at >= $2 AND COALESCE(v.generation,0)=$3",
    )
    .bind(hash(token))
    .bind(now())
    .bind(version(token))
    .fetch_optional(pool)
    .await
    .map_err(|_| Internal)
}

// Commit last_seen_at before checking the employee's live permissions.
pub async fn browser_session(
    pool: &PgPool,
    token: &str,
    ip: Option<&str>,
    admin: bool,
) -> Result<Option<Actor>> {
    let forbidden = async |id: Option<&str>| {
        audit(
            pool,
            "WEB_ROUTE",
            "browser_session_gate",
            (id, None),
            ip,
            None,
            "FORBIDDEN",
        )
        .await?;
        Ok(None)
    };
    if strip(token).is_empty() {
        return forbidden(None).await;
    }
    let now = now();
    let hash = hash(token);
    let mut tx = pool.begin().await?;
    let session: Option<(String, DateTime<Utc>, bool)> = sqlx::query_as(
        "SELECT employee_id, expires_at, revoked_at IS NOT NULL
          FROM browser_sessions WHERE session_hash=$1 FOR UPDATE",
    )
    .bind(&hash)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, expires, revoked)) = session else {
        tx.rollback().await?;
        return forbidden(None).await;
    };
    if revoked || now > expires || generation(&mut tx, &id).await? != version(token) {
        tx.rollback().await?;
        return forbidden(Some(&id)).await;
    }
    sqlx::query("UPDATE browser_sessions SET last_seen_at=$1 WHERE session_hash=$2")
        .bind(now)
        .bind(hash)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    match crate::domain::service::authenticate_actor(
        pool,
        &id,
        admin,
        "WEB_ROUTE",
        "browser_session_gate",
        ip,
    )
    .await
    {
        Ok(actor) => Ok(Some(actor)),
        Err(crate::domain::DomainError::Forbidden) => Ok(None),
        Err(_) => Err(Internal),
    }
}

pub async fn revoke(pool: &PgPool, token: &str, ip: Option<&str>) -> Result<()> {
    if token.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    let id: Option<String> = sqlx::query_scalar(
        "UPDATE browser_sessions SET revoked_at=COALESCE(revoked_at,$1)
          WHERE session_hash=$2 RETURNING employee_id",
    )
    .bind(now())
    .bind(hash(token))
    .fetch_optional(&mut *tx)
    .await?;
    transaction_audit(
        &mut tx,
        "WEB_ROUTE",
        "browser_sso_logout",
        (id.as_deref(), None),
        ip,
        None,
        "OK",
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
