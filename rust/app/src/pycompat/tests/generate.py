"""Regenerate with .venv/bin/python -I rust/app/src/pycompat/tests/generate.py."""

import asyncio
import html
import json
import sys
import unicodedata
import uuid
from datetime import date, datetime
from pathlib import Path
from urllib.parse import quote, unquote, urlencode

from hr_leave_mcp.admin_routes import _query_number
from hr_leave_mcp.domain import _d1
from hr_leave_mcp.models import LeavePreviewResponse
from pydantic_core import to_json
from starlette.datastructures import Headers, QueryParams
from starlette.formparsers import FormParser, _user_safe_decode
from starlette.responses import JSONResponse, RedirectResponse

assert sys.get_int_max_str_digits() == 4300

texts = [
    "", " aB\t\n", "00123456789", "a'b", 'a"b', '''"both'\\''',
    "<&> &lt; # /? =%+*~!", "İıKß ᾀﬃ", "ΑΣ", "Α'Σ\u0300Α", "ΣΣ.Σ",
    "AΣ\u0345", "AΣ\u0345B", "A\u0345Σ", "ΣΣ-Σ", "\u1c89\ua7cb",
    "１２３٤٥٦", "²①", "𝟘𝟡", "\U00011f50", "\U00010d40",
    "\u00a0\u2028\u0085é\u3000", "\u200d", "\ufeff", "\x7f", "\x00",
    "\x1c\x1d text \x1e\x1f", "👩‍💻🦀", "\ue000\U000e0001\U000f0000",
    "".join(map(chr, range(32))), "".join(chr(i) for i in range(sys.maxunicode+1) if chr(i).isspace()),
]

def text_row(s):
    return dict(s=s, strip=s.strip(), lower=s.lower(), upper=s.upper(), repr=repr(s),
                decimal=s.isdecimal(), digits=[unicodedata.decimal(c, None) for c in s],
                html=html.escape(s), path=quote(s, safe="/"),
                location=RedirectResponse(s).headers["location"],
                query=urlencode([("x", s), (s, "a + b"), ("x", "")]))


def integer(chunk, repeat=1, suffix=""):
    s = chunk * repeat + suffix
    try:
        result, error = str(int(s)), None
    except ValueError as exc:
        result, error = None, str(exc)
    query = _query_number(s, None)
    return dict(chunk=chunk, repeat=repeat, suffix=suffix, result=result, error=error,
                query=None if query is None else str(query))


def uuid_row(s):
    try:
        result = str(uuid.UUID(s))
    except ValueError:
        result = None
    return [s, result]


def json_row(v):
    return dict(value=v, dumps=json.dumps(v), response=JSONResponse(v).body.decode(),
                mcp=to_json(v).decode(), string=str(v), repr=repr(v))


def temporal(s):
    dt = datetime.fromisoformat(s)
    d = date.fromisoformat(s[:10])
    return [
        dt.replace(tzinfo=None).isoformat(), int(dt.utcoffset().total_seconds()),
        str(dt), to_json(dt).decode(), str(d),
    ]


def decode_row(source, repeat=1):
    raw = source * repeat
    row = dict(raw=list(source), repeat=repeat)
    try:
        obj = json.loads(raw)
    except (ValueError, RecursionError) as exc:
        return dict(row, error=type(exc).__name__)
    row.update(dumps=json.dumps(obj), representation=repr(obj))
    try:
        row["string"] = str(obj).encode("utf-8").decode()
    except UnicodeEncodeError:
        row["string_error"] = "UnicodeEncodeError"
    try:
        row["response"] = JSONResponse(obj).body.decode()
    except (ValueError, UnicodeEncodeError) as exc:
        row["response_error"] = type(exc).__name__
    if isinstance(obj, dict) and "year" in obj:
        year = str(obj["year"])
        try:
            row["year"] = year.encode("utf-8").decode()
        except UnicodeEncodeError:
            row["year_error"] = "UnicodeEncodeError"
        try:
            row["year_int"] = str(int(year.strip()))
        except ValueError:
            row["year_int"] = None
    if isinstance(obj, str):
        row["codes"] = list(map(ord, obj))
    return row


def json_inputs():
    rows = [decode_row(s.encode()) for s in [
        r'{"year":"\ud800"}', '{"year":" ２０_٢٦ "}', '{"year":true}', '{"year":null}',
        '{"year": -0}', '{"year": -0.0}', '{"year": 123456789012345678901234567890}',
        '{"year": 0, "x": 1, "year": 2026}', r'{"a": 1, "b": 2, "\u0061": null}',
        '{"a": NaN, "b": [Infinity, -Infinity, 1e400, -1e500]}',
        r'["\ud800",NaN]', r'{"\ud800":Infinity}', '{"x": NaN, "x": "ok"}',
        'NaN', 'Infinity', '-Infinity', '1e400', '-1e-400', '1.23456789012345678e-5',
        '42E+2', ' true \n', 'null', '[]', '{}', '[false, 2, {"x": ["😀", "İ", true]}]',
        r'"\u0000\t\b\r\f\n\\\"\/"', r'"\ud83d\ude00"', r'"\uDC00"', r'"a\ud800b"',
        r'"\ud800\ud800\udc00"', r'{"\ud800": ["\udc00", "a\u0027b"]}',
        r'{"a":"\ud800","a":4}', r'{"\ud800":1,"\ud800":2}', r'"\\ud800"',
        '', '  ', '[', ']', '[1,]', '{a:1}', '{"a":1,}', '{"a" 1}', '{"a":}', '1 2',
        'truefalse', 'NAN', 'nan', 'inf', '-NaN', '+Infinity', '01', '-01', '1_0',
        '1.', '.1', '+1', '1e', '1E+', '1e--3', '--1', '１２', '٠', 'null\u00a0',
        '"\x00"', '"\x1f"', '"\n"', '"', r'"\x20"', r'"\v"', r'"\u123"', r'"\uZZZZ"',
        r'"\ud800\u00x0"', '/*x*/null', '["a" "b"]',
    ]]
    rows += [decode_row(b"9", n) for n in (4300, 4301)]
    rows += [decode_row('{"x":"K😀"}'.encode(codec)) for codec in (
        "utf-8-sig", "utf-16", "utf-16-be", "utf-16-le", "utf-32", "utf-32-be", "utf-32-le"
    )]
    rows += [decode_row(s) for s in [
        b'"\xed\xa0\x80"', b'"\xed\xa0\x80\xed\xb0\x80"', b'"\xed\xa0\x80\\udc00"',
        b'"\xff"', b'\xfe\xff\x00', b'\x00\x00\xfe\xff\x00\x11\x00\x00',
        b'1\x00', b'\x002', b'\xff\xfe"\x00\x00\xd8"\x00',
    ]]
    return rows


async def fields():
    rows = []
    for raw in [
        b'', b'&&', b'=', b'empty=&flag&=v&&', b'year=2025&x=y&year=2026',
        b'year=2026&year=', b'a+b=x+y&a%20b=%2B&x=1=2&y=%26%3D',
        b'year=1;year=2&k=%A%ZZ%FF', b'name=\xc3\xa9%20%F0%9F%98%80',
        'year=２０２６'.encode(), b'year=%EF%BC%92%EF%BC%90%EF%BC%92%EF%BC%96',
        b'year=%D9%A2%D9%A0%D9%A2%D9%A6', b'year=%C2%B2', b'\xff=%00&\x80=\xfe',
    ]:
        async def stream():
            yield raw
            yield b""

        query = QueryParams(raw)
        form = await FormParser(Headers(), stream()).parse()
        rows.append(dict(
            raw=list(raw), query=query.multi_items(), form=form.multi_items(),
            query_get=query.get("year"), form_get=form.get("year"),
            year=_query_number(query.get("year"), None),
        ))
    return rows


def error_kind(operation, value):
    try:
        operation(value)
    except (ValueError, RecursionError) as exc:
        return type(exc).__name__
    return None


def nested(depth, leaf=0, objects=False):
    for _ in range(depth):
        leaf = {"x": leaf} if objects else [leaf]
    return leaf


def depth_cases():
    # Keep the call path through error_kind identical for calibration and cases.
    def budget(op):
        for depth in range(10000, 0, -1):
            value = "[" * depth + "0" + "]" * depth if op is json.loads else nested(depth)
            if error_kind(op, value) is None:
                return depth
        raise RuntimeError("Unable to measure the Python recursion budget")

    loads = budget(json.loads)
    inputs = []
    for depth in sorted({128, 512, loads - 1, loads, loads + 1, 9997, 9998, 10000}):
        body = "[" * depth + "0" + "]" * depth
        inputs.append([depth, "0", True, error_kind(json.loads, body)])
    for depth, tail in [(loads - 1, ""), (loads, ""), (loads, "x"),
                        (loads, "0,"), (loads, "0"), (loads - 3, "0"), (loads - 4, "0"),
                        (loads, "tru"), (loads, "-"), (loads - 1, "{"), (loads - 1, '"'),
                        (loads - 1, "0."), (loads - 1, "1e")]:
        inputs.append([depth, tail, False, error_kind(json.loads, "[" * depth + tail)])
    for leaf in ["NaN", "-Infinity", "1e400", "[]"]:
        body = "[" * loads + leaf + "]" * loads
        inputs.append([loads, leaf, True, error_kind(json.loads, body)])

    renders = []
    for name, op in [("repr", repr), ("str", str), ("dumps", json.dumps), ("response", JSONResponse)]:
        limit = budget(op)
        for depth, leaf, objects in [(limit, 0, False), (limit + 1, 0, False),
                                     (limit, [], False), (limit + 1, 0, True)]:
            value = nested(depth, leaf, objects)
            renders.append([name, limit, depth, json.dumps(leaf), objects, error_kind(op, value)])
    return dict(loads=loads, inputs=inputs, renders=renders)


async def task_depth_cases():
    return depth_cases()


def request_rows():
    return dict(
        loads=json_inputs(), pairs=asyncio.run(fields()),
        str_inputs=[[s, error_kind(json.loads, s)] for s in ['\ufeff{}', '{}', '["😀"]', 'NaN', '1e+']],
        nesting=[depth_cases(), asyncio.run(task_depth_cases())],
        multipart=[[list(raw), _user_safe_decode(raw, "utf-8")] for raw in [
            b'', b'plain+%20', 'İK😀'.encode(), b'\xff', b'\xc3\xa9\xff', b'\x80\x00',
        ]],
    )


hex32 = "0123456789ABCDEFaabbccddeeff0088"
canonical = str(uuid.UUID(hex32))
preview = LeavePreviewResponse(
    preview_id=uuid.UUID(hex32),
    expires_at=datetime.fromisoformat("2026-01-02T03:04:05.120000+00:00"),
    leave_type="年假 🏝",
    start_date=date(2026, 1, 3),
    end_date=date(2026, 1, 3),
    half_day=True,
    working_days=_d1("0.5"),
    remaining_balance_before=_d1("5"),
    remaining_balance_after=_d1("4.5"),
    requires_document=False,
    teammate_overlap_count=0,
)
model_row = json_row(preview.model_dump(mode="json"))
model_row["mcp"] = to_json(preview, fallback=str, by_alias=True).decode()
data = dict(
    **request_rows(),
    truth=[[s, bool(json.loads(s))] for s in [
        'null', 'false', 'true', '0', '-0', '-1', '0.0', '-1e-500', '1.5', 'NaN', 'Infinity',
        '""', '"false"', '[]', '[null]', '{}', '{"key":false}',
    ]],
    text=[text_row(s) for s in texts],
    unquote=[[s, unquote(s)] for s in [
        "", "+%2B%20", "%xx%f%A", "%c3%a9", "a%FFz%EA%82İ", "%F0%9F%98%80",
        "%E2%28%a1", "a/b+c", "%C0%80", "%ed%a0%80", "%ＦＦ", "%00"]],
    integers=[integer(s) for s in [
        "", "0", "00", "-0", "+", "-", "+0_２０٢٦", "-００١_٣", "+ 2",
        " \t+1_2\n", "1__2", "1_", "_1", "-_2", "0x2", "20x7", "²", "①",
        " ２٣ ", "99999999999999999999999999999999", "\x1c2", "\x1f２",
        "\u00a0١\u2028", "\u0085２\u3000", "1\0", "😀'\"", "\u200d", "1.0",
    ]] + [
        integer("0", 4299, "１"), integer("０", 4301), integer("1_", 4300, "２"),
        integer("9", 4301, "x"), integer("7", 4301, "\0"), integer("😀", 201),
        integer("\x01", 51), integer("1", 4300),
    ],
    uuid=[uuid_row(s) for s in [
        hex32, canonical.upper(), "{"+canonical+"}", "urn:uuid:"+canonical,
        "{{"+hex32+"}}", "uuid:"+hex32, "URN:UUID:"+canonical, "-".join(hex32),
        hex32[:5]+"urn:"+hex32[5:], "1_"+hex32[2:], "_"+hex32[1:],
        "0x_"+hex32[3:], "٠X"+hex32[2:], "+"+hex32[1:], "\u00a0"+hex32[1:],
        "０"*32, "１٢"*16, "a"*31, "ｆ"*32, "1"*31+"²", "", hex32+" ", "😀"*32,
    ]],
    json=[model_row] + [json_row(v) for v in [
        None, True, False, -123, 42, 1.0, -0.0, 1e16, 1e15, 1e-4, -1e-5, 1e-6,
        1.2345678901234568e-5, 1e-7, 1e-100, 5e-324, 1.7976931348623157e308,
        1000000000000000.2, "abc'😀", [], {},
        {"z": [True, None, {"'": "a'b", "😀": 1.0}], "a": False},
        {"β": texts, "ok": None},
    ]],
    days=[[s, str(_d1(s))] for s in ["0", "2", "2.50", "0.25", "0.35", "-1.25", "-0.04", "9999.9"]],
    temporal=[temporal(s) for s in [
        "0001-01-01T00:00:00+00:00", "2026-01-02T03:04:05.120000+00:00",
        "2024-02-29T10:00:01.000001+08:00", "2026-12-31T23:59:59.999999-03:30",
        "2026-01-02T03:04:05+06:46:46", "2026-01-02T03:04:05-00:00:45",
    ]],
)
Path(__file__).with_name("expected.json").write_text(
    json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf8")
