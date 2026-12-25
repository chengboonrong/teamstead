//! Process environment only (ADR-012). Conversion to bounded integers belongs
//! at the point of use, e.g. when binding a TCP port, not during validation.
use std::{collections::HashMap, env, ffi::OsString, fmt, str::FromStr};

pub const DEFAULT_TOKEN_SECRET: &str = "dev-only-secret-change-in-production-32bytes!";
pub const DEFAULT_ADMIN_URL: &str =
    "postgresql://hr_admin:hr_admin_dev_password@localhost:5439/hr_leave";
/// The embedded MCP texts name this zone (`mcp::in_zone`).
pub const DEFAULT_TIME_ZONE: &str = "Asia/Kuala_Lumpur";

#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize))]
pub struct Integer(String);

impl Integer {
    pub fn parse<T: FromStr>(&self) -> Result<T, T::Err> {
        self.0.parse()
    }
}

impl fmt::Display for Integer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub(crate) fn integer(raw: &str) -> Option<Integer> {
    let text = raw.trim();
    let negative = text.starts_with('-');
    let mut digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if let Some((whole, fraction)) = digits.split_once('.') {
        if fraction.is_empty() || !fraction.bytes().all(|b| b == b'0') {
            return None;
        }
        digits = whole;
    }
    if !digits.starts_with(|c: char| c.is_ascii_digit()) || digits.ends_with('_') {
        return None;
    }
    // pydantic-core removes leading zeros (and their separators) before
    // validating the remaining underscores. Thus 0__1 passes, 1__2 fails.
    digits = digits.trim_start_matches(['0', '_']);
    if digits.is_empty() {
        return Some(Integer("0".into()));
    }
    if digits.contains("__") {
        return None;
    }
    let cleaned = digits.replace('_', "");
    // The cleaned text goes through the JSON integer parser a second time.
    let unsigned = cleaned.strip_prefix('-').unwrap_or(&cleaned);
    if unsigned.is_empty()
        || unsigned.len() > 4300
        || !unsigned.bytes().all(|b| b.is_ascii_digit())
        || (unsigned.starts_with('0') && unsigned.len() > 1)
        || (negative && cleaned.starts_with('-'))
    {
        return None;
    }
    Some(Integer(if unsigned == "0" {
        "0".into()
    } else if negative {
        format!("-{cleaned}")
    } else {
        cleaned
    }))
}

pub(crate) fn boolean(raw: &str) -> Option<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "1" | "t" | "y" | "on" | "yes" | "true" => Some(true),
        "0" | "f" | "n" | "no" | "off" | "false" => Some(false),
        _ => None,
    }
}

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthClient {
    pub client_id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
}

impl OAuthClient {
    /// Whether this entry lists the callback. A loopback callback listed without a
    /// port covers every port, because native apps pick a free one (RFC 8252, 7.3).
    pub fn approves(&self, uri: &str) -> bool {
        let listed = |uri: &str| self.redirect_uris.iter().any(|u| u == uri);
        listed(uri)
            || reqwest::Url::parse(uri).is_ok_and(|mut url| {
                // Only the port may differ, so refuse a URI that the parser rewrote.
                loopback(&url)
                    && url.as_str() == uri
                    && url.set_port(None).is_ok()
                    && listed(url.as_str())
            })
    }
}

fn loopback(url: &reqwest::Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

fn oauth_clients(raw: &str) -> Option<HashMap<String, OAuthClient>> {
    let clients: Vec<OAuthClient> = serde_json::from_str(raw).ok()?;
    let mut registry = HashMap::new();
    for mut client in clients {
        let id = &client.client_id;
        if id.is_empty()
            || id.len() > 255
            || !id.bytes().all(|b| b.is_ascii_graphic() && b != b'*')
            || client.name.trim().is_empty()
            || client.name.chars().any(char::is_control)
            || client.redirect_uris.is_empty()
        {
            return None;
        }
        for uri in &client.redirect_uris {
            let url = reqwest::Url::parse(uri).ok()?;
            if !(url.scheme() == "https" || loopback(&url))
                || uri.contains('*')
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
                || url.as_str() != uri
            {
                return None;
            }
        }
        client.redirect_uris.sort();
        if registry.insert(id.clone(), client).is_some() {
            return None;
        }
    }
    (!registry.is_empty()).then_some(registry)
}

/// The shape of an IANA time zone name. The MCP texts are JSON, and no character
/// allowed here needs escaping.
fn time_zone(name: &str) -> bool {
    name == "UTC"
        || name.contains('/')
            && name.split('/').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"+-_".contains(&b))
            })
}

/// `#1c654a`, or without the `#`, which starts a comment in some environment files.
fn color(text: &str) -> Option<[u8; 3]> {
    let hex = text.strip_prefix('#').unwrap_or(text);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

#[derive(Clone)]
#[cfg_attr(test, derive(serde::Serialize))]
pub struct Settings {
    pub database_url: String,
    pub admin_database_url: String,
    pub token_secret: String,
    pub token_issuer: String,
    pub token_audience: String,
    pub access_token_ttl_seconds: Integer,
    pub refresh_token_ttl_seconds: Integer,
    pub auth_code_ttl_seconds: Integer,
    pub login_state_ttl_seconds: Integer,
    pub browser_session_ttl_seconds: Integer,
    pub session_cookie_name: String,
    pub session_cookie_secure: bool,
    pub dev_login_enabled: bool,
    pub google_client_id: String,
    pub google_client_secret: String,
    pub google_workspace_domain: String,
    pub google_authorization_endpoint: String,
    pub google_token_endpoint: String,
    pub google_jwks_uri: String,
    pub google_directory_service_account_json: String,
    pub google_directory_delegated_admin: String,
    pub google_directory_users_url: String,
    pub directory_reconcile_interval_seconds: Integer,
    pub smtp_host: String,
    pub smtp_port: Integer,
    pub smtp_username: String,
    pub smtp_password: String,
    pub smtp_use_tls: bool,
    pub smtp_from_email: String,
    pub app_base_url: String,
    pub storage_local_dir: String,
    #[cfg_attr(test, serde(skip))]
    pub oauth_clients: Option<HashMap<String, OAuthClient>>,
    #[cfg_attr(test, serde(skip))]
    pub trusted_ingress_ips: Vec<std::net::IpAddr>,
    #[cfg_attr(test, serde(skip))]
    pub time_zone: String,
    #[cfg_attr(test, serde(skip))]
    pub company_name: String,
    #[cfg_attr(test, serde(skip))]
    pub company_color: Option<[u8; 3]>,
    /// The path of a PNG or SVG file, or nothing.
    #[cfg_attr(test, serde(skip))]
    pub company_logo: String,
    pub host: String,
    pub port: Integer,
}

impl Settings {
    pub fn from_env() -> Result<Self, String> {
        Self::from_vars(env::vars_os())
    }

    pub(crate) fn from_vars(
        vars: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Result<Self, String> {
        let vars: HashMap<_, _> = vars
            .into_iter()
            .filter_map(|(k, v)| Some((k.into_string().ok()?.to_lowercase(), v)))
            .collect();
        let value = |name: &str, default: &'static str| match vars.get(name) {
            Some(raw) => raw
                .to_str()
                .ok_or_else(|| format!("invalid UTF-8 in {name}")),
            None => Ok(default),
        };
        let int = |name: &str, default| {
            integer(value(name, default)?).ok_or_else(|| format!("invalid integer for {name}"))
        };
        let flag = |name: &str, default| {
            boolean(value(name, default)?).ok_or_else(|| format!("invalid boolean for {name}"))
        };
        Ok(Self {
            oauth_clients: if value("app_profile", "")? == "production"
                && vars.contains_key("oauth_clients")
            {
                Some(
                    oauth_clients(value("oauth_clients", "")?)
                        .ok_or("invalid production setting: OAUTH_CLIENTS")?,
                )
            } else {
                None
            },
            database_url: value(
                "database_url",
                "postgresql://hr_app:hr_app_dev_password@localhost:5439/hr_leave",
            )?
            .into(),
            admin_database_url: value("admin_database_url", DEFAULT_ADMIN_URL)?.into(),
            token_secret: value("token_secret", DEFAULT_TOKEN_SECRET)?.into(),
            token_issuer: value("token_issuer", "http://localhost:8090")?.into(),
            token_audience: value("token_audience", "http://localhost:8090/mcp/employee")?.into(),
            access_token_ttl_seconds: int("access_token_ttl_seconds", "900")?,
            refresh_token_ttl_seconds: int("refresh_token_ttl_seconds", "2592000")?,
            auth_code_ttl_seconds: int("auth_code_ttl_seconds", "60")?,
            login_state_ttl_seconds: int("login_state_ttl_seconds", "600")?,
            browser_session_ttl_seconds: int("browser_session_ttl_seconds", "604800")?,
            session_cookie_name: value("session_cookie_name", "hr_session")?.into(),
            session_cookie_secure: flag("session_cookie_secure", "False")?,
            dev_login_enabled: flag("dev_login_enabled", "False")?,
            google_client_id: value("google_client_id", "")?.into(),
            google_client_secret: value("google_client_secret", "")?.into(),
            google_workspace_domain: value("google_workspace_domain", "")?.into(),
            google_authorization_endpoint: value(
                "google_authorization_endpoint",
                "https://accounts.google.com/o/oauth2/v2/auth",
            )?
            .into(),
            google_token_endpoint: value(
                "google_token_endpoint",
                "https://oauth2.googleapis.com/token",
            )?
            .into(),
            google_jwks_uri: value(
                "google_jwks_uri",
                "https://www.googleapis.com/oauth2/v3/certs",
            )?
            .into(),
            google_directory_service_account_json: value(
                "google_directory_service_account_json",
                "",
            )?
            .into(),
            google_directory_delegated_admin: value("google_directory_delegated_admin", "")?.into(),
            google_directory_users_url: value(
                "google_directory_users_url",
                "https://admin.googleapis.com/admin/directory/v1/users",
            )?
            .into(),
            directory_reconcile_interval_seconds: int(
                "directory_reconcile_interval_seconds",
                "3600",
            )?,
            smtp_host: value("smtp_host", "")?.into(),
            smtp_port: int("smtp_port", "587")?,
            smtp_username: value("smtp_username", "")?.into(),
            smtp_password: value("smtp_password", "")?.into(),
            smtp_use_tls: flag("smtp_use_tls", "True")?,
            smtp_from_email: value("smtp_from_email", "hr-leave@localhost")?.into(),
            app_base_url: value("app_base_url", "")?.into(),
            storage_local_dir: value("storage_local_dir", ".local-storage")?.into(),
            trusted_ingress_ips: match value("trusted_ingress_ips", "")? {
                "" => Vec::new(),
                list => list
                    .split(',')
                    .map(|s| {
                        s.trim()
                            .parse::<std::net::IpAddr>()
                            .map(|ip| ip.to_canonical())
                            .ok()
                            .filter(|ip| !ip.is_unspecified() && !ip.is_multicast())
                            .ok_or("invalid TRUSTED_INGRESS_IPS")
                    })
                    .collect::<Result<_, _>>()?,
            },
            time_zone: Some(value("time_zone", DEFAULT_TIME_ZONE)?)
                .filter(|name| time_zone(name))
                .ok_or("invalid TIME_ZONE")?
                .into(),
            company_name: match value("company_name", "")?.trim() {
                "" => "Teamstead".into(),
                name if name.chars().count() <= 80 && !name.chars().any(char::is_control) => {
                    name.into()
                }
                _ => return Err("invalid COMPANY_NAME".into()),
            },
            company_color: match value("company_color", "")?.trim() {
                "" => None,
                text => Some(color(text).ok_or("invalid COMPANY_COLOR")?),
            },
            company_logo: value("company_logo", "")?.into(),
            host: value("host", "127.0.0.1")?.into(),
            port: int("port", "8000")?,
        })
    }

    pub fn public_issuer(&self) -> &str {
        if self.app_base_url.is_empty() {
            &self.token_issuer
        } else {
            &self.app_base_url
        }
        .trim_end_matches('/')
    }

    pub fn mcp_resource_url(&self) -> String {
        format!("{}/mcp/employee", self.public_issuer())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, Value};

    #[test]
    fn company_look() -> Result<(), String> {
        let with = |key: &str, value: &str| Settings::from_vars([(key.into(), value.into())]);
        // Compose passes an empty value for a setting that is not given.
        assert_eq!(with("COMPANY_NAME", " ")?.company_name, "Teamstead");
        assert_eq!(with("COMPANY_NAME", "Acme & Co")?.company_name, "Acme & Co");
        assert!(with("COMPANY_NAME", "a\nb").is_err());
        assert!(with("COMPANY_NAME", &"a".repeat(81)).is_err());
        assert_eq!(with("COMPANY_COLOR", "")?.company_color, None);
        for text in ["#0B5cad", "0b5cad"] {
            assert_eq!(
                with("COMPANY_COLOR", text)?.company_color,
                Some([11, 92, 173])
            );
        }
        for text in ["blue", "#fff", "+b5cad", "#0b5cad;}", "#é1234"] {
            assert!(with("COMPANY_COLOR", text).is_err(), "{text}");
        }
        Ok(())
    }

    // Recorded by constructing Settings(_env_file=None) in each environment.
    // The first row contains all defaults. Later rows store only differences,
    // with Python ints rendered as decimal strings and validation errors as null.
    #[test]
    fn python_environments() -> Result<(), Box<dyn std::error::Error>> {
        let mut defaults = Map::new();
        for (i, line) in include_str!("../tests/settings.jsonl").lines().enumerate() {
            let (vars, changes): (Map<String, Value>, Option<Map<String, Value>>) =
                serde_json::from_str(line)?;
            let inputs = vars
                .iter()
                .map(|(k, v)| (k.into(), v.as_str().unwrap_or_default().into()));
            let result = Settings::from_vars(inputs);
            let Some(changes) = changes else {
                assert!(result.is_err(), "{vars:?}");
                continue;
            };
            if i == 0 {
                defaults = changes.clone();
            }
            let mut expected = defaults.clone();
            expected.extend(changes);
            // ADR-172 changes the Rust default only. Keep the reference fixtures intact.
            if !vars.keys().any(|key| key.eq_ignore_ascii_case("host")) {
                expected.insert("host".into(), "127.0.0.1".into());
            }
            let settings = result?;
            let mut actual = serde_json::to_value(&settings)?;
            actual["public_issuer"] = settings.public_issuer().into();
            actual["mcp_resource_url"] = settings.mcp_resource_url().into();
            assert_eq!(actual, Value::Object(expected), "{vars:?}");
        }
        assert!(!defaults.is_empty());
        Ok(())
    }

    #[test]
    fn ingress_requires_individual_addresses() -> Result<(), String> {
        assert!(Settings::from_vars([])?.trusted_ingress_ips.is_empty());
        for invalid in [
            "*",
            "0.0.0.0",
            "::",
            "127.0.0.1/8",
            "localhost",
            "127.0.0.1,",
        ] {
            let result = Settings::from_vars([("TRUSTED_INGRESS_IPS".into(), invalid.into())]);
            assert_eq!(result.err().as_deref(), Some("invalid TRUSTED_INGRESS_IPS"));
        }
        Ok(())
    }

    #[test]
    fn loopback_callback_without_a_port_covers_every_port() -> Result<(), &'static str> {
        let clients = oauth_clients(
            r#"[{"client_id":"cli","name":"CLI","redirect_uris":["https://client.test/cb",
                "http://127.0.0.1/cb","http://localhost:7000/cb"]}]"#,
        )
        .ok_or("registry")?;
        let client = clients.get("cli").ok_or("client")?;
        for uri in [
            "https://client.test/cb",
            "http://127.0.0.1/cb",
            "http://127.0.0.1:43117/cb",
            "http://localhost:7000/cb",
        ] {
            assert!(client.approves(uri), "{uri}");
        }
        for uri in [
            // Only a loopback entry without a port leaves the port open.
            "http://localhost:7001/cb",
            "http://localhost/cb",
            "https://client.test:8443/cb",
            // Everything else must match exactly.
            "http://[::1]:43117/cb",
            "https://127.0.0.1:43117/cb",
            "http://127.0.0.1:43117/other",
            "http://127.0.0.1:43117/cb?x=1",
            "http://127.0.0.1:43117/cb;x=1",
            "http://127.0.0.1:43117/cb#x",
            "http://user@127.0.0.1:43117/cb",
            // The browser and the check must agree on the host.
            "http://127.0.0.1:43117@evil.example/cb",
            "http://evil.example\\@127.0.0.1:43117/cb",
            "http://127.1:43117/cb",
            "http://127.0.0.1:43117/./cb",
            "http://127.0.0.1:43117/c\tb",
            "http://127.0.0.1:65536/cb",
            "",
        ] {
            assert!(!client.approves(uri), "{uri}");
        }
        Ok(())
    }

    #[test]
    fn time_zone_is_an_iana_name() -> Result<(), String> {
        assert_eq!(Settings::from_vars([])?.time_zone, DEFAULT_TIME_ZONE);
        for name in [
            "UTC",
            "Europe/London",
            "America/Port-au-Prince",
            "Etc/GMT-8",
        ] {
            let settings = Settings::from_vars([("TIME_ZONE".into(), name.into())])?;
            assert_eq!(settings.time_zone, name);
        }
        for invalid in ["", "MYT", "Asia/", "/", "Asia/Kuala Lumpur", "Asia/\"KL\""] {
            let result = Settings::from_vars([("TIME_ZONE".into(), invalid.into())]);
            assert_eq!(
                result.err().as_deref(),
                Some("invalid TIME_ZONE"),
                "{invalid}"
            );
        }
        Ok(())
    }

    #[test]
    fn python_integer_size_limit() {
        let digits = "9".repeat(4300);
        assert_eq!(
            integer(&digits).map(|n| n.to_string()),
            Some(digits.clone())
        );
        assert!(integer(&format!("{digits}9")).is_none());
    }
}
