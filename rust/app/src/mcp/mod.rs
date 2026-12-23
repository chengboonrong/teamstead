//! Stateless streamable HTTP. A request either finishes here or needs one
//! authenticated domain call. Nothing is shared between MCP sessions.
mod auth;
mod cards;
mod validation;
use crate::{
    domain::{DomainError, service::tools::Tool},
    pycompat::{
        json::{self, DecodeError, Decoded},
        text::repr,
    },
    settings::DEFAULT_TIME_ZONE,
};
pub(crate) use auth::decode_access_token;
pub use cards::Card;
use serde_json::{Value, json as object};
use validation::string;

// Measured through the recording server by probe.py. Python first parses
// bytes, then formats the model for logging, then validates the session.
const JSON_DEPTH: usize = 9990;
const MODEL_REPR_DEPTH: usize = 9985;
const SESSION_DEPTH: usize = 254;

const TOOLS: &str = include_str!("tools.json");
const INIT: &str = include_str!("initialize.json");
const VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

pub enum Reply {
    Http(u16, String),
    Versions(String),
    Event(String),
    Invoke {
        id: String,
        tool: Tool,
        /// Draw the answer instead of giving it to the model (ADR-165).
        card: Option<Card>,
    },
}

fn error_body(code: i32, message: &str) -> String {
    object!({"jsonrpc":"2.0","id":"server-error","error":{"code":code,"message":message}})
        .to_string()
}

pub fn error(status: u16, code: i32, message: &str) -> Reply {
    Reply::Http(status, error_body(code, message))
}

fn event(id: &str, field: &str, body: &str) -> Reply {
    Reply::Event(format!(
        "event: message\r\ndata: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"{field}\":{body}}}\r\n\r\n"
    ))
}

fn failure(id: &str, message: &str) -> Reply {
    event(
        id,
        "result",
        &object!({"content":[{"type":"text","text":message}],"isError":true}).to_string(),
    )
}

pub fn outcome(id: &str, name: &str, body: Result<String, DomainError>) -> Reply {
    match body {
        Ok(raw) => {
            // Splice in the same compact JSON twice. A second parse through
            // serde_json::Value would round integers larger than u64.
            let text = object!(&raw);
            event(
                id,
                "result",
                &format!(
                    r#"{{"content":[{{"type":"text","text":{text}}}],"structuredContent":{raw},"isError":false}}"#
                ),
            )
        }
        Err(e) => match e.status_code() {
            Some(status) => failure(id, &format!("{status}: {}", e.message())),
            None => failure(
                id,
                &format!("Error calling tool '{}': {}", name, e.message()),
            ),
        },
    }
}

/// Puts the deployment's zone into an embedded text, which names the default zone.
fn in_zone(text: &str, zone: &str) -> String {
    let text = text.trim_end();
    if zone == DEFAULT_TIME_ZONE {
        return text.into();
    }
    // A fixed offset or abbreviation would be wrong for half the year in many zones.
    text.replace("Asia/Kuala_Lumpur (UTC+8)", zone)
        .replace(DEFAULT_TIME_ZONE, zone)
        .replace("MYT", zone)
}

pub fn post(bytes: &[u8], protocol: Option<&str>, zone: &str) -> Reply {
    let msg = match json::loads(bytes, JSON_DEPTH) {
        Ok(v) => v,
        // ADR-024 exempts only the CPython parser's diagnostic.
        Err(DecodeError::Syntax) => return error(400, -32700, "Parse error: Invalid JSON"),
        Err(_) => return error(500, -32603, "Error handling POST request"),
    };
    let id = match validation::envelope(&msg) {
        Ok(id) => id,
        Err(message) => return error(400, -32602, &message),
    };
    let method = msg.get("method").and_then(string).unwrap_or_default();
    if (id.is_none() || method != "initialize")
        && let Some(version) = protocol
        && !VERSIONS.contains(&version)
    {
        return Reply::Versions(error_body(
            -32600,
            &format!(
                "Bad Request: Unsupported protocol version: {version}. Supported versions: {}",
                VERSIONS.join(", ")
            ),
        ));
    }
    let Some(id) = id else {
        return Reply::Http(202, String::new());
    };
    let params = msg.get("params");
    let get = |key: &str| params.as_ref().and_then(|p| p.get(key));
    let text = |key: &str| get(key).and_then(string);
    let invalid = || {
        crate::audit::rejected("mcp_parse");
        event(
            &id,
            "error",
            r#"{"code":-32602,"message":"Invalid request parameters","data":""}"#,
        )
    };
    let result = |body: &str| event(&id, "result", body);
    let fault = |code: i32, message: String| {
        crate::audit::rejected("mcp_parse");
        event(
            &id,
            "error",
            &object!({"code":code,"message":message}).to_string(),
        )
    };
    // A recursion error when the SDK formats the incoming request closes
    // the already-open stream. Pydantic rejects shallower nesting while
    // serializing a field of the request model (including extra fields).
    if bytes.len() >= SESSION_DEPTH * 2 {
        if bytes.len() >= MODEL_REPR_DEPTH * 2 && json::value_repr(&msg, MODEL_REPR_DEPTH).is_err()
        {
            crate::audit::rejected("mcp_parse");
            return Reply::Event(String::new());
        }
        let too_deep = |v: &Decoded| json::value_repr(v, SESSION_DEPTH).is_err();
        let extra = msg.items().into_iter().flatten().any(|(key, v)| {
            !key.iter().copied().eq("params".chars().map(u32::from)) && too_deep(&v)
        });
        if extra
            || params
                .as_ref()
                .and_then(Decoded::items)
                .into_iter()
                .flatten()
                .any(|(_, v)| too_deep(&v))
        {
            return invalid();
        }
    }
    if params
        .as_ref()
        .is_some_and(|p| !validation::request_params(p))
    {
        return invalid();
    }
    if method.ends_with("/list")
        && get("cursor").is_some_and(|v| !v.is_null() && v.string_codes().is_none())
    {
        return invalid();
    }
    let uri = || text("uri").and_then(|v| reqwest::Url::parse(&v).ok());
    match method.as_str() {
        "initialize" => {
            let (Some(version), Some(client), Some(cap)) = (
                text("protocolVersion"),
                get("clientInfo"),
                get("capabilities"),
            ) else {
                return invalid();
            };
            if client.get("name").and_then(string).is_none()
                || client.get("version").and_then(string).is_none()
                || cap.items().is_none()
            {
                return invalid();
            }
            let init = in_zone(INIT, zone);
            if VERSIONS.contains(&version.as_str()) {
                result(&init.replacen(VERSIONS[3], &version, 1))
            } else {
                result(&init)
            }
        }
        "ping" => result("{}"),
        "logging/setLevel"
            if matches!(
                text("level").as_deref(),
                Some(
                    "debug"
                        | "info"
                        | "notice"
                        | "warning"
                        | "error"
                        | "critical"
                        | "alert"
                        | "emergency"
                )
            ) =>
        {
            result("{}")
        }
        "prompts/list" => result(r#"{"prompts":[]}"#),
        "resources/list" => result(r#"{"resources":[]}"#),
        "resources/templates/list" => result(r#"{"resourceTemplates":[]}"#),
        "tools/list" => result(&cards::addresses(&in_zone(TOOLS, zone))),
        "tools/call" => {
            let Some(name) = text("name") else {
                return invalid();
            };
            let args = get("arguments").filter(|v| !v.is_null());
            if args.as_ref().is_some_and(|v| v.items().is_none()) {
                return invalid();
            }
            let call = if name == cards::LOAD {
                Card::request(args).map(|(tool, card)| (tool, Some(card)))
            } else {
                validation::tool(&name, args).map(|tool| (tool, None))
            };
            match call {
                Ok((tool, card)) => Reply::Invoke { id, tool, card },
                Err(message) => {
                    crate::audit::rejected(
                        validation::known_tool(&name)
                            .and_then(|t| t["name"].as_str())
                            .unwrap_or("unknown_tool"),
                    );
                    failure(&id, &message)
                }
            }
        }
        "prompts/get"
            if let Some(name) = text("name")
                && params.as_ref().is_some_and(validation::arguments) =>
        {
            fault(0, format!("Unknown prompt: {}", repr(&name)))
        }
        "resources/read" if let Some(uri) = uri() => match cards::page(uri.as_str()) {
            Some(page) => result(&page),
            None => fault(
                -32002,
                format!(
                    "Resource not found: Unknown resource: {}",
                    repr(uri.as_str())
                ),
            ),
        },
        "tasks/list" => fault(-32601, "Method not found".into()),
        "tasks/get" | "tasks/result" | "tasks/cancel" if text("taskId").is_some() => {
            fault(-32601, "Method not found".into())
        }
        "resources/subscribe" | "resources/unsubscribe" if uri().is_some() => {
            fault(-32601, "Method not found".into())
        }
        "completion/complete" if params.as_ref().is_some_and(validation::completion) => {
            fault(-32601, "Method not found".into())
        }
        _ => invalid(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn python_depth() -> Result<(), serde_json::Error> {
        type Case = (String, String, usize, u16, String);
        let cases: Vec<Case> = serde_json::from_str(include_str!("depth.json"))?;
        for (prefix, suffix, n, status, body) in cases {
            let data = format!("{prefix}{}0{}{suffix}", "[".repeat(n), "]".repeat(n));
            let got = match post(data.as_bytes(), None, DEFAULT_TIME_ZONE) {
                Reply::Event(s) => (200, s),
                Reply::Http(code, s) => (code, s),
                Reply::Versions(s) => (400, s),
                Reply::Invoke { .. } => (0, String::new()),
            };
            assert_eq!(got, (status, body), "{prefix} {n}");
        }
        Ok(())
    }

    #[test]
    fn texts_name_the_deployment_zone() -> Result<(), &'static str> {
        for request in [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        ] {
            let Reply::Event(body) = post(request.as_bytes(), None, "Europe/London") else {
                return Err(request);
            };
            assert_eq!(body.matches("Europe/London").count(), 2, "{request}");
            for stale in ["Kuala_Lumpur", "MYT", "UTC+8"] {
                assert!(!body.contains(stale), "{request} {stale}");
            }
        }
        Ok(())
    }

    #[test]
    fn python_transport() -> Result<(), serde_json::Error> {
        let cases: Vec<(Value, u16, String)> = serde_json::from_str(include_str!("cases.json"))?;
        // U2 (ADR-126) rewrites Python's instructions, recorded in both initialize
        // cases. Replays 0034, 0038, 0039 and 0042 check the tool descriptions.
        let python = serde_json::to_string(
            "Internal HR Leave & Payslip assistant. All employee leave requests require a preview_id from preview_leave_request before submitting.",
        )?;
        let rust = serde_json::from_str::<Value>(INIT)?["instructions"].to_string();
        let found: usize = cases.iter().map(|c| c.2.matches(&python).count()).sum();
        assert_eq!(found, 2, "Python's instructions in cases.json");
        // ADR-140 renames the server from Python's name.
        let (old, new) = (
            r#""serverInfo":{"name":"hr-leave-mcp""#,
            r#""serverInfo":{"name":"teamstead""#,
        );
        let named: usize = cases.iter().map(|c| c.2.matches(old).count()).sum();
        assert_eq!(named, 2, "Python's server name in cases.json");
        for (msg, status, body) in cases {
            let body = body.replace(&python, &rust).replace(old, new);
            let got = match post(&serde_json::to_vec(&msg)?, None, DEFAULT_TIME_ZONE) {
                Reply::Event(s) => (200, s),
                Reply::Http(code, s) => (code, s),
                Reply::Versions(s) => (400, s),
                Reply::Invoke { .. } => (0, String::new()),
            };
            assert_eq!(got, (status, body), "{msg}");
        }
        Ok(())
    }
}
