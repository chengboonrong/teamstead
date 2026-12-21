"""The drift approval file allows multiple decisions for one recorded case."""

import runpy
import unittest
from pathlib import Path
from unittest.mock import patch

approvals = runpy.run_path(str(Path(__file__).parents[1] / "rust/check-drift.py"))["approvals"]


class DriftApprovals(unittest.TestCase):
    def test_multiple_decisions_on_one_case(self):
        with patch.object(Path, "read_text", return_value=". example ADR-121,ADR-125"):
            self.assertEqual(approvals("."), {"example": "ADR-121,ADR-125"})

    def test_invalid_decision_lists(self):
        for value in ("ADR-121,125", "ADR-121,", "ADR-121,,ADR-125", "ADR-121,ADR-125,ADR-121"):
            line = f". example {value}"
            with self.subTest(value=value), patch.object(Path, "read_text", return_value=line):
                with self.assertRaises(SystemExit) as error:
                    approvals(".")
                self.assertEqual(str(error.exception), f"Invalid drift approval: {line}")

    def test_duplicate_case_lines(self):
        with patch.object(Path, "read_text", return_value=". example ADR-121\n. example ADR-125"):
            with self.assertRaisesRegex(SystemExit, "Duplicate drift approval"):
                approvals(".")
