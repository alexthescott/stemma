#!/usr/bin/env bash
# Builds Stemma from this folder and installs it (macOS, Linux, Raspberry Pi). Use it when there is no
# download for your computer, or when you would rather build what you run.
#
#   tools/build-install.sh [--yes] [--no-start]
#
# Needs Rust. If it is missing, the script says so and, with your OK (or --yes), installs it with
# rustup into your own home folder: no sudo. The first build takes several minutes (about ten on a
# Raspberry Pi); later ones are quick. Then it runs `stemma install` from the new build.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

yes=0; start=1
for a in "$@"; do
  case "$a" in
    --yes|-y) yes=1 ;;
    --no-start) start=0 ;;
    -h|--help) sed -n '2,9p' "$0"; exit 0 ;;
    *) echo "unknown option: $a" >&2; exit 2 ;;
  esac
done

# rustup keeps Rust under ~/.cargo; Homebrew's rustup keeps it elsewhere.
export PATH="$HOME/.cargo/bin:/opt/homebrew/opt/rustup/bin:$PATH"

if ! command -v cargo >/dev/null; then
  echo "Rust is not installed. It is the program that turns Stemma's source into an app."
  if [[ $yes -ne 1 ]]; then
    read -r -p "Install it now with rustup (into ~/.cargo, no sudo)? [y/N] " answer
    [[ "$answer" =~ ^[Yy] ]] || { echo "Stopped. Install Rust from https://rustup.rs, then run this again."; exit 1; }
  fi
  command -v curl >/dev/null || { echo "error: curl is needed to fetch rustup" >&2; exit 1; }
  curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi

if [[ "$(uname -s)" == "Linux" ]] && ! command -v cc >/dev/null; then
  echo "error: a C compiler is needed. On Raspberry Pi OS or Debian: sudo apt install build-essential" >&2
  exit 1
fi

cargo build --release --locked
bin="target/release/stemma"
[[ -x "$bin" ]] || { echo "error: the build did not produce $bin" >&2; exit 1; }
if [[ $start -eq 1 ]]; then "$bin" install; else "$bin" install --no-load; fi
