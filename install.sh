#!/usr/bin/env bash
# Installs Stemma on macOS or Linux (a Raspberry Pi included) from a published release.
#
#   curl -fsSL https://github.com/alexthescott/stemma/releases/latest/download/install.sh | bash
#   ./install.sh [--version 0.2.0] [--no-start]
#
# What it does, in order: picks the download for this computer, checks it against the release's
# SHA256SUMS, unpacks it in a new empty folder, and runs `stemma install`, which copies the program
# to ~/.local/bin and starts it at login. It never uses sudo and never touches a store or a folder.
# Nothing runs until you run this script.
set -euo pipefail

REPO="${STEMMA_REPO:-alexthescott/stemma}"
version=""
start=1
while [[ $# -gt 0 ]]; do
  case "$1" in
    --version) version="${2:?--version needs a number, e.g. 0.2.0}"; shift 2 ;;
    --no-start) start=0; shift ;;
    -h|--help) sed -n '2,11p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

case "$(uname -s)" in
  Darwin) platform="macos-universal" ;;
  Linux)
    case "$(uname -m)" in
      x86_64|amd64) platform="linux-x86_64" ;;
      aarch64|arm64) platform="linux-aarch64" ;;
      *) die "no download for this processor ($(uname -m)); build from source instead (see the README)" ;;
    esac ;;
  *) die "this script is for macOS and Linux; on Windows use install.ps1" ;;
esac

command -v curl >/dev/null || die "curl is needed"
if command -v sha256sum >/dev/null; then sha() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null; then sha() { shasum -a 256 "$1" | cut -d' ' -f1; }
else die "sha256sum or shasum is needed to check the download"; fi

if [[ -n "${STEMMA_RELEASE_URL:-}" ]]; then
  base="$STEMMA_RELEASE_URL"   # for testing against a local folder; not for normal use
elif [[ -n "$version" ]]; then
  base="https://github.com/$REPO/releases/download/v${version#v}"
else
  base="https://github.com/$REPO/releases/latest/download"
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

say "Finding the download for $platform..."
curl -fsSL "$base/SHA256SUMS" -o "$work/SHA256SUMS" || die "could not read $base/SHA256SUMS (is there a published release?)"
line="$(grep -E "  stemma-[0-9][^ ]*-$platform\.tar\.gz\$" "$work/SHA256SUMS" | head -n1)" || true
[[ -n "$line" ]] || die "this release has no download for $platform"
expected="${line%% *}"
file="${line##* }"

say "Downloading $file..."
curl -fL --progress-bar "$base/$file" -o "$work/$file"
actual="$(sha "$work/$file")"
[[ "$actual" == "$expected" ]] || die "the download does not match its checksum; not installing it"
say "Checksum matches."

mkdir "$work/unpacked"
tar -xzf "$work/$file" -C "$work/unpacked"
bin="$work/unpacked/stemma/stemma"
[[ -x "$bin" ]] || die "the download has no program in it"

# macOS marks downloaded programs; one fetched by curl is not marked, but a copy from a browser is.
if [[ "$(uname -s)" == "Darwin" ]]; then xattr -dr com.apple.quarantine "$bin" 2>/dev/null || true; fi

if [[ $start -eq 1 ]]; then
  "$bin" install
else
  "$bin" install --no-load
fi
