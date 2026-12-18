# hdir

DOS 시절 Mdir의 키보드 조작감과 현대 셸 기능을 합친 개발자용 듀얼 패널 TUI 파일 관리자. Rust + Ratatui.

- Mdir식 F키 조작과 화면: 검은 목록, 빨간 `[ SubDir ]`, 이름·확장자·크기·날짜·시간 열, 좌우 듀얼 패널
- 개발자 모드(Ctrl+T): 테두리 패널과 텍스트·이미지 정보 미리보기
- 종료할 때 셸이 마지막 폴더로 `cd` (zsh / bash / fish)
- 휴지통 삭제와 되돌리기(Ctrl+Z), 휴지통 보기·복원
- 확장자 연결: 확장자·패턴별 실행 명령
- 테마: 기본 Mdir 화면, 예전 파란 화면(`mdir-blue`), 내장 테마, 사용자 테마
- SSH 원격 패널: 목록·보기·편집·삭제, 패널 간 복사·이동, 서버별 테마

## 지원 플랫폼

| | 상태 |
|---|---|
| macOS, Linux | 지원 |
| Windows | 탐색·파일 작업·휴지통 보기·PowerShell 셸 통합·확장자 연결·기본 앱 열기·드라이브 이동·SSH 원격 패널 (아래 제한 참고) |

## 설치

Rust 1.88 이상이 필요합니다 ([rustup](https://rustup.rs)).

```sh
git clone https://github.com/hunchulchoi/hdir.git
cd hdir
cargo install --path .        # ~/.cargo/bin/hdir 설치
# 또는
cargo build --release         # target/release/hdir
```

### 설치 스크립트

릴리스 바이너리는 없으므로 clone한 폴더에서 스크립트를 실행하면 아래 단계를 차례로 처리합니다. 단계마다 묻고, 기본값은 대부분 "예"입니다. 수동 설치(`cargo install --path .`)만으로도 충분하며, 스크립트는 편의입니다.

```sh
pwsh -File scripts/install.ps1                                  # Windows, PowerShell 7
powershell -ExecutionPolicy Bypass -File scripts\install.ps1    # Windows PowerShell 5.1
sh scripts/install.sh                                           # macOS, Linux
```

PowerShell 7과 5.1은 `$PROFILE`이 서로 다릅니다. 둘 다에서 `h`를 쓰려면 스크립트를 각각 한 번씩 실행하세요(두 번째는 `-SkipBuild -NoFont`로 충분합니다). 프로필은 실행 정책이 스크립트를 허용할 때만 읽힙니다. 5.1의 기본 정책(`Restricted`)에서는 `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned`가 필요합니다. 한글 경로가 있는 프로필은 5.1이 읽도록 UTF-8 BOM으로 저장합니다.

| 단계 | 하는 일 |
|---|---|
| 1. 설치 | `cargo install --path <저장소> --locked`. `cargo`가 없으면 [rustup](https://rustup.rs) 안내 후 멈춥니다. |
| 2. 아이콘 글꼴 | Nerd Fonts v3.5.1의 D2Coding(`D2KodingLigature Nerd Font Mono`) Regular·Bold를 사용자 폴더에 설치합니다. 공식 릴리스에서 내려받고 SHA-256을 고정값과 비교해, 다르면 아무것도 설치하지 않습니다. 글꼴은 SIL OFL 라이선스입니다. 이미 같은 크기의 파일이 있으면 건너뜁니다. 위치: Windows `%LOCALAPPDATA%\Microsoft\Windows\Fonts`(관리자 권한 불필요, 사용자 레지스트리에 등록), macOS `~/Library/Fonts`, Linux `${XDG_DATA_HOME:-~/.local/share}/fonts`(`fc-cache -f`). |
| 3. 터미널 글꼴 | Windows: Windows Terminal `settings.json`이 있으면 `profiles.defaults.font.face`를 설정합니다(원본은 `settings.json.hdir-backup-<시각>`으로 백업, 주석·서식 유지, 고친 결과를 쓰기 전에 메모리에서 검증하고 실패하면 파일은 그대로 두며, 쓰다가 실패하면 백업으로 되돌림). `defaults`에 이미 글꼴이 있거나 구조가 낯설면 건드리지 않고 직접 하는 방법만 알려 줍니다. `profiles.list`의 프로필이 자체 `font.face`를 가지면 그 프로필은 기본 글꼴을 따르지 않으므로 경고하고, `auto`는 프로필마다 글꼴을 보므로 그런 프로필만 아이콘이 꺼진 채로 남습니다(`icons = "nerd"`를 권하지 않고, 그 프로필의 글꼴을 바꾸라고 안내합니다. `-IconsNerd`를 명시하면 경고하고 씁니다). macOS·Linux: 터미널별 설정 방법만 안내합니다. |
| 4. icons | macOS·Linux: `auto`는 Windows Terminal만 감지하므로 `config.toml` 최상위에 `icons = "nerd"`를 넣을지 묻습니다(없으면 파일 생성, 이미 `icons =` 줄이 있으면 확인 후에만 교체, 중복 없음, 같은 폴더의 임시 파일에 써서 바꾸므로 실패해도 원본은 그대로). Windows: 기본값 `auto`를 두고, 터미널 글꼴을 바꾸지 않았다면 `icons = "nerd"` 안내만 합니다. |
| 5. 셸 통합 | PowerShell `$PROFILE`, 또는 현재 셸의 설정 파일에 `shell/hdir.*`를 불러오는 줄을 한 번만 추가합니다(백업 후, 경로는 인용). bash는 Linux에서 `~/.bashrc`, macOS에서 로그인 셸이 읽는 파일(`~/.bash_profile`, 없으면 이미 있는 `~/.bash_login`, `~/.profile` 순, 하나도 없으면 `~/.bash_profile`을 만듭니다), zsh는 `$ZDOTDIR/.zshrc`(`ZDOTDIR`가 없으면 `~/.zshrc`), fish는 `~/.config/fish/config.fish`입니다. |

옵션 (Windows / Unix):

| Windows | Unix | 뜻 |
|---|---|---|
| `-Yes` | `-y`, `--yes` | 모든 질문에 기본값으로 답합니다. 터미널에 연결되지 않은 입력(파이프 등)이고 이 옵션이 없으면 선택 단계를 건너뜁니다. |
| `-SkipBuild` | `--skip-build` | 1단계 생략 |
| `-NoFont` | `--no-font` | 2단계 생략 |
| `-NoTerminalFont` | `--no-terminal-font` | 3단계 생략 |
| `-NoShell` | `--no-shell` | 5단계 생략 |
| `-IconsNerd` | `--icons-nerd` | 글꼴이 준비되면 묻지 않고 `icons = "nerd"` 기록 |
| `-FontArchive 경로` | `--font-archive 경로` | 내려받는 대신 로컬 아카이브 사용(해시는 그대로 검증) |
| `-ProfilePath 경로` | | 셸 통합을 넣을 프로필 파일 |

Unix에서는 `xz`가 있으면 `D2Coding.tar.xz`, 없으면 `unzip`으로 `D2Coding.zip`을 씁니다. 스크립트의 테스트 전용 환경 변수(`HDIR_INSTALL_TEST_*`)는 시험용이며 일반 사용에는 필요 없습니다.

`hdir`가 `PATH`에 있으면 됩니다. SSH 기능은 시스템의 `ssh`·`scp`(OpenSSH)와 `tar`를 그대로 씁니다.

```
hdir [--cwd-file PATH] [START_DIR]
  --cwd-file PATH  종료 시 활성 패널의 폴더를 PATH에 기록 (셸 통합용)
  -h, --help / -V, --version
```

## 셸 통합

`h`로 실행하면, 종료할 때 활성 패널의 폴더로 셸이 이동합니다. F10/`q`는 이동하며 종료, Shift+F10/Ctrl+X는 이동 없이 종료합니다.

```sh
# ~/.zshrc
source /path/to/hdir/shell/hdir.zsh
# ~/.bashrc
source /path/to/hdir/shell/hdir.bash
# ~/.config/fish/config.fish
source /path/to/hdir/shell/hdir.fish
```

```powershell
# PowerShell ($PROFILE): 기본 별칭 h(Get-History)를 hdir로 바꿉니다
. C:\path\to\hdir\shell\hdir.ps1
```

`:`를 누르면 명령줄이 열립니다. `cd <경로>`, `cd -`, `cd`는 hdir 안에서 처리하고, 그 밖의 명령은 `$SHELL -c`로 실행합니다. Windows에서는 `pwsh -NoProfile -Command`로 실행하고, `cd D:`는 그 드라이브의 루트로 갑니다. 원격 패널에서는 그 서버에서 실행합니다.

## 기본 키 (`mdir` 프리셋)

| 키 | 동작 | 키 | 동작 |
|---|---|---|---|
| F1 | 도움말 | F2 / Shift+F6 | 이름 바꾸기 |
| F3 | 보기 | F4 | 편집 (`$EDITOR`) |
| F5 | 복사 | F6 | 이동 |
| F7 | 새 폴더 | F8 | 삭제 (휴지통) |
| Alt+F8 | 휴지통 보기 | F9 | 메뉴 |
| F10 / `q` | 종료 (cd) | Shift+F10 / Ctrl+X | 종료 (cd 없음) |
| Tab | 패널 전환 | Space / Insert | 선택 |
| Enter / Backspace | 들어가기 / 상위 | `.` | 숨김 파일 표시 |
| Ctrl+Z | 되돌리기 | Ctrl+T | 클래식/개발자 모드 |
| Shift+Enter / Ctrl+O | 연결 프로그램 선택 | `:` | 명령줄 |
| Alt+F1 / Alt+F2 | 왼쪽/오른쪽 패널 위치 (로컬·서버) | Esc | 진행 중인 작업 취소 |
| F11 / Alt+D | 즐겨찾기 | F12 / Alt+H | 최근 경로 |
| Alt+F10 / Alt+T | 디렉터리 트리 | Ctrl+S / Alt+S | 정렬 |
| Ctrl+F / Alt+F | 빠른 필터 | `+` / `-` | 패턴으로 선택 / 선택 해제 |
| Alt+F7 / Alt+G | 파일 찾기 (이름·내용) | Ctrl+R / Alt+R | 이름 일괄 변경 |
| `*` | 선택 반전 (파일만) | | |

즐겨찾기(F11): 첫 줄 "+ 현재 폴더 추가"에서 Enter로 지금 폴더를 추가하고, 목록에서 Enter로 활성 패널을 그 폴더로 옮기며, Delete/F8로 지웁니다. 목록은 설정 폴더의 `favorites.toml`에 저장되어 다시 실행해도 남습니다. 최근 경로(F12)는 이번 실행에서 방문한 로컬 폴더를 최근 순으로 보여 줍니다(중복은 하나로). 원격 폴더는 아직 두 목록에 넣지 않습니다.

정렬(Ctrl+S): 이름·확장자·크기·날짜 중에서 고릅니다. 크기는 큰 것부터, 날짜는 최근부터가 기본이고, 지금 기준을 다시 고르면 반대로 바뀝니다. 폴더는 언제나 파일 위에 있고, 정렬은 패널마다 따로 정해져 다른 폴더로 가도 유지됩니다. 기본(이름순)이 아니면 경로 옆에 `[크기↓]`처럼 표시됩니다.

빠른 필터(Ctrl+F): 화면 아래 줄에 글자를 치는 대로 활성 패널의 목록이 줄어듭니다. 이름에 그 글자가 들어 있으면 남고(대소문자 무시), `*`나 `?`가 있으면 이름 전체에 대한 글롭 패턴으로 봅니다. `;`로 여러 패턴을 이을 수 있고(`*.rs;*.md`), `..`은 늘 남습니다. Enter는 필터를 유지한 채 입력을 닫고, Esc는 필터를 지우고 전체 목록으로 돌아갑니다. 입력하는 동안에는 선택이 그대로이고, Enter로 확정할 때 보이지 않는 항목이 선택에서 빠지며, Esc로 취소하면 원래 선택이 그대로 남습니다. 필터가 켜져 있으면 경로 옆에 `[필터: rs]`가 표시되고, 키를 다시 누르면 그 글자로 입력이 다시 열립니다. 입력 중에도 ↑↓로 커서를 옮길 수 있습니다. 다른 폴더로 가면 필터가 풀리고, 복사·삭제 뒤 다시 읽을 때는 유지됩니다. 확정된 필터에서 보이지 않는 항목은 선택에서 빠지므로 F5/F6/F8은 보이는 것에만 적용됩니다. 원격 패널에서도 같습니다.

이름 일괄 변경(Ctrl+R / Alt+R, F9 메뉴): 선택한 파일·폴더(선택이 없으면 커서 항목, `..` 제외)의 이름을 한 번에 바꿉니다. 전체 화면 폼에서 Tab / Shift+Tab으로 칸을 옮기며 입력하고, 아래 목록에 `옛 이름 → 새 이름`이 키를 칠 때마다 패널 순서대로 갱신됩니다(↑↓·PageUp/PageDown으로 스크롤, 바뀌지 않는 이름은 흐리게 표시).

- **이름 양식**(처음 값 `[N].[E]`): `[N]` 확장자를 뺀 이름, `[E]` 확장자(점 제외, 확장자가 없으면 앞의 점도 함께 사라짐), `[C]` 번호, `[N1-3]` 이름의 1~3번째 글자(`[N2-]`, `[N-3]`, `[N2]`도 됨). 마지막 점만 확장자를 나누고(`a.tar.gz`의 `[E]`는 `gz`), `.bashrc`는 이름 전체이며, 폴더는 확장자가 없는 것으로 봅니다. 알 수 없는 `[...]`는 글자 그대로 둡니다.
- **찾기 / 바꾸기**: 양식으로 만든 이름에 한 번 적용합니다. 기본은 그냥 글자 바꾸기(`$`도 글자 그대로)이고, F5(또는 Alt+X)로 정규식(`regex` 문법, `$1`·`${1}` 그룹 참조; `$1_x`는 `${1}_x`로 씁니다), F6(또는 Alt+I)으로 대소문자 무시를 켭니다. macOS의 Option 키나 AltGr이 글자를 입력하는 터미널에서는 Alt 조합이 안 먹을 수 있으니 F5/F6을 쓰세요. 이름과 찾을 글자는 합친 형태(NFC)로 비교하므로 Finder의 분해된 한글 이름(NFD)도 그대로 찾아집니다. 찾기를 비워 두면 아무것도 바꾸지 않습니다.
- **시작 / 증가 / 자릿수**(처음 값 1 / 1 / 1): `[C]`가 `시작`부터 `증가`씩 늘고, `자릿수`만큼 0으로 채웁니다(최대 20).

빈 이름, `.`·`..`, `/`가 들어간 이름(Windows는 `\`와 쓸 수 없는 이름도), 255바이트를 넘는 이름, 새 이름끼리 겹침(Windows·macOS 파일 시스템은 대소문자를 구분하지 않는다고 보고 비교합니다), 바꾸는 대상이 아닌 기존 항목과 겹침, 잘못된 정규식이 있으면 해당 줄에 `✗`와 이유가 표시되고 Enter가 막힙니다. Enter는 문제가 없고 바뀌는 이름이 하나 이상일 때만 적용되며, 작업은 별도 스레드에서 실행됩니다. `a→b, b→a` 같은 맞바꿈과 `a→b, b→c`, 순환은 같은 폴더의 임시 이름을 거쳐 안전하게 처리하고, 중간에 실패하면 이미 바꾼 것을 되돌려 놓고 알려 줍니다(목록에 보이지 않는 숨김 파일과 겹치는 경우도 덮어쓰지 않고 이렇게 멈춥니다). 성공하면 Ctrl+Z 한 번으로 전체가 원래대로 돌아가고, 커서와 선택은 새 이름을 따라갑니다. Esc는 아무것도 바꾸지 않고 닫습니다. 원격 패널에서는 아직 지원하지 않습니다(안내 메시지만 나옵니다).

맞바꿈·순환 중에 프로그램이 죽거나 되돌리기까지 실패하면 `.hdir-rename-<원래 이름>.<번호>.tmp` 파일이 남을 수 있습니다(이름이 길면 앞부분만 들어갑니다). 실패했을 때는 남은 파일과 원래 이름을 대화상자로 알려 주고, 그렇지 않더라도 이런 파일을 찾으면 `.hdir-rename-` 뒤의 이름을 보고 직접 원래 이름으로 바꾸면 됩니다. Ctrl+Z는 되돌릴 수 있는 이름만 되돌리고, 그 사이 지워졌거나 이미 다른 파일이 차지한 이름은 건너뛰며 알려 줍니다(안 된 이름은 목록으로 알려 주고 그 항목은 되돌리기 목록에서 빠지므로, 다음 Ctrl+Z는 이전 작업을 되돌립니다. 되돌리다 실패해 임시 이름이 남으면 대화상자로 알려 줍니다).

패턴 선택: `+`는 패턴에 맞는 파일을 선택하고 `-`는 선택을 해제합니다(처음 값은 `*`). 패턴 규칙은 필터와 같고, 폴더는 `docs/`처럼 패턴 끝에 `/`를 붙일 때만 대상이 됩니다. `*` 키는 보이는 파일의 선택을 뒤집습니다(폴더 제외). 필터로 보이는 항목에만 적용되고, 결과는 `3개 선택`처럼 상태줄에 나옵니다.

Markdown 보기: `.md` 파일을 F3으로 열면 제목·목록·인용·강조·코드 블록·링크·표를 서식으로 보여 줍니다. `m`으로 원문과 전환합니다. 문단은 화면 폭에 맞춰 줄을 바꾸고, 코드 블록과 표는 줄을 바꾸지 않으므로 ←/→로 옆을 봅니다. 문서 안의 HTML은 글자 그대로 보여 줄 뿐 실행하지 않습니다.

파일 찾기(Alt+F7, Alt+G, F9 메뉴): 먼저 이름 패턴을 묻고(`;`로 여러 개, `*`·`?` 글롭 또는 이름의 일부, 비우면 모두), 이어서 파일 안에서 찾을 글자를 묻습니다(비우면 이름만 찾음). 활성 패널의 폴더 아래를 하위 폴더까지 작업 스레드에서 훑으며, 찾은 항목이 전체 화면 결과 목록에 바로 쌓입니다(`검색 중… N개` → `N개 찾음`). 이름만 찾을 때는 파일과 폴더가 모두 나오고, 글자를 함께 줄 때는 이름이 맞는 파일 중 그 글자가 든 것만 나오며 첫 줄 번호와 그 줄 일부(`경로:줄  내용`)가 붙습니다. 글자 비교는 대소문자를 구분하지 않습니다. 숨김 항목은 패널의 숨김 파일 보기 설정을 따르고, 폴더 링크는 따라 들어가지 않습니다. 루트와 다른 파일시스템(마운트, `/proc`, 네트워크 공유)의 폴더는 목록에는 나오지만 안으로 들어가지 않습니다(Unix). 그래서 macOS에서 `/`부터 찾으면 별도 데이터 볼륨에 있는 `/Users`·`/Applications`에는 들어가지 않으니 그 폴더에서 시작하세요. `/proc`·`/sys` 안에서 시작하면 그 안을 모두 읽으므로 권하지 않습니다. 일반 파일만 열어 읽으므로 FIFO·장치 파일은 이름으로만 찾습니다. Windows에서 클라우드에만 있는 파일(OneDrive 자리 표시자 등)은 내려받지 않도록 내용을 읽지 않고 `읽지 못함`으로 셉니다. 내용 비교는 UTF-8(그 외 바이트는 대체 문자 처리) 기준이라 CP949·UTF-16 파일은 글자로 찾아지지 않습니다. 줄 일부는 탭을 공백으로 바꾸고 찾은 글자 둘레를 보여 줍니다. 결과 화면 제목에 찾은 폴더가 표시되고, 편집기 오류 같은 메시지는 아래 줄에 나옵니다. 앞 8 KiB에 NUL이 있는 이진 파일과 64 MiB보다 큰 파일은 내용을 읽지 않으며(큰 파일과 읽지 못한 폴더·파일은 `읽지 못함 N`으로 셉니다), 결과는 5000개에서 멈춥니다. 한 줄이 64 KiB를 넘으면 나눠 읽으므로 그 경계에 걸친 글자는 놓칠 수 있습니다. 결과 목록에서 ↑↓·PageUp/PageDown·Home/End로 이동하고, Enter는 목록을 닫고 활성 패널을 그 항목의 폴더로 옮겨 커서를 항목에 둡니다. F3은 뷰어로 열고(Esc로 닫으면 결과 목록으로 돌아옴), F4는 편집기로 엽니다. Esc는 검색 중이면 검색을 멈추고(지금까지의 결과는 남음), 한 번 더 누르면 닫습니다. 키는 `[keys.search]`로 바꿀 수 있습니다. 원격 패널에서는 아직 지원하지 않습니다.

디렉터리 트리(Alt+F10): 활성 패널 폴더까지 펼친 트리가 열립니다. 트리 위에는 즐겨찾기(F11)와 최근 방문한 폴더(F12, 지금 폴더를 빼고 최근 10개)가 먼저 나오고, ↑로 올라가 골라 Enter로 이동합니다. ↑↓로 이동, →/`+`로 펼치기, ←/`-`/Backspace로 접기(접혀 있으면 상위로), Enter로 그 폴더로 이동, Esc로 취소합니다. 폴더 링크는 펼치지 않습니다(`→` 표시). 키는 `[keys.tree]`로 바꿀 수 있습니다. 원격 패널에서는 아직 지원하지 않습니다.

F키가 터미널에서 막히면 Alt+숫자(Alt+3 = F3 …)로도 됩니다. `vim` 프리셋은 여기에 `j k h l g G v e y m a d r u ?` 같은 한 글자 키를 더합니다.

## 설정

설정 파일은 다음 위치에 있습니다. 없으면 기본값으로 동작합니다.
- macOS·Linux: `$XDG_CONFIG_HOME/hdir/config.toml`, 없으면 `~/.config/hdir/config.toml`
- Windows: `%APPDATA%\hdir\config.toml`

잘못된 값이 있어도 hdir는 멈추지 않습니다. 해당 부분만 기본값으로 돌아가고, 상태줄에 경고가 뜹니다(F9 메뉴에서 전체 경고 보기). 메뉴에서 설정을 다시 읽거나 테마를 바꿀 수 있습니다.

`icons`는 패널 목록(Classic·Dev, 원격 패널, 휴지통 보기)에서 이름 앞에 붙는 파일 종류 아이콘을 정합니다. 값은 `"auto"`(기본), `"nerd"`(항상 켬), `"none"`(항상 끔)입니다. `auto`는 Windows Terminal에서 현재 프로필의 글꼴(`settings.json`의 `font.face`, 없으면 `profiles.defaults`)이 Nerd Font일 때만 켭니다. 글꼴 이름에 "Nerd Font"가 들어 있거나 ` NF`·` NFM`·` NFP`로 끝나는 경우입니다. 프로필을 찾지 못하는 경우(`WT_PROFILE_ID`가 없는 예전 버전, `settings.json`에 없는 프로필)에는 기본값(`profiles.defaults`)의 글꼴을 봅니다. Windows Terminal 안에서 실행한 프로그램은 `WT_SESSION`을 그대로 물려받으므로, 거기서 아이콘이 네모로 보이면 `icons = "none"`으로 끄세요. 그 밖의 터미널(conhost, macOS·Linux 터미널)은 글꼴을 알 수 없어 꺼진 채로 두므로, Nerd Font를 쓰고 있다면 `icons = "nerd"`로 직접 켜세요. 아이콘은 글리프 한 칸과 공백 한 칸, 모두 2칸을 차지하며 이름 칸에서 그만큼 줄어듭니다. 글꼴은 [Nerd Font](https://www.nerdfonts.com/) v3여야 하며, 아니면 깨져 보입니다. 모호한 폭 문자를 2칸으로 그리는 터미널에서는 열이 어긋날 수 있습니다. CJK 코드 페이지의 예전 Windows 콘솔, iTerm2의 "Ambiguous characters are double-width", VTE의 ambiguous-width=2가 그렇습니다. Windows Terminal이나 기본 설정을 권합니다. 디렉터리 트리(Alt+F10)에는 아직 붙지 않습니다.

전체 예시입니다(이 블록은 테스트에서 경고 없이 읽히는지 검사합니다).

<!-- example: config.toml -->
```toml
# 화면 언어: "ko", "en", "auto"(기본, 로케일을 따름)
lang = "ko"

# 파일 아이콘: "auto"(기본, Windows Terminal의 글꼴이 Nerd Font일 때만 켬), "nerd"(항상), "none"(끔)
icons = "auto"

# 테마: 모드별 (classic = 기본 화면, dev = Ctrl+T 개발자 모드)
[theme]
classic = "my-blue"     # 아래 사용자 테마
dev = "dark"

# 키: 프리셋을 고른 뒤 동작별로 덮어쓴다. 동작 이름은 snake_case.
# 값은 키 하나 또는 목록, []는 그 동작을 끈다.
[keys]
preset = "mdir"         # "mdir" | "vim"

[keys.bind]
copy = ["F5", "c"]
delete = ["F8", "Delete"]
quit = ["F10", "Ctrl+Q"]
toggle_mode = "Ctrl+T"

[keys.viewer]
search = "/"

# 확장자 연결: Enter로 실행할 명령. 위에서부터 먼저 맞는 규칙.
# {} = 파일 경로, {dir} = 폴더, {name} = 확장자를 뺀 이름.
# 자리표시자를 하나도 안 쓰면 경로가 끝에 붙는다.
# Windows에서는 PowerShell 스크립트로 실행된다(파일 이름은 코드로 해석되지 않음).
# Windows에서 % {{ }}, & {{ }}, 함수 안에서는 자리표시자가 비어 있다. 밖에서 변수에 담아 쓴다:
#   cmd = '$d = {dir}; Get-ChildItem -LiteralPath {dir} -Name | % {{ "$d\$_" }}'
# 이름의 &, ^, %가 배치 파일(.cmd, .bat)이나 cmd에서 명령이 될 수 있거나, [ ]가 든 이름에 >로 쓰면 실행하지 않는다.
# 단, 이름을 다른 해석기에 코드로 넘기는 규칙(iex, powershell -Command, forfiles, {name} | cmd 등)은 보호하지 못한다.
[[assoc]]
ext = ["md", "txt"]
cmd = "less {}"

[[assoc]]
ext = ["png", "jpg", "pdf"]
cmd = "open {}"          # Linux는 "xdg-open {}"
background = true        # 기다리지 않고 띄운다

[[assoc]]
glob = "Makefile*"
cmd = "make -f {}"
wait = true              # 끝난 뒤 키 입력을 기다린다

[[assoc]]
ext = ["py"]
cmd = "python3 {}"
name = "Python 실행"      # Shift+Enter 메뉴에 보이는 이름

# 서버: Alt+F1/Alt+F2 목록. ~/.ssh/config의 Host 별칭도 자동으로 나온다.
[[servers]]
name = "prod"
host = "deploy@prod.example.com"   # ssh 대상 (별칭 또는 user@host)
port = 22
path = "/srv/app"                  # 연결 직후 열 폴더 (없으면 홈)
theme = "mdir-red"                 # 이 서버를 보는 패널의 테마

[[servers]]
match = "stg-*"                    # host 없이 match만: ssh 별칭에 테마만 지정
theme = "mdir-green"
```

### 언어

화면 문구는 한국어와 영어를 지원합니다. 다음 순서로 고릅니다.
1. 설정 파일의 `lang` (`ko`, `en`, `auto`)
2. 환경 변수 `HDIR_LANG` (`ko`, `en`)
3. 로케일 `LC_ALL` → `LC_MESSAGES` → `LANG`: `ko`로 시작하면 한국어, 그 밖에는 영어
4. Windows에서 로케일 변수가 없으면 Windows 표시 언어
5. 아무것도 없으면 영어

macOS 터미널은 시스템 언어가 영어면 `LANG=en_US.UTF-8`이라 영어로 뜹니다. 한국어로 쓰려면 `lang = "ko"`를 설정하세요.

### 테마

내장 테마: `mdir`(기본, 검은 목록과 청록 막대), `mdir-blue`(예전 hdir의 파란 화면), `mdir-red`, `mdir-green`, `dark`, `light`.

클래식 화면은 위에서부터 F2~F9 막대, 패널별 경로, 목록(오른쪽에 스크롤바), 파일·폴더 수와 남은 용량, 현재 항목 정보·오늘 날짜·시각·F1/F10 순서입니다. 목록 열은 화면이 좁아지면 시간, 날짜, 확장자 순으로 빠집니다.

사용자 테마는 설정 폴더의 `themes/*.toml`에 둡니다(예: `~/.config/hdir/themes/my-blue.toml`). 같은 이름이면 내장 테마보다 우선합니다. `base`를 지정하면 적지 않은 색은 그 테마에서 가져옵니다. 색은 `#RRGGBB`이고, 256색 터미널에서는 가장 가까운 색으로 바뀝니다.

<!-- example: themes/my-blue.toml -->
```toml
name = "my-blue"
base = "mdir"

[colors]
bg = "#00005F"
cursor_bg = "#5F87AF"
cursor_fg = "#FFFFFF"
selected = "#FFD75F"

# 확장자별 파일 색
[ext_colors.rust]
exts = ["rs", "toml"]
color = "#FFAF5F"
```

색 이름 전체는 [`themes/mdir.toml`](themes/mdir.toml)을 참고하세요.

## SSH 원격 패널

Alt+F1(왼쪽) / Alt+F2(오른쪽)로 로컬이나 서버를 고릅니다. 목록은 `[[servers]]`와 `~/.ssh/config`(`Include` 포함)의 Host 별칭을 합친 것입니다.

- 연결은 OpenSSH ControlMaster 하나를 패널들이 함께 씁니다. 비밀번호나 호스트 키 확인이 필요하면 한 번만 터미널에서 묻습니다.
- 연결이 끊기면 패널에 "연결 끊김"이 뜹니다. Enter로 다시 연결합니다.
- F3 보기, F4 편집: 편집은 내려받아 로컬 `$EDITOR`로 열고 저장하면 다시 올립니다. 편집하는 동안 원격 파일이 바뀌었거나, 다른 사용자가 쓸 수 있는 폴더라 바꿔치기될 수 있으면 올리지 않고 로컬 사본을 남깁니다.
- F7 폴더, F2 이름 바꾸기, F8 삭제를 지원합니다. 원격 삭제는 휴지통 없이 영구 삭제이며, 홈·`/`와 그 상위 폴더는 거부합니다.
- F5/F6 복사·이동은 패널 조합에 따라 방식이 다릅니다.

  | 출발 → 도착 | 방식 |
  |---|---|
  | 로컬 ↔ 서버 | tar 스트림 (`tar -c \| ssh 서버 tar -x`) |
  | 같은 서버의 두 패널 | 서버 안에서 복사, 이동은 이름 바꾸기 |
  | 서버 A → 서버 B | `ssh A tar -c \| ssh B tar -x` (각 서버의 기존 연결을 그대로 사용) |

  - 각 항목은 대상 폴더 안의 임시 폴더로 먼저 받고, 다 받은 뒤에 제자리로 옮깁니다. 그래서 Esc로 취소하거나 연결이 끊겨도 기존 파일은 그대로이고 부분 파일도 남지 않습니다.
  - 이미 있는 이름은 덮어쓰기를 묻습니다. 폴더끼리 겹치면 합치지 않고 건너뜁니다.
  - 심볼릭 링크는 링크 그대로 보냅니다. 링크가 가리키는 바깥 파일은 읽지 않습니다.
  - 이동은 사본이 제자리에 있고 원본이 그동안 바뀌지 않았을 때만 원본을 지웁니다. 로컬 원본은 휴지통으로, 원격 원본은 영구 삭제합니다.
  - 다른 사용자가 바꿀 수 있는 대상 폴더에는 보내지 않습니다.

Windows의 OpenSSH는 연결 유지(ControlMaster)를 지원하지 않아 명령마다 새로 로그인합니다. 그래서 **키 인증(ssh-agent)이 필요**하고 macOS·Linux보다 느립니다. 서버 간 직접 복사는 Windows에서 지원하지 않습니다(로컬을 거쳐 복사). 원격 이름에 `\`나 `C:` 같은 접두사가 있으면 Windows에서는 목록에 나오지 않습니다. 업로드할 항목의 이름에 시스템 코드 페이지로 나타낼 수 없는 글자가 있으면(예: 영문 Windows의 한글 이름) `tar.exe`가 다른 파일을 집을 수 있어 보내지 않고 알려 줍니다. 이름을 바꿔서 올리세요. 올리는 폴더 안에 코드 페이지에 없는 글자(한국어 Windows의 이모지·태국어 등)가 든 이름이 있으면 그 폴더의 업로드가 실패할 수 있습니다. 받을 때는 `tar.exe`를 쓰지 않고 hdir이 직접 풀어서, 코드 페이지와 상관없이 이름을 보낸 그대로(맥에서 만든 자모 분리 한글 포함) 만듭니다. 다만 Windows가 그대로 만들 수 없는 항목(UTF-8이 아닌 이름, `:`·`?`·`\`·`CON`·끝의 점이나 공백 등이 든 이름, 대상이 절대 경로이거나 `:`·`CON`·UTF-8이 아닌 이름 등 Windows가 쓸 수 없는 이름인 심볼릭 링크, 건너뛴 항목을 가리키는 하드 링크, FIFO·장치 파일 같은 종류, 그리고 개발자 모드나 관리자 권한이 없어 만들 수 없는 심볼릭 링크)은 그 항목만 건너뛰고 나머지를 받은 뒤 건너뛴 개수와 이유를 경고로 알려 줍니다(폴더를 건너뛰면 그 안의 항목도 함께 건너뜁니다). 링크도 받으려면 설정에서 개발자 모드를 켜세요. 건너뛴 것이 있으면 이동(F6)은 원본을 지우지 않고 일부만 옮긴 것으로 알립니다. 받을 항목 전체가 건너뛰어지면 받지 못한 것으로 알립니다. 서버가 보낸 스트림이 `/`로 시작하거나 `..`로 나가는 이름이거나 링크 아래에 쓰려 하거나 손상된 경우는 항목 전체를 받지 않습니다.

Windows로 받은 항목은 대상 폴더의 권한을 따릅니다. 다만 서버에서 다른 사용자가 읽을 수 없던 파일·폴더(예: `0600`, `0640`, `0700`)는 현재 사용자(와 시스템·관리자)만 쓸 수 있게 받습니다. 항목 자신의 권한만 보고, 서버에서 그 위 폴더가 막혀 있었는지는 보지 않습니다. 권한을 다 확인하지 못하면 항목 전체를 현재 사용자 전용으로 받고, FAT·exFAT 디스크나 권한 변경을 막는 네트워크 폴더처럼 권한을 지정할 수 없는 곳에서는 대상 폴더를 따르며, 두 경우 모두 알려 줍니다.

Windows에서 서버로 올린 항목은 서버의 기본 권한(umask)으로 풀립니다. 이 PC에서 권한을 따로 정해 둔(폴더 권한 상속을 끊은) 항목이 들어 있으면 올린 뒤 알려 주니, 필요하면 서버에서 `chmod`로 막으세요. 링크·정션 뒤는 보내지 않으므로 보지 않습니다.

원격 서버는 POSIX `sh`와 기본 유틸리티(`tar`, `find`, `stat`, `du`, `mktemp`)가 있는 Linux·macOS·BSD를 가정합니다. Linux가 아닌 서버에서는 `/tmp` 같은 공유(sticky) 폴더로 보낼 수 없습니다.

## 개발

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
# 실제 ssh 왕복 (키 인증이 되는 서버)
HDIR_SSH_HOST=user@host cargo test --test ssh_real -- --ignored
# 같은 테스트를 일회용 OpenSSH 컨테이너로 (Docker 필요)
scripts/ssh-docker-test.sh
```

- [구현 계획](docs/plan.md) · [초기 구상](docs/mvp계획.md) · [개발 룰](CLAUDE.md) · [인수인계](docs/HANDOFF.md)

## 라이선스

[MIT](LICENSE)
