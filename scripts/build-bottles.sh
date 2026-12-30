#!/usr/bin/env bash
# Build the Homebrew bottles of hdir and hdir-gui for the macOS this runs on,
# and install them as brew will (HDIR-532).
#
#   scripts/build-bottles.sh <version> <source url> <its sha256> <root url> <out dir>
#
# <root url>: where the bottles will be, for `brew bottle`. For each formula
# <out dir> gets <name>-<version>.<tag>.bottle.tar.gz and what describes it,
# ...bottle.json. It changes the formulas and the packages of the Homebrew it
# finds: for a computer that is thrown away.
set -euo pipefail

if [ $# -ne 5 ]; then
    echo "usage: $0 <version> <source url> <its sha256> <root url> <out dir>" >&2
    exit 2
fi
if [ "${GITHUB_ACTIONS:-}" != true ]; then
    echo "$0: runs in GitHub Actions only: it changes the Homebrew of the computer" >&2
    exit 1
fi
version=$1 url=$2 sha256=$3 root=$4
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
mkdir -p "$5"
out=$(CDPATH= cd -- "$5" && pwd)
export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_ANALYTICS=1

brew --version
brew tap hunchulchoi/tap
# (older versions of brew do not ask)
commands=$(brew commands --quiet)
if grep -qx trust <<< "$commands"; then brew trust --tap hunchulchoi/tap; fi
tap=$(brew --repository hunchulchoi/tap)
formula() { python3 -I "$here/brew-formula.py" "$tap/Formula/$1.rb" "$version" "$url" "$sha256" "${@:2}"; }

for name in hdir hdir-gui; do
    formula "$name"
    # for any computer of this kind, not only for this processor
    brew install --build-bottle "hunchulchoi/tap/$name"
    brew test "hunchulchoi/tap/$name"
    work=$(mktemp -d)
    (cd "$work" && brew bottle --json --no-rebuild --root-url="$root" "hunchulchoi/tap/$name")
    # brew writes `name--version`, and asks for `name-version`
    for f in "$work/$name--$version".*; do
        base=${f##*/}
        mv "$f" "$out/$name-${base#"$name--"}"
    done
done
ls -l "$out"

for name in hdir hdir-gui; do
    jsons=("$out/$name-$version".*.bottle.json)
    [ "${#jsons[@]}" -eq 1 ] && [ -f "${jsons[0]}" ] || { echo "$0: bottles of $name: ${jsons[*]}" >&2; exit 1; }
    # from this folder instead of the release
    try=$(mktemp -d)/$name.json
    python3 -I - "${jsons[0]}" "file://$out" "$try" <<'PY'
import json, sys
one = json.load(open(sys.argv[1]))
for v in one.values():
    v["bottle"]["root_url"] = sys.argv[2]
json.dump(one, open(sys.argv[3], "w"))
PY
    formula "$name" "$try"
    brew uninstall "hunchulchoi/tap/$name"
    SECONDS=0
    brew install "hunchulchoi/tap/$name"
    echo "$name: installed in $SECONDS s"
    poured=$(brew info --json=v2 "hunchulchoi/tap/$name" |
        python3 -I -c 'import json, sys; print(json.load(sys.stdin)["formulae"][0]["installed"][0]["poured_from_bottle"])')
    [ "$poured" = True ] || { echo "$0: $name was built from the source" >&2; exit 1; }
    brew test "hunchulchoi/tap/$name"
done
# The formula installs without the app too, and 0.1.42 went out so: here it has
# to be there.
app=$(brew --prefix hunchulchoi/tap/hdir-gui)/hdir.app
/usr/bin/codesign --verify --strict --verbose "$app"
[ "$("$app/Contents/MacOS/hdir-gui" --version)" = "hdir $version" ]
