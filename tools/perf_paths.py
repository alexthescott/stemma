#!/usr/bin/env python3
"""Times the paths perf_baseline.py leaves out, each beside its floor.

Usage: python3 tools/perf_paths.py OUT.json --stemma PATH [--versions N] [--files N] [--quick]

A floor is the same work with the avoidable part taken away (no file lists decoded, no flush per
file, nothing hashed again), measured in the same run: no change to that path can beat it, so
time - floor is the most a fix can win. Everything is throwaway, on spare ports; it never touches
the live store or port 9000.
"""
import argparse
import concurrent.futures
import hashlib
import http.client
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import perf_baseline as base  # noqa: E402

PORT = base.PORT


def median(values):
    return sorted(values)[len(values) // 2]


class Web(base.Client):
    """A signed-in browser: also sends the CSRF token and raw bodies."""

    def login(self):
        res, body, _ = self.request("POST", "/api/login", {"name": "admin", "password": base.PASSWORD})
        if res.status != 200:
            sys.exit(f"login failed: HTTP {res.status}")
        self.cookie = res.getheader("Set-Cookie").split(";")[0]
        _, me, _ = self.request("GET", "/api/me")
        self.csrf = json.loads(me)["csrf"]
        return self

    def copy(self):
        other = Web()
        other.cookie, other.csrf = self.cookie, self.csrf
        return other

    def change(self, method, path, body=None, raw=None):
        headers = {"Cookie": self.cookie, "x-csrf-token": self.csrf}
        data = raw
        if raw is None:
            data = json.dumps(body or {})
            headers["Content-Type"] = "application/json"
        self.conn.request(method, path, body=data, headers=headers)
        res = self.conn.getresponse()
        out = res.read()
        if res.status >= 300:
            sys.exit(f"{method} {path}: HTTP {res.status} {out[:300]!r}")
        return json.loads(out) if out else None


def serve(command, env):
    proc = subprocess.Popen([*command, "serve", "--bind", f"127.0.0.1:{PORT}"],
                            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    deadline = time.time() + 30
    while time.time() < deadline:
        try:
            c = http.client.HTTPConnection("127.0.0.1", PORT, timeout=2)
            c.request("GET", "/healthz")
            if c.getresponse().status == 200:
                return proc
        except OSError:
            pass
        time.sleep(0.1)
    proc.kill()
    sys.exit("the server did not start")


def stop(proc):
    proc.terminate()
    proc.wait()


def history(web, files):
    """The page's history of one folder and one file, first and repeated, against the plain log."""
    out = {"floor_plain_log_ms": web.timed_ms("/api/projects/song/log")}
    folder = "/api/projects/song/log?path=" + urllib.parse.quote("samples/07")
    _, _, out["folder_first_ms"] = web.request("GET", folder)
    out["folder_repeat_ms"] = web.timed_ms(folder, 5)
    _, _, out["dates_first_ms"] = web.request("GET", "/api/projects/song/dates")
    # What someone else's click waits while four histories are being read.
    paths = [f"/api/projects/song/log?path=samples/{n:02d}" for n in range(8, 20)]
    waits, done = [], threading.Event()

    def bystander():
        me = web.copy()
        while not done.is_set():
            _, _, ms = me.request("GET", "/api/me")
            waits.append(ms)
            time.sleep(0.005)

    out["floor_bystander_ms"] = web.timed_ms("/api/me")
    watcher = threading.Thread(target=bystander)
    watcher.start()
    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        list(pool.map(lambda p: web.copy().request("GET", p)[0].status, paths))
    done.set()
    watcher.join()
    out["bystander_worst_ms"] = max(waits)
    return {k: round(v, 2) for k, v in out.items()}


def small_uploads(web, command, work, count):
    """`count` small files through the browser's upload, against receiving them without storing
    any (ignored names) plus storing the same number in one snapshot."""
    rng = random.Random(11)
    web.change("POST", "/api/projects", {"name": "up"})

    def send(name_of, bodies):
        session = web.change("POST", "/api/projects/up/uploads", {"line": "main"})["id"]
        local = threading.local()

        def one(item):
            if not hasattr(local, "web"):
                local.web = web.copy()
            i, body = item
            local.web.change("PUT", f"/api/uploads/{session}/file?path={urllib.parse.quote(name_of(i))}", raw=body)

        start = time.perf_counter()
        with concurrent.futures.ThreadPoolExecutor(3) as pool:
            list(pool.map(one, enumerate(bodies)))
        return session, time.perf_counter() - start

    bodies = [rng.randbytes(8192) for _ in range(count)]
    ignored, receive = send(lambda i: f"kit/.DS_Store/{i}", bodies)
    web.change("DELETE", f"/api/uploads/{ignored}")
    folder = os.path.join(work, "bulk")
    os.makedirs(folder)
    for i in range(count):
        with open(os.path.join(folder, f"{i}.wav"), "wb") as f:
            f.write(rng.randbytes(8192))
    base.run(*command, "project", "create", "bulk")
    store = base.run(*command, "snapshot", "bulk", "--dir", folder, "-m", "all")
    session, took = send(lambda i: f"kit/{i}.wav", bodies)
    start = time.perf_counter()
    web.change("POST", f"/api/uploads/{session}/commit", {"mode": "merge", "message": "kit"})
    took += time.perf_counter() - start
    return {"files": count, "upload_and_save_s": round(took, 3), "floor_receive_plus_one_flush_s": round(receive + store, 3)}


def pull(stemma, command, work, versions, files):
    """A first pull of many versions, against a project with the same bytes in a single version."""
    rng = random.Random(23)
    for name, count in (("many", versions), ("one", 1)):
        base.run(*command, "project", "create", name)
        folder = os.path.join(work, f"pull-{name}")
        os.makedirs(folder)
        for i in range(files):
            with open(os.path.join(folder, f"base{i:05d}.txt"), "wb") as f:
                f.write(f"{name} {i}".encode())
        for v in range(count):
            for k in range(versions // count):
                with open(os.path.join(folder, f"take{v}-{k}.wav"), "wb") as f:
                    f.write(rng.randbytes(2 << 20))
            base.run(*command, "snapshot", name, "--dir", folder, "-m", f"v{v}")
    other = [stemma, "--data-dir", os.path.join(work, "other")]
    base.run(*other, "init", "--password-stdin", stdin=base.PASSWORD + "\n")
    invite = subprocess.run([*command, "peer", "invite"], env=base.ENV, capture_output=True, text=True, check=True).stdout
    code = re.search(r"Pairing code: (\S+)", invite).group(1)
    base.run(*other, "peer", "add", f"http://127.0.0.1:{PORT}", "--code", code, "--as", "bob", "--name", "alice")
    base.run(*command, "peer", "cloning", "bob", "on")
    out = {"versions": versions, "files_per_version": files}
    for name, key in (("many", "pull_s"), ("one", "floor_one_version_s")):
        base.run(*command, "peer", "allow", "bob", name)
        out[key] = base.run(*other, "peer", "pull", "alice", name)
    return out


def status_looks(command, work, megabytes):
    """The tray's look at a folder holding a changed file, against the look when nothing changed."""
    env = dict(base.ENV, STEMMA_CLIENT_DIR=os.path.join(work, "client"))
    folder = os.path.join(work, "linked")
    os.makedirs(folder)
    with open(os.path.join(folder, "a.txt"), "w", encoding="utf-8") as f:
        f.write("a")
    server = f"http://127.0.0.1:{PORT}"
    base.run(*command, "login", server, "--user", "admin", "--password-stdin", env=env, stdin=base.PASSWORD + "\n")
    base.run(*command, "link", "looks", "--dir", folder, "--server", server, "--create", env=env)
    base.run(*command, "sync", env=env)
    look = lambda: base.run(*command, "status", "--json", "--remote", env=env)  # noqa: E731
    out = {"changed_mb": megabytes, "floor_nothing_changed_s": median([look() for _ in range(3)])}
    with open(os.path.join(folder, "mix.wav"), "wb") as f:
        rng = random.Random(3)
        for _ in range(megabytes):
            f.write(rng.randbytes(1 << 20))
    time.sleep(2.5)  # a hash of a file written in the last 2 s is not kept (src/client/scan.rs, RACY_WINDOW)
    out["first_look_s"] = look()
    out["repeat_look_s"] = median([look() for _ in range(3)])
    return out


def modules(web):
    """How the page's modules arrive: every import not preloaded costs a round trip per level."""
    web = web.copy()  # the server has closed the idle connection by now
    _, html, _ = web.request("GET", "/")
    text = html.decode()
    preloaded = set(re.findall(r'rel="modulepreload" href="([^"]+)"', text))
    entry = re.search(r'<script type="module" src="([^"]+)"', text).group(1)
    level, seen, depth, late, size = [entry], {entry}, 0, 0, 0
    known = preloaded | {entry}
    while level:
        following = []
        for path in level:
            _, body, _ = web.request("GET", path)
            size += len(body)
            for name in re.findall(r"(?:from|import)\s*['\"]\./([^'\"]+)['\"]", body.decode()):
                child = f"{path.rsplit('/', 1)[0]}/{name}"
                if child not in seen:
                    seen.add(child)
                    following.append(child)
        fresh = [p for p in following if p not in known]
        if fresh:
            depth += 1
            late += len(fresh)
        level = following
    return {"modules": len(seen), "not_preloaded": late, "extra_round_trips": depth, "floor_extra_round_trips": 0,
            "raw_kb": round(size / 1024)}


def frontend():
    """The browser's own hot loops, run in Node against the committed modules."""
    script = os.path.join(base.ROOT, "tools/perf_paths.mjs")
    done = subprocess.run(["node", script], cwd=base.ROOT, capture_output=True, text=True)
    if done.returncode != 0:
        sys.exit(f"perf_paths.mjs failed:\n{done.stderr}")
    return json.loads(done.stdout)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("out")
    parser.add_argument("--stemma", required=True)
    parser.add_argument("--versions", type=int, default=100)
    parser.add_argument("--files", type=int, default=3000)
    parser.add_argument("--uploads", type=int, default=300)
    parser.add_argument("--quick", action="store_true", help="a tenth of the size, to check the script")
    args = parser.parse_args()
    k = 10 if args.quick else 1
    work = tempfile.mkdtemp(prefix="stemma-paths-")
    try:
        command, _, seeded = base.seed(work, args.stemma, args.versions // k, args.files // k)
        out = {"binary": hashlib.sha256(open(args.stemma, "rb").read()).hexdigest()[:12], "seed_s": seeded,
               "versions": args.versions // k, "files": args.files // k}
        server = serve(command, base.ENV)
        try:
            web = Web().login()
            out["history"] = history(web, args.files // k)
            out["uploads"] = small_uploads(web, command, work, args.uploads // k)
            out["pull"] = pull(args.stemma, command, work, 40 // (3 if args.quick else 1), 1000 // k)
            out["status"] = status_looks(command, work, 512 // k)
            out["modules"] = modules(web)
        finally:
            stop(server)
        out["frontend"] = frontend()
    finally:
        shutil.rmtree(work, ignore_errors=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(out, f, indent=2)
    print(json.dumps(out, indent=2))


if __name__ == "__main__":
    main()
