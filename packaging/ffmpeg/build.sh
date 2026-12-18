#!/usr/bin/env bash
# Builds the ffmpeg and ffprobe that ship inside Stemma's packages, from FFmpeg's own source:
# LGPL only (no --enable-gpl, no --enable-nonfree), no network protocols, nothing picked up from
# the build machine but zlib, and statically linked where the platform allows. LAME (LGPL, also
# built here from pinned source) is linked in for mp3 conversion (docs/spec.md §6a). Used by
# .github/workflows/release.yml; runs the same on a developer's machine.
#
#   packaging/ffmpeg/build.sh <target> <out-dir>
#
# <target>: macos-arm64, macos-x86_64 (built on either Mac), linux (this machine's processor),
# windows-x86_64 (cross-built on Linux with mingw-w64; Windows on Arm runs it emulated).
# Writes <out-dir>/ffmpeg[.exe], ffprobe[.exe] and LICENSE.ffmpeg.txt.
#
# Needs: curl, a C compiler, make, nasm (for x86), pkg-config; for windows-x86_64 the
# mingw-w64 and libz-mingw-w64-dev packages.
set -euo pipefail

VERSION=9.1
# Checked against FFmpeg's release signature (key FCF9 86EA 15E6 E293 A564 4F10 B432 2F04 D676
# 58D8) when pinned; the hash keeps every later build on the same bytes.
SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
LAME_VERSION=3.100
# The hash of the release tarball on SourceForge, the same one distributions pin.
LAME_SHA256=ddfe36cab873794038ae2c1210557ad34857a4b6bdc515785d1da9e175b1da1e

target="${1:?target: macos-arm64, macos-x86_64, linux or windows-x86_64}"
out="${2:?an output folder}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# fetch <url> <file> <sha256>: refuses anything but the pinned bytes.
fetch() {
  curl -fsSL "$1" -o "$2"
  local got
  if command -v sha256sum >/dev/null; then got="$(sha256sum "$2" | cut -d' ' -f1)"
  else got="$(shasum -a 256 "$2" | cut -d' ' -f1)"; fi
  [[ "$got" == "$3" ]] || { echo "$(basename "$2") does not match its pinned hash" >&2; exit 1; }
}
tarball="$work/ffmpeg-$VERSION.tar.xz"
fetch "https://ffmpeg.org/releases/ffmpeg-$VERSION.tar.xz" "$tarball" "$SHA256"
tar -xJf "$tarball" -C "$work"
lame_tarball="$work/lame-$LAME_VERSION.tar.gz"
fetch "https://downloads.sourceforge.net/project/lame/lame/$LAME_VERSION/lame-$LAME_VERSION.tar.gz" \
  "$lame_tarball" "$LAME_SHA256"
tar -xzf "$lame_tarball" -C "$work"
deps="$work/deps"

jobs="$( (command -v nproc >/dev/null && nproc) || sysctl -n hw.ncpu)"

# build_lame [configure args...]: a static libmp3lame into $deps, the encoder only.
build_lame() {
  (cd "$work/lame-$LAME_VERSION" &&
    ./configure --prefix="$deps" --enable-static --disable-shared --disable-frontend \
      --disable-decoder --disable-gtktest "$@" >/dev/null &&
    make -j"$jobs" >/dev/null && make install >/dev/null)
}

cd "$work/ffmpeg-$VERSION"

# What Stemma's previews use: every built-in decoder and demuxer, the AAC encoder, the MP4
# muxer, JPEG and PNG for thumbnails, scaling; and for conversions, PCM in wav and LAME's mp3
# encoder. Everything else is in FFmpeg itself; nothing outside it is linked but zlib (PNG,
# TIFF) and LAME. The one input device kept, lavfi, makes test tones
# and images (Stemma's tests use it); no file is ever read as one.
# Never add --enable-gpl or --enable-nonfree: the check after configure refuses such a build.
common=(
  --enable-static --disable-shared
  --disable-autodetect --enable-zlib
  --disable-network --disable-ffplay --disable-doc --disable-debug
  --disable-indevs --enable-indev=lavfi --disable-outdevs
  --extra-version=stemma
  --enable-libmp3lame --extra-cflags="-I$deps/include"
)
lame_ld="-L$deps/lib"
exe=""
case "$target" in
  macos-arm64|macos-x86_64)
    arch="${target#macos-}"
    export MACOSX_DEPLOYMENT_TARGET=11.0
    flags="-arch $arch -mmacosx-version-min=11.0"
    extra=()
    [[ "$(uname -m)" == "$arch" ]] || extra=(--enable-cross-compile --target-os=darwin)
    [[ "$arch" == arm64 ]] && extra+=(--arch=aarch64) || extra+=(--arch=x86_64)
    [[ "$arch" == arm64 ]] && lame_host=aarch64-apple-darwin || lame_host=x86_64-apple-darwin
    build_lame --host="$lame_host" CC="clang $flags"
    ./configure "${common[@]}" "${extra[@]}" --cc="clang $flags" --cxx="clang++ $flags" \
      --extra-ldflags="$flags $lame_ld"
    ;;
  linux)
    build_lame
    # Fully static: runs on any Linux of this processor, whatever its C library version.
    ./configure "${common[@]}" --pkg-config-flags=--static --extra-ldflags="-static $lame_ld"
    ;;
  windows-x86_64)
    build_lame --host=x86_64-w64-mingw32
    ./configure "${common[@]}" --enable-cross-compile --target-os=mingw32 --arch=x86_64 \
      --cross-prefix=x86_64-w64-mingw32- --pkg-config=pkg-config \
      --extra-ldflags="-static $lame_ld"
    exe=".exe"
    ;;
  *) echo "unknown target: $target" >&2; exit 2 ;;
esac

if grep -q '^CONFIG_GPL=yes' ffbuild/config.mak; then
  echo "this build would be GPL; Stemma ships LGPL builds only" >&2; exit 1
fi
make -j"$jobs" ffmpeg"$exe" ffprobe"$exe" >/dev/null
for p in ffmpeg ffprobe; do
  cp "$p$exe" "$out/"
  [[ -n "$exe" ]] || strip "$out/$p" 2>/dev/null || true
done
{
  echo "ffmpeg and ffprobe $VERSION, built from https://ffmpeg.org/releases/ffmpeg-$VERSION.tar.xz"
  echo "(sha256 $SHA256) with packaging/ffmpeg/build.sh in Stemma's source, unmodified."
  echo "They include LAME $LAME_VERSION (https://lame.sourceforge.io), built from"
  echo "lame-$LAME_VERSION.tar.gz (sha256 $LAME_SHA256), unmodified."
  echo "Both are licensed under the GNU Lesser General Public License 2.1 or later, below."
  echo "You may replace them with any other build: Stemma runs whichever ffmpeg it finds beside it."
  echo
  cat COPYING.LGPLv2.1
} > "$out/LICENSE.ffmpeg.txt"
"$out/ffmpeg$exe" -hide_banner -version 2>/dev/null | head -n1 || true
