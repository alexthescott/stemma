---
name: exposure-check
description: Attack throwaway Stemma nodes the way the internet would, in all three exposures (local/LAN, tailnet, public URL behind Cloudflare Tunnel or Caddy), and optionally probe the real public address read-only. Use before a PR that touches src/server/, auth, sessions, routing, headers or anything about how a node is reached; after changing hosting docs or config; when asked to "check security", "harden", "is it safe to expose", or before pointing a domain at a node.
argument-hint: "[--live URL | --config DATA_DIR]"
allowed-tools: Bash(cargo build:*), Bash(python3 tools/exposure_check.py:*), Read, Grep
---

# Exposure check

`tools/exposure_check.py` (Python standard library only, so it runs the same on macOS, Windows and Linux) has three modes. The default one also runs inside `tools/regress.sh --full`.

## 1. Throwaway nodes (default, always safe)

```sh
export PATH=/opt/homebrew/opt/rustup/bin:$PATH; cargo build 2>&1 | tail -3
python3 tools/exposure_check.py
```

It makes three temp stores and serves them on 18490-18492, one per exposure: `local` (nothing configured), `tailnet` (a ts.net passkey origin, Tailscale's headers) and `public` (`public_urls` + `client_ip_header = "cf-connecting-ip"`). It probes each over real TCP: forged proxy headers, wrong `Host` names (DNS rebinding), plain HTTP for the public name, this computer's own routes from elsewhere, the passkey gate on changes, slow headers, login guessing with forged addresses, path tricks, security headers, TRACE, and a non-HTTPS `public_urls` that must stop the server from starting. It never touches `/Volumes/Stemma` or port 9000.

## 2. The real public address (read-only, only when asked)

```sh
python3 tools/exposure_check.py --live https://node.sndbyte.link
```

GETs, one TRACE and one POST that must be refused for want of a session. It never signs in and never changes anything. Checks: valid certificate, `http://` sent to `https://`, HSTS, CSP intact through the proxy, no version header, the node sees visitors as remote, `/api/local/*` not served, path tricks. Run it after deploying or changing Cloudflare/Caddy/Tailscale settings. Some checks can only be done from outside (wrong `Host` through Cloudflare, for one); mode 1 covers those.

## 3. This computer's setup (read-only)

```sh
python3 tools/exposure_check.py --config /Volumes/Stemma/stemma
```

Reads `config.toml` (HTTPS public addresses, `client_ip_header` set when there is a public address) and lists what `stemma` listens on (`lsof`, or `netstat` on Windows). It flags a listener reachable from the network while a public address is set: then Stemma should bind `127.0.0.1` and only the proxy should reach it.

## Reporting

One line per failed or flagged check, then the cause. A failure in mode 1 is a regression: find the commit, fix it, and add a Rust test that fails without the fix (`src/server/exposure_tests.rs` or `security_tests.rs`), per CLAUDE.md §13b. A new kind of attack belongs in both the script and a Rust test, so `cargo test` catches it on every OS in CI without a browser or Python.
