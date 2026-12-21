"""Enforce owner-approved original differences without excusing build failures (ADR-122)."""

import json
import re
import subprocess
import sys
from pathlib import Path


def approvals(suite):
    approved = {}
    for line in Path(__file__).with_name("approved-changes.txt").read_text().splitlines():
        fields = line.split()
        if len(fields) != 3:
            sys.exit(f"Invalid drift approval: {line}")
        path, case, decisions = fields
        adrs = decisions.split(",")
        if (
            path not in {".", "rust/devmode", "rust/prodmode", "rust/jobs"}
            or not all(re.fullmatch(r"ADR-\d+", adr) for adr in adrs)
            or len(set(adrs)) != len(adrs)
        ):
            sys.exit(f"Invalid drift approval: {line}")
        if path == suite:
            if case in approved:
                sys.exit(f"Duplicate drift approval: {line}")
            approved[case] = decisions
    return approved


def check(suite, report, approved, exit_code):
    errors = []
    if not report["build"] or not report["cases"]:
        errors.append("missing build or cases")
    for failure in report["failing"]:
        errors.append(f"build mismatch: {failure['case']}")
    for failure in report["recording"]:
        errors.append(f"recording changed: {failure['case']}")
    for example in report["new"]:
        errors.append(f"unrecorded example: {example}")
    changed = {entry["case"] for entry in report["changed"]}
    for case in sorted(changed - approved.keys()):
        errors.append(f"unapproved original mismatch: {case}")
    for case in sorted(approved.keys() - changed):
        errors.append(f"expected original mismatch missing: {case}")
    if errors:
        sys.exit("\n".join(f"{suite} {error}" for error in errors))
    if report["drifted"] != bool(approved) or exit_code != int(report["drifted"]):
        sys.exit(f"{suite} inconsistent drift report (exit {exit_code})")
    for case, adr in approved.items():
        print(f"{suite} {case} {adr} original differs, build matches")
    print(f"{suite} {report['cases']} cases, build matches, {len(changed)} approved differences")


if __name__ == "__main__":
    suite = sys.argv[1]
    approved = approvals(suite)
    result = subprocess.run(
        ["rust-anything", "app", "drift", "--json", *sys.argv[2:]], stdout=subprocess.PIPE
    )
    if result.returncode not in (0, 1) or not result.stdout:
        sys.exit(f"{suite} drift failed (exit {result.returncode})")
    check(suite, json.loads(result.stdout), approved, result.returncode)
