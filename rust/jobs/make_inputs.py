"""Write inputs.jsonl for the jobs recording (ADR-023): `reconcile --once` and `seed`.

Run with the app's virtualenv: .venv/bin/python -I rust/jobs/make_inputs.py
Each reconcile case points the Directory URL (and the token endpoint, where it matters) at its
own path on the recorder's HTTP sink, which answers from replies/; README.md has the record
command with those replies.
"""

from __future__ import annotations

import json
from pathlib import Path

HERE = Path(__file__).resolve().parent


def reconcile(name: str, path: str, *, token="token", account="service-account.json",
              admin="it-admin@acme.test", args=("--once",)) -> dict:
    env = {
        "GOOGLE_DIRECTORY_USERS_URL": f"http://admin.googleapis.test/{path}/users",
        "REC_EXCHANGE_PATH": token,  # env.sh makes GOOGLE_TOKEN_ENDPOINT from it
        "GOOGLE_DIRECTORY_SERVICE_ACCOUNT_JSON": account,  # written by reset.sh
        "GOOGLE_DIRECTORY_DELEGATED_ADMIN": admin,
    }
    if path == "unsupported-scheme":
        env["GOOGLE_DIRECTORY_USERS_URL"] = "unsupported://admin.googleapis.test/users"
    return {"name": name, "args": ["reconcile", *args], "env": env}


cases = [
    reconcile("reconcile-all-active", "all-active"),
    reconcile("reconcile-deactivations", "deactivations"),
    reconcile("reconcile-paging", "paging"),
    reconcile("reconcile-empty-directory", "empty"),
    reconcile("reconcile-directory-error", "error"),
    reconcile("reconcile-token-rejected", "all-active", token="token-rejected"),
    reconcile("reconcile-token-without-access-token", "all-active", token="token-empty"),
    reconcile("reconcile-without-service-account", "all-active", account=""),
    reconcile("reconcile-without-delegated-admin", "all-active", admin=""),
    reconcile("reconcile-unknown-option", "all-active", args=("--bogus",)),
    reconcile("reconcile-with-interval", "all-active", args=("--once", "--interval-seconds", "5")),
    reconcile("reconcile-interval-not-a-number", "all-active", args=("--interval-seconds", "x")),
    reconcile("reconcile-token-transport-error", "all-active", token="unsupported-scheme"),
    reconcile("reconcile-directory-transport-error", "unsupported-scheme"),
    reconcile("reconcile-partial-page", "partial"),
    reconcile("reconcile-last-hr-admin", "last-hr-admin"),
    {"name": "seed-empty-database", "args": ["seed"], "files": {".empty-database": ""}},
    {"name": "seed-seeded-database", "args": ["seed"]},
]

if __name__ == "__main__":
    out = HERE / "inputs.jsonl"
    out.write_text("".join(json.dumps(c) + "\n" for c in cases), encoding="utf-8")
    print(f"{len(cases)} cases -> {out}")
