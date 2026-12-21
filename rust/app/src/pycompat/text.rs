use super::tables::*;

pub fn strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
}

// Each Unicode Nd set is ten consecutive digits starting at its zero.
pub fn decimal(c: char) -> Option<u32> {
    let n = c as u32;
    let index = ZEROS.partition_point(|&zero| zero <= n).checked_sub(1)?;
    let digit = n - ZEROS[index];
    (digit < 10).then_some(digit)
}

pub fn isdecimal(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| decimal(c).is_some())
}

fn contains(ranges: &[(u32, u32, u32)], c: char) -> bool {
    let n = c as u32;
    let i = ranges.partition_point(|&(_, end, _)| end < n);
    ranges
        .get(i)
        .is_some_and(|&(start, _, step)| n >= start && (n - start).is_multiple_of(step))
}

fn map_case(c: char, upper: bool, out: &mut String) {
    let (ranges, expansions) = if upper {
        (UPPER, UPPER_EXPANSIONS)
    } else {
        (LOWER, LOWER_EXPANSIONS)
    };
    let n = c as u32;
    let i = ranges.partition_point(|&(_, end, _, _)| end < n);
    if let Some(&(start, _, step, delta)) = ranges.get(i)
        && n >= start
        && (n - start).is_multiple_of(step)
        && let Some(mapped) = char::from_u32(n.wrapping_add_signed(delta))
    {
        out.push(mapped);
    } else if let Ok(i) = expansions.binary_search_by_key(&n, |&(code, _)| code) {
        out.push_str(expansions[i].1);
    } else {
        out.push(c);
    }
}

pub fn upper(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_uppercase();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        map_case(c, true, &mut out);
    }
    out
}

fn next_cased(mut chars: impl Iterator<Item = char>) -> bool {
    chars
        .find(|&c| !contains(IGNORABLE, c))
        .is_some_and(|c| contains(CASED, c))
}

pub fn lower(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(s.len());
    for (i, c) in s.char_indices() {
        // Final_Sigma is Unicode's only language-independent contextual mapping.
        if c == 'Σ'
            && next_cased(s[..i].chars().rev())
            && !next_cased(s[i + c.len_utf8()..].chars())
        {
            out.push('ς');
        } else {
            map_case(c, false, &mut out);
        }
    }
    out
}

pub fn repr(s: &str) -> String {
    repr_codes(s.chars().map(u32::from))
}

pub(super) fn repr_codes(codes: impl Iterator<Item = u32> + Clone) -> String {
    let quote = if !codes.clone().any(|c| c == u32::from('\''))
        || codes.clone().any(|c| c == u32::from('"'))
    {
        '\''
    } else {
        '"'
    };
    let mut out = String::new();
    out.push(quote);
    for code in codes {
        let Some(c) = char::from_u32(code) else {
            out.push_str(&format!("\\u{code:04x}"));
            continue;
        };
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\\' => out.push_str("\\\\"),
            _ if c == quote => {
                out.push('\\');
                out.push(c);
            }
            _ if contains(NONPRINTABLE, c) => {
                let n = c as u32;
                out.push_str(&match n {
                    0..=0xff => format!("\\x{n:02x}"),
                    0x100..=0xffff => format!("\\u{n:04x}"),
                    _ => format!("\\U{n:08x}"),
                });
            }
            _ => out.push(c),
        }
    }
    out.push(quote);
    out
}
