#!/bin/sh
# Make a signed apt repository out of .deb files:
#   sh scripts/apt-repo.sh <dir with .deb files> <new repository dir> <key id>
# Needs dpkg-dev, apt-utils and gpg with the secret key.
set -eu

debs=${1:?usage: apt-repo.sh DEB_DIR REPO_DIR KEY}
repo=${2:?usage: apt-repo.sh DEB_DIR REPO_DIR KEY}
key=${3:?usage: apt-repo.sh DEB_DIR REPO_DIR KEY}
[ ! -e "$repo" ] || { echo "$repo exists" >&2; exit 1; }
mkdir -p "$repo/pool"
cp "$debs"/*.deb "$repo/pool/"
cd "$repo"
for arch in amd64 arm64; do
  dir=dists/stable/main/binary-$arch
  mkdir -p "$dir"
  dpkg-scanpackages --arch "$arch" pool > "$dir/Packages"
  [ -s "$dir/Packages" ] || { echo "no package for $arch" >&2; exit 1; }
  gzip -9nk "$dir/Packages"
done
apt-ftparchive \
  -o APT::FTPArchive::Release::Origin=hdir \
  -o APT::FTPArchive::Release::Label=hdir \
  -o APT::FTPArchive::Release::Suite=stable \
  -o APT::FTPArchive::Release::Codename=stable \
  -o APT::FTPArchive::Release::Architectures='amd64 arm64' \
  -o APT::FTPArchive::Release::Components=main \
  release dists/stable > Release.tmp
mv Release.tmp dists/stable/Release
gpg --batch --yes --local-user "$key" --clearsign -o dists/stable/InRelease dists/stable/Release
gpg --batch --yes --local-user "$key" --armor --detach-sign -o dists/stable/Release.gpg dists/stable/Release
gpg --batch --export "$key" > hdir.gpg
[ -s hdir.gpg ]
