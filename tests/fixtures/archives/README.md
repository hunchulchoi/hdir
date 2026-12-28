# Archive fixtures (HDIR-463)

Small real archives, so the readers are not only tested against archives made
by the same libraries. They hold made-up text only: no user names, no home
paths. The files inside are "한글 파일.txt" (`hello egg and 7z`), "폴더 a/b.txt"
(`inside the folder`), an empty `empty.txt` and `numbers.txt` (`seq 1 200`),
all but the link dated 2026-01-02 03:04:05 UTC.

| File | Made by |
|---|---|
| `plain.egg` | macegg (macOS): `macegg -o plain.egg "한글 파일.txt" "폴더 a" empty.txt numbers.txt` |
| `solid.7z` | 7-Zip 23.01 (Alpine package `7zip`): `7zz a -snl -ms=on`, the four above and `link`, a symbolic link to "한글 파일.txt" |
| `locked.7z` | the same 7-Zip: `7zz a -psecret` of "한글 파일.txt" |
| `hidden.7z` | the same 7-Zip: `7zz a -psecret -mhe=on` of "한글 파일.txt" |

Split EGG sets and broken archives are built by the tests (a volume of a real
set is at least 64 KiB).
