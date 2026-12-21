//! A fresh actor check for every call. Commit successful audits with their
//! changes, roll back failures before writing an independent denial audit.
use super::*;
use crate::notifications::Notifier;
use chrono::{Datelike, SubsecRound, Utc};
use documents::{PayslipItem, PayslipListResponse};
use leave::*;
use requests::*;
use serde_json::value::RawValue;
use sqlx::{FromRow, PgConnection, PgPool};

pub(crate) mod writes;
pub(crate) use writes::Mail;

pub enum Tool {
    Balance(String),
    Preview {
        leave_type: String,
        start: String,
        end: String,
        half: bool,
    },
    Submit {
        preview_id: String,
        reason: Option<String>,
    },
    Own {
        year: String,
        status: Option<String>,
    },
    Cancel {
        request_id: String,
        reason: Option<String>,
    },
    Payslips(String),
    Pending,
    Decide {
        request_id: String,
        decision: Decision,
        note: Option<String>,
    },
}

impl Tool {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Balance(_) => "get_leave_balance",
            Self::Preview { .. } => "preview_leave_request",
            Self::Submit { .. } => "submit_leave_request",
            Self::Own { .. } => "list_my_leave_requests",
            Self::Cancel { .. } => "cancel_leave_request",
            Self::Payslips(_) => "list_payslips",
            Self::Pending => "list_pending_team_leave",
            Self::Decide {
                decision: Decision::Approved,
                ..
            } => "approve_leave_request",
            Self::Decide {
                decision: Decision::Rejected,
                ..
            } => "reject_leave_request",
        }
    }
}

pub(crate) async fn execute(
    pool: &PgPool,
    base: &str,
    id: &str,
    source: &str,
    ip: Option<&str>,
    tool: Tool,
    notify: impl AsyncFnOnce(&Actor, Mail),
) -> Result<String> {
    let (mut tx, actor) = begin_as(pool, id, false, source, tool.name(), ip).await?;
    let audit = Audit {
        source,
        action: tool.name(),
        id: Some(&actor.id),
        email: Some(&actor.work_email),
        ip,
    };
    let actor = &actor;
    let mut call = Call {
        db: &mut tx,
        actor,
        base,
        target: None,
        mail: None,
    };
    let result = call.run(tool).await;
    let Call { target, mail, .. } = call;
    let body = audit.finish(tx, pool, target.as_deref(), result).await?;
    if let Some(mail) = mail {
        notify(actor, mail).await;
    }
    Ok(body)
}

struct Call<'a> {
    db: &'a mut PgConnection,
    actor: &'a Actor,
    base: &'a str,
    target: Option<String>,
    mail: Option<Mail>,
}

fn encode(value: impl Serialize) -> Result<String> {
    serde_json::to_string(&value).map_err(|_| DomainError::Database)
}

// Keep the exact canonical decimal spelling even beyond u64 (recording 0147).
fn year_number(year: String) -> Result<Box<RawValue>> {
    RawValue::from_string(year).map_err(|_| DomainError::Database)
}

impl Call<'_> {
    async fn run(&mut self, tool: Tool) -> Result<String> {
        match tool {
            Tool::Balance(year) => self.balance(year).await,
            Tool::Preview {
                leave_type,
                start,
                end,
                half,
            } => {
                self.preview(leave_type, Period::parse(&start, &end, half)?)
                    .await
            }
            Tool::Submit { preview_id, reason } => {
                self.submit(&preview_id, reason.as_deref()).await
            }
            Tool::Own { year, status } => self.own(year, status.as_deref()).await,
            Tool::Cancel { request_id, reason } => {
                self.cancel(&request_id, reason.as_deref()).await
            }
            Tool::Payslips(year) => self.payslips(year).await,
            Tool::Pending => self.pending().await,
            Tool::Decide {
                request_id,
                decision,
                note,
            } => self.decide(&request_id, decision, note.as_deref()).await,
        }
    }

    async fn balance(&mut self, year: String) -> Result<String> {
        #[derive(FromRow)]
        struct Row {
            leave_type: String,
            display_name: String,
            #[sqlx(flatten)]
            balance: LeaveBalance,
        }
        let rows = sqlx::query_as::<_, Row>(
            "SELECT lb.leave_type, lt.display_name, lb.entitled_days, lb.used_days, lb.held_days
            FROM leave_balances lb
            JOIN leave_types lt ON lt.code=lb.leave_type
            WHERE lb.employee_id=$1
            AND lb.year=$2
            ORDER BY lt.code",
        )
        .bind(&self.actor.id)
        .bind(year.parse::<i32>().ok())
        .fetch_all(&mut *self.db)
        .await?;
        self.target = Some(audit_target(&self.actor.id, &year));
        let balances = rows
            .into_iter()
            .map(|r| r.balance.item(r.leave_type, r.display_name))
            .collect();
        encode(LeaveBalanceListResponse {
            year: year_number(year)?,
            balances,
        })
    }

    async fn own(&mut self, year: String, status: Option<&str>) -> Result<String> {
        #[derive(FromRow)]
        struct Row {
            #[sqlx(flatten)]
            request: LeaveRequest,
            decision_note: Option<String>,
            created_at: Timestamp,
        }
        let filter = status_filter(status)?;
        let rows = sqlx::query_as::<_, Row>(
            "SELECT lr.id, lt.display_name, lr.start_date, lr.end_date, lr.half_day,
                lr.working_days, lr.status, lr.document_status, lr.reason,
                lr.decision_note, lr.created_at
            FROM leave_requests lr
            JOIN leave_types lt ON lt.code=lr.leave_type
            WHERE lr.employee_id=$1
            AND EXTRACT(YEAR FROM lr.start_date)=$2
            AND ($3::varchar IS NULL OR lr.status=$3)
            ORDER BY lr.created_at DESC, lr.id DESC",
        )
        .bind(&self.actor.id)
        .bind(year.parse::<i32>().ok())
        .bind(filter)
        .fetch_all(&mut *self.db)
        .await?;
        self.target = Some(audit_target(&self.actor.id, &year));
        let requests = rows
            .into_iter()
            .map(|r| r.request.own_item(r.decision_note, r.created_at))
            .collect();
        encode(MyLeaveRequestListResponse {
            year: year_number(year)?,
            requests,
        })
    }

    async fn payslips(&mut self, year: String) -> Result<String> {
        let rows = sqlx::query_as(
            "SELECT period_id, pay_date
            FROM payslips
            WHERE employee_id=$1
            AND LEFT(period_id, 4)=$2
            ORDER BY period_id DESC",
        )
        .bind(&self.actor.id)
        .bind(&year)
        .fetch_all(&mut *self.db)
        .await?;
        self.target = Some(audit_target(&self.actor.id, &year));
        let payslips = rows
            .into_iter()
            .map(|(id, date)| PayslipItem::new(self.base, id, date))
            .collect();
        encode(PayslipListResponse {
            year: year_number(year)?,
            payslips,
        })
    }

    async fn pending(&mut self) -> Result<String> {
        #[derive(FromRow)]
        struct Row {
            #[sqlx(flatten)]
            request: TeamRequest,
            employee_id: String,
            half_day: bool,
            status: PendingStatus,
            document_status: Option<DocumentStatus>,
        }
        let rows = sqlx::query_as::<_, Row>(
            "SELECT lr.id, lr.employee_id, e.full_name, lt.chat_label, lr.start_date,
                lr.end_date, lr.half_day, lr.working_days, lr.status,
                lr.document_status
            FROM leave_requests lr
            JOIN employees e ON e.id=lr.employee_id
            JOIN leave_types lt ON lt.code=lr.leave_type
            WHERE e.reporting_manager_id=$1
            AND lr.status IN ('PENDING_APPROVAL', 'PENDING_DOCUMENT')
            ORDER BY lr.start_date ASC, lr.created_at ASC",
        )
        .bind(&self.actor.id)
        .fetch_all(&mut *self.db)
        .await?;
        let mut requests = Vec::with_capacity(rows.len());
        for r in rows {
            let overlap = self
                .overlap(
                    &r.employee_id,
                    Some(&self.actor.id),
                    r.request.start_date,
                    r.request.end_date,
                )
                .await?;
            requests.push(
                r.request
                    .pending(r.half_day, r.status, r.document_status, overlap),
            );
        }
        self.target = Some(self.actor.id.clone());
        encode(PendingTeamLeaveResponse { requests })
    }

    async fn overlap(
        &mut self,
        employee: &str,
        manager: Option<&str>,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Result<i64> {
        let count = if let Some(manager) = manager {
            sqlx::query_scalar(
                "SELECT COUNT(DISTINCT lr.employee_id)
            FROM leave_requests lr
            JOIN employees e ON e.id=lr.employee_id
            WHERE e.reporting_manager_id=$1
            AND lr.employee_id<>$2
            AND lr.status='APPROVED'
            AND lr.start_date<=$3
            AND lr.end_date>=$4",
            )
            .bind(manager)
            .bind(employee)
            .bind(end)
            .bind(start)
            .fetch_one(&mut *self.db)
            .await?
        } else {
            0
        };
        Ok(teammate_overlap(manager, count))
    }

    async fn requested_days(&mut self, period: Period, previous: Option<Days>) -> Result<Days> {
        period.validate()?;
        let holidays = sqlx::query_scalar("SELECT date FROM holidays WHERE date BETWEEN $1 AND $2")
            .bind(period.start_date)
            .bind(period.end_date)
            .fetch_all(&mut *self.db)
            .await?;
        let days = period.working_days(&holidays.into_iter().collect())?;
        check_days(days, previous)?;
        let conflict = sqlx::query_scalar::<_, i32>(
            "SELECT 1
            FROM leave_requests
            WHERE employee_id=$1
            AND status IN ('PENDING_DOCUMENT', 'PENDING_APPROVAL', 'APPROVED')
            AND start_date<=$2
            AND end_date>=$3 LIMIT 1",
        )
        .bind(&self.actor.id)
        .bind(period.end_date)
        .bind(period.start_date)
        .fetch_optional(&mut *self.db)
        .await?;
        check_own_overlap(conflict.is_some())?;
        Ok(days)
    }

    async fn preview(&mut self, name: String, period: Period) -> Result<String> {
        let key = parse::leave_type_key(&name)?;
        let row = sqlx::query_as(
            "SELECT code, display_name, requires_document
            FROM leave_types
            WHERE UPPER(code)=UPPER($1) OR UPPER(display_name)=UPPER($1)",
        )
        .bind(key)
        .fetch_optional(&mut *self.db)
        .await?;
        let lt = resolve_leave_type(&name, row.as_ref())?;
        let days = self.requested_days(period, None).await?;
        let balance = sqlx::query_as(
            "SELECT entitled_days, used_days, held_days
            FROM leave_balances
            WHERE employee_id=$1 AND leave_type=$2 AND year=$3",
        )
        .bind(&self.actor.id)
        .bind(&lt.code)
        .bind(period.start_date.year())
        .fetch_optional(&mut *self.db)
        .await?;
        let quote = Quote::new(period, days, &lt.display_name, balance)?;
        let overlap = self
            .overlap(
                &self.actor.id,
                self.actor.reporting_manager_id.as_deref(),
                period.start_date,
                period.end_date,
            )
            .await?;
        let now = Utc::now().trunc_subsecs(6).fixed_offset();
        let (id, expires): (Uuid, Timestamp) = sqlx::query_as(
            "INSERT INTO leave_previews (employee_id, leave_type, start_date, end_date, half_day,
                working_days, requires_document, remaining_before, expires_at, created_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            RETURNING id, expires_at",
        )
        .bind(&self.actor.id)
        .bind(&lt.code)
        .bind(period.start_date)
        .bind(period.end_date)
        .bind(period.half_day)
        .bind(days)
        .bind(lt.requires_document)
        .bind(quote.before)
        .bind(preview_expiry(now)?)
        .bind(now)
        .fetch_one(&mut *self.db)
        .await?;
        self.target = Some(id.to_string());
        encode(quote.response(id, expires, lt, overlap))
    }
}

// The caller has committed both the change and its audit before arriving here
// (domain.py: "the email goes only after the commit"). Delivery errors are logged, never raised.
pub(crate) async fn after_commit(notifier: &Notifier, actor: &Actor, mail: Mail) {
    match mail {
        Mail::Submission(request, approver_emails, stranded_hr) => {
            let document_status = request.document_status.map(|s| match s {
                DocumentStatus::Missing => "MISSING",
                DocumentStatus::Received => "RECEIVED",
            });
            notifier
                .on_submission(
                    request.id,
                    &actor.full_name,
                    &request.display_name,
                    request.period.start_date,
                    request.period.end_date,
                    request.working_days,
                    document_status,
                    approver_emails,
                )
                .await;
            if !stranded_hr.is_empty() {
                notifier
                    .on_stranded_submission(request.id, &actor.id, stranded_hr)
                    .await;
            }
        }
        Mail::Cancellation(id, approver_emails, reason) => {
            notifier
                .on_cancellation(id, &actor.full_name, approver_emails, reason.as_deref())
                .await;
        }
        Mail::Decision {
            id,
            email,
            decision,
            remaining,
            note,
        } => {
            let status = match decision {
                Decision::Approved => "APPROVED",
                Decision::Rejected => "REJECTED",
            };
            notifier
                .on_decision(
                    id,
                    &email,
                    status,
                    remaining,
                    &actor.full_name,
                    note.as_deref(),
                )
                .await;
        }
    }
}
