"""Write inputs.jsonl for the production-settings recording (ADR-025). APP_BASE_URL, which the
main recording leaves empty, becomes the OAuth issuer and the MCP resource (config.py
public_issuer) and starts the links of MCP answers; the session cookie carries Secure.

Run with the app's virtualenv: .venv/bin/python -I rust/prodmode/make_inputs.py
Everything else is the main recording's: helpers, fixtures and the canned Google replies.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "recording"))
import make_inputs as main  # noqa: E402  the main recording's helpers; its own cases are dropped

main.cases.clear()
case, form, cookie = main.case, main.form, main.cookie
ISSUER = "https://hr.example.test/portal"  # APP_BASE_URL, its trailing slashes stripped
RESOURCE = f"{ISSUER}{main.MCP}"


def tool(label: str, who: str, name: str, arguments: dict):
    """A tool call with an access token for this issuer and resource, which auth.py checks."""
    token = main.access_token(who, iss=ISSUER, aud=RESOURCE)
    main.mcp(label, None, "tools/call", {"name": name, "arguments": arguments},
             headers={"authorization": f"Bearer {token}"})


# --- OAuth metadata and the MCP challenge name this issuer -------------------------------------
case("protected resource metadata", "GET", "/.well-known/oauth-protected-resource")
case("authorization server metadata", "GET", "/.well-known/oauth-authorization-server")
case("openid configuration", "GET", "/.well-known/openid-configuration")
main.mcp("mcp without token", None, "initialize",
         {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "recording", "version": "1"}})

# --- signing in: the session cookie carries Secure ---------------------------------------------
case("login", "GET", "/login")
main.authorize("authorize", scope="mcp:employee", resource=RESOURCE)
main.authorize("authorize with the issuer as resource", resource=f"{ISSUER}/")
main.authorize("authorize with the token issuer's resource", resource=f"{main.ISSUER}{main.MCP}")
main.google_callback("google sign in", state="rec-state-browser", code="rec-google-code")
main.google_callback("google mcp authorization", state="rec-state-mcp", code="rec-google-code")
case("session", "GET", "/auth/session", headers=cookie("alice"))
case("logout", "POST", "/logout", headers=cookie("logout"))
case("session after logout", "GET", "/auth/session", headers=cookie("logout"))

# --- the dev login stays closed ----------------------------------------------------------------
form("dev login", "/dev/login", {"employee_id": "emp-alice", "next": "/"})
form("dev authorize", "/dev/authorize", {"state": "x", "employee_id": "emp-alice"})

# --- MCP answers: links start with APP_BASE_URL -------------------------------------------------
main.tool("payslips with a token of the token issuer", main.ALICE, "list_payslips", {"year": 2026})
tool("submit document type", main.ALICE, "submit_leave_request", {"preview_id": main.P04, "reason": "Clinic visit"})
tool("submit document type replay", main.ALICE, "submit_leave_request", {"preview_id": main.P04, "reason": "ignored"})
tool("payslips", main.ALICE, "list_payslips", {"year": 2026})

# Use the same signed Google response after suspending its employee (ADR-021).
main.admin_post("suspend before google sign in", "/admin/employees/emp-alice/status", {"status": "SUSPENDED"})
main.google_callback("google sign in suspended employee", state="rec-state-inactive", code="rec-google-code")
main.admin_post("reactivate after google sign in", "/admin/employees/emp-alice/status", {"status": "ACTIVE"})


if __name__ == "__main__":
    out = HERE / "inputs.jsonl"
    out.write_text("".join(json.dumps(c, ensure_ascii=False) + "\n" for c in main.cases), encoding="utf-8")
    print(f"{len(main.cases)} cases -> {out}")
