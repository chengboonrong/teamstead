//! CLI runner for the Google Directory job.
use std::{error::Error, ffi::OsString, process::ExitCode, time::Duration};

use chrono::Utc;

use crate::{
    db,
    directory_reconcile::{
        DirectoryReconcileService, ReconcileResult, Unfinished, Unsafe,
        build_directory_client_from_settings,
    },
    notifications::Notifier,
    pycompat::{numbers::parse_int, text::isdecimal},
    settings::Settings,
};

#[derive(Debug, PartialEq)]
enum Command {
    Help,
    Run { once: bool, interval: String },
}

// argparse treats a separate "-1_0" as an option, but "-10" as a value.
// With --interval-seconds=... it passes the whole suffix straight to int().
fn interval_value(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('-') else {
        return true;
    };
    value.contains(' ') || isdecimal(rest.strip_suffix('\n').unwrap_or(rest))
}

fn parse_args(args: &[OsString], mut interval: String) -> Result<Command, ()> {
    let mut once = false;
    let mut unknown = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(arg) = arg.to_str() else {
            // argparse collects it as an unknown argument and still honours --help.
            unknown = true;
            continue;
        };
        if arg == "--" {
            return Err(());
        }
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(k, v)| (k, Some(v)));
        // Long argparse options accept any unambiguous prefix.
        if flag.starts_with("--i") && "--interval-seconds".starts_with(flag) {
            let value = match inline {
                Some(value) => value,
                None => args
                    .next()
                    .and_then(|s| s.to_str())
                    .filter(|s| interval_value(s))
                    .ok_or(())?,
            };
            interval = parse_int(value).map_err(|_| ())?;
        } else if flag.starts_with("--o") && "--once".starts_with(flag) {
            if inline.is_some() {
                return Err(());
            }
            once = true;
        } else if flag.starts_with("-h") || (flag.starts_with("--h") && "--help".starts_with(flag))
        {
            // argparse: "ignored explicit argument" for `-h=x`, `--help=x` and `-h-x`.
            if (inline.is_some() && (flag == "-h" || flag.starts_with("--")))
                || flag.as_bytes().get(2) == Some(&b'-')
            {
                return Err(());
            }
            return Ok(Command::Help);
        } else {
            // argparse processes actions (including --help) before reporting extras.
            unknown = true;
        }
    }
    if unknown {
        return Err(());
    }
    Ok(Command::Run { once, interval })
}

pub async fn main(settings: &Settings, args: &[OsString]) -> Result<ExitCode, Box<dyn Error>> {
    let usage = "usage: teamstead reconcile [--once] [--interval-seconds SECONDS]";
    let (once, interval) = match parse_args(
        args,
        settings.directory_reconcile_interval_seconds.to_string(),
    ) {
        Ok(Command::Help) => {
            println!("{usage}");
            return Ok(ExitCode::SUCCESS);
        }
        Err(()) => {
            eprintln!("{usage}");
            return Ok(ExitCode::from(2));
        }
        Ok(Command::Run { once, interval }) => (once, interval),
    };
    let pool = db::reconcile_pool(&settings.database_url)?;
    let reconciler =
        DirectoryReconcileService::new(&pool, build_directory_client_from_settings(settings));
    let notifier = Notifier::from_settings(settings);
    let result = run(&reconciler, &notifier, once, &interval).await;
    pool.close().await;
    result
        .map(|()| ExitCode::SUCCESS)
        .map_err(|_| "Google Directory reconcile cycle failed".into())
}

/// B7 (ADR-132): one cycle, then at most one HR alert covering a missing earlier
/// cycle (no completed cycle within twice the interval) and this cycle's failure.
async fn cycle(
    reconciler: &DirectoryReconcileService<'_>,
    notifier: &Notifier,
    interval: &str,
) -> Result<ReconcileResult, Box<dyn Error>> {
    let mut problems = vec![];
    let limit = if interval.starts_with('-') {
        Some(120)
    } else {
        interval
            .parse::<i64>()
            .ok()
            .map(|s| s.max(60).saturating_mul(2))
    };
    match reconciler.last_completed().await {
        Ok(Some(last)) if limit.is_some_and(|limit| (Utc::now() - last).num_seconds() > limit) => {
            problems.push(format!(
                "No reconcile cycle has completed since {}; the job may have stopped.",
                last.format("%Y-%m-%d %H:%M UTC")
            ));
        }
        Ok(_) => (),
        Err(_) => eprintln!("Could not read the last reconcile cycle"),
    }
    let result = reconciler.run_once().await;
    let done = match &result {
        Ok(done) => Some(done),
        Err(e) => e.downcast_ref::<Unfinished>().map(|u| &u.done),
    };
    for id in done.iter().flat_map(|d| &d.protected_ids) {
        let line = format!(
            "The Directory disabled {id}, the last active HR admin. They stay active so HR \
             keeps an administrator, but their sessions and grants were revoked. Have IT \
             restore them in the Directory, then grant HR access to a second employee \
             before offboarding them."
        );
        // The alert may reach only that disabled mailbox, so the job log carries it too.
        eprintln!(
            "Directory disabled the last HR administrator. Check restricted status audit records and restore access."
        );
        problems.push(line);
    }
    for (id, team) in done.iter().flat_map(|d| &d.stranded) {
        problems.push(crate::notifications::team_line(
            id,
            team.reports,
            team.pending,
        ));
    }
    if let Err(e) = &result {
        problems.push(
            e.downcast_ref::<Unsafe>()
                .map_or("The reconcile cycle failed; see the job log.", |reply| {
                    reply.alert_line()
                })
                .into(),
        );
    }
    if !problems.is_empty() {
        match reconciler.hr_emails().await {
            Ok(hr) => notifier.on_reconcile_alert(hr, &problems).await,
            Err(_) => eprintln!("Could not alert HR about the reconcile job"),
        }
    }
    result
}

async fn run(
    reconciler: &DirectoryReconcileService<'_>,
    notifier: &Notifier,
    once: bool,
    interval: &str,
) -> Result<(), Box<dyn Error>> {
    if once {
        let result = cycle(reconciler, notifier, interval).await?;
        eprintln!(
            "Reconcile finished: checked={} suspended={} unchanged={}",
            result.checked_active_count,
            result.suspended_employee_ids.len(),
            result.unchanged_count
        );
        return Ok(());
    }
    loop {
        if cycle(reconciler, notifier, interval).await.is_err() {
            eprintln!("Google Directory reconcile cycle failed");
        }
        // time.sleep checks the signed nanosecond limit only after the first cycle.
        let seconds = if interval.starts_with('-') {
            60
        } else {
            interval.parse::<u64>()?.max(60)
        };
        let delay = Duration::from_secs(seconds);
        if delay.as_nanos() > i64::MAX as u128 {
            return Err("sleep interval out of range".into());
        }
        tokio::time::sleep(delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argparse_matches_python() -> Result<(), Box<dyn Error>> {
        for line in include_str!("../tests/reconcile.jsonl").lines() {
            let (args, default, status, options): (
                Vec<String>,
                String,
                u8,
                Option<(bool, String)>,
            ) = serde_json::from_str(line)?;
            let expected = match (status, options) {
                (0, Some((once, interval))) => Ok(Command::Run { once, interval }),
                (0, None) => Ok(Command::Help),
                (2, None) => Err(()),
                _ => return Err("invalid parser fixture".into()),
            };
            let args: Vec<_> = args.into_iter().map(OsString::from).collect();
            assert_eq!(parse_args(&args, default), expected, "{args:?}");
        }
        Ok(())
    }

    fn service_account() -> Result<String, Box<dyn Error>> {
        let key = std::process::Command::new("openssl")
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
            ])
            .output()?;
        Ok(serde_json::json!({
            "client_email": "sa@acme.test",
            "private_key": String::from_utf8(key.stdout)?,
        })
        .to_string())
    }

    /// Holds a fake Directory page until released: signals `reached`, waits for `release`.
    struct Pause {
        page: usize,
        reached: std::sync::Arc<tokio::sync::Notify>,
        release: std::sync::Arc<tokio::sync::Notify>,
    }

    /// A fake token endpoint and Directory serving `pages` by pageToken pN.
    /// Returns the token and users URLs and the server task.
    async fn fake_directory(
        pages: serde_json::Value,
        pause: Option<Pause>,
    ) -> Result<(String, String, tokio::task::JoinHandle<std::io::Result<()>>), Box<dyn Error>>
    {
        use axum::{Json, Router, http::Uri, routing::get, routing::post};
        use serde_json::json;
        use std::sync::Arc;

        let pages = Arc::new(pages);
        let pause = Arc::new(pause);
        let app = Router::new()
            .route("/token", post(async || Json(json!({"access_token": "t"}))))
            .route(
                "/users",
                get(async move |uri: Uri| {
                    let page = uri
                        .query()
                        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("pageToken=p")))
                        .map_or(0, |n| n.parse().unwrap_or(usize::MAX));
                    if let Some(pause) = pause.as_ref().as_ref().filter(|p| p.page == page) {
                        pause.reached.notify_one();
                        pause.release.notified().await;
                    }
                    Json(pages.get(page).cloned().unwrap_or(json!({})))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        Ok((
            format!("http://{addr}/token"),
            format!("http://{addr}/users"),
            server,
        ))
    }

    async fn employees(admin: &sqlx::PgPool) -> Result<serde_json::Value, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT json_agg(json_build_array(id, status) ORDER BY id) FROM employees",
        )
        .fetch_one(admin)
        .await
    }

    /// B7 (ADR-132): each unsafe Directory reply aborts the batch before any status
    /// change and alerts HR exactly once, also when a cycle went missing before it.
    #[tokio::test]
    #[ignore = "needs an empty, dedicated foundation_* database in DATABASE_URL and ADMIN_DATABASE_URL"]
    async fn unsafe_directory_batches_abort_with_one_alert() -> Result<(), Box<dyn Error>> {
        use serde_json::{Value, json};

        use crate::directory_reconcile::test_client;
        use crate::notifications::take_sent;

        let (db, admin) = crate::db::seeded_test_pools().await?;
        let service_account = service_account()?;
        let active: Vec<String> = sqlx::query_scalar(
            "SELECT work_email FROM employees WHERE status = 'ACTIVE' ORDER BY id",
        )
        .fetch_all(&admin)
        .await?;
        let hr: Vec<String> = sqlx::query_scalar(
            "SELECT work_email FROM employees WHERE is_hr_admin AND status = 'ACTIVE' ORDER BY id",
        )
        .fetch_all(&admin)
        .await?;
        let users = |emails: &[String]| -> Value {
            emails.iter().map(|e| json!({"primaryEmail": e})).collect()
        };
        let (first, rest) = active.split_at(1);
        let mut shared = users(&active);
        shared
            .as_array_mut()
            .ok_or("users")?
            .push(json!({"primaryEmail": "new@acme.test", "aliases": [first[0].to_uppercase()]}));
        let cases = [
            (
                Unsafe::BrokenPagination,
                json!([{"users": users(first), "nextPageToken": "p1"},
                    {"users": users(rest), "nextPageToken": "p1"}]),
            ),
            (Unsafe::ConflictingIdentity, json!([{"users": shared}])),
            (
                Unsafe::IncompleteReply,
                json!([{"users": users(first), "nextPageToken": "p1"}, {"users": [{"suspended": true}]}]),
            ),
            (Unsafe::SuspiciousDrop, json!([{"users": users(first)}])),
            (Unsafe::Empty, json!([{"users": []}])),
        ];
        let before = employees(&admin).await?;
        let notifier = Notifier::new(None, "http://hr.example.test");
        let alert = |lines: &[&str]| {
            let lines: String = lines.iter().map(|l| format!("Problem: {l}\n")).collect();
            (
                hr.clone(),
                "Google Directory sync needs attention".to_owned(),
                format!(
                    "Google Directory sync needs attention\n\nThe sync job reported this:\n\n\
                     {lines}\nOpen audit log: http://hr.example.test/admin/audit\n\n\
                     Sent by Teamstead\n"
                ),
            )
        };
        for (round, (kind, pages)) in cases.into_iter().enumerate() {
            let (token, users_url, server) = fake_directory(pages, None).await?;
            let reconciler = DirectoryReconcileService::new(
                &db,
                test_client(&service_account, &token, &users_url),
            );
            // Last round: an old completed cycle makes this one late as well.
            let late = round == 4;
            if late {
                sqlx::query(
                    "INSERT INTO audit_log (timestamp_utc, source, action_name, target_record_id, outcome)
                    VALUES (now() - interval '3 hours', 'SYSTEM', 'google_directory_reconcile',
                        'checked=1:suspended=0', 'OK')",
                )
                .execute(&admin)
                .await?;
                // Earlier DB tests completed cycles; age them as well.
                sqlx::query(
                    "UPDATE audit_log SET timestamp_utc = now() - interval '3 hours'
                    WHERE target_record_id ~ '^checked=[0-9]+:suspended=[0-9]+$'",
                )
                .execute(&admin)
                .await?;
            }
            take_sent();
            let error = run(&reconciler, &notifier, true, "3600")
                .await
                .err()
                .ok_or("expected an abort")?;
            server.abort();
            assert_eq!(error.downcast_ref::<Unsafe>(), Some(&kind));
            assert_eq!(employees(&admin).await?, before, "{kind:?}");
            let sent = take_sent();
            if late {
                let missing = &sent.first().ok_or("no alert")?.2;
                let since = missing
                    .split("since ")
                    .nth(1)
                    .and_then(|s| s.split(';').next())
                    .ok_or("missing-cycle line")?;
                let line = format!(
                    "No reconcile cycle has completed since {since}; the job may have stopped."
                );
                assert_eq!(sent, [alert(&[&line, kind.alert_line()])]);
            } else {
                assert_eq!(sent, [alert(&[kind.alert_line()])], "{kind:?}");
            }
        }
        let aborts: Vec<String> = sqlx::query_scalar(
            "SELECT target_record_id FROM audit_log
            WHERE action_name = 'google_directory_reconcile' AND outcome = 'VALIDATION_ERROR'
            ORDER BY timestamp_utc",
        )
        .fetch_all(&admin)
        .await?;
        assert_eq!(
            aborts,
            [
                "directory_abort:BROKEN_PAGINATION",
                "directory_abort:CONFLICTING_IDENTITY",
                "directory_abort:INCOMPLETE_REPLY",
                "directory_abort:SUSPICIOUS_DROP",
                "empty_directory_abort",
            ]
        );
        Ok(())
    }
    /// B7 (ADR-132): HR terminates a manager and a verified email change lands while the
    /// Directory scan is paused after the active snapshot. The stale reply must not add a
    /// second transition or act on the old email.
    #[tokio::test]
    #[ignore = "needs an empty, dedicated foundation_* database in DATABASE_URL and ADMIN_DATABASE_URL"]
    async fn reconcile_cannot_resurrect_terminated_manager() -> Result<(), Box<dyn Error>> {
        use serde_json::{Value, json};
        use std::sync::Arc;

        use crate::admin::service::{EmployeeChange, change_employee};
        use crate::directory_reconcile::test_client;
        use crate::domain::requests::Decision;
        use crate::domain::service::tools::{Tool, execute};
        use crate::domain::service::{Team, active_hr_emails, change_employee_status};
        use crate::notifications::take_sent;

        let (db, admin) = crate::db::seeded_test_pools().await?;
        // A team no other DB test touches.
        sqlx::raw_sql(
            "INSERT INTO employees (id, work_email, full_name, department, status,
                reporting_manager_id, is_hr_admin)
            VALUES ('emp-b7r-mgr', 'r.mgr@acme.test', 'Race Manager', 'Ops', 'ACTIVE', NULL, false),
                ('emp-b7r-staff', 'r.staff@acme.test', 'Race Staff', 'Ops', 'ACTIVE', 'emp-b7r-mgr', false),
                ('emp-b7r-new', 'r.new@acme.test', 'New Manager', 'Ops', 'ACTIVE', NULL, false),
                ('emp-b7r-moved', 'r.moved@acme.test', 'Moved Person', 'Ops', 'ACTIVE', NULL, false),
                ('emp-b7r-gone', 'r.gone@acme.test', 'Gone Manager', 'Ops', 'SUSPENDED', NULL, false);
            INSERT INTO leave_balances (employee_id, leave_type, year, entitled_days, used_days,
                held_days)
            VALUES ('emp-b7r-staff', 'ANNUAL', 2026, 10.0, 0.0, 0.0)",
        )
        .execute(&admin)
        .await?;
        let notifier = Notifier::new(None, "http://hr.example.test");
        let tool = async |actor: &str, tool: Tool| -> Result<Value, Box<dyn Error>> {
            let body = execute(
                &db,
                "",
                actor,
                "MCP_TOOL",
                None,
                tool,
                async |actor, mail| {
                    crate::domain::service::tools::after_commit(&notifier, actor, mail).await
                },
            )
            .await
            .map_err(|e| e.message().to_owned())?;
            Ok(serde_json::from_str(&body)?)
        };
        let preview = Tool::Preview {
            leave_type: "ANNUAL".into(),
            start: "2026-10-05".into(),
            end: "2026-10-05".into(),
            half: false,
        };
        let pid = tool("emp-b7r-staff", preview).await?["preview_id"]
            .as_str()
            .ok_or("preview_id")?
            .to_owned();
        let submit = Tool::Submit {
            preview_id: pid,
            reason: None,
        };
        let request = tool("emp-b7r-staff", submit).await?["request_id"]
            .as_str()
            .ok_or("request_id")?
            .to_owned();

        let start: chrono::DateTime<Utc> =
            sqlx::query_scalar("SELECT now()").fetch_one(&admin).await?;
        let stale = ["r.mgr@acme.test", "r.moved@acme.test"];
        let active: Vec<String> = sqlx::query_scalar(
            "SELECT work_email FROM employees WHERE status = 'ACTIVE' ORDER BY id",
        )
        .fetch_all(&admin)
        .await?;
        let page_one: Value = active
            .iter()
            .filter(|e| !stale.contains(&e.as_str()))
            .map(|e| json!({"primaryEmail": e}))
            .collect();
        let page_two: Value = stale
            .iter()
            .map(|e| json!({"primaryEmail": e, "suspended": true}))
            .collect();
        let (reached, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        let pause = Pause {
            page: 1,
            reached: reached.clone(),
            release: release.clone(),
        };
        let pages = json!([{"users": page_one, "nextPageToken": "p1"}, {"users": page_two}]);
        let (token, users_url, server) = fake_directory(pages, Some(pause)).await?;
        let service_account = service_account()?;
        let reconciler =
            DirectoryReconcileService::new(&db, test_client(&service_account, &token, &users_url));
        take_sent();
        let changes = async {
            reached.notified().await;
            // What the HR admin status route does (units::admin::employee_set_status).
            let change = change_employee_status(
                &db,
                Some("emp-hr"),
                "emp-b7r-mgr",
                "TERMINATED",
                "HR_ADMIN",
                None,
                None,
            )
            .await
            .map_err(|e| format!("{e:?}"))?;
            let team = change.team.ok_or("expected a stranded team")?;
            assert_eq!(
                team,
                Team {
                    reports: 1,
                    pending: 1
                }
            );
            let hr = active_hr_emails(&db).await.map_err(|e| format!("{e:?}"))?;
            notifier
                .on_stranded_team(
                    hr,
                    "emp-b7r-mgr",
                    "Race Manager",
                    team.reports,
                    team.pending,
                )
                .await;
            // A separately verified email change for the same person.
            sqlx::query(
                "UPDATE employees SET work_email = 'r.moved2@acme.test' WHERE id = 'emp-b7r-moved'",
            )
            .execute(&admin)
            .await?;
            release.notify_one();
            Ok::<_, Box<dyn Error>>(())
        };
        let (result, changed) = tokio::join!(run(&reconciler, &notifier, true, "3600"), changes);
        server.abort();
        changed?;
        result?;

        let states: Value = sqlx::query_scalar(
            "SELECT json_agg(json_build_array(id, status) ORDER BY id) FROM employees
            WHERE id LIKE 'emp-b7r-%'",
        )
        .fetch_one(&admin)
        .await?;
        assert_eq!(
            states,
            json!([
                ["emp-b7r-gone", "SUSPENDED"],
                ["emp-b7r-mgr", "TERMINATED"],
                ["emp-b7r-moved", "ACTIVE"],
                ["emp-b7r-new", "ACTIVE"],
                ["emp-b7r-staff", "ACTIVE"]
            ])
        );
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT action_name, target_record_id, outcome FROM audit_log
            WHERE target_record_id LIKE 'emp-b7r-mgr:%' OR target_record_id LIKE 'emp-b7r-moved:%'
                OR (target_record_id LIKE 'checked=%' AND timestamp_utc >= $1)
            ORDER BY timestamp_utc",
        )
        .bind(start)
        .fetch_all(&admin)
        .await?;
        let checked = active.len();
        assert_eq!(
            rows,
            [
                (
                    "set_employee_status".into(),
                    "emp-b7r-mgr:TERMINATED".into(),
                    "OK".into()
                ),
                (
                    "google_directory_reconcile".into(),
                    format!("checked={checked}:suspended=0"),
                    "OK".into()
                ),
            ]
        );
        // One HR alert, from the termination: none to the old manager, none from the stale scan.
        let hr = active_hr_emails(&db).await.map_err(|e| format!("{e:?}"))?;
        assert_eq!(
            take_sent(),
            [(
                hr,
                "Race Manager's team needs a new manager".to_owned(),
                "Race Manager's team needs a new manager\n\n\
             Race Manager is no longer active. No one can approve the team's leave until HR \
             reassigns them.\n\n\
             Former manager: Race Manager (emp-b7r-mgr)\nDirect reports: 1\nPending requests: 1\n\n\
             Reassign team: http://hr.example.test/admin/employees\n\nSent by Teamstead\n"
                    .to_owned(),
            )]
        );
        // HR gains no implicit authority, and the work cannot move to an inactive manager.
        let decide = || Tool::Decide {
            request_id: request.clone(),
            decision: Decision::Approved,
            note: None,
        };
        assert!(tool("emp-hr", decide()).await.is_err());
        let profile = |manager| EmployeeChange::Profile {
            name: "Race Staff",
            department: "Ops",
            manager: Some(manager),
        };
        assert!(
            change_employee(
                &db,
                &notifier,
                "emp-hr",
                "emp-b7r-staff",
                profile("emp-b7r-gone"),
                None
            )
            .await
            .is_err()
        );
        assert_eq!(take_sent(), []);
        // An explicit reassignment notifies only the new approver, who can then decide.
        change_employee(
            &db,
            &notifier,
            "emp-hr",
            "emp-b7r-staff",
            profile("emp-b7r-new"),
            None,
        )
        .await
        .map_err(|e| format!("{e:?}"))?;
        assert_eq!(
            take_sent(),
            [(
                vec!["r.new@acme.test".to_owned()],
                "You now approve Race Staff's leave".to_owned(),
                "You now approve Race Staff's leave\n\n\
                 HR changed who approves this employee's leave.\n\n\
                 Employee: Race Staff (emp-b7r-staff)\nPending requests: 1\n\n\
                 To approve or reject, paste this into Claude or ChatGPT:\n\
                 Review my team's pending leave\n\nSent by Teamstead\n"
                    .to_owned(),
            )]
        );
        tool("emp-b7r-new", decide()).await?;
        let status: String =
            sqlx::query_scalar("SELECT status FROM leave_requests WHERE id::text = $1")
                .bind(&request)
                .fetch_one(&admin)
                .await?;
        assert_eq!(status, "APPROVED");
        Ok(())
    }

    /// B7 (ADR-132): the Directory cannot remove the last active HR admin. The admin stays
    /// ACTIVE but signed out, the cycle goes on and HR gets one alert.
    #[tokio::test]
    #[ignore = "needs an empty, dedicated foundation_* database in DATABASE_URL and ADMIN_DATABASE_URL"]
    async fn directory_keeps_last_hr_admin_signed_out() -> Result<(), Box<dyn Error>> {
        use serde_json::{Value, json};

        use crate::directory_reconcile::test_client;
        use crate::notifications::take_sent;

        let (db, admin) = crate::db::seeded_test_pools().await?;
        let hr: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM employees WHERE is_hr_admin AND status = 'ACTIVE' ORDER BY id",
        )
        .fetch_all(&admin)
        .await?;
        assert_eq!(hr, ["emp-hr"]);
        // Sorted after emp-hr, so the loop must go on past the refusal.
        sqlx::raw_sql(
            "INSERT INTO employees (id, work_email, full_name, department, status, is_hr_admin)
            VALUES ('emp-zb7-leaver', 'zb7.leaver@acme.test', 'Leaver', 'Ops', 'ACTIVE', false);
            INSERT INTO employees (id, work_email, full_name, department, status,
                reporting_manager_id, is_hr_admin)
            VALUES ('emp-zb7-report', 'zb7.report@acme.test', 'Report', 'Ops', 'ACTIVE',
                'emp-zb7-leaver', false);
            INSERT INTO browser_sessions (session_hash, employee_id, expires_at)
            VALUES ('b7-last-admin-session', 'emp-hr', now() + interval '1 day');
            INSERT INTO oauth_clients (client_id, redirect_uris, registration_type)
            VALUES ('b7-client', ARRAY['https://b7.test/cb'], 'STATIC');
            INSERT INTO oauth_refresh_tokens (token_hash, family_id, employee_id, client_id, expires_at)
            VALUES ('b7-refresh', gen_random_uuid(), 'emp-hr', 'b7-client', now() + interval '1 day');
            INSERT INTO oauth_authorization_codes (code_hash, client_id, employee_id, redirect_uri,
                code_challenge, code_challenge_method, expires_at)
            VALUES ('b7-code', 'b7-client', 'emp-hr', 'https://b7.test/cb', 'x', 'S256',
                now() + interval '5 minutes')",
        )
        .execute(&admin)
        .await?;
        // An MCP access token minted before the run, with the versions it would carry.
        let settings = crate::settings::Settings::from_vars([])?;
        let epoch = |admin: sqlx::PgPool| async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COALESCE((SELECT consent_epoch FROM employee_credential_versions
                    WHERE employee_id = 'emp-hr'), 0)",
            )
            .fetch_one(&admin)
            .await
        };
        let before_epoch = epoch(admin.clone()).await?;
        let mut signer = crate::oauth::access::AccessToken::new(&settings);
        signer.epoch = before_epoch;
        let token = signer
            .issue("emp-hr", Some("b7-client"), "", Utc::now())
            .map_err(|e| format!("{e:?}"))?;
        let gate = async || {
            crate::employee::live_subject(&db, &settings, &token)
                .await
                .map_err(|()| "gate failed")
        };
        assert_eq!(gate().await?, Some("emp-hr".to_owned()));
        let start: chrono::DateTime<Utc> =
            sqlx::query_scalar("SELECT now()").fetch_one(&admin).await?;
        let active: Vec<String> = sqlx::query_scalar(
            "SELECT work_email FROM employees WHERE status = 'ACTIVE' ORDER BY id",
        )
        .fetch_all(&admin)
        .await?;
        let users: Value = active
            .iter()
            .filter(|e| e.as_str() != "zb7.leaver@acme.test")
            .map(|e| json!({"primaryEmail": e, "suspended": e == "hr.admin@acme.test"}))
            .collect();
        let (token, users_url, server) = fake_directory(json!([{"users": users}]), None).await?;
        let service_account = service_account()?;
        let reconciler =
            DirectoryReconcileService::new(&db, test_client(&service_account, &token, &users_url));
        let notifier = Notifier::new(None, "http://hr.example.test");
        take_sent();
        let result = run(&reconciler, &notifier, true, "3600").await;
        server.abort();
        result?;

        let states: Value = sqlx::query_scalar(
            "SELECT json_agg(json_build_array(id, status) ORDER BY id) FROM employees
            WHERE id IN ('emp-hr', 'emp-zb7-leaver')",
        )
        .fetch_one(&admin)
        .await?;
        assert_eq!(
            states,
            json!([["emp-hr", "ACTIVE"], ["emp-zb7-leaver", "SUSPENDED"]])
        );
        let sessions: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM browser_sessions WHERE employee_id = 'emp-hr'",
        )
        .fetch_one(&admin)
        .await?;
        assert_eq!(sessions, 0);
        let grants: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM oauth_refresh_tokens WHERE employee_id = 'emp-hr')
                + (SELECT count(*) FROM oauth_authorization_codes WHERE employee_id = 'emp-hr')",
        )
        .fetch_one(&admin)
        .await?;
        assert_eq!(grants, 0);
        assert_eq!(epoch(admin.clone()).await?, before_epoch + 1);
        // The access token minted before the run is refused from now on.
        assert_eq!(gate().await?, None);
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT action_name, target_record_id, outcome FROM audit_log
            WHERE timestamp_utc >= $1 ORDER BY timestamp_utc, action_name DESC",
        )
        .bind(start)
        .fetch_all(&admin)
        .await?;
        let row = |a: &str, t: &str, o: &str| (a.to_owned(), t.to_owned(), o.to_owned());
        assert_eq!(
            rows,
            [
                row("set_employee_status", "emp-hr", "VALIDATION_ERROR"),
                row("set_employee_status", "emp-zb7-leaver:SUSPENDED", "OK"),
                row(
                    "google_directory_reconcile",
                    "emp-zb7-leaver:MISSING_FROM_DIRECTORY",
                    "OK"
                ),
                row(
                    "google_directory_reconcile",
                    &format!("checked={}:suspended=1", active.len()),
                    "OK"
                ),
            ]
        );
        let sent = take_sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, ["hr.admin@acme.test"]);
        assert!(sent[0].2.contains(
            "Problem: The Directory disabled emp-hr, the last active HR admin. They stay active"
        ));
        // The Directory-suspended manager's team is in the same alert.
        assert!(sent[0].2.contains(
            "Problem: emp-zb7-leaver is no longer active and leaves 1 active direct reports with 0 \
             pending leave requests."
        ));
        Ok(())
    }

    /// B7 (ADR-132): a manager's suspension commits, then a later employee's change fails.
    /// This cycle's single alert still names the stranded team, next to the failure.
    #[tokio::test]
    #[ignore = "needs an empty, dedicated foundation_* database in DATABASE_URL and ADMIN_DATABASE_URL"]
    async fn failed_cycle_still_alerts_committed_teams() -> Result<(), Box<dyn Error>> {
        use serde_json::{Value, json};

        use crate::directory_reconcile::test_client;
        use crate::notifications::take_sent;

        let (db, admin) = crate::db::seeded_test_pools().await?;
        // emp-zz-b7f-fail sorts after the manager; a trigger makes its update fail.
        sqlx::raw_sql(
            "INSERT INTO employees (id, work_email, full_name, department, status,
                reporting_manager_id, is_hr_admin)
            VALUES ('emp-b7f-mgr', 'f.mgr@acme.test', 'Failing Manager', 'Ops', 'ACTIVE', NULL, false),
                ('emp-b7f-report', 'f.report@acme.test', 'Report', 'Ops', 'ACTIVE', 'emp-b7f-mgr', false),
                ('emp-zz-b7f-fail', 'f.fail@acme.test', 'Fails', 'Ops', 'ACTIVE', NULL, false);
            CREATE FUNCTION b7_fail() RETURNS trigger LANGUAGE plpgsql AS
                $$ BEGIN RAISE EXCEPTION 'b7 test failure'; END $$;
            CREATE TRIGGER b7_fail BEFORE UPDATE ON employees FOR EACH ROW
                WHEN (NEW.id = 'emp-zz-b7f-fail') EXECUTE FUNCTION b7_fail();",
        )
        .execute(&admin)
        .await?;
        let active: Vec<String> = sqlx::query_scalar(
            "SELECT work_email FROM employees WHERE status = 'ACTIVE' ORDER BY id",
        )
        .fetch_all(&admin)
        .await?;
        let users: Value = active
            .iter()
            .map(|e| {
                let gone = ["f.mgr@acme.test", "f.fail@acme.test"].contains(&e.as_str());
                json!({"primaryEmail": e, "suspended": gone})
            })
            .collect();
        let (token, users_url, server) = fake_directory(json!([{"users": users}]), None).await?;
        let service_account = service_account()?;
        let reconciler =
            DirectoryReconcileService::new(&db, test_client(&service_account, &token, &users_url));
        let notifier = Notifier::new(None, "http://hr.example.test");
        take_sent();
        let result = run(&reconciler, &notifier, true, "3600").await;
        server.abort();
        sqlx::raw_sql("DROP TRIGGER b7_fail ON employees; DROP FUNCTION b7_fail();")
            .execute(&admin)
            .await?;
        assert!(result.is_err());

        let states: Value = sqlx::query_scalar(
            "SELECT json_agg(json_build_array(id, status) ORDER BY id) FROM employees
            WHERE id IN ('emp-b7f-mgr', 'emp-b7f-report', 'emp-zz-b7f-fail')",
        )
        .fetch_one(&admin)
        .await?;
        assert_eq!(
            states,
            json!([
                ["emp-b7f-mgr", "SUSPENDED"],
                ["emp-b7f-report", "ACTIVE"],
                ["emp-zz-b7f-fail", "ACTIVE"]
            ])
        );
        let sent = take_sent();
        assert_eq!(sent.len(), 1);
        let team = "Problem: emp-b7f-mgr is no longer active and leaves 1 active direct reports with 0 \
                    pending leave requests. No one can approve their leave until HR reassigns them.\n\
                    Problem: The reconcile cycle failed; see the job log.\n";
        assert!(sent[0].2.contains(team), "{}", sent[0].2);
        Ok(())
    }
}
