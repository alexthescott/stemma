#!/usr/bin/env python3
"""Fails when a performance number goes over its budget (tools/perf_budget.json).

Usage: python3 tools/perf_check.py [--stemma PATH] [--keep OUT.json] [--from RESULT.json]

Runs tools/perf_baseline.py at the budget's size on a throwaway store and a spare port (never the
live store or port 9000), then compares each number with its ceiling (or floor, for counts that
must stay high, like how many assets the browser may cache for good). Prints one line per number
and exits 1 if any is out. --from checks an existing result instead of measuring.
"""
import argparse
import json
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))


def lookup(result, dotted):
    node = result
    for part in dotted.split("."):
        if not isinstance(node, dict) or part not in node:
            return None
        node = node[part]
    return node


def judge(result, budget):
    """One (ok, line) per budgeted number. A number the run did not report is a failure."""
    rows = []
    for kind, limits in (("max", budget.get("max", {})), ("min", budget.get("min", {}))):
        for name, limit in limits.items():
            value = lookup(result, name)
            if value is None:
                rows.append((False, f"FAIL  {name:<36} missing from the measurement"))
                continue
            ok = value <= limit if kind == "max" else value >= limit
            sign = "<=" if kind == "max" else ">="
            rows.append((ok, f"{'ok  ' if ok else 'FAIL'}  {name:<36} {value:>9} {sign} {limit}"))
    return rows


def measure(budget, stemma):
    out = os.path.join(tempfile.mkdtemp(prefix="stemma-perfcheck-"), "result.json")
    cmd = [
        sys.executable, os.path.join(HERE, "perf_baseline.py"), out,
        "--versions", str(budget["config"]["versions"]),
        "--files", str(budget["config"]["files"]),
    ]
    if stemma:
        cmd += ["--stemma", stemma]
    done = subprocess.run(cmd, capture_output=True, text=True)
    if done.returncode != 0:
        sys.exit(f"the measurement failed:\n{done.stdout[-2000:]}\n{done.stderr[-2000:]}")
    return out


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--stemma", help="measure this binary instead of building release")
    parser.add_argument("--keep", help="also save the measurement here")
    parser.add_argument("--from", dest="existing", help="check this result file; measure nothing")
    args = parser.parse_args()
    with open(os.path.join(HERE, "perf_budget.json"), encoding="utf-8") as f:
        budget = json.load(f)
    path = args.existing or measure(budget, args.stemma)
    with open(path, encoding="utf-8") as f:
        result = json.load(f)
    if args.keep and not args.existing:
        with open(args.keep, "w", encoding="utf-8") as f:
            json.dump(result, f, indent=2)
    rows = judge(result, budget)
    for _, line in rows:
        print(line)
    bad = sum(1 for ok, _ in rows if not ok)
    print(f"\n{len(rows) - bad} within budget, {bad} over")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
