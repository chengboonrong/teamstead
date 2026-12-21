"""Regenerate with .venv/bin/python -I rust/app/src/admin/tests/generate.py.

Runs the real HRAdminDomainService import methods against an in-memory fake of the
database, the domain service and the storage, so no Postgres is needed. Each row
records what Python does with one input: the rows it would write, or the error.
"""

import io
import json
import struct
import sys
import zipfile
import zlib
from contextlib import contextmanager, nullcontext
from pathlib import Path

from hr_leave_mcp.admin_domain import BulkUploadError, HRAdminDomainService
from hr_leave_mcp.domain import DomainError, ValidationError
from hr_leave_mcp.models import Actor

KNOWN_EMPLOYEES = ["emp-alice", "emp-bob", "emp-hr", "Ünï"]
KNOWN_TYPES = ["ANNUAL", "SICK", "STRASSE"]
ACTOR = Actor("emp-hr", "hr@acme.test", "HR", "People", "ACTIVE", None, True)


class Conn:
    def __init__(self):
        self.writes = []

    def transaction(self):
        return nullcontext()

    def execute(self, sql, params=None):
        words = sql.split()
        if words[:4] == ["SELECT", "id", "FROM", "employees"]:
            return Rows([{"id": e} for e in KNOWN_EMPLOYEES])
        if words[:4] == ["SELECT", "code", "FROM", "leave_types"]:
            return Rows([{"code": c} for c in KNOWN_TYPES])
        self.writes.append([str(p) for p in params])
        return Rows([])


class Rows:
    def __init__(self, rows):
        self.rows = rows

    def fetchall(self):
        return self.rows


class Db:
    def __init__(self):
        self.conn = Conn()

    @contextmanager
    def connection(self):
        yield self.conn


class Domain:
    def __init__(self):
        self.audits = []

    def authenticate_actor(self, *_args, **_kw):
        return ACTOR

    def _insert_audit(self, _conn, **kw):
        self.audits.append([kw["target_record_id"], kw["outcome"]])

    def _audit_standalone(self, **kw):
        self.audits.append([kw["target_record_id"], kw["outcome"]])


class Storage:
    def __init__(self):
        self.keys = []

    def put_bytes(self, key, data, *, content_type):
        self.keys.append([key, len(data)])


def run(call):
    db, domain, storage = Db(), Domain(), Storage()
    service = HRAdminDomainService(db, domain, storage)  # type: ignore[arg-type]
    out = {}
    try:
        out["ok"] = json.loads(json.dumps(call(service), default=str))
    except BulkUploadError as exc:
        out["bulk"] = [exc.message, exc.unmatched_files]
    except ValidationError as exc:
        out["validation"] = exc.message
    except DomainError as exc:
        out["domain"] = exc.message
    except Exception as exc:  # noqa: BLE001 - the route lets these through as a 500
        out["crash"] = f"{type(exc).__name__}: {exc}"
    out["writes"] = db.conn.writes
    out["audits"] = domain.audits
    out["stored"] = storage.keys
    return out


# ----------------------------------------------------------------------------- CSV

H = "employee_id,leave_type,year,entitled_days,used_days\n"
CSV = [
    H + "emp-alice,annual,2027,20.5,1.5\nemp-bob,ANNUAL,2027,18,\n",
    "",
    "\ufeff\ufeff" + H + "emp-bob,annual,2027,1,\n",
    "\n" + H + "emp-bob,annual,2027,1,\n",
    "employee_id,leave_type,year\nemp-bob,ANNUAL,2027\n",
    H,
    H + "\n\n,,,,\n  ,\t, , ,\n",
    " employee_id , leave_type ,year,entitled_days\n emp-bob , sick ,2026, 3.5 \n",
    H + "emp-alice,ANNUAL,1999,10,\nemp-alice,ANNUAL,2027,10.25,\nemp-alice,ANNUAL,2027,5,6\n"
    ",ANNUAL,2027,5,\nemp-nobody,ANNUAL,2027,5,\nemp-alice,ANNUAL,20x7,5,\n",
    H + "emp-alice,ANNUAL,+2_027,5,\nemp-alice,ANNUAL,２０２７,5,\nemp-alice,ANNUAL,02100,5,\n"
    "emp-alice,ANNUAL,2101,5,\nemp-alice,ANNUAL,-0,5,\nemp-alice,ANNUAL,2_0__27,5,\n"
    "emp-alice,ANNUAL,_2027,5,\nemp-alice,ANNUAL,2027_,5,\nemp-alice,ANNUAL,,5,\n"
    "emp-alice,ANNUAL,'2027',5,\nemp-alice,ANNUAL,\"20\"\"27\",5,\n",
    (H + "emp-alice,ANNUAL,", ("9", 4301), ",5,\nemp-alice,ANNUAL,", ("x", 300), ",5,\n"),
    (H + "emp-alice,ANNUAL,0", ("0", 4300), "2027,5,\n"),
    H + "emp-alice,ANNUAL,2027,NaN,\nemp-alice,ANNUAL,2027,-Infinity,\nemp-alice,ANNUAL,2027,sNaN,\n"
    "emp-alice,ANNUAL,2027,1e1,\nemp-alice,ANNUAL,2027,_1_0_,\nemp-alice,ANNUAL,2027,١e+١,\n"
    "emp-alice,ANNUAL,2027,-0,\nemp-alice,ANNUAL,2027,-0.5,\nemp-alice,ANNUAL,2027,10000,\n"
    "emp-alice,ANNUAL,2027,9999.5,\nemp-alice,ANNUAL,2027,.5,\nemp-alice,ANNUAL,2027,5.,\n"
    "emp-alice,ANNUAL,2027,1 0,\nemp-alice,ANNUAL,2027,abc,\nemp-alice,ANNUAL,2027,5,x\n",
    H + "emp-alice,ANNUAL,2027,\"1,5\",\n\"emp-bob\",\"ANNUAL\",\"2027\",\"2\",\"1\"\n",
    H + "emp-alice,ANNUAL,2027,\"2\"x,\nemp-alice,ANNUAL,2027,2\"x\",\n",
    H + "\"emp\nbob\",ANNUAL,2027,2,\nemp-bob,ANNUAL,2027,2,\n",
    H + "emp-bob,ANNUAL,2027,2,\"unterminated\n",
    H + "emp-bob,ANNUAL,2027,2,\"unterminated",
    H + "emp-bob,ANNUAL,2027,2\r\nemp-alice,ANNUAL,2027,3\r\n",
    H + "emp-bob,ANNUAL,2027,2,\remp-alice,ANNUAL,2027,3,\n",
    H + "emp-bob,ANNUAL,2027,2,\r\r\n",
    H + "emp-bob,ANNUAL,2027,2,1\nemp-bob,ANNUAL,2027,2\nemp-alice,ANNUAL,2027,2,1,extra,more\n",
    "employee_id,leave_type,year,entitled_days,employee_id\nemp-bob,ANNUAL,2027,2,emp-alice\n",
    "employee_id,leave_type,year,entitled_days, employee_id\nemp-bob,ANNUAL,2027,2,\n",
    "employee_id,leave_type,year,entitled_days,\nemp-bob,ANNUAL,2027,2,x\n,,,,x,y\n",
    H + "emp-nobody,NOPE,2027,2,\nemp-bob,NOPE,2027,2,\nemp-alice,ANNUAL,2027,x,\nemp-nobody,ANNUAL,2027,2,\n",
    H + "Ünï,straße,2027,2,\nemp-bob,ﬃ,2027,2,\n",
    H + "emp-bob,ANNUAL,2027,2\x00,\n",
    H + "emp-bob\x1c,ANNUAL\u3000,2027\x85,2\xa0,\n",
    (H + "emp-bob,ANNUAL,2027,\"", ("1", 131072), "\",\n"),
    (H + "emp-bob,ANNUAL,2027,", ("1", 131073), ",\n"),
    ("\"", ("e", 131073), "\"\n"),
    H + "emp-bob,ANNUAL,2027,0.99999999999999999999999999999,\n"
    "emp-bob,ANNUAL,2027,1.2500000000000000000000000001,\n"
    "emp-bob,ANNUAL,2027,1e-1000030,\nemp-bob,ANNUAL,2027,1e-30,\n"
    "emp-bob,ANNUAL,2027,9999.75,\nemp-bob,ANNUAL,2027,0.25,\nemp-bob,ANNUAL,2027,0.05,\n"
    "emp-bob,ANNUAL,2027,1E+3,\nemp-bob,ANNUAL,2027,1e999999999999999999,\n"
    "emp-bob,ANNUAL,2027,1e-999999999999999999,\nemp-bob,ANNUAL,2027,4.50000000000000000000000000000000001,\n",
    "a\x00b\nc",
    "\"",
    "x\ry",
]


def csv_row(item):
    """An input is a string or a tuple of strings and (string, count) repeats."""
    parts = [(p, 1) if isinstance(p, str) else p for p in ((item,) if isinstance(item, str) else item)]
    text = "".join(p * n for p, n in parts)
    row = run(lambda s: s.import_opening_balances_csv("emp-hr", csv_text=text))
    return dict(csv=parts, **row)


# ----------------------------------------------------------------------------- ZIP

PDF = b"%PDF-1.4 synthetic\n"


def build(entries, **kw):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", **kw) as zf:
        for item in entries:
            if isinstance(item, tuple):
                name, data, *rest = item
                info = zipfile.ZipInfo(name) if isinstance(name, str) else name
                info.compress_type = rest[0] if rest else zipfile.ZIP_DEFLATED
                zf.writestr(info, data)
            else:
                zf.mkdir(item)
    return buf.getvalue()


def patch(data, old, new):
    assert data.count(old) >= 1
    return data.replace(old, new)


def central_flag(data, set_bits):
    """Set general-purpose flag bits in every central directory header."""
    out = bytearray(data)
    pos = out.find(b"PK\x01\x02")
    while pos >= 0:
        flags = struct.unpack_from("<H", out, pos + 8)[0] | set_bits
        struct.pack_into("<H", out, pos + 8, flags)
        pos = out.find(b"PK\x01\x02", pos + 4)
    return bytes(out)


def both_flags(data, set_bits):
    out = bytearray(central_flag(data, set_bits))
    pos = out.find(b"PK\x03\x04")
    while pos >= 0:
        flags = struct.unpack_from("<H", out, pos + 6)[0] | set_bits
        struct.pack_into("<H", out, pos + 6, flags)
        pos = out.find(b"PK\x03\x04", pos + 4)
    return bytes(out)


def raw_name(data, old, new):
    assert len(old) == len(new)
    return data.replace(old, new)


def corrupt_crc(data):
    out = bytearray(data)
    for sig, off in ((b"PK\x01\x02", 16), (b"PK\x03\x04", 14)):
        pos = out.find(sig)
        out[pos + off] ^= 0xFF
    return bytes(out)


def zip64(entries):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as zf:
        for name, data in entries:
            with zf.open(name, "w", force_zip64=True) as fh:
                fh.write(data)
    return buf.getvalue()


big = b"%PDF-" + b"0" * (10 * 1024 * 1024 - 5)
ok2 = build([("emp-alice.pdf", PDF), ("emp-bob.pdf", PDF)])
ZIPS = {
    "ok": ok2,
    "stored": build([("emp-alice.pdf", PDF, zipfile.ZIP_STORED)]),
    "nested-and-dirs": build(["folder", ("folder/sub/emp-alice.pdf", PDF), ("x/emp-bob.PDF", PDF)]),
    "macos-junk": build([("__MACOSX/._emp-alice.pdf", b"junk"), ("a/.DS_Store", b"x"),
                         (".DS_Store", b""), ("emp-alice.pdf", PDF)]),
    "only-junk": build([("__MACOSX/emp-bob.pdf", PDF), (".DS_Store", b"x")]),
    "empty-archive": build([]),
    "dirs-only": build(["a", "b/c"]),
    "unmatched": build([("emp-alice.pdf", PDF), ("emp-nobody.pdf", PDF), ("notes.txt", b"hi"),
                        ("emp-bob.pdf", b"not a pdf"), ("b/emp-alice.pdf", PDF), (".pdf", PDF)]),
    "duplicate-name": build([("emp-bob.pdf", PDF), ("emp-bob.pdf", PDF)]),
    "case-sensitive-ids": build([("EMP-BOB.pdf", PDF), ("emp-bob.pdf", PDF)]),
    "unicode-flag": build([("Ünï.pdf", PDF)]),
    "bad-utf8-flag": raw_name(build([("\u00dcn\u00ef.pdf", PDF)]), "Ünï".encode(), b"\xff\xfen\xc3\xaf"),
    "nul-in-name": build([("emp-bob.pdf\x00.exe", PDF)]),
    "backslash-name": build([("dir\\emp-bob.pdf", PDF)]),
    "absolute-and-dotdot": build([("/abs/emp-alice.pdf", PDF), ("../emp-bob.pdf", PDF)]),
    "trailing-slash-file": build([("emp-bob.pdf/", PDF)]),
    "upper-ext": build([("emp-bob.PdF", PDF)]),
    "pdf-prefix-only": build([("emp-bob.pdf", b"%PDF-")]),
    "pdf-short-prefix": build([("emp-bob.pdf", b"%PDF")]),
    "bzip2": build([("emp-bob.pdf", PDF, zipfile.ZIP_BZIP2)]),
    "lzma": build([("emp-bob.pdf", PDF, zipfile.ZIP_LZMA)]),
    "unknown-method": patch(build([("emp-bob.pdf", PDF, zipfile.ZIP_STORED)]),
                            b"\x00\x00\x00\x00", b"\x00\x00\x00\x00"),
    "encrypted-flag": both_flags(ok2, 0x1),
    "central-encrypted-only": central_flag(ok2, 0x1),
    "strong-encryption": both_flags(ok2, 0x41),
    "patched-data": both_flags(ok2, 0x20),
    "bad-crc": corrupt_crc(build([("emp-bob.pdf", PDF)])),
    "bad-crc-not-pdf-name": corrupt_crc(build([("readme.txt", b"hello")])),
    "too-big-entry": build([("emp-bob.pdf", big + b"x")]),
    "exactly-10mib": build([("emp-bob.pdf", big)]),
    "too-many-entries": build([(f"f{i}.txt", b"") for i in range(1001)]),
    "dirs-do-not-count": build([f"d{i}" for i in range(5)] + [(f"f{i}.txt", b"") for i in range(1000)]),
    "total-too-big": build([(f"emp-{i}.pdf", big) for i in range(11)]),
    "zip64": zip64([("emp-bob.pdf", PDF)]),
    "comment": (lambda b: b)(build([("emp-bob.pdf", PDF)])),
    "prefixed": b"#!/bin/sh\nexit 0\n" + build([("emp-bob.pdf", PDF)]),
    "truncated": build([("emp-bob.pdf", PDF)])[:-10],
    "garbage": b"PK\x05\x06" + b"\x00" * 10,
    "not-a-zip": b"%PDF-1.4 not a zip",
    "empty": b"",
    "eocd-only": b"PK\x05\x06" + b"\x00" * 18,
}

# A ZIP with an archive comment.
_buf = io.BytesIO()
with zipfile.ZipFile(_buf, "w") as _zf:
    _zf.comment = b"generated with a comment"
    _zf.writestr("emp-bob.pdf", PDF)
ZIPS["comment"] = _buf.getvalue()

# Method 99 (AES) on a stored entry, in both headers.
_m = bytearray(build([("emp-bob.pdf", PDF, zipfile.ZIP_STORED)]))
for _sig, _off in ((b"PK\x01\x02", 10), (b"PK\x03\x04", 8)):
    _p = _m.find(_sig)
    struct.pack_into("<H", _m, _p + _off, 99)
ZIPS["unknown-method"] = bytes(_m)

# The local header names a different file than the central directory.
_l = bytearray(build([("emp-bob.pdf", PDF)]))
_p = _l.find(b"PK\x03\x04")
_l[_p + 30] = ord("x")
ZIPS["local-name-differs"] = bytes(_l)

# Deflate stream cut short inside a valid archive layout.
_d = bytearray(build([("emp-bob.pdf", PDF * 50)]))
_p = _d.find(b"PK\x03\x04") + 30 + len("emp-bob.pdf")
_d[_p:_p + 4] = b"\xff\xff\xff\xff"
ZIPS["bad-deflate"] = bytes(_d)


# A back-reference before the start of the output: zlib raises "invalid distance too far back".
class _RawDeflate:
    def compress(self, data):
        return b""

    def flush(self):
        return bytes.fromhex("530d7071d305da0100")  # "%PDF-", then length 3 at distance 100


_compressor = zipfile._get_compressor
zipfile._get_compressor = lambda *args, **kw: _RawDeflate()
try:
    ZIPS["deflate-distance-too-far"] = build([("emp-bob.pdf", b"%PDF-\0\0\0")])
    # The same reference in a stream cut short before its end-of-block code.
    _RawDeflate.flush = lambda self: bytes.fromhex("530d7071d305da01")
    ZIPS["deflate-distance-too-far-cut-short"] = build([("emp-bob.pdf", b"%PDF-\0\0\0")])
finally:
    zipfile._get_compressor = _compressor

# CP437 high bytes in a name without the UTF-8 flag.
_c = bytearray(build([("Xn..pdf", PDF)]))
ZIPS["cp437-high"] = bytes(_c).replace(b"Xn..pdf", b"\x9an\x8b.pdf")
# A name that is valid UTF-8 but carries no UTF-8 flag: Python reads it as CP437.
ZIPS["utf8-without-flag"] = build([("emp-bob.pdf", PDF)]).replace(b"emp-bob", "Ünï-b".encode())



def cd_patch(data, offset, fmt, value, which=0):
    """Overwrite a field of the which-th central directory header."""
    out = bytearray(data)
    pos = -1
    for _ in range(which + 1):
        pos = out.find(b"PK\x01\x02", pos + 1)
    struct.pack_into(fmt, out, pos + offset, value)
    return bytes(out)


def with_unicode_path(raw_name, unicode_name):
    info = zipfile.ZipInfo(raw_name)
    body = struct.pack("<BL", 1, zlib.crc32(raw_name.encode())) + unicode_name.encode()
    info.extra = struct.pack("<HH", 0x7075, len(body)) + body
    return build([(info, PDF)])


two = build([("emp-alice.pdf", PDF, zipfile.ZIP_STORED), ("emp-bob.pdf", PDF, zipfile.ZIP_STORED)])
ZIPS["version-64"] = cd_patch(ok2, 6, "<B", 64)
ZIPS["header-offset-past-end"] = cd_patch(ok2, 42, "<L", 10_000_000)
ZIPS["overlap"] = cd_patch(two, 20, "<L", 200)
ZIPS["same-offset"] = cd_patch(two, 42, "<L", 0, which=1)
ZIPS["unicode-path-extra"] = with_unicode_path("x.pdf", "emp-alice.pdf")
ZIPS["unicode-path-wrong-crc"] = with_unicode_path("emp-bob.pdf", "emp-alice.pdf").replace(
    struct.pack("<L", zlib.crc32(b"emp-bob.pdf")), b"\0\0\0\0", 1)
ZIPS["corrupt-extra"] = cd_patch(with_unicode_path("x.pdf", "emp-alice.pdf"), 30, "<H", 3)
_z = bytearray(zip64([("emp-bob.pdf", PDF)]))
_p = _z.rfind(b"PK\x06\x07")
struct.pack_into("<L", _z, _p + 16, 2)
ZIPS["zip64-multidisk"] = bytes(_z)
ZIPS["stored-size-larger"] = cd_patch(build([("emp-bob.pdf", PDF, zipfile.ZIP_STORED)]), 24, "<L", 100)
ZIPS["stored-size-smaller"] = cd_patch(build([("emp-bob.pdf", PDF, zipfile.ZIP_STORED)]), 24, "<L", 5)
ZIPS["deflate-size-smaller"] = cd_patch(build([("emp-bob.pdf", PDF)]), 24, "<L", 5)
ZIPS["compress-size-zero"] = cd_patch(build([("emp-bob.pdf", PDF)]), 20, "<L", 0)

PERIODS = [("2026-11", "2026-11-28"), (" 2026-12 ", "2026-12-01"), ("2026-13", "2026-11-28"),
           ("２０２６-11", "2026-11-28"), ("2026-11", "2026-11-31"), ("2026-11\n", "2026-11-28"),
           ("", "2026-11-28"), ("2026-11", "28/11/2026")]


def zip_row(name, data, period="2026-11", pay_date="2026-11-28"):
    row = run(lambda s: s.bulk_upload_payslips_zip(
        "emp-hr", period_id=period, pay_date=pay_date, zip_bytes=data))
    return dict(name=name, zip=data.hex(), period=period,
                pay_date=pay_date, **row)


def zip_input(name):
    return ZIPS[name]


# ----------------------------------------------------------------------------- Decimal

DECIMALS = ["0", "0.5", "18", "18.0", " 2.5 ", "\u3000 1.5\x1c", "-0", "-0.0", "+3", "1_0", "_1_0_",
            "1__0", "١e+١", "１.５", "1e1", "1E+3", "5E-1", "25e-1", ".5", "5.", "-0.5", "-1", "10000",
            "9999.5", "9999.9", "9999.95", "0.25", "0.05", "NaN", "nan", "-NaN", "sNaN", "NaN123",
            "Infinity", "-inf", "+Inf", "", " ", "abc", "1 0", "1,5", "0x10", "True",
            "0.99999999999999999999999999999", "1.2500000000000000000000000001",
            "4.50000000000000000000000000000000001", "1e-30", "1e-1000030", "1e-999999999999999999",
            "1e999999999999999999", "1e-1000000000000000000", "0e-1000000000000000000", "0e99999",
            "2.50", "000002.5000", "1e-9999999999999999999", "10e999999999999999999",
            "0e-9999999999999999999", "0e-1999999999999999998", "1e-1999999999999999997", "1e", "1e+", "-",
            ".", "1.2.3", "e5", "+-1", "1" + "0" * 30 + "e-30", "0." + "0" * 40 + "5e40", "1_", "\x00", "5\x00", "1.5e0", "0.5e1", "5\u00a0", "٥", "²"]


def decimal_row(text):
    from hr_leave_mcp.admin_domain import _parse_half_day_decimal
    try:
        return dict(input=text, ok=str(_parse_half_day_decimal(text, "entitled_days")))
    except ValidationError as exc:
        return dict(input=text, error=exc.message)


def main():
    assert sys.get_int_max_str_digits() == 4300
    out = {
        "csv": [csv_row(t) for t in CSV],
        "zip": [zip_row(n, d) for n, d in ZIPS.items()]
        + [zip_row(f"period {p!r} {d!r}", ok2, p, d) for p, d in PERIODS],
        "decimal": [decimal_row(t) for t in DECIMALS],
    }
    text = json.dumps(out, ensure_ascii=True, indent=1) + "\n"
    Path(__file__).with_name("expected.json").write_text(text)
    print({k: len(v) for k, v in out.items()})


if __name__ == "__main__":
    main()
