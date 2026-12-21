//! B1 (ADR-133): HR's leave queue offers decision controls only where HR may decide, and every
//! control goes through a preview that writes nothing, then a CSRF confirmation and a receipt.
use crate::domain::requests::Decision;
use crate::domain::service::tools::{Tool, execute};
use aws_lc_rs::digest::{SHA256, digest};
use serde_json::Value;
use sqlx::PgPool;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const COOKIE: &str = "hr_session=b1-session-hr";

async fn tool(db: &PgPool, actor: &str, tool: Tool) -> TestResult<Value> {
    let body = execute(db, "", actor, "MCP_TOOL", None, tool, async |_, _| {})
        .await
        .map_err(|e| e.message().to_owned())?;
    Ok(serde_json::from_str(&body)?)
}

async fn request(
    db: &PgPool,
    actor: &str,
    leave_type: &str,
    day: &str,
    reason: &str,
) -> TestResult<String> {
    let preview = Tool::Preview {
        leave_type: leave_type.into(),
        start: day.into(),
        end: day.into(),
        half: false,
    };
    let preview_id = tool(db, actor, preview).await?["preview_id"]
        .as_str()
        .ok_or("preview_id")?
        .to_owned();
    let submit = Tool::Submit {
        preview_id,
        reason: Some(reason.into()),
    };
    Ok(tool(db, actor, submit).await?["request_id"]
        .as_str()
        .ok_or("request_id")?
        .to_owned())
}

/// Everything a decision could write: the requests, balances, history and audit rows.
async fn writes(admin: &PgPool) -> TestResult<Value> {
    Ok(sqlx::query_scalar(
        "SELECT json_build_array(
           (SELECT json_agg(json_build_array(id, status, document_status, working_days::text,
                   decided_by, decision_note) ORDER BY id) FROM leave_requests
             WHERE employee_id IN ('emp-b1-solo', 'emp-b1-team', 'emp-b1-strand', 'emp-hr')),
           (SELECT json_agg(json_build_array(employee_id, leave_type, used_days::text,
                   held_days::text) ORDER BY employee_id, leave_type) FROM leave_balances
             WHERE employee_id IN ('emp-b1-solo', 'emp-b1-team', 'emp-b1-strand')),
           (SELECT count(*) FROM leave_request_history),
           (SELECT count(*) FROM audit_log))",
    )
    .fetch_one(admin)
    .await?)
}

/// The fields of the first form posting to `action`, with button values left out.
fn form(html: &str, action: &str) -> Option<Vec<(String, String)>> {
    let start = html.find(&format!("action=\"{action}\""))?;
    let body = &html[start..start + html[start..].find("</form>")?];
    let mut fields = Vec::new();
    for tag in body.split('<').filter(|t| t.starts_with("input ")) {
        let attr = |name: &str| {
            let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
            Some(tag[at..at + tag[at..].find('"')?].to_owned())
        };
        if let Some(name) = attr("name") {
            let value = attr("value").unwrap_or_default();
            fields.push((
                name,
                value
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&amp;", "&"),
            ));
        }
    }
    Some(fields)
}

fn set(mut fields: Vec<(String, String)>, name: &str, value: &str) -> Vec<(String, String)> {
    fields.retain(|(k, _)| k != name);
    fields.push((name.into(), value.into()));
    fields
}

struct Client {
    base: String,
    http: reqwest::Client,
}

impl Client {
    async fn page(&self) -> TestResult<String> {
        let response = self
            .http
            .get(format!("{}/admin/leave-requests", self.base))
            .header("cookie", COOKIE)
            .header("accept", "text/html")
            .send()
            .await?;
        assert_eq!(response.status(), 200);
        Ok(response.text().await?)
    }

    async fn post(&self, action: &str, fields: &[(String, String)]) -> TestResult<(u16, String)> {
        let response = self
            .http
            .post(format!("{}{action}", self.base))
            .header("cookie", COOKIE)
            .header("accept", "text/html")
            .form(fields)
            .send()
            .await?;
        Ok((response.status().as_u16(), response.text().await?))
    }

    /// Follow a queue form through its preview to the confirmation's receipt.
    async fn follow(
        &self,
        admin: &PgPool,
        action: &str,
        extra: &[(&str, &str)],
    ) -> TestResult<String> {
        let mut fields =
            form(&self.page().await?, action).ok_or(format!("no form for {action}"))?;
        for (k, v) in extra {
            fields = set(fields, k, v);
        }
        let before = writes(admin).await?;
        let (status, preview) = self.post(action, &fields).await?;
        assert_eq!(status, 200, "{preview}");
        assert_eq!(writes(admin).await?, before, "a preview writes nothing");
        let confirm = form(&preview, action).ok_or("no confirmation form")?;
        assert!(confirm.iter().any(|(k, v)| k == "step" && v == "confirm"));
        let (status, receipt) = self.post(action, &confirm).await?;
        assert_eq!(status, 200, "{receipt}");
        assert!(receipt.contains("Receipt"), "{receipt}");
        assert_ne!(writes(admin).await?, before, "the confirmation writes");
        // The same confirmation again is stale and changes nothing but its refusal's audit.
        let after = writes(admin).await?;
        let (status, _) = self.post(action, &confirm).await?;
        assert!(status == 400 || status == 403, "{status}");
        let mut now = writes(admin).await?;
        now[3] = after[3].clone();
        assert_eq!(now, after);
        Ok(receipt)
    }
}

async fn status_of(admin: &PgPool, id: &str) -> TestResult<(String, Option<String>, String)> {
    Ok(sqlx::query_as(
        "SELECT status, document_status, working_days::text FROM leave_requests WHERE id::text = $1",
    )
    .bind(id)
    .fetch_one(admin)
    .await?)
}

async fn audits(admin: &PgPool, action: &str) -> TestResult<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE action_name = $1 AND outcome = 'OK'",
    )
    .bind(action)
    .fetch_one(admin)
    .await?)
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn hr_queue_can_decide_only_eligible_rows() -> TestResult {
    let (db, admin) = crate::db::seeded_test_pools().await?;
    // A team no other DB test touches: one employee without a manager, one with emp-mgr-a
    // and one whose manager has left (B7: stranded).
    let hash: String = digest(&SHA256, b"b1-session-hr")
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    sqlx::query(
        "INSERT INTO employees (id, work_email, full_name, department, status,
            reporting_manager_id, is_hr_admin)
        VALUES ('emp-b1-solo', 'b1.solo@acme.test', 'Solo <b>Lead</b>', 'Ops', 'ACTIVE', NULL, false),
            ('emp-b1-team', 'b1.team@acme.test', 'Team Member', 'Ops', 'ACTIVE', 'emp-mgr-a', false),
            ('emp-b1-gone', 'b1.gone@acme.test', 'Left Manager', 'Ops', 'SUSPENDED', NULL, false),
            ('emp-b1-strand', 'b1.strand@acme.test', 'Stranded', 'Ops', 'ACTIVE', 'emp-b1-gone', false)
        ",
    )
    .execute(&admin)
    .await?;
    sqlx::raw_sql(
        "INSERT INTO leave_balances (employee_id, leave_type, year, entitled_days, used_days, held_days)
        VALUES ('emp-b1-solo', 'ANNUAL', 2026, 10.0, 0.0, 0.0), ('emp-b1-solo', 'SICK', 2026, 5.0, 0.0, 0.0),
            ('emp-b1-team', 'ANNUAL', 2026, 10.0, 0.0, 0.0), ('emp-b1-strand', 'ANNUAL', 2026, 10.0, 0.0, 0.0)",
    )
    .execute(&admin)
    .await?;
    sqlx::query(
        "INSERT INTO browser_sessions (session_hash, employee_id, expires_at, created_at, last_seen_at)
        VALUES ($1, 'emp-hr', '2100-01-01T00:00:00Z', now(), now())",
    )
    .bind(hash)
    .execute(&admin)
    .await?;

    let unassigned = request(
        &db,
        "emp-b1-solo",
        "ANNUAL",
        "2026-10-05",
        "<script>x</script>",
    )
    .await?;
    let assigned = request(&db, "emp-b1-team", "ANNUAL", "2026-10-06", "Trip").await?;
    let own = request(&db, "emp-hr", "ANNUAL", "2026-11-24", "Own").await?;
    let stranded = request(&db, "emp-b1-strand", "ANNUAL", "2026-10-09", "Stuck").await?;
    let missing = request(&db, "emp-b1-solo", "SICK", "2026-10-07", "Flu").await?;
    let approved = request(&db, "emp-b1-team", "ANNUAL", "2026-10-08", "Wedding").await?;
    let decide = Tool::Decide {
        request_id: approved.clone(),
        decision: Decision::Approved,
        note: Some("<i>enjoy</i>".into()),
    };
    tool(&db, "emp-mgr-a", decide).await?;

    let settings = crate::settings::Settings::from_vars([
        (
            "TOKEN_SECRET".into(),
            "b1-test-secret-of-thirty-two-bytes!".into(),
        ),
        (
            "STORAGE_LOCAL_DIR".into(),
            std::env::temp_dir().into_os_string(),
        ),
    ])?;
    let app: axum::Router = crate::admin_routes::router(db.clone(), settings.into())?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let client = Client {
        base: format!("http://{}", listener.local_addr()?),
        http: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
    };
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
    });

    // The queue escapes what employees and managers wrote.
    let page = client.page().await?;
    assert!(
        !page.contains("<script>x") && !page.contains("<i>enjoy"),
        "{page}"
    );
    assert!(
        page.contains("&lt;script&gt;x&lt;/script&gt;")
            && page.contains("&lt;i&gt;enjoy&lt;/i&gt;")
    );
    let action = |id: &str, what: &str| format!("/admin/leave-requests/{id}/{what}");
    assert!(form(&page, &action(&unassigned, "decide")).is_some());
    for id in [&assigned, &own, &stranded, &approved] {
        assert!(form(&page, &action(id, "decide")).is_none(), "{id}");
    }
    assert!(form(&page, &action(&missing, "document-received")).is_some());
    for id in [&unassigned, &assigned, &own, &stranded] {
        for what in ["document-received", "cancel", "adjust"] {
            assert!(form(&page, &action(id, what)).is_none(), "{id} {what}");
        }
    }

    // Forged decisions on HR's own, an assigned and a stranded request: 403 and no write.
    let forged = form(&page, &action(&unassigned, "decide")).ok_or("form")?;
    let before = writes(&admin).await?;
    for id in [&assigned, &own, &stranded] {
        for step in ["preview", "confirm"] {
            let fields = set(set(forged.clone(), "step", step), "decision", "APPROVED");
            let (status, _) = client.post(&action(id, "decide"), &fields).await?;
            assert_eq!(status, 403, "{id} {step}");
        }
    }
    // A JSON body ignores `step` and keeps the direct API: the domain's own 403, not the
    // queue's 400 for a bad step.
    let csrf = forged
        .iter()
        .find(|(k, _)| k == "csrf_token")
        .map(|(_, v)| v.clone())
        .ok_or("csrf")?;
    let response = client
        .http
        .post(format!("{}{}", client.base, action(&assigned, "decide")))
        .header("cookie", COOKIE)
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .header("x-csrf-token", csrf)
        .body(r#"{"step": null, "decision": "APPROVED"}"#)
        .send()
        .await?;
    assert_eq!(response.status(), 403);
    assert_eq!(
        response.text().await?,
        r#"{"error":"forbidden","detail":"Access denied."}"#
    );
    let csrf_less: Vec<_> = set(forged.clone(), "decision", "APPROVED")
        .into_iter()
        .filter(|(k, _)| k != "csrf_token")
        .collect();
    let (status, _) = client
        .post(&action(&unassigned, "decide"), &csrf_less)
        .await?;
    assert_eq!(status, 403);
    let mut now = writes(&admin).await?;
    // Only the refusals' audit rows are new.
    now[3] = before[3].clone();
    assert_eq!(now, before);

    // The preview runs the confirmation's checks: a rejection needs a note.
    let decide_unassigned = action(&unassigned, "decide");
    let (status, preview) = client
        .post(
            &decide_unassigned,
            &set(forged.clone(), "decision", "REJECTED"),
        )
        .await?;
    assert_eq!(status, 200);
    assert!(preview.contains("Cannot confirm:") && form(&preview, &decide_unassigned).is_none());
    // A confirmation commits only the previewed decision.
    let (_, preview) = client
        .post(
            &decide_unassigned,
            &set(forged.clone(), "decision", "APPROVED"),
        )
        .await?;
    let confirm = form(&preview, &decide_unassigned).ok_or("confirmation")?;
    let (status, _) = client
        .post(
            &decide_unassigned,
            &set(set(confirm, "decision", "REJECTED"), "note", "No"),
        )
        .await?;
    assert_eq!(status, 400);
    let mut now = writes(&admin).await?;
    now[3] = before[3].clone();
    assert_eq!(now, before);

    // Approve the unassigned request.
    let decisions = audits(&admin, "decide_no_manager_request").await?;
    let receipt = client
        .follow(
            &admin,
            &action(&unassigned, "decide"),
            &[("decision", "APPROVED"), ("note", "<b>ok</b>")],
        )
        .await?;
    assert!(
        receipt.contains("&lt;b&gt;ok&lt;/b&gt;") && !receipt.contains("<b>ok"),
        "{receipt}"
    );
    assert_eq!(status_of(&admin, &unassigned).await?.0, "APPROVED");
    assert_eq!(
        audits(&admin, "decide_no_manager_request").await?,
        decisions + 1
    );

    // A request that changes after its preview is not confirmed.
    let receive = action(&missing, "document-received");
    let fields = form(&client.page().await?, &receive).ok_or("receipt form")?;
    let (_, preview) = client.post(&receive, &fields).await?;
    sqlx::query("UPDATE leave_requests SET reason = 'Edited' WHERE id::text = $1")
        .bind(&missing)
        .execute(&admin)
        .await?;
    let (status, body) = client
        .post(&receive, &form(&preview, &receive).ok_or("confirmation")?)
        .await?;
    assert_eq!(status, 400, "{body}");
    assert_eq!(status_of(&admin, &missing).await?.0, "PENDING_DOCUMENT");

    // Receive the missing document.
    client
        .follow(&admin, &action(&missing, "document-received"), &[])
        .await?;
    assert_eq!(
        status_of(&admin, &missing).await?,
        (
            "PENDING_APPROVAL".into(),
            Some("RECEIVED".into()),
            "1.0".into()
        )
    );

    // A correction the dates do not allow is refused on the preview page.
    let adjust = action(&approved, "adjust");
    let fields = form(&client.page().await?, &adjust).ok_or("adjust form")?;
    let fields = set(set(fields, "new_working_days", "3"), "note", "More");
    let (status, preview) = client.post(&adjust, &fields).await?;
    assert_eq!(status, 200);
    assert!(
        preview.contains("Cannot confirm:</strong> Only a single-day"),
        "{preview}"
    );
    assert!(form(&preview, &adjust).is_none());

    // Adjust, then cancel, the approved request; the history shows both with escaped reasons.
    client
        .follow(
            &admin,
            &action(&approved, "adjust"),
            &[("new_working_days", "0.5"), ("note", "<u>half</u>")],
        )
        .await?;
    assert_eq!(status_of(&admin, &approved).await?.2, "0.5");
    // The preview refuses what the confirmation would: a balance below the request's days,
    // and a correction without a balance row.
    let team_balance = async |sql: &'static str| -> TestResult {
        sqlx::query(sql).execute(&admin).await?;
        Ok(())
    };
    let cancel = action(&approved, "cancel");
    let adjust = action(&approved, "adjust");
    for (setup, path, extra, refusal, restore) in [
        (
            "UPDATE leave_balances SET used_days = 0 WHERE employee_id = 'emp-b1-team'",
            &cancel,
            ("note", "x"),
            "Repair the balance first.",
            "UPDATE leave_balances SET used_days = 0.5 WHERE employee_id = 'emp-b1-team'",
        ),
        (
            "UPDATE leave_balances SET year = 2099 WHERE employee_id = 'emp-b1-team'",
            &adjust,
            ("new_working_days", "1.0"),
            "No balance row for this type and year.",
            "UPDATE leave_balances SET year = 2026 WHERE employee_id = 'emp-b1-team'",
        ),
    ] {
        let fields = form(&client.page().await?, path).ok_or("form")?;
        let fields = set(set(fields, extra.0, extra.1), "note", "x");
        team_balance(setup).await?;
        let (status, preview) = client.post(path, &fields).await?;
        team_balance(restore).await?;
        assert_eq!(status, 200, "{preview}");
        assert!(
            preview.contains(refusal) && form(&preview, path).is_none(),
            "{preview}"
        );
    }
    client
        .follow(
            &admin,
            &action(&approved, "cancel"),
            &[("note", "Plans changed")],
        )
        .await?;
    assert_eq!(status_of(&admin, &approved).await?.0, "CANCELLED");
    let page = client.page().await?;
    assert!(
        page.contains("&lt;u&gt;half&lt;/u&gt;") && page.contains("Plans changed"),
        "{page}"
    );
    assert!(form(&page, &action(&approved, "cancel")).is_none());

    // The assigned and own requests are untouched.
    for id in [&assigned, &own, &stranded] {
        assert_eq!(status_of(&admin, id).await?.0, "PENDING_APPROVAL");
    }
    server.abort();
    Ok(())
}
