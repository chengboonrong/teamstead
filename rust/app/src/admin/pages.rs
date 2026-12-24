//! Admin pages, including the separate employee actions from ADR-127.
use super::service::Record;
use crate::domain::Actor;
use crate::domain::requests::{Decision, RequestStatus, check_decision, status_filter};
use crate::page::{self, label};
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

/// A stored code in words.
fn code(r: &Record, key: &str) -> String {
    esc(label(s(r, key)))
}

const NAV: [(&str, &str); 8] = [
    ("/admin", "Dashboard"),
    ("/admin/employees", "Employees"),
    ("/admin/leave-types", "Leave Types"),
    ("/admin/balances", "Balances &amp; CSV"),
    ("/admin/holidays", "Holidays"),
    ("/admin/leave-requests", "Leave Requests"),
    ("/admin/payslips", "Payslips Zip"),
    ("/admin/audit", "Audit Log"),
];

/// `section` is the path of the navigation link this page belongs to.
pub fn layout(title: &str, section: &str, actor: &Actor, body: &str) -> String {
    let nav: String = NAV
        .iter()
        .map(|(path, name)| {
            let current = if *path == section {
                " aria-current=\"true\""
            } else {
                ""
            };
            format!("<a href=\"{path}\"{current}>{name}</a>")
        })
        .collect();
    page::frame(
        &format!("{title} — HR Admin"),
        "wide",
        &format!(
            r#"<header>
<div class="brand">{} <span>Signed in as {} ({})</span>
<form method="post" action="/logout"><button class="quiet">Sign out</button></form></div>
<nav aria-label="HR Admin">{nav}</nav>
</header>
<main>
<h1>{}</h1>
{body}
</main>"#,
            page::brand_name(),
            esc(&actor.full_name),
            esc(&actor.work_email),
            esc(title),
        ),
    )
}

/// A table that scrolls sideways in its own box on a narrow screen. `rows` is HTML.
fn table(name: &str, heads: &[&str], rows: &str) -> String {
    let heads: String = heads
        .iter()
        .map(|h| format!("<th scope=\"col\">{h}</th>"))
        .collect();
    format!(
        "<div class=\"scroll\" role=\"region\" aria-label=\"{name}\" tabindex=\"0\"><table>\n\
         <thead><tr>{heads}</tr></thead>\n<tbody>{rows}</tbody>\n</table></div>"
    )
}

/// A row's forms, which `button` opens over the page. The browser's popover needs no script.
/// `title` and `forms` are HTML.
fn popup(id: &str, button: &str, title: &str, forms: &str) -> String {
    format!(
        r#"<button type="button" class="quiet" popovertarget="{id}" aria-label="{button}: {title}">{button}</button>
<div popover id="{id}" role="dialog" aria-labelledby="{id}-title">
<div class="title"><h2 id="{id}-title">{title}</h2><button type="button" class="quiet" popovertarget="{id}" popovertargetaction="hide">Close</button></div>
{forms}
</div>"#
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
    layout("HR Admin Dashboard", "/admin", actor, &body)
}

fn employee_row(n: usize, r: &Record, csrf: &str) -> String {
    let id = esc(s(r, "id"));
    let name = esc(s(r, "full_name"));
    let dept = esc(s(r, "department"));
    let manager = esc(s(r, "reporting_manager_id"));
    let status = s(r, "status");
    let hr = yes(r, "is_hr_admin");
    let actions = if status == "TERMINATED" {
        String::new()
    } else {
        let open = format!(
            "<form method=\"post\" action=\"/admin/employees\">{}{}",
            hidden("csrf_token", csrf),
            hidden("employee_id", s(r, "id"))
        );
        // These three open a preview that writes nothing (ADR-164).
        let preview = format!("{open}{}", hidden("step", "preview"));
        let statuses: String = ["ACTIVE", "SUSPENDED", "TERMINATED"]
            .into_iter()
            .filter(|v| *v != status)
            .map(|v| format!("<option value=\"{v}\">{}</option>", label(v)))
            .collect();
        let (role, change) = if hr == "Yes" {
            ("revoke", "Review removing HR access")
        } else {
            ("grant", "Review giving HR access")
        };
        let forms = format!(
            r#"
{open}<h3>Profile</h3><div class="fields">
<label>Name <input name="full_name" value="{name}" required></label>
<label>Department <input name="department" value="{dept}" required></label>
<label>Manager ID <input name="reporting_manager_id" value="{manager}"></label>
<button name="action" value="profile">Save profile</button></div></form>
{preview}<h3>Status</h3><div class="fields">
<label>New status <select name="status" required><option value="">Choose status</option>{statuses}</select></label>
<button class="quiet" name="action" value="status">Review status change</button></div></form>
{preview}<h3>HR access</h3><div class="fields">
<button class="quiet" name="action" value="{role}">{change}</button></div></form>
{preview}<h3>Email</h3><div class="fields">
<label>IT-verified email <input type="email" name="work_email" required></label>
<button class="quiet" name="action" value="rebind">Review email change</button></div></form>
"#
        );
        popup(
            &format!("manage-{n}"),
            "Manage",
            &format!("{name} ({id})"),
            &forms,
        )
    };
    format!(
        "<tr><td>{id}</td><td>{name}</td><td>{}</td><td>{dept}</td><td>{}</td><td>{manager}</td><td>{hr}</td><td>{actions}</td></tr>",
        esc(s(r, "work_email")),
        code(r, "status"),
    )
}

pub fn employees(actor: &Actor, csrf: &str, rows: &[Record]) -> String {
    let trs: String = rows
        .iter()
        .enumerate()
        .map(|(n, r)| employee_row(n, r, csrf))
        .collect();
    let body = format!(
        r#"<div class="card">
<h2>Create Employee</h2>
<form method="post" action="/admin/employees">{}<div class="fields">
<label>Employee ID <input name="employee_id" placeholder="emp-id" required /></label>
<label>Work email <input type="email" name="work_email" placeholder="email@acme.test" required /></label>
<label>Full name <input name="full_name" required /></label>
<label>Department <input name="department" required /></label>
<label>Manager ID (optional) <input name="reporting_manager_id" /></label>
<button name="action" value="create">Create employee</button>
</div></form>
</div>
{}"#,
        hidden("csrf_token", csrf),
        table(
            "Employees",
            &[
                "ID",
                "Name",
                "Email",
                "Department",
                "Status",
                "Manager",
                "HR Admin",
                "Actions",
            ],
            &trs,
        ),
    );
    layout("Employees", "/admin/employees", actor, &body)
}

/// ADR-164: what a change to `r` would do, and the form that does it. `value` is the new status
/// or email address.
pub fn employee_preview(
    actor: &Actor,
    csrf: &str,
    r: &Record,
    action: &str,
    value: &str,
) -> String {
    let name = esc(s(r, "full_name"));
    let new = esc(value);
    let (title, impact, button) = match (action, value) {
        ("grant", _) => (
            "Give HR access",
            format!(
                "{name} can manage employees, leave and balances, open uploaded documents, \
                 publish payslips, read the audit log, and give HR access to others."
            ),
            "Give HR access",
        ),
        ("revoke", _) => (
            "Remove HR access",
            format!(
                "{name} can no longer open HR Admin. Their own leave and payslips stay available to them."
            ),
            "Remove HR access",
        ),
        ("rebind", _) => (
            "Change email",
            format!("{name} is signed out everywhere and must sign in again as {new}."),
            "Change email and sign them out",
        ),
        (_, "TERMINATED") => (
            "Terminate employee",
            format!(
                "<strong>This cannot be undone.</strong> {name} is signed out everywhere, and the \
                 employee ID {} can never be used again.",
                esc(s(r, "id"))
            ),
            "Terminate permanently",
        ),
        (_, "SUSPENDED") => (
            "Suspend employee",
            format!(
                "{name} cannot sign in or use a connected assistant until HR sets the status back to Active."
            ),
            "Suspend",
        ),
        _ => (
            "Activate employee",
            format!("{name} can sign in and use Teamstead again."),
            "Activate",
        ),
    };
    let reports = r.get("reports").and_then(Value::as_i64).unwrap_or(0);
    let team = if reports > 0 && matches!(value, "SUSPENDED" | "TERMINATED") {
        format!(
            "<p><strong>Active employees who report to {name}: {reports}.</strong> Give each a new \
             manager. Until then nobody can decide on their leave.</p>"
        )
    } else {
        String::new()
    };
    let field = match action {
        "status" => hidden("status", value),
        "rebind" => hidden("work_email", value),
        _ => String::new(),
    };
    let class = if value == "TERMINATED" {
        " class=\"danger\""
    } else {
        ""
    };
    let body = format!(
        r#"<div class="card">
<h2>Preview</h2>
<dl>
<dt>Employee</dt><dd>{name} ({id})</dd>
<dt>Email</dt><dd>{email}</dd>
<dt>Status now</dt><dd>{status}</dd>
<dt>HR access</dt><dd>{hr}</dd>
</dl>
<p>{impact}</p>
{team}<form method="post" action="/admin/employees">{csrf}{employee}{step}{field}<div class="choices">
<button name="action" value="{action}"{class}>{button}</button>
<a href="/admin/employees">Back without changes</a>
</div></form>
</div>"#,
        id = esc(s(r, "id")),
        email = esc(s(r, "work_email")),
        status = code(r, "status"),
        hr = yes(r, "is_hr_admin"),
        csrf = hidden("csrf_token", csrf),
        employee = hidden("employee_id", s(r, "id")),
        step = hidden("step", "confirm"),
    );
    layout(title, "/admin/employees", actor, &body)
}

pub fn leave_types(actor: &Actor, csrf: &str, rows: &[Record]) -> String {
    let csrf = hidden("csrf_token", csrf);
    let trs: String = rows
        .iter()
        .enumerate()
        .map(|(n, r)| {
            let code = esc(s(r, "code"));
            let name = esc(s(r, "display_name"));
            let chat = esc(s(r, "chat_label"));
            let requires = yes(r, "requires_document");
            let checked = if requires == "Yes" { " checked" } else { "" };
            // The form starts from the stored values, so a new name keeps the document rule.
            let form = format!(
                r#"
<form method="post" action="/admin/leave-types">{csrf}{}<div class="fields">
<label>Display name <input name="display_name" value="{name}" required /></label>
<label>Chat label <input name="chat_label" value="{chat}" required /></label>
<label class="check"><input type="checkbox" name="requires_document" value="true"{checked} /> Requires a document</label>
<button type="submit">Save changes</button></div></form>
"#,
                hidden("code", s(r, "code"))
            );
            format!(
                "<tr><td>{code}</td><td>{name}</td><td>{chat}</td><td>{requires}</td><td>{}</td></tr>",
                popup(&format!("edit-{n}"), "Edit", &code, &form),
            )
        })
        .collect();
    let body = format!(
        r#"<div class="card">
<h2>Create Leave Type</h2>
<form method="post" action="/admin/leave-types">{csrf}{}<div class="fields">
<label>Code <input name="code" placeholder="ANNUAL" required /></label>
<label>Display name <input name="display_name" placeholder="Annual leave" required /></label>
<label>Chat label <input name="chat_label" placeholder="Leave" required /></label>
<label class="check"><input type="checkbox" name="requires_document" value="true" /> Requires a document</label>
<button type="submit">Create leave type</button>
</div></form>
</div>
{}"#,
        hidden("action", "create"),
        table(
            "Leave types",
            &[
                "Code",
                "Display Name",
                "Chat Label",
                "Requires Doc",
                "Actions",
            ],
            &trs,
        ),
    );
    layout("Leave Types", "/admin/leave-types", actor, &body)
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
        kind.path(),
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
            <div class="fields"><label>The same {accept} file <input type="file" name="file" accept="{accept}" required /></label>
            <button type="submit">Confirm import and replacements</button></div>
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
          {}
          {confirm}
          <p><a href="{path}">Start another review</a></p>
        </div>"#,
        review["count"],
        review["matched_count"],
        review["missing_count"],
        review["duplicate_count"],
        review["replacement_count"],
        list(&review["omissions"]),
        table(
            "Changes",
            &["Employee", "Source", "Current", "Proposed"],
            &rows
        ),
    );
    layout("Import review", path, actor, &body)
}

pub fn balances(actor: &Actor, csrf: &str, rows: &[Record]) -> String {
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
    let csrf = hidden("csrf_token", csrf);
    let body = format!(
        r#"<div class="card">
<h2>Import Opening Balances (CSV)</h2>
<p>CSV template (UTF-8)</p>
<pre>employee_id,leave_type,year,entitled_days,used_days
emp-alice,ANNUAL,2027,18,</pre>
<p>Leave used days blank to keep the current total or start with approved leave. Duplicate employee, type and year combinations block the batch. Review before saving.</p>
<form method="post" action="/admin/balances/import-csv" enctype="multipart/form-data">{csrf}{}<div class="fields">
<label>CSV file <input type="file" name="file" accept=".csv,text/csv" required /></label>
<button type="submit">Review CSV</button>
</div></form>
</div>
<div class="card">
<h2>Set Single Balance</h2>
<form method="post" action="/admin/balances">{csrf}<div class="fields">
<label>Employee ID <input name="employee_id" placeholder="emp-id" required /></label>
<label>Leave type <input name="leave_type" placeholder="ANNUAL" required /></label>
<label>Year <input name="year" type="number" placeholder="YYYY" required /></label>
<label>Entitled days <input name="entitled_days" placeholder="18.0" required /></label>
<label>Used days (optional) <input name="used_days" /></label>
<button type="submit">Save</button>
</div></form>
</div>
{}"#,
        hidden("step", "preview"),
        table(
            "Balances",
            &[
                "Employee ID",
                "Name",
                "Type",
                "Year",
                "Entitled",
                "Used",
                "Held",
                "Remaining",
            ],
            &trs,
        ),
    );
    layout("Leave Balances", "/admin/balances", actor, &body)
}

pub fn holidays(actor: &Actor, csrf: &str, rows: &[Record]) -> String {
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
        r#"<div class="card">
<h2>Add or Update Holiday</h2>
<form method="post" action="/admin/holidays">{}<div class="fields">
<label>Date <input name="date" placeholder="YYYY-MM-DD" required /></label>
<label>Name <input name="name" required /></label>
<button type="submit">Save</button>
</div></form>
</div>
{}"#,
        hidden("csrf_token", csrf),
        table("Holidays", &["Date", "Name"], &trs),
    );
    layout("Holidays", "/admin/holidays", actor, &body)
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

/// `2026-12-21`, or `2026-12-21 to 2026-12-22`.
fn dates(r: &Record) -> String {
    let (start, end) = (s(r, "start_date"), s(r, "end_date"));
    if start == end {
        esc(start)
    } else {
        esc(&format!("{start} to {end}"))
    }
}

/// The document state, with a link when the employee uploaded a file (ADR-164). `view` is the
/// request's row from `leave_request_views`.
fn document(view: &Record) -> String {
    let state = code(view, "document_status");
    if view.get("has_document") == Some(&Value::Bool(true)) {
        format!(
            "{state}<br><a href=\"/admin/leave-requests/{}/document\" target=\"_blank\">Open file</a>",
            esc(s(view, "id"))
        )
    } else {
        state
    }
}

/// The queue's forms for one request: each opens a preview that writes nothing.
fn queue_forms(actor_id: &str, csrf: &str, r: &Record) -> String {
    let actions = hr_actions(actor_id, r);
    let id = esc(s(r, "id"));
    let open = |path: &str| {
        format!(
            "\n<form method=\"post\" action=\"/admin/leave-requests/{id}/{path}\">{}{}",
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
            "REJECTED" => Some(
                "<button class=\"quiet\" name=\"decision\" value=\"REJECTED\">Review rejection</button>",
            ),
            _ => None,
        })
        .collect();
    if !buttons.is_empty() {
        out += &format!(
            "{}<h3>Decide</h3><div class=\"fields\"><label>Note <input name=\"note\" /></label> {buttons}</div></form>",
            open("decide")
        );
    }
    if actions.contains(&"document-received") {
        out += &format!(
            "{}<h3>Document</h3><p>For a document you received outside Teamstead, such as on paper.</p>\
             <div class=\"fields\"><button>Review document receipt</button></div></form>",
            open("document-received")
        );
    }
    if actions.contains(&"adjust") {
        out += &format!(
            "{}<h3>Correct the days</h3><div class=\"fields\">\
             <label>New days <input name=\"new_working_days\" required /></label> \
             <label>Reason <input name=\"note\" required /></label> \
             <button class=\"quiet\">Review correction</button></div></form>",
            open("adjust")
        );
    }
    if actions.contains(&"cancel") {
        out += &format!(
            "{}<h3>Cancel the leave</h3><div class=\"fields\">\
             <label>Reason <input name=\"note\" /></label> \
             <button class=\"quiet\">Review cancellation</button></div></form>",
            open("cancel")
        );
    }
    out
}

/// What the queue shows first (ADR-164): requests this admin can decide, then the others that
/// wait, then the rest. Each group keeps its order.
pub fn queue_rank(actor_id: &str, r: &Record) -> u8 {
    // A request that still lacks its document can be rejected, not approved.
    if hr_actions(actor_id, r).contains(&"REJECTED") {
        0
    } else if s(r, "status").starts_with("PENDING_") {
        1
    } else {
        2
    }
}

pub const QUEUE_PAGE: usize = 50;

/// One page of the leave queue.
pub struct Queue<'a> {
    /// The filters in use, or empty.
    pub status: &'a str,
    pub year: &'a str,
    /// All matching requests, and the number of this page from 1.
    pub total: usize,
    pub page: usize,
    pub rows: &'a [Record],
    /// `leave_request_views` of `rows`, for their history and their uploaded files.
    pub views: &'a [Record],
}

pub fn leave_requests(actor: &Actor, csrf: &str, queue: &Queue<'_>) -> String {
    let view = |r: &Record| queue.views.iter().find(|v| v.get("id") == r.get("id"));
    let trs: String = queue
        .rows
        .iter()
        .enumerate()
        .map(|(n, r)| {
            let (name, kind, when) = (esc(s(r, "full_name")), esc(s(r, "display_name")), dates(r));
            let forms = queue_forms(&actor.id, csrf, r);
            let actions = if forms.is_empty() {
                forms
            } else {
                popup(
                    &format!("manage-{n}"),
                    "Manage",
                    &format!("{name}, {kind}, {when}"),
                    &forms,
                )
            };
            format!(
                "<tr><td>{name}</td><td>{kind}</td><td class=\"when\">{when}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{actions}</td><td class=\"id\">{}</td></tr>",
                raw(r, "working_days"),
                code(r, "status"),
                document(view(r).unwrap_or(r)),
                esc(s(r, "reason")),
                esc(s(r, "decided_by")),
                esc(s(r, "decision_note")),
                esc(s(r, "id")),
            )
        })
        .collect();
    // The history follows the rows' order, and each request's in its own order.
    let history: String = queue
        .rows
        .iter()
        .filter_map(view)
        .flat_map(|v| v.get("history").and_then(Value::as_array).into_iter().flatten())
        .filter_map(Value::as_object)
        .map(|h| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td class=\"id\">{}</td></tr>",
                esc(s(h, "created_at")),
                esc(s(h, "action")),
                esc(s(h, "actor_id")),
                esc(s(h, "reason")),
                esc(s(h, "before")),
                esc(s(h, "after")),
                esc(s(h, "request_id")),
            )
        })
        .collect();
    let statuses: String = [
        "PENDING_APPROVAL",
        "PENDING_DOCUMENT",
        "APPROVED",
        "REJECTED",
        "CANCELLED",
    ]
    .into_iter()
    .map(|v| {
        let selected = if v == queue.status { " selected" } else { "" };
        format!("<option value=\"{v}\"{selected}>{}</option>", label(v))
    })
    .collect();
    let first = (queue.page - 1) * QUEUE_PAGE;
    let count = if queue.total == 0 {
        "No leave requests match.".to_owned()
    } else {
        format!(
            "Requests {} to {} of {}.",
            first + 1,
            first + queue.rows.len(),
            queue.total
        )
    };
    let link = |page: usize, text: &str| {
        format!(
            "<a href=\"/admin/leave-requests?status={}&amp;year={}&amp;page={page}\">{text}</a>",
            esc(queue.status),
            esc(queue.year)
        )
    };
    let mut pager = String::new();
    if queue.page > 1 {
        pager += &link(queue.page - 1, "Previous page");
    }
    if first + queue.rows.len() < queue.total {
        pager += &link(queue.page + 1, "Next page");
    }
    if !pager.is_empty() {
        pager = format!("<nav aria-label=\"Pages\" class=\"pager\">{pager}</nav>");
    }
    let body = format!(
        r#"<form method="get" action="/admin/leave-requests" class="card"><div class="fields">
<label>Status <select name="status"><option value="">All</option>{statuses}</select></label>
<label>Year <input name="year" type="number" value="{}" placeholder="All years" /></label>
<button class="quiet">Filter</button>
</div></form>
<p>{count} Requests you can decide come first, then the others that wait. You decide only for employees without a manager, never for yourself. Nothing changes until you confirm a preview.</p>
{}
{pager}
<h2>History</h2>
{}"#,
        esc(queue.year),
        table(
            "Leave requests",
            &[
                "Employee",
                "Type",
                "Dates",
                "Days",
                "Status",
                "Document",
                "Reason",
                "Decided by",
                "Decision note",
                "Actions",
                "Request ID",
            ],
            &trs,
        ),
        table(
            "History",
            &[
                "When (UTC)",
                "Change",
                "By",
                "Reason",
                "Before",
                "After",
                "Request ID",
            ],
            &history,
        ),
    );
    layout("Leave Requests", "/admin/leave-requests", actor, &body)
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
            "Marks the document received. The request then waits for approval; the balance does not change.".into(),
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
    let document = match document(r) {
        d if d.is_empty() => d,
        d => format!("<dt>Document</dt><dd>{d}</dd>\n"),
    };
    let body = format!(
        r#"<div class="card">
<h2>{title}: preview</h2>
<dl>
<dt>Employee</dt><dd>{name} ({employee})</dd>
<dt>Type</dt><dd>{kind}</dd>
<dt>Dates</dt><dd>{dates}</dd>
<dt>Days</dt><dd>{days}</dd>
<dt>Status</dt><dd>{status}</dd>
{document}<dt>Balance</dt><dd>{balance}</dd>
<dt>Request ID</dt><dd>{id}</dd>
</dl>
<p><strong>Impact:</strong> {impact}</p>
{note}
{confirm}
<p><a href="/admin/leave-requests">Back to the queue</a></p>
</div>"#,
        id = esc(s(r, "id")),
        name = esc(s(r, "full_name")),
        employee = esc(s(r, "employee_id")),
        kind = esc(s(r, "display_name")),
        dates = dates(r),
        status = code(r, "status"),
    );
    layout(title, "/admin/leave-requests", actor, &body)
}

/// B1 (ADR-133): the result of a confirmed queue action.
pub fn leave_request_receipt(actor: &Actor, result: &Value) -> String {
    let items: String = result
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            let v = match v {
                Value::String(v) if k.ends_with("status") => label(v).to_owned(),
                Value::String(v) => v.clone(),
                Value::Null => String::new(),
                v => v.to_string(),
            };
            format!(
                "<dt>{}</dt><dd>{}</dd>\n",
                esc(&k.replace("_id", " ID").replace('_', " ")),
                esc(&v)
            )
        })
        .collect();
    let body = format!(
        r#"<div class="card">
<h2>Receipt</h2>
<dl>
{items}</dl>
<p><a href="/admin/leave-requests">Back to the queue</a></p>
</div>"#
    );
    layout(
        "Leave request updated",
        "/admin/leave-requests",
        actor,
        &body,
    )
}

pub fn payslips(actor: &Actor, csrf: &str, rows: &[Record]) -> String {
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
        r#"<div class="card">
<h2>Bulk Upload Payslips (ZIP of &lt;employee_id&gt;.pdf)</h2>
<p>ZIP template for 2026-12</p>
<pre>emp-alice.pdf
emp-bob.pdf</pre>
<p>Use one PDF per employee. Get the roster ID separately from payroll. Each employee, period and SHA-256 digest must match before you can publish.</p>
<form method="post" action="/admin/payslips/bulk-upload" enctype="multipart/form-data">{}{}<div class="fields">
<label>Period <input name="period_id" placeholder="YYYY-MM" required /></label>
<label>Pay date <input name="pay_date" placeholder="YYYY-MM-DD" required /></label>
<label>Payroll roster ID <input name="roster_id" placeholder="UUID from payroll" /></label>
<label>ZIP file <input type="file" name="file" accept=".zip,application/zip" required /></label>
<button type="submit">Review ZIP</button>
</div></form>
</div>
{}"#,
        hidden("csrf_token", csrf),
        hidden("step", "preview"),
        table(
            "Payslips",
            &["Period", "Employee ID", "Name", "Pay Date", "Uploaded By"],
            &trs,
        ),
    );
    layout("Payslips", "/admin/payslips", actor, &body)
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
    let body = table(
        "Audit log",
        &[
            "Timestamp (UTC)",
            "Source",
            "Action",
            "Actor",
            "Target",
            "Outcome",
        ],
        &trs,
    );
    layout("Audit Log", "/admin/audit", actor, &body)
}
