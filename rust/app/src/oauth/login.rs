use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::collections::HashMap;

pub struct GoogleStart {
    pub url: String,
    pub binding: Option<String>,
}

pub enum GoogleResult {
    Session(Callback),
    Consent {
        name: String,
        email: String,
        recipient: String,
        client_id: String,
        redirect: String,
        scope: String,
        csrf: String,
    },
}

pub(super) struct Pending {
    login: LoginState,
    employee: String,
    email: String,
    epoch: i64,
}

fn store_pending(
    grants: &mut HashMap<String, Pending>,
    key: String,
    pending: Pending,
    now: DateTime<Utc>,
) -> Result<()> {
    // Replace the employee's previous decision before checking the global cap.
    grants.retain(|_, grant| grant.login.expires_at > now && grant.employee != pending.employee);
    if grants.len() >= 1024 {
        return Err(OAuthError::Limited);
    }
    grants.insert(key, pending);
    Ok(())
}

// Google sees only a digest of the browser secret. The database stores
// the usual hash of state. Neither value can serve as the cookie.
fn bound_state(secret: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, secret.as_bytes()))
}

fn start_state(bound: bool) -> Result<(String, Option<String>)> {
    if bound {
        let secret = random::<32>("bs_")?;
        Ok((bound_state(&secret), Some(secret)))
    } else {
        Ok((random::<32>("")?, None))
    }
}

fn consent_key(binding: &str, csrf: &str) -> String {
    hash(&format!("{binding}:{csrf}"))
}

pub enum Start {
    Google(GoogleStart),
    Picker(String, Option<String>),
}

pub struct Callback {
    pub url: String,
    pub cookie: Option<String>,
}

#[derive(sqlx::FromRow)]
#[cfg_attr(test, derive(Default))]
struct LoginState {
    nonce: String,
    flow_type: String,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    client_state: Option<String>,
    code_challenge: Option<String>,
    scope: String,
    resource: Option<String>,
    browser_next_url: Option<String>,
    expires_at: DateTime<Utc>,
}

impl LoginState {
    /// The client's callback with an answer to its request (RFC 6749, 4.1.2).
    fn answer(&self, name: &str, value: &str) -> Result<Callback> {
        let uri = self.redirect_uri.as_deref().ok_or(Internal)?;
        let mut params = vec![(name, value)];
        if let Some(state) = self.client_state.as_deref().filter(|v| !v.is_empty()) {
            params.push(("state", state))
        }
        let sep = if uri.contains('?') { '&' } else { '?' };
        Ok(Callback {
            url: format!("{uri}{sep}{}", urlencode(&params)),
            cookie: None,
        })
    }
}

impl Service {
    pub async fn authorize(&self, query: &Pairs, ip: Option<&str>) -> Result<Start> {
        let id = query.get("client_id").unwrap_or("");
        let uri = query.get("redirect_uri").unwrap_or("");
        if let Some(approved) = self.settings.approval(id)?
            && !approved.approves(uri)
        {
            return Err(bad(
                "invalid_redirect_uri",
                "Client callback is not approved.",
            ));
        }
        let client = self.resolve(id).await?;
        if !urls::matches_redirect(uri, &client.redirect_uris)? {
            return Err(bad(
                "invalid_redirect_uri",
                "redirect_uri does not match any registered URI for this client.",
            ));
        }
        if query.get("response_type") != Some("code") {
            return Err(bad(
                "unsupported_response_type",
                "Only response_type=code is supported.",
            ));
        }
        let challenge = query.get("code_challenge").unwrap_or("");
        if query.get("code_challenge_method") != Some("S256") || challenge.chars().count() < 43 {
            return Err(bad(
                "invalid_request",
                "PKCE with code_challenge_method=S256 is required.",
            ));
        }
        let resource = self.settings.mcp_resource_url();
        if let Some(r) = query.get("resource").filter(|v| !v.is_empty())
            && ![resource.as_str(), self.settings.public_issuer()]
                .contains(&r.trim_end_matches('/'))
        {
            return Err(bad(
                "invalid_target",
                "Requested resource does not match this MCP resource server.",
            ));
        }
        let scope = query
            .get("scope")
            .map(strip)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SCOPE);
        let (state, binding) = start_state(!self.dev_login())?;
        let nonce = random::<32>("")?;
        let now = now();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO oauth_login_states
           (state_hash, nonce, flow_type, client_id, redirect_uri, client_state, code_challenge,
            code_challenge_method, scope, resource, expires_at, created_at)
            VALUES ($1,$2,'MCP_OAUTH',$3,$4,$5,$6,'S256',$7,$8,$9,$10)",
        )
        .bind(hash(&state))
        .bind(&nonce)
        .bind(client.client_id)
        .bind(uri)
        .bind(query.get("state"))
        .bind(challenge)
        .bind(scope)
        .bind(resource)
        .bind(expiry(now, &self.settings.login_state_ttl_seconds)?)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let start = if self.dev_login() {
            Start::Picker(state, client.client_name)
        } else {
            Start::Google(GoogleStart {
                url: self.google_url(&state, &nonce)?,
                binding,
            })
        };
        transaction_audit(
            &mut tx,
            "WEB_ROUTE",
            "oauth_authorize_start",
            (None, None),
            ip,
            None,
            "OK",
        )
        .await?;
        tx.commit().await?;
        Ok(start)
    }

    pub async fn browser_login(&self, next: &str, ip: Option<&str>) -> Result<GoogleStart> {
        let (state, binding) = start_state(self.settings.oauth_clients.is_some())?;
        let nonce = random::<32>("")?;
        let url = self.google_url(&state, &nonce)?;
        let now = now();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO oauth_login_states
            (state_hash, nonce, flow_type, browser_next_url, expires_at, created_at)
            VALUES ($1,$2,'BROWSER_SSO',$3,$4,$5)",
        )
        .bind(hash(&state))
        .bind(&nonce)
        .bind(safe_next(next))
        .bind(expiry(now, &self.settings.login_state_ttl_seconds)?)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        transaction_audit(
            &mut tx,
            "WEB_ROUTE",
            "browser_login_start",
            (None, None),
            ip,
            None,
            "OK",
        )
        .await?;
        tx.commit().await?;
        Ok(GoogleStart { url, binding })
    }
    // The state is consumed even if verification or the live employee check fails.
    async fn consume(
        &self,
        state: &str,
        dev: bool,
        ip: Option<&str>,
    ) -> Result<(LoginState, DateTime<Utc>)> {
        let row: Option<LoginState> = sqlx::query_as(
            "DELETE FROM oauth_login_states
            WHERE state_hash=$1 AND (NOT $2 OR flow_type='MCP_OAUTH') RETURNING *",
        )
        .bind(hash(state))
        .bind(dev)
        .fetch_optional(&self.pool)
        .await?;
        let now = now();
        if let Some(row) = row.filter(|r| now <= r.expires_at) {
            return Ok((row, now));
        }
        if dev {
            return Err(bad(
                "invalid_request",
                "Authorization state is invalid or expired. Please reconnect.",
            ));
        }
        audit(
            &self.pool,
            "WEB_ROUTE",
            "google_oidc_callback",
            (None, None),
            ip,
            None,
            "FORBIDDEN",
        )
        .await?;
        Err(bad(
            "invalid_request",
            "Login state is invalid or expired. Please start again.",
        ))
    }

    pub async fn google_callback(
        &self,
        state: &str,
        code: &str,
        binding: Option<&str>,
        ip: Option<&str>,
    ) -> Result<GoogleResult> {
        if state.is_empty() || code.is_empty() {
            return Err(bad("invalid_request", "Missing state or code parameter."));
        }
        let (login, now) = self.consume(state, false, ip).await?;
        let mcp = login.flow_type == "MCP_OAUTH";
        if (mcp || self.settings.oauth_clients.is_some())
            && !binding.is_some_and(|secret| bound_state(secret) == state)
        {
            audit(
                &self.pool,
                "WEB_ROUTE",
                "google_oidc_callback",
                (None, None),
                ip,
                login.client_id.as_deref(),
                "FORBIDDEN",
            )
            .await?;
            return Err(denied("Access denied."));
        }
        let identity = self.verify_callback(code, &login.nonce).await?;
        let email = identity.email;
        // An enrolled subject cannot acquire another account by recycling
        // its address. Only the legacy, unbound non-production flow uses email alone.
        let row: Option<(String, String, bool, i64, String)> = sqlx::query_as(
            "SELECT e.id,e.work_email,e.status='ACTIVE' AND
                CASE WHEN i.employee_id IS NOT NULL THEN i.issuer=$2 AND i.subject=$3
                ELSE NOT $4 AND COALESCE(v.generation,0)=0 AND NOT EXISTS (
                    SELECT FROM employee_google_identities WHERE issuer=$2 AND subject=$3)
                END, COALESCE(v.consent_epoch,0), e.full_name
             FROM employees e LEFT JOIN employee_google_identities i ON i.employee_id=e.id
             LEFT JOIN employee_credential_versions v ON v.employee_id=e.id
             WHERE lower(e.work_email)=lower($1)",
        )
        .bind(&email)
        .bind(identity.issuer)
        .bind(identity.subject)
        .bind(self.settings.oauth_clients.is_some())
        .fetch_optional(&self.pool)
        .await?;
        let Some((id, work_email, _, epoch, name)) = row.as_ref().filter(|r| r.2) else {
            audit(
                &self.pool,
                "WEB_ROUTE",
                "google_oidc_callback",
                (row.as_ref().map(|r| r.0.as_str()), Some(&email)),
                ip,
                None,
                "FORBIDDEN",
            )
            .await?;
            return Err(denied("Access denied."));
        };
        crate::audit::actor(id, work_email);
        if mcp {
            let client_id = login.client_id.clone().ok_or(Internal)?;
            let redirect = login.redirect_uri.clone().ok_or(Internal)?;
            let recipient = match self.settings.approval(&client_id)? {
                Some(approved) if approved.approves(&redirect) => approved.name.clone(),
                Some(_) => return Err(denied("Access denied.")),
                None => client_id.clone(),
            };
            let scope = login.scope.clone();
            let csrf = random::<32>("")?;
            let key = consent_key(binding.ok_or(Internal)?, &csrf);
            let mut grants = self.pending.lock().map_err(|_| Internal)?;
            store_pending(
                &mut grants,
                key,
                Pending {
                    login,
                    employee: id.clone(),
                    email: work_email.clone(),
                    epoch: *epoch,
                },
                now,
            )?;
            Ok(GoogleResult::Consent {
                name: name.clone(),
                email: work_email.clone(),
                recipient,
                client_id,
                redirect,
                scope,
                csrf,
            })
        } else {
            self.issue_session(
                login.browser_next_url.as_deref().unwrap_or(""),
                (id, work_email, Some(*epoch)),
                ip,
                now,
                "browser_sso_login",
            )
            .await
            .map(GoogleResult::Session)
        }
    }

    pub async fn consent(
        &self,
        binding: Option<&str>,
        form: &Pairs,
        ip: Option<&str>,
    ) -> Result<Callback> {
        let reject = || denied("Access denied.");
        let key = consent_key(
            binding.ok_or_else(reject)?,
            form.get("csrf_token").ok_or_else(reject)?,
        );
        // Remove under the lock before any await. Neither denial nor failure can be replayed.
        let grant = self
            .pending
            .lock()
            .map_err(|_| Internal)?
            .remove(&key)
            .ok_or_else(reject)?;
        let now = now();
        let id = &grant.employee;
        let email = &grant.email;
        let client = grant.login.client_id.as_deref().ok_or(Internal)?;
        if form.get("decision") != Some("allow")
            || now >= grant.login.expires_at
            || !session::employee(&mut *self.pool.acquire().await?, id)
                .await?
                .is_some_and(|a| a.status == "ACTIVE" && a.work_email == *email)
        {
            audit(
                &self.pool,
                "WEB_ROUTE",
                "oauth_authorize",
                (Some(id), Some(email)),
                ip,
                Some(client),
                "FORBIDDEN",
            )
            .await?;
            if form.get("decision") == Some("deny") {
                return grant.login.answer("error", "access_denied");
            }
            return Err(reject());
        }
        self.issue_code(
            grant.login,
            (id, email, Some(grant.epoch)),
            ip,
            now,
            "oauth_authorize",
        )
        .await
    }

    pub fn require_dev(&self) -> Result<()> {
        if !self.dev_login() {
            return Err(denied("Dev login is disabled."));
        }
        Ok(())
    }

    pub async fn dev_complete(
        &self,
        form: &Pairs,
        mcp: bool,
        ip: Option<&str>,
    ) -> Result<Callback> {
        self.require_dev()?;
        let (login, now) = if mcp {
            let state = form
                .get("state")
                .filter(|v| !v.is_empty())
                .ok_or_else(|| bad("invalid_request", "Missing state parameter."))?;
            let (row, now) = self.consume(state, true, ip).await?;
            (Some(row), now)
        } else {
            (None, now())
        };
        let id = strip(form.get("employee_id").unwrap_or(""));
        let actor = session::employee(&mut *self.pool.acquire().await?, id)
            .await?
            .inspect(|a| crate::audit::actor(&a.id, &a.work_email))
            .filter(|a| a.status == "ACTIVE")
            .ok_or_else(|| denied("Access denied."))?;
        let employee = (&*actor.id, &*actor.work_email, None);
        if let Some(login) = login {
            self.issue_code(login, employee, ip, now, "dev_oauth_authorize")
                .await
        } else {
            self.issue_session(
                form.get("next").unwrap_or(""),
                employee,
                ip,
                now,
                "dev_browser_login",
            )
            .await
        }
    }

    // Hold the employee row through issuance. Read the version in a fresh
    // statement after waiting for any concurrent revocation to commit.
    async fn lock_login(
        &self,
        id: &str,
        email: &str,
        epoch: Option<i64>,
        action: &str,
        ip: Option<&str>,
        client: Option<&str>,
    ) -> Result<(sqlx::Transaction<'static, sqlx::Postgres>, i64)> {
        let mut tx = self.pool.begin().await?;
        let employee = sqlx::query(
            "SELECT id FROM employees WHERE id=$1 AND work_email=$2 AND status='ACTIVE' FOR SHARE",
        )
        .bind(id)
        .bind(email)
        .fetch_optional(&mut *tx)
        .await?;
        let (generation, live_epoch): (i64, i64) = sqlx::query_as(
            "SELECT generation, consent_epoch FROM employee_credential_versions
             WHERE employee_id=$1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or_default();
        if employee.is_none() || epoch.is_some_and(|value| value != live_epoch) {
            // Release the lock and connection before the standalone denial audit.
            tx.rollback().await?;
            audit(
                &self.pool,
                "WEB_ROUTE",
                action,
                (Some(id), Some(email)),
                ip,
                client,
                "FORBIDDEN",
            )
            .await?;
            return Err(denied("Access denied."));
        }
        Ok((tx, generation))
    }

    async fn issue_code(
        &self,
        login: LoginState,
        (id, email, epoch): (&str, &str, Option<i64>),
        ip: Option<&str>,
        now: DateTime<Utc>,
        action: &str,
    ) -> Result<Callback> {
        let (mut tx, generation) = self
            .lock_login(id, email, epoch, action, ip, login.client_id.as_deref())
            .await?;
        let code = session::versioned(random::<32>("ac_")?, generation);
        let callback = login.answer("code", &code)?;
        sqlx::query(
            "INSERT INTO oauth_authorization_codes
            (code_hash,client_id,employee_id,redirect_uri,code_challenge,
             code_challenge_method,scope,resource,expires_at,created_at)
            VALUES ($1,$2,$3,$4,$5,'S256',$6,$7,$8,$9)",
        )
        .bind(
            self.settings
                .grant_hash(login.client_id.as_deref().ok_or(Internal)?, &code)?,
        )
        .bind(&login.client_id)
        .bind(id)
        .bind(login.redirect_uri)
        .bind(login.code_challenge)
        .bind(login.scope)
        .bind(login.resource)
        .bind(expiry(now, &self.settings.auth_code_ttl_seconds)?)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        transaction_audit(
            &mut tx,
            "WEB_ROUTE",
            action,
            (Some(id), Some(email)),
            ip,
            login.client_id.as_deref(),
            "OK",
        )
        .await?;
        tx.commit().await?;
        Ok(callback)
    }

    async fn issue_session(
        &self,
        next: &str,
        (id, email, epoch): (&str, &str, Option<i64>),
        ip: Option<&str>,
        now: DateTime<Utc>,
        action: &str,
    ) -> Result<Callback> {
        let denial_action = if epoch.is_some() {
            "google_oidc_callback"
        } else {
            action
        };
        let (mut tx, generation) = self
            .lock_login(id, email, epoch, denial_action, ip, None)
            .await?;
        let token = session::versioned(random::<32>("bs_")?, generation);
        sqlx::query(
            "INSERT INTO browser_sessions
            (session_hash, employee_id, expires_at, created_at, last_seen_at)
            VALUES ($1,$2,$3,$4,$4)",
        )
        .bind(hash(&token))
        .bind(id)
        .bind(expiry(now, &self.settings.browser_session_ttl_seconds)?)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        transaction_audit(
            &mut tx,
            "WEB_ROUTE",
            action,
            (Some(id), Some(email)),
            ip,
            Some(id),
            "OK",
        )
        .await?;
        tx.commit().await?;
        Ok(Callback {
            url: safe_next(next).into(),
            cookie: Some(token),
        })
    }
}

#[test]
fn replacement_reuses_the_employee_slot_at_capacity() {
    let now = now();
    let grant = |id: usize| Pending {
        employee: id.to_string(),
        email: format!("employee-{id}@example.test"),
        epoch: 0,
        login: LoginState {
            expires_at: now + TimeDelta::minutes(1),
            ..Default::default()
        },
    };
    let mut full = (0..1024).map(|id| (id.to_string(), grant(id))).collect();
    assert!(store_pending(&mut full, "replacement".into(), grant(0), now).is_ok());
    assert_eq!(full.len(), 1024);
    assert!(!full.contains_key("0"));
    assert!(full.contains_key("replacement"));
    assert!(matches!(
        store_pending(&mut full, "extra".into(), grant(1024), now),
        Err(OAuthError::Limited)
    ));
}
