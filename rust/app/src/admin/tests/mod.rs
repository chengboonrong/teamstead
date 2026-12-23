//! Compare with Python's answers in expected.json (see generate.py).
mod against_python;
mod balances;
mod corrections;
mod pages;
mod publication;
mod queue;
mod stranded;

use super::csv_import::{self, CsvError};
use super::decimal::parse_half_day_decimal;
use super::zip_import::{self, ZipError};
use crate::pycompat::text::strip;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;

const STALE_REVIEW: &str =
    "This review is missing, expired, already used or no longer matches. Review the import again.";

/// Called inside a timeout while the tested request runs on another connection.
async fn wait_for_lock_conflict(blocker: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    while !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT FROM pg_stat_activity
         WHERE pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
    )
    .fetch_one(&mut *blocker)
    .await?
    {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    Ok(())
}

// generate.py's fake tables.
const EMPLOYEES: [&str; 4] = ["emp-alice", "emp-bob", "emp-hr", "Ünï"];
const LEAVE_TYPES: [&str; 3] = ["ANNUAL", "SICK", "STRASSE"];

#[derive(Deserialize)]
struct Cases {
    decimal: Vec<DecimalCase>,
    csv: Vec<Outcome>,
    zip: Vec<ZipCase>,
}

#[derive(Deserialize)]
struct ZipCase {
    name: String,
    zip: String,
    period: String,
    pay_date: String,
    #[serde(flatten)]
    outcome: Outcome,
    bulk: Option<(String, Vec<String>)>,
    stored: Vec<(String, usize)>,
}

/// What Python did with one import: exactly one of the four outcome fields is set.
#[derive(Deserialize)]
struct Outcome {
    csv: Option<Vec<(String, usize)>>,
    ok: Option<Value>,
    validation: Option<String>,
    crash: Option<String>,
    writes: Vec<Vec<String>>,
}

fn set(items: &[&str]) -> HashSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[derive(Deserialize)]
struct DecimalCase {
    input: String,
    ok: Option<String>,
    error: Option<String>,
}

fn cases() -> Cases {
    serde_json::from_str(include_str!("expected.json")).expect("expected.json parses")
}

#[test]
fn half_day_decimals_match_python() {
    let cases = cases().decimal;
    assert!(cases.len() > 70);
    for case in cases {
        let got = parse_half_day_decimal(&case.input, "entitled_days")
            .map(|d| d.to_string())
            .map_err(|e| e.message().to_owned());
        let want = match (case.ok, case.error) {
            (Some(ok), None) => Ok(ok),
            (None, Some(error)) => Err(error),
            _ => panic!("bad case {:?}", case.input),
        };
        assert_eq!(got, want, "input {:?}", case.input);
    }
}

/// The duplicate-key errors `check_known` must give: every row whose normalized key
/// repeats an earlier row's, numbered as `check_known` numbers rows.
fn duplicates(text: &str) -> Vec<String> {
    let Ok(parsed) = csv_import::parse(text) else {
        return Vec::new();
    };
    let mut first = std::collections::HashMap::new();
    let mut out = Vec::new();
    for r in &parsed.rows {
        let key = format!("{}:{}:{}", r.employee_id, r.leave_type, r.year);
        match first.get(&key) {
            Some(earlier) => out.push(format!(
                "Row {}: duplicate of row {earlier} for {key}",
                r.start_line
            )),
            None => {
                first.insert(key, r.start_line);
            }
        }
    }
    out
}

#[test]
fn csv_unknown_employee_after_blank_line() {
    let parsed = csv_import::parse(concat!(
        "employee_id,leave_type,year,entitled_days\n",
        "emp-alice,ANNUAL,2027,5\n",
        "\n",
        "emp-nobody,ANNUAL,2027,5\n",
    ))
    .unwrap();
    assert_eq!(
        csv_import::check_known(parsed, &set(&EMPLOYEES), &set(&LEAVE_TYPES)).unwrap_err(),
        "CSV import failed (no rows applied): Row 4: unknown employee_id 'emp-nobody'"
    );
}

#[test]
fn csv_errors_use_record_starts_across_quoted_lines() {
    let parsed = csv_import::parse(concat!(
        "employee_id,leave_type,year,entitled_days,note\r\n",
        "\r\n",
        "emp-alice,annual,2027,5,\"two\r\nlines\"\r\n",
        "emp-bob,SICK,1999,5,\"two\r\nlines\"\r\n",
        "emp-alice,ANNUAL,2027,7,duplicate\r\n",
        "emp-bob,NOPE,2027,5,unknown",
    ))
    .unwrap();
    assert_eq!(
        csv_import::check_known(parsed, &set(&EMPLOYEES), &set(&LEAVE_TYPES)).unwrap_err(),
        concat!(
            "CSV import failed (no rows applied): Row 5: Invalid year: 1999; ",
            "Row 7: duplicate of row 3 for emp-alice:ANNUAL:2027; ",
            "Row 8: unknown leave_type 'NOPE'",
        )
    );
}

// The CSV fixtures in expected.json have no name field. Identify the two U9
// exceptions by their full input so another case can never inherit a rewrite.
fn csv_validation_expected(input: &str, python: String) -> String {
    const MIXED_ROW_ERRORS: &str = concat!(
        "employee_id,leave_type,year,entitled_days,used_days\n",
        "emp-alice,ANNUAL,1999,10,\nemp-alice,ANNUAL,2027,10.25,\n",
        "emp-alice,ANNUAL,2027,5,6\n,ANNUAL,2027,5,\n",
        "emp-nobody,ANNUAL,2027,5,\nemp-alice,ANNUAL,20x7,5,\n",
    );
    const UNKNOWN_IDS_AND_TYPES: &str = concat!(
        "employee_id,leave_type,year,entitled_days,used_days\n",
        "emp-nobody,NOPE,2027,2,\nemp-bob,NOPE,2027,2,\n",
        "emp-alice,ANNUAL,2027,x,\nemp-nobody,ANNUAL,2027,2,\n",
    );
    let (old, physical) = match input {
        MIXED_ROW_ERRORS => (2, 6),
        UNKNOWN_IDS_AND_TYPES => (4, 5),
        _ => return python,
    };
    let prefix = python
        .strip_suffix(&format!("Row {old}: unknown employee_id 'emp-nobody'"))
        .expect("Python renumbers the last unknown employee");
    format!("{prefix}Row {physical}: unknown employee_id 'emp-nobody'")
}

#[test]
fn csv_imports_match_python() {
    let cases = cases().csv;
    assert!(cases.len() > 30);
    let mut repeated = 0;
    for case in cases {
        let parts = case.csv.expect("csv input");
        let text: String = parts.iter().map(|(p, n)| p.repeat(*n)).collect();
        let shown: String = text.chars().take(80).collect();
        let got = csv_import::parse(&text).map_err(|e| match e {
            CsvError::Validation(m) => ("validation", m),
            CsvError::Reader(m) => ("crash", format!("Error: {m}")),
        });
        let got = got.and_then(|parsed| {
            csv_import::check_known(parsed, &set(&EMPLOYEES), &set(&LEAVE_TYPES))
                .map_err(|m| ("validation", m))
        });
        match got {
            Ok(rows) => {
                assert!(duplicates(&text).is_empty(), "{shown:?}");
                let want = case.ok.unwrap_or_else(|| panic!("Python failed {shown:?}"));
                assert_eq!(want["imported_count"], rows.len(), "{shown:?}");
                let writes: Vec<Vec<String>> = rows
                    .iter()
                    .map(|r| {
                        vec![
                            r.employee_id.clone(),
                            r.leave_type.clone(),
                            r.year.to_string(),
                            r.entitled_days.to_string(),
                            // Python writes 0.0 for a missing value; Rust keeps the stored total (B2).
                            r.used_days
                                .unwrap_or(rust_decimal::Decimal::new(0, 1))
                                .to_string(),
                        ]
                    })
                    .collect();
                assert_eq!(writes, case.writes, "{shown:?}");
            }
            // B2 (ADR-124) adds duplicate-key errors that Python, where the last row wins,
            // lacks. They must be exactly the repeats in this input; the rest compares as before.
            Err(("validation", m)) => {
                const PREFIX: &str = "CSV import failed (no rows applied): ";
                let errors: Vec<&str> = m
                    .strip_prefix(PREFIX)
                    .map_or(vec![m.as_str()], |e| e.split("; ").collect());
                let (dropped, rest): (Vec<&str>, Vec<&str>) = errors
                    .into_iter()
                    .partition(|e| e.contains(": duplicate of row "));
                assert_eq!(dropped, duplicates(&text), "{shown:?}");
                repeated += dropped.len();
                if rest.is_empty() {
                    assert!(case.ok.is_some(), "{shown:?}");
                } else {
                    let rest = if m.starts_with(PREFIX) {
                        format!("{PREFIX}{}", rest.join("; "))
                    } else {
                        m.clone()
                    };
                    let expected = csv_validation_expected(&text, case.validation.unwrap());
                    assert_eq!(rest, expected, "{shown:?}");
                }
            }
            Err((_, m)) => assert_eq!(Some(m), case.crash, "{shown:?}"),
        }
    }
    assert!(repeated > 0, "no Python case has a duplicate key");
}

/// Python's `zipfile` reads BZIP2 and LZMA entries. The Rust reader returns HTTP 500 (ADR-010).
const ZIP_KNOWN_DIFFERENCES: [&str; 2] = ["bzip2", "lzma"];

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}

#[test]
fn zip_uploads_match_python() {
    let cases = cases().zip;
    assert!(cases.len() > 50);
    let employees = set(&EMPLOYEES);
    let mut differences = Vec::new();
    for case in cases {
        let bytes = unhex(&case.zip);
        let period = strip(&case.period);
        let got = zip_import::check_request(period, &case.pay_date, &bytes)
            .map_err(|e| ZipError::Validation(e.message().to_owned()))
            .and_then(|date| zip_import::scan(&bytes).map(|s| (date, s)));
        let name = case.name.as_str();
        match got {
            Err(ZipError::Validation(m)) => assert_eq!(Some(m), case.outcome.validation, "{name}"),
            Err(ZipError::Crash(_)) if case.outcome.crash.is_some() => {}
            Err(ZipError::Crash(m)) => differences.push((name.to_owned(), m)),
            Ok((date, scanned)) => match zip_import::check_known(scanned, &employees) {
                Err(bulk) => assert_eq!(
                    Some((bulk.message, bulk.unmatched_files)),
                    case.bulk,
                    "{name}"
                ),
                Ok(entries) => {
                    let want = case
                        .outcome
                        .ok
                        .unwrap_or_else(|| panic!("Python failed {name}"));
                    let mut ids: Vec<&str> =
                        entries.iter().map(|e| e.employee_id.as_str()).collect();
                    ids.sort_unstable();
                    assert_eq!(want["period_id"], period, "{name}");
                    assert_eq!(want["pay_date"], date.to_string(), "{name}");
                    assert_eq!(want["employee_ids"], serde_json::json!(ids), "{name}");
                    let stored: Vec<(String, usize)> = entries
                        .iter()
                        .map(|e| {
                            (
                                format!("payslips/{period}/{}.pdf", e.employee_id),
                                e.data.len(),
                            )
                        })
                        .collect();
                    assert_eq!(stored, case.stored, "{name}");
                }
            },
        }
    }
    let names: Vec<&str> = differences.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ZIP_KNOWN_DIFFERENCES, "{differences:?}");
}

/// An archive of deflated entries, all described as `size` bytes with the CRC of `crc_of`.
/// Each entry of `offsets` lists the one local file again at that offset.
fn deflated_zip(deflated: &[u8], size: u32, crc_of: &[u8], offsets: &[u32]) -> Vec<u8> {
    let name = b"emp-alice.pdf";
    // Version, flags, method, time, date, CRC, sizes and name length: the same in both headers.
    let mut common = vec![20, 0, 0, 0, 8, 0, 0, 0, 0, 0];
    common.extend(crc32fast::hash(crc_of).to_le_bytes());
    common.extend((deflated.len() as u32).to_le_bytes());
    common.extend(size.to_le_bytes());
    common.extend((name.len() as u16).to_le_bytes());
    let mut zip = [b"PK\x03\x04", &common[..], &[0; 2], name, deflated].concat();
    let start = zip.len() as u32;
    for offset in offsets {
        zip.extend([b"PK\x01\x02\x14\x00", &common[..], &[0; 12]].concat());
        zip.extend(offset.to_le_bytes());
        zip.extend(name);
    }
    let (count, length) = (
        (offsets.len() as u16).to_le_bytes(),
        zip.len() as u32 - start,
    );
    zip.extend([b"PK\x05\x06\0\0\0\0", &count[..], &count[..]].concat());
    zip.extend([length.to_le_bytes(), start.to_le_bytes()].concat());
    zip.extend([0, 0]);
    zip
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 1024);
    flate2::Compress::new(flate2::Compression::fast(), false)
        .compress_vec(data, &mut out, flate2::FlushCompress::Sync)
        .expect("deflate");
    out
}

#[test]
fn zip_entry_is_not_inflated_past_its_stated_size() {
    let mut data = b"%PDF-".to_vec();
    data.resize(1 << 20, 0);
    // Inflating to the end reaches an invalid block and fails.
    let mut stream = deflate(&data);
    stream.push(0b111);
    let scan = |size: usize| {
        zip_import::scan(&deflated_zip(&stream, size as u32, &data[..size], &[0]))
            .map(|scanned| scanned.entries[0].data.len())
    };
    assert_eq!(scan(5), Ok(5));
    assert!(matches!(scan(data.len()), Err(ZipError::Crash(_))));
}

#[test]
fn zip_entries_cannot_share_one_file() {
    let pdf = b"%PDF-1.4";
    let mut stream = deflate(pdf);
    // An empty final block.
    stream.extend([1, 0, 0, 0xff, 0xff]);
    let scan = |offsets: &[u32]| {
        zip_import::scan(&deflated_zip(&stream, pdf.len() as u32, pdf, offsets))
            .map(|scanned| scanned.entries.len())
    };
    assert_eq!(scan(&[0]), Ok(1));
    assert_eq!(
        scan(&[0, 0]),
        Err(ZipError::Crash(
            "BadZipFile: Overlapped entries (possible zip bomb)".into()
        ))
    );
}
