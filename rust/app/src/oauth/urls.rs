use super::*;
use std::net::IpAddr;

pub fn safe_next(next: &str) -> &str {
    let path = strip(next);
    if !path.starts_with('/') || path.starts_with("//") || path.contains(['\\', '\r', '\n']) {
        "/"
    } else {
        path
    }
}

// urlparse preserves the path, including dot segments, and explicit default
// ports. The HTTP client's URL parser normalizes both before we can check.
struct Parts {
    scheme: String,
    host: String,
    port: Option<String>,
    credentials: bool,
    path: String,
    query: String,
    fragment: bool,
}

fn parts(raw: &str) -> Result<Parts> {
    let raw = raw
        .trim_start_matches(|c: char| c <= ' ')
        .replace(['\t', '\r', '\n'], "");
    let (raw, fragment) = raw.split_once('#').unwrap_or((&raw, ""));
    let (raw, query) = raw.split_once('?').unwrap_or((raw, ""));
    let (scheme, tail) = raw.split_once(':').unwrap_or(("", raw));
    let (authority, path) = if let Some(s) = tail.strip_prefix("//") {
        s.split_at(s.find('/').unwrap_or(s.len()))
    } else {
        ("", tail)
    };
    let (user, server) = authority.rsplit_once('@').unwrap_or(("", authority));
    let (host, port) = if let Some(v) = server.strip_prefix('[') {
        let (host, rest) = v.split_once(']').ok_or(Internal)?;
        host.split('%')
            .next()
            .unwrap_or("")
            .parse::<std::net::Ipv6Addr>()
            .map_err(|_| Internal)?;
        // urlparse: anything after `]` other than a port is an invalid IPv6 URL.
        let port = match rest.strip_prefix(':') {
            Some(port) => port,
            None if rest.is_empty() => "",
            None => return Err(Internal),
        };
        (host, port)
    } else {
        if server.contains(['[', ']']) {
            return Err(Internal);
        }
        server.split_once(':').unwrap_or((server, ""))
    };
    // urllib separates params from the final path segment.
    let path = path
        .rfind('/')
        .and_then(|i| path[i..].find(';').map(|j| &path[..i + j]))
        .unwrap_or(path);
    Ok(Parts {
        scheme: lower(scheme),
        host: lower(host),
        port: (!port.is_empty()).then(|| port.to_owned()),
        credentials: !matches!(user, "" | ":"),
        path: path.into(),
        query: query.into(),
        fragment: !fragment.is_empty(),
    })
}

impl Parts {
    fn loopback(&self) -> bool {
        self.scheme == "http" && matches!(self.host.as_str(), "localhost" | "127.0.0.1" | "::1")
    }
}

pub fn is_loopback(uri: &str) -> bool {
    parts(uri).is_ok_and(|p| p.loopback())
}

pub fn host(uri: &str) -> Result<String> {
    Ok(parts(uri)?.host)
}

pub(super) fn validate_redirect(uri: &str) -> Result<()> {
    let invalid = |message| bad("invalid_redirect_uri", message);
    if strip(uri).is_empty() {
        return Err(invalid("redirect_uri must be a non-empty URL."));
    }
    let p = parts(uri)?;
    if p.fragment {
        return Err(invalid("redirect_uri must not contain a fragment."));
    }
    // Browsers read `\` as `/`, so they would see a different host than `parts`.
    if uri.contains('\\') {
        return Err(invalid("redirect_uri must not contain a backslash."));
    }
    if (p.scheme == "https" && !p.host.is_empty()) || p.loopback() {
        return Ok(());
    }
    Err(invalid(
        "redirect_uri must use https (or http://localhost / 127.0.0.1 for loopback).",
    ))
}

pub(super) fn matches_redirect(uri: &str, registered: &[String]) -> Result<bool> {
    // Also refuses a backslash URI registered before validate_redirect rejected it.
    if uri.contains('\\') {
        return Ok(false);
    }
    if registered.iter().any(|s| s == uri) {
        return Ok(true);
    }
    let req = parts(uri)?;
    if !req.loopback() || req.fragment {
        return Ok(false);
    }
    for cand in registered {
        let reg = parts(cand)?;
        if reg.scheme == "http" && reg.host == req.host {
            if let Some(port) = reg.port {
                if !port.bytes().all(|c| c.is_ascii_digit()) || port.parse::<u16>().is_err() {
                    return Err(Internal);
                }
            } else if reg.path == req.path && reg.query == req.query && !reg.fragment {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) fn cimd_id(uri: &str) -> Result<bool> {
    if !uri.starts_with("https://") {
        return Ok(false);
    }
    let p = parts(uri)?;
    Ok(!p.host.is_empty()
        && !p.credentials
        && !p.fragment
        && !matches!(p.path.as_str(), "" | "/")
        && !p.path.split('/').any(|s| matches!(s, "." | "..")))
}

// CPython 3.12 ipaddress tables plus RFC 6598 shared space (ADR-013).
pub(super) fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => match ip.octets() {
            [192, 0, 0, 9 | 10] => true,
            [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 168, ..]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _] => false,
            _ => true,
        },
        IpAddr::V6(ip) => match ip.segments() {
            [0x2001, 1, 0, 0, 0, 0, 0, 1 | 2]
            | [0x2001, 3 | 0x20..=0x3f, ..]
            | [0x2001, 4, 0x112, ..] => true,
            [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..] => false,
            [0x2000..=0x3fff | 0xfec0..=0xfeff, ..] => true,
            _ => false,
        },
    }
}

/// GET request for a client-supplied URL. The client connects only to the
/// addresses checked here, so DNS cannot rebind the host to a private one.
pub(super) async fn public_get(uri: &str, seconds: u64) -> Result<reqwest::RequestBuilder> {
    let host = parts(uri)?.host;
    if host.is_empty() {
        return Err(invalid_client("Invalid client jwks_uri."));
    }
    let failure = || {
        bad(
            "invalid_client",
            format!("Could not resolve CIMD host: {host}"),
        )
    };
    let url = reqwest::Url::parse(uri).map_err(|_| failure())?;
    // Check the host the HTTP client will actually connect to (incl. IDNA
    // and alternate IPv4 spellings), never just the unnormalized authority.
    let actual = url.host_str().ok_or_else(failure)?.trim_matches(['[', ']']);
    let addresses: Vec<_> = tokio::net::lookup_host((actual, 443))
        .await
        .map_err(|_| failure())?
        .collect();
    if addresses.is_empty() {
        return Err(failure());
    }
    if addresses.iter().any(|addr| !public(addr.ip())) {
        return Err(bad(
            "invalid_client",
            "CIMD client_id URL must resolve to a public IP address.",
        ));
    }
    // A proxy would resolve the host itself and defeat the pin.
    let client = oidc::client(seconds)
        .no_proxy()
        .resolve_to_addrs(actual, &addresses)
        .build()
        .map_err(|_| Internal)?;
    Ok(client.get(url))
}
