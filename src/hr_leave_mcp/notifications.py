"""Outbound email notifications implementing the EmailNotifier protocol.

PRD v1.2 specifies three emails:
- On submission: to manager (or HR admins when no manager) with name, leave type,
  dates, working days, and document status.
- On decision: to employee with status, remaining balance, approver name, and note.
- On cancellation: to manager (or HR admins) confirming withdrawal.
"""
from __future__ import annotations

import logging
import smtplib
import ssl
from dataclasses import dataclass
from datetime import date
from decimal import Decimal
from email.message import EmailMessage as StdEmailMessage
from typing import Protocol
from uuid import UUID

logger = logging.getLogger(__name__)


@dataclass(frozen=True)
class OutboundEmail:
    to: list[str]
    subject: str
    body_text: str


class EmailTransport(Protocol):
    def send(self, message: OutboundEmail) -> None: ...


class LoggingEmailTransport:
    """Dev/fallback transport that logs email metadata without sending over SMTP."""

    def send(self, message: OutboundEmail) -> None:
        logger.info(
            "Email (log-only transport) to=%s subject=%r",
            message.to,
            message.subject,
        )


class SMTPEmailTransport:
    """Standard-library SMTP transport with optional STARTTLS and auth."""

    def __init__(
        self,
        *,
        host: str,
        port: int = 587,
        from_email: str,
        username: str = "",
        password: str = "",
        use_tls: bool = True,
        timeout_seconds: float = 10.0,
    ) -> None:
        self._host = host
        self._port = port
        self._from_email = from_email
        self._username = username
        self._password = password
        self._use_tls = use_tls
        self._timeout = timeout_seconds

    def send(self, message: OutboundEmail) -> None:
        if not message.to:
            return
        mime = StdEmailMessage()
        mime["From"] = self._from_email
        mime["To"] = ", ".join(message.to)
        mime["Subject"] = message.subject
        mime.set_content(message.body_text)

        with smtplib.SMTP(self._host, self._port, timeout=self._timeout) as client:
            client.ehlo()
            if self._use_tls:
                # Without a context, smtplib skips certificate and hostname checks.
                client.starttls(context=ssl.create_default_context())
                client.ehlo()
            if self._username:
                client.login(self._username, self._password)
            client.send_message(mime)


class TemplateEmailNotifier:
    """Formats PRD v1.2 leave emails and dispatches them via an EmailTransport.

    Email delivery errors are logged and swallowed so an SMTP outage never
    breaks an already-committed leave request transaction.
    """

    def __init__(
        self,
        transport: EmailTransport,
        *,
        admin_url: str = "",
    ) -> None:
        self._transport = transport
        self._admin_url = admin_url.rstrip("/")

    def _safe_send(self, message: OutboundEmail) -> None:
        if not message.to:
            return
        try:
            self._transport.send(message)
        except Exception:
            logger.exception(
                "Failed to send email to=%s subject=%r", message.to, message.subject
            )

    def on_submission(
        self,
        *,
        request_id: UUID,
        employee_name: str,
        leave_type_display: str,
        start_date: date,
        end_date: date,
        working_days: Decimal,
        document_status: str | None,
        approver_emails: list[str],
    ) -> None:
        doc_label = document_status or "Not required"
        admin_hint = (
            f"{self._admin_url}/admin/leave-requests"
            if self._admin_url
            else "/admin/leave-requests"
        )
        subject = f"Leave request submitted: {employee_name} ({start_date} to {end_date})"
        body = (
            f"A new leave request has been submitted.\n\n"
            f"Employee: {employee_name}\n"
            f"Leave type: {leave_type_display}\n"
            f"Dates: {start_date} to {end_date}\n"
            f"Working days: {working_days}\n"
            f"Document status: {doc_label}\n\n"
            f"Managers: to approve or reject, ask Claude or ChatGPT:\n"
            f"Review my team's pending leave\n\n"
            f"HR admins (no-manager requests): review in the HR admin UI ({admin_hint}).\n"
        )
        self._safe_send(OutboundEmail(to=approver_emails, subject=subject, body_text=body))

    def on_decision(
        self,
        *,
        request_id: UUID,
        employee_email: str,
        status: str,
        remaining_balance: Decimal,
        approver_name: str,
        note: str | None,
    ) -> None:
        subject = f"Leave request {status.lower()}: {request_id}"
        note_line = f"Note: {note}\n" if note else ""
        body = (
            f"Your leave request has been {status}.\n\n"
            f"Request ID: {request_id}\n"
            f"Status: {status}\n"
            f"Decided by: {approver_name}\n"
            f"Remaining balance: {remaining_balance} days\n"
            f"{note_line}"
        )
        self._safe_send(
            OutboundEmail(to=[employee_email], subject=subject, body_text=body)
        )

    def on_cancellation(
        self,
        *,
        request_id: UUID,
        employee_name: str,
        approver_emails: list[str],
        reason: str | None,
    ) -> None:
        subject = f"Leave request cancelled: {employee_name}"
        reason_line = f"Reason: {reason}\n" if reason else ""
        body = (
            f"{employee_name} has withdrawn their pending leave request.\n\n"
            f"Request ID: {request_id}\n"
            f"{reason_line}"
            f"No action is required.\n"
        )
        self._safe_send(OutboundEmail(to=approver_emails, subject=subject, body_text=body))
