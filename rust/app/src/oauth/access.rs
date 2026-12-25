//! Shared access-token parameters for signing and the MCP bearer gate.
use super::*;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};

pub struct AccessToken<'a> {
    pub issuer: &'a str,
    pub audience: String,
    pub secret: &'a [u8],
    pub algorithm: Algorithm,
    ttl: &'a Integer,
    pub generation: i64,
    pub family_id: Option<uuid::Uuid>,
    /// B7 (ADR-132): the consent epoch at minting; a later revocation refuses the token.
    pub epoch: i64,
}
impl<'a> AccessToken<'a> {
    pub fn new(settings: &'a Settings) -> Self {
        Self {
            issuer: settings.public_issuer(),
            audience: settings.mcp_resource_url(),
            secret: settings.token_secret.as_bytes(),
            algorithm: Algorithm::HS256,
            generation: 0,
            family_id: None,
            epoch: 0,
            ttl: &settings.access_token_ttl_seconds,
        }
    }

    pub fn issue(
        &self,
        employee: &str,
        client: Option<&str>,
        scope: &str,
        issued: DateTime<Utc>,
    ) -> Result<String> {
        let mut claims = json!({
            "sub": employee,
            "iss": self.issuer,
            "aud": self.audience,
            "scope": scope,
            "iat": issued.timestamp_micros() / 1_000_000,
            "exp": expiry(issued,self.ttl)?.timestamp_micros() / 1_000_000
        });
        if self.generation != 0 {
            claims["generation"] = json!(self.generation);
        }
        if self.epoch != 0 {
            claims["epoch"] = json!(self.epoch);
        }
        if let Some(family) = self.family_id {
            claims["family_id"] = json!(family);
        }
        if let Some(id) = client {
            claims["client_id"] = json!(id);
        }
        let key = EncodingKey::from_secret(self.secret).map_err(|_| Internal)?;
        encode(&Header::new(self.algorithm), &claims, &key).map_err(|_| Internal)
    }
}
