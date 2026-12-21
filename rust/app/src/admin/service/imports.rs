//! U9: review the proposed changes without storing the uploaded files. Confirmation
//! resubmits the original bytes and claims the corresponding unexpired review once.
use super::*;
use aws_lc_rs::digest::{SHA256, digest};

fn sha256(bytes: &[u8]) -> String {
    hex_digest(digest(&SHA256, bytes).as_ref())
}

fn hex_digest(hash: &[u8]) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

fn binding(terms: &impl serde::Serialize) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(terms).map_err(|_| DomainError::Database)?;
    Ok(digest(&SHA256, &bytes).as_ref().to_vec())
}

async fn issue(tx: &mut PgConnection, actor: &Actor, binding: &[u8]) -> Result<Uuid> {
    sqlx::query("DELETE FROM import_reviews WHERE expires_at <= clock_timestamp()")
        .execute(&mut *tx)
        .await?;
    Ok(sqlx::query_scalar(
        "INSERT INTO import_reviews (actor_id,binding) VALUES ($1,$2) RETURNING id",
    )
    .bind(&actor.id)
    .bind(binding)
    .fetch_one(tx)
    .await?)
}

fn stale() -> DomainError {
    Validation("This review is missing, expired, already used or no longer matches. Review the import again.".into())
}

// The delete takes the review lock. Until commit, a mismatch rolls it back.
async fn claim(
    tx: &mut PgConnection,
    actor: &Actor,
    version: &str,
) -> Result<(Vec<u8>, DateTime<Utc>)> {
    let id = Uuid::parse_str(version).map_err(|_| stale())?;
    sqlx::query_as(
        "DELETE FROM import_reviews WHERE id=$1 AND actor_id=$2
         AND expires_at > clock_timestamp() RETURNING binding, expires_at",
    )
    .bind(id)
    .bind(&actor.id)
    .fetch_optional(tx)
    .await?
    .ok_or_else(stale)
}

async fn unexpired(tx: &mut PgConnection, expires: DateTime<Utc>) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT $1 > clock_timestamp()")
        .bind(expires)
        .fetch_one(tx)
        .await?)
}

/// Lock the actor with the owners in employee order (ADR-118), before any balance or payslip.
async fn lock_people(tx: &mut PgConnection, actor: &Actor, owners: &[&str]) -> Result<()> {
    let locked: Vec<(String, bool)> = sqlx::query_as(
        "SELECT id, status='ACTIVE' AND is_hr_admin FROM employees
         WHERE id = ANY($1) OR id=$2 ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(owners)
    .bind(&actor.id)
    .fetch_all(tx)
    .await?;
    if !locked.iter().any(|(id, hr)| id == &actor.id && *hr) {
        return Err(Forbidden);
    }
    let expected = owners.len() + usize::from(!owners.contains(&actor.id.as_str()));
    if locked.len() != expected {
        return Err(stale());
    }
    Ok(())
}

async fn known(pool_tx: &mut PgConnection, sql: &'static str) -> Result<HashSet<String>> {
    Ok(sqlx::query_scalar::<_, String>(sql)
        .fetch_all(pool_tx)
        .await?
        .into_iter()
        .collect())
}

// One member per validated business key, even if one employee has multiple
// balances. Never copy amounts, filenames or file contents into evidence.
async fn batch_members<'a>(
    tx: &mut PgConnection,
    event: Uuid,
    rows: impl Iterator<Item = (&'a str, String)>,
) -> Result<()> {
    let (owners, keys): (Vec<_>, Vec<_>) = rows.unzip();
    sqlx::query(
        "INSERT INTO audit_batch_members(event_id,employee_id,record_key)
         SELECT $1, * FROM unnest($2::text[], $3::text[])",
    )
    .bind(event)
    .bind(owners)
    .bind(keys)
    .execute(tx)
    .await?;
    Ok(())
}

/// `import_opening_balances_csv`; `csv_text` is what the route passes.
pub async fn import_opening_balances_csv(
    pool: &PgPool,
    actor_id: &str,
    csv_text: &str,
    version: Option<&str>,
    ip: Option<&str>,
) -> std::result::Result<Value, ImportError> {
    const ACTION: &str = "admin_import_balances_csv";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let result = async {
        let parsed = match csv_import::parse(csv_text) {
            Ok(parsed) => parsed,
            Err(CsvError::Validation(m)) => return Ok(Err(Validation(m))),
            Err(CsvError::Reader(_)) => return Err(ImportError::Unhandled),
        };
        let mut tx = pool.begin().await?;
        let employees = known(&mut tx, "SELECT id FROM employees").await?;
        let types = known(&mut tx, "SELECT code FROM leave_types").await?;
        let rows = match csv_import::check_known(parsed, &employees, &types) {
            Ok(rows) => rows,
            Err(m) => return Ok(Err(Validation(m))),
        };
        // Lock order (ADR-118): employees, review, then balances in key order.
        let mut ids: Vec<&str> = rows.iter().map(|r| r.employee_id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        if let Err(e) = lock_people(&mut tx, &actor, &ids).await {
            return Ok(Err(e));
        }
        // Defer stale-review errors until all row validation has run.
        let claimed = match version {
            Some(id) => Some(claim(&mut tx, &actor, id).await),
            None => None,
        };
        let mut order: Vec<_> = rows.iter().collect();
        order.sort_by_key(|r| (&r.employee_id, &r.leave_type, r.year));
        let mut plans = Vec::new();
        let mut errors = Vec::new();
        for r in order {
            let result = plan_balance(
                &mut tx, &actor, &r.employee_id, &r.leave_type, r.year, r.entitled_days, r.used_days,
            ).await?;
            match result {
                Ok(plan) => plans.push((r, plan)),
                Err(e) => errors.push((r.start_line, e)),
            }
        }
        if !errors.is_empty() {
            errors.sort();
            let errors: Vec<_> = errors.into_iter()
                .map(|(line, e)| format!("Row {line}: {e}"))
                .collect();
            return Ok(Err(Validation(format!(
                "CSV import failed (no rows applied): {}", errors.join("; ")
            ))));
        }
        let terms: Vec<_> = plans.iter().map(|(_, p)| (&p.previous, p.used, p.held)).collect();
        let binding = binding(&("balances", sha256(csv_text.as_bytes()), terms))?;
        let target = format!("rows:{}", rows.len());
        if let Some(claimed) = claimed {
            let (expected, expires) = match claimed {
                Ok(review) => review,
                Err(e) => return Ok(Err(e)),
            };
            if expected != binding || !unexpired(&mut tx, expires).await? {
                return Ok(Err(stale()));
            }
            for (r, plan) in plans {
                save_balance(
                    &mut tx, &r.employee_id, &r.leave_type, r.year, r.entitled_days, &plan,
                ).await?;
            }
            let event = audit_ok(&mut tx, &actor, ACTION, ip, Some(&target)).await?;
            let members = rows.iter().map(|r| {
                (r.employee_id.as_str(), format!("{}:{}", r.leave_type, r.year))
            });
            batch_members(&mut tx, event, members).await?;
            tx.commit().await?;
            return Ok(Ok(json!({ "imported_count": rows.len() })));
        }
        let omissions: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM employees WHERE status='ACTIVE' AND NOT (id = ANY($1)) ORDER BY id")
            .bind(&ids).fetch_all(&mut *tx).await?;
        plans.sort_by_key(|(r, _)| r.start_line);
        let replacements = plans.iter().filter(|(_, p)| p.previous.is_some()).count();
        let amounts = |entitled, used, held| json!({
            "entitled": values::days(entitled).to_string(), "used": values::days(used).to_string(),
            "held": values::days(held).to_string()
        });
        let changes: Vec<_> = plans.iter().map(|(r, p)| json!({
            "line": r.start_line, "employee_id": r.employee_id, "leave_type": r.leave_type, "year": r.year,
            "previous": p.previous.as_ref().map(|(e, u, h, _)| amounts(*e, *u, *h)),
            "proposed": amounts(r.entitled_days, p.used, p.held), "used_omitted": r.used_days.is_none()
        })).collect();
        let version = issue(&mut tx, &actor, &binding).await?;
        audit_ok(&mut tx, &actor, "admin_review_balances_csv", ip, Some(&target)).await?;
        tx.commit().await?;
        Ok(Ok(json!({
            "status": "ready", "version": version, "count": rows.len(), "matched_count": rows.len(),
            "replacement_count": replacements, "duplicate_count": 0, "missing_count": omissions.len(),
            "omissions": omissions, "changes": changes, "errors": []
        })))
    }
    .await?;
    Ok(audited(pool, &actor, ACTION, ip, None, result).await?)
}

#[derive(Clone, Copy)]
pub struct PayslipUpload<'a> {
    pub period_id: &'a str,
    pub pay_date: &'a str,
    pub zip_bytes: &'a [u8],
    pub roster_id: &'a str,
    pub version: Option<&'a str>,
}

type PayrollRow = (String, String, Vec<u8>);

/// Only the newest committed batch for this period can authorize publication.
/// Select all its members so reconciliation can still reject mixed periods.
async fn payroll(tx: &mut PgConnection, id: Option<Uuid>, period: &str) -> Result<Vec<PayrollRow>> {
    Ok(sqlx::query_as(
        "SELECT employee_id, period_id, sha256 FROM payroll_roster
         WHERE roster_id=$1 AND roster_id=(
             SELECT roster_id FROM payroll_roster WHERE period_id=$2 ORDER BY load_order DESC LIMIT 1
         ) ORDER BY employee_id",
    )
    .bind(id)
    .bind(period)
    .fetch_all(tx)
    .await?)
}

fn roster_entries(rows: &[PayrollRow]) -> Result<Vec<zip_import::RosterEntry<'_>>> {
    rows.iter()
        .map(|(id, period, sha)| {
            Ok(zip_import::RosterEntry {
                employee_id: id,
                period,
                sha256: sha
                    .as_slice()
                    .try_into()
                    .map_err(|_| DomainError::Database)?,
            })
        })
        .collect()
}

/// `bulk_upload_payslips_zip`; `store` is the private storage's create-only `publish_bytes`.
pub async fn bulk_upload_payslips_zip(
    pool: &PgPool,
    actor_id: &str,
    upload: PayslipUpload<'_>,
    store: &mut (dyn FnMut(&str, &[u8]) -> std::io::Result<()> + Send),
    ip: Option<&str>,
) -> std::result::Result<Value, ImportError> {
    const ACTION: &str = "admin_bulk_upload_payslips";
    let actor = require_hr_admin(pool, actor_id, ACTION, ip).await?;
    let PayslipUpload {
        period_id,
        pay_date,
        zip_bytes,
        roster_id,
        version,
    } = upload;
    let period = text::strip(period_id);
    let result = async {
        let date = match zip_import::check_request(period, pay_date, zip_bytes) {
            Ok(date) => date,
            Err(e) => return Ok(Err(e)),
        };
        let scanned = match zip_import::scan(zip_bytes) {
            Ok(scanned) => scanned,
            Err(ZipError::Validation(m)) => return Ok(Err(Validation(m))),
            Err(ZipError::Crash(_)) => return Err(ImportError::Unhandled),
        };
        let mut tx = pool.begin().await?;
        let employees = known(&mut tx, "SELECT id FROM employees").await?;
        let entries = match zip_import::check_known(scanned, &employees) {
            Ok(entries) => entries,
            Err(bulk) => return Err(ImportError::Bulk(bulk)),
        };
        let mut owners: Vec<_> = entries.iter().map(|e| e.employee_id.as_str()).collect();
        owners.sort_unstable();
        let proof = Uuid::parse_str(roster_id.trim()).ok();
        let manifest = payroll(&mut tx, proof, period).await?;
        let roster = roster_entries(&manifest)?;
        let errors = if proof.is_some() && roster.is_empty() {
            vec![format!(
                "This is not the current payroll roster for {period}."
            )]
        } else {
            zip_import::reconcile(&entries, period, &roster)
                .err()
                .unwrap_or_default()
        };
        let prior = |lock: &'static str| {
            // xmin also detects a rewrite with identical bytes and pay date.
            sqlx::query_as::<_, (String, String, NaiveDate, String)>(AssertSqlSafe(format!(
                "SELECT employee_id, file_key, pay_date, xmin::text FROM payslips
                 WHERE period_id = $1 AND employee_id = ANY($2) ORDER BY employee_id{lock}"
            )))
            .bind(period)
            .bind(owners.clone())
        };
        let confirmed = prior("").fetch_all(&mut *tx).await?;
        let binding = binding(&(
            "payslips",
            period,
            date,
            sha256(zip_bytes),
            proof,
            &manifest,
            &confirmed,
        ))?;
        let Some(version) = version else {
            let version = if errors.is_empty() {
                Some(issue(&mut tx, &actor, &binding).await?)
            } else {
                None
            };
            let omissions: Vec<_> = roster
                .iter()
                .filter(|r| owners.binary_search(&r.employee_id).is_err())
                .map(|r| r.employee_id)
                .collect();
            let mut matched = 0;
            let changes: Vec<_> = entries.iter().map(|entry| {
                let previous = confirmed.iter().find(|(id, ..)| id == &entry.employee_id)
                    .map(|(_, key, date, _)| {
                        let sha = key.rsplit('/').next().and_then(|name| name.strip_suffix(".pdf"))
                            .filter(|sha| sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()));
                        json!({"pay_date": date, "sha256": sha})
                    });
                let hash = digest(&SHA256, &entry.data);
                let verified = roster.iter().any(|r| r.employee_id == entry.employee_id &&
                    r.period == period && r.sha256 == hash.as_ref());
                if verified { matched += 1; }
                json!({"employee_id": entry.employee_id, "file": entry.file_name, "verified": verified,
                    "previous": previous,
                    "proposed": {"pay_date": date, "sha256": hex_digest(hash.as_ref())}})
            }).collect();
            let target = format!("{period}:count={}", entries.len());
            insert_audit(
                &mut tx,
                SOURCE,
                "admin_review_payslips",
                Some(&actor.id),
                Some(&actor.work_email),
                ip,
                Some(&target),
                if version.is_some() { "OK" } else { "BLOCKED" },
            )
            .await?;
            tx.commit().await?;
            return Ok(Ok(json!({
                "status": if version.is_some() { "ready" } else { "blocked" }, "version": version,
                "period_id": period, "pay_date": date, "roster_id": proof, "count": entries.len(),
                "matched_count": matched, "replacement_count": confirmed.len(), "duplicate_count": 0,
                "missing_count": omissions.len(), "omissions": omissions, "changes": changes, "errors": errors
            })));
        };
        if !errors.is_empty() {
            return Ok(Err(stale()));
        }
        let expires = match claim(&mut tx, &actor, version).await {
            Ok((expected, expires)) if expected == binding => expires,
            Ok(_) => return Ok(Err(stale())),
            Err(e) => return Ok(Err(e)),
        };
        // Consume before staging, without holding employee locks across storage I/O.
        tx.commit().await?;

        // B4 (ADR-121): store every version before any reference changes. Keys are
        // per period, employee and digest, so nothing a reader can reach is overwritten.
        // Superseded versions are kept forever. Q6 keeps them recoverable until the
        // retention and backup window closes, and no retention setting is approved yet; collect
        // unreferenced versions once it is.
        let mut keys = Vec::new();
        for entry in &entries {
            let sha = sha256(&entry.data);
            let key = format!("payslips/{period}/{}/{sha}.pdf", entry.employee_id);
            store(&key, &entry.data).map_err(|_| ImportError::Unhandled)?;
            keys.push(key);
        }

        // Switch every reference with the success audit in one transaction. Lock
        // order (ADR-118): the employees, then their payslips.
        let mut tx = pool.begin().await?;
        // Wait for any payroll load before locking employees or payslips.
        sqlx::query("SELECT pg_advisory_xact_lock_shared(9009, 1)")
            .execute(&mut *tx)
            .await?;
        if let Err(e) = lock_people(&mut tx, &actor, &owners).await {
            return Ok(Err(e));
        }
        if prior(" FOR UPDATE").fetch_all(&mut *tx).await? != confirmed {
            return Ok(Err(Validation(format!(
                "Payslips for {period} changed during this upload. Upload the ZIP again."
            ))));
        }
        let current = payroll(&mut tx, proof, period).await?;
        if current != manifest
            || zip_import::reconcile(&entries, period, &roster_entries(&current)?).is_err()
            || !unexpired(&mut tx, expires).await?
        {
            return Ok(Err(stale()));
        }
        let mut ids = Vec::new();
        for (entry, key) in entries.iter().zip(&keys) {
            sqlx::query(
                "INSERT INTO payslips (employee_id, period_id, pay_date, file_key, uploaded_by, uploaded_at)
                 VALUES ($1, $2, $3, $4, $5, now())
                 ON CONFLICT (employee_id, period_id) DO UPDATE
                   SET pay_date = EXCLUDED.pay_date, file_key = EXCLUDED.file_key,
                       uploaded_by = EXCLUDED.uploaded_by, uploaded_at = now()",
            )
            .bind(&entry.employee_id)
            .bind(period)
            .bind(date)
            .bind(key)
            .bind(&actor.id)
            .execute(&mut *tx)
            .await?;
            ids.push(entry.employee_id.clone());
        }
        let target = format!("{period}:count={}", ids.len());
        let event = audit_ok(&mut tx, &actor, ACTION, ip, Some(&target)).await?;
        let members = owners.iter().map(|id| (*id, period.to_owned()));
        batch_members(&mut tx, event, members).await?;
        tx.commit().await?;
        ids.sort();
        Ok(Ok(json!({
            "period_id": period,
            "pay_date": date.to_string(),
            "uploaded_count": ids.len(),
            "employee_ids": ids,
        })))
    };
    let target = (!period.is_empty()).then_some(period);
    match result.await {
        Ok(result) => Ok(audited(pool, &actor, ACTION, ip, target, result).await?),
        // BulkUploadError is a ValidationError.
        Err(ImportError::Bulk(bulk)) => {
            audit_error(pool, &actor, ACTION, ip, target, "VALIDATION_ERROR").await?;
            Err(ImportError::Bulk(bulk))
        }
        Err(e) => Err(e),
    }
}
