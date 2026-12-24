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
| apt | `dpkg-query -W -f=...` | `apt-get -s upgrade`의 `Inst` 줄 | `apt-cache search` |
| dnf | `rpm -qa --qf ...` | `dnf -q check-update` | `dnf -q search` |
| winget | `winget list` | 같은 표의 Available 열 | `winget search` |

- 새 버전을 읽지 못해도 목록은 보이고, 그 이유를 창에 적는다. "업데이트 없음"으로 보이지 않게 한다.
- brew: 읽을 때 `HOMEBREW_NO_AUTO_UPDATE=1`. `PATH`의 절대 경로 폴더, 그다음 `update::BREW_PREFIXES`의 `bin`에서 찾는다. 상대 경로 폴더는 찾지 않는다. 연 폴더의 `brew`를 실행하지 않기 위해서다.
- 새 버전은 `outdated` 명령의 답만 믿는다. `info`의 `outdated`와 `versions.stable`에는 리비전(`_1`)이 없다.
- 확인할 것 (해당 PR에서): dnf의 종료 코드 100은 "업데이트 있음"이다. `apt-get -s upgrade`는 보류되거나 새 의존성이 필요한 것을 뺀다. winget의 표는 화면 폭으로 줄을 맞추고, 앞뒤에 안내 줄이 붙으며, 머리말이 번역될 수 있다.

## 3. 바꾸기

모든 변경은 확인 창에 실제 명령과 서버 이름을 보인 뒤, hdir를 잠시 멈추고 터미널에서 실행한다. `App::run_update`와 같은 방식이다: `$ 명령`을 찍고, 홈 폴더에서 실행하고, 키를 기다린 뒤 목록을 다시 읽는다.

- `-y`와 약관 자동 동의는 넣지 않는다. 함께 지워질 패키지는 관리자의 질문에서 본다.
- apt와 dnf는 root가 아니면 `sudo`를 붙인다. 서버는 `ssh -t`다. brew는 `sudo`로 실행하지 않는다.
- 삭제의 확인은 빨간 창이고 Enter만 누르면 취소다.
- `hdir-gui`에는 터미널이 없다. 명령만 보인다(`update::Plan::in_front`와 같은 규칙).
- hdir 자신: 업그레이드는 업데이트 기능(HDIR-268)으로 보내고, 삭제는 막는다. winget의 전체 업그레이드는 `--all` 대신 hdir를 뺀 ID마다 한 명령씩이다. Windows는 실행 중인 exe를 바꿀 수 없다.

## 4. 이름

관리자가 출력한 이름은 믿지 않는다. 관리자마다 허용하는 글자를 검사하고, 통과하지 못한 패키지는 보이기만 하고 명령에 넣지 않는다.

- brew: `[A-Za-z0-9@+._-]`, 조각 하나 또는 셋(`user/tap/name`). 조각은 `-`나 `.`으로 시작하지 않는다.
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
