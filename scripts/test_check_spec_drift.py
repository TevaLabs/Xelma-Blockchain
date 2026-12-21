#!/usr/bin/env python3
"""Tests for the ``--error-codes`` mode of check_spec_drift.py (Issue #1003).

Run with: python3 -m unittest scripts/test_check_spec_drift.py
"""
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import check_spec_drift as drift  # noqa: E402

ERRORS_RS = """pub enum ContractError {
    AlreadyInitialized = 1,
    AdminNotSet = 2,
    /// a doc comment
    InvalidBetAmount = 6,
}
"""

GOOD_TABLE = """| Code | Hex | Variant | Meaning |
|---:|---|---|---|
| 1 | `0x01` | `AlreadyInitialized` | Already initialized |
| 2 | `0x02` | `AdminNotSet` | Admin not set |
| 6 | `0x06` | `InvalidBetAmount` | Bad bet |
"""


def spec(table):
    return (
        "# Spec\n\n## Error Codes\n\n"
        + drift.ERROR_TABLE_START + "\n" + table + drift.ERROR_TABLE_END + "\n"
    )


class ErrorCodeDriftTest(unittest.TestCase):
    def check(self, spec_text, errors_text=ERRORS_RS):
        with tempfile.TemporaryDirectory() as tmp:
            errors_path = os.path.join(tmp, "errors.rs")
            spec_path = os.path.join(tmp, "PROTOCOL_SPEC.md")
            with open(errors_path, "w", encoding="utf-8") as f:
                f.write(errors_text)
            with open(spec_path, "w", encoding="utf-8") as f:
                f.write(spec_text)
            return drift.error_code_drift(errors_path, spec_path)

    def test_matching_table_passes(self):
        self.assertEqual(self.check(spec(GOOD_TABLE)), [])

    def test_missing_variant_fails(self):
        table = GOOD_TABLE.replace("| 6 | `0x06` | `InvalidBetAmount` | Bad bet |\n", "")
        self.assertIn("InvalidBetAmount = 6 is missing from the spec", self.check(spec(table)))

    def test_new_enum_variant_fails(self):
        errors = ERRORS_RS.replace("}", "    NewError = 7,\n}")
        self.assertIn("NewError = 7 is missing from the spec", self.check(spec(GOOD_TABLE), errors))

    def test_renumbered_code_fails(self):
        table = GOOD_TABLE.replace("| 6 | `0x06` |", "| 5 | `0x05` |")
        problems = self.check(spec(table))
        self.assertIn("InvalidBetAmount = 5 is in the spec but not in errors.rs", problems)
        self.assertIn("InvalidBetAmount = 6 is missing from the spec", problems)

    def test_renamed_variant_fails(self):
        table = GOOD_TABLE.replace("`AdminNotSet`", "`AdminMissing`")
        self.assertIn(
            "Code 2 is AdminNotSet in errors.rs but AdminMissing in the spec",
            self.check(spec(table)),
        )

    def test_wrong_hex_fails(self):
        table = GOOD_TABLE.replace("`0x06`", "`0x07`")
        self.assertIn(
            "InvalidBetAmount: hex 0x07 does not match code 6", self.check(spec(table))
        )

    def test_duplicate_and_unsorted_rows_fail(self):
        table = GOOD_TABLE + "| 1 | `0x01` | `AlreadyInitialized` | Again |\n"
        problems = self.check(spec(table))
        self.assertIn("Code 1 is listed more than once", problems)
        self.assertIn("Spec error table is not sorted by code", problems)

    def test_missing_markers_fail(self):
        problems = self.check("# Spec\n\n" + GOOD_TABLE)
        self.assertEqual(len(problems), 1)
        self.assertIn("Error code table not found", problems[0])

    def test_repository_table_matches(self):
        self.assertEqual(drift.error_code_drift(drift.ERRORS_RS, drift.SPEC_MD), [])


if __name__ == "__main__":
    unittest.main()
