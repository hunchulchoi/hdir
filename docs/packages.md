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

| 키 | 동작 |
|---|---|
| `/`, `< > =`, Space | 필터, 정렬, 여러 개 선택 |
| F2 | 검색해서 설치 (Enter를 눌렀을 때만 검색) |
| F3 | 전체 화면 |
| F4 | 삭제 |
| F5, F7 | 선택한 것, 전부 업그레이드 |
| F6 | 관리자 바꾸기 (둘 이상일 때) |
| F8 | 색인 새로 받기 |
| `r` | 다시 읽기 |
| Esc | 닫기 |

- 업데이트할 수 있는 것이 위에 온다.
- 여는 곳은 명령 팔레트, 도구 그룹 `\ x`의 빈 글자, `[keys.bind]`의 `packages`다. 기본 단축키는 없다.
- 창은 HDIR-335의 가운데 모달 위에 만든다.

## 2. 읽기

작업 스레드에서, 창을 열 때와 `r`과 변경 뒤에만 읽는다. 저절로 다시 읽지 않는다. brew의 목록은 패키지 124개에 약 570 KB, 0.8초였다(2026-12-24, 이 맥).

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
- dnf의 설치됨: `gpg-pubkey`는 뺀다. 여러 버전이 설치된 패키지(kernel)는 여러 줄이고, 새 버전은 마지막 줄에만 표시한다. 그 줄들은 `id`가 같아 `versions_of_id`가 2 이상이다. 3단계의 삭제는 이를 거절하거나 모두 지운다고 알려야 한다.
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

- `-y`와 약관 자동 동의는 넣지 않는다. 함께 지워질 패키지는 관리자의 질문에서 본다.
- apt와 dnf는 root가 아니면 `sudo`를 붙인다. 서버는 `ssh -t`다. brew는 `sudo`로 실행하지 않는다.
- 삭제의 확인은 빨간 창이고 Enter만 누르면 취소다.
- `hdir-gui`에는 터미널이 없다. 명령만 보인다(`update::Plan::in_front`와 같은 규칙).
- hdir 자신: 업그레이드는 업데이트 기능(HDIR-268)으로 보내고, 삭제는 막는다. winget의 전체 업그레이드는 `--all` 대신 hdir를 뺀 ID마다 한 명령씩이다. Windows는 실행 중인 exe를 바꿀 수 없다.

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
| `packages.rs` | 모델, 명령, 이름 검사, 파서 (순수 함수) |
| `packages_winget.rs` | winget의 표 |
| `packages_run.rs` | `Runner`(이 컴퓨터, 서버, 시험용 `Unavailable`), 목록 읽기 |
| `packages_view.rs` | 창 |
| `app/packages_glue.rs` | 열기, 확인 창, 터미널 넘기기, `HDIR_NO_PACKAGES` |

1. brew 보기
2. apt, dnf와 서버 보기
3. 업그레이드, 삭제, 색인 새로 받기
4. 검색, 설치
5. winget

실제 설치와 삭제는 일회용 컨테이너에서만 시험한다. stage와 Windows 컴퓨터의 패키지는 바꾸지 않는다.
