# The font in `hdir-gui`

D2Coding (NAVER) as patched by [Nerd Fonts](https://github.com/ryanoasis/nerd-fonts) v3.5.1, which adds the file icons and names the family `D2KodingLigature Nerd Font Mono`. hdir does not change the two files; they are those of `D2Coding.zip` of that release:

| File | SHA-256 |
|---|---|
| `D2Coding.zip` (the archive) | `8d1597b1537afdc8f2f7c75036a8224bc837e6c248062b80013a13258258541d` |
| `D2KodingLigatureNerdFontMono-Regular.ttf` | `7cb0d9ff115ce2de495cfc42768781268652d99548be26f43a9c14f9e566c485` |
| `D2KodingLigatureNerdFontMono-Bold.ttf` | `a6635d892bed813bda81427c1859dd766c502894baf82113dae6454deb8735d5` |

License: SIL Open Font License 1.1, [OFL.txt](OFL.txt) as it comes with that archive. The files themselves say "Copyright (c) 2015-2016 NHN Corporation. All rights reserved. Font designed by FONTRIX Inc." The archive is the one `scripts/install.sh` installs for terminals.

Only the feature `gui` compiles the files in (`src/gui/fontset.rs`). The terminal program `hdir` does not hold them.
