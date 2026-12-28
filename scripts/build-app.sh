#!/usr/bin/env bash
# Build hdir.app around a built hdir-gui (macOS, HDIR-304).
#
#   scripts/build-app.sh <path to hdir-gui> <output dir>
#
# Writes <output dir>/hdir.app, replacing one that is there, and nothing else.
# The signature is ad hoc: the app is made on the computer that runs it.
set -euo pipefail

if [ $# -ne 2 ]; then
    echo "usage: $0 <path to hdir-gui> <output dir>" >&2
    exit 2
fi
bin=$1
out=$2
# an exported CDPATH would send `cd` elsewhere, and print the folder
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)

[ -f "$bin" ] || { echo "$0: no such program: $bin" >&2; exit 1; }
version=$(awk -F'"' '/^\[/ { package = ($0 == "[package]") }
    package && /^version[ \t]*=/ { print $2; exit }' "$root/Cargo.toml")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
    { echo "$0: no version in $root/Cargo.toml" >&2; exit 1; }

# TMPDIR by name: macOS mktemp alone does not read it, and a build sandbox
# (Homebrew) gives its own
work=$(mktemp -d "${TMPDIR:-/tmp}/hdir-app.XXXXXX")
staged=
old=
cleanup() {
    rm -rf "$work" ${staged:+"$staged"}
    [ -n "$old" ] && { [ -e "$old" ] || [ -L "$old" ]; } || return 0
    # set aside, and the new one did not take its place: back it goes
    if [ -e "$out/hdir.app" ] || [ -L "$out/hdir.app" ]; then
        rm -rf "$old"
    else
        mv "$old" "$out/hdir.app"
    fi
}
trap cleanup EXIT
app=$work/hdir.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$work/hdir.iconset"

# a file, not a link: codesign does not sign a bundle whose program is a link
cp "$bin" "$app/Contents/MacOS/hdir-gui"
chmod 755 "$app/Contents/MacOS/hdir-gui"

for size in 16 32 128 256 512; do
    for scale in 1 2; do
        name=icon_${size}x${size}
        [ "$scale" = 1 ] || name=$name@2x
        px=$((size * scale))
        sips -z "$px" "$px" "$root/assets/hdir.png" \
            --out "$work/hdir.iconset/$name.png" >/dev/null
    done
done
iconutil -c icns -o "$app/Contents/Resources/hdir.icns" "$work/hdir.iconset"
# the license of the font in the program
cp "$root/assets/fonts/OFL.txt" "$app/Contents/Resources/D2Coding-OFL.txt"

cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleExecutable</key>
    <string>hdir-gui</string>
    <key>CFBundleIconFile</key>
    <string>hdir.icns</string>
    <key>CFBundleIdentifier</key>
    <string>io.github.hunchulchoi.hdir</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>hdir</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.utilities</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST

plutil -lint "$app/Contents/Info.plist" >/dev/null
# last: nothing in the bundle may change after it is signed
codesign --force --sign - "$app"

# into the output folder under another name (that move may copy), checked
# there, and only then in place of the old one
mkdir -p "$out"
staged=$out/.hdir.app.$$
rm -rf "$staged"
mv "$app" "$staged"
codesign --verify --strict "$staged"
if [ -e "$out/hdir.app" ] || [ -L "$out/hdir.app" ]; then
    old=$out/.hdir.app.old.$$
    rm -rf "$old"
    mv "$out/hdir.app" "$old"
fi
mv "$staged" "$out/hdir.app"
[ -z "$old" ] || rm -rf "$old"
echo "$out/hdir.app"
