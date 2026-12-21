"""Run with the recording environment against a seeded, dedicated database."""

import json
import os
import socket
import subprocess
import sys
import time
import tomllib
from datetime import UTC, datetime
from http.client import HTTPConnection
from pathlib import Path
from unittest.mock import patch
from urllib.parse import urlsplit

import jwt
from pydantic import TypeAdapter, ValidationError

from hr_leave_mcp.auth import TokenValidationError, decode_access_token
from hr_leave_mcp.config import Settings

here = Path(__file__).resolve().parent
cases = here.parents[2] / "app-cases/http"
assert all(
    urlsplit(os.environ[k]).port == 55445
    for k in ("DATABASE_URL", "ADMIN_DATABASE_URL")
)
request = tomllib.loads(next(cases.glob("0038-*.toml")).read_text())["request"]
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
server = subprocess.Popen(
    [sys.executable, "-I", "-m", "hr_leave_mcp.main"],
    env=os.environ | {"PORT": str(port)},
    stdout=subprocess.DEVNULL,
)


def post(msg, **headers):
    conn = HTTPConnection("127.0.0.1", port, timeout=10)
    conn.request(
        "POST",
        "/mcp/employee",
        msg if isinstance(msg, bytes) else json.dumps(msg).encode(),
        request["headers"] | headers,
    )
    r = conn.getresponse()
    data = r.read().decode()
    conn.close()
    return r.status, data


try:
    for attempt in range(120):
        try:
            with socket.create_connection(("127.0.0.1", port)):
                break
        except OSError:
            if server.poll() is not None:
                raise
            time.sleep(0.1)

    # Keep the deeply nested value in an ignored extra property.
    def depth(n):
        status, body = post(
            b'{"jsonrpc":"2.0","method":"ping","id":1,"extra":'
            + b"[" * (n - 1)
            + b"0"
            + b"]" * (n - 1)
            + b"}"
        )
        return status, body

    lo, hi = 1, 10005
    assert depth(lo)[0] == 200, "Reset the recording seed and fixtures first"
    while hi - lo > 1:
        mid = (lo + hi) // 2
        if depth(mid)[0] == 200:
            lo = mid
        else:
            hi = mid
    print("depth boundary", lo, depth(lo), hi, depth(hi))

    def nested(prefix, suffix, n):
        return post(prefix.encode() + b"[" * n + b"0" + b"]" * n + suffix.encode())

    boundaries = [
        ['{"jsonrpc":"2.0","method":"ping","id":1,"extra":', "}", n - 1, *depth(n)]
        for n in (lo, hi)
    ]
    for prefix, suffix in [
        ('{"jsonrpc":"2.0","method":"ping","id":1,"extra":', "}"),
        (
            '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_leave_balance","arguments":{"year":',
            "}}}",
        ),
        ('{"jsonrpc":"2.0","method":"ping","id":1,"params":{"extra":', "}}"),
        ('{"jsonrpc":"2.0","method":"ping","id":1,"params":', "}"),
    ]:

        def response(n, prefix=prefix, suffix=suffix):
            return nested(prefix, suffix, n)

        start = response(10)
        for mode in ("model", "session"):
            low, high = 10, hi
            while high - low > 1:
                n = (low + high) // 2
                status, body = response(n)
                ok = bool(body) and status == start[0]
                if mode == "session":
                    ok = ok and ("Invalid request parameters" not in body)
                if ok:
                    low = n
                else:
                    high = n
            print(
                mode,
                prefix[-12:],
                low,
                str(response(low))[:110],
                high,
                str(response(high))[:110],
            )
            for n in [low, high]:
                row = [prefix, suffix, n, *response(n)]
                if row not in boundaries:
                    boundaries.append(row)
    (here / "depth.json").write_text(json.dumps(boundaries, indent=2) + "\n")

    def rpc(method, params=None):
        msg = {"jsonrpc": "2.0", "id": 1, "method": method}
        if params is not None:
            msg["params"] = params
        return msg

    def call(name, **args):
        return rpc("tools/call", {"name": name, "arguments": args})

    init = {
        "protocolVersion": "2025-11-25",
        "clientInfo": {"name": "test", "version": "1"},
        "capabilities": {},
    }
    for file, msg in [
        ("tools", rpc("tools/list")),
        ("initialize", rpc("initialize", init)),
    ]:
        status, data = post(msg)
        assert status == 200
        result = json.loads(data.split("data: ")[1])["result"]
        (here / (file + ".json")).write_text(
            json.dumps(result, ensure_ascii=False, separators=(",", ":")) + "\n"
        )
    fixtures = []
    for msg in [
        *[
            rpc(method)
            for method in (
                "tools/call",
                "unknown",
                "initialize",
                "ping",
                "logging/setLevel",
                "prompts/list",
                "resources/list",
                "resources/templates/list",
                "completion/complete",
                "tasks/list",
            )
        ],
        rpc("logging/setLevel", {"level": "info"}),
        rpc("resources/read", {"uri": "https://EXAMPLE.TEST"}),
        rpc("resources/read", {"uri": "nonsense"}),
        rpc("resources/read", {"uri": "https://example.test/x y"}),
        rpc("prompts/get", {"name": "a", "arguments": {"x": 1}}),
        rpc("completion/complete", {"ref": {}, "argument": {}}),
        rpc("tools/call", {"name": "x", "task": {"ttl": 1}}),
        rpc("tools/call", {"name": "x", "task": {"ttl": "1"}}),
        rpc("ping", {"task": []}),
        rpc("ping", {"_meta": {"progressToken": []}}),
        rpc("ping", {"_meta": {"progressToken": False}}),
        rpc("ping", {"_meta": {"progressToken": "a"}}),
        rpc("tasks/get", {"taskId": "a"}),
        rpc("tasks/result", {"taskId": "a"}),
        rpc("tasks/cancel", {"taskId": "a"}),
        rpc("resources/subscribe", {"uri": "file:///a"}),
        rpc("resources/unsubscribe", {"uri": "file:///a"}),
        rpc(
            "completion/complete",
            {
                "ref": {"type": "ref/prompt", "name": "a"},
                "argument": {"name": "x", "value": "y"},
            },
        ),
        rpc("tools/call", {"name": "get_leave_balance", "arguments": None}),
        rpc("tools/list", {"cursor": True}),
        rpc("ping") | {"id": "α"},
        rpc("ping") | {"jsonrpc": "1.0"},
        rpc("ping") | {"method": False},
        rpc("ping") | {"params": 1, "id": False},
        rpc("ping") | {"id": {}},
        {"jsonrpc": "2.0", "id": 1, "error": {"message": "error", "code": -1}},
        {"jsonrpc": "2.0", "id": 1, "error": {}},
        call("preview_leave_request", half_day=None),
        call("preview_leave_request", half_day=2.0),
        call("get_leave_balance", year=1e20),
        call("preview_leave_request", half_day=1e20),
        call("list_my_leave_requests", year="２０２６", status=3),
        call("list_my_leave_requests", year=1.5, status=False),
        call("get_leave_balance", year="a" * 49),
        call("get_leave_balance", year="a" * 48),
        call("get_leave_balance", year="a" * 47),
        call("get_leave_balance", year="a" * 46),
        rpc("resources/read", {"uri": "file:///x"}),
        rpc("prompts/get", {"name": "y"}),
        rpc("initialize", init | {"protocolVersion": "old"}),
        rpc("initialize", init | {"protocolVersion": "2024-11-05"}),
        {},
        [],
        {"id": 1, "method": "ping"},
        {"jsonrpc": "2.0", "id": None, "method": "ping"},
        rpc("ping") | {"params": []},
        rpc("ping") | {"id": 1.2},
        rpc("ping") | {"id": True},
        {"jsonrpc": "2.0", "id": 2, "result": {}},
        rpc("tools/call", {"name": "get_leave_balance", "arguments": []}),
        call("a'b"),
        call(
            "preview_leave_request",
            leave_type=10,
            start_date=None,
            foo="🦀" * 50,
            half_day=0.5,
        ),
        *[
            call("get_leave_balance", year=v)
            for v in [None, 1.5, [], {}, "a" * 75, "也" * 50]
        ],
        call("submit_leave_request", preview_id=123),
        call("list_pending_team_leave", extra=1),
    ]:
        status, data = post(msg)
        fixtures.append([msg, status, data])
    print(len(fixtures), "cases")
    (here / "cases.json").write_text(
        json.dumps(fixtures, ensure_ascii=False, indent=2) + "\n"
    )
finally:
    server.terminate()
    server.wait(10)

# Exercise the application's verifier at a fixed instant, including both
# sides of the leeway boundary, with no need to freeze the recording server.
settings = Settings()
assert settings.token_secret == "recording-only-token-secret-not-used-anywhere-else"
now = 1800000000
payload = {
    "sub": "emp-alice",
    "iss": settings.public_issuer,
    "aud": settings.mcp_resource_url,
    "iat": now,
    "exp": now + 60,
}
tokens = []
for patch_claim in [
    {},
    {"sub": "\x1f  "},
    {"sub": " emp-alice "},
    {"sub": 4},
    {"iss": "wrong"},
    {"aud": "other"},
    {"aud": [payload["aud"], "other"]},
    {"aud": [payload["aud"], 4]},
    {"iat": now + 5},
    {"iat": now + 6},
    {"nbf": now + 5},
    {"nbf": now + 6},
    {"exp": now - 4},
    {"exp": now - 5},
    {"exp": str(now + 8)},
    {"exp": "9" * 20},
    {"iat": "１_２３"},
    {"exp": now - 4.1},
    {"jti": 1},
    {"scope": "other"},
]:
    tokens.append(
        jwt.encode(payload | patch_claim, settings.token_secret, algorithm="HS256")
    )
for field in payload:
    tokens.append(
        jwt.encode(
            {k: v for k, v in payload.items() if k != field},
            settings.token_secret,
            algorithm="HS256",
        )
    )
tokens.extend(
    [
        tokens[0] + "=",
        tokens[0] + "==",
        tokens[0] + "===",
        jwt.encode(payload, "other" * 10, algorithm="HS256"),
        jwt.encode(payload, settings.token_secret, algorithm="HS384"),
        "malformed",
    ]
)
auth = []
with patch("jwt.api_jwt.datetime") as clock:
    clock.now.return_value = datetime.fromtimestamp(now + 0.5, UTC)
    for token in tokens:
        try:
            sub = decode_access_token(token, settings)
        except TokenValidationError:
            sub = None
        auth.append([token, sub])
(here / "tokens.json").write_text(
    json.dumps([now, settings.token_secret, settings.public_issuer, auth], indent=2)
    + "\n"
)

# FastMCP builds the function validators with the same lax TypeAdapter.
inputs = [
    True,
    False,
    0,
    -1,
    1,
    2,
    1.0,
    -0.0,
    1.5,
    2.0,
    1e20,
    float(2**63),
    float(-(2**63)),
    float(2**63 - 1024),
    float(-(2**63) + 1024),
    "2026",
    " +2026.0 ",
    "1_002",
    "0__1",
    "２０２６",
    "١٢",
    "yes",
    "False",
    "True",
    "n",
    "y",
    "1",
    "1.0",
    "0.0",
    "yes ",
    " maybe",
    " 1",
    "\x1f1",
    None,
    [],
    {},
]


def coerce(t, x):
    try:
        return str(TypeAdapter(t).validate_python(x))
    except ValidationError:
        return None


(here / "coercion.json").write_text(
    json.dumps([[x, coerce(int, x), coerce(bool, x)] for x in inputs], indent=2) + "\n"
)
