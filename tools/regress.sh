#!/usr/bin/env bash
# Regression battery. Everything runs against throwaway data in temp dirs on spare ports;
# it never touches the live store or port 9000.
#
#   tools/regress.sh           quick: fmt, clippy, unit+integration tests, JS syntax
#   tools/regress.sh --full    quick + headless-browser UI check (tools/ui_check.mjs)
#   tools/regress.sh --slow    full + the #[ignore]d slow tests (e.g. >4 GiB files)
#
# Prints one PASS/FAIL line per stage and a summary; exits non-zero if any stage failed.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
mode="${1:-}"
fails=()
LOGDIR="$(mktemp -d)"

stage() { # name, command...
  local name="$1"; shift
  local log="$LOGDIR/${name// /_}.log"
  local t0=$SECONDS
  if "$@" >"$log" 2>&1; then
    printf 'PASS  %-28s %ss\n' "$name" "$((SECONDS - t0))"
  else
    printf 'FAIL  %-28s %ss\n' "$name" "$((SECONDS - t0))"
    fails+=("$name"); echo "----- last lines of $name -----"; tail -n 25 "$log"; echo "-----"
  fi
}

js_syntax() { local rc=0 f; for f in src/web/assets/*.js tools/*.mjs; do node --check "$f" || rc=1; done; return $rc; }

stage "fmt"            cargo fmt --check
stage "clippy"         cargo clippy --all-targets -- -D warnings
stage "tests"          cargo test --all-targets
stage "js syntax"      js_syntax
if [[ "$mode" == "--full" || "$mode" == "--slow" ]]; then
  stage "build (debug)" cargo build
  stage "ui e2e"        node tools/ui_check.mjs
fi
[[ "$mode" == "--slow" ]] && stage "slow tests" cargo test --all-targets -- --ignored

echo
if ((${#fails[@]})); then echo "REGRESSION: ${#fails[@]} stage(s) failed: ${fails[*]}"; echo "full logs: $LOGDIR"; exit 1; fi
echo "all stages passed"
