//! Layer2AuthMiddleware runs before Starlette routing and the SDK's body,
//! media type, JSON and protocol checks, even for a GET or slash redirect.
use crate::{
    domain::{DomainError, service},
    mcp::{self, Reply},
    notifications::Notifier,
    oauth::session,
    pycompat::{
        text::{lower, strip},
        values::admin_datetime,
        web::{latin1, unquote},
    },
    settings::Settings,
};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use chrono::Utc;
use http_body::Frame;
use sqlx::PgPool;
use std::{
    convert::Infallible,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    task::JoinHandle,
    time::{Instant, Interval, interval_at},
};

const PATH: &str = "/mcp/employee";
const SOURCE: &str = "MCP_TOOL";
const GATE: &str = "auth_gate";
const MAX_BODY: usize = 4 * 1024 * 1024;

struct Endpoint {
    pool: PgPool,
    settings: Settings,
    notifier: Notifier,
}

pub fn router<S: Clone + Send + Sync + 'static>(pool: PgPool, settings: Settings) -> Router<S> {
    Router::new()
        .route("/mcp/{*path}", any(handle))
        .with_state(Arc::new(Endpoint {
            pool,
            notifier: Notifier::from_settings(&settings),
            settings,
        }))
}

fn last(headers: &HeaderMap, key: &str) -> Option<String> {
    headers
        .get_all(key)
        .iter()
        .next_back()
        .map(|v| latin1(v.as_bytes()))
}

fn valid_origin(headers: &HeaderMap, settings: &Settings) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    origins.next().is_none()
        && reqwest::Url::parse(settings.public_issuer()).is_ok_and(|url| {
            url.scheme() == "https"
                && origin.as_bytes() == url.origin().ascii_serialization().as_bytes()
        })
}

fn internal() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

/// B7 (ADR-132): whether an access token's (generation, epoch) is current. No row is
/// (0, 0). The epoch counts only for an ACTIVE HR admin: an inactive employee is refused
/// after the gate as before, and a reactivated one's old token has expired (15 minutes).
async fn token_current(
    conn: &mut sqlx::PgConnection,
    id: &str,
    generation: i64,
    epoch: i64,
    family: Option<uuid::Uuid>,
) -> Result<bool, sqlx::Error> {
    let (live_generation, live_epoch, protected, live_family): (i64, i64, bool, bool) =
        sqlx::query_as(
            "SELECT COALESCE(v.generation,0), COALESCE(v.consent_epoch,0),
            COALESCE(e.status='ACTIVE' AND e.is_hr_admin,false),
            $2::uuid IS NULL OR EXISTS (
                SELECT FROM oauth_refresh_tokens WHERE family_id=$2 AND employee_id=$1
                    AND used_at IS NULL AND revoked_at IS NULL)
        FROM (SELECT $1::text AS id) k LEFT JOIN employees e ON e.id=k.id
        LEFT JOIN employee_credential_versions v ON v.employee_id=k.id",
        )
        .bind(id)
        .bind(family)
        .fetch_one(conn)
        .await?;
    Ok(live_family && generation == live_generation && (!protected || epoch == live_epoch))
}

/// Legacy and standalone development tokens have no family. OAuth tokens
/// also need a current member of the family that issued them (ADR-173).
pub(crate) async fn live_subject(
    pool: &PgPool,
    settings: &Settings,
    token: &str,
) -> Result<Option<String>, ()> {
    let Some(subject) = mcp::decode_access_token(token, settings, Utc::now().timestamp()) else {
        return Ok(None);
    };
    let mut conn = pool.acquire().await.map_err(|_| ())?;
    let current = token_current(
        &mut conn,
        &subject.id,
        subject.generation,
        subject.epoch,
        subject.family_id,
    )
    .await
    .map_err(|_| ())?;
    Ok(current.then_some(subject.id))
}

async fn authenticate(
    state: &Endpoint,
    headers: &HeaderMap,
    ip: Option<&str>,
) -> Result<String, Response> {
    let authorization = last(headers, "authorization").unwrap_or_default();
    let raw = strip(&authorization);
    let bearer = lower(raw).starts_with("bearer ");
    let subject = match raw.get(7..).filter(|_| bearer) {
        Some(token) => live_subject(&state.pool, &state.settings, strip(token))
            .await
            .map_err(|_| internal())?,
        None => None,
    };
    let Some(subject) = subject else {
        service::record_auth_failure(&state.pool, SOURCE, GATE, None, ip)
            .await
            .map_err(|_| internal())?;
        let metadata = format!(
            "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\"",
            state.settings.public_issuer()
        );
        let challenge = HeaderValue::try_from(metadata).map_err(|_| internal())?;
        let detail = if bearer {
            "Invalid or expired access token."
        } else {
            "Bearer token required."
        };
        return Err((
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, challenge)],
            axum::Json(serde_json::json!({"error":"unauthorized","detail":detail})),
        )
            .into_response());
    };
    match service::authenticate_actor(&state.pool, &subject, false, SOURCE, GATE, ip).await {
        Ok(actor) => Ok(actor.id),
        Err(DomainError::Forbidden) => Err((
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({"error":"forbidden","detail":"Access denied."})),
        )
            .into_response()),
        Err(_) => Err(internal()),
    }
}

async fn handle(State(state): State<Arc<Endpoint>>, request: Request) -> Response {
    let path = unquote(request.uri().path());
    if path.trim_end_matches('/') != PATH {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    }
    if !valid_origin(request.headers(), &state.settings) {
        crate::audit::operation(SOURCE, "mcp_origin");
        return StatusCode::FORBIDDEN.into_response();
    }
    let ip = session::client_ip(&request);
    let actor = match authenticate(&state, request.headers(), ip.as_deref()).await {
        Ok(id) => id,
        Err(response) => {
            crate::audit::operation(SOURCE, GATE);
            return response;
        }
    };
    if path.ends_with('/') {
        return crate::front_door::slash_redirect(request).await;
    }
    if !matches!(*request.method(), Method::POST | Method::DELETE) {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "DELETE, POST")],
            "Method Not Allowed",
        )
            .into_response();
    }
    let (parts, body) = request.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_BODY).await else {
        crate::audit::operation(SOURCE, "mcp_parse");
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Body::from("Request body too large"),
        )
            .into_response();
    };
    let reply = if parts.method == Method::DELETE {
        mcp::error(
            405,
            -32600,
            "Method Not Allowed: Session termination not supported",
        )
    } else {
        let get = |key: &str| parts.headers.get(key).map(|v| latin1(v.as_bytes()));
        let content_type = get("content-type").unwrap_or_default();
        if !lower(&content_type).starts_with("application/json") {
            crate::audit::operation(SOURCE, "mcp_parse");
            return (
                StatusCode::BAD_REQUEST,
                Body::from("Invalid Content-Type header"),
            )
                .into_response();
        }
        let accept = get("accept").unwrap_or_default();
        let accepts = |media: &str| accept.split(',').any(|v| strip(v).starts_with(media));
        if !accepts("application/json") || !accepts("text/event-stream") {
            mcp::error(
                406,
                -32600,
                "Not Acceptable: Client must accept both application/json and text/event-stream",
            )
        } else if !content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .split(',')
            .any(|v| strip(v) == "application/json")
        {
            mcp::error(
                415,
                -32600,
                "Unsupported Media Type: Content-Type must be application/json",
            )
        } else {
            mcp::post(
                &bytes,
                get("mcp-protocol-version").as_deref(),
                &state.settings.time_zone,
            )
        }
    };
    let body = match reply {
        Reply::Http(status, body) => {
            if status >= 400 && status != 405 {
                crate::audit::operation(SOURCE, "mcp_parse");
            }
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return (code, [(header::CONTENT_TYPE, "application/json")], body).into_response();
        }
        // A client asks for a newer version first, then uses one that this answer names. That
        // is not a failed operation, so it is not audited (ADR-162).
        Reply::Versions(body) => {
            return (
                StatusCode::BAD_REQUEST,
                [(header::CONTENT_TYPE, "application/json")],
                body,
            )
                .into_response();
        }
        Reply::Event(frame) => Body::from(frame),
        Reply::Invoke { id, tool, card } => {
            let call = tokio::spawn(async move {
                let name = tool.name();
                let result = service::tools::execute(
                    &state.pool,
                    &state.settings.app_base_url,
                    &actor,
                    SOURCE,
                    ip.as_deref(),
                    tool,
                    async |actor, mail| {
                        service::tools::after_commit(&state.notifier, actor, mail).await
                    },
                )
                .await;
                let result = match card {
                    Some(card) => card.draw(result, &state.settings.app_base_url),
                    None => result,
                };
                mcp::outcome(&id, name, result)
            });
            let period = Duration::from_secs(15);
            Body::new(Events {
                call: Some(call),
                ping: interval_at(Instant::now() + period, period),
            })
        }
    };
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache, no-transform"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        body,
    )
        .into_response()
}

// An SSE response starts before a slow query or SMTP connection completes.
// Dropping a disconnected client's body detaches the in-flight transaction.
struct Events {
    call: Option<JoinHandle<Reply>>,
    ping: Interval,
}
impl http_body::Body for Events {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let Some(call) = self.call.as_mut() else {
            return Poll::Ready(None);
        };
        let data = match Pin::new(call).poll(cx) {
            Poll::Ready(result) => {
                self.call = None;
                match result {
                    Ok(Reply::Event(data)) => data,
                    _ => return Poll::Ready(None),
                }
            }
            Poll::Pending => {
                std::task::ready!(self.ping.poll_tick(cx));
                format!(": ping - {}\r\n\r\n", admin_datetime(&Utc::now()))
            }
        };
        Poll::Ready(Some(Ok(Frame::data(data.into()))))
    }
}
