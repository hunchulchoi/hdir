#!/bin/sh
# Build an RPM package from a finished release build. Run on the oldest
# system the package is for (Rocky Linux 8), on its architecture:
#   cargo build --release --locked && sh scripts/build-rpm.sh <version> <out dir>
# Needs rpm-build.
set -eu

version=${1:?usage: build-rpm.sh VERSION OUT_DIR}
out=${2:?usage: build-rpm.sh VERSION OUT_DIR}
case $version in
  *[!0-9.]* | '') echo "not a plain version: $version" >&2; exit 1 ;;
esac
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
bin=$repo/target/release/hdir
built=$("$bin" --version)
[ "$built" = "hdir $version" ] || { echo "the binary says '$built', not $version" >&2; exit 1; }
mkdir -p "$out"
out=$(CDPATH='' cd -- "$out" && pwd)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/SOURCES"
cp "$bin" "$repo/LICENSE" "$repo/themes/THIRD_PARTY_LICENSES.md" "$repo"/shell/hdir.bash "$repo"/shell/hdir.zsh "$repo"/shell/hdir.fish "$work/SOURCES/"
# rpmbuild finds the C library version the binary needs by itself
cat > "$work/hdir.spec" <<SPEC
%global debug_package %{nil}
Name: hdir
Version: $version
Release: 1
Summary: Mdir-style dual-panel TUI file manager
License: MIT
URL: https://github.com/hunchulchoi/hdir
Recommends: openssh-clients
Suggests: rsync

%description
A two-panel file manager for the terminal with a DOS look, a trash view,
file search, archives, and remote panels over SSH.

%prep
cp %{_sourcedir}/LICENSE .
cp %{_sourcedir}/THIRD_PARTY_LICENSES.md .

%install
install -D -m 755 %{_sourcedir}/hdir %{buildroot}%{_bindir}/hdir
for f in bash zsh fish; do
  install -D -m 644 %{_sourcedir}/hdir.\$f %{buildroot}%{_datadir}/hdir/shell/hdir.\$f
done

%files
%license LICENSE
%license THIRD_PARTY_LICENSES.md
%{_bindir}/hdir
%{_datadir}/hdir
SPEC
rpmbuild -bb --quiet --define "_topdir $work" "$work/hdir.spec"
cp "$work"/RPMS/*/*.rpm "$out/"
