use chrono::{DateTime, Offset, TimeZone};
use rust_decimal::Decimal;

/// domain._d1 for the app's bounded day counts. Display preserves this scale.
pub fn days(value: Decimal) -> Decimal {
    let mut rounded = value.round_dp(1);
    rounded.rescale(1);
    rounded.set_sign_negative(value.is_sign_negative());
    rounded
}

// Python datetime and Postgres timestamps have microsecond resolution.
fn timestamp<T: TimeZone>(dt: &DateTime<T>, model: bool) -> String {
    let local = dt.naive_local();
    let mut out = local
        .format(if model { "%FT%T" } else { "%F %T" })
        .to_string();
    if dt.timestamp_subsec_micros() != 0 {
        out.push_str(&format!(".{:06}", dt.timestamp_subsec_micros()));
    }
    let offset = dt.offset().fix().local_minus_utc();
    if model && offset == 0 {
        out.push('Z');
    } else {
        let seconds = offset.unsigned_abs();
        out.push(if offset < 0 { '-' } else { '+' });
        out.push_str(&format!("{:02}:{:02}", seconds / 3600, seconds / 60 % 60));
        // Pydantic truncates sub-minute offsets. str(datetime) retains them.
        if !model && !seconds.is_multiple_of(60) {
            out.push_str(&format!(":{:02}", seconds % 60));
        }
    }
    out
}

pub fn model_datetime<T: TimeZone>(dt: &DateTime<T>) -> String {
    timestamp(dt, true)
}

pub fn admin_datetime<T: TimeZone>(dt: &DateTime<T>) -> String {
    timestamp(dt, false)
}
