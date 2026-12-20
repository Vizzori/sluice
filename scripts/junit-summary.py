#!/usr/bin/env python3
"""Print a Markdown summary of a JUnit report: totals, and each failed scenario's first failure."""
import sys
import xml.etree.ElementTree as ET

path = sys.argv[1]
try:
    root = ET.parse(path).getroot()
except (OSError, ET.ParseError) as e:
    print(f"No acceptance report ({e}).")
    sys.exit(0)
cases = root.iter("testcase")
total = failed = 0
rows = []
for case in cases:
    total += 1
    failure = case.find("failure")
    if failure is None:
        failure = case.find("error")
    if failure is not None:
        failed += 1
        text = (failure.get("message") or failure.text or "").strip().splitlines()
        rows.append((case.get("name", "?"), text[0][:200] if text else ""))
print(f"### Acceptance: {total - failed} of {total} scenarios pass\n")
if rows:
    print("| Scenario | First failure |\n|---|---|")
    for name, msg in rows:
        print(f"| {name} | {msg.replace('|', '/')} |")
