use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct AuthorizationCode {
    client_id: String,
    employee_id: String,
    redirect_uri: String,
    code_challenge: String,
    family_id: Option<Uuid>,
    scope: String,
    expires_at: DateTime<Utc>,
    used_at: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct RefreshToken {
    client_id: String,
    employee_id: String,
    family_id: Uuid,
    scope: String,
    expires_at: DateTime<Utc>,
    used_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
}

fn pkce(verifier: &str, challenge: &str) -> Result<bool> {
    if !(43..=128).contains(&verifier.len())
        || !verifier
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c))
    {
        return Ok(false);
    }
    equal(
        &URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes())),
        challenge,
    )
}

struct Grant<'a> {
    service: &'a Service,
    client: String,
    ip: Option<&'a str>,
    now: DateTime<Utc>,
}

impl Service {
    pub async fn token(&self, form: &Pairs, ip: Option<&str>) -> Result<Value> {
        let field = |k| form.get(k).unwrap_or("");
        let kind = field("grant_type");
        match kind {
            "authorization_code" => {
                if ["code", "redirect_uri", "code_verifier"]
                    .iter()
                    .any(|k| field(k).is_empty())
                {
                    return Err(bad(
                        "invalid_request",
                        "code, redirect_uri, and code_verifier are required.",
                    ));
                }
            }
            "refresh_token" => {
                if field("refresh_token").is_empty() {
                    return Err(bad("invalid_request", "refresh_token is required."));
                }
            }
            _ => {
                return Err(bad(
                    "unsupported_grant_type",
                    "Only authorization_code and refresh_token grants are supported.",
                ));
            }
        }
        let client = self.authenticate_client(form).await?;
        let grant = Grant {
            service: self,
            client,
            ip,
            now: now(),
        };
        if kind == "authorization_code" {
            grant
                .exchange(field("code"), field("redirect_uri"), field("code_verifier"))
                .await
        } else {
            grant.refresh(field("refresh_token")).await
        }
    }
}

impl Grant<'_> {
    // A public client ID alone proves nothing. Charge only verified grants.
    fn check_quotas(&self, employee: &str) -> Result<()> {
        self.service
            .check_quota(Traffic::Token, Identity::Client(hash(&self.client)))?;
        self.service
            .check_quota(Traffic::Token, Identity::Account(employee.to_owned()))
    }

    async fn log(
        &self,
        action: &str,
        id: Option<&str>,
        email: Option<&str>,
        outcome: &str,
    ) -> Result<()> {
        audit(
            &self.service.pool,
            "SYSTEM",
            action,
            (id, email),
            self.ip,
            Some(&self.client),
            outcome,
        )
        .await
    }

    async fn insert(
        &self,
        conn: &mut PgConnection,
        raw: &str,
        family: Uuid,
        employee: &str,
        scope: &str,
    ) -> Result<()> {
        let expires = expiry(self.now, &self.service.settings.refresh_token_ttl_seconds)?;
        sqlx::query(
            "INSERT INTO oauth_refresh_tokens
            (token_hash,family_id,employee_id,client_id,scope,expires_at,created_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(self.service.settings.grant_hash(&self.client, raw)?)
        .bind(family)
        .bind(employee)
        .bind(&self.client)
        .bind(scope)
        .bind(expires)
        .bind(self.now)
        .execute(conn)
        .await?;
        Ok(())
    }

    fn payload(
        &self,
        id: &str,
        scope: &str,
        refresh: &str,
        family: Uuid,
        versions: (i64, i64),
    ) -> Result<Value> {
        let settings = &self.service.settings;
        let mut signer = access::AccessToken::new(settings);
        (signer.generation, signer.epoch) = versions;
        signer.family_id = Some(family);
        let token = signer.issue(id, Some(&self.client), scope, self.now)?;
        let ttl = settings
            .access_token_ttl_seconds
            .parse::<i64>()
            .map_err(|_| Internal)?;
        Ok(json!({
            "access_token": token,
            "token_type": "Bearer",
            "expires_in": ttl,
            "refresh_token": refresh,
            "scope": scope
        }))
    }

    async fn exchange(&self, code: &str, uri: &str, verifier: &str) -> Result<Value> {
        let action = "oauth_token_exchange";
        if let Some(approved) = self.service.settings.approval(&self.client)?
            && !approved.approves(uri)
        {
            return Err(bad("invalid_grant", "Client callback is not approved."));
        }
        let hash = self.service.settings.grant_hash(&self.client, code)?;
        let mut tx = self.service.pool.begin().await?;
        // Lock employee before grant, in the same order as revocation.
        sqlx::query("SELECT id FROM employees WHERE id=(SELECT employee_id FROM oauth_authorization_codes WHERE code_hash=$1) FOR SHARE")
            .bind(&hash).execute(&mut *tx).await?;
        let row: Option<AuthorizationCode> =
            sqlx::query_as("SELECT * FROM oauth_authorization_codes WHERE code_hash=$1 FOR UPDATE")
                .bind(&hash)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            self.log(action, None, None, "FORBIDDEN").await?;
            return Err(bad("invalid_grant", "Invalid authorization code."));
        };
        let id = &row.employee_id;
        crate::audit::actor(id, "");
        let generation = session::generation(&mut tx, id).await?;
        if generation != session::version(code)
            || now() >= row.expires_at
            || row.client_id != self.client
            || row.redirect_uri != uri
            || !pkce(verifier, &row.code_challenge)?
        {
            tx.rollback().await?;
            self.log(action, Some(id), None, "FORBIDDEN").await?;
            return Err(bad(
                "invalid_grant",
                "Authorization code validation or PKCE verification failed.",
            ));
        }
        if row.used_at.is_some() {
            if let Some(family) = row.family_id {
                self.revoke_family(&mut tx, family).await?;
            }
            // As with refresh reuse, an audit failure must not undo revocation.
            tx.commit().await?;
            self.log("oauth_code_replay", Some(id), None, "FORBIDDEN")
                .await?;
            return Err(bad(
                "invalid_grant",
                "Authorization code has already been used.",
            ));
        }
        self.check_quotas(id)?;
        let family = Uuid::new_v4();
        sqlx::query(
            "UPDATE oauth_authorization_codes SET used_at=$1, family_id=$2 WHERE code_hash=$3",
        )
        .bind(self.now)
        .bind(family)
        .bind(hash)
        .execute(&mut *tx)
        .await?;
        let emp = session::employee(&mut tx, id).await?;
        let email = emp.as_ref().map(|a| a.work_email.as_str());
        if !emp.as_ref().is_some_and(|a| a.status == "ACTIVE") {
            tx.rollback().await?;
            self.log(action, Some(id), email, "FORBIDDEN").await?;
            return Err(OAuthError::Protocol(
                StatusCode::FORBIDDEN,
                "invalid_grant",
                "Access denied.".into(),
            ));
        }
        let refresh = session::versioned(random::<40>("rt_")?, generation);
        self.insert(&mut tx, &refresh, family, id, &row.scope)
            .await?;
        let versions = session::versions(&mut tx, id).await?;
        let response = self.payload(id, &row.scope, &refresh, family, versions)?;
        transaction_audit(
            &mut tx,
            "SYSTEM",
            action,
            (Some(id), email),
            self.ip,
            Some(&self.client),
            "OK",
        )
        .await?;
        tx.commit().await?;
        Ok(response)
    }

    async fn revoke_family(&self, conn: &mut PgConnection, family: Uuid) -> Result<()> {
        sqlx::query(
            "UPDATE oauth_refresh_tokens SET revoked_at=COALESCE(revoked_at,$1) WHERE family_id=$2",
        )
        .bind(self.now)
        .bind(family)
        .execute(conn)
        .await?;
        Ok(())
    }

    async fn refresh(&self, raw: &str) -> Result<Value> {
        let mut tx = self.service.pool.begin().await?;
        let token_hash = self.service.settings.grant_hash(&self.client, raw)?;
        // Serialize rotations with each other and with exchange's employee SHARE lock.
        // A family update must see any successor committed while it waited (ADR-173).
        sqlx::query("SELECT id FROM employees WHERE id=(SELECT employee_id FROM oauth_refresh_tokens WHERE token_hash=$1) FOR NO KEY UPDATE")
            .bind(&token_hash).execute(&mut *tx).await?;
        let row: Option<RefreshToken> =
            sqlx::query_as("SELECT * FROM oauth_refresh_tokens WHERE token_hash=$1 FOR UPDATE")
                .bind(&token_hash)
                .fetch_optional(&mut *tx)
                .await?;
        let row = row.filter(|r| r.client_id == self.client);
        let mut email = None;
        let result = if let Some(r) = &row {
            crate::audit::actor(&r.employee_id, "");
            if r.used_at.is_some() || r.revoked_at.is_some() {
                self.revoke_family(&mut tx, r.family_id).await?;
                Err(bad(
                    "invalid_grant",
                    "Refresh token reuse detected; session revoked.",
                ))
            } else if self.now > r.expires_at {
                sqlx::query(
                    "UPDATE oauth_refresh_tokens
                     SET revoked_at=COALESCE(revoked_at,$1) WHERE token_hash=$2",
                )
                .bind(self.now)
                .bind(&token_hash)
                .execute(&mut *tx)
                .await?;
                Err(bad("invalid_grant", "Refresh token expired."))
            } else {
                let actor = session::employee(&mut tx, &r.employee_id).await?;
                let active = actor.as_ref().is_some_and(|a| a.status == "ACTIVE");
                email = actor.map(|a| a.work_email);
                let generation = session::generation(&mut tx, &r.employee_id).await?;
                if !active || generation != session::version(raw) {
                    self.revoke_family(&mut tx, r.family_id).await?;
                    Err(bad("invalid_grant", "Access denied."))
                } else {
                    self.check_quotas(&r.employee_id)?;
                    let next = session::versioned(random::<40>("rt_")?, generation);
                    sqlx::query(
                        "UPDATE oauth_refresh_tokens
                         SET used_at=$1,replaced_by_hash=$2 WHERE token_hash=$3",
                    )
                    .bind(self.now)
                    .bind(self.service.settings.grant_hash(&self.client, &next)?)
                    .bind(&token_hash)
                    .execute(&mut *tx)
                    .await?;
                    self.insert(&mut tx, &next, r.family_id, &r.employee_id, &r.scope)
                        .await?;
                    let versions = session::versions(&mut tx, &r.employee_id).await?;
                    Ok(self.payload(&r.employee_id, &r.scope, &next, r.family_id, versions)?)
                }
            }
        } else {
            Err(bad("invalid_grant", "Invalid refresh token."))
        };
        let action = "oauth_token_refresh";
        let id = row.as_ref().map(|r| r.employee_id.as_str());
        if result.is_err() {
            // Even if the audit sink fails, a reused family must stay revoked.
            tx.commit().await?;
            self.log(action, id, email.as_deref(), "FORBIDDEN").await?;
        } else {
            transaction_audit(
                &mut tx,
                "SYSTEM",
                action,
                (id, email.as_deref()),
                self.ip,
                Some(&self.client),
                "OK",
            )
            .await?;
            tx.commit().await?;
        }
        result
    }
}
