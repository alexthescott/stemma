#!/usr/bin/env bash
# Builds Stemma.app and the disk image it ships in. Used by .github/workflows/release.yml.
#
#   packaging/macos/make-dmg.sh <version> <stemma> <ffmpeg-dir> <out-dir>
#
# <stemma> is the universal binary; <ffmpeg-dir> holds universal ffmpeg and ffprobe and
# LICENSE.ffmpeg.txt (packaging/ffmpeg/build.sh, then lipo). Writes
# <out-dir>/stemma-<version>-macos-universal.dmg.
#
# The app is signed ad hoc (Apple Silicon runs nothing unsigned), not with a Developer ID:
# macOS asks the person to choose Open Anyway once (the text file in the disk image says how).
set -euo pipefail

version="${1:?version}"
bin="${2:?the stemma binary}"
ff="${3:?the folder with ffmpeg and ffprobe}"
out="${4:?an output folder}"
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
app="$stage/Stemma.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
sed "s/@VERSION@/$version/g" "$here/Info.plist" > "$app/Contents/Info.plist"
cp "$bin" "$app/Contents/MacOS/stemma"
cp "$ff/ffmpeg" "$ff/ffprobe" "$app/Contents/MacOS/"
chmod 755 "$app/Contents/MacOS/"*
cp "$here/Stemma.icns" "$app/Contents/Resources/"
cp "$root/LICENSE" "$app/Contents/Resources/LICENSE.txt"
cp "$ff/LICENSE.ffmpeg.txt" "$app/Contents/Resources/"
[[ -f "$root/dist/THIRD_PARTY_LICENSES.txt" ]] && cp "$root/dist/THIRD_PARTY_LICENSES.txt" "$app/Contents/Resources/"

# The helpers first, then the bundle, which seals them and Info.plist into stemma's signature.
for helper in ffmpeg ffprobe; do
  codesign --force --sign - --identifier "app.stemma.$helper" "$app/Contents/MacOS/$helper"
done
codesign --force --sign - --identifier app.stemma "$app"
codesign --verify --strict --verbose=2 "$app"

dmg_root="$stage/dmg"
mkdir "$dmg_root"
mv "$app" "$dmg_root/"
ln -s /Applications "$dmg_root/Applications"
cp "$here/If macOS won't open Stemma.txt" "$dmg_root/"

mkdir -p "$out"
dmg="$out/stemma-$version-macos-universal.dmg"
rm -f "$dmg"
hdiutil create -quiet -volname "Stemma $version" -srcfolder "$dmg_root" -fs HFS+ \
  -format UDZO -imagekey zlib-level=9 "$dmg"
echo "$dmg"
