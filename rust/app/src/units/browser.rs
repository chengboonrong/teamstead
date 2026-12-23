//! browser_routes.py:135 register_browser_routes: GET /payslips/{period_id},
//! GET and POST /leave/{request_id}/document.
//!
//! Each handler takes the session cookie and an `authenticate` call, which
//! `router()` binds to unit 3's `browser_session`: `Ok(None)` is its
//! ForbiddenError, `Err` an unexpected failure.

use crate::browser::{
    self, CsrfCheck, form,
    service::{self, Error},
};
use crate::domain::{Actor, DomainError, service::record_auth_failure};
use crate::front_door::{not_found, slash_redirect};
use crate::oauth::session::{browser_session, client_ip, session_cookie};
use crate::pycompat::multipart::Item;
use crate::pycompat::web::unquote;
use crate::storage::LocalPrivateStorage;
use axum::{
    Router,
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use sqlx::PgPool;

#[derive(Clone)]
pub struct BrowserState {
    pub pool: PgPool,
    pub storage: LocalPrivateStorage,
    pub token_secret: String,
    pub session_cookie_name: String,
}

pub fn router<S: Clone + Send + Sync + 'static>(state: BrowserState) -> Router<S> {
    Router::new()
        .route("/payslips/{*rest}", any(dispatch))
        .route("/leave/{*rest}", any(dispatch))
        .route_layer(axum::middleware::from_fn(browser::error_page))
        .with_state(state)
}

async fn dispatch(State(state): State<BrowserState>, request: Request) -> Response {
    let path = unquote(request.uri().path());
    let base = path.trim_end_matches('/');
    let payslip = path_param(base, "/payslips/", "").is_some();
    let document = path_param(base, "/leave/", "/document").is_some();
    if !payslip && !document {
        return not_found();
    }
    if base != path {
        return slash_redirect(request).await;
    }
    let get = matches!(*request.method(), Method::GET | Method::HEAD);
    if !(get || document && request.method() == Method::POST) {
        // Starlette uses the first matching route for Allow, which is GET.
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
            "Method Not Allowed",
        )
            .into_response();
    }
    crate::audit::operation(
        "WEB_ROUTE",
        if payslip {
            "download_payslip"
        } else if get {
            "view_document_upload"
        } else {
            "upload_leave_document"
        },
    );
    let raw_path = request.uri().path().to_owned();
    let cookie = session_cookie(request.headers(), &state.session_cookie_name);
    let wants_html = browser::wants_html(request.headers().get(header::ACCEPT));
    let ip = client_ip(&request);
    let visit = Visit {
        raw_path: &raw_path,
        cookie: cookie.as_deref(),
        wants_html,
        client_ip: ip.as_deref(),
    };
    let authenticate = async |cookie: Option<&str>| {
        browser_session(
            &state.pool,
            cookie.unwrap_or_default(),
            ip.as_deref(),
            false,
        )
        .await
        .map_err(|_| DomainError::Database)
    };
    if payslip {
        get_payslip(&state, visit, authenticate).await
    } else if get {
        get_leave_document_form(&state, visit, authenticate).await
    } else {
        post_leave_document(&state, visit, authenticate, request).await
    }
}

/// What every route reads from the request besides the body.
pub struct Visit<'a> {
    /// The raw request path; uvicorn percent-decodes it for Starlette.
    pub raw_path: &'a str,
    pub cookie: Option<&'a str>,
    pub wants_html: bool,
    pub client_ip: Option<&'a str>,
}

/// Starlette matches `[^/]+` against the decoded path, so `%2F` in the raw
/// segment means no route; ADR-022 makes a final newline no route as well.
fn path_param<'a>(path: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    let param = path.strip_prefix(prefix)?.strip_suffix(suffix)?;
    (!param.is_empty() && !param.contains('/') && !path.ends_with('\n')).then_some(param)
}

fn status(code: u16) -> StatusCode {
    StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// browser_routes.py:110 `_authenticate_get_route`.
async fn authenticate_get(
    visit: &Visit<'_>,
    path: &str,
    authenticate: impl AsyncFnOnce(Option<&str>) -> Result<Option<Actor>, DomainError>,
) -> Result<Actor, Response> {
    if visit.cookie.is_none_or(str::is_empty) && visit.wants_html {
        return Err(browser::login_redirect(path));
    }
    match authenticate(visit.cookie).await {
        Ok(Some(actor)) => Ok(actor),
        Ok(None) => Err(browser::forbidden()),
        Err(_) => Err(browser::internal_error()),
    }
}

/// browser_routes.py:143 get_payslip.
pub async fn get_payslip(
    state: &BrowserState,
    visit: Visit<'_>,
    authenticate: impl AsyncFnOnce(Option<&str>) -> Result<Option<Actor>, DomainError>,
) -> Response {
    let path = unquote(visit.raw_path);
    let Some(period_id) = path_param(&path, "/payslips/", "") else {
        return not_found();
    };
    let actor = match authenticate_get(&visit, &path, authenticate).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let downloaded = service::download_payslip_pdf(
        &state.pool,
        &state.storage,
        &actor.id,
        period_id,
        visit.client_ip,
    )
    .await;
    match downloaded {
        Ok((meta, bytes)) => browser::pdf(&meta.period_id, bytes),
        Err(Error::Domain(DomainError::Forbidden)) => browser::forbidden(),
        Err(Error::Domain(e)) if e.status_code().is_some() => browser::error(
            status(e.status_code().unwrap_or(500)),
            "unavailable",
            e.message(),
        ),
        Err(_) => browser::internal_error(),
    }
}

/// browser_routes.py:175 get_leave_document_form.
pub async fn get_leave_document_form(
    state: &BrowserState,
    visit: Visit<'_>,
    authenticate: impl AsyncFnOnce(Option<&str>) -> Result<Option<Actor>, DomainError>,
) -> Response {
    let path = unquote(visit.raw_path);
    let Some(request_id) = path_param(&path, "/leave/", "/document") else {
        return not_found();
    };
    let actor = match authenticate_get(&visit, &path, authenticate).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let cookie = visit.cookie.unwrap_or_default();
    let item =
        service::get_document_upload_context(&state.pool, &actor.id, request_id, visit.client_ip)
            .await;
    match item {
        Ok(item) => {
            let csrf =
                browser::csrf_token(&state.token_secret, cookie, &item.request_id.to_string());
            browser::html(browser::render_upload_page(&item, Some(&csrf), None))
        }
        Err(Error::Domain(DomainError::Forbidden)) => browser::forbidden(),
        Err(_) => browser::internal_error(),
    }
}

/// browser_routes.py:194 post_leave_document. `request` carries the body.
pub async fn post_leave_document(
    state: &BrowserState,
    visit: Visit<'_>,
    authenticate: impl AsyncFnOnce(Option<&str>) -> Result<Option<Actor>, DomainError>,
    request: Request,
) -> Response {
    let path = unquote(visit.raw_path);
    let Some(request_id) = path_param(&path, "/leave/", "/document") else {
        return not_found();
    };
    let ip = visit.client_ip;
    let actor = match authenticate(visit.cookie).await {
        Ok(Some(actor)) => actor,
        Ok(None) => return browser::forbidden(),
        Err(_) => return browser::internal_error(),
    };
    if !crate::quota::upload_allowed(&request, &actor.id) {
        return crate::quota::limited();
    }
    let cookie = visit.cookie.unwrap_or_default();
    let Ok(form) = form::parse(request).await else {
        return browser::error(
            StatusCode::BAD_REQUEST,
            "validation_error",
            "Invalid multipart form data.",
        );
    };
    let expected = browser::csrf_token(&state.token_secret, cookie, request_id);
    let check = match form.get("csrf_token") {
        Some(Item::Field(submitted)) => browser::check_csrf(submitted, &expected),
        None => CsrfCheck::Mismatch,
        Some(Item::File(file)) => browser::check_csrf(&file.repr(), &expected),
    };
    match check {
        CsrfCheck::Match => {}
        CsrfCheck::NonAscii => return browser::internal_error(),
        CsrfCheck::Mismatch => {
            let recorded = record_auth_failure(
                &state.pool,
                "WEB_ROUTE",
                "upload_leave_document_csrf",
                Some(&actor.id),
                ip,
            )
            .await;
            return match recorded {
                Ok(()) => browser::forbidden(),
                Err(_) => browser::internal_error(),
            };
        }
    }
    let data: &[u8] = match form.get("file") {
        Some(Item::File(file)) => &file.data,
        _ => b"",
    };
    let updated = service::upload_leave_document(
        &state.pool,
        &state.storage,
        &actor.id,
        request_id,
        data,
        ip,
    )
    .await;
    match updated {
        Ok(item) if visit.wants_html => browser::html(browser::render_upload_page(
            &item,
            None,
            Some(browser::UPLOADED_MESSAGE),
        )),
        Ok(item) => browser::json(StatusCode::OK, &item),
        Err(Error::Domain(DomainError::Forbidden)) => browser::forbidden(),
        Err(Error::Domain(DomainError::Validation(message))) => {
            browser::error(StatusCode::BAD_REQUEST, "validation_error", &message)
        }
        Err(Error::Domain(e)) if e.status_code().is_some() => {
            browser::error(status(e.status_code().unwrap_or(500)), "error", e.message())
        }
        Err(_) => browser::internal_error(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Starlette's `^/leave/(?P<request_id>[^/]+)/document$` on the decoded path.
    #[test]
    fn routes_match_the_decoded_path() {
        let document =
            |raw: &str| path_param(&unquote(raw), "/leave/", "/document").map(str::to_owned);
        let payslip = |raw: &str| path_param(&unquote(raw), "/payslips/", "").map(str::to_owned);
        assert_eq!(document("/leave/x%2Fdocument").as_deref(), Some("x"));
        assert_eq!(document("/leave/x%2fdocument").as_deref(), Some("x"));
        assert_eq!(document("/leave/a%2Fb/document"), None);
        assert_eq!(document("/leave//document"), None);
        assert_eq!(document("/leave/x/document%0A"), None);
        assert_eq!(
            document("/leave/h%C3%A9llo/document").as_deref(),
            Some("héllo")
        );
        assert_eq!(payslip("/payslips/2026-11").as_deref(), Some("2026-11"));
        assert_eq!(payslip("/payslips/a%2Fb"), None);
        assert_eq!(payslip("/payslips/"), None);
        assert_eq!(payslip("/payslips/2026-11%0A"), None);
    }
}
