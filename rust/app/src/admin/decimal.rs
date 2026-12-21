// Derived from CPython 3.12.11 (PSF-2.0), its _decimal module (BSD-2-Clause)
// and libmpdec 2.5.1 (BSD-2-Clause); see THIRD_PARTY_NOTICES.md.
// Changes: Ported decimal string conversion and exponent checks to Rust for half-day validation.

//! `_parse_half_day_decimal` (admin_domain.py:50-63) with CPython's `Decimal(str)`.
//!
//! The rules come from `_decimal.c` `numeric_as_ascii` and libmpdec's `mpd_qset_string_exact`
//! and `_mpd_check_exp`.
use crate::domain::DomainError::{self, Validation};
use crate::pycompat::text::{decimal, strip};
use rust_decimal::Decimal;

/// A finite value: `digits` without leading zeros (empty for zero) times ten to `exp`.
struct Finite {
    negative: bool,
    digits: Vec<u8>,
    exp: i128,
}

const MAX_EMAX: i128 = 999_999_999_999_999_999;
const MAX_ETINY: i128 = -MAX_EMAX - MAX_EMAX + 1;
const EXP_INF: i128 = 2_000_000_000_000_000_001;
// The default context: 28 digits, Emin -999999.
const PREC: usize = 28;
const EMIN: i128 = -999_999;
const ETINY: i128 = EMIN - PREC as i128 + 1;

/// `numeric_as_ascii(u, strip_ws=1, ignore_underscores=1)`; `None` is the empty string.
fn as_ascii(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    for c in strip(s).chars() {
        match c {
            '_' => {}
            '\u{1}'..='\u{7f}' => out.push(c),
            _ if is_space(c) => out.push(' '),
            _ => out.push(char::from_digit(decimal(c)?, 10)?),
        }
    }
    Some(out)
}

// Py_UNICODE_ISSPACE is the set that str.strip removes.
fn is_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\x1c'..='\x1f')
}

fn ignore_case_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

// scan_payload: zeros, then digits to the end.
fn payload_ok(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit())
}

/// `mpd_strtossize`: base-10 `strtoll` that must consume the whole, non-empty string.
fn exponent(s: &str) -> Option<i128> {
    let (negative, body) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut value: i128 = 0;
    for b in body.bytes() {
        value = (value * 10 + i128::from(b - b'0')).min(i128::from(i64::MAX) + 1);
    }
    // ERANGE saturates at MPD_SSIZE_MAX and MPD_SSIZE_MIN, which are accepted.
    Some(if negative {
        (-value).max(i128::from(i64::MIN))
    } else {
        value.min(i128::from(i64::MAX))
    })
}

/// `mpd_qset_string_exact`: `Err(())` is InvalidOperation, `Ok(None)` a NaN or an infinity.
fn parse(s: &str) -> Result<Option<Finite>, ()> {
    let (negative, s) = match s.as_bytes().first() {
        Some(b'+') => (false, &s[1..]),
        Some(b'-') => (true, &s[1..]),
        _ => (false, s),
    };
    if let Some(rest) = ignore_case_prefix(s, "nan").or_else(|| ignore_case_prefix(s, "snan")) {
        return if payload_ok(rest) { Ok(None) } else { Err(()) };
    }
    if let Some(rest) = ignore_case_prefix(s, "inf") {
        return if rest.is_empty() || rest.eq_ignore_ascii_case("inity") {
            Ok(None)
        } else {
            Err(())
        };
    }
    // scan_dpoint_exp
    let bytes = s.as_bytes();
    let (mut dpoint, mut exp_at, mut coeff) = (None, None, None);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                if dpoint.is_some() || exp_at.is_some() {
                    return Err(());
                }
                dpoint = Some(i);
            }
            b'e' | b'E' => {
                if exp_at.is_some() {
                    return Err(());
                }
                exp_at = Some(i);
                if matches!(bytes.get(i + 1), Some(b'+' | b'-')) {
                    i += 1;
                }
            }
            b if b.is_ascii_digit() => {
                if coeff.is_none() && exp_at.is_none() {
                    let next_digit = |k: usize| bytes.get(k).is_some_and(u8::is_ascii_digit);
                    if b != b'0'
                        || !(next_digit(i + 1)
                            || (bytes.get(i + 1) == Some(&b'.') && next_digit(i + 2)))
                    {
                        coeff = Some(i);
                    }
                }
            }
            _ => return Err(()),
        }
        i += 1;
    }
    let coeff = coeff.ok_or(())?;
    let end = exp_at.unwrap_or(bytes.len());
    let mut exp = match exp_at {
        Some(at) => exponent(&s[at + 1..]).ok_or(())?,
        None => 0,
    };
    if let Some(dp) = dpoint {
        let frac = (end - dp - 1) as i128;
        exp = (exp - frac).max(i128::from(i64::MIN));
    }
    exp = exp.min(EXP_INF);
    if exp == i128::from(i64::MIN) {
        exp += 1;
    }
    let digits: Vec<u8> = bytes[coeff..end]
        .iter()
        .filter(|b| b.is_ascii_digit())
        .map(|b| b - b'0')
        .skip_while(|&d| d == 0)
        .collect();
    // _mpd_check_exp under the max context; Clamped and Rounded fail an exact conversion.
    let adjexp = exp + digits.len().max(1) as i128 - 1;
    if adjexp > MAX_EMAX || (adjexp < -MAX_EMAX && exp < MAX_ETINY) {
        return Err(());
    }
    Ok(Some(Finite {
        negative,
        digits,
        exp,
    }))
}

fn double(digits: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(digits.len() + 1);
    let mut carry = 0;
    for &d in digits.iter().rev() {
        let v = d * 2 + carry;
        out.push(v % 10);
        carry = v / 10;
    }
    if carry > 0 {
        out.push(carry);
    }
    out.reverse();
    out
}

/// Drop the last `shift` digits with half-even rounding.
fn round_off(digits: &[u8], shift: usize) -> Vec<u8> {
    if shift > digits.len() {
        return Vec::new();
    }
    let (keep, gone) = digits.split_at(digits.len() - shift);
    let mut kept = keep.to_vec();
    let up = match gone.split_first() {
        None => false,
        Some((&first, rest)) => {
            first > 5
                || (first == 5
                    && (rest.iter().any(|&d| d != 0) || kept.last().is_some_and(|d| d % 2 == 1)))
        }
    };
    if up {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, 1);
                break;
            }
            i -= 1;
            if kept[i] == 9 {
                kept[i] = 0;
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    let lead = kept.iter().take_while(|&&d| d == 0).count();
    kept.drain(..lead);
    kept
}

/// `(val * 2) % 1 == 0` in the default context.
fn half_day(value: &Finite) -> bool {
    if value.digits.is_empty() {
        return true;
    }
    let product = double(&value.digits);
    let adjexp = value.exp + product.len() as i128 - 1;
    if adjexp < EMIN {
        // Subnormal: rounded at Etiny, so it is a multiple of one only when it rounds to zero.
        return value.exp < ETINY
            && usize::try_from(ETINY - value.exp)
                .is_ok_and(|shift| round_off(&product, shift).is_empty());
    }
    let (rounded, exp) = if product.len() > PREC {
        let shift = product.len() - PREC;
        (round_off(&product, shift), value.exp + shift as i128)
    } else {
        (product, value.exp)
    };
    if exp >= 0 {
        return true;
    }
    usize::try_from(-exp).is_ok_and(|frac| {
        frac < rounded.len() && rounded[rounded.len() - frac..].iter().all(|&d| d == 0)
    })
}

/// `_d1`: quantize to one place, half-even, keeping the sign.
fn tenths(value: &Finite) -> Decimal {
    let digits = if value.digits.is_empty() {
        Vec::new()
    } else if value.exp >= -1 {
        // Only small numbers get here: the caller rejected 10000 and above.
        let mut d = value.digits.clone();
        d.resize(d.len() + (value.exp + 1) as usize, 0);
        d
    } else {
        usize::try_from(-1 - value.exp)
            .map_or_else(|_| Vec::new(), |shift| round_off(&value.digits, shift))
    };
    let n = digits.iter().fold(0i64, |n, &d| n * 10 + i64::from(d));
    let mut out = Decimal::new(n, 1);
    out.set_sign_negative(value.negative);
    out
}

pub fn parse_half_day_decimal(raw: &str, field: &str) -> Result<Decimal, DomainError> {
    let invalid = || Validation(format!("{field} must be a valid number."));
    let text = as_ascii(raw).ok_or_else(invalid)?;
    let value = parse(&text).map_err(|()| invalid())?.ok_or_else(invalid)?;
    let zero = value.digits.is_empty();
    if value.negative && !zero {
        return Err(Validation(format!("{field} must be non-negative.")));
    }
    // The adjusted exponent is at least 4.
    if !zero && value.exp + value.digits.len() as i128 > 4 {
        return Err(Validation(format!("{field} must be less than 10000.")));
    }
    if !half_day(&value) {
        return Err(Validation(format!(
            "{field} must be in 0.5-day increments."
        )));
    }
    Ok(tenths(&value))
}
