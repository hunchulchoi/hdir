#!/bin/sh
# Build a Debian package from a finished release build. Run on Debian or
# Ubuntu, on the architecture the package is for:
#   cargo build --release --locked && sh scripts/build-deb.sh <version> <out dir>
# Needs dpkg-dev (dpkg-shlibdeps).
set -eu

version=${1:?usage: build-deb.sh VERSION OUT_DIR}
out=${2:?usage: build-deb.sh VERSION OUT_DIR}
case $version in
  [0-9]*) ;;
  *) echo "not a Debian version: $version" >&2; exit 1 ;;
esac
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
bin=$repo/target/release/hdir
built=$("$bin" --version)
[ "$built" = "hdir $version" ] || { echo "the binary says '$built', not $version" >&2; exit 1; }
arch=$(dpkg --print-architecture)
mkdir -p "$out"
out=$(CDPATH='' cd -- "$out" && pwd)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/debian/hdir
install -D -m 755 "$bin" "$root/usr/bin/hdir"
for f in bash zsh fish; do
  install -D -m 644 "$repo/shell/hdir.$f" "$root/usr/share/hdir/shell/hdir.$f"
done
install -D -m 644 "$repo/LICENSE" "$root/usr/share/doc/hdir/copyright"
install -D -m 644 "$repo/themes/THIRD_PARTY_LICENSES.md" "$root/usr/share/doc/hdir/THIRD_PARTY_LICENSES.md"

# the C library version the binary needs
printf 'Source: hdir\n\nPackage: hdir\nArchitecture: any\n' > "$work/debian/control"
depends=$(cd "$work" && dpkg-shlibdeps -O debian/hdir/usr/bin/hdir | sed -n 's/^shlibs:Depends=//p')
[ -n "$depends" ] || { echo "dpkg-shlibdeps found nothing" >&2; exit 1; }

mkdir -m 755 "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<CONTROL
Package: hdir
Version: $version
Architecture: $arch
Maintainer: hunchulchoi <hunchulchoi@users.noreply.github.com>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $depends
Recommends: openssh-client
Suggests: rsync
Section: utils
Priority: optional
Homepage: https://github.com/hunchulchoi/hdir
Description: Mdir-style dual-panel TUI file manager
 A two-panel file manager for the terminal with a DOS look, a trash view,
 file search, archives, and remote panels over SSH.
CONTROL
dpkg-deb --root-owner-group -Zxz --build "$root" "$out/hdir_${version}_${arch}.deb"
