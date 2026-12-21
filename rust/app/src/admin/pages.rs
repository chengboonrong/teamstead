//! Admin pages, including the separate employee actions from ADR-127.
use super::service::Record;
use crate::domain::Actor;
use crate::domain::requests::{Decision, RequestStatus, check_decision, status_filter};
use crate::pycompat::web::html_escape as esc;
use serde_json::Value;

/// `str(r[key])` for a value `_json_safe` already turned into text; `None` prints as `''` only
/// where the original writes `or ''`, which is every place this is used.
fn s<'a>(r: &'a Record, key: &str) -> &'a str {
    r.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `f"{r[key]}"` for numbers and decimals.
fn raw(r: &Record, key: &str) -> String {
    match r.get(key) {
        Some(Value::String(v)) => v.clone(),
        Some(Value::Null) | None => "None".into(),
        Some(v) => v.to_string(),
    }
}

fn yes(r: &Record, key: &str) -> &'static str {
    if r.get(key).and_then(Value::as_bool).unwrap_or(false) {
        "Yes"
    } else {
        "No"
    }
}

const NAV: &str = concat!(
    "<nav style=\"margin-bottom:16px\">",
    "<a href=\"/admin\">Dashboard</a> | ",
    "<a href=\"/admin/employees\">Employees</a> | ",
    "<a href=\"/admin/leave-types\">Leave Types</a> | ",
    "<a href=\"/admin/balances\">Balances &amp; CSV</a> | ",
    "<a href=\"/admin/holidays\">Holidays</a> | ",
    "<a href=\"/admin/leave-requests\">Leave Requests</a> | ",
    "<a href=\"/admin/payslips\">Payslips Zip</a> | ",
    "<a href=\"/admin/audit\">Audit Log</a>",
    "</nav>",
);

/// `_render_layout`.
pub fn layout(title: &str, actor: &Actor, body: &str) -> String {
    let title = esc(title);
    let name = esc(&actor.full_name);
    let email = esc(&actor.work_email);
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>{title} — HR Admin</title>
  <style>
    body {{ font-family: system-ui, sans-serif; max-width: 1100px; margin: 24px auto; padding: 0 16px; }}
    table {{ border-collapse: collapse; width: 100%; margin: 12px 0; }}
    th, td {{ border: 1px solid #ddd; padding: 6px 8px; text-align: left; font-size: 14px; }}
    th {{ background: #f5f5f5; }}
    form.inline {{ display: inline; }}
    .card {{ border: 1px solid #ddd; padding: 12px; margin: 12px 0; }}
  </style>
</head>
<body>
  <header>
    <h1>{title}</h1>
    <p>Signed in as {name} ({email})</p>
    {NAV}
  </header>
  {body}
</body>
</html>"#
    )
}

pub fn dashboard(actor: &Actor, csrf: &str) -> String {
    let body = format!(
        "<p>Use the navigation bar to manage employees, leave types, opening balances, \
         holidays, leave requests (including no-manager approvals and approved-leave corrections), \
         bulk payslip PDFs, and the append-only audit log.</p>\
         <input type=\"hidden\" name=\"csrf_token\" value=\"{}\" />",
        esc(csrf)
    );
    layout("HR Admin Dashboard", actor, &body)
}

fn employee_row(r: &Record, csrf: &str) -> String {
    let id = esc(s(r, "id"));
    let name = esc(s(r, "full_name"));
    let dept = esc(s(r, "department"));
    let manager = esc(s(r, "reporting_manager_id"));
    let email = esc(s(r, "work_email"));
    let status = esc(s(r, "status"));
    let hr = yes(r, "is_hr_admin");
    let (role, label) = if hr == "Yes" {
        ("revoke", "Revoke HR access")
    } else {
        ("grant", "Grant HR access")
    };
    let fields = format!(
        r#"<input type="hidden" name="csrf_token" value="{csrf}"><input type="hidden" name="employee_id" value="{id}">"#
    );
    let actions = if status == "TERMINATED" {
        String::from("Retired")
    } else {
        format!(
            r#"<details><summary>Manage {id}</summary>
<form method="post">{fields}
<label>Name <input name="full_name" value="{name}" required></label>
<label>Department <input name="department" value="{dept}" required></label>
<label>Manager ID <input name="reporting_manager_id" value="{manager}"></label>
<button name="action" value="profile">Save profile</button></form>
<form method="post">{fields}<button name="action" value="{role}">{label}</button></form>
<form method="post">{fields}<label>New status <select name="status" required><option value="">Choose status</option><option>ACTIVE</option><option>SUSPENDED</option><option>TERMINATED</option></select></label>
<button name="action" value="status">Change status</button> Termination is permanent.</form>
<form method="post">{fields}<label>IT-verified email <input type="email" name="work_email" required></label>
<button name="action" value="rebind">Change email and revoke credentials</button></form></details>"#
        )
    };
    format!(
        "<tr><td>{id}</td><td>{name}</td><td>{email}</td><td>{dept}</td><td>{status}</td><td>{manager}</td><td>{hr}</td><td>{actions}</td></tr>"
    )
}

pub fn employees(actor: &Actor, csrf: &str, rows: &[Record]) -> String {
    let csrf = esc(csrf);
    let trs: String = rows.iter().map(|r| employee_row(r, &csrf)).collect();
    let body = format!(
        r#"
        <div class="card">
          <h2>Create Employee</h2>
          <form method="post" action="/admin/employees">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input name="employee_id" placeholder="emp-id" required />
            <input type="email" name="work_email" placeholder="email@acme.test" required />
            <input name="full_name" placeholder="Full Name" required />
            <input name="department" placeholder="Department" required />
            <input name="reporting_manager_id" placeholder="manager id (optional)" />
            <button name="action" value="create">Create employee</button>
          </form>
        </div>
        <table>
          <thead><tr><th>ID</th><th>Name</th><th>Email</th><th>Department</th><th>Status</th><th>Manager</th><th>HR Admin</th><th>Actions</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        "#
    );
    layout("Employees", actor, &body)
}

pub fn leave_types(actor: &Actor, csrf: &str, rows: &[Record]) -> String {
    let csrf = esc(csrf);
    let trs: String = rows
        .iter()
        .map(|r| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(s(r, "code")),
                esc(s(r, "display_name")),
                esc(s(r, "chat_label")),
                yes(r, "requires_document"),
            )
        })
        .collect();
    let body = format!(
        r#"
        <div class="card">
          <h2>Create or Update Leave Type</h2>
          <form method="post" action="/admin/leave-types">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input name="code" placeholder="CODE" required />
            <input name="display_name" placeholder="Display Name" required />
            <input name="chat_label" placeholder="Chat Label (e.g. Leave)" required />
            <label><input type="checkbox" name="requires_document" value="true" /> Requires Document</label>
            <button type="submit">Save</button>
          </form>
        </div>
        <table>
          <thead><tr><th>Code</th><th>Display Name</th><th>Chat Label</th><th>Requires Doc</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        "#
    );
    layout("Leave Types", actor, &body)
}

#[derive(Clone, Copy)]
pub enum ImportKind {
    Balances,
    Payslips,
}

impl ImportKind {
    fn path(self) -> &'static str {
        match self {
            Self::Balances => "/admin/balances",
            Self::Payslips => "/admin/payslips",
        }
    }
}

pub fn import_receipt(actor: &Actor, result: &Value, kind: ImportKind) -> String {
    let message = match kind {
        ImportKind::Balances => format!("Balances saved: {}.", result["imported_count"]),
        ImportKind::Payslips => format!(
            "Payslips published: {} for {}.",
            result["uploaded_count"],
            esc(result["period_id"].as_str().unwrap_or(""))
        ),
    };
    layout(
        "Import receipt",
        actor,
        &format!(
            r#"<div class="card"><h2>Receipt</h2><p>{message}</p><a href="{}">Back to imports</a></div>"#,
            kind.path()
        ),
    )
}

pub fn import_review(actor: &Actor, csrf: &str, review: &Value, kind: ImportKind) -> String {
    let (title, action, accept, missing) = match kind {
        ImportKind::Balances => (
            "Opening balances",
            "import-csv",
            ".csv",
            "Active employees omitted from the CSV",
        ),
        ImportKind::Payslips => (
            "Payslips",
            "bulk-upload",
            ".zip",
            "Payroll roster entries without a PDF",
        ),
    };
    let field = |v: &Value| esc(v.as_str().unwrap_or(""));
    let list = |items: &Value| {
        items
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| format!("<li>{}</li>", field(v)))
            .collect::<String>()
    };
    let details = |v: &Value| {
        if v.is_null() {
            return "New".to_owned();
        }
        match kind {
            ImportKind::Balances => format!(
                "Entitled {}, used {}, held {}",
                field(&v["entitled"]),
                field(&v["used"]),
                field(&v["held"])
            ),
            ImportKind::Payslips => format!(
                "Pay date {}<br>SHA-256 <code>{}</code>",
                field(&v["pay_date"]),
                esc(v["sha256"].as_str().unwrap_or("unavailable"))
            ),
        }
    };
    let rows: String = review["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let source = match kind {
                ImportKind::Balances => format!(
                    "Line {} · {} {}{}",
                    r["line"],
                    field(&r["leave_type"]),
                    r["year"],
                    if r["used_omitted"] == true {
                        " · used days omitted"
                    } else {
                        ""
                    }
                ),
                ImportKind::Payslips => format!(
                    "{} · {}",
                    field(&r["file"]),
                    if r["verified"] == true {
                        "Verified"
                    } else {
                        "Unverified"
                    }
                ),
            };
            format!(
                "<tr><td>{}</td><td>{source}</td><td>{}</td><td>{}</td></tr>",
                field(&r["employee_id"]),
                details(&r["previous"]),
                details(&r["proposed"])
            )
        })
        .collect();
    let mut extra = String::new();
    let mut context = String::new();
    if let ImportKind::Payslips = kind {
        for key in ["period_id", "pay_date", "roster_id"] {
            extra.push_str(&hidden(key, review[key].as_str().unwrap_or("")));
        }
        context = format!(
            "<p>Period {} · Payroll roster {}</p>",
            field(&review["period_id"]),
            esc(review["roster_id"].as_str().unwrap_or("required"))
        );
    }
    let path = kind.path();
    let confirm = if let Some(version) = review["version"].as_str() {
        format!(
            r#"<form method="post" action="{path}/{action}" enctype="multipart/form-data">
            {}{}{}{extra}
            <p>Choose the same file again within 10 minutes. Confirmation saves all new rows and replaces the entries shown above.</p>
            <input type="file" name="file" accept="{accept}" required />
            <button type="submit">Confirm import and replacements</button>
          </form>"#,
            hidden("csrf_token", csrf),
            hidden("step", "confirm"),
            hidden("version", version)
        )
    } else {
        format!(
            r#"<div role="alert"><strong>Cannot confirm</strong><ul>{}</ul>Check the ZIP and request the matching roster ID from payroll.</div>"#,
            list(&review["errors"])
        )
    };
    let body = format!(
        r#"
        <div class="card">
          <h2>{title} review</h2>
          <p>No changes have been published.</p>{context}
          <p>Total {} · Matched {} · Missing {} · Duplicates {} · Replacements {}</p>
          <p>{missing}</p><ul>{}</ul>
          <table style="overflow-wrap:anywhere">
            <thead><tr><th>Employee</th><th>Source</th><th>Current</th><th>Proposed</th></tr></thead>
            <tbody>{rows}</tbody>
          </table>
          {confirm}
          <p><a href="{path}">Start another review</a></p>
        </div>"#,
        review["count"],
        review["matched_count"],
        review["missing_count"],
        review["duplicate_count"],
        review["replacement_count"],
        list(&review["omissions"])
    );
    layout("Import review", actor, &body)
}

pub fn balances(actor: &Actor, csrf: &str, rows: &[Record]) -> String {
    let csrf = esc(csrf);
    let trs: String = rows
        .iter()
        .map(|r| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(s(r, "employee_id")),
                esc(s(r, "full_name")),
                esc(s(r, "leave_type")),
                raw(r, "year"),
                raw(r, "entitled_days"),
                raw(r, "used_days"),
                raw(r, "held_days"),
                raw(r, "remaining_days"),
            )
        })
        .collect();
    let body = format!(
        r#"
        <div class="card">
          <h2>Import Opening Balances (CSV)</h2>
          <p>CSV template (UTF-8)</p>
          <pre>employee_id,leave_type,year,entitled_days,used_days
emp-alice,ANNUAL,2027,18,</pre>
          <p>Leave used days blank to keep the current total or start with approved leave. Duplicate employee, type and year combinations block the batch. Review before saving.</p>
          <form method="post" action="/admin/balances/import-csv" enctype="multipart/form-data">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input type="file" name="file" accept=".csv,text/csv" required />
            <input type="hidden" name="step" value="preview" />
            <button type="submit">Review CSV</button>
          </form>
        </div>
        <div class="card">
          <h2>Set Single Balance</h2>
          <form method="post" action="/admin/balances">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input name="employee_id" placeholder="employee_id" required />
            <input name="leave_type" placeholder="ANNUAL" required />
            <input name="year" type="number" value="2026" required />
            <input name="entitled_days" placeholder="18.0" required />
            <input name="used_days" placeholder="used (optional)" />
            <button type="submit">Save</button>
          </form>
        </div>
        <table>
          <thead><tr><th>Employee ID</th><th>Name</th><th>Type</th><th>Year</th><th>Entitled</th><th>Used</th><th>Held</th><th>Remaining</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        "#
    );
    layout("Leave Balances", actor, &body)
}

pub fn holidays(actor: &Actor, csrf: &str, rows: &[Record]) -> String {
    let csrf = esc(csrf);
    let trs: String = rows
        .iter()
        .map(|r| {
            format!(
                "<tr><td>{}</td><td>{}</td></tr>",
                esc(s(r, "date")),
                esc(s(r, "name"))
            )
        })
        .collect();
    let body = format!(
        r#"
        <div class="card">
          <h2>Add or Update Holiday</h2>
          <form method="post" action="/admin/holidays">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input name="date" placeholder="YYYY-MM-DD" required />
            <input name="name" placeholder="Holiday Name" required />
            <button type="submit">Save</button>
          </form>
        </div>
        <table>
          <thead><tr><th>Date</th><th>Name</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        "#
    );
    layout("Holidays", actor, &body)
}

/// B1 (ADR-133): the HR controls a request offers. Decisions follow `check_decision`, as the
/// confirmation does: a request with a manager, active or not (B7), and HR's own get none.
pub fn hr_actions(actor_id: &str, r: &Record) -> Vec<&'static str> {
    let Ok(Some(status)) = status_filter(Some(s(r, "status"))) else {
        return vec![];
    };
    let employee = s(r, "employee_id");
    let manager = r.get("reporting_manager_id").and_then(Value::as_str);
    let mut out = Vec::new();
    for (decision, name) in [
        (Decision::Approved, "APPROVED"),
        (Decision::Rejected, "REJECTED"),
    ] {
        if check_decision(actor_id, true, decision, Some((employee, manager, status))).is_ok() {
            out.push(name);
        }
    }
    if employee != actor_id {
        match status {
            RequestStatus::PendingDocument => out.push("document-received"),
            RequestStatus::Approved => out.extend(["adjust", "cancel"]),
            _ => {}
        }
    }
    out
}

fn hidden(name: &str, value: &str) -> String {
    format!(
        "<input type=\"hidden\" name=\"{}\" value=\"{}\" />",
        esc(name),
        esc(value)
    )
}

/// The queue's forms for one request: each opens a preview that writes nothing.
fn queue_forms(actor_id: &str, csrf: &str, r: &Record) -> String {
    let actions = hr_actions(actor_id, r);
    let id = esc(s(r, "id"));
    let open = |path: &str| {
        format!(
            "<form method=\"post\" action=\"/admin/leave-requests/{id}/{path}\">{}{}",
            hidden("csrf_token", csrf),
            hidden("step", "preview")
        )
    };
    let mut out = String::new();
    let buttons: String = actions
        .iter()
        .filter_map(|a| match *a {
            "APPROVED" => {
                Some("<button name=\"decision\" value=\"APPROVED\">Review approval</button>")
            }
            "REJECTED" => {
                Some("<button name=\"decision\" value=\"REJECTED\">Review rejection</button>")
            }
            _ => None,
        })
        .collect();
    if !buttons.is_empty() {
        out += &format!(
            "{}<label>Note <input name=\"note\" /></label> {buttons}</form>",
            open("decide")
        );
    }
    if actions.contains(&"document-received") {
        out += &format!(
            "{}<button>Review document receipt</button></form>",
            open("document-received")
        );
    }
    if actions.contains(&"adjust") {
        out += &format!(
            "{}<label>New days <input name=\"new_working_days\" required /></label> \
             <label>Reason <input name=\"note\" required /></label> \
             <button>Review correction</button></form>",
            open("adjust")
        );
    }
    if actions.contains(&"cancel") {
        out += &format!(
            "{}<label>Reason <input name=\"note\" /></label> <button>Review cancellation</button></form>",
            open("cancel")
        );
    }
    out
}

/// `views` is `leave_request_views` of the listed rows, for their history.
pub fn leave_requests(actor: &Actor, csrf: &str, rows: &[Record], views: &[Record]) -> String {
    let trs: String = rows
        .iter()
        .map(|r| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}..{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(s(r, "id")),
                esc(s(r, "full_name")),
                esc(s(r, "display_name")),
                esc(s(r, "start_date")),
                esc(s(r, "end_date")),
                raw(r, "working_days"),
                esc(s(r, "status")),
                esc(s(r, "document_status")),
                esc(s(r, "reason")),
                esc(s(r, "decided_by")),
                esc(s(r, "decision_note")),
                queue_forms(&actor.id, csrf, r),
            )
        })
        .collect();
    // The history follows the rows' order, and each request's in its own order.
    let history: String = rows
        .iter()
        .filter_map(|r| views.iter().find(|v| v.get("id") == r.get("id")))
        .flat_map(|v| v.get("history").and_then(Value::as_array).into_iter().flatten())
        .filter_map(Value::as_object)
        .map(|h| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(s(h, "created_at")),
                esc(s(h, "request_id")),
                esc(s(h, "action")),
                esc(s(h, "actor_id")),
                esc(s(h, "reason")),
                esc(s(h, "before")),
                esc(s(h, "after")),
            )
        })
        .collect();
    let body = format!(
        r#"
        <p>Decision controls appear only on requests without a manager that are not your own. Each opens a preview; nothing changes until you confirm it.</p>
        <table>
          <thead><tr><th>ID</th><th>Employee</th><th>Type</th><th>Dates</th><th>Days</th><th>Status</th><th>Doc</th><th>Reason</th><th>Decided by</th><th>Decision note</th><th>Actions</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        <h2>History</h2>
        <table>
          <thead><tr><th>When (UTC)</th><th>Request</th><th>Change</th><th>By</th><th>Reason</th><th>Before</th><th>After</th></tr></thead>
          <tbody>{history}</tbody>
        </table>
        "#
    );
    layout("Leave Requests", actor, &body)
}

/// B1 (ADR-133): what confirming `what` on `r` would do, and the form that does it.
/// `path` is the action's route suffix; `fields` echo the queue form's inputs. `outcome` is
/// the version to confirm, or why the confirmation would be refused.
pub fn leave_request_preview(
    actor: &Actor,
    csrf: &str,
    r: &Record,
    path: &str,
    what: &str,
    fields: &[(&str, String)],
    outcome: Result<String, String>,
) -> String {
    let days = raw(r, "working_days");
    let field = |name: &str| {
        fields
            .iter()
            .find(|(k, _)| *k == name)
            .map_or("", |(_, v)| v.as_str())
    };
    let (title, impact) = match what {
        "APPROVED" => (
            "Approve leave",
            format!("Moves {days} held days to used. The remaining balance does not change. The employee is notified."),
        ),
        "REJECTED" => (
            "Reject leave",
            format!("Releases {days} held days to the remaining balance. The employee is notified with the note."),
        ),
        "document-received" => (
            "Receive document",
            "Marks the document received. The request moves to PENDING_APPROVAL; the balance does not change.".into(),
        ),
        "adjust" => (
            "Correct approved leave",
            format!(
                "Changes the approved days from {days} to {}. Used days change by the difference. The employee is notified.",
                esc(field("new_working_days"))
            ),
        ),
        _ => (
            "Cancel leave",
            format!("Cancels the request and returns its {days} days to the remaining balance. The employee is notified."),
        ),
    };
    let echoed: String = fields.iter().map(|(k, v)| hidden(k, v)).collect();
    let confirm = match outcome {
        Ok(version) => format!(
            "<form method=\"post\" action=\"/admin/leave-requests/{}/{path}\">{}{}{}{echoed}\
             <button type=\"submit\">Confirm</button></form>",
            esc(s(r, "id")),
            hidden("csrf_token", csrf),
            hidden("step", "confirm"),
            hidden("version", &version),
        ),
        Err(refused) => format!(
            "<p role=\"alert\"><strong>Cannot confirm:</strong> {}</p>",
            esc(&refused)
        ),
    };
    let balance = if r.get("entitled_days").is_none_or(Value::is_null) {
        "No balance row for this type and year".to_owned()
    } else {
        format!(
            "entitled {}, used {}, held {}",
            raw(r, "entitled_days"),
            raw(r, "used_days"),
            raw(r, "held_days")
        )
    };
    let note = match field("note") {
        "" => String::new(),
        n => format!("<p>Note: {}</p>", esc(n)),
    };
    let body = format!(
        r#"
        <div class="card">
          <h2>{title}: preview</h2>
          <table>
            <tr><th>Request</th><td>{id}</td></tr>
            <tr><th>Employee</th><td>{name} ({employee})</td></tr>
            <tr><th>Type</th><td>{kind}</td></tr>
            <tr><th>Dates</th><td>{start}..{end}</td></tr>
            <tr><th>Days</th><td>{days}</td></tr>
            <tr><th>Status</th><td>{status}</td></tr>
            <tr><th>Balance</th><td>{balance}</td></tr>
          </table>
          <p><strong>Impact:</strong> {impact}</p>
          {note}
          {confirm}
          <p><a href="/admin/leave-requests">Back to the queue</a></p>
        </div>
        "#,
        id = esc(s(r, "id")),
        name = esc(s(r, "full_name")),
        employee = esc(s(r, "employee_id")),
        kind = esc(s(r, "display_name")),
        start = esc(s(r, "start_date")),
        end = esc(s(r, "end_date")),
        status = esc(s(r, "status")),
    );
    layout(title, actor, &body)
}

/// B1 (ADR-133): the result of a confirmed queue action.
pub fn leave_request_receipt(actor: &Actor, result: &Value) -> String {
    let trs: String = result
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            let v = match v {
                Value::String(v) => v.clone(),
                Value::Null => String::new(),
                v => v.to_string(),
            };
            format!("<tr><th>{}</th><td>{}</td></tr>", esc(k), esc(&v))
        })
        .collect();
    let body = format!(
        r#"
        <div class="card">
          <h2>Receipt</h2>
          <table>{trs}</table>
          <p><a href="/admin/leave-requests">Back to the queue</a></p>
        </div>
        "#
    );
    layout("Leave request updated", actor, &body)
}

pub fn payslips(actor: &Actor, csrf: &str, rows: &[Record]) -> String {
    let csrf = esc(csrf);
    let trs: String = rows
        .iter()
        .map(|r| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(s(r, "period_id")),
                esc(s(r, "employee_id")),
                esc(s(r, "full_name")),
                esc(s(r, "pay_date")),
                esc(s(r, "uploaded_by")),
            )
        })
        .collect();
    let body = format!(
        r#"
        <div class="card">
          <h2>Bulk Upload Payslips (ZIP of &lt;employee_id&gt;.pdf)</h2>
          <p>ZIP template for 2026-12</p>
          <pre>emp-alice.pdf
emp-bob.pdf</pre>
          <p>Use one PDF per employee. Get the roster ID separately from payroll. Each employee, period and SHA-256 digest must match before you can publish.</p>
          <form method="post" action="/admin/payslips/bulk-upload" enctype="multipart/form-data">
            <input type="hidden" name="csrf_token" value="{csrf}" />
            <input name="period_id" placeholder="YYYY-MM (e.g. 2026-12)" required />
            <input name="pay_date" placeholder="YYYY-MM-DD" required />
            <input type="file" name="file" accept=".zip,application/zip" required />
            <input type="hidden" name="step" value="preview" />
            <label>Payroll roster ID <input name="roster_id" placeholder="UUID from payroll" /></label>
            <button type="submit">Review ZIP</button>
          </form>
        </div>
        <table>
          <thead><tr><th>Period</th><th>Employee ID</th><th>Name</th><th>Pay Date</th><th>Uploaded By</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        "#
    );
    layout("Payslips", actor, &body)
}

pub fn audit(actor: &Actor, rows: &[Record]) -> String {
    let trs: String = rows
        .iter()
        .map(|r| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                esc(s(r, "timestamp_utc")),
                esc(s(r, "source")),
                esc(s(r, "action_name")),
                esc(s(r, "actor_employee_id")),
                esc(s(r, "target_record_id")),
                esc(s(r, "outcome")),
            )
        })
        .collect();
    let body = format!(
        r#"
        <table>
          <thead><tr><th>Timestamp (UTC)</th><th>Source</th><th>Action</th><th>Actor</th><th>Target</th><th>Outcome</th></tr></thead>
          <tbody>{trs}</tbody>
        </table>
        "#
    );
    layout("Audit Log", actor, &body)
}
