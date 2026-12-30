#!/usr/bin/env python3
"""Write a release into a Homebrew formula of the tap (HDIR-532):

  python3 -I scripts/brew-formula.py <formula.rb> <version> <source url> <its sha256> [<bottle.json>...]

The source, and one line for each bottle that `brew bottle --json` described.
The bottles and the revision that were there go: they belong to the version
before. Without a bottle brew builds from the source. Nothing is written when
something does not fit.
"""

import json
import os
import re
import sys

URL = r"(?:https|file)://[A-Za-z0-9._/:+~-]+"


def no(why):
    sys.exit(f"brew-formula.py: {why}")


def bottles(name, version, files):
    """The `bottle do` block, or nothing."""
    roots, tags = set(), {}
    for path in files:
        with open(path, encoding="utf-8") as f:
            described = json.load(f)
        for full, one in described.items():
            if full.rsplit("/", 1)[-1] != name:
                no(f"{path} is about {full}, not {name}")
            if one["formula"]["pkg_version"] != version:
                no(f"{path} is version {one['formula']['pkg_version']}, not {version}")
            bottle = one["bottle"]
            if bottle["rebuild"] != 0:
                no(f"{path}: rebuild {bottle['rebuild']}")
            roots.add(bottle["root_url"])
            for tag, of in bottle["tags"].items():
                if tag in tags:
                    no(f"{tag} is there twice")
                cellar = of.get("cellar", bottle.get("cellar", ""))
                if cellar in ("any", "any_skip_relocation"):
                    cellar = f":{cellar}"
                elif re.fullmatch(r"/[A-Za-z0-9/]+", cellar):
                    cellar = f'"{cellar}"'
                else:
                    no(f"{path}: cellar {cellar!r}")
                if not re.fullmatch(r"[a-z0-9_]+", tag):
                    no(f"{path}: tag {tag!r}")
                if of["filename"] != f"{name}-{version}.{tag}.bottle.tar.gz":
                    no(f"{path}: file name {of['filename']!r}")
                if not re.fullmatch(r"[0-9a-f]{64}", of["sha256"]):
                    no(f"{path}: sha256 {of['sha256']!r}")
                tags[tag] = (cellar, of["sha256"])
    if not tags:
        return []
    if len(roots) != 1 or not re.fullmatch(URL, *roots):
        no(f"root_url: {sorted(roots)}")
    wide = max(len(c) for c, _ in tags.values()) + 1
    long = max(map(len, tags)) + 1
    lines = ["", "  bottle do", f'    root_url "{roots.pop()}"']
    # as brew orders them: Apple's processors first
    for tag in sorted(tags, key=lambda t: (not t.startswith("arm64_"), t)):
        cellar, sha256 = tags[tag]
        lines.append(f'    sha256 cellar: {cellar + ",":{wide}} {tag + ":":{long}} "{sha256}"')
    return [*lines, "  end"]


def main(path, version, url, sha256, *files):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        no(f"not a version: {version}")
    if not re.fullmatch(URL, url) or not re.search(rf"[v-]{re.escape(version)}\.tar\.gz$", url):
        no(f"not a url of {version}: {url!r}")
    if not re.fullmatch(r"[0-9a-f]{64}", sha256):
        no(f"not a sha256: {sha256!r}")
    file = os.path.basename(path)
    with open(path, encoding="utf-8") as f:
        text = f.read()
    text = re.sub(r"\n  bottle do\n(?:    [^\n]*\n)*  end\n", "", text, count=1)
    text = re.sub(r"^  revision [0-9]+\n", "", text, flags=re.M)
    lines = text.split("\n")

    def only(shape, count=1):
        found = [i for i, line in enumerate(lines) if re.fullmatch(shape, line)]
        if len(found) != count:
            no(f"{file}: {len(found)} lines like {shape!r}")
        return found[0] if found else None

    only(r"\s*bottle do.*", 0)
    lines[only(r'  url "[^"]*"')] = f'  url "{url}"'
    lines[only(r'  sha256 "[^"]*"')] = f'  sha256 "{sha256}"'
    # (one that goes on in the next line is not known here)
    after = only(r"  license .*[^\[({,]") + 1
    lines[after:after] = bottles(file.removesuffix(".rb"), version, files)
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(lines))


if len(sys.argv) < 5:
    sys.exit(__doc__)
main(*sys.argv[1:])
