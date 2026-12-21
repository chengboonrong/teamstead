//! HTTP behavior shared by the route modules, including Starlette's fallback.
use std::{
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

use axum::{
    Router,
    extract::{ConnectInfo, Request, State, connect_info::Connected},
    http::{StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    serve::IncomingStream,
};
use tokio::net::TcpListener;

use crate::{
    body_limit,
    oauth::session::ClientIp,
    pycompat::web::{redirect_location, unquote},
};

#[derive(Clone, Copy)]
pub struct Connection {
    peer: SocketAddr,
    local: Option<SocketAddr>,
}

impl Connected<IncomingStream<'_, TcpListener>> for Connection {
    fn connect_info(stream: IncomingStream<'_, TcpListener>) -> Self {
        let _ = stream.io().set_nodelay(true);
        Self {
            peer: *stream.remote_addr(),
            local: stream.io().local_addr().ok(),
        }
    }
}

pub fn install(routes: Router, ingress: &[IpAddr]) -> Router {
    let routes = routes.fallback(|| async { not_found() });
    let prepared =
        Router::new()
            .fallback_service(routes)
            .layer(middleware::map_request_with_state(
                Arc::<[IpAddr]>::from(ingress),
                prepare,
            ));
    body_limit::install(prepared)
}

pub fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not Found").into_response()
}

#[derive(Clone, Copy)]
struct ForwardedHttps;

fn single_header<'a>(request: &'a Request, key: &str) -> Option<&'a str> {
    let mut values = request.headers().get_all(key).iter();
    let first = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(first)
}

async fn prepare(
    State(ingress): State<Arc<[IpAddr]>>,
    mut request: Request,
) -> Result<Request, Response> {
    if let Some(&ConnectInfo(connection)) = request.extensions().get::<ConnectInfo<Connection>>() {
        let peer = connection.peer.ip().to_canonical();
        let mut client = peer;
        if ingress.contains(&peer) {
            // The edge overwrites, never appends. Reject chains and duplicate
            // fields as identity sources, falling back to the actual peer.
            if let Some(ip) =
                single_header(&request, "x-forwarded-for").and_then(|s| s.parse::<IpAddr>().ok())
            {
                client = ip.to_canonical();
            }
            if single_header(&request, "x-forwarded-proto") == Some("https") {
                request.extensions_mut().insert(ForwardedHttps);
            }
        }
        request
            .extensions_mut()
            .insert(ConnectInfo(connection.peer));
        request.extensions_mut().insert(ClientIp(client));
    }
    for key in [
        "forwarded",
        "x-real-ip",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-forwarded-port",
    ] {
        request.headers_mut().remove(key);
    }
    let uri = request.uri();
    if uri.path().contains('%') || uri.path().contains("//") {
        // Expose decoded separators before axum matches the path. Only
        // unescape segments that can be literal route names. Keep the
        // others intact for the handler's unquote, so even invalid UTF-8
        // never expands beyond http::Uri's length limit.
        let path = uri.path().replace("%2F", "/").replace("%2f", "/");
        let base = path.trim_end_matches('/');
        if base.contains("//") || unquote(base).ends_with('\n') {
            return Err(not_found());
        }
        if !base.is_empty() {
            let mut target = String::with_capacity(uri.path().len());
            for segment in base.split('/').skip(1) {
                target.push('/');
                let decoded = unquote(segment);
                if decoded
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
                {
                    target.push_str(&decoded);
                } else {
                    target.push_str(segment);
                }
            }
            if base.len() != path.len() {
                target.push('/');
            }
            if let Some(query) = uri.query() {
                target.push('?');
                target.push_str(query);
            }
            *request.uri_mut() = target.parse().map_err(|_| not_found())?;
        }
    }
    if let Some(quotas) = request.extensions().get::<crate::quota::Quotas>()
        && let Some(client) = request.extensions().get::<ClientIp>()
        && !quotas.source(&request, client.0)
    {
        return Err(crate::quota::limited());
    }
    Ok(request)
}

// Starlette's parse_host_header accepts a reg-name or bracketed IP literal
// with an optional decimal port. It preserves spelling, including leading zeros.
fn valid_host(value: &str) -> bool {
    let (host, suffix) = if let Some(literal) = value.strip_prefix('[') {
        let Some((ip, suffix)) = literal.split_once(']') else {
            return false;
        };
        let future = ip
            .strip_prefix('v')
            .and_then(|v| v.split_once('.'))
            .is_some_and(|(version, addr)| {
                !version.is_empty()
                    && version.bytes().all(|b| b.is_ascii_hexdigit())
                    && !addr.is_empty()
                    && addr.bytes().all(|b| name_byte(b) || b == b':')
            });
        if !future && ip.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        (ip, suffix)
    } else {
        let (host, suffix) = value.split_at(value.find(':').unwrap_or(value.len()));
        if !host.bytes().all(|b| name_byte(b) || b == b'%') {
            return false;
        }
        (host, suffix)
    };
    !host.is_empty()
        && (suffix.is_empty()
            || suffix.strip_prefix(':').is_some_and(|port| {
                port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
            }))
}

fn name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"._~!$&'()*+,;=-".contains(&b)
}

pub async fn slash_redirect(request: Request) -> Response {
    let connection = request.extensions().get::<ConnectInfo<Connection>>();
    let scheme = if request.extensions().get::<ForwardedHttps>().is_some() {
        "https"
    } else {
        "http"
    };
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|s| valid_host(s));
    let mut url = if let Some(host) = host {
        format!("{scheme}://{host}")
    } else if let Some(local) = connection.and_then(|c| c.local) {
        let default = if matches!(scheme, "https" | "wss") {
            443
        } else {
            80
        };
        match (local.ip(), local.port() == default) {
            (_, false) => format!("{scheme}://{local}"),
            (std::net::IpAddr::V4(ip), true) => format!("{scheme}://{ip}"),
            (std::net::IpAddr::V6(ip), true) => format!("{scheme}://[{ip}]"),
        }
    } else {
        String::new()
    };
    // Starlette URL(scope) escapes delimiters in the decoded path before
    // assembling the URL. They may occur in a dynamic route parameter.
    let path = unquote(request.uri().path());
    url.push_str(
        &path
            .trim_end_matches('/')
            .replace('?', "%3F")
            .replace('#', "%23")
            .replace('\\', "%5C"),
    );
    if let Some(query) = request.uri().query().filter(|q| !q.is_empty()) {
        url.push('?');
        url.push_str(query);
    }
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, redirect_location(&url))],
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_named_peer_can_forward_identity() -> Result<(), Box<dyn std::error::Error>> {
        use crate::oauth::session::client_ip;
        let peer: SocketAddr = "127.0.0.1:1234".parse()?;
        for (trusted, duplicate, expected) in [
            (false, false, "127.0.0.1"),
            (true, true, "127.0.0.1"),
            (true, false, "192.0.2.5"),
        ] {
            let mut request = Request::new(axum::body::Body::empty());
            request
                .extensions_mut()
                .insert(ConnectInfo(Connection { peer, local: None }));
            for _ in 0..=usize::from(duplicate) {
                request
                    .headers_mut()
                    .append("x-forwarded-for", "192.0.2.5".parse()?);
                request
                    .headers_mut()
                    .append("x-forwarded-proto", "https".parse()?);
            }
            let ingress = if trusted { vec![peer.ip()] } else { vec![] };
            let request = prepare(State(ingress.into()), request)
                .await
                .map_err(|_| "prepare")?;
            assert_eq!(client_ip(&request).as_deref(), Some(expected));
            assert_eq!(
                request
                    .extensions()
                    .get::<ConnectInfo<SocketAddr>>()
                    .map(|c| c.0),
                Some(peer)
            );
            assert_eq!(
                request.extensions().get::<ForwardedHttps>().is_some(),
                trusted && !duplicate
            );
            assert!(!request.headers().contains_key("x-forwarded-for"));
        }
        Ok(())
    }

    const ORIGIN: &str = "https://hr.example.test";
    const TOOLS: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#;

    #[tokio::test]
    async fn mcp_rejects_invalid_origin_before_auth() -> Result<(), Box<dyn std::error::Error>> {
        // A closed pool makes any attempt to audit or authenticate return 500.
        let pool = sqlx::PgPool::connect_lazy("postgresql://127.0.0.1:1/test")?;
        pool.close().await;
        let settings =
            crate::settings::Settings::from_vars([("TOKEN_ISSUER".into(), ORIGIN.into())])?;
        let app = install(crate::employee::router(pool, settings), &[]);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/mcp/employee", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        for origins in [
            &["https://review.invalid"][..],
            &[""],
            &["null"],
            &[ORIGIN, ORIGIN],
            &["not a URL"],
            &["https://hr.example.test/"],
            &["https://hr.example.test:443"],
        ] {
            let mut request = client
                .post(&endpoint)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json, text/event-stream")
                .body(TOOLS);
            for value in origins {
                request = request.header(header::ORIGIN, *value);
            }
            assert_eq!(request.send().await?.status(), 403, "{origins:?}");
        }
        for method in ["GET", "POST", "HEAD", "OPTIONS", "DELETE", "PUT", "PATCH"] {
            let reply = client
                .request(method.parse()?, format!("{endpoint}/"))
                .header(header::ORIGIN, "null")
                .send()
                .await?;
            assert_eq!(reply.status(), 403, "{method}");
            assert!(!reply.headers().contains_key(header::LOCATION));
        }
        server.abort();
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires the fresh marked database from rust/test-db.sh"]
    async fn mcp_origin_and_peer_audit() -> Result<(), Box<dyn std::error::Error>> {
        use crate::{oauth::access::AccessToken, settings::Settings};
        let (pool, _) = crate::db::seeded_test_pools().await?;
        sqlx::query(
            "INSERT INTO employees (id,work_email,full_name,department,status)
            VALUES ('emp-ingress','ingress@example.test','Test','Test','ACTIVE')",
        )
        .execute(&pool)
        .await?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        for (ingress, expected) in [("", "127.0.0.1"), ("127.0.0.1,::1", "2001:db8::9")] {
            let settings = Settings::from_vars([
                ("TOKEN_ISSUER".into(), ORIGIN.into()),
                ("TRUSTED_INGRESS_IPS".into(), ingress.into()),
                ("TIME_ZONE".into(), "Europe/London".into()),
            ])?;
            let token = AccessToken::new(&settings)
                .issue("emp-ingress", None, "mcp:employee", chrono::Utc::now())
                .map_err(|_| "token")?;
            let app = install(
                crate::employee::router(pool.clone(), settings.clone()),
                &settings.trusted_ingress_ips,
            );
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("http://{}/mcp/employee", listener.local_addr()?);
            let server = tokio::spawn(async move {
                axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<Connection>(),
                )
                .await
            });
            let tools = || {
                client
                    .post(&url)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ACCEPT, "application/json, text/event-stream")
                    .body(TOOLS)
            };
            let audit = || {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM audit_log WHERE action_name='auth_gate'",
                )
                .fetch_one(&pool)
            };
            let before = audit().await?;
            for request in [tools(), tools().bearer_auth(&token)] {
                assert_eq!(
                    request
                        .header(header::ORIGIN, "https://review.invalid")
                        .send()
                        .await?
                        .status(),
                    403
                );
            }
            assert_eq!(audit().await?, before);
            for request in [tools(), tools().header(header::ORIGIN, ORIGIN)] {
                let reply = request.bearer_auth(&token).send().await?;
                assert_eq!(reply.status(), 200);
                let body = reply.text().await?;
                assert!(body.contains("\"tools\"") && body.contains("Europe/London"));
            }
            for (xff, expected) in [
                ("2001:db8::9", expected),
                ("garbage", "127.0.0.1"),
                ("203.0.113.9, 127.0.0.1", "127.0.0.1"),
            ] {
                let reply = tools().header("x-forwarded-for", xff).send().await?;
                assert_eq!(reply.status(), 401);
                let actual: String = sqlx::query_scalar("SELECT host(client_ip) FROM audit_log WHERE action_name='auth_gate' ORDER BY timestamp_utc DESC LIMIT 1").fetch_one(&pool).await?;
                assert_eq!(actual, expected);
            }
            server.abort();
        }
        Ok(())
    }

    // Raw requests to uvicorn with HOST=0.0.0.0. Check what the accepted
    // connection supplies, including a body limit on paths with no route.
    #[tokio::test]
    async fn wildcard_listener_and_unmatched_requests() -> Result<(), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("0.0.0.0:0").await?;
        let origin = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
        let app = install(
            Router::new().route("/token/", axum::routing::any(slash_redirect)),
            &[],
        );
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<Connection>(),
            )
            .await
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let redirect = client
            .post(format!("{origin}/token/?q=a%2Fb"))
            .header(header::HOST, "bad:port")
            .send()
            .await?;
        assert_eq!(redirect.status(), 307);
        assert_eq!(
            redirect.headers()[header::LOCATION],
            format!("{origin}/token?q=a%2Fb")
        );
        for (path, length, status, body) in [
            ("/health%0A/", "0", 404, "Not Found"),
            ("/missing", "1048577", 413, "Request body too large"),
        ] {
            let reply = client
                .post(format!("{origin}{path}"))
                .header(header::CONTENT_LENGTH, length)
                .send()
                .await?;
            assert_eq!(reply.status(), status);
            assert_eq!(
                reply.headers()[header::CONTENT_TYPE],
                "text/plain; charset=utf-8"
            );
            assert_eq!(
                reply.headers()[header::CONTENT_LENGTH],
                body.len().to_string()
            );
            assert_eq!(reply.text().await?, body);
        }
        server.abort();
        Ok(())
    }

    // Responses from uvicorn with Accept: text/html and no session. The
    // decoded path decides both whether a route matches and the login target.
    #[tokio::test]
    async fn admin_and_browser_paths_match_after_decoding() -> Result<(), Box<dyn std::error::Error>>
    {
        use crate::{
            admin_routes, db, settings::Settings, storage::LocalPrivateStorage, units::browser,
        };

        let settings = Settings::from_vars([
            (
                "DATABASE_URL".into(),
                "postgresql://127.0.0.1:1/test".into(),
            ),
            (
                "ADMIN_DATABASE_URL".into(),
                "postgresql://127.0.0.1:1/test".into(),
            ),
            ("STORAGE_LOCAL_DIR".into(), ".".into()),
        ])?;
        let pool = db::server_pool(&settings.database_url)?;
        let browser = browser::router(browser::BrowserState {
            pool: pool.clone(),
            storage: LocalPrivateStorage::new(&settings.storage_local_dir)?,
            token_secret: settings.token_secret.clone(),
            session_cookie_name: settings.session_cookie_name.clone(),
        });
        let app = install(
            browser.merge(admin_routes::router(pool, settings.into())?),
            &[],
        );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;

        for (path, status, location, allow) in [
            (
                "/%61dmin/employees",
                302,
                Some("/login?next=/admin/employees"),
                None,
            ),
            (
                "/%70ayslips/2026-11",
                302,
                Some("/login?next=/payslips/2026-11"),
                None,
            ),
            (
                "/leave/x%2Fdocument",
                302,
                Some("/login?next=/leave/x/document"),
                None,
            ),
            (
                "/payslips/a%252Fb",
                302,
                Some("/login?next=/payslips/a%252Fb"),
                None,
            ),
            (
                "/payslips/a%3Fb%23c%5Cd/",
                307,
                Some("http://app.test/payslips/a%3Fb%23c%5Cd?t=a%2Fb"),
                None,
            ),
            ("/admin/employees/a%2Fstatus", 405, None, Some("POST")),
            ("/admin/employees//status", 404, None, None),
            ("/leave/a%2Fb/document", 404, None, None),
            ("/payslips/2026-11%0A/", 404, None, None),
        ] {
            let response = client
                .get(format!("{origin}{path}?t=a%2Fb"))
                .header(header::HOST, "app.test")
                .header(header::ACCEPT, "text/html")
                .send()
                .await?;
            assert_eq!(response.status(), status, "{path}");
            for (name, expected) in [(header::LOCATION, location), (header::ALLOW, allow)] {
                assert_eq!(
                    response
                        .headers()
                        .get(name)
                        .map(|v| v.to_str())
                        .transpose()?,
                    expected,
                    "{path}"
                );
            }
        }
        // Uvicorn 0.56 replaces each invalid byte with U+FFFD. Quoting the
        // result would take more than 65,534 bytes and lose the rewrite.
        let id = "%FF".repeat(7300);
        for (path, status, allow) in [
            (format!("/admin/employees/{id}%2Fb/status"), 404, None),
            (format!("/%61dmin/employees/{id}/status"), 405, Some("POST")),
        ] {
            let response = client.get(format!("{origin}{path}")).send().await?;
            assert_eq!(response.status(), status);
            assert_eq!(
                response
                    .headers()
                    .get(header::ALLOW)
                    .map(|v| v.to_str())
                    .transpose()?,
                allow
            );
        }
        // Parameters must be valid before either a 405 or a 307 can win.
        for (method, path, status, location) in [
            (
                reqwest::Method::GET,
                "/admin/employees/a%2Fb/status",
                404,
                None,
            ),
            (
                reqwest::Method::POST,
                "/admin/leave-requests/a%2Fb/decide/",
                404,
                None,
            ),
            (
                reqwest::Method::POST,
                "/admin/employees/%41/status/",
                307,
                Some("http://app.test/admin/employees/A/status"),
            ),
        ] {
            let reply = client
                .request(method, format!("{origin}{path}"))
                .header(header::HOST, "app.test")
                .send()
                .await?;
            assert_eq!(reply.status(), status, "{path}");
            assert!(!reply.headers().contains_key(header::ALLOW));
            if let Some(location) = location {
                assert_eq!(reply.headers()[header::LOCATION], location);
            } else {
                assert!(!reply.headers().contains_key(header::LOCATION));
                assert_eq!(reply.text().await?, "Not Found");
            }
        }
        let reply = client
            .post(format!("{origin}/%70ayslips/2026-11"))
            .send()
            .await?;
        assert_eq!(reply.status(), 405);
        assert_eq!(reply.headers()[header::ALLOW], "GET, HEAD");
        assert_eq!(reply.text().await?, "Method Not Allowed");
        server.abort();
        Ok(())
    }

    // Starlette URL(scope) and RedirectResponse with the same scope values.
    #[tokio::test]
    async fn redirects_use_the_accepted_socket_for_invalid_or_missing_host()
    -> Result<(), Box<dyn std::error::Error>> {
        for (scheme, local, host, authority) in [
            ("http", "127.0.0.1:8081", None, "127.0.0.1:8081"),
            ("http", "127.0.0.1:80", Some("bad:port"), "127.0.0.1"),
            ("https", "[::1]:443", Some("bad:65536"), "[::1]"),
            ("https", "[::1]:8443", Some("@foo"), "[::1]:8443"),
            ("http", "127.0.0.1:80", Some("foo:0080"), "foo:0080"),
            ("https", "[::1]:9443", Some("[xyz]"), "[::1]:9443"),
        ] {
            for path in ["/token", "/mcp/employee", "/health"] {
                let mut req = Request::new(axum::body::Body::empty());
                *req.uri_mut() = format!("{path}/?q=a%2Fb").parse()?;
                req.extensions_mut().insert(ConnectInfo(Connection {
                    peer: "127.0.0.1:1234".parse()?,
                    local: Some(local.parse()?),
                }));
                req.headers_mut()
                    .insert("x-forwarded-proto", scheme.parse()?);
                if let Some(host) = host {
                    req.headers_mut().insert(header::HOST, host.parse()?);
                }
                let req = prepare(State(Arc::from(["127.0.0.1".parse()?])), req)
                    .await
                    .map_err(|_| "prepare")?;
                let response = slash_redirect(req).await;
                assert_eq!(response.status(), 307);
                assert_eq!(
                    response.headers()[header::LOCATION],
                    format!("{scheme}://{authority}{path}?q=a%2Fb")
                );
            }
        }
        Ok(())
    }
}
