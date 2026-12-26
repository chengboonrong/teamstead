use crate::{
    oauth::{
        OAuthError::{Form, Internal},
        session::{browser_session, client_ip, latin1, session_cookie},
        *,
    },
    pycompat::{
        json as pyjson,
        multipart::{self, Item, Limits},
        text::{lower, strip},
        web::{self, Pairs, html_escape},
    },
};
use axum::{
    Router,
    body::Bytes,
    extract::{FromRequest, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{MethodRouter, any, get, post},
};
use base64::{
    Engine, alphabet,
    engine::general_purpose::{GeneralPurpose, PAD},
};
use serde_json::{Value, json};
use std::sync::Arc;

type App = Arc<Service>;

// Any program on the computer can open a loopback port and name an approved client.
const LOCAL_CALLBACK: &str = "\
<p class=\"caution\">This gives access to a program on this computer, and Teamstead cannot check which one.
Choose Allow only if you just started this sign-in yourself.</p>
";
const COMPUTER: &str = r#"<svg viewBox="0 0 24 24" width="24" height="24" aria-hidden="true"><rect x="5" y="5.5" width="14" height="9.5" rx="1.5"/><path d="M2.75 18.5h18.5"/></svg>"#;
const WEB: &str = r#"<svg viewBox="0 0 24 24" width="24" height="24" aria-hidden="true"><circle cx="12" cy="12" r="8.75"/><ellipse cx="12" cy="12" rx="3.75" ry="8.75"/><path d="M3.25 12h17.5"/></svg>"#;

pub fn router<S: Clone + Send + Sync + 'static>(service: Service) -> Router<S> {
    // People open these in a browser. Programs call the others.
    let person = |route: MethodRouter<App>| {
        route.route_layer(axum::middleware::from_fn(crate::browser::error_page))
    };
    let routes = [
        ("/.well-known/oauth-protected-resource", get(protected)),
        (
            "/.well-known/oauth-protected-resource/mcp/employee",
            get(protected),
        ),
        ("/.well-known/oauth-authorization-server", get(metadata)),
        ("/.well-known/openid-configuration", get(metadata)),
        ("/register", post(register)),
        ("/authorize", person(get(authorize))),
        ("/login", person(get(login))),
        ("/dev/login", person(post(dev_login))),
        ("/dev/authorize", person(post(dev_authorize))),
        ("/oauth/google/callback", person(get(callback))),
        ("/oauth/consent", person(post(consent))),
        ("/token", post(token)),
        ("/logout", post(logout)),
        ("/auth/session", get(session_info)),
    ];
    let mut router = Router::new();
    for (path, handler) in routes {
        router = router
            .route(path, handler)
            .route(&format!("{path}/"), any(crate::front_door::slash_redirect));
    }
    router
        .method_not_allowed_fallback(method_error)
        .with_state(Arc::new(service))
}

async fn method_error(request: Request) -> impl IntoResponse {
    let allow = match request.uri().path() {
        "/oauth/consent" | "/token" | "/register" | "/dev/authorize" | "/dev/login" | "/logout" => {
            "POST"
        }
        _ => "GET, HEAD",
    };
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, allow)],
        "Method Not Allowed",
    )
}

fn no_store(response: impl IntoResponse) -> Response {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        response,
    )
        .into_response()
}

fn json_response(status: StatusCode, body: Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        match pyjson::response(&body, JSON_DEPTH) {
            Ok(text) => text,
            Err(_) => return Internal.into_response(),
        },
    )
        .into_response()
}

impl IntoResponse for OAuthError {
    fn into_response(self) -> Response {
        match self {
            OAuthError::Protocol(status, code, msg) => no_store(json_response(
                status,
                json!({"error":code,"error_description":msg}),
            )),
            OAuthError::Limited => crate::quota::limited(),
            Form(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
            Internal => {
                (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
            }
        }
    }
}

fn redirect(status: StatusCode, url: &str) -> Response {
    no_store((status, [(header::LOCATION, web::redirect_location(url))]))
}

fn finish(s: &Service, status: StatusCode, callback: Callback) -> Result<Response> {
    let mut response = redirect(status, &callback.url);
    if let Some(token) = callback.cookie {
        let settings = &s.settings;
        let secure = if settings.session_cookie_secure {
            "; Secure"
        } else {
            ""
        };
        let cookie = format!(
            "{}={token}; HttpOnly; Max-Age={}; Path=/; SameSite=lax{secure}",
            settings.session_cookie_name, settings.browser_session_ttl_seconds
        );
        response
            .headers_mut()
            .insert(header::SET_COOKIE, cookie.parse().map_err(|_| Internal)?);
    }
    Ok(response)
}

async fn metadata(State(s): State<App>) -> Response {
    json_response(StatusCode::OK, s.authorization_server_metadata())
}

async fn protected(State(s): State<App>) -> Response {
    json_response(StatusCode::OK, s.protected_resource_metadata())
}

async fn body(request: Request) -> Result<Bytes> {
    Bytes::from_request(request, &())
        .await
        .map_err(|_| Internal)
}

// Anonymous registration has no client yet. Only charge an account if
// the server can verify an existing browser session.
async fn login_quota(s: &Service, headers: &HeaderMap) -> Result<()> {
    if s.quotas.is_some()
        && let Some(cookie) = session_cookie(headers, &s.settings.session_cookie_name)
        && let Some(id) = session::quota_employee_id(&s.pool, &cookie).await?
    {
        s.check_quota(
            crate::quota::Traffic::Login,
            crate::quota::Identity::Account(id),
        )?;
    }
    Ok(())
}

async fn register(State(s): State<App>, request: Request) -> Result<Response> {
    crate::audit::operation("SYSTEM", "oauth_register");
    let ip = client_ip(&request);
    login_quota(&s, request.headers()).await?;
    let doc = pyjson::loads(&body(request).await?, JSON_DEPTH).map_err(|_| {
        bad(
            "invalid_client_metadata",
            "Request body must be valid JSON.",
        )
    })?;
    if doc.items().is_none() {
        return Err(bad(
            "invalid_client_metadata",
            "Request body must be a JSON object.",
        ));
    }
    let registered = s.register(&doc, ip.as_deref()).await?;
    Ok(no_store(json_response(StatusCode::CREATED, registered)))
}

fn query(raw: Option<&str>) -> Pairs {
    web::query_pairs(raw.unwrap_or("").as_bytes())
}

fn binding_name(s: &Service) -> &'static str {
    if s.settings.session_cookie_secure {
        "__Host-hr_login"
    } else {
        "hr_login"
    }
}

fn google_start(s: &Service, start: GoogleStart) -> Result<Response> {
    let mut response = redirect(StatusCode::FOUND, &start.url);
    if let Some(secret) = start.binding {
        let secure = if s.settings.session_cookie_secure {
            "; Secure"
        } else {
            ""
        };
        let ttl = s
            .settings
            .login_state_ttl_seconds
            .parse::<u64>()
            .map_err(|_| Internal)?
            .min(600);
        let cookie = format!(
            "{}={secret}; HttpOnly; Max-Age={ttl}; Path=/; SameSite=lax{secure}",
            binding_name(s)
        );
        response
            .headers_mut()
            .insert(header::SET_COOKIE, cookie.parse().map_err(|_| Internal)?);
    }
    Ok(response)
}

async fn authorize(State(s): State<App>, request: Request) -> Result<Response> {
    crate::audit::operation("WEB_ROUTE", "oauth_authorize_start");
    login_quota(&s, request.headers()).await?;
    match s
        .authorize(
            &query(request.uri().query()),
            client_ip(&request).as_deref(),
        )
        .await?
    {
        Start::Google(start) => google_start(&s, start),
        Start::Picker(state, name) => {
            let label = html_escape(
                name.as_deref()
                    .filter(|n| !n.is_empty())
                    .unwrap_or("MCP Client"),
            );
            Ok(no_store(Html(format!(
                include_str!("../oauth/authorize.html"),
                label = label,
                state = html_escape(&state)
            ))))
        }
    }
}

async fn login(State(s): State<App>, request: Request) -> Result<Response> {
    crate::audit::operation("WEB_ROUTE", "browser_login_start");
    let query = query(request.uri().query());
    let next = safe_next(query.get("next").unwrap_or(""));
    if s.dev_login() {
        return Ok(no_store(Html(format!(
            include_str!("../oauth/login.html"),
            next = html_escape(next)
        ))));
    }
    google_start(
        &s,
        s.browser_login(next, client_ip(&request).as_deref())
            .await?,
    )
}

async fn callback(State(s): State<App>, request: Request) -> Result<Response> {
    crate::audit::operation("WEB_ROUTE", "google_oidc_callback");
    let params = query(request.uri().query());
    if params.get("error").is_some_and(|s| !s.is_empty()) {
        return Err(denied("Google sign-in was cancelled or denied."));
    }
    let result = s
        .google_callback(
            params.get("state").unwrap_or(""),
            params.get("code").unwrap_or(""),
            session_cookie(request.headers(), binding_name(&s)).as_deref(),
            client_ip(&request).as_deref(),
        )
        .await?;
    match result {
        GoogleResult::Session(session) => finish(&s, StatusCode::FOUND, session),
        GoogleResult::Consent {
            name,
            email,
            recipient,
            client_id,
            redirect,
            scope,
            csrf,
        } => {
            let host = host(&redirect)?;
            let (icon, destination, caution) = if is_loopback(&redirect) {
                (COMPUTER, "A program on this computer", LOCAL_CALLBACK)
            } else {
                (WEB, host.as_str(), "")
            };
            let page = format!(
                include_str!("../oauth/consent.html"),
                brand = crate::page::brand_name(),
                recipient = html_escape(&recipient),
                icon = icon,
                destination = html_escape(destination),
                redirect = html_escape(&redirect),
                name = html_escape(&name),
                email = html_escape(&email),
                caution = caution,
                client_id = html_escape(&client_id),
                scope = html_escape(&scope),
                csrf = csrf
            );
            Ok(no_store((
                [
                    (
                        header::CONTENT_SECURITY_POLICY,
                        "default-src 'none'; style-src 'self'; img-src 'self'; frame-ancestors 'none'; base-uri 'none'",
                    ),
                    // Keep the browser's Origin on the same-origin consent POST.
                    (header::REFERRER_POLICY, "same-origin"),
                ],
                Html(crate::page::frame("Review HR access", "consent", &page)),
            )))
        }
    }
}

async fn consent(State(s): State<App>, request: Request) -> Result<Response> {
    crate::audit::operation("WEB_ROUTE", "oauth_authorize");
    let binding = session_cookie(request.headers(), binding_name(&s));
    let ip = client_ip(&request);
    let result = s
        .consent(binding.as_deref(), &form(request).await?, ip.as_deref())
        .await?;
    finish(&s, StatusCode::SEE_OTHER, result)
}

async fn dev_login(State(s): State<App>, request: Request) -> Result<Response> {
    crate::audit::operation("WEB_ROUTE", "dev_browser_login");
    dev(s, request, false).await
}

async fn dev_authorize(State(s): State<App>, request: Request) -> Result<Response> {
    crate::audit::operation("WEB_ROUTE", "dev_oauth_authorize");
    dev(s, request, true).await
}

async fn dev(s: App, request: Request, mcp: bool) -> Result<Response> {
    s.require_dev()?;
    let ip = client_ip(&request);
    let data = form(request).await?;
    let result = s.dev_complete(&data, mcp, ip.as_deref()).await?;
    finish(
        &s,
        if mcp {
            StatusCode::FOUND
        } else {
            StatusCode::SEE_OTHER
        },
        result,
    )
}

fn content_type(request: &Request) -> String {
    request
        .headers()
        .get(header::CONTENT_TYPE)
        .map(latin1)
        .map(|v| lower(&v))
        .unwrap_or_default()
}

async fn form(request: Request) -> Result<Pairs> {
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.as_bytes().to_vec());
    let (media_type, _) = multipart::parse_options_header(content_type.as_deref());
    match media_type.as_slice() {
        b"application/x-www-form-urlencoded" => {
            let pairs = web::form_pairs(&body(request).await?);
            if pairs.0.len() > 1000 {
                return Err(Form(
                    "Too many fields. Maximum number of fields is 1000.".into(),
                ));
            }
            Ok(pairs)
        }
        b"multipart/form-data" => {
            let items = multipart::parse(
                content_type.as_deref().unwrap_or_default(),
                &body(request).await?,
                &Limits::default(),
            )
            .map_err(|e| Form(e.0))?;
            let mut pairs = Vec::with_capacity(items.len());
            for (key, item) in items {
                let value = match item {
                    Item::Field(value) => value,
                    // Starlette str(UploadFile) uses its repr. File bytes never
                    // become an employee ID, client secret, or grant type.
                    Item::File(file) => file.repr(),
                };
                pairs.push((key, value));
            }
            Ok(Pairs(pairs))
        }
        _ => Ok(Pairs(Vec::new())),
    }
}

fn basic_auth(headers: &HeaderMap) -> Option<(String, String)> {
    let header = latin1(headers.get(header::AUTHORIZATION)?);
    let raw = strip(&header);
    // oauth_routes.py strips `raw[6:]` (Unicode whitespace too) before decoding.
    if !lower(raw).starts_with("basic ") || !strip(&raw[6..]).is_ascii() {
        return None;
    }
    // binascii.a2b_base64(validate=False) ignores junk and stray padding.
    // Once enough padding completes a quantum, it ignores all remaining bytes.
    const DECODER: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        PAD.with_decode_allow_trailing_bits(true),
    );
    let mut encoded = Vec::new();
    let mut pads = 0;
    for b in strip(&raw[6..]).bytes() {
        if b.is_ascii_alphanumeric() || b"+/".contains(&b) {
            pads = 0;
            encoded.push(b);
        } else if b == b'=' && encoded.len() % 4 >= 2 {
            pads += 1;
            if encoded.len() % 4 + pads == 4 {
                encoded.resize(encoded.len() + pads, b'=');
                break;
            }
        }
    }
    let decoded = String::from_utf8(DECODER.decode(encoded).ok()?).ok()?;
    let (id, secret) = decoded.split_once(':')?;
    Some((web::unquote(id), web::unquote(secret)))
}

async fn token(State(s): State<App>, request: Request) -> Result<Response> {
    crate::audit::operation("SYSTEM", "oauth_token");
    let ip = client_ip(&request);
    let basic = basic_auth(request.headers());
    let mut fields = if content_type(&request).contains("application/json") {
        let doc = pyjson::loads(&body(request).await?, JSON_DEPTH)
            .map_err(|_| bad("invalid_request", "Malformed JSON body."))?;
        let mut fields = Vec::new();
        for k in [
            "grant_type",
            "code",
            "redirect_uri",
            "refresh_token",
            "client_id",
            "client_secret",
            "client_assertion_type",
            "client_assertion",
            "code_verifier",
        ] {
            if let Some(v) = doc.get(k).filter(|v| !v.is_null()) {
                fields.push((
                    k.into(),
                    pyjson::value_str(&v, JSON_DEPTH).map_err(|_| Internal)?,
                ))
            }
        }
        Pairs(fields)
    } else {
        form(request).await?
    };
    if let Some((id, secret)) = basic {
        if !id.is_empty() {
            fields.0.push(("client_id".into(), id))
        }
        fields.0.push(("client_secret".into(), secret));
    }
    Ok(no_store(json_response(
        StatusCode::OK,
        s.token(&fields, ip.as_deref()).await?,
    )))
}

async fn logout(State(s): State<App>, request: Request) -> Result<Response> {
    crate::audit::operation("WEB_ROUTE", "browser_sso_logout");
    let name = &s.settings.session_cookie_name;
    if let Some(token) = session_cookie(request.headers(), name) {
        session::revoke(&s.pool, &token, client_ip(&request).as_deref()).await?;
    }
    let mut response = if crate::browser::wants_html(request.headers().get(header::ACCEPT)) {
        // The start page offers the next sign-in (ADR-161).
        redirect(StatusCode::SEE_OTHER, "/")
    } else {
        no_store(json_response(
            StatusCode::OK,
            json!({"status":"signed_out"}),
        ))
    };
    let expires = chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT");
    let cookie = format!("{name}=\"\"; expires={expires}; Max-Age=0; Path=/; SameSite=lax");
    response
        .headers_mut()
        .insert(header::SET_COOKIE, cookie.parse().map_err(|_| Internal)?);
    Ok(response)
}

async fn session_info(State(s): State<App>, request: Request) -> Result<Response> {
    crate::audit::operation("WEB_ROUTE", "session_info");
    let token =
        session_cookie(request.headers(), &s.settings.session_cookie_name).unwrap_or_default();
    let actor = browser_session(&s.pool, &token, client_ip(&request).as_deref(), false).await?;
    Ok(no_store(match actor {
        Some(a) => json_response(
            StatusCode::OK,
            json!({"employee_id":a.id,"work_email":a.work_email,"full_name":a.full_name,"is_hr_admin":a.is_hr_admin}),
        ),
        None => json_response(
            StatusCode::FORBIDDEN,
            json!({"error":"forbidden","detail":"Access denied."}),
        ),
    }))
}

#[cfg(test)]
#[path = "oauth_consent.rs"]
mod consent_tests;

#[cfg(test)]
#[path = "oauth_grants.rs"]
mod grant_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires the fresh marked database from rust/test-db.sh"]
    async fn production_login_quota_reads_sessions_without_audit_or_updates()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let (pool, _) = crate::db::seeded_test_pools().await?;
        sqlx::raw_sql(
            "INSERT INTO employees(id,work_email,full_name,department,status)
            VALUES ('quota-login','login@example.test','Test','Test','ACTIVE');
          INSERT INTO browser_sessions(session_hash,employee_id,expires_at,revoked_at)
            SELECT encode(sha256(token::bytea),'hex'),'quota-login',
                   now() + CASE WHEN token='expired' THEN '-1 hour' ELSE '1 hour' END::interval,
                   CASE WHEN token='revoked' THEN now() END
              FROM (VALUES ('expired'),('revoked'),('live')) AS sessions(token)",
        )
        .execute(&pool)
        .await?;
        let mut service = Service::new(
            crate::settings::Settings::from_vars([])?.into(),
            pool.clone(),
        );
        service.quotas = Some(crate::quota::Quotas::default());
        let service = Arc::new(service);
        let audit = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_log WHERE action_name='browser_session_gate'",
            )
            .fetch_one(&pool)
        };
        let before = audit().await?;
        for cookie in ["stale", "expired", "revoked", "live"] {
            assert_eq!(
                session::quota_employee_id(&pool, cookie)
                    .await
                    .map_err(|_| "session lookup")?
                    .as_deref(),
                (cookie == "live").then_some("quota-login")
            );
            let mut request = Request::new(axum::body::Body::empty());
            *request.uri_mut() = "/authorize".parse()?;
            request
                .headers_mut()
                .insert(header::COOKIE, format!("hr_session={cookie}").parse()?);
            // Missing client_id still reaches ordinary request validation.
            assert!(matches!(
                authorize(State(service.clone()), request).await,
                Err(OAuthError::Protocol(_, "invalid_client", _))
            ));
        }
        assert_eq!(audit().await?, before);
        let updated: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM browser_sessions
             WHERE employee_id='quota-login' AND last_seen_at <> created_at",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(updated, 0);
        Ok(())
    }

    #[tokio::test]
    async fn secure_login_sets_the_browser_cookie_flags()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let settings = crate::settings::Settings::from_vars([(
            "SESSION_COOKIE_SECURE".into(),
            "true".into(),
        )])?;
        let pool = sqlx::PgPool::connect_lazy("postgresql://127.0.0.1:1/test")?;
        let service = Service::new(Arc::new(settings), pool);
        let response = finish(
            &service,
            StatusCode::FOUND,
            Callback {
                url: "/".into(),
                cookie: Some("test-session".into()),
            },
        )
        .map_err(|_| "login failed")?;
        let cookie = response.headers()[header::SET_COOKIE].to_str()?;
        let parts: Vec<_> = cookie.split("; ").collect();
        for part in [
            "hr_session=test-session",
            "Secure",
            "HttpOnly",
            "SameSite=lax",
        ] {
            assert!(parts.contains(&part), "missing {part}");
        }
        Ok(())
    }

    #[test]
    fn python_basic_auth() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let cases: Vec<(String, Option<(String, String)>)> =
            serde_json::from_str(include_str!("../oauth/tests/basic.json"))?;
        for (header, expected) in cases {
            let mut headers = HeaderMap::new();
            let bytes: Vec<_> = header.chars().map(|c| c as u8).collect();
            headers.insert(
                header::AUTHORIZATION,
                axum::http::HeaderValue::from_bytes(&bytes)?,
            );
            assert_eq!(basic_auth(&headers), expected, "{header}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn multipart_text_and_files() -> std::result::Result<(), Box<dyn std::error::Error>> {
        type Case = (String, Vec<u8>, Vec<(String, String)>);
        let cases: Vec<Case> = serde_json::from_str(include_str!("../oauth/tests/multipart.json"))?;
        for (mime, data, expected) in cases {
            let request = Request::builder()
                .header(header::CONTENT_TYPE, mime)
                .body(axum::body::Body::from(data))?;
            let actual = form(request).await.map_err(|e| format!("{e:?}"))?;
            assert_eq!(actual.0, expected);
        }
        Ok(())
    }

    #[test]
    fn oauth_templates_keep_viewport_landmarks_and_focus_rules() {
        for (name, html) in [
            ("login.html", include_str!("../oauth/login.html")),
            ("authorize.html", include_str!("../oauth/authorize.html")),
        ] {
            for needle in [
                r#"<meta name="viewport" content="width=device-width, initial-scale=1" />"#,
                "<main>",
                "</main>",
                ":focus-visible",
                "overflow-wrap: anywhere;",
                "min-height: 44px;",
            ] {
                assert!(html.contains(needle), "{name} missing {needle}");
            }
        }
        let consent = include_str!("../oauth/consent.html");
        assert!(consent.contains("<main>") && consent.contains("</main>"));
        assert!(consent.contains(r#"aria-hidden="true""#));
    }
}
