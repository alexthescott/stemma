#!/usr/bin/env python3
"""Stemma size report: bytes on disk and lines of source. Read-only.

Usage: python3 .claude/skills/size/size.py [--top N] [--json]
         [--check]            exit 1 if any ceiling in size_budget.json is passed
         [--save FILE]        write the metrics as JSON (for later --baseline)
         [--baseline FILE]    print deltas against a saved run
"""
import json, os, subprocess, sys
from collections import defaultdict

top = 15
if "--top" in sys.argv:
    top = int(sys.argv[sys.argv.index("--top") + 1])
as_json = "--json" in sys.argv
check = "--check" in sys.argv
def opt(name):
    return sys.argv[sys.argv.index(name) + 1] if name in sys.argv else None
save_to, baseline = opt("--save"), opt("--baseline")
here = os.path.dirname(os.path.abspath(__file__))

root = subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip()
os.chdir(root)

def human(n):
    for u in ("B", "KB", "MB", "GB"):
        if n < 1024 or u == "GB":
            return f"{n:.0f} {u}" if u == "B" else f"{n:.1f} {u}"
        n /= 1024

def du(path):
    if not os.path.exists(path):
        return None
    total = 0
    for d, _, fs in os.walk(path):
        for f in fs:
            try:
                total += os.lstat(os.path.join(d, f)).st_size
            except OSError:
                pass
    return total

tracked = subprocess.check_output(["git", "ls-files", "-z"], text=True).split("\0")
tracked = [f for f in tracked if f and os.path.isfile(f)]
sizes = {f: os.path.getsize(f) for f in tracked}

# ---- disk ----
disk = {
    "tracked files (working tree)": sum(sizes.values()),
    ".git": du(".git"),
    "target/ (build output, untracked)": du("target"),
    "node_modules/ (untracked)": du("node_modules"),
    "docs/screenshots": du("docs/screenshots"),
}
by_ext = defaultdict(lambda: [0, 0])
for f, s in sizes.items():
    e = os.path.splitext(f)[1] or "(none)"
    by_ext[e][0] += 1
    by_ext[e][1] += s
big_files = sorted(sizes.items(), key=lambda kv: -kv[1])[:top]

# ---- source lines ----
def lines(f):
    try:
        with open(f, "rb") as fh:
            return sum(1 for _ in fh)
    except OSError:
        return 0

def is_generated(f):
    return f.startswith("src/web/assets/") and f.endswith(".js")

def is_test(f):
    return f.startswith("tests/") or f.startswith("tools/ui/") or f.endswith("_tests.rs") or f.endswith("/tests.rs")

rust = [f for f in tracked if f.endswith(".rs")]
ts = [f for f in tracked if f.endswith(".ts") and not f.endswith(".d.ts")]
gen = [f for f in tracked if is_generated(f)]
tools = [f for f in tracked if f.startswith("tools/") and f.endswith((".mjs", ".js", ".py", ".sh"))]
docs = [f for f in tracked if f.endswith(".md")]

def area(f):
    parts = f.split("/")
    if parts[0] == "src":
        if len(parts) == 2:
            return "src/" + parts[1]          # file at src root
        return "src/" + parts[1]
    return parts[0]

per_area = defaultdict(lambda: [0, 0])  # files, lines (Rust only)
for f in rust:
    a = area(f)
    per_area[a][0] += 1
    per_area[a][1] += lines(f)

# inline test modules: lines from `#[cfg(test)]` to EOF (convention: tests last)
inline_test = 0
for f in rust:
    if is_test(f):
        continue
    with open(f, errors="replace") as fh:
        ls = fh.readlines()
    for i, l in enumerate(ls):
        if l.strip() == "#[cfg(test)]":
            inline_test += len(ls) - i
            break

rust_lines = {f: lines(f) for f in rust}
rust_total = sum(rust_lines.values())
rust_tests_files = sum(n for f, n in rust_lines.items() if is_test(f))
ts_lines = {f: lines(f) for f in ts}
big_src = sorted(
    [(f, n) for f, n in {**rust_lines, **ts_lines}.items()], key=lambda kv: -kv[1]
)[:top]

summary = {
    "rust_files": len(rust), "rust_lines": rust_total,
    "rust_lines_in_tests_dirs": rust_tests_files,
    "rust_lines_in_inline_test_modules": inline_test,
    "rust_production_lines": rust_total - rust_tests_files - inline_test,
    "ts_files": len(ts), "ts_lines": sum(ts_lines.values()),
    "generated_js_files": len(gen), "generated_js_lines": sum(lines(f) for f in gen),
    "tools_files": len(tools), "tools_lines": sum(lines(f) for f in tools),
    "markdown_files": len(docs), "markdown_lines": sum(lines(f) for f in docs),
}

def report():
    print("== on disk ==")
    for k, v in disk.items():
        print(f"  {k:<38} {human(v) if v is not None else '-'}")
    print(f"\n== tracked bytes by extension (top {top}) ==")
    for e, (n, s) in sorted(by_ext.items(), key=lambda kv: -kv[1][1])[:top]:
        print(f"  {e:<10} {n:>5} files  {human(s):>10}")
    print(f"\n== largest tracked files (top {top}) ==")
    for f, s in big_files:
        print(f"  {human(s):>10}  {f}")

    print("\n== source lines ==")
    for k, v in summary.items():
        print(f"  {k:<36} {v:>9,}")
    print("\n== Rust lines by area ==")
    for a, (n, l) in sorted(per_area.items(), key=lambda kv: -kv[1][1]):
        print(f"  {a:<18} {n:>4} files {l:>8,} lines")
    print(f"\n== longest source files (Rust + TS, top {top}) ==")
    for f, n in big_src:
        print(f"  {n:>7,}  {f}")


prod_files = {f: n for f, n in rust_lines.items() if not is_test(f)}
metrics = {
    "tracked_bytes": disk["tracked files (working tree)"],
    "git_bytes": disk[".git"] or 0,
    "screenshots_bytes": disk["docs/screenshots"] or 0,
    "largest_tracked_file_bytes": big_files[0][1] if big_files else 0,
    "rust_production_lines": summary["rust_production_lines"],
    "rust_test_lines": summary["rust_lines"] - summary["rust_production_lines"],
    "longest_production_rust_file_lines": max(prod_files.values(), default=0),
    "ts_lines": summary["ts_lines"],
    "ts_files": summary["ts_files"],
    "generated_js_files": summary["generated_js_files"],
}
# ts files without a generated twin (a forgotten `npm run build`)
missing_js = sorted(
    f for f in ts
    if f.startswith("src/web/ts/")
    and f"src/web/assets/{os.path.basename(f)[:-3]}.js" not in set(gen)
)
metrics["ts_without_generated_js"] = len(missing_js)

if save_to:
    with open(save_to, "w") as fh:
        json.dump(metrics, fh, indent=2)

if as_json:
    print(json.dumps({"disk": disk, "summary": summary, "metrics": metrics,
                      "areas": per_area, "biggest_files": big_files,
                      "biggest_sources": big_src}, indent=2))
elif not check:
    report()

if baseline:
    with open(baseline) as fh:
        old = json.load(fh)
    print("\n== change since baseline ==")
    for k, v in metrics.items():
        d = v - old.get(k, 0)
        if d:
            print(f"  {k:<36} {old.get(k, 0):>12,} -> {v:>12,}  ({d:+,})")

if check:
    with open(os.path.join(here, "size_budget.json")) as fh:
        budget = json.load(fh)
    bad = []
    for k, ceiling in budget["ceilings"].items():
        if metrics[k] > ceiling:
            bad.append(f"{k}: {metrics[k]:,} > ceiling {ceiling:,}")
    for f, s_ in sizes.items():
        if s_ > budget["max_tracked_file_bytes"] and f not in budget["allow_large"]:
            bad.append(f"{f}: {human(s_)} > {human(budget['max_tracked_file_bytes'])}")
    for f, n in prod_files.items():
        if n > budget["max_production_file_lines"] and f not in budget["allow_long"]:
            bad.append(f"{f}: {n:,} lines > {budget['max_production_file_lines']:,}")
    if metrics["ts_without_generated_js"]:
        bad.append("ts with no generated js (run `npm run build`): " + ", ".join(missing_js))
    if bad:
        print("size check FAILED:")
        for b in bad:
            print("  " + b)
        sys.exit(1)
    print("size check ok")
