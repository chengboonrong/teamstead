"""Regenerate reconcile.jsonl with the reference python -I without opening Postgres."""
import argparse
import contextlib
import io
import json
from pathlib import Path
from unittest.mock import Mock, patch

from hr_leave_mcp import reconcile_job
from hr_leave_mcp.directory_reconcile import GoogleAdminSDKDirectoryClient

parse_args = argparse.ArgumentParser.parse_args


class Parsed(Exception):
    pass


def stop_before_pool(parser, args):
    ns = parse_args(parser, args)
    raise Parsed(ns.once, str(ns.interval_seconds))


def case(args):
    default = str(reconcile_job.get_settings().directory_reconcile_interval_seconds)
    with patch.object(argparse.ArgumentParser, "parse_args", stop_before_pool), \
            contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
        try:
            reconcile_job.main(args)
        except Parsed as parsed:
            return args, default, 0, parsed.args
        except SystemExit as error:
            return args, default, error.code, None
    raise AssertionError(args)


cases = [
    [], ["--once"], ["--o", "--once"], ["-o"], ["--once=yes"], ["--unknown"],
    ["--once", "--"], ["--", "--help"], ["--h"], ["-h"], ["-hx"], ["-h=x"],
    ["--help=x"], ["-h-x"], ["-h--"], ["--bad", "--help"], ["--i"], ["--i", "--help"],
    ["--interval=+2"], ["--i=-2_1"], ["--i", "5", "--interval-seconds", "7"],
    ["--once", "--interval-seconds", "9" * 40], ["--interval-seconds", "1.0"],
    *[["--once", "--i", s] for s in ("x", "-٢", "-2_1", "-3 ", "-3\t", "-3\n", " 1_2 ", "３")],
]
Path(__file__).with_suffix(".jsonl").write_text("".join(json.dumps(case(a)) + "\n" for a in cases))

# Capture the fields that the recording masks in the signed assertion, plus
# Directory inputs outside the jobs recording. No key is needed for this test.

pages = [
    {"users": [
        {"primaryEmail": " \u001fİDA@example.test", "aliases": ["ada@test", " ", 5, None]},
        {"primaryEmail": "Archived@test", "archived": "false", "aliases": ["ada@test"]},
        {"primaryEmail": "Bob@test", "suspended": 0, "archived": [], "aliases": None},
        {"aliases": ["Another@test"], "suspended": 1},
        {"primaryEmail": None, "aliases": ["\tAlias@example.test"]},
    ], "nextPageToken": "~* +/?"},
    {"users": [
        {"primaryEmail": "ADA@test", "aliases": [" Bob@test  "]},
        {"aliases": ["CAROL@test"], "archived": {"set": True}},
    ]},
]
client = GoogleAdminSDKDirectoryClient(
    service_account_json='{"client_email":"sa@example.test","private_key":"unused"}',
    delegated_admin_email=" \u001dit@example.test ", domain=" example.test ",
    token_endpoint="https://example.test/token",
)
with patch("jwt.encode") as encode, patch("httpx.Client") as http:
    transport = http.return_value.__enter__.return_value
    transport.post.return_value = Mock(status_code=200, json=lambda: {"access_token": "test"})
    transport.get.side_effect = [Mock(status_code=200, json=lambda page=p: page) for p in pages]
    states = client.fetch_user_states()
    claims = encode.call_args.args[0]
    claims["exp"] -= claims["iat"]
    claims["iat"] = 0
    fixture = dict(pages=pages, states=states, claims=claims)
    Path(__file__).with_name("directory.json").write_text(json.dumps(fixture, indent=2) + "\n")
