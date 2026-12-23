//! The employee browser pages of browser_routes.py: payslip PDF download and
//! the leave document page and upload. Responses are built here; the handlers
//! in `units/browser.rs` take the signed-in actor from unit 3's session code.

pub mod form;
pub mod service;
#[cfg(test)]
mod tests;

use crate::domain::requests::MyLeaveRequestItem;
use crate::pycompat::web::{html_escape, quote_path, redirect_location};
use aws_lc_rs::hmac;
use axum::{
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Serialize;

/// browser_routes.py:29 BROWSER_SECURITY_HEADERS.
pub const BROWSER_SECURITY_HEADERS: [(&str, &str); 4] = [
    ("cache-control", "no-store"),
    ("pragma", "no-cache"),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "same-origin"),
];

pub const UPLOADED_MESSAGE: &str =
    "Document uploaded. Your leave request is now pending manager approval.";

/// browser_routes.py:49 `"text/html" in accept.lower()`. Python lowers the
/// latin-1 decoded header; no non-ASCII latin-1 letter lowers to ASCII.
pub fn wants_html(accept: Option<&HeaderValue>) -> bool {
    accept.is_some_and(|v| {
        v.as_bytes()
            .to_ascii_lowercase()
            .windows(9)
            .any(|w| w == b"text/html")
    })
}

/// browser_routes.py:54 `_csrf_token`: HMAC-SHA256 hex of `cookie:request_id`.
pub fn csrf_token(secret: &str, session_cookie: &str, request_id: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, format!("{session_cookie}:{request_id}").as_bytes());
    tag.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// The outcome of browser_routes.py:215 `hmac.compare_digest(submitted, expected)`.
pub enum CsrfCheck {
    Match,
    Mismatch,
    /// compare_digest raises TypeError on a non-ASCII str: a 500.
    NonAscii,
}

pub fn check_csrf(submitted: &str, expected: &str) -> CsrfCheck {
    if submitted.is_empty() {
        return CsrfCheck::Mismatch;
    }
    if !submitted.is_ascii() {
        return CsrfCheck::NonAscii;
    }
    if aws_lc_rs::constant_time::verify_slices_are_equal(submitted.as_bytes(), expected.as_bytes())
        .is_ok()
    {
        CsrfCheck::Match
    } else {
        CsrfCheck::Mismatch
    }
}

/// browser_routes.py:35 SAFE_FILENAME_RE.sub("_", period_id), one `_` per character.
pub fn safe_filename(period_id: &str) -> String {
    period_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn with_security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in BROWSER_SECURITY_HEADERS {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// Starlette's JSONResponse: compact separators, no ASCII escaping.
pub fn json(status: StatusCode, body: &impl Serialize) -> Response {
    match serde_json::to_string(body) {
        Ok(text) => with_security_headers(
            (status, [(header::CONTENT_TYPE, "application/json")], text).into_response(),
        ),
        Err(_) => internal_error(),
    }
}

pub fn error(status: StatusCode, error: &str, detail: &str) -> Response {
    json(
        status,
        &serde_json::json!({"error": error, "detail": detail}),
    )
}

/// browser_routes.py:59 `_forbidden_response`.
pub fn forbidden() -> Response {
    error(StatusCode::FORBIDDEN, "forbidden", "Access denied.")
}

/// Starlette's ServerErrorMiddleware answer to an uncaught exception.
pub fn internal_error() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Internal Server Error",
    )
        .into_response()
}

/// A person in a browser reads a page where a program reads JSON (ADR-161). The status and the
/// other headers stay the same.
pub async fn error_page(request: Request, next: Next) -> Response {
    let person = wants_html(request.headers().get(header::ACCEPT));
    let response = next.run(request).await;
    let json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v == "application/json");
    if !person || !json || response.status().as_u16() < 400 {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
        return internal_error();
    };
    let error: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    let message = error["detail"]
        .as_str()
        .or(error["error_description"].as_str())
        .unwrap_or("Something went wrong.");
    let advice = if parts.status == StatusCode::FORBIDDEN {
        r#"Open the <a href="/">start page</a> to see who is signed in, or to sign in again.
  If this account should have access, ask HR."#
    } else {
        r#"Go back to try again, or open the <a href="/">start page</a>."#
    };
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    let page = format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{message} — Teamstead</title>
  <style>
    body {{ font-family: system-ui, sans-serif; max-width: 760px; margin: 32px auto; padding: 0 16px; line-height: 1.5; }}
    h1 {{ font-size: 1.4em; }}
  </style>
</head>
<body>
  <h1>{message}</h1>
  <p>{advice}</p>
</body>
</html>"#,
        message = html_escape(message)
    );
    Response::from_parts(parts, page.into())
}

pub fn html(page: String) -> Response {
    with_security_headers(
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            page,
        )
            .into_response(),
    )
}

pub fn pdf(period_id: &str, bytes: Vec<u8>) -> Response {
    let disposition = format!(
        "inline; filename=\"payslip-{}.pdf\"",
        safe_filename(period_id)
    );
    match HeaderValue::from_str(&disposition) {
        Ok(disposition) => with_security_headers(
            (
                StatusCode::OK,
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/pdf"),
                    ),
                    (header::CONTENT_DISPOSITION, disposition),
                ],
                bytes,
            )
                .into_response(),
        ),
        // INFALLIBLE: safe_filename leaves only ASCII letters, digits and `._-`.
        Err(_) => internal_error(),
    }
}

/// browser_routes.py:115: a signed-out HTML GET goes to `/login?next=<path>`.
/// `path` is the percent-decoded scope path. Starlette's `request.url.path` escapes `?`, `#` and
/// `\` (datastructures.py:39) and `urlsplit` then drops tabs and line breaks.
pub fn login_redirect(path: &str) -> Response {
    let path: String = path
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .map(|c| match c {
            '?' => "%3F".to_string(),
            '#' => "%23".to_string(),
            '\\' => "%5C".to_string(),
            c => c.to_string(),
        })
        .collect();
    let location = redirect_location(&format!("/login?next={}", quote_path(&path)));
    match HeaderValue::from_str(&location) {
        Ok(location) => with_security_headers(
            (StatusCode::FOUND, [(header::LOCATION, location)]).into_response(),
        ),
        // INFALLIBLE: both quotings leave printable ASCII only.
        Err(_) => internal_error(),
    }
}

fn name(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        // INFALLIBLE: the status enums serialize as their SCREAMING_SNAKE_CASE names.
        _ => String::new(),
    }
}

/// browser_routes.py:67 `_render_upload_page`.
pub fn render_upload_page(
    item: &MyLeaveRequestItem,
    csrf_token: Option<&str>,
    message: Option<&str>,
) -> String {
    let status = name(&item.status);
    let leave_type = html_escape(&item.leave_type);
    let req_id = html_escape(&item.request_id.to_string());
    let dates = format!(
        "{} to {}",
        html_escape(&item.start_date.to_string()),
        html_escape(&item.end_date.to_string())
    );
    let days = html_escape(&item.working_days.to_string());
    let doc_status = html_escape(
        &item
            .document_status
            .as_ref()
            .map_or_else(|| "NONE".to_owned(), name),
    );
    let banner = match message {
        Some(m) if !m.is_empty() => format!("<p><strong>{}</strong></p>", html_escape(m)),
        _ => String::new(),
    };
    let form_html = match csrf_token {
        Some(csrf) if status == "PENDING_DOCUMENT" && !csrf.is_empty() => format!(
            r#"
        <form method="post" action="/leave/{req_id}/document" enctype="multipart/form-data">
          <input type="hidden" name="csrf_token" value="{}" />
          <label for="file">Supporting document (PDF, PNG, or JPEG, max 10 MB):</label><br />
          <input id="file" name="file" type="file" accept=".pdf,.png,.jpg,.jpeg,application/pdf,image/png,image/jpeg" required /><br /><br />
          <button type="submit">Upload document</button>
        </form>
        "#,
            html_escape(csrf)
        ),
        _ => "<p>No document upload is currently required for this request.</p>".to_owned(),
    };
    let status = html_escape(&status);
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Leave Document Upload</title>
</head>
<body>
  <h1>Leave Supporting Document</h1>
  {banner}
  <dl>
    <dt>Leave type</dt><dd>{leave_type}</dd>
    <dt>Dates</dt><dd>{dates} ({days} working days)</dd>
    <dt>Status</dt><dd>{status}</dd>
    <dt>Document status</dt><dd>{doc_status}</dd>
  </dl>
  {form_html}
</body>
</html>"#
    )
}
