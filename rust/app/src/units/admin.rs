//! The `/admin` routes (admin_routes.py:251-864).
use crate::admin::pages;
use crate::admin::service::{self, EmployeeInput, ImportError, Record};
use crate::browser::{self, BROWSER_SECURITY_HEADERS};
use crate::domain::service::{active_hr_emails, change_employee_status, record_auth_failure};
use crate::domain::{Actor, DomainError};
use crate::notifications::Notifier;
use crate::oauth::session::{browser_session, client_ip, latin1, session_cookie};
use crate::pycompat::json::{self, Decoded};
use crate::pycompat::multipart::{self, Item, Limits};
use crate::pycompat::{numbers, text, web};
use crate::settings::Settings;
use crate::storage::LocalPrivateStorage;
use aws_lc_rs::{constant_time, hmac};
use axum::{
    Router,
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{MethodRouter, any, get, post},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

/// Measured on the reference server (uvicorn, `await request.json()` in `_auth_admin_post`):
/// 9,990 lists around a number parse and 9,991 give "Malformed JSON body."; an object holding
/// 9,990 lists passed and failed on repeated identical requests, so Python's boundary there is
/// not fixed and 9,990 levels in all is the deterministic limit. `str()` of a parsed value (the
/// CSRF field, route fields, `_to_bool`, the half-day decimals) never ran out of depth first.
pub const JSON_BODY_DEPTH: usize = 9_990;
/// The responses are at most three levels deep, far inside JSONResponse's limit.
const RESPONSE_DEPTH: usize = 9_990;

pub enum Reply {
    Json(u16, String),
    Html(String),
    InvalidImport(String),
    /// A 303 for a form post.
    Redirect(&'static str),
    /// A private file, with its type and its name.
    File(Vec<u8>, &'static str, String),
    /// Starlette's `HTTPException(400)` text, without the browser headers.
    Text400(String),
    /// An exception the original does not catch.
    InternalError,
}

/// A form value: text, a decoded JSON value, or an uploaded file's bytes.
pub enum Field {
    Text(String),
    Json(Decoded),
    File(multipart::UploadFile),
}

/// The request body as a mapping: `dict(form)` or the JSON object.
pub enum Data {
    Form(Vec<(String, Field)>),
    Json(Decoded),
}

impl Data {
    fn get(&self, key: &str) -> Option<Field> {
        match self {
            Self::Form(items) => items
                .iter()
                .rev()
                .find(|(k, _)| k == key)
                .map(|(_, v)| match v {
                    Field::Text(s) => Field::Text(s.clone()),
                    Field::Json(d) => Field::Json(d.clone()),
                    Field::File(b) => Field::File(b.clone()),
                }),
            Self::Json(object) => object.get(key).map(Field::Json),
        }
    }
}

pub struct Ctx<'a> {
    pub pool: &'a PgPool,
    pub token_secret: &'a str,
    pub actor: &'a Actor,
    pub cookie: &'a str,
    /// `_client_ip(request)`.
    pub ip: Option<&'a str>,
    pub accept: &'a str,
}

type Handled<T> = Result<T, Reply>;

/// `_wants_json`.
fn wants_json(accept: &str) -> bool {
    let accept = text::lower(accept);
    accept.contains("application/json") && !accept.contains("text/html")
}

/// `_admin_csrf_token`.
pub fn csrf_token(secret: &str, cookie: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, format!("hr-admin-csrf:{cookie}").as_bytes());
    tag.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn json_reply(status: u16, value: &Value) -> Reply {
    json::response(value, RESPONSE_DEPTH)
        .map_or(Reply::InternalError, |body| Reply::Json(status, body))
}

fn forbidden() -> Reply {
    json_reply(
        403,
        &json!({"error": "forbidden", "detail": "Access denied."}),
    )
}

/// `_error_response`.
fn error_reply(e: DomainError) -> Reply {
    match e {
        DomainError::Forbidden => forbidden(),
        DomainError::Validation(m) => {
            json_reply(400, &json!({"error": "validation_error", "detail": m}))
        }
        other => match other.status_code() {
            Some(status) => json_reply(
                status,
                &json!({"error": "error", "detail": other.message()}),
            ),
            None => Reply::InternalError,
        },
    }
}

fn import_error(ctx: &Ctx<'_>, e: ImportError) -> Reply {
    if ctx.accept.to_ascii_lowercase().contains("text/html") {
        let message = match &e {
            ImportError::Domain(DomainError::Validation(message)) => Some(message.clone()),
            ImportError::Bulk(bulk) => {
                Some(format!("Duplicates: {}. {}", bulk.duplicates, bulk.message))
            }
            _ => None,
        };
        if let Some(message) = message {
            let body = format!(
                r#"<p role="alert">{}</p><a href="/admin/balances">Balances</a> | <a href="/admin/payslips">Payslips</a>"#,
                web::html_escape(&message)
            );
            return Reply::InvalidImport(pages::layout("Import blocked", "", ctx.actor, &body));
        }
    }
    match e {
        ImportError::Domain(e) => error_reply(e),
        ImportError::Bulk(bulk) => json_reply(
            400,
            &json!({"error": "validation_error", "detail": bulk.message, "unmatched_files": bulk.unmatched_files}),
        ),
        ImportError::Unhandled => Reply::InternalError,
    }
}

/// A list route without `try`: any domain error escapes as a 500.
fn listed(rows: Result<Vec<Record>, DomainError>) -> Handled<Vec<Record>> {
    rows.map_err(|_| Reply::InternalError)
}

fn rows_json(key: &str, rows: Vec<Record>) -> Reply {
    let rows: Vec<Value> = rows.into_iter().map(Value::Object).collect();
    json_reply(200, &json!({ key: rows }))
}

/// `str(value)`.
fn str_of(field: &Field) -> Handled<String> {
    match field {
        Field::Text(s) => Ok(s.clone()),
        Field::Json(d) => json::value_str(d, JSON_BODY_DEPTH).map_err(|_| Reply::InternalError),
        Field::File(file) => Ok(file.repr()),
    }
}

fn str_or(data: &Data, key: &str, default: &str) -> Handled<String> {
    data.get(key)
        .map_or_else(|| Ok(default.to_owned()), |f| str_of(&f))
}

/// Python truthiness of a body value.
fn truthy(field: &Field) -> bool {
    match field {
        Field::Text(s) => !s.is_empty(),
        Field::File(_) => true,
        Field::Json(d) => {
            if d.is_null() {
                false
            } else if let Some(s) = d.string_codes() {
                !s.is_empty()
            } else if let Some(mut items) = d.items() {
                items.next().is_some()
            } else if let Some(mut items) = d.elements() {
                items.next().is_some()
            } else {
                // A number or a boolean.
                !matches!(
                    json::value_str(d, 1).as_deref(),
                    Ok("False" | "0" | "0.0" | "-0.0")
                )
            }
        }
    }
}

/// `_to_bool`.
fn to_bool(field: Option<Field>) -> Handled<bool> {
    let Some(field) = field else { return Ok(false) };
    if let Field::Json(d) = &field
        && d.string_codes().is_none()
        && let Ok(s @ ("True" | "False")) = json::value_str(d, 1).as_deref()
    {
        return Ok(s == "True");
    }
    let s = str_of(&field)?;
    Ok(matches!(
        text::lower(text::strip(&s)).as_str(),
        "true" | "1" | "yes" | "on"
    ))
}

fn media_type(content_type: &str) -> String {
    text::lower(text::strip(content_type.split(';').next().unwrap_or("")))
}

/// The body and CSRF half of `_auth_admin_post`. `multipart` is the parsed multipart form,
/// which the integration supplies when the media type is `multipart/form-data`.
pub async fn post_data(
    ctx: &Ctx<'_>,
    content_type: &str,
    x_csrf_token: Option<&str>,
    body: &[u8],
    multipart: Option<Vec<(String, Field)>>,
) -> Handled<Data> {
    let (data, submitted) = if text::lower(content_type).contains("application/json") {
        let malformed = || {
            json_reply(
                400,
                &json!({"error": "validation_error", "detail": "Malformed JSON body."}),
            )
        };
        let decoded = json::loads(body, JSON_BODY_DEPTH).map_err(|_| malformed())?;
        if decoded.items().is_none() {
            return Err(json_reply(
                400,
                &json!({"error": "validation_error", "detail": "JSON body must be an object."}),
            ));
        }
        let data = Data::Json(decoded);
        let header = x_csrf_token
            .filter(|h| !h.is_empty())
            .map(|h| Field::Text(h.to_owned()));
        let submitted = match header.or_else(|| data.get("csrf_token").filter(truthy)) {
            Some(f) => str_of(&f)?,
            None => String::new(),
        };
        (data, submitted)
    } else {
        let items = match media_type(content_type).as_str() {
            "multipart/form-data" => multipart.ok_or(Reply::InternalError)?,
            "application/x-www-form-urlencoded" => {
                // FormParser: a field's raw name and value together, without the `=`, may hold
                // max_part_size (1 MiB) bytes.
                if body
                    .split(|&b| b == b'&')
                    .any(|f| f.len() - usize::from(f.contains(&b'=')) > 1024 * 1024)
                {
                    return Err(Reply::Text400(
                        "Field exceeded maximum size of 1024KB.".into(),
                    ));
                }
                let pairs = web::form_pairs(body).0;
                if pairs.len() > 1000 {
                    return Err(Reply::Text400(
                        "Too many fields. Maximum number of fields is 1000.".into(),
                    ));
                }
                pairs
                    .into_iter()
                    .map(|(k, v)| (k, Field::Text(v)))
                    .collect()
            }
            _ => Vec::new(),
        };
        let data = Data::Form(items);
        let submitted = match data.get("csrf_token").filter(truthy) {
            Some(f) => str_of(&f)?,
            None => String::new(),
        };
        (data, submitted)
    };
    // hmac.compare_digest refuses str arguments with non-ASCII characters (TypeError).
    if !submitted.is_ascii() {
        return Err(Reply::InternalError);
    }
    let expected = csrf_token(ctx.token_secret, ctx.cookie);
    if submitted.is_empty()
        || constant_time::verify_slices_are_equal(submitted.as_bytes(), expected.as_bytes())
            .is_err()
    {
        record_auth_failure(
            ctx.pool,
            "HR_ADMIN",
            "admin_csrf_check",
            Some(&ctx.actor.id),
            ctx.ip,
        )
        .await
        .map_err(|_| Reply::InternalError)?;
        return Err(forbidden());
    }
    Ok(data)
}

fn done(ctx: &Ctx<'_>, value: &Value, redirect: &'static str) -> Reply {
    if wants_json(ctx.accept) {
        json_reply(200, value)
    } else {
        Reply::Redirect(redirect)
    }
}

fn reply(result: Handled<Reply>) -> Reply {
    result.unwrap_or_else(|r| r)
}

/// `GET /admin`.
pub fn dashboard(ctx: &Ctx<'_>) -> Reply {
    let csrf = csrf_token(ctx.token_secret, ctx.cookie);
    if wants_json(ctx.accept) {
        let sections = [
            "/admin/employees",
            "/admin/leave-types",
            "/admin/balances",
            "/admin/holidays",
            "/admin/leave-requests",
            "/admin/payslips",
            "/admin/audit",
        ];
        return json_reply(
            200,
            &json!({"actor": ctx.actor.id, "csrf_token": csrf, "sections": sections}),
        );
    }
    Reply::Html(pages::dashboard(ctx.actor, &csrf))
}

/// `GET /admin/employees`.
pub async fn employees_list(ctx: &Ctx<'_>) -> Reply {
    reply(
        async {
            let rows = listed(service::list_employees(ctx.pool, &ctx.actor.id, ctx.ip).await)?;
            if wants_json(ctx.accept) {
                return Ok(rows_json("employees", rows));
            }
            Ok(Reply::Html(pages::employees(
                ctx.actor,
                &csrf_token(ctx.token_secret, ctx.cookie),
                &rows,
            )))
        }
        .await,
    )
}

/// `POST /admin/employees`.
pub async fn employees_upsert(ctx: &Ctx<'_>, notifier: &Notifier, data: &Data) -> Reply {
    reply(
        async {
            use service::EmployeeChange;
            let action = str_or(data, "action", "create")?;
            let id = str_or(data, "employee_id", "")?;
            if matches!(action.as_str(), "status" | "grant" | "revoke" | "rebind")
                && matches!(data, Data::Form(_))
                && previews(data)?
            {
                return employee_preview(ctx, &id, &action, data).await;
            }
            if action == "status" {
                return Ok(employee_set_status(ctx, notifier, &id, data).await);
            }
            if action != "create" {
                let manager = data
                    .get("reporting_manager_id")
                    .map(|field| str_of(&field))
                    .transpose()?;
                let change = match action.as_str() {
                    "profile"
                        if ["work_email", "is_hr_admin", "status"]
                            .iter()
                            .all(|key| data.get(key).is_none()) =>
                    {
                        EmployeeChange::Profile {
                            name: &str_or(data, "full_name", "")?,
                            department: &str_or(data, "department", "")?,
                            manager: manager.as_deref(),
                        }
                    }
                    "grant" => EmployeeChange::Grant,
                    "revoke" => EmployeeChange::Revoke,
                    "rebind" => EmployeeChange::Rebind(&str_or(data, "work_email", "")?),
                    _ => {
                        return Err(error_reply(DomainError::Validation(
                            "Use a separate employee action.".into(),
                        )));
                    }
                };
                let emp = service::change_employee(
                    ctx.pool,
                    notifier,
                    &ctx.actor.id,
                    &id,
                    change,
                    ctx.ip,
                )
                .await
                .map_err(error_reply)?;
                return Ok(done(ctx, &Value::Object(emp), "/admin/employees"));
            }
            let status = text::upper(&str_or(data, "status", "ACTIVE")?);
            // `data.get("reporting_manager_id") or None`, then only a str is used.
            let manager = match data.get("reporting_manager_id").filter(truthy) {
                Some(Field::Text(s)) => Some(s),
                Some(Field::Json(d)) if d.string_codes().is_some() => {
                    Some(str_of(&Field::Json(d))?)
                }
                _ => None,
            };
            let input = EmployeeInput {
                employee_id: &id,
                work_email: &str_or(data, "work_email", "")?,
                full_name: &str_or(data, "full_name", "")?,
                department: &str_or(data, "department", "")?,
                status: &status,
                reporting_manager_id: manager.as_deref(),
                is_hr_admin: to_bool(data.get("is_hr_admin"))?,
            };
            let emp = service::upsert_employee(ctx.pool, &ctx.actor.id, &input, ctx.ip)
                .await
                .map_err(error_reply)?;
            Ok(done(ctx, &Value::Object(emp), "/admin/employees"))
        }
        .await,
    )
}

/// Whether a form post asks for a preview. Without a `step` it keeps the direct API's behaviour.
fn previews(data: &Data) -> Handled<bool> {
    match str_or(data, "step", "confirm")?.as_str() {
        "preview" => Ok(true),
        "confirm" => Ok(false),
        _ => Err(error_reply(DomainError::Validation(
            "step must be preview or confirm.".into(),
        ))),
    }
}

/// ADR-164: runs the checks of a new status, HR access or email, then shows what it would do.
async fn employee_preview(ctx: &Ctx<'_>, id: &str, action: &str, data: &Data) -> Handled<Reply> {
    use service::EmployeeChange;
    crate::audit::operation("HR_ADMIN", "admin_preview_employee_change");
    let value = match action {
        "status" => text::upper(text::strip(&str_or(data, "status", "")?)),
        "rebind" => text::lower(text::strip(&str_or(data, "work_email", "")?)),
        _ => String::new(),
    };
    let change = match action {
        "status" => None,
        "grant" => Some(EmployeeChange::Grant),
        "revoke" => Some(EmployeeChange::Revoke),
        _ => Some(EmployeeChange::Rebind(&value)),
    };
    let row = async {
        if action == "status" {
            crate::domain::employee_status(&value, true, Some(&ctx.actor.id))?;
        }
        let removing = action == "revoke" || (action == "status" && value != "ACTIVE");
        service::preview_employee_change(ctx.pool, &ctx.actor.id, id, change, removing).await
    }
    .await
    .map_err(error_reply)?;
    Ok(Reply::Html(pages::employee_preview(
        ctx.actor,
        &csrf_token(ctx.token_secret, ctx.cookie),
        &row,
        action,
        &value,
    )))
}

/// `POST /admin/employees/{employee_id}/status`.
pub async fn employee_set_status(
    ctx: &Ctx<'_>,
    notifier: &Notifier,
    employee_id: &str,
    data: &Data,
) -> Reply {
    reply(
        async {
            let status = text::upper(text::strip(&str_or(data, "status", "")?));
            let change = change_employee_status(
                ctx.pool,
                Some(&ctx.actor.id),
                employee_id,
                &status,
                "HR_ADMIN",
                ctx.ip,
                None,
            )
            .await
            .map_err(error_reply)?;
            // B7 (ADR-132): a manual change also flags a stranded team to HR.
            if let Some(team) = change.team {
                match active_hr_emails(ctx.pool).await {
                    Ok(hr) => {
                        let name: String =
                            sqlx::query_scalar("SELECT full_name FROM employees WHERE id=$1")
                                .bind(employee_id)
                                .fetch_one(ctx.pool)
                                .await
                                .unwrap_or_else(|_| employee_id.into());
                        notifier
                            .on_stranded_team(hr, employee_id, &name, team.reports, team.pending)
                            .await
                    }
                    Err(_) => eprintln!("Could not alert HR about a stranded team"),
                }
            }
            Ok(done(
                ctx,
                &json!({"employee_id": employee_id, "status": status}),
                "/admin/employees",
            ))
        }
        .await,
    )
}

/// `GET /admin/leave-types`.
pub async fn leave_types_list(ctx: &Ctx<'_>) -> Reply {
    reply(
        async {
            let rows = listed(service::list_leave_types(ctx.pool, &ctx.actor.id, ctx.ip).await)?;
            if wants_json(ctx.accept) {
                return Ok(rows_json("leave_types", rows));
            }
            Ok(Reply::Html(pages::leave_types(
                ctx.actor,
                &csrf_token(ctx.token_secret, ctx.cookie),
                &rows,
            )))
        }
        .await,
    )
}

/// `POST /admin/leave-types`.
pub async fn leave_types_upsert(ctx: &Ctx<'_>, data: &Data) -> Reply {
    reply(
        async {
            let lt = service::upsert_leave_type(
                ctx.pool,
                &ctx.actor.id,
                &str_or(data, "code", "")?,
                &str_or(data, "display_name", "")?,
                &str_or(data, "chat_label", "")?,
                to_bool(data.get("requires_document"))?,
                str_or(data, "action", "")? == "create",
                ctx.ip,
            )
            .await
            .map_err(error_reply)?;
            Ok(done(ctx, &Value::Object(lt), "/admin/leave-types"))
        }
        .await,
    )
}

/// `_query_number` on the raw query string.
fn query_number(query: &[u8], key: &str) -> Option<String> {
    web::query_pairs(query)
        .get(key)
        .and_then(numbers::query_number)
}

/// `GET /admin/balances`.
pub async fn balances_list(ctx: &Ctx<'_>, query: &[u8]) -> Reply {
    reply(
        async {
            let year = query_number(query, "year");
            let rows = listed(
                service::list_leave_balances(ctx.pool, &ctx.actor.id, year.as_deref(), ctx.ip)
                    .await,
            )?;
            if wants_json(ctx.accept) {
                return Ok(rows_json("balances", rows));
            }
            Ok(Reply::Html(pages::balances(
                ctx.actor,
                &csrf_token(ctx.token_secret, ctx.cookie),
                &rows,
            )))
        }
        .await,
    )
}

/// `POST /admin/balances`.
pub async fn balances_upsert(ctx: &Ctx<'_>, data: &Data) -> Reply {
    reply(
        async {
            let year =
                numbers::parse_int(text::strip(&str_or(data, "year", "")?)).map_err(|_| {
                    error_reply(DomainError::Validation("year must be an integer.".into()))
                })?;
            let used = match data.get("used_days") {
                Some(Field::Json(d)) if d.is_null() => None,
                Some(f) => Some(str_of(&f)?),
                None => None,
            };
            let bal = service::upsert_leave_balance(
                ctx.pool,
                &ctx.actor.id,
                &str_or(data, "employee_id", "")?,
                &str_or(data, "leave_type", "")?,
                &year,
                &str_or(data, "entitled_days", "")?,
                used.as_deref(),
                ctx.ip,
            )
            .await
            .map_err(error_reply)?;
            Ok(done(ctx, &Value::Object(bal), "/admin/balances"))
        }
        .await,
    )
}

fn import_version(data: &Data) -> Handled<Option<String>> {
    match str_or(data, "step", "preview")?.as_str() {
        "preview" => Ok(None),
        "confirm" => Ok(Some(str_or(data, "version", "")?)),
        _ => Err(error_reply(DomainError::Validation(
            "step must be preview or confirm.".into(),
        ))),
    }
}

fn import_reply(ctx: &Ctx<'_>, result: &Value, confirming: bool, kind: pages::ImportKind) -> Reply {
    if wants_json(ctx.accept) {
        json_reply(200, result)
    } else if confirming {
        Reply::Html(pages::import_receipt(ctx.actor, result, kind))
    } else {
        Reply::Html(pages::import_review(
            ctx.actor,
            &csrf_token(ctx.token_secret, ctx.cookie),
            result,
            kind,
        ))
    }
}

/// `POST /admin/balances/import-csv`.
pub async fn balances_import_csv(ctx: &Ctx<'_>, data: &Data) -> Reply {
    reply(
        async {
            let csv_text = match data.get("file") {
                Some(Field::File(file)) => String::from_utf8(file.data).map_err(|_| {
                    error_reply(DomainError::Validation("CSV must be UTF-8.".into()))
                })?,
                _ => str_or(data, "csv_text", "")?,
            };
            let version = import_version(data)?;
            let res = service::import_opening_balances_csv(
                ctx.pool,
                &ctx.actor.id,
                &csv_text,
                version.as_deref(),
                ctx.ip,
            )
            .await
            .map_err(|e| import_error(ctx, e))?;
            Ok(import_reply(
                ctx,
                &res,
                version.is_some(),
                pages::ImportKind::Balances,
            ))
        }
        .await,
    )
}

/// `GET /admin/holidays`.
pub async fn holidays_list(ctx: &Ctx<'_>) -> Reply {
    reply(
        async {
            let rows = listed(service::list_holidays(ctx.pool, &ctx.actor.id, None, ctx.ip).await)?;
            if wants_json(ctx.accept) {
                return Ok(rows_json("holidays", rows));
            }
            Ok(Reply::Html(pages::holidays(
                ctx.actor,
                &csrf_token(ctx.token_secret, ctx.cookie),
                &rows,
            )))
        }
        .await,
    )
}

/// `POST /admin/holidays`.
pub async fn holidays_upsert(ctx: &Ctx<'_>, data: &Data) -> Reply {
    reply(
        async {
            let hol = service::upsert_holiday(
                ctx.pool,
                &ctx.actor.id,
                &str_or(data, "date", "")?,
                &str_or(data, "name", "")?,
                ctx.ip,
            )
            .await
            .map_err(error_reply)?;
            Ok(done(ctx, &Value::Object(hol), "/admin/holidays"))
        }
        .await,
    )
}

/// `POST /admin/holidays/{holiday_date}/delete`.
pub async fn holidays_delete(ctx: &Ctx<'_>, holiday_date: &str) -> Reply {
    reply(
        async {
            service::delete_holiday(ctx.pool, &ctx.actor.id, holiday_date, ctx.ip)
                .await
                .map_err(error_reply)?;
            Ok(done(
                ctx,
                &json!({"deleted": holiday_date}),
                "/admin/holidays",
            ))
        }
        .await,
    )
}

/// `GET /admin/leave-requests`.
pub async fn leave_requests_list(ctx: &Ctx<'_>, query: &[u8]) -> Reply {
    reply(
        async {
            let pairs = web::query_pairs(query);
            let year = query_number(query, "year");
            let rows = service::list_all_leave_requests(
                ctx.pool,
                &ctx.actor.id,
                pairs.get("status"),
                year.as_deref(),
                ctx.ip,
            )
            .await
            .map_err(error_reply)?;
            if wants_json(ctx.accept) {
                return Ok(rows_json("leave_requests", rows));
            }
            // ponytail: reads every matching row and cuts the page here; move the order and the
            // limit into the query when an organization has tens of thousands of requests.
            let mut rows = rows;
            rows.sort_by_key(|r| pages::queue_rank(&ctx.actor.id, r));
            let total = rows.len();
            let last = total.div_ceil(pages::QUEUE_PAGE).max(1);
            let page = pairs
                .get("page")
                .and_then(|p| p.parse().ok())
                .map_or(1, |p: usize| p.clamp(1, last));
            let rows: Vec<Record> = rows
                .into_iter()
                .skip((page - 1) * pages::QUEUE_PAGE)
                .take(pages::QUEUE_PAGE)
                .collect();
            let ids: Vec<uuid::Uuid> = rows
                .iter()
                .filter_map(|r| r.get("id")?.as_str()?.parse().ok())
                .collect();
            let views = listed(service::leave_request_views(ctx.pool, &ids, [None; 4]).await)?;
            let status = text::upper(text::strip(pairs.get("status").unwrap_or_default()));
            Ok(Reply::Html(pages::leave_requests(
                ctx.actor,
                &csrf_token(ctx.token_secret, ctx.cookie),
                &pages::Queue {
                    status: &status,
                    year: year.as_deref().unwrap_or_default(),
                    total,
                    page,
                    rows: &rows,
                    views: &views,
                },
            )))
        }
        .await,
    )
}

/// `GET /admin/leave-requests/{request_id}/document` (ADR-164): the file the employee uploaded.
async fn leave_document(admin: &Admin, ctx: &Ctx<'_>, request_id: &str) -> Reply {
    reply(
        async {
            let id: uuid::Uuid = request_id.parse().map_err(|_| forbidden())?;
            // A refusal is audited with the request too.
            crate::audit::queue_preview("admin_open_leave_document", id);
            let (bytes, mime, extension) =
                service::read_leave_document(ctx.pool, &admin.storage, ctx.actor, id, ctx.ip)
                    .await
                    .map_err(error_reply)?;
            Ok(Reply::File(
                bytes,
                mime,
                format!("leave-document-{id}{extension}"),
            ))
        }
        .await,
    )
}

/// `str(note) if note is not None else None`.
fn note(data: &Data) -> Handled<Option<String>> {
    match data.get("note") {
        Some(Field::Json(d)) if d.is_null() => Ok(None),
        Some(f) => str_of(&f).map(Some),
        None => Ok(None),
    }
}

/// `POST /admin/leave-requests/{request_id}/cancel`.
pub async fn cancel_leave(
    ctx: &Ctx<'_>,
    notifier: &Notifier,
    request_id: &str,
    data: &Data,
) -> Reply {
    reply(
        async {
            let note = note(data)?;
            let (res, notice) = service::cancel_leave_request_as_hr(
                ctx.pool,
                &ctx.actor.id,
                request_id,
                note.as_deref(),
                ctx.ip,
                None,
            )
            .await
            .map_err(error_reply)?;
            notice.send(notifier).await;
            Ok(done(ctx, &res, "/admin/leave-requests"))
        }
        .await,
    )
}

/// `POST /admin/leave-requests/{request_id}/adjust`.
pub async fn adjust_approved_leave(
    ctx: &Ctx<'_>,
    notifier: &Notifier,
    request_id: &str,
    data: &Data,
) -> Reply {
    reply(
        async {
            let days = str_or(data, "new_working_days", "")?;
            let note = note(data)?;
            let (res, notice) = service::correct_approved_leave_days(
                ctx.pool,
                &ctx.actor.id,
                request_id,
                &days,
                note.as_deref(),
                ctx.ip,
                None,
            )
            .await
            .map_err(error_reply)?;
            if let Some(notice) = notice {
                notice.send(notifier).await;
            }
            Ok(done(ctx, &res, "/admin/leave-requests"))
        }
        .await,
    )
}

/// `GET /admin/payslips`.
pub async fn payslips_list(ctx: &Ctx<'_>, query: &[u8]) -> Reply {
    reply(
        async {
            let pairs = web::query_pairs(query);
            let rows = listed(
                service::list_all_payslips(ctx.pool, &ctx.actor.id, pairs.get("period_id"), ctx.ip)
                    .await,
            )?;
            if wants_json(ctx.accept) {
                return Ok(rows_json("payslips", rows));
            }
            Ok(Reply::Html(pages::payslips(
                ctx.actor,
                &csrf_token(ctx.token_secret, ctx.cookie),
                &rows,
            )))
        }
        .await,
    )
}

/// `POST /admin/payslips/bulk-upload`; `store` is the private storage's `publish_bytes`.
pub async fn payslips_bulk_upload(
    ctx: &Ctx<'_>,
    data: &Data,
    store: &mut (dyn FnMut(&str, &[u8]) -> std::io::Result<()> + Send),
) -> Reply {
    reply(
        async {
            let zip_bytes = match data.get("file") {
                Some(Field::File(file)) => file.data,
                _ => Vec::new(),
            };
            let version = import_version(data)?;
            let res = service::bulk_upload_payslips_zip(
                ctx.pool,
                &ctx.actor.id,
                service::PayslipUpload {
                    period_id: &str_or(data, "period_id", "")?,
                    pay_date: &str_or(data, "pay_date", "")?,
                    zip_bytes: &zip_bytes,
                    roster_id: &str_or(data, "roster_id", "")?,
                    version: version.as_deref(),
                },
                store,
                ctx.ip,
            )
            .await
            .map_err(|e| import_error(ctx, e))?;
            Ok(import_reply(
                ctx,
                &res,
                version.is_some(),
                pages::ImportKind::Payslips,
            ))
        }
        .await,
    )
}

/// `GET /admin/audit`.
pub async fn audit_list(ctx: &Ctx<'_>, query: &[u8]) -> Reply {
    reply(
        async {
            let limit = query_number(query, "limit").unwrap_or_else(|| "100".into());
            let rows = listed(
                service::list_recent_audit_events(ctx.pool, &ctx.actor.id, &limit, ctx.ip).await,
            )?;
            if wants_json(ctx.accept) {
                return Ok(rows_json("events", rows));
            }
            Ok(Reply::Html(pages::audit(ctx.actor, &rows)))
        }
        .await,
    )
}

/// What the routes share: admin_routes.py:251 `register_admin_routes` arguments.
struct Admin {
    pool: PgPool,
    settings: Arc<Settings>,
    notifier: Notifier,
    storage: LocalPrivateStorage,
}

#[derive(Clone, Copy)]
enum Route {
    Dashboard,
    EmployeesList,
    EmployeesUpsert,
    EmployeeStatus,
    LeaveTypesList,
    LeaveTypesUpsert,
    BalancesList,
    BalancesUpsert,
    BalancesImport,
    HolidaysList,
    HolidaysUpsert,
    HolidaysDelete,
    LeaveRequestsList,
    Document,
    Decide,
    DocumentReceived,
    Cancel,
    Adjust,
    PayslipsList,
    PayslipsUpload,
    Audit,
}

impl Route {
    /// The decoded path's prefix and suffix around the one path parameter.
    fn param(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Self::EmployeeStatus => ("/admin/employees/", "/status"),
            Self::HolidaysDelete => ("/admin/holidays/", "/delete"),
            Self::Document => ("/admin/leave-requests/", "/document"),
            Self::Decide => ("/admin/leave-requests/", "/decide"),
            Self::DocumentReceived => ("/admin/leave-requests/", "/document-received"),
            Self::Cancel => ("/admin/leave-requests/", "/cancel"),
            Self::Adjust => ("/admin/leave-requests/", "/adjust"),
            _ => return None,
        })
    }

    fn is_get(self) -> bool {
        matches!(
            self,
            Self::Dashboard
                | Self::EmployeesList
                | Self::LeaveTypesList
                | Self::BalancesList
                | Self::HolidaysList
                | Self::LeaveRequestsList
                | Self::Document
                | Self::PayslipsList
                | Self::Audit
        )
    }
}

pub fn router<S: Clone + Send + Sync + 'static>(
    pool: PgPool,
    settings: Arc<Settings>,
) -> std::io::Result<Router<S>> {
    let admin = Arc::new(Admin {
        storage: LocalPrivateStorage::new(&settings.storage_local_dir)?,
        notifier: Notifier::from_settings(&settings),
        pool,
        settings,
    });
    let on = |route: Route| {
        let admin = admin.clone();
        move |request: Request| {
            let admin = admin.clone();
            async move { handle(&admin, route, request).await }
        }
    };
    use Route::*;
    let routes: [(&str, MethodRouter<S>); 17] = [
        ("/admin", get(on(Dashboard))),
        (
            "/admin/employees",
            get(on(EmployeesList)).post(on(EmployeesUpsert)),
        ),
        ("/admin/employees/{id}/status", post(on(EmployeeStatus))),
        (
            "/admin/leave-types",
            get(on(LeaveTypesList)).post(on(LeaveTypesUpsert)),
        ),
        (
            "/admin/balances",
            get(on(BalancesList)).post(on(BalancesUpsert)),
        ),
        ("/admin/balances/import-csv", post(on(BalancesImport))),
        (
            "/admin/holidays",
            get(on(HolidaysList)).post(on(HolidaysUpsert)),
        ),
        ("/admin/holidays/{date}/delete", post(on(HolidaysDelete))),
        ("/admin/leave-requests", get(on(LeaveRequestsList))),
        ("/admin/leave-requests/{id}/document", get(on(Document))),
        ("/admin/leave-requests/{id}/decide", post(on(Decide))),
        (
            "/admin/leave-requests/{id}/document-received",
            post(on(DocumentReceived)),
        ),
        ("/admin/leave-requests/{id}/cancel", post(on(Cancel))),
        ("/admin/leave-requests/{id}/adjust", post(on(Adjust))),
        ("/admin/payslips", get(on(PayslipsList))),
        ("/admin/payslips/bulk-upload", post(on(PayslipsUpload))),
        ("/admin/audit", get(on(Audit))),
    ];
    let mut router = Router::new();
    for (path, methods) in routes {
        // The first route on a path is the GET one when it has one: its Allow wins.
        let allow = if methods_have_get(path) {
            "GET, HEAD"
        } else {
            "POST"
        };
        router = router
            .route(
                path,
                methods.fallback(move || async move {
                    (
                        StatusCode::METHOD_NOT_ALLOWED,
                        [(header::ALLOW, allow)],
                        "Method Not Allowed",
                    )
                }),
            )
            .route(&format!("{path}/"), any(crate::front_door::slash_redirect));
    }
    Ok(router.route_layer(axum::middleware::from_fn(browser::error_page)))
}

fn methods_have_get(path: &str) -> bool {
    path.ends_with("/document")
        || !path.contains('{') && !path.ends_with("/import-csv") && !path.ends_with("/bulk-upload")
}

fn with_headers(mut response: Response) -> Response {
    for (name, value) in BROWSER_SECURITY_HEADERS {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

fn respond(reply: Reply) -> Response {
    match reply {
        Reply::Json(status, body) => with_headers(
            (
                StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                [(header::CONTENT_TYPE, "application/json")],
                body,
            )
                .into_response(),
        ),
        Reply::Html(page) => browser::html(page),
        Reply::File(bytes, mime, name) => browser::file(mime, &name, bytes),
        Reply::InvalidImport(page) => {
            let mut response = browser::html(page);
            *response.status_mut() = StatusCode::BAD_REQUEST;
            response
        }
        Reply::Redirect(location) => {
            with_headers((StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response())
        }
        Reply::Text400(detail) => (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            detail,
        )
            .into_response(),
        Reply::InternalError => browser::internal_error(),
    }
}

/// Starlette matches `[^/]+` against the decoded path; ADR-022 makes a final newline no route.
fn path_param<'a>(path: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    let param = path.strip_prefix(prefix)?.strip_suffix(suffix)?;
    (!param.is_empty() && !param.contains('/') && !path.ends_with('\n')).then_some(param)
}

async fn handle(admin: &Admin, route: Route, request: Request) -> Response {
    let path = web::unquote(request.uri().path());
    let param = match route.param() {
        Some((prefix, suffix)) => match path_param(&path, prefix, suffix) {
            Some(param) => param.to_owned(),
            None => return crate::front_door::not_found(),
        },
        None => String::new(),
    };
    crate::audit::operation(
        "HR_ADMIN",
        match route {
            Route::Dashboard => "admin_dashboard",
            Route::EmployeesList => "admin_list_employees",
            Route::EmployeesUpsert => "admin_upsert_employee",
            Route::EmployeeStatus => "set_employee_status",
            Route::LeaveTypesList => "admin_list_leave_types",
            Route::LeaveTypesUpsert => "admin_upsert_leave_type",
            Route::BalancesList => "admin_list_balances",
            Route::BalancesUpsert => "admin_upsert_balance",
            Route::BalancesImport => "admin_import_balances_csv",
            Route::HolidaysList => "admin_list_holidays",
            Route::HolidaysUpsert => "admin_upsert_holiday",
            Route::HolidaysDelete => "admin_delete_holiday",
            Route::LeaveRequestsList => "admin_list_leave_requests",
            Route::Document => "admin_open_leave_document",
            Route::Decide => "decide_no_manager_request",
            Route::DocumentReceived => "mark_document_received",
            Route::Cancel => "admin_cancel_leave_request",
            Route::Adjust => "admin_correct_approved_leave",
            Route::PayslipsList => "admin_list_payslips",
            Route::PayslipsUpload => "admin_bulk_upload_payslips",
            Route::Audit => "admin_audit",
        },
    );
    let headers = request.headers();
    let cookie = session_cookie(headers, &admin.settings.session_cookie_name);
    let ip = client_ip(&request);
    let accept = headers.get(header::ACCEPT).map(latin1).unwrap_or_default();
    if route.is_get() && cookie.is_none() && browser::wants_html(headers.get(header::ACCEPT)) {
        return browser::login_redirect(&path);
    }
    let actor = match browser_session(
        &admin.pool,
        cookie.as_deref().unwrap_or_default(),
        ip.as_deref(),
        true,
    )
    .await
    {
        Ok(Some(actor)) => actor,
        Ok(None) => return respond(forbidden()),
        Err(_) => return browser::internal_error(),
    };
    if matches!(route, Route::BalancesImport | Route::PayslipsUpload)
        && !crate::quota::upload_allowed(&request, &actor.id)
    {
        return crate::quota::limited();
    }
    let cookie = cookie.unwrap_or_default();
    let ctx = Ctx {
        pool: &admin.pool,
        token_secret: &admin.settings.token_secret,
        actor: &actor,
        cookie: &cookie,
        ip: ip.as_deref(),
        accept: &accept,
    };
    let query = request
        .uri()
        .query()
        .unwrap_or_default()
        .as_bytes()
        .to_vec();
    let reply = match route {
        Route::Dashboard => dashboard(&ctx),
        Route::EmployeesList => employees_list(&ctx).await,
        Route::LeaveTypesList => leave_types_list(&ctx).await,
        Route::BalancesList => balances_list(&ctx, &query).await,
        Route::HolidaysList => holidays_list(&ctx).await,
        Route::LeaveRequestsList => leave_requests_list(&ctx, &query).await,
        Route::Document => leave_document(admin, &ctx, &param).await,
        Route::PayslipsList => payslips_list(&ctx, &query).await,
        Route::Audit => audit_list(&ctx, &query).await,
        _ => match read_post(&ctx, request).await {
            Ok(data) => post_route(admin, &ctx, route, &param, &data).await,
            Err(reply) => reply,
        },
    };
    respond(reply)
}

/// The body half of `_auth_admin_post`: `await request.json()` or `await request.form()`,
/// then the CSRF check.
async fn read_post(ctx: &Ctx<'_>, request: Request) -> Handled<Data> {
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .map(latin1)
        .unwrap_or_default();
    let x_csrf_token = request.headers().get("x-csrf-token").map(latin1);
    let raw_content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.as_bytes().to_vec())
        .unwrap_or_default();
    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .map_err(|_| Reply::InternalError)?;
    let multipart = if !text::lower(&content_type).contains("application/json")
        && media_type(&content_type) == "multipart/form-data"
    {
        let items = multipart::parse(&raw_content_type, &body, &Limits::default())
            .map_err(|e| Reply::Text400(e.0))?;
        Some(
            items
                .into_iter()
                .map(|(k, v)| {
                    let v = match v {
                        Item::Field(s) => Field::Text(s),
                        Item::File(f) => Field::File(f),
                    };
                    (k, v)
                })
                .collect(),
        )
    } else {
        None
    };
    post_data(
        ctx,
        &content_type,
        x_csrf_token.as_deref(),
        &body,
        multipart,
    )
    .await
}

async fn post_route(admin: &Admin, ctx: &Ctx<'_>, route: Route, param: &str, data: &Data) -> Reply {
    match route {
        route @ (Route::Decide | Route::DocumentReceived | Route::Cancel | Route::Adjust)
            if matches!(data, Data::Form(_)) && data.get("step").is_some() =>
        {
            queue_step(admin, ctx, route, param, data).await
        }
        Route::EmployeesUpsert => employees_upsert(ctx, &admin.notifier, data).await,
        Route::EmployeeStatus => employee_set_status(ctx, &admin.notifier, param, data).await,
        Route::LeaveTypesUpsert => leave_types_upsert(ctx, data).await,
        Route::BalancesUpsert => balances_upsert(ctx, data).await,
        Route::BalancesImport => balances_import_csv(ctx, data).await,
        Route::HolidaysUpsert => holidays_upsert(ctx, data).await,
        Route::HolidaysDelete => holidays_delete(ctx, param).await,
        Route::Decide => decide_no_manager(ctx, &admin.notifier, param, data).await,
        Route::DocumentReceived => mark_document_received(ctx, param).await,
        Route::Cancel => cancel_leave(ctx, &admin.notifier, param, data).await,
        Route::Adjust => adjust_approved_leave(ctx, &admin.notifier, param, data).await,
        Route::PayslipsUpload => {
            let mut store = |key: &str, bytes: &[u8]| {
                admin
                    .storage
                    .publish_bytes(key, bytes)
                    .map_err(|e| std::io::Error::other(format!("{e:?}")))
            };
            payslips_bulk_upload(ctx, data, &mut store).await
        }
        _ => Reply::InternalError,
    }
}

/// `res.model_dump(mode="json")` in a JSONResponse.
fn model_reply(ctx: &Ctx<'_>, value: &impl serde::Serialize) -> Reply {
    if !wants_json(ctx.accept) {
        return Reply::Redirect("/admin/leave-requests");
    }
    serde_json::to_string(value).map_or(Reply::InternalError, |body| Reply::Json(200, body))
}

/// `POST /admin/leave-requests/{request_id}/decide`.
async fn decide_no_manager(
    ctx: &Ctx<'_>,
    notifier: &Notifier,
    request_id: &str,
    data: &Data,
) -> Reply {
    reply(
        async {
            let decision = text::upper(text::strip(&str_or(data, "decision", "")?));
            let note = note(data)?;
            let res = crate::domain::service::decide_no_manager_request(
                ctx.pool,
                notifier,
                &ctx.actor.id,
                request_id,
                &decision,
                note.as_deref(),
                ctx.ip,
                None,
            )
            .await
            .map_err(error_reply)?;
            Ok(model_reply(ctx, &res))
        }
        .await,
    )
}

/// `POST /admin/leave-requests/{request_id}/document-received`.
async fn mark_document_received(ctx: &Ctx<'_>, request_id: &str) -> Reply {
    reply(
        async {
            let res = crate::domain::service::mark_document_received(
                ctx.pool,
                &ctx.actor.id,
                request_id,
                "HR_ADMIN",
                ctx.ip,
                None,
            )
            .await
            .map_err(error_reply)?;
            Ok(model_reply(ctx, &res))
        }
        .await,
    )
}

/// B1 (ADR-133): the HR queue's two steps for a form post with a `step` field. `preview`
/// runs the confirmation's checks, shows the impact and writes nothing; `confirm` commits
/// only what was previewed, on the same row, and answers with a receipt. Both refuse a
/// control the queue does not offer. Other posts keep the direct API's behaviour.
async fn queue_step(admin: &Admin, ctx: &Ctx<'_>, route: Route, param: &str, data: &Data) -> Reply {
    use crate::domain::{requests, service as domain};
    reply(
        async {
            let step = str_or(data, "step", "")?;
            let decision = text::upper(text::strip(&str_or(data, "decision", "")?));
            let note = note(data)?;
            let days = str_or(data, "new_working_days", "")?;
            // The version's inputs, as each confirmation repeats them.
            let (path, what, inputs) = match route {
                Route::Decide => (
                    "decide",
                    decision.as_str(),
                    [
                        Some("decide"),
                        Some(decision.as_str()),
                        note.as_deref(),
                        None,
                    ],
                ),
                Route::DocumentReceived => (
                    "document-received",
                    "document-received",
                    [Some("document-received"), None, None, None],
                ),
                Route::Cancel => (
                    "cancel",
                    "cancel",
                    [Some("cancel"), None, note.as_deref(), None],
                ),
                _ => (
                    "adjust",
                    "adjust",
                    [Some("adjust"), None, note.as_deref(), Some(days.as_str())],
                ),
            };
            let id: uuid::Uuid = param.parse().map_err(|_| forbidden())?;
            if step == "preview" {
                crate::audit::queue_preview(
                    match route {
                        Route::Decide => "admin_preview_decision",
                        Route::DocumentReceived => "admin_preview_document",
                        Route::Cancel => "admin_preview_cancellation",
                        _ => "admin_preview_correction",
                    },
                    id,
                );
            }
            let views = listed(service::leave_request_views(ctx.pool, &[id], inputs).await)?;
            let Some(row) = views
                .first()
                .filter(|r| pages::hr_actions(&ctx.actor.id, r).contains(&what))
            else {
                return Err(forbidden());
            };
            if step == "preview" {
                let checked = match route {
                    Route::Decide => requests::admin_decision(&decision).and_then(|d| {
                        requests::decision_input(param, d, note.as_deref(), true).map(|_| ())
                    }),
                    // INFALLIBLE in the direct API: a missing balance row is a 500 there.
                    Route::Adjust => {
                        service::check_correction(ctx.pool, ctx.actor, id, &days, note.as_deref())
                            .await
                            .map_err(|e| match e {
                                DomainError::Database => DomainError::Validation(
                                    "No balance row for this type and year.".into(),
                                ),
                                e => e,
                            })
                    }
                    Route::Cancel => service::check_cancellation(ctx.pool, ctx.actor, id).await,
                    _ => Ok(()),
                };
                let outcome = match checked {
                    Ok(()) => Ok(row
                        .get("version")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .ok_or(Reply::InternalError)?),
                    Err(DomainError::Validation(m)) => {
                        crate::audit::validation_error();
                        Err(m)
                    }
                    Err(e) => return Err(error_reply(e)),
                };
                let mut fields = Vec::new();
                for key in ["decision", "note", "new_working_days"] {
                    if let Some(f) = data.get(key) {
                        fields.push((key, str_of(&f)?));
                    }
                }
                let csrf = csrf_token(ctx.token_secret, ctx.cookie);
                return Ok(Reply::Html(pages::leave_request_preview(
                    ctx.actor, &csrf, row, path, what, &fields, outcome,
                )));
            }
            if step != "confirm" {
                return Err(error_reply(DomainError::Validation(
                    "step must be preview or confirm.".into(),
                )));
            }
            let version = str_or(data, "version", "")?;
            let version = Some(version.as_str());
            let encode = |v: Result<Value, serde_json::Error>| v.map_err(|_| Reply::InternalError);
            let result = match route {
                Route::Decide => encode(serde_json::to_value(
                    domain::decide_no_manager_request(
                        ctx.pool,
                        &admin.notifier,
                        &ctx.actor.id,
                        param,
                        &decision,
                        note.as_deref(),
                        ctx.ip,
                        version,
                    )
                    .await
                    .map_err(error_reply)?,
                ))?,
                Route::DocumentReceived => encode(serde_json::to_value(
                    domain::mark_document_received(
                        ctx.pool,
                        &ctx.actor.id,
                        param,
                        "HR_ADMIN",
                        ctx.ip,
                        version,
                    )
                    .await
                    .map_err(error_reply)?,
                ))?,
                Route::Cancel => {
                    let (res, notice) = service::cancel_leave_request_as_hr(
                        ctx.pool,
                        &ctx.actor.id,
                        param,
                        note.as_deref(),
                        ctx.ip,
                        version,
                    )
                    .await
                    .map_err(error_reply)?;
                    notice.send(&admin.notifier).await;
                    res
                }
                _ => {
                    let (res, notice) = service::correct_approved_leave_days(
                        ctx.pool,
                        &ctx.actor.id,
                        param,
                        &days,
                        note.as_deref(),
                        ctx.ip,
                        version,
                    )
                    .await
                    .map_err(error_reply)?;
                    if let Some(notice) = notice {
                        notice.send(&admin.notifier).await;
                    }
                    res
                }
            };
            Ok(Reply::Html(pages::leave_request_receipt(
                ctx.actor, &result,
            )))
        }
        .await,
    )
}

#[cfg(test)]
#[path = "identity_tests.rs"]
mod identity_tests;
