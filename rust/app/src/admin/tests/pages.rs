//! ADR-164: what the HR pages promise. A preview writes nothing, only HR opens an uploaded
//! document and each opening is audited, waiting requests come first, and an edit keeps a leave
//! type's document rule.
use crate::{front_door::Connection, settings::Settings};
use aws_lc_rs::digest::{SHA256, digest};
use serde_json::Value;
use sqlx::PgPool;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const SECRET: &str = "pages-test-secret-of-thirty-two-bytes";

fn cookie(who: &str) -> String {
    format!("pages-session-{who}")
}

/// The whole server, with a private storage folder and a browser session for each person.
struct Site {
    base: String,
    http: reqwest::Client,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    storage: std::path::PathBuf,
}

struct Page {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: String,
}

impl Site {
    async fn open(admin: &PgPool, people: &[&str]) -> TestResult<Self> {
        for who in people {
            let hash: String = digest(&SHA256, cookie(who).as_bytes())
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            sqlx::query(
                "INSERT INTO browser_sessions (session_hash, employee_id, expires_at)
                 VALUES ($1, $2, now() + interval '1 hour') ON CONFLICT DO NOTHING",
            )
            .bind(hash)
            .bind(who)
            .execute(admin)
            .await?;
        }
        let storage = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let settings = Settings::from_vars([
            ("HOST".into(), "127.0.0.1".into()),
            ("PORT".into(), "0".into()),
            ("TOKEN_SECRET".into(), SECRET.into()),
            (
                "DATABASE_URL".into(),
                std::env::var_os("DATABASE_URL").ok_or("database")?,
            ),
            ("STORAGE_LOCAL_DIR".into(), storage.clone().into_os_string()),
        ])?;
        let mut prepared = crate::prepare_server(settings, false, None)
            .await?
            .ok_or("server")?;
        let listener = prepared.listeners.pop().ok_or("listener")?;
        Ok(Self {
            base: format!("http://{}", listener.local_addr()?),
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            server: tokio::spawn(async move {
                axum::serve(
                    listener,
                    prepared
                        .routes
                        .into_make_service_with_connect_info::<Connection>(),
                )
                .await
            }),
            storage,
        })
    }

    async fn send(&self, who: &str, request: reqwest::RequestBuilder) -> TestResult<Page> {
        let mut request = request.header("accept", "text/html");
        if !who.is_empty() {
            request = request.header("cookie", format!("hr_session={}", cookie(who)));
        }
        let response = request.send().await?;
        Ok(Page {
            status: response.status().as_u16(),
            headers: response.headers().clone(),
            body: response.text().await?,
        })
    }

    async fn get(&self, who: &str, path: &str) -> TestResult<Page> {
        self.send(who, self.http.get(format!("{}{path}", self.base)))
            .await
    }

    async fn post(&self, path: &str, fields: &[(String, String)]) -> TestResult<Page> {
        let request = self.http.post(format!("{}{path}", self.base)).form(fields);
        self.send("emp-hr", request).await
    }

    fn close(self) -> TestResult {
        self.server.abort();
        std::fs::remove_dir_all(self.storage)?;
        Ok(())
    }
}

/// What a browser sends for the form around `mark`: its inputs, and a box only when ticked.
fn form(html: &str, mark: &str) -> TestResult<Vec<(String, String)>> {
    let at = html.find(mark).ok_or(format!("no {mark} in {html}"))?;
    let start = html[..at].rfind("<form").ok_or("no form")?;
    let end = at + html[at..].find("</form>").ok_or("open form")?;
    Ok(html[start..end]
        .split('<')
        .filter(|tag| tag.starts_with("input "))
        .filter(|tag| !tag.contains("type=\"checkbox\"") || tag.contains(" checked"))
        .filter_map(|tag| {
            let attr = |name: &str| {
                let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
                Some(tag[at..at + tag[at..].find('"')?].to_owned())
            };
            Some((attr("name")?, attr("value").unwrap_or_default()))
        })
        .collect())
}

fn set(mut fields: Vec<(String, String)>, name: &str, value: &str) -> Vec<(String, String)> {
    fields.retain(|(key, _)| key != name);
    fields.push((name.into(), value.into()));
    fields
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn sensitive_changes_need_a_confirmed_preview() -> TestResult {
    let (_, admin) = crate::db::seeded_test_pools().await?;
    sqlx::raw_sql(
        "INSERT INTO employees (id, work_email, full_name, department, status,
             reporting_manager_id, is_hr_admin)
         VALUES ('emp-pv-lead', 'pv.lead@acme.test', 'Lead <i>One</i>', 'Ops', 'ACTIVE', NULL, false),
                ('emp-pv-team', 'pv.team@acme.test', 'Team Two', 'Ops', 'ACTIVE', 'emp-pv-lead', false);
         INSERT INTO employee_google_identities (employee_id, issuer, subject, approved_email,
             approved_generation)
         VALUES ('emp-pv-team', 'https://accounts.google.com', 'pv-team', 'pv.new@acme.test', 1)",
    )
    .execute(&admin)
    .await?;
    let site = Site::open(&admin, &["emp-hr", "emp-pv-team"]).await?;
    let state = async || -> TestResult<Value> {
        Ok(sqlx::query_scalar(
            "SELECT json_build_array(
               (SELECT json_agg(e ORDER BY id) FROM employees e),
               (SELECT json_agg(v ORDER BY employee_id) FROM employee_credential_versions v),
               (SELECT count(*) FROM browser_sessions))",
        )
        .fetch_one(&admin)
        .await?)
    };
    let last_audit = async || -> TestResult<(String, String)> {
        Ok(sqlx::query_as(
            "SELECT action_name, outcome FROM audit_log ORDER BY timestamp_utc DESC LIMIT 1",
        )
        .fetch_one(&admin)
        .await?)
    };

    // The page itself asks for the preview.
    let page = site.get("emp-hr", "/admin/employees").await?.body;
    for sensitive in page.split("<form").filter(|form| {
        ["status", "grant", "revoke", "rebind"]
            .iter()
            .any(|action| form.contains(&format!("name=\"action\" value=\"{action}\"")))
    }) {
        assert!(sensitive.contains("name=\"step\" value=\"preview\""));
    }
    let csrf = form(&page, "value=\"create\"")?
        .into_iter()
        .find(|(key, _)| key == "csrf_token")
        .ok_or("csrf")?;
    let ask = |who: &str, action: &str, field: (&str, &str)| {
        let mut fields = vec![
            csrf.clone(),
            ("step".into(), "preview".into()),
            ("employee_id".into(), who.into()),
            ("action".into(), action.into()),
        ];
        fields.push((field.0.into(), field.1.into()));
        fields
    };

    // A preview refuses what its confirmation would refuse.
    let before = state().await?;
    let none = ("note", "");
    for (fields, status, message) in [
        (
            ask("emp-hr", "revoke", none),
            400,
            "At least one active HR administrator is required.",
        ),
        (ask("nobody", "grant", none), 403, "Access denied."),
        (
            ask("emp-pv-team", "status", ("status", "GONE")),
            400,
            "Invalid employee status: GONE",
        ),
        (
            ask("emp-pv-team", "rebind", ("work_email", "other@acme.test")),
            400,
            "IT verification is required for this email change.",
        ),
        (
            set(ask("emp-pv-team", "grant", none), "step", "later"),
            400,
            "step must be preview or confirm.",
        ),
    ] {
        let refused = site.post("/admin/employees", &fields).await?;
        assert_eq!(refused.status, status, "{}", refused.body);
        assert!(refused.body.contains(message), "{}", refused.body);
    }
    assert_eq!(state().await?, before);

    // Each preview shows the effect and writes nothing. Its confirmation makes the change.
    for (who, action, field, shown) in [
        (
            "emp-pv-team",
            "rebind",
            ("work_email", " PV.New@acme.test"),
            "must sign in again as pv.new@acme.test",
        ),
        ("emp-pv-team", "grant", none, "give HR access to others"),
        (
            "emp-pv-lead",
            "status",
            ("status", "terminated"),
            "Active employees who report to Lead &lt;i&gt;One&lt;/i&gt;: 1.",
        ),
    ] {
        let before = state().await?;
        let preview = site
            .post("/admin/employees", &ask(who, action, field))
            .await?;
        assert_eq!(preview.status, 200, "{}", preview.body);
        assert!(preview.body.contains(shown), "{}", preview.body);
        assert_eq!(state().await?, before, "a preview writes nothing");
        assert_eq!(
            last_audit().await?,
            ("admin_preview_employee_change".into(), "OK".into())
        );
        let confirm = form(&preview.body, "name=\"step\" value=\"confirm\"")?;
        let done = site
            .post("/admin/employees", &set(confirm, "action", action))
            .await?;
        assert_eq!(done.status, 303, "{}", done.body);
        assert_ne!(state().await?, before);
    }
    let (email, hr, lead): (String, bool, String) = sqlx::query_as(
        "SELECT work_email, is_hr_admin, (SELECT status FROM employees WHERE id = 'emp-pv-lead')
         FROM employees WHERE id = 'emp-pv-team'",
    )
    .fetch_one(&admin)
    .await?;
    assert_eq!(
        (email.as_str(), hr, lead.as_str()),
        ("pv.new@acme.test", true, "TERMINATED")
    );
    let again = ask("emp-pv-lead", "status", ("status", "ACTIVE"));
    assert_eq!(site.post("/admin/employees", &again).await?.status, 400);

    sqlx::raw_sql(
        "DELETE FROM browser_sessions WHERE employee_id = 'emp-hr';
         DELETE FROM employee_credential_versions WHERE employee_id LIKE 'emp-pv-%';
         DELETE FROM employee_google_identities WHERE employee_id LIKE 'emp-pv-%';
         DELETE FROM employees WHERE id LIKE 'emp-pv-%'",
    )
    .execute(&admin)
    .await?;
    site.close()
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn only_hr_opens_an_uploaded_document() -> TestResult {
    const WITH_FILE: &str = "d0c00000-0000-4000-8000-000000000001";
    const WITHOUT: &str = "d0c00000-0000-4000-8000-000000000002";
    let (_, admin) = crate::db::seeded_test_pools().await?;
    sqlx::raw_sql(
        "INSERT INTO employees (id, work_email, full_name, department, status,
             reporting_manager_id, is_hr_admin)
         VALUES ('emp-doc-boss', 'doc.boss@acme.test', 'Boss', 'Ops', 'ACTIVE', NULL, false),
                ('emp-doc-ill', 'doc.ill@acme.test', 'Ill', 'Ops', 'ACTIVE', 'emp-doc-boss', false);
         INSERT INTO leave_requests (id, employee_id, leave_type, start_date, end_date,
             working_days, status, document_status, preview_id)
         VALUES ('d0c00000-0000-4000-8000-000000000001', 'emp-doc-ill', 'SICK', '2032-03-01',
                 '2032-03-01', 1.0, 'PENDING_DOCUMENT', 'MISSING', gen_random_uuid()),
                ('d0c00000-0000-4000-8000-000000000002', 'emp-doc-ill', 'SICK', '2032-03-02',
                 '2032-03-02', 1.0, 'PENDING_DOCUMENT', 'MISSING', gen_random_uuid())",
    )
    .execute(&admin)
    .await?;
    let site = Site::open(&admin, &["emp-hr", "emp-doc-boss", "emp-doc-ill"]).await?;
    let csrf = crate::browser::csrf_token(SECRET, &cookie("emp-doc-ill"), WITH_FILE);
    let upload = site
        .http
        .post(format!("{}/leave/{WITH_FILE}/document", site.base))
        .header("content-type", "multipart/form-data; boundary=x")
        .body(format!(
            "--x\r\nContent-Disposition: form-data; name=\"csrf_token\"\r\n\r\n{csrf}\r\n\
             --x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"mc.html\"\r\n\r\n\
             %PDF-1.4 private\r\n--x--\r\n"
        ));
    assert_eq!(site.send("emp-doc-ill", upload).await?.status, 200);

    let link = |id: &str| format!("/admin/leave-requests/{id}/document");
    let queue = site
        .get("emp-hr", "/admin/leave-requests?year=2032")
        .await?
        .body;
    assert!(queue.contains(&format!("href=\"{}\"", link(WITH_FILE))));
    assert!(!queue.contains(&format!("href=\"{}\"", link(WITHOUT))));

    let file = site.get("emp-hr", &link(WITH_FILE)).await?;
    assert_eq!((file.status, file.body.as_str()), (200, "%PDF-1.4 private"));
    for (name, value) in [
        ("content-type", "application/pdf"),
        ("x-content-type-options", "nosniff"),
        ("cache-control", "no-store"),
        (
            "content-disposition",
            "inline; filename=\"leave-document-d0c00000-0000-4000-8000-000000000001.pdf\"",
        ),
    ] {
        assert_eq!(file.headers[name], value);
    }

    // Neither the owner nor the manager opens it here, and a signed-out person signs in first.
    for who in ["emp-doc-ill", "emp-doc-boss"] {
        let refused = site.get(who, &link(WITH_FILE)).await?;
        assert_eq!(refused.status, 403);
        assert!(!refused.body.contains("private"));
    }
    let signed_out = site.get("", &link(WITH_FILE)).await?;
    assert_eq!(signed_out.status, 302);
    assert!(
        signed_out.headers["location"]
            .to_str()?
            .starts_with("/login")
    );
    let missing = site.get("emp-hr", &link(WITHOUT)).await?;
    assert_eq!(missing.status, 400);
    assert!(missing.body.contains("No file was uploaded"));
    assert_eq!(site.get("emp-hr", &link("not-an-id")).await?.status, 403);
    std::fs::remove_dir_all(site.storage.join("leave-documents"))?;
    assert_eq!(site.get("emp-hr", &link(WITH_FILE)).await?.status, 503);

    // The shared gate refuses people without HR access before any admin route runs.
    let audited: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT outcome, actor_employee_id, target_record_id FROM audit_log
         WHERE action_name = 'admin_open_leave_document'
            OR action_name = 'browser_session_gate' AND actor_employee_id LIKE 'emp-doc-%'
         ORDER BY timestamp_utc",
    )
    .fetch_all(&admin)
    .await?;
    let row = |outcome: &str, who: Option<&str>, target: Option<&str>| {
        (
            outcome.to_owned(),
            who.map(str::to_owned),
            target.map(str::to_owned),
        )
    };
    assert_eq!(
        audited,
        [
            row("FILE_READ", Some("emp-hr"), Some(WITH_FILE)),
            row("FORBIDDEN", Some("emp-doc-ill"), None),
            row("FORBIDDEN", Some("emp-doc-boss"), None),
            row("LOGIN_REQUIRED", None, None),
            row("VALIDATION_ERROR", Some("emp-hr"), Some(WITHOUT)),
            row("FORBIDDEN", Some("emp-hr"), None),
            row("UNAVAILABLE", Some("emp-hr"), Some(WITH_FILE)),
        ]
    );

    sqlx::raw_sql(
        "DELETE FROM browser_sessions WHERE employee_id = 'emp-hr';
         DELETE FROM leave_requests WHERE employee_id = 'emp-doc-ill';
         DELETE FROM employees WHERE id LIKE 'emp-doc-%'",
    )
    .execute(&admin)
    .await?;
    site.close()
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn the_queue_starts_with_waiting_requests() -> TestResult {
    let (_, admin) = crate::db::seeded_test_pools().await?;
    // 55 newer approved requests, three that wait for a manager, and two that only HR decides.
    // One of the two still lacks its document.
    sqlx::raw_sql(
        "INSERT INTO employees (id, work_email, full_name, department, status,
             reporting_manager_id, is_hr_admin)
         VALUES ('emp-q-solo', 'q.solo@acme.test', 'Solo', 'Ops', 'ACTIVE', NULL, false),
                ('emp-q-team', 'q.team@acme.test', 'Team', 'Ops', 'ACTIVE', 'emp-q-solo', false);
         INSERT INTO leave_requests (employee_id, leave_type, start_date, end_date, working_days,
             status, document_status, reason, preview_id, created_at)
         SELECT CASE WHEN n <= 2 THEN 'emp-q-solo' ELSE 'emp-q-team' END, 'UNPAID',
             date '2033-01-01' + n, date '2033-01-01' + n, 1.0,
             CASE WHEN n = 1 THEN 'PENDING_DOCUMENT' WHEN n <= 5 THEN 'PENDING_APPROVAL'
                  ELSE 'APPROVED' END, CASE WHEN n = 1 THEN 'MISSING' END, 'queue-' || n,
             gen_random_uuid(), timestamptz '2033-01-01' + n * interval '1 minute'
         FROM generate_series(1, 60) n",
    )
    .execute(&admin)
    .await?;
    let site = Site::open(&admin, &["emp-hr"]).await?;
    let reasons = async |query: &str| -> TestResult<(String, Vec<u32>)> {
        let page = site
            .get("emp-hr", &format!("/admin/leave-requests?{query}"))
            .await?;
        assert_eq!(page.status, 200, "{}", page.body);
        let shown = page
            .body
            .split("<td>queue-")
            .skip(1)
            .filter_map(|cell| cell.split('<').next()?.parse().ok())
            .collect();
        Ok((page.body, shown))
    };

    let (first, shown) = reasons("year=2033").await?;
    let mut expected = vec![2, 1, 5, 4, 3];
    expected.extend((16..=60).rev());
    assert_eq!(shown, expected);
    assert!(first.contains("Requests 1 to 50 of 60."));
    assert!(first.contains("status=&amp;year=2033&amp;page=2\">Next page"));
    assert!(!first.contains("Previous page"));
    // The last page, also for a number past the end.
    for query in ["year=2033&page=2", "year=2033&page=99"] {
        let (last, shown) = reasons(query).await?;
        assert_eq!(shown, (6..=15).rev().collect::<Vec<_>>());
        assert!(last.contains("Requests 51 to 60 of 60.") && last.contains("Previous page"));
        assert!(!last.contains("Next page"));
    }
    let (waiting, shown) = reasons("status=pending_approval&year=2033&page=0").await?;
    assert_eq!(shown, [2, 5, 4, 3]);
    assert!(waiting.contains("value=\"PENDING_APPROVAL\" selected"));
    assert!(waiting.contains("name=\"year\" type=\"number\" value=\"2033\""));
    assert!(
        reasons("status=REJECTED&year=2033")
            .await?
            .0
            .contains("No leave requests match.")
    );

    // A program still gets every request, newest first.
    let json: Value = site
        .http
        .get(format!("{}/admin/leave-requests?year=2033", site.base))
        .header("accept", "application/json")
        .header("cookie", format!("hr_session={}", cookie("emp-hr")))
        .send()
        .await?
        .text()
        .await?
        .parse()?;
    let rows = json["leave_requests"].as_array().ok_or("rows")?;
    assert_eq!(rows.len(), 60);
    assert_eq!(rows[0]["reason"], "queue-60");

    sqlx::raw_sql(
        "DELETE FROM browser_sessions WHERE employee_id = 'emp-hr';
         DELETE FROM leave_requests WHERE employee_id LIKE 'emp-q-%';
         DELETE FROM employees WHERE id LIKE 'emp-q-%'",
    )
    .execute(&admin)
    .await?;
    site.close()
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn renaming_a_leave_type_keeps_its_document_rule() -> TestResult {
    let (_, admin) = crate::db::seeded_test_pools().await?;
    let site = Site::open(&admin, &["emp-hr"]).await?;
    let stored = async || -> TestResult<(String, String, bool)> {
        Ok(sqlx::query_as(
            "SELECT display_name, chat_label, requires_document FROM leave_types WHERE code = 'SICK'",
        )
        .fetch_one(&admin)
        .await?)
    };
    let before = stored().await?;
    assert!(before.2);
    let page = site.get("emp-hr", "/admin/leave-types").await?.body;
    let edit = form(&page, "name=\"code\" value=\"SICK\"")?;
    let renamed = site
        .post(
            "/admin/leave-types",
            &set(edit.clone(), "display_name", "Medical Leave"),
        )
        .await?;
    assert_eq!(renamed.status, 303);
    assert_eq!(
        stored().await?,
        ("Medical Leave".into(), before.1.clone(), true)
    );

    // The create form refuses a code that exists, however it is written.
    let mut create = form(&page, "name=\"action\" value=\"create\"")?;
    for (key, value) in [
        ("code", " sick"),
        ("display_name", "Other"),
        ("chat_label", "Other"),
    ] {
        create = set(create, key, value);
    }
    let refused = site.post("/admin/leave-types", &create).await?;
    assert_eq!(refused.status, 400);
    assert!(
        refused.body.contains("Leave type SICK already exists."),
        "{}",
        refused.body
    );
    assert_eq!(stored().await?.0, "Medical Leave");

    assert_eq!(
        site.post("/admin/leave-types", &set(edit, "display_name", &before.0))
            .await?
            .status,
        303
    );
    assert_eq!(stored().await?, before);
    sqlx::query("DELETE FROM browser_sessions WHERE employee_id = 'emp-hr'")
        .execute(&admin)
        .await?;
    site.close()
}
