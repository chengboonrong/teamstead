//! Starlette's `request.form()` on each body in multipart_cases.json, written
//! by multipart_cases.py from the venv's Starlette and python-multipart.
use crate::pycompat::multipart::{Item, Limits, parse};
use aws_lc_rs::digest::{SHA256, digest};
use serde_json::{Value, json};

fn b64(s: &str) -> Vec<u8> {
    let sextet = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let bits: Vec<u8> = s.bytes().filter_map(sextet).collect();
    bits.chunks(4)
        .flat_map(|c| {
            let n = c.iter().fold(0u32, |n, &b| n << 6 | u32::from(b)) << (6 * (4 - c.len()));
            n.to_be_bytes()[1..c.len()].to_vec()
        })
        .collect()
}

fn body(segments: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    for s in segments.as_array().into_iter().flatten() {
        match s {
            Value::String(text) => out.extend(b64(text)),
            run => out.extend(std::iter::repeat_n(
                run[0].as_u64().unwrap_or(0) as u8,
                run[1].as_u64().unwrap_or(0) as usize,
            )),
        }
    }
    out
}

fn sha256(data: &[u8]) -> String {
    digest(&SHA256, data)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn latin1(raw: &[u8]) -> String {
    raw.iter().copied().map(char::from).collect()
}

#[test]
fn multipart_matches_starlette() -> Result<(), serde_json::Error> {
    let cases: Value = serde_json::from_str(include_str!("multipart_cases.json"))?;
    let mut checked = 0;
    for case in cases.as_array().into_iter().flatten() {
        let Some(content_type) = case["content_type"].as_str() else {
            continue;
        };
        if !content_type
            .to_ascii_lowercase()
            .starts_with("multipart/form-data")
        {
            continue;
        }
        let got = match parse(
            content_type.as_bytes(),
            &body(&case["body"]),
            &Limits::default(),
        ) {
            Err(e) => json!({"error": e.0}),
            Ok(items) => json!({"items": items.iter().map(|(k, v)| match v {
                Item::Field(s) if s.chars().count() > 64 => json!([k, "field", sha256(s.as_bytes()), null]),
                Item::Field(s) => json!([k, "field", s, null]),
                Item::File(f) => json!([k, "file", sha256(&f.data), f.filename,
                    f.headers.iter().map(|(a, b)| [latin1(a), latin1(b)]).collect::<Vec<_>>()]),
            }).collect::<Vec<_>>()}),
        };
        assert_eq!(got, case["expected"], "{}", case["name"]);
        checked += 1;
    }
    assert_eq!(checked, 66);
    Ok(())
}
