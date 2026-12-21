//! The browser-only domain methods: domain.py:2113 download_payslip_pdf,
//! :2187 get_document_upload_context and :2271 upload_leave_document.
//! Private storage is always configured in the app (main.py:38), so the
//! "not configured" 503 has no Rust counterpart.
use crate::domain::{
    Actor, DomainError, Timestamp, audit_target,
    documents::{
        PayslipDownload, awaiting_document, browser_request_id, document_upload, payslip_bytes,
        payslip_for_download,
    },
    leave::{Period, require_owner},
    requests::{DocumentStatus, LeaveRequest, MyLeaveRequestItem, RequestStatus},
    service::{self, audit_standalone, authenticate_actor},
};
use crate::storage::{LocalPrivateStorage, StorageError};
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug)]
pub enum Error {
    Domain(DomainError),
    /// An exception outside DomainError (InvalidObjectKeyError, OSError): a 500.
    Internal,
}

impl From<DomainError> for Error {
    fn from(error: DomainError) -> Self {
        Self::Domain(error)
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Domain(error.into())
    }
}

type Result<T> = std::result::Result<T, Error>;

const SOURCE: &str = "WEB_ROUTE";

#[derive(sqlx::FromRow)]
struct RequestRow {
    id: Uuid,
    employee_id: String,
    start_date: NaiveDate,
    end_date: NaiveDate,
    half_day: bool,
    working_days: Decimal,
    status: String,
    #[sqlx(default)]
    document_status: Option<String>,
    reason: Option<String>,
    decision_note: Option<String>,
    created_at: DateTime<Utc>,
    display_name: String,
}

fn request_status(s: &str) -> Result<RequestStatus> {
    Ok(match s {
        "PENDING_DOCUMENT" => RequestStatus::PendingDocument,
        "PENDING_APPROVAL" => RequestStatus::PendingApproval,
        "APPROVED" => RequestStatus::Approved,
        "REJECTED" => RequestStatus::Rejected,
        "CANCELLED" => RequestStatus::Cancelled,
        // INFALLIBLE: the leave_requests CHECK constraint allows only these.
        _ => return Err(Error::Internal),
    })
}

fn document_status(s: Option<&str>) -> Result<Option<DocumentStatus>> {
    Ok(match s {
        None => None,
        Some("MISSING") => Some(DocumentStatus::Missing),
        Some("RECEIVED") => Some(DocumentStatus::Received),
        // INFALLIBLE: the leave_requests CHECK constraint allows only these.
        Some(_) => return Err(Error::Internal),
    })
}

impl RequestRow {
    fn request(&self) -> Result<LeaveRequest> {
        Ok(LeaveRequest {
            id: self.id,
            display_name: self.display_name.clone(),
            period: Period {
                start_date: self.start_date,
                end_date: self.end_date,
                half_day: self.half_day,
            },
            working_days: self.working_days,
            status: request_status(&self.status)?,
            document_status: document_status(self.document_status.as_deref())?,
            reason: self.reason.clone(),
        })
    }

    fn created_at(&self) -> Timestamp {
        self.created_at.fixed_offset()
    }
}

const SELECT_REQUEST: &str = "SELECT lr.id, lr.employee_id, lr.start_date, lr.end_date,
       lr.half_day, lr.working_days, lr.status,
       lr.document_status, lr.reason, lr.decision_note,
       lr.created_at, lt.display_name
FROM leave_requests lr
JOIN leave_types lt ON lt.code = lr.leave_type
WHERE lr.id = $1";

/// domain.py:2309: without document_status, which the upload sets.
const SELECT_REQUEST_FOR_UPDATE: &str = "SELECT lr.id, lr.employee_id, lr.start_date, lr.end_date,
       lr.half_day, lr.working_days, lr.status,
       lr.reason, lr.decision_note, lr.created_at,
       lt.display_name
FROM leave_requests lr
JOIN leave_types lt ON lt.code = lr.leave_type
WHERE lr.id = $1
FOR UPDATE OF lr";

async fn failure_audit(
    pool: &PgPool,
    action: &str,
    actor: &Actor,
    ip: Option<&str>,
    target: &str,
    outcome: &str,
) -> Result<()> {
    audit_standalone(
        pool,
        SOURCE,
        action,
        Some(&actor.id),
        Some(&actor.work_email),
        ip,
        Some(target),
        outcome,
    )
    .await?;
    Ok(())
}

async fn insert_audit(
    tx: &mut sqlx::PgConnection,
    action: &str,
    actor: &Actor,
    ip: Option<&str>,
    target: &str,
    outcome: &str,
) -> Result<()> {
    let (id, email) = (Some(actor.id.as_str()), Some(actor.work_email.as_str()));
    service::insert_audit(tx, SOURCE, action, id, email, ip, Some(target), outcome).await?;
    Ok(())
}

/// domain.py:2113.
pub async fn download_payslip_pdf(
    pool: &PgPool,
    storage: &LocalPrivateStorage,
    actor_id: &str,
    period_id: &str,
    client_ip: Option<&str>,
) -> Result<(PayslipDownload, Vec<u8>)> {
    const ACTION: &str = "download_payslip";
    let actor = authenticate_actor(pool, actor_id, false, SOURCE, ACTION, client_ip).await?;
    let target = audit_target(&actor.id, period_id);
    let mut tx = pool.begin().await?;
    let row: Option<(String, String, NaiveDate, String)> = sqlx::query_as(
        "SELECT employee_id, period_id, pay_date, file_key
         FROM payslips
         WHERE employee_id = $1 AND period_id = $2",
    )
    .bind(&actor.id)
    .bind(period_id)
    .fetch_optional(&mut *tx)
    .await?;
    let row = row.map(
        |(employee_id, period_id, pay_date, file_key)| PayslipDownload {
            employee_id,
            period_id,
            pay_date,
            file_key,
        },
    );
    let meta = match payslip_for_download(row) {
        Ok(meta) => meta,
        Err(error) => {
            tx.rollback().await?;
            failure_audit(pool, ACTION, &actor, client_ip, &target, "FORBIDDEN").await?;
            return Err(error.into());
        }
    };
    let bytes = match storage.get_bytes(&meta.file_key) {
        Ok(bytes) => Ok(bytes),
        Err(StorageError::NotFound) => payslip_bytes(None).map_err(Error::from),
        Err(_) => Err(Error::Internal),
    };
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(error) => {
            tx.rollback().await?;
            let outcome = if matches!(error, Error::Domain(_)) {
                "UNAVAILABLE"
            } else {
                "ERROR"
            };
            failure_audit(pool, ACTION, &actor, client_ip, &target, outcome).await?;
            return Err(error);
        }
    };
    insert_audit(&mut tx, ACTION, &actor, client_ip, &target, "FILE_READ").await?;
    tx.commit().await?;
    Ok((meta, bytes))
}

/// domain.py:2187.
pub async fn get_document_upload_context(
    pool: &PgPool,
    actor_id: &str,
    request_id: &str,
    client_ip: Option<&str>,
) -> Result<MyLeaveRequestItem> {
    const ACTION: &str = "view_document_upload";
    let actor = authenticate_actor(pool, actor_id, false, SOURCE, ACTION, client_ip).await?;
    let Ok(rid) = browser_request_id(request_id) else {
        failure_audit(pool, ACTION, &actor, client_ip, request_id, "FORBIDDEN").await?;
        return Err(DomainError::Forbidden.into());
    };
    let target = rid.to_string();
    let mut tx = pool.begin().await?;
    let row: Option<RequestRow> = sqlx::query_as(SELECT_REQUEST)
        .bind(rid)
        .fetch_optional(&mut *tx)
        .await?;
    let owner = row.as_ref().map(|r| r.employee_id.as_str());
    let row = match (require_owner(&actor.id, owner), row) {
        (Ok(()), Some(row)) => row,
        (result, _) => {
            tx.rollback().await?;
            failure_audit(pool, ACTION, &actor, client_ip, &target, "FORBIDDEN").await?;
            return Err(result.err().unwrap_or(DomainError::Forbidden).into());
        }
    };
    insert_audit(&mut tx, ACTION, &actor, client_ip, &target, "OK").await?;
    let item = row
        .request()?
        .own_item(row.decision_note.clone(), row.created_at());
    tx.commit().await?;
    Ok(item)
}

/// domain.py:2271. The file is written after the database changes and
/// before COMMIT (ADR-013).
pub async fn upload_leave_document(
    pool: &PgPool,
    storage: &LocalPrivateStorage,
    actor_id: &str,
    request_id: &str,
    data: &[u8],
    client_ip: Option<&str>,
) -> Result<MyLeaveRequestItem> {
    const ACTION: &str = "upload_leave_document";
    let actor = authenticate_actor(pool, actor_id, false, SOURCE, ACTION, client_ip).await?;
    let Ok(rid) = browser_request_id(request_id) else {
        failure_audit(pool, ACTION, &actor, client_ip, request_id, "FORBIDDEN").await?;
        return Err(DomainError::Forbidden.into());
    };
    let target = rid.to_string();
    let mut tx = pool.begin().await?;
    let row: Option<RequestRow> = sqlx::query_as(SELECT_REQUEST_FOR_UPDATE)
        .bind(rid)
        .fetch_optional(&mut *tx)
        .await?;
    let checked = match &row {
        Some(r) => request_status(&r.status).map(|s| Some((r.employee_id.as_str(), s)))?,
        None => None,
    };
    let checks = awaiting_document(&actor.id, false, checked)
        .and_then(|()| document_upload(&actor.id, rid, data));
    let (file_key, content_type, row) = match (checks, row) {
        (Ok((file_key, content_type)), Some(row)) => (file_key, content_type, row),
        (result, _) => {
            let error = result.err().unwrap_or(DomainError::Forbidden);
            tx.rollback().await?;
            let outcome = match error {
                DomainError::Forbidden => "FORBIDDEN",
                _ => "VALIDATION_ERROR",
            };
            failure_audit(pool, ACTION, &actor, client_ip, &target, outcome).await?;
            return Err(error.into());
        }
    };
    sqlx::query(
        "INSERT INTO leave_documents (
          request_id, file_key, content_type, size_bytes, uploaded_by
        )
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (request_id) DO UPDATE
          SET file_key = EXCLUDED.file_key,
              content_type = EXCLUDED.content_type,
              size_bytes = EXCLUDED.size_bytes,
              uploaded_by = EXCLUDED.uploaded_by,
              uploaded_at = now()",
    )
    .bind(rid)
    .bind(&file_key)
    .bind(content_type)
    .bind(i32::try_from(data.len()).map_err(|_| Error::Internal)?)
    .bind(&actor.id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE leave_requests
         SET document_status = 'RECEIVED',
             status = 'PENDING_APPROVAL'
         WHERE id = $1",
    )
    .bind(rid)
    .execute(&mut *tx)
    .await?;
    insert_audit(&mut tx, ACTION, &actor, client_ip, &target, "OK").await?;
    storage
        .put_bytes(&file_key, data, content_type)
        .map_err(|_| Error::Internal)?;
    let item = row
        .request()?
        .document_received()
        .own_item(row.decision_note.clone(), row.created_at());
    tx.commit().await?;
    Ok(item)
}
