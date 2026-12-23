//! Pydantic validates the JSONRPCMessage union before the session validates
//! method parameters. FunctionTool then validates a Python call in field order.
use super::{Decoded, TOOLS, Tool, Value, json};
use crate::{domain::requests::Decision, pycompat::text::repr, settings};
use std::{collections::HashMap, sync::LazyLock};

pub(super) fn string(value: Decoded) -> Option<String> {
    value.string_codes()?;
    json::value_str(&value, 0).ok()
}

fn kind(v: &Decoded) -> &'static str {
    if v.is_null() {
        "NoneType"
    } else if v.string_codes().is_some() {
        "str"
    } else if v.elements().is_some() {
        "list"
    } else if v.items().is_some() {
        "dict"
    } else {
        match json::value_str(v, 0).as_deref() {
            Ok("True" | "False") => "bool",
            Ok(s) if s.bytes().all(|b| b.is_ascii_digit() || b == b'-') => "int",
            _ => "float",
        }
    }
}

#[derive(Default)]
struct Errors(Vec<String>);
impl Errors {
    fn add(&mut self, field: &str, code: &str, message: &str, value: Option<&Decoded>) {
        let ty = value.map_or("dict", kind);
        let mut input = value.map_or_else(
            || "{}".into(),
            |v| json::value_repr(v, 9989).unwrap_or_else(|_| format!("<unprintable {ty} object>")),
        );
        if input.len() > 50 {
            input = format!(
                "{}...{}",
                &input[..input.floor_char_boundary(25)],
                &input[input.ceil_char_boundary(input.len() - 24)..]
            );
        }
        self.0.push(format!("{field}\n  {message} [type={code}, input_value={input}, input_type={ty}]\n    For further information visit https://errors.pydantic.dev/2.14/v/{code}"));
    }

    fn finish(self, name: &str) -> String {
        let n = self.0.len();
        let suffix = if n == 1 { "" } else { "s" };
        format!(
            "{n} validation error{suffix} for {name}\n{}",
            self.0.join("\n")
        )
    }
}

fn integer(v: &Decoded) -> Result<String, (&'static str, &'static str)> {
    let value = json::value_str(v, 0).unwrap_or_default();
    match kind(v) {
        "bool" => Ok(if value == "True" { "1" } else { "0" }.into()),
        "int" => Ok(value),
        "float" => match value.parse::<f64>() {
            Ok(x) if !x.is_finite() => Err(("finite_number", "Input should be a finite number")),
            Ok(x) if x.abs() >= i64::MAX as f64 => Err((
                "int_parsing_size",
                "Unable to parse input string as an integer, exceeded maximum size",
            )),
            Ok(0.) => Ok("0".into()),
            Ok(x) if x.fract() == 0. => Ok(format!("{x:.0}")),
            _ => Err((
                "int_from_float",
                "Input should be a valid integer, got a number with a fractional part",
            )),
        },
        "str" => settings::integer(&value).map(|i| i.to_string()).ok_or((
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        )),
        _ => Err(("int_type", "Input should be a valid integer")),
    }
}

fn boolean(v: &Decoded) -> Result<bool, (&'static str, &'static str)> {
    let ty = kind(v);
    if matches!(ty, "int" | "float" | "bool")
        && let Ok(n) = integer(v)
        && n.parse::<i64>().is_ok()
    {
        if let Some(b) = settings::boolean(&n) {
            return Ok(b);
        }
    } else if ty == "str" {
        if let Some(b) = json::value_str(v, 0)
            .ok()
            .and_then(|s| settings::boolean(&s))
        {
            return Ok(b);
        }
    } else {
        return Err(("bool_type", "Input should be a valid boolean"));
    }
    Err((
        "bool_parsing",
        "Input should be a valid boolean, unable to interpret input",
    ))
}

static SCHEMAS: LazyLock<Value> = LazyLock::new(|| {
    // INFALLIBLE: tools.json is the embedded, tested tools/list result.
    serde_json::from_str(TOOLS).expect("embedded tools/list JSON")
});

pub(super) fn request_params(params: &Decoded) -> bool {
    if let Some(task) = params.get("task").filter(|v| !v.is_null())
        && (task.items().is_none()
            || task
                .get("ttl")
                .is_some_and(|n| !n.is_null() && kind(&n) != "int"))
    {
        return false;
    }
    if let Some(meta) = params.get("_meta").filter(|v| !v.is_null())
        && (meta.items().is_none()
            || meta.get("progressToken").is_some_and(|v| {
                !v.is_null() && v.string_codes().is_none() && integer(&v).is_err()
            }))
    {
        return false;
    }
    true
}

pub(super) fn arguments(params: &Decoded) -> bool {
    params.items().is_some()
        && params.get("arguments").is_none_or(|a| {
            a.is_null()
                || a.items()
                    .is_some_and(|mut items| items.all(|(_, v)| v.string_codes().is_some()))
        })
}

pub(super) fn completion(params: &Decoded) -> bool {
    let Some(reference) = params.get("ref") else {
        return false;
    };
    let key = match reference.get("type").and_then(string).as_deref() {
        Some("ref/prompt") => "name",
        Some("ref/resource") => "uri",
        _ => return false,
    };
    reference.get(key).and_then(string).is_some()
        && params.get("argument").is_some_and(|arg| {
            ["name", "value"]
                .iter()
                .all(|k| arg.get(k).and_then(string).is_some())
        })
        && params
            .get("context")
            .is_none_or(|v| v.is_null() || arguments(&v))
}

pub(super) fn known_tool(name: &str) -> Option<&'static Value> {
    SCHEMAS["tools"]
        .as_array()?
        .iter()
        .find(|tool| tool["name"] == name)
}

pub(super) fn tool(name: &str, args: Option<Decoded>) -> Result<Tool, String> {
    let schema = known_tool(name)
        .and_then(|tool| tool["inputSchema"]["properties"].as_object())
        .ok_or_else(|| format!("Unknown tool: {}", repr(name)))?;
    let mut errors = Errors::default();
    let mut values = HashMap::new();
    let mut half = false;
    for (key, property) in schema {
        let Some(v) = args.as_ref().and_then(|a| a.get(key)) else {
            if property.get("default").is_none() {
                errors.add(
                    key,
                    "missing_argument",
                    "Missing required argument",
                    args.as_ref(),
                );
            }
            continue;
        };
        if v.is_null() && property.get("default") == Some(&Value::Null) {
            continue;
        }
        match property["type"].as_str() {
            Some("integer") => match integer(&v) {
                Ok(n) => {
                    values.insert(key.as_str(), n);
                }
                Err((code, message)) => errors.add(key, code, message, Some(&v)),
            },
            Some("boolean") => match boolean(&v) {
                Ok(b) => half = b,
                Err((code, message)) => errors.add(key, code, message, Some(&v)),
            },
            _ => {
                if let Some(s) = string(v.clone()) {
                    values.insert(key.as_str(), s);
                } else {
                    errors.add(
                        key,
                        "string_type",
                        "Input should be a valid string",
                        Some(&v),
                    );
                }
            }
        }
    }
    if let Some(items) = args.as_ref().and_then(Decoded::items) {
        for (k, v) in items {
            let key: String = k
                .iter()
                .map(|&c| char::from_u32(c).unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect();
            if !schema.contains_key(&key) {
                errors.add(
                    &key,
                    "unexpected_keyword_argument",
                    "Unexpected keyword argument",
                    Some(&v),
                );
            }
        }
    }
    if !errors.0.is_empty() {
        return Err(errors.finish(&format!("call[{name}]")));
    }
    // Required fields have passed the matching embedded schema.
    let required = |field: &str| {
        values
            .get(field)
            .cloned()
            .ok_or_else(|| format!("Missing field {field}"))
    };
    Ok(match name {
        "get_leave_balance" | "open_leave_form" => Tool::Balance(required("year")?),
        "preview_leave_request" => Tool::Preview {
            leave_type: required("leave_type")?,
            start: required("start_date")?,
            end: required("end_date")?,
            half,
        },
        "submit_leave_request" => Tool::Submit {
            preview_id: required("preview_id")?,
            reason: values.remove("reason"),
        },
        "list_my_leave_requests" => Tool::Own {
            year: required("year")?,
            status: values.remove("status"),
        },
        "cancel_leave_request" => Tool::Cancel {
            request_id: required("request_id")?,
            reason: values.remove("reason"),
        },
        "list_payslips" => Tool::Payslips(required("year")?),
        "list_pending_team_leave" => Tool::Pending,
        "approve_leave_request" => Tool::Decide {
            request_id: required("request_id")?,
            decision: Decision::Approved,
            note: values.remove("comment"),
        },
        "reject_leave_request" => Tool::Decide {
            request_id: required("request_id")?,
            decision: Decision::Rejected,
            note: Some(required("rejection_reason")?),
        },
        _ => return Err(format!("Unknown tool: {}", repr(name))),
    })
}

pub(super) fn envelope(msg: &Decoded) -> Result<Option<String>, String> {
    let mut errors = Errors::default();
    for model in [
        "JSONRPCRequest",
        "JSONRPCNotification",
        "JSONRPCResponse",
        "JSONRPCError",
    ] {
        if msg.items().is_none() {
            errors.add(
                model,
                "model_type",
                &format!("Input should be a valid dictionary or instance of {model}"),
                Some(msg),
            );
            continue;
        }
        let before = errors.0.len();
        let fields: &[_] = match model {
            "JSONRPCRequest" => &["method", "params", "jsonrpc", "id"],
            "JSONRPCNotification" => &["method", "params", "jsonrpc"],
            "JSONRPCResponse" => &["jsonrpc", "id", "result"],
            _ => &["jsonrpc", "id", "error"],
        };
        for &field in fields {
            let path = format!("{model}.{field}");
            let Some(v) = msg.get(field) else {
                if field != "params" {
                    errors.add(&path, "missing", "Field required", Some(msg));
                }
                continue;
            };
            match field {
                "method" if v.string_codes().is_none() => errors.add(
                    &path,
                    "string_type",
                    "Input should be a valid string",
                    Some(&v),
                ),
                "jsonrpc" if string(v.clone()).as_deref() != Some("2.0") => {
                    errors.add(&path, "literal_error", "Input should be '2.0'", Some(&v))
                }
                "params" if v.is_null() => (),
                "params" | "result" if v.items().is_none() => errors.add(
                    &path,
                    "dict_type",
                    "Input should be a valid dictionary",
                    Some(&v),
                ),
                "id" if !matches!(kind(&v), "str" | "int") => {
                    if model == "JSONRPCError" {
                        if let Err((code, message)) = integer(&v) {
                            errors.add(
                                &format!("{path}.str"),
                                "string_type",
                                "Input should be a valid string",
                                Some(&v),
                            );
                            errors.add(&format!("{path}.int"), code, message, Some(&v));
                        }
                    } else {
                        errors.add(
                            &format!("{path}.int"),
                            "int_type",
                            "Input should be a valid integer",
                            Some(&v),
                        );
                        errors.add(
                            &format!("{path}.str"),
                            "string_type",
                            "Input should be a valid string",
                            Some(&v),
                        );
                    }
                }
                "error" if v.items().is_none() => errors.add(
                    &path,
                    "model_type",
                    "Input should be a valid dictionary or instance of ErrorData",
                    Some(&v),
                ),
                "error" => {
                    for key in ["code", "message"] {
                        let field = format!("{path}.{key}");
                        match v.get(key) {
                            None => errors.add(&field, "missing", "Field required", Some(&v)),
                            Some(n) if key == "code" => {
                                if let Err((code, message)) = integer(&n) {
                                    errors.add(&field, code, message, Some(&n));
                                }
                            }
                            Some(s) if s.string_codes().is_none() => errors.add(
                                &field,
                                "string_type",
                                "Input should be a valid string",
                                Some(&s),
                            ),
                            _ => (),
                        }
                    }
                }
                _ => (),
            }
        }
        if before == errors.0.len() {
            return Ok(if model == "JSONRPCRequest" {
                msg.get("id").and_then(|id| json::response(&id, 0).ok())
            } else {
                None
            });
        }
    }
    Err(format!(
        "Validation error: {}",
        errors.finish("JSONRPCMessage")
    ))
}

#[cfg(test)]
#[test]
fn python_coercion() -> Result<(), serde_json::Error> {
    type Case = (Value, Option<String>, Option<String>);
    let cases: Vec<Case> = serde_json::from_str(include_str!("coercion.json"))?;
    for (value, number, flag) in cases {
        let input = json::loads(&serde_json::to_vec(&value)?, super::JSON_DEPTH);
        let actual = input.as_ref().ok();
        assert_eq!(
            actual.and_then(|v| integer(v).ok()),
            number,
            "integer({value})"
        );
        assert_eq!(
            actual
                .and_then(|v| boolean(v).ok())
                .map(|b| if b { "True" } else { "False" }),
            flag.as_deref(),
            "boolean({value})"
        );
    }
    Ok(())
}
