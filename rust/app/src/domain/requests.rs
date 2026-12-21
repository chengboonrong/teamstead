use super::*;
use crate::pycompat::text::{strip, upper};
use leave::{LeaveType, Period, require_owner};

#[derive(Clone, Copy, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[sqlx(type_name = "varchar", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RequestStatus {
    PendingDocument,
    PendingApproval,
    Approved,
    Rejected,
    Cancelled,
}
use RequestStatus::*;

#[derive(Clone, Copy, Serialize, sqlx::Type)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[sqlx(type_name = "varchar", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(test, derive(serde::Deserialize))]
pub enum DocumentStatus {
    Missing,
    Received,
}

pub fn status_filter(input: Option<&str>) -> Result<Option<RequestStatus>> {
    let Some(s) = input else {
        return Ok(None);
    };
    Ok(Some(match upper(strip(s)).as_str() {
        "PENDING_DOCUMENT" => PendingDocument,
        "PENDING_APPROVAL" => PendingApproval,
        "APPROVED" => Approved,
        "REJECTED" => Rejected,
        "CANCELLED" => Cancelled,
        _ => return Err(Validation(format!("Invalid status filter: {s}"))),
    }))
}

#[derive(sqlx::FromRow)]
pub struct LeaveRequest {
    pub id: Uuid,
    pub display_name: String,
    #[sqlx(flatten)]
    pub period: Period,
    pub working_days: Days,
    pub status: RequestStatus,
    pub document_status: Option<DocumentStatus>,
    pub reason: Option<String>,
}

/// Values required for INSERT, before Postgres assigns the request ID.
pub struct Submission {
    pub status: RequestStatus,
    pub document_status: Option<DocumentStatus>,
    pub reason: Option<String>,
}

impl Submission {
    pub fn new(requires_document: bool, reason: Option<&str>) -> Self {
        let (status, document_status) = if requires_document {
            (PendingDocument, Some(DocumentStatus::Missing))
        } else {
            (PendingApproval, None)
        };
        Self {
            status,
            document_status,
            reason: clean_reason(reason).map(str::to_owned),
        }
    }

    pub fn inserted(self, id: Uuid, lt: &LeaveType, period: Period, days: Days) -> LeaveRequest {
        LeaveRequest {
            id,
            display_name: lt.display_name.clone(),
            period,
            working_days: days,
            status: self.status,
            document_status: self.document_status,
            reason: self.reason,
        }
    }
}

impl LeaveRequest {
    pub fn submit_response(&self, base: &str) -> SubmitLeaveResponse {
        SubmitLeaveResponse {
            request_id: self.id,
            status: self.status,
            leave_type: self.display_name.clone(),
            start_date: self.period.start_date,
            end_date: self.period.end_date,
            half_day: self.period.half_day,
            working_days: d1(self.working_days),
            reason: self.reason.clone(),
            document_status: self.document_status,
            upload_url: (self.status == PendingDocument).then(|| upload_url(base, self.id)),
        }
    }

    pub fn own_item(
        self,
        decision_note: Option<String>,
        created_at: Timestamp,
    ) -> MyLeaveRequestItem {
        MyLeaveRequestItem {
            request_id: self.id,
            leave_type: self.display_name,
            start_date: self.period.start_date,
            end_date: self.period.end_date,
            half_day: self.period.half_day,
            working_days: d1(self.working_days),
            status: self.status,
            document_status: self.document_status,
            reason: self.reason,
            decision_note,
            created_at,
        }
    }

    pub fn document_received(mut self) -> Self {
        self.status = PendingApproval;
        self.document_status = Some(DocumentStatus::Received);
        self
    }
}

/// Before locking a preview, check the existing row's owner. After locking,
/// Python checks the preview owner instead and returns any second hit as-is;
/// Rust keeps that second check to mirror it, though the employee lock
/// (ADR-118) already serializes submissions, so it never finds a row.
pub fn existing_submission(
    actor: &str,
    existing: Option<(&str, &LeaveRequest)>,
    base: &str,
) -> Result<Option<SubmitLeaveResponse>> {
    let Some((owner, request)) = existing else {
        return Ok(None);
    };
    require_owner(actor, Some(owner))?;
    Ok(Some(request.submit_response(base)))
}

#[derive(Serialize)]
pub struct SubmitLeaveResponse {
    request_id: Uuid,
    status: RequestStatus,
    leave_type: String,
    start_date: NaiveDate,
    end_date: NaiveDate,
    half_day: bool,
    working_days: Days,
    reason: Option<String>,
    document_status: Option<DocumentStatus>,
    upload_url: Option<String>,
}

#[derive(Serialize)]
pub struct MyLeaveRequestItem {
    pub request_id: Uuid,
    pub leave_type: String,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    half_day: bool,
    pub working_days: Days,
    pub status: RequestStatus,
    pub document_status: Option<DocumentStatus>,
    reason: Option<String>,
    decision_note: Option<String>,
    #[serde(serialize_with = "timestamp")]
    created_at: Timestamp,
}

#[derive(Serialize)]
pub struct MyLeaveRequestListResponse<Year> {
    pub year: Year,
    pub requests: Vec<MyLeaveRequestItem>,
}

#[derive(Serialize)]
pub struct CancelLeaveResponse {
    request_id: Uuid,
    status: RequestStatus,
    pub released_days: Days,
}

pub fn cancel(
    actor: &str,
    id: Uuid,
    row: Option<(&str, RequestStatus, Days)>,
) -> Result<CancelLeaveResponse> {
    let (owner, status, days) = row.ok_or(Forbidden)?;
    require_owner(actor, Some(owner))?;
    if !matches!(status, PendingDocument | PendingApproval) {
        return Err(Validation(
            "Only pending leave requests can be cancelled from chat.".into(),
        ));
    }
    Ok(CancelLeaveResponse {
        request_id: id,
        status: Cancelled,
        released_days: d1(days),
    })
}

// The manager query selects only chat_label. Keep display_name and private notes
// out of the inputs as well as the serialized fields.
#[derive(sqlx::FromRow)]
pub struct TeamRequest {
    pub id: Uuid,
    pub full_name: String,
    pub chat_label: String,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub working_days: Days,
}

/// The pending-team query only returns these two states (domain.py:1320).
#[derive(Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[derive(sqlx::Type)]
#[sqlx(type_name = "varchar", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PendingStatus {
    PendingDocument,
    PendingApproval,
}

impl TeamRequest {
    pub fn pending(
        self,
        half_day: bool,
        status: PendingStatus,
        document_status: Option<DocumentStatus>,
        overlap: i64,
    ) -> TeamLeaveRequestItem {
        TeamLeaveRequestItem {
            request_id: self.id,
            employee_name: self.full_name,
            leave_type: self.chat_label,
            start_date: self.start_date,
            end_date: self.end_date,
            half_day,
            working_days: d1(self.working_days),
            status,
            document_status,
            teammate_overlap_count: overlap,
        }
    }

    pub fn decision(self, decision: Decision, note: Option<&str>) -> ManagerDecisionResponse {
        ManagerDecisionResponse {
            request_id: self.id,
            employee_name: self.full_name,
            leave_type: self.chat_label,
            start_date: self.start_date,
            end_date: self.end_date,
            working_days: d1(self.working_days),
            status: decision,
            decision_note: note.map(str::to_owned),
        }
    }
}

#[derive(Serialize)]
pub struct TeamLeaveRequestItem {
    request_id: Uuid,
    employee_name: String,
    leave_type: String,
    start_date: NaiveDate,
    end_date: NaiveDate,
    half_day: bool,
    working_days: Days,
    status: PendingStatus,
    document_status: Option<DocumentStatus>,
    teammate_overlap_count: i64,
}

#[derive(Serialize)]
pub struct PendingTeamLeaveResponse {
    pub requests: Vec<TeamLeaveRequestItem>,
}

#[derive(Clone, Copy, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[sqlx(type_name = "varchar", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Decision {
    Approved,
    Rejected,
}

#[derive(Serialize)]
pub struct ManagerDecisionResponse {
    request_id: Uuid,
    employee_name: String,
    leave_type: String,
    start_date: NaiveDate,
    end_date: NaiveDate,
    working_days: Days,
    status: Decision,
    decision_note: Option<String>,
}

pub fn admin_decision(value: &str) -> Result<Decision> {
    match value {
        "APPROVED" => Ok(Decision::Approved),
        "REJECTED" => Ok(Decision::Rejected),
        _ => Err(Validation("decision must be APPROVED or REJECTED.".into())),
    }
}

/// Parse the UUID before checking the note and before looking up the request.
pub fn decision_input<'a>(
    id: &str,
    decision: Decision,
    note: Option<&'a str>,
    admin: bool,
) -> Result<(Uuid, Option<&'a str>)> {
    let id = parse_uuid(id, "request_id")?;
    Ok((id, decision_note(decision, note, admin)?))
}

pub(super) fn decision_note(
    decision: Decision,
    note: Option<&str>,
    admin: bool,
) -> Result<Option<&str>> {
    let note = clean_reason(note);
    if decision == Decision::Rejected && note.is_none() {
        return Err(Validation(
            if admin {
                "A non-empty note is required when rejecting."
            } else {
                "rejection_reason must be non-empty."
            }
            .into(),
        ));
    }
    Ok(note)
}

pub fn check_decision(
    actor: &str,
    admin: bool,
    decision: Decision,
    row: Option<(&str, Option<&str>, RequestStatus)>,
) -> Result<()> {
    let (employee, manager, status) = row.ok_or(Forbidden)?;
    let required_manager = if admin { None } else { Some(actor) };
    if employee == actor || manager != required_manager {
        return Err(Forbidden);
    }
    match decision {
        Decision::Approved if status != PendingApproval => Err(Validation(
            "Leave request must be in PENDING_APPROVAL status to be approved.".into(),
        )),
        Decision::Rejected if !matches!(status, PendingApproval | PendingDocument) => Err(
            Validation("Decided or cancelled leave requests cannot be rejected.".into()),
        ),
        _ => Ok(()),
    }
}
