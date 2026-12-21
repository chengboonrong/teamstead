use super::*;
use chrono::{Datelike, TimeDelta};
use std::collections::HashSet;

#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(sqlx::FromRow)]
pub struct LeaveType {
    pub code: String,
    pub display_name: String,
    pub requires_document: bool,
}

/// Pass the row selected by UPPER(code) or UPPER(display_name) using leave_type_key.
/// The chat label does not participate in the lookup.
pub fn resolve_leave_type<'a>(original: &str, row: Option<&'a LeaveType>) -> Result<&'a LeaveType> {
    row.ok_or_else(|| Validation(format!("Unknown leave_type: {original}")))
}

#[derive(Clone, Copy, sqlx::FromRow)]
pub struct Period {
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub half_day: bool,
}

impl Period {
    pub fn parse(start: &str, end: &str, half_day: bool) -> Result<Self> {
        Ok(Self {
            start_date: parse_iso_date(start, "start_date")?,
            end_date: parse_iso_date(end, "end_date")?,
            half_day,
        })
    }

    /// Check before querying holidays.
    pub fn validate(&self) -> Result<()> {
        if self.end_date < self.start_date {
            return Err(Validation(
                "end_date must be on or after start_date.".into(),
            ));
        }
        if self.start_date.year() != self.end_date.year() {
            return Err(Validation(
                "Leave requests cannot span two calendar years; submit one request per year."
                    .into(),
            ));
        }
        if self.half_day && self.start_date != self.end_date {
            return Err(Validation(
                "Half-day leave requires start_date and end_date to be the same date.".into(),
            ));
        }
        Ok(())
    }

    pub fn working_days(&self, holidays: &HashSet<NaiveDate>) -> Result<Days> {
        self.validate()?;
        let mut weekdays = 0;
        for day in self
            .start_date
            .iter_days()
            .take_while(|day| *day <= self.end_date)
        {
            if day.weekday().number_from_monday() <= 5 && !holidays.contains(&day) {
                weekdays += 1;
            }
            if day.year() == 9999 && day.month() == 12 && day.day() == 31 {
                return Err(DomainError::Overflow);
            }
        }
        Ok(if self.half_day && weekdays == 1 {
            Decimal::new(5, 1)
        } else {
            d1(weekdays.into())
        })
    }
}

pub fn check_days(days: Days, preview_days: Option<Days>) -> Result<()> {
    if preview_days.is_some_and(|previous| days != d1(previous)) {
        return Err(Validation(
            "Working days changed since preview (holiday calendar updated); please preview again."
                .into(),
        ));
    }
    if days <= Decimal::ZERO {
        return Err(Validation(
            "Requested dates contain no working days.".into(),
        ));
    }
    Ok(())
}

pub fn check_own_overlap(found: bool) -> Result<()> {
    if found {
        return Err(Validation(
            "Requested dates overlap with an existing pending or approved leave request.".into(),
        ));
    }
    Ok(())
}

pub fn teammate_overlap(manager_id: Option<&str>, count: i64) -> i64 {
    if manager_id.is_none() { 0 } else { count }
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[derive(sqlx::FromRow)]
pub struct LeaveBalance {
    pub entitled_days: Days,
    pub used_days: Days,
    pub held_days: Days,
}

impl LeaveBalance {
    pub fn remaining(self) -> Days {
        d1(self.entitled_days - self.used_days - self.held_days)
    }

    pub fn item(self, code: String, display_name: String) -> LeaveBalanceItem {
        LeaveBalanceItem {
            leave_type_code: code,
            leave_type: display_name,
            entitled_days: d1(self.entitled_days),
            used_days: d1(self.used_days),
            held_days: d1(self.held_days),
            remaining_days: self.remaining(),
        }
    }
}

#[derive(Serialize)]
pub struct LeaveBalanceItem {
    leave_type_code: String,
    leave_type: String,
    entitled_days: Days,
    used_days: Days,
    held_days: Days,
    remaining_days: Days,
}

#[derive(Serialize)]
pub struct LeaveBalanceListResponse<Year> {
    pub year: Year,
    pub balances: Vec<LeaveBalanceItem>,
}

fn available(balance: Option<LeaveBalance>, name: &str, year: i32) -> Result<Days> {
    balance
        .map(LeaveBalance::remaining)
        .ok_or_else(|| Validation(format!("No {name} balance configured for {year}.")))
}

fn insufficient(remaining: Days, requested: Days) -> DomainError {
    Validation(format!(
        "Insufficient balance: {remaining} days remaining, {requested} days requested."
    ))
}

pub struct Quote {
    pub period: Period,
    pub working_days: Days,
    pub before: Days,
    pub after: Days,
}

impl Quote {
    pub fn new(
        period: Period,
        working_days: Days,
        name: &str,
        balance: Option<LeaveBalance>,
    ) -> Result<Self> {
        let before = available(balance, name, period.start_date.year())?;
        let after = d1(before - working_days);
        if after < Decimal::ZERO {
            return Err(insufficient(before, working_days));
        }
        Ok(Self {
            period,
            working_days,
            before,
            after,
        })
    }

    pub fn response(
        self,
        preview_id: Uuid,
        expires_at: Timestamp,
        lt: &LeaveType,
        overlap: i64,
    ) -> LeavePreviewResponse {
        LeavePreviewResponse {
            preview_id,
            expires_at,
            leave_type: lt.display_name.clone(),
            start_date: self.period.start_date,
            end_date: self.period.end_date,
            half_day: self.period.half_day,
            working_days: self.working_days,
            remaining_balance_before: self.before,
            remaining_balance_after: self.after,
            requires_document: lt.requires_document,
            teammate_overlap_count: overlap,
        }
    }
}

#[derive(Serialize)]
pub struct LeavePreviewResponse {
    preview_id: Uuid,
    #[serde(serialize_with = "timestamp")]
    expires_at: Timestamp,
    leave_type: String,
    start_date: NaiveDate,
    end_date: NaiveDate,
    half_day: bool,
    working_days: Days,
    remaining_balance_before: Days,
    remaining_balance_after: Days,
    requires_document: bool,
    teammate_overlap_count: i64,
}

pub fn preview_expiry(now: Timestamp) -> Result<Timestamp> {
    now.checked_add_signed(TimeDelta::minutes(10))
        .filter(|d| d.year() <= 9999)
        .ok_or(DomainError::Overflow)
}

pub fn require_owner(actor: &str, owner: Option<&str>) -> Result<()> {
    if owner != Some(actor) {
        return Err(Forbidden);
    }
    Ok(())
}

/// Only after both idempotency checks and the locked preview ownership check.
pub fn check_expiry(now: Timestamp, expires_at: Timestamp) -> Result<()> {
    if now > expires_at {
        return Err(Validation(
            "Preview has expired; please preview the leave request again.".into(),
        ));
    }
    Ok(())
}

pub fn current_leave_type(row: Option<&LeaveType>) -> Result<&LeaveType> {
    row.ok_or_else(|| Validation("Leave type is no longer available.".into()))
}

pub fn check_hold(balance: Option<LeaveBalance>, name: &str, year: i32, days: Days) -> Result<()> {
    let remaining = available(balance, name, year)?;
    if remaining < days {
        return Err(insufficient(remaining, days));
    }
    Ok(())
}
