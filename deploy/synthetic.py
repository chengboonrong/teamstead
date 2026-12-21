#!/usr/bin/env python3
"""Write the synthetic walkthrough kit: balances, payslip ZIPs, payroll rosters and dates.

    python3 deploy/synthetic.py OUT_DIR --year 2027 --period 2027-01 [--start 2027-02-01]

Every file is fake. WALKTHROUGH.md says which step uses which file.
"""

import argparse
import csv
import datetime as dt
import hashlib
import re
import sys
import zipfile
from pathlib import Path

# The accounts table in WALKTHROUGH.md.
PEOPLE = [
    ("demo-hr1", "Hana Rahim"),
    ("demo-hr2", "Farid Ismail"),
    ("demo-mgr", "Mei Ling Tan"),
    ("demo-emp1", "Arjun Nair"),
    ("demo-emp2", "Siti Aminah"),
    ("demo-emp3", "Wei Jie Lim"),
]
ENTITLEMENTS = {"ANNUAL": 18, "SICK": 14, "HOSPITALISATION": 60, "COMPASSIONATE": 3, "UNPAID": 30}
REISSUED = ("demo-emp1", "demo-emp2")  # payroll corrects these two in version 2


def pdf(*lines: str) -> bytes:
    """One A4 page of Helvetica text."""
    shown = " ".join(
        "(" + line.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)") + ") '"
        for line in lines
    )
    text = f"BT /F1 12 Tf 72 770 Td 18 TL {shown} ET"
    objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] "
        "/Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        f"<< /Length {len(text)} >>\nstream\n{text}\nendstream",
    ]
    out = bytearray(b"%PDF-1.4\n")
    offsets = []
    for number, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += f"{number} 0 obj\n{body}\nendobj\n".encode("ascii")
    xref = len(out)
    out += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode("ascii")
    out += "".join(f"{offset:010d} 00000 n \n" for offset in offsets).encode("ascii")
    out += f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\n".encode("ascii")
    out += f"startxref\n{xref}\n%%EOF\n".encode("ascii")
    return bytes(out)


def payslips(period: str, version: int) -> dict[str, bytes]:
    return {
        f"{pid}.pdf": pdf(
            "SYNTHETIC PAYSLIP - NOT A REAL DOCUMENT",
            f"Employee: {pid} ({name})",
            f"Period: {period}",
            f"Version: {2 if version == 2 and pid in REISSUED else 1}",
            "Test file for the Teamstead acceptance walkthrough. No real pay data.",
        )
        for pid, name in PEOPLE
    }


def write_zip(path: Path, files: dict[str, bytes]) -> None:
    with zipfile.ZipFile(path, "w") as archive:
        for name, data in files.items():
            info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
            info.external_attr = 0o644 << 16  # readable when someone unzips a sample
            archive.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED)


def write_csv(path: Path, header: list[str], rows: list[list[str]]) -> None:
    with path.open("w", newline="", encoding="utf-8") as f:
        csv.writer(f, lineterminator="\n").writerows([header, *rows])


def digests(files: dict[str, bytes]) -> dict[str, str]:
    return {name.removesuffix(".pdf"): hashlib.sha256(data).hexdigest() for name, data in files.items()}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("out", type=Path)
    parser.add_argument("--year", type=int, required=True, help="balance year of every leave date")
    parser.add_argument("--period", required=True, help="payslip period, YYYY-MM")
    parser.add_argument("--start", type=dt.date.fromisoformat, help="first leave date (rounded up to a Monday)")
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]{4}-(0[1-9]|1[0-2])", args.period):
        parser.error("--period must be YYYY-MM")

    monday = args.start or max(dt.date.today() + dt.timedelta(days=7), dt.date(args.year, 1, 1))
    monday += dt.timedelta(days=-monday.weekday() % 7)
    days = [monday + dt.timedelta(days=n) for n in (0, 1, 2, 3, 4, 7)]
    if {d.year for d in days} != {args.year}:
        sys.exit(f"Leave dates from {days[0]} to {days[-1]} leave {args.year}: pass --start or another --year.")

    args.out.mkdir(parents=True, exist_ok=False)
    balances = [
        [pid, code, str(args.year), str(entitled), "2" if (pid, code) == ("demo-emp1", "ANNUAL") else ""]
        for pid, _ in PEOPLE
        for code, entitled in ENTITLEMENTS.items()
    ]
    header = ["employee_id", "leave_type", "year", "entitled_days", "used_days"]
    # HR admins cannot set their own balance, so HR2 imports HR1's rows.
    own = [row for row in balances if row[0] == "demo-hr1"]
    balances = [row for row in balances if row[0] != "demo-hr1"]
    write_csv(args.out / "balances.csv", header, balances)
    write_csv(args.out / "balances-hr1.csv", header, own)
    broken = [row[:] for row in balances]
    broken[2][0] = "demo-unknown"  # physical line 4
    write_csv(args.out / "balances-error.csv", header, broken)

    v1, v2 = payslips(args.period, 1), payslips(args.period, 2)
    swapped = dict(v2)
    a, b = (f"{pid}.pdf" for pid in REISSUED)
    swapped[a], swapped[b] = v2[b], v2[a]
    for name, files in [("payslips-v1.zip", v1), ("payslips-v2.zip", v2), ("payslips-v2-swapped.zip", swapped)]:
        write_zip(args.out / name, files)
    for name, files in [("roster-v1.csv", v1), ("roster-v2.csv", v2)]:
        rows = [[pid, args.period, sha] for pid, sha in digests(files).items()]
        write_csv(args.out / name, ["employee_id", "period_id", "sha256"], rows)

    (args.out / "medical-certificate.pdf").write_bytes(
        pdf("SYNTHETIC MEDICAL CERTIFICATE - NOT A REAL DOCUMENT", "Patient: demo-emp2", f"Date: {days[1]}")
    )
    labels = ["", "", "", "  add as the holiday 'Walkthrough Day'", "", ""]
    sheet = [f"D{n} {d} {d:%A}{label}" for n, (d, label) in enumerate(zip(days, labels), 1)]
    sheet += [f"Balance year {args.year}", f"Payslip period {args.period}", f"Pay date {args.period}-25"]
    (args.out / "dates.txt").write_text("\n".join(sheet) + "\n", encoding="utf-8")

    # The kit's own check, read back from disk: each ZIP against roster v2 differs in exactly
    # the expected rows, and v1 and v2 each match their own roster.
    for zip_name, roster_name, mismatched in [
        ("payslips-v1.zip", "roster-v1.csv", set()),
        ("payslips-v2.zip", "roster-v2.csv", set()),
        ("payslips-v1.zip", "roster-v2.csv", set(REISSUED)),
        ("payslips-v2-swapped.zip", "roster-v2.csv", set(REISSUED)),
    ]:
        with zipfile.ZipFile(args.out / zip_name) as archive:
            found = digests({name: archive.read(name) for name in archive.namelist()})
        with (args.out / roster_name).open(encoding="utf-8") as f:
            roster = {row["employee_id"]: row["sha256"] for row in csv.DictReader(f)}
        assert found.keys() == roster.keys(), zip_name
        assert {pid for pid in found if found[pid] != roster[pid]} == mismatched, (zip_name, roster_name)
    print("\n".join(sheet))
    print(f"Wrote {len(list(args.out.iterdir()))} files to {args.out}")


if __name__ == "__main__":
    main()
