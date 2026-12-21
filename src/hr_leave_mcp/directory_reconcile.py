"""Hourly Google Workspace Directory reconcile job.

Reads Google Workspace Directory (read-only Admin SDK scope) and sets
employees.status = 'SUSPENDED' via LeaveDomainService for any ACTIVE employee
who is suspended, archived, or deleted in Google Workspace.

Catches people offboarded by IT in Google before HR updates the app DB.
Never stores Google tokens in Postgres and never downgrades TERMINATED rows.
"""
from __future__ import annotations

import json
import logging
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Protocol

import httpx
import jwt

from hr_leave_mcp.config import Settings
from hr_leave_mcp.db import Database
from hr_leave_mcp.domain import LeaveDomainService

logger = logging.getLogger(__name__)

GOOGLE_DIRECTORY_READONLY_SCOPE = (
    "https://www.googleapis.com/auth/admin.directory.user.readonly"
)
GOOGLE_DIRECTORY_USERS_URL = "https://admin.googleapis.com/admin/directory/v1/users"


class ReconcileSafetyError(Exception):
    """Raised when the Directory response looks empty/unsafe so we abort without mass-suspending."""


class DirectoryFetchError(Exception):
    """Raised when Google Directory API credentials or HTTP requests fail."""


@dataclass(frozen=True)
class ReconcileResult:
    checked_active_count: int
    suspended_employee_ids: list[str]
    unchanged_count: int


class GoogleDirectoryClient(Protocol):
    def fetch_user_states(self) -> dict[str, bool]:
        """Return mapping of lowercased work_email -> is_active (True if not suspended/archived)."""
        ...


class GoogleAdminSDKDirectoryClient:
    """Production read-only Google Workspace Admin SDK client using RS256 service account JWT."""

    def __init__(
        self,
        *,
        service_account_json: str,
        delegated_admin_email: str,
        domain: str,
        token_endpoint: str = "https://oauth2.googleapis.com/token",
        directory_url: str = GOOGLE_DIRECTORY_USERS_URL,
        timeout_seconds: float = 15.0,
    ) -> None:
        self._service_account_raw = service_account_json
        self._delegated_admin = delegated_admin_email.strip()
        self._domain = domain.strip()
        self._token_endpoint = token_endpoint
        self._directory_url = directory_url
        self._timeout = timeout_seconds

    def _load_service_account(self) -> dict[str, Any]:
        raw = self._service_account_raw.strip()
        if not raw:
            raise DirectoryFetchError(
                "GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON is not configured."
            )
        if raw.startswith("{"):
            return json.loads(raw)
        return json.loads(Path(raw).read_text(encoding="utf-8"))

    def _mint_ephemeral_access_token(self, sa: dict[str, Any]) -> str:
        """Obtain a short-lived Google Directory read-only token (never persisted)."""
        if not self._delegated_admin or not self._domain:
            raise DirectoryFetchError(
                "GOOGLE_DIRECTORY_DELEGATED_ADMIN and GOOGLE_WORKSPACE_DOMAIN are required."
            )
        now = datetime.now(timezone.utc)
        assertion = jwt.encode(
            {
                "iss": sa["client_email"],
                "sub": self._delegated_admin,
                "scope": GOOGLE_DIRECTORY_READONLY_SCOPE,
                "aud": self._token_endpoint,
                "iat": int(now.timestamp()),
                "exp": int((now + timedelta(minutes=5)).timestamp()),
            },
            sa["private_key"],
            algorithm="RS256",
        )
        try:
            with httpx.Client(timeout=self._timeout) as client:
                resp = client.post(
                    self._token_endpoint,
                    data={
                        "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer",
                        "assertion": assertion,
                    },
                )
        except httpx.HTTPError as exc:
            raise DirectoryFetchError(f"Google token request failed: {exc}") from exc

        if resp.status_code != 200:
            raise DirectoryFetchError(
                f"Google token exchange returned HTTP {resp.status_code}."
            )
        access_token = resp.json().get("access_token")
        if not isinstance(access_token, str) or not access_token:
            raise DirectoryFetchError("Google token response missing access_token.")
        return access_token

    def fetch_user_states(self) -> dict[str, bool]:
        sa = self._load_service_account()
        access_token = self._mint_ephemeral_access_token(sa)

        states: dict[str, bool] = {}
        page_token: str | None = None

        try:
            with httpx.Client(timeout=self._timeout) as client:
                while True:
                    params: dict[str, Any] = {
                        "domain": self._domain,
                        "projection": "basic",
                        "maxResults": 500,
                    }
                    if page_token:
                        params["pageToken"] = page_token
                    resp = client.get(
                        self._directory_url,
                        headers={"Authorization": f"Bearer {access_token}"},
                        params=params,
                    )
                    if resp.status_code != 200:
                        raise DirectoryFetchError(
                            f"Google Directory API returned HTTP {resp.status_code}."
                        )
                    payload = resp.json()
                    for user in payload.get("users", []):
                        is_active = (
                            not bool(user.get("suspended", False))
                            and not bool(user.get("archived", False))
                        )
                        primary = user.get("primaryEmail")
                        if isinstance(primary, str) and primary.strip():
                            states[primary.strip().lower()] = is_active
                        for alias in user.get("aliases") or []:
                            if isinstance(alias, str) and alias.strip():
                                states[alias.strip().lower()] = is_active

                    page_token = payload.get("nextPageToken")
                    if not page_token:
                        break
        except httpx.HTTPError as exc:
            raise DirectoryFetchError(f"Google Directory request failed: {exc}") from exc

        return states


class DirectoryReconcileService:
    """Reconciles ACTIVE Postgres employees against Google Workspace Directory."""

    def __init__(
        self,
        db: Database,
        domain: LeaveDomainService,
        directory_client: GoogleDirectoryClient,
    ) -> None:
        self._db = db
        self._domain = domain
        self._directory = directory_client

    def run_once(self) -> ReconcileResult:
        with self._db.connection() as conn:
            active_rows = conn.execute(
                """
                SELECT id, work_email
                FROM employees
                WHERE status = 'ACTIVE'
                ORDER BY id ASC
                """
            ).fetchall()

        directory_states = self._directory.fetch_user_states()

        # Safety guardrail: refuse to mass-suspend all employees if Directory returned empty
        if active_rows and not directory_states:
            self._domain._audit_standalone(
                source="SYSTEM",
                action_name="google_directory_reconcile",
                actor_employee_id=None,
                actor_email=None,
                client_ip=None,
                target_record_id="empty_directory_abort",
                outcome="VALIDATION_ERROR",
            )
            raise ReconcileSafetyError(
                "Google Directory returned zero users; aborting reconcile to prevent mass suspension."
            )

        suspended_ids: list[str] = []
        for row in active_rows:
            emp_id = row["id"]
            email_lower = row["work_email"].strip().lower()
            is_google_active = directory_states.get(email_lower, False)
            if not is_google_active:
                self._domain.set_employee_status(
                    None, emp_id, "SUSPENDED", source="SYSTEM"
                )
                suspended_ids.append(emp_id)

        checked = len(active_rows)
        unchanged = checked - len(suspended_ids)
        self._domain._audit_standalone(
            source="SYSTEM",
            action_name="google_directory_reconcile",
            actor_employee_id=None,
            actor_email=None,
            client_ip=None,
            target_record_id=f"checked={checked}:suspended={len(suspended_ids)}",
            outcome="OK",
        )
        logger.info(
            "Google Directory reconcile complete: checked=%d suspended=%d",
            checked,
            len(suspended_ids),
        )
        return ReconcileResult(
            checked_active_count=checked,
            suspended_employee_ids=suspended_ids,
            unchanged_count=unchanged,
        )


def build_directory_client_from_settings(
    settings: Settings,
) -> GoogleAdminSDKDirectoryClient:
    return GoogleAdminSDKDirectoryClient(
        service_account_json=settings.google_directory_service_account_json,
        delegated_admin_email=settings.google_directory_delegated_admin,
        domain=settings.google_workspace_domain,
        token_endpoint=settings.google_token_endpoint,
        directory_url=settings.google_directory_users_url,
    )
