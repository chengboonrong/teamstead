//! ADR-138. Only a matched handler can opt into the audit boundary. One scope
//! per request, including each HTTP/2 stream, independent of worker threads.
use crate::{domain::service::audit_standalone, oauth::session::client_ip};
use axum::{
    extract::{Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use sqlx::PgPool;
use std::cell::RefCell;
use uuid::Uuid;

#[derive(Default)]
struct Visit {
    operation: Option<(&'static str, &'static str)>,
    actor: Option<(String, String)>,
    // Only the last insert is tracked. Never commit one event and then
    // roll back a second insert in the same request.
    event: Option<Uuid>,
    request_id: Option<Uuid>,
    outcome: Option<&'static str>,
}

tokio::task_local! {
    static VISIT: RefCell<Visit>;
}

pub fn operation(source: &'static str, action: &'static str) {
    let _ = VISIT.try_with(|v| v.borrow_mut().operation = Some((source, action)));
}

pub fn queue_preview(action: &'static str, id: Uuid) {
    operation("HR_ADMIN", action);
    let _ = VISIT.try_with(|v| v.borrow_mut().request_id = Some(id));
}

pub fn actor(id: &str, email: &str) {
    let _ = VISIT.try_with(|v| v.borrow_mut().actor = Some((id.to_owned(), email.to_owned())));
}

pub fn inserted(event: Uuid) {
    let _ = VISIT.try_with(|v| v.borrow_mut().event = Some(event));
}

// JSON-RPC and HTML previews can carry errors on HTTP 200.
pub fn validation_error() {
    let _ = VISIT.try_with(|v| v.borrow_mut().outcome = Some("VALIDATION_ERROR"));
}

pub fn rejected(action: &'static str) {
    operation("MCP_TOOL", action);
    validation_error();
}

impl Visit {
    async fn finish(
        self,
        pool: &PgPool,
        ip: Option<&str>,
        status: StatusCode,
    ) -> Result<(), crate::domain::DomainError> {
        let Some((source, action)) = self.operation else {
            return Ok(());
        };
        // An INSERT is not proof of commit. Check this request's exact UUID
        // after the handler has released its transaction, never the last row.
        if let Some(event) = self.event
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM audit_log WHERE event_id=$1)",
            )
            .bind(event)
            .fetch_one(pool)
            .await?
        {
            return Ok(());
        }
        let outcome = self.outcome.unwrap_or(match status.as_u16() {
            302 if source != "WEB_ROUTE"
                || matches!(action, "download_payslip" | "view_document_upload") =>
            {
                "LOGIN_REQUIRED"
            }
            401 | 403 => "FORBIDDEN",
            429 => "RATE_LIMITED",
            400..=499 => "VALIDATION_ERROR",
            503 => "UNAVAILABLE",
            500..=599 => "ERROR",
            _ => "OK",
        });
        let (id, email) = self.actor.as_ref().map_or((None, None), |(id, email)| {
            (
                Some(id.as_str()),
                (!email.is_empty()).then_some(email.as_str()),
            )
        });
        let target = self.request_id.map(|id| id.to_string());
        audit_standalone(
            pool,
            source,
            action,
            id,
            email,
            ip,
            target.as_deref(),
            outcome,
        )
        .await
    }
}

pub async fn observe(State(pool): State<PgPool>, request: Request, next: Next) -> Response {
    let ip = client_ip(&request);
    let (response, visit) = VISIT
        .scope(RefCell::default(), async {
            let response = next.run(request).await;
            (response, VISIT.with(RefCell::take))
        })
        .await;
    if visit
        .finish(&pool, ip.as_deref(), response.status())
        .await
        .is_err()
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
    }
    response
}

// Targets are identifiers, never a copy of a failed parse or an arbitrary URL.
// In particular, an invalid request UUID or period can contain an entire note.
pub fn target<'a>(action: &str, raw: Option<&'a str>) -> Option<&'a str> {
    let value = raw.filter(|v| {
        v.len() <= 128
            && !v.split(':').any(|part| {
                ["bs_", "cs_", "rt_", "ac_", "eyJ"]
                    .iter()
                    .any(|prefix| part.starts_with(prefix) && part.len() > 20)
            })
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:=".contains(&b))
    })?;
    let period = |v: &str| {
        v.len() == 7
            && v.as_bytes()[4] == b'-'
            && v.bytes()
                .enumerate()
                .all(|(i, b)| i == 4 || b.is_ascii_digit())
    };
    let valid = match action {
        "view_document_upload"
        | "upload_leave_document"
        | "admin_open_leave_document"
        | "submit_leave_request"
        | "cancel_leave_request"
        | "approve_leave_request"
        | "reject_leave_request" => Uuid::parse_str(value).is_ok(),
        "download_payslip" => value.split_once(':').is_some_and(|(_, p)| period(p)),
        "admin_list_payslips" => period(value),
        "admin_bulk_upload_payslips" | "admin_review_payslips" => {
            period(value)
                || value
                    .split_once(":count=")
                    .is_some_and(|(p, n)| period(p) && n.parse::<usize>().is_ok())
        }
        "admin_upsert_holiday" | "admin_delete_holiday" => {
            value.len() == 10 && value.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        }
        _ => true,
    };
    valid.then_some(value)
}
