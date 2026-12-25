use crate::{
    pycompat::{numbers::parse_int, text::strip},
    settings::Settings,
};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde_json::Value;

// PyJWT converts each NumericDate using int(). Compare the integer second
// with floor(now), including at both ends of the five-second leeway window.
fn seconds(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        // int() has no bound; saturate as the float branch does, which keeps every comparison.
        Value::String(s) => {
            let digits = parse_int(s).ok()?;
            Some(digits.parse().unwrap_or(if digits.starts_with('-') {
                i64::MIN
            } else {
                i64::MAX
            }))
        }
        _ => None,
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct Subject {
    pub id: String,
    pub generation: i64,
    pub epoch: i64,
    pub family_id: Option<uuid::Uuid>,
}

pub(crate) fn decode_access_token(token: &str, settings: &Settings, now: i64) -> Option<Subject> {
    let key = DecodingKey::from_secret(settings.token_secret.as_bytes()).ok()?;
    let mut validation = Validation::new(Algorithm::HS256);
    // jsonwebtoken requires unsigned numeric exp and has no iat check.
    // Check the required PyJWT claims together below after signature verification.
    validation.required_spec_claims.clear();
    validation.validate_exp = false;
    validation.validate_aud = false;
    // PyJWT's base64url decode takes one stray `=` and rejects two or more.
    let claims = decode::<Value>(token.strip_suffix('=').unwrap_or(token), &key, &validation)
        .ok()?
        .claims;
    let sub = claims["sub"].as_str()?;
    let audience = settings.mcp_resource_url();
    let valid_aud = match &claims["aud"] {
        Value::String(s) => s == &audience,
        Value::Array(a) => a.iter().all(Value::is_string) && a.iter().any(|v| v == &audience),
        _ => false,
    };
    if strip(sub).is_empty()
        || claims["iss"] != settings.public_issuer()
        || !valid_aud
        || claims.get("jti").is_some_and(|v| !v.is_string())
        || seconds(&claims["iat"])? > now + 5
        || seconds(&claims["exp"])? <= now - 5
        || (claims.get("nbf").is_some() && seconds(&claims["nbf"])? > now + 5)
    {
        return None;
    }
    let version = |name| match claims.get(name) {
        None => Some(0),
        Some(value) => value.as_i64(),
    };
    // A token from before B7, or the Python original, has no epoch: epoch 0.
    Some(Subject {
        id: sub.to_owned(),
        generation: version("generation")?,
        epoch: version("epoch")?,
        family_id: match claims.get("family_id") {
            None => None,
            Some(value) => Some(value.as_str()?.parse().ok()?),
        },
    })
}

#[cfg(test)]
#[test]
fn python_tokens() -> Result<(), Box<dyn std::error::Error>> {
    type Cases = (i64, String, String, Vec<(String, Option<String>)>);
    let (now, secret, issuer, cases): Cases = serde_json::from_str(include_str!("tokens.json"))?;
    let settings = Settings::from_vars([
        ("TOKEN_SECRET".into(), secret.into()),
        ("TOKEN_ISSUER".into(), issuer.into()),
    ])?;
    for (i, (token, subject)) in cases.into_iter().enumerate() {
        assert_eq!(
            decode_access_token(&token, &settings, now),
            subject.map(|id| Subject {
                id,
                generation: 0,
                epoch: 0,
                family_id: None
            }),
            "token case {i}"
        );
    }
    Ok(())
}
