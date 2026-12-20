#!/usr/bin/env python3
"""Rebuild the release binary, install it, restart the Stemma services that exist here, and verify.
Standard library only; runs on macOS (launchd) and Windows (Task Scheduler).

    python3 tools/redeploy.py             build, install, restart, verify, print a report
    python3 tools/redeploy.py --dry-run   detect the mode and say what it would do; change nothing
    python3 tools/redeploy.py --json      the report as JSON

It never starts `stemma serve` by hand, never creates a store, never edits a plist or a config, and
never commits or pushes. Exit status 0 only when the build, install, restart and HTTP check all passed.
"""
import argparse
import json
import os
import plistlib
import re
import shutil
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
IS_WIN = sys.platform == "win32"
SERVICES = ("serve", "watch", "tray")
HEALTHY = {200, 302, 401}  # 401 is the login wall in sync-only mode
STORE_MAC = "/Volumes/Stemma/stemma"
BUILD_FAIL_SMART_APP = "os error 4551"


def run(cmd, timeout=900, **kw):
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, cwd=kw.pop("cwd", ROOT), **kw)
    return r.returncode, (r.stdout + r.stderr)


def http_code(url):
    import urllib.request
    import urllib.error

    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *a, **k):
            return None

    try:
        return urllib.request.build_opener(NoRedirect).open(url, timeout=10).status
    except urllib.error.HTTPError as e:
        return e.code
    except OSError:
        return None


def log_dir():
    return os.path.join(os.environ.get("LOCALAPPDATA", ""), "stemma", "logs") if IS_WIN else os.path.expanduser("~/Library/Logs")


def log_problems(since_sizes):
    """ERROR/panic lines written after the restart (log sizes noted before it), and the startup line."""
    found, startup = [], None
    for svc in SERVICES:
        path = os.path.join(log_dir(), f"stemma-{svc}.log")
        if not os.path.exists(path):
            continue
        with open(path, "rb") as f:
            start = since_sizes.get(path, 0)
            if os.path.getsize(path) < start:  # rotated while restarting
                start = 0
            f.seek(start)
            for ln in f.read().decode("utf-8", "replace").splitlines():
                if re.search(r" ERROR |panic", ln):
                    found.append(f"{svc}: {ln[:200]}")
                if svc == "serve" and ("listening on" in ln or "sync only" in ln):
                    startup = ln[:200]
    return found, startup


def log_sizes():
    return {p: os.path.getsize(p) for p in (os.path.join(log_dir(), f"stemma-{s}.log") for s in SERVICES) if os.path.exists(p)}


def build(rep):
    rc, out = run(["cargo", "build", "--release"])
    rep["build"] = "ok" if rc == 0 else "FAILED"
    if rc != 0:
        rep["build_errors"] = out.strip().splitlines()[-30:]
        if BUILD_FAIL_SMART_APP in out:
            rep["note"] = "Smart App Control blocked a build script or binary; turning it off is the owner's decision."
    return rc == 0


def refused_for_signature(printed):
    """True when `launchctl print` says launchd would not start the program for its code signature:
    it pinned the binary it first loaded, and `kickstart` keeps that pin while every rebuild changes it."""
    return "OS_REASON_CODESIGNING" in printed or ("needs LWCR update" in printed and "spawn failed" in printed)


def without_pid(uid):
    rc, out = run(["launchctl", "list"])
    rows = [ln for ln in out.splitlines() if "app.stemma" in ln]
    return rows, [ln for ln in rows if ln.split()[0] == "-"]


def reload_agent(uid, label, plist):
    """bootout, then bootstrap once the old job is gone: what `stemma service install` does
    (src/service/launchd.rs), so launchd reads the new binary's signature. The plist is unchanged."""
    target = f"gui/{uid}/{label}"
    run(["launchctl", "bootout", target])
    for _ in range(25):  # bootout returns before the job is gone; bootstrap would fail
        if run(["launchctl", "print", target])[0] != 0:
            break
        time.sleep(0.2)
    rc, out = run(["launchctl", "bootstrap", f"gui/{uid}", plist])
    return "ok" if rc == 0 else f"FAILED: {out.strip()[:120]}"


def mac(rep, args):
    rep["mode"] = "store" if os.path.isdir(STORE_MAC) else "client"
    agents = os.path.expanduser("~/Library/LaunchAgents")
    plists = {s: os.path.join(agents, f"app.stemma.{s}.plist") for s in SERVICES}
    present = [s for s in SERVICES if os.path.isfile(plists[s])]
    rep["services_present"] = present
    rep["services_skipped"] = [s for s in SERVICES if s not in present]
    port = "127.0.0.1:9000"
    if "serve" in present:
        with open(plists["serve"], "rb") as f:
            argv = plistlib.load(f).get("ProgramArguments", [])
        if "--bind" in argv:
            port = argv[argv.index("--bind") + 1]
        # A store-mode plist on a machine with no drive is reported, never edited.
        if rep["mode"] == "client" and "--data-dir" in argv:
            rep["warning"] = "the serve plist points at a store that does not exist here; not editing it"
    rep["address"] = port
    if args.dry_run:
        return True
    if not build(rep):
        return False
    dest = os.path.expanduser("~/.local/bin/stemma")
    os.makedirs(os.path.dirname(dest), exist_ok=True)
    shutil.copy2(os.path.join(ROOT, "target", "release", "stemma"), dest + ".new")
    os.replace(dest + ".new", dest)  # atomic; never copy over the running binary
    rep["install"] = dest
    sizes = log_sizes()
    uid = os.getuid()
    restarted = {}
    for s in present:
        rc, out = run(["launchctl", "kickstart", "-k", f"gui/{uid}/app.stemma.{s}"])
        restarted[s] = "ok" if rc == 0 else f"FAILED: {out.strip()[:120]}"
    rep["restarted"] = restarted
    time.sleep(4)
    rows, down = without_pid(uid)
    reloaded = {}
    for ln in down:
        label = ln.split()[-1]
        s = label.rsplit(".", 1)[-1]
        if s in present and refused_for_signature(run(["launchctl", "print", f"gui/{uid}/{label}"])[1]):
            reloaded[s] = reload_agent(uid, label, plists[s])
    if reloaded:
        rep["reloaded_for_code_signature"] = reloaded
        time.sleep(4)
        rows, down = without_pid(uid)
    verify(rep, port, sizes)
    rep["launchctl"] = rows
    rep["not_running"] = down
    return all(v == "ok" for v in restarted.values()) and all(v == "ok" for v in reloaded.values())


def win(rep, args):
    exe_inst = os.path.expandvars(r"%LOCALAPPDATA%\Programs\stemma\stemma.exe")
    stemma = shutil.which("stemma") or exe_inst
    rc, out = run([stemma, "service", "status"], timeout=30) if os.path.exists(stemma) else (1, "")
    rep["service_status"] = out.strip().splitlines()[:12]
    m = re.search(r"(127\.0\.0\.1|localhost|\[::1\]):(\d+)", out)
    port = f"127.0.0.1:{m.group(2)}" if m else "127.0.0.1:8080"
    rep["address"] = port
    installed = {s: any(re.search(rf"\\{s}\b", ln) and "not installed" not in ln for ln in out.splitlines()) for s in SERVICES}
    rep["services_present"] = [s for s, v in installed.items() if v]
    if "no store" in out.lower() or "sync only" in out.lower() or "sync-only" in out.lower():
        rep["mode"] = "client"
    else:
        rep["mode"] = "store"
    if args.dry_run:
        return True
    if not build(rep):
        return False
    sizes = log_sizes()
    new = os.path.join(ROOT, "target", "release", "stemma.exe")
    rc, out = run([new, "install"], timeout=120)  # copies itself, sets a running copy aside, re-registers serve and tray, restarts them
    rep["install"] = "ok" if rc == 0 else "FAILED: " + out.strip()[-300:]
    if rc != 0:
        return False
    restarted = {"serve": "ok", "tray": "ok"}
    if installed.get("watch"):
        rc, out = run([exe_inst, "service", "install", "watch"], timeout=60)
        restarted["watch"] = "ok" if rc == 0 else f"FAILED: {out.strip()[:120]}"
    rep["restarted"] = restarted
    time.sleep(4)
    verify(rep, port, sizes)
    rc, out = run([exe_inst if os.path.exists(exe_inst) else new, "service", "status"], timeout=30)
    rep["service_status_after"] = out.strip().splitlines()[:12]
    return all(v == "ok" for v in restarted.values())


def verify(rep, port, sizes):
    code = http_code(f"http://{port}/")
    rep["http"] = code
    rep["http_healthy"] = code in HEALTHY
    problems, startup = log_problems(sizes)
    rep["log_problems"] = problems
    rep["log_startup_line"] = startup


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args()
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    rep = {"platform": sys.platform}
    if not (IS_WIN or sys.platform == "darwin"):
        rep["error"] = "no service manager supported here; use tools/build-install.sh"
        ok = False
    else:
        try:
            ok = (win if IS_WIN else mac)(rep, args)
        except (OSError, subprocess.SubprocessError) as e:
            rep["error"] = str(e)
            ok = False
    if not args.dry_run:
        ok = ok and rep.get("http_healthy", False) and not rep.get("log_problems") and not rep.get("not_running")
    rep["ok"] = ok
    if args.json:
        json.dump(rep, sys.stdout, indent=2)
        print()
    else:
        for k, v in rep.items():
            if isinstance(v, list):
                print(f"{k}:")
                for row in v:
                    print(f"  {row}")
            else:
                print(f"{k}: {v}")
        print("\nREDEPLOY " + ("OK" if ok else "NEEDS ATTENTION") + (" (dry run)" if args.dry_run else ""))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
