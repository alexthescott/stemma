#!/usr/bin/env python3
"""Check the README screenshots without taking any. Standard library only.

    python3 tools/shots_check.py              check docs/screenshots against README.md
    python3 tools/shots_check.py --max-kb 400 per-image size ceiling (default 400)

Fails (exit 1) when:
  - README.md references a docs/screenshots file that does not exist
  - a file in docs/screenshots is not referenced by README.md (orphan)
  - an image is over the size ceiling (CLAUDE.md §12.8: keep images small)
  - a light-theme copy exists (`*-light*`; screenshots are dark only)
  - an image is not a PNG or WebP
  - a throwaway node from tools/ui_check.mjs is still listening (ports 18480, 18481, 19333)
"""
import argparse
import os
import re
import socket
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SHOTS = os.path.join(ROOT, "docs", "screenshots")
PORTS = (18480, 18481, 19333)


def listening(port):
    with socket.socket() as s:
        s.settimeout(0.5)
        return s.connect_ex(("127.0.0.1", port)) == 0


def magic_ok(path):
    with open(path, "rb") as f:
        head = f.read(12)
    return head.startswith(b"\x89PNG\r\n\x1a\n") or (head[:4] == b"RIFF" and head[8:12] == b"WEBP")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--max-kb", type=int, default=400)
    args = ap.parse_args()

    with open(os.path.join(ROOT, "README.md"), encoding="utf-8") as f:
        readme = f.read()
    referenced = set(re.findall(r"docs/screenshots/([\w.\-]+)", readme))
    on_disk = set(os.listdir(SHOTS)) if os.path.isdir(SHOTS) else set()
    problems = []

    for name in sorted(referenced - on_disk):
        problems.append(f"README.md references docs/screenshots/{name}, which does not exist")
    for name in sorted(on_disk - referenced):
        problems.append(f"docs/screenshots/{name} is not referenced by README.md")
    for name in sorted(on_disk):
        path = os.path.join(SHOTS, name)
        kb = os.path.getsize(path) / 1024
        if kb > args.max_kb:
            problems.append(f"{name} is {kb:.0f} KB, over the {args.max_kb} KB ceiling: downscale or optimize")
        if re.search(r"light", name, re.I):
            problems.append(f"{name} looks like a light-theme copy; screenshots are dark only")
        if not name.lower().endswith((".png", ".webp")) or not magic_ok(path):
            problems.append(f"{name} is not a PNG or WebP")
    for port in PORTS:
        if listening(port):
            problems.append(f"something is still listening on 127.0.0.1:{port}: a throwaway node was left running")

    print(f"{len(on_disk)} images on disk, {len(referenced)} referenced by README.md")
    for p in problems:
        print(f"FAIL  {p}")
    print("screenshots ok" if not problems else f"{len(problems)} problem(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
