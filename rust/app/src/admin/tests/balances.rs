//! B2: opening balances never erase or contradict live leave.
use crate::admin::service;
use crate::domain::requests::Decision;
use crate::domain::service::tools::{Tool, execute};
use sqlx::{AssertSqlSafe, PgPool};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

// An employee and year no other DB test touches; emp-ceo is the manager.
const EMP: &str = "emp-mgr-a";
const YEAR: &str = "2028";

async fn tool(db: &PgPool, actor: &str, tool: Tool) -> TestResult<serde_json::Value> {
    let body = execute(db, "", actor, "MCP_TOOL", None, tool, async |_, _| {})
        .await
        .map_err(|e| e.message().to_owned())?;
    Ok(serde_json::from_str(&body)?)
}

/// Submits one day of annual leave and returns the request ID.
async fn submit(db: &PgPool, day: &str) -> TestResult<String> {
    let preview = Tool::Preview {
        leave_type: "ANNUAL".into(),
        start: day.into(),
        end: day.into(),
        half: false,
    };
    let preview_id = tool(db, EMP, preview).await?["preview_id"]
        .as_str()
        .ok_or("preview_id")?
        .to_owned();
    let submit = Tool::Submit {
        preview_id,
        reason: None,
    };
    Ok(tool(db, EMP, submit).await?["request_id"]
        .as_str()
        .ok_or("request_id")?
        .to_owned())
}

async fn approve(db: &PgPool, request_id: &str) -> TestResult {
    let decide = Tool::Decide {
        request_id: request_id.into(),
        decision: Decision::Approved,
        note: None,
    };
    tool(db, "emp-ceo", decide).await?;
    Ok(())
}

async fn import(db: &PgPool, csv: &str) -> Result<serde_json::Value, String> {
    let review = service::import_opening_balances_csv(db, "emp-hr", csv, None, None)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let version = review["version"].as_str().ok_or("missing version")?;
    service::import_opening_balances_csv(db, "emp-hr", csv, Some(version), None)
        .await
        .map_err(|e| format!("{e:?}"))
}

async fn upsert(db: &PgPool, entitled: &str, used: Option<&str>) -> Result<(), String> {
    service::upsert_leave_balance(db, "emp-hr", EMP, "ANNUAL", YEAR, entitled, used, None)
        .await
        .map(drop)
        .map_err(|e| e.message().to_owned())
}

async fn hr_cancel(db: &PgPool, request_id: &str) -> TestResult {
    service::cancel_leave_request_as_hr(db, "emp-hr", request_id, None, None, None)
        .await
        .map_err(|e| e.message().to_owned())?;
    Ok(())
}

/// (entitled, used, held) of the 2028 annual balance, or None.
async fn balance(admin: &PgPool, leave_type: &str) -> TestResult<Option<(String, String, String)>> {
    Ok(sqlx::query_as(
        "SELECT entitled_days::text, used_days::text, held_days::text FROM leave_balances
         WHERE employee_id=$1 AND leave_type=$2 AND year=$3::int",
    )
    .bind(EMP)
    .bind(leave_type)
    .bind(YEAR)
    .fetch_optional(admin)
    .await?)
}

fn row(entitled: &str, used: &str, held: &str) -> Option<(String, String, String)> {
    Some((entitled.into(), used.into(), held.into()))
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn omitted_used_preserves_approved_days_through_cancel() -> TestResult {
    let (db, admin) = crate::db::seeded_test_pools().await?;
    let four = format!("employee_id,leave_type,year,entitled_days\n{EMP},ANNUAL,{YEAR},18\n");
    import(&db, &format!("{four}{EMP},UNPAID,2039,0\n")).await?;
    let members: Vec<(String, String)> = sqlx::query_as(
        "SELECT employee_id, record_key FROM audit_batch_members WHERE event_id=(
            SELECT event_id FROM audit_log WHERE action_name='admin_import_balances_csv'
              AND outcome='OK' ORDER BY timestamp_utc DESC LIMIT 1) ORDER BY record_key",
    )
    .fetch_all(&admin)
    .await?;
    assert_eq!(
        members,
        [
            (EMP.into(), "ANNUAL:2028".into()),
            (EMP.into(), "UNPAID:2039".into())
        ]
    );
    assert_eq!(balance(&admin, "ANNUAL").await?, row("18.0", "0.0", "0.0"));

    // Approve one of 18 days, then import four columns: used stays 1.
    let approved = submit(&db, "2028-03-01").await?;
    approve(&db, &approved).await?;
    import(&db, &four).await?;
    assert_eq!(balance(&admin, "ANNUAL").await?, row("18.0", "1.0", "0.0"));

    // Held days survive the import too.
    let pending = submit(&db, "2028-03-02").await?;
    import(&db, &four).await?;
    assert_eq!(balance(&admin, "ANNUAL").await?, row("18.0", "1.0", "1.0"));
    hr_cancel(&db, &pending).await?;
    assert_eq!(balance(&admin, "ANNUAL").await?, row("18.0", "1.0", "0.0"));

    // Duplicate normalized keys reject the whole batch.
    let duplicate = format!(
        "employee_id,leave_type,year,entitled_days\n{EMP},annual,{YEAR},19\n {EMP} ,ANNUAL,{YEAR},20\n"
    );
    assert!(import(&db, &duplicate).await.is_err());
    assert_eq!(balance(&admin, "ANNUAL").await?, row("18.0", "1.0", "0.0"));

    // A total below the approved days, and one past the entitlement, are rejected.
    assert!(upsert(&db, "18", Some("0.5")).await.is_err());
    assert!(upsert(&db, "1", Some("3")).await.is_err());
    assert_eq!(balance(&admin, "ANNUAL").await?, row("18.0", "1.0", "0.0"));

    // An invalid row rejects the batch: the valid SICK row is not written either.
    let invalid = format!(
        "employee_id,leave_type,year,entitled_days,used_days\n{EMP},SICK,{YEAR},14,0\n\n{EMP},ANNUAL,{YEAR},18,0\n"
    );
    let error = import(&db, &invalid).await.unwrap_err();
    assert!(error.contains("Row 4: used_days"), "{error}");
    assert_eq!(balance(&admin, "SICK").await?, None);

    // Manual used 3 with 1 approved: cancelling the approval leaves the 2 opening days.
    upsert(&db, "18", Some("3")).await?;
    assert_eq!(balance(&admin, "ANNUAL").await?, row("18.0", "3.0", "0.0"));
    hr_cancel(&db, &approved).await?;
    assert_eq!(balance(&admin, "ANNUAL").await?, row("18.0", "2.0", "0.0"));

    // Back to no opening usage: cancelling a fresh approval returns all 18 days.
    upsert(&db, "18", Some("0")).await?;
    let again = submit(&db, "2028-03-03").await?;
    approve(&db, &again).await?;
    import(&db, &four).await?;
    assert_eq!(balance(&admin, "ANNUAL").await?, row("18.0", "1.0", "0.0"));
    hr_cancel(&db, &again).await?;
    assert_eq!(balance(&admin, "ANNUAL").await?, row("18.0", "0.0", "0.0"));
    Ok(())
}

/// Both checks' validation state, in name order.
async fn validated(db: &PgPool) -> TestResult<Vec<(String, bool)>> {
    Ok(sqlx::query_as(
        "SELECT conname::text, convalidated FROM pg_constraint
         WHERE conrelid = 'leave_balances'::regclass AND contype = 'c' ORDER BY 1",
    )
    .fetch_all(db)
    .await?)
}

fn checks(nonnegative: bool, within: bool) -> Vec<(String, bool)> {
    vec![
        ("leave_balances_nonnegative".into(), nonnegative),
        ("leave_balances_within_entitlement".into(), within),
    ]
}

/// Rows that broke the rules before 0004: writes answer 400 instead of 500, migrate keeps
/// the checks NOT VALID and reports them, and validates both once HR has repaired them.
/// A database of its own, since it drops and re-adds the checks.
#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn legacy_bad_balances_need_repair_and_validate_after_it() -> TestResult {
    let (_, parent) = crate::db::seeded_test_pools().await?;
    let name = format!("foundation_legacy_{}", uuid::Uuid::new_v4().simple());
    for statement in [
        format!("CREATE DATABASE {name}"),
        format!("COMMENT ON DATABASE {name} IS 'hr-leave-disposable-test'"),
    ] {
        sqlx::raw_sql(AssertSqlSafe(statement))
            .execute(&parent)
            .await?;
    }
    let admin_url = std::env::var("ADMIN_DATABASE_URL")?;
    let url = format!(
        "{}/{name}",
        admin_url.rsplit_once('/').ok_or("admin URL")?.0
    );
    let result = legacy(&url).await;
    sqlx::raw_sql(AssertSqlSafe(format!("DROP DATABASE {name} WITH (FORCE)")))
        .execute(&parent)
        .await?;
    result
}

async fn legacy(url: &str) -> TestResult {
    crate::migrate::run(Some(url))
        .await
        .map_err(|e| e.to_string())?;
    let db = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|conn, _| Box::pin(crate::db::check_test_marker(conn)))
        .connect(url)
        .await?;
    // A fresh database ends with both checks validated.
    assert_eq!(validated(&db).await?, checks(true, true));

    let request = uuid::Uuid::new_v4();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "INSERT INTO employees (id, work_email, full_name, department, status, is_hr_admin, updated_at)
         VALUES ('emp-hr', 'hr@acme.test', 'HR', 'People', 'ACTIVE', true, now()),
                ('emp-x', 'x@acme.test', 'X', 'Ops', 'ACTIVE', false, now());
         INSERT INTO leave_types (code, display_name, chat_label, requires_document)
         VALUES ('ANNUAL', 'Annual Leave', 'Leave', false);
         INSERT INTO leave_requests (id, employee_id, leave_type, start_date, end_date, half_day,
                                     working_days, status, preview_id)
         VALUES ('{request}', 'emp-x', 'ANNUAL', '2026-06-01', '2026-06-01', false, 1.0,
                 'PENDING_APPROVAL', gen_random_uuid());
         BEGIN;
         ALTER TABLE leave_balances DROP CONSTRAINT leave_balances_nonnegative,
           DROP CONSTRAINT leave_balances_within_entitlement;
         INSERT INTO leave_balances VALUES ('emp-x', 'ANNUAL', 2026, 10.0, 12.0, 1.0),
                                           ('emp-x', 'ANNUAL', 2027, 5.0, 0.0, -1.0);
         ALTER TABLE leave_balances
           ADD CONSTRAINT leave_balances_nonnegative CHECK (used_days >= 0 AND held_days >= 0) NOT VALID,
           ADD CONSTRAINT leave_balances_within_entitlement CHECK (used_days + held_days <= entitled_days) NOT VALID;
         COMMIT;"
    )))
    .execute(&db)
    .await?;

    // Migrate reports both rows and leaves both checks NOT VALID.
    crate::migrate::run(Some(url))
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(validated(&db).await?, checks(false, false));
    let reported: i64 = sqlx::query_scalar("SELECT count(*) FROM leave_balance_discrepancies")
        .fetch_one(&db)
        .await?;
    assert_eq!(reported, 2);

    // Writes that keep a row invalid answer with a validation error.
    const REPAIR: &str = "This leave balance needs HR repair before it can change.";
    let cancel = Tool::Cancel {
        request_id: request.to_string(),
        reason: None,
    };
    let employee = execute(&db, "", "emp-x", "MCP_TOOL", None, cancel, async |_, _| {}).await;
    assert_eq!(
        employee.err().map(|e| e.message().to_owned()).as_deref(),
        Some(REPAIR)
    );
    let hr =
        service::cancel_leave_request_as_hr(&db, "emp-hr", &request.to_string(), None, None, None)
            .await;
    assert_eq!(
        hr.err().map(|e| e.message().to_owned()).as_deref(),
        Some(REPAIR)
    );
    let import = import(
        &db,
        "employee_id,leave_type,year,entitled_days\nemp-x,ANNUAL,2027,5\n",
    )
    .await;
    let import = import.err().unwrap_or_default();
    assert!(
        import.contains("Row 2: ")
            && import.contains("emp-x:ANNUAL:2027")
            && import.contains("needs repair in the database"),
        "{import}"
    );

    // After HR repairs both rows, the next migrate validates both checks.
    sqlx::raw_sql(
        "UPDATE leave_balances SET used_days = 9.0 WHERE year = 2026;
         UPDATE leave_balances SET held_days = 0.0 WHERE year = 2027;",
    )
    .execute(&db)
    .await?;
    crate::migrate::run(Some(url))
        .await
        .map_err(|e| e.to_string())?;
    assert_eq!(validated(&db).await?, checks(true, true));
    db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn csv_review_is_bound_to_payload_and_prior_balance() -> TestResult {
    use crate::admin_routes::{Ctx, Data, Field, Reply, balances_import_csv};
    use rust_decimal::Decimal;
    let (db, admin) = crate::db::seeded_test_pools().await?;
    let actor = sqlx::query_as("SELECT * FROM employees WHERE id='emp-hr'")
        .fetch_one(&db)
        .await?;
    let ctx = Ctx {
        pool: &db,
        actor: &actor,
        cookie: "test",
        token_secret: "test",
        ip: None,
        accept: "text/html",
    };
    let csv = "employee_id,leave_type,year,entitled_days,used_days\nemp-alice,ANNUAL,2032,18,";
    let post = async |payload: &str, version: Option<&str>| {
        let mut fields = vec![("csv_text".into(), Field::Text(payload.into()))];
        let step = if let Some(id) = version {
            fields.push(("version".into(), Field::Text(id.into())));
            "confirm"
        } else {
            "preview"
        };
        fields.push(("step".into(), Field::Text(step.into())));
        balances_import_csv(&ctx, &Data::Form(fields)).await
    };
    let review = async || -> TestResult<(String, String)> {
        let Reply::Html(html) = post(csv, None).await else {
            return Err("expected HTML review".into());
        };
        let id = html
            .split_once(r#"name="version" value=""#)
            .ok_or("no confirmation")?
            .1
            .split_once('"')
            .ok_or("missing ID")?
            .0
            .to_owned();
        Ok((id, html))
    };
    let count = async || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM leave_balances WHERE employee_id='emp-alice' AND year=2032",
        )
        .fetch_one(&admin)
        .await
    };
    let (id, html) = review().await?;
    assert!(html.contains("used days omitted") && html.contains("Replacements 0"));
    assert!(html.contains("name=\"csrf_token\"") && html.contains("value=\"confirm\""));
    assert_eq!(count().await?, 0);
    assert!(matches!(
        post(&csv.replace(",18,", ",19,"), Some(&id)).await,
        Reply::InvalidImport(body) if body.contains(super::STALE_REVIEW)
    ));
    assert_eq!(count().await?, 0);
    sqlx::query("UPDATE import_reviews SET expires_at=now() WHERE id=$1")
        .bind(uuid::Uuid::parse_str(&id)?)
        .execute(&admin)
        .await?;
    assert!(matches!(
        post(csv, Some(&id)).await,
        Reply::InvalidImport(body) if body.contains(super::STALE_REVIEW)
    ));
    let (id, _) = review().await?;
    assert!(
        matches!(post(csv,Some(&id)).await,Reply::Html(body) if body.contains("Balances saved: 1"))
    );
    assert_eq!(count().await?, 1);
    assert!(matches!(
        post(csv, Some(&id)).await,
        Reply::InvalidImport(body) if body.contains(super::STALE_REVIEW)
    ));
    let (id, html) = review().await?;
    assert!(html.contains("Replacements 1") && html.contains("Entitled 18.0"));
    sqlx::query(
        "UPDATE leave_balances SET entitled_days=19 WHERE employee_id='emp-alice' AND year=2032",
    )
    .execute(&admin)
    .await?;
    assert!(matches!(
        post(csv, Some(&id)).await,
        Reply::InvalidImport(body) if body.contains(super::STALE_REVIEW)
    ));
    let current: Decimal = sqlx::query_scalar(
        "SELECT entitled_days FROM leave_balances WHERE employee_id='emp-alice' AND year=2032",
    )
    .fetch_one(&admin)
    .await?;
    assert_eq!(current, Decimal::from(19));
    Ok(())
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn csv_review_expires_while_waiting_for_balance() -> TestResult {
    use std::time::Duration;
    let (db, admin) = crate::db::seeded_test_pools().await?;
    let csv = "employee_id,leave_type,year,entitled_days\nemp-alice,ANNUAL,2033,15";
    import(&db, csv).await?;
    let changed = csv.replace(",15", ",19");
    let review = service::import_opening_balances_csv(&db, "emp-hr", &changed, None, None)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let version = review["version"].as_str().ok_or("missing version")?;
    let id = uuid::Uuid::parse_str(version)?;
    let mut blocker = admin.begin().await?;
    sqlx::query(
        "SELECT 1 FROM leave_balances WHERE employee_id='emp-alice' AND year=2033 FOR UPDATE",
    )
    .fetch_one(&mut *blocker)
    .await?;
    sqlx::query(
        "UPDATE import_reviews SET expires_at=clock_timestamp()+interval '1 second' WHERE id=$1",
    )
    .bind(id)
    .execute(&admin)
    .await?;
    let confirm =
        service::import_opening_balances_csv(&db, "emp-hr", &changed, Some(version), None);
    let release = async {
        // Wait for the actual balance lock conflict, then prove the claim already holds the review.
        super::wait_for_lock_conflict(&mut blocker).await?;
        assert!(
            sqlx::query("SELECT 1 FROM import_reviews WHERE id=$1 FOR UPDATE SKIP LOCKED")
                .bind(id)
                .fetch_optional(&admin)
                .await?
                .is_none()
        );
        sqlx::query(
            "SELECT pg_sleep(extract(epoch FROM expires_at-clock_timestamp())::float8 + 0.01)
                     FROM import_reviews WHERE id=$1 AND expires_at>clock_timestamp()",
        )
        .bind(id)
        .fetch_one(&admin)
        .await?;
        blocker.commit().await
    };
    let (result, released) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(confirm, release)
    })
    .await?;
    released?;
    assert!(
        matches!(result, Err(service::ImportError::Domain(e)) if e.message() == super::STALE_REVIEW)
    );
    let total: rust_decimal::Decimal = sqlx::query_scalar(
        "SELECT entitled_days FROM leave_balances WHERE employee_id='emp-alice' AND year=2033",
    )
    .fetch_one(&admin)
    .await?;
    assert_eq!(total, rust_decimal::Decimal::from(15));
    Ok(())
}

#[tokio::test]
#[ignore = "needs a new, marked foundation_* database (rust/test-db.sh)"]
async fn hr_cannot_change_its_own_balance() -> TestResult {
    const OWN: &str = "HR admins cannot change their own leave balance. Ask another HR admin.";
    let (db, admin) = crate::db::seeded_test_pools().await?;
    let own = async || -> TestResult<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT b::text FROM leave_balances b WHERE employee_id='emp-hr' ORDER BY 1",
        )
        .fetch_all(&admin)
        .await?)
    };
    let before = own().await?;
    let set = service::upsert_leave_balance(
        &db, "emp-hr", " emp-hr ", "ANNUAL", "2041", "30", None, None,
    )
    .await;
    assert_eq!(set.err().ok_or("own balance saved")?.message(), OWN);

    // One own row blocks the whole import at review, before a version is issued.
    let csv = format!(
        "employee_id,leave_type,year,entitled_days\n{EMP},ANNUAL,2041,18\nemp-hr,ANNUAL,2041,30\n"
    );
    let error = import(&db, &csv).await.err().ok_or("own row imported")?;
    assert!(
        error.contains(&format!("(no rows applied): Row 3: {OWN}")),
        "{error}"
    );
    let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM leave_balances WHERE year=2041")
        .fetch_one(&admin)
        .await?;
    assert_eq!(applied, 0);
    assert_eq!(own().await?, before);

    // Another HR admin can set it.
    sqlx::query(
        "INSERT INTO employees (id, work_email, full_name, department, status, is_hr_admin)
         VALUES ('emp-hr-2','hr2@acme.test','HR Two','HR','ACTIVE',true)",
    )
    .execute(&admin)
    .await?;
    let other = service::upsert_leave_balance(
        &db, "emp-hr-2", "emp-hr", "ANNUAL", "2041", "30", None, None,
    )
    .await;
    // Tests share the database.
    sqlx::query("DELETE FROM leave_balances WHERE employee_id='emp-hr' AND year=2041")
        .execute(&admin)
        .await?;
    sqlx::query("DELETE FROM employees WHERE id='emp-hr-2'")
        .execute(&admin)
        .await?;
    assert!(other.is_ok());
    Ok(())
}
