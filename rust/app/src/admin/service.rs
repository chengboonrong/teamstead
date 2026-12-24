//! `HRAdminDomainService` (admin_domain.py:66-1210) on sqlx.
//!
//! Each method loads the actor first (`_require_hr_admin`), writes its audit row on its own
//! transaction (`_insert_audit`), and audits a validation failure on a fresh one
//! (`_audit_error`), as the original does. Rows come back as ordered JSON objects with the
//! values `_json_safe` would print, which the pages render too.
use super::csv_import::{self, CsvError};
use super::decimal::parse_half_day_decimal;
use super::zip_import::{self, BulkUploadError, ZipError};
use crate::domain::DomainError::{self, Forbidden, Validation};
use crate::domain::service::{
    audit_standalone, authenticate_actor, insert_audit, lock_employee_change, revoke_credentials,
};
use crate::domain::{Actor, documents::detect_allowed_document_type, leave::Period, parse};
use crate::notifications::{Handover, Leave, Notifier};
use crate::pycompat::{text, values};
use crate::storage::LocalPrivateStorage;
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Column, PgConnection, PgPool, Row, TypeInfo};
use std::collections::HashSet;
use uuid::Uuid;

pub type Record = Map<String, Value>;
type Result<T> = std::result::Result<T, DomainError>;

const SOURCE: &str = "HR_ADMIN";
const VALID_EMPLOYEE_STATUSES: [&str; 3] = ["ACTIVE", "SUSPENDED", "TERMINATED"];
const VALID_LEAVE_STATUSES: [&str; 5] = [
    "PENDING_DOCUMENT",
    "PENDING_APPROVAL",
    "APPROVED",
    "REJECTED",
    "CANCELLED",
];

/// The failures of the two imports that are not plain domain errors.
#[derive(Debug)]
pub enum ImportError {
    Domain(DomainError),
    Bulk(BulkUploadError),
    /// An exception the route does not catch (`csv.Error`, `zipfile` read errors): a 500.
    Unhandled,
}

impl From<DomainError> for ImportError {
    fn from(e: DomainError) -> Self {
        Self::Domain(e)
    }
}

impl From<sqlx::Error> for ImportError {
    fn from(e: sqlx::Error) -> Self {
        Self::Domain(e.into())
    }
}

/// One row as `_json_safe(dict(row))`: UUIDs, decimals, dates and datetimes become `str()`.
fn record(row: &PgRow) -> Result<Record> {
    let mut out = Map::new();
    for (i, col) in row.columns().iter().enumerate() {
        let value = match col.type_info().name() {
            "BOOL" => json!(row.try_get::<Option<bool>, _>(i)?),
            "INT2" | "INT4" => json!(row.try_get::<Option<i32>, _>(i)?),
            "INT8" => json!(row.try_get::<Option<i64>, _>(i)?),
            "NUMERIC" => json!(
                row.try_get::<Option<Decimal>, _>(i)?
                    .map(|d| numeric_str(d, row, i))
            ),
            "DATE" => json!(
                row.try_get::<Option<NaiveDate>, _>(i)?
                    .map(|d| d.to_string())
            ),
            "TIMESTAMPTZ" => json!(
                row.try_get::<Option<DateTime<Utc>>, _>(i)?
                    .map(|t| values::admin_datetime(&t))
            ),
            "UUID" => json!(row.try_get::<Option<Uuid>, _>(i)?.map(|u| u.to_string())),
            _ => json!(row.try_get::<Option<String>, _>(i)?),
        };
        out.insert(col.name().to_owned(), value);
    }
    Ok(out)
}

/// `str(Decimal)` of a NUMERIC. rust_decimal drops the scale of a zero, which psycopg keeps
/// (`0.0`), so a zero takes the scale from the binary value's header (ndigits, weight, sign,
/// dscale).
fn numeric_str(mut d: Decimal, row: &PgRow, i: usize) -> String {
    if d.is_zero()
        && let Ok(raw) = row.try_get_raw(i)
        && let Ok([_, _, _, _, _, _, hi, lo, ..]) = raw.as_bytes()
    {
        d.rescale(u32::from(u16::from_be_bytes([*hi, *lo])));
    }
    d.to_string()
}

fn records(rows: &[PgRow]) -> Result<Vec<Record>> {
    rows.iter().map(record).collect()
}

async fn require_hr_admin(
    pool: &PgPool,
    actor_id: &str,
    action: &str,
    ip: Option<&str>,
) -> Result<Actor> {
    authenticate_actor(pool, actor_id, true, SOURCE, action, ip).await
}

async fn audit_ok(
    conn: &mut PgConnection,
    actor: &Actor,
    action: &str,
    ip: Option<&str>,
    target: Option<&str>,
) -> Result<Uuid> {
    insert_audit(
        conn,
        SOURCE,
        action,
        Some(&actor.id),
        Some(&actor.work_email),
        ip,
        target,
        "OK",
    )
    .await
}

async fn audit_error(
    pool: &PgPool,
    actor: &Actor,
    action: &str,
    ip: Option<&str>,
    target: Option<&str>,
    outcome: &str,
) -> Result<()> {
    audit_standalone(
        pool,
        SOURCE,
        action,
        Some(&actor.id),
        Some(&actor.work_email),
        ip,
        target,
        outcome,
    )
    .await
}

/// `except ValidationError: self._audit_error(...); raise` (and the same for Forbidden).
async fn audited<T>(
    pool: &PgPool,
    actor: &Actor,
    action: &str,
    ip: Option<&str>,
    target: Option<&str>,
    result: Result<T>,
) -> Result<T> {
    let outcome = match &result {
        Err(Validation(_)) => "VALIDATION_ERROR",
        Err(Forbidden) => "FORBIDDEN",
        _ => return result,
    };
    audit_error(pool, actor, action, ip, target, outcome).await?;
    result
}

/// A list query in a transaction with an OK audit row.
async fn list(
    pool: &PgPool,
    actor: &Actor,
    action: &str,
    ip: Option<&str>,
    target: Option<&str>,
    query: sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments>,
) -> Result<Vec<Record>> {
    let mut tx = pool.begin().await?;
    let rows = query.fetch_all(&mut *tx).await?;
    audit_ok(&mut tx, actor, action, ip, target).await?;
    tx.commit().await?;
    records(&rows)
}

pub async fn list_employees(
    pool: &PgPool,
    actor_id: &str,
    ip: Option<&str>,
) -> Result<Vec<Record>> {
    const ACTION: &str = "admin_list_employees";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let query = sqlx::query(
        "SELECT id, work_email, full_name, department, status, reporting_manager_id, is_hr_admin, updated_at
         FROM employees ORDER BY id ASC",
    );
    list(pool, &actor, ACTION, ip, None, query).await
}

pub struct EmployeeInput<'a> {
    pub employee_id: &'a str,
    pub work_email: &'a str,
    pub full_name: &'a str,
    pub department: &'a str,
    pub status: &'a str,
    /// Only a string reaches the manager check; any other value counts as none.
    pub reporting_manager_id: Option<&'a str>,
    pub is_hr_admin: bool,
}

pub async fn upsert_employee(
    pool: &PgPool,
    actor_id: &str,
    input: &EmployeeInput<'_>,
    ip: Option<&str>,
) -> Result<Record> {
    const ACTION: &str = "admin_upsert_employee";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let emp_id = text::strip(input.employee_id);
    let email = text::lower(text::strip(input.work_email));
    let name = text::strip(input.full_name);
    let dept = text::strip(input.department);
    let mgr_id = input
        .reporting_manager_id
        .map(text::strip)
        .filter(|m| !m.is_empty());
    let target = (!emp_id.is_empty()).then_some(emp_id);
    let result = async {
        if emp_id.is_empty() || email.is_empty() || name.is_empty() || dept.is_empty() {
            return Err(Validation(
                "employee_id, work_email, full_name, and department are required.".into(),
            ));
        }
        if !VALID_EMPLOYEE_STATUSES.contains(&input.status) {
            return Err(Validation(format!("Invalid employee status: {}", input.status)));
        }
        if input.is_hr_admin {
            return Err(Validation("Create the employee first, then grant HR access separately.".into()));
        }
        if input.status != "ACTIVE" {
            return Err(Validation("Change status separately after creation.".into()));
        }
        if mgr_id == Some(emp_id) {
            return Err(Validation("An employee cannot be their own reporting manager.".into()));
        }
        let mut tx = pool.begin().await?;
        if let Some(mgr) = mgr_id {
            let found = sqlx::query("SELECT id FROM employees WHERE id = $1")
                .bind(mgr)
                .fetch_optional(&mut *tx)
                .await?;
            if found.is_none() {
                return Err(Validation(format!("Unknown reporting_manager_id: {mgr}")));
            }
        }
        let row = sqlx::query(
            "INSERT INTO employees (id, work_email, full_name, department, status, reporting_manager_id, is_hr_admin, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, now())
             ON CONFLICT (id) DO NOTHING
             RETURNING id, work_email, full_name, department, status, reporting_manager_id, is_hr_admin, updated_at",
        )
        .bind(emp_id)
        .bind(&email)
        .bind(name)
        .bind(dept)
        .bind(input.status)
        .bind(mgr_id)
        .bind(input.is_hr_admin)
        .fetch_optional(&mut *tx)
        .await;
        let row = match row {
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23505") => {
                return Err(Validation("work_email is already in use by another employee.".into()));
            }
            other => other?.ok_or_else(|| Validation("Employee ID is already in use.".into()))?,
        };
        audit_ok(&mut tx, &actor, ACTION, ip, Some(emp_id)).await?;
        tx.commit().await?;
        record(&row)
    }
    .await;
    audited(pool, &actor, ACTION, ip, target, result).await
}

pub enum EmployeeChange<'a> {
    Profile {
        name: &'a str,
        department: &'a str,
        manager: Option<&'a str>,
    },
    Grant,
    Revoke,
    Rebind(&'a str),
}

pub async fn change_employee(
    pool: &PgPool,
    notifier: &Notifier,
    actor_id: &str,
    id: &str,
    change: EmployeeChange<'_>,
    ip: Option<&str>,
) -> Result<Record> {
    use EmployeeChange::*;
    let action = match change {
        Profile { .. } => "admin_edit_employee_profile",
        Grant => "admin_grant_hr",
        Revoke => "admin_revoke_hr",
        Rebind(_) => "admin_rebind_employee",
    };
    let actor = require_hr_admin(pool, actor_id, action, ip).await?;
    let result = async {
        let mut tx = pool.begin().await?;
        lock_employee_change(&mut tx, Some(actor_id), id, matches!(change, Revoke)).await?;
        let handover = apply_change(&mut tx, id, change).await?;
        let row = sqlx::query(
            "SELECT id, work_email, full_name, department, status, reporting_manager_id,
                    is_hr_admin, updated_at FROM employees WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        audit_ok(&mut tx, &actor, action, ip, Some(id)).await?;
        tx.commit().await?;
        if let Some(handover) = handover {
            let name: String = row.try_get("full_name")?;
            notifier.on_reassignment(handover, id, &name).await;
        }
        record(&row)
    }
    .await;
    audited(pool, &actor, action, ip, Some(id), result).await
}

/// ADR-164: the employee as a preview shows them, with their active reports, once the change
/// has passed every check it will meet. `change` is None for a new status, which only the lock
/// checks. The transaction rolls back, so this writes nothing.
pub async fn preview_employee_change(
    pool: &PgPool,
    actor_id: &str,
    id: &str,
    change: Option<EmployeeChange<'_>>,
    removing: bool,
) -> Result<Record> {
    let mut tx = pool.begin().await?;
    lock_employee_change(&mut tx, Some(actor_id), id, removing).await?;
    let row = sqlx::query(
        "SELECT id, work_email, full_name, status, is_hr_admin,
                (SELECT count(*) FROM employees r
                 WHERE r.reporting_manager_id = e.id AND r.status = 'ACTIVE') AS reports
         FROM employees e WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(change) = change {
        apply_change(&mut tx, id, change).await?;
    }
    tx.rollback().await?;
    record(&row)
}

/// Applies the change; for an explicit reassignment or unassignment with pending
/// requests, returns the new approvers and the pending count (B7, ADR-132).
async fn apply_change(
    db: &mut PgConnection,
    id: &str,
    change: EmployeeChange<'_>,
) -> Result<Option<Handover>> {
    use EmployeeChange::*;
    match change {
        Profile {
            name,
            department,
            manager,
        } => {
            let name = text::strip(name);
            let department = text::strip(department);
            if name.is_empty() || department.is_empty() {
                return Err(Validation("Full name and department are required.".into()));
            }
            let manager = manager.map(text::strip);
            if let Some(mgr) = manager.filter(|s| !s.is_empty())
                && (mgr == id
                    || sqlx::query("SELECT id FROM employees WHERE id=$1")
                        .bind(mgr)
                        .fetch_optional(&mut *db)
                        .await?
                        .is_none())
            {
                return Err(Validation("Invalid reporting manager.".into()));
            }
            let previous: Option<String> =
                sqlx::query_scalar("SELECT reporting_manager_id FROM employees WHERE id=$1")
                    .bind(id)
                    .fetch_one(&mut *db)
                    .await?;
            // B7: pending work follows only an explicit reassignment to an active manager.
            // The form reposts the current manager, so only a change is checked.
            if let Some(mgr) = manager.filter(|s| !s.is_empty())
                && Some(mgr) != previous.as_deref()
            {
                let active: bool =
                    sqlx::query_scalar("SELECT status='ACTIVE' FROM employees WHERE id=$1")
                        .bind(mgr)
                        .fetch_one(&mut *db)
                        .await?;
                if !active {
                    return Err(Validation(
                        "The new reporting manager must be active.".into(),
                    ));
                }
            }
            sqlx::query("UPDATE employees SET full_name=$2, department=$3,
                    reporting_manager_id=CASE WHEN $4::text IS NULL THEN reporting_manager_id ELSE NULLIF($4,'') END,
                    updated_at=now() WHERE id=$1")
                    .bind(id).bind(name).bind(department).bind(manager).execute(&mut *db).await?;
            let Some(next) = manager.map(|m| (!m.is_empty()).then_some(m)) else {
                return Ok(None);
            };
            if next == previous.as_deref() {
                return Ok(None);
            }
            let pending: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM leave_requests WHERE employee_id=$1
                AND status IN ('PENDING_APPROVAL','PENDING_DOCUMENT')",
            )
            .bind(id)
            .fetch_one(&mut *db)
            .await?;
            if pending == 0 {
                return Ok(None);
            }
            // An authorized unassignment hands the work to the other active HR admins.
            let to: Vec<String> = sqlx::query_scalar(
                "SELECT work_email FROM employees WHERE status='ACTIVE' AND
                    CASE WHEN $2::text IS NULL THEN is_hr_admin AND id<>$1 ELSE id=$2 END
                ORDER BY id",
            )
            .bind(id)
            .bind(next)
            .fetch_all(&mut *db)
            .await?;
            return Ok(Some(Handover {
                to,
                to_manager: next.is_some(),
                pending,
            }));
        }
        Grant | Revoke => {
            sqlx::query("UPDATE employees SET is_hr_admin=$2,updated_at=now() WHERE id=$1")
                .bind(id)
                .bind(matches!(change, Grant))
                .execute(&mut *db)
                .await?;
        }
        Rebind(email) => {
            let email = text::lower(text::strip(email));
            let changed = sqlx::query(
                "UPDATE employees e SET work_email=$2,updated_at=now()
                    FROM employee_google_identities i LEFT JOIN employee_credential_versions v USING(employee_id)
                    WHERE e.id=$1 AND i.employee_id=e.id AND lower(e.work_email)<>$2 AND $2<>''
                    AND lower(i.approved_email)=$2 AND i.approved_generation=COALESCE(v.generation,0)+1",
            )
            .bind(id).bind(email).execute(&mut *db).await;
            let result = match changed {
                Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
                    return Err(Validation(
                        "work_email is already in use by another employee.".into(),
                    ));
                }
                other => other?,
            };
            if result.rows_affected() == 0 {
                return Err(Validation(
                    "IT verification is required for this email change.".into(),
                ));
            }
            revoke_credentials(db, id, true).await?;
        }
    }
    Ok(None)
}

pub async fn list_leave_types(
    pool: &PgPool,
    actor_id: &str,
    ip: Option<&str>,
) -> Result<Vec<Record>> {
    const ACTION: &str = "admin_list_leave_types";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let query = sqlx::query(
        "SELECT code, display_name, chat_label, requires_document FROM leave_types ORDER BY code ASC",
    );
    list(pool, &actor, ACTION, ip, None, query).await
}

/// `create` refuses a code that exists, so the page's create form never replaces a type
/// (ADR-164).
#[expect(clippy::too_many_arguments, reason = "One argument per field")]
pub async fn upsert_leave_type(
    pool: &PgPool,
    actor_id: &str,
    code: &str,
    display_name: &str,
    chat_label: &str,
    requires_document: bool,
    create: bool,
    ip: Option<&str>,
) -> Result<Record> {
    const ACTION: &str = "admin_upsert_leave_type";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let code = text::upper(text::strip(code));
    let display = text::strip(display_name);
    let chat = text::strip(chat_label);
    if code.is_empty() || display.is_empty() || chat.is_empty() {
        let target = (!code.is_empty()).then_some(code.as_str());
        audit_error(pool, &actor, ACTION, ip, target, "VALIDATION_ERROR").await?;
        return Err(Validation(
            "code, display_name, and chat_label are required.".into(),
        ));
    }
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "INSERT INTO leave_types (code, display_name, chat_label, requires_document)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (code) DO UPDATE
           SET display_name = EXCLUDED.display_name, chat_label = EXCLUDED.chat_label,
               requires_document = EXCLUDED.requires_document
           WHERE NOT $5
         RETURNING code, display_name, chat_label, requires_document",
    )
    .bind(&code)
    .bind(display)
    .bind(chat)
    .bind(requires_document)
    .bind(create)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        tx.rollback().await?;
        audit_error(pool, &actor, ACTION, ip, Some(&code), "VALIDATION_ERROR").await?;
        return Err(Validation(format!(
            "Leave type {code} already exists. Edit it in the table instead."
        )));
    };
    audit_ok(&mut tx, &actor, ACTION, ip, Some(&code)).await?;
    tx.commit().await?;
    record(&row)
}

fn days_of(record: &Record, key: &str) -> Decimal {
    record
        .get(key)
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
        .unwrap_or_default()
}

/// `year` is `int()`'s canonical text: Python binds any size, and Postgres compares it.
pub async fn list_leave_balances(
    pool: &PgPool,
    actor_id: &str,
    year: Option<&str>,
    ip: Option<&str>,
) -> Result<Vec<Record>> {
    const ACTION: &str = "admin_list_balances";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let select = "SELECT lb.employee_id, e.full_name, lb.leave_type, lt.display_name,
                         lb.year, lb.entitled_days, lb.used_days, lb.held_days
                  FROM leave_balances lb
                  JOIN employees e ON e.id = lb.employee_id
                  JOIN leave_types lt ON lt.code = lb.leave_type";
    let filtered = format!(
        "{select} WHERE lb.year = $1::text::numeric ORDER BY lb.employee_id, lb.leave_type"
    );
    let all = format!("{select} ORDER BY lb.year DESC, lb.employee_id, lb.leave_type");
    let query = match year {
        Some(y) => sqlx::query(AssertSqlSafe(filtered)).bind(y),
        None => sqlx::query(AssertSqlSafe(all)),
    };
    let mut rows = list(pool, &actor, ACTION, ip, year, query).await?;
    for r in &mut rows {
        let (e, u, h) = (
            days_of(r, "entitled_days"),
            days_of(r, "used_days"),
            days_of(r, "held_days"),
        );
        for (key, v) in [
            ("entitled_days", e),
            ("used_days", u),
            ("held_days", h),
            ("remaining_days", e - u - h),
        ] {
            r.insert(key.into(), json!(values::days(v).to_string()));
        }
    }
    Ok(rows)
}

struct BalancePlan {
    previous: Option<(Decimal, Decimal, Decimal, String)>,
    used: Decimal,
    held: Decimal,
}

/// B2 (ADR-124): plan one balance so it agrees with live leave. The caller holds the
/// employee lock (ADR-118), so no request changes meanwhile. `used` is HR's total; None keeps
/// the stored total (or the approved days for a new row). Holds are never set here: a new
/// row starts with the pending days and an existing one keeps its own. HR never plans its
/// own balance (ADR-153).
async fn plan_balance(
    tx: &mut PgConnection,
    actor: &Actor,
    employee_id: &str,
    leave_type: &str,
    year: i32,
    entitled: Decimal,
    used: Option<Decimal>,
) -> Result<std::result::Result<BalancePlan, String>> {
    if employee_id == actor.id {
        return Ok(Err(
            "HR admins cannot change their own leave balance. Ask another HR admin.".into(),
        ));
    }
    let (approved, pending): (Decimal, Decimal) = sqlx::query_as(
        "SELECT coalesce(sum(working_days) FILTER (WHERE status = 'APPROVED'), 0),
                coalesce(sum(working_days) FILTER (WHERE status IN ('PENDING_DOCUMENT', 'PENDING_APPROVAL')), 0)
         FROM leave_requests
         WHERE employee_id = $1 AND leave_type = $2 AND extract(year FROM start_date) = $3",
    )
    .bind(employee_id)
    .bind(leave_type)
    .bind(year)
    .fetch_one(&mut *tx)
    .await?;
    let stored: Option<(Decimal, Decimal, Decimal, String)> = sqlx::query_as(
        "SELECT entitled_days, used_days, held_days, xmin::text FROM leave_balances
         WHERE employee_id = $1 AND leave_type = $2 AND year = $3 FOR UPDATE",
    )
    .bind(employee_id)
    .bind(leave_type)
    .bind(year)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(total) = used.filter(|&u| u < approved) {
        return Ok(Err(format!(
            "used_days ({}) cannot be less than the {} days of approved leave.",
            values::days(total),
            values::days(approved)
        )));
    }
    let used = used.or(stored.as_ref().map(|s| s.1)).unwrap_or(approved);
    let held = stored.as_ref().map_or(pending, |s| s.2);
    if used < Decimal::ZERO || held < Decimal::ZERO {
        // A stored negative from before revision 0004 that this write would keep.
        return Ok(Err(format!(
            "the stored balance {employee_id}:{leave_type}:{year} has negative used_days or held_days and needs repair in the database."
        )));
    }
    if used + held > entitled {
        return Ok(Err(format!(
            "entitled_days ({}) cannot be less than used_days plus held_days ({}).",
            values::days(entitled),
            values::days(used + held)
        )));
    }
    Ok(Ok(BalancePlan {
        previous: stored,
        used,
        held,
    }))
}

async fn save_balance(
    tx: &mut PgConnection,
    employee_id: &str,
    leave_type: &str,
    year: i32,
    entitled: Decimal,
    plan: &BalancePlan,
) -> Result<PgRow> {
    let row = sqlx::query(
        "INSERT INTO leave_balances (employee_id, leave_type, year, entitled_days, used_days, held_days)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (employee_id, leave_type, year) DO UPDATE
           SET entitled_days = EXCLUDED.entitled_days, used_days = EXCLUDED.used_days
         RETURNING employee_id, leave_type, year, entitled_days, used_days, held_days",
    )
    .bind(employee_id)
    .bind(leave_type)
    .bind(year)
    .bind(entitled)
    .bind(plan.used)
    .bind(plan.held)
    .fetch_one(&mut *tx)
    .await?;
    Ok(row)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Match HRAdminDomainService.upsert_leave_balance"
)]
pub async fn upsert_leave_balance(
    pool: &PgPool,
    actor_id: &str,
    employee_id: &str,
    leave_type: &str,
    year: &str,
    entitled_days: &str,
    used_days: Option<&str>,
    ip: Option<&str>,
) -> Result<Record> {
    const ACTION: &str = "admin_upsert_balance";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let emp_id = text::strip(employee_id);
    let lt_code = text::upper(text::strip(leave_type));
    let target = format!("{emp_id}:{lt_code}:{year}");
    let result = async {
        let entitled = parse_half_day_decimal(entitled_days, "entitled_days")?;
        let used = match used_days {
            Some(u) if !text::strip(u).is_empty() => Some(parse_half_day_decimal(u, "used_days")?),
            _ => None,
        };
        let mut tx = pool.begin().await?;
        let exists = |sql: &'static str, key: &str| sqlx::query(sql).bind(key.to_owned());
        // The employee lock comes first (ADR-118).
        if exists(
            "SELECT 1 FROM employees WHERE id = $1 FOR NO KEY UPDATE",
            emp_id,
        )
        .fetch_optional(&mut *tx)
        .await?
        .is_none()
        {
            return Err(Validation(format!("Unknown employee_id: {emp_id}")));
        }
        if exists("SELECT 1 FROM leave_types WHERE code = $1", &lt_code)
            .fetch_optional(&mut *tx)
            .await?
            .is_none()
        {
            return Err(Validation(format!("Unknown leave_type: {lt_code}")));
        }
        let year: i32 = year.parse().map_err(|_| DomainError::Database)?;
        let plan = plan_balance(&mut tx, &actor, emp_id, &lt_code, year, entitled, used)
            .await?
            .map_err(Validation)?;
        let row = save_balance(&mut tx, emp_id, &lt_code, year, entitled, &plan).await?;
        audit_ok(&mut tx, &actor, ACTION, ip, Some(&target)).await?;
        tx.commit().await?;
        record(&row)
    }
    .await;
    audited(pool, &actor, ACTION, ip, Some(&target), result).await
}

mod imports;
pub use imports::{PayslipUpload, bulk_upload_payslips_zip, import_opening_balances_csv};

pub async fn list_holidays(
    pool: &PgPool,
    actor_id: &str,
    year: Option<&str>,
    ip: Option<&str>,
) -> Result<Vec<Record>> {
    const ACTION: &str = "admin_list_holidays";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let query = match year {
        Some(y) => sqlx::query(
            "SELECT date, name FROM holidays WHERE EXTRACT(YEAR FROM date) = $1::text::numeric ORDER BY date ASC",
        )
        .bind(y),
        None => sqlx::query("SELECT date, name FROM holidays ORDER BY date ASC"),
    };
    list(pool, &actor, ACTION, ip, year, query).await
}

pub async fn upsert_holiday(
    pool: &PgPool,
    actor_id: &str,
    holiday_date: &str,
    name: &str,
    ip: Option<&str>,
) -> Result<Record> {
    const ACTION: &str = "admin_upsert_holiday";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let result = async {
        let d = parse::parse_iso_date(holiday_date, "date")?;
        let cleaned = text::strip(name);
        if cleaned.is_empty() {
            return Err(Validation("Holiday name is required.".into()));
        }
        let mut tx = pool.begin().await?;
        let row = sqlx::query(
            "INSERT INTO holidays (date, name) VALUES ($1, $2)
             ON CONFLICT (date) DO UPDATE SET name = EXCLUDED.name RETURNING date, name",
        )
        .bind(d)
        .bind(cleaned)
        .fetch_one(&mut *tx)
        .await?;
        audit_ok(&mut tx, &actor, ACTION, ip, Some(&d.to_string())).await?;
        tx.commit().await?;
        record(&row)
    }
    .await;
    audited(pool, &actor, ACTION, ip, Some(holiday_date), result).await
}

pub async fn delete_holiday(
    pool: &PgPool,
    actor_id: &str,
    holiday_date: &str,
    ip: Option<&str>,
) -> Result<()> {
    const ACTION: &str = "admin_delete_holiday";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let d = parse::parse_iso_date(holiday_date, "date")?;
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM holidays WHERE date = $1")
        .bind(d)
        .execute(&mut *tx)
        .await?;
    audit_ok(&mut tx, &actor, ACTION, ip, Some(&d.to_string())).await?;
    tx.commit().await?;
    Ok(())
}

/// `status` is the raw query value; `year` is `int()`'s canonical text.
pub async fn list_all_leave_requests(
    pool: &PgPool,
    actor_id: &str,
    status: Option<&str>,
    year: Option<&str>,
    ip: Option<&str>,
) -> Result<Vec<Record>> {
    const ACTION: &str = "admin_list_leave_requests";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let mut clauses = Vec::new();
    let mut params: Vec<String> = Vec::new();
    if let Some(status) = status.filter(|s| !s.is_empty()) {
        let norm = text::upper(text::strip(status));
        if !VALID_LEAVE_STATUSES.contains(&norm.as_str()) {
            return Err(Validation(format!("Invalid status filter: {status}")));
        }
        params.push(norm);
        clauses.push(format!("lr.status = ${}", params.len()));
    }
    if let Some(year) = year {
        params.push(year.to_owned());
        clauses.push(format!(
            "EXTRACT(YEAR FROM lr.start_date) = ${}::text::numeric",
            params.len()
        ));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT lr.id, lr.employee_id, e.full_name, e.reporting_manager_id,
                lr.leave_type, lt.display_name, lr.start_date, lr.end_date,
                lr.half_day, lr.working_days, lr.reason, lr.status,
                lr.document_status, lr.decided_by, lr.decision_note, lr.created_at
         FROM leave_requests lr
         JOIN employees e ON e.id = lr.employee_id
         JOIN leave_types lt ON lt.code = lr.leave_type
         {where_sql}
         ORDER BY lr.created_at DESC, lr.id DESC"
    );
    // Only fixed fragments are joined; the values are bound.
    let mut query = sqlx::query(AssertSqlSafe(sql));
    for p in &params {
        query = query.bind(p);
    }
    let mut rows = list(pool, &actor, ACTION, ip, None, query).await?;
    for r in &mut rows {
        let days = values::days(days_of(r, "working_days"));
        r.insert("working_days".into(), json!(days.to_string()));
    }
    Ok(rows)
}

/// B1 (ADR-133): the HTML queue's view of the given requests, in `list_all_leave_requests`'
/// fields, with the balance, the U3 history and the version for `inputs` (see
/// `domain::service::QUEUE_VERSION`), read in one statement with the fields a preview shows.
/// It only reads, so a preview writes nothing; the admin session gate has checked the actor.
pub async fn leave_request_views(
    pool: &PgPool,
    ids: &[Uuid],
    inputs: [Option<&str>; 4],
) -> Result<Vec<Record>> {
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT {} AS version, lr.id, lr.employee_id, e.full_name, e.reporting_manager_id,
                lr.leave_type, lt.display_name, lr.start_date, lr.end_date,
                lr.half_day, lr.working_days, lr.reason, lr.status,
                lr.document_status, lr.decided_by, lr.decision_note,
                b.entitled_days, b.used_days, b.held_days,
                EXISTS (SELECT FROM leave_documents d WHERE d.request_id = lr.id) AS has_document
         FROM leave_requests lr
         JOIN employees e ON e.id = lr.employee_id
         JOIN leave_types lt ON lt.code = lr.leave_type
         LEFT JOIN leave_balances b ON b.employee_id = lr.employee_id
              AND b.leave_type = lr.leave_type AND b.year = EXTRACT(YEAR FROM lr.start_date)
         WHERE lr.id = ANY($1)",
        crate::domain::service::QUEUE_VERSION
    )))
    .bind(ids)
    .bind(inputs[0])
    .bind(inputs[1])
    .bind(inputs[2])
    .bind(inputs[3])
    .fetch_all(pool)
    .await?;
    let history = sqlx::query(
        "SELECT request_id, action, actor_id, reason, before::text, after::text, created_at
         FROM leave_request_history WHERE request_id = ANY($1) ORDER BY request_id, id",
    )
    .bind(ids)
    .fetch_all(pool)
    .await?;
    let history = records(&history)?;
    let mut rows = records(&rows)?;
    for r in &mut rows {
        let days = values::days(days_of(r, "working_days"));
        r.insert("working_days".into(), json!(days.to_string()));
        let id = r.get("id").cloned();
        let own: Vec<Value> = history
            .iter()
            .filter(|h| h.get("request_id") == id.as_ref())
            .cloned()
            .map(Value::Object)
            .collect();
        r.insert("history".into(), Value::Array(own));
    }
    Ok(rows)
}

/// ADR-164: HR opens the file an employee uploaded for a request. Returns the bytes with the
/// type and extension they have now. The audit row commits before the file leaves the server.
pub async fn read_leave_document(
    pool: &PgPool,
    storage: &LocalPrivateStorage,
    actor: &Actor,
    rid: Uuid,
    ip: Option<&str>,
) -> Result<(Vec<u8>, &'static str, &'static str)> {
    let key: String =
        sqlx::query_scalar("SELECT file_key FROM leave_documents WHERE request_id = $1")
            .bind(rid)
            .fetch_optional(pool)
            .await?
            .ok_or_else(|| Validation("No file was uploaded for this request.".into()))?;
    let unavailable = DomainError::Unavailable("The file is unavailable in private storage.");
    let Ok(bytes) = storage.get_bytes(&key) else {
        return Err(unavailable);
    };
    let Ok((mime, extension)) = detect_allowed_document_type(&bytes) else {
        return Err(unavailable);
    };
    audit_standalone(
        pool,
        SOURCE,
        "admin_open_leave_document",
        Some(&actor.id),
        Some(&actor.work_email),
        ip,
        Some(&rid.to_string()),
        "FILE_READ",
    )
    .await?;
    Ok((bytes, mime, extension))
}

struct Locked {
    employee_id: String,
    work_email: String,
    leave_type: String,
    display_name: String,
    year: i32,
    period: Period,
    working_days: Decimal,
    status: String,
}

impl Locked {
    fn leave(&self, id: Uuid) -> Leave {
        Leave {
            id,
            leave_type: self.display_name.clone(),
            start_date: self.period.start_date,
            end_date: self.period.end_date,
        }
    }

    fn terms(&self) -> Value {
        json!({
            "status": self.status,
            "working_days": values::days(self.working_days).to_string(),
            "half_day": self.period.half_day,
        })
    }
}

async fn lock_request(conn: &mut PgConnection, rid: Uuid) -> Result<Option<Locked>> {
    crate::domain::service::tools::writes::lock_request_employee(conn, rid).await?;
    let row = sqlx::query(
        "SELECT lr.employee_id, e.work_email, lr.leave_type, lt.display_name,
                lr.start_date, lr.end_date, lr.half_day, lr.working_days, lr.status
         FROM leave_requests lr JOIN employees e ON e.id = lr.employee_id
         JOIN leave_types lt ON lt.code = lr.leave_type
         WHERE lr.id = $1 FOR UPDATE OF lr",
    )
    .bind(rid)
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let start: NaiveDate = row.try_get("start_date")?;
    Ok(Some(Locked {
        employee_id: row.try_get("employee_id")?,
        work_email: row.try_get("work_email")?,
        leave_type: row.try_get("leave_type")?,
        display_name: row.try_get("display_name")?,
        year: chrono::Datelike::year(&start),
        period: Period {
            start_date: start,
            end_date: row.try_get("end_date")?,
            half_day: row.try_get("half_day")?,
        },
        working_days: row.try_get("working_days")?,
        status: row.try_get("status")?,
    }))
}

/// U3 (ADR-131): the immutable record of an HR change to a request.
async fn record_history(
    conn: &mut PgConnection,
    rid: Uuid,
    action: &str,
    actor: &Actor,
    reason: Option<&str>,
    before: Value,
    after: Value,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO leave_request_history (request_id, action, actor_id, reason, before, after)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(rid)
    .bind(action)
    .bind(&actor.id)
    .bind(reason)
    .bind(before)
    .bind(after)
    .execute(conn)
    .await?;
    Ok(())
}

/// The employee's notice of an HR change, sent only after the commit. It carries no free text.
#[derive(Debug, PartialEq)]
pub enum Notice {
    Cancelled {
        leave: Leave,
        email: String,
        restored_days: Decimal,
    },
    Corrected {
        leave: Leave,
        email: String,
        old_days: Decimal,
        new_days: Decimal,
    },
}

impl Notice {
    pub async fn send(self, notifier: &Notifier) {
        match self {
            Self::Cancelled {
                leave,
                email,
                restored_days,
            } => {
                notifier
                    .on_hr_cancellation(&leave, &email, restored_days)
                    .await
            }
            Self::Corrected {
                leave,
                email,
                old_days,
                new_days,
            } => {
                notifier
                    .on_correction(&leave, &email, old_days, new_days)
                    .await
            }
        }
    }
}

fn clean_note(note: Option<&str>) -> Option<&str> {
    note.map(text::strip).filter(|n| !n.is_empty())
}

/// A cancellation's checks on the locked request and balance: the request, its days and
/// the balance column they come back from. `version` is a queue confirmation's (B1,
/// ADR-133), checked right after the request's lock.
async fn cancellation(
    conn: &mut PgConnection,
    actor: &Actor,
    rid: Uuid,
    raw_note: Option<&str>,
    version: Option<&str>,
) -> Result<(Locked, Decimal, &'static str)> {
    let req = lock_request(conn, rid).await?.ok_or(Forbidden)?;
    if let Some(version) = version {
        let inputs = [Some("cancel"), None, raw_note, None];
        crate::domain::service::same_version(conn, rid, inputs, version).await?;
    }
    if req.employee_id == actor.id && req.status == "APPROVED" {
        return Err(Forbidden);
    }
    if req.status == "CANCELLED" || req.status == "REJECTED" {
        return Err(Validation(format!(
            "Leave request is already {}.",
            req.status
        )));
    }
    let days = values::days(req.working_days);
    let column = if req.status == "APPROVED" {
        "used_days"
    } else {
        "held_days"
    };
    // B2: never take a balance below zero; the balance lock follows the request's.
    let stored: Option<Decimal> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT {column} FROM leave_balances
         WHERE employee_id = $1 AND leave_type = $2 AND year = $3 FOR UPDATE"
    )))
    .bind(&req.employee_id)
    .bind(&req.leave_type)
    .bind(req.year)
    .fetch_optional(&mut *conn)
    .await?;
    if stored.is_some_and(|stored| stored < days) {
        return Err(Validation(format!(
            "The balance has fewer {column} than this request's {days} days. Repair the balance first."
        )));
    }
    Ok((req, days, column))
}

/// B1 (ADR-133): the queue preview runs a cancellation's checks and rolls back.
pub async fn check_cancellation(pool: &PgPool, actor: &Actor, rid: Uuid) -> Result<()> {
    let mut tx = pool.begin().await?;
    cancellation(&mut tx, actor, rid, None, None).await?;
    tx.rollback().await?;
    Ok(())
}

pub async fn cancel_leave_request_as_hr(
    pool: &PgPool,
    actor_id: &str,
    request_id: &str,
    note: Option<&str>,
    ip: Option<&str>,
    version: Option<&str>,
) -> Result<(Value, Notice)> {
    const ACTION: &str = "admin_cancel_leave_request";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let rid = parse::parse_uuid(request_id, "request_id")?;
    let raw_note = note;
    let note = clean_note(note);
    let result = async {
        let mut tx = pool.begin().await?;
        let (req, days, column) = cancellation(&mut tx, &actor, rid, raw_note, version).await?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE leave_balances SET {column} = {column} - $1
             WHERE employee_id = $2 AND leave_type = $3 AND year = $4"
        )))
        .bind(days)
        .bind(&req.employee_id)
        .bind(&req.leave_type)
        .bind(req.year)
        .execute(&mut *tx)
        .await?;
        // U3 (ADR-131): an approved request keeps its decider and decision note; the HR
        // actor and reason go to the history. A pending one is decided by this cancellation.
        let decider = (req.employee_id != actor.id && req.status != "APPROVED")
            .then_some(actor.id.as_str());
        let decision_note = note.filter(|_| req.status != "APPROVED");
        sqlx::query(
            "UPDATE leave_requests SET status = 'CANCELLED',
                 decided_by = COALESCE($1, decided_by), decision_note = COALESCE($2, decision_note)
             WHERE id = $3",
        )
        .bind(decider)
        .bind(decision_note)
        .bind(rid)
        .execute(&mut *tx)
        .await?;
        let after = json!({"status": "CANCELLED", "working_days": days.to_string(), "half_day": req.period.half_day});
        record_history(&mut tx, rid, "CANCELLED", &actor, note, req.terms(), after).await?;
        audit_ok(&mut tx, &actor, ACTION, ip, Some(&rid.to_string())).await?;
        tx.commit().await?;
        let notice = Notice::Cancelled {
            leave: req.leave(rid),
            email: req.work_email,
            restored_days: days,
        };
        Ok((
            json!({
                "request_id": rid.to_string(),
                "previous_status": req.status,
                "status": "CANCELLED",
                "restored_days": days.to_string(),
            }),
            notice,
        ))
    }
    .await;
    audited(pool, &actor, ACTION, ip, Some(&rid.to_string()), result).await
}

/// A correction's checks, in the original's order, on the locked request and balance.
struct Correction<'a> {
    req: Locked,
    old_days: Decimal,
    new_days: Decimal,
    half_day: bool,
    new_used: Decimal,
    reason: &'a str,
}

/// `version` is a queue confirmation's (B1, ADR-133), checked right after the request's lock.
async fn correction<'a>(
    conn: &mut PgConnection,
    actor: &Actor,
    rid: Uuid,
    new_working_days: &str,
    raw_note: Option<&'a str>,
    version: Option<&str>,
) -> Result<Correction<'a>> {
    let note = clean_note(raw_note);
    let new_days = parse_half_day_decimal(new_working_days, "new_working_days")?;
    if new_days <= Decimal::ZERO {
        return Err(Validation(
            "new_working_days must be greater than 0 (use cancel to remove leave).".into(),
        ));
    }
    let req = match lock_request(conn, rid).await? {
        Some(req) if req.employee_id != actor.id => req,
        _ => return Err(Forbidden),
    };
    if let Some(version) = version {
        let inputs = [Some("adjust"), None, raw_note, Some(new_working_days)];
        crate::domain::service::same_version(conn, rid, inputs, version).await?;
    }
    if req.status != "APPROVED" {
        return Err(Validation(
            "Only APPROVED leave requests can have working_days corrected.".into(),
        ));
    }
    let old_days = values::days(req.working_days);
    let delta = values::days(new_days - old_days);
    let bal = sqlx::query(
        "SELECT entitled_days, used_days, held_days FROM leave_balances
         WHERE employee_id = $1 AND leave_type = $2 AND year = $3 FOR UPDATE",
    )
    .bind(&req.employee_id)
    .bind(&req.leave_type)
    .bind(req.year)
    .fetch_optional(&mut *conn)
    .await?
    // INFALLIBLE: Python subscripts None here, a TypeError the route turns into a 500.
    .ok_or(DomainError::Database)?;
    let (entitled, used, held): (Decimal, Decimal, Decimal) =
        (bal.try_get(0)?, bal.try_get(1)?, bal.try_get(2)?);
    let new_used = values::days(used + delta);
    if new_used < Decimal::ZERO || entitled - new_used - held < Decimal::ZERO {
        return Err(Validation(
            "Adjusted working_days would exceed the employee's available balance.".into(),
        ));
    }
    // U3 (ADR-131), after the status and balance checks: the days follow the approved
    // dates. Only a single working day may switch between full and half; other changes
    // need a cancellation and a new request.
    let holidays: HashSet<NaiveDate> =
        sqlx::query_scalar("SELECT date FROM holidays WHERE date BETWEEN $1 AND $2")
            .bind(req.period.start_date)
            .bind(req.period.end_date)
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect();
    let half_day = [false, true]
        .into_iter()
        .find(|&half_day| {
            Period {
                half_day,
                ..req.period
            }
            .working_days(&holidays)
            .is_ok_and(|days| days == new_days)
        })
        .ok_or_else(|| {
            Validation(
                "Only a single-day request can switch between a full and a half day; \
                 cancel it and apply again to change the dates."
                    .into(),
            )
        })?;
    let Some(reason) = note else {
        return Err(Validation(
            "A reason is required to correct approved leave.".into(),
        ));
    };
    Ok(Correction {
        req,
        old_days,
        new_days,
        half_day,
        new_used,
        reason,
    })
}

/// B1 (ADR-133): the queue preview runs a correction's checks and rolls back, writing nothing.
pub async fn check_correction(
    pool: &PgPool,
    actor: &Actor,
    rid: Uuid,
    new_working_days: &str,
    note: Option<&str>,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    correction(&mut tx, actor, rid, new_working_days, note, None).await?;
    tx.rollback().await?;
    Ok(())
}

pub async fn correct_approved_leave_days(
    pool: &PgPool,
    actor_id: &str,
    request_id: &str,
    new_working_days: &str,
    note: Option<&str>,
    ip: Option<&str>,
    version: Option<&str>,
) -> Result<(Value, Option<Notice>)> {
    const ACTION: &str = "admin_correct_approved_leave";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let rid = parse::parse_uuid(request_id, "request_id")?;
    let result = async {
        let mut tx = pool.begin().await?;
        let Correction {
            req,
            old_days,
            new_days,
            half_day,
            new_used,
            reason,
        } = correction(&mut tx, &actor, rid, new_working_days, note, version).await?;
        sqlx::query(
            "UPDATE leave_balances SET used_days = $1
             WHERE employee_id = $2 AND leave_type = $3 AND year = $4",
        )
        .bind(new_used)
        .bind(&req.employee_id)
        .bind(&req.leave_type)
        .bind(req.year)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE leave_requests SET working_days = $1, half_day = $2 WHERE id = $3")
            .bind(new_days)
            .bind(half_day)
            .bind(rid)
            .execute(&mut *tx)
            .await?;
        // A correction that changes nothing answers as before, with no history or notice.
        let changed = new_days != old_days || half_day != req.period.half_day;
        if changed {
            let after = json!({"status": "APPROVED", "working_days": values::days(new_days).to_string(), "half_day": half_day});
            record_history(&mut tx, rid, "CORRECTED", &actor, Some(reason), req.terms(), after)
                .await?;
        }
        audit_ok(&mut tx, &actor, ACTION, ip, Some(&rid.to_string())).await?;
        tx.commit().await?;
        let notice = changed.then_some(Notice::Corrected {
            leave: req.leave(rid),
            email: req.work_email,
            old_days,
            new_days,
        });
        Ok((
            json!({
                "request_id": rid.to_string(),
                "old_working_days": old_days.to_string(),
                "new_working_days": new_days.to_string(),
                "status": "APPROVED",
            }),
            notice,
        ))
    }
    .await;
    audited(pool, &actor, ACTION, ip, Some(&rid.to_string()), result).await
}

pub async fn list_all_payslips(
    pool: &PgPool,
    actor_id: &str,
    period_id: Option<&str>,
    ip: Option<&str>,
) -> Result<Vec<Record>> {
    const ACTION: &str = "admin_list_payslips";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let select =
        "SELECT p.employee_id, e.full_name, p.period_id, p.pay_date, p.uploaded_by, p.uploaded_at
                  FROM payslips p JOIN employees e ON e.id = p.employee_id";
    let filtered = format!("{select} WHERE p.period_id = $1 ORDER BY p.employee_id ASC");
    let all = format!("{select} ORDER BY p.period_id DESC, p.employee_id ASC");
    let query = match period_id.filter(|p| !p.is_empty()) {
        Some(p) => sqlx::query(AssertSqlSafe(filtered)).bind(text::strip(p)),
        None => sqlx::query(AssertSqlSafe(all)),
    };
    // The audit sink retains only a bounded period identifier.
    list(pool, &actor, ACTION, ip, period_id, query).await
}

/// `limit` is `int()`'s canonical text of a non-negative number.
pub async fn list_recent_audit_events(
    pool: &PgPool,
    actor_id: &str,
    limit: &str,
    ip: Option<&str>,
) -> Result<Vec<Record>> {
    require_hr_admin(pool, actor_id, "admin_list_audit_log", ip).await?;
    let clamped: i64 = limit.parse::<i64>().map_or(500, |n| n.clamp(1, 500));
    let rows = sqlx::query(
        "SELECT event_id, timestamp_utc, source, action_name, actor_employee_id, actor_email,
                client_ip::text AS client_ip, target_record_id, outcome
         FROM audit_log ORDER BY timestamp_utc DESC LIMIT $1",
    )
    .bind(clamped)
    .fetch_all(pool)
    .await?;
    records(&rows)
}
