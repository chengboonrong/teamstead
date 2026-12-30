use crate::oauth::session::{Actor, browser_session, client_ip, session_cookie};
use crate::page;
use crate::pycompat::web::html_escape as escape;
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use sqlx::PgPool;

#[derive(Clone)]
pub struct IndexState {
    pub pool: PgPool,
    pub session_cookie_name: String,
    pub mcp_url: String,
}

// The self-hosted server embeds the same guide as the public site. No CDN or build step.
const CONNECT_JS: &str = include_str!("../../../../site/connect.js");
const CONNECT_CSS: &str = include_str!("../../../../site/connect.css");

pub fn router<S: Clone + Send + Sync + 'static>(state: IndexState) -> Router<S> {
    Router::new()
        .route("/health", get(health).fallback(method_not_allowed))
        .route("/", get(index).fallback(method_not_allowed))
        .route(page::STYLE_PATH, get(style).fallback(method_not_allowed))
        .route(
            "/connect.css",
            get(|| async { asset("text/css; charset=utf-8", CONNECT_CSS) })
                .fallback(method_not_allowed),
        )
        .route(
            "/connect.js",
            get(|| async { asset("text/javascript; charset=utf-8", CONNECT_JS) })
                .fallback(method_not_allowed),
        )
        .route(page::LOGO_PATH, get(logo).fallback(method_not_allowed))
        .with_state(state)
}

async fn method_not_allowed() -> impl IntoResponse {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "GET, HEAD")],
        "Method Not Allowed",
    )
}

pub async fn health() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/json")],
        r#"{"status":"ok"}"#,
    )
}

/// Public, like the start page. A browser asks again within minutes of an upgrade.
async fn style() -> impl IntoResponse {
    asset("text/css; charset=utf-8", &page::brand().style)
}

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "max-age=300"),
        ],
        body,
    )
}

/// Public too. An SVG file can hold scripts, and the policy stops them when someone opens it.
async fn logo() -> Response {
    let Some((kind, file)) = &page::brand().logo else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, *kind),
            (header::CACHE_CONTROL, "max-age=300"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; sandbox",
            ),
        ],
        file.as_slice(),
    )
        .into_response()
}

pub async fn index(State(state): State<IndexState>, request: Request) -> Response {
    // Browsers get the interactive guide. Keep the endpoint list alone for API clients.
    let guide = accepts_html(request.headers()).then_some(state.mcp_url.as_str());
    let Some(token) = session_cookie(request.headers(), &state.session_cookie_name) else {
        // Anyone on the internet can open this page, so it leaves no audit row (ADR-159).
        return start_page(None, guide);
    };
    crate::audit::operation("WEB_ROUTE", "index");
    let ip = client_ip(&request);
    match browser_session(&state.pool, &token, ip.as_deref(), false).await {
        Ok(actor) => start_page(actor, guide),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response(),
    }
}

/// Stricter than `browser::wants_html`, which matches the Python reference elsewhere: every
/// Accept field, the exact `text/html` range, quoted parameters, and q=0 as a refusal
/// (RFC 9110 sections 5.2 and 12.5.1). Wildcards keep the plain endpoint list.
fn accepts_html(headers: &HeaderMap) -> bool {
    let mut accepted = false;
    for value in headers.get_all(header::ACCEPT) {
        let Ok(value) = value.to_str() else { continue };
        for range in split_unquoted(value, ',') {
            let mut parts = split_unquoted(range, ';').into_iter();
            if !parts
                .next()
                .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/html"))
            {
                continue;
            }
            let weight = parts
                .filter_map(|part| part.split_once('='))
                .find(|(name, _)| name.trim().eq_ignore_ascii_case("q"))
                .map_or(Some(1.0), |(_, q)| q.trim().parse::<f32>().ok());
            match weight {
                Some(q) if q > 0.0 => accepted = true,
                _ => return false,
            }
        }
    }
    accepted
}

fn split_unquoted(text: &str, separator: char) -> Vec<&str> {
    let (mut parts, mut start, mut quoted, mut escaped) = (Vec::new(), 0, false, false);
    for (i, c) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if c == separator && !quoted {
            parts.push(&text[start..i]);
            start = i + 1;
        }
    }
    parts.push(&text[start..]);
    parts
}

fn start_page(actor: Option<Actor>, mcp_url: Option<&str>) -> Response {
    let guide = mcp_url.map_or_else(String::new, |url| {
        format!(
            r#"<link rel="stylesheet" href="/connect.css" />
<script defer src="/connect.js"></script>
<p><a id="connect" data-mcp-url="{}" href="https://github.com/chengboonrong/teamstead/blob/main/deploy/ONBOARDING.md" rel="noreferrer">Connect Claude or ChatGPT</a></p>
"#,
            escape(url)
        )
    });
    let session_block = if let Some(actor) = actor {
        let admin_link = if actor.is_hr_admin {
            r#"<ul><li><a href="/admin">HR Admin UI</a></li></ul>"#
        } else {
            ""
        };
        format!(
            r#"<p>Signed in as <strong>{}</strong> ({})</p>{admin_link}<form method="post" action="/logout"><button type="submit">Sign out</button></form>"#,
            escape(&actor.full_name),
            escape(&actor.work_email)
        )
    } else {
        r#"<p><a href="/login">Sign in</a> to access browser routes or HR Admin.</p>"#.into()
    };
    let title = format!("{} MCP Connector", page::brand().name);
    let html = page::simple(
        &title,
        &format!(
            r#"<h1>{}</h1>
{guide}{session_block}
<h2>Endpoints</h2>
<ul>
<li>MCP endpoint (Streamable HTTP, Bearer JWT): <code>POST /mcp/employee</code></li>
<li><a href="/.well-known/oauth-protected-resource">OAuth Protected Resource Metadata</a></li>
<li><a href="/.well-known/oauth-authorization-server">OAuth Authorization Server Metadata</a></li>
<li><a href="/admin">HR Admin UI</a> (requires <code>is_hr_admin = true</code>)</li>
<li><a href="/health">Health Check</a></li>
</ul>"#,
            escape(&title)
        ),
    );
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        Html(html),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::to_bytes, extract::ConnectInfo, http::HeaderMap};
    use std::net::SocketAddr;

    #[tokio::test]
    async fn guest_and_health_bodies() -> Result<(), axum::Error> {
        let index = to_bytes(start_page(None, None).into_body(), 4096).await?;
        let health = to_bytes(health().await.into_response().into_body(), 4096).await?;
        assert_eq!(
            index.as_ref(),
            include_bytes!("../../../app-cases/http/0001-index.body")
        );
        assert_eq!(
            health.as_ref(),
            include_bytes!("../../../app-cases/http/0002-health.body")
        );
        Ok(())
    }

    #[tokio::test]
    async fn browser_guide_uses_the_configured_mcp_url() -> Result<(), Box<dyn std::error::Error>> {
        let state = IndexState {
            pool: PgPool::connect_lazy("postgresql://localhost/test")?,
            session_cookie_name: "hr_session".into(),
            mcp_url: "https://hr.example.test/mcp/employee".into(),
        };
        let request = axum::http::Request::builder()
            .header(header::ACCEPT, "text/html,application/xhtml+xml")
            .header(header::HOST, "other.example.test")
            .body(axum::body::Body::empty())?;
        let response = index(State(state), request).await;
        let body = to_bytes(response.into_body(), 4096).await?;
        let html = std::str::from_utf8(&body)?;
        assert!(html.contains(r#"data-mcp-url="https://hr.example.test/mcp/employee""#));
        assert!(html.contains(r#"src="/connect.js""#));
        assert!(html.contains(r#"href="/connect.css""#));
        assert!(!html.contains("other.example.test"));
        Ok(())
    }

    #[tokio::test]
    async fn only_an_acceptable_text_html_range_adds_the_guide()
    -> Result<(), Box<dyn std::error::Error>> {
        let cases: &[(&[&str], bool)] = &[
            (&[], false),
            (&["*/*"], false),
            (&["text/*"], false),
            (&["application/json"], false),
            (&["text/html;q=0"], false),
            (&["text/html; Q = 0.0"], false),
            (&["application/json, text/html;q=0.000, */*;q=1"], false),
            (&["text/htmlx"], false),
            (&["x-text/html+y"], false),
            (&[r#"application/json;note="text/html""#], false),
            (&[r#"application/json;note="a, text/html, b""#], false),
            (&[r#"application/json;note="a\", text/html, b""#], false),
            (&["text/html;q=abc"], false),
            (&["text/html", "text/html;q=0"], false),
            (&["text/html"], true),
            (&["TEXT/HTML;q=0.5"], true),
            (&["application/json", "text/html"], true),
            (&[r#"text/html;level="1;q=0", */*;q=0.8"#], true),
            (
                &["text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"],
                true,
            ),
        ];
        let plain = include_bytes!("../../../app-cases/http/0001-index.body");
        for (accept, guide) in cases {
            let state = IndexState {
                pool: PgPool::connect_lazy("postgresql://localhost/test")?,
                session_cookie_name: "hr_session".into(),
                mcp_url: "https://hr.example.test/mcp/employee".into(),
            };
            let mut request = axum::http::Request::builder();
            for field in *accept {
                request = request.header(header::ACCEPT, *field);
            }
            let response = index(State(state), request.body(axum::body::Body::empty())?).await;
            let body = to_bytes(response.into_body(), 4096).await?;
            if *guide {
                assert!(
                    body.windows(12).any(|w| w == b"id=\"connect\""),
                    "{accept:?}"
                );
            } else {
                assert_eq!(body.as_ref(), plain, "{accept:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn direct_requests_cannot_override_the_peer() -> Result<(), Box<dyn std::error::Error>> {
        let peer: SocketAddr = "127.0.0.1:1234".parse()?;
        let mut request = Request::new(axum::body::Body::empty());
        request.extensions_mut().insert(ConnectInfo(peer));
        request
            .headers_mut()
            .insert("x-forwarded-for", "203.0.113.9".parse()?);
        assert_eq!(client_ip(&request).as_deref(), Some("127.0.0.1"));
        Ok(())
    }

    #[test]
    fn starlette_cookie_unquoting_and_precedence() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            axum::http::HeaderValue::from_static(r#"a=1; a="a\142c"; b=test"#),
        );
        assert_eq!(session_cookie(&headers, "a").as_deref(), Some("abc"));
        headers.append(
            header::COOKIE,
            axum::http::HeaderValue::from_static(r#"a="x\\y\!z""#),
        );
        assert_eq!(session_cookie(&headers, "a").as_deref(), Some(r"x\y!z"));
        headers.append(
            header::COOKIE,
            axum::http::HeaderValue::from_static(r#"a="""#),
        );
        assert!(session_cookie(&headers, "a").is_none());
    }

    #[test]
    fn python_html_escaping() {
        assert_eq!(
            escape(r#"A's <name> & "email""#),
            "A&#x27;s &lt;name&gt; &amp; &quot;email&quot;"
        );
    }
}
