"""Expected values for the browser module, from the Python original.

.venv/bin/python -I rust/app/src/browser/tests/generate.py   (writes expected.json)
"""
import datetime, json, os, pathlib, tempfile
from decimal import Decimal
from urllib.parse import quote
from uuid import UUID

from starlette.datastructures import URL
from starlette.responses import RedirectResponse

from hr_leave_mcp import browser_routes as br
from hr_leave_mcp.models import MyLeaveRequestItem
from hr_leave_mcp.storage import InvalidObjectKeyError, LocalPrivateStorage, ObjectNotFoundError

def item(**kw):
    base = dict(
        request_id=UUID("5eed0000-0000-8000-8000-000000000103"), leave_type="Sick Leave",
        start_date=datetime.date(2026, 1, 26), end_date=datetime.date(2026, 1, 27), half_day=False,
        working_days=Decimal("2.0"), status="PENDING_DOCUMENT", document_status="MISSING",
        reason="Flu", decision_note=None,
        created_at=datetime.datetime(2026, 1, 20, 9, 30, tzinfo=datetime.timezone.utc),
    )
    base.update(kw)
    return MyLeaveRequestItem(**base)

ITEMS = [
    ({}, "tok<&>\"'", None),
    ({}, None, None),
    ({}, "", None),
    ({"status": "PENDING_APPROVAL", "document_status": "RECEIVED"}, "abc", br.__dict__.get("X", None)),
    ({"status": "APPROVED", "document_status": None, "working_days": Decimal("0.5"), "half_day": True}, None,
     "Document uploaded. Your leave request is now pending manager approval."),
    ({"leave_type": "<b>Comp & \"Leave\"</b> 日本", "status": "PENDING_DOCUMENT"}, "x", "<msg> & 'q'"),
    ({}, "abc", ""),
]
pages = []
for fields, csrf, message in ITEMS:
    it = item(**fields)
    pages.append({
        "item": json.loads(it.model_dump_json()),
        "csrf": csrf, "message": message,
        "html": br._render_upload_page(it, csrf_token=csrf, message=message),
        "json": json.dumps(it.model_dump(mode="json"), ensure_ascii=False, separators=(",", ":")),
    })

csrf = [[s, c, r, br._csrf_token(s, c, r)] for s, c, r in [
    ("rec-token-secret", "rec-session-alice", "5eed0000-0000-8000-8000-000000000103"),
    ("rec-token-secret", "rec-session-alice", "5EED0000-0000-8000-8000-00000000010E"),
    ("sécret", "cookie ü", "héllo wörld"),
    ("", "", ""),
]]
safe = [[p, br.SAFE_FILENAME_RE.sub("_", p)] for p in ["2026-11", "héllo wörld", "a/b\\c\"d", "👍🏽 thumbs", "e\u0301", "A.b_c-9"]]
redirects = []
for path in ["/payslips/2026-11", "/payslips/héllo wörld", "/leave/👍🏽 x/document", "/payslips/a?b#c%d&e+f", "/payslips/~!'()*", "/payslips/a\\b\tc\r\nd"]:
    # browser_routes.py quotes request.url.path, built from the scope as Starlette does.
    url_path = URL(scope={"type": "http", "path": path, "headers": [(b"host", b"t")]}).path
    nxt = quote(url_path, safe="/")
    redirects.append([path, RedirectResponse(f"/login?next={nxt}", status_code=302).headers["location"]])

class H:
    def __init__(self, accept): self.headers = {} if accept is None else {"accept": accept}
wants = [[a, br._wants_html(H(a))] for a in [None, "", "text/html", "TEXT/HTML,application/json", "application/json", "text/htm", "x-text/html+y"]]

storage = []
with tempfile.TemporaryDirectory() as tmp:
    tmp = pathlib.Path(tmp).resolve()
    root, outside = tmp / "root", tmp / "outside"
    (root / "payslips" / "2026-11").mkdir(parents=True)
    (root / "payslips" / "2026-11" / "emp.pdf").write_bytes(b"%PDF-1.4 in")
    outside.mkdir()
    (outside / "secret.pdf").write_bytes(b"%PDF-1.4 out")
    os.symlink(outside, root / "link-out")
    os.symlink(root / "payslips", root / "link-in")
    os.symlink("payslips/2026-11/..", root / "link-rel")
    os.symlink("missing-target", root / "dangling")
    os.symlink("loop-b", root / "loop-a")
    os.symlink("loop-a", root / "loop-b")
    s = LocalPrivateStorage(root)
    for key in ["payslips/2026-11/emp.pdf", "payslips//2026-11/./emp.pdf", "payslips/2026-11/../2026-11/emp.pdf",
                "payslips/missing.pdf", "payslips", "../outside/secret.pdf", "/etc/passwd", "\\x", "",
                "a\x00b", ".", "payslips/..", "link-out/secret.pdf", "link-in/2026-11/emp.pdf",
                "link-rel/2026-11/emp.pdf", "link-rel/../outside/secret.pdf", "dangling", "dangling/x",
                "payslips/2026-11/emp.pdf/x", "日本/x.pdf", "loop-a/x"]:
        try:
            storage.append([key, "ok:" + s.get_bytes(key).decode()])
        except ObjectNotFoundError:
            storage.append([key, "not_found"])
        except InvalidObjectKeyError:
            storage.append([key, "invalid"])
        except (RuntimeError, OSError):  # a symlink loop: 500 in the route
            storage.append([key, "error"])

out = {"pages": pages, "csrf": csrf, "safe": safe, "redirects": redirects, "wants_html": wants, "storage": storage}
pathlib.Path(__file__).with_name("expected.json").write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")
print(len(pages), "pages", len(storage), "storage keys")
print(storage)
