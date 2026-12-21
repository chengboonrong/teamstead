use super::{json, numbers, text, values, web};
use chrono::{FixedOffset, NaiveDateTime};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Cases {
    text: Vec<Text>,
    unquote: Vec<(String, String)>,
    integers: Vec<Integer>,
    uuid: Vec<(String, Option<String>)>,
    json: Vec<Json>,
    days: Vec<(String, String)>,
    temporal: Vec<(String, i32, String, String, String)>,
    loads: Vec<Load>,
    truth: Vec<(String, bool)>,
    str_inputs: Vec<(String, Option<String>)>,
    nesting: Vec<DepthCases>,
    pairs: Vec<Fields>,
    multipart: Vec<(Vec<u8>, String)>,
}

#[derive(Deserialize)]
struct Text {
    s: String,
    strip: String,
    lower: String,
    upper: String,
    repr: String,
    decimal: bool,
    digits: Vec<Option<u32>>,
    html: String,
    path: String,
    location: String,
    query: String,
}

#[derive(Deserialize)]
struct Integer {
    chunk: String,
    repeat: usize,
    suffix: String,
    result: Option<String>,
    error: Option<String>,
    query: Option<String>,
}

#[derive(Deserialize)]
struct Json {
    value: Value,
    dumps: String,
    response: String,
    mcp: String,
    string: String,
    repr: String,
}

fn cases() -> serde_json::Result<Cases> {
    serde_json::from_str(include_str!("expected.json"))
}

#[test]
fn unicode_text() -> serde_json::Result<()> {
    for t in cases()?.text {
        let s = &t.s;
        assert_eq!(text::strip(s), t.strip, "{s:?}");
        assert_eq!(text::lower(s), t.lower, "{s:?}");
        assert_eq!(text::upper(s), t.upper, "{s:?}");
        assert_eq!(text::isdecimal(s), t.decimal, "{s:?}");
        assert_eq!(
            s.chars().map(text::decimal).collect::<Vec<_>>(),
            t.digits,
            "{s:?}"
        );
        assert_eq!(text::repr(s), t.repr, "{s:?}");
    }
    Ok(())
}

#[test]
fn html_and_urls() -> serde_json::Result<()> {
    let cases = cases()?;
    for t in cases.text {
        let s = t.s.as_str();
        assert_eq!(web::html_escape(s), t.html, "{s:?}");
        assert_eq!(web::quote_path(s), t.path, "{s:?}");
        assert_eq!(web::redirect_location(s), t.location, "{s:?}");
        assert_eq!(
            web::urlencode(&[("x", s), (s, "a + b"), ("x", "")]),
            t.query,
            "{s:?}"
        );
    }
    for (s, decoded) in cases.unquote {
        assert_eq!(web::unquote(&s), decoded, "{s:?}");
    }
    Ok(())
}

#[test]
fn csv_and_query_integers() -> serde_json::Result<()> {
    for i in cases()?.integers {
        let s = i.chunk.repeat(i.repeat) + &i.suffix;
        let parsed = numbers::parse_int(&s);
        assert_eq!(parsed.as_ref().ok(), i.result.as_ref(), "{s:?}");
        assert_eq!(parsed.err(), i.error, "{s:?}");
        assert_eq!(numbers::query_number(&s), i.query, "{s:?}");
    }
    Ok(())
}

#[test]
fn uuid_parsing_and_display() -> serde_json::Result<()> {
    for (s, expected) in cases()?.uuid {
        assert_eq!(
            numbers::parse_uuid(&s).map(|u| u.to_string()),
            expected,
            "{s:?}"
        );
    }
    Ok(())
}

#[test]
fn json_encodings_and_python_coercion() -> serde_json::Result<()> {
    for row in cases()?.json {
        let v = row.value;
        assert_eq!(json::dumps(&v, usize::MAX), Ok(row.dumps), "{v:?}");
        assert_eq!(json::response(&v, usize::MAX), Ok(row.response), "{v:?}");
        assert_eq!(v.to_string(), row.mcp, "{v:?}");
        assert_eq!(json::value_repr(&v, usize::MAX), Ok(row.repr), "{v:?}");
        assert_eq!(json::value_str(&v, usize::MAX), Ok(row.string), "{v:?}");
    }
    Ok(())
}

#[test]
fn decimal_days() -> serde_json::Result<()> {
    for (s, expected) in cases()?.days {
        assert_eq!(
            s.parse::<Decimal>().map(|d| values::days(d).to_string()),
            Ok(expected),
            "{s}"
        );
    }
    Ok(())
}

#[test]
fn model_and_admin_timestamps() -> Result<(), Box<dyn std::error::Error>> {
    for (s, offset, admin, model, date) in cases()?.temporal {
        let offset = FixedOffset::east_opt(offset).ok_or("invalid offset")?;
        let dt = s
            .parse::<NaiveDateTime>()?
            .and_local_timezone(offset)
            .single()
            .ok_or("invalid local time")?;
        assert_eq!(values::admin_datetime(&dt), admin, "{s}");
        assert_eq!(
            serde_json::to_string(&values::model_datetime(&dt))?,
            model,
            "{s}"
        );
        assert_eq!(dt.date_naive().to_string(), date, "{s}");
    }
    Ok(())
}

#[derive(Deserialize)]
struct Load {
    raw: Vec<u8>,
    repeat: usize,
    error: Option<String>,
    dumps: Option<String>,
    representation: Option<String>,
    string: Option<String>,
    string_error: Option<String>,
    response: Option<String>,
    response_error: Option<String>,
    year: Option<String>,
    year_error: Option<String>,
    year_int: Option<String>,
    codes: Option<Vec<u32>>,
}

fn decode_error(e: &json::DecodeError) -> &'static str {
    match e {
        json::DecodeError::Syntax => "JSONDecodeError",
        json::DecodeError::Integer(_) => "ValueError",
        json::DecodeError::Encoding => "UnicodeDecodeError",
        json::DecodeError::Recursion => "RecursionError",
    }
}

fn encode_error(e: &json::EncodeError) -> &'static str {
    match e {
        json::EncodeError::Surrogate => "UnicodeEncodeError",
        json::EncodeError::NonFinite => "ValueError",
        json::EncodeError::Recursion => "RecursionError",
    }
}

#[test]
fn json_truthiness() -> Result<(), Box<dyn std::error::Error>> {
    for (source, expected) in cases()?.truth {
        let value = json::loads_str(&source, usize::MAX).map_err(|e| format!("{e:?}"))?;
        assert_eq!(value.is_truthy(), expected, "{source}");
    }
    Ok(())
}

#[test]
fn request_json() -> serde_json::Result<()> {
    for row in cases()?.loads {
        let raw = row.raw.repeat(row.repeat);
        let parsed = json::loads(&raw, usize::MAX);
        let error = parsed.as_ref().err().map(decode_error);
        assert_eq!(error, row.error.as_deref(), "{raw:?}");
        let Ok(v) = parsed else { continue };
        assert_eq!(json::dumps(&v, usize::MAX).ok(), row.dumps, "{raw:?}");
        assert_eq!(
            json::value_repr(&v, usize::MAX).ok(),
            row.representation,
            "{raw:?}"
        );
        assert_eq!(v.string_codes(), row.codes.as_deref(), "{raw:?}");
        let string = json::value_str(&v, usize::MAX);
        assert_eq!(string.as_ref().ok(), row.string.as_ref(), "{raw:?}");
        assert_eq!(
            string.as_ref().err().map(encode_error),
            row.string_error.as_deref(),
            "{raw:?}"
        );
        let response = json::response(&v, usize::MAX);
        assert_eq!(response.as_ref().ok(), row.response.as_ref(), "{raw:?}");
        assert_eq!(
            response.as_ref().err().map(encode_error),
            row.response_error.as_deref(),
            "{raw:?}"
        );
        let year = v
            .get("year")
            .map(|y| json::value_str(&y, usize::MAX))
            .transpose();
        assert_eq!(
            year.as_ref().err().map(encode_error),
            row.year_error.as_deref(),
            "{raw:?}"
        );
        let field = year.ok().flatten();
        assert_eq!(field, row.year, "{raw:?}");
        assert_eq!(
            field
                .as_deref()
                .and_then(|s| numbers::parse_int(text::strip(s)).ok()),
            row.year_int,
            "{raw:?}"
        );
    }
    Ok(())
}

#[derive(Deserialize)]
struct DepthCases {
    loads: usize,
    inputs: Vec<(usize, String, bool, Option<String>)>,
    renders: Vec<RenderCase>,
}

#[derive(Deserialize)]
struct RenderCase {
    operation: Operation,
    budget: usize,
    depth: usize,
    leaf: String,
    objects: bool,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Repr,
    Str,
    Dumps,
    Response,
}

#[test]
fn json_text_and_depth() -> serde_json::Result<()> {
    let cases = cases()?;
    for (s, error) in cases.str_inputs {
        let result = json::loads_str(&s, usize::MAX);
        assert_eq!(
            result.as_ref().err().map(decode_error),
            error.as_deref(),
            "{s:?}"
        );
    }
    for site in cases.nesting {
        for (depth, tail, balanced, error) in site.inputs {
            let mut s = "[".repeat(depth) + &tail;
            if balanced {
                s.push_str(&"]".repeat(depth));
            }
            for result in [
                json::loads_str(&s, site.loads),
                json::loads(s.as_bytes(), site.loads),
            ] {
                assert_eq!(
                    result.as_ref().err().map(decode_error),
                    error.as_deref(),
                    "budget {}, depth {depth}, tail {tail:?}, balanced {balanced}",
                    site.loads
                );
            }
        }
    }
    Ok(())
}

#[test]
fn renderer_depth() -> Result<(), String> {
    for site in cases().map_err(|e| e.to_string())?.nesting {
        for row in site.renders {
            let (open, close) = if row.objects {
                ("{\"x\":", "}")
            } else {
                ("[", "]")
            };
            let s = open.repeat(row.depth) + &row.leaf + &close.repeat(row.depth);
            // Isolate the rendering call site from the decoder's depth limit.
            let value = json::loads_str(&s, usize::MAX).map_err(|e| format!("{e:?}"))?;
            let result = match row.operation {
                Operation::Repr => json::value_repr(&value, row.budget),
                Operation::Str => json::value_str(&value, row.budget),
                Operation::Dumps => json::dumps(&value, row.budget),
                Operation::Response => json::response(&value, row.budget),
            };
            assert_eq!(
                result.as_ref().err().map(encode_error),
                row.error.as_deref(),
                "{:?}, budget {}, depth {}, leaf {}",
                row.operation,
                row.budget,
                row.depth,
                row.leaf
            );
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Fields {
    raw: Vec<u8>,
    query: Vec<(String, String)>,
    form: Vec<(String, String)>,
    query_get: Option<String>,
    form_get: Option<String>,
    year: Option<i32>,
}

#[test]
fn request_fields() -> serde_json::Result<()> {
    let cases = cases()?;
    for row in cases.pairs {
        let query = web::query_pairs(&row.raw);
        let form = web::form_pairs(&row.raw);
        assert_eq!(query.0, row.query);
        assert_eq!(form.0, row.form);
        assert_eq!(query.get("year"), row.query_get.as_deref());
        assert_eq!(form.get("year"), row.form_get.as_deref());
        assert_eq!(
            query.get("year").and_then(numbers::query_number),
            row.year.map(|n| n.to_string())
        );
    }
    for (raw, expected) in cases.multipart {
        assert_eq!(web::multipart_text(&raw), expected);
    }
    Ok(())
}

mod multipart;
