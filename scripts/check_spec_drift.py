#!/usr/bin/env python3
"""Protocol Specification Drift Checker

Ensures that all public contract entrypoints (pub fn) and error identifiers
defined in the Rust sources are present in PROTOCOL_SPEC.md wrapped in backticks.
The script exits with status 1 if any token is missing, printing a clear list.

Run with ``--error-codes`` to check only the error code table in
PROTOCOL_SPEC.md (between the ``error-codes:start`` / ``error-codes:end``
markers) against ``ContractError`` in errors.rs. That check is exact: every
variant must appear once with the right decimal code, hex code and name,
in ascending code order, and the table may list nothing else. CI runs it.
"""
import re, sys, os

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
CONTRACT_RS = os.path.join(ROOT, "contracts", "src", "contract.rs")
ERRORS_RS = os.path.join(ROOT, "contracts", "src", "errors.rs")
SPEC_MD = os.path.join(ROOT, "PROTOCOL_SPEC.md")

def extract_functions(path):
    with open(path, "r", encoding="utf-8") as f:
        content = f.read()
    # capture public function names
    return set(re.findall(r"pub\s+fn\s+([a-zA-Z0-9_]+)", content))

def extract_error_ids(path):
    ids = set()
    with open(path, "r", encoding="utf-8") as f:
        for line in f:
            m = re.search(r"^\s*([A-Za-z0-9_]+)\s*=\s*(\d+),", line)
            if m:
                ident = m.group(1)
                num = int(m.group(2))
                ids.add(ident)
                ids.add(str(num))
                ids.add(f"0x{num:02x}")
    return ids

def extract_backticked_tokens(path):
    with open(path, "r", encoding="utf-8") as f:
        text = f.read()
    return set(re.findall(r"`([^`]+)`", text))

ERROR_TABLE_START = "<!-- error-codes:start -->"
ERROR_TABLE_END = "<!-- error-codes:end -->"
ERROR_ROW_RE = re.compile(
    r"^\|\s*(\d+)\s*\|\s*`0x([0-9a-fA-F]+)`\s*\|\s*`([A-Za-z0-9_]+)`\s*\|"
)


def parse_error_enum(path):
    """Returns [(code, name)] for every ``Name = N,`` line in errors.rs."""
    variants = []
    with open(path, "r", encoding="utf-8") as f:
        for line in f:
            m = re.match(r"^\s*([A-Za-z0-9_]+)\s*=\s*(\d+),", line)
            if m:
                variants.append((int(m.group(2)), m.group(1)))
    return variants


def parse_spec_error_table(path):
    """Returns [(code, hex_value, name)] from the marked table, or None."""
    with open(path, "r", encoding="utf-8") as f:
        text = f.read()
    start = text.find(ERROR_TABLE_START)
    end = text.find(ERROR_TABLE_END, start + 1)
    if start == -1 or end == -1:
        return None
    rows = []
    for line in text[start:end].splitlines():
        m = ERROR_ROW_RE.match(line.strip())
        if m:
            rows.append((int(m.group(1)), int(m.group(2), 16), m.group(3)))
    return rows


def error_code_drift(errors_rs, spec_md):
    """Lists every way the spec's error table differs from errors.rs."""
    variants = parse_error_enum(errors_rs)
    rows = parse_spec_error_table(spec_md)
    if not variants:
        return [f"No ContractError variants found in {errors_rs}"]
    if rows is None:
        return [
            f"Error code table not found in {spec_md} "
            f"(expected {ERROR_TABLE_START} ... {ERROR_TABLE_END})"
        ]
    if not rows:
        return ["Error code table in the spec has no rows"]

    problems = []
    by_code = {code: name for code, name in variants}
    seen = {}
    for code, hex_value, name in rows:
        if hex_value != code:
            problems.append(f"{name}: hex 0x{hex_value:02x} does not match code {code}")
        if code in seen:
            problems.append(f"Code {code} is listed more than once")
        seen[code] = name
        if code not in by_code:
            problems.append(f"{name} = {code} is in the spec but not in errors.rs")
        elif by_code[code] != name:
            problems.append(
                f"Code {code} is {by_code[code]} in errors.rs but {name} in the spec"
            )
    for code, name in variants:
        if code not in seen:
            problems.append(f"{name} = {code} is missing from the spec")
    codes = [code for code, _, _ in rows]
    if codes != sorted(codes):
        problems.append("Spec error table is not sorted by code")
    return problems


def check_error_codes(errors_rs=ERRORS_RS, spec_md=SPEC_MD):
    problems = error_code_drift(errors_rs, spec_md)
    if problems:
        print("PROTOCOL_SPEC.md error code table drifted from contracts/src/errors.rs:")
        for p in problems:
            print(f"- {p}")
        print("Update the table between the error-codes markers in PROTOCOL_SPEC.md.")
        return 1
    print("PROTOCOL_SPEC.md error code table matches contracts/src/errors.rs.")
    return 0


def main():
    if "--error-codes" in sys.argv[1:]:
        sys.exit(check_error_codes())
    funcs = extract_functions(CONTRACT_RS)
    errors = extract_error_ids(ERRORS_RS)
    spec_tokens = extract_backticked_tokens(SPEC_MD)
    missing = []
    for token in sorted(funcs | errors):
        if token not in spec_tokens:
            missing.append(token)
    if missing:
        print("Protocol spec drift detected. Missing documentation for the following tokens:")
        for t in missing:
            print(f"- `{t}`")
        sys.exit(1)
    else:
        print("All contract functions and error identifiers are documented in PROTOCOL_SPEC.md.")
        sys.exit(0)

if __name__ == "__main__":
    main()
