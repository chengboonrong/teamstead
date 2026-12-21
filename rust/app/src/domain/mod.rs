//! Leave rules, response projections and transactional services. Call each check at the corresponding
//! query boundary in domain.py so a denial short-circuits the following queries.
#![expect(
    dead_code,
    reason = "The MCP, admin and reconcile callers are being wired separately"
)]

pub mod documents;
pub mod leave;
pub mod parse;
pub mod requests;
pub mod service;

use DomainError::{Forbidden, Validation};
use chrono::{DateTime, FixedOffset, NaiveDate};
use parse::{clean_reason, parse_iso_date, parse_uuid};
use rust_decimal::Decimal;
use serde::{Serialize, Serializer};
use uuid::Uuid;

type Result<T> = std::result::Result<T, DomainError>;
pub type Days = Decimal;
pub type Timestamp = DateTime<FixedOffset>;

#[derive(Debug)]
pub enum DomainError {
    Database,
    Forbidden,
    Validation(String),
    Unavailable(&'static str),
    // Python raises OverflowError after counting 9999-12-31, outside DomainError.
    Overflow,
}

impl DomainError {
    pub fn status_code(&self) -> Option<u16> {
        match self {
            Forbidden => Some(403),
            Validation(_) => Some(400),
            Self::Unavailable(_) => Some(503),
            Self::Database | Self::Overflow => None,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Forbidden => "Access denied.",
            Validation(s) => s,
            Self::Unavailable(s) => s,
            Self::Database => "Database error.",
            Self::Overflow => "date value out of range",
        }
    }
}

pub use crate::pycompat::values::days as d1;

fn timestamp<S: Serializer>(date: &Timestamp, out: S) -> std::result::Result<S::Ok, S::Error> {
    out.serialize_str(&crate::pycompat::values::model_datetime(date))
}

#[derive(sqlx::FromRow, Debug)]
#[cfg_attr(test, derive(serde::Deserialize, Serialize))]
pub struct Actor {
    pub id: String,
    pub work_email: String,
    pub full_name: String,
    pub department: String,
    pub status: String,
    pub reporting_manager_id: Option<String>,
    pub is_hr_admin: bool,
}

pub fn active_actor(row: Option<&Actor>, require_hr_admin: bool) -> Result<&Actor> {
    let actor = row.filter(|a| a.status == "ACTIVE").ok_or(Forbidden)?;
    if require_hr_admin && !actor.is_hr_admin {
        return Err(Forbidden);
    }
    Ok(actor)
}

pub fn employee_status(status: &str, hr_admin: bool, actor_id: Option<&str>) -> Result<()> {
    if !matches!(status, "ACTIVE" | "SUSPENDED" | "TERMINATED") {
        return Err(Validation(format!("Invalid employee status: {status}")));
    }
    if hr_admin && actor_id.is_none() {
        return Err(Forbidden);
    }
    Ok(())
}

/// Compound targets for yearly lists, payslip downloads and status changes.
pub fn audit_target(employee: &str, key: impl std::fmt::Display) -> String {
    format!("{employee}:{key}")
}

/// Whether to revoke the employee's sessions and OAuth grants, and the audit target.
pub fn status_updated(updated: bool, target: &str, status: &str) -> Result<(bool, String)> {
    if !updated {
        return Err(Forbidden);
    }
    Ok((status == "TERMINATED", audit_target(target, status)))
}

pub fn approver_emails(actor: &Actor, manager: Option<String>, admins: Vec<String>) -> Vec<String> {
    if actor.reporting_manager_id.is_some() {
        manager.into_iter().collect()
    } else {
        admins
    }
}

pub fn upload_url(base: &str, id: Uuid) -> String {
    format!("{}/leave/{id}/document", base.trim_end_matches('/'))
}

pub fn payslip_url(base: &str, period_id: &str) -> String {
    format!("{}/payslips/{period_id}", base.trim_end_matches('/'))
}

#[cfg(test)]
mod tests;
