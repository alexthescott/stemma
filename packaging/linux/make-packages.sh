#!/usr/bin/env bash
# Builds the Linux .deb and AppImage. Used by .github/workflows/release.yml; runs on any x86_64
# Linux with dpkg-deb (both processors' packages are made there).
#
#   packaging/linux/make-packages.sh <version> <x86_64|aarch64> <stemma> <ffmpeg-dir> <out-dir>
#
# <ffmpeg-dir> holds that processor's ffmpeg, ffprobe and LICENSE.ffmpeg.txt
# (packaging/ffmpeg/build.sh linux). Writes stemma-<version>-linux-<arch>.deb and .AppImage.
#
# Neither starts anything when installed: opening Stemma (the menu entry, or `stemma launch`)
# sets up the background service for the person who opens it, as `stemma install` does.
set -euo pipefail

version="${1:?version}"
arch="${2:?x86_64 or aarch64}"
bin="${3:?the stemma binary}"
ff="${4:?the folder with ffmpeg and ffprobe}"
out="${5:?an output folder}"
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
mkdir -p "$out"
out="$(cd "$out" && pwd)"

# Pinned: the AppImage tool and the runtime it puts in front of the image (static, so the
# AppImage runs without libfuse2).
TOOL_URL=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
TOOL_SHA=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-$arch"
case "$arch" in
  x86_64)  deb_arch=amd64; RUNTIME_SHA=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
  aarch64) deb_arch=arm64; RUNTIME_SHA=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
  *) echo "unknown processor: $arch" >&2; exit 2 ;;
esac

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fetch() { # url sha file
  curl -fsSL "$1" -o "$3"
  [[ "$(sha256sum "$3" | cut -d' ' -f1)" == "$2" ]] || { echo "$1 does not match its pinned hash" >&2; exit 1; }
}

# Laid out as /usr: stemma in bin, its ffmpeg in lib/stemma (where it looks), the menu entry and
# icon where desktops find them.
lay_out() { # root
  install -Dm755 "$bin" "$1/usr/bin/stemma"
  install -Dm755 "$ff/ffmpeg" "$1/usr/lib/stemma/ffmpeg"
  install -Dm755 "$ff/ffprobe" "$1/usr/lib/stemma/ffprobe"
  install -Dm644 "$here/stemma.desktop" "$1/usr/share/applications/stemma.desktop"
  install -Dm644 "$here/stemma.png" "$1/usr/share/icons/hicolor/512x512/apps/stemma.png"
  install -Dm644 "$root/LICENSE" "$1/usr/share/doc/stemma/LICENSE"
  install -Dm644 "$ff/LICENSE.ffmpeg.txt" "$1/usr/share/doc/stemma/LICENSE.ffmpeg.txt"
  if [[ -f "$root/dist/THIRD_PARTY_LICENSES.txt" ]]; then
    install -Dm644 "$root/dist/THIRD_PARTY_LICENSES.txt" "$1/usr/share/doc/stemma/THIRD_PARTY_LICENSES.txt"
  fi
}

# .deb
deb="$work/deb"
lay_out "$deb"
mkdir -p "$deb/DEBIAN"
size_kb="$(du -sk "$deb/usr" | cut -f1)"
cat > "$deb/DEBIAN/control" <<CONTROL
Package: stemma
Version: $version
Architecture: $deb_arch
Maintainer: Stemma <https://github.com/alexthescott/stemma/issues>
Installed-Size: $size_kb
Depends: libc6 (>= 2.17)
Section: sound
Priority: optional
Homepage: https://github.com/alexthescott/stemma
Description: versioned file hub for musicians and artists
 Keeps every version of your sessions, audio and artwork in a store on your
 own drive, with a web page for browsing, playing and comparing them, and
 syncs folders between your computers. No cloud, no telemetry.
 .
 Open Stemma from your applications menu (or run `stemma launch`) to set it up.
CONTROL
dpkg-deb --root-owner-group -Zxz --build "$deb" "$out/stemma-$version-linux-$arch.deb" >/dev/null

# AppImage
app="$work/Stemma.AppDir"
lay_out "$app"
cp "$here/stemma.desktop" "$app/stemma.desktop"
cp "$here/stemma.png" "$app/stemma.png"
cat > "$app/AppRun" <<'APPRUN'
#!/bin/sh
# Opened with no command (a double-click), it does what the menu entry does.
here="$(dirname "$(readlink -f "$0")")"
[ "$#" -eq 0 ] && set -- launch
exec "$here/usr/bin/stemma" "$@"
APPRUN
chmod 755 "$app/AppRun"
fetch "$TOOL_URL" "$TOOL_SHA" "$work/appimagetool"
fetch "$RUNTIME_URL" "$RUNTIME_SHA" "$work/runtime"
chmod +x "$work/appimagetool"
APPIMAGE_EXTRACT_AND_RUN=1 ARCH="$arch" "$work/appimagetool" --no-appstream \
  --runtime-file "$work/runtime" "$app" "$out/stemma-$version-linux-$arch.AppImage" >/dev/null
ls -la "$out"
