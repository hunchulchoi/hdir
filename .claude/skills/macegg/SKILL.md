---
name: macegg
description: macOS에서 macegg로 EGG(알집) 압축 파일을 만들고, 정한 크기로 나누고, 푸는 방법. "egg로 압축", "egg로 묶어줘", "4메가씩 나눠서", "분할 압축", ".vol1.egg 풀기", 폐쇄망으로 hdir 설치본을 옮길 묶음을 만들 때 사용.
---

# macegg: EGG 만들기, 나누기, 풀기

`macegg`는 macOS 전용 명령이다([hunchulchoi/macegg](https://github.com/hunchulchoi/macegg), `./install.sh`로 `~/.local/bin`에 설치). 풀기는 `unegg`가 맡는다. 먼저 `command -v macegg unegg`로 둘 다 있는지 본다. 없으면 설치할지 사용자에게 묻는다.

## 명령

```sh
macegg -o out.egg 폴더              # 하나로 압축
macegg -s 4000000 -o out.egg 폴더   # 4 MB씩: out.vol1.egg, out.vol2.egg, …
macegg -o out.egg a.txt 폴더        # 여러 개를 하나로
unegg -l out.vol1.egg               # 목록
unegg -q -C 풀곳 out.vol1.egg       # 풀기 (나눈 것은 vol1을 준다)
macegg -x -C 풀곳 out.vol1.egg      # 같은 일. 암호는 -p
```

`macegg`는 만든 파일의 경로를 한 줄에 하나씩 출력한다. 실패하면 종료 코드가 0이 아니고, 만들던 파일은 지운다.

## 나누는 크기

- `4m`은 4 × 1024 × 1024 = 4,194,304바이트다. `k`와 `g`도 1024 단위다.
- "4메가"처럼 전송 제한이 있으면 `-s 4000000`으로 자른다. 어느 쪽으로 세도 제한을 넘지 않는다.
- 가장 작은 크기는 65,536바이트다.

## 넣기 전에 볼 것

- **숨김 파일도 들어간다.** `.env`, `.git`, 키 파일까지 그대로 들어간다. 밖으로 보낼 묶음은 필요한 것만 새 임시 폴더에 복사해서 만들고, `find 폴더 -type f`로 확인한다.
- **심볼릭 링크는 알림 없이 빠진다.** 링크 자체를 인자로 주면 폴더 링크는 실패한다. `find 폴더 -type l`로 먼저 본다.
- **실행 권한은 남지 않는다.** 스크립트를 넣었으면 푼 뒤 `chmod +x`가 필요하다고 알린다. 권한이나 링크가 중요하면 tar로 묶어 그 파일을 넣는다.
- `.DS_Store`, `__MACOSX`, `.localized`, `._*`은 빠진다. 빈 폴더와 한글 이름은 남는다.
- 64 MiB를 넘는 파일은 압축하지 않고 그대로 담는다. 크면 먼저 zip이나 xz로 줄인다.
- 암호를 걸어 만들 수는 없다.
- 같은 이름이 있으면 덮어쓰지 않고 `out 2.egg`처럼 번호를 붙인다. 출력된 경로를 보고 옛 파일과 헷갈리지 않는다.

## 만든 뒤 확인 (항상)

다시 풀어서 원본과 비교한다. 종료 코드만 보고 됐다고 하지 않는다.

```sh
T=$(mktemp -d)
unegg -q -C "$T" out.vol1.egg && diff -r 폴더 "$T/폴더" && echo SAME
```

링크를 뺀 폴더라면 `diff`가 그 링크를 다르다고 알린다. 조각이 하나라도 없으면 `unexpected EOF`로 실패한다.

사용자에게는 이것을 알린다: 만든 경로와 조각 수, 조각을 모두 한 폴더에 두고 `vol1`을 열 것, 들어 있는 것.

## 폐쇄망용 hdir 설치 묶음

릴리스 파일을 받아 해시를 맞춘 뒤 묶는다. 서버에서는 EGG를 풀기 어려우니 Windows에서 풀어 rpm을 옮기는 것으로 안내한다.

```sh
V=0.1.57; T=$(mktemp -d); mkdir "$T/dl"; cd "$T/dl"
gh release download v$V --repo hunchulchoi/hdir -p '*x86_64.rpm' -p '*windows-msvc.zip*' -p SHA256SUMS
grep 'x86_64.rpm' SHA256SUMS | shasum -a 256 -c - && shasum -a 256 -c ./*.zip.sha256
D="$T/pack/hdir-$V"; mkdir -p "$D/windows" "$D/rocky8"
unzip -q ./*.zip -d "$D/windows" && cp ./*.rpm "$D/rocky8/"
cd "$T/pack" && macegg -s 4000000 -o ~/Downloads/hdir-$V-windows-rocky8.egg "hdir-$V"
```

- rpm은 RHEL·Rocky·Alma 8 이상(glibc 2.28)에서 쓴다. 인터넷 없이 설치: `sudo rpm -Uvh hdir-<버전>-1.x86_64.rpm`.
- 설치되는지는 컨테이너에서 본다: `docker run --rm --platform linux/amd64 --network none -v "$T/dl":/dl:ro rockylinux/rockylinux:8.5 sh -c 'rpm -i /dl/*.rpm && hdir --version'`.
- 폐쇄망에서는 설정 파일에 `offline_mode = true`를 두면 업데이트 확인을 하지 않는다.
- 다른 곳의 프로그램을 함께 넣을 때는 공식 배포처에서 받아 해시를 맞추고, 라이선스 글도 넣는다.
