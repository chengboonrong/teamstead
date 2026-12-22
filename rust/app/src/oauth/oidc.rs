use super::*;
use crate::pycompat::numbers::parse_int;
use base64::{
    Engine,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{Algorithm, DecodingKey, crypto, jwk::Jwk};
use reqwest::{Client, RequestBuilder, redirect};
use std::time::{Duration, Instant};

pub(super) fn client(seconds: u64) -> reqwest::ClientBuilder {
    let timeout = Duration::from_secs(seconds);
    Client::builder()
        .redirect(redirect::Policy::none())
        .connect_timeout(timeout)
        .read_timeout(timeout)
}

pub(super) fn http(seconds: u64) -> Result<Client> {
    client(seconds).build().map_err(|_| Internal)
}

/// Whether a body is over 64 KB, the most accepted from a client's host or Google (ADR-157).
pub(super) fn oversized(body: &[u8]) -> bool {
    body.len() > 64 * 1024
}

/// Stops reading once the body is oversized, so that it cannot fill the memory. The caller must
/// refuse an oversized body, because it may be cut off and still parse.
pub(super) async fn send(builder: RequestBuilder) -> Result<(u16, Vec<u8>)> {
    let mut resp = builder.send().await.map_err(|_| Internal)?;
    let mut body = Vec::new();
    while !oversized(&body)
        && let Some(chunk) = resp.chunk().await.map_err(|_| Internal)?
    {
        body.extend_from_slice(&chunk);
    }
    Ok((resp.status().as_u16(), body))
}

fn object(raw: &[u8]) -> Option<Value> {
    let parsed = pyjson::loads(raw, JSON_DEPTH).ok()?;
    let _ = parsed.items()?;
    serde_json::from_str(&pyjson::response(&parsed, JSON_DEPTH).ok()?).ok()
}

fn segment(s: &str) -> Option<Vec<u8>> {
    if s.ends_with('=') {
        URL_SAFE.decode(s).ok()
    } else {
        URL_SAFE_NO_PAD.decode(s).ok()
    }
}

struct Signed<'a> {
    message: &'a str,
    signature: &'a str,
    header: Value,
    claims: Value,
}
impl<'a> Signed<'a> {
    fn parse(raw: &'a str) -> Option<Self> {
        let (message, signature) = raw.rsplit_once('.')?;
        let (header, payload) = message.split_once('.')?;
        let header = object(&segment(header)?)?;
        if header["b64"] == false || header.get("kid").is_some_and(|v| !v.is_string()) {
            return None;
        }
        if let Some(crit) = header.get("crit") {
            let fields = crit.as_array()?;
            if fields.is_empty()
                || fields
                    .iter()
                    .any(|v| v != "b64" || header.get("b64").is_none())
            {
                return None;
            }
        }
        segment(signature)?;
        Some(Self {
            message,
            signature: signature.trim_end_matches('='),
            header,
            claims: object(&segment(payload)?)?,
        })
    }

    // Keep the original signed bytes (including optional padding). PyJWT uses
    // int() for times, also checks iat, and treats exp == now-leeway as expired.
    fn verify(&self, keys: &KeySet, google: bool) -> bool {
        let (alg, leeway) = match self.header["alg"].as_str() {
            Some("RS256") => (Algorithm::RS256, if google { 0 } else { 5 }),
            Some("ES256") if !google => (Algorithm::ES256, 5),
            _ => return false,
        };
        let Some((_, key)) = keys.find(&self.header["kid"]) else {
            return false;
        };
        if key.family() != alg.family()
            || !matches!(
                crypto::verify(self.signature, self.message.as_bytes(), key, alg),
                Ok(true)
            )
        {
            return false;
        }
        let c = &self.claims;
        let ts = now().timestamp();
        c["sub"].is_string()
            && !c["iss"].is_null()
            && !c["aud"].is_null()
            && c.get("jti").is_none_or(Value::is_string)
            && seconds(&c["exp"]).is_some_and(|v| v > ts - leeway)
            && ["iat", "nbf"].iter().all(|k| {
                c.get(k)
                    .is_none_or(|v| seconds(v).is_some_and(|v| v <= ts + leeway))
            })
    }
}

fn seconds(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => Some(n.as_f64()? as i64),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::String(s) => Some(parse_int(s).ok()?.parse::<f64>().ok()? as i64),
        _ => None,
    }
}

pub(super) fn assertion_subject(token: &str) -> Option<String> {
    Some(Signed::parse(token)?.claims["sub"].as_str()?.to_owned())
}

pub(super) struct KeySet {
    fetched: Instant,
    keys: Vec<(String, DecodingKey)>,
}

impl KeySet {
    fn find(&self, kid: &Value) -> Option<&(String, DecodingKey)> {
        self.keys.iter().find(|(id, _)| kid == id)
    }

    /// PyJWKClient: undecodable JSON raises (500); a reply with no usable key is a
    /// verification failure (`None`) and never replaces the cached set. An oversized reply
    /// counts as one with no usable key.
    fn parse(bytes: &[u8]) -> Result<Option<Self>> {
        if oversized(bytes) {
            return Ok(None);
        }
        pyjson::loads(bytes, JSON_DEPTH).map_err(|_| Internal)?;
        let keys: Vec<_> = object(bytes)
            .and_then(|doc| {
                Some(
                    doc["keys"]
                        .as_array()?
                        .iter()
                        .filter_map(|v| {
                            let kid = v["kid"].as_str()?;
                            if kid.is_empty() || (!v["use"].is_null() && v["use"] != "sig") {
                                return None;
                            }
                            match v["kty"].as_str()? {
                                "RSA" => {}
                                "EC" if v["crv"] == "P-256" => {}
                                _ => return None,
                            }
                            let jwk: Jwk = serde_json::from_value(v.clone()).ok()?;
                            Some((kid.into(), DecodingKey::from_jwk(&jwk).ok()?))
                        })
                        .collect(),
                )
            })
            .unwrap_or_default();
        Ok((!keys.is_empty()).then(|| Self {
            fetched: Instant::now(),
            keys,
        }))
    }
}

/// The longest accepted time to an assertion's expiry, in seconds (ADR-158): one hour, and the
/// 5 seconds that `verify` allows for a client with a fast clock.
const ASSERTION_LIFETIME: i64 = 3600 + 5;
/// `verify` accepts an assertion for 5 seconds after its expiry. Remember it for longer.
const EXPIRY_MARGIN: i64 = 60;

/// Accepted client assertions and their expiry times (ADR-158).
#[derive(Default)]
pub(super) struct UsedAssertions(std::collections::HashMap<String, i64>);

impl UsedAssertions {
    /// `message` is the signed text. It identifies an assertion without a `jti`, and unlike an
    /// ECDSA signature it has only one valid form.
    pub(super) fn accept(&mut self, message: &str, exp: i64, now: i64) -> Result<()> {
        if exp > now + ASSERTION_LIFETIME {
            return Err(invalid_client(
                "Client JWT assertion must expire within one hour.",
            ));
        }
        // ponytail: scans all entries. Add an expiry index if thousands are live at once.
        self.0.retain(|_, exp| *exp + EXPIRY_MARGIN > now);
        if self.0.insert(hash(message), exp).is_some() {
            return Err(invalid_client("Client JWT assertion was already used."));
        }
        Ok(())
    }
}

/// Returns the signed text and expiry time of a valid assertion.
pub(super) async fn verify_assertion<'a>(
    settings: &Settings,
    id: &str,
    meta: &Value,
    token: &'a str,
    send: impl AsyncFnOnce(RequestBuilder) -> Result<(u16, Vec<u8>)>,
) -> Result<(&'a str, i64)> {
    let uri = meta["jwks_uri"]
        .as_str()
        .filter(|s| s.starts_with("https://"))
        .ok_or_else(|| invalid_client("Client missing jwks_uri for private_key_jwt."))?;
    let request = urls::public_get(uri, 3).await?;
    let failed = || invalid_client("Client JWT assertion verification failed.");
    let jwt = Signed::parse(token).ok_or_else(failed)?;
    let (status, bytes) = send(request).await.map_err(|_| failed())?;
    // urllib raises only on a status outside 2xx.
    let keys = KeySet::parse(&bytes).ok().flatten();
    if !(200..300).contains(&status) || !keys.is_some_and(|keys| jwt.verify(&keys, false)) {
        return Err(failed());
    }
    let issuer = settings.public_issuer();
    let endpoint = format!("{issuer}/token");
    let aud = &jwt.claims["aud"];
    let audiences = aud
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(aud));
    if jwt.claims["iss"] != id
        || jwt.claims["sub"] != id
        || !audiences
            .iter()
            .filter_map(Value::as_str)
            .any(|s| [issuer, &endpoint].contains(&s.trim_end_matches('/')))
    {
        return Err(invalid_client("Client JWT assertion claims mismatch."));
    }
    Ok((jwt.message, seconds(&jwt.claims["exp"]).ok_or(Internal)?))
}

fn google_error(status: StatusCode, description: &str) -> OAuthError {
    OAuthError::Protocol(
        status,
        if status == StatusCode::SERVICE_UNAVAILABLE {
            "server_error"
        } else {
            "access_denied"
        },
        description.into(),
    )
}

fn unauthorized(description: &str) -> OAuthError {
    google_error(StatusCode::UNAUTHORIZED, description)
}

pub(super) struct GoogleIdentity {
    pub email: String,
    pub issuer: &'static str,
    pub subject: String,
}

impl Service {
    /// Verifies a client assertion and accepts it only once.
    pub(super) async fn accept_assertion(
        &self,
        id: &str,
        meta: &Value,
        token: &str,
        send: impl AsyncFnOnce(RequestBuilder) -> Result<(u16, Vec<u8>)>,
    ) -> Result<()> {
        let (message, exp) = verify_assertion(&self.settings, id, meta, token, send).await?;
        self.used_assertions
            .lock()
            .map_err(|_| Internal)?
            .accept(message, exp, now().timestamp())
    }

    fn callback(&self) -> String {
        format!("{}/oauth/google/callback", self.settings.public_issuer())
    }

    pub(super) fn google_url(&self, state: &str, nonce: &str) -> Result<String> {
        let s = &self.settings;
        if s.google_client_id.is_empty() {
            return Err(google_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Google OIDC is not configured (GOOGLE_CLIENT_ID missing).",
            ));
        }
        let uri = self.callback();
        let mut params = vec![
            ("client_id", s.google_client_id.as_str()),
            ("redirect_uri", &uri),
            ("response_type", "code"),
            ("scope", "openid email"),
            ("state", state),
            ("nonce", nonce),
            ("prompt", "select_account"),
        ];
        if !s.google_workspace_domain.is_empty() {
            params.push(("hd", &s.google_workspace_domain))
        }
        Ok(format!(
            "{}?{}",
            s.google_authorization_endpoint,
            urlencode(&params)
        ))
    }

    pub(super) async fn verify_callback(&self, code: &str, nonce: &str) -> Result<GoogleIdentity> {
        let s = &self.settings;
        if s.google_client_id.is_empty() || s.google_client_secret.is_empty() {
            return Err(google_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Google OIDC credentials are not configured.",
            ));
        }
        let failed = || google_error(StatusCode::BAD_GATEWAY, "Google token exchange failed.");
        let request = http(5)
            .map_err(|_| failed())?
            .post(&s.google_token_endpoint)
            .form(&[
                ("code", code),
                ("client_id", &s.google_client_id),
                ("client_secret", &s.google_client_secret),
                ("redirect_uri", &self.callback()),
                ("grant_type", "authorization_code"),
            ]);
        let (status, bytes) = send(request).await.map_err(|_| failed())?;
        if status != 200 {
            return Err(unauthorized("Google rejected the authorization code."));
        }
        if oversized(&bytes) {
            return Err(failed());
        }
        let data = pyjson::loads(&bytes, JSON_DEPTH).map_err(|_| Internal)?;
        let _ = data.items().ok_or(Internal)?;
        let token = string(data.get("id_token"))?
            .filter(|s| !s.is_empty())
            .ok_or_else(|| unauthorized("Google response missing id_token."))?;
        self.google_email(&token, nonce, send).await
    }

    pub(super) async fn google_email(
        &self,
        token: &str,
        nonce: &str,
        send: impl AsyncFnOnce(RequestBuilder) -> Result<(u16, Vec<u8>)>,
    ) -> Result<GoogleIdentity> {
        let s = &self.settings;
        let failed = || unauthorized("Google ID token verification failed.");
        let jwt = Signed::parse(token).ok_or_else(failed)?;
        let mut cache = self.google_keys.lock().await;
        if cache.as_ref().is_none_or(|set| {
            let age = set.fetched.elapsed().as_secs();
            age > 300 || (age >= 30 && set.find(&jwt.header["kid"]).is_none())
        }) {
            let (status, bytes) = send(http(30).map_err(|_| failed())?.get(&s.google_jwks_uri))
                .await
                .map_err(|_| failed())?;
            // urllib raises only on a status outside 2xx.
            if !(200..300).contains(&status) {
                return Err(failed());
            }
            *cache = Some(KeySet::parse(&bytes)?.ok_or_else(failed)?);
        }
        let claims = &jwt.claims;
        let aud = &claims["aud"];
        let audience_matches = aud == &s.google_client_id
            || aud.as_array().is_some_and(|list| {
                list.iter().all(Value::is_string) && list.iter().any(|v| v == &s.google_client_id)
            });
        if !jwt.verify(cache.as_ref().ok_or(Internal)?, true)
            || !audience_matches
            || claims["email"].is_null()
            || claims["nonce"].is_null()
        {
            return Err(failed());
        }
        drop(cache);
        if !matches!(
            claims["iss"].as_str(),
            Some("https://accounts.google.com" | "accounts.google.com")
        ) {
            return Err(unauthorized("Invalid Google token issuer."));
        }
        if !equal(
            &pyjson::value_str(&claims["nonce"], JSON_DEPTH).map_err(|_| Internal)?,
            nonce,
        )? {
            return Err(unauthorized("Google OIDC nonce mismatch."));
        }
        if claims["email_verified"] != true {
            return Err(denied("Google email is not verified."));
        }
        if !s.google_workspace_domain.is_empty() && claims["hd"] != s.google_workspace_domain {
            return Err(denied(
                "Account does not belong to the required Google Workspace domain.",
            ));
        }
        Ok(GoogleIdentity {
            email: lower(strip(claims["email"].as_str().ok_or_else(failed)?)),
            // Both accepted issuer spellings identify Google's same subject namespace.
            issuer: "https://accounts.google.com",
            subject: claims["sub"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(failed)?
                .to_owned(),
        })
    }
}
