// Derived from CPython 3.12.11 (PSF-2.0); see THIRD_PARTY_NOTICES.md.
// Changes: Ported the Excel dialect reader and dictionary mapping to Rust for balance imports.

//! The opening-balance CSV import (admin_domain.py:496-611) up to the database step.
//!
//! `Reader` is CPython's `_csv.c` reader (`parse_process_char`, `Reader_iternext`) for the excel
//! dialect, fed by `io.StringIO` lines; `rows` is `csv.DictReader` plus the per-row checks.
use super::decimal::parse_half_day_decimal;
use crate::pycompat::{numbers, text};
use rust_decimal::Decimal;
use std::collections::HashSet;

const FIELD_LIMIT: usize = 128 * 1024;
const NEWLINE_IN_FIELD: &str =
    "new-line character seen in unquoted field - do you need to open the file with newline=''?";

#[derive(Clone, Copy, PartialEq)]
enum State {
    StartRecord,
    StartField,
    InField,
    InQuotedField,
    QuoteInQuotedField,
    EatCrnl,
}

/// The end-of-line marker `Reader_iternext` feeds after each line.
const EOL: Option<char> = None;

struct Record {
    start_line: usize,
    fields: Vec<String>,
}

struct Reader<'a> {
    lines: std::str::SplitInclusive<'a, char>,
    next_line: usize,
    state: State,
    field: String,
    field_len: usize,
    fields: Vec<String>,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            lines: text.split_inclusive('\n'),
            next_line: 1,
            state: State::StartRecord,
            field: String::new(),
            field_len: 0,
            fields: Vec::new(),
        }
    }

    fn save_field(&mut self) {
        self.fields.push(std::mem::take(&mut self.field));
        self.field_len = 0;
    }

    fn add_char(&mut self, c: char) -> Result<(), String> {
        if self.field_len >= FIELD_LIMIT {
            return Err(format!("field larger than field limit ({FIELD_LIMIT})"));
        }
        self.field.push(c);
        self.field_len += 1;
        Ok(())
    }

    fn process(&mut self, c: Option<char>) -> Result<(), String> {
        use State::*;
        let newline = matches!(c, Some('\n' | '\r'));
        if self.state == StartRecord {
            if c == EOL {
                return Ok(());
            }
            if newline {
                self.state = EatCrnl;
                return Ok(());
            }
            self.state = StartField;
        }
        match self.state {
            StartRecord => {}
            StartField => match c {
                _ if newline || c == EOL => {
                    self.save_field();
                    self.state = if c == EOL { StartRecord } else { EatCrnl };
                }
                Some('"') => self.state = InQuotedField,
                Some(',') => self.save_field(),
                Some(ch) => {
                    self.add_char(ch)?;
                    self.state = InField;
                }
                None => {}
            },
            InField => match c {
                _ if newline || c == EOL => {
                    self.save_field();
                    self.state = if c == EOL { StartRecord } else { EatCrnl };
                }
                Some(',') => {
                    self.save_field();
                    self.state = StartField;
                }
                Some(ch) => self.add_char(ch)?,
                None => {}
            },
            InQuotedField => match c {
                None => {}
                Some('"') => self.state = QuoteInQuotedField,
                Some(ch) => self.add_char(ch)?,
            },
            QuoteInQuotedField => match c {
                Some('"') => {
                    self.add_char('"')?;
                    self.state = InQuotedField;
                }
                Some(',') => {
                    self.save_field();
                    self.state = StartField;
                }
                _ if newline || c == EOL => {
                    self.save_field();
                    self.state = if c == EOL { StartRecord } else { EatCrnl };
                }
                // Not strict: the character continues the field unquoted.
                Some(ch) => {
                    self.add_char(ch)?;
                    self.state = InField;
                }
                None => {}
            },
            EatCrnl => match c {
                _ if newline => {}
                None => self.state = StartRecord,
                Some(_) => return Err(NEWLINE_IN_FIELD.into()),
            },
        }
        Ok(())
    }

    /// One record, `None` at the end of the input, `Err` for `csv.Error`.
    fn next_record(&mut self) -> Option<Result<Record, String>> {
        let start_line = self.next_line;
        self.fields.clear();
        self.field.clear();
        self.field_len = 0;
        self.state = State::StartRecord;
        loop {
            let Some(line) = self.lines.next() else {
                if self.field_len != 0 || self.state == State::InQuotedField {
                    self.save_field();
                    break;
                }
                return None;
            };
            self.next_line += 1;
            for c in line.chars() {
                if let Err(e) = self.process(Some(c)) {
                    return Some(Err(e));
                }
            }
            if let Err(e) = self.process(EOL) {
                return Some(Err(e));
            }
            if self.state == State::StartRecord {
                break;
            }
        }
        Some(Ok(Record {
            start_line,
            fields: std::mem::take(&mut self.fields),
        }))
    }
}

#[derive(Debug, PartialEq)]
pub struct Balance {
    pub start_line: usize,
    pub employee_id: String,
    pub leave_type: String,
    pub year: i32,
    pub entitled_days: Decimal,
    /// None when the cell is empty or the column is missing: keep the stored total (B2).
    pub used_days: Option<Decimal>,
}

#[derive(Debug, PartialEq)]
pub enum CsvError {
    /// A `ValidationError`: audited, then answered with 400.
    Validation(String),
    /// `csv.Error`, which the route does not catch: a 500 with no audit row.
    Reader(String),
}

/// Rows that passed the checks and the messages of the rows that did not.
pub struct Parsed {
    pub rows: Vec<Balance>,
    pub errors: Vec<String>,
}

const HEADER: &str = "CSV header must include: employee_id, leave_type, year, entitled_days";
const REQUIRED: [&str; 4] = ["employee_id", "leave_type", "year", "entitled_days"];

/// Python dict assignment: the last value wins at the first position.
fn set<K: PartialEq, V>(d: &mut Vec<(K, V)>, k: K, v: V) {
    match d.iter_mut().find(|(key, _)| *key == k) {
        Some(slot) => slot.1 = v,
        None => d.push((k, v)),
    }
}

/// A DictReader row (None is `restkey` or `restval`) after the key and value strip.
fn clean_row(fieldnames: &[String], row: Vec<String>) -> Vec<(String, String)> {
    let mut d: Vec<(Option<&str>, Option<String>)> = Vec::new();
    let (lf, lr) = (fieldnames.len(), row.len());
    for (k, v) in fieldnames.iter().zip(row) {
        set(&mut d, Some(k), Some(v));
    }
    if lf < lr {
        set(&mut d, None, None);
    } else {
        for k in &fieldnames[lr..] {
            set(&mut d, Some(k), None);
        }
    }
    let mut out = Vec::new();
    for (k, v) in d {
        let key = k.map_or("", text::strip).to_owned();
        set(
            &mut out,
            key,
            v.as_deref().map_or("", text::strip).to_owned(),
        );
    }
    out
}

fn check_row(start_line: usize, row: &[(String, String)]) -> Result<Balance, String> {
    let get = |name: &str| {
        row.iter()
            .find(|(k, _)| k == name)
            .map_or("", |(_, v)| v.as_str())
    };
    let emp_id = get("employee_id");
    let lt_code = text::upper(get("leave_type"));
    if emp_id.is_empty() || lt_code.is_empty() {
        return Err("employee_id and leave_type are required.".into());
    }
    let year = numbers::parse_int(get("year"))?;
    let year = match year.parse::<i32>() {
        Ok(y) if (2000..=2100).contains(&y) => y,
        _ => return Err(format!("Invalid year: {year}")),
    };
    let message = |e: crate::domain::DomainError| e.message().to_owned();
    let entitled =
        parse_half_day_decimal(get("entitled_days"), "entitled_days").map_err(message)?;
    let used_str = get("used_days");
    let used = if used_str.is_empty() {
        None
    } else {
        Some(parse_half_day_decimal(used_str, "used_days").map_err(message)?)
    };
    if used.is_some_and(|used| used > entitled) {
        return Err("used_days cannot exceed entitled_days.".into());
    }
    Ok(Balance {
        start_line,
        employee_id: emp_id.to_owned(),
        leave_type: lt_code,
        year,
        entitled_days: entitled,
        used_days: used,
    })
}

/// Everything before the database: `csv_text` as the route passes it.
pub fn parse(csv_text: &str) -> Result<Parsed, CsvError> {
    let mut reader = Reader::new(csv_text.trim_start_matches('\u{feff}'));
    let fieldnames = match reader.next_record() {
        Some(Err(e)) => return Err(CsvError::Reader(e)),
        Some(Ok(header)) => header.fields,
        None => Vec::new(),
    };
    let stripped: HashSet<&str> = fieldnames.iter().map(|f| text::strip(f)).collect();
    if fieldnames.is_empty() || !REQUIRED.iter().all(|c| stripped.contains(c)) {
        return Err(CsvError::Validation(HEADER.into()));
    }
    let mut parsed = Parsed {
        rows: Vec::new(),
        errors: Vec::new(),
    };
    while let Some(record) = reader.next_record() {
        let Record { start_line, fields } = record.map_err(CsvError::Reader)?;
        if fields.is_empty() {
            continue;
        }
        let row = clean_row(&fieldnames, fields);
        if row.iter().any(|(_, v)| !v.is_empty()) {
            match check_row(start_line, &row) {
                Ok(balance) => parsed.rows.push(balance),
                Err(e) => parsed.errors.push(format!("Row {start_line}: {e}")),
            }
        }
    }
    if parsed.rows.is_empty() && parsed.errors.is_empty() {
        return Err(CsvError::Validation("CSV contains no balance rows.".into()));
    }
    Ok(parsed)
}

/// The checks against the employee and leave type tables (admin_domain.py:561-578).
pub fn check_known(
    mut parsed: Parsed,
    employees: &HashSet<String>,
    leave_types: &HashSet<String>,
) -> Result<Vec<Balance>, String> {
    let mut first = std::collections::HashMap::new();
    for row in &parsed.rows {
        let idx = row.start_line;
        if !employees.contains(&row.employee_id) {
            parsed.errors.push(format!(
                "Row {idx}: unknown employee_id '{}'",
                row.employee_id
            ));
        }
        if !leave_types.contains(&row.leave_type) {
            parsed.errors.push(format!(
                "Row {idx}: unknown leave_type '{}'",
                row.leave_type
            ));
        }
        // B2: a key twice would let a later row silently replace an earlier one.
        let key = (&row.employee_id, &row.leave_type, row.year);
        if let Some(earlier) = first.insert(key, idx) {
            first.insert(key, earlier);
            parsed.errors.push(format!(
                "Row {idx}: duplicate of row {earlier} for {}:{}:{}",
                row.employee_id, row.leave_type, row.year
            ));
        }
    }
    if parsed.errors.is_empty() {
        Ok(parsed.rows)
    } else {
        Err(format!(
            "CSV import failed (no rows applied): {}",
            parsed.errors.join("; ")
        ))
    }
}
