use crate::{oauth::Service, settings::Settings};
use axum::{
    Router,
    routing::{get, post},
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

type Test = Result<(), Box<dyn std::error::Error>>;

async fn listen(router: Router) -> std::io::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(url)
}

#[tokio::test]
async fn people_get_pages_where_programs_get_json() -> Test {
    let app = listen(crate::oauth_routes::router(Service::new(
        Settings::from_vars([])?.into(),
        sqlx::PgPool::connect_lazy("postgresql://127.0.0.1:1/test")?,
    )))
    .await?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let refused = http.get(format!("{app}/oauth/google/callback?error=access_denied"));
    let sign_out = http.post(format!("{app}/logout"));
    let token = http.post(format!("{app}/token"));
    let send = async |request: &reqwest::RequestBuilder, accept: &str| {
        let request = request.try_clone().ok_or("request")?;
        let reply = request.header("accept", accept).send().await?;
        let (status, headers) = (reply.status().as_u16(), reply.headers().clone());
        Ok::<_, Box<dyn std::error::Error>>((status, headers, reply.text().await?))
    };

    let (status, headers, body) = send(&refused, "text/html").await?;
    assert_eq!(
        (status, &headers["cache-control"]),
        (403, &"no-store".parse()?)
    );
    assert!(body.contains("<h1>Google sign-in was cancelled or denied.</h1>"));
    let (status, _, body) = send(&refused, "*/*").await?;
    assert_eq!(status, 403);
    assert_eq!(
        body,
        r#"{"error":"access_denied","error_description":"Google sign-in was cancelled or denied."}"#
    );

    let (status, headers, _) = send(&sign_out, "text/html").await?;
    assert_eq!((status, &headers["location"]), (303, &"/".parse()?));
    assert!(headers["set-cookie"].to_str()?.contains("Max-Age=0"));
    let (status, headers, body) = send(&sign_out, "*/*").await?;
    assert_eq!((status, body.as_str()), (200, r#"{"status":"signed_out"}"#));
    assert!(headers["set-cookie"].to_str()?.contains("Max-Age=0"));

    // Programs may name text/html too, as Java's HTTP client does by default.
    let (status, headers, _) = send(&token, "text/html, */*; q=.2").await?;
    assert_eq!(
        (status, &headers["content-type"]),
        (400, &"application/json".parse()?)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires the fresh marked database from rust/test-db.sh"]
async fn google_callback_requires_bound_consent_before_code() -> Test {
    let (db, admin) = crate::db::seeded_test_pools().await?;
    sqlx::query(
        "INSERT INTO oauth_clients(client_id,redirect_uris,registration_type)
                VALUES ('approved-test',ARRAY['https://recipient.test/cb','http://127.0.0.1/cb'],'STATIC'),
                       ('unapproved-test',ARRAY['https://recipient.test/cb'],'DCR')",
    )
    .execute(&db)
    .await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let stub = listen(
        Router::new()
            .route(
                "/token",
                post(move || async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    include_str!("../../../recording/google-token.json")
                }),
            )
            .route(
                "/keys",
                get(|| async { include_str!("../../../recording/google-jwks.json") }),
            ),
    )
    .await?;
    let settings = Settings::from_vars([
        ("APP_PROFILE","production"),
        ("OAUTH_CLIENTS",r#"[{"client_id":"approved-test","name":"Synthetic recipient","redirect_uris":["https://recipient.test/cb","http://127.0.0.1/cb"]}]"#),
        ("APP_BASE_URL","https://hr.example.test"),
        ("SESSION_COOKIE_SECURE","true"),
        ("GOOGLE_CLIENT_ID","recording.apps.googleusercontent.com"),
        ("GOOGLE_CLIENT_SECRET","synthetic"),
        ("GOOGLE_WORKSPACE_DOMAIN","acme.test"),
        ("GOOGLE_TOKEN_ENDPOINT",&format!("{stub}/token")),
        ("GOOGLE_JWKS_URI",&format!("{stub}/keys")),
    ].map(|(k,v)|(k.into(),v.into())))?;
    let app = listen(crate::oauth_routes::router(Service::new(
        settings.clone().into(),
        db.clone(),
    )))
    .await?;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let challenge = "13QMMIJtH9CDpRlj-SUHoYAaIEVxRWBOdnaTwlvDJVY";
    let start = format!(
        "{app}/authorize?client_id=approved-test&redirect_uri=https://recipient.test/cb&response_type=code&code_challenge_method=S256&code_challenge={challenge}&state=client-state&scope=mcp:employee&resource=https://hr.example.test/mcp/employee"
    );
    let codes = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM oauth_authorization_codes WHERE client_id='approved-test'",
        )
        .fetch_one(&db)
    };
    let mut issued: Vec<(&str, String)> = Vec::new();
    let mut previous: Option<(String, String)> = None;
    for flow in [
        "unbound",
        "sso-unbound",
        "sso-unmapped",
        "sso-wrong-subject",
        "sso",
        "deny",
        "suspended",
        "reactivated",
        "switch",
        "allow",
        "any-port",
    ] {
        let allowed = matches!(flow, "allow" | "any-port");
        // The registry lists the loopback callback without a port (ADR-154).
        let uri = if flow == "any-port" {
            "http://127.0.0.1:43117/cb"
        } else {
            "https://recipient.test/cb"
        };
        let response = if flow.starts_with("sso") {
            http.get(format!("{app}/login?next=/admin")).send().await?
        } else {
            http.get(start.replace("https://recipient.test/cb", uri))
                .send()
                .await?
        };
        assert_eq!(response.status(), 302);
        let cookie = response
            .headers()
            .get("set-cookie")
            .ok_or("Google start missing binding cookie")?
            .to_str()?;
        for flag in ["Secure", "SameSite=lax", "HttpOnly"] {
            assert!(cookie.contains(flag));
        }
        let cookie = cookie.split_once(';').ok_or("invalid cookie")?.0;
        let url = reqwest::Url::parse(response.headers()["location"].to_str()?)?;
        let state = url
            .query_pairs()
            .find(|(k, _)| k == "state")
            .ok_or("state")?
            .1;
        // Match the signed Google fixture's nonce while keeping the real random state.
        sqlx::query(
            "UPDATE oauth_login_states SET nonce='rec-nonce-google'
             WHERE state_hash=encode(sha256($1::bytea),'hex')",
        )
        .bind(state.as_bytes())
        .execute(&db)
        .await?;
        let callback = format!("{app}/oauth/google/callback?code=stub&state={state}");
        if flow.ends_with("unbound") {
            assert_eq!(http.get(&callback).send().await?.status(), 403);
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            continue;
        }
        let page = http.get(&callback).header("cookie", cookie).send().await?;
        if flow == "sso-unmapped" {
            assert_eq!(page.status(), 403);
            sqlx::query("INSERT INTO employee_google_identities(employee_id,issuer,subject) VALUES ('emp-alice','https://accounts.google.com','wrong-subject')").execute(&admin).await?;
            continue;
        }
        if flow == "sso-wrong-subject" {
            assert_eq!(page.status(), 403);
            sqlx::query("UPDATE employee_google_identities SET subject='100000000000000000001' WHERE employee_id='emp-alice'").execute(&admin).await?;
            continue;
        }
        if flow == "sso" {
            assert_eq!(page.status(), 302);
            assert_eq!(page.headers()["location"], "/admin");
            assert!(
                page.headers()["set-cookie"]
                    .to_str()?
                    .starts_with("hr_session=")
            );
            continue;
        }
        assert_eq!(page.status(), 200);
        assert_eq!(
            http.get(&callback)
                .header("cookie", cookie)
                .send()
                .await?
                .status(),
            400
        );
        assert_eq!(page.headers()["cache-control"], "no-store");
        assert_eq!(page.headers()["referrer-policy"], "same-origin");
        let html = page.text().await?;
        let local = flow == "any-port";
        let destination = if local {
            "A program on this computer"
        } else {
            "recipient.test"
        };
        for text in [
            "<b>Synthetic recipient</b>".to_owned(),
            format!("<strong>{destination}</strong> <span>{uri}</span>"),
            "<strong>Alice Chong</strong> <span>alice@acme.test</span>".to_owned(),
            "App ID approved-test, scope mcp:employee".to_owned(),
            "Privacy notice".to_owned(),
            ">Deny</button>".to_owned(),
            ">Allow</button>".to_owned(),
        ] {
            assert!(html.contains(&text), "{flow}: {text}");
        }
        assert_eq!(html.contains("cannot check which one"), local, "{flow}");
        assert_eq!(usize::try_from(codes().await?)?, issued.len());
        let csrf = html
            .split_once("name=\"csrf_token\" value=\"")
            .ok_or("missing csrf")?
            .1
            .split('"')
            .next()
            .ok_or("bad csrf")?;
        let consent = |cookie: &str, token: &str, decision: &str| {
            http.post(format!("{app}/oauth/consent"))
                .header("origin", "https://hr.example.test")
                .header("cookie", cookie)
                .form(&[
                    ("csrf_token", token),
                    ("decision", decision),
                    ("redirect_uri", "https://other.test/"),
                ])
                .send()
        };
        assert_eq!(consent(cookie, "wrong", "allow").await?.status(), 403);
        if let Some((old_cookie, old_csrf)) = previous.take() {
            // The second callback replaces the employee's first pending grant.
            assert_eq!(
                consent(&old_cookie, &old_csrf, "allow").await?.status(),
                403
            );
            assert_eq!(codes().await?, 0);
        }
        if flow == "switch" {
            previous = Some((cookie.to_owned(), csrf.to_owned()));
            assert_eq!(
                consent("__Host-hr_login=other", csrf, "allow")
                    .await?
                    .status(),
                403
            );
        } else {
            let decision = if flow == "reactivated" {
                // Even though the email and active status again match, the
                // pending consent predates suspension and must stay invalid.
                for status in ["SUSPENDED", "ACTIVE"] {
                    crate::domain::service::set_employee_status(
                        &db,
                        Some("emp-hr"),
                        "emp-alice",
                        status,
                        "HR_ADMIN",
                        None,
                    )
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                }
                "allow"
            } else if flow == "suspended" {
                sqlx::query("UPDATE employees SET status='SUSPENDED' WHERE id='emp-alice'")
                    .execute(&db)
                    .await?;
                "allow"
            } else if allowed {
                "allow"
            } else {
                flow
            };
            let denials = || {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM audit_log WHERE source='WEB_ROUTE'
                 AND action_name='oauth_authorize' AND outcome='FORBIDDEN'
                 AND actor_employee_id='emp-alice' AND actor_email='alice@acme.test'
                 AND target_record_id='approved-test'",
                )
                .fetch_one(&db)
            };
            let before = denials().await?;
            let result = consent(cookie, csrf, decision).await?;
            assert_eq!(denials().await?, before + i64::from(!allowed), "{flow}");
            if flow == "suspended" {
                sqlx::query("UPDATE employees SET status='ACTIVE' WHERE id='emp-alice'")
                    .execute(&db)
                    .await?;
            }
            if allowed {
                assert_eq!(result.status(), 303);
                let location = result.headers()["location"].to_str()?;
                let code = reqwest::Url::parse(location)?
                    .query_pairs()
                    .find(|(k, _)| k == "code")
                    .ok_or("code")?
                    .1
                    .into_owned();
                assert!(
                    location.starts_with(&format!("{uri}?code="))
                        && location.ends_with("&state=client-state")
                );
                issued.push((uri, code));
            } else if flow == "deny" {
                assert_eq!(result.status(), 303);
                assert_eq!(
                    result.headers()["location"],
                    "https://recipient.test/cb?error=access_denied&state=client-state"
                );
            } else {
                assert_eq!(result.status(), 403);
            }
            assert_eq!(consent(cookie, csrf, "allow").await?.status(), 403);
        }
        assert_eq!(usize::try_from(codes().await?)?, issued.len());
    }
    let grant: (String, String, String, String, String, String) = sqlx::query_as(
        "SELECT employee_id,redirect_uri,resource,scope,code_challenge,code_challenge_method
         FROM oauth_authorization_codes WHERE client_id='approved-test' ORDER BY created_at",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(
        grant,
        (
            "emp-alice".into(),
            "https://recipient.test/cb".into(),
            "https://hr.example.test/mcp/employee".into(),
            "mcp:employee".into(),
            challenge.into(),
            "S256".into()
        )
    );
    assert_eq!(
        http.post(format!("{app}/register"))
            .body(r#"{"redirect_uris":["https://recipient.test/cb"]}"#)
            .send()
            .await?
            .status(),
        403
    );
    for id in ["unapproved-test", "https://unapproved.invalid/doc"] {
        assert_eq!(
            http.get(start.replace("approved-test", id))
                .send()
                .await?
                .status(),
            401
        );
    }
    assert_eq!(
        http.get(start.replace("/cb&", "/cb/other&"))
            .send()
            .await?
            .status(),
        400
    );
    let exchange = |uri: &str, code: &str| {
        http.post(format!("{app}/token"))
            .form(&[
                ("client_id", "approved-test"),
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", uri),
                (
                    "code_verifier",
                    "rec-verifier-0123456789-abcdefghijklmnopqrstuvwxyz",
                ),
            ])
            .send()
    };
    let [(https, code), (loopback, loopback_code)] = issued.as_slice() else {
        return Err("expected one code per allowed flow".into());
    };
    // The exchange must repeat the port that authorization used.
    let other_port = exchange("http://127.0.0.1:43118/cb", loopback_code).await?;
    assert_eq!(other_port.status(), 400);
    assert_eq!(exchange(loopback, loopback_code).await?.status(), 200);
    let exchanged = exchange(https, code).await?;
    assert_eq!(exchanged.status(), 200);
    let tokens: serde_json::Value = serde_json::from_str(&exchanged.text().await?)?;
    let refresh = tokens["refresh_token"].as_str().ok_or("refresh")?;
    let renew = |base: &str| {
        http.post(format!("{base}/token"))
            .form(&[
                ("client_id", "approved-test"),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
            ])
            .send()
    };
    // The cached client remains approved but the recipient has changed.
    let mut changed = settings;
    let registry = changed.oauth_clients.as_mut().ok_or("production")?;
    registry.get_mut("approved-test").ok_or("client")?.name = "Different recipient".into();
    let other = listen(crate::oauth_routes::router(Service::new(
        changed.into(),
        db.clone(),
    )))
    .await?;
    assert_eq!(renew(&other).await?.status(), 400);
    assert_eq!(renew(&app).await?.status(), 200);
    Ok(())
}
