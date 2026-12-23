//! Expected values from generate.py under the reference Python 3.12 install.
use super::*;
use jsonwebtoken::{DecodingKey, Validation, decode};
use serde::Deserialize;
type Test = std::result::Result<(), Box<dyn std::error::Error>>;
#[derive(Deserialize)]
struct Fixtures {
    gate: Vec<(bool, String, bool, bool)>,
    tokens: Vec<(String, Option<String>, Value)>,
    metadata_errors: Vec<(u16, String, usize, Value)>,
    addresses: Vec<(std::net::IpAddr, bool)>,
    cimd: (Value, String, String, Value),
    google: Vec<(String, Value)>,
    assertions: Vec<(String, Value)>,
    jwks: Value,
}
fn fixtures() -> serde_json::Result<Fixtures> {
    serde_json::from_str(include_str!("expected.json"))
}
fn settings() -> std::result::Result<Settings, String> {
    Settings::from_vars(
        [
            ("database_url", "postgresql://127.0.0.1:1/test"),
            ("admin_database_url", "postgresql://127.0.0.1:1/test"),
            (
                "token_secret",
                "test-key-test-key-test-key-test-key-test-key-",
            ),
            ("token_issuer", "https://issuer.test//"),
            ("access_token_ttl_seconds", "927"),
            ("google_client_id", "google-id"),
            ("google_workspace_domain", "work.test"),
            ("google_jwks_uri", "https://keys.test/google"),
        ]
        .map(|(k, v)| (k.into(), v.into())),
    )
}
fn service(s: Settings) -> Service {
    let pool = PgPool::connect_lazy_with(
        sqlx::postgres::PgConnectOptions::new()
            .host("127.0.0.1")
            .port(1),
    );
    Service::new(Arc::new(s), pool)
}
fn outcome<T: serde::Serialize>(result: Result<T>) -> Value {
    match result {
        Ok(v) => json!(v),
        Err(OAuthError::Protocol(status, code, msg)) => json!([status.as_u16(), code, msg]),
        Err(other) => json!(format!("{other:?}")),
    }
}
#[tokio::test]
async fn dev_gate_all_combinations() -> Test {
    for (enabled, client, secure, expected) in fixtures()?.gate {
        let mut s = settings()?;
        s.dev_login_enabled = enabled;
        s.google_client_id = client;
        s.session_cookie_secure = secure;
        assert_eq!(service(s).dev_login(), expected);
    }
    Ok(())
}
#[test]
fn signed_claims_match_python() -> Test {
    for (base, client, expected) in fixtures()?.tokens {
        let mut s = settings()?;
        s.app_base_url = base;
        let params = access::AccessToken::new(&s);
        let issued = DateTime::from_timestamp(1700000000, 700000000).ok_or("invalid fixture")?;
        let token = params
            .issue("emp-é", client.as_deref(), "read write", issued)
            .map_err(|e| format!("{e:?}"))?;
        let mut validation = Validation::new(jsonwebtoken::Algorithm::HS256);
        validation.validate_exp = false;
        validation.set_audience(&[expected["aud"].as_str().ok_or("no audience")?]);
        let actual = decode::<Value>(
            token,
            &DecodingKey::from_secret(s.token_secret.as_bytes())?,
            &validation,
        )?;
        assert_eq!(actual.claims, expected);
    }
    Ok(())
}
#[test]
fn bracketed_host_needs_a_port_or_nothing_after_it() {
    // urlparse raises "Invalid IPv6 URL" (a 500) on text after `]` that is not a port.
    assert!(urls::validate_redirect("http://[::1]x/cb").is_err());
    assert!(urls::validate_redirect("http://[::1]:8080/cb").is_ok());
    assert!(urls::validate_redirect("http://[::1]/cb").is_ok());
}
#[test]
fn backslash_redirect_is_never_loopback() -> Test {
    // Browsers read `\` as `/`, so this URL sends the code to evil.example.
    let uri = "http://evil.example\\@127.0.0.1/cb";
    let registered = ["http://127.0.0.1/cb".to_owned()];
    let matches = |uri| urls::matches_redirect(uri, &registered).map_err(|e| format!("{e:?}"));
    assert!(matches("http://127.0.0.1/cb")?);
    assert!(!matches(uri)?);
    assert!(!urls::matches_redirect(uri, &[uri.to_owned()]).map_err(|e| format!("{e:?}"))?);
    assert!(urls::validate_redirect(uri).is_err());
    Ok(())
}
#[test]
fn loopback_callbacks_get_the_consent_warning() {
    for uri in [
        "http://localhost:53712/callback",
        "http://127.0.0.1/cb",
        "http://[::1]:8080/cb",
        "HTTP://LOCALHOST/cb",
    ] {
        assert!(is_loopback(uri), "{uri}");
    }
    for (uri, shown) in [
        (
            "https://Client.test:8443/cb?next=//other.test",
            "client.test",
        ),
        ("http://localhost@evil.example/cb", "evil.example"),
    ] {
        assert!(!is_loopback(uri), "{uri}");
        assert_eq!(host(uri).ok().as_deref(), Some(shown), "{uri}");
    }
}
#[test]
fn public_address_guard() -> Test {
    for (ip, expected) in fixtures()?.addresses {
        assert_eq!(urls::public(ip), expected, "{ip}")
    }
    Ok(())
}
#[tokio::test]
async fn first_cimd_document_request_and_insert_parameters() -> Test {
    let (doc, url, accept, expected) = fixtures()?.cimd;
    let bytes = serde_json::to_vec(&doc)?;
    let r = clients::fetch_metadata(&settings()?, &url, async |builder| {
        let request = builder.build().map_err(|_| Internal)?;
        assert_eq!(request.url().as_str(), url);
        assert_eq!(request.headers()["accept"], accept);
        Ok((200, bytes))
    })
    .await
    .map_err(|e| format!("{e:?}"))?;
    assert_eq!(
        json!([url, r.name, r.redirects, r.grants, r.method, r.metadata]),
        expected
    );
    Ok(())
}
#[tokio::test]
async fn google_signature_and_claims_with_cached_keys() -> Test {
    let f = fixtures()?;
    let service = service(settings()?);
    let mut keys = Some(serde_json::to_vec(&f.jwks)?);
    for (token, expected) in f.google {
        let actual = service
            .google_email(&token, "nonce", async |builder| {
                let request = builder.build().map_err(|_| Internal)?;
                assert_eq!(request.url().as_str(), service.settings.google_jwks_uri);
                Ok((200, keys.take().ok_or(Internal)?))
            })
            .await;
        assert_eq!(outcome(actual.map(|identity| identity.email)), expected);
    }
    Ok(())
}
#[tokio::test]
async fn client_keys_fetched_per_assertion() -> Test {
    let f = fixtures()?;
    let (doc, id, _, _) = f.cimd;
    let settings = settings()?;
    for (token, expected) in f.assertions {
        let mut fetched = None;
        let bytes = serde_json::to_vec(&f.jwks)?;
        let actual = oidc::verify_assertion(&settings, &id, &doc, &token, async |builder| {
            let request = builder.build().map_err(|_| Internal)?;
            fetched = Some(request.url().to_string());
            Ok((200, bytes))
        })
        .await;
        assert_eq!(json!(fetched), doc["jwks_uri"]);
        assert_eq!(outcome(actual.map(|_| ())), expected);
    }
    Ok(())
}

#[tokio::test]
async fn cimd_document_failures() -> Test {
    let f = fixtures()?;
    for (status, body, len, expected) in f.metadata_errors {
        let mut bytes = body.into_bytes();
        bytes.resize(len, b'x');
        let result =
            clients::fetch_metadata(&settings()?, &f.cimd.1, async |_| Ok((status, bytes))).await;
        assert_eq!(outcome(result.map(|_| ())), expected);
    }
    Ok(())
}

#[tokio::test]
async fn client_assertion_works_once_and_expires_within_an_hour() -> Test {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
    let rng = aws_lc_rs::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref())?;
    // An uncompressed point: 0x04, x, y.
    let (x, y) = pair.public_key().as_ref()[1..].split_at(32);
    let jwks = json!({"keys": [
        {"kty": "EC", "crv": "P-256", "kid": "k", "x": B64.encode(x), "y": B64.encode(y)}
    ]});
    let (doc, id, _, _) = fixtures()?.cimd;
    let service = service(settings()?);
    let sign = |claims: Value| -> std::result::Result<String, aws_lc_rs::error::Unspecified> {
        let header = json!({"alg": "ES256", "kid": "k"}).to_string();
        let message = format!("{}.{}", B64.encode(header), B64.encode(claims.to_string()));
        let signature = pair.sign(&rng, message.as_bytes())?;
        Ok(format!("{message}.{}", B64.encode(signature)))
    };
    let claims = |lifetime: i64| {
        json!({"iss": id, "sub": id, "aud": "https://issuer.test",
            "exp": now().timestamp() + lifetime})
    };
    let accept = async |token: &str| {
        let send = async |_| Ok((200, jwks.to_string().into_bytes()));
        outcome(service.accept_assertion(&id, &doc, token, send).await)
    };
    let used = json!([
        401,
        "invalid_client",
        "Client JWT assertion was already used."
    ]);

    let first = claims(300);
    let token = sign(first.clone())?;
    assert_eq!(accept(&token).await, Value::Null);
    assert_eq!(accept(&token).await, used);
    // Another valid signature on the same text is still the same assertion.
    let resigned = sign(first.clone())?;
    assert_ne!(resigned, token);
    assert_eq!(accept(&resigned).await, used);
    let mut second = first;
    second["jti"] = json!("second");
    assert_eq!(accept(&sign(second)?).await, Value::Null);
    assert_eq!(
        accept(&sign(claims(3700))?).await,
        json!([
            401,
            "invalid_client",
            "Client JWT assertion must expire within one hour."
        ])
    );
    Ok(())
}

#[test]
fn used_assertions_are_kept_until_they_cannot_verify() {
    let mut used = oidc::UsedAssertions::default();
    let mut accept = |message, exp, now| used.accept(message, exp, now).is_ok();
    assert!(accept("a", 1000, 900));
    // Still inside the 5 seconds allowed after the expiry.
    assert!(!accept("a", 1000, 1004));
    // Forgotten later, when `verify` refuses it. The memory is freed.
    assert!(accept("b", 1100, 1060));
    assert!(accept("a", 1000, 1060));
    assert!(accept("hour", 4665, 1060));
    assert!(!accept("longer", 4666, 1060));
}

/// The largest document accepted, in bytes.
const LIMIT: usize = 65536;

/// The document, padded so that it still parses.
fn padded(document: &Value, size: usize) -> Vec<u8> {
    let mut bytes = document.to_string().into_bytes();
    bytes.resize(size, b' ');
    bytes
}

/// Serves a Google token response of the size named in the path.
async fn sized_responses() -> std::io::Result<String> {
    use axum::{Router, extract::Path, routing::any};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let response = any(|Path(size): Path<usize>| async move {
        padded(&json!({"id_token": "not a token"}), size)
    });
    let router = Router::new().route("/{size}", response);
    tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(url)
}

#[tokio::test]
async fn oversized_documents_are_not_read_to_the_end() -> Test {
    let url = sized_responses().await?;
    let read = async |size: usize| {
        let request = oidc::http(5)?.get(format!("{url}/{size}"));
        oidc::send(request).await.map(|(_, body)| body.len())
    };
    assert_eq!(read(LIMIT).await.map_err(|e| format!("{e:?}"))?, LIMIT);
    let cut = read(64 * LIMIT).await.map_err(|e| format!("{e:?}"))?;
    assert!((LIMIT + 1..16 * LIMIT).contains(&cut), "{cut}");
    Ok(())
}

#[tokio::test]
async fn oversized_key_sets_are_refused() -> Test {
    let f = fixtures()?;
    let (doc, id, _, _) = f.cimd;
    let valid = f.assertions.iter().find(|(_, expected)| expected.is_null());
    let (token, _) = valid.ok_or("no valid assertion")?;
    let refused = json!([
        401,
        "invalid_client",
        "Client JWT assertion verification failed."
    ]);
    for (extra, expected) in [(0, Value::Null), (1, refused)] {
        let keys = padded(&f.jwks, LIMIT + extra);
        let send = async |_| Ok((200, keys));
        let actual = oidc::verify_assertion(&settings()?, &id, &doc, token, send).await;
        assert_eq!(outcome(actual.map(|_| ())), expected);
    }
    Ok(())
}

#[tokio::test]
async fn oversized_google_token_responses_are_refused() -> Test {
    let url = sized_responses().await?;
    for (extra, expected) in [
        (
            0,
            json!([401, "access_denied", "Google ID token verification failed."]),
        ),
        (
            1,
            json!([502, "access_denied", "Google token exchange failed."]),
        ),
    ] {
        let mut s = settings()?;
        s.google_client_secret = "secret".into();
        s.google_token_endpoint = format!("{url}/{}", LIMIT + extra);
        let actual = service(s).verify_callback("code", "nonce").await;
        assert_eq!(outcome(actual.map(|identity| identity.email)), expected);
    }
    Ok(())
}

#[test]
fn registry_entry_covers_the_callbacks_of_a_client() -> Test {
    let mut s = settings()?;
    let entry = crate::settings::OAuthClient {
        client_id: "cli".into(),
        name: "CLI".into(),
        redirect_uris: vec!["http://127.0.0.1/cb".into()],
    };
    s.oauth_clients = Some([("cli".into(), entry)].into());
    let covered = |uris: &[&str]| {
        let uris: Vec<_> = uris.iter().map(|uri| uri.to_string()).collect();
        s.check_redirects("cli", &uris).is_ok()
    };
    assert!(covered(&[
        "http://127.0.0.1/cb",
        "http://127.0.0.1:43117/cb"
    ]));
    assert!(!covered(&["http://127.0.0.1/cb", "http://localhost/cb"]));
    assert!(!covered(&[]));
    Ok(())
}

#[tokio::test]
async fn production_rejects_unapproved_metadata_before_fetch() -> Test {
    let mut s = settings()?;
    s.oauth_clients = Some(Default::default());
    let mut fetched = false;
    let result = clients::fetch_metadata(&s, &fixtures()?.cimd.1, async |_| {
        fetched = true;
        Err(Internal)
    })
    .await;
    assert!(matches!(
        result,
        Err(OAuthError::Protocol(
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            _
        ))
    ));
    assert!(!fetched);
    Ok(())
}
