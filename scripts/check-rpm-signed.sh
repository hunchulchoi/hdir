#!/bin/sh
# Fail when one of the .rpm files has no signature (HDIR-470):
#   sh scripts/check-rpm-signed.sh <file.rpm>...
# Needs rpm. It does not say whose signature it is: `rpm -K` does, with the key.
set -eu

[ $# -gt 0 ] || { echo 'usage: check-rpm-signed.sh RPM...' >&2; exit 1; }
bad=0
for f in "$@"; do
  id=$(rpm -qp --nosignature --qf '%{RSAHEADER:pgpsig}' "$f" | grep -i 'key id') || id=
  if [ -z "$id" ]; then
    echo "$f is not signed" >&2
    bad=1
  fi
done
exit "$bad"
