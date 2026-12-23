#!/bin/sh
# Write the winget manifests of a release, for a pull request to
# https://github.com/microsoft/winget-pkgs:
#   sh scripts/winget-manifest.sh <version> <the release's zip> <out dir>
# The files go to <out dir>/manifests/h/hunchulchoi/hdir/<version>, as there.
# HDIR_ZIP_URL replaces the download address (to try them before a release).
set -eu

version=${1:?usage: winget-manifest.sh VERSION ZIP OUT_DIR}
zip=${2:?usage: winget-manifest.sh VERSION ZIP OUT_DIR}
out=${3:?usage: winget-manifest.sh VERSION ZIP OUT_DIR}
printf '%s\n' "$version" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+' ||
  { echo "not a version: $version" >&2; exit 1; }
name=hdir-$version-x86_64-pc-windows-msvc.zip
[ "$(basename -- "$zip")" = "$name" ] || { echo "not $name: $zip" >&2; exit 1; }
repo=https://github.com/hunchulchoi/hdir
url=${HDIR_ZIP_URL:-$repo/releases/download/v$version/$name}
if command -v sha256sum > /dev/null; then sum=sha256sum; else sum='shasum -a 256'; fi
# (read from stdin: no name, and no mark for an odd one, before the sum)
sha=$($sum < "$zip" | cut -d ' ' -f 1 | tr '[:lower:]' '[:upper:]')
[ "${#sha}" -eq 64 ] || { echo "no checksum of $zip" >&2; exit 1; }

id=hunchulchoi.hdir
schema=1.10.0
dir=$out/manifests/h/hunchulchoi/hdir/$version
mkdir -p "$dir"

head_of() {
  printf '# yaml-language-server: $schema=https://aka.ms/winget-manifest.%s.%s.schema.json\n\n' "$1" "$schema"
  printf 'PackageIdentifier: %s\nPackageVersion: %s\n' "$id" "$version"
}
end_of() { printf 'ManifestType: %s\nManifestVersion: %s\n' "$1" "$schema"; }

{
  head_of version
  echo 'DefaultLocale: en-US'
  end_of version
} > "$dir/$id.yaml"

{
  head_of installer
  cat <<YAML
MinimumOSVersion: 10.0.17763.0
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
- RelativeFilePath: hdir.exe
  PortableCommandAlias: hdir
- RelativeFilePath: hdir-gui.exe
  PortableCommandAlias: hdir-gui
Commands:
- hdir
- hdir-gui
Installers:
- Architecture: x64
  InstallerUrl: $url
  InstallerSha256: $sha
YAML
  end_of installer
} > "$dir/$id.installer.yaml"

{
  head_of defaultLocale
  cat <<YAML
PackageLocale: en-US
Publisher: hunchulchoi
PublisherUrl: https://github.com/hunchulchoi
PublisherSupportUrl: $repo/issues
PackageName: hdir
PackageUrl: $repo
License: MIT
LicenseUrl: $repo/blob/v$version/LICENSE
ShortDescription: Dual-panel file manager for the terminal, in the style of Mdir
Description: |-
  hdir is a keyboard-driven dual-panel file manager in the style of the DOS
  file manager Mdir, with previews, search, archives, batch renaming and
  panels on ssh servers. hdir-gui is the same in a window of its own.
Tags:
- cli
- file-manager
- mdir
- rust
- ssh
- terminal
- tui
ReleaseNotesUrl: $repo/releases/tag/v$version
YAML
  end_of defaultLocale
} > "$dir/$id.locale.en-US.yaml"

{
  head_of locale
  cat <<YAML
PackageLocale: ko-KR
ShortDescription: Mdir 스타일의 터미널용 듀얼 패널 파일 관리자
Description: |-
  도스 시절 Mdir을 닮은, 키보드로 쓰는 듀얼 패널 파일 관리자입니다. 미리보기,
  찾기, 압축 파일, 일괄 이름 변경, ssh 서버 패널을 지원합니다. hdir-gui는 같은
  화면을 별도의 창에 띄웁니다.
YAML
  end_of locale
} > "$dir/$id.locale.ko-KR.yaml"
echo "$dir"
