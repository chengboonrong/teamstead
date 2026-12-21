//! json.loads(bytes) uses json.detect_encoding and the surrogatepass error handler.
use super::DecodeError::{self, Encoding};

fn utf8(mut bytes: &[u8]) -> Result<Vec<u32>, DecodeError> {
    let mut out = Vec::with_capacity(bytes.len());
    // Rust rejects UTF-8 encodings of surrogates. Preserve them as individual
    // code points, without merging adjacent halves like a JSON escape pair.
    loop {
        let valid = match std::str::from_utf8(bytes) {
            Ok(s) => {
                out.extend(s.chars().map(u32::from));
                return Ok(out);
            }
            Err(e) => e.valid_up_to(),
        };
        let (prefix, tail) = bytes.split_at(valid);
        out.extend(
            std::str::from_utf8(prefix)
                .map_err(|_| Encoding)?
                .chars()
                .map(u32::from),
        );
        let [0xed, a @ 0xa0..=0xbf, b @ 0x80..=0xbf, rest @ ..] = tail else {
            return Err(Encoding);
        };
        out.push(0xd000 + (u32::from(*a & 63) << 6) + u32::from(*b & 63));
        bytes = rest;
    }
}

pub(super) fn decode(raw: &[u8]) -> Result<Vec<u32>, DecodeError> {
    let (bytes, width, little) = match raw {
        [0, 0, 0xfe, 0xff, tail @ ..] => (tail, 4, false),
        [0xff, 0xfe, 0, 0, tail @ ..] => (tail, 4, true),
        [0xff, 0xfe, tail @ ..] => (tail, 2, true),
        [0xfe, 0xff, tail @ ..] => (tail, 2, false),
        [0xef, 0xbb, 0xbf, tail @ ..] => return utf8(tail),
        [0, 0, _, _, ..] => (raw, 4, false),
        [0, _] | [0, _, _, _, ..] => (raw, 2, false),
        [_, 0, 0, 0, ..] => (raw, 4, true),
        [_, 0] | [_, 0, _, _, ..] => (raw, 2, true),
        _ => return utf8(raw),
    };
    if !bytes.len().is_multiple_of(width) {
        return Err(Encoding);
    }
    if width == 2 {
        let units = bytes.as_chunks::<2>().0.iter().map(|&b| {
            if little {
                u16::from_le_bytes(b)
            } else {
                u16::from_be_bytes(b)
            }
        });
        return Ok(char::decode_utf16(units)
            .map(|r| r.map_or_else(|e| u32::from(e.unpaired_surrogate()), u32::from))
            .collect());
    }
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&b| {
            let n = if little {
                u32::from_le_bytes(b)
            } else {
                u32::from_be_bytes(b)
            };
            (n <= 0x10ffff).then_some(n).ok_or(Encoding)
        })
        .collect()
}
