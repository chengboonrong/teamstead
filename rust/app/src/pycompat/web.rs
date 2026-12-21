pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn encode(s: &str, safe: &[u8], plus: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || safe.contains(&b) {
            out.push(char::from(b));
        } else if plus && b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn quote_path(s: &str) -> String {
    encode(s, b"/", false)
}

pub fn redirect_location(s: &str) -> String {
    encode(s, b":/%#?=@[]!$&'()*+,;", false)
}

pub fn urlencode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k, b"", true), encode(v, b"", true)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Basic auth uses unquote, which leaves literal plus signs intact.
pub fn unquote(s: &str) -> String {
    let mut bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    while let [b, tail @ ..] = bytes {
        if let [b'%', a, b, rest @ ..] = bytes
            && let Some(hi) = char::from(*a).to_digit(16)
            && let Some(lo) = char::from(*b).to_digit(16)
        {
            out.push((hi * 16 + lo) as u8);
            bytes = rest;
        } else {
            out.push(*b);
            bytes = tail;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// QueryParams and FormData retain every entry. Mapping lookup uses the last.
#[derive(Debug, PartialEq)]
pub struct Pairs(pub Vec<(String, String)>);

impl Pairs {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

pub(crate) fn latin1(raw: &[u8]) -> String {
    raw.iter().copied().map(char::from).collect()
}

pub fn query_pairs(raw: &[u8]) -> Pairs {
    let decode = |s: &str| unquote(&s.replace('+', " "));
    Pairs(
        latin1(raw)
            .split('&')
            .filter(|s| !s.is_empty())
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                (decode(key), decode(value))
            })
            .collect(),
    )
}

/// The caller handles FormParser's size and field-count limits.
pub fn form_pairs(raw: &[u8]) -> Pairs {
    query_pairs(raw)
}

/// Default multipart charset (UTF-8). A decoding failure retries the entire field.
pub fn multipart_text(raw: &[u8]) -> String {
    std::str::from_utf8(raw).map_or_else(|_| latin1(raw), str::to_owned)
}
