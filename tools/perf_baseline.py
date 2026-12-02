#!/usr/bin/env python3
"""Measures what the maintainability and performance work is meant to improve.

Usage: python3 tools/perf_baseline.py OUT.json [--builds] [--versions N] [--files N]

Seeds a synthetic store in a temp dir, serves it on a spare port, and times the store commands,
the listing APIs and a page load. --builds also times a clean build, an incremental rebuild and
the test suite, in a separate target dir so the working one is left alone.

Everything is throwaway: it never touches the live store or port 9000.
"""
import argparse
import glob
import http.client
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PORT = 18487
PASSWORD = "correct horse battery"
ENV = dict(os.environ, PATH="/opt/homebrew/opt/rustup/bin:" + os.environ["PATH"])
ENV.pop("STEMMA_DATA_DIR", None)
# The snapshot stat cache goes under the run's temp dir (set in seed), never ~/Library/Caches.
ENV.pop("STEMMA_CACHE_DIR", None)


def run(*cmd, env=ENV, stdin=None):
    """Runs a command, fails loudly, and returns how long it took in seconds."""
    start = time.perf_counter()
    done = subprocess.run(cmd, cwd=ROOT, env=env, input=stdin, capture_output=True, text=True)
    took = time.perf_counter() - start
    if done.returncode != 0:
        sys.exit(f"failed: {' '.join(cmd)}\n{done.stdout}\n{done.stderr}")
    return round(took, 3)


def write_tree(root, count, rng):
    """A session-shaped folder: many small files plus some chunk-sized ones."""
    for i in range(count):
        path = os.path.join(root, f"samples/{i % 40:02d}/s{i:05d}.wav")
        os.makedirs(os.path.dirname(path), exist_ok=True)
        size = 3 << 20 if i % 200 == 0 else 8192
        with open(path, "wb") as f:
            f.write(rng.randbytes(size))


def seed(work, stemma, versions, files):
    store = os.path.join(work, "store")
    ENV["STEMMA_CACHE_DIR"] = os.path.join(work, "cache")
    base = [stemma, "--data-dir", store]
    run(*base, "init", "--password-stdin", stdin=PASSWORD + "\n")
    run(*base, "project", "create", "song")
    rng = random.Random(7)
    folder = os.path.join(work, "folder")
    write_tree(folder, files, rng)
    start = time.perf_counter()
    for v in range(versions):
        # Edit a few files so each version has its own manifest but shares nearly every chunk.
        for i in rng.sample(range(files), 3):
            with open(os.path.join(folder, f"samples/{i % 40:02d}/s{i:05d}.wav"), "wb") as f:
                f.write(rng.randbytes(8192))
        run(*base, "snapshot", "song", "--dir", folder, "-m", f"v{v}")
        if v % 25 == 24:
            run(*base, "fork", "song", "--from", "main", "--line", f"take{v}")
            run(*base, "fork-project", "song", "--from", "main", "--name", f"song-fork-{v}")
    return base, store, round(time.perf_counter() - start, 3)


class Client:
    def __init__(self):
        self.conn = http.client.HTTPConnection("127.0.0.1", PORT, timeout=120)
        self.cookie = ""

    def request(self, method, path, body=None, headers=None):
        hdrs = dict(headers or {})
        if self.cookie:
            hdrs["Cookie"] = self.cookie
        if body is not None:
            body = json.dumps(body)
            hdrs["Content-Type"] = "application/json"
        start = time.perf_counter()
        self.conn.request(method, path, body=body, headers=hdrs)
        res = self.conn.getresponse()
        data = res.read()
        return res, data, (time.perf_counter() - start) * 1000

    def timed_ms(self, path, repeat=20):
        """Median time of repeated GETs, so one scheduling hiccup doesn't move the number."""
        times = []
        for _ in range(repeat):
            res, _, ms = self.request("GET", path)
            if res.status != 200:
                sys.exit(f"GET {path}: HTTP {res.status}")
            times.append(ms)
        return round(sorted(times)[len(times) // 2], 2)


def page_load(client):
    """Follows index.html and its imports as a returning browser would.

    Works before and after assets get versioned URLs: it reports how many requests a second load
    still has to make, which is every asset that isn't marked immutable.
    """
    res, html, _ = client.request("GET", "/")
    text = html.decode()
    todo = re.findall(r'(?:src|href)="(/[^"]+\.(?:js|css))"', text)
    seen, etags, immutable = set(), {}, 0
    while todo:
        path = todo.pop()
        if path in seen:
            continue
        seen.add(path)
        res, body, _ = client.request("GET", path)
        if res.status != 200:
            sys.exit(f"GET {path}: HTTP {res.status}")
        if "immutable" in (res.getheader("Cache-Control") or ""):
            immutable += 1
        else:
            etags[path] = res.getheader("ETag")
        if path.endswith(".js"):
            folder = path.rsplit("/", 1)[0]
            for name in re.findall(r"from\s+['\"]\./([^'\"]+)['\"]", body.decode()):
                todo.append(f"{folder}/{name}")
    start = time.perf_counter()
    for path, etag in etags.items():
        client.request("GET", path, headers={"If-None-Match": etag} if etag else {})
    return {
        "assets": len(seen),
        "immutable": immutable,
        "revalidated_on_reload": len(etags),
        "reload_ms": round((time.perf_counter() - start) * 1000, 2),
    }


def store_and_web(args, work):
    if args.stemma:
        stemma = args.stemma
    else:
        run("cargo", "build", "--release")
        stemma = os.path.join(ROOT, "target/release/stemma")
    out = {}
    base, store, out["seed_s"] = seed(work, stemma, args.versions, args.files)
    out["versions"], out["files"] = args.versions, args.files
    out["verify_s"] = run(*base, "verify")
    out["gc_dry_run_s"] = run(*base, "gc")
    out["log_s"] = run(*base, "log", "song")

    server = subprocess.Popen(
        [*base, "serve", "--bind", f"127.0.0.1:{PORT}"],
        env=ENV, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        deadline = time.time() + 30
        while True:
            try:
                client = Client()
                res, _, _ = client.request("GET", "/healthz")
                if res.status == 200:
                    break
            except OSError:
                pass
            if time.time() > deadline:
                sys.exit("the server did not start")
            time.sleep(0.1)
        res, _, _ = client.request("POST", "/api/login", {"name": "admin", "password": PASSWORD})
        if res.status != 200:
            sys.exit(f"login failed: HTTP {res.status}")
        client.cookie = res.getheader("Set-Cookie").split(";")[0]
        out["api_ms"] = {
            "projects": client.timed_ms("/api/projects"),
            "project_detail": client.timed_ms("/api/projects/song"),
            "log": client.timed_ms("/api/projects/song/log"),
            "tree": client.timed_ms("/api/projects/song/tree"),
        }
        out["page_load"] = page_load(client)
    finally:
        server.terminate()
        server.wait()
    return out


def dir_gib(path):
    total = 0
    for folder, _, names in os.walk(path):
        for name in names:
            try:
                total += os.lstat(os.path.join(folder, name)).st_size
            except OSError:
                pass
    return round(total / (1 << 30), 2)


def builds(work):
    env = dict(ENV, CARGO_TARGET_DIR=os.path.join(work, "target"))
    out = {"clean_test_build_s": run("cargo", "test", "--all-targets", "--no-run", "--workspace", env=env)}
    # Timing only, and every target: a failing test shouldn't cost the whole run.
    start = time.perf_counter()
    tests = subprocess.run(
        ["cargo", "test", "--all-targets", "--workspace", "--no-fail-fast"],
        cwd=ROOT, env=env, capture_output=True, text=True,
    )
    out["test_run_s"] = round(time.perf_counter() - start, 3)
    out["tests_passed"] = tests.returncode == 0
    if tests.returncode != 0:
        print(tests.stdout[-4000:], tests.stderr[-1000:], file=sys.stderr)
    # A one-line change to a function body, deep in the server and low down in the store. (A
    # comment won't do: rustc treats it as almost no change.)
    edits = [
        ("server", "fn status_reply(code: axum::http::StatusCode, status: &str) -> Response {"),
        ("store", "pub fn ingest_reader(store: &dyn BlobStore, reader: impl Read) -> Result<FileRecord, StoreError> {"),
    ]
    for name, signature in edits:
        target = next(
            p for p in glob.glob(os.path.join(ROOT, "**/*.rs"), recursive=True)
            if "/target/" not in p and signature in open(p, encoding="utf-8").read()
        )
        original = open(target, encoding="utf-8").read()
        try:
            with open(target, "w", encoding="utf-8") as f:
                f.write(original.replace(signature, signature + "\n    let _perf_touch = 1u32;", 1))
            out[f"incremental_test_build_{name}_s"] = run(
                "cargo", "test", "--all-targets", "--no-run", "--workspace", env=env
            )
            out[f"incremental_bin_build_{name}_s"] = run("cargo", "build", env=env)
        finally:
            with open(target, "w", encoding="utf-8") as f:
                f.write(original)
        run("cargo", "test", "--all-targets", "--no-run", "--workspace", env=env)
    out["target_gib"] = dir_gib(env["CARGO_TARGET_DIR"])
    return out


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("out")
    parser.add_argument("--builds", action="store_true")
    parser.add_argument("--versions", type=int, default=300)
    parser.add_argument("--files", type=int, default=3000)
    parser.add_argument("--stemma", help="use this binary instead of building release")
    args = parser.parse_args()
    work = tempfile.mkdtemp(prefix="stemma-perf-")
    try:
        result = store_and_web(args, work)
        if args.builds:
            result["builds"] = builds(work)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(result, f, indent=2)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
