//! Post-commit leave notifications. A failed delivery must never fail a leave request.
use std::time::Duration;

use chrono::{Datelike, NaiveDate};
use lettre::{
    Message, SmtpTransport, Transport,
    message::{Mailbox, MultiPart},
    transport::smtp::authentication::Credentials,
};
use rust_decimal::Decimal;
use tokio::sync::{Notify, RwLock};
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;

use crate::{
    domain::requests::{Decision, DocumentStatus},
    page,
    pycompat::web::{html_escape, quote_path},
    settings::{Integer, Settings},
};

// A shared guard covers each blocking send. Shutdown closes admission
// under the write guard so a new delivery cannot race the final idle check.
static SMTP_OPEN: RwLock<bool> = RwLock::const_new(true);
static SMTP_DEADLINE: Notify = Notify::const_new();

pub fn sending_mail() -> bool {
    SMTP_OPEN.try_write().is_err()
}

pub async fn wait_for_smtp(deadline: Instant) {
    drain_smtp(&SMTP_OPEN, deadline).await;
}

async fn drain_smtp(open: &RwLock<bool>, deadline: Instant) {
    loop {
        if let Ok(mut accepting) = open.try_write() {
            *accepting = false;
            return;
        }
        if timeout_at(deadline, open.write()).await.is_err() {
            // After a failed read lettre can wait another full timeout on
            // QUIT. Release the post-commit response at the drain deadline.
            SMTP_DEADLINE.notify_waiters();
            sleep(Duration::from_millis(100)).await;
            return;
        }
        // Uvicorn gives connections 100 ms to finish after synchronous
        // SMTP unblocks. A second request can enter SMTP during that time,
        // including one queued behind our write guard. Check again.
        sleep(Duration::from_millis(100)).await;
    }
}

struct OutboundEmail {
    to: Vec<String>,
    subject: String,
    body_text: String,
    body_html: String,
}

struct LoggingEmailTransport;

#[cfg(test)]
thread_local! {
    static SENT: std::cell::RefCell<Vec<(Vec<String>, String, String)>> = Default::default();
}

/// Test only: the (to, subject, body) of each email this thread sent without SMTP.
#[cfg(test)]
pub(crate) fn take_sent() -> Vec<(Vec<String>, String, String)> {
    SENT.with(|sent| sent.take())
}

impl LoggingEmailTransport {
    fn send(&self, message: &OutboundEmail) {
        #[cfg(test)]
        SENT.with(|sent| {
            sent.borrow_mut().push((
                message.to.clone(),
                message.subject.clone(),
                message.body_text.clone(),
            ))
        });
        eprintln!("Email (log-only transport) recipients={}", message.to.len());
    }
}

#[derive(Clone)]
pub struct SmtpEmailTransport {
    host: String,
    port: Integer,
    from_email: String,
    username: String,
    password: String,
    use_tls: bool,
    timeout: Duration,
}

impl SmtpEmailTransport {
    pub fn new(
        host: String,
        port: Integer,
        from_email: String,
        username: String,
        password: String,
        use_tls: bool,
        timeout_seconds: Duration,
    ) -> Self {
        Self {
            host,
            port,
            from_email,
            username,
            password,
            use_tls,
            timeout: timeout_seconds,
        }
    }

    fn send(&self, message: OutboundEmail) -> Result<(), Box<dyn std::error::Error>> {
        if message.to.is_empty() {
            return Ok(());
        }
        // EmailMessage rejects split headers that lettre would encode and send.
        for header in [&self.from_email, &message.subject]
            .into_iter()
            .chain(&message.to)
        {
            if header.contains([
                '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}',
                '\u{2029}',
            ]) {
                return Err("line break in email header".into());
            }
        }
        let mut mime = Message::builder().from(self.from_email.parse()?);
        let recipients = mailboxes(&message.to);
        if recipients.is_empty() {
            return Err("no valid email recipient".into());
        }
        for mailbox in recipients {
            mime = mime.to(mailbox);
        }
        let email = mime
            .subject(message.subject)
            .multipart(MultiPart::alternative_plain_html(
                message.body_text,
                message.body_html,
            ))?;
        let mut port = self.port.parse::<u16>()?;
        let mut host = self.host.as_str();
        // smtplib.SMTP.connect: with port 0, a single "host:port" is split.
        if port == 0
            && let Some((h, p)) = host.split_once(':')
            && !p.contains(':')
        {
            host = h;
            port = p.parse()?;
        }
        let mut client = if self.use_tls {
            SmtpTransport::starttls_relay(host)?
        } else {
            SmtpTransport::builder_dangerous(host)
        };
        if !self.username.is_empty() {
            client = client.credentials(Credentials::new(
                self.username.clone(),
                self.password.clone(),
            ));
        }
        client
            .port(if port == 0 { 25 } else { port })
            .timeout(Some(self.timeout))
            .allow_partial_recipients(true)
            .build()
            .send(&email)?;
        Ok(())
    }
}

/// smtplib fails only when every recipient is refused, so skip the ones lettre cannot parse.
fn mailboxes(to: &[String]) -> Vec<Mailbox> {
    to.iter()
        .filter_map(|recipient| {
            recipient
                .parse()
                .inspect_err(|_| eprintln!("Skipping invalid email recipient"))
                .ok()
        })
        .collect()
}

#[derive(Clone)]
pub struct Notifier {
    transport: Option<SmtpEmailTransport>,
    admin_url: String,
}

impl Notifier {
    pub fn from_settings(settings: &Settings) -> Self {
        let transport = (!settings.smtp_host.is_empty()).then(|| {
            SmtpEmailTransport::new(
                settings.smtp_host.clone(),
                settings.smtp_port.clone(),
                settings.smtp_from_email.clone(),
                settings.smtp_username.clone(),
                settings.smtp_password.clone(),
                settings.smtp_use_tls,
                Duration::from_secs(10),
            )
        });
        Self::new(transport, settings.public_issuer())
    }

    pub fn new(transport: Option<SmtpEmailTransport>, admin_url: &str) -> Self {
        Self {
            transport,
            admin_url: admin_url.trim_end_matches('/').into(),
        }
    }

    async fn _safe_send(&self, message: OutboundEmail) {
        if message.to.is_empty() {
            return;
        }
        let Some(transport) = self.transport.clone() else {
            return LoggingEmailTransport.send(&message);
        };
        // lettre's synchronous transport also limits the read and write phases.
        let deadline = SMTP_DEADLINE.notified();
        let sending = SMTP_OPEN.read().await;
        if !*sending {
            return;
        }
        let send = tokio::task::spawn_blocking(move || {
            let _sending = sending;
            transport.send(message).is_ok()
        });
        let result = tokio::select! {
            result = send => result,
            _ = deadline => {
                eprintln!("SMTP delivery still pending at shutdown");
                return;
            }
        };
        if !matches!(result, Ok(true)) {
            eprintln!("Failed to send email");
        }
    }

    /// `to_manager`: the approver is the employee's manager, who decides in the chat. Otherwise
    /// HR decides in the admin UI.
    pub async fn on_submission(
        &self,
        leave: &Leave,
        employee_name: &str,
        working_days: Decimal,
        document: Option<DocumentStatus>,
        to_manager: bool,
        approver_emails: Vec<String>,
    ) {
        let mut rows = leave.rows();
        rows.push(("Length", days(working_days)));
        if let Some(status) = document {
            let status = match status {
                DocumentStatus::Missing => "Not uploaded yet",
                DocumentStatus::Received => "Received",
            };
            rows.push(("Document", status.into()));
        }
        let intro = match (document, to_manager) {
            (Some(DocumentStatus::Missing), _) => {
                "You can approve it after the employee uploads the document."
            }
            (_, true) => "Waiting for your decision.",
            (_, false) => "This employee has no manager, so HR decides.",
        };
        self._safe_send(
            Content {
                title: format!("{employee_name} requested leave"),
                intro: intro.into(),
                rows,
                action: self.decide(to_manager, "Review request"),
                request: Some(leave.id),
            }
            .email(
                approver_emails,
                format!("Leave request: {employee_name}, {}", leave.dates()),
            ),
        )
        .await;
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "each value is a line of the email"
    )]
    pub async fn on_decision(
        &self,
        leave: &Leave,
        employee_email: &str,
        decision: Decision,
        working_days: Decimal,
        remaining_balance: Decimal,
        approver_name: &str,
        note: Option<&str>,
    ) {
        let outcome = match decision {
            Decision::Approved => "is approved",
            Decision::Rejected => "was not approved",
        };
        let mut rows = leave.rows();
        rows.push(("Length", days(working_days)));
        rows.push(("Decided by", approver_name.into()));
        rows.extend(
            note.filter(|s| !s.is_empty())
                .map(|note| ("Note", note.into())),
        );
        rows.push(("Balance left", days(remaining_balance)));
        self._safe_send(
            Content {
                title: format!("Your leave {outcome}"),
                intro: String::new(),
                rows,
                action: Action::None,
                request: Some(leave.id),
            }
            .email(
                vec![employee_email.into()],
                format!("Your leave on {} {outcome}", leave.dates()),
            ),
        )
        .await;
    }

    pub async fn on_cancellation(
        &self,
        leave: &Leave,
        employee_name: &str,
        approver_emails: Vec<String>,
        reason: Option<&str>,
    ) {
        // The request is closed, so the approver no longer needs the leave type.
        let mut rows = vec![leave.date_row()];
        rows.extend(
            reason
                .filter(|s| !s.is_empty())
                .map(|reason| ("Reason", reason.into())),
        );
        self._safe_send(
            Content {
                title: format!("{employee_name} withdrew a leave request"),
                intro: "You don't need to do anything.".into(),
                rows,
                action: Action::None,
                request: Some(leave.id),
            }
            .email(
                approver_emails,
                format!(
                    "Leave request withdrawn: {employee_name}, {}",
                    leave.dates()
                ),
            ),
        )
        .await;
    }

    /// U3 (ADR-131): tells the employee that HR cancelled their request. Like
    /// `on_cancellation`, but with no free text: HR's reason stays in the history.
    pub async fn on_hr_cancellation(
        &self,
        leave: &Leave,
        employee_email: &str,
        restored_days: Decimal,
    ) {
        let mut rows = leave.rows();
        rows.push(("Days returned", days(restored_days)));
        self._safe_send(
            Content {
                title: "HR cancelled your leave".into(),
                intro: "If you have questions, contact HR.".into(),
                rows,
                action: Action::None,
                request: Some(leave.id),
            }
            .email(
                vec![employee_email.into()],
                format!("HR cancelled your leave on {}", leave.dates()),
            ),
        )
        .await;
    }

    /// U3 (ADR-131): tells the employee that HR corrected their approved request's days.
    pub async fn on_correction(
        &self,
        leave: &Leave,
        employee_email: &str,
        old_days: Decimal,
        new_days: Decimal,
    ) {
        let mut rows = leave.rows();
        rows.push(("Length before", days(old_days)));
        rows.push(("Length now", days(new_days)));
        self._safe_send(
            Content {
                title: "HR corrected your leave".into(),
                intro: "Your leave is still approved. Only its length changed.".into(),
                rows,
                action: Action::None,
                request: Some(leave.id),
            }
            .email(
                vec![employee_email.into()],
                format!("HR corrected your leave on {}", leave.dates()),
            ),
        )
        .await;
    }

    /// B7 (ADR-132): tells HR that a submission has no eligible approver because the
    /// employee's manager is not active. No free text from the request.
    pub async fn on_stranded_submission(
        &self,
        request_id: Uuid,
        employee_id: &str,
        employee_name: &str,
        hr_emails: Vec<String>,
    ) {
        let title = format!("{employee_name}'s leave request needs an approver");
        self._safe_send(
            Content {
                title: title.clone(),
                intro: "Their manager is not active, so no one can approve it. HR cannot approve \
                        it in the manager's place. Give them a new manager."
                    .into(),
                rows: vec![("Employee", format!("{employee_name} ({employee_id})"))],
                action: self.link("Reassign manager", "employees"),
                request: Some(request_id),
            }
            .email(hr_emails, title),
        )
        .await;
    }

    /// B7 (ADR-132): tells HR that a manager left ACTIVE with direct reports. Their pending
    /// work moves only when HR reassigns them.
    pub async fn on_stranded_team(
        &self,
        hr_emails: Vec<String>,
        employee_id: &str,
        employee_name: &str,
        reports: i64,
        pending: i64,
    ) {
        let title = format!("{employee_name}'s team needs a new manager");
        self._safe_send(
            Content {
                title: title.clone(),
                intro: format!(
                    "{employee_name} is no longer active. No one can approve the team's leave \
                     until HR reassigns them."
                ),
                rows: vec![
                    ("Former manager", format!("{employee_name} ({employee_id})")),
                    ("Direct reports", reports.to_string()),
                    ("Pending requests", pending.to_string()),
                ],
                action: self.link("Reassign team", "employees"),
                request: None,
            }
            .email(hr_emails, title),
        )
        .await;
    }

    /// B7 (ADR-132): tells the new approver that an employee's pending requests now wait
    /// for them, after HR reassigned or unassigned the employee's manager.
    pub async fn on_reassignment(
        &self,
        handover: Handover,
        employee_id: &str,
        employee_name: &str,
    ) {
        let title = format!("You now approve {employee_name}'s leave");
        self._safe_send(
            Content {
                title: title.clone(),
                intro: "HR changed who approves this employee's leave.".into(),
                rows: vec![
                    ("Employee", format!("{employee_name} ({employee_id})")),
                    ("Pending requests", handover.pending.to_string()),
                ],
                action: self.decide(handover.to_manager, "Review requests"),
                request: None,
            }
            .email(handover.to, title),
        )
        .await;
    }

    /// B7 (ADR-132): one alert per reconcile cycle with fixed problem lines, never
    /// text from the Directory.
    pub async fn on_reconcile_alert(&self, hr_emails: Vec<String>, problems: &[String]) {
        let title = "Google Directory sync needs attention";
        self._safe_send(
            Content {
                title: title.into(),
                intro: "The sync job reported this:".into(),
                rows: problems.iter().map(|p| ("Problem", p.clone())).collect(),
                action: self.link("Open audit log", "audit"),
                request: None,
            }
            .email(hr_emails, title.into()),
        )
        .await;
    }

    fn link(&self, label: &'static str, page: &str) -> Action {
        Action::Link(label, format!("{}/admin/{page}", self.admin_url))
    }

    fn decide(&self, to_manager: bool, label: &'static str) -> Action {
        if to_manager {
            Action::Chat
        } else {
            self.link(label, "leave-requests")
        }
    }
}

/// The request an email is about.
#[derive(Clone, Debug, PartialEq)]
pub struct Leave {
    pub id: Uuid,
    pub leave_type: String,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
}

impl Leave {
    /// "4 May 2027", "4 – 6 May 2027", "30 Apr – 2 May 2027", "30 Dec 2026 – 2 Jan 2027".
    fn dates(&self) -> String {
        let (start, end) = (self.start_date, self.end_date);
        let last = end.format("%-d %b %Y");
        if start == end {
            return last.to_string();
        }
        let first = if start.year() != end.year() {
            "%-d %b %Y"
        } else if start.month() != end.month() {
            "%-d %b"
        } else {
            "%-d"
        };
        format!("{} – {last}", start.format(first))
    }

    fn date_row(&self) -> (&'static str, String) {
        if self.start_date == self.end_date {
            ("Date", self.start_date.format("%a, %-d %b %Y").to_string())
        } else {
            ("Dates", self.dates())
        }
    }

    fn rows(&self) -> Vec<(&'static str, String)> {
        vec![("Leave type", self.leave_type.clone()), self.date_row()]
    }
}

/// Pending requests that an explicit reassignment moved to new approvers.
pub struct Handover {
    pub to: Vec<String>,
    pub to_manager: bool,
    pub pending: i64,
}

fn days(days: Decimal) -> String {
    let unit = if days == Decimal::ONE { "day" } else { "days" };
    format!("{} {unit}", days.normalize())
}

const CHAT_PROMPT: &str = "Review my team's pending leave";
const FONT: &str =
    "font-family:-apple-system,'Segoe UI',Roboto,Helvetica,Arial,sans-serif;color:#18221e;";

enum Action {
    None,
    /// A manager decides in the chat. The links only fill in the prompt; the prompt itself stays
    /// in the email because an app can lose it on the way.
    Chat,
    Link(&'static str, String),
}

/// What an email says (ADR-169). The HTML and the plain text come from the same values.
struct Content {
    title: String,
    /// Left out when empty.
    intro: String,
    rows: Vec<(&'static str, String)>,
    action: Action,
    request: Option<Uuid>,
}

impl Content {
    fn email(self, to: Vec<String>, subject: String) -> OutboundEmail {
        let brand = page::brand();
        OutboundEmail {
            to,
            // A name with a line break must not stop the email.
            subject: subject
                .split(|c: char| c.is_whitespace() || c.is_control())
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
            body_text: self.text(&brand.name),
            body_html: self.html(brand),
        }
    }

    fn text(&self, name: &str) -> String {
        let mut blocks = vec![self.title.clone()];
        if !self.intro.is_empty() {
            blocks.push(self.intro.clone());
        }
        let rows: Vec<_> = self.rows.iter().map(|(k, v)| format!("{k}: {v}")).collect();
        blocks.push(rows.join("\n"));
        match &self.action {
            Action::None => (),
            Action::Chat => blocks.push(format!(
                "To approve or reject, paste this into Claude or ChatGPT:\n{CHAT_PROMPT}"
            )),
            Action::Link(label, url) => blocks.push(format!("{label}: {url}")),
        }
        blocks.push(match self.request {
            Some(id) => format!("Sent by {name}\nRequest {id}\n"),
            None => format!("Sent by {name}\n"),
        });
        blocks.join("\n\n")
    }

    // Mail apps ignore most stylesheets, so every style is inline and the layout is tables.
    fn html(&self, brand: &page::Brand) -> String {
        let name = html_escape(&brand.name);
        let accent = &brand.accent;
        let title = html_escape(&self.title);
        let intro = if self.intro.is_empty() {
            String::new()
        } else {
            format!(
                "<p style=\"{FONT}margin:0 0 20px;font-size:15px;line-height:23px\">{}</p>\n",
                html_escape(&self.intro)
            )
        };
        let rows: String = self
            .rows
            .iter()
            .map(|(label, value)| {
                let cell = "border-top:1px solid #d5ddd9;line-height:20px;vertical-align:top";
                format!(
                    "<tr><td width=\"128\" style=\"{FONT}{cell};padding:9px 16px 9px 0;\
                     font-size:14px;color:#51605a\">{label}</td>\
                     <td style=\"{FONT}{cell};padding:9px 0;font-size:15px\">{}</td></tr>\n",
                    html_escape(value).replace('\n', "<br>")
                )
            })
            .collect();
        let action = match &self.action {
            Action::None => String::new(),
            Action::Chat => {
                let prompt = quote_path(CHAT_PROMPT);
                format!(
                    "{}{}<p style=\"{FONT}margin:8px 0 6px;font-size:14px;line-height:20px;\
                     color:#51605a\">Or paste this into your chat:</p>\n\
                     <p style=\"{FONT}margin:0;padding:10px 14px;background:#f3f6f4;\
                     border-radius:6px;font-size:15px;line-height:22px\">{}</p>\n",
                    button(
                        "Open in Claude",
                        &format!("https://claude.ai/new?q={prompt}"),
                        true,
                        accent
                    ),
                    button(
                        "Open in ChatGPT",
                        &format!("https://chatgpt.com/?q={prompt}"),
                        false,
                        accent
                    ),
                    html_escape(CHAT_PROMPT)
                )
            }
            Action::Link(label, url) => button(label, url, true, accent),
        };
        let request = self
            .request
            .map(|id| format!("<br>Request {id}"))
            .unwrap_or_default();
        let table =
            "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\"";
        format!(
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width\">\
             <meta name=\"color-scheme\" content=\"light\"><title>{title}</title></head>\n\
             <body style=\"margin:0;background:#ffffff\">\n\
             {table}><tr><td align=\"center\" style=\"padding:24px 20px\">\n\
             {table} style=\"max-width:520px;text-align:left\"><tr><td>\n\
             <p style=\"{FONT}margin:0 0 28px;font-size:16px;line-height:20px;font-weight:700;\
             color:{accent}\">{name}</p>\n\
             <h1 style=\"{FONT}margin:0 0 16px;font-size:22px;line-height:29px;font-weight:600\">\
             {title}</h1>\n\
             {intro}{table} style=\"margin:0 0 24px\">\n{rows}</table>\n\
             {action}<p style=\"{FONT}margin:32px 0 0;padding-top:14px;\
             border-top:1px solid #d5ddd9;font-size:12px;line-height:18px;color:#51605a\">\
             Sent by {name}{request}</p>\n\
             </td></tr></table>\n</td></tr></table>\n</body></html>\n"
        )
    }
}

fn button(label: &str, url: &str, main: bool, accent: &str) -> String {
    let colors = if main {
        format!("background:{accent};color:#ffffff;border:1px solid {accent}")
    } else {
        format!("background:#ffffff;color:{accent};border:1px solid #7d8b85")
    };
    format!(
        "<a href=\"{}\" style=\"{FONT}display:inline-block;margin:0 8px 8px 0;padding:11px 18px;\
         border-radius:6px;font-size:15px;font-weight:600;text-decoration:none;{colors}\">{label}</a>\n",
        html_escape(url)
    )
}

/// B7 (ADR-132): the stranded-team line, shared by the manual and Directory alerts.
pub fn team_line(employee_id: &str, reports: i64, pending: i64) -> String {
    format!(
        "{employee_id} is no longer active and leaves {reports} active direct reports with \
         {pending} pending leave requests. No one can approve their leave until HR reassigns them."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "5eed0000-0000-8000-8000-000000000104";

    fn leave(start: &str, end: &str) -> Result<Leave, Box<dyn std::error::Error>> {
        Ok(Leave {
            id: ID.parse()?,
            leave_type: "Annual Leave".into(),
            start_date: start.parse()?,
            end_date: end.parse()?,
        })
    }

    #[tokio::test]
    async fn hr_notices_carry_no_free_text() -> Result<(), Box<dyn std::error::Error>> {
        let notifier = Notifier::new(None, "http://hr.example.test");
        let leave = leave("2027-05-04", "2027-05-04")?;
        take_sent();
        notifier
            .on_hr_cancellation(&leave, "bob@acme.test", Decimal::new(30, 1))
            .await;
        notifier
            .on_correction(
                &leave,
                "bob@acme.test",
                Decimal::new(10, 1),
                Decimal::new(5, 1),
            )
            .await;
        let to = vec!["bob@acme.test".to_owned()];
        assert_eq!(
            take_sent(),
            [
                (
                    to.clone(),
                    "HR cancelled your leave on 4 May 2027".into(),
                    format!(
                        "HR cancelled your leave\n\nIf you have questions, contact HR.\n\n\
                         Leave type: Annual Leave\nDate: Tue, 4 May 2027\nDays returned: 3 days\n\n\
                         Sent by Teamstead\nRequest {ID}\n"
                    ),
                ),
                (
                    to,
                    "HR corrected your leave on 4 May 2027".into(),
                    format!(
                        "HR corrected your leave\n\n\
                         Your leave is still approved. Only its length changed.\n\n\
                         Leave type: Annual Leave\nDate: Tue, 4 May 2027\n\
                         Length before: 1 day\nLength now: 0.5 days\n\n\
                         Sent by Teamstead\nRequest {ID}\n"
                    ),
                ),
            ]
        );
        Ok(())
    }

    /// Managers decide in the chat and HR in the admin UI, so each gets only their own way.
    #[tokio::test]
    async fn a_submission_tells_each_approver_only_what_they_can_do()
    -> Result<(), Box<dyn std::error::Error>> {
        let notifier = Notifier::new(None, "http://hr.example.test/");
        let leave = leave("2027-05-04", "2027-05-06")?;
        let missing = Some(DocumentStatus::Missing);
        take_sent();
        for (to_manager, document) in [(true, None), (false, None), (true, missing)] {
            notifier
                .on_submission(
                    &leave,
                    "Siti Aminah",
                    Decimal::new(30, 1),
                    document,
                    to_manager,
                    vec!["a@acme.test".into()],
                )
                .await;
        }
        let sent = take_sent();
        assert_eq!(sent[0].1, "Leave request: Siti Aminah, 4 – 6 May 2027");
        let admin = "http://hr.example.test/admin/leave-requests";
        assert!(sent[0].2.contains(CHAT_PROMPT) && !sent[0].2.contains(admin));
        assert!(sent[1].2.contains(admin) && !sent[1].2.contains(CHAT_PROMPT));
        assert!(!sent[0].2.contains("Document"));
        assert!(sent[2].2.contains("Document: Not uploaded yet"));
        assert!(!sent[2].2.contains("Waiting for your decision."));
        Ok(())
    }

    #[test]
    fn dates_name_the_month_and_year_once_when_they_can() -> Result<(), Box<dyn std::error::Error>>
    {
        for (start, end, expected) in [
            ("2027-05-04", "2027-05-04", "4 May 2027"),
            ("2027-05-04", "2027-05-06", "4 – 6 May 2027"),
            ("2027-04-30", "2027-05-02", "30 Apr – 2 May 2027"),
            ("2026-12-30", "2027-01-02", "30 Dec 2026 – 2 Jan 2027"),
        ] {
            assert_eq!(leave(start, end)?.dates(), expected);
        }
        Ok(())
    }

    #[test]
    fn email_branding() -> Result<(), Box<dyn std::error::Error>> {
        let leave = leave("2026-03-02", "2026-03-04")?;
        let mut rows = leave.rows();
        rows.push(("Length", "3 days".into()));
        let content = Content {
            title: "Alice Chong requested leave".into(),
            intro: "Waiting for your decision.".into(),
            rows,
            action: Action::Chat,
            request: Some(leave.id),
        };
        let brand = page::Brand::new("Acme & Co", Some([255; 3]));
        let html = content.html(&brand);
        assert!(html.contains("color:#6f6f6f\">Acme &amp; Co</p>"));
        assert!(html.contains("Sent by Acme &amp; Co<br>"));
        assert!(html.contains("background:#6f6f6f;color:#ffffff;border:1px solid #6f6f6f"));
        assert!(html.contains("background:#ffffff;color:#6f6f6f"));
        assert!(!html.contains("#1c654a"));
        assert!(content.text(&brand.name).contains("Sent by Acme & Co\n"));

        let default = content.email(vec![], "Leave request: Alice Chong, 2 – 4 Mar 2026".into());
        let recorded = include_str!("../../app-cases/http/0181-submit.effects")
            .replace("Request [..]", &format!("Request {ID}"));
        assert!(recorded.contains(&format!(
            "Subject: {}\npart text/plain\n{}part text/html\n{}db\n",
            default.subject, default.body_text, default.body_html
        )));
        Ok(())
    }

    #[test]
    fn free_text_is_escaped_and_a_name_cannot_break_the_subject() {
        let email = Content {
            title: "<b>Eve</b> requested leave".into(),
            intro: String::new(),
            rows: vec![("Note", "<img src=x>\n\"two\"".into())],
            action: Action::Chat,
            request: None,
        }
        .email(vec![], "Leave request: Eve\r\nBcc: x@acme.test".into());
        assert_eq!(email.subject, "Leave request: Eve Bcc: x@acme.test");
        assert!(!email.body_html.contains("<b>") && !email.body_html.contains("<img"));
        assert!(
            email
                .body_html
                .contains("&lt;img src=x&gt;<br>&quot;two&quot;")
        );
        assert!(
            email.body_html.contains(
                "href=\"https://claude.ai/new?q=Review%20my%20team%27s%20pending%20leave\""
            )
        );
    }

    #[tokio::test]
    async fn shutdown_waits_for_a_second_send_queued_behind_the_drain()
    -> Result<(), Box<dyn std::error::Error>> {
        let open = RwLock::new(true);
        let first = open.read().await;
        let limit = Instant::now() + Duration::from_secs(5);
        let drain = drain_smtp(&open, limit);
        tokio::pin!(drain);
        tokio::select! {
            biased;
            _ = &mut drain => return Err("shutdown skipped the first send".into()),
            _ = std::future::ready(()) => {}
        }
        drop(first);
        let second = tokio::select! {
            _ = &mut drain => return Err("shutdown skipped the queued send".into()),
            guard = open.read() => guard,
        };
        assert!(*second);
        tokio::select! {
            biased;
            _ = &mut drain => return Err("shutdown interrupted the second send".into()),
            _ = sleep(Duration::from_millis(150)) => {}
        }
        drop(second);
        timeout_at(limit, drain).await?;
        assert!(!*open.read().await);
        Ok(())
    }

    // Like the Python notifier, release the response on SMTP timeout even
    // when the server still has the socket open and never sends a greeting.
    #[tokio::test]
    async fn shutdown_waits_for_smtp_but_releases_the_response_at_the_deadline()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let settings = Settings::from_vars([
            (
                "DATABASE_URL".into(),
                "postgresql://127.0.0.1:1/test".into(),
            ),
            (
                "ADMIN_DATABASE_URL".into(),
                "postgresql://127.0.0.1:1/test".into(),
            ),
            ("SMTP_HOST".into(), "127.0.0.1".into()),
            (
                "SMTP_PORT".into(),
                listener.local_addr()?.port().to_string().into(),
            ),
            ("SMTP_USE_TLS".into(), "false".into()),
            ("SMTP_FROM_EMAIL".into(), "hr@example.test".into()),
        ])?;
        let notifier = Notifier::from_settings(&settings);
        let send = tokio::spawn(async move {
            notifier
                ._safe_send(OutboundEmail {
                    to: vec!["employee@example.test".into()],
                    subject: "Leave request".into(),
                    body_text: "Approved".into(),
                    body_html: "<p>Approved</p>".into(),
                })
                .await;
        });
        let limit = Instant::now() + Duration::from_secs(5);
        let (socket, _) = timeout_at(limit, listener.accept()).await??;
        tokio::select! {
            biased;
            _ = wait_for_smtp(limit) => return Err("shutdown skipped an active delivery".into()),
            _ = std::future::ready(()) => {}
        }
        assert!(!send.is_finished());
        wait_for_smtp(Instant::now()).await;
        timeout_at(limit, send).await??;
        drop(socket);
        Ok(())
    }

    #[test]
    fn a_bad_recipient_does_not_stop_the_others() {
        let to = |list: &[&str]| {
            super::mailboxes(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>()).len()
        };
        assert_eq!(to(&["jane", "a..b@acme.test"]), 0);
        assert_eq!(
            to(&["mgr@acme.test", "ops team@acme.test", "hr@acme.test"]),
            2
        );
    }
}
