use super::text::{decimal, isdecimal, repr};
use uuid::Uuid;

const MAX_DIGITS: usize = 4300;

// int() accepts Unicode White_Space, but unlike strip() it rejects ASCII 1c..1f.
fn digits(input: &str, base: u32) -> Option<String> {
    let mut result = String::new();
    let mut after_digit = false;
    for c in input.chars() {
        if c == '_' && after_digit {
            after_digit = false;
        } else {
            let d = decimal(c).or_else(|| c.to_digit(base))?;
            result.push(char::from_digit(d, base)?);
            after_digit = true;
        }
    }
    after_digit.then_some(result)
}

/// Canonical decimal spelling, including years too large for fixed-width integers.
pub fn parse_int(s: &str) -> Result<String, String> {
    let invalid = || {
        let shown: String = repr(s).chars().take(200).collect();
        format!("invalid literal for int() with base 10: {shown}")
    };
    // CPython parses through the first NUL before checking the consumed length.
    let literal = s.split('\0').next().unwrap_or_default().trim();
    let unsigned = literal.strip_prefix(['+', '-']).unwrap_or(literal);
    let digits = digits(unsigned, 10).ok_or_else(invalid)?;
    if digits.len() > MAX_DIGITS {
        return Err(format!(
            "Exceeds the limit ({MAX_DIGITS} digits) for integer string conversion: value has {} digits; use sys.set_int_max_str_digits() to increase the limit",
            digits.len()
        ));
    }
    if s.contains('\0') {
        return Err(invalid());
    }
    let magnitude = digits.trim_start_matches('0');
    Ok(if magnitude.is_empty() {
        "0".into()
    } else if literal.starts_with('-') {
        format!("-{magnitude}")
    } else {
        magnitude.into()
    })
}

/// Admin query parameters have a stricter grammar than the CSV and form fields.
pub fn query_number(s: &str) -> Option<String> {
    if s.chars().count() > MAX_DIGITS || !isdecimal(s) {
        return None;
    }
    parse_int(s).ok()
}

pub fn parse_uuid(s: &str) -> Option<Uuid> {
    let cleaned = s.replace("urn:", "").replace("uuid:", "");
    let hex = cleaned.trim_matches(['{', '}']).replace('-', "");
    if hex.chars().count() != 32 {
        return None;
    }
    let literal = hex.trim();
    let unsigned = literal.strip_prefix('+').unwrap_or(literal);
    // int(..., 16) recognizes even a non-ASCII decimal zero in the prefix.
    let body = if let Some(rest) = unsigned.strip_prefix(|c| decimal(c) == Some(0))
        && let Some(rest) = rest.strip_prefix(['x', 'X'])
    {
        rest.strip_prefix('_').unwrap_or(rest)
    } else {
        unsigned
    };
    u128::from_str_radix(&digits(body, 16)?, 16)
        .ok()
        .map(Uuid::from_u128)
}
