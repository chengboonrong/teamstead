"""Write inputs.jsonl for the dev-mode recording (ADR-023): the persona pickers of /login and
/authorize, /dev/authorize and /dev/login, which answer only while GOOGLE_CLIENT_ID is empty.

Run with the app's virtualenv: .venv/bin/python -I rust/devmode/make_inputs.py
The rec-dev-* states and client are in fixtures.sql; everything else is the main recording's.
"""

from __future__ import annotations

import base64
import json
import sys
from pathlib import Path
from urllib.parse import urlencode

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "recording"))
import make_inputs as main  # noqa: E402  the main recording's helpers; its own cases are dropped

main.cases.clear()
case, form, authorize = main.case, main.form, main.authorize
DEV_CLIENT_REDIRECT = "https://client.example.test/cb?tenant=acme"


def dev_authorize(label: str, state: str | None, employee_id: str):
    fields = {"state": state, "employee_id": employee_id}
    form(label, "/dev/authorize", {k: v for k, v in fields.items() if v is not None})


def json_post(label: str, path: str, payload: dict):
    case(label, "POST", path, headers={"content-type": "application/json"}, body=json.dumps(payload))


# --- the pickers ---------------------------------------------------------------------------------
case("login picker", "GET", "/login")
case("login picker escapes next", "GET", "/login?" + urlencode({"next": "/admin?q=\"<'&>"}))
case("login picker with absolute next", "GET", "/login?" + urlencode({"next": "https://evil.example.test/"}))
authorize("authorize picker", scope="mcp:employee", resource=f"{main.ISSUER}{main.MCP}")
authorize("authorize picker for a client without a name", client_id="rec-basic-client",
          redirect_uri="https://client.example.test/cb")
authorize("authorize picker escapes the client name", client_id="rec-dev-client",
          redirect_uri=DEV_CLIENT_REDIRECT)
authorize("authorize picker unknown client", client_id="no-such-client")

# --- /dev/authorize ------------------------------------------------------------------------------
dev_authorize("dev authorize", "rec-dev-alice", "emp-alice")
dev_authorize("dev authorize state used", "rec-dev-alice", "emp-alice")
dev_authorize("dev authorize without state", None, "emp-alice")
dev_authorize("dev authorize unknown state", "no-such-state", "emp-alice")
dev_authorize("dev authorize browser state", "rec-state-browser", "emp-alice")
dev_authorize("dev authorize expired state", "rec-dev-expired", "emp-alice")
dev_authorize("dev authorize suspended employee", "rec-dev-sam", "emp-sam")
dev_authorize("dev authorize unknown employee", "rec-dev-unknown", "emp-nobody")
dev_authorize("dev authorize padded employee id", "rec-dev-padded", " emp-bob ")
dev_authorize("dev authorize without client state", "rec-dev-nostate", "emp-ceo")
dev_authorize("dev authorize redirect with a query", "rec-dev-query", "emp-mgr-a")
json_post("dev authorize json body", "/dev/authorize", {"state": "rec-state-mcp", "employee_id": "emp-alice"})

# --- /dev/login ----------------------------------------------------------------------------------
form("dev login", "/dev/login", {"employee_id": "emp-hr", "next": "/admin"})
form("dev login without next", "/dev/login", {"employee_id": "emp-alice"})
form("dev login with absolute next", "/dev/login", {"employee_id": "emp-bob", "next": "https://evil.example.test/"})
form("dev login padded employee id and next", "/dev/login", {"employee_id": " emp-mgr-a ", "next": " /admin/audit "})
form("dev login suspended employee", "/dev/login", {"employee_id": "emp-sam"})
form("dev login terminated employee", "/dev/login", {"employee_id": "emp-tess"})
form("dev login unknown employee", "/dev/login", {"employee_id": "emp-nobody"})
form("dev login without employee", "/dev/login", {"next": "/admin"})
json_post("dev login json body", "/dev/login", {"employee_id": "emp-hr"})

# Without a Google client ID or an SMTP sink, the callback and notifier take different paths.
main.google_callback("google callback without credentials", state="rec-state-browser", code="rec-google-code")
main.submit("submit without smtp", main.ALICE, main.P01, reason="Spring break")
main.admin_post("admin cancel own approved leave", f"/admin/leave-requests/{main.R04}/cancel", {"note": "Business need"})
case("payslip absolute key", "GET", "/payslips/2026-07", headers=main.cookie("alice"))
case("payslip parent key", "GET", "/payslips/2026-08", headers=main.cookie("alice"))


if __name__ == "__main__":
    # This leave is still pending here. The main scenario uploads its document before the audit.
    main.upload_doc("document over file limit", "alice", main.R14, b"A" * (10 * 1024 * 1024 + 1))
    # The ASCII multipart body fits the 11 MiB HTTP cap. Avoid base64 expansion.
    upload = main.cases[-1]
    upload["body"] = base64.b64decode(upload.pop("body_base64")).decode("ascii")
    out = HERE / "inputs.jsonl"
    out.write_text("".join(json.dumps(c, ensure_ascii=False) + "\n" for c in main.cases), encoding="utf-8")
    print(f"{len(main.cases)} cases -> {out}")
