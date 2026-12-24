//! Ordered JSON values. Convert model dates, datetimes, UUIDs and days to strings
//! first. The MCP model wire format is then serde_json's compact UTF-8 directly.
mod encoding;
mod parser;
use super::text::{repr, repr_codes};
pub use parser::{loads, loads_str};
use serde_json::{Number, Value};
use std::sync::Arc;

/// Use serde_json's shortest round-trip digits (including ties to even).
/// CPython switches to scientific notation one decade earlier at the low
/// end, and requires a sign and at least two digits for the exponent.
fn number(n: &Number) -> String {
    let text = n.to_string();
    if !n.is_f64() {
        return text;
    }
    if let Some((mantissa, exponent)) = text.split_once('e')
        && let Ok(exp) = exponent.parse::<i32>()
    {
        return format!("{mantissa}e{exp:+03}");
    }
    let (sign, magnitude) = match text.strip_prefix('-') {
        Some(s) => ("-", s),
        None => ("", text.as_str()),
    };
    if let Some(digits) = magnitude.strip_prefix("0.0000")
        && let Some((first, rest)) = digits.split_at_checked(1)
    {
        let dot = if rest.is_empty() { "" } else { "." };
        return format!("{sign}{first}{dot}{rest}e-05");
    }
    text
}

#[derive(Clone, Copy, PartialEq)]
pub enum Style {
    Str,
    Dumps,
    Response,
    Repr,
}

impl Style {
    fn string(self, s: &str) -> String {
        if self == Self::Repr {
            return repr(s);
        }
        let quoted = Value::String(s.into()).to_string();
        if self == Self::Response {
            return quoted;
        }
        let mut ascii = String::with_capacity(quoted.len());
        for unit in quoted.encode_utf16() {
            if unit < 127 {
                ascii.push(char::from(unit as u8));
            } else {
                ascii.push_str(&format!("\\u{unit:04x}"));
            }
        }
        ascii
    }
}

/// Each operation has its own maximum depth at the Python call site.
/// Measure it with a scalar inside nested lists.
pub trait JsonValue {
    fn render(&self, style: Style, max_depth: usize) -> Result<String, EncodeError>;
}

impl JsonValue for Value {
    fn render(&self, style: Style, max_depth: usize) -> Result<String, EncodeError> {
        render(Part::Serde(self), style, max_depth)
    }
}

pub fn dumps(value: &impl JsonValue, max_depth: usize) -> Result<String, EncodeError> {
    value.render(Style::Dumps, max_depth)
}

pub fn response(value: &impl JsonValue, max_depth: usize) -> Result<String, EncodeError> {
    value.render(Style::Response, max_depth)
}

pub fn value_repr(value: &impl JsonValue, max_depth: usize) -> Result<String, EncodeError> {
    value.render(Style::Repr, max_depth)
}

pub fn value_str(value: &impl JsonValue, max_depth: usize) -> Result<String, EncodeError> {
    value.render(Style::Str, max_depth)
}

#[derive(Debug, PartialEq)]
pub enum DecodeError {
    Syntax,
    Encoding,
    Integer(String),
    Recursion,
}

#[derive(Debug, PartialEq)]
pub enum EncodeError {
    Recursion,
    Surrogate,
    NonFinite,
}

#[derive(Debug, Clone)]
enum Node {
    Null,
    Bool(bool),
    Integer(String),
    Float(f64),
    String(Arc<[u32]>),
    Array(Vec<usize>),
    Object(Vec<(Arc<[u32]>, usize)>),
}

/// An owned view into a flat document, so deeply nested inputs drop iteratively.
/// Text is stored as Python code points, including unpaired surrogate escapes.
#[derive(Debug, Clone)]
pub struct Decoded {
    nodes: Arc<[Node]>,
    index: usize,
}

fn utf8(s: &[u32]) -> Result<String, EncodeError> {
    s.iter()
        .map(|&c| char::from_u32(c).ok_or(EncodeError::Surrogate))
        .collect()
}

impl Decoded {
    fn child(&self, index: usize) -> Self {
        Self {
            nodes: self.nodes.clone(),
            index,
        }
    }

    pub fn is_truthy(&self) -> bool {
        match &self.nodes[self.index] {
            Node::Null => false,
            Node::Bool(b) => *b,
            Node::Integer(n) => n != "0",
            Node::Float(n) => *n != 0.0,
            Node::String(s) => !s.is_empty(),
            Node::Array(elements) => !elements.is_empty(),
            Node::Object(items) => !items.is_empty(),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self.nodes[self.index], Node::Null)
    }

    pub fn string_codes(&self) -> Option<&[u32]> {
        match &self.nodes[self.index] {
            Node::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn items(&self) -> Option<impl Iterator<Item = (&[u32], Self)>> {
        let Node::Object(pairs) = &self.nodes[self.index] else {
            return None;
        };
        Some(pairs.iter().map(|(key, i)| (key.as_ref(), self.child(*i))))
    }

    pub fn get(&self, key: &str) -> Option<Self> {
        self.items()?
            .find(|(k, _)| k.iter().copied().eq(key.chars().map(u32::from)))
            .map(|(_, v)| v)
    }

    /// The same object without the keys that `keep` turns down.
    pub fn retain(&self, keep: impl Fn(&[u32]) -> bool) -> Self {
        let mut nodes = self.nodes.to_vec();
        if let Node::Object(pairs) = &mut nodes[self.index] {
            pairs.retain(|(key, _)| keep(key));
        }
        Self {
            nodes: nodes.into(),
            index: self.index,
        }
    }

    pub fn elements(&self) -> Option<impl Iterator<Item = Self> + '_> {
        let Node::Array(items) = &self.nodes[self.index] else {
            return None;
        };
        Some(items.iter().map(|i| self.child(*i)))
    }
}

impl Style {
    fn quote(self, codes: &[u32]) -> Result<String, EncodeError> {
        if self == Self::Repr {
            return Ok(repr_codes(codes.iter().copied()));
        }
        if self == Self::Response {
            return Ok(self.string(&utf8(codes)?));
        }
        // ensure_ascii=True escapes surrogate code points even if UTF-8 cannot.
        let mut out = String::from("\"");
        let mut start = 0;
        for (i, &code) in codes.iter().enumerate() {
            if (0xd800..=0xdfff).contains(&code) {
                let part = self.string(&utf8(&codes[start..i])?);
                out.push_str(&part[1..part.len() - 1]);
                out.push_str(&format!("\\u{code:04x}"));
                start = i + 1;
            }
        }
        out.push_str(&self.string(&utf8(&codes[start..])?)[1..]);
        Ok(out)
    }

    fn float(self, f: f64) -> Result<String, EncodeError> {
        if let Some(n) = Number::from_f64(f) {
            return Ok(number(&n));
        }
        if self == Self::Response {
            return Err(EncodeError::NonFinite);
        }
        let name = match (self == Self::Repr, f.is_nan()) {
            (true, true) => "nan",
            (true, false) => "inf",
            (false, true) => "NaN",
            (false, false) => "Infinity",
        };
        Ok(if f.is_sign_negative() {
            format!("-{name}")
        } else {
            name.into()
        })
    }
}

impl JsonValue for Decoded {
    fn render(&self, style: Style, max_depth: usize) -> Result<String, EncodeError> {
        render(
            Part::Parsed(&self.nodes[self.index], &self.nodes),
            style,
            max_depth,
        )
    }
}

enum Part<'a> {
    Serde(&'a Value),
    Parsed(&'a Node, &'a [Node]),
    Key(&'a [u32]),
    SerdeKey(&'a str),
    Comma,
    Close(char),
}

fn render(root: Part<'_>, mut style: Style, max_depth: usize) -> Result<String, EncodeError> {
    if style == Style::Str {
        match root {
            Part::Parsed(Node::String(s), _) => return utf8(s),
            Part::Serde(Value::String(s)) => return Ok(s.clone()),
            _ => style = Style::Repr,
        }
    }
    let (comma, colon) = if style == Style::Response {
        (",", ":")
    } else {
        (", ", ": ")
    };
    // JSONResponse checks allow_nan=False before encoding UTF-8. A later
    // invalid float takes precedence over a lone surrogate.
    let mut encoding_error = None;
    let mut quote = |out: &mut String, codes: &[u32]| match style.quote(codes) {
        Ok(s) => out.push_str(&s),
        Err(e) => encoding_error = Some(e),
    };
    let mut pending = vec![root];
    let mut out = String::new();
    let mut depth = 0;
    while let Some(part) = pending.pop() {
        // CPython's list/dict repr short-circuits empty containers before
        // entering recursion. The json encoder counts even an empty container.
        let mut open = |left, right, empty| {
            if depth >= max_depth && !(style == Style::Repr && empty) {
                return Err(EncodeError::Recursion);
            }
            depth += 1;
            out.push(left);
            pending.push(Part::Close(right));
            Ok(())
        };
        match part {
            Part::Comma => out.push_str(comma),
            Part::Close(c) => {
                depth -= 1;
                out.push(c);
            }
            Part::Key(k) => {
                quote(&mut out, k);
                out.push_str(colon);
            }
            Part::SerdeKey(k) => {
                out.push_str(&style.string(k));
                out.push_str(colon);
            }
            Part::Parsed(Node::Null, _) | Part::Serde(Value::Null) => {
                out.push_str(if style == Style::Repr { "None" } else { "null" })
            }
            Part::Parsed(Node::Bool(b), _) | Part::Serde(Value::Bool(b)) => {
                out.push_str(match (style == Style::Repr, b) {
                    (true, true) => "True",
                    (true, false) => "False",
                    (false, true) => "true",
                    (false, false) => "false",
                })
            }
            Part::Serde(Value::Number(n)) => out.push_str(&number(n)),
            Part::Serde(Value::String(s)) => out.push_str(&style.string(s)),
            Part::Parsed(Node::Integer(n), _) => out.push_str(n),
            Part::Parsed(Node::Float(f), _) => out.push_str(&style.float(*f)?),
            Part::Parsed(Node::String(s), _) => quote(&mut out, s),
            Part::Parsed(Node::Array(items), nodes) => {
                open('[', ']', items.is_empty())?;
                for (i, &child) in items.iter().enumerate().rev() {
                    pending.push(Part::Parsed(&nodes[child], nodes));
                    if i != 0 {
                        pending.push(Part::Comma);
                    }
                }
            }
            Part::Serde(Value::Array(items)) => {
                open('[', ']', items.is_empty())?;
                for (i, child) in items.iter().enumerate().rev() {
                    pending.push(Part::Serde(child));
                    if i != 0 {
                        pending.push(Part::Comma);
                    }
                }
            }
            Part::Parsed(Node::Object(pairs), nodes) => {
                open('{', '}', pairs.is_empty())?;
                for (i, (key, child)) in pairs.iter().enumerate().rev() {
                    pending.push(Part::Parsed(&nodes[*child], nodes));
                    pending.push(Part::Key(key));
                    if i != 0 {
                        pending.push(Part::Comma);
                    }
                }
            }
            Part::Serde(Value::Object(pairs)) => {
                open('{', '}', pairs.is_empty())?;
                for (i, (key, child)) in pairs.iter().enumerate().rev() {
                    pending.push(Part::Serde(child));
                    pending.push(Part::SerdeKey(key));
                    if i != 0 {
                        pending.push(Part::Comma);
                    }
                }
            }
        }
    }
    match encoding_error {
        Some(e) => Err(e),
        None => Ok(out),
    }
}
