use crate::oauth::session::{Actor, browser_session, client_ip, session_cookie};
use crate::page;
use crate::pycompat::web::html_escape as escape;
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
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
            get(|| async { connect_asset("text/css; charset=utf-8", CONNECT_CSS) })
                .fallback(method_not_allowed),
        )
        .route(
            "/connect.js",
            get(|| async { connect_asset("text/javascript; charset=utf-8", CONNECT_JS) })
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

/// `/style.css` keeps its recorded headers; the new guide files also say nosniff.
fn connect_asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [(header::X_CONTENT_TYPE_OPTIONS, "nosniff")],
        asset(content_type, body),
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

/// One rule, stricter than `browser::wants_html` (which matches the Python reference): show the
/// guide when at least one range in any Accept field is exactly `text/html` with a weight above
/// zero. No q means weight 1. Other parameters such as charset are ignored. A range whose q is
/// bare, empty, repeated or not a valid qvalue is ignored, and wildcards never count. Commas and
/// semicolons inside quotes do not split, and only space and tab are trimmed.
fn accepts_html(headers: &HeaderMap) -> bool {
    headers.get_all(header::ACCEPT).iter().any(|value| {
        let value = String::from_utf8_lossy(value.as_bytes());
        split_unquoted(&value, ',').into_iter().any(|range| {
            let mut parts = split_unquoted(range, ';').into_iter();
            let html = parts
                .next()
                .is_some_and(|media| trim(media).eq_ignore_ascii_case("text/html"));
            let weights: Vec<&str> = parts
                .filter_map(|part| {
                    let (name, q) = part.split_once('=').unwrap_or((part, ""));
                    trim(name).eq_ignore_ascii_case("q").then(|| trim(q))
                })
                .collect();
            html && match weights[..] {
                [] => true,
                [q] => positive_qvalue(q),
                _ => false,
            }
        })
    })
}

fn trim(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

/// RFC 9110 section 12.4.2: `0` or `1` with up to three decimals.
fn positive_qvalue(q: &str) -> bool {
    let (whole, fraction) = q.split_once('.').unwrap_or((q, ""));
    fraction.len() <= 3
        && fraction.bytes().all(|b| b.is_ascii_digit())
        && match whole {
            "1" => fraction.bytes().all(|b| b == b'0'),
            "0" => fraction.bytes().any(|b| b != b'0'),
            _ => false,
        }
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
    let mut response = (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        Html(html),
    )
        .into_response();
    if mcp_url.is_some() {
        // The page now runs a script. The plain variant keeps its recorded headers.
        response
            .headers_mut()
            .extend(GUIDE_HEADERS.map(|(name, value)| (name, HeaderValue::from_static(value))));
    }
    response
}

/// The consent page's policy plus the guide's own script.
const GUIDE_HEADERS: [(header::HeaderName, &str); 3] = [
    (
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; frame-ancestors 'none'; base-uri 'none'",
    ),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::REFERRER_POLICY, "same-origin"),
];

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
            (&["text/html;q=inf"], false),
            (&["text/html;q=1e3"], false),
            (&["text/html;q=0.0001"], false),
            (&["text/html;q=1.5"], false),
            (&["text/html;q=0."], false),
            (&["text/html;q=0.001"], true),
            (&["text/html;q=1.000"], true),
            (&["text/html;q=1."], true),
            (&["text/html", "text/html;q=0"], true),
            (&["text/html;q=0;x=\"é\"", "text/html;x=\"é\""], true),
            (&["text/html; q"], false),
            (&["text/html;q="], false),
            (&["text/html;q=0.5;Q=0"], false),
            (&["text/html;q=1;q=abc"], false),
            (&["text/html;q=1 "], false),
            (&[" text/html"], false),
            (&["text/html;charset=utf-8;q=1, text/html;q=0"], true),
            (&["text/html;charset=iso-8859-1;q=0, text/html;q=1"], true),
            (&["text/html;q=0", r#"text/html;charset="utf-8""#], true),
            (&["\ttext/html\t;\tq=0.5"], true),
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
                request =
                    request.header(header::ACCEPT, HeaderValue::from_bytes(field.as_bytes())?);
            }
            let response = index(State(state), request.body(axum::body::Body::empty())?).await;
            let headers = response.headers().clone();
            let body = to_bytes(response.into_body(), 4096).await?;
            if *guide {
                assert!(
                    body.windows(12).any(|w| w == b"id=\"connect\""),
                    "{accept:?}"
                );
                for (name, value) in GUIDE_HEADERS {
                    assert_eq!(headers[&name], value, "{accept:?}");
                }
            } else {
                assert_eq!(body.as_ref(), plain, "{accept:?}");
                let mut names: Vec<_> = headers.keys().map(|name| name.as_str()).collect();
                names.sort_unstable();
                assert_eq!(
                    names,
                    ["cache-control", "content-type", "pragma"],
                    "{accept:?}"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn guide_files_are_public_assets() -> Result<(), Box<dyn std::error::Error>> {
        let state = IndexState {
            pool: PgPool::connect_lazy("postgresql://localhost/test")?,
            session_cookie_name: "hr_session".into(),
            mcp_url: "https://hr.example.test/mcp/employee".into(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move { axum::serve(listener, router::<()>(state)).await });
        let client = reqwest::Client::builder().no_proxy().build()?;
        for (path, kind, body) in [
            ("/connect.js", "text/javascript; charset=utf-8", CONNECT_JS),
            ("/connect.css", "text/css; charset=utf-8", CONNECT_CSS),
        ] {
            let url = format!("http://{address}{path}");
            let response = client.get(&url).send().await?;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(response.headers()[header::CONTENT_TYPE], kind, "{path}");
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "max-age=300",
                "{path}"
            );
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff",
                "{path}"
            );
            assert_eq!(response.text().await?, body, "{path}");
            let post = client.post(&url).send().await?;
            assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED, "{path}");
        }
        // The shared stylesheet keeps the headers its recorded case expects.
        let style = client
            .get(format!("http://{address}{}", page::STYLE_PATH))
            .send()
            .await?;
        assert!(!style.headers().contains_key(header::X_CONTENT_TYPE_OPTIONS));
        server.abort();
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
