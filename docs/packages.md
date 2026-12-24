# 패키지 창 (HDIR-340)

설치된 패키지를 보고 업그레이드, 삭제, 검색, 설치하는 도구 창이다. brew, apt, dnf는 이 컴퓨터와 ssh 패널의 서버에서, winget은 이 컴퓨터(Windows)에서만 쓴다.

하지 않는 것: 버전 고정(pin, hold), 저장소(tap, PPA) 관리, `purge`와 `autoremove`, snap, flatpak, pacman, npm, cargo, 원격 Windows.

## 1. 화면과 키

```
┌ 패키지 · brew · 이 컴퓨터 · 124개 · 업데이트 2개 ───────────┐
│   이름            설치됨      새 버전     종류               │
│ * freetds         1.6.5       1.6.6       formula            │
│   zulu@8          8.0.504     8.0.514     cask               │
│   ripgrep         15.1.0                  formula            │
└──────────────────────────────────────────────────────────────┘
```

글자 키만 쓴다. 사용자의 터미널은 F, Alt, Ctrl 키를 거의 넘기지 않는다. 지금은 보기와 바꾸기(업그레이드, 삭제, 색인)까지 있고, 아래 표의 '뒤 PR' 키(검색해서 설치)는 아직 없다.

| 키 | 동작 |
|---|---|
| `/` | 거르기 |
| `s` `>` `<`, `=` | 다음·이전 정렬 기준(업데이트, 이름, 종류), 방향 |
| Space | 여러 개 선택 |
| `m` | 관리자 바꾸기 (둘 이상일 때) |
| `r` | 다시 읽기 |
| `f` | 전체 화면 |
| Enter | 모든 정보를 아래에 보기 |
| `y` | 이름 복사 |
| Esc | 자세히 닫기, 거르기 지우기, 닫기 |
| `u`, `U` | 선택한 것(없으면 커서), 전부 업그레이드 |
| `d` | 삭제 |
| `i` | 검색해서 설치, Enter를 눌렀을 때만 검색 (뒤 PR) |
| `R` | 색인 새로 받기 |

- 업데이트할 수 있는 것이 위에 온다.
- 거르기는 이름과 설명을 본다. 이름(ID)이 맞는 것이 먼저이고 설명만 맞는 것은 뒤에 온다.
- 선택은 ID 단위다(업그레이드 명령이 ID를 쓴다). 여러 버전이 설치된 ID는 모든 줄이 표시되고, 제목의 개수는 표시된 줄 수다.
- hdir를 끝내면 읽던 명령을 죽이고 최대 0.5초 기다린다.
- 여는 곳은 명령 팔레트, 도구 그룹 `\ x a`, `[keys.bind]`의 `packages`다. F9 메뉴에는 다른 도구 창처럼 넣지 않는다. 기본 단축키는 없다.
- 창은 HDIR-335의 가운데 모달 위에 만든다.

## 2. 읽기

작업 스레드에서, 창을 열 때와 `r`, `m`(관리자 바꾸기)과 변경 뒤에만 읽는다. 저절로 다시 읽지 않는다. brew의 목록은 패키지 124개에 약 570 KB, 0.8초였다(2026-12-24, 이 맥).

| 관리자 | 설치됨 | 새 버전 | 검색 |
|---|---|---|---|
| brew | `brew info --json=v2 --installed` | `brew outdated --json=v2` | `brew search --formula`, `--cask` |
| apt | `dpkg-query -W -f=...` | `apt list --upgradable` | `apt-cache search` |
| dnf | `rpm -qa --qf ...` | `dnf -q --setopt=*.skip_if_unavailable=False check-update` | `dnf -q search` |
| winget | `winget list` | 같은 표의 Available 열 | `winget search` |

- 새 버전을 읽지 못해도 목록은 보이고, 그 이유를 창에 적는다. "업데이트 없음"으로 보이지 않게 한다.
- brew: 읽을 때 `HOMEBREW_NO_AUTO_UPDATE=1`. `PATH`의 절대 경로 폴더, 그다음 `update::BREW_PREFIXES`의 `bin`에서 찾는다. 상대 경로 폴더는 찾지 않는다. 연 폴더의 `brew`를 실행하지 않기 위해서다.
- 새 버전은 `brew update`로 마지막에 받은 tap과 API를 기준으로 한다(읽을 때는 `HOMEBREW_NO_AUTO_UPDATE=1`). 오래 받지 않았으면 업데이트가 보이지 않을 수 있다. `$(brew --repository)/.git/FETCH_HEAD`의 수정 시각이 7일 이상이면 안내한다. `brew update`는 새 것이 없어도 이 파일을 건드린다. 실패한 `update`도 건드릴 수 있고, 파일이 없으면 안내하지 않는다. 읽을 때마다 명령 둘(`brew --repository`, `date`)이 더 실행된다.
- 짧은 이름이 여러 패키지에 맞아 어느 것인지 모르는 새 버전은 표시하지 않고 몇 줄인지 안내한다.
- 새 버전은 `outdated` 명령의 답만 믿는다. `info`의 `outdated`와 `versions.stable`에는 리비전(`_1`)이 없다.
- 관리자 찾기: brew는 프로그램 하나, apt는 `apt-get`과 `dpkg-query`, dnf는 `dnf`와 `rpm`이 모두 있어야 한다. macOS는 brew가 처음, Linux는 시스템의 것이 처음이다. 서버에서는 한 번의 왕복으로 찾는다.
- apt와 dnf는 이 컴퓨터에서도 `LC_ALL=C`로 읽는다. 서버에서는 모든 낱말을 따옴표로 싸고, 출력은 16 MiB까지만 받고, 취소하면 서버의 명령도 끝난다. 연결이 끊기면 그 이유를 알리는 오류이지 "관리자 없음"이 아니다.
- apt의 설치됨: 상태가 `installed`(트리거 대기 포함)인 것과 설치가 끝나지 않은 것(`half-installed`, `unpacked`, `half-configured`, 몇 개인지 안내). 이름은 시스템 아키텍처와 `all`은 `libc6`, 그 밖은 `libc6:i386`이고 명령에도 이대로 넣는다. 고정(pinned)은 같은 조회의 `${db:Status-Want}`가 `hold`인 것이다. `apt-mark showhold`와 같은 목록이라 명령을 따로 실행하지 않는다.
- dnf의 설치됨: `gpg-pubkey`는 뺀다. 여러 버전이 설치된 패키지(kernel)는 여러 줄이고, 새 버전은 마지막 줄에만 표시한다. 그 줄들은 `id`가 같아 `versions_of_id`가 2 이상이다. 삭제는 이를 거절한다.
- dnf의 종료 코드 100은 "업데이트 있음", 0은 없음이다. 100인데 찾은 것이 없으면 안내한다. `check-update`는 만료된 메타데이터를 스스로 내려받으므로 네트워크를 쓴다. `-y`를 붙이지 않고 stdin을 닫아, 질문하거나 키를 들이지 않는다. 시간 제한은 180초다.
- 서버의 `PATH`에서 `/`로 시작하지 않는 폴더는 뺀다. 종료 코드 255나 신호는 서버의 스크립트가 끝까지 돌았다는 표시가 없을 때만 연결 끊김이다.
- 서버에서 취소하면 hdir가 시작한 프로그램만 죽인다. 그 프로그램이 시작한 것은 남을 수 있다. 읽기에는 충분하지만, 바꾸는 단계(3, 4)는 이 방법으로 실행하거나 멈추지 않고 터미널에서 실행해야 한다.
- 알아보지 못한 새 버전 줄이 있으면 창에 몇 줄인지 적는다.

### 잰 것 (2026-12-24, 일회용 컨테이너: apt 2.8.3, dnf 4.14, dnf 5.4)

| apt 명령 | 빠뜨리는 것 |
|---|---|
| `apt-get -s upgrade` | 보류, 새 의존성이 필요한 것, 다른 것을 지워야 하는 것, 단계 배포(phasing)로 미뤄진 것 |
| `apt-get -s --with-new-pkgs upgrade` | 보류, 지워야 하는 것 |
| `apt-get -s dist-upgrade` | 보류 |
| `apt list --upgradable` | 없음 |

- 그래서 `apt list`를 쓴다. "stable CLI가 아니다"라는 경고가 stderr에 나오지만 종료 코드는 0이고, root가 아니어도 된다. 소스 목록이 깨졌으면 100과 `E:` 줄이다. 형식이 바뀌어 읽지 못하는 줄은 안내가 된다.
- apt의 색인을 한 번도 받지 않았으면 `apt list`는 종료 코드 0에 빈 목록이다. 그래서 `apt-get indextargets --format '$(FILENAME)' 'Created-By: Packages'`를 함께 묻는다. 받기 전에는 아무 줄도 없고, 받은 뒤에는 색인 파일이 나온다. 없으면 안내한다.
- 색인의 나이는 `/var/lib/apt/lists/partial`의 수정 시각이다. 새로 받은 것이 없어도 `apt-get update`마다 바뀐다(색인 파일의 시각은 저장소의 것이라 쓸 수 없다). 7일 이상이면 안내한다. 실패한 `update`도 이 시각을 바꾸므로, 접속하지 못한 지 오래된 것은 알 수 없다. 색인이 일부만 없는 것(저장소를 더한 뒤 받지 않음)도 알 수 없다.
- dnf의 나이는 안내하지 않는다. `check-update`가 만료된 것을 새로 받는다.
- `skip_if_unavailable=1`인 저장소에 접속하지 못하면 `dnf -q check-update`는 stderr에 아무 말 없이 그 저장소를 뺀다. 그래서 먼저 `--setopt=*.skip_if_unavailable=False`로 묻고, dnf 자신이 실패하면(종료 코드 1) 이 옵션 없이 다시 물어 "읽지 못한 저장소가 있음"을 처음의 이유와 함께 적는다. 시간 초과, 취소, 연결 끊김 뒤에는 다시 묻지 않는다.
- `dnf check-update`는 `Obsoleting Packages`(dnf5는 `Obsoleting packages`) 아래를 읽지 않는다. dnf5는 첫 줄이 `Upgrades`다. dnf 4의 긴 이름 줄바꿈은 터미널이 아닐 때 재현되지 않았지만, 들여쓴 줄은 앞 줄에 잇는다.
- dnf의 `versionlock`과 `exclude`로 막은 업데이트는 `check-update`에 나오지 않는다(dnf 4.14에서 확인). 어느 패키지인지는 표시하지 않고, `versionlock.list`(dnf 4), `versionlock.toml`(dnf5), `dnf.conf`와 `*.repo`의 `exclude`/`excludepkgs`에 내용이 있으면 안내한다. 보통은 일반 사용자도 읽을 수 있고, 있는데 읽을 수 없는 파일이나 폴더는 이름을 안내한다. 꺼 둔 저장소의 `exclude`나 꺼 둔 플러그인의 목록에도 안내가 뜬다.
- 남은 확인 (해당 PR에서): winget의 표는 화면 폭으로 줄을 맞추고, 앞뒤에 안내 줄이 붙으며, 머리말이 번역될 수 있다.

## 3. 바꾸기

모든 변경은 확인 창에 실제 명령과 서버 이름을 보인 뒤, hdir를 잠시 멈추고 터미널에서 실행한다. `App::run_update`와 같은 방식이다: `$ 명령`을 찍고, 홈 폴더에서 실행하고, 키를 기다린 뒤 목록을 다시 읽는다.

- `u`, `U`, `d`, `R`은 작업 스레드에서 `root_of`와 `preview`를 돌리고(그동안 '확인 중', Esc 취소) 확인 창을 연다. 다른 창이나 입력이 떠 있으면 닫힌 뒤에 연다. 창이 닫히거나 `m`으로 관리자를 바꾸면 확인과 창을 버린다. 그사이 다시 읽어도 명령은 누를 때의 것이다. 목록을 읽는 중에는 `u`, `U`, `d`, `R`을 받지 않는다(`dnf check-update`가 잠금을 쥘 수 있다). 묻기를 기다리는 확인은 목록을 다시 읽으면 버린다.
- 거르기 글자를 바꿀 때마다 커서는 첫 줄로 간다. 이름(ID)이 정확히 같은 것, 이름이 맞는 것, 설명만 맞는 것 순이다. Esc로 지우면 커서의 패키지에 남는다.
- `u`는 새 버전이 없다고 확인된 것(다 확인했고 잠긴 것이 없는데 새 버전이 없음)을 뺀다. 전부 그런 것이면 묻지 않고 '새 버전이 없음'을 적는다. 알 수 없는 것(`?`)은 묻는다.
- 창은 키보다 늦게 저절로 열리므로 모든 변경에서 '취소'가 골라져 있고 Enter만 누르면 취소다. '예'는 화살표, Tab, `y`로 고른 뒤 Enter다(`y` 말고 글자 단축키는 없다). 눌러 둔 Enter나 반복이 답하지 않게 잠시 Enter를 버리고, '예'는 마지막 키에서 300ms가 지나야 받는다. 거르기를 입력하는 동안에는 열지 않는다.
- 긴 이름 목록은 화면에 맞춰 줄이고 `… 외 N개`를 적는다. 그래도 들어가지 않거나 화면 크기가 바뀐 직후에는 '예'를 받지 않는다.
- 작업(복사 등)이 도는 중이면 업데이트 기능처럼 확인 창, 답, 실행에서 거절하고 남은 작업 창을 보인다.
- 성공한 결과는 `!` 없이 보통 색으로 적는다.
- 빨갛지 않은 확인 창에도 빨간 창과 같은 키 안내 줄이 있다.
- 명령마다 실행 직전에 미리 입력한 것을 버린다(관리자의 `[Y/n]`에 답하지 않게). 신호(Ctrl-C)로 끝나면 '중단됨', 서버의 255는 연결이 끊겼을 수 있고 일부만 실행됐을 수 있다고 적는다. 터미널 복귀에 실패하면 명령이 실행됐는지도 적는다.
- 실행 결과(종료 코드, 실패한 명령, 실행하지 않은 명령)와 거절한 이유는 창 위쪽에 적는다. 실행 뒤에는 선택을 지우고 다시 읽는다.
- `-y`와 약관 자동 동의는 넣지 않는다. 함께 지워질 패키지는 관리자의 질문에서 본다.
- apt와 dnf는 root가 아니면 `sudo`를 붙인다. 서버는 `ssh -t`다. brew는 `sudo`로 실행하지 않는다.
- 삭제의 확인은 빨간 창이고 Enter만 누르면 취소다.
- `hdir-gui`에는 터미널이 없다. 명령만 보이고(`update::Plan::in_front`와 같은 규칙), `y`로 명령 전체를 한 줄에 하나씩 클립보드에 복사한다.
- hdir 자신: 업그레이드는 업데이트 기능(HDIR-268)으로 보내고, 삭제는 hdir를 골랐거나 시험 실행에 hdir가 함께 지워진다고 나오면 막는다(아래 '함께 지워지는 것'). winget의 전체 업그레이드는 `--all` 대신 hdir를 뺀 ID마다 한 명령씩이다. Windows는 실행 중인 exe를 바꿀 수 없다.

### 명령 (`packages_change.rs`)

| | brew | apt | dnf |
|---|---|---|---|
| 업그레이드 | `brew upgrade --formula\|--cask -- 이름…` | `apt-get -o APT::Cmd::Pattern-Only=true install --only-upgrade -- 이름+…` | `dnf upgrade -- 이름.arch…` |
| 전부 | `brew upgrade` | `apt-get upgrade --with-new-pkgs` | `dnf upgrade` |
| 삭제 | `brew uninstall --formula\|--cask -- …` | `apt-get -o … remove -- 이름-…` | `dnf remove -- …` |
| 설치 | `brew install --formula\|--cask -- …` | `apt-get -o … install -- 이름+` | `dnf install -- …` |
| 색인 | `brew update` | `apt-get update` | `dnf makecache --refresh` |

- formula와 cask는 명령을 나눈다. `--refresh`가 없으면 `makecache`는 만료되지 않은 것을 그대로 둔다.
- root인지 모르면 `sudo`를 붙인다(`root_of`: `id -u`).
- 고정, 보류한 것은 업그레이드에서 빼고 알린다. 삭제는 관리자가 판단한다.
- 한 `id`로 여러 버전이 설치된 것(dnf의 kernel)의 삭제는 거절한다. 셸에서 직접 지운다.
- brew의 formula는 목록에 한 줄이라 여러 버전을 알 수 없고, `brew uninstall`은 기본 버전만 지운다.
- hdir(우리 tap의 `hdir`, `hdir-gui`, apt와 dnf의 `hdir`)는 삭제를 고르면 요청 전체를 거절하고(brew의 이름은 대소문자를 가리지 않는다), 업그레이드는 명령에서 빼고 `hdir`로 알린다.
- 전부 업그레이드: 명령에 넣을 수 없는 이름에 새 버전이 있거나 brew에 hdir의 새 버전이 있으면, 관리자의 전체 업그레이드 대신 쓸 수 있는 것을 이름으로 부르고 뺀 이름을 `unusable`, `hdir`로 알린다. 새 버전이 하나도 없으면 명령이 없다(`nothing_outdated`). 새 버전을 다 읽지 못한 목록(`Listing.checked`가 거짓: 읽기 실패, 잘림, 시간 초과, 알아보지 못한 줄, 읽지 못한 저장소, apt 색인이 없거나 있는지 확인하지 못함. 오래된 색인 같은 안내는 아니다)에서는 "업데이트 없음"이라 하지 않고 거절한다(`Refused::Unchecked`). 알려진 새 버전이 있으면 업그레이드하고 `unchecked`로 알린다. dnf의 `check-update`에 섞이는 알려진 안내 줄(subscription-manager, 메타데이터 확인 시각 등, 줄의 처음으로 판단)은 알아보지 못한 줄로 세지 않는다. versionlock, exclude가 있거나 그 파일을 읽지 못하면 거절하지 않고 `held_back`으로 알려, 창이 "잠긴 패키지에 새 버전이 있을 수 있음"이라 적는다. apt의 hold와 brew의 pin은 새 버전 목록에 나오므로 `pinned`로 알린다. apt와 dnf는 hdir도 함께 올린다. Linux는 실행 중인 파일을 바꿔도 되고, 빼려면 hold나 `--exclude`가 필요하다.
- apt의 `upgrade`는 새 패키지가 필요한 업데이트를 남긴다. `--with-new-pkgs`는 새 패키지를 설치해 올리고, 지워야 하는 것은 남긴다(아무것도 지우지 않는다).
- 화면의 글은 `서버 X에서 실행:`과 `$ 명령`이다(`shown_lines`). 셸이 다르게 읽을 낱말은 따옴표로 싸서 그대로 붙여 넣을 수 있다. 서버는 `server_argv`가 만드는 `ssh -t`다. 모든 낱말을 따옴표로 싸고, 로그인 폴더(홈)에서 실행하고, 읽기와 같은 `PATH`를 쓰되 `LC_ALL`은 바꾸지 않는다.
- 이 컴퓨터에서는 `LocalRunner::terminal_argv`가 만든 것을 실행한다. 읽을 때처럼 찾은 절대 경로를 넣어, `PATH`가 짧아도(Dock에서 띄운 경우) brew가 실행된다.

### 잰 것: 없는 이름 (2026-12-24, 일회용 컨테이너: apt 2.4.15, 2.6.2, 2.8.4, dnf 4.14, dnf5 5.4)

- `apt-get`은 찾지 못한 이름에 `.` 등이 있으면 정규식으로 읽는다. `remove tre.`는 수십 개를 고르고 `install lib.z`는 많은 패키지를 설치하려 한다. `name:arch`도 같다. 끝의 `+`, `-`는 동작이다: `remove tre+`는 `tre` 설치, `install tree-`는 `tree` 삭제다.
- `-o APT::Cmd::Pattern-Only=true`를 주면 정규식을 쓰지 않는다. 이름 뒤에 동작(`+`, `-`)을 항상 붙이면 `g++` 같은 이름도 그대로다(`g++-`는 `g++` 삭제). 둘을 함께 쓰면 없는 이름은 "Unable to locate"이고 다른 패키지를 건드리지 않는다. apt 2.0보다 앞선 판에서는 확인하지 않았다.
- 자동 설치 표시는 `install --only-upgrade` 뒤에도 남는다.
- dnf의 `name.arch`는 없으면 "No match"다. provides로 다른 것을 고르는 것은 arch 없는 이름이었다(`install webserver`는 httpd나 caddy, `remove vi`는 dnf 4에서 vim-minimal). 저장소의 provides(EL9 13만, Fedora 54만 줄)에 `.arch`로 끝나는 것은 없었다.
- `dnf remove`는 쓰지 않게 된 의존성도 함께 지운다(dnf의 기본값). 질문에 보인다. `apt-get remove`는 남긴다.
- brew는 `--` 뒤를 이름으로만 읽는다(`cli/parser.rb`).

### 함께 지워지는 것 (`preview`)

확인 창을 열기 전에 관리자의 시험 실행을 `sudo` 없이 돌린다. 결과는 `Names`(고른 것 말고 지워지는 것), `Unknown`(알 수 없음과 이유), `NotAsked`(시험 실행이 없는 변경)다. `Unknown`을 "더 지워지는 것 없음"으로 보이면 안 된다. `Names`에 hdir가 있으면 변경을 거절한다.

| | 시험 실행 | 대상 | 알 수 없는 경우 |
|---|---|---|---|
| apt | `apt-get -s …` | 삭제, 업그레이드, 전부, 설치 | 명령이 실패 |
| dnf | `dnf remove --assumeno --setopt=tsflags=test …` | 삭제 | dnf 4에서 root가 아님, 의존성 문제 |
| brew | `brew uninstall --dry-run …` | 삭제 | 다른 것이 쓰고 있어 brew가 거절, `--dry-run`이 없는 옛 brew |

- 그래서 hdir가 함께 지워지는 것을 막는 것은 시험 실행이 될 때뿐이다. dnf 4에서 일반 사용자(RHEL 9, Rocky 9의 보통 경우)는 막지 못하고, 관리자의 질문에서 목록을 보고 판단한다. dnf와 brew의 업그레이드, 설치에서 지워지는 것도 관리자의 질문에만 보인다. 시험 실행과 실제 실행 사이에 패키지 상태가 바뀔 수도 있다.
- hdir의 deb, rpm은 libc와 libgcc만 필요로 해서 다른 것을 지우다 함께 지워지는 일은 드물다.
- 잰 것: dnf5 5.4는 일반 사용자도 `--assumeno`로 표를 출력하고(종료 코드 1) 아무것도 바꾸지 않는다. dnf 4.14는 `--assumeno`, `tsflags=test`, `-C` 모두 root를 요구한다. `dnf.conf`에 `assumeyes=True`가 있어도 `--assumeno`가 이긴다. `tsflags=test`는 그래도 확정될 때를 위한 둘째 안전장치다.
- 잰 것: `apt-get -s`는 일반 사용자도 된다. `install --only-upgrade`도 충돌하는 패키지를 지울 수 있다. `-s upgrade`는 새 의존성이 필요한 것을 남기고, `--with-new-pkgs`는 그것을 올리며 지우지 않고, `dist-upgrade`만 지운다.
- 출력의 요약에 적힌 수와 읽은 줄 수가 다르면 `Unknown`이다. brew는 고른 것이 모두 `Would uninstall` 줄에 있고 모르는 모양의 줄이 없을 때만 읽는다. autoremove의 짧은 이름 `hdir`, `hdir-gui`는 누구의 것인지 알 수 없어 우리 것으로 보고 거절한다.
- brew는 쓰는 것이 있으면 지우지 않고 거절하므로 함께 지워지는 것은 자동 정리(autoremove)되는 의존성뿐이다.

## 3-1. 검색 (`packages_search.rs`, `packages_run::search`)

- brew: `brew search --formula -- 낱말`, `--cask`. brew는 비교할 때 `[a-z0-9@+]`만 남기고 `/…/`는 정규식이다. 그래서 그 글자만 남긴 한 낱말을 보낸다. 남는 것이 없으면(한글, `.*`) 실행하지 않는다. 그대로 보내면 모든 것이 맞는다. 설명은 읽지 않는다. `--desc`는 설명만 비교해 결과가 달라진다. 설치 여부는 `brew list --formula|--cask --full-name -1`.
- apt: `apt-cache search -- 낱말…` (모든 낱말이 맞아야 한다. 각각 대소문자를 가리지 않는 POSIX 확장 정규식(ERE)이라 이스케이프한다). 이름만(`--names-only`)은 0.96초, 설명까지는 1.24초였고 결과는 `tree` 223개와 669개였다. 기능으로 찾을 수 있게 설명까지 찾고, 이름이 같은 것, 그렇게 시작하는 것, 포함하는 것을 위에 둔다.
- dnf: `dnf -q search -- 낱말…`. 낱말은 glob이라 `()[]{}\*?|^$`를 뺀다(dnf5는 `(`에서 오류). 글자나 숫자가 없는 낱말은 버린다. dnf 4는 `--` 뒤에도 `-`로 시작하는 낱말을 옵션으로 읽어 `*낱말*`로 보낸다. 만료된 메타데이터를 내려받으므로 시간 제한은 180초다.
- 500개에서 자르고 전체 수를 알린다. brew의 한 글자(`a`)는 8877개였다.
- 맞는 것이 없으면 빈 목록이다. brew는 종료 코드 1과 `No formulae or casks found`, 그 밖의 실패는 오류다. dnf 4.14와 5.4는 `-q`에서 종료 코드 0에 두 스트림 모두 비어 있다(`-q`가 없으면 stderr에 `No matches found.`). 종료 코드 1의 판은 두 스트림에서 이 말을 찾는다.
- 안내: 100자에서 검색어를 자름, 관리자가 찾을 수 있는 글자가 없어 검색하지 않음("맞는 것 없음"과 다르다), 출력이 16 MiB에 닿아 잘림.

## 4. 이름

관리자가 출력한 이름은 믿지 않는다. 관리자마다 허용하는 글자를 검사하고, 통과하지 못한 패키지는 보이기만 하고 명령에 넣지 않는다.

- brew: `[A-Za-z0-9@+._-]`, 조각 하나 또는 셋(`user/tap/name`). 조각은 `-`나 `.`으로 시작하지 않고, `.rb`로 끝나지 않는다(brew가 파일로 본다).
- apt: `name` 또는 `name:arch`. 이름은 `[A-Za-z0-9+.-]`, 아키텍처는 `[A-Za-z0-9-]`이고, 둘 다 글자나 숫자로 시작하며 `-`로 끝나지 않는다(`apt-get install x-`는 삭제다). `_`는 받지 않는다.
- dnf: `name.arch`, `[A-Za-z0-9+._-]`, 글자, 숫자, `_`로 시작한다.
- 모든 필드의 제어 문자는 공백으로 바꾸고 300자에서 자른다. 10만 줄까지만 읽는다.
- winget은 `--id <ID> --exact --source winget`으로 부른다. 표에서 잘린(`…`) ID는 쓰지 않는다.

## 5. 파일과 PR

| 파일 | 내용 |
|---|---|
| `packages.rs` | 모델, 읽는 명령, 이름 검사, 파서 (순수 함수) |
| `packages_change.rs` | 바꾸는 명령, 거절, 보일 글 (순수 함수) |
| `packages_search.rs` | 검색 명령, 파서, 순서 (순수 함수) |
| `packages_winget.rs` | winget의 표 |
| `packages_run.rs` | `Runner`(이 컴퓨터, 서버, 시험용 `Unavailable`), 목록 읽기, 검색, 서버의 `ssh -t` |
| `packages_view.rs` | 창 |
| `packages_ask.rs` | 확인에 필요한 것 알아내기(작업 스레드), 확인 창의 줄 |
| `app/packages_glue.rs` | 열기, 키, 확인 창, 터미널 넘기기, `HDIR_NO_PACKAGES` |

1. brew 보기
2. apt, dnf와 서버 보기
3. 업그레이드, 삭제, 색인 새로 받기
4. 검색, 설치
5. winget

실제 설치와 삭제는 일회용 컨테이너에서만 시험한다. stage와 Windows 컴퓨터의 패키지는 바꾸지 않는다.
