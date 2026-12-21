//! The bulk payslip ZIP upload (admin_domain.py:1045-1181) up to the database step.
use super::zipfile::{self, ZipFile, period_ok};
use crate::domain::DomainError;
use crate::domain::parse::parse_iso_date;
use crate::pycompat::text;
use aws_lc_rs::digest::{SHA256, digest};
use std::collections::{BTreeMap, HashSet};

const MAX_ZIP_ENTRIES: usize = 1_000;
const MAX_SINGLE_PDF_BYTES: u64 = 10 * 1024 * 1024;
const MAX_TOTAL_ZIP_UNCOMPRESSED_BYTES: u64 = 100 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub enum ZipError {
    /// A `ValidationError`: audited, then answered with 400.
    Validation(String),
    /// Anything else `zipfile` raises, which the route does not catch: a 500 with no audit row.
    Crash(String),
}

#[derive(Debug, PartialEq)]
pub struct Payslip {
    pub employee_id: String,
    pub file_name: String,
    pub data: Vec<u8>,
}

pub struct Scanned {
    pub entries: Vec<Payslip>,
    pub unmatched: Vec<String>,
    duplicates: usize,
}

/// `BulkUploadError`: the message and the sorted, distinct unmatched names.
#[derive(Debug, PartialEq)]
pub struct BulkUploadError {
    pub message: String,
    pub unmatched_files: Vec<String>,
    pub duplicates: usize,
}

/// The checks before the archive is opened, in Python's order.
pub fn check_request(
    period: &str,
    pay_date: &str,
    zip_bytes: &[u8],
) -> Result<chrono::NaiveDate, DomainError> {
    if !period_ok(period) {
        return Err(DomainError::Validation(
            "period_id must be in YYYY-MM format (e.g. 2026-11).".into(),
        ));
    }
    let date = parse_iso_date(pay_date, "pay_date")?;
    if zip_bytes.is_empty() {
        return Err(DomainError::Validation(
            "Uploaded zip file is empty.".into(),
        ));
    }
    Ok(date)
}

/// `PurePosixPath`: its parts other than the root, and its name.
fn posix_parts(name: &str) -> Vec<&str> {
    name.split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect()
}

pub fn scan(zip_bytes: &[u8]) -> Result<Scanned, ZipError> {
    let zf = ZipFile::open(zip_bytes).map_err(|e| match e {
        zipfile::Error::Bad(_) => {
            ZipError::Validation("Uploaded file is not a valid ZIP archive.".into())
        }
        zipfile::Error::Crash(m) => ZipError::Crash(m.into()),
    })?;
    let infos: Vec<_> = zf.infolist.iter().filter(|i| !i.is_dir()).collect();
    if infos.len() > MAX_ZIP_ENTRIES {
        return Err(ZipError::Validation(
            "ZIP archive exceeds maximum entry count.".into(),
        ));
    }
    let mut scanned = Scanned {
        entries: Vec::new(),
        unmatched: Vec::new(),
        duplicates: 0,
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut total: u64 = 0;
    for info in infos {
        let parts = posix_parts(&info.filename);
        let fname = parts.last().copied().unwrap_or("");
        if parts.contains(&"__MACOSX") || fname == ".DS_Store" {
            continue;
        }
        if !text::lower(fname).ends_with(".pdf") || info.file_size > MAX_SINGLE_PDF_BYTES {
            scanned.unmatched.push(info.filename.clone());
            continue;
        }
        total += info.file_size;
        if total > MAX_TOTAL_ZIP_UNCOMPRESSED_BYTES {
            return Err(ZipError::Validation(
                "ZIP archive exceeds total uncompressed size limit.".into(),
            ));
        }
        let data = zf.read(info).map_err(|e| match e {
            zipfile::Error::Bad(m) | zipfile::Error::Crash(m) => ZipError::Crash(m.into()),
        })?;
        if data.len() as u64 > MAX_SINGLE_PDF_BYTES || !data.starts_with(b"%PDF-") {
            scanned.unmatched.push(info.filename.clone());
            continue;
        }
        let count = fname.chars().count();
        let emp_id: String = fname.chars().take(count.saturating_sub(4)).collect();
        let duplicate = seen.contains(&emp_id);
        if emp_id.is_empty() || duplicate {
            scanned.duplicates += usize::from(duplicate);
            scanned.unmatched.push(info.filename.clone());
            continue;
        }
        seen.insert(emp_id.clone());
        scanned.entries.push(Payslip {
            employee_id: emp_id,
            file_name: info.filename.clone(),
            data,
        });
    }
    if scanned.entries.is_empty() && scanned.unmatched.is_empty() {
        return Err(ZipError::Validation(
            "ZIP archive contains no payslip PDF files.".into(),
        ));
    }
    Ok(scanned)
}

/// The check against the employees table (admin_domain.py:1121-1135).
pub fn check_known(
    mut scanned: Scanned,
    employees: &HashSet<String>,
) -> Result<Vec<Payslip>, BulkUploadError> {
    for entry in &scanned.entries {
        if !employees.contains(&entry.employee_id) {
            scanned.unmatched.push(entry.file_name.clone());
        }
    }
    if scanned.unmatched.is_empty() {
        return Ok(scanned.entries);
    }
    let mut files = scanned.unmatched;
    files.sort();
    files.dedup();
    Err(BulkUploadError {
        message: format!(
            "Bulk payslip upload aborted; unmatched or invalid files: {}",
            files.join(", ")
        ),
        unmatched_files: files,
        duplicates: scanned.duplicates,
    })
}

/// One entry supplied independently by payroll, never derived from the upload.
pub struct RosterEntry<'a> {
    pub employee_id: &'a str,
    pub period: &'a str,
    pub sha256: [u8; 32],
}

/// After check_known, require an exact match to payroll for this period.
pub fn reconcile(
    entries: &[Payslip],
    period: &str,
    roster: &[RosterEntry<'_>],
) -> Result<(), Vec<String>> {
    if roster.is_empty() {
        return Err(vec!["Payroll roster required".into()]);
    }
    if !period_ok(period) {
        return Err(vec!["Invalid payroll period".into()]);
    }
    let mut errors = Vec::new();
    let mut expected = BTreeMap::new();
    for row in roster {
        let id = row.employee_id;
        if row.period != period {
            errors.push(format!("{id}: payroll period mismatch"));
        }
        if expected.insert(id, &row.sha256).is_some() {
            errors.push(format!("{id}: duplicate payroll roster entry"));
        }
    }
    for entry in entries {
        let id = entry.employee_id.as_str();
        match expected.remove(id) {
            None => errors.push(format!("{id}: missing from payroll roster")),
            Some(sha) if digest(&SHA256, &entry.data).as_ref() != sha => {
                errors.push(format!("{id}: PDF digest mismatch"));
            }
            Some(_) => {}
        }
    }
    for id in expected.keys() {
        errors.push(format!("{id}: missing PDF"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}
