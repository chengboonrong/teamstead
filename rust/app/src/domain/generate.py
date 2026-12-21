"""Run with .venv/bin/python -I rust/app/src/domain/generate.py.

The frozen methods run unchanged against scripted query results. No database,
clock, email or storage connection is made. Each line after the defaults gives
a method, input overrides, and the returned JSON value or [status, message].
"""

import json
import os
import tomllib
from contextlib import nullcontext
from datetime import date, datetime
from decimal import Decimal
from pathlib import Path
from unittest.mock import Mock
from uuid import UUID

os.environ.update(
    DATABASE_URL="postgresql://localhost:1/disabled",
    ADMIN_DATABASE_URL="postgresql://localhost:1/disabled",
)
from hr_leave_mcp import domain as d
from pydantic_core import to_json

uid = UUID("5eed0000-0000-8000-8000-000000000001")
actor = {
    "id": "alice",
    "work_email": "a@example.test",
    "full_name": "Alice",
    "department": "HR",
    "status": "ACTIVE",
    "reporting_manager_id": "mgr",
    "is_hr_admin": True,
}
annual = {
    "code": "ANNUAL",
    "display_name": "Annual Leave",
    "chat_label": "Leave",
    "requires_document": False,
}
sick = {
    "code": "SICK",
    "display_name": "Sick Leave",
    "chat_label": "Leave",
    "requires_document": True,
}
balance = {
    "entitled_days": Decimal("14.0"),
    "used_days": Decimal("2.5"),
    "held_days": Decimal("1.0"),
}
now = datetime.fromisoformat("2026-01-01T12:30:00.120000+00:00")
defaults = {
    "actor": actor,
    "admin": False,
    "owner": "alice",
    "manager": "mgr",
    "updated": True,
    "base": "",
    "id": str(uid),
    "leave_type": "ANNUAL",
    "lt": annual,
    "chat_label": annual["chat_label"],
    "balance": balance,
    "start": "2026-04-20",
    "end": "2026-04-20",
    "half": False,
    "holidays": [],
    "overlap": False,
    "teammates": 2,
    "now": now,
    "expires": now,
    "days": Decimal("1.0"),
    "existing": None,
    "status": "PENDING_APPROVAL",
    "document": None,
    "reason": "private",
    "note": None,
    "decision": "APPROVED",
    "present": True,
    "storage": True,
    "data": b"%PDF-",
    "size": 5,
    "payslip": {
        "employee_id": "alice",
        "period_id": "2026-11",
        "pay_date": date(2026, 11, 30),
        "file_key": "private.pdf",
    },
}


class Rows:
    """Provide the rows consumed at fetchone/fetchall in call order."""

    def __init__(self):
        self.results = []
        self.statements = []

    def connection(self):
        return nullcontext(self)

    def transaction(self):
        return nullcontext()

    def execute(self, sql, params):
        self.statements.append((" ".join(sql.split()), params))
        return self

    def fetchone(self):
        return self.results.pop(0)

    fetchall = fetchone


def run(method, a):
    db = Rows()
    storage = Mock() if a["storage"] else None
    notifier = Mock()
    service = d.LeaveDomainService(
        db,
        app_base_url=a["base"],
        clock=lambda: a["now"],
        notifier=notifier,
        storage=storage,
    )
    service._audit_standalone = Mock()
    service._insert_audit = Mock()
    value = a.get("value")
    match method:
        case "date":
            return d.parse_iso_date(value, a["field"])
        case "uuid":
            return d.parse_uuid(value, a["field"])
        case "ip":
            return d._normalize_ip(value)
        case "d1":
            return d._d1(value)
        case "document":
            return d._detect_allowed_document_type(a["data"].ljust(a["size"], b"\0"))
        case "urls":
            return service._upload_url(uid), service._payslip_url(value)
        case "actor":
            db.results = [a["actor"]]
            return service.authenticate_actor("alice", require_hr_admin=a["admin"])
        case "status":
            if a["admin"]:
                db.results.append(a["actor"])
            db.results.append({"id": "target"} if a["updated"] else None)
            service.set_employee_status(
                value,
                "target",
                a["status"],
                source="HR_ADMIN" if a["admin"] else "SYSTEM",
            )
            return (
                any(sql.startswith("DELETE") for sql, _ in db.statements),
                service._insert_audit.call_args.kwargs["target_record_id"],
            )
        case "approvers":
            db.results = (
                [{"work_email": a["email"]} if a["email"] else None]
                if a["actor"]["reporting_manager_id"]
                else [[{"work_email": email} for email in a["admins"]]]
            )
            return service._approver_emails_for_employee(db, d.Actor(**a["actor"]))
        case "type":
            db.results = [a["lt"]]
            lt = service._resolve_leave_type(db, a["leave_type"])
            return db.statements[0][1][0], lt["code"]
        case "days":
            db.results = [[{"date": day} for day in a["holidays"]]]
            return service._compute_working_days(
                db,
                date.fromisoformat(a["start"]),
                date.fromisoformat(a["end"]),
                a["half"],
            )

    db.results = [a["actor"]]
    lt, bal, rid = a["lt"], a["balance"], a["id"]
    holidays = [{"date": day} for day in a["holidays"]]
    overlap = {"found": 1} if a["overlap"] else None
    teammate = {"overlap_count": a["teammates"]}
    if method == "preview":
        db.results += [lt, holidays, overlap, bal]
        if a["actor"]["reporting_manager_id"] is not None:
            db.results.append(teammate)

        # Echo the expiry actually bound by preview_leave_request.
        def fetch():
            if db.statements[-1][0].startswith("INSERT INTO leave_previews"):
                return {"id": uid, "expires_at": db.statements[-1][1][-2]}
            return db.results.pop(0)

        db.fetchone = fetch
        return service.preview_leave_request(
            "alice", a["leave_type"], a["start"], a["end"], a["half"]
        )

    row = (
        {
            "id": uid,
            "employee_id": a["owner"],
            "full_name": "Alice",
            "work_email": actor["work_email"],
            "reporting_manager_id": a["manager"],
            "status": a["status"],
            "document_status": a["document"],
            "start_date": date.fromisoformat(a["start"]),
            "end_date": date.fromisoformat(a["end"]),
            "half_day": a["half"],
            "working_days": a["days"],
            "reason": a["reason"],
            "decision_note": a["note"],
            "created_at": a["now"],
            "expires_at": a["expires"],
            "leave_type": (lt or annual)["code"],
            "display_name": (lt or annual)["display_name"],
            "chat_label": a["chat_label"],
        }
        if a["present"]
        else None
    )
    match method:
        case "balance":
            db.results.append(
                [dict(**bal, leave_type=lt["code"], display_name=lt["display_name"])]
                if bal
                else []
            )
            return service.get_leave_balance("alice", 2026)
        case "submit":
            db.results += [
                row if a["existing"] == "first" else None,
                row,
                row if a["existing"] == "locked" else None,
                lt,
                holidays,
                overlap,
                bal,
                {"id": uid},
                None if a["actor"]["reporting_manager_id"] else [],
            ]
            return service.submit_leave_request(
                "alice", a.get("preview_id", rid), value
            )
        case "filter" | "own":
            db.results.append([row] if row else [])
            result = service.list_my_leave_requests("alice", 2026, value)
            if method == "filter":
                params = db.statements[-1][1]
                return params[2] if len(params) > 2 else None
            return result
        case "cancel":
            db.results += [row, None]
            result = service.cancel_leave_request("alice", rid, value)
            return result, notifier.on_cancellation.call_args.kwargs["reason"]
        case "team":
            db.results += [[row] if row else [], teammate]
            return service.list_pending_team_leave("alice")
        case "decide":
            db.results += [row, bal]
            if a["admin"]:
                result = service.decide_no_manager_request(
                    "alice", rid, a["decision"], value
                )
            elif a["decision"] == "APPROVED":
                result = service.approve_leave_request("alice", rid, value)
            else:
                result = service.reject_leave_request("alice", rid, value)
            return result, notifier.on_decision.call_args.kwargs["remaining_balance"]
        case "payslips":
            db.results.append([a["payslip"]] if a["present"] else [])
            return service.list_payslips("alice", 2026)
        case "metadata":
            db.results.append(a["payslip"] if a["present"] else None)
            meta = service.get_payslip_for_download("alice", a["payslip"]["period_id"])
            return meta, service._insert_audit.call_args.kwargs["target_record_id"]
        case "download":
            db.results.append(a["payslip"] if a["present"] else None)
            if storage:
                storage.get_bytes.return_value = a["data"]
                if a.get("missing_file"):
                    storage.get_bytes.side_effect = d.ObjectNotFoundError()
            meta, data = service.download_payslip_pdf(
                "alice", a["payslip"]["period_id"]
            )
            return meta, list(data)
        case "context" | "mark" | "upload":
            db.results.append(row)
            if method == "context":
                return service.get_document_upload_context("alice", rid)
            if method == "mark":
                return service.mark_document_received(
                    "alice", rid, source="HR_ADMIN" if a["admin"] else "WEB_ROUTE"
                )
            result = service.upload_leave_document("alice", rid, data=a["data"])
            call = storage.put_bytes.call_args
            return result, call.args[0], call.kwargs["content_type"]
    raise ValueError(method)


def encode(obj):
    if isinstance(obj, bytes):
        return list(obj)
    if isinstance(obj, (datetime, date)):
        return obj.isoformat()
    if isinstance(obj, Decimal):
        return str(obj)
    raise TypeError(obj)


lines = [json.dumps(defaults, default=encode)]


def case(method, **inputs):
    try:
        expected = run(method, defaults | inputs)
    except d.DomainError as e:
        expected = (e.status_code, e.message)
    except OverflowError as e:
        expected = (None, str(e))
    args = json.dumps(inputs, default=encode, ensure_ascii=False, separators=(",", ":"))
    lines.append(f'["{method}",{args},{to_json(expected).decode()}]')
    return expected


for value in [
    "2026-04-20",
    "2026-4-20",
    "2026-02-30",
    "２０２６-０４-２０",
    "٢٠٢٦-٠٤-٢٠",
    "2026-04-20\n",
    "0000-01-01",
    "0001-01-01",
    "9999-12-31",
    "2000-02-29",
    "1900-02-29",
    "２０²６-０４-２０",
]:
    case("date", value=value, field="start_date")
case("date", value="2026-04-31", field="end_date")
for value in [
    str(uid),
    str(uid).upper(),
    "{" + str(uid) + "}",
    "urn:uuid:" + str(uid),
    uid.hex,
    "{{" + uid.hex + "}}",
    "-".join(uid.hex),
    "urn:" + uid.hex,
    "UUID:" + uid.hex,
    "0x_" + uid.hex[3:],
    "+" + uid.hex[1:],
    " " + uid.hex[1:],
    "\x1f" + uid.hex[1:],
    "０x" + uid.hex[2:],
    "1_" + uid.hex[2:],
    "1__" + uid.hex[3:],
    "１" * 32,
    "²" * 32,
    "f" * 32,
    "0" * 33,
    "not-a-uuid",
    "",
]:
    case("uuid", value=value, field="preview_id")
case("uuid", value="nope", field="request_id")
for value in [
    None,
    "",
    "not-an-ip",
    "203.0.113.9, 10.0.0.1",
    "\x1c203.0.113.9\x1f",
    "2001:0DB8::1",
    "10.01.1.1",
    "::ffff:c000:201",
    "fe80::1%eth0",
    "::1%",
    "::1%1%2",
    "::1%a/b",
]:
    case("ip", value=value)
for value in ["0", "14", "0.25", "0.35", "2.50", "-1.25", "-1.35", "-0.04", "9999.9"]:
    case("d1", value=value)
for data in [
    b"",
    b"%PDF",
    b"%PDF-",
    b"\x89PNG\r\n\x1a\n",
    b"\x89PNG",
    b"\xff\xd8\xff",
    b"<html>",
]:
    case("document", data=data, size=len(data))
for size in (10 * 1024**2, 10 * 1024**2 + 1):
    case("document", size=size)
base = "https://hr.example.test/portal//"
for url in ["", base, "///"]:
    case("urls", base=url, value="2026-11")
for row in [
    None,
    actor,
    actor | {"status": "TERMINATED"},
    actor | {"status": "SUSPENDED"},
    actor | {"is_hr_admin": False},
]:
    for admin in (False, True):
        case("actor", actor=row, admin=admin)
for status in ["ACTIVE", "TERMINATED", "SUSPENDED", " active "]:
    case("status", status=status)
    case("status", status=status, admin=True, value="alice")
case("status", admin=True, status="ACTIVE")
case("status", admin=True, status="bad")
case("status", updated=False, status="TERMINATED")
boss = actor | {"reporting_manager_id": None}
for row in [actor, boss]:
    for email in ["mgr@test", None]:
        case("approvers", actor=row, email=email, admins=["a@test", "b@test"])
for key in [
    "annual leave",
    "ANNUAL",
    "\x1fANNUAL\x1c",
    "Leave",
    "   ",
    " Gardening ",
    "\x1e\u3000",
]:
    for method in ["type", "preview"]:
        case(method, leave_type=key, lt=annual if "annual" in key.lower() else None)
sat = date(2026, 3, 7)
mon = date(2026, 4, 20)
for args in [
    {},
    {"half": True},
    {"holidays": [mon], "half": True},
    {"start": "2026-03-07", "end": "2026-03-08"},
    {"start": "2026-03-07", "end": "2026-03-07", "half": True},
    {
        "start": "2026-03-06",
        "end": "2026-03-09",
        "holidays": [sat, sat, date(2026, 3, 9)],
    },
    {"start": "2026-04-21", "half": True},
    {"start": "2027-01-01", "half": True},
    {"start": "2026-12-30", "end": "2027-01-04", "half": True},
    {"end": "2026-04-21", "half": True},
    {"start": "9999-12-31", "end": "9999-12-31"},
]:
    case("days", **args)
    case("preview", **args)
for args in [
    {"start": "2026-4-20", "end": "bad", "leave_type": ""},
    {"end": "2026-04-31", "leave_type": ""},
    {"start": "2026-04-20\n"},
    {"start": "２０２６-０４-２０"},
    {"start": "2026-02-30"},
    {"start": "2026-04-13", "end": "2026-04-14"},
    {"overlap": True, "balance": None},
    {"start": "2027-01-05", "end": "2027-01-05", "balance": None},
    {"lt": sick, "leave_type": "SICK", "actor": boss},
    {"now": datetime.fromisoformat("2026-05-04T23:55:00+08:00")},
    {"now": datetime.fromisoformat("9999-12-31T23:55:00+00:00")},
    {
        "start": "2026-06-01",
        "end": "2026-07-13",
        "lt": annual | {"code": "UNPAID", "display_name": "Unpaid Leave"},
        "leave_type": "UNPAID",
        "balance": {"entitled_days": Decimal("30.0"), "used_days": 0, "held_days": 0},
    },
]:
    case("preview", **args)
for bal in [
    balance,
    None,
    {"entitled_days": Decimal("1.0"), "used_days": 0, "held_days": 0},
]:
    for method in ["balance", "preview", "submit"]:
        case(method, balance=bal)
expired = datetime.fromisoformat("2026-01-01T12:30:00.119999+00:00")
for reason in [
    None,
    "  Spring break  ",
    "\x1fClinic visit\x1f",
    "\x1c\x1d\x1e\x1f",
    "\u3000 \xa0",
    "\u200b\n A\tB ",
]:
    case("submit", value=reason, lt=sick, base=base)
    case("cancel", value=reason)
for args in [
    {"existing": "first"},
    {"existing": "first", "status": "APPROVED", "document": "RECEIVED"},
    {"existing": "locked", "status": "CANCELLED"},
    {"existing": "locked"},
    {"existing": "first", "owner": "bob"},
    {"existing": "locked", "status": "PENDING_DOCUMENT", "document": "MISSING"},
    {"owner": "bob"},
    {"present": False},
    {"lt": None},
]:
    case("submit", expires=expired, value="ignored", **args)
for args in [
    {"id": "not-a-uuid"},
    {"lt": None},
    {"holidays": [mon]},
    {"days": 0, "holidays": [mon]},
    {"overlap": True, "balance": None},
    {"balance": balance | {"used_days": 13}},
    {"half": True, "days": Decimal("0.5")},
    {"lt": sick, "value": "\x1fClinic visit\x1f"},
]:
    case("submit", **args)
for value in [
    None,
    " approved ",
    "\x1fPending_Document\x1e",
    "pending_approval",
    "rejected",
    "CANCELLED",
    "",
    "bogus",
]:
    case("filter", value=value)
for method in ["own", "team", "payslips", "metadata", "download", "context", "cancel"]:
    case(method)
    case(method, present=False)
case("own", note="note", now=datetime.fromisoformat("2026-05-04T23:55:00+08:00"))
case("payslips", base=base)
case("download", storage=False)
case("download", data=b"")
case("download", missing_file=True)
case("team", status="PENDING_DOCUMENT", document="MISSING")
for status in ["APPROVED", "CANCELLED", "REJECTED", "PENDING_DOCUMENT"]:
    case("cancel", status=status)
case("cancel", owner="bob", status="APPROVED")
for admin in [False, True]:
    for decision in ["APPROVED", "REJECTED"]:
        args = {
            "owner": "bob",
            "admin": admin,
            "manager": None if admin else "alice",
            "decision": decision,
            "value": "  Enjoy  ",
        }
        for override in [
            {},
            {"owner": "alice"},
            {"manager": "mgr"},
            {"manager": "alice" if admin else None},
            {"present": False},
            {"value": "\x1f "},
            {"id": "nope", "value": ""},
            {"status": "PENDING_DOCUMENT"},
            {"status": "APPROVED"},
            {"status": "CANCELLED"},
        ]:
            case("decide", **(args | override))
case("decide", decision="approve", admin=True, id="bad")
for method in ["context", "mark", "upload"]:
    for override in [
        {"id": "nope"},
        {"owner": "bob", "data": b""},
        {"present": False},
        {},
        {"status": "PENDING_DOCUMENT", "data": b"\xff\xd8\xff"},
    ]:
        case(method, **override)
case("mark", admin=True, owner="bob", status="PENDING_DOCUMENT")
case("upload", storage=False, id="nope")
case("upload", status="PENDING_DOCUMENT", data=b"")

# Supply the query results for the ordered scenario in recording/fixtures.sql.
# Use only the original request arguments to invoke Python. The HTTP results
# provide an independent check on the fixture rows, never an expected value.
unpaid = annual | {"code": "UNPAID", "display_name": "Unpaid Leave"}
balances = {
    "ANNUAL": {"entitled_days": 18, "used_days": 1, "held_days": 3},
    "SICK": {"entitled_days": 14, "used_days": 0, "held_days": 1},
    "UNPAID": {"entitled_days": 30, "used_days": 0, "held_days": 0},
}
previews = {
    1: {"start": "2026-03-02", "end": "2026-03-04", "days": Decimal("3.0")},
    2: {"start": "2026-03-09", "end": "2026-03-09", "expires": expired},
    3: {
        "start": "2026-04-06",
        "end": "2026-04-07",
        "owner": "bob",
        "days": Decimal("2.0"),
    },
    4: {"start": "2026-02-16", "end": "2026-02-17", "lt": sick, "days": Decimal("2.0")},
    5: {"start": "2026-03-03", "end": "2026-03-03", "overlap": True},
    6: {
        "start": "2026-04-27",
        "end": "2026-05-01",
        "days": Decimal("5.0"),
        "holidays": [date(2026, 5, 1)],
    },
    7: {
        "start": "2026-06-01",
        "end": "2026-06-02",
        "actor": boss,
        "days": Decimal("2.0"),
    },
    8: {
        "start": "2026-05-04",
        "end": "2026-05-04",
        "half": True,
        "days": Decimal("0.5"),
    },
    9: {
        "start": "2026-06-01",
        "end": "2026-07-13",
        "lt": unpaid,
        "days": Decimal("31.0"),
    },
    0x99: {"present": False},
}
http = Path(__file__).resolve().parents[3] / "app-cases/http"
checked = 0
for number in range(154, 199):
    if number in (171, 172, 179, 180, 198):  # Pydantic errors before domain entry
        continue
    path = next(http.glob(f"{number:04d}-*.toml"))
    request = tomllib.loads(path.read_text())["request"]
    args = json.loads(request["body"])["params"]["arguments"]
    if "preview_id" in args:
        text = args["preview_id"]
        row = previews[UUID(text).int & 0xFFF].copy() if number != 196 else {}
        if 182 <= number <= 187:
            row.update(existing="first", reason="Spring break")
        if number == 187:
            row.update(owner="bob")
        if number == 195:
            row.update(balance=balances["UNPAID"])
        expected = case("submit", preview_id=text, value=args.get("reason"), **row)
    else:
        key = args["leave_type"]
        lt = {156: None, 157: None, 159: None, 175: unpaid, 177: sick}.get(
            number, annual
        )
        bal = balances[lt["code"]] if lt and number != 174 else None
        if number == 178:
            bal = {"entitled_days": 18, "used_days": 0, "held_days": 1}
        expected = case(
            "preview",
            start=args["start_date"],
            end=args["end_date"],
            half=args.get("half_day") in (True, "yes"),
            leave_type=key,
            lt=lt,
            balance=bal,
            overlap=number == 173,
            teammates=int(number == 176),
            actor=boss if number == 178 else actor,
        )
    result = json.loads(path.with_suffix(".body").read_text().split("data: ")[1])[
        "result"
    ]
    if isinstance(expected, tuple):
        text = f"{expected[0]}: {expected[1]}"
    else:
        text = expected.model_dump_json().replace(str(uid), "[..]")
        if hasattr(expected, "expires_at"):
            text = text.replace(expected.model_dump(mode="json")["expires_at"], "[..]")
    assert text == result["content"][0]["text"], (number, text, result)
    checked += 1

Path(__file__).with_name("cases.jsonl").write_text(
    "\n".join(lines) + "\n", encoding="utf-8"
)
print(f"{len(lines) - 1} cases including {checked} verified against HTTP recordings")
