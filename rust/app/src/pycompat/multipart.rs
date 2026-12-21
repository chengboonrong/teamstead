// Derived from Starlette 1.10.0 (BSD-3-Clause), python-multipart 0.0.34 (Apache-2.0)
// and CPython 3.14.2 (PSF-2.0) via python-multipart; see THIRD_PARTY_NOTICES.md.
// Changes: Translated the parser and callbacks to Rust with in-memory uploads.

//! Starlette 1.10's `MultiPartParser` (starlette/formparsers.py) on
//! python-multipart 0.0.34's `MultipartParser` and `parse_options_header`
//! (python_multipart/multipart.py), translated state for state.
//!
//! The body is parsed as one `write`, where Starlette writes each
//! chunk the server received. python-multipart gives the same parts for any
//! chunking of well-formed bodies; only its START state's search for `-`
//! after a leading newline looks no further than one chunk.
use super::text::{lower, repr};

/// starlette/formparsers.py:68 MultiPartException; `.0` is its message.
#[derive(Debug, PartialEq)]
pub struct MultiPartException(pub String);

/// `request.form(max_files=1000, max_fields=1000, max_part_size=1024 * 1024)`.
pub struct Limits {
    pub max_files: usize,
    pub max_fields: usize,
    pub max_part_size: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_files: 1000,
            max_fields: 1000,
            max_part_size: 1024 * 1024,
        }
    }
}

/// Starlette's UploadFile, with its bytes in memory.
#[derive(Clone, Debug, PartialEq)]
pub struct UploadFile {
    pub filename: String,
    /// The part's headers as received, names lowercased.
    pub headers: Vec<(Vec<u8>, Vec<u8>)>,
    pub data: Vec<u8>,
}

impl UploadFile {
    /// `str(upload_file)`: starlette/datastructures.py:494 `UploadFile.__repr__`, with
    /// `Headers.__repr__` (datastructures.py:585) printing a dict, or the raw byte pairs when a
    /// header name repeats.
    pub fn repr(&self) -> String {
        let mut names: Vec<&[u8]> = self.headers.iter().map(|(k, _)| k.as_slice()).collect();
        names.sort_unstable();
        names.dedup();
        let headers = if names.len() == self.headers.len() {
            let items: Vec<String> = self
                .headers
                .iter()
                .map(|(k, v)| format!("{}: {}", repr(&latin1(k)), repr(&latin1(v))))
                .collect();
            format!("{{{}}}", items.join(", "))
        } else {
            let items: Vec<String> = self
                .headers
                .iter()
                .map(|(k, v)| format!("({}, {})", bytes_repr(k), bytes_repr(v)))
                .collect();
            format!("raw=[{}]", items.join(", "))
        };
        format!(
            "UploadFile(filename={}, size={}, headers=Headers({headers}))",
            repr(&self.filename),
            self.data.len()
        )
    }
}

/// Python's `repr(bytes)`.
fn bytes_repr(raw: &[u8]) -> String {
    let quote = if raw.contains(&b'\'') && !raw.contains(&b'"') {
        b'"'
    } else {
        b'\''
    };
    let mut out = format!("b{}", char::from(quote));
    for &b in raw {
        match b {
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\\' => out.push_str("\\\\"),
            _ if b == quote => {
                out.push('\\');
                out.push(char::from(b));
            }
            0x20..0x7f => out.push(char::from(b)),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out.push(char::from(quote));
    out
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Field(String),
    File(UploadFile),
}

fn latin1(raw: &[u8]) -> String {
    raw.iter().copied().map(char::from).collect()
}

/// Back to bytes; every char came from latin-1 and lowering keeps it there.
fn latin1_bytes(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Codec {
    Utf8,
    /// latin-1 itself, an unknown name, and ascii: a strict ascii decode
    /// either succeeds or falls back to latin-1, the same text either way.
    Latin1,
}

/// `codecs.lookup(charset).name` for the codecs this app can meet; an
/// unknown name raises LookupError, which Starlette answers with latin-1.
/// Other real codecs (cp1252, utf-16, ...) are read as latin-1.
fn lookup(charset: &str) -> Codec {
    let mut name = String::new();
    for c in charset.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '.' {
            name.push(c.to_ascii_lowercase());
        } else if !name.ends_with('_') {
            name.push('_');
        }
    }
    match name.trim_matches('_') {
        "utf_8" | "utf8" | "u8" | "utf" | "utf8_ucs2" | "utf8_ucs4" | "cp65001" => Codec::Utf8,
        _ => Codec::Latin1,
    }
}

/// starlette/formparsers.py:61 `_user_safe_decode`.
fn decode(src: &[u8], codec: Codec) -> String {
    match codec {
        Codec::Utf8 => std::str::from_utf8(src).map_or_else(|_| latin1(src), str::to_owned),
        Codec::Latin1 => latin1(src),
    }
}

/// Python's index normalization for `str.find(sub, start, end)` and `count`.
fn span(len: usize, start: isize, end: Option<isize>) -> (usize, usize) {
    let norm = |i: isize| {
        if i < 0 {
            usize::try_from(i + len as isize).unwrap_or(0)
        } else {
            (i as usize).min(len)
        }
    };
    (norm(start), end.map_or(len, norm))
}

fn find(s: &[u8], sub: &[u8], start: isize, end: Option<isize>) -> isize {
    let (a, b) = span(s.len(), start, end);
    if a > b {
        return -1;
    }
    s[a..b]
        .windows(sub.len())
        .position(|w| w == sub)
        .map_or(-1, |p| (a + p) as isize)
}

fn count(s: &[u8], sub: &[u8], start: isize, end: isize) -> isize {
    let (a, b) = span(s.len(), start, Some(end));
    if a >= b {
        return 0;
    }
    let (mut n, mut i) = (0, a);
    while i + sub.len() <= b {
        if &s[i..i + sub.len()] == sub {
            n += 1;
            i += sub.len();
        } else {
            i += 1;
        }
    }
    n
}

fn strip_blank(s: &[u8]) -> &[u8] {
    let blank = |b: &u8| *b == b' ' || *b == b'\t';
    let start = s.iter().position(|b| !blank(b)).unwrap_or(s.len());
    let end = s.iter().rposition(|b| !blank(b)).map_or(start, |e| e + 1);
    &s[start..end]
}

/// python_multipart/multipart.py:192 `_parseparam`, on latin-1 bytes.
fn parseparam(value: &[u8]) -> Vec<Vec<u8>> {
    let s = [b";".as_slice(), value].concat();
    let len = s.len() as isize;
    let mut plist = Vec::new();
    let mut start: isize = 0;
    while find(&s, b";", start, None) == start {
        start += 1;
        let mut end = find(&s, b";", start, None);
        let (mut ind, mut diff) = (start, 0);
        while end > 0 {
            diff += count(&s, b"\"", ind, end) - count(&s, b"\\\"", ind, end);
            if diff % 2 == 0 {
                break;
            }
            (end, ind) = (ind, find(&s, b";", end + 1, None));
        }
        if end < 0 {
            end = len;
        }
        let (a, e) = span(s.len(), start, Some(end));
        let i = find(&s, b"=", start, Some(end));
        let f = if i == -1 {
            s.get(a..e).unwrap_or_default().to_vec()
        } else {
            let (k, v) = (i as usize, (i + 1) as usize);
            let key = latin1_bytes(&lower(&latin1(strip_blank_end(&s[a..k]))));
            [key.as_slice(), b"=", strip_blank_start(&s[v.min(e)..e])].concat()
        };
        plist.push(strip_blank(&f).to_vec());
        start = end;
    }
    plist
}

fn strip_blank_end(s: &[u8]) -> &[u8] {
    let end = s
        .iter()
        .rposition(|b| *b != b' ' && *b != b'\t')
        .map_or(0, |e| e + 1);
    &s[..end]
}

fn strip_blank_start(s: &[u8]) -> &[u8] {
    let start = s
        .iter()
        .position(|b| *b != b' ' && *b != b'\t')
        .unwrap_or(s.len());
    &s[start..]
}

fn replace(s: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    out
}

/// Header parameters as latin-1 bytes, in first-seen order.
pub type Options = Vec<(Vec<u8>, Vec<u8>)>;

/// python_multipart/multipart.py:221 `parse_options_header` on a latin-1
/// header value. Options keep dict semantics: a later key replaces the value.
pub fn parse_options_header(value: Option<&[u8]>) -> (Vec<u8>, Options) {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return (Vec::new(), Vec::new());
    };
    let lowered = |s: &[u8]| latin1_bytes(&lower(&latin1(s)));
    if !value.contains(&b';') {
        return (strip_blank(&lowered(value)).to_vec(), Vec::new());
    }
    let mut segments = parseparam(value).into_iter();
    let ctype = segments.next().unwrap_or_default();
    let mut options = Options::new();
    for segment in segments {
        let (key, val) = match segment.iter().position(|&b| b == b'=') {
            Some(i) => (segment[..i].to_vec(), segment[i + 1..].to_vec()),
            None => (segment.clone(), Vec::new()),
        };
        if key.contains(&b'*') {
            continue;
        }
        let mut val = if val.len() >= 2 && val[0] == b'"' && val[val.len() - 1] == b'"' {
            replace(
                &replace(&val[1..val.len() - 1], b"\\\\", b"\\"),
                b"\\\"",
                b"\"",
            )
        } else {
            val
        };
        if key == b"filename" && (val.get(1..3) == Some(b":\\") || val.starts_with(b"\\\\")) {
            val = val
                .rsplit(|&b| b == b'\\')
                .next()
                .unwrap_or_default()
                .to_vec();
        }
        match options.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = val,
            None => options.push((key, val)),
        }
    }
    (lowered(&ctype), options)
}

fn option<'a>(options: &'a [(Vec<u8>, Vec<u8>)], key: &[u8]) -> Option<&'a [u8]> {
    options
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_slice())
}

/// starlette/formparsers.py:52 MultipartPart.
#[derive(Default)]
struct Part {
    content_disposition: Option<Vec<u8>>,
    field_name: String,
    data: Vec<u8>,
    file: Option<UploadFile>,
    item_headers: Vec<(Vec<u8>, Vec<u8>)>,
}

/// The callbacks of starlette/formparsers.py:136 MultiPartParser.
struct Starlette<'a> {
    limits: &'a Limits,
    codec: Codec,
    part: Part,
    header_name: Vec<u8>,
    header_value: Vec<u8>,
    files: usize,
    fields: usize,
    items: Vec<(String, Item)>,
}

type Step = Result<(), MultiPartException>;

fn exception(message: impl Into<String>) -> MultiPartException {
    MultiPartException(message.into())
}

impl Starlette<'_> {
    fn on_part_begin(&mut self) {
        self.part = Part::default();
    }

    fn on_part_data(&mut self, data: &[u8]) -> Step {
        match &mut self.part.file {
            None => {
                if self.part.data.len() + data.len() > self.limits.max_part_size {
                    return Err(exception(format!(
                        "Part exceeded maximum size of {}KB.",
                        self.limits.max_part_size / 1024
                    )));
                }
                self.part.data.extend_from_slice(data);
            }
            Some(file) => file.data.extend_from_slice(data),
        }
        Ok(())
    }

    fn on_part_end(&mut self) {
        let part = std::mem::take(&mut self.part);
        let item = match part.file {
            None => Item::Field(decode(&part.data, self.codec)),
            Some(file) => Item::File(file),
        };
        self.items.push((part.field_name, item));
    }

    fn on_header_end(&mut self) {
        let field = std::mem::take(&mut self.header_name).to_ascii_lowercase();
        let value = std::mem::take(&mut self.header_value);
        if field == b"content-disposition" {
            self.part.content_disposition = Some(value.clone());
        }
        self.part.item_headers.push((field, value));
    }

    fn on_headers_finished(&mut self) -> Step {
        let (_, options) = parse_options_header(self.part.content_disposition.as_deref());
        let Some(name) = option(&options, b"name") else {
            return Err(exception(
                "The Content-Disposition header field \"name\" must be provided.",
            ));
        };
        self.part.field_name = decode(name, self.codec);
        if let Some(filename) = option(&options, b"filename") {
            self.files += 1;
            if self.files > self.limits.max_files {
                return Err(exception(format!(
                    "Too many files. Maximum number of files is {}.",
                    self.limits.max_files
                )));
            }
            self.part.file = Some(UploadFile {
                filename: decode(filename, self.codec),
                headers: self.part.item_headers.clone(),
                data: Vec::new(),
            });
        } else {
            self.fields += 1;
            if self.fields > self.limits.max_fields {
                return Err(exception(format!(
                    "Too many fields. Maximum number of fields is {}.",
                    self.limits.max_fields
                )));
            }
            self.part.file = None;
        }
        Ok(())
    }
}

const CR: u8 = b'\r';
const LF: u8 = b'\n';
const HYPHEN: u8 = b'-';
const SPACE: u8 = b' ';
const MAX_HEADER_COUNT: usize = 8;
const MAX_HEADER_SIZE: usize = 4096 + 128;
const MAX_BOUNDARY_LENGTH: usize = 256;
const FLAG_PART_BOUNDARY: u8 = 1;
const FLAG_LAST_BOUNDARY: u8 = 2;

fn token(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Start,
    StartBoundary,
    HeaderFieldStart,
    HeaderField,
    HeaderValueStart,
    HeaderValue,
    HeaderValueAlmostDone,
    HeadersAlmostDone,
    PartData,
    BoundaryPadding,
    EndBoundary,
    End,
}

#[derive(Clone, Copy)]
enum Mark {
    HeaderField,
    HeaderValue,
    PartData,
}

/// MultipartParseError: Starlette turns every one into the same message.
fn parse_error() -> MultiPartException {
    exception("Invalid multipart data.")
}

/// python_multipart/multipart.py:1142 `MultipartParser._internal_write`, one call.
fn write(data: &[u8], boundary: &[u8], cb: &mut Starlette) -> Step {
    let bl = boundary.len();
    let length = data.len();
    let (mut state, mut index, mut flags) = (State::Start, 0usize, 0u8);
    let (mut header_count, mut header_size) = (0usize, 0usize);
    let mut marks: [Option<usize>; 3] = [None; 3];
    let mut i = 0usize;

    // data_callback: emit data[mark..end_i] and drop the mark.
    let emit = |cb: &mut Starlette, marks: &mut [Option<usize>; 3], mark: Mark, end_i: usize| {
        let Some(start) = marks[mark as usize].take() else {
            return Ok(());
        };
        if end_i <= start {
            return Ok(());
        }
        let chunk = &data[start..end_i];
        match mark {
            Mark::HeaderField => cb.header_name.extend_from_slice(chunk),
            Mark::HeaderValue => cb.header_value.extend_from_slice(chunk),
            Mark::PartData => cb.on_part_data(chunk)?,
        }
        Ok(())
    };
    let advance = |size: &mut usize, amount: usize| {
        *size += amount;
        if *size > MAX_HEADER_SIZE {
            Err(parse_error())
        } else {
            Ok(())
        }
    };
    let find_from = |sub: &[u8], from: usize| {
        data[from.min(length)..]
            .windows(sub.len())
            .position(|w| w == sub)
            .map(|p| from + p)
    };

    while i < length {
        let mut c = data[i];
        match state {
            State::Start => {
                if c == CR || c == LF {
                    match find_from(b"-", i) {
                        Some(j) => {
                            i = j;
                            continue;
                        }
                        None => break,
                    }
                }
                index = 0;
                state = State::StartBoundary;
                continue;
            }
            State::StartBoundary => {
                if index == 0 && data[i..].starts_with(&boundary[2..]) {
                    index = bl - 2;
                    i += index;
                    continue;
                }
                if index == bl - 2 {
                    if c == HYPHEN {
                        state = State::EndBoundary;
                    } else if c != CR {
                        return Err(parse_error());
                    }
                    index += 1;
                } else if index == bl - 1 {
                    if c != LF {
                        return Err(parse_error());
                    }
                    index = 0;
                    cb.on_part_begin();
                    (header_count, header_size) = (0, 0);
                    state = State::HeaderFieldStart;
                } else {
                    if c != boundary[index + 2] {
                        return Err(parse_error());
                    }
                    index += 1;
                }
            }
            State::HeaderFieldStart => {
                if data[i..].starts_with(b"\r\n") {
                    cb.on_headers_finished()?;
                    marks[Mark::PartData as usize] = Some(i + 2);
                    index = 0;
                    state = State::PartData;
                    i += 2;
                    continue;
                }
                index = 0;
                if c != CR {
                    header_count += 1;
                    if header_count > MAX_HEADER_COUNT {
                        return Err(parse_error());
                    }
                    header_size = 0;
                }
                marks[Mark::HeaderField as usize] = Some(i);
                state = State::HeaderField;
                continue;
            }
            State::HeaderField => {
                if c == CR && index == 0 {
                    marks[Mark::HeaderField as usize] = None;
                    state = State::HeadersAlmostDone;
                    i += 1;
                    continue;
                }
                let colon = find_from(b":", i);
                let end = colon.unwrap_or(length);
                advance(&mut header_size, end - i + usize::from(colon.is_some()))?;
                if !data[i..end].iter().all(|&b| token(b)) {
                    return Err(parse_error());
                }
                index += end - i;
                match colon {
                    None => i = length,
                    Some(colon) => {
                        if index == 0 {
                            return Err(parse_error());
                        }
                        i = colon;
                        emit(cb, &mut marks, Mark::HeaderField, i)?;
                        state = State::HeaderValueStart;
                    }
                }
            }
            State::HeaderValueStart => {
                if c == SPACE {
                    advance(&mut header_size, 1)?;
                    i += 1;
                    continue;
                }
                marks[Mark::HeaderValue as usize] = Some(i);
                state = State::HeaderValue;
                continue;
            }
            State::HeaderValue => {
                let cr = find_from(b"\r", i);
                advance(&mut header_size, cr.unwrap_or(length) - i)?;
                match cr {
                    Some(cr) => {
                        i = cr;
                        emit(cb, &mut marks, Mark::HeaderValue, i)?;
                        cb.on_header_end();
                        header_size = 0;
                        if data[cr..].starts_with(b"\r\n") {
                            i += 1;
                            state = State::HeaderFieldStart;
                        } else {
                            state = State::HeaderValueAlmostDone;
                        }
                    }
                    None => i = length,
                }
            }
            State::HeaderValueAlmostDone => {
                if c != LF {
                    return Err(parse_error());
                }
                state = State::HeaderFieldStart;
            }
            State::HeadersAlmostDone => {
                if c != LF {
                    return Err(parse_error());
                }
                cb.on_headers_finished()?;
                marks[Mark::PartData as usize] = Some(i + 1);
                state = State::PartData;
            }
            State::PartData => {
                let prev_index = index;
                if index == 0 {
                    match find_from(boundary, i) {
                        Some(i0) => {
                            let after = i0 + bl;
                            if data[after..].starts_with(b"\r\n") {
                                emit(cb, &mut marks, Mark::PartData, i0)?;
                                cb.on_part_end();
                                cb.on_part_begin();
                                (header_count, header_size) = (0, 0);
                                state = State::HeaderFieldStart;
                                i = after + 2;
                                continue;
                            }
                            index = bl - 1;
                            i = i0 + bl - 1;
                            c = data[i];
                        }
                        None => {
                            // A partial boundary at the very end stays out of the data.
                            let from = i.max((length + 1).saturating_sub(bl));
                            if let Some(k) = data[from..].iter().rposition(|&b| b == boundary[0])
                                && boundary.starts_with(&data[from + k..])
                            {
                                index = length - (from + k);
                            }
                            i = length;
                            continue;
                        }
                    }
                }
                if index < bl {
                    if boundary[index] == c {
                        index += 1;
                    } else {
                        index = 0;
                    }
                } else if index == bl {
                    index += 1;
                    if c == CR {
                        flags |= FLAG_PART_BOUNDARY;
                    } else if c == HYPHEN {
                        flags |= FLAG_LAST_BOUNDARY;
                    } else if c == b' ' || c == b'\t' {
                        emit(cb, &mut marks, Mark::PartData, i - bl)?;
                        marks[Mark::PartData as usize] = None;
                        index = 0;
                        state = State::BoundaryPadding;
                    } else {
                        index = 0;
                    }
                } else if index == bl + 1 {
                    if flags & FLAG_PART_BOUNDARY != 0 {
                        if c == LF {
                            flags &= !FLAG_PART_BOUNDARY;
                            emit(cb, &mut marks, Mark::PartData, i - index)?;
                            cb.on_part_end();
                            cb.on_part_begin();
                            (header_count, header_size) = (0, 0);
                            index = 0;
                            state = State::HeaderFieldStart;
                            i += 1;
                            continue;
                        }
                        index = 0;
                        flags &= !FLAG_PART_BOUNDARY;
                    } else if flags & FLAG_LAST_BOUNDARY != 0 {
                        if c == HYPHEN {
                            emit(cb, &mut marks, Mark::PartData, i - index)?;
                            cb.on_part_end();
                            state = State::End;
                        } else {
                            index = 0;
                        }
                    }
                }
                if index == 0 && prev_index > 0 {
                    continue;
                }
            }
            State::BoundaryPadding => {
                if index == 0 && c == CR {
                    index = 1;
                } else if index == 1 && c == LF {
                    cb.on_part_end();
                    cb.on_part_begin();
                    (header_count, header_size) = (0, 0);
                    index = 0;
                    state = State::HeaderFieldStart;
                } else if index == 1 || !(c == b' ' || c == b'\t') {
                    return Err(parse_error());
                }
            }
            State::EndBoundary => {
                if index == bl - 1 {
                    if c != HYPHEN {
                        return Err(parse_error());
                    }
                    index += 1;
                    state = State::End;
                }
            }
            State::End => break,
        }
        i += 1;
    }
    emit(cb, &mut marks, Mark::HeaderField, length)?;
    emit(cb, &mut marks, Mark::HeaderValue, length)?;
    emit(cb, &mut marks, Mark::PartData, length - index)
}

/// starlette/formparsers.py:235 `MultiPartParser.parse` for a buffered body.
/// `content_type` is the request's Content-Type header, as received.
pub fn parse(
    content_type: &[u8],
    body: &[u8],
    limits: &Limits,
) -> Result<Vec<(String, Item)>, MultiPartException> {
    let (_, params) = parse_options_header(Some(content_type));
    let codec = option(&params, b"charset").map_or(Codec::Utf8, |c| lookup(&latin1(c)));
    let Some(boundary) = option(&params, b"boundary") else {
        return Err(exception("Missing boundary in multipart."));
    };
    if boundary.len() > MAX_BOUNDARY_LENGTH {
        return Err(parse_error());
    }
    let boundary = [b"\r\n--".as_slice(), boundary].concat();
    let mut cb = Starlette {
        limits,
        codec,
        part: Part::default(),
        header_name: Vec::new(),
        header_value: Vec::new(),
        files: 0,
        fields: 0,
        items: Vec::new(),
    };
    write(body, &boundary, &mut cb)?;
    Ok(cb.items)
}
