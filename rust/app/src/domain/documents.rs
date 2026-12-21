use super::*;
use DomainError::Unavailable;
use requests::RequestStatus;

pub const MAX_DOCUMENT_BYTES: usize = 10 * 1024 * 1024;

pub fn detect_allowed_document_type(data: &[u8]) -> Result<(&'static str, &'static str)> {
    if data.is_empty() {
        return Err(Validation("Uploaded file is empty.".into()));
    }
    if data.len() > MAX_DOCUMENT_BYTES {
        return Err(Validation(
            "Uploaded file exceeds the 10 MB size limit.".into(),
        ));
    }
    if data.starts_with(b"%PDF-") {
        return Ok(("application/pdf", ".pdf"));
    }
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok(("image/png", ".png"));
    }
    if data.starts_with(b"\xff\xd8\xff") {
        return Ok(("image/jpeg", ".jpg"));
    }
    Err(Validation(
        "Unsupported file format. Please upload a PDF, PNG, or JPEG document.".into(),
    ))
}

pub fn require_storage<T>(storage: Option<T>) -> Result<T> {
    storage.ok_or(Unavailable("Private object storage is not configured."))
}

pub fn browser_request_id(input: &str) -> Result<Uuid> {
    parse_uuid(input, "request_id").map_err(|_| Forbidden)
}

pub fn awaiting_document(
    actor: &str,
    hr_admin: bool,
    row: Option<(&str, RequestStatus)>,
) -> Result<()> {
    let (owner, status) = row.ok_or(Forbidden)?;
    if !hr_admin {
        leave::require_owner(actor, Some(owner))?;
    }
    if status != RequestStatus::PendingDocument {
        return Err(Validation(
            "Leave request is not awaiting a document.".into(),
        ));
    }
    Ok(())
}

/// After ownership and status checks, before the database writes.
pub fn document_upload(actor: &str, id: Uuid, data: &[u8]) -> Result<(String, &'static str)> {
    let (mime, ext) = detect_allowed_document_type(data)?;
    Ok((format!("leave-documents/{actor}/{id}{ext}"), mime))
}

#[derive(Serialize)]
pub struct PayslipItem {
    period_id: String,
    pay_date: NaiveDate,
    download_url: String,
}

impl PayslipItem {
    pub fn new(base: &str, period_id: String, pay_date: NaiveDate) -> Self {
        let download_url = payslip_url(base, &period_id);
        Self {
            period_id,
            pay_date,
            download_url,
        }
    }
}

#[derive(Serialize)]
pub struct PayslipListResponse<Year> {
    pub year: Year,
    pub payslips: Vec<PayslipItem>,
}

#[cfg_attr(test, derive(serde::Deserialize, Serialize))]
pub struct PayslipDownload {
    pub employee_id: String,
    pub period_id: String,
    pub pay_date: NaiveDate,
    pub file_key: String,
}

pub fn payslip_for_download(row: Option<PayslipDownload>) -> Result<PayslipDownload> {
    row.ok_or(Forbidden)
}

pub fn payslip_bytes(bytes: Option<Vec<u8>>) -> Result<Vec<u8>> {
    bytes.ok_or(Unavailable(
        "Payslip file is unavailable in private storage.",
    ))
}
