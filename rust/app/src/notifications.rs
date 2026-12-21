//! Post-commit leave notifications. A failed delivery must never fail a leave request.
use std::time::Duration;

use chrono::NaiveDate;
use lettre::{
    Message, SmtpTransport, Transport,
    message::{Mailbox, SinglePart},
    transport::smtp::authentication::Credentials,
};
use rust_decimal::Decimal;
use tokio::sync::{Notify, RwLock};
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;

use crate::{
    pycompat::text,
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
            .singlepart(SinglePart::plain(message.body_text))?;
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

    #[expect(
        clippy::too_many_arguments,
        reason = "matches EmailNotifier.on_submission"
    )]
    pub async fn on_submission(
        &self,
        _request_id: Uuid,
        employee_name: &str,
        leave_type_display: &str,
        start_date: NaiveDate,
        end_date: NaiveDate,
        working_days: Decimal,
        document_status: Option<&str>,
        approver_emails: Vec<String>,
    ) {
        let doc_label = document_status
            .filter(|s| !s.is_empty())
            .unwrap_or("Not required");
        let admin_hint = format!("{}/admin/leave-requests", self.admin_url);
        let subject =
            format!("Leave request submitted: {employee_name} ({start_date} to {end_date})");
        let body_text = format!(
            "A new leave request has been submitted.\n\n\
             Employee: {employee_name}\n\
             Leave type: {leave_type_display}\n\
             Dates: {start_date} to {end_date}\n\
             Working days: {working_days}\n\
             Document status: {doc_label}\n\n\
             Managers: to approve or reject, ask Claude or ChatGPT:\n\
             Review my team's pending leave\n\n\
             HR admins (no-manager requests): review in the HR admin UI ({admin_hint}).\n"
        );
        self._safe_send(OutboundEmail {
            to: approver_emails,
            subject,
            body_text,
        })
        .await;
    }

    pub async fn on_decision(
        &self,
        request_id: Uuid,
        employee_email: &str,
        status: &str,
        remaining_balance: Decimal,
        approver_name: &str,
        note: Option<&str>,
    ) {
        let subject = format!("Leave request {}: {request_id}", text::lower(status));
        let note_line = note
            .filter(|s| !s.is_empty())
            .map(|s| format!("Note: {s}\n"))
            .unwrap_or_default();
        let body_text = format!(
            "Your leave request has been {status}.\n\n\
             Request ID: {request_id}\n\
             Status: {status}\n\
             Decided by: {approver_name}\n\
             Remaining balance: {remaining_balance} days\n\
             {note_line}"
        );
        self._safe_send(OutboundEmail {
            to: vec![employee_email.into()],
            subject,
            body_text,
        })
        .await;
    }

    pub async fn on_cancellation(
        &self,
        request_id: Uuid,
        employee_name: &str,
        approver_emails: Vec<String>,
        reason: Option<&str>,
    ) {
        let subject = format!("Leave request cancelled: {employee_name}");
        let reason_line = reason
            .filter(|s| !s.is_empty())
            .map(|s| format!("Reason: {s}\n"))
            .unwrap_or_default();
        let body_text = format!(
            "{employee_name} has withdrawn their pending leave request.\n\n\
             Request ID: {request_id}\n\
             {reason_line}\
             No action is required.\n"
        );
        self._safe_send(OutboundEmail {
            to: approver_emails,
            subject,
            body_text,
        })
        .await;
    }

    /// U3 (ADR-131): tells the employee that HR cancelled their request. Like
    /// `on_cancellation`, but with no free text: HR's reason stays in the history.
    pub async fn on_hr_cancellation(
        &self,
        request_id: Uuid,
        employee_email: &str,
        restored_days: Decimal,
    ) {
        let subject = format!("Leave request cancelled by HR: {request_id}");
        let body_text = format!(
            "HR has cancelled your leave request.\n\n\
             Request ID: {request_id}\n\
             Restored days: {restored_days}\n"
        );
        self._safe_send(OutboundEmail {
            to: vec![employee_email.into()],
            subject,
            body_text,
        })
        .await;
    }

    /// U3 (ADR-131): tells the employee that HR corrected their approved request's days.
    pub async fn on_correction(
        &self,
        request_id: Uuid,
        employee_email: &str,
        old_days: Decimal,
        new_days: Decimal,
    ) {
        let subject = format!("Leave request corrected by HR: {request_id}");
        let body_text = format!(
            "HR has corrected your approved leave request.\n\n\
             Request ID: {request_id}\n\
             Working days: {old_days} -> {new_days}\n"
        );
        self._safe_send(OutboundEmail {
            to: vec![employee_email.into()],
            subject,
            body_text,
        })
        .await;
    }

    /// B7 (ADR-132): tells HR that a submission has no eligible approver because the
    /// employee's manager is not active. Identifiers only: no free text from the request.
    pub async fn on_stranded_submission(
        &self,
        request_id: Uuid,
        employee_id: &str,
        hr_emails: Vec<String>,
    ) {
        let subject = format!("Leave request needs an approver: {request_id}");
        let body_text = format!(
            "A leave request was submitted, but the employee's manager is not active, \
             so no one can approve it.\n\n\
             Request ID: {request_id}\n\
             Employee ID: {employee_id}\n\n\
             Reassign the employee's manager in the HR admin UI ({}/admin/employees). \
             HR cannot approve it in the manager's place.\n",
            self.admin_url
        );
        self._safe_send(OutboundEmail {
            to: hr_emails,
            subject,
            body_text,
        })
        .await;
    }

    /// B7 (ADR-132): tells HR that a manager left ACTIVE with direct reports. Identifiers
    /// and counts only. Their pending work moves only when HR reassigns them.
    pub async fn on_stranded_team(
        &self,
        hr_emails: Vec<String>,
        employee_id: &str,
        reports: i64,
        pending: i64,
    ) {
        let body_text = format!(
            "{}\n\nReassign them in the HR admin UI ({}/admin/employees).\n",
            team_line(employee_id, reports, pending),
            self.admin_url
        );
        self._safe_send(OutboundEmail {
            to: hr_emails,
            subject: format!("Team needs a new manager: {employee_id}"),
            body_text,
        })
        .await;
    }

    /// B7 (ADR-132): tells the new approver that an employee's pending requests now wait
    /// for them, after HR reassigned or unassigned the employee's manager.
    pub async fn on_reassignment(&self, to: Vec<String>, employee_id: &str, pending: i64) {
        let body_text = format!(
            "Pending leave requests now wait for your decision.\n\n\
             Employee ID: {employee_id}\n\
             Pending requests: {pending}\n\n\
             Managers: to approve or reject, ask Claude or ChatGPT:\n\
             Review my team's pending leave\n\n\
             HR admins (no-manager requests): review in the HR admin UI ({}/admin/leave-requests).\n",
            self.admin_url
        );
        self._safe_send(OutboundEmail {
            to,
            subject: format!("Leave requests reassigned to you: {employee_id}"),
            body_text,
        })
        .await;
    }

    /// B7 (ADR-132): one alert per reconcile cycle with fixed problem lines, never
    /// text from the Directory.
    pub async fn on_reconcile_alert(&self, hr_emails: Vec<String>, problems: &[String]) {
        let lines: String = problems.iter().map(|p| format!("- {p}\n")).collect();
        let body_text = format!(
            "The Google Directory reconcile job needs attention.\n\n{lines}\n\
             See the audit log in the HR admin UI ({}/admin/audit).\n",
            self.admin_url
        );
        self._safe_send(OutboundEmail {
            to: hr_emails,
            subject: "Google Directory reconcile needs attention".into(),
            body_text,
        })
        .await;
    }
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

    #[tokio::test]
    async fn hr_notices_carry_no_free_text() -> Result<(), Box<dyn std::error::Error>> {
        let notifier = Notifier::new(None, "http://hr.example.test");
        let id: Uuid = "5eed0000-0000-8000-8000-000000000104".parse()?;
        take_sent();
        notifier
            .on_hr_cancellation(id, "bob@acme.test", Decimal::new(30, 1))
            .await;
        notifier
            .on_correction(id, "bob@acme.test", Decimal::new(10, 1), Decimal::new(5, 1))
            .await;
        let to = vec!["bob@acme.test".to_owned()];
        assert_eq!(
            take_sent(),
            [
                (
                    to.clone(),
                    format!("Leave request cancelled by HR: {id}"),
                    format!(
                        "HR has cancelled your leave request.\n\nRequest ID: {id}\nRestored days: 3.0\n"
                    ),
                ),
                (
                    to,
                    format!("Leave request corrected by HR: {id}"),
                    format!(
                        "HR has corrected your approved leave request.\n\nRequest ID: {id}\nWorking days: 1.0 -> 0.5\n"
                    ),
                ),
            ]
        );
        Ok(())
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
