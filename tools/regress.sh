#!/usr/bin/env bash
# Regression battery. Everything runs against throwaway data in temp dirs on spare ports;
# it never touches the live store or port 9000.
#
#   tools/regress.sh           quick: fmt, clippy, unit+integration tests, TypeScript, JS syntax,
#                              the log checker's doctests, comment links (to-do markers, doc pointers)
#   tools/regress.sh --full    quick + headless-browser UI check (tools/ui_check.mjs), the
#                              exposure probe (tools/exposure_check.py, throwaway nodes only),
#                              the dependency advisory scan (cargo audit) and the performance
#                              budget (tools/perf_check.py against tools/perf_budget.json)
#   tools/regress.sh --slow    full + the #[ignore]d slow tests (e.g. >4 GiB files)
#
# Prints one PASS/FAIL line per stage and a summary; exits non-zero if any stage failed.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
mode="${1:-}"
fails=()
results=()
LOGDIR="$(mktemp -d)"

# The first Python that really runs: on Windows `python3` can be the Microsoft Store stub, which
# exists on PATH but only prints an install hint.
PY=""
for c in python3 python py; do "$c" -c 'import sys' >/dev/null 2>&1 && { PY="$c"; break; }; done
[[ -n "$PY" ]] || PY=python3 # let the stage fail and say so

SKIP=77 # what a stage returns when it could not run here
stage() { # name, command...
  local name="$1"; shift
  local log="$LOGDIR/${name// /_}.log"
  local t0=$SECONDS
  local rc=0
  "$@" >"$log" 2>&1 || rc=$?
  if ((rc == SKIP)); then
    printf 'SKIP  %-28s %s\n' "$name" "$(tail -n 1 "$log")"
    results+=("{\"stage\":\"$name\",\"status\":\"skip\",\"seconds\":$((SECONDS - t0)),\"log\":\"$log\"}")
  elif ((rc == 0)); then
    printf 'PASS  %-28s %ss\n' "$name" "$((SECONDS - t0))"
    results+=("{\"stage\":\"$name\",\"status\":\"pass\",\"seconds\":$((SECONDS - t0)),\"log\":\"$log\"}")
  else
    printf 'FAIL  %-28s %ss\n' "$name" "$((SECONDS - t0))"
    fails+=("$name"); echo "----- last lines of $name -----"; tail -n 25 "$log"; echo "-----"
    results+=("{\"stage\":\"$name\",\"status\":\"fail\",\"seconds\":$((SECONDS - t0)),\"log\":\"$log\"}")
  fi
}

# Type-checks src/web/ts and fails if the committed src/web/assets/*.js are not what it compiles to.
ts_build() {
  local out rc=0 f b; out="$(mktemp -d)"
  node_modules/.bin/tsc -p tsconfig.json --outDir "$out" || return 1
  # Line endings aside: a Windows checkout with core.autocrlf has the committed files in CRLF, tsc writes LF.
  for f in "$out"/*.js; do
    cmp <(tr -d '\r' <"$f") <(tr -d '\r' <"src/web/assets/$(basename "$f")") || { echo "stale: $(basename "$f"); run npm run build"; rc=1; }
  done
  for f in src/web/assets/*.js; do b="$(basename "$f" .js)"; [[ -f "src/web/ts/$b.ts" ]] || { echo "no source for $f"; rc=1; }; done
  return $rc
}

# Known advisories in Cargo.lock (.cargo/audit.toml lists the reasoned exceptions). Needs cargo-audit
# (`cargo install cargo-audit --locked`) and fetches the advisory list, so it is skipped, loudly,
# on a machine without the tool; an offline run is told apart from a real finding by its message.
advisories() {
  command -v cargo-audit >/dev/null || { echo "cargo-audit is not installed"; return "$SKIP"; }
  cargo audit --deny warnings --deny unsound --deny yanked 2>&1 && return 0
  return 1
}

# The mechanical half of /comment-audit: its own doctests, then to-do markers, doc pointers and the
# docs/README.md index of decisions.
comments() {
  env PYTHONDONTWRITEBYTECODE=1 "$PY" -m doctest tools/comment_check.py || return 1
  "$PY" tools/comment_check.py
}

js_syntax() { local rc=0 f; for f in src/web/assets/*.js tools/*.mjs; do node --check "$f" || rc=1; done; return $rc; }

stage "fmt"            cargo fmt --check
stage "clippy"         cargo clippy --all-targets -- -D warnings
stage "tests"          cargo test --all-targets
stage "typescript"     ts_build
stage "js syntax"      js_syntax
web_unit() { node tools/web_unit.mjs && node --test tests/ui/*.test.mjs; }
stage "web unit"       web_unit
stage "log checker"    env PYTHONDONTWRITEBYTECODE=1 "$PY" -m doctest tools/check_logs.py
stage "comments"       comments
if [[ "$mode" == "--full" || "$mode" == "--slow" ]]; then
  stage "build (debug)" cargo build
  stage "ui e2e"        node tools/ui_check.mjs
  stage "exposure"      "$PY" tools/exposure_check.py
  stage "advisories"    advisories
  stage "perf budget"   "$PY" tools/perf_check.py
  stage "screenshots"   "$PY" tools/shots_check.py
fi
[[ "$mode" == "--slow" ]] && stage "slow tests" cargo test --all-targets -- --ignored

# Machine-readable result, for a skill or a script to read instead of parsing the lines above.
summary="$LOGDIR/summary.json"
{ printf '{"mode":"%s","failed":%d,"stages":[' "${mode:-quick}" "${#fails[@]}"; (IFS=,; printf '%s' "${results[*]}"); printf ']}\n'; } >"$summary"

echo
echo "summary: $summary"
if ((${#fails[@]})); then echo "REGRESSION: ${#fails[@]} stage(s) failed: ${fails[*]}"; echo "full logs: $LOGDIR"; exit 1; fi
echo "all stages passed"
