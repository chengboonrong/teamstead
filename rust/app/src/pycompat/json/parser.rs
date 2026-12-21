use super::{DecodeError, Decoded, Node, encoding};
use crate::pycompat::numbers::parse_int;
use DecodeError::Syntax;
use std::{collections::HashMap, sync::Arc};

/// Request bytes, including the BOM and encoding detection used by json.loads.
/// `max_depth` is the maximum number of enclosing arrays and objects measured
/// at this call site using a scalar leaf.
pub fn loads(body: &[u8], max_depth: usize) -> Result<Decoded, DecodeError> {
    Parser(&encoding::decode(body)?).parse(max_depth)
}

/// Already decoded Python str input (unlike bytes, a leading BOM is invalid).
pub fn loads_str(s: &str, max_depth: usize) -> Result<Decoded, DecodeError> {
    Parser(&s.chars().map(u32::from).collect::<Vec<_>>()).parse(max_depth)
}

struct Parser<'a>(&'a [u32]);

// Keep both parsing and destruction off the native call stack. Object positions
// are stable on duplicate keys, even when the later value has a different type.
enum Frame {
    Array(Vec<usize>),
    Object {
        pairs: Vec<(Arc<[u32]>, usize)>,
        positions: HashMap<Arc<[u32]>, usize>,
        key: Arc<[u32]>,
    },
}

// The C decoder constructs JSONDecodeError inside the container for malformed
// strings, keys and separators. The reference needs four spare calls here.
// A missing value instead goes through the scanner's StopIteration path.
fn structure_error(remaining: usize) -> DecodeError {
    if remaining < 4 {
        DecodeError::Recursion
    } else {
        Syntax
    }
}

fn missing_value(remaining: usize) -> DecodeError {
    if remaining == 0 {
        DecodeError::Recursion
    } else {
        Syntax
    }
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.0.first().and_then(|&c| u8::try_from(c).ok())
    }

    fn take(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.0 = &self.0[1..];
            true
        } else {
            false
        }
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.0 = &self.0[1..];
        }
    }

    fn literal(&mut self, word: &[u8], node: Node, remaining: usize) -> Result<Node, DecodeError> {
        // NaN and infinities go through the parse_constant callback.
        if remaining == 0 && matches!(node, Node::Float(_)) {
            return Err(DecodeError::Recursion);
        }
        word.iter()
            .all(|&b| self.take(b))
            .then_some(node)
            .ok_or_else(|| missing_value(remaining))
    }

    fn hex4(&mut self) -> Result<u32, DecodeError> {
        let mut number = 0;
        for _ in 0..4 {
            let c = self.peek().ok_or(Syntax)?;
            number = number * 16 + char::from(c).to_digit(16).ok_or(Syntax)?;
            self.0 = &self.0[1..];
        }
        Ok(number)
    }

    fn escape(&mut self) -> Result<u32, DecodeError> {
        let b = self.peek().ok_or(Syntax)?;
        self.0 = &self.0[1..];
        Ok(match b {
            b'"' | b'\\' | b'/' => u32::from(b),
            b'b' => 8,
            b'f' => 12,
            b'n' => 10,
            b'r' => 13,
            b't' => 9,
            b'u' => {
                let high = self.hex4()?;
                if (0xd800..=0xdbff).contains(&high) {
                    let saved = self.0;
                    if self.take(b'\\') && self.take(b'u') {
                        let low = self.hex4()?;
                        if (0xdc00..=0xdfff).contains(&low) {
                            return Ok(0x10000 + ((high - 0xd800) << 10) + low - 0xdc00);
                        }
                    }
                    self.0 = saved;
                }
                high
            }
            _ => return Err(Syntax),
        })
    }

    fn string(&mut self) -> Result<Arc<[u32]>, DecodeError> {
        if !self.take(b'"') {
            return Err(Syntax);
        }
        let mut s = Vec::new();
        while !self.take(b'"') {
            let (&c, tail) = self.0.split_first().ok_or(Syntax)?;
            self.0 = tail;
            if c < 32 {
                return Err(Syntax);
            }
            s.push(if c == u32::from(b'\\') {
                self.escape()?
            } else {
                c
            });
        }
        Ok(s.into())
    }

    fn key(&mut self) -> Result<Arc<[u32]>, DecodeError> {
        self.space();
        let key = self.string()?;
        self.space();
        if !self.take(b':') {
            return Err(Syntax);
        }
        Ok(key)
    }

    fn digits(&mut self) -> Result<(), DecodeError> {
        let n = self.0.len();
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.0 = &self.0[1..];
        }
        (self.0.len() != n).then_some(()).ok_or(Syntax)
    }

    fn number(&mut self, remaining: usize) -> Result<Node, DecodeError> {
        let start = self.0;
        if self.take(b'-') && self.peek() == Some(b'I') {
            return self.literal(b"Infinity", Node::Float(f64::NEG_INFINITY), remaining);
        }
        if !self.take(b'0') {
            self.digits().map_err(|_| missing_value(remaining))?;
        }
        let fraction = self.take(b'.');
        if fraction {
            self.digits().map_err(|_| structure_error(remaining))?;
        }
        let exponent = self.take(b'e') || self.take(b'E');
        if exponent {
            if !self.take(b'+') {
                self.take(b'-');
            }
            self.digits().map_err(|_| structure_error(remaining))?;
        }
        let token: String = start[..start.len() - self.0.len()]
            .iter()
            .map(|&c| char::from(c as u8))
            .collect();
        if fraction || exponent {
            token.parse::<f64>().map(Node::Float).map_err(|_| Syntax)
        } else {
            parse_int(&token)
                .map(Node::Integer)
                .map_err(DecodeError::Integer)
        }
    }

    fn parse(mut self, max_depth: usize) -> Result<Decoded, DecodeError> {
        let mut nodes = Vec::new();
        let mut stack = Vec::new();
        loop {
            self.space();
            let remaining = max_depth - stack.len();
            let mut node = match self.peek().ok_or_else(|| missing_value(remaining))? {
                b'n' => self.literal(b"null", Node::Null, remaining)?,
                b't' => self.literal(b"true", Node::Bool(true), remaining)?,
                b'f' => self.literal(b"false", Node::Bool(false), remaining)?,
                b'N' => self.literal(b"NaN", Node::Float(f64::NAN), remaining)?,
                b'I' => self.literal(b"Infinity", Node::Float(f64::INFINITY), remaining)?,
                b'-' | b'0'..=b'9' => self.number(remaining)?,
                b'"' => Node::String(self.string().map_err(|_| structure_error(remaining))?),
                open @ (b'[' | b'{') => {
                    if remaining == 0 {
                        return Err(DecodeError::Recursion);
                    }
                    self.0 = &self.0[1..];
                    self.space();
                    if open == b'[' {
                        if !self.take(b']') {
                            stack.push(Frame::Array(Vec::new()));
                            continue;
                        }
                        Node::Array(Vec::new())
                    } else {
                        if !self.take(b'}') {
                            stack.push(Frame::Object {
                                pairs: Vec::new(),
                                positions: HashMap::new(),
                                key: self.key().map_err(|_| structure_error(remaining - 1))?,
                            });
                            continue;
                        }
                        Node::Object(Vec::new())
                    }
                }
                _ => return Err(missing_value(remaining)),
            };
            loop {
                let remaining = max_depth - stack.len();
                let index = nodes.len();
                nodes.push(node);
                self.space();
                node = match stack.pop() {
                    None => {
                        if !self.0.is_empty() {
                            return Err(Syntax);
                        }
                        return Ok(Decoded {
                            nodes: nodes.into(),
                            index,
                        });
                    }
                    Some(Frame::Array(mut items)) => {
                        items.push(index);
                        if self.take(b',') {
                            stack.push(Frame::Array(items));
                            break;
                        }
                        if !self.take(b']') {
                            return Err(structure_error(remaining));
                        }
                        Node::Array(items)
                    }
                    Some(Frame::Object {
                        mut pairs,
                        mut positions,
                        key,
                    }) => {
                        if let Some(&pos) = positions.get(&key) {
                            pairs[pos].1 = index;
                        } else {
                            positions.insert(key.clone(), pairs.len());
                            pairs.push((key, index));
                        }
                        if self.take(b',') {
                            stack.push(Frame::Object {
                                pairs,
                                positions,
                                key: self.key().map_err(|_| structure_error(remaining))?,
                            });
                            break;
                        }
                        if !self.take(b'}') {
                            return Err(structure_error(remaining));
                        }
                        Node::Object(pairs)
                    }
                };
            }
        }
    }
}
