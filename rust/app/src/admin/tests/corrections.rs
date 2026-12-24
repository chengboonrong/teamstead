//! U3 (ADR-131): HR corrections follow the approved dates and leave an immutable history.
use crate::admin::service::{self, Notice};
use crate::domain::requests::Decision;
use crate::domain::service::tools::{Tool, execute};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

// An employee, type and day no other DB test touches; emp-mgr-b is the manager.
const EMP: &str = "emp-carol";
const DAY: &str = "2026-08-04";

async fn tool(db: &PgPool, actor: &str, tool: Tool) -> TestResult<Value> {
    let body = execute(db, "", actor, "MCP_TOOL", None, tool, async |_, _| {})
        .await
        .map_err(|e| e.message().to_owned())?;
    Ok(serde_json::from_str(&body)?)
}

/// Carol's request (working_days, half_day, decided_by, decision_note, status) and balance.
async fn state(admin: &PgPool, id: Uuid) -> TestResult<(Value, Value)> {
    let request: Value = sqlx::query_scalar(
        "SELECT json_build_array(working_days::text, half_day, decided_by, decision_note, status)
         FROM leave_requests WHERE id = $1",
    )
    .bind(id)
    .fetch_one(admin)
    .await?;
    Ok((request, balance(admin).await?))
}

/// Carol's annual (used_days, held_days).
async fn balance(admin: &PgPool) -> TestResult<Value> {
    Ok(sqlx::query_scalar(
        "SELECT json_build_array(used_days::text, held_days::text) FROM leave_balances
         WHERE employee_id = $1 AND leave_type = 'ANNUAL' AND year = 2026",
    )
    .bind(EMP)
    .fetch_one(admin)
    .await?)
}

fn days(s: &str) -> Decimal {
    s.parse().unwrap_or_default()
}

#[tokio::test]
#[ignore = "needs an empty, dedicated foundation_* database in DATABASE_URL and ADMIN_DATABASE_URL"]
async fn approved_correction_cannot_exceed_calendar_days() -> TestResult {
    let (db, admin) = crate::db::seeded_test_pools().await?;
    let opening = balance(&admin).await?;

    // One approved working day, with the manager's note.
    let preview = Tool::Preview {
        leave_type: "ANNUAL".into(),
        start: DAY.into(),
        end: DAY.into(),
        half: false,
    };
    let preview_id = tool(&db, EMP, preview).await?["preview_id"]
        .as_str()
        .ok_or("preview_id")?
        .to_owned();
    let submit = Tool::Submit {
        preview_id,
        reason: None,
    };
    let rid = tool(&db, EMP, submit).await?["request_id"]
        .as_str()
        .ok_or("request_id")?
        .to_owned();
    let decide = Tool::Decide {
        request_id: rid.clone(),
        decision: Decision::Approved,
        note: Some("Enjoy".into()),
    };
    tool(&db, "emp-mgr-b", decide).await?;
    let id: Uuid = rid.parse()?;
    let approved = state(&admin, id).await?;
    assert_eq!(
        approved.0,
        json!(["1.0", false, "emp-mgr-b", "Enjoy", "APPROVED"])
    );

    // Two days for one date, with enough balance, and a correction without a reason.
    let correct = async |new_days: &str, reason: Option<&str>| {
        service::correct_approved_leave_days(&db, "emp-hr", &rid, new_days, reason, None, None)
            .await
            .map_err(|e| e.message().to_owned())
    };
    assert_eq!(
        correct("2", Some("Two days")).await.err().as_deref(),
        Some(
            "Only a single-day request can switch between a full and a half day; \
             cancel it and apply again to change the dates."
        )
    );
    assert_eq!(
        correct("0.5", None).await.err().as_deref(),
        Some("A reason is required to correct approved leave.")
    );
    assert_eq!(state(&admin, id).await?, approved);

    // A half day keeps the decider and the note; then HR cancels it.
    let leave = crate::notifications::Leave {
        id,
        leave_type: "Annual Leave".into(),
        start_date: DAY.parse()?,
        end_date: DAY.parse()?,
    };
    let (body, notice) = correct("0.5", Some("Half day only")).await?;
    assert_eq!(body["new_working_days"], "0.5");
    assert_eq!(
        notice,
        Some(Notice::Corrected {
            leave: leave.clone(),
            email: "carol@acme.test".into(),
            old_days: days("1.0"),
            new_days: days("0.5"),
        })
    );
    let corrected = state(&admin, id).await?;
    assert_eq!(
        corrected.0,
        json!(["0.5", true, "emp-mgr-b", "Enjoy", "APPROVED"])
    );
    let mail = notice.ok_or("notice")?;

    // The same half day again answers the same, with its OK audit but no history or notice.
    let audits = "SELECT count(*) FROM audit_log
        WHERE action_name = 'admin_correct_approved_leave' AND outcome = 'OK' AND target_record_id = $1";
    let count = async || -> TestResult<(i64, i64)> {
        let audit: i64 = sqlx::query_scalar(audits)
            .bind(&rid)
            .fetch_one(&admin)
            .await?;
        let history: i64 =
            sqlx::query_scalar("SELECT count(*) FROM leave_request_history WHERE request_id = $1")
                .bind(id)
                .fetch_one(&admin)
                .await?;
        Ok((audit, history))
    };
    let before = count().await?;
    let (again, notice) = correct("0.5", Some("No change")).await?;
    assert_eq!(again["old_working_days"], "0.5");
    assert_eq!(again["new_working_days"], "0.5");
    assert_eq!(notice, None);
    assert_eq!(count().await?, (before.0 + 1, before.1));
    assert_eq!(state(&admin, id).await?, corrected);

    let (body, notice) =
        service::cancel_leave_request_as_hr(&db, "emp-hr", &rid, Some("Business need"), None, None)
            .await
            .map_err(|e| e.message().to_owned())?;
    assert_eq!(body["restored_days"], "0.5");
    assert_eq!(
        notice,
        Notice::Cancelled {
            leave: leave.clone(),
            email: "carol@acme.test".into(),
            restored_days: days("0.5"),
        }
    );

    // Sent after the commit, neither notice carries HR's reason or the decision note.
    let notifier = crate::notifications::Notifier::new(None, "http://hr.example.test");
    crate::notifications::take_sent();
    mail.send(&notifier).await;
    notice.send(&notifier).await;
    let sent = crate::notifications::take_sent();
    assert_eq!(sent.len(), 2);
    for (to, subject, body) in sent {
        assert_eq!(to, ["carol@acme.test"]);
        for text in ["Half day only", "Business need", "Enjoy"] {
            assert!(!subject.contains(text) && !body.contains(text), "{text}");
        }
    }
    let cancelled = state(&admin, id).await?;
    assert_eq!(
        cancelled.0,
        json!(["0.5", true, "emp-mgr-b", "Enjoy", "CANCELLED"])
    );
    assert_eq!(cancelled.1, opening, "usage restored exactly");

    // Two history rows, in order, that the application role cannot change.
    let history: Value = sqlx::query_scalar(
        "SELECT json_agg(json_build_array(action, actor_id, reason, before, after) ORDER BY id)
         FROM leave_request_history WHERE request_id = $1",
    )
    .bind(id)
    .fetch_one(&admin)
    .await?;
    let terms = |status: &str, days: &str, half: bool| json!({"status": status, "working_days": days, "half_day": half});
    assert_eq!(
        history,
        json!([
            [
                "CORRECTED",
                "emp-hr",
                "Half day only",
                terms("APPROVED", "1.0", false),
                terms("APPROVED", "0.5", true)
            ],
            [
                "CANCELLED",
                "emp-hr",
                "Business need",
                terms("APPROVED", "0.5", true),
                terms("CANCELLED", "0.5", true)
            ],
        ])
    );
    for sql in [
        "UPDATE leave_request_history SET reason = 'changed' WHERE request_id = $1",
        "DELETE FROM leave_request_history WHERE request_id = $1",
    ] {
        let denied = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .execute(&db)
            .await;
        assert!(
            denied.is_err_and(
                |e| e.as_database_error().and_then(|d| d.code()).as_deref() == Some("42501")
            ),
            "{sql}"
        );
    }

    db.close().await;
    admin.close().await;
    Ok(())
}
