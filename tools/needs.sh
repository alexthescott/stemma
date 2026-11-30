#!/usr/bin/env bash
# Says which checks a change needs, from the files it touches. Read-only.
#
#   tools/needs.sh [BASE]     compare the working tree and HEAD against BASE (default: main)
#
# Prints one line per check: the command to run and the reason. Prints nothing extra when nothing
# beyond the quick battery is needed. The rules are the ones the skills state in prose.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
base="${1:-main}"
files="$( { git diff --name-only "$base"...HEAD 2>/dev/null; git diff --name-only HEAD; git ls-files --others --exclude-standard; } | sort -u)"
[[ -n "$files" ]] || { echo "no changes against $base"; exit 0; }

has() { grep -Eq "$1" <<<"$files"; }
why() { grep -E "$1" <<<"$files" | head -3 | tr '\n' ' '; }

echo "tools/regress.sh                 always (quick battery before any commit)"
if has '^src/(web|server)/'; then
  echo "tools/regress.sh --full          src/web or src/server changed: $(why '^src/(web|server)/')"
fi
if has '^src/(server|identity)/|^docs/hosting\.md$|\.toml$'; then
  echo "tools/exposure_check.py          routing, auth, headers or hosting changed: $(why '^src/(server|identity)/|^docs/hosting\.md$|\.toml$')"
fi
if has '^src/web/(ts|assets)/|^src/web/.*\.(css|html)$'; then
  echo "/screenshots                     web UI changed, so README images may be stale (CLAUDE.md 12.8): $(why '^src/web/')"
  echo "python3 tools/shots_check.py     after the screenshots are regenerated"
fi
if has '^src/db/'; then
  echo "(migration)                      src/db changed: migrations are append-only; /redeploy runs them on the node"
fi
if has '^tests/it/hygiene\.rs$'; then :; elif has '^src/.*\.rs$'; then
  echo "cargo test --test it hygiene     Rust changed: unsafe, Command::new, format!-built SQL and URL literals are pinned per file"
fi
if has '^(src|tools|tests)/.*\.(rs|ts|mjs|py|sh)$'; then
  echo "/comment-audit                   source changed: prune narration, move rationale to docs/decisions/ (before a PR)"
fi
if has '^src/model/|^src/store/|^docs/(spec|encoding)\.md$'; then
  echo "(ask the owner)                  file-format commitment area (spec 4 and 5): $(why '^src/(model|store)/|^docs/(spec|encoding)\.md$')"
fi
if has '^src/web/ts/'; then
  echo "npm run build                    src/web/ts changed: commit the generated assets/*.js with it"
fi
exit 0
