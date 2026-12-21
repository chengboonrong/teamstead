use super::{DomainError::Validation, Result};
use crate::pycompat::numbers;
use crate::pycompat::text::{decimal, strip};
use chrono::NaiveDate;
use std::net::{IpAddr, Ipv6Addr};
use uuid::Uuid;

pub fn normalize_ip(ip: Option<&str>) -> Option<String> {
    let ip = strip(ip?);
    if let Some((address, zone)) = ip.split_once('%') {
        if zone.is_empty() || zone.contains(['%', '/']) {
            return None;
        }
        let v6 = address.parse::<Ipv6Addr>().ok()?;
        return Some(format!("{v6}%{zone}"));
    }
    ip.parse::<IpAddr>().ok().map(|addr| addr.to_string())
}

pub fn parse_iso_date(text: &str, field: &str) -> Result<NaiveDate> {
    let shape = text.chars().count() == 10
        && text.chars().enumerate().all(|(i, c)| {
            if matches!(i, 4 | 7) {
                c == '-'
            } else {
                decimal(c).is_some()
            }
        });
    if !shape {
        return Err(Validation(format!(
            "{field} must be a strict ISO date (YYYY-MM-DD)."
        )));
    }
    // Python's regex accepts non-ASCII decimals, date.fromisoformat does not.
    if text.is_ascii()
        && !text.starts_with("0000")
        && let Ok(date) = text.parse()
    {
        return Ok(date);
    }
    Err(Validation(format!(
        "{field} is not a valid calendar date: {text}"
    )))
}

pub fn parse_uuid(text: &str, field: &str) -> Result<Uuid> {
    numbers::parse_uuid(text).ok_or_else(|| Validation(format!("{field} must be a valid UUID.")))
}

pub fn clean_reason(reason: Option<&str>) -> Option<&str> {
    reason.map(strip).filter(|s| !s.is_empty())
}

pub fn leave_type_key(input: &str) -> Result<&str> {
    clean_reason(Some(input)).ok_or_else(|| Validation("leave_type is required.".into()))
}
