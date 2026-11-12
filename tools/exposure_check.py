#!/usr/bin/env python3
"""Attacks a Stemma node the way the internet would, in each way a node can be reached.

Usage:
  python3 tools/exposure_check.py                    throwaway nodes, all three exposures
  python3 tools/exposure_check.py --live URL         read-only probes of a real public address
  python3 tools/exposure_check.py --config DATA_DIR  read-only review of a store's settings and
                                                     of what Stemma listens on, on this computer

The default run makes three throwaway stores in a temp dir and serves them on spare ports
(18490-18492), one per exposure:

  local    on this computer or the home network, no public address configured
  tailnet  reached through `tailscale serve` (its headers, its ts.net name)
  public   reached through Cloudflare Tunnel or Caddy (public_urls + client_ip_header)

and probes each over real connections: forged proxy headers, wrong Host names (DNS rebinding),
plain HTTP for a public name, this computer's own routes from elsewhere, slow headers, login
guessing, path tricks, missing security headers.

`--live` never signs in and never changes anything: GETs, a HEAD, and one POST that must be
refused for want of a session. `--config` only reads.

Standard library only, so it runs the same on macOS, Windows and Linux. It never touches the
live store or port 9000 except to read, and only when asked with --live or --config.
"""
import argparse
import http.client
import json
import os
import platform
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PASSWORD = "correct horse battery"
PORTS = {"local": 18490, "tailnet": 18491, "public": 18492}
PUBLIC = "node.example.test"
TAILNET = "mini.tail1234.ts.net"
# Every header a proxy or tunnel adds; any of them must make a request "from elsewhere".
PROXY_HEADERS = [
    "forwarded", "via", "x-forwarded-for", "x-forwarded-host", "x-forwarded-proto",
    "x-forwarded-port", "x-real-ip", "x-original-forwarded-for", "cf-connecting-ip", "cf-ray",
    "cf-visitor", "cdn-loop", "true-client-ip", "fly-client-ip", "tailscale-user-login",
]
EXE = ".exe" if platform.system() == "Windows" else ""

results = []  # (status, mode, text)


def report(ok, mode, text, warn=False):
    status = "ok" if ok else ("warn" if warn else "FAIL")
    results.append((status, mode, text))
    print(f"  {status:<5}[{mode}] {text}", flush=True)


# ---- talking HTTP without any client-side help ----

class Reply:
    def __init__(self, status, headers, body):
        self.status, self.headers, self.body = status, headers, body

    def header(self, name):
        return self.headers.get(name.lower(), "")

    def json(self):
        try:
            return json.loads(self.body)
        except ValueError:
            return None


def request(port, method, path, headers=None, body=None, host=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    h = {"Host": host or f"localhost:{port}"}
    h.update(headers or {})
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        h["Content-Type"] = "application/json"
    conn.putrequest(method, path, skip_host=True, skip_accept_encoding=True)
    for k, v in h.items():
        conn.putheader(k, v)
    if data is not None:
        conn.putheader("Content-Length", str(len(data)))
    conn.endheaders(data)
    r = conn.getresponse()
    out = Reply(r.status, {k.lower(): v for k, v in r.getheaders()}, r.read())
    conn.close()
    return out


# ---- throwaway nodes ----

def binary():
    path = os.environ.get("STEMMA_BIN") or os.path.join(ROOT, "target", "debug", "stemma" + EXE)
    if not os.path.exists(path):
        sys.exit(f"no stemma binary at {path}; run `cargo build` first (or set STEMMA_BIN)")
    return path


def make_store(tmp, name, settings):
    """A fresh store with `settings` (top-level config.toml keys) replacing the defaults."""
    import tomllib
    store = os.path.join(tmp, name)
    env = dict(os.environ)
    env.pop("STEMMA_DATA_DIR", None)
    done = subprocess.run([binary(), "--data-dir", store, "init", "--password-stdin"],
                          input=PASSWORD + "\n", capture_output=True, text=True, env=env)
    if done.returncode != 0:
        sys.exit(f"init failed: {done.stderr}")
    path = os.path.join(store, "config.toml")
    with open(path, "rb") as f:
        cfg = tomllib.load(f)
    cfg.update(settings)
    # Every value here is a bool, a number, a string or a list of strings, which JSON and TOML
    # write the same way.
    with open(path, "w", encoding="utf-8") as f:
        f.writelines(f"{k} = {json.dumps(v)}\n" for k, v in cfg.items())
    return store


def serve(store, port, tmp, procs):
    env = dict(os.environ, STEMMA_CLIENT_DIR=os.path.join(tmp, "client"))
    env.pop("STEMMA_DATA_DIR", None)
    p = subprocess.Popen([binary(), "--data-dir", store, "serve", "--bind", f"127.0.0.1:{port}",
                          "--no-prebuild"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                         env=env)
    procs.append(p)
    for _ in range(150):
        try:
            if request(port, "GET", "/healthz").status == 200:
                return
        except OSError:
            pass
        time.sleep(0.1)
    sys.exit(f"node on {port} never came up")


def login(port, host=None, extra=None):
    return request(port, "POST", "/api/login", headers=extra,
                   body={"name": "admin", "password": PASSWORD}, host=host)


# ---- checks every exposure must pass ----

def slow_headers_are_cut_off(port, mode, out):
    """Runs in a thread: sends half a request line and waits to be hung up on."""
    s = socket.create_connection(("127.0.0.1", port))
    s.settimeout(40)
    s.sendall(b"GET /healthz HTTP/1.1\r\nHost: loc")
    start = time.monotonic()
    try:
        s.recv(256)
    except OSError:
        pass
    took = time.monotonic() - start
    s.close()
    out.append((took < 30, mode, f"a client trickling its headers is hung up on ({took:.0f}s)"))


def common_checks(mode, port):
    r = request(port, "GET", "/healthz")
    report(r.status == 200 and r.json() == {"ok": True}, mode,
           "/healthz says ok and nothing else")

    r = request(port, "GET", "/")
    csp = r.header("content-security-policy")
    report("default-src 'self'" in csp and "frame-ancestors 'none'" in csp, mode,
           "the page carries a strict content security policy")
    report(r.header("x-content-type-options") == "nosniff"
           and r.header("x-frame-options") == "DENY"
           and r.header("referrer-policy") == "no-referrer", mode,
           "nosniff, no framing, no referrer")
    leaked = [h for h in ("server", "x-powered-by") if r.header(h)]
    report(not leaked, mode, f"no server or framework name is sent {leaked or ''}")

    r = request(port, "TRACE", "/")
    report(r.status != 200, mode, f"TRACE is refused ({r.status})")

    for path in ("/../../../../etc/passwd", "/%2e%2e/%2e%2e/etc/passwd", "/..%2f..%2fetc%2fpasswd",
                 "/api/projects/..%2f..%2f/file?path=../../etc/passwd"):
        r = request(port, "GET", path)
        report(b"root:" not in r.body, mode, f"no file outside the store at {path}")

    r = request(port, "POST", "/api/storage/limit", body={"limit_bytes": 1})
    report(r.status == 401, mode, f"a change with no session is refused ({r.status})")

    for h in PROXY_HEADERS:
        r = request(port, "GET", "/api/instance", headers={h: "198.51.100.7"})
        kind = (r.json() or {}).get("kind")
        report(kind == "remote", mode, f"with `{h}` the page is treated as remote ({kind})")
    r = request(port, "GET", "/api/instance", headers={"Origin": f"https://{PUBLIC}"})
    report((r.json() or {}).get("kind") == "remote", mode,
           "a browser whose origin is elsewhere is remote, even with Host: localhost")
    r = request(port, "GET", "/api/instance", host="evil.example")
    report(r.status == 421 or (r.json() or {}).get("kind") == "remote", mode,
           "a DNS-rebinding page (Host: evil.example) is never local")

    # This computer's own routes, through a proxy, with a real admin session.
    r = login(port)
    cookie = r.header("set-cookie").split(";")[0]
    csrf = (r.json() or {}).get("csrf", "")
    report(r.status == 200 and "HttpOnly" in r.header("set-cookie")
           and "SameSite" in r.header("set-cookie"), mode,
           "the session cookie is HttpOnly and SameSite")
    for h in ("x-forwarded-for", "cf-connecting-ip", "tailscale-user-login"):
        r = request(port, "POST", "/api/storage/limit", body={"limit_bytes": 1},
                    headers={"Cookie": cookie, "X-CSRF-Token": csrf, h: "198.51.100.7"})
        body = r.json() or {}
        report(r.status == 403 and body.get("needs") != "passkey", mode,
               f"the admin through a proxy (`{h}`) cannot change this computer")
    r = request(port, "POST", "/api/storage/limit", body={"limit_bytes": 1},
                headers={"Cookie": cookie, "X-CSRF-Token": csrf})
    report(r.status == 403 and (r.json() or {}).get("needs") == "passkey", mode,
           "the admin at this computer must still confirm with a passkey")
    r = request(port, "POST", "/api/storage/limit", body={"limit_bytes": 1},
                headers={"Cookie": cookie})
    report(r.status == 403 and (r.json() or {}).get("needs") != "passkey", mode,
           "a change without its CSRF token is refused")


def guessing_is_limited(mode, port, forge):
    """Wrong passwords from one place, each claiming a fresh address in `forge` headers."""
    for i in range(60):
        claim = f"203.0.113.{i}"
        r = request(port, "POST", "/api/login", body={"name": "admin", "password": f"wrong {i}"},
                    headers={h: claim for h in forge})
        if r.status == 429:
            report(True, mode, f"password guessing is stopped after {i} tries even when forging {forge}")
            return
    report(False, mode, f"60 wrong passwords forging {forge} were never stopped")


# ---- per exposure ----

def check_local(port):
    m = "local"
    common_checks(m, port)
    r = request(port, "GET", "/healthz", host="anything.example")
    report(r.status == 200, m, "with no public address set, any host name is answered (LAN names vary)",
           warn=r.status != 200)
    guessing_is_limited(m, port, ["x-forwarded-for", "cf-connecting-ip", "x-real-ip"])


def check_tailnet(port):
    m = "tailnet"
    common_checks(m, port)
    r = request(port, "GET", "/api/instance", host=TAILNET,
                headers={"tailscale-user-login": "friend@example.com", "x-forwarded-proto": "https"})
    report((r.json() or {}).get("kind") == "remote", m, "tailscale serve's requests are remote")
    r = login(port, host=TAILNET, extra={"x-forwarded-proto": "https"})
    report("Secure" in r.header("set-cookie") and "max-age" in r.header("strict-transport-security"),
           m, "over the tailnet's HTTPS the cookie is Secure and HSTS is sent")
    guessing_is_limited(m, port, ["x-forwarded-for", "cf-connecting-ip"])


def check_public(port):
    m = "public"
    common_checks(m, port)
    for host in ("evil.example", "203.0.113.9", "example.test", f"{PUBLIC}.evil.example"):
        r = request(port, "GET", "/healthz", host=host)
        report(r.status == 421, m, f"a name it was not given ({host}) is refused ({r.status})")
    for host in (f"localhost:{port}", "192.168.1.20:9000", "mini.local:9000", "100.100.1.2:9000"):
        r = request(port, "GET", "/healthz", host=host)
        report(r.status == 200, m, f"the home network and tailnet still reach it ({host})")
    r = request(port, "GET", "/projects?x=1", host=PUBLIC)
    report(r.status in (301, 308) and r.header("location") == f"https://{PUBLIC}/projects?x=1", m,
           "the public name over plain HTTP is sent to https://")
    r = login(port, host=PUBLIC)
    report(r.status == 403, m, f"a password never crosses plain HTTP to the public name ({r.status})")
    r = login(port, host=PUBLIC, extra={"x-forwarded-proto": "https", "cf-connecting-ip": "198.51.100.1"})
    cookie = r.header("set-cookie")
    report(r.status == 200 and "Secure" in cookie, m, "over HTTPS the session cookie is Secure")
    report("max-age" in r.header("strict-transport-security"), m, "over HTTPS, HSTS is sent")
    # Behind the tunnel each visitor has their own limit; forging x-forwarded-for does nothing.
    guessing_is_limited(m, port, ["x-forwarded-for", "x-real-ip"])
    # (The guessed account has its own limit too, so the other visitor signs in to another one.)
    r = request(port, "POST", "/api/login", body={"name": "somebody-else", "password": "wrong"},
                headers={"cf-connecting-ip": "198.51.100.200"})
    report(r.status == 401, m,
           f"another visitor through the tunnel is not locked out with the guesser ({r.status})")


def run_throwaway():
    tmp = tempfile.mkdtemp(prefix="stemma-exposure-")
    procs = []
    try:
        os.makedirs(os.path.join(tmp, "client"), exist_ok=True)
        stores = {
            "local": make_store(tmp, "local", {}),
            "tailnet": make_store(tmp, "tailnet", {"passkey_rp_id": TAILNET,
                                                   "passkey_origins": [f"https://{TAILNET}"]}),
            "public": make_store(tmp, "public", {"public_urls": [f"https://{PUBLIC}"],
                                                 "client_ip_header": "cf-connecting-ip"}),
        }
        # A public address that is not HTTPS must stop the server from starting at all.
        bad = make_store(tmp, "bad", {"public_urls": [f"http://{PUBLIC}"]})
        done = subprocess.run([binary(), "--data-dir", bad, "serve", "--bind", "127.0.0.1:18493"],
                              capture_output=True, text=True, timeout=30)
        report(done.returncode != 0 and "https://" in done.stderr + done.stdout, "public",
               "a public address without https:// stops the server from starting")

        for mode, store in stores.items():
            serve(store, PORTS[mode], tmp, procs)
        slow = []
        threads = [threading.Thread(target=slow_headers_are_cut_off, args=(p, m, slow))
                   for m, p in PORTS.items()]
        for t in threads:
            t.start()
        for mode, check in (("local", check_local), ("tailnet", check_tailnet), ("public", check_public)):
            print(f"{mode}:", flush=True)
            check(PORTS[mode])
        for t in threads:
            t.join()
        for ok, mode, text in slow:
            report(ok, mode, text)
    finally:
        for p in procs:
            p.terminate()
        for p in procs:
            try:
                p.wait(timeout=10)
            except subprocess.TimeoutExpired:
                p.kill()
        shutil.rmtree(tmp, ignore_errors=True)


# ---- --live: a real public address, read only ----

def live_get(url, method="GET", body=None, headers=None):
    u = urllib.parse.urlsplit(url)
    conn = (http.client.HTTPSConnection(u.hostname, u.port or 443, timeout=20,
                                        context=ssl.create_default_context())
            if u.scheme == "https" else http.client.HTTPConnection(u.hostname, u.port or 80, timeout=20))
    h = dict(headers or {})
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        h["Content-Type"] = "application/json"
    conn.request(method, u.path or "/", body=data, headers=h)
    r = conn.getresponse()
    out = Reply(r.status, {k.lower(): v for k, v in r.getheaders()}, r.read())
    conn.close()
    return out


def run_live(base):
    m = "live"
    base = base.rstrip("/")
    u = urllib.parse.urlsplit(base)
    if u.scheme != "https":
        sys.exit("--live takes the https:// address")
    try:
        r = live_get(base + "/healthz")
    except ssl.SSLError as e:
        report(False, m, f"the certificate is not valid: {e}")
        return
    report(r.status == 200 and r.json() == {"ok": True}, m, "reachable over HTTPS with a valid certificate")
    plain = live_get(f"http://{u.netloc}/healthz")
    report(plain.status in (301, 302, 307, 308) and plain.header("location").startswith("https://"), m,
           f"plain http:// is sent to https:// ({plain.status})")
    r = live_get(base + "/")
    report("max-age" in r.header("strict-transport-security"), m, "HSTS is sent")
    report("default-src 'self'" in r.header("content-security-policy"), m, "the page's CSP is intact through the proxy")
    report("stemma" not in r.header("server").lower() and not r.header("x-powered-by"), m,
           "no Stemma version or framework name is sent")
    r = live_get(base + "/api/instance")
    report((r.json() or {}).get("kind") == "remote", m, "the node knows a visitor is not on its own computer")
    r = live_get(base + "/api/local/overview")
    report(r.status in (401, 403, 404), m, f"this computer's own routes are not served ({r.status})")
    r = live_get(base + "/api/storage/limit", method="POST", body={"limit_bytes": 1})
    report(r.status == 401, m, f"a change with no session is refused ({r.status})")
    r = live_get(base + "/", method="TRACE")
    report(r.status != 200, m, f"TRACE is refused ({r.status})")
    r = live_get(base + "/../../etc/passwd")
    report(b"root:" not in r.body, m, "no path tricks reach the disk")


# ---- --config: what this computer is set up to do, read only ----

def listeners():
    """(address, port, process) for each listening TCP socket, best effort on each OS."""
    out = []
    try:
        if platform.system() == "Windows":
            text = subprocess.run(["netstat", "-ano", "-p", "tcp"], capture_output=True, text=True).stdout
            for line in text.splitlines():
                parts = line.split()
                if len(parts) >= 5 and parts[3].upper() == "LISTENING":
                    addr, _, port = parts[1].rpartition(":")
                    out.append((addr, port, parts[4]))
        else:
            text = subprocess.run(["lsof", "-nP", "-iTCP", "-sTCP:LISTEN"], capture_output=True, text=True).stdout
            for line in text.splitlines()[1:]:
                parts = line.split()
                if len(parts) >= 9:
                    addr, _, port = parts[8].rpartition(":")
                    out.append((addr, port, parts[0]))
    except FileNotFoundError:
        pass
    return out


def run_config(data_dir):
    import tomllib
    m = "config"
    try:
        with open(os.path.join(data_dir, "config.toml"), "rb") as f:
            cfg = tomllib.load(f)
    except (OSError, tomllib.TOMLDecodeError) as e:
        report(False, m, f"config.toml cannot be read, so the server would not start: {e}")
        return
    urls = cfg.get("public_urls", [])
    report(all(u.startswith("https://") for u in urls), m, f"public addresses are HTTPS: {urls or 'none set'}")
    if urls:
        report(bool(cfg.get("client_ip_header")), m,
               "client_ip_header is set, so each visitor has their own login limit", warn=True)
    else:
        report(True, m, "no public address set: any host name is answered (fine on a home network or tailnet)",
               warn=True)
    stemma = [(a, p, who) for a, p, who in listeners() if "stemma" in who.lower()]
    if not stemma:
        report(True, m, "no running stemma listener found to review (or lsof/netstat unavailable)", warn=True)
    for addr, port, _ in stemma:
        loopback = addr in ("127.0.0.1", "[::1]", "localhost")
        report(loopback or not urls, m,
               f"stemma listens on {addr}:{port}" + ("" if loopback else
               " (reachable from the network; with a public address, bind 127.0.0.1 and let the proxy reach it)"),
               warn=not loopback and not urls)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--live", metavar="URL", help="read-only probes of a real public https:// address")
    ap.add_argument("--config", metavar="DATA_DIR", help="read-only review of a store's settings and listeners")
    args = ap.parse_args()
    if args.live:
        run_live(args.live)
    elif args.config:
        run_config(args.config)
    else:
        run_throwaway()
    failed = [r for r in results if r[0] == "FAIL"]
    warned = [r for r in results if r[0] == "warn"]
    print()
    print(f"{len(results) - len(failed) - len(warned)} passed, {len(warned)} to look at, {len(failed)} failed")
    for _, mode, text in failed:
        print(f" - [{mode}] {text}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
