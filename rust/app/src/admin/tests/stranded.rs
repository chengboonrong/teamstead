//! B7 (ADR-132): HR's manual status change flags a stranded team, and pending work moves
//! only by an explicit reassignment or unassignment.
use crate::admin::service::{EmployeeChange, change_employee};
use crate::admin_routes::{Ctx, Data, Field, Reply, employee_set_status};
use crate::domain::service::tools::{Tool, after_commit, execute};
use crate::domain::service::{active_hr_emails, load_actor};
use crate::notifications::{Notifier, take_sent};
use serde_json::Value;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[tokio::test]
#[ignore = "needs an empty, dedicated foundation_* database in DATABASE_URL and ADMIN_DATABASE_URL"]
async fn manual_suspension_flags_team_and_unassignment_notifies_hr() -> TestResult {
    let (db, admin) = crate::db::seeded_test_pools().await?;
    sqlx::raw_sql(
        "INSERT INTO employees (id, work_email, full_name, department, status,
            reporting_manager_id, is_hr_admin)
        VALUES ('emp-b7m-mgr', 'm.mgr@acme.test', 'Manual Manager', 'Ops', 'ACTIVE', NULL, false),
            ('emp-b7m-staff', 'm.staff@acme.test', 'Manual Staff', 'Ops', 'ACTIVE', 'emp-b7m-mgr', false);
        INSERT INTO leave_balances (employee_id, leave_type, year, entitled_days, used_days, held_days)
        VALUES ('emp-b7m-staff', 'ANNUAL', 2026, 10.0, 0.0, 0.0)",
    )
    .execute(&admin)
    .await?;
    let notifier = Notifier::new(None, "http://hr.example.test");
    let tool = async |tool: Tool| -> TestResult<Value> {
        let body = execute(
            &db,
            "",
            "emp-b7m-staff",
            "MCP_TOOL",
            None,
            tool,
            async |actor, mail| after_commit(&notifier, actor, mail).await,
        )
        .await
        .map_err(|e| e.message().to_owned())?;
        Ok(serde_json::from_str(&body)?)
    };
    let preview = Tool::Preview {
        leave_type: "ANNUAL".into(),
        start: "2026-11-02".into(),
        end: "2026-11-02".into(),
        half: false,
    };
    let pid = tool(preview).await?["preview_id"]
        .as_str()
        .ok_or("preview_id")?
        .to_owned();
    tool(Tool::Submit {
        preview_id: pid,
        reason: None,
    })
    .await?;
    let hr = active_hr_emails(&db).await.map_err(|e| format!("{e:?}"))?;
    take_sent();

    // The HR admin status route itself, as the browser posts it.
    let mut conn = db.acquire().await?;
    let actor = load_actor(&mut conn, "emp-hr")
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("emp-hr")?;
    drop(conn);
    let ctx = Ctx {
        pool: &db,
        token_secret: "",
        actor: &actor,
        cookie: "",
        ip: None,
        accept: "application/json",
    };
    let data = Data::Form(vec![("status".into(), Field::Text("SUSPENDED".into()))]);
    let reply = employee_set_status(&ctx, &notifier, "emp-b7m-mgr", &data).await;
    assert!(matches!(reply, Reply::Json(200, _)));
    assert_eq!(
        take_sent(),
        [(
            hr.clone(),
            "Manual Manager's team needs a new manager".to_owned(),
            "Manual Manager's team needs a new manager\n\n\
             Manual Manager is no longer active. No one can approve the team's leave until HR \
             reassigns them.\n\n\
             Former manager: Manual Manager (emp-b7m-mgr)\nDirect reports: 1\nPending requests: 1\n\n\
             Reassign team: http://hr.example.test/admin/employees\n\nSent by Teamstead\n"
                .to_owned(),
        )]
    );

    // The profile form reposts the current, now suspended manager: the edit still saves.
    let profile = |name, manager| EmployeeChange::Profile {
        name,
        department: "Ops",
        manager: Some(manager),
    };
    change_employee(
        &db,
        &notifier,
        "emp-hr",
        "emp-b7m-staff",
        profile("Renamed Staff", "emp-b7m-mgr"),
        None,
    )
    .await
    .map_err(|e| format!("{e:?}"))?;
    assert_eq!(take_sent(), []);

    // An authorized unassignment hands the work to the other active HR admins.
    change_employee(
        &db,
        &notifier,
        "emp-hr",
        "emp-b7m-staff",
        profile("Renamed Staff", ""),
        None,
    )
    .await
    .map_err(|e| format!("{e:?}"))?;
    let sent = take_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, hr);
    assert_eq!(sent[0].1, "You now approve Renamed Staff's leave");
    assert!(sent[0].2.contains(
        "Employee: Renamed Staff (emp-b7m-staff)\nPending requests: 1\n\n\
                 Review requests: http://hr.example.test/admin/leave-requests\n"
    ));
    let manager: Option<String> =
        sqlx::query_scalar("SELECT reporting_manager_id FROM employees WHERE id = 'emp-b7m-staff'")
            .fetch_one(&admin)
            .await?;
    assert_eq!(manager, None);
    Ok(())
}
