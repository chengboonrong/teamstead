//! Share actor checks and audit transactions across the chat, browser and jobs.
use super::*;
use sqlx::{PgConnection, PgPool};

impl From<sqlx::Error> for DomainError {
    fn from(error: sqlx::Error) -> Self {
        // B2 (ADR-124): a balance row that broke a rule before revision 0004 rejects any
        // write that leaves it broken. Every writer converts here, so all answer 400.
        if let sqlx::Error::Database(e) = &error
            && e.code().as_deref() == Some("23514")
            && matches!(
                e.constraint(),
                Some("leave_balances_nonnegative" | "leave_balances_within_entitlement")
            )
        {
            return Self::Validation(
                "This leave balance needs HR repair before it can change.".into(),
            );
        }
        Self::Database
    }
}

struct Audit<'a> {
    source: &'a str,
    action: &'a str,
    id: Option<&'a str>,
    email: Option<&'a str>,
    ip: Option<&'a str>,
}

impl Audit<'_> {
    async fn finish<T>(
        &self,
        mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
        pool: &PgPool,
        target: Option<&str>,
        result: Result<T>,
    ) -> Result<T> {
        match result {
            Ok(body) => {
                self.insert(&mut tx, target, "OK").await?;
                tx.commit().await?;
                Ok(body)
            }
            Err(error) => {
                tx.rollback().await?;
                let outcome = match error {
                    Forbidden => "FORBIDDEN",
                    Validation(_) => "VALIDATION_ERROR",
                    _ => "ERROR",
                };
                self.standalone(pool, target, outcome).await?;
                Err(error)
            }
        }
    }

    async fn insert(
        &self,
        db: &mut PgConnection,
        target: Option<&str>,
        outcome: &str,
    ) -> Result<uuid::Uuid> {
        let event = sqlx::query_scalar("INSERT INTO audit_log (source, action_name, actor_employee_id, actor_email, client_ip, target_record_id, outcome)
                     VALUES ($1,$2,$3,$4,$5::text::inet,$6,$7) RETURNING event_id")
            .bind(self.source).bind(self.action).bind(self.id).bind(self.email).bind(parse::normalize_ip(self.ip))
            .bind(crate::audit::target(self.action,target)).bind(outcome).fetch_one(db).await?;
        crate::audit::inserted(event);
        Ok(event)
    }

    async fn standalone(&self, pool: &PgPool, target: Option<&str>, outcome: &str) -> Result<()> {
        let mut tx = pool.begin().await?;
        self.insert(&mut tx, target, outcome).await?;
        tx.commit().await?;
        Ok(())
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Match LeaveDomainService._insert_audit across all audit sources"
)]
/// `LeaveDomainService._insert_audit`: an audit row on the caller's transaction.
pub(crate) async fn insert_audit(
    conn: &mut PgConnection,
    source: &str,
    action_name: &str,
    actor_employee_id: Option<&str>,
    actor_email: Option<&str>,
    client_ip: Option<&str>,
    target_record_id: Option<&str>,
    outcome: &str,
) -> Result<uuid::Uuid> {
    Audit {
        source,
        action: action_name,
        id: actor_employee_id,
        email: actor_email,
        ip: client_ip,
    }
    .insert(conn, target_record_id, outcome)
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "Match LeaveDomainService._audit_standalone across all audit sources"
)]
pub(crate) async fn audit_standalone(
    pool: &PgPool,
    source: &str,
    action_name: &str,
    actor_employee_id: Option<&str>,
    actor_email: Option<&str>,
    client_ip: Option<&str>,
    target_record_id: Option<&str>,
    outcome: &str,
) -> Result<()> {
    Audit {
        source,
        action: action_name,
        id: actor_employee_id,
        email: actor_email,
        ip: client_ip,
    }
    .standalone(pool, target_record_id, outcome)
    .await
}

pub(crate) async fn record_auth_failure(
    pool: &PgPool,
    source: &str,
    action_name: &str,
    actor_employee_id: Option<&str>,
    client_ip: Option<&str>,
) -> Result<()> {
    audit_standalone(
        pool,
        source,
        action_name,
        actor_employee_id,
        None,
        client_ip,
        None,
        "FORBIDDEN",
    )
    .await
}

pub(crate) async fn load_actor(db: &mut PgConnection, id: &str) -> Result<Option<Actor>> {
    Ok(sqlx::query_as("SELECT id, work_email, full_name, department, status, reporting_manager_id, is_hr_admin FROM employees WHERE id=$1")
        .bind(id).fetch_optional(db).await?)
}

// Release the business connection on denial before acquiring a fresh audit
// transaction, even if every connection in the pool is checking an actor.
async fn begin_as(
    pool: &PgPool,
    id: &str,
    admin: bool,
    source: &str,
    action: &str,
    ip: Option<&str>,
) -> Result<(sqlx::Transaction<'static, sqlx::Postgres>, Actor)> {
    let mut tx = pool.begin().await?;
    let row = load_actor(&mut tx, id).await?;
    if active_actor(row.as_ref(), admin).is_err() {
        tx.rollback().await?;
        let email = row.as_ref().map(|a| a.work_email.as_str());
        audit_standalone(pool, source, action, Some(id), email, ip, None, "FORBIDDEN").await?;
        return Err(Forbidden);
    }
    Ok((tx, row.ok_or(Forbidden)?))
}

pub(crate) async fn authenticate_actor(
    pool: &PgPool,
    actor_id: &str,
    require_hr_admin: bool,
    source: &str,
    action_name: &str,
    client_ip: Option<&str>,
) -> Result<Actor> {
    let (tx, actor) = begin_as(
        pool,
        actor_id,
        require_hr_admin,
        source,
        action_name,
        client_ip,
    )
    .await?;
    tx.commit().await?;
    crate::audit::actor(&actor.id, &actor.work_email);
    Ok(actor)
}

// All writers that can remove an active administrator take this lock before
// reading the count. Recheck the caller after waiting for other changes.
pub(crate) async fn lock_employee_change(
    db: &mut PgConnection,
    actor: Option<&str>,
    target: &str,
    removing: bool,
) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(127, 6)")
        .execute(&mut *db)
        .await?;
    if let Some(id) = actor {
        active_actor(load_actor(db, id).await?.as_ref(), true)?;
    }
    let (status, hr): (String, bool) =
        sqlx::query_as("SELECT status,is_hr_admin FROM employees WHERE id=$1 FOR UPDATE")
            .bind(target)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Forbidden)?;
    if status == "TERMINATED" {
        return Err(Validation(
            "A terminated employee ID cannot be reused.".into(),
        ));
    }
    if removing && hr && status == "ACTIVE" {
        let another_admin: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM employees WHERE id<>$1 AND is_hr_admin AND status='ACTIVE')",
        )
        .bind(target).fetch_one(db).await?;
        if !another_admin {
            return Err(Validation(
                "At least one active HR administrator is required.".into(),
            ));
        }
    }
    Ok(())
}

// The employee row is locked until both the identity and its grants commit.
// A pending consent lives in memory and must also match the persisted epoch.
pub(crate) async fn revoke_credentials(
    db: &mut PgConnection,
    id: &str,
    rebind: bool,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO employee_credential_versions (employee_id,generation,consent_epoch)
        VALUES ($1,$2,1) ON CONFLICT(employee_id) DO UPDATE
        SET generation=employee_credential_versions.generation+excluded.generation,
            consent_epoch=employee_credential_versions.consent_epoch+1",
    )
    .bind(id)
    .bind(i64::from(rebind))
    .execute(&mut *db)
    .await?;
    for sql in [
        "DELETE FROM oauth_refresh_tokens WHERE employee_id=$1",
        "DELETE FROM oauth_authorization_codes WHERE employee_id=$1",
        "DELETE FROM browser_sessions WHERE employee_id=$1",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *db).await?;
    }
    Ok(())
}

/// B7 (ADR-132): a Directory suspension acts only on the person its snapshot saw:
/// still ACTIVE, with the same normalized email. `cause` goes in the same transaction.
pub(crate) struct DirectoryChange<'a> {
    pub email: &'a str,
    pub cause: &'a str,
}

/// The direct reports an employee left behind by leaving ACTIVE.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Team {
    pub reports: i64,
    pub pending: i64,
}

/// Whether the status changed, and the team it stranded.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct StatusChange {
    pub changed: bool,
    pub team: Option<Team>,
}

/// Active HR admins, who receive HR alerts.
pub(crate) async fn active_hr_emails<'e>(db: impl sqlx::PgExecutor<'e>) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT work_email FROM employees WHERE is_hr_admin AND status='ACTIVE' ORDER BY id",
    )
    .fetch_all(db)
    .await?)
}

/// B7 (ADR-132): after the last-admin guard refused a Directory suspension, signs the
/// admin out while keeping them ACTIVE. Under the employee lock it rechecks the snapshot
/// (ACTIVE, same normalized email) and that they are still the only active HR admin;
/// otherwise it changes nothing and returns false, so the caller reports the refusal.
pub(crate) async fn sign_out_last_hr_admin(pool: &PgPool, id: &str, email: &str) -> Result<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(127, 6)")
        .execute(&mut *tx)
        .await?;
    let row: Option<(String, String, bool)> = sqlx::query_as(
        "SELECT status, work_email, is_hr_admin FROM employees WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let another: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM employees WHERE id<>$1 AND is_hr_admin AND status='ACTIVE')",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let last_admin = row.is_some_and(|(status, current, hr)| {
        status == "ACTIVE"
            && hr
            && crate::pycompat::text::lower(crate::pycompat::text::strip(&current)) == email
    }) && !another;
    if !last_admin {
        tx.rollback().await?;
        return Ok(false);
    }
    revoke_credentials(&mut tx, id, false).await?;
    tx.commit().await?;
    Ok(true)
}

pub(crate) async fn set_employee_status(
    pool: &PgPool,
    actor_id: Option<&str>,
    target_employee_id: &str,
    new_status: &str,
    source: &str,
    client_ip: Option<&str>,
) -> Result<()> {
    change_employee_status(
        pool,
        actor_id,
        target_employee_id,
        new_status,
        source,
        client_ip,
        None,
    )
    .await
    .map(|_| ())
}

pub(crate) async fn change_employee_status(
    pool: &PgPool,
    actor_id: Option<&str>,
    target_employee_id: &str,
    new_status: &str,
    source: &str,
    client_ip: Option<&str>,
    directory: Option<DirectoryChange<'_>>,
) -> Result<StatusChange> {
    const ACTION: &str = "set_employee_status";
    let admin = source == "HR_ADMIN";
    employee_status(new_status, admin, actor_id)?;
    let (mut tx, actor) = if admin {
        let (tx, actor) = begin_as(
            pool,
            actor_id.ok_or(Forbidden)?,
            true,
            source,
            ACTION,
            client_ip,
        )
        .await?;
        (tx, Some(actor))
    } else {
        (pool.begin().await?, None)
    };
    let audit = Audit {
        source,
        action: ACTION,
        id: actor.as_ref().map(|a| a.id.as_str()),
        email: actor.as_ref().map(|a| a.work_email.as_str()),
        ip: client_ip,
    };
    if let Some(change) = &directory {
        // Same lock order as lock_employee_change: the advisory lock, then the row.
        sqlx::query("SELECT pg_advisory_xact_lock(127, 6)")
            .execute(&mut *tx)
            .await?;
        let row: Option<(String, String)> =
            sqlx::query_as("SELECT status, work_email FROM employees WHERE id=$1 FOR UPDATE")
                .bind(target_employee_id)
                .fetch_optional(&mut *tx)
                .await?;
        let same = row.is_some_and(|(status, email)| {
            status == "ACTIVE"
                && crate::pycompat::text::lower(crate::pycompat::text::strip(&email))
                    == change.email
        });
        if !same {
            tx.rollback().await?;
            return Ok(StatusChange::default());
        }
    }
    if let Err(error) = lock_employee_change(
        &mut tx,
        audit.id,
        target_employee_id,
        new_status != "ACTIVE",
    )
    .await
    {
        return audit
            .finish(tx, pool, Some(target_employee_id), Err(error))
            .await;
    }
    let was_active: bool = sqlx::query_scalar("SELECT status='ACTIVE' FROM employees WHERE id=$1")
        .bind(target_employee_id)
        .fetch_one(&mut *tx)
        .await?;
    let updated = sqlx::query("UPDATE employees SET status=$1,updated_at=now() WHERE id=$2")
        .bind(new_status)
        .bind(target_employee_id)
        .execute(&mut *tx)
        .await?;
    let (revoke, target) =
        status_updated(updated.rows_affected() == 1, target_employee_id, new_status)?;
    if revoke {
        revoke_credentials(&mut tx, target_employee_id, false).await?;
    } else if new_status == "SUSPENDED" {
        sqlx::query(
            "INSERT INTO employee_credential_versions (employee_id,consent_epoch)
            VALUES ($1,1) ON CONFLICT(employee_id) DO UPDATE
            SET consent_epoch=employee_credential_versions.consent_epoch+1",
        )
        .bind(target_employee_id)
        .execute(&mut *tx)
        .await?;
    }
    // B7: leaving ACTIVE strands direct reports; nothing moves until HR reassigns them.
    let team = if was_active && new_status != "ACTIVE" {
        let (reports, pending): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM employees WHERE reporting_manager_id=$1 AND status='ACTIVE'),
                (SELECT count(*) FROM leave_requests lr JOIN employees e ON e.id=lr.employee_id
                WHERE e.reporting_manager_id=$1 AND e.status='ACTIVE'
                AND lr.status IN ('PENDING_APPROVAL','PENDING_DOCUMENT'))",
        )
        .bind(target_employee_id)
        .fetch_one(&mut *tx)
        .await?;
        (reports > 0 || pending > 0).then_some(Team { reports, pending })
    } else {
        None
    };
    audit.insert(&mut tx, Some(&target), "OK").await?;
    if let Some(change) = directory {
        let cause = audit_target(target_employee_id, change.cause);
        insert_audit(
            &mut tx,
            "SYSTEM",
            "google_directory_reconcile",
            None,
            None,
            None,
            Some(&cause),
            "OK",
        )
        .await?;
    }
    tx.commit().await?;
    Ok(StatusChange {
        changed: true,
        team,
    })
}

#[cfg(test)]
mod tests;

pub(crate) mod tools;

pub(crate) async fn mark_document_received(
    pool: &PgPool,
    actor_id: &str,
    request_id: &str,
    source: &str,
    client_ip: Option<&str>,
    version: Option<&str>,
) -> Result<requests::MyLeaveRequestItem> {
    const ACTION: &str = "mark_document_received";
    let (mut tx, actor) = begin_as(
        pool,
        actor_id,
        source == "HR_ADMIN",
        source,
        ACTION,
        client_ip,
    )
    .await?;
    // The route records a failed parse without retaining the untrusted ID.
    let id = parse_uuid(request_id, "request_id")?;
    let audit = Audit {
        source,
        action: ACTION,
        id: Some(&actor.id),
        email: Some(&actor.work_email),
        ip: client_ip,
    };
    let result = async {
        #[derive(sqlx::FromRow)]
        struct Row {
            employee_id: String,
            #[sqlx(flatten)]
            request: requests::LeaveRequest,
            decision_note: Option<String>,
            created_at: Timestamp,
        }
        let row = sqlx::query_as::<_, Row>(
            "SELECT lr.id, lr.employee_id, lr.start_date, lr.end_date, lr.half_day,
                lr.working_days, lr.status, lr.document_status, lr.reason,
                lr.decision_note, lr.created_at, lt.display_name
            FROM leave_requests lr JOIN leave_types lt ON lt.code=lr.leave_type
            WHERE lr.id=$1 FOR UPDATE OF lr",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Forbidden)?;
        documents::awaiting_document(
            &actor.id,
            source != "WEB_ROUTE",
            Some((&row.employee_id, row.request.status)),
        )?;
        // B1 (ADR-133): the queue never offers HR its own request.
        if let Some(version) = version {
            if row.employee_id == actor.id {
                return Err(Forbidden);
            }
            let inputs = [Some("document-received"), None, None, None];
            same_version(&mut tx, id, inputs, version).await?;
        }
        sqlx::query(
            "UPDATE leave_requests
             SET document_status='RECEIVED', status='PENDING_APPROVAL'
             WHERE id=$1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        Ok(row
            .request
            .document_received()
            .own_item(row.decision_note, row.created_at))
    }
    .await;
    audit.finish(tx, pool, Some(&id.to_string()), result).await
}

#[expect(
    clippy::too_many_arguments,
    reason = "B1 (ADR-133): the HR queue adds the previewed version to the Python arguments"
)]
pub(crate) async fn decide_no_manager_request(
    pool: &PgPool,
    notifier: &crate::notifications::Notifier,
    actor_id: &str,
    request_id: &str,
    decision: &str,
    note: Option<&str>,
    client_ip: Option<&str>,
    version: Option<&str>,
) -> Result<requests::ManagerDecisionResponse> {
    const ACTION: &str = "decide_no_manager_request";
    const SOURCE: &str = "HR_ADMIN";
    let decision_text = decision;
    let decision = requests::admin_decision(decision)?;
    let (mut tx, actor) = begin_as(pool, actor_id, true, SOURCE, ACTION, client_ip).await?;
    let id = parse_uuid(request_id, "request_id")?;
    let audit = Audit {
        source: SOURCE,
        action: ACTION,
        id: Some(&actor.id),
        email: Some(&actor.work_email),
        ip: client_ip,
    };
    let result = match requests::decision_note(decision, note, true) {
        Ok(clean) => {
            async {
                if let Some(version) = version {
                    let inputs = [Some("decide"), Some(decision_text), note, None];
                    queue_decision(&mut tx, &actor.id, id, decision, inputs, version).await?;
                }
                tools::writes::apply_decision(&mut tx, &actor.id, id, decision, clean, true).await
            }
            .await
        }
        Err(e) => Err(e),
    };
    let (response, mail) = audit
        .finish(tx, pool, Some(&id.to_string()), result)
        .await?;
    tools::after_commit(notifier, &actor, mail).await;
    Ok(response)
}

/// B1 (ADR-133): an HR queue confirmation decides only where the queue offered the decision,
/// and only on the row its preview showed. The lock order is `apply_decision`'s.
async fn queue_decision(
    db: &mut PgConnection,
    actor_id: &str,
    id: uuid::Uuid,
    decision: requests::Decision,
    inputs: [Option<&str>; 4],
    version: &str,
) -> Result<()> {
    tools::writes::lock_request_employee(db, id).await?;
    let row: Option<(String, Option<String>, requests::RequestStatus)> = sqlx::query_as(
        "SELECT lr.employee_id, e.reporting_manager_id, lr.status
        FROM leave_requests lr JOIN employees e ON e.id=lr.employee_id
        WHERE lr.id=$1 FOR UPDATE OF lr",
    )
    .bind(id)
    .fetch_optional(&mut *db)
    .await?;
    requests::check_decision(
        actor_id,
        true,
        decision,
        row.as_ref().map(|(e, m, s)| (e.as_str(), m.as_deref(), *s)),
    )?;
    same_version(db, id, inputs, version).await
}

/// B1 (ADR-133): the version a queue preview shows and its confirmation must match: the
/// request's id, its mutable columns and the action's own inputs (`[action, decision, note, new
/// days]`), so a confirmation commits only what was previewed. A column that any UPDATE
/// changes must join this list.
/// The version's SQL over the `lr` alias, with the inputs bound as `$2` to `$5`. The id
/// makes a version valid only for its own request.
pub(crate) const QUEUE_VERSION: &str = "md5(json_build_array(lr.id, lr.status, lr.document_status,
    lr.working_days::text, lr.half_day, lr.decided_by, lr.decision_note, lr.reason,
    $2::text, $3::text, $4::text, $5::text)::text)";

async fn queue_version(
    db: &mut PgConnection,
    id: uuid::Uuid,
    inputs: [Option<&str>; 4],
) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {QUEUE_VERSION} FROM leave_requests lr WHERE lr.id=$1"
    )))
    .bind(id)
    .bind(inputs[0])
    .bind(inputs[1])
    .bind(inputs[2])
    .bind(inputs[3])
    .fetch_optional(db)
    .await?)
}

/// A confirmation's check, on the caller's locked request.
pub(crate) async fn same_version(
    db: &mut PgConnection,
    id: uuid::Uuid,
    inputs: [Option<&str>; 4],
    version: &str,
) -> Result<()> {
    if queue_version(db, id, inputs).await?.as_deref() != Some(version) {
        return Err(Validation(
            "This leave request changed after the preview. Reload the queue and review it again."
                .into(),
        ));
    }
    Ok(())
}
