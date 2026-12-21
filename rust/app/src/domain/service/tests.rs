use super::tools::{Tool, execute};
use super::*;

#[tokio::test]
#[ignore = "tests/service.py provisions an isolated database and obtains Python expectations"]
async fn service_against_python() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("DATABASE_URL")?;
    let reference = std::env::var("SERVICE_CASES")?;
    let db = crate::db::test_pool(&url).await?;
    let cases: Vec<(serde_json::Value, Option<String>)> = serde_json::from_str(&reference)?;
    for (case, want) in cases {
        let actor = case["actor_id"].as_str();
        let ip = case["client_ip"].as_str();
        if let Some(id) = case["request_id"].as_str() {
            let actor = actor.ok_or("actor")?;
            let result = if let Some(decision) = case["decision"].as_str() {
                decide_no_manager_request(
                    &db,
                    &crate::notifications::Notifier::new(None, ""),
                    actor,
                    id,
                    decision,
                    case["note"].as_str(),
                    ip,
                    None,
                )
                .await
                .map(|r| serde_json::to_string(&r))
            } else {
                mark_document_received(
                    &db,
                    actor,
                    id,
                    case["source"].as_str().ok_or("source")?,
                    ip,
                    None,
                )
                .await
                .map(|r| serde_json::to_string(&r))
            };
            let actual = match result {
                Ok(s) => s?,
                Err(e) => e.message().to_owned(),
            };
            assert_eq!(Some(actual), want, "{case}");
            continue;
        }
        let source = case["source"].as_str().ok_or("source")?;
        let result = if let Some(status) = case["new_status"].as_str() {
            set_employee_status(
                &db,
                actor,
                case["target_employee_id"].as_str().ok_or("target")?,
                status,
                source,
                ip,
            )
            .await
        } else {
            authenticate_actor(
                &db,
                actor.ok_or("actor")?,
                case["require_hr_admin"].as_bool().ok_or("admin")?,
                source,
                "auth_gate",
                ip,
            )
            .await
            .map(|_| ())
        };
        assert_eq!(result.err().map(|e| e.message().to_owned()), want, "{case}");
    }

    let mut tx = db.begin().await?;
    sqlx::query("UPDATE employees SET status='SUSPENDED' WHERE id='emp-hr'")
        .execute(&mut *tx)
        .await?;
    audit_standalone(
        &db,
        "SYSTEM",
        "google_directory_reconcile",
        None,
        None,
        None,
        Some("rollback"),
        "VALIDATION_ERROR",
    )
    .await
    .map_err(|e| e.message().to_owned())?;
    tx.rollback().await?;
    let expected: serde_json::Value = serde_json::from_str(&std::env::var("SERVICE_RACE")?)?;
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let pool = db.clone();
        jobs.spawn(async move {
            let tool = Tool::Submit {
                preview_id: "5eed0000-0000-8000-8000-000000000003".into(),
                reason: Some("trip".into()),
            };
            execute(
                &pool,
                "",
                "emp-bob",
                "MCP_TOOL",
                None,
                tool,
                async |_, _| {},
            )
            .await
        });
    }
    let mut requests = std::collections::HashSet::new();
    while let Some(result) = jobs.join_next().await {
        let data: serde_json::Value =
            serde_json::from_str(&result?.map_err(|e| e.message().to_owned())?)?;
        requests.insert(data["request_id"].as_str().ok_or("request_id")?.to_owned());
    }
    for _ in 0..2 {
        let pool = db.clone();
        let request_id = requests.iter().next().ok_or("no submissions")?.clone();
        jobs.spawn(async move {
            let tool = Tool::Decide {
                request_id,
                decision: requests::Decision::Approved,
                note: None,
            };
            execute(
                &pool,
                "",
                "emp-mgr-a",
                "MCP_TOOL",
                None,
                tool,
                async |_, _| {},
            )
            .await
        });
    }
    let mut decisions = Vec::new();
    while let Some(result) = jobs.join_next().await {
        decisions.push(match result? {
            Ok(data) => serde_json::from_str::<serde_json::Value>(&data)?["status"]
                .as_str()
                .ok_or("status")?
                .to_owned(),
            Err(e) => e.message().to_owned(),
        });
    }
    decisions.sort();
    assert_eq!(serde_json::json!([requests.len(), decisions]), expected);
    db.close().await;
    Ok(())
}

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

const OVERLAP: &str = "Requested dates overlap with an existing pending or approved leave request.";

async fn bob(
    pool: &PgPool,
    tool: Tool,
    mail: &std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
) -> Result<String> {
    let mail = mail.clone();
    execute(
        pool,
        "",
        "emp-bob",
        "MCP_TOOL",
        None,
        tool,
        async move |_, m| {
            mail.lock().unwrap().push(match m {
                tools::Mail::Submission(..) => "submission",
                tools::Mail::Cancellation(..) => "cancellation",
                tools::Mail::Decision { .. } => "decision",
            });
        },
    )
    .await
}

async fn preview(
    pool: &PgPool,
    leave_type: &str,
    day: &str,
) -> std::result::Result<String, Box<dyn std::error::Error>> {
    let tool = Tool::Preview {
        leave_type: leave_type.into(),
        start: day.into(),
        end: day.into(),
        half: false,
    };
    let body = bob(pool, tool, &Default::default())
        .await
        .map_err(|e| e.message().to_owned())?;
    let data: serde_json::Value = serde_json::from_str(&body)?;
    Ok(data["preview_id"].as_str().ok_or("preview_id")?.to_owned())
}

fn submit(preview_id: &str) -> Tool {
    Tool::Submit {
        preview_id: preview_id.into(),
        reason: None,
    }
}

/// Holds bob's balance rows for `types`, starts `tools` on their own pool
/// connections, releases the rows once every writer waits on a lock and
/// returns each result with the mail sent.
async fn race(
    db: &PgPool,
    admin: &PgPool,
    types: &[&str],
    tools: Vec<Tool>,
) -> std::result::Result<
    (Vec<std::result::Result<String, String>>, Vec<&'static str>),
    Box<dyn std::error::Error>,
> {
    let writers = tools.len() as i64;
    let mut holder = admin.begin().await?;
    sqlx::query("SELECT 1 FROM leave_balances WHERE employee_id='emp-bob' AND year=2026 AND leave_type = ANY($1) FOR UPDATE")
        .bind(types.iter().map(|t| t.to_string()).collect::<Vec<_>>())
        .execute(&mut *holder)
        .await?;
    let mail = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut jobs = tokio::task::JoinSet::new();
    for (i, tool) in tools.into_iter().enumerate() {
        let (pool, mail) = (db.clone(), mail.clone());
        jobs.spawn(async move {
            (
                i,
                bob(&pool, tool, &mail)
                    .await
                    .map_err(|e| e.message().to_owned()),
            )
        });
    }
    // Bounded: fail rather than hang if the writers never block.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock'",
        )
        .fetch_one(admin)
        .await?;
        if waiting == writers {
            break;
        }
        assert!(
            waiting < writers && tokio::time::Instant::now() < deadline,
            "{waiting} of {writers} writers blocked"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    holder.commit().await?;
    let mut results = vec![Err(String::new()); writers as usize];
    let joined = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while let Some(job) = jobs.join_next().await {
            let (i, result) = job?;
            results[i] = result;
        }
        Ok::<_, tokio::task::JoinError>(())
    });
    joined.await??;
    let mail = mail.lock().unwrap().clone();
    Ok((results, mail))
}

async fn reserved(admin: &PgPool, day: &str) -> std::result::Result<(i64, f64), sqlx::Error> {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM leave_requests WHERE employee_id='emp-bob' AND start_date=$1::date
                 AND status IN ('PENDING_DOCUMENT', 'PENDING_APPROVAL', 'APPROVED')),
                (SELECT sum(held_days)::float8 FROM leave_balances WHERE employee_id='emp-bob' AND year=2026)",
    )
    .bind(day)
    .fetch_one(admin)
    .await
}

#[tokio::test]
#[ignore = "needs an empty, dedicated foundation_* database in DATABASE_URL and ADMIN_DATABASE_URL"]
async fn concurrent_previews_reserve_one_employee_day_once() -> TestResult {
    let (db, admin) = crate::db::seeded_test_pools().await?;

    // Two previews of one day, with the same and with different leave types.
    for (day, types) in [
        ("2026-06-01", ["ANNUAL", "ANNUAL"]),
        ("2026-06-02", ["ANNUAL", "UNPAID"]),
    ] {
        let (_, held) = reserved(&admin, day).await?;
        let a = preview(&db, types[0], day).await?;
        let b = preview(&db, types[1], day).await?;
        let (results, mail) = race(&db, &admin, &types, vec![submit(&a), submit(&b)]).await?;
        let errors: Vec<_> = results.iter().filter_map(|r| r.as_ref().err()).collect();
        assert_eq!(errors, [OVERLAP], "{day} {results:?}");
        assert_eq!(reserved(&admin, day).await?, (1, held + 1.0), "{day}");
        assert_eq!(mail, ["submission"], "{day}");
    }

    // The same preview twice gives the same answer twice.
    let day = "2026-06-03";
    let (_, held) = reserved(&admin, day).await?;
    let a = preview(&db, "ANNUAL", day).await?;
    let (results, mail) = race(&db, &admin, &["ANNUAL"], vec![submit(&a), submit(&a)]).await?;
    assert!(
        results[0].is_ok() && results[0] == results[1],
        "{results:?}"
    );
    assert_eq!(reserved(&admin, day).await?, (1, held + 1.0));
    assert_eq!(mail, ["submission"]);

    // A cancellation of another request races the two submissions.
    let (day, other) = ("2026-06-04", "2026-06-05");
    let r = preview(&db, "ANNUAL", other).await?;
    let body = bob(&db, submit(&r), &Default::default())
        .await
        .map_err(|e| e.message().to_owned())?;
    let request_id = serde_json::from_str::<serde_json::Value>(&body)?["request_id"]
        .as_str()
        .ok_or("request_id")?
        .to_owned();
    let (_, held) = reserved(&admin, day).await?;
    let a = preview(&db, "ANNUAL", day).await?;
    let b = preview(&db, "ANNUAL", day).await?;
    let cancel = Tool::Cancel {
        request_id,
        reason: None,
    };
    let (results, mut mail) = race(
        &db,
        &admin,
        &["ANNUAL"],
        vec![submit(&a), submit(&b), cancel],
    )
    .await?;
    let errors: Vec<_> = results.iter().filter_map(|r| r.as_ref().err()).collect();
    assert_eq!(errors, [OVERLAP], "{results:?}");
    assert_eq!(reserved(&admin, day).await?, (1, held));
    assert_eq!(reserved(&admin, other).await?.0, 0);
    mail.sort();
    assert_eq!(mail, ["cancellation", "submission"]);

    db.close().await;
    admin.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "needs an empty, dedicated foundation_* database in DATABASE_URL and ADMIN_DATABASE_URL"]
async fn submit_rejects_changed_terms_without_a_hold() -> TestResult {
    let (db, admin) = crate::db::seeded_test_pools().await?;
    const TYPE: &str = "HOSPITALISATION";
    let set = async |sql: &'static str| sqlx::query(sql).bind(TYPE).execute(&admin).await.map(drop);
    let rule = "UPDATE leave_types SET requires_document = NOT requires_document WHERE code=$1";
    let entitlement = "UPDATE leave_balances SET entitled_days = entitled_days + 1
        WHERE employee_id='emp-bob' AND year=2026 AND leave_type=$1";
    let denied = async |day: &str, preview_id: &str| -> TestResult {
        let (_, held) = reserved(&admin, day).await?;
        let mail = Default::default();
        let err = bob(&db, submit(preview_id), &mail)
            .await
            .err()
            .ok_or("submitted")?;
        assert_eq!(err.message(), tools::writes::TERMS_CHANGED);
        assert_eq!(reserved(&admin, day).await?, (0, held), "{day}");
        assert!(mail.lock().unwrap().is_empty());
        // Every MCP client, Claude's and ChatGPT's connectors alike, reaches the
        // same endpoint and gets a tool error, not a result.
        let crate::mcp::Reply::Event(event) =
            crate::mcp::outcome("1", "submit_leave_request", Err(err))
        else {
            panic!("not an event");
        };
        assert!(event.contains(r#""isError":true"#), "{event}");
        assert!(event.contains(tools::writes::TERMS_CHANGED), "{event}");
        Ok(())
    };

    // The document rule changes after the preview, both ways.
    for day in ["2026-07-06", "2026-07-07"] {
        let id = preview(&db, TYPE, day).await?;
        set(rule).await?;
        denied(day, &id).await?;
    }

    // The balance changes but still leaves enough.
    let day = "2026-07-08";
    let id = preview(&db, TYPE, day).await?;
    set(entitlement).await?;
    denied(day, &id).await?;

    // A preview from before revision 0005 has no quote.
    let day = "2026-07-09";
    let id = preview(&db, TYPE, day).await?;
    sqlx::query("UPDATE leave_previews SET remaining_before=NULL WHERE id=$1::uuid")
        .bind(&id)
        .execute(&admin)
        .await?;
    denied(day, &id).await?;

    // An unchanged quote submits; after a rule change the consumed ID still
    // returns the original request.
    let day = "2026-07-10";
    let id = preview(&db, TYPE, day).await?;
    let (_, held) = reserved(&admin, day).await?;
    let mail = Default::default();
    let first = bob(&db, submit(&id), &mail)
        .await
        .map_err(|e| e.message().to_owned())?;
    assert_eq!(reserved(&admin, day).await?, (1, held + 1.0));
    set(rule).await?;
    let again = bob(&db, submit(&id), &mail)
        .await
        .map_err(|e| e.message().to_owned())?;
    assert_eq!(first, again);
    assert_eq!(*mail.lock().unwrap(), ["submission"]);
    set(rule).await?;

    db.close().await;
    admin.close().await;
    Ok(())
}
