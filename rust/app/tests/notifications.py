"""Run with the reference python -I. Use rust-anything's own ephemeral SMTP sink."""
import json
import logging
import os
from datetime import date
from decimal import Decimal
from pathlib import Path
from subprocess import run
import sys
from tempfile import TemporaryDirectory
from uuid import UUID


def original():
    from hr_leave_mcp.main import _build_notifier, Settings

    logging.disable()
    settings = Settings(_env_file=None)
    assert settings.smtp_host == "127.0.0.1"
    notifier = _build_notifier(settings)
    request_id = UUID("5eed0000-0000-8000-8000-000000000102")
    recipients = ["manager@example.test", "hr@example.test"]
    for name, doc in [("Alice Chong", None), ("Zoë 林", "RECEIVED")]:
        notifier.on_submission(
            request_id=request_id, employee_name=name, leave_type_display="Annual Leave",
            start_date=date(2026, 1, 19), end_date=date(2026, 1, 20),
            working_days=Decimal("2.0"), document_status=doc, approver_emails=recipients,
        )
    for status, note in [("APPROVED", None), ("REJECTED", "Busy week\n.延期")]:
        notifier.on_decision(
            request_id=request_id, employee_email="alice@example.test", status=status,
            remaining_balance=Decimal("11.5"), approver_name="Priya Nair", note=note,
        )
    for name in ["Bob Ismail", "Alice\nBcc: third@example.test"]:
        notifier.on_cancellation(
            request_id=request_id, employee_name=name, approver_emails=recipients, reason="Not needed"
        )
    notifier.on_cancellation(request_id=request_id, employee_name="Bob", approver_emails=[], reason=None)
    settings.smtp_host = ""
    _build_notifier(settings).on_cancellation(
        request_id=request_id, employee_name="Bob", approver_emails=recipients, reason=None
    )


def compare():
    app = Path(__file__).resolve().parents[1]
    run(["cargo", "build", "--example", "notifications-check"], cwd=app, check=True)
    with TemporaryDirectory() as folder:
        root = Path(folder)
        inputs = root / "inputs.jsonl"
        inputs.write_text(json.dumps({"name": "notifications", "args": ["send"]}) + "\n")
        env = dict(os.environ, SMTP_USE_TLS="false", SMTP_USERNAME="", SMTP_PASSWORD="",
                   SMTP_FROM_EMAIL="hr-leave@acme.test", APP_BASE_URL="https://hr.example.test/portal//")
        (root / "original.sh").write_text(f'exec "{sys.executable}" -I "{Path(__file__).resolve()}" "$@"\n')
        run(["rust-anything", "app", "record", root, "--inputs", inputs, "--no-traps",
             "--effects", "smtp", "--normalize", "timestamps", "--", "sh",
             "original.sh"], env=env, check=True)
        effects = next(root.rglob("*.effects")).read_text()
        assert "smtp from" in effects, effects
        # As with jobs/env.sh, exclude diagnostic logs.
        wrapper = root / "build.sh"
        wrapper.write_text(f'exec "{app}/target/debug/examples/notifications-check" 2>/dev/null\n')
        run(["rust-anything", "app", "replay", root, "--build", "sh build.sh"], env=env, check=True)
        print(f"Matched {effects.count('smtp from')} SMTP deliveries")


if __name__ == "__main__":
    original() if sys.argv[1:] == ["send"] else compare()
