use super::*;

pub(crate) const TERMS_CHANGED: &str =
    "Leave terms changed since the preview; please preview the leave request again.";

/// An idempotent submit never creates a second notification.
pub(crate) enum Mail {
    /// The request, its approvers, and the HR admins to flag it to when it has none (B7).
    Submission(LeaveRequest, Vec<String>, Vec<String>),
    Cancellation(Leave, Vec<String>, Option<String>),
    Decision {
        leave: Leave,
        email: String,
        decision: Decision,
        days: Days,
        remaining: Days,
        note: Option<String>,
    },
}

#[derive(FromRow)]
struct Existing {
    employee_id: String,
    #[sqlx(flatten)]
    request: LeaveRequest,
}

/// Lock order for leave writes: employee, then request or preview, then balance.
/// Holding the employee row serializes one person's writes, so reads after the
/// wait see (under READ COMMITTED) what the previous holder committed. NO KEY
/// UPDATE leaves foreign key checks on the employee free.
pub(crate) async fn lock_employee(db: &mut PgConnection, id: &str) -> Result<()> {
    sqlx::query("SELECT 1 FROM employees WHERE id=$1 FOR NO KEY UPDATE")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// `lock_employee` for the owner of a request that is not locked yet. A
/// request never changes owner, so the unlocked read is safe.
pub(crate) async fn lock_request_employee(db: &mut PgConnection, id: Uuid) -> Result<()> {
    sqlx::query(
        "SELECT 1 FROM employees
        WHERE id=(SELECT employee_id FROM leave_requests WHERE id=$1)
        FOR NO KEY UPDATE",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

impl Call<'_> {
    async fn approvers(&mut self) -> Result<Vec<String>> {
        if let Some(manager) = &self.actor.reporting_manager_id {
            let email = sqlx::query_scalar(
                "SELECT work_email FROM employees WHERE id=$1 AND status='ACTIVE'",
            )
            .bind(manager)
            .fetch_optional(&mut *self.db)
            .await?;
            Ok(approver_emails(self.actor, email, vec![]))
        } else {
            let admins = sqlx::query_scalar(
                "SELECT work_email
            FROM employees
            WHERE is_hr_admin=true
            AND status='ACTIVE'
            AND id<>$1
            ORDER BY id",
            )
            .bind(&self.actor.id)
            .fetch_all(&mut *self.db)
            .await?;
            Ok(approver_emails(self.actor, None, admins))
        }
    }

    /// B7 (ADR-132): the active HR admins to flag a submission to when its employee's
    /// manager is not active, so no one can approve it. The flag grants HR no authority.
    async fn stranded_hr(&mut self, approvers: &[String]) -> Result<Vec<String>> {
        if self.actor.reporting_manager_id.is_none() || !approvers.is_empty() {
            return Ok(vec![]);
        }
        Ok(sqlx::query_scalar(
            "SELECT work_email FROM employees
            WHERE is_hr_admin=true AND status='ACTIVE' ORDER BY id",
        )
        .fetch_all(&mut *self.db)
        .await?)
    }

    async fn existing(&mut self, pid: Uuid) -> Result<Option<Existing>> {
        Ok(sqlx::query_as(
            "SELECT lr.id, lr.employee_id, lr.status, lr.start_date, lr.end_date, lr.half_day,
                lr.working_days, lr.reason, lr.document_status, lt.display_name
            FROM leave_requests lr
            JOIN leave_types lt ON lt.code=lr.leave_type
            WHERE lr.preview_id=$1",
        )
        .bind(pid)
        .fetch_optional(&mut *self.db)
        .await?)
    }

    pub(super) async fn submit(&mut self, input: &str, reason: Option<&str>) -> Result<String> {
        #[derive(FromRow)]
        struct Preview {
            employee_id: String,
            leave_type: String,
            working_days: Days,
            requires_document: bool,
            remaining_before: Option<Days>,
            expires_at: Timestamp,
            #[sqlx(flatten)]
            period: Period,
        }
        self.target = Some(input.into());
        let pid = parse_uuid(input, "preview_id")?;
        self.target = Some(pid.to_string());
        lock_employee(self.db, &self.actor.id).await?;
        if let Some(row) = self.existing(pid).await? {
            let response = existing_submission(
                &self.actor.id,
                Some((&row.employee_id, &row.request)),
                self.base,
            )?;
            self.target = Some(row.request.id.to_string());
            return encode(response);
        }
        let preview = sqlx::query_as::<_, Preview>(
            "SELECT employee_id, leave_type, start_date, end_date, half_day, working_days,
                requires_document, remaining_before, expires_at
            FROM leave_previews
            WHERE id=$1 FOR UPDATE",
        )
        .bind(pid)
        .fetch_optional(&mut *self.db)
        .await?
        .ok_or(Forbidden)?;
        require_owner(&self.actor.id, Some(&preview.employee_id))?;

        // Mirrors Python's second check. It cannot hit now: only the owner inserts a
        // request for this preview, and only while holding the employee lock taken
        // above, which already serializes the race (ADR-118).
        if let Some(row) = self.existing(pid).await? {
            self.target = Some(row.request.id.to_string());
            return encode(row.request.submit_response(self.base));
        }
        check_expiry(
            Utc::now().trunc_subsecs(6).fixed_offset(),
            preview.expires_at,
        )?;
        let row = sqlx::query_as(
            "SELECT code, display_name, requires_document FROM leave_types WHERE code=$1",
        )
        .bind(&preview.leave_type)
        .fetch_optional(&mut *self.db)
        .await?;
        let lt = current_leave_type(row.as_ref())?;
        let period = preview.period;
        let days = self
            .requested_days(period, Some(preview.working_days))
            .await?;
        let year = period.start_date.year();
        let balance = sqlx::query_as(
            "SELECT entitled_days, used_days, held_days
            FROM leave_balances
            WHERE employee_id=$1 AND leave_type=$2 AND year=$3 FOR UPDATE",
        )
        .bind(&self.actor.id)
        .bind(&lt.code)
        .bind(year)
        .fetch_optional(&mut *self.db)
        .await?;
        check_hold(balance, &lt.display_name, year, days)?;
        // U2 (ADR-126): the employee agreed to the quoted terms. A changed document rule
        // or remaining balance, or a quote from before 0005, needs a fresh preview. Team
        // overlap stays advisory.
        if preview.requires_document != lt.requires_document
            || preview.remaining_before != balance.map(LeaveBalance::remaining)
        {
            return Err(Validation(TERMS_CHANGED.into()));
        }
        sqlx::query(
            "UPDATE leave_balances
            SET held_days=held_days+$1
            WHERE employee_id=$2 AND leave_type=$3 AND year=$4",
        )
        .bind(days)
        .bind(&self.actor.id)
        .bind(&lt.code)
        .bind(year)
        .execute(&mut *self.db)
        .await?;

        let submission = Submission::new(lt.requires_document, reason);
        let id = sqlx::query_scalar(
            "INSERT INTO leave_requests (employee_id, leave_type, start_date, end_date, half_day,
                working_days, reason, status, document_status, preview_id)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            RETURNING id",
        )
        .bind(&self.actor.id)
        .bind(&lt.code)
        .bind(period.start_date)
        .bind(period.end_date)
        .bind(period.half_day)
        .bind(days)
        .bind(&submission.reason)
        .bind(submission.status)
        .bind(submission.document_status)
        .bind(pid)
        .fetch_one(&mut *self.db)
        .await?;
        let request = submission.inserted(id, lt, period, days);
        self.target = Some(id.to_string());
        let response = request.submit_response(self.base);
        let approvers = self.approvers().await?;
        let stranded = self.stranded_hr(&approvers).await?;
        self.mail = Some(Mail::Submission(request, approvers, stranded));
        encode(response)
    }

    pub(super) async fn cancel(&mut self, input: &str, reason: Option<&str>) -> Result<String> {
        #[derive(FromRow)]
        struct Row {
            employee_id: String,
            leave_type: String,
            display_name: String,
            start_date: NaiveDate,
            end_date: NaiveDate,
            working_days: Days,
            status: RequestStatus,
        }
        self.target = Some(input.into());
        let id = parse_uuid(input, "request_id")?;
        self.target = Some(id.to_string());
        lock_employee(self.db, &self.actor.id).await?;
        let req = sqlx::query_as::<_, Row>(
            "SELECT lr.employee_id, lr.leave_type, lt.display_name, lr.start_date, lr.end_date,
                lr.working_days, lr.status
            FROM leave_requests lr
            JOIN leave_types lt ON lt.code=lr.leave_type
            WHERE lr.id=$1 FOR UPDATE OF lr",
        )
        .bind(id)
        .fetch_optional(&mut *self.db)
        .await?
        .ok_or(Forbidden)?;
        let response = cancel(
            &self.actor.id,
            id,
            Some((&req.employee_id, req.status, req.working_days)),
        )?;
        sqlx::query(
            "UPDATE leave_balances
            SET held_days=held_days-$1
            WHERE employee_id=$2 AND leave_type=$3 AND year=$4",
        )
        .bind(response.released_days)
        .bind(&self.actor.id)
        .bind(req.leave_type)
        .bind(req.start_date.year())
        .execute(&mut *self.db)
        .await?;
        let reason = clean_reason(reason);
        sqlx::query(
            "UPDATE leave_requests
            SET status='CANCELLED', decision_note=COALESCE($1, decision_note)
            WHERE id=$2",
        )
        .bind(reason)
        .bind(id)
        .execute(&mut *self.db)
        .await?;
        let leave = Leave {
            id,
            leave_type: req.display_name,
            start_date: req.start_date,
            end_date: req.end_date,
        };
        self.mail = Some(Mail::Cancellation(
            leave,
            self.approvers().await?,
            reason.map(str::to_owned),
        ));
        encode(response)
    }

    pub(super) async fn decide(
        &mut self,
        input: &str,
        decision: Decision,
        note: Option<&str>,
    ) -> Result<String> {
        self.target = Some(input.into());
        let (id, note) = decision_input(input, decision, note, false)?;
        self.target = Some(id.to_string());
        let (response, mail) =
            apply_decision(self.db, &self.actor.id, id, decision, note, false).await?;
        self.mail = Some(mail);
        encode(response)
    }
}

pub(crate) async fn apply_decision(
    db: &mut PgConnection,
    actor_id: &str,
    id: Uuid,
    decision: Decision,
    note: Option<&str>,
    admin: bool,
) -> Result<(ManagerDecisionResponse, Mail)> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        request: TeamRequest,
        employee_id: String,
        leave_type: String,
        display_name: String,
        status: RequestStatus,
        work_email: String,
        reporting_manager_id: Option<String>,
    }
    lock_request_employee(db, id).await?;
    let req = sqlx::query_as::<_, Row>(
        "SELECT lr.id, lr.employee_id, lr.leave_type, lr.start_date, lr.end_date,
                lr.working_days, lr.status, e.full_name, e.work_email,
                e.reporting_manager_id, lt.chat_label, lt.display_name
            FROM leave_requests lr
            JOIN employees e ON e.id=lr.employee_id
            JOIN leave_types lt ON lt.code=lr.leave_type
            WHERE lr.id=$1
            FOR UPDATE OF lr",
    )
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Forbidden)?;
    check_decision(
        actor_id,
        admin,
        decision,
        Some((
            &req.employee_id,
            req.reporting_manager_id.as_deref(),
            req.status,
        )),
    )?;
    let update = match decision {
        Decision::Approved => sqlx::query_as::<_, LeaveBalance>(
            "UPDATE leave_balances
            SET held_days=held_days-$1, used_days=used_days+$1
            WHERE employee_id=$2 AND leave_type=$3 AND year=$4
            RETURNING entitled_days, used_days, held_days",
        ),
        Decision::Rejected => sqlx::query_as::<_, LeaveBalance>(
            "UPDATE leave_balances
            SET held_days=held_days-$1
            WHERE employee_id=$2 AND leave_type=$3 AND year=$4
            RETURNING entitled_days, used_days, held_days",
        ),
    };
    let balance = update
        .bind(d1(req.request.working_days))
        .bind(&req.employee_id)
        .bind(req.leave_type)
        .bind(req.request.start_date.year())
        .fetch_one(&mut *db)
        .await?;
    sqlx::query("UPDATE leave_requests SET status=$1, decided_by=$2, decision_note=$3 WHERE id=$4")
        .bind(decision)
        .bind(actor_id)
        .bind(note)
        .bind(id)
        .execute(&mut *db)
        .await?;
    let mail = Mail::Decision {
        leave: Leave {
            id,
            leave_type: req.display_name,
            start_date: req.request.start_date,
            end_date: req.request.end_date,
        },
        email: req.work_email,
        decision,
        days: req.request.working_days,
        remaining: balance.remaining(),
        note: note.map(str::to_owned),
    };
    Ok((req.request.decision(decision, note), mail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::service::tools::{Tool, after_commit, execute};
    use crate::notifications::{Notifier, take_sent};

    type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

    async fn tool(db: &PgPool, actor: &str, tool: Tool) -> TestResult<serde_json::Value> {
        let notifier = Notifier::new(None, "http://hr.example.test");
        let body = execute(
            db,
            "",
            actor,
            "MCP_TOOL",
            None,
            tool,
            async |actor, mail| after_commit(&notifier, actor, mail).await,
        )
        .await
        .map_err(|e| e.message().to_owned())?;
        Ok(serde_json::from_str(&body)?)
    }

    /// B7 (ADR-132): a submission whose manager is not active is flagged to HR once,
    /// reaches no one else, and gives HR no authority to decide it.
    #[tokio::test]
    #[ignore = "needs an empty, dedicated foundation_* database in DATABASE_URL and ADMIN_DATABASE_URL"]
    async fn stranded_submission_is_flagged_to_hr_once() -> TestResult {
        let (db, admin) = crate::db::seeded_test_pools().await?;
        // A team no other DB test touches: its manager has left.
        sqlx::raw_sql(
            "INSERT INTO employees (id, work_email, full_name, department, status,
                reporting_manager_id, is_hr_admin)
            VALUES ('emp-b7-mgr', 'b7.mgr@acme.test', 'Left Manager', 'Ops', 'SUSPENDED', NULL, false),
                ('emp-b7-staff', 'b7.staff@acme.test', 'Stranded Staff', 'Ops', 'ACTIVE',
                'emp-b7-mgr', false);
            INSERT INTO leave_balances (employee_id, leave_type, year, entitled_days, used_days,
                held_days)
            VALUES ('emp-b7-staff', 'ANNUAL', 2026, 10.0, 0.0, 0.0)",
        )
        .execute(&admin)
        .await?;
        let hr: Vec<String> = sqlx::query_scalar(
            "SELECT work_email FROM employees WHERE is_hr_admin AND status='ACTIVE' ORDER BY id",
        )
        .fetch_all(&admin)
        .await?;
        assert!(!hr.is_empty());

        let preview = Tool::Preview {
            leave_type: "ANNUAL".into(),
            start: "2026-09-07".into(),
            end: "2026-09-07".into(),
            half: false,
        };
        let preview = tool(&db, "emp-b7-staff", preview).await?;
        let pid = preview["preview_id"]
            .as_str()
            .ok_or("preview_id")?
            .to_owned();
        take_sent();
        let submit = || Tool::Submit {
            preview_id: pid.clone(),
            reason: Some("Family trip".into()),
        };
        let submitted = tool(&db, "emp-b7-staff", submit()).await?;
        let id = submitted["request_id"]
            .as_str()
            .ok_or("request_id")?
            .to_owned();
        assert_eq!(
            take_sent(),
            [(
                hr,
                "Stranded Staff's leave request needs an approver".to_owned(),
                format!(
                    "Stranded Staff's leave request needs an approver\n\n\
                     Their manager is not active, so no one can approve it. HR cannot approve it \
                     in the manager's place. Give them a new manager.\n\n\
                     Employee: Stranded Staff (emp-b7-staff)\n\n\
                     Reassign manager: http://hr.example.test/admin/employees\n\n\
                     Sent by Teamstead\nRequest {id}\n"
                ),
            )]
        );

        // An idempotent retry flags nothing again.
        assert_eq!(
            tool(&db, "emp-b7-staff", submit()).await?["request_id"],
            id.as_str()
        );
        assert_eq!(take_sent(), []);

        // HR gets no implicit authority over the stranded request.
        let decide = Tool::Decide {
            request_id: id.clone(),
            decision: crate::domain::requests::Decision::Approved,
            note: None,
        };
        assert!(tool(&db, "emp-hr", decide).await.is_err());
        let status: String =
            sqlx::query_scalar("SELECT status FROM leave_requests WHERE id::text = $1")
                .bind(&id)
                .fetch_one(&admin)
                .await?;
        assert_eq!(status, "PENDING_APPROVAL");
        assert_eq!(take_sent(), []);
        Ok(())
    }
}
