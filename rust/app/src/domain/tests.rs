//! Replay the results of generate.py. The first line supplies shared input
//! fields. Each following line changes only the inputs relevant to one case.
use super::*;
use chrono::Datelike;
use documents::*;
use leave::*;
use requests::*;
use serde_json::Value;
use std::collections::HashSet;

#[derive(serde::Deserialize)]
struct Inputs {
    actor: Option<Actor>,
    admin: bool,
    owner: String,
    manager: Option<String>,
    updated: bool,
    base: String,
    id: String,
    preview_id: Option<String>,
    leave_type: String,
    chat_label: String,
    lt: Option<LeaveType>,
    balance: Option<LeaveBalance>,
    start: String,
    end: String,
    half: bool,
    holidays: HashSet<NaiveDate>,
    overlap: bool,
    teammates: i64,
    now: Timestamp,
    expires: Timestamp,
    days: Days,
    existing: Option<String>,
    status: String,
    document: Option<DocumentStatus>,
    reason: Option<String>,
    note: Option<String>,
    decision: String,
    present: bool,
    storage: bool,
    #[serde(default)]
    missing_file: bool,
    data: Vec<u8>,
    size: usize,
    payslip: PayslipDownload,
    value: Option<String>,
    #[serde(default)]
    field: String,
    email: Option<String>,
    #[serde(default)]
    admins: Vec<String>,
}

fn json(value: impl Serialize) -> String {
    // INFALLIBLE: only serializable domain result types and fixture values.
    serde_json::to_string(&value).expect("fixture serialization")
}

impl Inputs {
    fn period(&self) -> Result<Period> {
        Period::parse(&self.start, &self.end, self.half)
    }

    fn request(&self, id: Uuid) -> Result<LeaveRequest> {
        Ok(LeaveRequest {
            id,
            display_name: self.lt.as_ref().ok_or(Forbidden)?.display_name.clone(),
            period: self.period()?,
            working_days: self.days,
            status: status_filter(Some(&self.status))?.ok_or(Forbidden)?,
            document_status: self.document,
            reason: self.reason.clone(),
        })
    }

    fn team(&self, id: Uuid) -> Result<TeamRequest> {
        let period = self.period()?;
        Ok(TeamRequest {
            id,
            full_name: self.actor.as_ref().ok_or(Forbidden)?.full_name.clone(),
            chat_label: self.chat_label.clone(),
            start_date: period.start_date,
            end_date: period.end_date,
            working_days: self.days,
        })
    }

    fn preview(&self, actor: &Actor) -> Result<String> {
        let period = self.period()?;
        parse::leave_type_key(&self.leave_type)?;
        let lt = resolve_leave_type(&self.leave_type, self.lt.as_ref())?;
        let days = period.working_days(&self.holidays)?;
        check_days(days, None)?;
        check_own_overlap(self.overlap)?;
        let quote = Quote::new(period, days, &lt.display_name, self.balance)?;
        let count = teammate_overlap(actor.reporting_manager_id.as_deref(), self.teammates);
        Ok(json(quote.response(
            parse_uuid(&self.id, "preview_id")?,
            preview_expiry(self.now)?,
            lt,
            count,
        )))
    }

    fn submit(&self, actor: &Actor) -> Result<String> {
        parse_uuid(self.preview_id.as_deref().unwrap_or(&self.id), "preview_id")?;
        let id = parse_uuid(&self.id, "request_id")?;
        let first = if self.existing.as_deref() == Some("first") {
            Some(self.request(id)?)
        } else {
            None
        };
        if let Some(result) = existing_submission(
            &actor.id,
            first.as_ref().map(|r| (self.owner.as_str(), r)),
            &self.base,
        )? {
            return Ok(json(result));
        }
        require_owner(&actor.id, self.present.then_some(self.owner.as_str()))?;
        if self.existing.as_deref() == Some("locked") {
            return Ok(json(self.request(id)?.submit_response(&self.base)));
        }
        check_expiry(self.now, self.expires)?;
        let lt = current_leave_type(self.lt.as_ref())?;
        let period = self.period()?;
        let days = period.working_days(&self.holidays)?;
        check_days(days, Some(self.days))?;
        check_own_overlap(self.overlap)?;
        check_hold(
            self.balance,
            &lt.display_name,
            period.start_date.year(),
            days,
        )?;
        let req = Submission::new(lt.requires_document, self.value.as_deref())
            .inserted(id, lt, period, days);
        Ok(json(req.submit_response(&self.base)))
    }

    fn run(mut self, method: &str) -> Result<String> {
        let actor = self.actor.as_ref();
        let value = self.value.as_deref();
        let text = value.unwrap_or_default();
        let id = || parse_uuid(&self.id, "request_id");
        let status = || status_filter(Some(&self.status))?.ok_or(Forbidden);
        let owner = self.owner.as_str();
        let base = &self.base;
        Ok(match method {
            "date" => json(parse_iso_date(text, &self.field)?),
            "uuid" => json(parse_uuid(text, &self.field)?),
            "ip" => json(parse::normalize_ip(value)),
            "d1" => {
                // INFALLIBLE: generated cases here contain finite Decimal inputs.
                json(d1(text.parse().expect("decimal input")))
            }
            "document" => {
                self.data.resize(self.size, 0);
                json(detect_allowed_document_type(&self.data)?)
            }
            "urls" => json((upload_url(base, id()?), payslip_url(base, text))),
            "actor" => json(active_actor(actor, self.admin)?),
            "status" => {
                employee_status(&self.status, self.admin, value)?;
                if self.admin {
                    active_actor(actor, true)?;
                }
                json(status_updated(self.updated, "target", &self.status)?)
            }
            "approvers" => json(approver_emails(
                actor.ok_or(Forbidden)?,
                self.email,
                self.admins,
            )),
            "type" => {
                let key = parse::leave_type_key(&self.leave_type)?;
                let lt = resolve_leave_type(&self.leave_type, self.lt.as_ref())?;
                json((key, &lt.code))
            }
            "days" => json(self.period()?.working_days(&self.holidays)?),
            "balance" => {
                let lt = self.lt.as_ref().ok_or(Forbidden)?;
                json(LeaveBalanceListResponse {
                    year: 2026,
                    balances: self
                        .balance
                        .into_iter()
                        .map(|b| b.item(lt.code.clone(), lt.display_name.clone()))
                        .collect(),
                })
            }
            "preview" => self.preview(actor.ok_or(Forbidden)?)?,
            "submit" => self.submit(actor.ok_or(Forbidden)?)?,
            "filter" => json(status_filter(value)?),
            "own" => {
                let mut requests = vec![];
                if self.present {
                    requests.push(self.request(id()?)?.own_item(self.note, self.now));
                }
                json(MyLeaveRequestListResponse {
                    year: 2026,
                    requests,
                })
            }
            "cancel" => json((
                cancel(
                    "alice",
                    id()?,
                    self.present.then_some((owner, status()?, self.days)),
                )?,
                clean_reason(value),
            )),
            "team" => {
                let mut requests = vec![];
                if self.present {
                    let pending = match status()? {
                        RequestStatus::PendingDocument => PendingStatus::PendingDocument,
                        RequestStatus::PendingApproval => PendingStatus::PendingApproval,
                        _ => return Err(Validation("invalid pending-team fixture".into())),
                    };
                    requests.push(self.team(id()?)?.pending(
                        self.half,
                        pending,
                        self.document,
                        self.teammates,
                    ));
                }
                json(PendingTeamLeaveResponse { requests })
            }
            "decide" => {
                let decision = admin_decision(&self.decision)?;
                let (id, note) = decision_input(&self.id, decision, value, self.admin)?;
                check_decision(
                    "alice",
                    self.admin,
                    decision,
                    self.present
                        .then_some((owner, self.manager.as_deref(), status()?)),
                )?;
                json((
                    self.team(id)?.decision(decision, note),
                    self.balance.ok_or(Forbidden)?.remaining(),
                ))
            }
            "payslips" => {
                let slip = self.payslip;
                let payslips = self
                    .present
                    .then(|| PayslipItem::new(base, slip.period_id, slip.pay_date))
                    .into_iter()
                    .collect();
                json(PayslipListResponse {
                    year: 2026,
                    payslips,
                })
            }
            "metadata" => {
                let meta = payslip_for_download(self.present.then_some(self.payslip))?;
                json((&meta, audit_target("alice", &meta.period_id)))
            }
            "download" => {
                require_storage(self.storage.then_some(()))?;
                let meta = payslip_for_download(self.present.then_some(self.payslip))?;
                json((
                    meta,
                    payslip_bytes((!self.missing_file).then_some(self.data))?,
                ))
            }
            "context" => {
                let id = browser_request_id(&self.id)?;
                require_owner("alice", self.present.then_some(owner))?;
                json(self.request(id)?.own_item(self.note, self.now))
            }
            "mark" | "upload" => {
                let id = if method == "upload" {
                    require_storage(self.storage.then_some(()))?;
                    browser_request_id(&self.id)?
                } else {
                    id()?
                };
                awaiting_document(
                    "alice",
                    self.admin,
                    self.present.then_some((owner, status()?)),
                )?;
                let row = self.request(id)?;
                if method == "upload" {
                    let (key, mime) = document_upload("alice", id, &self.data)?;
                    json((
                        row.document_received().own_item(self.note, self.now),
                        key,
                        mime,
                    ))
                } else {
                    json(row.document_received().own_item(self.note, self.now))
                }
            }
            _ => return Err(Validation(format!("unrecognized fixture {method}"))),
        })
    }
}

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

fn python_tables(methods: &[&str]) -> TestResult {
    let mut lines = include_str!("cases.jsonl").lines();
    let defaults: serde_json::Map<String, Value> =
        serde_json::from_str(lines.next().ok_or("no inputs")?)?;
    let mut counts = std::collections::BTreeMap::new();
    for (index, line) in lines.enumerate() {
        let (method, overrides, expected): (String, serde_json::Map<String, Value>, Value) =
            serde_json::from_str(line)?;
        if !methods.contains(&method.as_str()) {
            continue;
        }
        let mut args = defaults.clone();
        args.extend(overrides);
        let inputs: Inputs = serde_json::from_value(Value::Object(args))?;
        let actual = inputs
            .run(&method)
            .unwrap_or_else(|e| json((e.status_code(), e.message())));
        assert_eq!(actual, json(expected), "cases.jsonl:{} {line}", index + 2);
        *counts.entry(method).or_insert(0) += 1;
    }
    assert_eq!(counts.len(), methods.len(), "missing cases for {methods:?}");
    println!("{counts:?}");
    Ok(())
}

#[test]
fn parsing() -> TestResult {
    python_tables(&["date", "uuid", "ip", "urls", "type", "filter"])
}

#[test]
fn actors_and_permissions() -> TestResult {
    python_tables(&["actor", "status", "approvers"])
}

#[test]
fn days_and_balances() -> TestResult {
    python_tables(&["days", "d1", "balance"])
}

#[test]
fn previews() -> TestResult {
    python_tables(&["preview"])
}

#[test]
fn submissions() -> TestResult {
    python_tables(&["submit"])
}

#[test]
fn requests_and_decisions() -> TestResult {
    python_tables(&["own", "team", "cancel", "decide"])
}

#[test]
fn payslips() -> TestResult {
    python_tables(&["payslips", "metadata", "download"])
}

#[test]
fn supporting_documents() -> TestResult {
    python_tables(&["document", "context", "mark", "upload"])
}
