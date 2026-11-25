#!/usr/bin/env python3
"""Summarize the Stemma service logs (serve, watch, tray). Standard library only.

    python3 tools/check_logs.py                  recent ERROR/WARN, grouped and counted, plus crash loops
    python3 tools/check_logs.py --around 19:45   every line near a time (HH:MM, or a date/time prefix like 2026-11-11T19:4)
    python3 tools/check_logs.py --lines 2000     look further back (default 400 lines per log)
    python3 tools/check_logs.py --json           the same findings as JSON
    python3 tools/check_logs.py --log-dir DIR    read logs from DIR instead of the platform default

Read-only: it never restarts anything. Exit status is 1 when it found an ERROR, a panic or a crash loop,
so a script can use it; WARNs alone exit 0. Line format: src/logging.rs.
"""
import argparse
import collections
import datetime as dt
import json
import os
import re
import shutil
import subprocess
import sys

SERVICES = ("serve", "watch", "tray")
LINE = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)([+-]\d\d:\d\d|Z) (ERROR|WARN|INFO|DEBUG) \[([\w.-]+)\] (.*)$")
PANIC = re.compile(r"panic|panicked", re.I)
STORE_MAC = "/Volumes/Stemma/stemma"
LOOP_WINDOW_MIN = 10
LOOP_STARTS = 5  # a redeploy or two in ten minutes is normal; launchd and the supervisor restart faster than this



def launchd_running(row):
    """A `launchctl list` row is PID, last exit status, label. A service with a PID is running;
    its last exit status is that of the copy before it (-15 after every redeploy, which stops
    it with SIGTERM), not a crash. A crash shows as no PID, or as a crash loop in its log.

    >>> launchd_running("87804\t-15\tapp.stemma.serve")
    True
    >>> launchd_running("87804\t0\tapp.stemma.serve")
    True
    >>> launchd_running("-\t1\tapp.stemma.serve")
    False
    >>> launchd_running("-\t0\tapp.stemma.watch")
    False
    """
    return row.split()[0] != "-"

def default_log_dir():
    if sys.platform == "win32":
        return os.path.join(os.environ.get("LOCALAPPDATA", ""), "stemma", "logs")
    return os.path.expanduser("~/Library/Logs")


def rotated(path):
    return path + (".old" if sys.platform == "win32" else ".1")


def tail(path, n):
    """Last n lines of a text file, reading from the end in blocks (logs can be 10 MB)."""
    try:
        with open(path, "rb") as f:
            f.seek(0, os.SEEK_END)
            size = f.tell()
            block, data = 65536, b""
            while size > 0 and data.count(b"\n") <= n:
                step = min(block, size)
                size -= step
                f.seek(size)
                data = f.read(step) + data
            lines = data.decode("utf-8", "replace").splitlines()
            return lines[-n:]
    except OSError:
        return None


def shape(msg):
    """A message with its numbers, ids and quoted paths blanked, so repeats group together."""
    msg = re.sub(r"`[^`]*`", "`_`", msg)
    msg = re.sub(r"\b[0-9a-f]{12,}\b", "<id>", msg)
    msg = re.sub(r"\d+", "N", msg)
    return msg[:160]


def service_state():
    out = {}
    if sys.platform == "win32":
        exe = shutil.which("stemma") or os.path.expandvars(r"%LOCALAPPDATA%\Programs\stemma\stemma.exe")
        try:
            r = subprocess.run([exe, "service", "status"], capture_output=True, text=True, timeout=20)
            out["service status"] = (r.stdout or r.stderr).strip().splitlines()[:12]
        except (OSError, subprocess.SubprocessError) as e:
            out["service status"] = [f"could not run `stemma service status`: {e}"]
    elif sys.platform == "darwin":
        try:
            r = subprocess.run(["launchctl", "list"], capture_output=True, text=True, timeout=20)
            rows = [ln for ln in r.stdout.splitlines() if "app.stemma" in ln]
            out["launchctl"] = rows or ["no app.stemma services loaded"]
            out["not running"] = [ln for ln in rows if not launchd_running(ln)]
        except (OSError, subprocess.SubprocessError) as e:
            out["launchctl"] = [f"could not run launchctl: {e}"]
        out["store present"] = os.path.isdir(STORE_MAC)
    return out


def matches_around(line, around):
    if re.fullmatch(r"\d\d?:\d\d", around):
        h, m = around.split(":")
        return f"T{int(h):02d}:{m}" in line[:20] or f"T{int(h):02d}:{int(m) + 1:02d}" in line[:20]
    return line.startswith(around)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--lines", type=int, default=400)
    ap.add_argument("--around", help="show every line near this time instead of the summary")
    ap.add_argument("--log-dir", default=default_log_dir())
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--no-state", action="store_true", help="skip the service state lookup")
    args = ap.parse_args()
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")  # log lines hold "→"; the Windows console is cp1252

    state = {} if args.no_state else service_state()
    report = {"log_dir": args.log_dir, "state": state, "logs": {}, "problems": []}
    legacy_total = 0

    for svc in SERVICES:
        path = os.path.join(args.log_dir, f"stemma-{svc}.log")
        lines = tail(path, args.lines)
        if lines is None:
            report["logs"][svc] = {"missing": path}
            continue
        entry = {"path": path, "lines": len(lines), "has_rotated": os.path.exists(rotated(path))}
        if args.around:
            entry["around"] = [ln for ln in lines if matches_around(ln, args.around)]
            if not entry["around"] and entry["has_rotated"]:
                older = tail(rotated(path), args.lines * 5) or []
                entry["around"] = [ln for ln in older if matches_around(ln, args.around)]
            report["logs"][svc] = entry
            continue

        groups = collections.OrderedDict()
        starts = []
        legacy = 0
        first = last = None
        for ln in lines:
            m = LINE.match(ln)
            if not m:
                legacy += 1
                if PANIC.search(ln):
                    g = groups.setdefault(("PANIC", "?", shape(ln)), {"count": 0, "first": "", "last": "", "sample": ln})
                    g["count"] += 1
                continue
            ts, off, level, comp, msg = m.groups()
            first = first or ts
            last = ts
            if comp == "serve" and "listening on" in msg:
                starts.append(ts)
            if level in ("ERROR", "WARN") or PANIC.search(msg):
                key = ("PANIC" if PANIC.search(msg) else level, comp, shape(msg))
                g = groups.setdefault(key, {"count": 0, "first": ts, "last": ts, "sample": ln})
                g["count"] += 1
                g["last"] = ts
        legacy_total += legacy
        entry.update(range=[first, last], old_format_lines=legacy)
        entry["groups"] = [
            {"level": k[0], "component": k[1], "count": v["count"], "first": v["first"], "last": v["last"], "sample": v["sample"]}
            for k, v in sorted(groups.items(), key=lambda kv: (kv[0][0] not in ("PANIC", "ERROR"), -kv[1]["count"]))
        ]
        # Crash loop: LOOP_STARTS or more starts inside LOOP_WINDOW_MIN minutes.
        times = [dt.datetime.fromisoformat(t) for t in starts]
        for i in range(len(times) - LOOP_STARTS + 1):
            if times[i + LOOP_STARTS - 1] - times[i] <= dt.timedelta(minutes=LOOP_WINDOW_MIN):
                entry["crash_loop"] = f"{len(times)} starts in this window; {LOOP_STARTS} within {LOOP_WINDOW_MIN} min from {starts[i]}"
                report["problems"].append(f"{svc}: crash loop ({entry['crash_loop']})")
                break
        for g in entry["groups"]:
            if g["level"] in ("PANIC", "ERROR"):
                report["problems"].append(f"{svc}: {g['level']} [{g['component']}] x{g['count']}: {g['sample'][:140]}")
        # 429 spike: someone guessing passwords.
        n429 = sum(1 for ln in lines if "→ 429" in ln or "-> 429" in ln)
        if n429 >= 10:
            entry["http_429"] = n429
        report["logs"][svc] = entry

    report["old_format_lines"] = legacy_total
    if args.json:
        json.dump(report, sys.stdout, indent=2)
        print()
    else:
        print_text(report, args)
    return 1 if report["problems"] else 0


def print_text(report, args):
    print(f"log dir: {report['log_dir']}")
    for k, v in report["state"].items():
        if isinstance(v, list) and not v:
            print(f"{k}: none")
        elif isinstance(v, list):
            print(f"{k}:")
            for row in v:
                print(f"  {row}")
        else:
            print(f"{k}: {v}")
    for svc, e in report["logs"].items():
        print(f"\n== {svc} ==")
        if "missing" in e:
            print(f"  no log at {e['missing']}")
            continue
        if args.around:
            if not e["around"]:
                print(f"  nothing near {args.around} in the last {args.lines} lines" + (" or the rotated log" if e["has_rotated"] else ""))
            for ln in e["around"]:
                print(f"  {ln}")
            continue
        rng = e["range"]
        span = f"{rng[0]} to {rng[1]}" if rng[0] else "no timestamped lines"
        print(f"  {e['lines']} lines checked, {span}" + ("; older log rotated alongside" if e["has_rotated"] else ""))
        if e["old_format_lines"]:
            print(f"  {e['old_format_lines']} lines in the older no-timestamp format")
        if e.get("crash_loop"):
            print(f"  CRASH LOOP: {e['crash_loop']}")
        if e.get("http_429"):
            print(f"  {e['http_429']} responses of 429: someone may be guessing passwords")
        if not e["groups"]:
            print("  no ERROR, WARN or panic lines")
        for g in e["groups"]:
            when = g["first"] if g["first"] == g["last"] else f"{g['first']} .. {g['last']}"
            print(f"  {g['level']:<5} [{g['component']}] x{g['count']}  {when}")
            print(f"        {g['sample'][:200]}")
    print()
    if report["problems"]:
        print(f"PROBLEMS ({len(report['problems'])}):")
        for p in report["problems"]:
            print(f"  - {p}")
    elif not args.around:
        print("clean: no ERROR, panic or crash loop in the lines checked (WARNs above, if any, are degraded not failed).")


if __name__ == "__main__":
    sys.exit(main())
