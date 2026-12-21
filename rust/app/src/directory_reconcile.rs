//! Read-only Google Workspace Directory sync. Finish all pages before making
//! any changes, then commit each suspension together with its audit entry.
//! B7 (ADR-132): a reply that cannot be trusted aborts the whole batch first.
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fmt, fs,
    time::Duration,
};

use chrono::{DateTime, Utc};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::{Client, StatusCode, Url, redirect};
use serde_json::json;
use sqlx::PgPool;

use crate::{
    domain::{
        DomainError,
        service::{
            DirectoryChange, StatusChange, Team, active_hr_emails, audit_standalone,
            change_employee_status, sign_out_last_hr_admin,
        },
    },
    pycompat::{
        json::{self, Decoded},
        text::{lower, strip},
        web::urlencode,
    },
    settings::Settings,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
enum State {
    Active,
    Suspended,
    Archived,
}

/// B7 (ADR-132): a Directory reply that cannot be trusted to suspend anyone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unsafe {
    Empty,
    BrokenPagination,
    ConflictingIdentity,
    IncompleteReply,
    SuspiciousDrop,
}

impl Unsafe {
    fn audit_target(self) -> &'static str {
        match self {
            Self::Empty => "empty_directory_abort",
            Self::BrokenPagination => "directory_abort:BROKEN_PAGINATION",
            Self::ConflictingIdentity => "directory_abort:CONFLICTING_IDENTITY",
            Self::IncompleteReply => "directory_abort:INCOMPLETE_REPLY",
            Self::SuspiciousDrop => "directory_abort:SUSPICIOUS_DROP",
        }
    }

    /// The HR alert line: fixed text, nothing from the Directory.
    pub fn alert_line(self) -> &'static str {
        match self {
            Self::Empty => "The Directory returned no users, so no status was changed.",
            Self::BrokenPagination => {
                "The Directory returned broken pagination, so no status was changed."
            }
            Self::ConflictingIdentity => {
                "Two Directory users share an email address, so no status was changed."
            }
            Self::IncompleteReply => {
                "The Directory returned an incomplete reply, so no status was changed."
            }
            Self::SuspiciousDrop => {
                "Too many active employees are missing from the Directory, so no status was changed. \
                 Check the Directory; if the drop is real, suspend the leavers in the HR admin UI \
                 so that the next cycle completes."
            }
        }
    }
}

impl fmt::Display for Unsafe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str(
                "Google Directory returned zero users; aborting reconcile to prevent mass suspension.",
            ),
            other => write!(
                f,
                "Unsafe Google Directory reply ({}); aborting reconcile before any status change.",
                other.audit_target()
            ),
        }
    }
}

impl Error for Unsafe {}

// Fixed share; make it a setting if a real roster needs another bound.
/// More than this share of active employees missing from a complete reply is a suspicious drop.
fn suspicious_drop(missing: usize, checked: usize) -> bool {
    missing > 1 && missing * 4 > checked
}

/// Consecutive empty pages with a next token before the scan counts as broken pagination.
const MAX_EMPTY_PAGES: usize = 100;

/// Every page of one Directory scan: each address with its user's position and state.
#[derive(Default)]
struct Snapshot {
    states: HashMap<String, (usize, State)>,
    users: usize,
    tokens: HashSet<String>,
    /// Consecutive empty pages that still promise more.
    empty_pages: usize,
}

impl Snapshot {
    fn state(&self, email: &str) -> Option<State> {
        self.states
            .get(&lower(strip(email)))
            .map(|(_, state)| *state)
    }
}

// Measured with nested arrays around a scalar in each of the three JSON
// inputs to python -I -m hr_leave_mcp.reconcile_job --once.
const JSON_DEPTH: usize = 9994;
const SCOPE: &str = "https://www.googleapis.com/auth/admin.directory.user.readonly";

pub struct GoogleAdminSdkDirectoryClient<'a> {
    service_account_raw: &'a str,
    delegated_admin: &'a str,
    domain: &'a str,
    token_endpoint: &'a str,
    directory_url: &'a str,
    timeout: Duration,
}

pub fn build_directory_client_from_settings(
    settings: &Settings,
) -> GoogleAdminSdkDirectoryClient<'_> {
    GoogleAdminSdkDirectoryClient {
        service_account_raw: &settings.google_directory_service_account_json,
        delegated_admin: strip(&settings.google_directory_delegated_admin),
        domain: strip(&settings.google_workspace_domain),
        token_endpoint: &settings.google_token_endpoint,
        directory_url: &settings.google_directory_users_url,
        timeout: Duration::from_secs(15),
    }
}

fn string(value: &Decoded) -> Result<String> {
    value.string_codes().ok_or("Expected a string")?;
    json::value_str(value, JSON_DEPTH).map_err(|_| "Invalid Unicode in Google response".into())
}

impl GoogleAdminSdkDirectoryClient<'_> {
    fn http(&self) -> Result<Client> {
        Ok(Client::builder()
            .redirect(redirect::Policy::none())
            .connect_timeout(self.timeout)
            .read_timeout(self.timeout)
            .build()?)
    }

    fn load_service_account(&self) -> Result<Decoded> {
        let raw = strip(self.service_account_raw);
        if raw.is_empty() {
            return Err("GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON is not configured.".into());
        }
        let file;
        let source = if raw.starts_with('{') {
            raw
        } else {
            file = fs::read_to_string(raw)?;
            &file
        };
        json::loads_str(source, JSON_DEPTH).map_err(|_| "Invalid service account JSON".into())
    }

    fn assertion_claims(&self, sa: &Decoded, now: i64) -> Result<serde_json::Value> {
        Ok(json!({
            "iss": string(&sa.get("client_email").ok_or("Missing client_email")?)?,
            "sub": self.delegated_admin,
            "scope": SCOPE,
            "aud": self.token_endpoint,
            "iat": now,
            "exp": now + 300,
        }))
    }

    pub fn validate_credentials(&self) -> Result<()> {
        let sa = self.load_service_account()?;
        let email = string(&sa.get("client_email").ok_or("Missing client_email")?)?;
        email.parse::<lettre::Address>()?;
        self.sign_assertion(&sa)?;
        Ok(())
    }

    fn sign_assertion(&self, sa: &Decoded) -> Result<String> {
        if self.delegated_admin.is_empty() || self.domain.is_empty() {
            return Err(
                "GOOGLE_DIRECTORY_DELEGATED_ADMIN and GOOGLE_WORKSPACE_DOMAIN are required.".into(),
            );
        }
        let claims = self.assertion_claims(sa, Utc::now().timestamp())?;
        let pem = string(&sa.get("private_key").ok_or("Missing private_key")?)?;
        Ok(encode(
            &Header::new(Algorithm::RS256),
            &claims,
            &EncodingKey::from_rsa_pem(pem.as_bytes())?,
        )?)
    }

    async fn mint_ephemeral_access_token(&self, sa: &Decoded) -> Result<String> {
        let assertion = self.sign_assertion(sa)?;
        let response = self
            .http()?
            .post(self.token_endpoint)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", &assertion),
            ])
            .send()
            .await?;
        let payload = read_response(response, "Google token exchange").await?;
        let token = payload
            .get("access_token")
            .filter(|v| v.string_codes().is_some_and(|s| !s.is_empty()))
            .ok_or("Google token response missing access_token.")?;
        string(&token)
    }

    async fn fetch_user_states(&self) -> Result<Snapshot> {
        let sa = self.load_service_account()?;
        let access_token = self.mint_ephemeral_access_token(&sa).await?;
        let client = self.http()?;
        let mut url = Url::parse(self.directory_url)?;
        let mut snapshot = Snapshot::default();
        let mut page_token: Option<String> = None;
        loop {
            let mut params = vec![
                ("domain", self.domain),
                ("projection", "basic"),
                ("maxResults", "500"),
            ];
            if let Some(token) = &page_token {
                params.push(("pageToken", token));
            }
            // httpx replaces the configured query and uses Python's quote_plus.
            url.set_query(Some(&urlencode(&params)));
            let response = client
                .get(url.clone())
                .bearer_auth(&access_token)
                .send()
                .await?;
            let payload = read_response(response, "Google Directory API").await?;
            match read_users(&payload, &mut snapshot)? {
                Some(token) => page_token = Some(token),
                None => return Ok(snapshot),
            }
        }
    }
}

async fn read_response(response: reqwest::Response, service: &str) -> Result<Decoded> {
    if response.status() != StatusCode::OK {
        return Err(format!("{service} returned HTTP {}.", response.status().as_u16()).into());
    }
    let payload = json::loads(&response.bytes().await?, JSON_DEPTH)
        .map_err(|_| "Invalid JSON from Google")?;
    if payload.items().is_none() {
        return Err("Expected a Google response object".into());
    }
    Ok(payload)
}

/// Reads one page into the snapshot and returns the next page's token.
fn read_users(payload: &Decoded, snapshot: &mut Snapshot) -> Result<Option<String>> {
    // Only a missing key or "" ends the scan; any other non-string token is broken.
    let next = match payload.get("nextPageToken") {
        None => None,
        Some(token) if token.string_codes().is_some_and(<[u32]>::is_empty) => None,
        Some(token) => {
            let token = string(&token).map_err(|_| Unsafe::BrokenPagination)?;
            if !snapshot.tokens.insert(token.clone()) {
                return Err(Unsafe::BrokenPagination.into());
            }
            Some(token)
        }
    };
    let users: Vec<Decoded> = match payload.get("users") {
        None => vec![],
        Some(users) => users.elements().ok_or(Unsafe::IncompleteReply)?.collect(),
    };
    // Short and empty pages may come before the end (AIP-158); a long empty run is broken.
    if users.is_empty() && next.is_some() {
        snapshot.empty_pages += 1;
        if snapshot.empty_pages >= MAX_EMPTY_PAGES {
            return Err(Unsafe::BrokenPagination.into());
        }
    } else {
        snapshot.empty_pages = 0;
    }
    for user in users {
        if user.items().is_none() {
            return Err(Unsafe::IncompleteReply.into());
        }
        let state = if user.get("suspended").is_some_and(|v| v.is_truthy()) {
            State::Suspended
        } else if user.get("archived").is_some_and(|v| v.is_truthy()) {
            State::Archived
        } else {
            State::Active
        };
        let address = |email: Decoded| -> Result<String> {
            if email.string_codes().is_none() {
                return Err(Unsafe::IncompleteReply.into());
            }
            let value = string(&email)?;
            let email = strip(&value);
            if email.is_empty() {
                return Err(Unsafe::IncompleteReply.into());
            }
            Ok(lower(email))
        };
        let mut addresses = HashSet::new();
        addresses.insert(address(
            user.get("primaryEmail").ok_or(Unsafe::IncompleteReply)?,
        )?);
        if let Some(aliases) = user.get("aliases").filter(Decoded::is_truthy) {
            for alias in aliases.elements().ok_or(Unsafe::IncompleteReply)? {
                addresses.insert(address(alias)?);
            }
        }
        let index = snapshot.users;
        snapshot.users += 1;
        for email in addresses {
            if snapshot.states.insert(email, (index, state)).is_some() {
                return Err(Unsafe::ConflictingIdentity.into());
            }
        }
    }
    Ok(next)
}

/// A cycle that failed after committing some changes, which still need their alert.
#[derive(Debug)]
pub struct Unfinished {
    pub error: String,
    pub done: ReconcileResult,
}

impl fmt::Display for Unfinished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.error)
    }
}

impl Error for Unfinished {}

#[derive(Debug)]
pub struct ReconcileResult {
    pub checked_active_count: usize,
    pub suspended_employee_ids: Vec<String>,
    pub unchanged_count: usize,
    /// The last active HR admin, kept ACTIVE but signed out (B7).
    pub protected_ids: Vec<String>,
    /// Suspended managers whose direct reports now need a new manager (B7).
    pub stranded: Vec<(String, Team)>,
}

pub struct DirectoryReconcileService<'a> {
    db: &'a PgPool,
    directory: GoogleAdminSdkDirectoryClient<'a>,
}

impl<'a> DirectoryReconcileService<'a> {
    pub fn new(db: &'a PgPool, directory: GoogleAdminSdkDirectoryClient<'a>) -> Self {
        Self { db, directory }
    }

    pub async fn run_once(&self) -> Result<ReconcileResult> {
        let active_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, work_email FROM employees WHERE status = 'ACTIVE' ORDER BY id ASC",
        )
        .fetch_all(self.db)
        .await?;
        let checked = active_rows.len();
        let snapshot = match self.directory.fetch_user_states().await {
            Ok(snapshot) if checked > 0 && snapshot.states.is_empty() => Err(Unsafe::Empty.into()),
            result => result,
        };
        let changes = snapshot.and_then(|snapshot| {
            let changes: Vec<(String, String, &str)> = active_rows
                .into_iter()
                .filter_map(|(id, email)| {
                    let cause = match snapshot.state(&email) {
                        Some(State::Active) => return None,
                        Some(State::Suspended) => "SUSPENDED_IN_DIRECTORY",
                        Some(State::Archived) => "ARCHIVED_IN_DIRECTORY",
                        None => "MISSING_FROM_DIRECTORY",
                    };
                    Some((id, lower(strip(&email)), cause))
                })
                .collect();
            let missing = changes
                .iter()
                .filter(|(_, _, c)| c.starts_with("MISSING"))
                .count();
            if suspicious_drop(missing, checked) {
                return Err(Unsafe::SuspiciousDrop.into());
            }
            Ok(changes)
        });
        let changes = match changes {
            Err(e) => {
                if let Some(unsafe_reply) = e.downcast_ref::<Unsafe>() {
                    self.audit_standalone(unsafe_reply.audit_target(), "VALIDATION_ERROR")
                        .await?;
                }
                return Err(e);
            }
            Ok(changes) => changes,
        };
        let mut done = ReconcileResult {
            checked_active_count: checked,
            suspended_employee_ids: vec![],
            unchanged_count: checked,
            protected_ids: vec![],
            stranded: vec![],
        };
        // Whatever committed before a failure still reaches this cycle's alert.
        match self.apply(changes, &mut done).await {
            Ok(()) => Ok(done),
            Err(error) => Err(Unfinished {
                error: error.to_string(),
                done,
            }
            .into()),
        }
    }

    async fn apply(
        &self,
        changes: Vec<(String, String, &str)>,
        done: &mut ReconcileResult,
    ) -> Result<()> {
        for (id, email, cause) in changes {
            let change = DirectoryChange {
                email: &email,
                cause,
            };
            match change_employee_status(
                self.db,
                None,
                &id,
                "SUSPENDED",
                "SYSTEM",
                None,
                Some(change),
            )
            .await
            {
                Ok(StatusChange { changed: false, .. }) => {
                    eprintln!("Skipped an employee changed since the Directory snapshot");
                }
                Ok(StatusChange { team, .. }) => {
                    if let Some(team) = team {
                        done.stranded.push((id.clone(), team));
                    }
                    done.suspended_employee_ids.push(id);
                }
                // The last active HR admin stays ACTIVE (its VALIDATION_ERROR row is written),
                // but loses every session, grant and access token, and the Directory blocks a
                // new login. Every cycle repeats this while the Directory keeps them disabled.
                Err(DomainError::Validation(message)) => {
                    if !sign_out_last_hr_admin(self.db, &id, &email)
                        .await
                        .map_err(|e| e.message().to_string())?
                    {
                        return Err(message.into());
                    }
                    done.protected_ids.push(id);
                }
                Err(e) => return Err(e.message().into()),
            }
        }
        let checked = done.checked_active_count;
        let suspended = done.suspended_employee_ids.len();
        done.unchanged_count = checked - suspended;
        self.audit_standalone(&format!("checked={checked}:suspended={suspended}"), "OK")
            .await?;
        eprintln!("Google Directory reconcile complete: checked={checked} suspended={suspended}");
        Ok(())
    }

    /// When the last complete cycle finished, for the missing-cycle alert.
    pub async fn last_completed(&self) -> Result<Option<DateTime<Utc>>> {
        Ok(sqlx::query_scalar(
            "SELECT max(timestamp_utc) FROM audit_log
            WHERE action_name = 'google_directory_reconcile' AND outcome = 'OK'
            AND target_record_id ~ '^checked=[0-9]+:suspended=[0-9]+$'",
        )
        .fetch_one(self.db)
        .await?)
    }

    /// Active HR admins, who receive the job's alerts.
    pub async fn hr_emails(&self) -> Result<Vec<String>> {
        active_hr_emails(self.db)
            .await
            .map_err(|e| e.message().into())
    }

    async fn audit_standalone(&self, target: &str, outcome: &str) -> Result<()> {
        audit_standalone(
            self.db,
            "SYSTEM",
            "google_directory_reconcile",
            None,
            None,
            None,
            Some(target),
            outcome,
        )
        .await
        .map_err(|e| e.message().into())
    }
}

/// Test only: a client for a fake Directory.
#[cfg(test)]
pub(crate) fn test_client<'a>(
    service_account_raw: &'a str,
    token_endpoint: &'a str,
    directory_url: &'a str,
) -> GoogleAdminSdkDirectoryClient<'a> {
    GoogleAdminSdkDirectoryClient {
        service_account_raw,
        delegated_admin: "it-admin@acme.test",
        domain: "acme.test",
        token_endpoint,
        directory_url,
        timeout: Duration::from_secs(15),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(pages: &serde_json::Value) -> Result<Snapshot> {
        let mut snapshot = Snapshot::default();
        for page in pages.as_array().ok_or("missing pages")? {
            let payload = json::loads(&serde_json::to_vec(page)?, JSON_DEPTH)
                .map_err(|_| "invalid test page")?;
            if read_users(&payload, &mut snapshot)?.is_none() {
                break;
            }
        }
        Ok(snapshot)
    }

    fn abort(pages: serde_json::Value) -> Option<Unsafe> {
        scan(&pages)
            .err()
            .and_then(|e| e.downcast_ref::<Unsafe>().copied())
    }

    #[test]
    fn directory_pages_and_claims_match_python() -> Result<()> {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/directory.json"))?;
        // Python's last write wins across users, and B7 aborts on its invalid entries.
        // Check each user with a valid primary email alone, without its invalid aliases.
        let mut checked = 0;
        for user in fixture["pages"]
            .as_array()
            .ok_or("missing pages")?
            .iter()
            .flat_map(|page| page["users"].as_array().into_iter().flatten())
        {
            let Some(primary) = user["primaryEmail"]
                .as_str()
                .filter(|e| !strip(e).is_empty())
            else {
                continue;
            };
            let valid = |e: &&serde_json::Value| e.as_str().is_some_and(|e| !strip(e).is_empty());
            let mut alone = user.clone();
            alone["aliases"] = user["aliases"]
                .as_array()
                .map_or(json!(null), |a| a.iter().filter(valid).cloned().collect());
            let state = scan(&json!([{"users": [alone]}]))?
                .state(primary)
                .ok_or("missing primary")?;
            assert_eq!(
                json!(state == State::Active),
                fixture["states"][lower(strip(primary))],
                "{primary:?}"
            );
            checked += 1;
        }
        assert_eq!(checked, 4);

        let client = test_client(
            r#"{"client_email":"sa@example.test","private_key":"unused"}"#,
            "https://example.test/token",
            "https://example.test/users",
        );
        let client = GoogleAdminSdkDirectoryClient {
            delegated_admin: "it@example.test",
            domain: "example.test",
            ..client
        };
        let service_account = client.load_service_account()?;
        assert_eq!(
            client.assertion_claims(&service_account, 0)?,
            fixture["claims"]
        );
        Ok(())
    }

    #[test]
    fn unsafe_directory_replies_abort() -> Result<()> {
        let complete = scan(&json!([
            {"users": [
                {"primaryEmail": " Ada@test ", "aliases": ["a@test", "ada@test"]},
                {"primaryEmail": "b@test", "suspended": true, "archived": true},
                {"primaryEmail": "c@test", "archived": true, "aliases": null},
            ], "nextPageToken": "t1"},
            {"users": [{"primaryEmail": "d@test", "suspended": false}], "nextPageToken": ""},
        ]))?;
        let states: HashMap<_, _> = complete.states.iter().map(|(k, v)| (k, v.1)).collect();
        assert_eq!(
            json!(states),
            json!({"ada@test": "Active", "a@test": "Active", "b@test": "Suspended",
                "c@test": "Archived", "d@test": "Active"})
        );

        let page = |token: serde_json::Value| json!({"users": [{"primaryEmail": "a@test"}], "nextPageToken": token});
        for pages in [
            json!([page(json!("t")), page(json!("t"))]),
            json!([page(json!(5))]),
            json!([page(json!(0))]),
            json!([page(json!(false))]),
            json!([page(json!(null))]),
            json!([page(json!([]))]),
            json!([page(json!({}))]),
        ] {
            assert_eq!(abort(pages), Some(Unsafe::BrokenPagination));
        }
        // Empty pages may continue a scan (AIP-158), up to 99 in a row.
        let empty = |from: usize, n: usize| -> Vec<serde_json::Value> {
            (from..from + n)
                .map(|i| json!({"users": [], "nextPageToken": format!("e{i}")}))
                .collect()
        };
        let mut pages = vec![page(json!("t"))];
        pages.extend(empty(0, 99));
        pages.push(json!({"users": [{"primaryEmail": "b@test"}]}));
        assert_eq!(scan(&json!(pages))?.states.len(), 2);
        let mut pages = empty(0, 99);
        pages.push(page(json!("t")));
        pages.extend(empty(99, 99));
        pages.push(json!({}));
        assert_eq!(scan(&json!(pages))?.states.len(), 1);
        let mut pages = vec![page(json!("t"))];
        pages.extend(empty(0, 100));
        assert_eq!(abort(json!(pages)), Some(Unsafe::BrokenPagination));
        for users in [
            json!([{"primaryEmail": "a@test"}, {"primaryEmail": "b@test", "aliases": ["A@test"]}]),
            json!([{"primaryEmail": "a@test"}, {"primaryEmail": "a@test", "suspended": true}]),
        ] {
            assert_eq!(
                abort(json!([{"users": users}])),
                Some(Unsafe::ConflictingIdentity)
            );
        }
        for pages in [
            json!([{"users": [{"primaryEmail": "a@test"}], "nextPageToken": "t"},
                {"users": [{"primaryEmail": "b@test"}, {"suspended": true}]}]),
            json!([{"users": [{"suspended": true}]}]),
            json!([{"users": [{"primaryEmail": " "}]}]),
            json!([{"users": [{"primaryEmail": "a@test", "aliases": [5]}]}]),
            json!([{"users": [{"primaryEmail": "a@test", "aliases": "b@test"}]}]),
            json!([{"users": ["a@test"]}]),
            json!([{"users": {"primaryEmail": "a@test"}}]),
        ] {
            assert_eq!(abort(pages), Some(Unsafe::IncompleteReply));
        }
        assert!(!suspicious_drop(1, 7) && suspicious_drop(2, 7) && !suspicious_drop(2, 8));
        Ok(())
    }
}
