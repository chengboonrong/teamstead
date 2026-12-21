use super::*;

#[derive(sqlx::FromRow)]
pub(super) struct Client {
    pub client_id: String,
    pub client_name: Option<String>,
    pub redirect_uris: Vec<String>,
    token_endpoint_auth_method: String,
    client_secret_hash: Option<String>,
    metadata: Value,
}

pub(super) struct Registration {
    pub name: Option<String>,
    pub redirects: Vec<String>,
    pub grants: Vec<String>,
    pub method: String,
    pub metadata: String,
}

fn unhashable(v: &Decoded) -> bool {
    v.items().is_some() || v.elements().is_some()
}

impl Registration {
    fn parse(doc: &Decoded, cimd: Option<&str>) -> Result<Self> {
        if let Some(id) = cimd
            && string(doc.get("client_id"))?.as_deref() != Some(id)
        {
            return Err(invalid_client(
                "CIMD metadata client_id does not match the document URL.",
            ));
        }
        let remote = cimd.is_some();
        let raw = doc.get("redirect_uris");
        let mut redirects = vec![];
        if let Some(uris) = raw.as_ref().and_then(Decoded::elements) {
            for item in uris {
                let uri = string(Some(item))?.unwrap_or_default();
                urls::validate_redirect(&uri)?;
                redirects.push(uri);
            }
        }
        if redirects.is_empty() {
            return Err(if remote {
                invalid_client("CIMD metadata must contain a non-empty redirect_uris list.")
            } else {
                bad(
                    "invalid_redirect_uri",
                    "redirect_uris must be a non-empty list of URLs.",
                )
            });
        }
        let method = match doc.get("token_endpoint_auth_method") {
            None => "none".to_string(),
            Some(v) if unhashable(&v) => return Err(Internal),
            Some(v) => pyjson::value_str(&v, JSON_DEPTH).map_err(|_| Internal)?,
        };
        if remote {
            if !matches!(method.as_str(), "none" | "private_key_jwt") {
                return Err(invalid_client(
                    "CIMD clients must use token_endpoint_auth_method 'none' or 'private_key_jwt'.",
                ));
            }
            if method == "private_key_jwt"
                && !string(doc.get("jwks_uri"))?.is_some_and(|s| s.starts_with("https://"))
            {
                return Err(invalid_client(
                    "CIMD private_key_jwt clients must provide an https jwks_uri.",
                ));
            }
        } else if !AUTH_METHODS.contains(&method.as_str()) {
            return Err(bad(
                "invalid_client_metadata",
                format!("Unsupported token_endpoint_auth_method: {method}"),
            ));
        }
        let mut grants = GRANTS.map(String::from).to_vec();
        if let Some(raw) = doc.get("grant_types") {
            let mut values = Vec::new();
            if let Some(items) = raw.elements() {
                for item in items {
                    if unhashable(&item) {
                        return Err(Internal);
                    }
                    values.push(string(Some(item))?.unwrap_or_default());
                }
            }
            if raw.elements().is_some()
                && (remote || !values.is_empty())
                && values.iter().all(|s| GRANTS.contains(&s.as_str()))
            {
                grants = values;
            } else if !remote {
                return Err(bad(
                    "invalid_client_metadata",
                    "grant_types must be a subset of ['authorization_code', 'refresh_token'].",
                ));
            }
        }
        if !remote
            && let Some(v) = doc.get("response_types")
            && pyjson::dumps(&v, JSON_DEPTH).as_deref() != Ok(r#"["code"]"#)
        {
            return Err(bad(
                "invalid_client_metadata",
                "Only response_types=['code'] is supported.",
            ));
        }
        let raw_name = doc.get("client_name");
        let name = string(raw_name.clone())?;
        if !remote && name.is_none() && raw_name.is_some_and(|n| !n.is_null()) {
            return Err(bad(
                "invalid_client_metadata",
                "client_name must be a string.",
            ));
        }
        let mut fields = vec![];
        if remote {
            for key in [
                "jwks_uri",
                "token_endpoint_auth_signing_alg",
                "token_endpoint_auth_methods_supported",
                "application_type",
            ] {
                if let Some(v) = doc.get(key) {
                    fields.push(format!(
                        "\"{key}\": {}",
                        pyjson::dumps(&v, JSON_DEPTH).map_err(|_| Internal)?
                    ));
                }
            }
        }
        Ok(Self {
            name,
            redirects,
            grants,
            method,
            metadata: format!("{{{}}}", fields.join(", ")),
        })
    }
}

impl Settings {
    pub(super) fn approval(&self, id: &str) -> Result<Option<&crate::settings::OAuthClient>> {
        self.oauth_clients
            .as_ref()
            .map(|registry| {
                registry
                    .get(id)
                    .ok_or_else(|| invalid_client("Client is not approved."))
            })
            .transpose()
    }

    pub(super) fn check_redirects(&self, id: &str, uris: &[String]) -> Result<()> {
        if let Some(client) = self.approval(id)?
            && (uris.is_empty() || uris.iter().any(|uri| !client.redirect_uris.contains(uri)))
        {
            return Err(invalid_client("Client callback is not approved."));
        }
        Ok(())
    }

    // Bind production credentials to this approval, including on refresh where
    // the grant carries no redirect URI. Reject credentials from before B5.
    pub(super) fn grant_hash(&self, id: &str, token: &str) -> Result<String> {
        let Some(client) = self.approval(id)? else {
            return Ok(hash(token));
        };
        Ok(hash(
            &serde_json::to_string(&(
                "production-consent",
                id,
                &client.name,
                &client.redirect_uris,
                token,
            ))
            .map_err(|_| Internal)?,
        ))
    }
}

pub(super) async fn fetch_metadata(
    settings: &Settings,
    id: &str,
    send: impl AsyncFnOnce(reqwest::RequestBuilder) -> Result<(u16, Vec<u8>)>,
) -> Result<Registration> {
    settings.approval(id)?;
    let url = urls::public_url(id).await?;
    let failed = || {
        bad(
            "invalid_client",
            "Failed to fetch client metadata document.",
        )
    };
    let request = oidc::http(3)
        .map_err(|_| failed())?
        .get(url)
        .header("Accept", "application/json");
    let (status, bytes) = send(request).await.map_err(|_| failed())?;
    if status != 200 {
        return Err(bad(
            "invalid_client",
            format!("Client metadata document returned HTTP {status}."),
        ));
    }
    if bytes.len() > 65536 {
        return Err(bad(
            "invalid_client",
            "Client metadata document exceeds size limit.",
        ));
    }
    let doc = pyjson::loads(&bytes, JSON_DEPTH).map_err(|err| {
        if err == pyjson::DecodeError::Recursion {
            return Internal;
        }
        bad(
            "invalid_client",
            "Client metadata document is not valid JSON.",
        )
    })?;
    if doc.items().is_none() {
        return Err(bad(
            "invalid_client",
            "Client metadata document must be a JSON object.",
        ));
    }
    let registration = Registration::parse(&doc, Some(id))?;
    settings.check_redirects(id, &registration.redirects)?;
    Ok(registration)
}

impl Service {
    pub async fn register(&self, doc: &Decoded, ip: Option<&str>) -> Result<Value> {
        if self.settings.oauth_clients.is_some() {
            return Err(denied("Dynamic registration is disabled."));
        }
        let r = Registration::parse(doc, None)?;
        let id = random::<24>("dcr_")?;
        let secret = (r.method != "none")
            .then(|| random::<32>("cs_"))
            .transpose()?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO oauth_clients
            (client_id, client_name, redirect_uris, grant_types, response_types,
             token_endpoint_auth_method, client_secret_hash, registration_type, metadata)
             VALUES ($1,$2,$3,$4,ARRAY['code'],$5,$6,'DCR','{}'::jsonb)",
        )
        .bind(&id)
        .bind(&r.name)
        .bind(&r.redirects)
        .bind(&r.grants)
        .bind(&r.method)
        .bind(secret.as_deref().map(hash))
        .execute(&mut *tx)
        .await?;
        transaction_audit(
            &mut tx,
            "SYSTEM",
            "oauth_register",
            (None, None),
            ip,
            Some(&id),
            "OK",
        )
        .await?;
        tx.commit().await?;
        let mut response = json!({
            "client_id": id,
            "client_id_issued_at": now().timestamp(),
            "client_name": r.name,
            "redirect_uris": r.redirects,
            "grant_types": r.grants,
            "response_types": ["code"],
            "token_endpoint_auth_method": r.method
        });
        if let Some(secret) = secret {
            response["client_secret"] = json!(secret);
            response["client_secret_expires_at"] = json!(0);
        }
        Ok(response)
    }

    pub(super) async fn resolve(&self, id: &str) -> Result<Client> {
        if strip(id).is_empty() {
            return Err(invalid_client("client_id is required."));
        }
        self.settings.approval(id)?;
        if let Some(client) =
            sqlx::query_as::<_, Client>("SELECT * FROM oauth_clients WHERE client_id=$1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?
        {
            self.settings.check_redirects(id, &client.redirect_uris)?;
            return Ok(client);
        }
        if !urls::cimd_id(id)? {
            return Err(invalid_client("Unknown client_id."));
        }
        let r = fetch_metadata(&self.settings, id, oidc::send).await?;
        Ok(sqlx::query_as(
            "INSERT INTO oauth_clients
            (client_id, client_name, redirect_uris, grant_types, response_types,
             token_endpoint_auth_method, client_secret_hash, registration_type, metadata)
            VALUES ($1,$2,$3,$4,ARRAY['code'],$5,NULL,'CIMD',$6::jsonb)
            ON CONFLICT (client_id) DO UPDATE SET client_name=EXCLUDED.client_name,
             redirect_uris=EXCLUDED.redirect_uris, grant_types=EXCLUDED.grant_types,
             token_endpoint_auth_method=EXCLUDED.token_endpoint_auth_method,
             metadata=EXCLUDED.metadata, updated_at=now() RETURNING *",
        )
        .bind(id)
        .bind(r.name)
        .bind(r.redirects)
        .bind(r.grants)
        .bind(r.method)
        .bind(r.metadata)
        .fetch_one(&self.pool)
        .await?)
    }

    pub(super) async fn authenticate_client(&self, form: &Pairs) -> Result<String> {
        let assertion = form.get("client_assertion").filter(|s| {
            !s.is_empty()
                && form.get("client_assertion_type")
                    == Some("urn:ietf:params:oauth:client-assertion-type:jwt-bearer")
        });
        let mut id = form.get("client_id").unwrap_or("").to_owned();
        // The unsigned sub can only select a client, never authenticate it.
        if id.is_empty()
            && let Some(token) = assertion
            && let Some(sub) = oidc::assertion_subject(token)
        {
            id = strip(&sub).into();
        }
        let client = self.resolve(&id).await?;
        match client.token_endpoint_auth_method.as_str() {
            "none" => {}
            "private_key_jwt" => {
                if let Some(token) = assertion {
                    oidc::verify_assertion(
                        &self.settings,
                        &id,
                        &client.metadata,
                        token,
                        oidc::send,
                    )
                    .await?;
                } else if !client.metadata["token_endpoint_auth_methods_supported"]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|v| v == "none"))
                {
                    return Err(invalid_client("private_key_jwt client_assertion required."));
                }
            }
            _ => {
                let secret = form.get("client_secret").unwrap_or("");
                if secret.is_empty()
                    || !equal(
                        &hash(secret),
                        client.client_secret_hash.as_deref().unwrap_or(""),
                    )?
                {
                    return Err(invalid_client("Client authentication failed."));
                }
            }
        }
        Ok(client.client_id)
    }
}
