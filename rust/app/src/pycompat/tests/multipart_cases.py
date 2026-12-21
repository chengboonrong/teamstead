"""Run Starlette's request.form() on edge-case bodies; writes multipart_cases.json.

.venv/bin/python -I rust/app/src/pycompat/tests/multipart_cases.py
"""
import asyncio, base64, hashlib, json, pathlib
from starlette.datastructures import UploadFile
from starlette.requests import Request

B = b"--rec-boundary-7d2f"
CT = "multipart/form-data; boundary=rec-boundary-7d2f"
def part(name, value, filename=None, extra=b""):
    disp = b'Content-Disposition: form-data; name="' + name + b'"'
    if filename is not None:
        disp += b'; filename="' + filename + b'"'
    return B + b"\r\n" + disp + b"\r\n" + extra + b"\r\n" + value + b"\r\n"
END = B + b"--\r\n"
PDF = b"%PDF-1.4\n% doc\n%%EOF\n"

CASES = {
    "normal": (CT, part(b"csrf_token", b"abc") + part(b"file", PDF, b"doc.pdf", b"Content-Type: application/pdf\r\n") + END),
    "no_closing_boundary": (CT, part(b"csrf_token", b"abc") + part(b"file", PDF, b"doc.pdf")),
    "preamble": (CT, b"junk\r\n" + part(b"csrf_token", b"abc") + END),
    "epilogue": (CT, part(b"csrf_token", b"abc") + END + b"trailing junk"),
    "no_name": (CT, B + b'\r\nContent-Disposition: form-data\r\n\r\nx\r\n' + END),
    "file_as_field": (CT, part(b"csrf_token", b"abc") + part(b"file", PDF) + END),
    "empty_filename": (CT, part(b"file", PDF, b"") + END),
    "duplicate_csrf": (CT, part(b"csrf_token", b"first") + part(b"csrf_token", b"second") + END),
    "csrf_as_file": (CT, part(b"csrf_token", b"abc", b"a.txt") + END),
    "file_then_field": (CT, part(b"file", PDF, b"doc.pdf") + part(b"file", b"plain") + END),
    "lf_only": (CT, (part(b"csrf_token", b"abc") + END).replace(b"\r\n", b"\n")),
    "empty_body": (CT, b""),
    "only_closing": (CT, END),
    "latin1_csrf": (CT, part(b"csrf_token", b"caf\xe9") + END),
    "utf8_csrf": (CT, part(b"csrf_token", "café".encode()) + END),
    "big_field": (CT, part(b"csrf_token", b"a" * (1024 * 1024 + 1)) + END),
    "field_at_limit": (CT, part(b"csrf_token", b"a" * (1024 * 1024)) + END),
    "no_boundary": ("multipart/form-data", b"x"),
    "quoted_boundary": ('multipart/form-data; boundary="rec-boundary-7d2f"', part(b"csrf_token", b"abc") + END),
    "upper_type": ("Multipart/Form-Data; boundary=rec-boundary-7d2f", part(b"csrf_token", b"abc") + END),
    "urlencoded": ("application/x-www-form-urlencoded", b"csrf_token=abc&file=x"),
    "text_plain": ("text/plain", b"csrf_token=abc"),
    "no_content_type": (None, b"csrf_token=abc"),
    "header_no_colon": (CT, B + b'\r\nContent-Disposition: form-data; name="csrf_token"\r\nbogus\r\n\r\nabc\r\n' + END),
    "unquoted_name": (CT, B + b'\r\nContent-Disposition: form-data; name=csrf_token\r\n\r\nabc\r\n' + END),
    "space_after_boundary": (CT, B + b'  \r\nContent-Disposition: form-data; name="csrf_token"\r\n\r\nabc\r\n' + END),
    "leading_crlf": (CT, b"\r\n\r\n" + part(b"csrf_token", b"abc") + END),
    "leading_crlf_no_dash": (CT, b"\r\nabc"),
    "leading_crlf_junk_then_dash": (CT, b"\r\nxx-" + part(b"csrf_token", b"abc") + END),
    "inner_space": (CT, part(b"csrf_token", b"abc") + B + b' \r\nContent-Disposition: form-data; name="x"\r\n\r\ny\r\n' + END),
    "inner_suffix": (CT, part(b"csrf_token", b"abc") + B + b'x\r\nContent-Disposition: form-data; name="x"\r\n\r\ny\r\n' + END),
    "end_then_space": (CT, part(b"csrf_token", b"abc") + B + b"-- \r\n"),
    "end_single_dash": (CT, part(b"csrf_token", b"abc") + B + b"-x"),
    "wrong_first_boundary": (CT, b"--other\r\n" + part(b"csrf_token", b"abc") + END),
    "too_many_headers": (CT, B + b"\r\n" + b"".join(b"X-%d: v\r\n" % n for n in range(8)) + b'Content-Disposition: form-data; name="a"\r\n\r\nv\r\n' + END),
    "eight_headers": (CT, B + b"\r\n" + b"".join(b"X-%d: v\r\n" % n for n in range(7)) + b'Content-Disposition: form-data; name="a"\r\n\r\nv\r\n' + END),
    "header_too_big": (CT, B + b"\r\nX: " + b"v" * 4300 + b'\r\nContent-Disposition: form-data; name="a"\r\n\r\nv\r\n' + END),
    "header_bad_char": (CT, B + b'\r\nContent Disposition: form-data; name="a"\r\n\r\nv\r\n' + END),
    "header_zero_length": (CT, B + b'\r\n: x\r\nContent-Disposition: form-data; name="a"\r\n\r\nv\r\n' + END),
    "header_cr_only": (CT, B + b'\r\nContent-Disposition: form-data; name="a"\rX\r\n\r\nv\r\n' + END),
    "header_name_case": (CT, B + b'\r\nCONTENT-disposition: form-data; NAME="a"; FileName="f.txt"\r\n\r\nv\r\n' + END),
    "no_disposition": (CT, B + b"\r\nContent-Type: text/plain\r\n\r\nv\r\n" + END),
    "two_dispositions": (CT, B + b'\r\nContent-Disposition: form-data; name="a"\r\nContent-Disposition: form-data; name="b"\r\n\r\nv\r\n' + END),
    "windows_filename": (CT, part(b"file", PDF, b"C:\\Users\\me\\doc.pdf") + END),
    "unc_filename": (CT, part(b"file", PDF, b"\\\\server\\share\\doc.pdf") + END),
    "escaped_quotes": (CT, B + b'\r\nContent-Disposition: form-data; name="a\\"b"; filename="x;y.pdf"\r\n\r\nv\r\n' + END),
    "star_param": (CT, B + b"\r\nContent-Disposition: form-data; name=\"a\"; filename*=UTF-8''f.pdf\r\n\r\nv\r\n" + END),
    "utf8_name": (CT, part("naïve".encode(), b"v") + END),
    "charset_latin1": ("multipart/form-data; boundary=rec-boundary-7d2f; charset=latin-1", part(b"csrf_token", "café".encode()) + END),
    "charset_unknown": ("multipart/form-data; boundary=rec-boundary-7d2f; charset=bogus", part(b"csrf_token", "café".encode()) + END),
    "charset_utf8_alias": ("multipart/form-data; boundary=rec-boundary-7d2f; charset=UTF8", part(b"csrf_token", "café".encode()) + END),
    "boundary_too_long": ("multipart/form-data; boundary=" + "b" * 257, b"--" + b"b" * 257 + b"\r\n"),
    "boundary_at_limit": ("multipart/form-data; boundary=" + "b" * 256, b"--" + b"b" * 256 + b'\r\nContent-Disposition: form-data; name="a"\r\n\r\nv\r\n--' + b"b" * 256 + b"--"),
    "empty_boundary": ("multipart/form-data; boundary=", b'--\r\nContent-Disposition: form-data; name="a"\r\n\r\nv\r\n----'),
    "inner_padding_then_junk": (CT, part(b"a", b"v") + B + b" x\r\n" + END),
    "padding_cr_junk": (CT, part(b"a", b"v") + B + b" \rx" + END),
    "end_padding": (CT, part(b"a", b"v") + B + b"--  \r\n"),
    "too_many_fields": (CT, b"".join(part(b"f", b"v") for _ in range(1001)) + END),
    "max_fields": (CT, b"".join(part(b"f", b"v") for _ in range(1000)) + END),
    "too_many_files": (CT, b"".join(part(b"f", b"v", b"a.txt") for _ in range(1001)) + END),
    "big_file": (CT, part(b"file", b"x" * (2 * 1024 * 1024), b"big.bin") + END),
    "big_truncated_field": (CT, part(b"a", b"v") + B + b'\r\nContent-Disposition: form-data; name="b"\r\n\r\n' + b"x" * (1024 * 1024 + 1)),
    "partial_boundary_tail": (CT, part(b"a", b"v") + B + b'\r\nContent-Disposition: form-data; name="b"\r\n\r\nzz\r\n--rec-bou'),
    "cr_inside_data": (CT, part(b"a", b"x\r\n--rec-boundary-7d2\r\ny\r\n--") + END),
    "boundary_in_value_param": ('multipart/form-data; charset=utf-8; boundary="rec-boundary-7d2f"; boundary=other', part(b"a", b"v") + END),
    "semicolon_in_quoted": ('multipart/form-data; boundary="a;b"', b'--a;b\r\nContent-Disposition: form-data; name="x"\r\n\r\nv\r\n--a;b--'),
    "boundary_cr_cr": (CT, part(b"a", b"v") [:-2] + b"\r\n" + B + b"\r" + b"\r\n" + B + b'\r\nContent-Disposition: form-data; name="b"\r\n\r\nw\r\n' + END),
    "boundary_dash_then_boundary": (CT, part(b"a", b"v")[:-2] + b"\r\n" + B + b"-" + b"\r\n" + END),
    "headers_lf_end": (CT, B + b'\r\nContent-Disposition: form-data; name="a"\r\n\rv\r\n' + END),
}

async def run(ct, body):
    headers = [] if ct is None else [(b"content-type", ct.encode("latin-1"))]
    sent = False
    async def receive():
        nonlocal sent
        if sent:
            return {"type": "http.disconnect"}
        sent = True
        return {"type": "http.request", "body": body, "more_body": False}
    req = Request({"type": "http", "method": "POST", "path": "/", "headers": headers, "app": object()}, receive)
    try:
        form = await req.form()
    except Exception as exc:
        return {"error": getattr(exc, "detail", type(exc).__name__)}
    out = {"items": []}
    for k, v in form.multi_items():
        if isinstance(v, UploadFile):
            out["items"].append([k, "file", hashlib.sha256(await v.read()).hexdigest(), v.filename,
                                 [[a.decode("latin-1"), b.decode("latin-1")] for a, b in v.headers.raw]])
        else:
            out["items"].append([k, "field", hashlib.sha256(v.encode("utf-8", "surrogatepass")).hexdigest() if len(v) > 64 else v, None])
    return out

def rle(body):
    """Runs of one byte of 32 or more become [byte, count]; the rest stays base64."""
    out, i, lit = [], 0, bytearray()
    while i < len(body):
        j = i
        while j < len(body) and body[j] == body[i]:
            j += 1
        if j - i >= 32:
            if lit:
                out.append(base64.b64encode(bytes(lit)).decode())
                lit = bytearray()
            out.append([body[i], j - i])
        else:
            lit += body[i:j]
        i = j
    if lit:
        out.append(base64.b64encode(bytes(lit)).decode())
    return out

result = []
for name, (ct, body) in CASES.items():
    result.append({"name": name, "content_type": ct, "body": rle(body), "expected": asyncio.run(run(ct, body))})
pathlib.Path(__file__).with_name("multipart_cases.json").write_text(json.dumps(result, ensure_ascii=False) + "\n")
for r in result:
    e = r["expected"]
    print(r["name"], e.get("error") or [(i[0], i[1], len(i[2]) if i[1]=="file" else i[2][:12], i[3]) for i in e["items"]])
