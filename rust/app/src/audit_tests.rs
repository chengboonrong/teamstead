use crate::{front_door::Connection, oauth::access::AccessToken, settings::Settings};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires the fresh marked database from rust/test-db.sh"]
async fn each_handled_operation_has_one_sanitized_audit_event()
-> Result<(), Box<dyn std::error::Error>> {
    let (pool, admin) = crate::db::seeded_test_pools().await?;
    sqlx::raw_sql(
        "INSERT INTO employees(id,work_email,full_name,department,status,is_hr_admin)
         VALUES ('audit-hr','audit@example.test','Audit','Test','ACTIVE',true);
         INSERT INTO browser_sessions(session_hash,employee_id,expires_at)
         VALUES (encode(sha256('private-cookie'::bytea),'hex'),'audit-hr',now()+interval '1 hour');
         INSERT INTO payslips(employee_id,period_id,pay_date,file_key,uploaded_by)
         VALUES ('audit-hr','2026-11','2026-11-30','private.pdf','audit-hr'),
                ('audit-hr','2026-10','2026-10-31','missing.pdf','audit-hr')",
    )
    .execute(&pool)
    .await?;
    let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
    let settings = Settings::from_vars([
        ("HOST".into(), "127.0.0.1".into()),
        ("PORT".into(), "0".into()),
        (
            "DATABASE_URL".into(),
            std::env::var_os("DATABASE_URL").ok_or("database")?,
        ),
        ("STORAGE_LOCAL_DIR".into(), dir.clone().into_os_string()),
    ])?;
    let bearer = AccessToken::new(&settings)
        .issue("audit-hr", None, "mcp:employee", chrono::Utc::now())
        .map_err(|_| "token")?;
    let mut server = crate::prepare_server(settings, false, None)
        .await?
        .ok_or("server")?;
    std::fs::write(dir.join("private.pdf"), b"private bytes")?;
    let listener = server.listeners.pop().ok_or("listener")?;
    let base = format!("http://{}", listener.local_addr()?);
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            server
                .routes
                .into_make_service_with_connect_info::<Connection>(),
        )
        .await
    });
    let client = reqwest::Client::builder().no_proxy().build()?;
    let get = |path: &str| {
        client
            .get(format!("{base}{path}"))
            .header("cookie", "hr_session=private-cookie")
    };
    let logout = || {
        client
            .post(format!("{base}/logout"))
            .header("cookie", "hr_session=private-cookie")
    };
    let ids = || sqlx::query_scalar::<_, Uuid>("SELECT event_id FROM audit_log").fetch_all(&pool);
    let rpc = |message: &'static str| {
        client
            .post(format!("{base}/mcp/employee"))
            .bearer_auth(&bearer)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(message)
    };
    let before = ids().await?;
    for request in [
        get("/health"),
        get("/.well-known/oauth-authorization-server"),
        get("/not-a-route"),
        rpc(r#"{"jsonrpc":"2.0","id":1,"method":"resources/list"}"#),
        rpc(r#"{"jsonrpc":"2.0","id":1,"method":"server/discover"}"#)
            .header("mcp-protocol-version", "2026-07-28"),
    ] {
        request.send().await?.bytes().await?;
    }
    let style = get("/style.css").send().await?;
    assert_eq!(style.status(), 200);
    assert_eq!(style.headers()["content-type"], "text/css; charset=utf-8");
    assert_eq!(style.text().await?, crate::page::STYLE);
    assert_eq!(ids().await?.len(), before.len());
    // Both browser routers show people a page (ADR-161).
    for request in [
        get("/payslips/2026-09"),
        client
            .post(format!("{base}/admin/employees"))
            .header("cookie", "hr_session=private-cookie"),
    ] {
        let page = request.header("accept", "text/html").send().await?;
        assert_eq!(page.status(), 403);
        assert_eq!(page.headers()["content-type"], "text/html; charset=utf-8");
    }
    let invalid_tool = rpc(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_leave_balance","arguments":{"note":"private-note"}}}"#,
    );
    let unknown =
        rpc(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"private-note"}}"#);
    for (request, status, action, outcome) in [
        (
            get("/admin?note=private-note"),
            200,
            "admin_dashboard",
            "OK",
        ),
        (get("/admin/audit?limit=1"), 200, "admin_audit", "OK"),
        (get("/auth/session"), 200, "session_info", "OK"),
        (invalid_tool, 200, "get_leave_balance", "VALIDATION_ERROR"),
        (unknown, 200, "unknown_tool", "VALIDATION_ERROR"),
        (rpc("private-note"), 400, "mcp_parse", "VALIDATION_ERROR"),
        (
            get("/payslips/private-note"),
            403,
            "download_payslip",
            "FORBIDDEN",
        ),
        (
            get("/payslips/2026-10"),
            503,
            "download_payslip",
            "UNAVAILABLE",
        ),
        (
            get("/payslips/2026-11"),
            200,
            "download_payslip",
            "FILE_READ",
        ),
        (
            get("/payslips/2026-09"),
            403,
            "download_payslip",
            "FORBIDDEN",
        ),
        (
            get("/payslips/2026-09"),
            403,
            "download_payslip",
            "FORBIDDEN",
        ),
    ] {
        let before = ids().await?;
        let reply = request.send().await?;
        assert_eq!(reply.status(), status, "{action}");
        let body = reply.text().await?;
        if action == "admin_audit" {
            assert!(body.contains("admin_dashboard"));
        }
        if outcome == "FILE_READ" {
            assert_eq!(body, "private bytes");
        }
        let rows: Vec<serde_json::Value> =
            sqlx::query_scalar("SELECT to_jsonb(a) FROM audit_log a WHERE NOT(event_id=ANY($1))")
                .bind(before)
                .fetch_all(&pool)
                .await?;
        assert_eq!(rows.len(), 1, "{action}");
        let row = &rows[0];
        assert_eq!(row["actor_employee_id"], "audit-hr");
        assert_eq!(row["actor_email"], "audit@example.test");
        assert_eq!(row["client_ip"], "127.0.0.1");
        assert_eq!(row["action_name"], action);
        assert_eq!(row["outcome"], outcome);
        assert!(
            row["target_record_id"]
                .as_str()
                .is_none_or(|s| s.len() <= 128)
        );
        for secret in ["private-cookie", "private-note", "arguments", &bearer] {
            assert!(!row.to_string().contains(secret));
        }
    }
    sqlx::raw_sql(
        "INSERT INTO oauth_clients(client_id,redirect_uris,registration_type)
         VALUES ('audit-client',ARRAY['https://client.example.test/cb'],'STATIC');
         INSERT INTO oauth_authorization_codes(code_hash,client_id,employee_id,redirect_uri,
                     code_challenge,code_challenge_method,expires_at)
         VALUES (encode(sha256('audit-code'::bytea),'hex'),'audit-client','audit-hr',
                 'https://client.example.test/cb',repeat('é',43),'S256',now()+interval '1 hour');
         INSERT INTO oauth_refresh_tokens(token_hash,family_id,employee_id,client_id,scope,expires_at)
         VALUES (encode(sha256('audit-refresh'::bytea),'hex'),gen_random_uuid(),
                 'audit-hr','audit-client','mcp:employee',now()+interval '1 hour')",
    ).execute(&pool).await?;
    // No Google client is configured. Neither start may leave a login state or an OK event.
    let states =
        || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM oauth_login_states").fetch_one(&pool);
    let state_count = states().await?;
    for (request, action) in [
        (get("/login"), "browser_login_start"),
        (
            get(
                "/authorize?client_id=audit-client&redirect_uri=https://client.example.test/cb&\
                response_type=code&code_challenge_method=S256&\
                code_challenge=0123456789012345678901234567890123456789012",
            ),
            "oauth_authorize_start",
        ),
    ] {
        let before = ids().await?;
        assert_eq!(request.send().await?.status(), 503);
        let events: Vec<(String, String)> =
            sqlx::query_as("SELECT action_name,outcome FROM audit_log WHERE NOT(event_id=ANY($1))")
                .bind(before)
                .fetch_all(&pool)
                .await?;
        assert_eq!(events, [(action.into(), "UNAVAILABLE".into())]);
        assert_eq!(states().await?, state_count);
    }

    // A non-ASCII stored challenge fails comparison after the employee is known.
    let before = ids().await?;
    let exchange = client
        .post(format!("{base}/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", "audit-client"),
            ("redirect_uri", "https://client.example.test/cb"),
            ("code", "audit-code"),
            ("code_verifier", &"a".repeat(43)),
        ])
        .send()
        .await?;
    assert_eq!(exchange.status(), 500);
    let actors: Vec<String> = sqlx::query_scalar(
        "SELECT actor_employee_id FROM audit_log WHERE NOT(event_id=ANY($1))
            AND action_name='oauth_token' AND outcome='ERROR' AND actor_email IS NULL",
    )
    .bind(before)
    .fetch_all(&pool)
    .await?;
    assert_eq!(actors, ["audit-hr"]);

    // Rotate once, then replay the used token while audit writes fail.
    let refresh = || {
        client.post(format!("{base}/token")).form(&[
            ("grant_type", "refresh_token"),
            ("client_id", "audit-client"),
            ("refresh_token", "audit-refresh"),
        ])
    };
    assert_eq!(refresh().send().await?.status(), 200);
    // Force all audit attempts to fail, including a fallback after rollback.
    sqlx::query("ALTER TABLE audit_log ADD CONSTRAINT fail_audit CHECK(false) NOT VALID")
        .execute(&admin)
        .await?;
    let read = get("/auth/session").send().await?;
    let write = logout().send().await?;
    let replay = refresh().send().await?;
    sqlx::query("ALTER TABLE audit_log DROP CONSTRAINT fail_audit")
        .execute(&admin)
        .await?;
    assert_eq!(read.status(), 500);
    assert!(!read.text().await?.contains("audit@example.test"));
    assert_eq!(write.status(), 500);
    assert_eq!(replay.status(), 500);
    let revoked_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM oauth_refresh_tokens WHERE client_id='audit-client' AND revoked_at IS NOT NULL"
    ).fetch_one(&admin).await?;
    assert_eq!(
        revoked_count, 2,
        "reuse must revoke both the used token and its successor"
    );
    let revoked = || {
        sqlx::query_scalar::<_, bool>(
            "SELECT revoked_at IS NOT NULL FROM browser_sessions WHERE employee_id='audit-hr'",
        )
        .fetch_one(&pool)
    };
    assert!(!revoked().await?);
    let before = ids().await?;
    assert_eq!(logout().send().await?.status(), 200);
    assert!(revoked().await?);
    assert_eq!(ids().await?.len(), before.len() + 1);
    sqlx::raw_sql(
        "DELETE FROM oauth_clients WHERE client_id='audit-client';
         DELETE FROM payslips WHERE employee_id='audit-hr';
         DELETE FROM employees WHERE id='audit-hr'",
    )
    .execute(&pool)
    .await?;
    task.abort();
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn malformed_or_sensitive_targets_are_omitted() {
    use crate::audit::target;
    for (action, input) in [
        ("download_payslip", "emp-hr:note:2027-01"),
        ("admin_bulk_upload_payslips", "2027-01:count=secret"),
        ("oauth_authorize", "https://example.test?token=secret"),
        ("submit_leave_request", "not-a-canonical-identifier"),
        (
            "admin_upsert_employee",
            "bs_this-is-a-private-session-cookie",
        ),
        ("admin_upsert_balance", "emp-hr:some note:2026"),
    ] {
        assert_eq!(target(action, Some(input)), None);
    }
    assert_eq!(
        target("admin_upsert_employee", Some(&"a".repeat(129))),
        None
    );
}
