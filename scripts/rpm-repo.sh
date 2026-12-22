#!/bin/sh
# Make a signed dnf repository out of .rpm files:
#   sh scripts/rpm-repo.sh <dir with .rpm files> <new repository dir> <key id> <url it is served at>
# Needs rpm (rpmsign), createrepo_c and gpg with the secret key.
set -eu

usage='usage: rpm-repo.sh RPM_DIR REPO_DIR KEY URL'
rpms=${1:?$usage}
repo=${2:?$usage}
key=${3:?$usage}
url=${4:?$usage}
[ ! -e "$repo" ] || { echo "$repo exists" >&2; exit 1; }
for arch in x86_64 aarch64; do
  ls "$rpms"/*."$arch".rpm > /dev/null || { echo "no package for $arch" >&2; exit 1; }
done
mkdir -p "$repo/packages"
cp "$rpms"/*.rpm "$repo/packages/"
cd "$repo"
# Ubuntu's rpm looks for a gpg2 that is not there
rpmsign --define "_gpg_name $key" --define "__gpg $(command -v gpg)" --addsign packages/*.rpm
for f in packages/*.rpm; do
  [ -n "$(rpm -qp --nosignature --qf '%{RSAHEADER:pgpsig}' "$f" | grep -i 'key id')" ] || { echo "$f is not signed" >&2; exit 1; }
done
createrepo_c --quiet .
gpg --batch --yes --local-user "$key" --armor --detach-sign -o repodata/repomd.xml.asc repodata/repomd.xml
gpg --batch --armor --export "$key" > hdir.asc
[ -s hdir.asc ]
cat > hdir.repo <<REPO
[hdir]
name=hdir
baseurl=$url
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=$url/hdir.asc
REPO
