# hdir

**Mdir의 손맛으로, 로컬과 서버를 두 패널에 놓고 쓰는 파일 관리자.**

DOS 시절 Mdir의 F키 조작 그대로, 왼쪽은 내 컴퓨터, 오른쪽은 SSH 서버.
복사·이동은 F5/F6 한 번, 그 자리에서 Git·Docker·서비스·로그까지 봅니다.
macOS · Linux · Windows, 터미널용 `hdir`과 창 버전 `hdir-gui`.

> Mdir과 함께했던 시간들을 추억하며 최정한님께 바칩니다.

![hdir 데모: 로컬에서 서버로 파일 복사하고 로그 보기](docs/assets/demo.gif)

## 빠른 설치

```sh
brew install hunchulchoi/tap/hdir        # macOS, Linux
```

- Debian·Ubuntu는 apt 저장소, Fedora·RHEL 계열은 dnf 저장소로 설치합니다 → [설치](#설치)
- Windows는 PowerShell에서 `irm https://raw.githubusercontent.com/hunchulchoi/hdir/main/scripts/get.ps1 | iex` 한 줄로 설치합니다(관리자 권한 필요 없음). [릴리스](https://github.com/hunchulchoi/hdir/releases)의 zip을 직접 풀어 써도 됩니다 → [설치](#설치)
- 관리자 권한이 없거나 인터넷이 막힌 서버에서는 `.deb`/`.rpm`을 홈 폴더에 풀어 쓰는 방법과 오프라인 모드가 있습니다 → [설치](#설치)

## 왜 hdir인가

- **서버가 반대쪽 패널에 있습니다.** `~/.ssh/config`의 서버를 골라 열면 로컬↔서버, 서버↔서버 복사가 F5/F6으로 됩니다. rsync 증분 동기화와 서버별 색상 테마도 있습니다.
- **파일만 보지 않습니다.** Git 변경·커밋, Docker 컨테이너, systemd 서비스, crontab, 패키지, 시스템 모니터, 로그 따라가기가 같은 화면 안에 있습니다. 서버에 들어가서 `ls`와 `systemctl`과 `tail -f`를 오갈 일이 줄어듭니다.
- **지우는 일이 안전합니다.** 이 컴퓨터의 파일은 휴지통으로 가고 Ctrl+Z로 되돌립니다(macOS는 Finder 휴지통이 열리고, 거기서 `되돌려 놓기`로 되돌립니다). 서버에는 휴지통이 없어 영구 삭제이므로, `취소`가 골라진 창으로 먼저 묻습니다. 실패한 항목은 이유까지 기록합니다. `.env` 값은 화면에서 가립니다.
- **셸과 붙어 있습니다.** 셸 통합을 켜면 종료할 때 셸이 마지막 폴더로 이동하고, 패널 안에서 셸을 열 수도 있습니다. 명령줄 Tab 완성도 됩니다.
- **폐쇄망에서도 됩니다.** 업데이트 확인은 끌 수 있고, 도움말(F1)은 오프라인으로 읽힙니다. 사용 정보를 수집하지 않습니다.

## 1분 시작

| 키 | 하는 일 |
|---|---|
| `↑` `↓` `Enter` | 이동, 폴더 들어가기 |
| `Tab` | 반대 패널로 |
| `Space` | 파일 표시 (여러 개 골라 한 번에) |
| `F5` / `F6` | 반대 패널로 복사 / 이동 |
| `F8` | 휴지통으로 삭제 (서버에서는 영구 삭제, 먼저 물음) |
| `F1` | 도움말 (검색 가능) |
| `F10` | 종료 |

서버 열기: 명령줄(`:`)에서 `ssh 서버이름`. `~/.ssh/config`에 있는 이름 그대로 씁니다.

![클래식 화면](docs/assets/classic.png)
![서버 패널](docs/assets/server-panel.png)
![서버 로그 따라가기](docs/assets/tools.png)

## 이런 분께

- Mdir, Norton Commander 손맛이 몸에 남은 분
- SSH 서버 여러 대를 오가며 파일 올리고 로그 보는 일이 잦은 분
- 폐쇄망·사내망 서버에서 파일 관리 도구가 필요한 분

파일 탐색만 가볍게 하고 싶다면 yazi나 lf가 더 맞을 수 있습니다.
hdir은 서버 운영까지 한 화면에 넣는 쪽을 택했습니다.

## 목차

- [지원 플랫폼](#지원-플랫폼)
- [설치](#설치) ([업데이트](#업데이트) · [설치 스크립트](#설치-스크립트))
- [셸 통합](#셸-통합) ([명령줄 완성](#명령줄-완성-tab) · [패널에서 셸 쓰기](#패널에서-셸-쓰기))
- [기본 키 (`mdir` 프리셋)](#기본-키-mdir-프리셋) ([키 목록 보기](#키-목록-보기-alt--ctrl-누르고-있기) · [리더 키 (`\`)](#리더-키-))
- [도구 창](#도구-창-git예약-작업docker서비스패키지디스크-사용량실패-기록작업-저널설정) ([Docker](#docker-컨테이너-창) · [systemd](#systemd-서비스-창) · [패키지](#패키지-창) · [예약 작업](#예약-작업-crontab-창) · [Git](#git-창) · [실패 기록](#실패-기록) · [작업 저널](#작업-저널))
- [플러그인 (시험판)](#플러그인-시험판)
- [설정](#설정) ([언어](#언어) · [테마](#테마))
- [SSH 원격 패널](#ssh-원격-패널)
- [GUI 창 (`hdir-gui`)](#gui-창-hdir-gui) ([macOS 앱](#macos-앱-hdirapp) · [창의 동작](#창의-동작) · [마우스 쓰기](#마우스-쓰기) · [창에서 프로그램 쓰기](#창에서-프로그램-쓰기))
- [개발](#개발) · [개인정보](#개인정보) · [감사의 말](#감사의-말) · [라이선스](#라이선스)

## 지원 플랫폼

| | 상태 |
|---|---|
| macOS, Linux | 지원 |
| Windows | 탐색·파일 작업·휴지통 보기·PowerShell 셸 통합·확장자 연결·기본 앱 열기·드라이브 이동·SSH 원격 패널·패널 셸·시스템 모니터·Git·패키지·`hdir-gui`. 안 되는 것: 서버 간 직접 복사, 비밀번호를 묻는 서버 접속(키 인증만), 이 컴퓨터의 예약 작업, 이 컴퓨터 파일의 권한·소유자 바꾸기와 심볼릭 링크 만들기 ([SSH 원격 패널](#ssh-원격-패널) 참고) |

예전 Windows 콘솔(conhost)은 굴림체 같은 글꼴에서 `·`, `…`, `→` 같은 기호를 2칸으로 그려 다음 글자를 가립니다. hdir는 시작할 때 콘솔에 한 번 물어보고, 2칸인 기호만 `|`, `>` 같은 1칸 글자로 바꿔 보입니다. 파일 이름에 든 기호도 화면에서는 그렇게 보이지만(`a·b`가 `a|b`로), 복사하는 이름과 파일 작업은 진짜 이름 그대로입니다. 즐겨찾기의 `★`는 선택 표시 `*`와 구별되도록 `:`로 보입니다. Windows Terminal이나 기호가 모두 1칸인 글꼴(예: D2Coding)에서는 바꾸지 않고 바르게 보입니다. 실행 중에 바꾼 글꼴은 다시 시작해야 따릅니다.

Windows는 이름이 점이나 공백으로 끝나는 항목(`foo.`, `a.txt.`, `foo `)을 `foo`와 `a.txt` 같은 이름과 구별해 다룹니다. 일반 경로로는 Windows가 끝의 점·공백을 떼고 읽어 다른 항목을 건드리기 때문에, 이런 항목이 든 패널은 `\\?\` 경로로 열고(화면과 즐겨찾기·기록에는 `C:\x\foo.`로 보임) 목록, 들어가기, 보기, 복사, 이동, 이름 바꾸기, 새 폴더가 고른 항목에만 적용됩니다. 휴지통 보내기, 외부 프로그램(F4 편집기·확장자 연결·기본 앱), 명령줄 셸 실행, 원격 패널과의 복사는 그런 경로를 받지 못해 이유를 알리고 하지 않습니다. 종료 시 셸이 이동할 폴더는 가장 가까운 안전한 위 폴더가 됩니다. 새 이름이 점이나 공백으로 끝나면 이전과 같이 거절합니다. 폴더째 복사·이동·크기 계산·폴더 비교와 동기화 복사·트리에서도 안에 든 `foo`와 `foo.`, `a.txt`와 `a.txt.`를 따로 다루며, 압축 파일에서는 Windows가 만들 수 없는 이름을 만들지 않고 건너뜁니다. 휴지통 복원도 원래 경로가 이런 이름이면 하지 않습니다. 파일 찾기(Alt+F7)와 트리의 폴더 찾기도 `foo.`와 `foo`를 따로 읽고, 경로 복사(Ctrl+Insert)는 보통 이름은 `C:\x\a.txt`로, 이런 이름만 붙여 넣어도 맞게 `\\?\C:\x\a.txt.`로 복사합니다. 서버로 올리는 폴더 안에 이런 이름이 하나라도 있거나 받을 폴더가 이런 이름이면, 아무것도 보내기 전에 그 항목을 알리고 중단합니다. `D:foo.`나 `\\.\` 경로처럼 정확한 경로를 만들 수 없는 곳(받을 폴더, 압축 풀 폴더, 복사·이동 원본)은 추측하지 않고 이유를 알린 뒤 중단합니다. `hdir foo.`처럼 시작 폴더를 줄 때도 점을 뗀 `foo`가 아니라 `foo.`를 엽니다.

## 설치

Homebrew (macOS, Linux; v0.1.61부터 macOS 15 이상의 Apple 실리콘은 미리 만든 것을 받고, 그 밖에는 소스에서 빌드하므로 몇 분 걸립니다):

```sh
brew install hunchulchoi/tap/hdir
```

apt (Debian 12, Ubuntu 22.04 이상, amd64·arm64):

```sh
sudo apt install -y curl ca-certificates
sudo curl -fsSL -o /usr/share/keyrings/hdir.gpg https://hunchulchoi.github.io/hdir/apt/hdir.gpg
echo 'deb [signed-by=/usr/share/keyrings/hdir.gpg] https://hunchulchoi.github.io/hdir/apt stable main' | sudo tee /etc/apt/sources.list.d/hdir.list
sudo apt update && sudo apt install hdir
```

dnf (Fedora, RHEL·Rocky·Alma 8 이상, x86_64·aarch64. 0.1.40까지는 9 이상):

```sh
sudo curl -fsSL -o /etc/yum.repos.d/hdir.repo https://hunchulchoi.github.io/hdir/rpm/hdir.repo
sudo dnf install hdir
```

관리자 권한이 없거나 인터넷이 막힌 서버에서는 [릴리스 페이지](https://github.com/hunchulchoi/hdir/releases)의 `.rpm`이나 `.deb` 파일을 서버로 옮겨 홈 폴더에 풀어도 됩니다. `~/.local/bin`이 `PATH`에 있으면 `hdir`로 실행됩니다. 인터넷이 막힌 곳에서는 설정에 `offline_mode = true`를 넣으면 업데이트 확인을 하지 않습니다.

```sh
mkdir -p ~/.local
rpm2archive hdir-<버전>-1.x86_64.rpm                                         # RHEL·Rocky·Alma·Fedora
tar xzf hdir-<버전>-1.x86_64.rpm.tgz -C ~/.local --strip-components=2
dpkg-deb --fsys-tarfile hdir_<버전>_amd64.deb | tar x -C ~/.local --strip-components=2   # Debian·Ubuntu
```

apt와 dnf 저장소의 서명 키 지문은 `1202 91F1 C352 5712 5CE4  DA69 1499 E3B2 1683 F2F1`입니다. dnf는 처음 설치할 때 이 키를 받을지 묻습니다.

위의 패키지는 모두 터미널용 `hdir`만 설치합니다. 창 버전 `hdir-gui`는 macOS용 Homebrew formula가 따로 있습니다([GUI 창](#gui-창-hdir-gui)). 끝낼 때 보던 폴더로 이동하는 `h`를 쓰려면 셸 설정 파일에 한 줄을 넣으세요(zsh·fish는 끝을 `hdir.zsh`·`hdir.fish`로):

```sh
source /usr/share/hdir/shell/hdir.bash                       # apt, dnf
source "$(brew --prefix)/share/hdir/shell/hdir.bash"         # Homebrew
```

Windows (x64): winget 등록을 기다리는 동안에는 PowerShell에서 이 한 줄로 설치합니다. 관리자 권한은 필요 없습니다.

```powershell
irm https://raw.githubusercontent.com/hunchulchoi/hdir/main/scripts/get.ps1 | iex
```

[`scripts/get.ps1`](scripts/get.ps1)이 최신 릴리스의 zip을 받아 sha256을 비교하고(받다가 깨진 것을 찾을 뿐, 누가 만들었는지를 보증하지는 않습니다), `%LOCALAPPDATA%\Programs\hdir`에 풀어 그 폴더를 사용자 `PATH`에 더합니다. 다른 설정은 바꾸지 않습니다. 같은 줄을 다시 실행하면 새 버전으로 바꿉니다. hdir가 켜져 있으면 아무것도 바꾸지 않고 닫으라고 알립니다. 지울 때(나중에 winget으로 옮길 때도)는 다음 줄을 실행하세요. 스크립트가 넣은 파일과 `PATH`의 그 항목만 지우고, 설정(`%APPDATA%\hdir`)은 그대로 둡니다.

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/hunchulchoi/hdir/main/scripts/get.ps1))) -Uninstall
```

(In English: until winget has hdir, the first line installs it on Windows x64 without an administrator: it takes the zip of the latest release, compares its sha256 (which tells of a damaged download, not of who made it), unpacks it to `%LOCALAPPDATA%\Programs\hdir` and adds that folder to your `PATH`. Run it again to update, with every hdir closed. The second line removes the files it put there and that entry of `PATH`; your settings stay.)

직접 풀어 쓰려면(0.1.11부터) [릴리스 페이지](https://github.com/hunchulchoi/hdir/releases)의 `hdir-<버전>-x86_64-pc-windows-msvc.zip`을 풀면 `hdir.exe`와 창 버전 `hdir-gui.exe`가 있습니다. 다른 설치 파일은 필요 없습니다. `h`를 쓰려면 함께 든 `shell\hdir.ps1`을 PowerShell 프로필에서([셸 통합](#셸-통합)) 불러오세요. 0.1.51부터는 새 버전을 hdir이 직접 받아 풉니다([zip으로 쓰는 Windows](#zip으로-쓰는-windows)).

소스에서 직접 설치하려면 Rust 1.95 이상이 필요합니다 (`sysinfo` 0.40의 요구) ([rustup](https://rustup.rs)):

```sh
git clone https://github.com/hunchulchoi/hdir.git
cd hdir
cargo install --path .        # ~/.cargo/bin/hdir 설치
# 또는
cargo build --release         # target/release/hdir
```

### 업데이트

hdir는 시작할 때와 켜 둔 동안 6시간마다 새 버전이 있는지 확인합니다. 직전 확인(10분 안)이 있으면 그 답을 다시 씁니다. 읽는 곳은 `https://hunchulchoi.github.io/hdir/latest.txt`의 버전 번호 한 줄이고, winget으로 설치했으면 GitHub의 winget 패키지 목록(`https://api.github.com/repos/microsoft/winget-pkgs/contents/manifests/h/hunchulchoi/hdir`), Homebrew로 설치했으면 tap의 `Formula/hdir.rb`(`https://raw.githubusercontent.com/hunchulchoi/homebrew-tap/HEAD/Formula/hdir.rb`, `hdir-gui` formula로 설치한 창은 같은 곳의 `Formula/hdir-gui.rb`)입니다. 새 버전이 있을 때만 바뀐 점이 적힌 `https://hunchulchoi.github.io/hdir/changes.txt`를 더 읽습니다. 시스템의 `curl`로 https만 쓰며, 식별자·버전·시스템 정보는 보내지 않습니다(User-Agent는 `hdir`). 확인은 작업 스레드에서 하고, 실패(오프라인, 시간 초과 10초, 이상한 답, `curl` 없음)하면 아무 말도 하지 않고 15분 뒤에 다시 확인합니다. 연달아 2번 아무 데도 연결되지 못했을 때만 [오프라인 모드](#오프라인-모드-폐쇄망)를 켤지 묻습니다. 다른 웹 요청처럼 GitHub에는 IP 주소가 보입니다. 마지막 확인 시각과 버전은 캐시 폴더의 `hdir/`에 읽는 곳별로 따로 둡니다(`update-check-site`, `update-check-formula`, `update-check-gui-formula`, `update-check-winget`).

새 버전이 있으면 가운데 창으로 알립니다. 창에는 버전, 지금 버전 다음부터 바뀐 점, 실행할 명령과 단추가 있습니다. 바뀐 점이 창보다 길면 `↑` `↓` `PgUp` `PgDn` `Home` `End`나 마우스 휠로 넘겨 봅니다. 바뀐 점을 읽지 못했으면 볼 수 있는 주소가 대신 나옵니다.

| 단추 | 하는 일 |
|---|---|
| 업데이트(`u`) | 보여 준 명령을 실행합니다. 여기서 실행할 수 없는 설치 방법이면(아래 표) 이 단추 없이 방법만 보여 줍니다. |
| 나중에(`l`, Esc) | 하루 뒤에 다시 알립니다. 처음에 골라져 있어, 다른 데 쓰려던 Enter로 설치되지 않습니다. |
| 이 버전 건너뛰기(`s`) | 그 버전은 다시 알리지 않습니다. 더 새 버전이 나오면 알립니다. |

**업데이트한 뒤** 새 버전을 처음 켜면 바뀐 점을 창으로 한 번 보여 줍니다. 다른 방법(`brew upgrade`, `apt` 등)으로 올렸어도 같고, 프로그램 안에 들어 있는 글이라 인터넷 없이도 나옵니다. 처음 설치한 것이면 뜨지 않습니다(0.1.60 이하에서 올렸는데 전에 새 버전 확인을 한 적이 없으면 처음 설치한 것으로 봅니다). 어느 버전까지 보여 줬는지는 캐시 폴더의 `hdir/seen-version`에 적습니다. 나중에 다시 보려면 **업데이트**(`\ U`)를 실행하세요: 더 새 버전이 없으면 지금 버전의 바뀐 점이 나옵니다.

창은 2초 동안 키나 마우스를 쓰지 않았고, 다른 창·입력·작업이 없을 때만 뜹니다. 뜨는 순간 치고 있던 글자나 붙여넣은 글자는 답으로 받지 않습니다. hdir을 여러 개 켜 두었으면 그중 하나에서만 뜹니다. 답은 캐시 폴더의 `update-quiet-*` 파일에 남아 껐다 켜도, 같은 방법으로 설치한 다른 hdir에서도 지킵니다(캐시 폴더에 쓸 수 없으면 켤 때마다, hdir마다 알립니다). 창 대신 상태 줄에 한 번만 알리게 하려면 `[update]`에 `notify = "status"`를 넣으세요(업데이트한 뒤의 창도 상태 줄 한 줄로 바뀝니다).

어느 쪽이든 화면에 `↑0.1.3` 같은 표시가 남습니다(클래식 화면은 상태 줄 오른쪽 끝의 버전 표시 `v<버전>` 옆에 자리가 있을 때, 자리가 좁으면 `↑<새 버전>`만 먼저 남기고 상태 글자는 자르지 않음; 개발 모드는 제목 줄의 버전 옆). 저절로 설치하지는 않습니다. 작업 중(위 "작업 중 종료"의 대상)에는 업데이트할 수 없고 남은 작업을 보여 주는 창이 열립니다. 질문에 답할 때와 명령을 실행하기 직전에도 다시 확인합니다(`↑` 표시는 그대로). **업데이트**(리더 메뉴 `\ U` 또는 명령 팔레트, 기본 단축키 없음)를 실행하면 버전과 실행할 명령을 보여 주고 물은 뒤 터미널(창 버전은 작업 상자)에서 실행합니다. 패키지 관리자는 새 버전을 아직 모를 때(오래된 색인·캐시)에도 성공으로 끝나므로, 명령 뒤에 설치된 프로그램의 `--version`(Homebrew는 `bin/hdir`나 `bin/hdir-gui` 링크)을 확인합니다. 새 버전이면 묻지 않고 곧바로 두 패널의 위치 그대로 새 버전으로 다시 켜지고, 상태 줄에 한 번 `0.1.3로 업데이트함`이라고 나옵니다. 잃는 것이 있을 때는 스스로 다시 켜지 않습니다: 그사이 시작한 작업, 패널 셸에서 도는 프로그램, 쓰다 만 글자나 열린 창(패널 셸의 프롬프트에 치다 만 글자는 알 수 없습니다), 표시해 둔 파일이나 패키지, 서버·압축 파일·휴지통·찾은 목록을 보는 패널(보기만 하던 도구 창은 닫힙니다). 그때는 상태 줄에 다시 시작하는 키와 바로 바꾸지 않은 이유가 나오고 `↑` 표시 자리에 `재시작하면 0.1.3`이 남으며, 다시 시작(`\ W`)이나 `\ U`로 새 버전을 켭니다. 아직 새 버전이 아니면 나중에 다시 시도하라고 알립니다. 새 버전이 없으면 지금 확인해서 최신인지 알려 줍니다.

| 설치 방법 (실행 파일로 판단) | 실행하는 명령 |
|---|---|
| Homebrew (`hdir`) | `brew update`, `brew upgrade hunchulchoi/tap/hdir` |
| Homebrew (`hdir-gui`) | `brew update`, `brew upgrade hunchulchoi/tap/hdir-gui` |
| apt (Debian·Ubuntu) | `sudo apt-get update`, `sudo apt-get install --only-upgrade hdir` |
| dnf (Fedora·RHEL 계열) | `sudo dnf upgrade --refresh hdir` |
| `cargo install` (`~/.cargo/bin`) | `cargo install --locked --git https://github.com/hunchulchoi/hdir --tag v<버전>` (`hdir`는 `hdir-gui`가 함께 있으면 `--features gui`, `hdir-gui`에서는 `--features gui --bin hdir-gui`로 자신만) |
| Windows의 `cargo install` | 실행 중인 exe는 바꿀 수 없어, 명령만 보여 줍니다. 열린 hdir를 모두 닫은 뒤 실행하세요(`hdir-gui`도 함께 설치했으면 그 창도). |
| winget (Windows, 등록된 뒤부터) | `winget upgrade --id hunchulchoi.hdir --exact --source winget`. 실행 중인 exe는 바꿀 수 없어 명령만 보여 줍니다. hdir와 hdir-gui를 모두 닫은 뒤 실행하세요. winget 심사를 거쳐 올라온 버전만 알립니다(릴리스보다 며칠 늦을 수 있음). 막 올라온 버전은 winget 목록에 나올 때까지 조금 더 걸릴 수 있습니다. |
| Windows의 zip (x64), 설치 스크립트 `get.ps1` | 명령 없이 hdir이 직접 받아 다운로드 폴더에 풉니다. `get.ps1`로 설치했으면 hdir를 모두 닫고 스크립트를 다시 실행해도 됩니다. 아래 [zip으로 쓰는 Windows](#zip으로-쓰는-windows)를 보세요. |
| 그 밖 | 명령 없이 [릴리스 페이지](https://github.com/hunchulchoi/hdir/releases) 주소를 보여 줍니다. |

root로 실행 중이면 `sudo`를 붙이지 않습니다. `hdir-gui` 창에서는 [창 안의 작업 상자](#창에서-프로그램-쓰기)에서 실행합니다. `target` 폴더의 빌드(`cargo run`)는 저절로 확인하지 않습니다. 끄려면 `config.toml`에 `[update]`의 `check = false`를 넣거나 환경 변수 `HDIR_NO_UPDATE_CHECK=1`을 쓰세요(직접 실행하는 업데이트는 그대로 됩니다). 환경 변수를 쓰면 업데이트한 뒤의 창도 뜨지 않습니다.

#### zip으로 쓰는 Windows

릴리스의 zip을 풀어 쓰는 hdir(x64)에서는 **업데이트**가 새 버전을 다운로드 폴더에 받아 풉니다. 0.1.50까지는 이 기능이 없으므로, 그런 버전에서는 새 zip을 한 번 직접 받아야 합니다.

1. 풀 폴더(`<다운로드>\hdir-<버전>-x86_64-pc-windows-msvc`)를 보여 주고 묻습니다. 처음 선택은 `취소`입니다(저절로 뜨는 새 버전 창에서는 `나중에`).
2. 릴리스의 zip과 `.sha256` 파일을 `curl`로 받습니다(https만). 진행은 상태 줄에 나오고 Esc로 취소합니다. 작업 목록(`\ w`)에도 있습니다. 받는 동안 hdir을 끝내려 하면 다른 작업이 돌 때처럼 남은 작업을 보여 줍니다.
3. sha256을 비교합니다. 다르면 지우고 알립니다. 이 값은 zip과 같은 릴리스에서 오므로 받다가 깨진 것을 찾아낼 뿐, 누가 만들었는지를 보증하지는 않습니다.
4. 임시 폴더에 풀어 `hdir.exe --version`이 그 버전인지 확인한 뒤, 폴더 이름을 바꿔 제자리에 둡니다. zip과 임시 폴더는 지웁니다. zip에 위험한 경로, 링크, 암호, 두 번 나오는 이름이 있거나 `hdir.exe`나 `hdir-gui.exe`가 없으면 풀지 않습니다.
5. 다른 설치 방법처럼 묻지 않고 새 폴더의 `hdir.exe`(창에서는 `hdir-gui.exe`)로 다시 켜집니다. 잃는 것이 있어 바로 바꾸지 않았으면 상태 줄에 이유와 새 폴더가 나옵니다. 그사이 새 폴더를 옮기거나 지웠으면 `\ W`를 눌러도 hdir은 끝나지 않고 그렇다고 알립니다.

- **예전 폴더는 지우지 않습니다.** 바로가기, `PATH`, PowerShell 프로필의 `hdir.ps1`이 예전 폴더를 가리켜도 그대로 두면 됩니다. 예전 `hdir.exe`는 켜질 때 자기가 풀어 둔 더 새로운 버전이 있으면 같은 인자로 그것을 켭니다(캐시 폴더의 `update-programs`에 적어 둔 크기와 시각이 같거나 sha256이 같을 때만). `--version`, `--help`, `plugin`은 부른 그 프로그램이 답합니다. 새 버전이 끝날 때까지 예전 것은 뒤에서 기다렸다가 종료 코드를 돌려줍니다(`hdir-gui`도 같고, 창 안에서 다시 시작하면 그때 셸로 돌아갑니다). 새 버전이 켜지지 못하거나 켜지자마자 죽으면 예전 버전이 켜지고, 새 폴더를 지워도 그렇습니다. **관리자 권한으로 실행**한 hdir은 다운로드 폴더의 프로그램을 켜지 않으므로 넘기지도 받지도 않고 릴리스 주소를 보여 줍니다(UAC를 끈 PC처럼 늘 관리자인 계정은 예외).
- 같은 이름의 폴더가 이미 있으면 그 안에 쓰지 않습니다. 직접 풀어 둔 폴더는 두 exe가 릴리스와 같을 때만 그대로 쓰고, 다르거나 없으면 폴더가 막고 있다고 알립니다.
- 받는 중에 터미널 창을 닫아 버리면 다운로드 폴더에 `.hdir-new-`로 시작하는 임시 폴더가 남을 수 있습니다. 지워도 됩니다.
- 오프라인 모드에서는 받지 않습니다. 다운로드 폴더를 찾지 못하면 릴리스 페이지 주소를 보여 줍니다.

(In English: an hdir run from the Windows zip (x64) fetches a new version by itself. **Update hdir** shows the folder it will make, `<Downloads>\hdir-<version>-x86_64-pc-windows-msvc`, and asks (Cancel is chosen); it gets the zip and its `.sha256` from the release over https, with the progress on the status line and Esc to cancel, compares the sha256 (which tells of a damaged download, not of who made it), unpacks into a temporary folder, checks `hdir.exe --version`, and renames that folder into place. The zip and the temporary folder are deleted. A zip with an unsafe path, a link, a password, a name twice or without one of the two programs is refused whole. Then it restarts with the program of the new folder as after any update, with nothing asked; if that is gone by the time of a later restart, hdir stays and says so. The old folder is never deleted, and shortcuts, `PATH` and the `hdir.ps1` of the PowerShell profile may go on pointing to it: at its start the old hdir looks whether it has unpacked a newer version and starts that one with the same arguments (only when size and time, or else the sha256, are those kept in `update-programs` in the cache folder; not for `--version`, `--help` and `plugin`); it waits until that has ended and gives its exit code. Where the new version cannot start or crashes at once, the old one starts, as it does when the new folder is deleted. An hdir run as administrator starts no program from Downloads: it neither fetches nor hands over, and shows the address of the release (an account that is always an administrator, as with UAC off, is no such case). A terminal closed during the download may leave a folder `.hdir-new-…` in Downloads, which can be deleted. A folder of that name that is there already is never written to: it is used when its two programs are those of the release, else it is said to be in the way. Nothing is fetched in the offline mode. Versions up to 0.1.50 do not have this: from those, fetch the new zip by hand once.)

hdir checks for a new version at start and every 6 hours while it runs (a check in the last 10 minutes is reused). It reads one version number from `https://hunchulchoi.github.io/hdir/latest.txt`, for Homebrew installs from the tap's formula (`hdir` or `hdir-gui`, whichever is running), or for winget installs from GitHub's list of the package in winget-pkgs, with the system's `curl`, over https only (and, only when there is a newer version, what is new from `changes.txt` on the same site), sending no identifier, version or system data (GitHub sees the IP address, as with any request). Failures are silent and tried again after 15 minutes; only after two in a row that reached nobody it asks about the [offline mode](#offline-mode-closed-networks). A newer version is told in a window with the versions, what is new since the running one (the arrows, PgUp, PgDn, Home, End or the wheel go through a long list; its address where it could not be read), the exact commands and these buttons: **Update** (`u`; not there where the commands cannot run from hdir), **Later** (`l` or Esc, chosen at first so that an Enter meant for something else installs nothing: told again after a day) and **Skip this version** (`s`: only a newer one is told). It comes only after 2 seconds without a key or the mouse, when no other window, input or job is in its way; what is being typed or pasted at that moment is no answer; of several hdir that run, one tells it. The answer is kept in the cache folder (`update-quiet-*`) for the next start and every other hdir of the same installation (where that folder cannot be written, every start and every hdir tells it). `notify = "status"` under `[update]` tells it once on the status line instead. Either way `↑version` marks it, and nothing is installed by itself. **Update hdir** (leader `\ U` or the command palette) shows the versions and the exact command from the table above, asks and runs it in the terminal (in `hdir-gui`, in a [box in the window](#창에서-프로그램-쓰기)). A package manager that does not have the new version yet also succeeds, so hdir then asks the installed program for its `--version` (through the `bin/hdir` or `bin/hdir-gui` link for Homebrew) and, when it is the new one, restarts with it at once, both panels where they are, and says `Updated to 0.1.3` once on the status line. It does not restart by itself where that would lose something: a job that began meanwhile, a program in the panel shell, a text half typed or an open window (what stands at the prompt of a panel shell is not known), marked files or packages, a panel on a server, in an archive, the trash or a found list (a tool window that only shows something is closed). Then the status line names the restart key and the reason, `0.1.3 after a restart` stands where the `↑` mark was, and `\ W` (restart) or `\ U` starts the new one. On Windows a `cargo` or winget install is only shown the command, because a running exe cannot be replaced: close every hdir first (and every hdir-gui window, which winget always installs, and a `cargo` install has when built with it). One from the zip fetches the new version into the Downloads folder (above). The first start after an update, however it was made, shows what is new once in a window (a line on the status line with `notify = "status"`); the text is in the program, so it needs no internet, and `hdir/seen-version` in the cache folder says what was shown. **Update hdir** shows it again when there is no newer version. Turn the check off with `check = false` under `[update]` or `HDIR_NO_UPDATE_CHECK=1` (only the variable keeps the window after an update away too).

### 설치 스크립트

소스에서 설치할 때 clone한 폴더에서 스크립트를 실행하면 아래 단계를 차례로 처리합니다. 단계마다 묻고, 기본값은 대부분 "예"입니다. 수동 설치(`cargo install --path .`)만으로도 충분하며, 스크립트는 편의입니다.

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
| 4. icons | macOS·Linux: `auto`는 Windows Terminal과 macOS iTerm2만 감지하므로, 그 밖의 터미널을 위해 `config.toml` 최상위에 `icons = "nerd"`를 넣을지 묻습니다(없으면 파일 생성, 이미 `icons =` 줄이 있으면 확인 후에만 교체, 중복 없음, 같은 폴더의 임시 파일에 써서 바꾸므로 실패해도 원본은 그대로). Windows: 기본값 `auto`를 두고, 터미널 글꼴을 바꾸지 않았다면 `icons = "nerd"` 안내만 합니다. |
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

`:`를 누르면 명령줄이 열립니다. `cd <경로>`, `cd -`, `cd`는 hdir 안에서 처리하고, 그 밖의 명령은 `$SHELL -c`로 실행합니다. `$SHELL`이 없는 Windows에서는 `pwsh`(없으면 `powershell`)에 `-NoProfile -Command`로 넘기고, `cd D:`는 그 드라이브의 루트로 갑니다. `cd`, Ctrl+G, 핫리스트의 폴더·좌우 쌍 이동이 바로 끝나지 않으면(끊긴 네트워크 드라이브, 느린 서버 등) 화면을 멈추지 않고 기다리며, 그동안 키 입력·클릭·붙여넣기가 있으면 이동을 취소하고 그 입력은 평소대로 처리합니다. ssh 연결은 키를 눌러도 계속되며, 비밀번호를 물어야 하면 열어 둔 창(대화상자·명령줄·뷰어 등)이 모두 닫힌 뒤에 터미널에서 묻습니다(그 전에 미리 친 입력은 버립니다). 원격 파일을 내려받은 뒤에 터미널을 쓰는 F4 편집기와 연결 프로그램도 같습니다. 직접 누른 키로 여는 로컬 편집기는 바로 열립니다. 무언가 기다리는 동안에는 상태줄이 알려 주고, 가로막는 창이 바뀌면 다시 알립니다. 연결이 끝났을 때 창이 열려 있거나 그 패널을 그사이에 썼으면 패널을 바꾸지 않고 `:ssh 이름`으로 열라고 알립니다. 원격 패널에서는 그 서버에서 실행합니다.

### 명령줄 완성 (Tab)

`:` 명령줄에서 Tab을 누르면 커서 왼쪽의 단어를 완성합니다. Alt·Ctrl·F키는 필요 없습니다.

- 첫 단어는 별칭, `cd`·`ssh`·`local`, `PATH`의 실행 파일입니다(`|`·`;`·`&&`·`||`·`(`, `sudo`·`env`·`VAR=x` 뒤도 명령 자리이며, 별칭은 줄의 첫 단어에서만). `/`가 들어 있으면 경로입니다. `PATH`의 빈 항목과 상대 경로 항목은 건너뜁니다.
- 그 밖의 단어와 `<`·`>` 뒤는 활성 패널의 실제 폴더를 기준으로 파일·폴더를 찾습니다(`~/`는 홈). `cd`에는 폴더만 나옵니다. 숨김 파일은 `.`으로 시작할 때만 나옵니다. `$HOME` 같은 변수나 `*`가 든 단어는 완성하지 않습니다.
- 하나면 바로 넣고 빈칸을 붙입니다(폴더는 `/`만). 여럿이면 공통 부분까지 넣고 목록을 띄웁니다. Tab·Shift+Tab으로 고르고, Enter는 보이는 이름을 고릅니다(그때는 실행하지 않음). Esc는 치던 대로 되돌리고, 다른 키는 고른 채로 이어서 칩니다. 따옴표 안 중간에서 Tab을 누르면 따옴표를 연 채로 뒷부분을 둡니다. 커서가 어떤 상태인지 확실하지 않으면(따옴표 안의 `$(`, `--%` 등) 아무것도 내놓지 않습니다. PowerShell은 따옴표로 시작한 단어를 닫는 따옴표에서 끝내므로, 따옴표 친 폴더를 넣으면 커서를 닫는 따옴표 앞에 둡니다.
- 공백·따옴표·`$` 등이 든 이름은 셸에 맞게 감싸서 넣고, `-`로 시작하는 이름은 앞에 `./`를 붙이며, 치기 시작한 따옴표를 유지합니다. 안전하게 쓸 수 없는 이름은 내놓지 않습니다: 제어 문자가 든 이름은 bash·zsh·fish·PowerShell에서만, `%`·`!`가 든 이름은 cmd에서 제외, PowerShell의 `[ ]` 이름은 `-LiteralPath` 뒤에서만, UTF-8이 아닌 이름은 항상 제외.
- macOS·Windows는 정확히 맞는 이름이 없으면 대소문자를 무시합니다. macOS에서는 입력한 한글이 분리형(NFD) 파일 이름과도 맞습니다.
- 읽기는 뒤에서 하며(`찾는 중…`), 이름만 읽고 파일 내용은 열지 않습니다. `PATH` 목록은 1분 동안 보관합니다. 1.5초 안에 답이 없는 `PATH` 폴더는 빼고 보여 주며(공통 부분만 넣고 빈칸은 붙이지 않음) 다시 기다리지 않습니다. 폴더 하나에서 20,000개까지만 읽습니다.
- 서버 패널에서는 서버의 경로만 완성합니다(명령 이름과 `~`는 제외). 압축 파일 안에서는 명령줄 자체를 쓸 수 없습니다.

### Tab completion in the command line

In the `:` line, Tab completes the word left of the cursor. No Alt, Ctrl or F keys are needed.

- The first word is an alias, `cd`, `ssh`, `local` or a program in `PATH` (a command also begins after `|`, `;`, `&&`, `||`, `(`, `sudo`, `env`, `VAR=x`; aliases only at the start of the line). With a `/` it is a path. Empty and relative `PATH` entries are skipped.
- Other words, and the word after `<` or `>`, are files and folders from the active panel's real folder (`~/` is home). `cd` gets folders only. Hidden names appear only after a `.`. Words with variables such as `$HOME` or a `*` are not completed.
- One match is put in with a blank after it (a folder gets `/` only). With several, the common beginning is put in and a list opens: Tab and Shift+Tab walk it, Enter takes the name shown (without running the line), Esc gives back what you typed, any other key keeps the choice and goes on typing. Inside a quoted word the quote stays open and the rest is kept. Where the state at the cursor is not certain (`$(` inside quotes, `--%` and the like) nothing is offered. PowerShell ends a word that began with a quote at the closing quote, so after a quoted folder the cursor stays before that quote.
- Names with blanks, quotes, `$` and the like are quoted for the shell in use, a name with a leading `-` gets `./` before it, keeping the quote you began with. A name that cannot be written safely is not offered: control characters only in bash, zsh, fish and PowerShell; no `%` or `!` in cmd; `[ ]` in PowerShell only after `-LiteralPath`; never names that are not UTF-8.
- On macOS and Windows, case is ignored when nothing matches exactly. On macOS, typed Hangul also matches decomposed (NFD) file names.
- Reading happens in the background (`Looking…`), names only, never file content. The `PATH` list is kept for a minute. A `PATH` folder that does not answer within 1.5 s is left out (only the common beginning is put in, with no blank) and is not waited for again. At most 20,000 entries of a folder are read.
- On a server panel only paths on the server are completed (no command names, no `~`). There is no command line inside archives.

### 여기서 셸 열기

`\` `!`(명령 팔레트 "현재 폴더에서 내 셸 열기", F9 메뉴 "셸 열기")를 누르면 화면을 내리고 **평소 쓰는 내 셸**(`$SHELL`)을 활성 패널의 폴더에서, 같은 터미널에 엽니다. 자동완성·히스토리·프롬프트·별칭이 그대로입니다. `exit`(또는 Ctrl+D, Windows는 `exit`만)로 돌아오면 아무 키도 묻지 않고 바로 패널로 돌아오며 목록과 Git 표시를 다시 읽습니다. 셸의 종료 상태는 마지막 명령의 것이라 알리지 않습니다(서버 패널에서 상태가 255이고 공유 연결(ControlMaster)이 끊긴 것이 확인되면 연결 끊김만 알립니다). 기본 직접 키는 없고 `[keys.bind]`의 `subshell`로 묶을 수 있습니다. 새 터미널 **창**을 여는 Alt+N은 그대로입니다.

- 셸은 터미널이 여는 방식대로 시작합니다. macOS에서는 로그인 셸(`-l -i`), Linux에서는 대화형 셸(`-i`)이고, sh·bash·zsh·fish·dash·ksh가 아닌 셸은 옵션 없이 실행합니다. Windows에서는 `pwsh`(없으면 `powershell`)를 `-NoLogo`로, 시작하지 못하면 `cmd`를 엽니다(Ctrl+D 대신 `exit`).
- 셸에는 `HDIR_SUBSHELL=1`이 설정됩니다. 그 안에서 hdir을 또 실행하면 상태 줄에 한 번 알리고 그대로 동작합니다.
- 작업 중에도 열 수 있습니다. 실행 중인 작업은 계속되고, 대기 중인 작업의 시작과 작업의 질문(덮어쓰기 등)은 돌아온 뒤에 합니다. 이미 기다리는 질문이 있으면 셸 대신 그 질문부터 보여 줍니다.
- 서버 패널에서는 `ssh -t`로 그 서버의 폴더에서 서버의 로그인 셸을 엽니다. 폴더가 없어졌으면 터미널에 알리고 로그인 폴더(보통 홈)에서 엽니다. 연결이 끊겼으면 알립니다.
- 셸이 스스로 멈추면(`suspend -f`, `kill -STOP $$`) 다시 이어 줍니다.
- 압축 파일 안과 찾기 목록에서는 열 수 없습니다. 셸에서 `cd`해도 패널은 따라가지 않습니다.
- `hdir-gui`에는 터미널이 없어 Alt+N처럼 새 터미널 창을 엽니다(서버 패널이면 창 전체를 쓰는 [작업 상자](#창에서-프로그램-쓰기)에서 엽니다). 창 안에서 쓰려면 `\` `;`([패널에서 셸 쓰기](#패널에서-셸-쓰기))를 쓰세요.
- Alt+N으로 여는 터미널은 `config.toml`의 `terminal`로 정합니다(`terminal = "wezterm start --cwd {dir}"`). `{dir}`이 폴더 자리이고, 없으면 끝에 붙습니다. Windows Terminal은 `terminal = "wt"`나 `"wt -w 0"`처럼 옵션만 적으면 그 폴더에서 열리고, 실행할 명령까지 적을 때는 `wt -d {dir} pwsh`처럼 폴더를 앞에 적으세요.

### Open a shell here

`\` `!` (the command palette's "Open a shell here", the F9 menu) takes the screen down and starts **your own shell** (`$SHELL`) in the active panel's folder, in the same terminal, with your completion, history, prompt and aliases. `exit` (or Ctrl+D; on Windows `exit` only) comes back at once, with no "press a key", and the lists and Git marks are read again. The shell's exit status is that of its last command and is not shown (only on a server panel, a status of 255 with the shared connection (ControlMaster) found gone is told as a lost connection). There is no direct key by default; bind `subshell` under `[keys.bind]`. Alt+N still opens a new terminal **window**.

- The shell starts as your terminal would start it: a login shell on macOS (`-l -i`), an interactive one on Linux (`-i`); a shell other than sh, bash, zsh, fish, dash or ksh gets no options. On Windows it is `pwsh` (or `powershell`) with `-NoLogo`, and `cmd` when that cannot be started (leave with `exit`, not Ctrl+D).
- The shell has `HDIR_SUBSHELL=1`. An hdir started inside it says so once in the status line and runs as usual.
- It works while jobs run. They go on; jobs still waiting start, and a job's question (overwrite and so on) is asked, after you are back. A question that already waits is shown instead of the shell.
- On a server panel it is the server's login shell, over `ssh -t`, in the panel's folder; a folder that is gone is said in the terminal and the shell starts in the login folder (normally home); a dead connection is told.
- A shell that stops itself (`suspend -f`, `kill -STOP $$`) is continued.
- Not inside an archive or on a list of found files. A `cd` in the shell does not move the panel.
- `hdir-gui` has no terminal of its own: it opens a new terminal window as Alt+N does (for a server panel, a [box over the whole window](#창에서-프로그램-쓰기)). For a shell inside the window use `\` `;` ([A shell in the panel](#a-shell-in-the-panel)).
- `terminal` in `config.toml` names the terminal that Alt+N opens (`terminal = "wezterm start --cwd {dir}"`). `{dir}` is where the folder goes; without it the folder comes last. Windows Terminal opens there with nothing but its options (`terminal = "wt"`, `"wt -w 0"`); with a command to run, name the folder first: `wt -d {dir} pwsh`.

### 패널에서 셸 쓰기

`\` `;`를 누르면 반대쪽 패널 자리에 **평소 쓰는 내 셸**이 열립니다. 설정·별칭·프롬프트·자동완성이 그대로이고, `vi`·`less` 같은 화면 프로그램도 그 안에서 돕니다. 활성 패널의 폴더에서 시작합니다. hdir을 실행한 그 셸이 아니라 새로 여는 셸입니다.

셸에 있는 동안 hdir이 가로채는 키는 `\` 하나입니다. F키·Tab·Esc·Ctrl+C까지 나머지는 모두 셸로 갑니다. 한글 입력 안내 창도 뜨지 않습니다. `\` 다음 키가 아래 표에 없으면 둘 다 그대로 셸에 들어갑니다(`\$`, `\ `, 줄을 잇는 `\` Enter). 명령을 치던 중에는 `\;` `\[` `\?`도 글자입니다.

| 키 | 동작 |
|---|---|
| `\` Tab | 파일 패널로 (셸은 옆에 그대로). 파일 패널에서는 Tab 또는 `\` Tab으로 셸에 돌아옴 |
| `\` `\` | 셸에 `\` 한 글자 입력 (`₩` `₩`도 됨). `\n`처럼 표에 있는 글자를 치려면 `\\n` |
| `\` `f` | 전체 화면, 한 번 더 누르면 되돌리기 |
| `\` `;` | 숨기기. 셸과 그 안의 프로그램은 계속 돌고, 다시 열면 그대로 나옴 |
| `\` `[` | 지난 출력 보기(↑↓ PgUp PgDn Home End, 최근 2,000줄). Esc나 `q`로 끝냄. 다른 키를 치면 끝나고 그 키가 셸에 들어감 |
| `\` `n` | 패널에서 고른 파일(없으면 커서의 파일)의 이름을 셸의 커서 자리에 넣기. 실행하지 않음 |
| `\` `c` | 패널의 폴더로 가는 `cd` 명령을 넣기. Enter를 누르면 이동 |
| `\` `g` | 패널을 셸이 있는 폴더로 |
| `\` `q` | 닫기. 앞에서나 백그라운드에서 도는 프로그램이 있으면 먼저 묻고, 백그라운드의 것은 이름도 보여 줌. 셸에서 `exit`를 쳐도 됨 |

- 붙여 넣은 글의 `\`는 그대로 들어갑니다. 셸이나 편집기가 붙여넣기를 구분하면(bracketed paste. zsh, fish, 새 bash) 여러 줄도 한 덩어리로 들어가 바로 실행되지 않습니다. 구분하지 못하면(macOS의 `/bin/bash`·`sh`, Windows의 PowerShell·cmd 등) 터미널에서처럼 줄마다 실행됩니다.
- 화면이 좁아 패널이 하나만 보일 때는 셸이 화면 전체를 쓰고, `\` Tab으로 파일 패널과 번갈아 봅니다.
- 셸에서 프로그램이 돌고 있으면 hdir은 바로 끝나지 않고 창으로 알립니다: `;` 셸로 가기, `X` 그 프로그램도 함께 끝내기(한 번 더 물음). 놀고 있는 셸은 묻지 않고 닫습니다. `&`로 백그라운드에 돌리거나 Ctrl+Z로 멈춰 둔 것도 셸과 함께 끝나므로 이름을 보여 주고 묻습니다. 남기려면 `nohup`이나 tmux를 쓰세요(`nohup`이나 `disown`으로 띄운 것은 묻기는 해도 끝나지 않습니다). 파이프(`a | b &`)에서 첫 프로그램이 먼저 끝난 것은 알지 못합니다.
- 로그 따라가기와 같은 자리를 씁니다. 로그를 열면 셸은 뒤에 남고, `\` `;`로 셸을 부르면 로그가 닫힙니다.
- 셸에 있는 동안 생긴 작업의 질문과 실패 창은 파일 패널로 돌아온 뒤에 뜹니다.
- 리더 키를 바꾸면(`leader_key`) 그 키를 씁니다. 리더 키를 껐어도 여기서는 `\`가 돌아오는 키입니다. 메뉴는 `[keys.leader_shell]`로 바꿉니다.
- 이름은 셸에 맞게 인용하고, 셸이 같은 폴더에 있으면 이름만, 아니면 전체 경로를 넣습니다. `-`로 시작하는 이름에는 `./`를 붙입니다. 안전하게 적을 수 없는 이름이 하나라도 있으면 아무것도 넣지 않고 알립니다. 따옴표 쓰는 법을 모르는 셸(csh, nu 등)에는 따옴표가 필요 없는 이름만 넣습니다.
- `\` `c`와 `\` `n`은 셸이 프롬프트에 있을 때만 됩니다. hdir이 셸에서 명령을 실행하는 일은 없습니다. 넣은 것은 직접 Enter를 눌러야 실행됩니다. `\` `c`는 이미 친 글자가 있으면 하지 않습니다.
- 마우스는 셸에 전달하지 않습니다. 셸에서 `cd`하면 패널이 따라가게 하려면 `config.toml`에 `panel_follows_shell = true`를 적으세요(기본은 끔, 셸에 있는 동안만 따라감). 파일 패널로 돌아오면 목록과 Git 표시를 다시 읽습니다.
- 다른 셸을 쓰려면 `config.toml`에 `panel_shell = "fish"`처럼 이름이나 전체 경로를 적습니다. 이 컴퓨터의 패널 셸에만 쓰이고, 명령줄(`:`)과 `\` `!`은 평소의 셸 그대로입니다. 지난 출력은 `panel_shell_lines`로 0~10,000줄까지 정합니다(200칸 너비로 10,000줄이면 메모리 약 64MB). 두 설정은 다음에 여는 셸부터 적용됩니다.
- **서버 패널**에서 `\` `;`를 누르면 그 서버의 로그인 셸이 그 폴더에서 열립니다(지금 연결을 씀). 이 컴퓨터의 셸과 서버마다의 셸은 따로 살아 있고, 화면에는 하나만 보입니다. `\` `;`는 활성 패널이 있는 곳의 셸을 부르고, `\` Tab은 보이는 셸로 갑니다.
  - `\` `n` `c` `g`는 활성 패널이 그 서버에 있을 때 됩니다. 셸에서 무엇이 도는지는 서버에 물어서 알므로 잠깐 기다릴 수 있습니다. 물을 수 없는 서버에서는 하지 않고 알립니다.
  - 연결이 끊기면 마지막 화면을 남기고 알립니다. 그때 돌던 프로그램은 서버가 끊긴 것을 알면 끝납니다(늦을 수 있음). 남기려면 서버에서 tmux나 `nohup`을 쓰세요.
- `hdir-gui` 창에서도 같습니다. 붙여넣기는 Cmd+V(Linux와 Windows는 Ctrl+Shift+V나 Shift+Insert)이고, 조합 중인 한글은 커서 자리에 보입니다. [글자 크기 키](#gui-창-hdir-gui)(Cmd나 Ctrl과 `+`·`-`·`0`)도 셸로 가지 않고 창이 받습니다.
- **Windows**에서는 `pwsh`(없으면 `powershell`)가 프로필까지 읽고 열립니다(Windows 10 1809부터). `\` `g`와 `panel_follows_shell`이 셸의 폴더를 알 수 있게, 프로필을 읽은 뒤 프롬프트 앞에 폴더를 알리는 보이지 않는 표시(OSC 9;9)를 붙입니다. 세션에서 프롬프트를 새로 정의하면 폴더를 모르게 되고, 그때 `\` `n`은 전체 경로를 넣습니다. "프로그램이 돌고 있음"은 셸이 띄운 콘솔 프로그램이 있는지로 봅니다(메모장 같은 창 프로그램은 세지 않음).
- 안 되는 곳: 휴지통·압축 파일·찾기 목록.

### A shell in the panel

`\` `;` opens **your own shell** in the other panel's place, with your settings, aliases, prompt and completion; full-screen programs such as `vi` and `less` run in it. It starts in the active panel's folder. It is a new shell, not the one hdir was started from.

While you are in it hdir keeps one key, `\`. Everything else, F-keys, Tab, Esc and Ctrl+C included, goes to the shell, and there is no notice about Hangul input. A key after `\` that is not in the table goes to the shell together with it (`\$`, `\ `, `\` Enter to continue a line); while a command is being typed `\;`, `\[` and `\?` are text too.

| Key | Action |
|---|---|
| `\` Tab | To the file panel; the shell stays beside it. Tab or `\` Tab there comes back |
| `\` `\` | Types one `\` into the shell. For a letter of this table after it, as in `\n`, type `\\n` |
| `\` `f` | Full screen, and back |
| `\` `;` | Hide it. The shell and what runs in it go on, and are there when you open it again |
| `\` `[` | Look at earlier output (↑↓ PgUp PgDn Home End, the last 2,000 lines). Esc or `q` ends that; any other key ends it and is typed |
| `\` `n` | Insert the names of the selected files (or the one under the cursor) at the shell's cursor; nothing is run |
| `\` `c` | Type the `cd` to the panel's folder; Enter goes there |
| `\` `g` | The panel goes to the shell's folder |
| `\` `q` | Close it. With a program in front or in the background it asks first, and names those in the background; `exit` in the shell does it too |

- A `\` in pasted text is just text. Where the shell or the editor knows bracketed paste (zsh, fish, a recent bash), several lines go in as one piece and are not run at once. Where it does not (`/bin/bash` and `sh` on macOS, PowerShell and cmd on Windows), each line runs, as in any terminal.
- With room for one panel only, the shell takes the whole screen and `\` Tab changes between it and the files.
- While a program runs in the shell hdir does not quit at once but says so: `;` goes to the shell, `X` ends the program too (asked once more). An idle shell is closed without a question. What you put in the background with `&`, or stopped with Ctrl+Z, ends with the shell as well, so it is named and asked about too. Use `nohup` or tmux to keep it (what was started with `nohup` or `disown` is asked about, but does not end). A pipeline (`a | b &`) whose first program is over already is not seen.
- It shares its place with a followed log: with the log open the shell stays behind it, and `\` `;` closes the log for the shell.
- A job's question and the failure box wait until you are back in the files.
- With another `leader_key` it is that key. With the leader key turned off, `\` is still the way back here. `[keys.leader_shell]` changes the menu.
- Names are quoted for the shell; where the shell is in the same folder they are names alone, else whole paths, and one that starts with `-` gets `./`. If one of the names cannot be written safely nothing is typed. A shell whose quoting is not known (csh, nu and others) only gets names that need no quotes.
- `\` `c` and `\` `n` work only at the shell's prompt. hdir never runs anything in the shell: what it types there runs when you press Enter. `\` `c` does nothing while something is typed already.
- The mouse is not passed on. With `panel_follows_shell = true` in `config.toml` the panel goes where a `cd` in the shell goes, while you are in the shell (off by default). Back in the files, the lists and Git marks are read again.
- For another shell write its name or whole path in `config.toml`, as in `panel_shell = "fish"`. It is used for the panel shell of this computer alone; the command line (`:`) and `\` `!` keep your usual one. `panel_shell_lines` sets how much earlier output is kept, 0 to 10,000 lines (about 64 MB of memory for 10,000 lines 200 columns wide). Both hold for the next shell that is opened.
- On a **server panel** `\` `;` opens your login shell on that server, in the panel's folder, over the connection there is. The shell of this computer and one for each server live side by side, and one of them is on screen: `\` `;` calls the shell of the place the active panel is in, `\` Tab goes to the one you see.
  - `\` `n` `c` `g` work while the active panel is on that server. What runs in the shell is asked of the server, so they may take a moment; where the server does not tell, nothing is done and you are told.
  - When the connection breaks, the last screen stays and hdir says so. What ran in the shell ends once the server notices, which may take a while; use tmux or `nohup` there to keep it.
- The `hdir-gui` window has it too. Cmd+V pastes (on Linux and Windows Ctrl+Shift+V or Shift+Insert), and Hangul shows at the cursor while it is being composed. Cmd (on Linux and Windows Ctrl) with `+`, `-` or `0` does not go to the shell: it changes the size of the letters.
- On **Windows** `pwsh` (or `powershell`) opens with your profile (Windows 10 1809 or later). So that `\` `g` and `panel_follows_shell` know its folder, hdir puts an invisible mark that tells it (OSC 9;9) in front of your prompt once the profile is read. If you define another prompt in the session the folder is no longer known, and `\` `n` types whole paths. A program is running when the shell started one that uses the console (one with windows, such as Notepad, does not count).
- Not in the trash, an archive or a list of found files.

## 기본 키 (`mdir` 프리셋)

| 키 | 동작 | 키 | 동작 |
|---|---|---|---|
| F1 | 도움말 | F2 / Shift+F6 | 이름 바꾸기 |
| F3 | 보기 | F4 | 편집 (`$EDITOR`) |
| F5 | 복사 | F6 | 이동 |
| F7 | 새 폴더 | F8 / Delete | 삭제 (휴지통) |
| Shift+F7 | 새 파일 (빈 파일, 이미 있는 이름은 덮어쓰지 않음; Ctrl+Z는 아직 비어 있을 때만 지움) | | |
| Alt+F8 | 휴지통 보기 (F5/Enter 복원 · F7 비우기 · F8/Delete 영구 삭제 · Esc/Backspace 이전 폴더로) | F9 | 메뉴 |
| `+` (휴지통 보기) | 오래된 항목 선택 (N일 이상, 기본 30) | Ctrl+S / Alt+S (휴지통 보기) | 최신순 / 크기순 |
| F10 / `q` | 종료 (cd) | Shift+F10 / Ctrl+X | 종료 (cd 없음) |
| Tab | 패널 전환 | Space / Insert | 선택 |
| ← | 왼쪽 패널로 | → | 오른쪽 패널로 |
| Home / End | 파일 패널 3단계 이동: 맨 위(폴더 시작) ↔ 첫 파일 ↔ 파일 끝 (`vim` 프리셋의 `g` / `G`도 같음; 폴더만 있거나 파일만 있으면 한 번에 끝으로) | | |
| Enter / Backspace | 들어가기 / 상위 | `.` | 숨김 파일 표시 |
| `~` | 홈 폴더로 (서버 패널은 그 서버의 홈, 압축 파일 안에서는 나가서 로컬 홈) | | |
| Ctrl+G | 경로를 입력해 바로 이동. 파일 경로면 그 폴더로 가서 커서를 파일에 둠 (`~`·상대 경로·따옴표·`file://` 가능, 서버 패널은 서버의 경로, 없는 이름은 폴더만 열고 `없음: 이름`, 숨김 파일이면 이 패널의 숨김 표시를 켬). 명령줄 `cd 파일경로`도 같음. Windows에서 `D:폴더`는 패널이 그 드라이브에 있으면 지금 폴더에서, 아니면 그 드라이브의 최상위에서 찾고, `\폴더`는 패널의 드라이브에서 찾음 | | |
| Ctrl+Z | 되돌리기 | Ctrl+T | 클래식/개발자 모드 |
| Ctrl+F5 | [패널 새로 고침](#설정) (활성 패널의 폴더를 다시 읽기) | | |
| Alt+I / Alt+Enter | 속성 보기 (커서 항목) | | |
| Shift+Enter / Ctrl+O | 연결 프로그램 선택 | `:` | 명령줄 |
| Alt+F1 / Alt+F2 | 왼쪽/오른쪽 패널 위치 (로컬·드라이브·서버) | Esc | 진행 중인 작업 취소, 필터 해제 |
| `\` `g` `d` | 활성 패널의 드라이브·서버 목록 (F9 메뉴, 명령 팔레트에서도) | | |
| `\|` (Shift+`\`) | [커서에 있는 파일의 메뉴](#파일-메뉴) | | |
| F11 / Alt+D | 즐겨찾기 (핫리스트) | F12 / Alt+H | 최근 경로 |
| Alt+F10 / Alt+T | 디렉터리 트리 | Ctrl+S / Alt+S | 정렬 |
| Ctrl+F / Alt+F | 빠른 필터 | `+` / `-` | 패턴으로 선택 / 선택 해제 |
| Alt+F7 / Alt+G | 파일 찾기 (이름·내용, 원격 패널은 서버에서 rg/grep; 결과 화면 Enter 그 줄 보기, Alt+O 폴더로, Alt+Q 미리보기, Tab 패널 목록, Alt+R 정규식, Alt+C 대소문자) | Ctrl+R / Alt+R | 이름 일괄 변경 |
| `\` `F` | 컴퓨터 전체에서 이름으로 찾기 (macOS Spotlight, Linux plocate, Windows는 Everything이나 Windows Search; 명령 팔레트에서도) | | |
| `*` | 선택 반전 (파일만) | Ctrl+K / Alt+K | 파일 내용 비교 |
| Ctrl+A | 전체 선택 (파일·폴더, 다시 누르면 해제; 휴지통 보기에서도) | | |
| Ctrl+Y / Alt+Y | 폴더 비교·선택 복사 | Ctrl+Q / Alt+Q | 빠른 보기 (반대편 패널에 미리보기) |
| `f` | [미리보기를 전체 화면으로](#full-preview) (미리보기가 있을 때, 다시 누르거나 Esc로 돌아감) | | |
| Ctrl+L / Alt+L | 열 구성 전환 (활성 패널, `[columns]`) | Alt+= / Alt+- | 커서 파일과 같은 확장자 선택 / 해제 |
| Ctrl+P / Alt+P | 파일 점프 (하위 파일을 퍼지로 찾아 바로 이동) | Ctrl+E / Alt+X | 명령 팔레트 (명령을 이름으로 찾아 실행) |
| Alt+Z / Ctrl+N | 폴더 점프 (즐겨찾기·자주 간 폴더·zoxide를 퍼지로 찾아 이동) | | |
| Shift+F3 / Alt+V | 로그 따라가기 (`tail -f`, 반대편 패널 자리, 원격 파일도) | | |
| Alt+B | 디스크 사용량 분석 (큰 항목 찾기, 두 패널 위의 창, 로컬·원격) | | |
| Alt+M | 시스템 모니터 (개요·시스템·프로세스·열린 포트·연결·네트워크 탭, `[` `]`로 전환, 반대쪽 패널 자리, 로컬) | | |
| `\ x b` | 외부 시스템 모니터 실행 (btop → htop → top, 서버 패널이면 그 서버에서; 기본 키 없음) | | |
| Alt+J | 작업 목록 (대기·진행·완료, 하나씩 취소) | | |
| Alt+F5 | 압축 만들기 (`.zip`, `.tar.gz`, `.7z`) | Alt+W | 경로 복사 메뉴 (절대·상대·이름·원격) |
| Alt+N | 현재 폴더로 새 터미널 열기 | Alt+E | 현재 폴더를 IDE로 열기 |
| Alt+A | 별칭 관리 (이름 붙인 명령, 명령줄·셸에서 사용) | | |
| Ctrl+Insert / Alt+C | 경로 복사 (선택 항목, 없으면 커서 항목, 클립보드) | | |
| Shift+F8 / Shift+Delete | 영구 삭제 (휴지통 안 거침, 되돌릴 수 없음) | | |
| `\ x j` | 다운로드 정리 (명령 팔레트에도; "이 폴더 정리"는 팔레트; 기본 키 없음) | | |
| `\ x J` | 작업 저널: 한 일 기록 (F9 메뉴, 명령 팔레트에도; 기본 키 없음) | | |

(In English: in the file panel, `Home` and `End` — and `g` / `G` in the `vim` preset — step through three stops when both folders and files are shown: top ↔ first file ↔ last entry. When only folders, only files, or a single file is shown, one press goes straight to the end.)

### 키 목록 보기 (Alt / Ctrl 누르고 있기)

뭘 할 수 있는지 모르겠으면 **Alt나 Ctrl을 0.5초쯤 누르고 있으면** 그 키를 쓰는 동작 목록(`Alt+M 시스템 모니터`처럼)이 화면 아래에 뜹니다. 키를 떼면 닫히고, 그 상태로 다른 키(예: `M`)를 누르면 목록이 닫히며 그 키의 동작이 그대로 실행됩니다. 목록이 떠 있는 동안 맨 위(클래식) 또는 맨 아래(개발자 모드)의 F키 줄은 Alt+F1..F10(Ctrl이면 Ctrl+F1..F10)에 묶인 동작 이름으로 바뀝니다. 지금 화면(패널·휴지통·뷰어)의 키 설정을 따르므로 `[keys]`로 바꾼 키도 그대로 보입니다. 명령줄·필터·대화상자·팔레트·이름 바꾸기·도움말 검색처럼 글자를 입력하는 중에는 뜨지 않습니다.

- **누르고 있기가 되는 곳**: 수정 키만 눌린 것을 알려 주는 터미널(kitty 키보드 프로토콜: kitty, WezTerm, Ghostty, foot 등)과 `hdir-gui` 창. Windows의 터미널에서는 설정과 관계없이 되지 않습니다(`hdir-gui` 창에서는 됩니다). hdir는 시작할 때 터미널에 그 모드를 켜 달라고 요청하고(지원 여부를 물어 본 뒤), 끝날 때·편집기·셸·외부 프로그램·ssh 암호 입력으로 잠시 나갈 때·패닉 때 반드시 되돌립니다.
- **그 밖의 터미널**(위 목록에 없는 터미널, tmux 안, 지원을 알리지 않는 ssh 접속 등): 수정 키만 눌린 것을 알 수 없으므로, **아무 동작도 묶여 있지 않은 Alt+키 / Ctrl+키**를 누르면 같은 목록이 뜹니다. 다음 키를 누를 때까지 떠 있고, Esc는 목록만 닫으며, 다른 키는 목록을 닫고 평소대로 처리됩니다.
- **설정**: `config.toml`의 `[ui] keyboard_enhancement`는 `"auto"`(기본), `true`, `false`입니다. `auto`는 환경 변수로 알아볼 수 있는 터미널(kitty, WezTerm, Ghostty, foot)에서만 켜고, tmux·screen 안이나 알 수 없는 터미널에서는 터미널에 아무것도 묻지 않으므로 시작이 느려지지 않습니다. `true`는 어떤 터미널이든 지원 여부를 물어 보고(응답이 없으면 최대 2초 기다림) 켭니다. `false` 또는 환경 변수 `HDIR_NO_KEYBOARD_ENHANCEMENT=1`이면 끕니다(옛 방식 그대로, 목록은 위의 "묶이지 않은 키" 방식으로만 뜸). **지원되는 터미널에서 글자 입력(한글·AltGr·조합 문자)이 이상하면 `keyboard_enhancement = false`로 끄세요.** SIGTERM·SIGHUP·SIGINT로 끝나도 터미널 설정은 원래대로 되돌립니다. 단 편집기·셸 같은 외부 프로그램이 떠 있는 동안의 SIGINT(Ctrl+C 포함)는 그 프로그램의 것으로 보고 hdir는 무시하므로, 그때 hdir를 끝내려면 SIGTERM을 보내세요. 시작할 때 이미 무시 상태였던 신호(`(hdir &)`, 런처)는 그대로 둡니다.

With the Korean input source on, a command key arrives as Hangul: hdir then runs and answers nothing and says so in a small box (Ctrl/Alt chords with a jamo work as the Latin chord; where text is typed, Hangul is text). `hangul_notice = false` turns the box off.

Hold Alt or Ctrl alone for about half a second and a list of the keys that use it opens at the bottom of the screen ("Alt+M System monitor" ...); release to close it, or press a key with it held and that key runs as usual. The function-key bar shows the Alt+F1..F10 (Ctrl+F1..F10) labels meanwhile. "Hold to show" needs a terminal that reports modifier-only keys (kitty keyboard protocol: kitty, WezTerm, Ghostty, foot; not on Windows) or the `hdir-gui` window. In every other terminal, pressing an Alt+key or Ctrl+key that has no binding opens the same list instead; it stays until the next key (Esc only closes it; any other key closes it and is handled as usual). It never opens while typing into the command line, filter, dialogs, the palette or the help search. `[ui] keyboard_enhancement` is `"auto"` (default: only kitty, WezTerm, Ghostty and foot, never in tmux or screen, nothing is asked so startup is not slowed), `true` (ask any terminal; waits up to 2 s for an answer) or `false`; `HDIR_NO_KEYBOARD_ENHANCEMENT=1` also turns it off. If typing misbehaves in a supported terminal (IME, AltGr, composed characters), set `keyboard_enhancement = false`.

### 파일 메뉴

`|`(Shift+`\`, 한국어 키보드에서는 Shift+`₩`)를 누르면 커서에 있는 것에 할 수 있는 일이 그 줄 옆에 뜹니다. `\ z b`(휴지통 보기에서는 `\ b`)로도, 명령 팔레트(`커서에 있는 파일의 메뉴`)로도 열리고, [창 버전](#마우스-쓰기)과 마우스를 켠 터미널에서는 오른쪽 단추로도 열립니다. ↑/↓와 Enter로 고르고 Esc로 닫습니다. 키는 `[keys.bind]`의 `context_menu`로 바꿉니다.

- 파일, 폴더, 압축 파일, 빈 자리, 휴지통 항목에 따라 줄이 다릅니다. 그 패널에서 할 수 없는 일(예: 서버의 파일 압축)은 나오지 않습니다. 지금만 안 되는 줄은 흐리게 보이고, 커서를 두면 이유가 아래에 나옵니다.
- 압축 파일(`.zip` `.tar` `.tar.gz` `.tgz` `.7z` `.egg`)에는 `압축` 다음에 `압축 풀기` 줄이 있습니다. 여러 개를 골랐으면 모두 압축 파일일 때만 나옵니다(아래 `압축 풀기(열지 않고)` 문단 참고).
- 로그 파일에는 `보기` 다음에 `로그 따라가기` 줄이 있습니다(`tail -f`처럼, 서버의 파일도). 이름으로 로그인지 봅니다: `.log`, `.out`, `.err`, 뒤에 번호나 날짜가 붙은 것(`app.log.1`), `syslog`, `messages`, `dmesg`. 이미 따라가는 파일이면 `로그 따라가기 끝내기`입니다. 다른 이름의 파일은 Shift+F3 / Alt+V로 따라갑니다.
- 여러 개를 골라 두었으면 F8처럼 고른 것 모두의 메뉴입니다. 제목이 언제나 대상(이름이나 개수)을 말합니다.
- 고르면 그 일의 키를 누른 것과 같습니다. 삭제, 복사 등의 확인 창도 그대로 뜹니다.
- 메뉴가 떠 있는 동안 그 파일이 없어지거나 선택이 달라졌으면 아무것도 하지 않고 알립니다.

**File menu**: `|` (Shift+`\`) shows what can be done with the entry under the cursor, beside its row. `\ z b` (`\ b` in the trash view) and the command palette (`Menu of the file at the cursor`) open it too, and [with the mouse](#마우스-쓰기) the right button does. ↑/↓ and Enter choose, Esc closes; bind another key with `context_menu` under `[keys.bind]`. The lines depend on what is there (file, folder, archive, empty place, trash entry), and what the panel cannot do is left out. A line that cannot run just now is dim, and the reason is below when the cursor is on it. An archive file has an `Unpack` line after `Pack` (with entries selected, only when all of them are archive files), which unpacks it without opening it. A log file (by its name: `.log`, `.out`, `.err`, also with a number or a date behind it, `syslog`, `messages`, `dmesg`) has `Follow log` after `View` (like `tail -f`, on a server too), or `Stop following the log` when it is the one being followed; a file of another name is followed with Shift+F3 / Alt+V. With entries selected it is the menu of all of them, as with F8; the title always says which. A line does what its key does, with the same questions. When the file is gone or the selection has changed meanwhile, nothing is done and you are told.

### 리더 키 (`\`)

tmux·zellij·herdr 같은 터미널 멀티플렉서는 Alt/Ctrl 조합을 먼저 가로챕니다. 그런 곳에서도 모든 동작에 닿도록, **`\`를 누른 뒤 키 하나**를 누르는 메뉴가 있습니다(한글 자판에서 `\` 자리에 오는 `₩`도 같습니다). 패널, 휴지통 보기, 뷰어와 아래 "다른 화면의 메뉴"의 목록들에서 열리고, 화면 가운데에 키와 이름을 칸마다 담은 표가 뜹니다(F키·명령·하위 메뉴로 나뉘고, 표가 들어가지 않는 작은 화면에서는 화면 아래에 촘촘한 목록이 뜹니다. 상태 줄에도 `\ 메뉴`가 보입니다).

- 방향키로 골라 Enter로 실행할 수도 있습니다. 처음에는 아무 항목도 고른 상태가 아니고(이때 Enter는 아무것도 하지 않습니다), 첫 방향키가 왼쪽 위 항목을 고릅니다. ←→는 같은 줄에서, ↑↓는 윗줄·아랫줄의 가장 가까운 항목으로 옮기고 끝에서는 멈춥니다. Home/End는 처음/끝입니다. Enter는 고른 명령을 실행하거나 `▸` 하위 메뉴를 열고(오른쪽에 항목이 없는 `▸`에서는 →도 엽니다), 이렇게 연 하위 메뉴는 첫 항목이 골라져 있습니다. 방향키를 쓰다가 위 메뉴로 돌아오면 나온 하위 메뉴가 골라져 있습니다. 글자로 연 하위 메뉴에는 고른 항목이 없고, 이때 ←는 이전 메뉴로 돌아갑니다. 누른 채 반복되는 Enter는 방금 열거나 실행한 것에 전달되지 않으며, 그래서 하위 메뉴를 연 뒤 0.7초 안에 누른 Enter는 무시합니다(다른 키를 누르면 바로 풀립니다).
- 목록의 키를 누르면 그 동작을 실행하고 닫힙니다. `▸`가 붙은 항목은 하위 메뉴(그룹)로, 제목에 `\ s 정렬`처럼 지나온 키가 보입니다. 하위 메뉴에서는 Esc, Backspace, 그리고 ←(고른 항목의 왼쪽에 옮길 곳이 없을 때)가 한 단계 위로 돌아갑니다. 맨 위 메뉴에서는 Esc와 Backspace가 아무것도 하지 않고 닫고, `\` 한 번 더는 어느 단계에서든 닫습니다. 맨 위의 ←는 메뉴를 닫지 않습니다. 목록에 없는 키는 메뉴를 닫고 상태 줄에 "없는 키"만 보입니다(그 키의 평소 동작은 실행하지 않습니다).
- 글자를 입력하는 곳(명령줄, 필터, 이름 바꾸기, 대화상자, 도움말·팔레트·점프의 검색어, 뷰어의 `/` 검색, 모니터·Docker·서비스·패키지의 필터를 입력하는 동안, 별칭 입력 창)에서는 `\`가 그냥 글자입니다. 디렉터리 트리에서는 `\`가 처음으로 가기(Home)라서 메뉴가 열리지 않습니다. 패널에서 `\`를 `[keys.bind]`로 다른 동작에 묶으면 그 묶음이 우선합니다.
- Alt/Ctrl 키 목록(위)에서 묶이지 않은 키를 눌렀을 때 뜨는 목록에도 `\ 로 메뉴`가 안내됩니다. F1 도움말에서 `Tab`을 누르면 리더 키 전체가 하위 메뉴별로 나옵니다.

**지금 안 되는 기능은 흐리게 나옵니다.** 리더 키 메뉴, F9 메뉴, [파일 메뉴](#파일-메뉴), 명령 팔레트, Alt/Ctrl 키 목록, F키 줄, F1 도움말이 모두 그렇습니다. 예를 들면 커서가 `..`에 있을 때의 복사·이동·삭제, 반대편에 파일 패널이 아니라 도구 창·셸·로그·빠른 보기·휴지통이 있을 때의 복사·이동과 두 패널 비교(이 패널에서 고른 두 파일의 비교는 됨), 폴더에 있을 때의 보기·편집, 서버 패널의 파일 점프, 압축 파일 안에서의 이동, 연결이 끊긴 서버의 작업, 등록하지 않은 번호의 즐겨찾기입니다. 메뉴에서 흐린 항목에 커서를 두면 상자 맨 아래 줄에 이유가 나옵니다. 흐린 항목을 고르거나 그 단축키를 누르면 아무것도 실행하지 않고 상태 줄에 같은 이유를 보입니다. 휴지통 보기와 뷰어도 같습니다. 도움말은 연 순간의 상태를 보여 줍니다. Docker·서비스·패키지·예약 작업·Git·`.env` 창과 찾기 결과·다운로드 정리의 리더 키 메뉴도 흐려지며, 흐린 항목의 키는 그 창의 알림 줄에 이유를 보입니다.

What does not work where you are now is drawn dim: in the leader menu, the F9 menu, the [file menu](#파일-메뉴), the command palette, the Alt/Ctrl key list, the function-key bar and the F1 help. Examples: copying with the cursor on `..`, copying, moving or comparing the two panels while a tool window, the shell, a log, the quick view or the trash stands on the other side (two selected files of this panel can still be compared), viewing a folder, jumping to a file on a server panel, moving out of an archive, a favorite number that is not set. With the cursor on a dim entry the bottom line of the menu says why; choosing it, or pressing its key, runs nothing and gives the same reason in the status line. The trash view and the viewer do the same. The help page shows the moment it was opened. The leader menus of the tool windows (Docker, services, packages, scheduled jobs, Git, `.env`), of the find results and of the download cleanup are dimmed the same way, and the key of a dim entry gives the reason in that window's notice line.

F키가 듣지 않는 터미널(아래 macOS 참고)을 위해 맨 위 메뉴의 **숫자가 F키**입니다(0은 F10). 메뉴에는 `F키`로 따로 묶여 보입니다. 메뉴에서 실행한 명령은 그 키를 눌렀을 때와 똑같이 묻고 거절합니다. 붙여 넣었거나 한꺼번에 들어온 키는 확인 창에 답하지 못하고(Esc와 `n`은 됩니다), 되돌리기·종료·편집기·셸·프로그램 실행처럼 묻지 않고 하는 일도 하지 않으며, 그 키로 열린 입력 칸이나 명령 줄에는 Enter가 듣지 않습니다. 상태 줄이 알려 주면 다시 누르세요.

패널: `1` 도움말, `2` 이름 변경, `3` 보기, `4` 편집, `5` 복사, `6` 이동, `7` 새 폴더, `8` 삭제, `9` 메뉴, `0` 종료.

패널 메뉴의 기본값:

| 키 | 동작 | 키 | 동작 |
|---|---|---|---|
| `y` | 복사 | `m` | 이동 |
| `d` | 삭제 | `r` | 이름 변경 |
| `a` | 새 폴더 | `e` | 편집 |
| `v` | 보기 | `/` | 찾기 |
| `f` | 필터 | `j` | 파일 점프 |
| `p` | 명령 팔레트 | `:` | 명령줄 |
| `!` | 셸 열기 | `;` | 패널 셸 |
| `u` | 되돌리기 | `i` | 속성 |
| `o` | 연결 프로그램 | `Y` | 경로 복사 메뉴 |
| `n` | 일괄 이름 변경 | `T` | 휴지통 |
| `A` | 별칭 관리 | `?` | 도움말 |
| `w` | 작업 목록 | `D` | 영구 삭제 |
| `U` | 업데이트 | `Q` | 이동 없이 종료 |
| `W` | [다시 시작](#hdir-다시-시작) | `F` | 컴퓨터 전체에서 찾기 |
| `s` ▸ 정렬 | `n` 이름, `s` 크기, `d` 날짜, `e` 확장자, 대문자 `N` `S` `D` `E`는 반대로, `r` 뒤집기, `x` 기본으로 | `V` ▸ 선택 | `a` 전체 선택, `+` 패턴 선택, `-` 패턴 해제, `*` 선택 반전, `x`/`u` 같은 확장자 선택/해제 |
| `z` ▸ 보기 | `q` 빠른 보기, `f` 미리보기 전체 화면, `t` 정보 열, `p` 패널 수(한 개/두 개), `c` 열 전환, `h` 숨김 파일, `r` 패널 새로 고침, `m` 모드, `s` 마우스(터미널), `b` 파일 메뉴, `o` 설정, `e` 설정 파일 편집, `?` 설명서(README) | `g` ▸ 이동 | `g` 경로로 이동, `h` 홈, `r` 최근 경로, `f` 즐겨찾기, `t` 트리, `z` 폴더 점프, `d` 드라이브·서버, `o` 항목의 폴더(찾기 목록), `1`-`9` 즐겨찾기 번호 |
| `x` ▸ 도구 | `m` 모니터, `d` 디스크 사용량, `j` 다운로드 정리, `J` 작업 저널, `l` 로그 따라가기, `c` 파일 비교, `r` 폴더 비교, `s` 체크섬, `v` 체크섬 비교, `p` 압축, `P` 압축 풀기, `i` IDE, `t` 터미널, `x` 실행 권한, `y` 심볼릭 링크, `n` 새 파일, `a` 패키지, `f` 이 폴더 정리, `o` 권한(chmod), `w` 소유자(chown), `b` 외부 시스템 모니터(btop), `k` Docker, `u` 서비스, `e` 예약 작업, `E` `.env` 관리, `g` Git, `h` 실패 기록, `W` 위키, `z` 동반 도구, `D` 배포 레시피, `+` 플러그인 | `R` ▸ 원격 | `l` 왼쪽 패널 연결, `r` 오른쪽 패널 연결, `x` 서버에서 나오기 |

**0.1.42부터 `mdir`와 `vim` 프리셋의 패널 메뉴가 같습니다.** 다른 화면의 메뉴와 숫자는 그대로이고, 메뉴 밖의 패널 키는 프리셋마다 그대로입니다. `vim` 프리셋에서는 `y m d r a e v T u ? :`가 리더 키 없이 눌러도 같은 동작입니다(`\ y` = `y`). 예전 `mdir` 메뉴에 익숙하다면:

| 동작 | 0.1.41까지 (`mdir`) | 지금 |
|---|---|---|
| 명령줄 · 휴지통 | `\ c` · `\ t` | `\ :` · `\ T` |
| 경로 복사 메뉴 · 별칭 관리 | `\ y` · `\ a` | `\ Y` · `\ A` |
| 선택 ▸ · 보기 ▸ · 원격 ▸ | `\ e` · `\ v` · `\ r` | `\ V` · `\ z` · `\ R` |
| 모니터 | `\ m` | `\ x m` |

`\ c`·`\ t`처럼 지금 비어 있는 예전 글자를 누르면 상태 줄에 새 자리를 알려 줍니다. 나머지 예전 글자는 이제 다른 동작입니다(`\ y` 복사, `\ m` 이동, `\ a` 새 폴더, `\ e` 편집, `\ v` 보기, `\ r` 이름 변경). 복사·이동은 대상 경로를 묻고, 그 창에는 반대편 패널의 폴더가 미리 적혀 있어 Enter를 누르면 바로 시작합니다(글자에 이어 곧바로 들어온 Enter는 무시). `\ e`는 묻지 않고 편집기를 엽니다. `[keys.leader]`에 적은 것은 항상 그대로 적용됩니다. 예전 글자에 적은 표나 항목(`[keys.leader.e]`, `v = "none"`)과 새 글자에 적은 항목(`z = "undo"`)은 적은 대로 되고, "설정 경고"가 무엇이 남고 바뀌고 빠지는지 알려 줍니다.

휴지통 보기: `5` 복원, `7` 비우기, `8` 영구 삭제, `0` 종료(F키), `r` 복원, `d` 영구 삭제, `e` 비우기, `a` 전체 선택, `s` 선택 토글, `+` 오래된 항목 선택, `o` 최신순/크기순, `q` 빠른 보기, `p` 패널 수, `j` 작업 목록, `b` 파일 메뉴, `x` 휴지통 닫기, `Q` 이동 없이 종료, `W` 다시 시작. 뷰어: `1` 도움말, `3` 닫기, `4` 편집, `0` 닫기(F키), `/` 검색, `n` 다음, `f` 필터, `e` 편집, `m` 마크다운 원문/서식, `j` JSON, `v` `.env` 값 가리기/보기, `t` 맨 위, `b` 맨 아래, `?` 도움말, `x` 닫기.

**작업 실패 창**: 복사·이동·삭제·복원·이름 바꾸기·권한·압축·업로드, 서버 접속·서비스·Docker·프로세스 종료·프로그램 실행처럼 시킨 작업이 실패했거나 일부만 끝나면 실패한 항목과 이유를 창으로 보여 줍니다(↑↓·PageUp/PageDown으로 넘기고 Enter·Esc·Space·`q`로 닫습니다. 입력·질문·파일 보기 중에는 끝난 뒤에 뜹니다). 서버 연결 실패 창에서는 `c`(한글 상태의 `ㅊ`도)를 누르면 어디서 막혔는지 확인합니다. ssh 설정, 이름 찾기, 포트, SSH 응답을 차례로 본 결과가 같은 창에 한 줄씩 붙고(서버에 아무것도 보내지 않으며, 중간 서버를 거치는 설정은 직접 확인하지 않습니다), 다시 누르면 처음부터 확인합니다.

**한글 입력 상태**: 명령 키를 받는 곳에 한글이 들어오면(`ㅇ`, `ㅂ`, `가` 등) 아무것도 실행·응답하지 않고 안내 창을 띄웁니다. 영문으로 바꿔 다시 누르면 됩니다(Esc·Enter·Space는 창만 닫고, 다른 키는 창을 닫고 그대로 동작합니다. 확인 창 위에서는 닫기만 합니다). 글자를 입력하는 곳에서는 한글이 그대로 글자입니다. 글자가 필터를 여는 창(Docker·서비스·프로세스·포트·연결·네트워크)에서도 그대로 글자이지만, 필터를 입력하는 중이 아닐 때 그 창의 명령 키 자리(`ㄹ`=`f` 크기, Docker·서비스·포트·연결·네트워크의 `ㄱ`=`r` 새로고침, Docker·서비스의 리더 키, vim 프리셋의 커서 키)에서 온 한글은 안내 창을 띄웁니다. 필터 입력은 Enter·Esc나 글자가 아닌 이동·기능 키로 끝나며, 이동·기능 키로 끝내면 적어 둔 필터는 그대로 적용됩니다. Ctrl/Alt와 함께 온 자모는 같은 자리의 영문 조합으로 동작합니다. 설정 파일에 한글 키를 묶었으면 그 설정을 따릅니다. 끄려면 `hangul_notice = false`.

#### 다른 화면의 메뉴

아래 목록에서도 `\`로 메뉴가 열립니다. 숫자는 그 화면의 F키입니다. `\`를 필터에 넣으려면 `/`를 먼저 누릅니다.

| 화면 | 숫자(F키) | 글자 |
|---|---|---|
| 파일 찾기 결과 | `3` 보기, `4` 편집 | `v` 보기, `e` 편집, `o` 항목의 폴더, `r` 정규식, `c` 대소문자, `q` 빠른 보기, `p` 패널로, `x` 중지/닫기 |
| 다운로드 정리 | `1` 도움말, `8` 휴지통으로, `0` 닫기 | `d` 휴지통으로, `u` 되돌리기, `a` 묶음 선택, `?` 도움말, `x` 닫기 |
| Docker 창 | `2` 시작, `3` 자세히, `4` 중지, `5` 재시작, `6` 셸, `8` 삭제, `0` 닫기 | `u` 시작, `s` 중지, `R` 재시작, `e` 셸, `d` 삭제, `i` 자세히, `l` 로그, `o` 폴더·설정 파일, `x` 닫기 |
| 서비스 창 | `2` 시작, `4` 중지, `5` 재시작, `6` 시스템/사용자, `0` 닫기 | `u` 시작, `s` 중지, `R` 재시작, `c` 시스템/사용자, `l` 로그, `x` 닫기 |
| 패키지 창 | `8` 삭제, `0` 닫기 | `l` 자세히, `/` 거르기, `s` 정렬, `m` 다음 관리자, `r` 다시 읽기, `a` 의존성, `A` 취약점 검사, `y` 이름 복사, `u` 업그레이드, `U` 전부 업그레이드, `d` 삭제, `R` 색인·새 버전, `i` 검색, `I` 설치, `x` 닫기 |
| 동반 도구 창 | `5` 새로고침, `0` 닫기 | `e` 실행/설치, `i` 설치, `r` 새로고침, `x` 닫기 |
| 플러그인 창 | `8` 플러그인 제거, `0` 닫기 | `e` 열기(Enter와 같음), `a` 동작 목록, `/` 거르기, `<` `>` 앞/다음 열로 정렬, `=` 거꾸로 정렬, `y` 복사, `o` 패널에서 보기, `r` 새로고침, `i` 저장소에서 설치, `u` 업데이트, `d` 플러그인 제거, `h` 실패 기록, `x` 닫기 |
| 작업 저널 창 (F키 메뉴 없음) | | Enter 보기, `o` 있는 곳으로, `u` 되돌리기, `/` 거르기, `[` `]` 오늘/이번 주/전부, `y`/`Y` 복사, `d` 기록 지우기, `c` 전부 지우기, `r` 다시 읽기, `f` 전체 화면, `q`/Esc 닫기 |
| 예약 작업 창 | `2` 켜기/끄기, `4` 편집, `5` 새로고침, `7` 추가, `8` 삭제, `0` 닫기 | `a` 추가, `e` 편집, `t` 켜기/끄기, `d` 삭제, `r` 새로고침, `x` 닫기 |
| Git 창 | `2` stage 넣기/빼기, `4` 편집, `5` 새로고침, `7` 모두 stage/추가, `8` 버리기, `0` 닫기 | `t` stage 넣기/빼기, `a` 모두 stage/추가, `c` 커밋, `m` 원격(fetch, pull, push), `n` clone, `u` 전환/꺼내기, `d` 버리기, `g` 변경, `h` 기록, `b` 브랜치, `s` stash, `o` 패널에서 보기, `e` 편집, `/` 거르기, `r` 새로고침, `x` 닫기 |
| `.env` 창 | `2` 주석 전환, `4` 편집, `5` 새로고침, `7` 추가, `8` 삭제, `0` 닫기 | `a` 추가, `e` 편집, `t` 주석 전환, `d` 삭제, `/` 거르기, `r` 새로고침, `u` 이 파일을 `.env`로, `S` `.env.example` 맞추기, `I` `.gitignore`에 추가, `P` 나만 보게(권한), `x` 닫기 |
| 위키 창 | `4` 편집, `5` 새로고침, `7` 추가, `8` 삭제, `0` 닫기 | `v` 열기, `a` 추가, `e` 편집, `d` 삭제, `m` 원문/서식, `o` 폴더로, `r` 새로고침, `x` 닫기 |
| 패널 셸 | | `f` 전체 화면·되돌리기, `;` 숨기기, `[` 지난 출력, `n` 파일 이름 넣기, `c` 셸을 패널 폴더로, `g` 패널을 셸 폴더로, `x` ▸ 도구, `w` 작업 목록, `?` 도움말, `q` 닫기, Tab 파일 패널로, `\` 셸에 `\` 입력 |
| 즐겨찾기 목록 | `2` 이름 바꾸기, `8` 삭제, `9` 닫기 | `r` 이름 바꾸기, `d` 삭제, `u` 위로, `n` 아래로, `x` 닫기 |
| 별칭 목록 | `2` 편집, `8` 삭제, `9` 닫기 | `e` 편집, `d` 삭제, `u` 위로, `n` 아래로, `x` 닫기 |
| 드라이브·서버 목록 (거르기 글자를 치기 전) | `4` 에디터로 열기, `8` 삭제, `9` 닫기 | `a` 추가, `e` 편집, `d` 삭제, `o` 에디터로 열기, `x` 닫기 |

메뉴가 없는 화면의 F키·Ctrl 기능은 이렇게 씁니다.

- 디스크 사용량·시스템 모니터: `d` 또는 `!` = F8(삭제·프로세스 종료, 같은 확인 창). 필터를 입력하는 동안에는 글자입니다.
- 파일 점프: Shift+Tab = F3(보기). 트리 검색줄: Shift+Tab = Ctrl+G(퍼지).
- 폴더 점프: Tab을 누르면 키가 목록으로 가고 `8` = F8(기록에서 지움), Tab이나 다른 글자는 입력으로 돌아옵니다.
- 일괄 이름 변경: Tab으로 "정규식"·"대소문자" 칸에 가서 Space(= F5·F6).

#### macOS 터미널에서 F키와 Alt

macOS의 iTerm2 등에서는 기본 설정으로 F키가 밝기·음량 같은 미디어 키가 되고 Option은 특수 문자를 입력하므로, F키와 Alt 조합이 hdir에 닿지 않을 수 있습니다.

맥 자판의 Option이 Alt입니다. 맥에서 도는 hdir은 화면에 `Opt+M`처럼 보이고, 이 문서의 `Alt+M`과 같은 키입니다. 설정의 `[keys.bind]`에는 `Alt`, `Opt`, `Option` 중 아무것이나 쓸 수 있습니다(어느 운영체제에서나 같음). 맥에서 ssh로 접속한 리눅스의 hdir은 `Alt`로 보입니다. Cmd 조합은 보통 터미널이 자기 단축키로 쓰고 hdir에 보내지 않으므로 hdir은 쓰지 않습니다. `hdir-gui` 창에서는 복사·붙여넣기·글자 크기·종료가 Cmd입니다.

(English: Option is Alt on a Mac. hdir running on a Mac shows `Opt+M` for what this document calls `Alt+M`; the settings take `Alt`, `Opt` and `Option` everywhere. Terminals usually keep Cmd for themselves, so only the `hdir-gui` window uses it.)

- Alt: iTerm2 Settings > Profiles > Keys에서 "Left Option key"를 `Esc+`로 바꿉니다.
- F키: macOS 설정 > 키보드에서 "F1, F2 등의 키를 표준 기능 키로 사용"(Use F1, F2, etc. keys as standard function keys)을 켜거나, `fn`을 함께 누릅니다(`fn`+`F5`).
- 둘 다 바꾸지 않아도 F키·Alt 키의 기능은 `\` 메뉴에 있습니다.

설정(`config.toml`):

```toml
[keys]
leader_key = "\\"        # 메뉴를 여는 키. "," 처럼 바꾸거나 [] / "none"으로 끔 ("\\"이면 "₩"도 함께)

[keys.leader]             # 패널 메뉴: 항목 바꾸기·추가·지우기
f = "disk_usage"          # 동작 이름은 [keys.bind]와 같음
k = "checksum"            # 새 항목
n = "none"                # 항목 지우기 ("" 도 같음)
s.n = "sort_size"         # 그룹 안의 항목 (표 [keys.leader.s] 와 같음)
s.title = "정렬 방식"      # 그룹 이름
[keys.leader.q]           # 새 그룹
title = "내 것"
a = "undo"

[keys.leader_trash]       # 휴지통 보기 메뉴, 같은 문법
[keys.leader_viewer]      # 뷰어 메뉴, 같은 문법
[keys.leader_search]      # 파일 찾기 결과. 그 밖에 leader_cleanup, leader_docker,
                          # leader_services, leader_packages, leader_cron, leader_env,
                          # leader_companion, leader_wiki, leader_plugin, leader_git,
                          # leader_shell, leader_favorites, leader_aliases, leader_locations
[keys.leader_docker]
z = "f4"                  # Docker·서비스 창의 F키는 "f2"…"f8"로 적음
```

정렬 항목의 이름은 `sort_name`, `sort_ext`, `sort_size`, `sort_date`(반대 정렬은 뒤에 `_reversed`를 붙인 `sort_size_reversed` 등), `sort_reverse`, `sort_default`(기본 순서로)입니다. 항목의 키는 글자 하나여야 하고 리더 키와 같을 수 없습니다. 잘못된 항목은 "설정 경고"에 나오고 그 항목만 무시됩니다. 메뉴를 여는 키는 `leader_key`로만 정합니다. TOML에서는 같은 이름의 값과 표를 함께 쓸 수 없으므로 `leader = ","`처럼 `leader`에 값을 쓰면 안 됩니다(쓰면 경고가 나오고 무시됩니다. `[keys.leader]` 표와 함께 쓰면 TOML 오류가 되어 설정 전체가 읽히지 않습니다). 다음은 경고입니다: 리더 키가 맨 위 메뉴의 키와 같을 때(그 그룹에 닿을 수 없음), 리더 키를 `[keys.bind]`·`[keys.trash]`·`[keys.viewer]`가 이미 묶었을 때(그 묶음이 이겨 메뉴가 열리지 않음), 패널 밖의 메뉴에 그 화면이 쓰지 못하는 동작(정렬 등)을 넣었을 때.

Terminal multiplexers (tmux, zellij, herdr) take Ctrl/Alt chords first, so hdir has a leader menu: press `\` (or `₩`) and then one key. It opens on the panel, the trash view, the viewer, the search results, the cleanup view, the Docker, services, packages, scheduled jobs, Git, `.env`, wiki, plugin and companion tools panes, the shell in the panel, the favorites, the aliases and the drives and servers list (while nothing is typed there: `a` add, `e` edit, `d` delete, `o` open in editor), and shows the keys as a table in the middle of the screen (a compact list at the bottom where the screen is too small for it). At the top level the digits are the F keys (`1` Help, `2` Rename, `3` View, `4` Edit, `5` Copy, `6` Move, `7` Mkdir, `8` Delete, `9` Menu, `0` Quit; the trash view has `5` restore, `7` empty, `8` purge, `0` quit, the viewer `1` help, `3` close, `4` edit, `0` close), and `w` jobs, `U` update hdir, `D` delete for good, `!` open a shell here, `Q` quit without changing the shell's folder, `W` [restart hdir](#restart-hdir) (the trash view too); `g d` is the drives and servers of the active panel (typing narrows that list); `g o`, `x f`, `x o`, `x w` are go to the item's folder, clean up this folder, chmod and chown. On macOS terminals F keys are media keys and Option types characters by default: in iTerm2 set Settings > Profiles > Keys > "Left Option key" to `Esc+` to make Alt work, and in macOS Settings > Keyboard turn on "Use F1, F2, etc. keys as standard function keys" (or press `fn`+`F5`) to make F keys work; without either, everything is in `\`. Arrows and Enter work too: nothing is highlighted at first (Enter then does nothing), the first arrow takes the top left entry, Left/Right move along a row, Up/Down go to the closest entry of the row above or below and stop at the ends, Home/End jump to the first and last one. Enter runs the highlighted command or opens a `▸` group (so does Right where nothing is further right), a group opened that way starts on its first entry, and going back returns to the group you left; a group opened by its letter has nothing highlighted, and there Left goes back. A held Enter does not reach what it ran or opened, so Enter within 0.7 seconds of opening a group is ignored (any other key ends that). A key runs its command and closes the menu; a `▸` entry is a group (the title shows the keys so far, e.g. `\ s Sort`); in a submenu Esc, Backspace and Left (where there is nothing to the left of the highlight) go back a level; at the top level Esc and Backspace close it, Left never does, and `\` closes it from any level; an unknown key closes it and says so. `\` is plain text wherever you type (in the Docker, services and monitor windows only while the filter is being typed: press `/` first to start a filter with it), and in the directory tree it keeps meaning Home. In the other screens the digits are their F keys too: search results `3` view, `4` edit (letters `o` folder, `r` regex, `c` case, `q` quick view); cleanup `1` help, `8` to the trash (`u` undo); Docker `2` start, `3` details, `4` stop, `5` restart, `6` shell, `8` remove (`u s R e d i`, `l` logs, `o` its folder); services `2 4 5`, `6` system/user; Git `2` stage/unstage, `4` edit, `5` reload, `7` stage all, `0` close (`t`, `a` the same, `c` commit, `m` remote (fetch, pull, push), `n` clone, `g h b s` the lists, `o` show in panel, `/` filter); favorites and aliases `2` rename or edit, `8` delete (`u` / `n` move). Screens without a menu have plain keys: `!` (F8) in the disk usage and monitor windows, Shift+Tab for F3 in the file jump and for Ctrl+G in the tree search, Tab then `8` for F8 in the folder jump, and Tab to the two boxes plus Space for F5/F6 in batch rename. Change the entries in `[keys.leader]` (also `leader_trash`, `leader_viewer`, `leader_search`, `leader_cleanup`, `leader_docker`, `leader_services`, `leader_packages`, `leader_cron`, `leader_env`, `leader_companion`, `leader_wiki`, `leader_plugin`, `leader_git`, `leader_shell`, `leader_favorites`, `leader_aliases`, `leader_locations`; a pane's F key is written `"f4"`) and the key itself with `leader_key` (`[]` or `"none"` turns the menu off).

**Since 0.1.42 the `mdir` and `vim` presets have the same panel menu.** The panel menu is: `y` copy, `m` move, `d` delete, `r` rename, `a` new folder, `e` edit, `v` view (the digits do the same), `/` find, `f` filter, `j` jump to file, `p` command palette, `F` find on the whole computer, `:` command line, `!` shell here, `;` panel shell, `u` undo, `i` properties, `o` open with, `Y` copy path, `n` batch rename, `T` trash, `A` aliases, `?` help, `w` jobs, `D` delete for good, `U` update, `Q` quit and stay, `W` restart, and the groups `s` sort, `V` select, `z` view, `g` go, `x` tools (`x m` monitor, `x J` journal) and `R` remote. The other screens' menus are unchanged, and so are each preset's keys outside the menu; with `preset = "vim"`, `y m d r a e v T u ? :` also work without the leader key (`\ y` is `y`). If you know the old `mdir` menu:

| Action | up to 0.1.41 (`mdir`) | Now |
|---|---|---|
| Command line, trash view | `\ c` `\ t` | `\ :` `\ T` |
| Copy-path menu, aliases | `\ y` `\ a` | `\ Y` `\ A` |
| Select, view and remote groups | `\ e` `\ v` `\ r` | `\ V` `\ z` `\ R` |
| Monitor | `\ m` | `\ x m` |

An old letter that is free now, such as `\ c` or `\ t`, says in the status line where the thing is. The other old letters now do something else (`\ y` copy, `\ m` move, `\ a` new folder, `\ e` edit, `\ v` view, `\ r` rename). Copy and move ask for the target path, filled in with the other panel's folder, so Enter starts them at once; `\ e` opens the editor without asking. Your `[keys.leader]` entries always win: a table or an entry at an old letter (`[keys.leader.e]`, `v = "none"`) and an entry at a new letter (`z = "undo"`) are obeyed, and the config warnings say what they keep, replace or remove.

도움말(F1, 뷰어 안의 F1도 같음)은 화면 가운데 상자(터미널의 약 80% x 85%, 너비는 76칸 이상)로 뜨고 뒤의 패널이 그대로 보입니다. 왼쪽에는 주제 목록이, 오른쪽에는 고른 주제의 표가 나옵니다(처음에는 `전체`).

| 키 | 하는 일 |
|---|---|
| `Tab` | 일반 단축키와 `\` 단축키(리더 키, 하위 메뉴와 창마다 한 주제)를 바꿔 보기. 검색어는 그대로 |
| ↑ ↓ | 주제 고르기, 표 안에서는 항목 옮기기. Home/End는 처음/끝 |
| → 또는 Enter | 목록에서 표로 들어가기. 표에서는 → ←로 옆 칸 |
| ← | 표의 맨 왼쪽 칸에서 목록으로 |
| PageUp/PageDown | 표를 한 쪽씩 넘기기(목록에 있을 때도) |
| 글자 | 검색 |
| Esc | 검색어 지우기, 없으면 닫기. F1과 표에서의 Enter도 닫기 |

`단축키 없는 명령` 주제에는 키가 따로 없는 명령(Docker, Git, 설정, 권한 변경 등)과 여는 방법(`\ F` 같은 리더 키 경로, 없으면 명령 팔레트)이 나옵니다. F9 메뉴에서 고르는 테마 선택, 키 설정 보기, 설정 다시 읽기, 설정 경고 보기도 여기 있습니다. `[keys.bind]`로 키를 주면 그 명령은 패널 표로 옮겨 갑니다.

마우스로는 주제와 탭을 누르고 휠로 넘깁니다. 상자 안이 60칸보다 좁으면 목록 없이 표만 나오고 화살표는 표에서 움직입니다. 리더 키를 껐으면 탭이 없습니다.

내용은 테두리를 두른 표이며, 구역마다 이름이 테두리에 적히고 키와 뜻이 각자의 칸에 놓입니다. 넓은 상자에는 두세 쌍이 나란히 놓이고, 긴 글은 칸 안에서 다음 줄로 이어지며, 상자 안쪽이 30칸보다 좁으면 표 없이 목록으로 보입니다. 글자 키는 모두 검색어입니다(`q`·`j`·`k`·`?` 포함, vim 프리셋도 같음). 키와 뜻에서 대소문자 구분 없이 찾아(키 이름 `ctrl+g`·`F7`, 한글도 됨) 맞은 항목만 남긴 표를 다시 짜고, 맞은 글자는 색으로, 맞은 개수는 탭마다 표시합니다. 목록에는 맞은 것이 있는 주제만 남고, 커서는 처음 맞은 항목에 놓입니다. 지금 탭에 맞은 것이 없으면 다른 탭에 몇 개 있는지 알려 줍니다. 구역 이름이 맞으면 그 구역 전체가 나옵니다(`단축키 없는 명령`은 맞은 줄만). Backspace는 한 글자, Ctrl+U는 전부 지웁니다. 한 화면에 다 들어가지 않으면 아래 테두리에 `38/292`처럼 보이는 마지막 줄 / 전체 줄 수가 나옵니다. 도움말 안에서 `F2` 또는 `Ctrl+R`을 누르면 내장 마크다운 뷰어로 번들 `README.md`를 바로 읽을 수 있고(오프라인 가능, 읽기 전용. 뷰어에서 열었으면 닫을 때 보던 파일로 돌아감), `F3` 또는 `Ctrl+O`를 누르면 기본 브라우저로 GitHub README 페이지를 엽니다(`hdir-gui`에서는 위 테두리의 `[F2 README]`·`[F3 웹]` 배지를 마우스로 눌러도 됩니다). F키가 안 되는 터미널에서는 패널에서 `\ z ?`를 누르면 내장 README가 열립니다. 키 설정 보기도 같은 표를 검색 없이 전체 화면으로 보여 줍니다.

The help box (F1, in the viewer too) has a list of topics on the left and the tables of the chosen one on the right (`All` at first). It is about 80% of the terminal wide, and at least 76 columns.

| Key | What it does |
|---|---|
| `Tab` | Between the plain keys and those of the leader key (`\`; a topic for each sub-menu and window). The search stays |
| ↑ ↓ | Choose a topic; in the table, go from entry to entry. Home/End: first and last |
| → or Enter | From the list into the table. There → and ← go to the column beside |
| ← | From the first column back to the list |
| PageUp/PageDown | Turn the table, from the list too |
| Letters | Search |
| Esc | Clear the search, or close the box when there is none. F1, and Enter in the table, close it too |

The topic `Commands without a key` has the commands no key is bound to (Docker, Git, settings, permissions and more) and the way to each: the path of the leader key, such as `\ F`, or the command palette. So are four entries of the F9 menu: choose theme, view key settings, reload config and view config warnings. A command you give a key in `[keys.bind]` moves to the tables of the panel.

A mouse press picks a topic or the other tab, the wheel turns the list or the table. A box with less than 60 columns inside has no list, and the arrows move in the table. Without a leader key there are no tabs.

The box draws framed tables: a table per section with its name on the border, the key and its meaning in cells of their own, two or three pairs side by side on a wide box, and a plain list where the box is narrower than 30 columns inside. Type to search the keys and the meanings (case does not matter): the tables are laid out again with what matches, the matches are highlighted and counted in each tab, only topics with a match stay in the list, the cursor stands on the first match, and a section whose name matches is shown whole (of `Commands without a key`, only the rows that match). When only the other tab has matches, the box says how many. Backspace removes a character, Ctrl+U the whole search. When the page is longer than the box, the bottom border says where you are, such as `38/292` (last line in view / lines in all). `F2` or `Ctrl+R` in the box opens this README, which is built in, in the viewer (read-only, works offline; opened over a file you were viewing, that file comes back after it), and `F3` or `Ctrl+O` opens its page on GitHub in the browser; `\ z ?` on a panel opens the built-in one without an F key. The key settings page shows the same tables full screen, without the search.

휴지통 정리(휴지통 보기, Linux·Windows. macOS는 Alt+F8이 Finder의 휴지통을 엽니다): `+`를 누르면 일수를 묻고(처음 값 30, 1~36500) Enter로 지운 지 N×24시간이 지난 항목만 선택합니다. 그때까지의 선택은 바뀌고, 해당하는 항목이 없으면 알리고 선택을 그대로 둡니다(남은 선택이 있으면 `기존 선택 유지`와 개수·크기를 함께 보여 줍니다). 지운 시각을 모르는 항목은 고르지 않습니다. Ctrl+S / Alt+S는 최신순(기본)과 크기순을 바꾸며, 크기를 모르는 항목(폴더 등)은 크기순에서 뒤에 최신순으로 놓입니다. 선택이 있으면 상태 줄에 개수와 크기의 합이 나옵니다. 크기를 모르는 항목이 섞이면 합은 `1.5K 이상 (크기 모름 1개)`처럼 최소값이고, 모두 모르면 합 없이 개수만 나옵니다. 선택만으로는 아무것도 지우지 않으며, 삭제는 F8과 확인 창을 거칩니다. 키는 `[keys.trash]`의 `select_older`, `sort`로 바꿀 수 있습니다.

Windows에서 휴지통이 없는 곳(네트워크 드라이브·공유 등)의 항목은 F8로 지우지 않습니다: Windows가 아주 지워 버리므로 그대로 둡니다. 공유에 있어도 휴지통이 있는 폴더(폴더 리디렉션한 문서·바탕 화면 등)의 항목은 휴지통으로 갑니다. 그러지 못한 항목은 아래의 "휴지통이 없을 때" 질문이 뜹니다. 휴지통의 한도보다 큰 항목도 그대로 둡니다(폴더는 안의 파일을 모두 더한 크기). 한꺼번에 지우는 것을 드라이브마다 합쳐 한도에 이르면 넘치는 항목은 그대로 둡니다. 휴지통에 전부터 있던 것은 세지 않습니다: 자리가 모자라면 Windows가 오래된 것부터 비웁니다. 한도는 Windows의 휴지통 속성에서 드라이브마다 정한 값이며, 그 드라이브에서 휴지통을 쓴 적이 없으면 Windows가 처음에 정하는 값(드라이브 크기의 40 GB까지 10%, 그 위로 5%)으로 추정하고, 그것도 알 수 없으면 지우지 않습니다. 읽을 수 없는 하위 폴더의 크기는 세지 못하므로, 이런 폴더가 한도보다 크면 Windows가 자기 창으로 아주 지울지 물을 수 있습니다. 네트워크 위치(공유·네트워크 드라이브)의 항목에는 위의 한도를 적용하지 않고 Windows에 넘기므로, 너무 큰 항목은 마찬가지로 Windows가 자기 창으로 물을 수 있습니다.

On Windows, F8 leaves items alone where there is no Recycle Bin (a network drive or share, for example): Windows would delete them for good. Items on a share that does have a bin (Documents or Desktop with Folder Redirection, for example) are recycled. For those that cannot be, the "No trash there" question below comes. An item larger than the bin takes is left alone too (for a folder, all of its files together). Of items deleted in one go, those that would bring the sum for a drive up to the limit stay. What was in the bin before is not counted: Windows drops the oldest when it runs out of room. The sum is not compared for items moved to a server (F6): their originals go to the bin one by one, each after its copy is in place, and the first ones may be dropped from the bin again. The limit is the one set for each drive in the properties of the Recycle Bin; where the bin of a drive was never used, it is taken as what Windows starts with (10% of the first 40 GB of the drive and 5% of the rest), and nothing is deleted if that is not known either. What is in a subfolder that cannot be read is not counted: if such a folder is too large after all, Windows may ask in a window of its own whether to delete it for good. The limit above is not applied to items in a network location (a share or a network drive): they are handed to Windows, which may likewise ask in its own window about one that is too large.

**휴지통이 없을 때**: 휴지통으로 보내기(패널의 F8, 디스크 사용량 창의 삭제(패널 폴더 바로 아래 항목만), 다운로드 정리·이 폴더 정리)가 끝났는데 휴지통에 넣지 못해 남은 항목이 있으면, 탐색기처럼 영구 삭제할지 묻습니다(Windows: `Windows가 휴지통에 넣지 않는 항목 N개를 영구 삭제할까요?`, macOS: `휴지통에 넣지 못한 항목 N개를 영구 삭제할까요?`). 묻는 경우는 이렇습니다. Windows: "이 디스크에는 휴지통이 없을 수 있음"으로 거절된 항목, 그리고 네트워크 드라이브·공유의 항목 중 Windows가 휴지통에 넣지 않거나, 접근이 거부되거나, 위치를 확인하지 못한 것(이때 질문 창 끝에 원인을 보여 줍니다). macOS: 홈 휴지통과 다른 디스크(네트워크 볼륨, 외장 디스크 등)의 항목은 시스템의 휴지통 호출이 실패하면 원인이 권한 없음이나 사용 중이어도 묻습니다. 그 호출 전에 항목의 위치를 확인하지 못했거나 취소한 것은 묻지 않습니다. 묻는 항목이 지금 패널의 폴더에 없으면 어디에 있는지도 보여 줍니다. Shift+F8과 같은 빨간 두 버튼 창이라 처음에는 `취소`이고, 창이 막 뜬 때(약 0.3초)에 눌린 키는 받지 않습니다. `삭제`를 고르면 그 항목들만 영구 삭제하며 검사도 Shift+F8과 같습니다. 묻는 항목은 `삭제 실패` 창에 넣지 않으며, 취소하면 항목은 그대로 있고 상태줄에 알립니다. 그 밖의 실패(이 컴퓨터 디스크의 권한 없음·사용 중, 휴지통보다 큼, 취소 등)는 묻지 않습니다. 다른 작업이나 창이 있으면 끝난 뒤에 묻습니다. 서버로 옮긴 뒤의 원본과 Git 창의 변경 버리기는 묻지 않고 알리기만 합니다.

**No trash there**: when a move to the trash (F8 in a panel, delete in the disk usage window for items directly in the panel's folder, the Downloads and folder cleanup) is over and items stayed because they could not be put in the trash, hdir asks, as Explorer does, whether to delete them for good (Windows: `N item(s) Windows would not put in the Recycle Bin. Delete for good?`; macOS: `N item(s) did not go to the trash. Delete them for good?`). It asks in these cases. Windows: items refused with "this disk may have no trash", and items on a network drive or share that Windows would not recycle, that access was denied to, or whose place could not be found (the question then ends with the cause). macOS: items on a disk other than the home trash's (a network volume, an external disk) for which the system's trash call failed, also when the cause is missing rights or a file in use. A failure to find the item before that call, and a cancel, are not asked about. If the items asked about are not in the folder of the active panel, the question also says where they are. It is the red two-button question of Shift+F8: `Cancel` is selected, and keys pressed just as it appears (about 0.3 s) are not taken. `Delete` deletes exactly those items for good, with the checks of Shift+F8. The items asked about are left out of the `Delete failed` box; Cancel leaves them, and the status line says so. Other failures (no rights or in use on a disk of this computer, too large for the trash, cancelled) are not asked about. While another job or window is up, the question waits. The originals of a move to a server and what the Git pane discards are only reported.

영구 삭제(Shift+F8 / Shift+Delete, F9 메뉴)는 휴지통을 거치지 않고 선택한 항목(선택이 없으면 커서 항목, `..`은 제외)을 바로 지웁니다. 로컬 패널의 F8은 그대로 휴지통으로 보냅니다. **되돌릴 수 없습니다.**

지우려는 폴더(휴지통·영구 삭제·다운로드 정리·sudo 삭제)가 즐겨찾기이거나 안에 즐겨찾기가 있으면 확인 창에 경고 줄이 붙고 빨간 두 버튼 창(처음에는 `취소`, Enter만 누르면 지우지 않음)으로 묻습니다. 지운 뒤에는 실제로 없어진 것만 즐겨찾기에서도 뺍니다(디스크나 공유가 사라져 위 폴더까지 안 보이면 그대로 둡니다)(휴지통에서 되살려도 즐겨찾기는 돌아오지 않고, 서버의 삭제는 상관없습니다).

macOS에서 휴지통이 없는 디스크(일부 네트워크 볼륨 등)의 F8은 아무것도 지우지 않고 실패로 알린 뒤, 위처럼 영구 삭제할지 묻습니다. 홈과 다른 디스크의 항목과 심볼릭 링크는 휴지통에 들어가도 Finder의 "되돌려 놓기"가 안 나올 수 있습니다(휴지통에서 끌어내면 됩니다). 링크를 지우면 링크만 휴지통에 들어가고 가리키던 파일은 그대로 있습니다. Finder가 4초 넘게 답하지 않으면 작업 창이 "Finder의 답을 기다리는 중"이라고 알리고, 작업 창이나 작업 목록의 `x`·Del(또는 "모두 취소하고 끝내기")로 취소할 수 있게 됩니다. Finder는 자기가 띄운 암호·오류 창이 닫혀야 답하는데, 그 창은 터미널 뒤에 가려지기 쉽습니다. 취소해도 그 창은 남으니 직접 닫으세요. 거기에 암호를 넣으면 취소한 뒤에도 옮겨질 수 있습니다. 취소 뒤에는 아무것도 더 시작하지 않고(이미 시킨 것은 4초까지 답을 기다립니다) 항목을 하나씩 확인합니다: 이미 옮겨진 것은 옮긴 것으로, 남아 있는 것은 `취소함`으로 알리고 선택해 둡니다. 서버로 옮긴 뒤 원본을 휴지통에 넣을 때와 Git 창에서 변경을 버릴 때도 같습니다. 그때의 취소도 Finder가 4초 넘게 답하지 않아야 Finder에 닿고, 취소 때문에 휴지통에 못 들어간 원본은 서버의 복사본과 함께 남습니다.

When a folder being deleted (to the trash, for good, by the Downloads cleanup or with sudo) is a favorite or holds some, the question says so and is the red two-button one (`Cancel` is selected, so a bare Enter deletes nothing). Afterwards the favorites whose folder is really gone are removed too (they stay when the disk or share went away along with the folder above) (restoring from the trash does not bring them back; deletes on servers do not matter).

On macOS, F8 on a disk that has no trash (some network volumes) deletes nothing, says that it failed, and then asks whether to delete for good, as above. For links and for items of another disk than the home's, the Finder may not offer "Put Back" (drag them out of the trash). Deleting a link moves the link alone; what it points to stays. When the Finder has not answered for 4 seconds, the job window says that hdir is waiting for it, and `x` or Del there or in the job list (or "cancel all and quit") cancels. The Finder answers only once a box of its own (password, error) is closed, and that box is easily hidden behind the terminal; it stays after a cancel, so close it yourself. A password given there may still move the item. After a cancel nothing more is started (what was already asked for has up to 4 seconds to answer) and each item is looked at: one that is gone counts as moved, one that is there is reported as `cancelled` and stays selected. The same goes for the sources of a move to a server and for what is discarded in the Git pane: there too a cancel gets to the Finder once it has not answered for 4 seconds, and a source that the cancel kept out of the trash stays beside its copy on the server.

While a permanent delete (Shift+F8) empties a folder, the number of entries removed inside it is shown beside its name (`folder · 1234 deleted`). Esc stops it part way through a folder too: that folder is not counted as failed, the status line says `Cancelled: … 1 folders partly deleted` (or, if nothing had gone yet, the folder counts as not started) and the items after it are left alone. On a Windows share or mapped drive each file is several round trips to the server, so up to 8 files of one folder are deleted at a time. A local disk, Linux and macOS are emptied one file at a time. On Windows everything inside a folder is opened relative to the handle of the folder it is in, which guards against a folder swapped on the way on a local volume; on a network share the server resolves names by path, so the exposure there is that of `std::fs::remove_dir_all`, used before. A delete on a server (F8 on its panel) is stopped by Esc, and its `rm` there ends with it. It ends also when hdir quits and, if the connection is lost, once the server notices (it goes on until then). What went by then stays gone.

When a permanent delete (Shift+F8) on this computer fails for lack of rights (Linux, macOS), hdir asks whether to delete with sudo (`Cancel` is selected). When something failed for another reason too, or there are more than 5 items, the window about the failure comes first, and the question once you close it. `Delete` runs `sudo -- hdir --delete-confirmed …` on the terminal (in the work box in `hdir-gui`); you type the password to sudo, hdir never sees it. It deletes only the very items you confirmed. Refused even as root: an item that changed meanwhile, a home folder (yours, root's, another user's), a system folder, and anything inside `/usr` (not `/usr/local`), `/bin`, `/sbin`, `/lib*`, `/boot`, `/System`, `/dev`, `/proc`, `/sys`. What runs as root is the hdir file in use: when another user could change it or a folder it is in, hdir does not ask and says why (one from Homebrew belongs to you, as everything of Homebrew does). Items on a disk that keeps no creation times are not deleted with sudo. A file locked on macOS cannot be deleted with any rights: hdir says to unlock it in the Finder's `Get Info` instead of asking. Not for servers yet.

- **확인 창**: 빨간 창의 첫 줄이 "N개를 영구 삭제합니다 · 휴지통을 거치지 않아 되돌릴 수 없습니다"(개수가 맨 앞)이고, 이어서 이름 5개까지(폴더는 `/`, 링크는 `(링크)`), `외 N개`, 폴더·링크 안내가 나옵니다. 첫 줄은 좁은 터미널에서도 잘리지 않고 줄바꿈으로 전부 보이며, 이름의 제어 문자·방향 문자·너비 없는 문자(U+200B 등, 한글 채움 문자)는 `?`로 바뀌고(결합 문자와 풀어쓴 한글은 그대로), 긴 이름은 가운데를 줄여 확장자와 끝 표시를 남깁니다. 터미널이 낮으면 뒤의 줄부터 줄이되 첫 줄과 이름 하나, 버튼, 안내는 남기며, 그것마저 들어가지 않으면(또는 너무 좁으면) 확인되지 않고 창을 키우라는 안내만 나옵니다. 원격 패널과 휴지통 보기의 영구 삭제(F8과 Shift+F8)도 같은 두 버튼 창(처음에는 `취소`)을 쓰며, 첫 줄은 "N개를 영구 삭제합니다 · 되돌릴 수 없습니다"입니다.
- **키**: 버튼은 `삭제` / `취소`이고 처음에는 `취소`가 골라져 있어 Enter만 누르면 아무것도 지우지 않습니다. ←/→/Tab으로 옮기고 Enter가 골라진 버튼을 누릅니다. `y`는 `삭제`를 고르기만 하고 `n`과 Esc는 바로 취소하며, 그 밖의 글자·숫자·공백은 골라진 버튼을 `취소`로 되돌립니다. `삭제`가 골라진 상태에서는 마지막 키 입력 뒤 약 0.3초가 지나기 전의 Enter(와 `[keys.dialog]`로 바꾼 확인 키)를 무시하고(상태줄에 알림), 무시된 키도 그 대기를 다시 시작하며 아무것도 바꾸지 않습니다. 시간은 단조 시계(`Instant`)로 재므로 벽시계를 바꿔도 영향이 없습니다. 또 한 번에 읽힌 입력 묶음에서 첫 키 뒤에 오는 키와, 화면을 그리기 전에 이미 대기 중이던 키는 사람의 결정이 아니라 붙여넣기로 보아 Enter가 무시됩니다. 그래서 붙여넣은 글이 한꺼번에 키로 들어와도(`foo\t\n`, `copy\n` 등) 지워지지 않습니다. 브래킷 붙여넣기(bracketed paste)는 켜지 않았습니다(텍스트 입력 칸의 붙여넣기가 지금처럼 키 입력으로 동작해야 하므로). 터미널이 붙여넣기를 아주 느리게 흘려 보내 한 키씩 따로 읽히면 이 보호가 듣지 않을 수 있고, 붙여넣은 글 뒤에 사람이 0.3초 넘게 쉬었다가 Enter를 누르면 삭제됩니다. 키를 뗀 이벤트는 터미널이 보통 알려 주지 않고 앱도 받지 않으므로 대기는 누른 키만으로 정해집니다. 키를 꾹 눌러 생기는 반복 입력은 대기를 다시 시작하지 않고 답이 되지도 않습니다. Ctrl/Alt/Super를 함께 누른 키(예: Ctrl+Y 폴더 비교)는 답이 아닙니다. 키를 꾹 눌러 생기는 반복 입력은 답으로 치지 않지만, 터미널은 보통 반복 입력을 알려 주지 않으므로 이 보호는 반복을 알려 주는 화면에서만 의미가 있습니다. 대상의 확인 기록(아래)이 오기 전에는 `삭제`가 받아들여지지 않고 상태줄에 `대상 확인 중…`이 나오며, Esc와 `n`은 바로 취소됩니다. 로컬 패널의 F8(휴지통으로 이동) 확인 창만 그대로 Enter로 확정합니다(안에 즐겨찾기가 있을 때는 아니고 위의 두 버튼 창입니다). 원격 F8, 휴지통 보기의 F8(항목이 하나여도), F7(휴지통 비우기: 목록의 모든 항목을 영구 삭제)은 모두 이 두 버튼 창을 씁니다.
- **대상**: 창이 열리면 작업 스레드가 각 항목의 신원(장치·inode, Windows는 볼륨·파일 번호), 링크를 푼 상위 폴더, 시스템이 알려 주는 경우 만들어진 시각을 기록하고, 지우기 직전에 다시 비교합니다(inode 번호가 새 파일에 재사용돼도 만들어진 시각이 다르면 거부하지만, 만들어진 시각을 알 수 없는 파일 시스템에서는 번호가 재사용된 경우를 구별하지 못할 수 있음). 또 기록은 창이 열릴 때의 디스크 상태이므로, 패널이 목록을 읽은 뒤 `current` 같은 링크가 다른 곳을 가리키게 바뀌었는지는 목록이 말해 주는 종류·크기(파일)·수정 시각(파일·폴더)과 대조해 달라졌으면 그 항목을 `목록이 오래됨, 새로 고친 뒤 다시`로 거부합니다(크기와 수정 시각이 우연히 같은 다른 파일은 구별하지 못하며, 패널이 링크를 푼 상위 폴더를 보관하지는 않음). 기록이 없거나(확인하다 실패하면 `삭제 거부: 항목을 확인하지 못함: 시스템의 오류`로 이유를 보여 줍니다), 상위 폴더가 달라졌거나(예: `current` 링크가 `r41`에서 `r42`로 바뀜), 같은 종류의 다른 항목으로 바뀌었거나, 종류가 달라졌거나(파일이 폴더로 등), 목록의 경로와 지울 경로가 같은 항목이 아니면 그 항목은 지우지 않습니다. 한 항목의 기록에 실패하면(창이 뜬 뒤 사라진 경우 등) 그 항목만 거부되고 나머지는 지워집니다. 지울 대상 목록은 창이 열릴 때 정해지며 그 뒤 선택이나 패널을 바꿔도 달라지지 않습니다.
- **링크**: 심볼릭 링크와 Windows 접합점(junction)은 링크 자체만 지우고, 가리키는 곳은 열지도 지우지도 않습니다(폴더 안에 있는 것도 같음).
- **지우는 순간**: 유닛스에서는 항목이 든 폴더를 한 번 열고 그 폴더를 기준으로(`openat`/`unlinkat`) 지우며, 지우기 직전에 장치·inode를 다시 확인합니다. 확인 뒤 상위 폴더가 링크로 바뀌어도 다른 곳을 지우지 않습니다. 남는 틈: 파일·링크는 확인과 지우기 사이에 같은 폴더 안에서 다른 항목이 그 이름으로 바뀌어 들어오면 그것이 지워집니다(링크는 따라가지 않고, 그 폴더에 쓰기 권한이 필요). 비운 폴더를 마지막에 지울 때도 같아서 빈 폴더만 해당됩니다. 512단계보다 깊은 폴더는 비우지 않고 `폴더가 너무 깊음`으로 알립니다(일부는 이미 지워졌을 수 있음). Windows에서 폴더는 링크를 따라가지 않고 한 번 열어 그 핸들로 신원을 확인하고, 안의 것은 든 폴더의 핸들을 기준으로 이름으로 열어 지웁니다(안의 링크·접합점·마운트 지점은 그것만 지우고 들어가지 않음). 핸들을 기준으로 여는 것은 로컬 볼륨에서 도중에 폴더가 바꿔치기되는 것을 막습니다. 네트워크 공유에서는 서버가 이름을 경로로 풀기 때문에, 그 틈은 전에 쓰던 `std::fs::remove_dir_all`과 같습니다. 폴더가 아닌 파일·링크 항목은 경로로 신원을 확인한 뒤 지우므로, 그 사이 같은 이름으로 다른 것이 바뀌어 들어오면 그것이 지워집니다.
- **거부**: 드라이브·파일 시스템 루트, 홈 폴더, 홈 폴더를 품은 폴더는 거부합니다. 경로를 링크까지 풀어 비교하고(Windows에서는 대소문자 무시), 같은 항목인지도 신원으로 비교하며, 루트(`/`)·홈·그 상위 폴더의 bind mount도 같은 항목이라 거부하고 그런 것이 폴더 안에 있으면 그 폴더를 통째로 거부합니다. 홈 폴더로는 `$HOME`과 함께 계정 자체의 홈(유닛스는 `getpwuid`, Windows는 사용자 프로필)도 지킵니다. `$HOME`이 가리키는 폴더가 없어도 적힌 경로는 그대로 지키지만, 존재하는 홈이 하나도 없으면 아무것도 지우지 않고, 홈을 확인하다 "없음" 말고 다른 오류가 나도 아무것도 지우지 않습니다. 홈 쪽 폴더의 신원을 읽을 수 없어도 거부합니다. Windows에서 이름이 점이나 공백으로 끝나는 폴더(`foo.`)는 패널이 `\\?\` 경로로 열어, 그 안에서 고른 항목만 지웁니다. 그런 정확한 경로가 아니면 Windows가 `foo`로 잘못 읽을 수 있으므로 거부합니다.
- **다른 파일 시스템**: 유닛스에서는 안에 다른 파일 시스템(마운트)이 있거나 그 자체가 마운트 지점인 폴더를 하나도 지우지 않고 거부합니다. 장치 번호를 비교하므로 btrfs 서브볼륨과 ZFS 데이터셋도 다른 파일 시스템으로 봅니다. 같은 파일 시스템의 bind mount(`mount --bind ~/projects ~/chroot/work`)는 장치 번호가 같으므로, Linux에서는 `/proc/self/mountinfo`를 읽어 마운트 지점이 지울 폴더이거나 그 안에 있으면 거부하고, 목록을 읽거나 해석하지 못하면 폴더는 모두 거부합니다(파일·링크는 지움). macOS 등 다른 유닛스는 장치 번호와 신원만 비교하므로 같은 파일 시스템의 bind mount는 알아채지 못합니다. 폴더를 읽을 수 없거나(권한 등) 항목의 종류·장치를 알 수 없으면, 아무것도 지우기 전에 그 폴더 이름을 대며 대상 전체를 거부합니다. 폴더는 나열한 뒤 한 번 더 확인해 그 사이 다른 폴더로 바뀌었으면 거부하고, 마운트 목록은 지우기 직전에 한 번 더 읽습니다(그 사이에 생기는 마운트까지 막지는 못함). Windows에는 이 검사가 없어(볼륨 마운트 지점은 링크처럼 지움) 읽을 수 없는 폴더가 안에 있으면 지우다가 그 지점에서 실패해 일부만 지워진 폴더로 알립니다.
- **읽기 전용(Windows)**: 읽기 전용 파일과 폴더, 그 안(여러 단계 아래)의 읽기 전용 파일도 지웁니다. 지우기가 거절되면 속성을 풀고 다시 시도하며, 그래도 실패하면 풀어 둔 속성을 되돌립니다. FAT/exFAT나 일부 네트워크 공유처럼 POSIX 삭제가 없는 곳에서는 거절된 읽기 전용 항목마다 속성을 풀고 지웁니다.
- **진행과 실패**: 작업 스레드에서 지우며 상태줄에 `영구 삭제 중 N/M`이 나옵니다. 폴더를 지우는 동안에는 그 안에서 지운 개수가 이름 옆에 `폴더 · 1234개 지움`으로 나옵니다. Esc는 폴더 하나를 지우는 도중에도 멈춥니다. 도중에 멈춘 폴더는 실패로 세지 않고 상태줄에 `취소됨: … 일부만 지워진 폴더 1개`로 알리며(아직 아무것도 지우지 않았으면 시작하지 않은 것으로 셉니다) 뒤의 항목은 시작하지 않습니다. Windows의 공유·네트워크 드라이브에서는 파일마다 서버를 몇 번씩 다녀오므로 한 폴더의 파일을 8개까지 동시에 지웁니다. 로컬 디스크와 Linux·macOS에서는 하나씩 지웁니다. 한 항목이 실패해도 나머지는 계속하고(홈·루트·시스템 폴더가 섞인 선택은 예외로, 아무것도 지우지 않음) `영구 삭제: N개, 실패 M개: 첫 번째 사유`로 알리며 실패한 항목은 선택에 남습니다. 폴더를 지우다 중간에 실패하면 사유에 `일부는 이미 지워졌을 수 있음`이 붙고 `일부만 지워진 폴더 N개`도 알립니다. 작업 스레드가 오류로 죽으면 `영구 삭제 중단됨 … 일부 항목은 이미 지워졌을 수 있음`으로 알립니다.
- **되돌리기**: 지운 직후(일부만 지워졌거나 중단된 경우 포함)의 Ctrl+Z는 `되돌릴 수 없음`만 알리고, 그다음 Ctrl+Z가 그 앞의 작업을 되돌립니다.
- **권한이 없을 때 sudo(Linux·macOS, 이 컴퓨터의 패널)**: 권한이 없어 지우지 못한 항목이 있으면 `관리자 권한으로 영구 삭제` 창이 sudo로 지울지 묻습니다(처음에는 `취소`). 다른 이유로 실패한 항목도 있거나 6개 이상이면 실패 창이 먼저 나오고, 닫으면 묻습니다. `지움`을 고르면 터미널(`hdir-gui`는 창 안의 작업 상자)에서 `sudo -- hdir --delete-confirmed …`가 실행됩니다. 암호는 sudo에 직접 입력하며 hdir는 보지 않습니다. 처음에 확인한 바로 그 항목만 지우고, 그 사이 바뀐 항목, 홈 폴더(내 것, root의 것, 다른 사용자의 것), 시스템 폴더, `/usr`(`/usr/local` 제외)·`/bin`·`/sbin`·`/lib*`·`/boot`·`/System`·`/dev`·`/proc`·`/sys` 안의 것은 root로도 지우지 않습니다. sudo로 실행되는 것은 지금 쓰는 hdir 파일입니다. 그 파일이나 그것이 든 폴더를 다른 사용자가 바꿀 수 있으면 묻지 않고 이유만 알립니다(Homebrew 설치본은 다른 Homebrew 파일처럼 내 소유입니다). 만든 시각을 기록하지 않는 디스크의 항목은 sudo로 지우지 않습니다. macOS에서 잠근 파일은 권한이 있어도 지워지지 않으므로 묻지 않고, Finder의 `정보 가져오기`에서 잠금을 풀라고 알립니다. 서버의 항목에는 아직 없습니다.
- **시스템 폴더**: 운영체제의 폴더 자체는 지우지 않고 `시스템 폴더는 영구 삭제할 수 없음: 경로`로 알립니다. Linux·macOS는 `/usr`, `/etc`, `/var`, `/opt`, `/Applications`, `/Library`, `/home`, `/Users`, `/tmp` 등, Windows는 `Windows`, `Program Files`, `Program Files (x86)`, `ProgramData`, `Users`와 각 드라이브의 `System Volume Information`, `$Recycle.Bin`입니다. 다른 이름으로 가리켜도 막고, 선택에 이런 폴더가 하나라도 있으면 나머지도 지우지 않습니다. 있는 시스템 폴더를 확인할 수 없을 때도 아무것도 지우지 않습니다. 시스템 폴더를 가리키는 내 링크는 링크만 지울 수 있습니다. 그 **안의** 항목은 막지 않습니다(예: `/Applications` 안의 앱). F8(휴지통)은 그대로입니다.
- **작업 줄**: 영구 삭제는 작업 목록(`\ w`, Alt+J)에 `영구 삭제` 작업으로 올라오지만 줄을 서지 않습니다. 다른 작업이 실행 중이거나 대기 중이면 창을 열지 않고(`다른 작업이 진행 중이거나 대기 중이라 …`), 창을 연 뒤에 다른 작업이 생겼다면 `삭제`를 눌러도 지우지 않습니다. 실행 중에 확인한 복사·이동·삭제는 줄에서 기다렸다가 끝난 뒤에 시작합니다. Esc나 작업 목록에서 취소할 수 있고, 취소하면 지우지 못한 항목의 선택이 돌아옵니다.
- **끝낼 때**: 지우는 도중에는 끝낼 수 없습니다(아래 "작업 중 종료"). "모두 취소하고 끝내기"를 고르면 작업을 취소하고 멈출 때까지 최대 5초 기다리며, 그래도 안 멈춰 끝내면 터미널에 `취소됨: N개 삭제 …`처럼 어디까지 지웠는지 알립니다. 그때까지 지운 것은 돌아오지 않고, 하던 폴더는 일부만 지워진 채 남을 수 있습니다.
- **명령 팔레트·붙여넣기**: 명령 팔레트(Ctrl+E)로도 같은 빨간 창만 열립니다. 이벤트에는 시각이 없어서, 한 번에 읽힌 키(붙여넣기, 또는 느린 화면 갱신 뒤에 한꺼번에 밀려 있던 키)는 시각으로 구분할 수 없으므로 붙여넣은 것으로 보아 `삭제`를 확정하지 못하게 합니다. 다시 누르면 됩니다.
- **그 밖의 곳**: 원격 패널과 휴지통 보기에서는 F8과 Shift+F8이 똑같이 위와 같은 두 버튼 영구 삭제 확인을 엽니다(원격 삭제는 원래 휴지통이 없음). 서버에서 지우는 중에는 Esc로 멈출 수 있고 서버의 `rm`도 함께 멈춥니다. hdir을 끝내도 멈추고, 연결이 끊기면 서버가 끊긴 것을 알았을 때 멈춥니다(그때까지는 계속 지움). 그때까지 지워진 것은 돌아오지 않습니다. 압축 파일 안에서는 `압축 파일 안에서는 읽기만 가능`으로 막힙니다. 검색 결과 목록(패널로 보낸 결과)에서도 막히니, 항목이 있는 폴더로 가서 지우세요.
- **키 바꾸기**: `[keys.bind]`의 `delete_permanent`(휴지통 보기는 `[keys.trash]`의 `delete_permanent`).

←/→ 패널 이동: 키는 `[keys.bind]`의 `focus_left` / `focus_right`로 바꿀 수 있습니다(휴지통 보기는 `[keys.trash]`). 이미 설정에서 Left나 Right를 다른 동작에 연결했다면 그 설정이 우선하고 시작할 때 겹친다는 경고가 나옵니다. `focus_left = []`, `focus_right = []`로 비우면 경고가 사라집니다.

신호로 끝날 때(Linux·macOS): 터미널 창이 닫히거나(SIGHUP) `kill`(SIGTERM)을 받으면 묻지 않고 끝냅니다. 실행 중인 작업은 취소하고 대기 중인 작업은 버리며, 부분 파일을 지우는 작업 정리는 5초까지 기다립니다. 고친 원격 파일의 업로드는 창이 닫혔을 때는 평소 종료처럼 120초까지, SIGTERM은 곧 강제로 끝날 수 있어서 작업 정리와 합쳐 10초까지만 기다립니다. 기다리는 중에 SIGTERM이 오면 그때부터 10초입니다. 시간 안에 못 올린 원격 편집은 고친 복사본이 임시 폴더에 남습니다. 끝내는 동안 같은 신호가 더 와도 정리를 끊지 않습니다. 터미널에서 Ctrl+C를 누르면 기다리지 않고 바로 끝납니다.

종료 확인: 패널에서 종료 키(F10, `q`, Alt+0, Shift+F10, Ctrl+X, 또는 `[keys.bind]`로 `quit`·`quit_no_cd`에 연결한 키)를 누르면 바로 끝나지 않고 "hdir를 끝낼까요?"를 묻습니다. 휴지통 보기에서는 `[keys.trash]`의 종료 키(기본 F10, `q`, Shift+F10, Ctrl+X, Alt+0은 아님)가 같은 질문을 엽니다. Enter 또는 `y`는 종료, Esc 또는 `n`은 취소이고, 질문을 연 화면의 종료 키를 한 번 더 눌러도 종료합니다(F10 F10). 이때 두 번째 키의 cd 여부가 이깁니다(F10 뒤에 Shift+F10이면 cd 없이 종료). `[keys.dialog]`에 직접 지정한 취소 키는 종료 키보다 우선합니다. 터미널에서는 키를 꾹 눌러 생기는 반복 입력을 구분할 수 없어, F10을 길게 누르면 그대로 종료될 수 있습니다(GUI 창에서는 반복 입력을 대답으로 치지 않습니다). 질문이 열려 있는 동안에는 편집기·셸·외부 실행·SSH 비밀번호 입력이 대기하고, 질문을 취소(Esc, `n`)했을 때만 이어집니다. 끝내기로 답하면 실행되지 않습니다. 뷰어는 q나 Esc로, 도움말(F1)은 Esc·F1·Enter(뷰어 닫기 키 F3·F10도)로, 트리는 Esc나 Alt+F10으로(q는 아님), 검색·비교·메뉴·이름 바꾸기 화면은 Esc로 닫으며 이때는 묻지 않습니다. 설정의 `confirm_quit = false`로 이 질문을 끌 수 있습니다.

### hdir 다시 시작

리더 키 `\ W`(휴지통 보기도 같음), 명령 팔레트의 `hdir 다시 시작`, 또는 `[keys.bind]`의 `restart`(기본 단축키 없음)로 hdir를 끝내고 곧바로 다시 켭니다. 업데이트를 설치한 뒤에는 새 버전이 켜집니다. 두 패널의 폴더, 커서가 놓인 이름, 활성 패널이 그대로이고 `hdir-gui`는 창 크기도 그대로입니다. 설정의 `restore`와 명령줄에 준 폴더는 이때 보지 않습니다. 선택(마크), 보던 화면의 기록, 열어 둔 도구 창은 남지 않습니다. 서버, 압축 파일, 휴지통, 찾은 목록을 보던 패널은 이 컴퓨터의 폴더(마지막에 있던 곳)로 돌아오며, 질문에도 그렇게 적힙니다.

끝내기와 규칙이 같습니다. 작업·업로드·패널 셸의 프로그램이 있으면 거절하는 창이 열리고("모두 취소하고 다시 시작" 가능), 멈추지 않는 작업은 강제 종료를 묻고, `confirm_quit = false`면 묻지 않고 다시 시작합니다. 질문 중에 종료 키를 누르거나 `hdir-gui` 창을 닫으면 다시 켜지 않고 끝냅니다. 신호(SIGTERM·SIGHUP)를 받았거나 오류로 끝날 때도 다시 켜지 않습니다. 끝내는 동안 터미널에 알린 것이 있으면 새 화면에 가려지지 않게 Enter를 기다립니다. 다시 켜지 못하면 이유를 알리고 끝내며, `h`로 실행했다면 셸은 평소처럼 활성 패널의 폴더로 갑니다. Windows의 터미널에서는 처음 실행한 `hdir`가 새 `hdir`가 끝날 때까지 뒤에서 기다립니다. 셸에서 연 `hdir-gui`는 다시 켜지면서 셸을 놓아줍니다. 프롬프트가 돌아오고, 그 셸에서 누른 Ctrl+C나 터미널을 닫는 일은 새 창에 닿지 않습니다.

### Restart hdir

`\ W` in the leader menu (in the trash view too), `Restart hdir` in the command palette, or a key you bind to `restart` in `[keys.bind]` (none by default) ends hdir and starts it again; after an update was installed, the new version. Both panels come back in their folders with the cursor on the same name, the same panel is active, and `hdir-gui` keeps its window size. The `restore` setting and a folder given on the command line do not apply here. Marks, the history of a view and open tool windows are not kept. A panel on a server, an archive, the trash or a found list comes back in a folder of this computer (the last one it was in), and the question says so.

The rules of quitting apply: with jobs, uploads or a program in a panel shell it is refused ("cancel all and restart" works), a job that does not stop is asked about, and `confirm_quit = false` asks nothing. A quit key pressed at the question, or closing the `hdir-gui` window, quits without starting again, and so do a signal (SIGTERM, SIGHUP) and an end by an error. If something was said in the terminal while ending, it waits for Enter so that the new screen does not hide it. If the new one cannot be started, the reason is shown and hdir ends; run through `h`, the shell then follows the active panel as usual. In a Windows terminal the first `hdir` waits in the background until the new one ends. An `hdir-gui` opened from a shell lets go of the shell as it restarts: the prompt is back, and neither a Ctrl+C there nor closing the terminal reaches the new window.

**작업 중 종료**: 끝내면 중간에 끊기는 일이 있으면 `confirm_quit`과 관계없이 끝낼 수 없습니다. 실행 중이거나 대기 중인 작업(복사·이동·삭제 등 작업 큐), 폴더·파일을 바꾸는 백그라운드 작업(휴지통 보내기·복원·비우기, 되돌리기, 이름 바꾸기, 원격 삭제 등), 압축 만들기, 권한·소유자 바꾸기와 링크 만들기, 수정한 원격 파일 업로드, ssh 설정 저장, 예약 작업의 crontab 쓰기가 해당합니다. 목록 읽기·설정 다시 읽기·체크섬 계산처럼 아무것도 바꾸지 않는 작업(원격 폴더 열기·연결, 휴지통 목록 등)만 있을 때는 평소대로 끝납니다.

- 종료 키, 메뉴·명령 팔레트의 종료, `hdir-gui` 창 닫기 모두 "작업이 끝나면 hdir를 끝낼 수 있습니다"라는 창을 열고 남은 작업을 이름으로 보여 줍니다. 질문이 열려 있는 동안 작업이 시작돼도 같은 창으로 바뀝니다. `y`나 종료 키를 다시 눌러도 끝나지 않습니다.
- 창의 키: `X`(`x`도 같고, 한글 자판의 `ㅌ`도) 모두 취소하고 끝내기, Esc 닫기, `w`(또는 Alt+J) 작업 목록(하나씩 취소). 작업 창에서는 `X`만 모두 취소이고 `x`는 그 작업 하나를 취소합니다. 창이 뜨기 전에 친 키나 누르고 있는 키로는 취소가 시작되지 않습니다. 남은 작업이 모두 작업 목록에 없는 것(업로드, ssh 설정 저장, crontab 쓰기, 백그라운드 작업, git)이면 `w`를 보여 주지 않고, 하나씩 취소할 수 없으니 기다리거나 `X`를 누르라고 알립니다(응답 없는 서버나 git 잠금에 걸린 작업은 저절로 끝나지 않을 수 있습니다). 창이 열려 있는 동안에는 대기 중인 편집기·셸·외부 실행·모니터·SSH 비밀번호 입력이 터미널을 가져가지 않고, Esc로 닫으면 이어집니다. 작업이 모두 끝나면 창은 닫히고, 저절로 끝나지는 않습니다.
- `X`는 한 번 확인하며 기본값은 "계속하기"입니다. 답하면 대기 작업은 버리고 실행 중인 작업에 취소를 요청한 뒤, 모두 멈추면 끝냅니다. 그동안 새 작업은 시작하지 않습니다. 그 전에 Esc로 창을 닫으면 끝내지 않습니다(취소 요청은 그대로).
- "모두 취소하고 끝내기" 뒤 5초가 지나도 남은 작업이 있으면(응답 없는 서버, 또는 원격 삭제·업로드·crontab 쓰기처럼 취소할 수 없는 작업) 더 막지 않고 빨간 "hdir를 강제로 끝낼까요?" 질문을 띄웁니다. 작업 창이나 목록에서 하나씩 취소한 경우에는, 남은 작업이 모두 취소를 요청한 것이고 5초가 지났을 때 종료 키를 누르면 그 질문이 나옵니다. 취소할 수 없는 작업이 남아 있으면 `X`를 써야 합니다.
- 덮어쓰기 등 답을 기다리는 작업 때문에 막히면 그 질문을 바로 띄웁니다.

"모두 취소하고 끝내기"에서 나온 빨간 질문 중에 새 작업이 생기면, 새 작업은 시작하거나 취소하지 않고 모두 취소할지 다시 묻습니다(`계속하기`를 고르면 종료가 거절된 창으로 돌아갑니다). "모두 취소할까요?"를 묻는 동안에는 대기 중인 작업이 시작되지 않습니다.

빨간 질문은 무엇이 끊기는지와 끝내기까지 걸릴 수 있는 가장 긴 시간(설정·기록 저장, `--cwd-file` 쓰기를 기다리는 시간 포함)을 적고, 버튼은 `강제 종료`와 `취소`이며 처음에는 `취소`가 골라져 있습니다. Enter, 종료 키를 다시 누르는 것, 창 닫기를 다시 하는 것으로는 끝나지 않습니다. ←(또는 `y`)로 `강제 종료`를 고른 뒤 Enter를 눌러야 합니다. 업데이트는 그동안에도 거절됩니다. 강제로 끝내면 파일 작업은 취소를 요청하고 임시 파일을 지울 때까지 최대 5초 기다리며(이미 처리한 파일은 되돌아가지 않음, 같은 서버 안에서 옮기는 작업은 서버에서 계속될 수 있음), 기다리는 동안 한 줄로 알리고 작업이 오류로 끝났으면 그 내용(원본이 `.hdir-bak-*`로 남았다면 그 이름)을 터미널로 돌아온 뒤 출력하며, 압축 만들기, 권한·소유자 바꾸기, 링크 만들기도 멈추도록 요청하고 같은 5초 안에서 기다리며(중간에 멈췄거나 실패했으면 그 내용도 출력, 서버에서 하던 것은 서버에서 계속될 수 있음), 그 밖의 백그라운드 작업은 기다리지 않고, 업로드는 최대 10초 기다린 뒤 못 올린 파일의 수정본을 남깁니다. 시스템 호출에 걸려 멈추지 않는 작업도 기다리는 시간이 지나면 두고 끝냅니다.

즐겨찾기(F11 / Alt+D, Total Commander의 핫리스트 방식): 첫 줄 "+ 현재 폴더 추가"에서 Enter로 지금 폴더를 추가하고, 목록에서 Enter로 활성 패널을 그 폴더로 옮기며, Delete/F8로 지웁니다. 항목마다 이름(라벨)을 붙일 수 있어, 라벨이 있으면 라벨 뒤에 흐린 `~` 경로가 나오고 없으면 경로만 나옵니다. 목록 안의 키는 다음과 같습니다.

| 키 | 동작 |
|---|---|
| F2 / `r` | 커서 항목의 라벨 바꾸기 (대화상자에서 비우면 라벨을 지우고 경로로 돌아감) |
| `a` / Shift+Enter (첫 줄에서) | 라벨을 먼저 물은 뒤 지금 폴더 추가 (비우면 라벨 없이 추가) |
| `p` / `P` (Shift+p) | 왼쪽·오른쪽 패널의 지금 폴더를 한 쌍으로 추가 (`P`는 라벨을 먼저 물음). 키는 `[keys.bind]`의 `add_pair` / `add_pair_labeled`로 바꿀 수 있음 |
| Shift+↑↓ / Alt+↑↓ | 항목을 위·아래로 옮김 (순서가 저장됨, 끝에서는 그대로) |
| `-` | 커서 아래에 구분선 넣기 (구분선은 Delete/F8로 지움, Enter로는 고를 수 없음) |
| `1`–`9` | 그 번호의 폴더 또는 쌍으로 바로 이동 (번호는 구분선을 건너뛰고 처음 9개 폴더·쌍에 붙음) |

즐겨찾기 표시: 즐겨찾기에 있는 폴더는 세 곳에 `★`와 별도의 색으로 표시됩니다. 파일 패널 목록의 폴더 줄(이름 앞, 찾기 결과 목록 포함), 디렉터리 트리(Alt+F10)의 폴더·최근 경로 줄과 찾은 항목, 그리고 지금 폴더가 즐겨찾기일 때 패널 위쪽 경로 줄(좁아서 경로 앞이 잘려도 `★`는 남음)입니다. 색만으로 구분하지 않도록 `★`가 항상 붙고, 이름 칸이 너무 좁아 `★`가 보이지 않으면 색도 넣지 않습니다. 우선순위는 커서 색, 선택 색, 즐겨찾기 색, 폴더·링크·숨김 색 순서이며 커서·선택 줄에서는 `★`만 남습니다. Git 표시 칸은 그대로이고 자기 색을 씁니다. 좌우 폴더 쌍은 왼쪽·오른쪽 폴더를 각각 즐겨찾기로 보고 어느 패널에서든 같은 `★`를 붙입니다(쌍의 좌우는 따지지 않음). 즐겨찾기는 이 컴퓨터의 폴더이므로 서버 패널과 압축 파일 패널에는 표시하지 않습니다(서버의 `/etc`는 로컬 `/etc`와 다른 폴더). 비교는 적힌 경로 글자만으로 합니다. 화면을 그릴 때 디스크를 읽지 않으므로 끝의 `/`는 무시하지만, 심볼릭 링크를 따라가지 않아 다른 경로로 들어온 같은 폴더에는 표시가 없습니다. macOS와 Windows에서는 대소문자를 가리지 않고, macOS에서는 한글 이름의 두 표기(합친 글자와 풀어 쓴 글자)도 같은 이름으로 보며, Windows에서는 `/`와 `\`도 같게 봅니다. Linux에서는 모두 가립니다. hdir에서 폴더의 이름을 바꾸거나 옮기면(F2, 이름 일괄 변경, F6, 되돌리기) 그 폴더와 그 아래 경로의 즐겨찾기도 새 경로를 따라갑니다(이동이 성공한 것만, 경로는 이름 단위로 비교해 `/a/b`를 옮겨도 `/a/bc`는 그대로). hdir 밖에서 바꾼 이름은 찾지 않으므로 옛 경로로 남습니다. 다른 hdir이나 편집기에서 바꾼 즐겨찾기 파일은 창으로 돌아오거나 즐겨찾기 목록·트리를 열 때 다시 읽습니다. `★`는 1칸으로 셉니다. 터미널이 모호한 폭(ambiguous width) 글자를 2칸으로 그리도록 설정돼 있으면 그 줄이 한 칸 밀립니다(테두리 선도 같은 종류의 글자라서 이 설정은 끄는 것을 권합니다). 색은 테마의 `[colors]`에 `favorite = "#FF55FF"`처럼 바꿀 수 있습니다.

좌우 폴더 쌍: 목록에서 `p`를 누르면 왼쪽 패널 폴더와 오른쪽 패널 폴더를 한 항목으로 저장합니다(활성 패널과 상관없이 항상 왼쪽·오른쪽). 쌍 항목은 `⇄`로 구분되어 라벨이 없으면 `~/a ⇄ ~/b`(각 쪽은 28칸까지, 길면 앞을 `…`로 줄임), 라벨이 있으면 `⇄ 라벨` 뒤에 흐린 `왼쪽 ⇄ 오른쪽`이 나옵니다. 쌍을 고르면(Enter, 번호, `hotlist1`…`hotlist9`) 왼쪽 패널은 왼쪽 폴더로, 오른쪽 패널은 오른쪽 폴더로 한꺼번에 이동하고 활성 패널은 그대로이며, 두 폴더 모두 최근 경로에 기록됩니다. 두 폴더를 작업 스레드에서 먼저 확인해 하나라도 없거나 열 수 없으면(둘 다면 둘 다) `폴더를 열 수 없음: …`만 알리고 두 패널 모두 제자리에 둡니다. 확인하는 동안 패널을 옮기거나 서버에 연결하거나 다른 항목을 고르면 그 쌍은 취소되고, 확인은 동시에 몇 개까지만 돌립니다(폴더 선택 확인과 쌍 확인이 각각 같은 개수 한도를 따로 씁니다). 쌍도 일반 항목처럼 번호(1–9)를 받고 F2/`r` 라벨, Shift/Alt+↑↓ 순서 바꾸기, Delete/F8 삭제, 구분선이 그대로 됩니다. 같은 (왼쪽, 오른쪽) 쌍은 두 번 들어가지 않으며 한 폴더 항목과는 별개입니다(좌우를 맞바꾼 쌍은 다른 쌍). 추가는 두 패널 중 하나라도 원격·압축 파일 패널이거나 휴지통 보기이면 `아직 지원하지 않음`으로 막힙니다. 이동은 휴지통 보기가 열려 있을 때만 막히고, 원격·압축 파일 패널은 일반 즐겨찾기처럼 로컬 폴더로 바뀝니다(활성 패널이 압축 파일이면 즐겨찾기 자체가 막힘). 디렉터리 트리(Alt+F10)의 즐겨찾기 줄에는 폴더 항목만 나오고 쌍은 나오지 않습니다. `favorites.toml`에서 쌍은 `[[entries]]`에만 `left`·`right`(와 선택적 `label`)로 저장되고 `paths`에는 폴더 항목만 남으므로, 쌍을 모르는 예전 hdir도 파일을 읽고 폴더 목록은 그대로 쓰지만, 쌍은 무시하고(경로 없는 항목이라는 알림이 나옴) 그 hdir이 다음에 목록을 저장하면 쌍이 사라집니다. `entries`의 한 항목에 `path`와 `left`/`right`가 함께 있으면 `path`만 쓰고 알립니다. 같은 쌍이 다른 라벨로 두 번 있으면 첫 항목만 쓰고 알립니다. `paths`를 손으로 고쳐 `entries`의 폴더와 달라지면 폴더는 `paths`를 따르고 쌍은 맨 끝에 그대로 남습니다. 경로가 UTF-8이 아닌 쌍은 저장하지 못합니다.

패널에서 목록을 열지 않고 번호로 바로 가려면 리더 메뉴의 `\ g 1` … `\ g 9`를 씁니다. 한 번에 누르는 기본 키는 없습니다. 많은 터미널이 Ctrl+숫자를 그대로 보내지 않고(Ctrl+3은 Esc, Ctrl+8은 Backspace로 도착합니다), Alt+1~9는 F1~F9의 별칭으로 이미 쓰이고 있기 때문입니다. 따로 두려면 `[keys.bind]`의 `hotlist1` … `hotlist9`를 그 터미널에서 전달되는 키에 연결하세요(예: `hotlist1 = ["Alt+!"]`). 번호가 없거나 폴더가 사라졌으면 상태 줄에 이유가 나오고 패널은 그대로입니다(폴더가 없어도 항목은 지우지 않습니다). 원격 패널에서는 지금 폴더 추가가 되지 않고(번호 이동과 목록에서 고르기는 서버를 떠나 로컬 폴더로 갑니다), 압축 파일 패널에서는 즐겨찾기 목록과 번호 이동이 모두 막힙니다. 경로가 UTF-8이 아닌 폴더는 추가할 수 없습니다. `favorites.toml`의 `paths`를 손으로 고치면 그 목록(폴더와 순서)이 우선하고, 라벨은 경로로 맞춰 가져오며, `entries`와 달라진 경우 구분선은 없어집니다(알림이 나옴). F2/`r`(라벨 바꾸기)은 즐겨찾기 목록 안에서만 쓰입니다. `paths`의 맨 앞 `~`(`~/문서`)는 홈 폴더로 읽습니다. 읽을 수 없는 `favorites.toml`(문법 오류)은 목록을 비운 채 시작하되, 처음 저장하기 전에 `favorites.toml.bak`(이미 있으면 `.bak.1`, `.bak.2`…)으로 복사해 두고 상태 줄에 알립니다. 이 기능이 생기기 전의 hdir은 파일을 `paths`만으로 다시 쓰므로 라벨과 구분선이 사라집니다. 목록은 설정 폴더의 `favorites.toml`에 임시 파일을 거쳐 통째로 바뀌며(저장 도중 끊겨도 파일이 깨지지 않음), 다시 실행해도 남습니다. 저장할 때는 파일 잠금을 잡고 파일을 다시 읽어 이번 변경만 더하므로, 여러 hdir을 동시에 써도 다른 hdir이 더하거나 지운 항목, 라벨, 구분선을 잃지 않습니다. 설정 폴더에서 파일 잠금이 되지 않으면(일부 네트워크 폴더) 즐겨찾기 변경은 저장되지 않고, 상태 줄에 `즐겨찾기 저장 실패: 파일을 잠글 수 없음`으로 알립니다. 예전 파일(`paths`만 있는 것)도 그대로 읽습니다.

<!-- example: favorites.toml -->
```toml
# 예전 hdir을 위한 목록 (`entries`가 있으면 그쪽이 우선)
paths = ["/srv/web", "/home/me/문서"]

[[entries]]
path = "/srv/web"
label = "웹 서버"

[[entries]]
separator = true

[[entries]]
path = "/home/me/문서"

# 좌우 폴더 쌍: paths에는 없고 entries에만 있음
[[entries]]
left = "/srv/web"
right = "/home/me/문서"
label = "웹 작업"
```

최근 경로(F12)는 이번 실행에서 방문한 로컬 폴더를 최근 순으로 보여 줍니다(중복은 하나로). 원격 폴더는 아직 두 목록에 넣지 않습니다.

정렬(Ctrl+S): 이름·확장자·크기·날짜 중에서 고릅니다. 크기는 큰 것부터, 날짜는 최근부터가 기본이고, 지금 기준을 다시 고르면 반대로 바뀝니다. 이 메뉴와 `\` `s` 메뉴에서 `n` `s` `d` `e`를 누르면 바로 정렬되고, 대문자 `N` `S` `D` `E`(Shift와 함께)는 처음부터 반대로 정렬하며, `x`는 기본(이름순)으로 되돌립니다. Caps Lock이 켜져 있으면 대문자로 봅니다. 폴더는 언제나 파일 위에 있고, 정렬은 패널마다 따로 정해져 다른 폴더로 가도 유지됩니다. 기본(이름순)이 아니면 경로 옆에 `[크기↓ · \ s x 해제]`처럼 강조해 표시합니다. 해제하는 키는 키가 듣는 패널에만 나오고, 자리가 좁으면 `[크기↓ \sx]`, 더 좁으면 `[크기↓]`로 줄어듭니다.

Sorting (Ctrl+S, or `\` `s`): `n` name, `s` size, `d` date, `e` extension; the same key again turns the order round. A capital `N` `S` `D` `E` (with Shift) sorts the other way round at once, and `x` goes back to the default order (by name). While a panel is in another order, or a quick filter is on, its path line says so in a highlighted mark with the key that undoes it, such as `[Size↓ · \ s x clears]` and `[filter: rs · Esc clears]`; where there is little room the mark gets shorter. Esc clears the filter of the active panel, unless a job is running: then Esc is for the job. An Esc less than 0.75 seconds after another one may be that one held on: it keeps the filter, and the status line asks for it again. In a list of found files the next Esc leaves the list. Caps Lock turns the letters round as Shift does. In `config.toml` the entries are called `sort_size_reversed` (and so on) and `sort_default`.

빠른 필터(Ctrl+F): 화면 아래 줄에 글자를 치는 대로 활성 패널의 목록이 줄어듭니다. 이름에 그 글자가 들어 있으면 남고(대소문자 무시), `*`나 `?`가 있으면 이름 전체에 대한 글롭 패턴으로 봅니다. `;`로 여러 패턴을 이을 수 있고(`*.rs;*.md`), `..`은 늘 남습니다. Enter는 필터를 유지한 채 입력을 닫고, Esc는 필터를 지우고 전체 목록으로 돌아갑니다. 입력하는 동안에는 선택이 그대로이고, Enter로 확정할 때 보이지 않는 항목이 선택에서 빠지며, Esc로 취소하면 원래 선택이 그대로 남습니다. 필터가 켜져 있으면 경로 옆에 `[필터: rs · Esc 해제]`가 강조되어 표시되고, 입력을 닫은 뒤에도 Esc로 바로 풀 수 있습니다(바로 앞에 누른 Esc에서 0.75초가 지나지 않은 Esc는 누르고 있는 것일 수 있어 풀지 않고, 다시 누르라고 상태 줄에 알립니다. 작업이 도는 동안 Esc는 작업의 것이고, 그때는 키가 표시되지 않습니다. 찾은 파일 목록에서는 첫 Esc가 필터를 풀고 다음 Esc가 목록을 닫습니다). 키를 다시 누르면 그 글자로 입력이 다시 열립니다. 입력 중에도 ↑↓로 커서를 옮길 수 있습니다. 다른 폴더로 가면 필터가 풀리고, 복사·삭제 뒤 다시 읽을 때는 유지됩니다. 확정된 필터에서 보이지 않는 항목은 선택에서 빠지므로 F5/F6/F8은 보이는 것에만 적용됩니다. 원격 패널에서도 같습니다.

이름 일괄 변경(Ctrl+R / Alt+R, F9 메뉴): 선택한 파일·폴더(선택이 없으면 커서 항목, `..` 제외)의 이름을 한 번에 바꿉니다. 전체 화면 폼에서 Tab / Shift+Tab으로 칸을 옮기며 입력하고, 아래 목록에 `옛 이름 → 새 이름`이 키를 칠 때마다 패널 순서대로 갱신됩니다(↑↓·PageUp/PageDown으로 스크롤, 바뀌지 않는 이름은 흐리게 표시).

- **이름 양식**(처음 값 `[N].[E]`): `[N]` 확장자를 뺀 이름, `[E]` 확장자(점 제외, 확장자가 없으면 앞의 점도 함께 사라짐), `[C]` 번호, `[N1-3]` 이름의 1~3번째 글자(`[N2-]`, `[N-3]`, `[N2]`도 됨). 마지막 점만 확장자를 나누고(`a.tar.gz`의 `[E]`는 `gz`), `.bashrc`는 이름 전체이며, 폴더는 확장자가 없는 것으로 봅니다. 알 수 없는 `[...]`는 글자 그대로 둡니다.
- **찾기 / 바꾸기**: 양식으로 만든 이름에 한 번 적용합니다. 기본은 그냥 글자 바꾸기(`$`도 글자 그대로)이고, F5(또는 Alt+X)로 정규식(`regex` 문법, `$1`·`${1}` 그룹 참조; `$1_x`는 `${1}_x`로 씁니다), F6(또는 Alt+I)으로 대소문자 무시를 켭니다. macOS의 Option 키나 AltGr이 글자를 입력하는 터미널에서는 Alt 조합이 안 먹을 수 있으니 F5/F6을 쓰세요. 이름과 찾을 글자는 합친 형태(NFC)로 비교하므로 Finder의 분해된 한글 이름(NFD)도 그대로 찾아집니다. 찾기를 비워 두면 아무것도 바꾸지 않습니다.
- **시작 / 증가 / 자릿수**(처음 값 1 / 1 / 1): `[C]`가 `시작`부터 `증가`씩 늘고, `자릿수`만큼 0으로 채웁니다(최대 20).

빈 이름, `.`·`..`, `/`가 들어간 이름(Windows는 `\`와 쓸 수 없는 이름도), 너무 긴 이름(Linux는 255바이트, Windows·macOS는 UTF-16 255자 초과), 새 이름끼리 겹침(Windows·macOS 파일 시스템은 대소문자를 구분하지 않는다고 보고 비교합니다), 바꾸는 대상이 아닌 기존 항목과 겹침, 잘못된 정규식이 있으면 해당 줄에 `✗`와 이유가 표시되고 Enter가 막힙니다. Enter는 문제가 없고 바뀌는 이름이 하나 이상일 때만 적용되며, 작업은 별도 스레드에서 실행됩니다. `a→b, b→a` 같은 맞바꿈과 `a→b, b→c`, 순환은 같은 폴더의 임시 이름을 거쳐 안전하게 처리하고, 중간에 실패하면 이미 바꾼 것을 되돌려 놓고 알려 줍니다(목록에 보이지 않는 숨김 파일과 겹치는 경우도 덮어쓰지 않고 이렇게 멈춥니다). 성공하면 Ctrl+Z 한 번으로 전체가 원래대로 돌아가고, 커서와 선택은 새 이름을 따라갑니다. Esc는 아무것도 바꾸지 않고 닫습니다. 원격 패널에서는 아직 지원하지 않습니다(안내 메시지만 나옵니다).

찾기 목록에서도 씁니다(Ctrl+R / Alt+R, Ctrl 키가 안 되는 터미널은 `\` `n`). 여러 폴더의 항목을 한 번에 바꾸고, 미리보기는 이름 뒤에 `· 폴더`를 보여 줍니다. `[C]` 번호는 폴더와 상관없이 목록 순서대로 이어집니다. 이름 겹침은 폴더마다 따로 봅니다: 폴더가 다르면 같은 이름이 되어도 되고, 목록에 없는 파일과 겹치는지도 봅니다(이를 위해 각 폴더의 이름을 뒤에서 읽고, 다 읽을 때까지 Enter가 기다리라고 안내합니다). 폴더와 그 안의 항목의 이름을 함께 바꿀 수는 없고, 안쪽 항목에 `✗`가 붙습니다. 한 폴더에서 실패하면 다른 폴더에서 이미 바꾼 것도 되돌리고, 성공하면 Ctrl+Z 한 번으로 모든 폴더가 돌아갑니다. 되돌릴 때는 폴더마다 할 수 있는 만큼 되돌리고 안 된 이름을 알려 줍니다.

되돌릴 때(Ctrl+Z) 새 이름을 그 사이 다른 파일이 쓰고 있으면 그 파일은 건드리지 않고 이름을 알려 줍니다(이름 하나 바꾸기 F2와 이동 F6도 같음). 저장할 때 새 파일을 만들어 바꿔치기하는 편집기로 고친 파일이나, 파일 번호가 바뀌는 드라이브(FAT, 일부 네트워크, 뺐다가 다시 연결한 드라이브)에서 고친 파일도 다른 파일로 보일 수 있으니, 그때는 이름을 직접 바꾸세요. 폴더는 만든 시각으로 구분하므로, 만든 시각을 알려 주지 않는 드라이브(sshfs 등)에서는 다른 폴더인지 알 수 없어 그대로 되돌립니다.

맞바꿈·순환 중에 프로그램이 죽거나 되돌리기까지 실패하면 `.hdir-rename-<원래 이름>.<번호>.tmp` 파일이 남을 수 있습니다(이름이 길면 앞부분만 들어갑니다). 실패했을 때는 남은 파일과 원래 이름을 대화상자로 알려 주고, 그렇지 않더라도 이런 파일을 찾으면 `.hdir-rename-` 뒤의 이름을 보고 직접 원래 이름으로 바꾸면 됩니다. Ctrl+Z는 되돌릴 수 있는 이름만 되돌리고, 그 사이 지워졌거나 이미 다른 파일이 차지한 이름은 건너뛰며 알려 줍니다(안 된 이름은 목록으로 알려 주고 그 항목은 되돌리기 목록에서 빠지므로, 다음 Ctrl+Z는 이전 작업을 되돌립니다. 되돌리다 실패해 임시 이름이 남으면 대화상자로 알려 줍니다).

선택 표시: 선택한 줄은 이름이 노란색으로 바뀌고 이름 앞에 빨간 `*`가 붙습니다. `.ps1`·`.sh`처럼 원래 노란 파일도 선택됐는지 구별됩니다(배경과 겹쳐 빨간색이 잘 안 보이는 테마나 커서 줄에서는 `*`가 그 줄의 글자색).

패턴 선택: `+`는 패턴에 맞는 파일을 선택하고 `-`는 선택을 해제합니다(처음 값은 `*`). 이름 패턴 규칙은 필터와 같고, 폴더는 `docs/`처럼 패턴 끝에 `/`를 붙이거나 `kind:dir` 조건을 줄 때만 대상이 됩니다. `*` 키는 보이는 파일의 선택을 뒤집습니다(폴더 제외). Ctrl+A는 보이는 항목을 폴더까지 모두 선택하고(`..` 제외), 이미 모두 선택돼 있으면 선택을 모두 풉니다. 휴지통 보기에서 여러 항목을 F8로 지우면 Shift+F8처럼 빨간 두 버튼 창이 뜨고, 그냥 Enter는 취소입니다. 필터로 보이는 항목에만 적용되고, 결과는 `3개 선택`처럼 상태줄에 나옵니다.

선택 규칙(`+`, `-`, Ctrl+F 공통): `;`로 나눈 항목은 하나만 맞아도 되고, 한 항목 안에서 이름 패턴 뒤에 공백으로 이은 조건은 모두 맞아야 합니다. 예: `*.log >10M; *.tmp older:7d`(10 MiB보다 큰 로그, 7일 넘은 임시 파일). 조건만 쓴 항목(`>10M`)은 모든 이름에 그 조건만 겁니다.

| 조건 | 뜻 |
|---|---|
| `>10M` `>=1K` `<500` `<=2G` `=0` | 크기. 단위 K·M·G·T는 1024 배수이고 대소문자를 가리지 않습니다(`1.5K`, `10MB`, `2GiB`도 가능). 숫자만 쓰면 바이트. 단위는 숫자에 붙여 씁니다(`>10 M`은 오류). 소수는 비교가 뜻하는 바이트로 맞춰지고(`>1.5`는 2바이트 이상) `=`에는 정수 바이트만 쓸 수 있습니다. 폴더는 목록에 크기가 없어 크기 조건에 절대 맞지 않습니다 |
| `newer:7d` `newer:2h` `newer:30m` `newer:1w` | 지금부터 그 시간 안에 수정됨(m 분, h 시간, d 일, w 주) |
| `older:30d` | 그보다 오래전에 수정됨 |
| `newer:2024-01-31` `older:2024-01-31` | 그날 0시(로컬 시간)와 같거나 이후 / 이전에 수정됨 |
| `ext:rs,toml` | 확장자가 목록 중 하나(대소문자 무시, 앞의 `.`은 있어도 됨). 폴더는 제외 |
| `kind:dir` `kind:file` | 폴더만 / 파일만. `kind:dir`을 쓰면 폴더도 선택됩니다 |

크기·수정 시각 정보가 없는 항목(원격·압축 파일 안에서 목록이 알려 주지 않는 값)은 그 조건에 맞지 않는 것으로 봅니다. 지금 보이는 목록에서 읽은 값을 쓰므로 원격 패널과 압축 파일 안에서도 같은 규칙이 동작합니다(휴지통 보기에는 패턴 선택과 빠른 필터가 없습니다. 거기서 `+`는 오래된 항목 선택입니다). 상대 시간(`7d`)은 하루를 24시간으로 셉니다. 심볼릭 링크는 링크 자체의 크기·시각(`lstat`)이 가리키는 파일과 무관하므로 크기·시간 조건에 맞지 않습니다(이름 조건으로는 선택됩니다). `docs/ kind:file`처럼 폴더와 파일 조건이 부딪히면 오류입니다. 시간 조건(`newer:`, `older:`)은 필터 글자를 입력한 그 순간의 시각을 기준으로 계산하며, 폴더를 다시 읽어도 기준이 움직이지 않아 시간이 흘렀다고 선택이 바뀌지는 않습니다(필터를 다시 입력하면 새 기준).

이름에 조건 같은 글자가 들어갈 때: 단어가 `>`, `<`, `=`로 시작하거나 `newer:`, `older:`, `ext:`, `kind:`로 시작하면 조건으로 읽습니다(그냥 `dir`, `file`은 예전처럼 이름 패턴). 그 단어를 이름으로 쓰려면 앞에 `\`를 붙입니다(`\>x`는 이름 `>x`, `\kind:x`는 이름 `kind:x`, `\\`는 `\`). `a>b`, `12:30`, `a=b`처럼 단어 중간에 있는 `>`, `<`, `=`, `:`는 그냥 이름입니다. 조건을 잘못 쓰면(`>10Q`, `newer:xx`) 상태줄에 안내가 나오고 선택은 바뀌지 않으며, `+`/`-` 입력창이 쓴 글자 그대로 다시 열려 고칠 수 있습니다.

빠른 필터(Ctrl+F)도 같은 규칙을 씁니다(`>10M`처럼 큰 파일만 보기). 입력 중 아직 덜 쓴 조건(`>`, `newer:`)은 오류를 띄우지 않고 목록을 줄이지 않으며, 경로 옆 `[필터: ...]` 뒤에 `(조건 확인)`만 표시합니다. 그대로 Enter를 누르면 오류 내용이 상태줄에 나옵니다.

같은 확장자 선택(Alt+= / Alt+-): 커서가 놓인 파일과 확장자가 같은 보이는 파일을 모두 선택하거나 선택 해제합니다(대소문자 무시, 확장자는 마지막 점 뒤라 `x.tar.gz`에서는 `.gz`입니다. 폴더는 대상이 아니고 커서가 폴더나 `..`에 있으면 안내만 나옵니다). 확장자가 없는 파일(`README`, `.gitignore`)에서는 확장자 없는 파일 전체가 대상입니다. Alt+기호 조합이라 터미널이 Alt를 Esc 접두로 보내야 하며(macOS 터미널은 Option을 Meta로 설정), Ctrl+=는 터미널이 `=`와 구별해 보내 주지 않아 쓰지 않습니다. `=`나 `-`를 Shift 또는 AltGr로 입력하는 자판(예: 독일어 자판의 `=`는 Shift+0)에서는 Alt+Shift 조합이 되어 이 키로 인식되지 않을 수 있고, Windows Terminal은 Alt+Shift+`+`/`-`를 창 나누기에 씁니다. 그런 환경에서는 `[keys.bind]`의 `select_same_ext`, `unselect_same_ext`로 다른 키(예: `Alt+E`)를 지정하세요. 도움말(F1)에도 이 문법이 정리돼 있습니다.

Markdown 보기: `.md` 파일을 F3으로 열면 제목·목록·인용·강조·코드 블록·링크·표를 서식으로 보여 줍니다. `m`으로 원문과 전환합니다. 문단은 화면 폭에 맞춰 줄을 바꾸고, 코드 블록과 표는 줄을 바꾸지 않으므로 ←/→로 옆을 봅니다. 문서 안의 HTML은 글자 그대로 보여 줄 뿐 실행하지 않습니다.

JSON·YAML 접어 보기: `.json`(`.jsonc`, `.geojson`, `.ipynb`, `.har`, `.webmanifest`)과 `.yaml`·`.yml` 파일을 F3으로 열면 접었다 펴는 트리로 보여 줍니다(이 컴퓨터, 서버, 압축 파일 안 모두). 접힌 항목은 개수와 안의 첫 부분을 한 줄로 보여 줍니다. `→`·`←`는 펴기·접기(접힌 곳에서 `←`는 위 단계로), `Enter`는 접기/펴기, `+`·`-`는 모두 펴기·접기, `/`는 접힌 곳까지 찾기(`n` 다음, `N` 이전), `y`는 커서의 항목을 JSON으로 복사, `J`는 원문과 전환입니다. 숫자는 파일에 적힌 글자 그대로 보여 주고(큰 수도 반올림하지 않음) 키는 적힌 순서를 지킵니다. JSON의 주석과 마지막 쉼표는 넘어갑니다. YAML은 문서가 여럿이면(`---`) 차례로 보여 주고, 별칭(`*이름`)은 가리키는 값으로 펴며, `!Ref` 같은 태그는 한 단계 위의 키로 보여 줍니다. 읽을 수 없으면(문법 오류, 4 MiB 초과, 항목 20만 개 초과) 전처럼 원문을 보여 주고, 문법 오류와 항목 수는 이유를 아랫줄에 적습니다. 주석은 원문(`J`)에서만 보입니다.

JSON and YAML folded: F3 on a `.json` (`.jsonc`, `.geojson`, `.ipynb`, `.har`, `.webmanifest`), `.yaml` or `.yml` file shows it as a tree that folds, on this computer, on a server and inside an archive. What is folded shows how much is in it and its beginning on one line. `→` / `←` unfold and fold (`←` on a folded one goes up a level), `Enter` toggles, `+` / `-` unfold and fold all, `/` finds in folded parts too (`n` next, `N` previous), `y` copies the item under the cursor as JSON, `J` switches to the source. Numbers are shown with the digits of the file (large ones are not rounded) and keys keep their order. Comments and a last comma in JSON are let pass. Several YAML documents (`---`) come one after another, an alias (`*name`) is shown as the value it stands for, and a tag like `!Ref` as a key one level up. What cannot be read (a syntax error, over 4 MiB, over 200,000 entries) opens as the source, as before; a syntax error and too many entries are told in the bottom line. Comments are seen in the source (`J`) only.

파일 찾기(Alt+F7, Alt+G, F9 메뉴): 먼저 이름 패턴을 묻고(`;`로 여러 개, `*`·`?` 글롭 또는 이름의 일부, 비우면 모두), 이어서 파일 안에서 찾을 글자를 묻습니다(비우면 이름만 찾음). 활성 패널의 폴더 아래를 하위 폴더까지 `ignore` 크레이트의 병렬 워커(최대 4 스레드, 작업 스레드는 UI가 기다리지 않음)로 훑으며, 찾은 항목이 전체 화면 결과 목록에 바로 쌓입니다(`검색 중… N개` → `N개 찾음`). `.gitignore`·`.ignore`는 적용하지 않으므로 무시 파일에 적힌 폴더도 찾습니다. 항목은 정해진 순서 없이 도착하는 대로 뒤에 붙고 이미 보인 항목은 움직이지 않으며, 검색이 끝나거나(완료·5000개에서 멈춤·Esc로 중단·오류) 멈추면 경로 순서(폴더 이름 순으로 한 단계씩 비교, 폴더가 그 안의 항목보다 앞)로 한 번 정렬하고 커서는 첫 줄에 있었더라도 항상 보던 항목에 머뭅니다(F3·F4·Enter가 정렬 뒤에도 보이던 그 항목에 작용하며, 줄은 필요한 만큼만 스크롤해 보이게 합니다). UI는 한 틱에 항목 1000개까지만 반영합니다. 이름이 맞지 않는 파일은 작업 대기열에 올리지 않고, 이름만 찾을 때는 파일을 대기열에 올리지 않습니다. 파일 링크, 끊어진 링크, FIFO·소켓·장치 파일도 이름으로 찾아지고 폴더 링크는 폴더로 나옵니다. 내용 검색은 각 워커 스레드에서 파일을 읽으므로 크거나 느린 파일 하나가 다른 파일에서 이미 찾은 항목을 붙잡지 않으며, 찾은 항목은 바로 보냅니다. 5000개 제한은 스레드가 여럿이어도 정확하고(5000개째까지만 담고, 하나 더 있을 때만 제목에 `처음 5000개만 표시 (더 있음)`이 붙습니다. 이때 담기는 5000개는 먼저 찾아진 것이라 실행마다 다를 수 있으니, 패턴을 좁히거나 시작 폴더를 좁히세요), `읽지 못함` 합계도 정확합니다. 이름만 찾을 때는 파일과 폴더가 모두 나오고, 글자를 함께 줄 때는 이름이 맞는 파일 중 그 글자가 든 파일의 일치하는 줄이 모두 한 줄씩(`경로:줄  내용`) 나오고, 찾은 글자는 강조색(커서 줄에서는 밑줄)으로 표시합니다. 한 파일은 처음 100줄까지만 나오며 더 있는 파일 수를 제목에 `파일 N개는 처음 100줄만`으로 알립니다. 5000개 제한은 이 줄 수로 셉니다. 글자 비교는 기본으로 대소문자를 구분하지 않는 글자 그대로이고, 결과 화면에서 Alt+R은 같은 검색을 정규식(Rust `regex` 문법)으로 다시(한 번 더 누르면 글자 그대로), Alt+C는 대소문자를 구분해 다시(한 번 더 누르면 구분 없이) 찾습니다. 켠 상태는 제목에 `정규식`·`Aa`로 나오고 이후 검색에도 이어집니다(프로그램을 다시 켜면 기본으로). 정규식이 아닌 글자면 결과를 그대로 두고 아래 줄에 `정규식 오류`를 알리고(정규식을 켠 채 새로 찾을 때 정규식이 아닌 글자를 주면 글자 그대로 찾고 정규식을 끈 뒤 그렇다고 알림), 이름만 찾은 결과에서는 할 일이 없음을 알립니다. 패널 목록으로 보내기(Tab)는 한 파일을 한 항목으로 보냅니다. 숨김 항목은 패널의 숨김 파일 보기 설정을 따르고, 폴더 링크는 따라 들어가지 않습니다. 루트와 다른 파일시스템(마운트, `/proc`, 네트워크 공유)의 폴더는 목록에는 나오지만 안으로 들어가지 않습니다(Unix). 그래서 macOS에서 `/`부터 찾으면 별도 데이터 볼륨에 있는 `/Users`·`/Applications`에는 들어가지 않으니 그 폴더에서 시작하세요. `/proc`·`/sys` 안에서 시작하면 그 안을 모두 읽으므로 권하지 않습니다. 일반 파일(과 일반 파일을 가리키는 링크)만 열어 읽으므로 FIFO·장치 파일은 이름으로만 찾습니다. macOS·Windows에서 내려받지 않은 클라우드 파일(OneDrive 자리 표시자, iCloud Drive 등)은 내려받지 않도록 내용을 읽지 않고 `내려받지 않아 검색 안 함`으로 따로 셉니다. 내용 비교는 UTF-8(그 외 바이트는 대체 문자 처리) 기준이라 CP949·UTF-16 파일은 글자로 찾아지지 않습니다. 줄 일부는 탭을 공백으로 바꾸고 찾은 글자 둘레를 보여 줍니다. 결과 줄 오른쪽 끝에는 패널 목록과 같은 모양으로 크기(폴더는 `[ SubDir ]`), 날짜, 시간이 열을 맞춰 나옵니다. 크기와 시간은 찾는 스레드가 항목을 찾을 때 한 번 읽은 값이며(링크는 따라가지 않고 링크 자체를 읽습니다), 읽지 못하면 빈칸이고 "읽지 못함"으로 세지 않습니다. 화면이 좁으면 시간, 날짜, 크기 순으로 열이 빠져 경로에 40칸은 남습니다. 경로가 길면 파일 이름이 보이도록 왼쪽 폴더 부분이 `…`로 줄고, 내용 결과는 경로가 최대 절반까지만 줄어 `이름:줄번호`와 찾은 줄 일부가 함께 보입니다. 결과 화면 제목에 찾은 폴더가 표시되고, 편집기 오류 같은 메시지는 아래 줄에 나옵니다. 앞 8 KiB에 NUL이 있는 이진 파일과 64 MiB보다 큰 파일은 내용을 읽지 않으며(큰 파일과 읽지 못한 폴더·파일은 `읽지 못함 N`으로 셉니다), 결과는 5000개에서 멈춥니다(위 설명대로 부분 결과임을 제목에 표시). 한 줄이 64 KiB를 넘으면 나눠 읽으므로 그 경계에 걸친 글자는 놓칠 수 있고, 정규식의 `^`·`\b`는 나눈 자리에서도 맞을 수 있습니다. 줄 끝의 `\n`·`\r\n`은 비교하지 않으므로 정규식 `$`는 각 줄의 끝입니다. 내용은 NFC로 합쳐 비교하므로 자모로 저장된 한글도 찾아지고 강조됩니다. 앞 8 KiB 뒤에서 NUL이 나오면 그 파일은 이진 파일로 보아 이미 찾은 줄도 버립니다. 결과 목록에서 ↑↓·PageUp/PageDown·Home/End로 이동하고, 글자를 찾은 줄에서 Enter와 F3은 뷰어를 그 줄로 열어 표시하고(Markdown·JSON Lines도 줄 번호가 맞도록 원문으로 보여 줌, 글자 그대로 찾았으면 `n`으로 다음 일치; Esc로 닫으면 결과 목록으로 돌아옴. 뷰어가 한 번에 읽는 앞부분(4 MiB·10만 줄)보다 뒤의 줄이면 그 줄 둘레를 최대 4 MiB만 읽어 보여 주고 `큰 파일: N번째 줄부터 일부만 읽음`을 알리며, 검색 뒤 파일이 바뀌어 그 줄에 찾은 글자가 없으면 `검색 뒤 파일이 바뀜`을 알림), 이름만 찾은 항목에서 Enter와 어느 항목에서나 Alt+O는 목록을 닫고 활성 패널을 그 항목의 폴더로 옮겨 커서를 항목에 둡니다. F4는 편집기로 열며, 줄을 받는 편집기에는 그 줄을 넘깁니다: vi·Vim·Neovim·nano·Emacs·micro·Kakoune 등은 `+줄 파일`, VS Code·Cursor·VSCodium·Windsurf는 `-g 파일:줄`, Sublime Text·Helix·Zed는 `파일:줄`이고 그 밖의 편집기(메모장 등)는 파일만 열고 아래 줄에 그렇다고 알립니다. 글자를 찾은 결과는 화면이 100칸 이상이면 반으로 나뉘어 활성 패널 쪽에 결과 목록, 반대쪽에 커서 줄 둘레의 파일 내용(줄 번호, 그 줄 표시, 찾은 글자 강조)이 나옵니다. 미리보기는 결과 화면마다 하나인 작업 스레드가 커서가 옮겨 간 줄의 앞 60줄·뒤 120줄을 읽으며(새 줄을 요청하면 읽던 것은 멈추고, 응답 없는 마운트에서 멈춰도 스레드가 늘지 않음), Alt+Q(또는 Ctrl+Q)는 미리보기를 화면 전체로 넓히고 한 번 더 누르면 되돌립니다. Esc는 검색 중이면 검색을 멈추고(지금까지의 결과는 대기열에 남은 것까지 모두 남고, 이미 끝난 검색이었다면 끝난 상태 그대로 둠), 한 번 더 누르면 닫습니다. 결과를 닫으면 검색 스레드도 풀려납니다. 응답하지 않는 마운트를 읽다 멈춘 검색은 기다리지 않고 버리며, 그런 작업(트리의 전체 펼치기·전체 폴더 검색과 합쳐)이 둘 남아 있는 동안 새 검색은 `대기 중… 응답 없는 폴더에서 이전 탐색이 멈춘 듯`으로 결과 화면에서 기다렸다가 자리가 나면 저절로 시작합니다. 검색 스레드가 오류로 죽으면(그 스레드의 패닉은 터미널을 건드리거나 화면에 출력하지 않고, UI 스레드의 패닉만 터미널을 복구하고 출력합니다) `오류로 중단됨`으로 표시하고 끝난 검색으로 보이지 않습니다. macOS에서 `/System/Volumes/Data`는 `/Users` 등과 같은 폴더라 위에서 내려올 때 들어가지 않고(그 안에서 시작하면 찾음) 이름으로도 나오지 않습니다. 키는 `[keys.search]`로 바꿀 수 있습니다. 원격 패널에서는 그 서버에서 찾습니다: 서버에 `rg`가 있으면 `rg`로(정규식은 로컬과 같은 Rust 문법), 없으면 `grep -r`로(정규식은 POSIX 확장 정규식, `--null`이 없는 BusyBox `grep`은 이름에 `:숫자:`가 든 파일을 잘못 읽을 수 있음), 이름만 찾을 때는 `find`로 패널의 ssh 연결을 통해 찾고, 결과는 오는 대로 쌓입니다. 명령은 서버의 로그인 셸과 상관없이 `sh -c` 하나로 돌고, 결과 화면을 닫거나 Esc로 멈추면 서버의 검색도 멈춥니다. 이름 패턴·숨김 규칙·파일당 100줄·전체 5000개 제한은 로컬과 같고(이름과 숨김은 받은 경로로 이쪽에서 거름), `.gitignore`는 읽지 않으며, 찾은 줄은 이쪽에서 로컬과 같은 방식으로 한 번 더 맞춰 보고(CRLF 줄 끝의 `\r` 등), `rg`는 다른 파일 시스템에 들어가지 않고 NUL이 든 파일을 통째로 건너뜁니다. `grep` 폴백은 다른 파일 시스템과 숨김 폴더(`.git` 등)에도 들어가고(숨김 결과는 빠짐), CRLF 줄에서 `foo$`를 놓치며, 늦게 나온 NUL 앞의 줄을 남길 수 있고, `--null`이 없는 BusyBox에서는 개행이 든 이름을 둘로 나눠 읽습니다. 대소문자 무시 글자 찾기에서 자모로 저장된 한글은 서버 도구가 합치지 않아 놓칠 수 있습니다. 읽지 못한 경로는 `읽지 못함 N`으로 세고, 폴더에 들어갈 수 없거나 연결이 끊기거나 `grep`이 정규식을 읽지 못하면 제목에 오류를 보여 줍니다. 제목에는 쓰인 도구(`rg`/`grep`/`find`)가 나옵니다. 크기·날짜 열은 비고, 옆 미리보기는 없습니다. Enter·F3은 원격 뷰어를 그 줄로 열고(앞부분 밖의 먼 줄은 그 주변 줄을 서버에서 따로 읽음), Alt+O·이름 항목의 Enter는 원격 패널을 그 폴더로 옮깁니다. F4와 패널 목록으로 보내기(Tab)는 서버의 파일에는 쓰지 않고 그렇다고 알립니다.

찾은 결과를 패널로 보내기(결과 화면에서 Tab 또는 Alt+L, `[keys.search]`의 `feed_panel`): 검색이 끝난(또는 Esc로 멈춘) 뒤 누르면 결과 화면이 닫히고 활성 패널이 찾은 파일·폴더를 한 목록으로 보여 줍니다. 여러 폴더의 항목이 한 목록에 섞이고, Dev 화면은 `a.txt  (sub)`처럼 파일 이름 뒤에 검색한 폴더 아래의 폴더를 보여 주고, Classic 화면은 이름·확장자 칸에 파일 이름만 보여 주며 커서 항목의 전체 경로(`sub/a.txt`)를 아래 상태 줄에 보여 줍니다(같은 이름은 커서를 옮겨 구분하세요). 패널 제목은 `찾기 검색어 · N개 · 폴더`이고 5000개 제한에서 멈춘 검색이면 `일부만`이 붙습니다. 내용 검색의 결과는 파일마다 한 항목입니다. 로컬 패널의 결과만 보낼 수 있고(원격·압축 파일 안은 아님), 패널이 검색한 폴더에 그대로 있을 때만 보냅니다. 목록에서 선택(Space·`+`·`-`·`*`·같은 확장자), 정렬·필터, 빠른 보기, F3 보기, F4 편집, F2 이름 변경, Ctrl+R 이름 일괄 변경, Alt+I 속성, Alt+C 경로 복사, Ctrl+K 두 파일 비교, F8 삭제, 다른 쪽 패널로 F5 복사·F6 이동, Ctrl+Z 되돌리기가 보통 패널처럼 동작하며(되돌려도 이미 목록에서 빠진 항목의 줄은 돌아오지 않고, 파일만 원래 폴더로 돌아갑니다. 이름 변경을 되돌리면 줄도 옛 이름으로 돌아옵니다) 항목마다 자기 폴더의 실제 파일에 작용합니다(선택도 경로로 구분하므로 같은 이름의 다른 파일이 선택·삭제되지 않음). 폴더와 그 안의 파일을 함께 고르면 폴더만 한 번 처리합니다. 복사·이동에서 이름이 같은 항목이 둘 이상이면 서로 덮어쓰게 되므로 시작 전에 거절하고 하나씩 보내라고 안내합니다. 이동·삭제·이름 변경 뒤에는 작업 스레드가 아는 파일만 다시 확인해(검색은 다시 하지 않음) 사라진 항목은 목록에서 빠지고 이름이 바뀐 항목은 자리를 지키며, 그 뒤에 새로 생긴 파일은 나타나지 않습니다. 이름이 바뀐 폴더 안의 항목과 다른 쪽 패널에서 한 이름 변경도 따라갑니다(검색한 폴더 자체나 그 위 폴더의 이름을 바꾸면 따라가지 못하고 다음 확인 때 빠집니다). 목록은 폴더가 아니므로 새 폴더(F7)·휴지통 보기·폴더 비교·숨김 토글은 메시지만 내고, 목록을 다른 쪽 패널로 두었을 때 그쪽으로의 복사·이동·폴더 비교도 거절합니다. 목록에서 다른 쪽으로 복사·이동할 때 그쪽 패널은 로컬 폴더여야 합니다. Enter는 파일이면 보통 패널처럼 열고(연결 프로그램·뷰어), 폴더이면 목록을 떠나 그 폴더로 들어가며, Alt+O는 목록을 떠나 커서 항목이 든 폴더로 가서 커서를 그 항목에 둡니다. Backspace는 목록을 떠나 보내기 전 폴더로 돌아가 커서를 그때 있던 항목에 둡니다. Esc도 같지만 실행 중인 복사·이동 작업이 있으면 먼저 그 작업을 취소하고(보통 패널의 Esc와 같음) 작업이 없을 때 목록을 떠납니다(목록에 필터가 켜져 있으면 첫 Esc는 필터를 풉니다). 즐겨찾기·최근 경로·트리·파일 점프·서버 연결·명령줄 `cd` 등 다른 폴더로 가는 길은 모두 목록을 떠납니다. 목록은 자동 감시(`auto_refresh`)의 대상이 아니라서 밖에서 파일이 바뀌어도 저절로 다시 읽지 않으며(폴더 전체를 훑거나 다시 읽는 일이 없도록), 작업이 끝날 때만 아는 파일을 다시 확인합니다. 복사·이동·삭제는 목록의 첫 읽기가 끝나기 전에는 `목록을 읽는 중`이라며 거절합니다. 명령줄과 셸은 검색한 폴더에서 실행하고, 종료 때의 폴더도 그 폴더입니다.

컴퓨터 전체에서 찾기(`\ F`, 명령 팔레트): 폴더를 훑지 않고 시스템이 이미 가진 색인에 이름을 물어, 컴퓨터 어디에 있든 바로 찾습니다. macOS는 Spotlight(`mdfind`), Linux는 `plocate`(없으면 `locate`), Windows는 [Everything](https://www.voidtools.com/)이 켜져 있으면 그것에, 아니면 Windows Search의 색인에 묻습니다. 패턴은 파일 찾기와 같고(`;`로 여러 개, `*`·`?`, 이름의 일부, `/`로 끝나면 폴더만) **이름만** 찾습니다. 비우거나 `*`만 적으면(Windows에서는 `_`·`%`·따옴표만 적어도) 다시 묻습니다. 결과 화면의 키는 파일 찾기와 같습니다(Enter 그 자리로, F3 보기, Tab 패널 목록; 목록에서 Backspace는 보던 폴더로).

- 색인은 지난 것을 압니다. 그 사이 지워진 것은 확인해서 빼지만, 새로 생긴 것은 아직 안 나올 수 있습니다. Linux의 색인은 보통 하루에 한 번 새로 만들어지고(`sudo updatedb`로 바로), 하루가 넘었으면 `색인은 3일 전 것`처럼 알립니다.
- 숨긴 파일과 숨긴 폴더 안의 것(Windows에서는 숨김 속성이 있는 것도)은 패널이 숨김 파일을 보일 때만 나오고, 뺀 수를 제목에 적습니다. Spotlight는 `.zshrc` 같은 숨긴 파일을 색인하지 않으므로 macOS에서는 어느 쪽이든 나오지 않습니다(그 폴더에서 Alt+F7).
- Everything은 드라이브 전체(`AppData`, 점으로 시작하는 폴더, 다른 NTFS 드라이브까지)를 알고 바로 답합니다. 켜 두기만 하면 되고 `es.exe`나 설정은 필요 없습니다. 네트워크 드라이브와 exFAT·FAT 드라이브는 Everything의 옵션에서 색인에 더했을 때만 나옵니다. Everything이 켜져 있는데 아직 읽는 중이거나, 드라이브를 읽을 권한이 없어 아는 파일이 없거나, 답하지 않으면 Windows Search에 묻고 `Everything은 답하지 못함`이라고 적습니다. Everything의 Lite판은 다른 프로그램의 물음을 받지 않아 쓸 수 없습니다.
- Windows Search는 색인하도록 정해진 폴더만 압니다(보통 `C:\Users`. `AppData`와 점으로 시작하는 폴더, 다른 드라이브는 대개 빠짐). 그래서 결과에 `색인하는 폴더에서만`이라고 적습니다. 폴더는 Windows의 "색인 옵션"에서 더할 수 있고, hdir은 설정을 바꾸지 않습니다. 낱말의 앞부분이 맞는 이름은 바로 나오고, 이름 가운데가 맞는 것까지 다 찾는 데는 색인의 크기에 따라 30초쯤 걸릴 수 있습니다.
- 색인이 없거나 꺼져 있으면 이유를 보여 줍니다. 서버 패널에서는 아직 쓰지 못합니다. `[keys]`의 이름은 `find_computer`이고 기본 단축키는 없습니다.

파일 점프(Ctrl+P, Alt+P, F9 메뉴): 에디터의 Ctrl+P처럼 활성 패널 폴더 아래의 모든 파일·폴더를 이름 일부로 찾아 바로 갑니다. 전체 화면 팝업이 열리면 백그라운드에서 폴더 아래를 한 번 훑어 경로(시작 폴더 기준, `/`로 이은 글자)를 메모리에 모으고, 글자를 칠 때마다 모아 둔 경로 전체에 점수를 매겨 점수 상위 1,000개를 보여 줍니다(훑기는 팝업당 한 번이며 글자마다 다시 훑지 않음. 점수는 UI 스레드가 아니라 점수 스레드(최대 4개)가 매기고, 다음 글자가 오면 이전 점수 매기기는 그 자리에서 버립니다. 훑는 중에 새로 들어오는 경로도 바로 점수를 매겨 결과에 섞입니다). 윗줄에 검색어, 다음 줄에 `일치/모은 개수 · 읽는 중…`·한도 도달·읽지 못한 수·`.gitignore 적용(Tab)` 여부가 나오고, 빈 검색어는 아무것도 점수 매기지 않고 안내만 보여 줍니다. 문법은 트리 퍼지 검색과 같은 nucleo 문법(공백으로 나눈 단어는 모두 맞아야 함, `'exact` `^prefix` `suffix$` `!not` `\ `, 스마트 케이스, NFC로 합쳐 비교하므로 macOS의 NFD 한글 이름도 맞음, `!`만 있는 검색어는 검색이 아님)이고 경로 전체에 맞춥니다(`src app`). 파일 이름 부분에 맞으면 가산점이 있어 `app`은 `application/x/y.txt`보다 `src/app.rs`를 앞에 둡니다. 순서는 점수, 같으면 짧은 경로, 그다음 경로 순이라 훑는 스레드가 늦거나 빨라도 결과가 같습니다. 커서는 가장 좋은 일치에서 시작해 사용자가 움직이기 전까지는 가장 좋은 일치를 따라가고, 움직인 뒤에는 결과가 쏟아져 들어와도 그 항목에 머뭅니다(상위 1,000개 밖으로 밀리면 맨 아래 줄로 남음). 검색어를 바꾸면 다시 가장 좋은 일치로 돌아갑니다. 방금 친 글자의 결과가 아직 오지 않았으면 Enter·F3은 아무 일도 하지 않고, ↑↓·PageUp/PageDown은 줄에 쌓아 두었다가, 일치가 하나라도 있는 결과가 오면 훑기가 끝났거나 검색어를 마지막으로 바꾼 지 300 ms가 지난 때 누른 순서대로 한 번씩(끝에서 멈춤) 그 결과 위에서 움직입니다(새 결과가 없어도 시간이 차면 저절로 움직이고, 그 뒤의 키는 바로 듣습니다. 그 전까지의 이른 결과는 약한 일치일 수 있어 커서는 가장 좋은 일치를 따라가고, 쌓이는 동안 누른 키도 줄 뒤에 붙습니다. 훑기가 끝났는데 일치가 없으면 쌓인 키를 버리고, 검색어를 바꿔도 버립니다). 검색어가 한 줄보다 길면 캐럿이 보이도록 옆으로 스크롤됩니다. 찾은 파일이 그사이 지워졌으면 Enter는 폴더로 가고 `목록에 없음: 이름`을 알립니다(Alt+F7 결과도 같음; 읽지 못한 항목이 있다는 오류가 이미 있으면 그 오류를 그대로 둠). Enter는 그 파일이 있는 폴더로 활성 패널을 옮기고 커서를 파일에 두며(폴더 항목이면 그 폴더의 상위로 가서 커서를 그 폴더에 둠), F3은 뷰어로 열고(Esc로 닫으면 팝업으로 돌아옴), Esc는 패널을 그대로 둔 채 닫습니다. 글자 키는 모두 검색어이고(`j k q + - *`도), ←→·Home·End·Delete·Backspace·Ctrl+U는 검색어 편집, ↑↓·PageUp/PageDown과 Ctrl+P/Ctrl+N은 이동, Tab은 `.gitignore` 적용을 켜고 끄며(고정 키, 다시 훑음) 이 키들은 설정으로 바꾸지 않습니다. 여는 키만 `[keys.bind]`의 `file_jump`로 바꿉니다. vim 프리셋은 Ctrl+P가 메뉴이므로 그대로 두고 Alt+P로 엽니다. Zellij 같은 터미널 멀티플렉서는 Ctrl+P를 먼저 가져갈 수 있으니 그땐 Alt+P를 쓰세요. 빠른 보기(Ctrl+Q)가 켜져 있고 창이 충분히 넓으면 팝업 오른쪽 절반에 커서 항목의 미리보기가 나오고 커서를 따라 바뀝니다.

무엇을 모으는가: 숨김 항목은 패널의 숨김 파일 보기 설정을 따릅니다. Alt+F7과 달리 기본으로 `.gitignore`를 따라서(`target`·`node_modules` 같은 빌드 산출물이 결과를 덮지 않게) git이 무시하는 파일·폴더를 모으지도 읽지도 않습니다. 시작 폴더가 저장소 안이면 저장소 위쪽 폴더의 `.gitignore`와 `.git/info/exclude`도 적용하고, git처럼 저장소(`.git`이 있는 폴더) 안에서만 적용하므로 저장소 밖의 `.gitignore`나 홈의 `~/.gitignore`는 아무것도 숨기지 않습니다(`ignore` 크레이트의 기본 동작). 사용자의 전역 ignore 파일과 `.ignore` 파일은 읽지 않습니다. 주의: git과 달리 이미 추적 중인(커밋된) 파일도 `.gitignore`에 맞으면 숨깁니다(git 자체는 추적 중인 파일을 무시 규칙과 상관없이 보여 줌). 필요하면 Tab으로 끄세요. 적용 중에는 `.git`·`.hg`·`.svn` 폴더 자체는 후보에 있어도 그 안은 읽지 않으니(숨김 보기를 켜도 `.git/objects` 수십만 개가 덮지 않게) Tab으로 끄면 그 안까지 모읍니다. 이 설정은 팝업을 열 때마다 켜진 채 시작합니다. 링크와 다른 파일시스템(마운트)은 따라 들어가지 않으며(폴더 링크는 항목으로만 나옴), 응답하지 않는 마운트에서 멈춘 훑기는 기다리지 않고 버리며 점수 스레드는 팝업을 닫으면 곧 끝납니다. 훑는 스레드는 파일 찾기·트리와 같은 자리 둘을 나눠 쓰므로 자리가 없으면 `대기 중…`으로 기다렸다가 저절로 시작합니다(1초가 넘게 기다리면 `응답 없는 폴더에서 이전 탐색이 멈춘 듯`이라고 덧붙임; Tab을 바로 눌러 잠깐 기다리는 것은 그냥 `대기 중…`). 모으는 경로는 최대 500,000개(경로 글자 96 MiB)이고 넘으면 상태줄에 `처음 N개만`(N은 실제로 담은 개수: 글자 한도가 먼저 닿으면 500,000보다 적음)이 붙습니다(어떤 경로가 담기는지는 훑는 스레드가 먼저 찾은 순서라 실행마다 다를 수 있으니 시작 폴더를 좁히세요). 홈의 `projects`(경로 826,239개)를 릴리스 빌드로 재 보니 모으는 데 3.8초, 메모리는 약 72 MB(경로당 약 87바이트)였고 한도 500,000개는 약 45 MB입니다. 같은 폴더를 `.gitignore`를 따라 모으면 43,587개, 0.28초, 8 MB입니다. 한 글자 검색(거의 모든 경로가 맞는 최악의 경우)의 결과가 나오기까지는 `.gitignore` 적용 시 7 ms, 826,239개를 모두 모았을 때 70~110 ms이고, 'application'을 한 글자씩 칠 때 가장 느린 글자가 11 ms(적용) / 130 ms(적용 안 함)였습니다(이 시간은 점수 스레드의 응답이고 UI는 기다리지 않음). 앞 글자의 결과만 다시 훑는 좁히기는 넣지 않았습니다(`!`·`$`·`\`가 든 검색어는 안전하지 않고, 느린 경우는 거의 모든 경로가 맞는 짧은 검색어라 효과가 작음). 원격 패널과 압축 파일 안에서는 메시지를 띄우고 열지 않습니다. 파일 이름의 제어 문자(줄바꿈 등)는 `?`로 그리되 열 때는 진짜 이름을 쓰고, UTF-8이 아닌 이름은 글자를 대체 문자로 바꿔 점수를 매기되 진짜 경로를 따로 들고 있어 올바른 파일로 갑니다.

폴더 점프(Alt+Z, Ctrl+N, F9 메뉴 `폴더 점프`): 어느 폴더에서든 자주 가는 폴더의 이름 일부를 퍼지로 치고 Enter로 활성 패널을 그 폴더로 옮깁니다. 후보는 세 곳입니다: 즐겨찾기(F11, 이름표 포함), hdir 자체 방문 기록, 그리고 `zoxide`가 설치돼 있으면 그 데이터베이스(없어도 똑같이 동작하며, 팝업 상태줄에 `zoxide 없음`이라고만 작게 나옵니다). 같은 폴더는 한 줄로 합치고(끝의 구분자는 무시하고, Windows·macOS에서는 대소문자도, macOS에서는 NFC/NFD 한글도 같다고 봅니다. `/private/var`와 `/var`는 합치지 않고, 파일 접근 없이 문자열로만 비교합니다), 줄 앞의 `F`(즐겨찾기)·`H`(hdir 기록)·`Z`(zoxide) 세 글자로 출처를, 이름표는 경로 앞에 보여 줍니다. 이름표도 검색됩니다. 팝업은 즐겨찾기·hdir 기록으로 바로 열리고 zoxide 목록은 작업 스레드(3초 제한, 셸 없이 `zoxide query --list --score --all`; 프로세스 그룹째 끊음)가 가져오는 대로 끼어들며, 그때 커서는 사용자가 고른 폴더에 그대로 머뭅니다. 순서: 글자를 치면 폴더 자신의 이름(마지막 부분)에 맞는 것이 먼저(이름이 검색어와 똑같으면 가장 먼저), 맞는 정도가 비슷하면 frecency(방문 횟수와 최근성), 그다음 짧은 경로·경로 순입니다. 글자가 없으면 frecency 순이고 즐겨찾기는 가산점이 있어 방문 기록이 없어도 위쪽에 보입니다. hdir 점수와 zoxide 점수는 단위가 달라서 각자의 최고 점수(최소 16, 즉 한 시간 안의 4회 방문)를 1로 맞춘 뒤 합치며(두 곳에 다 있으면 더 큰 쪽, 합이 아님), 즐겨찾기에는 0.5를 더합니다. 팝업은 폴더가 실제로 있는지 확인하지 않습니다(응답 없는 네트워크 마운트가 UI를 멈추지 않도록). 없는 폴더는 Enter를 누르면 기존 이동 경로가 `열 수 없음`으로 알리고 패널은 그대로이며, F8은 커서 폴더를 hdir 자체 기록에서 지웁니다(즐겨찾기·zoxide 항목은 지우지 않음. 사라진 마운트를 자동으로 지우지 않으려고 자동 삭제는 하지 않습니다). 원격 패널에서도 열리며 Enter는 F11처럼 로컬 폴더를 작업 스레드에서 확인한 뒤 그 패널을 로컬로 되돌립니다(원격 폴더는 후보가 아님). 압축 파일 패널 안에서는 F11·F12처럼 안내만 나옵니다. 팝업을 열면 지금 패널이 있는 폴더는 글자를 치기 전에는 목록에서 빠집니다(Enter가 제자리가 되지 않게; 글자를 치면 나옴). 방문은 같은 폴더를 3초 이상 보고 있을 때(Enter·Backspace로 지나치기만 한 폴더, 같은 폴더 다시 읽기는 세지 않음), 팝업에서 고른 폴더가 열렸을 때, 그리고 hdir를 끝낼 때 보고 있던 폴더를 셉니다. 기록은 설정 폴더의 `visits.toml`(즐겨찾기와 별도 파일)에 폴더별 횟수·마지막 시각으로 원자적으로 저장되고, 최대 1,000개이며 zoxide처럼 합계가 한도를 넘으면 오래된 것이 줄어 사라집니다. 여러 hdir가 동시에 떠 있어도 저장할 때 파일의 현재 내용 위에 자기 변경만 더하므로 서로의 기록을 덮어쓰지 않습니다(같은 순간의 저장이 겹치면 한 건이 빠질 수 있음). 파일이 깨졌으면 `visits.toml.bak`으로 보관하고 새로 시작하며 즐겨찾기는 건드리지 않습니다. 이 모든 입출력은 작업 스레드에서 합니다. UTF-8이 아닌 경로는 기록하지 않습니다. 키는 `[keys.bind]`의 `dir_jump`로 바꿉니다. 팝업 안의 키(글자=검색어, ↑↓ PageUp/PageDown, Ctrl+P/Ctrl+N 이동, F8, Esc)는 고정입니다. 작업의 덮어쓰기 질문은 팝업 위에 뜨지 않고 팝업을 닫은 뒤 `\ w`(Alt+J)로 엽니다. 설정은 아래 `[dir_jump]`를 보세요.

명령 팔레트(Ctrl+E, Alt+X, F9 메뉴): 패널에서 쓸 수 있는 명령을 이름으로 찾아 바로 실행하는 팝업입니다. 글자를 치면 한글 이름·영어 이름·`config.toml`에 쓰는 이름(`toggle_hidden`)을 모두 퍼지(nucleo 문법, 공백으로 나눈 단어는 모두 맞아야 함)로 찾으므로, 화면 언어와 상관없이 한국어 사용자가 `rename`을, 영어 사용자가 `이름`을 쳐도 됩니다(`!`만 있는 검색어는 검색이 아니라 전체 목록). 목록에는 화면 언어의 이름, 자리가 있으면 설정 이름(흐리게), 오른쪽에 지금 그 명령에 묶인 키가 도움말과 같은 표기로 나옵니다(키가 없으면 비움; 즐겨찾기 1~9번은 기본 키가 없음). 순서는 점수, 같으면 이번 실행에서 최근에 쓴 명령(최대 8개, 저장 안 함), 그다음 고정 순서(파일 작업, 선택, 이동·찾기, 패널, 비교, 기타)이고, 빈 검색어는 최근에 쓴 것부터 전체를 보여 줍니다. Enter는 팝업을 닫은 뒤 그 명령의 키를 누른 것과 똑같은 길로 실행하므로 압축 파일 안·원격 패널·작업 진행 중 같은 제약도 키와 같고(할 수 없으면 같은 안내가 나옴), 삭제 같은 명령은 평소 확인 창이 뜹니다. 명령을 고른 Enter가 길게 눌려 있거나 곧바로 한 번 더 눌려도 방금 연 확인 창에 답하지 않도록, 실행 뒤 0.7초 동안 들어온 Enter는 버리고(버려질 때마다 다시 0.7초) 다른 키는 그대로 전달하며 그 키가 오면 이 틈도 끝납니다. 그래서 이름 변경·새 폴더 창에 글자를 바로 쳐도 잃지 않고, 삭제 확인 창은 Enter를 뗀 뒤 0.7초가 지나야 Enter로 답합니다(명령이 확인 창을 몇 틱 뒤에 여는 경우도 같음). 터미널은 길게 눌린 키를 일반 키 입력으로 보내 구별할 수 없어 시간으로 막으므로, 키 반복이 시작되기까지의 지연이 0.7초보다 긴 설정에서는 첫 반복이 이 틈을 넘을 수 있습니다. 이 틈 안의 Enter는 명령이 아무 창도 열지 않은 경우에도 버려집니다. F9 메뉴에만 있는 항목(테마 선택, 키 설정 보기, 설정 다시 읽기, 설정 경고 보기)은 명령(키 동작)이 아니어서 팔레트에 없습니다. 팔레트가 열려 있는 동안 복사·이동 작업이 묻는 질문(덮어쓰기 등)은 팔레트 위에 뜨지 않고, 파일 점프와 같이 아래쪽 줄에 `작업 #N이 덮어쓸지 묻고 있음: Esc 후 \ w` 안내가 나옵니다. 팔레트를 연 패널·폴더가 열려 있는 사이에 바뀌면(읽기가 끝나 폴더가 바뀐 경우 등) Enter는 `패널이 바뀌어 작업을 취소함`만 알리고 실행하지 않으며, 그 사이 다른 창이 위에 열렸을 때도 실행하지 않고 그렇게 알립니다. 여러 줄을 한꺼번에 붙여 넣어 `delete⏎y`처럼 명령 직후 30 ms 안에 이어지는 키는 사람이 친 것이 아니므로 예/아니오 확인 창에 답하지 않습니다(Esc는 됨)(글자 입력 창에는 그대로 들어감). F9 메뉴에서 Enter로 연 팔레트도 그 Enter를 길게 눌러도 첫 줄이 실행되지 않도록 0.7초 동안 Enter를 버립니다. 검색어의 대소문자는 구분하지 않습니다. 목록에서 뺀 것: 커서·페이지 이동, 뷰어·트리·검색 결과·파일 비교·폴더 비교·즐겨찾기 목록 안에서만 뜻이 있는 동작, 확인/취소, 팔레트 자신(작업 취소는 복사·이동 작업 중에만 나옴). 글자 키는 모두 검색어이고 ←→·Home·End·Delete·Backspace·Ctrl+U는 검색어 편집, ↑↓·PageUp/PageDown·Ctrl+P/Ctrl+N은 이동, Esc는 아무것도 바꾸지 않고 닫습니다(고정 키). 여는 키만 `[keys.bind]`의 `command_palette`로 바꿉니다(기존 설정이 Ctrl+E나 Alt+X를 다른 동작에 묶어 두었다면 그 설정이 이기고 시작할 때 겹친다는 경고가 나옵니다)(휴지통 보기에서는 쓸 수 없다는 안내만 나옴). Ctrl+Shift+P는 Windows Terminal이 자기 팔레트로 가져가고 대부분의 터미널이 Ctrl+P와 구별하지 못해 쓰지 않았고, Alt+X는 Emacs의 M-x와 같습니다.

파일 내용 비교(Ctrl+K / Alt+K, F9 메뉴): 활성 패널에서 파일을 정확히 두 개 선택했으면 그 둘을, 아니면 활성 패널의 커서 파일과 다른 패널의 커서 파일을 비교합니다. 왼쪽 패널의 파일이 왼쪽에 놓이고, 선택한 두 파일은 목록 순서로 놓입니다. 폴더·`..`·특수 파일이 끼면 `비교는 일반 파일끼리만 가능함`이라고 알리고, 선택한 항목이 목록에서 사라졌으면(폴더가 바뀐 경우 등) 그렇다고 알립니다. 원격 패널에서는 두 `.env` 파일만 비교할 수 있고(아래 ".env 변수 비교") 그 밖의 파일은 아직 지원하지 않으며, macOS·Windows에서 내려받지 않은 클라우드 파일은 내려받지 않고 건너뜁니다.

**.env 변수 비교**: 두 파일이 모두 `.env` 파일(`.env`, `.envrc`, `.env.*`, `*.env`; `.env.example` 같은 템플릿 포함)이면 줄 비교 대신 변수 비교가 열립니다. 한쪽 또는 양쪽이 SSH 원격 패널의 파일이어도 됩니다(서버에서는 내용을 읽기만 함). 변수 이름마다 한 줄에 `≠ 다름`, `◀ 왼쪽만`, `▶ 오른쪽만`, `= 같음` 표시와 양쪽 값이 나오며 그 순서로 묶이고, 묶음 안은 왼쪽 파일, 오른쪽 파일의 순서입니다. 따옴표와 둘레의 공백은 빼고 값을 비교합니다(`A="x"`와 `A=x`는 같음). 한쪽에서 주석 처리된 변수는 그쪽에 없는 것으로 보고 `# 주석`이라고 적으며, 한 파일에 같은 이름이 두 번 있으면 마지막 것을 쓰고 `2번 있음`을 붙입니다. 닫히지 않은 따옴표, 닫는 따옴표 뒤의 글자, 따옴표 없는 여러 줄 키처럼 값을 다 알 수 없는 것과, 다른 값의 일부인 줄(따옴표나 줄 끝의 `\`가 삼킨 줄, 키의 본문)의 이름은 비교하지 않고 그 사실을 알리며(`-----END`가 없는 키는 그 아래 모두), 읽지 못한 줄은 개수를 알립니다. 1 MiB를 넘거나 텍스트(UTF-8)가 아닌 파일은 비교하지 않습니다.

값은 길이를 알 수 없게 모두 `••••••••`로 가립니다(`mask_env = false`면 처음부터 보임). `v`는 커서 줄의 값, `V`는 모두를 보이거나 다시 가립니다. `a`(또는 `e`)는 같은 것을 숨기거나 보이며(다른 것이 있으면 처음에는 숨김), `/`는 이름으로 거르고(값으로는 찾지 않음), `r`은 두 파일을 다시 읽고, `?`/F1은 도움말, Esc·`q`는 닫기입니다(거르는 중이었으면 Esc가 먼저 거르기를 지움). 좁은 화면에서는 값 칸이 먼저 빠지고 커서 줄의 값이 목록 아래에 나오며, 더 좁으면 표시의 글자가 빠지고 기호만 남습니다. 값을 복사하는 키는 없습니다. `>`는 커서의 변수를 왼쪽 파일에서 오른쪽 파일로, `<`는 반대로 넣습니다. 먼저 묻고 `y`일 때만 씁니다(마지막 활성 줄의 값을 원본에 적힌 그대로 따옴표까지 옮기고(빈칸 등이 있는데 따옴표가 없으면 붙임), 없으면 맨 끝에 그 줄을 추가하며, `.env.example` 같은 템플릿에는 없는 이름만 `KEY=`로 추가). 서버의 파일에는 아직 쓰지 못하고, 비교한 뒤에 바뀐 파일은 그대로 둡니다.

**Comparing `.env` files**: when both files are `.env` files (`.env`, `.envrc`, `.env.*`, `*.env`, templates such as `.env.example` included), Ctrl+K / Alt+K compares them by variable, not line by line. Either or both may be on an SSH panel (the server is only read from). Each name is one row marked `≠ differs`, `◀ left only`, `▶ right only` or `= same`, with both values, in that order and inside a group as in the left file, then the right one. Quotes and surrounding spaces do not count (`A="x"` equals `A=x`). A variable commented out on one side is not there on that side (`# commented`); a name twice in a file counts by its last line (`twice`). A value that is not wholly known (unclosed quote, text behind the closing quote, a key over lines without quotes), and the names in lines that are part of another value (taken in by a quote or a trailing `\`, the body of a key; all below a key without `-----END`), are not compared, and the view says so; lines that cannot be read are counted. Files over 1 MiB or not UTF-8 text are refused. Values are `••••••••`, all of one length (shown from the start with `mask_env = false`): `v` shows or hides the row under the cursor, `V` all. `a` (or `e`) hides or shows the same ones (hidden at first when there is any difference), `/` filters by name (never by value), `r` reads both again, `?`/F1 is the help, Esc and `q` close (Esc clears a filter first). On a narrow screen the value columns go first (the cursor row's values show below the list), then the words of the marks. No key copies a value. `>` puts the variable under the cursor into the right file and `<` into the left one, after a question that only `y` answers with yes (the last active line gets the value as the other file writes it, quotes and all (quotes are added where spaces and the like need them), else the line is added at the end; a template such as `.env.example` gets only a missing name as `KEY=`); a file on a server cannot be written yet, and a file changed since the comparison is left as it is.

전체 화면에 두 파일이 줄 단위로 나란히 정렬되어 줄 번호와 함께 나옵니다. 각 칸 맨 앞 한 글자는 표시입니다: 왼쪽 `-`는 지워진 줄, 오른쪽 `+`는 추가된 줄, 양쪽 `~`는 서로 바뀐 줄이라 색을 구별하지 못해도 읽을 수 있습니다. 바뀐 줄은 굵게 나오며 지워진 줄은 테마의 `error`, 추가된 줄은 `exec` 색을 쓰되, 그 색이 배경과 너무 비슷한 테마(`mdir-red`의 빨강, `mdir-green`의 초록 등)에서는 테마의 글자색·배경색을 뒤집어 그립니다. 줄 번호 칸은 더 긴 쪽 파일의 줄 수에 맞춥니다. 위쪽 테두리에는 `같음` / `N곳 다름 · +추가 −삭제`가 나오고 그 아래 줄에 두 경로(긴 경로는 파일 이름이 있는 뒤쪽)가 나옵니다. 창 안쪽 너비가 60칸보다 좁으면 `-`/`+` 접두어를 붙인 한 열 보기로 바뀌며, 같은 줄에는 양쪽 줄 번호가 둘 다 나옵니다.

비교와 화면 구성은 작업 스레드에서 하고 그동안 `비교 중…`이 나오며, Esc로 닫거나 새 비교를 시작하면 진행 중인 작업이 멈추고 결과는 버려집니다. ↑↓·PageUp/PageDown(보이는 줄 수만큼)·Home/End로 스크롤하고, `n` / `F7`은 다음 차이, `p` / `Shift+F7`은 이전 차이로 건너뛰며(제목에 `2/5곳 다름`처럼 현재 위치가 나옴), `e`는 같은 줄을 접고 차이 앞뒤 3줄만 보이게 합니다(다시 누르면 전체). Esc·`q`·F10으로 닫습니다. 줄 끝(LF/CRLF, 마지막 줄바꿈)만 다르면 `줄 끝만 다름`, 차이와 함께 줄 끝도 다르면 제목에 `줄 끝도 다름`이 붙습니다(줄마다 달라도 한 번만 알림).

글자는 UTF-8로 해석하며 그 외 바이트는 대체 문자로 처리합니다. CP949·UTF-16 파일은 글자가 깨져 보이고, 해석한 글자가 같은데 바이트만 다르면 `UTF-8이 아닌 바이트: 바이트 N에서 다름`으로 알립니다. 앞 8 KiB에 NUL이 있는 이진 파일, 한쪽이 8 MiB보다 큰 파일, 줄이 100만 개를 넘는 파일은 줄 비교 대신 바이트를 이어서 비교해 `같음` 또는 `바이트 N에서 다름`(N은 0부터, 16진수 병기)만 알립니다. 탭은 4칸 단위로 펴고, 제어 문자와 보이지 않는 서식 문자(너비 0 공백, 방향 지정 문자, BOM 등)는 `?`로 그리며, 한글 같은 전각 글자도 열이 어긋나지 않습니다. 아주 긴 줄도 화면에 보이는 만큼만 처리합니다. 키는 `[keys.compare]`로 바꿀 수 있습니다(`next_hunk`, `prev_hunk`, `toggle_equal`, `cancel`, `quit` 등).

별칭 관리(Alt+A, F9 메뉴 `별칭 관리`): 자주 쓰는 명령에 짧은 이름을 붙입니다.

- 표: 이름·명령·위치(`셸+hdir` 또는 `hdir만`). Enter 또는 F2/`r`은 편집, `a`는 추가, Delete/F8은 삭제(먼저 묻고 기본 답은 취소), Shift+↑/↓는 순서 바꾸기, Esc 또는 Alt+A는 닫기, `:`는 팝업을 닫고 명령줄에 `이름 `을 미리 쳐 둡니다(아무것도 실행하지 않음). 아래 줄의 키 안내는 지금 키맵에서 가져오며 `[keys.menu]`로 바꿀 수 있습니다.
- 추가·편집: 이름과 명령 두 칸. Tab/Shift+Tab/↑↓로 칸을 옮기고 이름 칸의 Enter는 명령 칸으로, 명령 칸의 Enter는 저장, Esc는 저장 없이 표로 돌아갑니다. 잘못된 입력은 친 글자를 둔 채 이유를 보여 줍니다. 붙여넣기에서 저장 뒤에 남은 키는 표로 가지 않고 버립니다(Esc만 통과).
- 이름: 영문·밑줄로 시작하고 영문·숫자·`_`·`-`만 씁니다. 대소문자만 다른 이름은 같은 이름으로 보고 거절합니다(PowerShell은 대소문자를 가리지 않음). `h`·`hdir`·`cd`·`ssh`·`local`, 셸 예약어(`if` `done` `end` `eval` `test` …), `_hdir_`로 시작하는 이름은 쓸 수 없습니다.
- 명령줄: `:`에서 `gs --porcelain`처럼 첫 단어가 별칭이면 한 번만 펼치고(다시 펼치지 않음) 뒤에 친 인자를 붙인 뒤 기존 cd·ssh·셸 처리를 합니다. 기록에는 친 그대로 남습니다. 원격 패널에서는 sh 규칙으로 인용합니다.

자리표시자: `{file}`(커서 파일) `{sel}`(선택한 파일들, 없으면 커서 파일) `{dir}`(활성 패널 폴더) `{other}`(반대편 폴더, 같은 컴퓨터나 같은 서버일 때만) `{name}`(확장자 뺀 커서 파일 이름). 쓰면 그 별칭은 hdir 안에서만 쓰이고(`hdir만`) 셸용 파일에는 내보내지 않습니다.

- 값은 실제 이름으로, 실행할 셸(sh·fish·PowerShell)의 규칙으로 인용하며, 옵션이나 주소로 읽힐 수 있는 값(`-`나 `+`로 시작하거나 `a:b` 꼴)에는 `./`를 붙입니다. `{}`는 자리표시자가 아니라 그대로 둡니다(자리표시자가 없는 별칭은 손대지 않습니다).
- 값이 없거나(커서 파일 없음, 반대편이 폴더가 아님) 이름이 유니코드가 아니면 빈 자리를 남기지 않고 이유를 알린 뒤 실행하지 않습니다(`rm -rf {dir}/{file}`이 `rm -rf /`가 되지 않도록). cmd.exe는 안전한 인용이 없어 거절합니다.
- `{sel}`은 다른 글자와 붙이지 말고 한 단어로 쓰세요(`{other}/{sel}`은 모든 셸에서 거절).
- **자리표시자는 단순한 명령에서 씁니다.** `;` `|` `||` `&&`(sh는 맨 끝의 `&`)로 이은 명령에, 일반 단어·따옴표로 감싼 문자열·자리표시자 단어만 둘 수 있습니다. 자리표시자에 붙는 글자는 문자·숫자와 `. _ / : = @ % + -`뿐입니다(sh·fish는 `,`와 맨 앞 `~/`도, PowerShell은 `\`도). 그 밖의 문법(`$(…)` `${…}` 백틱 `((` `<(` `<<` 괄호 중괄호 블록, 예약어, 따옴표 안의 자리표시자, 명령 이름이 `$`로 시작하는 것)은 거절하고 이유를 알립니다.
- **허용 목록에 있는 명령만 됩니다.** 파일 이름에 든 글자가 명령으로 실행되지 않도록, 인자를 자료로만 다루는 명령만 허용하고 나머지는 거절합니다(셸, `python` 같은 인터프리터, `awk` `sed` `xargs` `ssh`, 직접 만든 스크립트도 안 됨). sh·fish에서는 앞에 옵션 없는 `sudo`를 붙일 수 있습니다.
  - 파이프(`|`) 뒤에도 쓸 수 있는 명령: `base64` `bat` `cat` `cksum` `column` `comm` `cut` `egrep` `expand` `fgrep` `fmt` `fold` `grep` `head` `hexdump` `jq` `less` `md5sum` `more` `nl` `od` `paste` `pbcopy` `pr` `rev` `rg` `sha1sum` `sha256sum` `sha512sum` `shasum` `sort` `strings` `tac` `tail` `tee` `tr` `uniq` `wc` `wl-copy` `xclip` `xxd`
  - 그 밖의 명령: `7z` `7za` `7zz` `basename` `bunzip2` `bzip2` `cd` `chgrp` `chmod` `chown` `cmp` `code` `cp` `cursor` `df` `diff` `dirname` `du` `echo` `explorer` `eza` `fd` `ffmpeg` `ffplay` `ffprobe` `file` `find` `gedit` `git` `gunzip` `gvim` `gzip` `hx` `kate` `ln` `ls` `lsd` `micro` `mkdir` `mpv` `mv` `nano` `notepad` `notepad++` `nvim` `open` `readlink` `realpath` `rm` `rmdir` `stat` `subl` `tar` `touch` `trash` `trash-put` `tree` `unrar` `unxz` `unzip` `unzstd` `vi` `view` `vim` `vlc` `xdg-open` `xz` `zcat` `zip` `zstd`
  - PowerShell에서는 더: `compress-archive` `copy` `copy-item` `cpi` `del` `dir` `erase` `expand-archive` `gc` `gci` `get-childitem` `get-content` `get-filehash` `get-item` `ii` `invoke-item` `mi` `move` `move-item` `new-item` `remove-item` `ren` `rename-item` `resolve-path` `ri` `robocopy` `set-location` `test-path` `type` `unblock-file` `write-host` `xcopy`, 파이프 뒤에도 `add-content` `clip` `convertfrom-json` `convertto-json` `findstr` `format-list` `format-table` `get-unique` `group-object` `measure-object` `out-file` `out-host` `out-string` `select-object` `select-string` `set-clipboard` `set-content` `sls` `sort-object` `write-output`
  - `git`은 `add` `blame` `checkout` `commit` `diff` `log` `ls-files` `mv` `reset` `restore` `rm` `show` `stash` `status` `switch`만. 허용한 명령이라도 다른 명령을 실행하는 옵션(`find -exec`, `tar --to-command`, `vim -c` 등)은 거절합니다. mpv의 `--input-commands`, `--input-conf`, `--script*`, `--include` 옵션과 `stat`의 `-A`/`-H` 옵션(zsh의 `stat`이 다음 낱말을 배열 이름으로 읽어 첨자를 계산합니다)도 거절합니다.
  - 자리표시자가 `cd {dir}`나 `cd {other}`뿐이면 그 뒤에는 아무 명령이나 됩니다(`cd {dir} && cargo test`). 자리표시자가 없는 별칭에는 이 제한이 없습니다.
  - 변수는 `$HOME` `$USER` `$TMPDIR`(PowerShell은 `$HOME` `$env:TEMP` `$env:USERPROFILE` 등)만 됩니다. `$PWD`처럼 폴더나 파일 이름이 담기는 변수는 거절합니다. 옵션에 바로 붙인 자리표시자(`+{file}`, `-f{file}`)도 거절하니 띄어 쓰거나 `--이름={file}`로 쓰세요(`7z`의 `-o{dir}`는 됨).
  - 자리표시자가 있는 별칭에서 맨 앞이 `*`인 와일드카드(`tar czf {name}.tgz *`)는 거절합니다. `--…` 같은 이름의 파일이 옵션으로 읽힐 수 있기 때문입니다. `./*`, `{dir}/*`처럼 쓰세요. PowerShell cmdlet(`Copy-Item *.txt {other}`)은 그대로 됩니다.
  - PowerShell에서 배치 파일일 수 있는 `code` `cursor` `vim` `gvim` `vi` `view` `trash`에는 `& | ^ %`가 든 이름을 넘기지 않습니다(cmd.exe가 다시 해석합니다).
- 이 검사는 파일 **이름**이 명령이 되는 것만 막습니다. 믿을 수 없는 파일의 **내용**은 막지 못합니다: `open` `xdg-open` `explorer` `ii` `invoke-item`은 스크립트나 바로가기를 실행할 수 있고, 남이 만든 폴더에서 `git`을 쓰면 그 폴더의 git 설정에 적힌 명령이 실행될 수 있으며, `sudo tar x`는 압축 파일에 든 소유자와 권한을 그대로 되살립니다.
- PowerShell: 자리표시자가 든 단어 전체를 한 번만 인용합니다(`{dir}/{file}`, `{name}.bak`). `-Path:{file}`처럼 `-`로 시작하고 `:`가 든 단어는 거절합니다. cmdlet(동사-명사 이름, Windows에서는 `cp` `rm` 등 내장 별칭 포함)에 파일이 여럿이면 `{sel}` 앞에 `-LiteralPath` 같은 `-매개변수`가 있어야 하고 `'a','b'` 배열로 넘깁니다. 프로그램에는 공백으로 나눠 넘깁니다. Windows PowerShell 5.1은 프로그램에 넘기는 인자 안의 `"`를 잃습니다(코드가 실행되지는 않지만 그 이름이 그대로 가지 않음).
- PowerShell은 파일 이름의 `[ ] * ?`를 와일드카드로 읽으므로 그런 이름의 파일은 거절하고, 바로 앞 단어가 `-LiteralPath`일 때만 모든 파일에 허용합니다(`Remove-Item -LiteralPath {sel}`).

저장과 셸 연결:

- 별칭은 설정 폴더의 `aliases.toml`(Linux·macOS `$XDG_CONFIG_HOME/hdir` 또는 `~/.config/hdir`, Windows `%APPDATA%\hdir`)에 저장하고, 같은 폴더에 셸용 `aliases.sh`(bash·zsh)·`aliases.fish`·`aliases.ps1`을 만듭니다. `aliases.toml`이 심볼릭 링크면 링크는 두고 가리키는 파일에 씁니다. 시작할 때 셸용 파일이 `aliases.toml`과 다르면 다시 만듭니다.
- 저장은 작업 스레드에서 하며(가장 새 목록이 이기고, 종료 때 3초까지 기다림) 읽을 수 없거나 항목을 건너뛴 `aliases.toml`, 그리고 다른 hdir 창이 바꾼 `aliases.toml`은 덮어쓰기 전에 `aliases.toml.bak`(있으면 `.bak.1`, `.bak.2`…)으로 보관하고 상태 줄에 알립니다.
- hdir는 `.bashrc`·`.zshrc`·`config.fish`·`$PROFILE`을 고치지 않습니다. 셸 통합(`shell/hdir.bash`·`.zsh`·`.fish`·`.ps1`)이 셸을 시작할 때와 `h`가 끝날 때마다 파일을 다시 읽으므로 팝업에서 바꾼 별칭은 `h`가 끝나면 바로 반영됩니다(예전 사본을 source하는 사용자는 새 `shell/hdir.*`로 바꾸세요). Git Bash에서는 hdir가 `%APPDATA%\hdir`에 쓰므로 `~/.config/hdir/aliases.sh`가 없으면 그 파일을 읽습니다.
- 프로필에서는 `hdir` 셸 통합을 맨 끝에 source하세요. bash·zsh에서 이미 별칭인 이름으로 나중에 `gs() {…}`를 정의하면 문법 오류가 납니다. hdir 별칭은 같은 이름의 내 별칭을 덮어씁니다(지우면 내 별칭은 다음 셸 시작 때 돌아옵니다).
- bash 스크립트는 별칭을 펼치지 않습니다(비대화형 셸의 기본). 셸 통합의 `h`는 `command cat`·`command rm`·`command mktemp`를 쓰므로 같은 이름의 별칭이 있어도 깨지지 않습니다.

PowerShell에서는:

- 별칭마다 따로 만들어 문법이 틀린 하나(`}`·닫히지 않은 따옴표·인자를 가리는 끝의 `#`)는 이름을 밝힌 경고와 함께 건너뛰고 나머지는 불러옵니다. 별칭 파일이 오류를 내도 프로필이 끝나지 않고 `h`는 항상 정의되며 종료 코드를 그대로 돌려줍니다.
- 이름은 전역 별칭으로 걸려 내장 별칭(`ls` `cat` `dir` `echo` `gc` `sort`…)과 같은 이름도 hdir 쪽이 이깁니다. 지우면 가려졌던 내장(또는 내 프로필) 별칭을 되돌립니다.
- 첫 단어가 별칭 이름과 같으면(`git` = `git --no-pager`, `ls` = `ls -Force`, `mkdir` = `mkdir -Force`) 별칭이 가린 원래 명령(별칭·함수·프로그램)을 부릅니다.
- 파이프 입력(`'a','foo' | fs foo`, `fs` = `findstr /i`)은 명령이 하나일 때 그 명령에 넘깁니다. 입력을 먼저 모두 모은 뒤 넘기므로 끝없이 나오는 입력(`yes | x`)은 쓸 수 없습니다. `;`·`|`·`&`·`#`·줄바꿈·`{}`가 든 여러 부분짜리 명령은 입력을 넘기지 않습니다. 별칭 두 개가 서로를 부르면 끝없이 돌므로 만들지 마세요.

작업 대기열(`\ w`, Alt+J, F9 메뉴 `작업 목록`): 복사(F5)·이동(F6)·삭제(F8, 로컬)·압축 풀기·폴더 비교 복사·원격 전송처럼 오래 걸리는 작업은 한 번에 하나씩, 확인한 순서대로 실행됩니다. 작업이 도는 중에 다음 작업을 확인하면 `대기열에 넣음: 복사 (앞에 N개, 대기 M번째)`라고 알리고 차례를 기다립니다. 상태 줄에는 도는 작업의 진행률과 함께 `· 대기 N`, 끝난 작업 중 실패·취소가 있으면 `· 문제 N`이 붙습니다. 폴더 읽기·미리보기·검색처럼 작게 자주 바뀌는 일은 이 대기열에 들어가지 않습니다. 목록(`\ w`, Alt+J)에는 작업마다 번호, 상태(대기·실행 중 N%·`Enter: 답하기`(질문에 답을 기다림)·완료·실패·취소), 종류, 원본 → 대상이 나옵니다. ↑↓ PageUp/PageDown Home/End로 움직이고, Delete(또는 `x`)는 커서의 작업 하나만 취소하며(대기 중이면 목록에서 빠지고, 실행 중이면 지금처럼 중단하고 부분 파일을 지움; 로컬 삭제는 시작한 뒤에는 취소할 수 없음), `c`는 끝난 작업을 지우고(커서가 있던 줄이 지워지면 아무 작업도 고르지 않은 상태가 되어, ↑↓로 고르기 전에는 Delete·`x`가 아무것도 취소하지 않음), Esc·Enter·`q`·Alt+J는 닫습니다. 끝난 작업은 최대 20개까지 목록에 남고(성공한 것부터 밀려남. 뒤의 삭제를 막는 실패한 대기열 작업 20개로 꽉 찬 때에는 새로 끝난 작업 하나가 더 남음) 닫으면 비워집니다. 커서 줄의 실패·취소 이유는 상태 줄에 나옵니다. 압축 만들기, 권한·소유자 바꾸기와 링크 만들기, 체크섬 계산은 줄을 서지 않지만 도는 동안에는 이 목록에 번호 없이(`-`) 나오고, 같은 키로 하나만 취소할 수 있습니다(패널의 Esc는 파일 작업을 먼저 취소). 끝나면 다른 작업처럼 결과(완료·일부 못함·실패·취소)가 목록에 남고, 커서를 두면 상태 줄에 결과나 이유가 다시 나옵니다. 키는 `[keys.bind]`의 `job_list`로 바꿀 수 있습니다.

- 대기 중인 작업은 확인할 때의 경로·대상·원격 서버를 그대로 쓰며 그 뒤의 패널 이동에 영향받지 않습니다. 차례가 와서 시작할 때 원본이 아직 확인 때와 같은 종류(파일·폴더·링크)인지 다시 보고, 없어졌거나 다른 종류로 바뀐 항목은 건드리지 않고 `없어져서 건너뜀`·`바뀌어서 건너뜀`으로 알립니다(복사·이동은 내용만 바뀐 파일을 그대로 처리). 대기했던 삭제는 파일이면 크기·수정 시각까지 확인 때와 같아야 하며(폴더는 종류만 봄: 안에서 무언가를 옮긴 뒤 폴더를 지우는 것은 됨) 다르면 지우지 않고 `확인한 뒤 바뀌어서 지우지 않음`으로 알립니다. 확인할 때 선택했던 항목은 선택에서 빠지고, 작업이 실패·취소되거나 일부를 못 하면 패널이 아직 그 폴더이고 다른 선택이 없을 때만 다시 선택됩니다. 그래서 앞 작업이 지운 폴더를 쓰는 다음 작업은 손으로 같은 순서로 한 것과 같이 오류로 끝납니다.
- 앞 작업이 실패·취소되거나, 건너뜀·일부 실패가 있는 채 끝나도(목록에 `완료·N개 못함`) 대기열은 멈추지 않습니다. 로컬 복사·이동·영구 삭제가 일부만 못 한 경우에는 끝내지 못한 원본만 따지고, 다 끝낸 원본은 막지 않습니다(전송·압축 풀기·폴더 비교 복사와 실패·취소는 전체를 따집니다). 다만 그 작업과 같은 경로(안팎 포함; `..`·링크를 푼 실제 위치로도 비교하고, macOS·Windows는 대소문자를 구분하지 않으며, 아직 못 풀었거나 풀지 못하면 겹치는 것으로 봄)를 지우거나 옮기려고 확인 뒤에 기다리던 작업은 하지 않고 건너뜁니다(`앞 작업이 온전히 끝나지 않아 실행하지 않음`). 이 보류는 연쇄로 이어집니다(보류된 이동 뒤에서 같은 경로를 지우려던 삭제도 보류). 이미 끝나 목록에 남은 문제 작업과 겹치는 삭제(원격 영구 삭제는 같은 서버일 때. 이름이 달라도 `~/.ssh/config`로 보아 호스트 이름과 포트가 같으면 같은 서버로 봅니다)는 한 번 더 `그래도 지우시겠습니까?`로 묻고 기본 선택은 `취소`입니다(Enter를 두 번 눌러도 통과하지 않음). 끝난 작업의 폴더를 확인하지 못했으면 그 원본은 적힌 경로가 겹칠 때만 묻고(확인한 다른 원본은 실제 위치로도 비교), 아직 확인 중이면 어느 경로를 지워도 묻습니다. 로컬 영구 삭제도 빨간 확인 창에 이어 같은 질문을 합니다. 원격 영구 삭제의 이 질문은 빨간 `삭제` / `취소` 창이라 위의 영구 삭제 확인 창과 같은 키 규칙을 따릅니다(`y`는 고르기만, 직후의 Enter는 무시). 링크로 돌아가는 경로는 지우는 작업이 시작할 때 푼 실제 위치로 다시 보아 막고 이유를 알립니다. 두 번째 질문은 겹치는 문제 작업을 모두 보여 주고(최근 3개, 나머지는 `외 N개`) `지움`은 그 전부를 풉니다. 질문 뒤에 새로 문제가 된 작업이나 질문에 없던 작업은 계속 막습니다. 링크 때문에 막힌 항목을 다시 지우면 막았던 작업까지 함께 보여 줍니다.
- 덮어쓰기·큰 압축 풀기 질문은 어느 작업의 것인지(`작업 #2: 복사 …`) 적어서, 명령줄·필터·이름 일괄 변경·메뉴(리더 메뉴 포함)·뷰어 등 다른 입력이나 대화상자가 열려 있는 동안에는 열리지 않습니다(그동안 그 작업은 멈춰 있고 취소할 수 있음). 패널이나 도구 창이 키를 받고 있고(로그 따라가기에 포커스가 있거나 필터를 입력하는 중이면 열지 않음) 약 1초 동안 키를 누르지 않으면 저절로 열립니다(방금 확인한 작업의 질문은 기다리지 않고 바로). Esc는 `나중에 답하기`이며 질문 창에도 `나중에 답하기(Esc)`로 적혀 있습니다. 질문 창만 닫히고 그 작업은 답을 기다리며 상태 줄 안내가 남습니다. 작업을 취소하는 것은 `취소`를 골랐을 때와 작업 목록의 Delete뿐이며, 답을 기다리는 작업은 패널의 Esc로도 취소되지 않고 안내만 다시 보여 줍니다. 답한 키가 0.75초 안에 다시 들어오면 한 번 무시하고, 그 뒤 0.2초보다 짧은 간격으로 이어지는 동안(누르고 있는 동안)은 다음 질문의 답이 되지 않습니다. 터미널은 키보드 확장 프로토콜을 쓸 때만(`[ui] keyboard_enhancement`, `hdir-gui` 창은 항상) 키 반복이라고 알려 주며, 그렇게 알려 준 Enter·Esc·답 글자는 질문의 답이 되지 않습니다. 그 밖의 터미널에서는 위의 시간 규칙만 적용되어, 키 반복이 시작되기까지의 지연이 0.75초보다 길게 설정되어 있으면 누르고 있던 키가 다음 질문의 답이 될 수 있습니다. 선택을 글자 키로 옮긴 직후의 Enter는 보호 시간 동안 무시합니다. 기본 선택은 건너뛰기(큰 압축 풀기 질문은 `취소(c) · 계속(g)` 중 취소, 영어 화면은 `Cancel · Go on`)이고, 선택지는 `건너뛰기(s) · 모두 건너뛰기 · 취소(c) · 덮어쓰기(o) · 모두 덮어쓰기`(영어 화면은 `Skip · Skip all · Cancel · Overwrite · Overwrite all`, 글자 키는 같음) 순서로 양 끝에서 돌지 않아서 기본에서 한두 칸 움직여도 덮어쓰기에 닿지 않습니다(작업 목록에서 연 질문과 방금 확인한 작업의 질문에서는 글자 키 `o` `s` `c` 등이 바로 답이고, 1초 쉰 뒤 저절로 열린 질문과 그에 이어지는 질문에서는 글자 키가 선택만 옮기며 Enter로 답합니다). 저절로 열린 질문에서는 Tab·Shift+Tab이 패널 전환으로 가고(←/→는 선택 이동), 작업 목록에서 연 질문에서는 Tab도 선택을 옮깁니다. 질문이 떠 있을 때 `:`·`+`·Space·vim 프리셋의 `j`/`k`처럼 패널에서 쓰는 키는 패널이 처리하고, 쓰이지 않는 글자는 무시하며 보호 시간을 다시 잽니다. 저절로 열리는 질문은 이어지는 질문까지 모두 같은 길이의 보호 시간을 가지므로, Enter를 두 번 누르거나 키를 꾹 눌러도 한 질문에만 답합니다. 종료할 때 아직 보이지 못한 이름 변경 실패 알림은 종료 메시지에 함께 찍습니다. `모두 덮어쓰기`·`모두 건너뛰기`는 그 작업에만 적용됩니다. 저절로 열린 질문은 잠깐 동안 이미 들어온 키를 무시합니다(Ctrl/Alt 글자는 답이 아님). 질문에 쓰지 않는 키(F키, Ctrl/Alt 조합, ↑↓ 등)를 눌러 질문을 치우면 그 질문은 다시 저절로 뜨지 않습니다(열리자마자 보호 시간 안에 들어온 키였다면 잠시 뒤 다시 열립니다). 아직 열지 못했거나 치워 둔 질문은 상태 줄에 `작업 #2가 덮어쓸지 묻고 있음: \ w`(큰 압축 풀기는 `…큰 압축을 풀지 묻고 있음`)처럼 (있는 메시지 뒤에 붙여) 알립니다. `\ w`는 리더 키와 작업 목록 항목이라 `leader_key`나 `[keys.leader]`를 바꾸면 바꾼 키가 나오고, 리더 메뉴를 끄면 `job_list` 단축키가 나옵니다. 다른 창이 키를 받고 있거나 실패 알림 창이 떠 있으면 `Esc 후 \ w`입니다. 리더 메뉴를 끈 경우에는 `Alt+J · F9 메뉴`처럼 F9 메뉴도 함께 알리고, 좁은 화면에서는 질문 글을 줄여(`#2 덮어쓰기?: \ w`) 키가 잘리지 않게 합니다. 작업 목록의 질문 대기 줄은 상태 칸에 `Enter: 답하기`로 나오며, Enter를 누르면 질문이 열립니다. 답한 뒤 같은 작업의 다음 질문은 다른 키를 누르지 않는 한 바로 이어서 열립니다.
- 되돌리기(Ctrl+Z)는 작업이 하나라도 돌거나 기다리는 동안 `작업 진행 중`으로 막히고, 끝난 이동·삭제마다 끝난 순서대로 하나씩 쌓입니다. 이름 바꾸기·새 폴더·휴지통 복원/비우기·원격 새 폴더/이름 바꾸기/삭제(되돌릴 수 없는 영구 삭제)·원격 파일 내려받기도 작업이 돌거나 기다리는 동안은 같은 이유로 막힙니다.
- 작업이 있으면 종료할 수 없습니다(위 "작업 중 종료"). 5초 넘게 멈추지 않아 나오는 빨간 질문에는 `실행 중 N개, 대기 M개`가 함께 적히고, 끝내면 대기 중인 작업은 실행하지 않고 버립니다. `q`처럼 글자 키로 그 질문이 열렸거나 저절로 떴으면 잠시(보호 시간, 키를 칠 때마다 다시 잼) Esc·`n`만 듣습니다. Esc·`n`으로 질문을 닫은 직후에는 Esc가 잠시 패널에서 무시되어 실행 중인 작업이 취소되지 않습니다. 키 반복(Repeat)은 종료 질문의 답이 되지 않습니다. 종료 중 삭제가 실패하면 종료 뒤에 그 내용을 출력하고 종료 코드가 0이 아닙니다. 종료 뒤 5초까지 복사·이동뿐 아니라 실행 중인 삭제도 기다리며, 그 안에 못 끝나면 남았을 수 있는 것(임시 파일, 백업 이름 `.hdir-…`으로 남은 덮어쓰던 원본, 일부만 끝난 삭제)을 알립니다.
- 원격 작업은 확인한 서버의 연결을 그대로 씁니다. 대기 중에 연결이 끊기면 그 작업은 시작하지 않고 `서버 연결이 끊겨 시작하지 않음`으로 실패하며, 패널이 다른 서버로 바뀌거나 다시 연결돼도 다른 호스트로 실행되지 않습니다. 대기열은 최대 64개이며 넘으면 거절합니다.

작업 창: 복사·이동·삭제·압축·압축 풀기·전송이 0.5초 넘게 걸리면 화면 가운데에 작업 창이 저절로 뜹니다(금방 끝나는 작업은 띄우지 않음). `docker logs -f`처럼 처리한 파일이 한 줄씩(`복사`·`건너뜀`·`실패` 등) 아래에 쌓이고 화면이 맨 아래를 따라갑니다. 위로 스크롤(↑, PgUp, Home)하면 따라가기를 멈추고 `G`나 End로 다시 따라갑니다. 줄은 최근 1000개까지만 두며, 실패한 항목은 지금처럼 끝난 뒤 실패 창에 모두 나옵니다. 아래쪽에는 어디에서 어디로, 진행 막대, 속도, 남은 시간, 지금 파일, 실패 수, 대기 작업이 고정되어 있고 알 수 없는 값은 비워 둡니다(속도·남은 시간은 바이트를 세는 복사에서만 1초가 지난 뒤 평균으로 보이고, 이동·삭제·압축에는 없습니다).

- **키**: Esc(또는 `q`)는 창만 숨기고 작업은 계속됩니다. 취소는 `x`나 Del, 모든 작업을 취소하고 끝내기는 `X`입니다(F10 등 종료 키는 위 "작업 중 종료"). `w`(또는 Alt+J)는 작업 목록을 엽니다. 숨긴 창은 리더 키 `\ w`(Alt+J)나 작업 목록의 실행 중 줄에서 Enter로 다시 엽니다. 창이 한 번이라도 뜬 작업은 패널에서 Esc(명령 팔레트의 작업 취소 포함)를 눌러도 취소되지 않고 상태 줄이 다시 여는 키를 알려 줍니다(취소는 창의 `x`·Del이나 작업 목록에서만). 창이 뜬 적 없는 작업(금방 끝나는 작업, `job_window = false`)은 지금처럼 Esc로 취소합니다. 창이 막 뜬 순간에 이미 치고 있던 키는 무시합니다. 작업 창은 도구 창 위에도 뜹니다. 옆의 로그 따라가기에 포커스가 있으면 저절로 뜨지 않고 상태 줄이 여는 키를 알려 줍니다. 창 위에 덮어쓰기 질문이 떠 있을 때 질문이 쓰지 않는 키(Del 등)는 질문만 치우며 창으로 넘어가지 않습니다.
- **언제 안 뜨나**: 입력 중이거나 다른 창·대화상자·메뉴·뷰어가 열려 있으면 닫히고 키를 멈춘 뒤에 뜹니다. 숨긴 작업은 다시 저절로 뜨지 않지만, 실패가 처음 생기면 한 번 다시 뜹니다. 덮어쓰기 질문은 창 위에 뜹니다.
- **끝나면**: 창은 저절로 닫히고 결과는 상태 줄에 남습니다.
- **줄 단위**: 복사·압축 풀기·압축·다른 디스크로의 이동은 파일마다 한 줄입니다. 같은 디스크의 이동(이름 바꾸기 한 번), 삭제, 원격 전송은 고른 항목마다 한 줄입니다. 휴지통으로 보내는 삭제(F8)는 끝나야 결과를 알 수 있어 줄이 비어 있습니다.
- `config.toml`의 `job_window = false`로 저절로 뜨는 것을 끌 수 있습니다(작업 목록의 Enter로는 열 수 있습니다).

로그 따라가기(Shift+F3 / Alt+V, F9 메뉴, 로그 파일의 [파일 메뉴](#파일-메뉴)): 커서 파일이 자라는 대로 `tail -f`처럼 반대편(활성이 아닌) 패널 자리에 보여 줍니다(개발 모드에서는 그쪽 패널 자리). 열린 동안 빠른 보기보다 앞서고 닫으면 빠른 보기가 돌아옵니다. 열어도 포커스는 파일 패널에 있어 계속 작업할 수 있고, Tab 또는 창 쪽으로 향한 ←/→가 포커스를 창으로 옮기며(포커스 있는 창은 테두리가 강조됨) 창 안에서는 Tab만 패널로 돌려보냅니다. 다른 파일에서 누르면 그 파일로 바뀌고 같은 파일이나 폴더 위에서 누르면 닫힙니다. 창 안 키(`[keys.follow]`): ↑↓·PageUp/PageDown·Home·End 스크롤(vim 프리셋은 j k g G), ←/→ 옆으로 스크롤, Space 멈춤/재개(멈춘 동안은 보이는 줄이 그대로이고 제목에 새로 온 줄 수가 나오며 End가 다시 따라감), `/` 검색과 `n`·Ctrl+N 다음(필터된 줄 안에서, 일치는 강조), `&`(less처럼)·Ctrl+F 필터(한글 입력 상태에서는 Ctrl 쪽을 쓰세요. 정규식, 대소문자는 스마트 케이스, 잘못된 패턴은 알리고 이전 필터를 유지, 새 줄도 바로 걸러짐), `f`(또는 Enter·F3) 전체 화면 켜기/끄기, Esc는 필터와 검색을 먼저 지우고 전체 화면이면 반으로 돌아가고 그다음 닫기, q·F10·Shift+F3·Alt+V 닫기. 포커스가 파일 패널에 있을 때도 `q`는 로그를 먼저 닫고(hdir을 끝내려면 한 번 더 누르거나 F10), 창 아래 안내는 지금 포커스에서 듣는 키만 보여 줍니다. 창이 60칸보다 좁으면 전체 화면으로 보입니다. 제한: 일반 파일만(FIFO·장치·폴더는 거절, 압축 파일 안은 안 됨), 처음에는 로컬은 끝의 256 KiB부터 읽고, 링 버퍼는 최대 1만 줄·8 MiB(오래된 줄부터 버림), 한 줄은 4096바이트(`{`로 시작하는 줄은 64 KiB)에서 `…`로 잘리고 나머지는 줄 끝까지 버립니다. 한 번에 4 MiB 넘게 쌓이면 마지막 256 KiB만 보이고 `건너뜀` 표시가 들어갑니다. ANSI 색 코드는 지우고 제어 문자는 `?`로 바꾸며 줄바꿈 없는 `\r`은 그 줄을 덮어씁니다. 약 0.2초마다 확인하는 작업 스레드가 읽으므로 화면은 멈추지 않고, 파일을 쓰는 쪽을 막지 않습니다(Windows에서도 로그에 쓰기·이름 바꾸기·삭제가 됨). 파일이 다른 파일로 바뀌거나(로그 회전) 짧아지면 표시 줄을 넣고 처음부터 읽고, 파일이 없어지면 다시 생길 때까지 기다립니다. 인코딩은 UTF-8과, BOM이 있는 UTF-16(LE/BE, Windows PowerShell 5.1의 `>`가 쓰는 형식)을 읽습니다(원격 파일은 `tail -n`이 바이트로 자르므로 UTF-16을 풀지 않습니다). 필터를 바꾸면 최신 줄부터 조금씩 걸러 화면이 멈추지 않고 제목에 "찾는 중"이 나옵니다. 멈춘 화면은 맨 위 줄이 링 버퍼에서 밀려나면 어쩔 수 없이 움직입니다. Windows에서는 따라가는 동안 그 파일이 든 폴더의 이름을 바꿀 수 없습니다. 원격(ssh) 패널의 파일도 같은 키로 따라갑니다. 서버에서 `sh`와 `tail -F`를 쓰므로 둘이 있어야 하고, 처음에는 마지막 200줄이 보이며 제목에 서버 이름이 붙고 연결되는 동안은 "연결 중…"이 나옵니다. 같은 경로라도 서버가 다르면(또는 로컬이면) 다른 파일이라 그 파일로 바뀝니다. 연결이 끊기면 "연결 끊김"과 ssh가 알린 이유(인증 실패 등)가 나오고, 같은 파일에서 같은 키를 누르면 닫지 않고 이어서 다시 엽니다(보던 줄·필터는 그대로, 패널도 끊겼으면 먼저 패널에서 Enter로 다시 연결하세요. 끊긴 채로 누르면 닫힙니다). 원격에서는 새 줄이 오는 때와 교체·잘림 알림을 서버의 `tail`이 정하므로(macOS 서버는 알리지 않음. 처음부터 없는 파일은 거기서도 "파일 없음"으로 기다리지만 보던 중에 지워진 것은 나오지 않음) `건너뜀` 표시는 없고 알림 줄의 자리가 조금 어긋날 수 있습니다. 패널을 다른 곳으로 옮기거나 연결을 끊어도 돌아가던 따라가기는 멈추지 않으며, 창을 닫거나 다른 파일로 바꾸면 서버 쪽 `tail`도 남지 않고 끝납니다. 한 번 확인하는 사이에 파일이 잘렸다가 이전 크기보다 더 자라도, 마지막으로 읽은 256바이트를 다시 읽어 비교하므로 잘림으로 알아채고 처음부터 읽습니다(지웠다가 같은 inode로 다시 만든 파일도 같음). 응답 없는 파일(멈춘 네트워크 마운트 등)에서 멈춘 로컬 로그 따라가기가 2개 이상 남아 있으면 새로 시작하지 않고 `이전 로그 따라가기가 멈춰 있음`을 알립니다. 알려진 한계: 잘렸다가 다시 자란 파일의 새 내용이 마지막으로 읽은 256바이트와 우연히 같으면 잘림을 알아채지 못합니다.

로그의 색: 로그 따라가기, Docker·서비스의 로그, F3 뷰어로 연 로그 파일에서 수준(`ERROR`·`WARN`·`INFO`·`DEBUG`·`TRACE`, `오류`·`실패`·`경고`), 시각, 숫자, 주소(IP·URL·메일), 경로, `키=값`의 키, 따옴표 안의 글, UUID·`이름[pid]`를 서로 다른 색으로 보여 줍니다([tailspin](https://github.com/bensadeh/tailspin)으로 찾습니다). 색은 테마의 바탕에서 읽히는 것을 고릅니다. 글은 바꾸지 않고, 검색과 필터에 걸린 곳의 표시가 색보다 앞섭니다. F3 뷰어는 이름으로 로그인지 봅니다(`.log`, `.out`, `.err`, 뒤에 번호나 날짜가 붙은 것, `syslog`, `messages`). 8 KiB보다 긴 줄은 한 색입니다. `config.toml`의 `log_colors = false`로 끕니다.

Log colours: a followed log, the Docker and services logs and a log file in the F3 viewer show levels, times, numbers, addresses, paths, the keys of `key=value`, quoted text and ids in colours that can be read on the theme's background (found by [tailspin](https://github.com/bensadeh/tailspin)). The text stays as it is, and search and filter hits lie over the colours. The viewer goes by the name (`.log`, `.out`, `.err`, also with a number or a date behind it, `syslog`, `messages`). A line over 8 KiB has one colour. `log_colors = false` in `config.toml` switches them off.

JSON 로그(NDJSON): 로그 따라가기와 F3 뷰어에서 `J`를 누르면 JSON 줄을 시각·수준·메시지와 몇 개의 필드로 줄여 보여 주고(다 못 보인 필드는 `…+N`), 필터(`&` 또는 Ctrl+F, F3 뷰어는 `f`도)에 필드 조건을 쓸 수 있습니다: `level=error req_id`(공백은 모두 만족), `key=값` `key!=값` `key~부분`, `.key`(있음) `!key`(없음). 배열은 원소 하나만 같아도 `=`에 맞습니다. 필드 필터(key=값)는 JSON 줄에만 적용됩니다. 일반 줄은 식 전체를 글자로 찾고, 잘렸거나 너무 긴 JSON 줄은 필드 조건에 맞지 않습니다. 정규식으로 쓸 수 없는 식이나 일반 줄이 대부분인 로그에 필드 필터를 걸면 상태줄에 알립니다. 요약 줄에도 검색·필터 일치가 강조되며, 요약에 보이지 않는 곳에서 맞은 줄은 원문으로 보입니다.


시스템 모니터(Alt+M, 명령 팔레트): btop 스타일 모니터를 반대편(활성이 아닌) 패널 자리에 엽니다. 열면 모니터가 키를 받고, Tab 또는 파일 쪽을 향한 ←/→가 파일 패널로, 파일 패널의 Tab 또는 모니터 쪽을 향한 ←/→가 다시 모니터로 옮깁니다. 파일 패널에서 일하는 동안에도 모니터는 계속 갱신됩니다. 파일 패널에서 Alt+M은 모니터로 가고 `q`는 모니터를 먼저 닫습니다(hdir을 끝내려면 한 번 더 누르거나 F10). `f`는 전체 화면과 반쪽을 바꿉니다. 화면이 80칸보다 좁거나 20줄보다 낮거나 한 패널만 쓸 때는 옆에 둘 자리가 없으므로 패널 위의 창으로 열리고, 닫을 때까지 모든 키를 받습니다. 열린 동안 정보 열과 빠른 보기는 숨고 닫으면 돌아옵니다. 셸 패널을 열어 둔 상태에서 열면 셸은 뒤에 살아 있습니다.

제목에 현재 탭이 `[개요]`처럼 색이 뒤집혀 나오고 `[`·`]`로 탭을 넘깁니다(필터를 입력하는 중에는 글자로 입력됨). 마지막으로 본 탭을 hdir가 떠 있는 동안 기억하고 처음에는 개요입니다. 다른 도구 창, 로그 따라가기, 셸 패널을 열면 닫히고, `f` 전체 화면 전환, Alt+M 닫기, Esc(필터 지우기 다음 닫기)는 모든 탭에서 같습니다. 1초마다 작업 스레드(`sysinfo`)가 상태를 읽고 창을 닫으면 그 스레드도 끝나며 화면은 멈추지 않습니다. CPU 사용률과 네트워크 속도는 표본이 둘 있어야 하므로 첫 화면은 0% 대신 `측정 중…`을 보입니다.

- **개요**: CPU 합계 막대와 코어별 막대(코어가 많으면 여러 열로 접힘), 부하 평균(Unix), 메모리·스왑(사용/전체), 마운트된 디스크별 사용/전체 막대(sysinfo가 가상 파일시스템을 빼고 알려 주는 대로), 네트워크 수신·송신 속도 합계(루프백 제외)와 인터페이스별 속도, 가동 시간, CPU 상위 5개 프로세스. 반쪽 폭이나 낮은 창에서는 위의 줄부터 보이고 넘치는 줄은 잘립니다.
  - **OS 업데이트**: 네트워크 줄 아래에 `OS 업데이트: 12개 (보안 3개) · 확인 …`처럼 보입니다. 남은 것이 없으면 `없음`, 알 수 없으면 `알 수 없음 (이유)`입니다. 읽기만 하며 설치하지 않습니다. 답은 hdir이 떠 있는 동안 컴퓨터별로 기억해 창을 다시 열어도 다시 묻지 않고(디스크에 저장하지 않음), `u`로 다시 확인합니다(이 키는 바꿀 수 없습니다).
    - Linux(apt·dnf)는 개요를 열 때 이 컴퓨터에 있는 색인만 읽고 네트워크를 쓰지 않습니다(`apt list --upgradable`, `dnf -q --cacheonly`). 색인이 오래됐으면 빠진 업데이트가 있을 수 있어 색인의 나이를 함께 보입니다. dnf의 캐시가 없으면 `알 수 없음`입니다. 서버 패널에서는 SSH로 그 서버에서 같은 명령을 실행합니다. Linux가 아니거나 apt·dnf가 없는 서버, `sh`가 없는 서버는 `알 수 없음`입니다.
    - macOS(`softwareupdate -l`, Apple에 물음)와 Windows(Windows Update 검색, Microsoft에 물음)는 `u`를 눌렀을 때만 확인합니다. 수십 초가 걸릴 수 있고 창을 닫으면 멈춥니다. [오프라인 모드](#오프라인-모드-폐쇄망)에서는 하지 않습니다.
  - **휴지통·다운로드 크기**: `휴지통: 1.2G (340개)`, `다운로드: 5.6G (1,203개)`. 개요를 열 때와 `r`에서 작업 스레드가 셉니다(`계산 중…`). 크기는 디스크에서 차지하는 양(Windows의 다운로드는 파일 길이, 내려받지 않은 클라우드 파일은 디스크에 있는 만큼)이고(이 컴퓨터에서는 하드 링크를 이름마다 셉니다. 서버의 `du`는 한 번만 셉니다), 휴지통의 개수는 버린 항목 수, 다운로드의 개수는 하위 폴더까지의 파일 수입니다. 폴더 안의 링크는 따라가지 않습니다(다운로드·휴지통 폴더 자체가 링크이면 그 곳을 셉니다). 내려받지 않은 클라우드 폴더는 열어 보면 내려받게 되므로 들어가지 않고, `일부만 셈 (내려받지 않은 폴더 제외)`으로 알립니다. 이 컴퓨터에서는 폴더마다 20만 개 또는 5초를 넘으면 `≥`와 `일부만 셈`으로 보입니다. 서버에서는 `du`와 `find` 명령마다 20초까지이고(서버에 `timeout` 명령이 있을 때), 개수는 20만까지 셉니다. 휴지통은 Windows에서는 모든 드라이브의 휴지통, Linux에서는 `~/.local/share/Trash`와 다른 디스크의 `.Trash-<uid>`, macOS에서는 `~/.Trash`이며 전체 디스크 접근 권한이 없으면 `전체 디스크 접근 필요`로 보입니다. macOS는 처음 셀 때 다운로드 폴더 접근을 물을 수 있습니다. 서버 패널에서는 그 서버의 `~/.local/share/Trash/files`와 `~/Downloads`를 `du`·`find`로 읽고, 없으면 `없음`, 비어 있으면 0입니다. 창을 닫아도 서버에서 돌던 `du`·`find`는 끝날 때까지(서버에 `timeout` 명령이 있으면 명령마다 길어야 20초) 남을 수 있습니다.
- **시스템**: 호스트명·운영체제·커널·아키텍처·가동 시간·시스템 시간·시간대, CPU 모델·코어·클럭(읽을 수 있는 환경에서), 메모리·스왑, 마운트된 디스크(로컬과 Linux 서버는 파일 시스템 종류 포함), 실행 환경(사용자·셸·로캘)을 구역별로 보여 줍니다. 시스템 시간은 1초마다 갑니다. 서버 패널에서는 그 서버의 시계로, 읽었을 때의 차이만큼 이 컴퓨터의 시계에 더해 보입니다. 나머지는 탭에 들어올 때와 `r`에서만 작업 스레드에서 수집하며, 디스크 목록은 로컬과 서버 모두 별도 작업 스레드와 제한 시간으로 읽어 응답 없는 네트워크 드라이브·NFS 마운트가 있어도 나머지 항목이 멈추지 않습니다(초과 시 디스크 구역에 `디스크 응답 없음` 안내, 로컬에서 멈춘 드라이브 하나가 있으면 로컬 디스크 목록 전체가 시간 초과로 표시됨). 서버 패널에서는 `sh -c`로 Linux(`/etc/os-release`, `/proc`, `/proc/self/mounts`)·BSD/macOS(`sw_vers`, `sysctl`)·`df -P`를 읽으며, 없는 항목은 `알 수 없음`으로 표시합니다(CPU 클럭을 못 읽으면 그 줄을 생략하고, 비-Linux 서버는 파일 시스템 종류 생략). 다시 읽기가 실패하면 앞의 값을 유지하고 본문 맨 위에 이유를 알립니다. 비밀번호나 전체 환경 변수는 읽지 않고 바깥으로 아무것도 보내지 않습니다. 창 안 키: ↑↓·PageUp/PageDown·Home/End 이동, `/` 항목·값 거르기, `y` 선택한 값 클립보드 복사(상태줄에 값을 되풀이하지 않음), `r` 새로 수집, `f` 크기, `[` `]` 탭, Esc(거르기 지우기 다음 닫기).
- **프로세스**: 모든 프로세스의 PID, 사용자, CPU%, 메모리(RSS), 명령(없으면 이름). `>`·`<`로 정렬 기준을 CPU → 메모리 → PID → 이름 순으로 넘기고(`<`는 거꾸로), `=`로 순서를 뒤집으며, 기준과 방향은 제목 줄에 ▼▲로 나옵니다. `/`는 이름이나 PID 거르기입니다(Enter 확정, Esc 지움). 갱신돼도 커서는 같은 PID에 남습니다. Enter나 `o`는 활성 패널을 그 프로세스의 작업 폴더로 옮기고(macOS `lsof`, Linux `/proc/PID/cwd`, Windows는 안내만), `d`·F8·Delete는 아래 포트 탭과 같은 빨간 두 버튼 확인(Enter만 누르면 취소)·PID 0/1과 hdir 자신 거부·신호 직전 이름 재확인·작업 스레드 실행을 거칩니다.
- **포트**: 이 컴퓨터에서 듣고 있는(LISTEN) TCP·UDP 포트와 잡고 있는 프로세스를 포트 순으로 보여 줍니다. 탭에 들어올 때와 `r`을 누를 때만 다시 수집합니다(1초마다 하지 않음). 줄마다 종류(tcp/tcp6/udp/udp6), 주소, 포트, PID, 프로세스 이름, 알 수 있으면 실행 파일 경로가 나옵니다. 수집은 작업 스레드에서 하므로 화면은 멈추지 않고, 끝나기 전에는 `수집 중`이 나옵니다. 도구가 없거나 실패하면 그 사유가 줄로 나옵니다(패닉하지 않음). macOS는 `lsof`(+`ps`), Linux는 `ss -tulpn`(없으면 `lsof`, 실행 파일은 `/proc/PID/exe`), Windows는 `netstat -ano`와 `tasklist`를 씁니다. 권한이 없어 PID를 모르는 줄은 PID가 `-`입니다. 창 안 키: ↑↓·PageUp/PageDown·Home·End 이동, `/`는 포트 번호나 프로세스 이름(대소문자 무시) 거르기(Enter 확정, Esc 지움), `r` 새로 수집, Enter나 `o`는 활성 패널을 그 프로세스의 작업 폴더로 이동(macOS `lsof`, Linux `/proc/PID/cwd`; Windows는 지원하지 않아 안내만 나옴), `d`·F8·Delete는 프로세스 종료를 묻는 빨간 두 버튼 확인(Enter만 누르면 취소)을 거쳐 Unix는 SIGTERM(`kill -TERM`), Windows는 `taskkill /PID`를 보내고 목록을 다시 수집합니다. PID 0·1과 hdir 자신은 거부하고, 권한 오류(`Operation not permitted` 등)는 상태줄에 나옵니다. `f` 전체 화면 전환, Esc(필터 지우기 다음 닫기)·Alt+M 닫기. 단축키는 `[keys.bind]`의 `monitor`로 바꿉니다(예전 이름 `ports`도 계속 동작하지만 둘 다 있으면 `monitor`만 쓰고 `ports`는 경고와 함께 무시).
- **연결**: 지금 누구와 연결되어 있는지 보여 줍니다. 줄마다 종류, 상대(주소와 포트; IPv6는 `[주소]:포트`), 이쪽, 상태, PID, 프로세스 이름이 나오고, 창이 좁으면 이쪽은 포트만, 더 좁으면 상태를 숨깁니다. 밖으로 나간 연결이 먼저, 이 컴퓨터 안의 연결(상대가 루프백)은 뒤이며, 그 안에서는 프로세스 이름, 상대 주소, 상대 포트 순입니다(프로세스를 모르는 것은 뒤). 듣는 소켓, 상대가 없는 UDP, `TIME_WAIT`는 빼고, 20,000개를 넘으면 자르고 알립니다. 탭에 들어올 때와 `r`에서만 읽습니다. 키는 포트 탭과 같습니다(Enter 작업 폴더, `d`·F8 종료, `r`, `f`, Esc). 거르기는 상대 주소, 상대 포트, 이쪽 포트, 프로세스 이름, 상태에서 찾습니다. macOS는 `lsof`, Linux는 `ss -tunp`(없으면 `lsof`), Windows는 `netstat -ano`(TCP만)와 `tasklist`를 씁니다. 서버 패널에서는 그 서버의 것이며 `ss`, `netstat`, `lsof`, BSD `netstat`(프로세스 없음) 중 있는 것을 씁니다. 이름 찾기(역방향 DNS)는 하지 않습니다.
- **네트워크**: 인터페이스마다 켜짐(●)·꺼짐(○), 이름, 종류, 주소, 받기·보내기 속도를 보여 주고, 맨 위에 기본 게이트웨이와 DNS 서버, 아래에 선택한 인터페이스의 MTU·MAC·모든 주소·누적 받은 양과 보낸 양을 보여 줍니다. 기본 게이트웨이가 있는 것, 주소가 있는 것, 주소가 없는 것, 꺼진 것 순이고 같은 묶음 안에서는 이름순(숫자는 수로)입니다. 탭에 들어올 때와 `r`에서만 작업 스레드에서 수집하며(속도는 개요의 1초 표본을 이름으로 이어 붙여 처음에는 `-`), 새로 수집하는 동안과 실패했을 때는 앞의 목록을 그대로 둡니다. 서버 패널에서는 그 서버의 것입니다. 창 안 키: 포트 탭처럼 이동, `/`로 이름·종류·주소 거르기, `r` 새로 수집, `f` 크기, `[` `]` 탭, Esc. **Enter**는 선택한 인터페이스의 값(IPv4, IPv6, MAC, 게이트웨이, DNS) 상자를 열고, 거기서 Enter가 그 값을 클립보드에 복사합니다(접두 길이 없이; Esc는 상자만 닫음). 낮은 창에서는 아래 설명을, 좁은 창에서는 종류·보내기·받기 순으로 숨깁니다. macOS는 `ifconfig`·`networksetup`·`route`·`scutil`·`netstat`, Linux는 `/sys/class/net`·`ip`(없으면 `ifconfig`)·`/proc/net`·`resolv.conf`, Windows는 `GetAdaptersAddresses`를 씁니다. Linux에 `ip`와 `ifconfig`가 모두 없으면 서버의 IPv4는 알 수 없다고 적습니다. 정책 라우팅과 VPN의 별도 경로 표는 보지 않고, 설정을 바꾸지 않으며, 바깥 서비스에 묻지 않습니다(공인 IP 등은 보이지 않음).

System monitor (Alt+M, command palette): a btop-style monitor in the other (not active) panel's place. It opens with the keys; Tab or the arrow towards the files goes to the file panel, and Tab or the arrow towards the monitor goes back. It goes on updating while you work in the files. From the files Alt+M goes to the monitor and `q` closes it first (press it again, or F10, to quit hdir). `f` switches between full screen and half. Under 80 columns or 20 rows, or with one panel, there is no room beside the files: it opens as a window over them and takes every key until closed. The info column and the quick view hide while it is open and come back afterwards. A panel shell it is opened over stays alive behind it.

The title shows the current tab as `[Overview]` with its colours turned round; `[` and `]` go through the tabs (while a filter is being typed they are text). hdir remembers the last tab while it runs and starts on the overview. Opening a tool window, a log follow or the panel shell closes it, and `f` (size), Alt+M (close) and Esc (clear the filter, then close) work the same on every tab. A worker thread (`sysinfo`) samples every second and ends when the pane closes; the screen never waits. CPU load and network rates need two samples, so the first frame says `measuring…` instead of 0%.

- **Overview**: a total CPU bar and per-core bars (wrapping into columns when there are many), the load average (Unix), memory and swap (used/total), a used/total bar per mounted disk (as sysinfo lists them, without pseudo filesystems), summed network rx/tx rates (loopback left out) and per-interface rates, uptime, and the top 5 processes by CPU. In a half-width or short window the top lines show first and the rest is cut.
  - **OS updates**: below the network line, e.g. `OS updates: 12 (3 security) · checked …`; `none` when nothing is pending, `unknown (why)` when it cannot be learnt. It only reads and installs nothing. The answer is remembered per computer while hdir runs, so opening the window again does not ask again (nothing is written to disk); `u` checks again (this key cannot be remapped).
    - Linux (apt, dnf) is read when the overview opens, from the index already on the computer, with no network (`apt list --upgradable`, `dnf -q --cacheonly`). An old index may lack updates, so its age is shown. Without a dnf cache it is `unknown`. On a server panel the same commands run on the server over SSH; a server that is not Linux, has neither apt nor dnf, or has no `sh` shows `unknown`.
    - macOS (`softwareupdate -l`, asks Apple) and Windows (a Windows Update search, asks Microsoft) are checked only when `u` is pressed. It can take tens of seconds and stops when the window closes. Not done in the [offline mode](#offline-mode-closed-networks).
  - **Trash and Downloads sizes**: `Trash: 1.2G (340 items)`, `Downloads: 5.6G (1,203 files)`, counted on a worker when the overview opens and on `r` (`counting…`). The size is what the files take on disk (for Downloads on Windows their lengths, and only what is on disk of cloud files; on this computer a hard link is counted once per name, while `du` on a server counts it once); the trash counts the items thrown away, Downloads all files below it. No link inside is followed (a Downloads or trash folder that is itself a link is counted where it points). A cloud folder that is not downloaded is not entered (listing it would fetch it), and the line says `partial (folders not downloaded left out)`. On this computer, past 200,000 entries or 5 seconds per folder it shows `≥` and `partial`; on a server each `du` and `find` command has 20 seconds (where the server has `timeout`) and the count stops at 200,000. The trash is all drives' recycle bins on Windows, `~/.local/share/Trash` and other disks' `.Trash-<uid>` on Linux, and `~/.Trash` on macOS, where without Full Disk Access it shows `needs Full Disk Access`; macOS may ask for access to Downloads at the first count. On a server panel the server's `~/.local/share/Trash/files` and `~/Downloads` are read with `du` and `find`; `none` where there is no such folder, 0 when it is empty. After the window closes a `du` or `find` still running on the server may go on until it ends (20 seconds per command at most where the server has `timeout`).
- **System**: hostname, OS, kernel, architecture, uptime, system time, timezone, CPU model/cores/frequency (where readable), memory and swap, mounted disks (with filesystem type on local and Linux servers), and runtime (user, shell, locale) grouped by section. The system time goes on every second; on a server panel it is the server's clock, kept as its difference from the clock here when it was read. The rest is collected on workers on entering the tab and on `r` only; disks run on a separate worker with their own timeout on both local and remote panels so a hung network drive or NFS mount never blocks the rest of the page (a timed-out local mount hides the local disk list with "no answer"). On a server panel `sh -c` reads Linux (`/etc/os-release`, `/proc`, `/proc/self/mounts`) or BSD/macOS (`sw_vers`, `sysctl`) and `df -P`; missing sources show "not known" (the frequency row is omitted when unreadable, and filesystem type is omitted on non-Linux servers). A failed refresh keeps the previous data with a notice at the top of the body. No secrets or environment dumps are read and nothing is sent anywhere. Keys: arrows, PageUp/PageDown, Home/End; `/` filters labels and values; `y` copies the selected value to the clipboard without repeating it in the status line; `r` refreshes; `f` size; `[` `]` tabs; Esc (clears filter, then closes).
- **Processes**: every process with PID, user, CPU%, memory (RSS) and command (the name when there is none). `>` and `<` step the sort key through CPU, memory, PID, name (`<` goes back) and `=` reverses the direction; the key and direction show as ▼▲ in the header. `/` filters by name or PID (Enter keeps it, Esc clears). The cursor stays on its PID across refreshes. Enter or `o` moves the active panel to the process's working folder (macOS `lsof`, Linux `/proc/PID/cwd`; Windows only says so). `d`, F8 or Delete goes through the same safety path as the ports tab: a red two-button question where a bare Enter cancels, PID 0, 1 and hdir itself refused, the name re-checked right before the signal, and a worker thread.
- **Ports**: lists the TCP/UDP sockets this computer listens on and the process that holds each, sorted by port. It is collected on entering the tab and on `r` only (not every second). A row has the protocol (tcp/tcp6/udp/udp6), address, port, PID, process name and, when known, the executable. The system is asked on a worker thread, so the screen never waits; a missing or failing tool becomes a message row instead of a panic. macOS uses `lsof` (+`ps`), Linux `ss -tulpn` (falling back to `lsof`; the executable from `/proc/PID/exe`), Windows `netstat -ano` joined with `tasklist`. A row whose process is not readable by you shows PID `-`. Keys: arrows, PageUp/PageDown, Home/End; `/` filters by port number or process name (case-insensitive; Enter keeps it, Esc clears); `r` collects again; Enter or `o` moves the active panel to the process's working folder (macOS `lsof`, Linux `/proc/PID/cwd`; not supported on Windows, which says so); `d`, F8 or Delete asks, in a red two-button question where a bare Enter cancels, to end the process (SIGTERM via `kill -TERM` on Unix, `taskkill /PID` on Windows) and then collects again. PID 0, 1 and hdir itself are refused, and errors such as `Operation not permitted` show in the status line. `f` switches the size; Esc (after clearing the filter) or Alt+M closes it. Rebind with `monitor` under `[keys.bind]` (the old name `ports` still works, but when both are set `monitor` wins and `ports` is ignored with a warning).
- **Connections**: who this computer is connected with. A row has the protocol, the peer (address and port; IPv6 as `[address]:port`), this side, the state, the PID and the process name; a narrow window keeps only the port of this side, a narrower one also drops the state. Connections that leave the computer come first and those within it (a loopback peer) last, each by process name, peer address and peer port. Listening sockets, UDP sockets without a peer and `TIME_WAIT` are left out, and more than 20,000 are cut with a note. It is read on entering the tab and on `r` only. The keys are those of the ports tab (Enter for the working folder, `d` or F8 to end the process, `r`, `f`, Esc); the filter looks in the peer address, peer port, local port, process name and state. macOS uses `lsof`, Linux `ss -tunp` (else `lsof`), Windows `netstat -ano` (TCP only) with `tasklist`. On a server panel it is the server's, read with whichever of `ss`, `netstat`, `lsof` and BSD `netstat` (no processes) it has. No names are looked up (no reverse DNS).
- **Network**: every interface with its state (● up, ○ down), name, type, address and receive/send rates; the default gateway and the DNS servers on top; below, the MTU, MAC, all addresses and the bytes received and sent of the selected one. Interfaces with the default gateway come first, then those with an address, those without and those that are off, by name within each (digits as numbers). It is collected on a worker on entering the tab and on `r` only (the rates are those of the overview's one-second samples, joined by name, so `-` at first); the old list stays while it collects again and when that fails. On a server panel it is the server's. Keys as in the ports tab: moving, `/` filters by name, type or address, `r` collects again, `f` size, `[` `]` tabs, Esc. **Enter** opens a box with the values of the selected interface (IPv4, IPv6, MAC, gateway, DNS), and Enter there copies the value to the clipboard (without the prefix length; Esc closes the box only). A low window hides the details, a narrow one the type, then send, then receive. macOS is asked with `ifconfig`, `networksetup`, `route`, `scutil` and `netstat`, Linux with `/sys/class/net`, `ip` (else `ifconfig`), `/proc/net` and `resolv.conf`, Windows with `GetAdaptersAddresses`. A Linux server with neither `ip` nor `ifconfig` is said to have unknown IPv4 addresses. Policy routing and the separate route tables of a VPN are not read, nothing is changed and no outside service is asked (no public IP).

디스크 사용량 분석(Alt+B, 명령 팔레트): 활성 로컬 패널 폴더 바로 아래 항목마다 크기(폴더는 안쪽 전체 합)를 작업 스레드 여러 개로 세어 도구 창에 큰 순서로 보여 줍니다. 항목마다 막대와 합계 대비 비율이 붙고, 세는 동안에는 제목에 `계산 중 끝난 폴더/전체 폴더`와 합계가 갱신되며 화면은 멈추지 않습니다. 같은 키나 q가 닫고, Esc는 들어간 하위 폴더에서 한 단계 올라가며 처음 연 폴더에서는 닫습니다. 창 안 키: ↑↓·PageUp/PageDown·Home·End 이동(vim 프리셋은 j k g G), Enter는 폴더면 그 폴더를 다시 세며 들어가고 파일이면 활성 패널을 그 항목으로 이동, Backspace 상위 폴더(처음 연 폴더보다 위로는 안 감), F4·`o` 활성 패널을 선택 항목으로 이동, F8 선택 항목을 기존 삭제 흐름(휴지통, 확인 창)으로 삭제하고 작업이 끝나면 폴더를 다시 세며(커서는 파일 패널처럼 지운 항목의 아래 항목, 없으면 위 항목으로 가고, 다시 세는 동안 커서를 옮겼으면 그 자리에 있음), `f` 전체 화면 전환. 항목으로 이동하면 패널이 실제로 옮겨 간 뒤에 창이 닫히고, 이동하지 못하면 창이 남아 아래 줄에 이유가 나옵니다. 크기는 Unix에서 `du`처럼 실제 할당 블록(`st_blocks`), Windows에서는 파일 길이이며(아직 내려받지 않은 클라우드 파일은 길이가 아니라 디스크에 차지하는 만큼) 제목에 어느 쪽인지 나옵니다. 하드링크로 묶인 파일은 한 번만 세며, 어느 폴더 몫으로 잡힐지는 실행마다 다를 수 있습니다(전체 합계는 같습니다). 파일이 아주 많은 폴더도 다 읽기 전에 지금까지의 크기가 채워집니다. 응답 없는 네트워크 폴더 때문에 취소한 계산이 둘 이상 멈춰 있으면 새로 세지 않고 제목에 `이전 계산이 멈춰 있음`이 나옵니다. 심볼릭 링크는 따라가지 않고 링크 자체만 세며, 다른 장치(마운트)의 폴더는 들어가지 않고 `@`로 표시합니다. 이미 센 폴더(바인드 마운트·루프)는 다시 들어가지 않고 `=`로 표시하며 0으로 셉니다. 읽을 수 없는 폴더는 읽히는 데까지만 세고 `!오류 수`를 붙이며 전체는 실패하지 않습니다(세는 중인 항목은 `~`, 화면에 있는 표시의 뜻은 아래 줄에 나옵니다). 분석하는 폴더 아래의 클라우드 폴더는 들어가지 않고 0으로 셉니다. 바로 아래 항목이면 목록에 `클라우드 (제외)`로 남고(크기·비율 없이 맨 뒤), 더 깊은 것은 그 항목 이름에 `(제외 N)`이 붙으며, 아래쪽 줄에 `클라우드 폴더 N개 제외`가 나옵니다. 그 행에서 Enter를 누르면 그 폴더만 분석하고, 분석하는 폴더가 클라우드 폴더이거나 그 안이면 평소처럼 셉니다. 클라우드 폴더로 보는 것은, macOS는 `~/Library/CloudStorage` 바로 아래와 `~/Library/Mobile Documents`(iCloud Drive), 그리고 홈이나 분석 폴더 바로 아래에서 파일 제공자 속성(`com.apple.file-provider-domain-id`)이 있는 폴더(iCloud "데스크탑 및 문서"의 Desktop·Documents는 내 폴더이므로 셉니다), Linux는 홈 바로 아래의 `OneDrive`, `OneDrive - *`, `Dropbox`, `Google Drive`, `GoogleDrive`, `Nextcloud`, `ownCloud`, `MEGA`, `pCloudDrive`, `Box`, Windows는 클라우드 동기화 루트와 `%OneDrive%`·`%OneDriveConsumer%`·`%OneDriveCommercial%` 폴더입니다. 아직 내려받지 않은 폴더(macOS·Windows)는 읽기만 해도 내려받기가 시작되므로 어디서든 들어가지 않고 `내려받지 않음 (제외)`로 표시합니다. 폴더 속성의 크기도 같은 규칙입니다. 원격 패널의 계산에는 적용하지 않습니다. 원격(SSH) 패널에서도 같은 창이 열립니다. 서버에서 `du -x -k`를 한 번 실행해 그 출력을 받아 보여 주며(제목에 `서버이름:경로`), 같은 ControlMaster 연결을 쓰므로 비밀번호를 다시 묻지 않습니다. 폴더 목록이 먼저 `~`로 뜨고 항목마다 `du`가 끝낸 줄이 올 때마다 크기가 채워집니다. 서버별 명령은 GNU(`du -a -0 -d 1`, 줄바꿈이 든 이름도 안전), BusyBox(`du -a -d 1`), BSD·macOS(`du -d 1`; 이 `du`는 `-a`와 `-d`를 함께 못 써서 파일 크기는 목록의 길이를 쓰고 이름의 줄바꿈은 구분하지 못해 `!`로 표시)입니다. 다른 파일시스템은 `-x`로 들어가지 않고, 하드링크는 `du`가 한 번만 세며, 읽을 수 없는 항목은 `!오류 수`가 붙고 `du`가 1로 끝나도 읽은 만큼은 정상 종료로 보고(그 밖의 종료 코드는 오류로 끝내며 못 받은 항목을 0으로 채우지 않음). 창을 닫으면 서버의 `du`도 바로 끝납니다(연결을 끊거나 창을 닫으면 stdin이 닫혀 서버 쪽 스크립트가 `du`를 죽임). 연결이 끊기면 제목에 오류가 나오고 패널의 세션은 죽은 것으로 표시하지 않습니다. 창 안에서 Enter는 서버에서 그 폴더를 다시 세며 들어가고, F4·`o`는 원격 패널을 그 항목으로 이동하며, F8은 원격 패널의 Shift+F8과 같은 빨간 두 버튼 영구 삭제 확인(서버에는 휴지통이 없고, Enter만 누르면 취소)을 거친 뒤 다시 셉니다. 심볼릭 링크 폴더를 열어도 링크를 따라가서 셉니다. 압축 파일 안과 휴지통 보기에서는 안내만 나옵니다. 단축키는 `[keys.bind]`의 `disk_usage`로 바꿉니다. 로컬 폴더의 계산은 속성 창과 합쳐 동시에 4개까지이며 넘으면 자리가 날 때까지 기다립니다. 계산 하나는 스레드 여러 개를 쓰고, 응답 없는 마운트에서 멈춘 계산은 hdir를 끝낼 때까지 자리를 차지합니다.

빠른 보기(Ctrl+Q / Alt+Q, F9 메뉴): 클래식 화면에서 반대편(활성이 아닌) 패널 자리에 활성 패널 커서 항목의 미리보기를 보여 줍니다. 파일은 앞부분 텍스트, 폴더는 파일·폴더 개수와 전체 크기, 압축 파일 안의 파일은 꺼내 본 앞부분, 원격 패널은 ssh로 읽은 앞부분입니다. 커서를 움직이면 잠시 멈춘 뒤 작업 스레드에서 다시 읽고 따라가며 화면은 멈추지 않습니다(개발 모드 미리보기와 같은 크기 제한). Tab이나 ←/→로 활성 패널을 바꿔도 빠른 보기는 켜진 채로 반대편이 미리보기로 바뀌고, F3은 그대로 전체 화면 뷰어를 엽니다. 다시 Ctrl+Q를 누르면 가려졌던 패널이 폴더·커서·선택 그대로 돌아옵니다. Esc는 빠른 보기를 끄지 않습니다. 켠 상태는 이번 실행에서만 유지되고 설정에 저장하지 않으며, 개발 모드(Ctrl+T)로 바꾸면 꺼집니다(개발 모드는 이미 미리보기를 보여 주므로 거기서 누르면 안내만 나옵니다). 창 너비가 60칸보다 좁으면 평소 화면으로 돌아가고 미리보기도 읽지 않습니다(`f`로 여는 전체 화면은 좁아도 됩니다). 미리보기 스크롤은 아직 없습니다. 키는 `[keys.bind]`의 `quick_view`로 바꿀 수 있습니다. 기본 키는 Ctrl+Q / Alt+Q이며, 이미 설정에서 Ctrl+Q를 종료(`quit`) 등에 연결했다면 그 설정이 우선해 종료로 남고(경고 표시) 빠른 보기는 Alt+Q로 씁니다. VS Code 통합 터미널은 Ctrl+Q를 가로채므로 거기서는 Alt+Q를 쓰세요. 빠른 보기가 켜져 있는 동안 가려진 쪽의 경로 줄에는 `빠른 보기: 파일 이름`이 나오고, 활성 패널이 폴더를 읽는 중이면 `읽는 중…`, 휴지통 보기에서는 안내 문구가 나옵니다(휴지통에서도 끌 수 있으며, `[keys.bind]`의 `quick_view`를 바꾸면 휴지통도 그 키를 따르고 `[keys.trash]`의 `quick_view`가 있으면 그것이 우선). 압축 파일 안의 파일은 미리보기에 필요한 앞부분(64 KiB)만 꺼내며, 커서를 옮기면 읽던 작업을 중단합니다. 느린 디스크·네트워크 마운트에서 읽기가 멈춰 있어도 커서를 옮기면 새 위치의 미리보기가 따로 시작됩니다(동시에 3개, 미리 읽기 1개 별도). 로컬 읽기가 10초(원격·압축 파일 안은 ssh 타임아웃 뒤인 40초) 넘게 멈추면 그 읽기는 포기하고 슬롯을 비워 다음 읽기를 시작합니다. 포기한 읽기도 3개까지만 두어 스레드는 최대 6개(미리 읽기 2개 별도)이고, 모두 찬 동안에는 "이전 미리보기 읽기가 끝나지 않아 기다리는 중"을 보여 주다가 하나라도 끝나면 이어서 읽습니다. 미리 읽기가 멈춘 파일은 그 읽기가 끝날 때까지 다시 미리 읽지 않습니다. 그림 파일(PNG, JPEG, GIF, WebP, BMP. 이름이 아니라 앞부분의 바이트로 알아봄)은 `PNG · 1920×1080 · 1.2M` 한 줄과 그 아래 반칸 문자(`▀`·`▄`, 한 칸에 점 두 개)로 그린 그림으로 보여 줍니다. 비율을 지키고 원래 크기보다 키우지 않으며 가운데에 놓습니다. JPEG의 방향(EXIF)을 적용하고 GIF는 첫 장면만, 투명한 곳(불투명도 절반 미만)은 미리보기 바탕색이 보입니다. 색이 있는 터미널이면 tmux·ssh 안에서도, `hdir-gui`에서도 되며 24비트 색이 없으면 256색으로 그립니다. 미리보기 안쪽이 8칸보다 좁거나 3줄보다 낮으면 글자 줄만 나옵니다. 그림은 작업 스레드에서 한 번에 하나씩 읽고, 파일이 64 MiB를 넘거나 67,108,864 픽셀(8192×8192, 한 변 32768)·메모리 256 MiB를 넘으면 `그림이 너무 커서 보여 주지 않음`, 깨진 파일은 `읽을 수 없는 그림`을 보여 줍니다. Linux에서는 그림을 푸는 데 남은 메모리의 절반 넘게 필요할 수 있으면 풀지 않고 `남은 메모리가 적어 그림을 보여 주지 않음`을 보여 줍니다. 원격 패널과 압축 파일 안의 그림은 앞부분만 읽으므로 그리지 않고 지금처럼 글자 줄만 나오며, HEIC·SVG는 지원하지 않고 움직이는 그림은 움직이지 않습니다. F3 뷰어에서는 그림 정보 한 줄 아래에 큰 그림이 나옵니다. 실제 화소를 보여 줄 수 있는 터미널(iTerm2·WezTerm은 iTerm2 방식, kitty·Ghostty는 Kitty 방식)에서는 반칸 문자 그림 위에 같은 자리로 진짜 그림(긴 변 최대 1280px)을 겹칩니다. 창이나 메뉴가 그 자리를 가리면 진짜 그림은 치워지고 뒤의 칸이 그대로 보입니다. 터미널에 묻지 않고 환경 변수로만 정합니다(`KITTY_WINDOW_ID`, `TERM`, `TERM_PROGRAM`, `GHOSTTY_RESOURCES_DIR`, `LC_TERMINAL`. `LC_TERMINAL=iTerm2`는 ssh를 넘어갑니다. `TERM=xterm-kitty`·`xterm-ghostty`가 가장 먼저이고, 다음은 `TERM_PROGRAM`이며, 나머지 값은 `TERM_PROGRAM`이 비어 있을 때만 봅니다). 커서가 같은 그림에 약 0.15초 머문 뒤에 진짜 그림을 올리며, ssh 접속(`SSH_TTY`·`SSH_CONNECTION`)에서는 한 번에 256 KiB 미만만 보내도록 더 줄이고(320px까지) 그래도 크면 반칸 문자만 씁니다. 터미널은 진짜 그림을 반칸 문자가 차지한 칸 전체에 늘려 그리므로 작은 미리보기에서는 최대 반 줄 정도 늘어나 보일 수 있고, `hdir-gui`는 작은 그림을 키우지 않습니다. tmux·screen·zellij 안, Windows(hdir은 Sixel을 쓰지 않습니다), hdir의 셸 패널 안에서는 반칸 문자만 씁니다. `hdir-gui`는 터미널 방식을 쓰지 않고 진짜 그림을 창에 직접 그립니다. 그림의 모양은 터미널이 알려 주는 칸 크기에 맞춥니다(모르면 1:2). `mask_env`가 켜져 있으면 비밀 `.env` 이름의 그림은 풀지 않습니다. 맞는 `[[preview]]` 규칙이 있으면 그 명령이 먼저이고, `image_preview = false`면 그림을 그리지 않습니다.

<a id="full-preview"></a>
미리보기 전체 화면(`f`): 미리보기(빠른 보기, 개발 모드 미리보기, 정보 열의 미리보기)가 있을 때 파일 패널에서 `f`를 누르면 미리보기가 화면 전체를 씁니다. 창이 좁거나 한 패널이라 빠른 보기가 켜져 있지만 보이지 않을 때도 됩니다. 제목은 `미리보기: 파일 이름 (3/27)`처럼 이름과 목록에서의 위치를 보여 주고, 아래 테두리에는 상태 메시지(없으면 돌아가는 키)가 나옵니다. 다시 `f`나 Esc를 누르면 원래 화면으로 돌아갑니다. 전체 화면에서도 커서 이동 키(↑ ↓ PgUp PgDn Home End, vim 프리셋의 `j` `k` `g` `G`)와 마우스 휠로 커서를 옮기면 미리보기가 따라가고, F3 뷰어(닫으면 다시 전체 화면), 도움말, `\` 메뉴, 명령 팔레트, 설정 다시 읽기가 됩니다. 그 밖의 명령(삭제, 선택, 이름 변경, 복사, 열기, Tab 등. 메뉴·팔레트에서 고른 것 포함)은 목록이 안 보이는 채로 실행되지 않도록 먼저 원래 화면으로 돌아간 뒤 평소대로 실행됩니다. Ctrl+Q는 빠른 보기와 전체 화면을 함께 끕니다. 창이 좁아져 정보 열이 사라지는 것처럼 미리보기가 없어지면 원래 화면으로 돌아갑니다. 상태는 이번 실행에서만 유지됩니다. 키는 `[keys.bind]`의 `preview_full`로 바꿀 수 있고, `f`를 다른 동작에 연결해 두었으면 그 설정이 우선합니다. 메뉴에서는 `\` `z` `f`입니다.

**Full-screen preview** (`f`): while there is a preview (Quick View, the Dev preview or the one in the info column), `f` in a file panel gives it the whole screen, also when Quick View is on but hidden because the window is narrow or shows one panel. The title names the entry and its place in the list (`Preview: name (3/27)`), and the bottom edge shows the status message, or the keys that go back. `f` again or Esc returns. The movement keys (`j` `k` `g` `G` too in the vim preset) and the mouse wheel move the cursor and the preview follows; F3 (closing the viewer comes back), help, the `\` menu, the command palette and a settings reload keep the full view. Any other command, also one chosen in the menu or the palette, first goes back to the normal screen, so nothing acts on a list you cannot see. Ctrl+Q turns Quick View and the full view off. The key is `preview_full` in `[keys.bind]`; a key you bound to `f` wins. In the menu it is `\` `z` `f`.

로컬 파일의 미리보기는 경로·크기·수정 시각이 같으면 기억해 두었다가(최대 64개·약 16 MiB, 크기·시각은 목록을 읽을 때의 값이라 목록을 다시 읽기 전에 밖에서 바뀐 파일은 예전 내용이 보일 수 있음) 같은 파일로 돌아오면 바로 보여 주고, 커서가 잠시(약 0.15초) 멈추면 바로 아래·위 파일을 미리 읽어 둡니다(로컬 일반 파일만).

### 다운로드 정리

리더 키 `\ x j` 또는 명령 팔레트 `다운로드 정리`로 다운로드 폴더를, 팔레트 `이 폴더 정리`로 활성 로컬 패널의 폴더를 살펴봅니다(원격·압축 패널은 안 됨). 폴더 바로 아래 항목만 보고 심볼릭 링크는 따라가지 않으며, 검사는 작업 스레드에서 합니다(Esc로 취소).

- 묶음: 미완료 다운로드(하루 넘게 변화 없음), 중복 파일(남길 파일을 함께 보여 주며 선택할 수 없음), 압축을 이미 푼 파일(이름·크기만 비교), 설치 파일, 90일 넘은 파일. 한 항목은 한 묶음에만 나옵니다.
- **아무것도 자동으로 지우거나 미리 선택하지 않습니다.** Space 선택, `a`(Ctrl+A) 커서가 있는 묶음 선택/해제, Enter 패널에서 그 항목으로(창 닫음), F8·Delete 선택 항목을 휴지통으로, Shift+F8·Shift+Delete 선택 항목을 영구 삭제(빨간 확인 창, 처음에는 `취소`; 지우기 직전에 항목마다 다시 검사), Ctrl+Z 되돌리기(macOS는 Finder 휴지통을 열어 주며 `되돌려 놓기`로 복원), Esc 검사 중지 또는 닫기. 휴지통으로 옮기는 중에 닫아도 옮기기는 계속되고 상태 줄이 알립니다. 취소는 작업 창이나 작업 목록의 `x`·Del입니다(패널의 Esc로는 취소되지 않음).
- 휴지통으로 옮기기 직전에 항목마다 다시 검사합니다. 그 뒤에 바뀌었거나 남길 파일이 없어진 것 등은 건드리지 않고 이유를 알려 줍니다. 휴지통을 쓸 수 없으면 실패로 알리며 스스로 영구 삭제로 바꾸지 않습니다. 휴지통이 없어서 남은 항목은 영구 삭제할지 묻습니다(위의 "휴지통이 없을 때").
- `[클라우드]` 표시는 내용이 클라우드에만 있는 파일입니다. 지우면 클라우드 사본도 삭제되고 이 컴퓨터의 공간은 거의 늘지 않습니다(확인 창에 개수를 알립니다).

Clean up Downloads: leader `\ x j` or the palette entry `Clean up Downloads`; the palette entry `Clean up this folder` looks at the active panel's folder (local panels only). Only direct children are looked at, links are not followed, and the scan runs on a worker (Esc cancels).

- Groups: unfinished downloads (unchanged for a day), duplicates (the kept file is shown and cannot be selected), archives already extracted (names and sizes compared only), installers, files older than 90 days. An item is in one group only.
- **Nothing is deleted or preselected by itself.** Space selects, `a` (Ctrl+A) selects or clears the group under the cursor, Enter goes to the item in the panel (and leaves), F8 or Delete moves the selection to the trash, Shift+F8 or Shift+Delete deletes it for good (the red question, `Cancel` selected; each item is checked again right before it goes), Ctrl+Z undoes (on macOS it opens the Finder trash; restore with Put Back), Esc stops the scan or closes. Closing while items are being moved to the trash leaves the move running, and the status line says so; cancel it with `x` or Del in the job window or the job list (the panel's Esc does not).
- Each item is checked again right before it goes to the trash; one that changed since the scan, or whose kept copy is gone, is left alone and said so. A trash that fails is reported; hdir never deletes for good on its own. Where there is no trash it asks (see "No trash there").
- `[cloud]` marks a file whose content is only in the cloud: deleting it deletes the cloud copy too and frees little space here (the question says how many).

### 용량 알림

다운로드 폴더나 휴지통이 커지거나 디스크가 차면 창으로 알립니다. 저절로 지우는 것은 없습니다.

| 무엇 | 알리는 때 (기본) | `[space_notice]`의 키 |
|---|---|---|
| 다운로드 폴더 | 10GB 이상 | `downloads`, `downloads_gb` |
| 휴지통 | 10GB 이상 | `trash`, `trash_gb` |
| 홈 폴더가 있는 디스크 | 남은 용량이 10% 미만이고 100GB 미만 | `disk`, `disk_free_percent` |

알릴지와 기준은 설정 창(`\ z o`)의 **용량 알림**에서 바꿉니다. 새로 켜거나 기준을 더 엄하게 바꾸면 바로 다시 잽니다.

| 단추 | 하는 일 |
|---|---|
| 다운로드 정리(`d`) | [다운로드 정리](#다운로드-정리)를 엽니다. |
| 휴지통 열기(`t`) | 휴지통 보기를 엽니다(macOS는 Finder의 휴지통). |
| 나중에(`l`, Esc) | 7일 뒤에 다시 알립니다. 처음에 골라져 있습니다. |
| 다시 알리지 않기(`n`) | 지금 알린 항목만 설정에서 끕니다. |

- 하루에 한 번 뒤에서 잽니다. 새 버전 알림처럼 2초 동안 키나 마우스를 쓰지 않았고 다른 창·입력·작업이 없을 때만 뜨며, hdir을 여러 개 켜 두었으면 그중 하나에서만 뜹니다(캐시 폴더에 쓸 수 없으면 켤 때마다, hdir마다 알립니다).
- 재는 데 2분이 넘으면 거기까지 잰 크기를 `이상`으로 보여 줍니다. 네트워크에 있는 폴더와 내려받지 않은 클라우드 파일은 재지 않습니다.
- **macOS의 다운로드**: 프로그램이 다운로드 폴더를 처음 읽을 때 macOS가 허용할지 묻습니다. 켜자마자 그 창이 뜨지 않게, hdir에서 다운로드 폴더나 다운로드 정리를 한 번 연 뒤부터 잽니다(터미널마다 따로).
- **macOS의 휴지통**: 터미널(또는 hdir.app)에 시스템 설정 > 개인정보 보호 및 보안 > 전체 디스크 접근을 허용한 때만 잴 수 있습니다. 아니면 휴지통은 알리지 않습니다.

### Space notices

hdir tells you in a window when the Downloads folder or the trash reaches 10 GB, or when less than 10% (and less than 100 GB) of the disk with your home folder is free. Nothing is deleted by itself. Whether it tells, and from when on, is set in the settings window (`\ z o`, **Space notices**) or in `[space_notice]`: `downloads`, `downloads_gb`, `trash`, `trash_gb`, `disk`, `disk_free_percent`.

It looks once a day in the background, and one of the running hdir tells it (where the cache folder cannot be written, each start does). "Later" (Esc) is 7 days; "Never again" turns off what was told. On macOS, Downloads is counted only after you opened it in hdir, because macOS asks you before a program may read it, and the trash only with Full Disk Access for the terminal (or hdir.app). Folders on the network are not counted.

### Windows 서버의 모니터

`sh`가 없는 Windows 서버의 패널에서 Alt+M(또는 `\ x m`)을 누르면 그 서버의 Windows PowerShell(5.1, Windows 10과 Server 2016부터 들어 있음)에 값을 물어 **개요**(CPU 합계와 코어별, 메모리, 페이지 파일, 디스크, 네트워크 속도, 가동 시간), **프로세스**(CPU와 메모리), **포트**, **연결**, **네트워크**(어댑터, 주소, 게이트웨이, DNS), **시스템**(Windows 버전, CPU, 메모리, 디스크, 실행 환경) 탭을 보여 줍니다. SSH의 기본 셸이 cmd든 PowerShell이든 됩니다.

- 서버에 설치하거나 파일을 쓰거나 설정을 바꾸는 것이 없습니다. `d`(F8)로 고른 프로세스를 끝내는 것 말고는 읽기만 합니다.
- **프로세스 종료는 강제 종료입니다.** ssh 접속에서는 프로그램에 닫아 달라고 부탁할 수 없어, 저장하지 않은 내용은 사라집니다. 묻는 창에도 그렇게 나오고 기본 선택은 취소입니다. 끝내기 직전에 번호, 이름, 시작한 시각이 목록에서 본 것과 같은지 다시 봅니다. Windows가 돌아가는 데 필요한 프로세스(`csrss`, `lsass`, `svchost` 등과 Windows가 그렇다고 답한 것), 이 접속이 쓰는 프로세스(`sshd`, `sftp-server` 등. 무엇인지 알 수 없으면 아무것도 끝내지 않습니다), 이 로그인으로 다룰 수 없는 프로세스는 거절합니다.
- 창이 열려 있는 동안 서버에 PowerShell 하나가 떠서 2초마다 답하고, 창을 닫거나 접속이 끊기면 끝납니다. 편집기 등이 화면을 가려 1분쯤 읽지 않아도 끝나고, 돌아오면 다시 시작합니다. 오래 열어 두면 약 13분마다 새 PowerShell이 이어받고, 어떤 경우에도 하나가 15분 넘게 남지 않습니다. 첫 값까지 몇 초 걸립니다(처음 부를 때 Windows가 성능 카운터의 이름을 읽습니다).
- 포트, 연결, 네트워크, 시스템 탭은 탭에 들어갈 때와 `r`에서만 묻고, 그때마다 PowerShell 하나가 답하고 끝납니다. 네트워크 탭과 시스템 탭은 답이 오기 전에 탭을 떠나도 서버의 PowerShell이 끝납니다.
- 안 되는 것: 프로세스의 사용자 이름, 작업 폴더로 가기(다른 서버도 같습니다).
- 관리자가 아닌 로그인이라 읽지 못한 값은 `-`나 `알 수 없음`으로 적고 나머지를 보여 줍니다. 터널(isatap 등)과 MAC 주소가 없는 네트워크(VPN 등)는 속도를 세지 않습니다(네트워크 탭에는 나옵니다).
- 네트워크 탭의 게이트웨이는 바깥으로 나가는 어댑터에 적힌 첫 번째 것입니다. 한 어댑터에 둘이면 지금 쓰는 것과 다를 수 있습니다.
- 서버의 보안 정책(AppLocker, WDAC)이 PowerShell을 제한된 언어 모드로 묶어 두면 쓸 수 없고, 그렇다고 알립니다.

**The monitor of a Windows server.** On the panel of a Windows server without `sh`, Alt+M (or `\ x m`) asks the server's Windows PowerShell (5.1, part of Windows since 10 and Server 2016) and shows the **overview** (CPU in all and per core, memory, page file, disks, network rates, uptime), **processes** (CPU and memory), **ports**, **connections**, **network** (adapters, addresses, gateway, DNS) and **system** (Windows version, CPU, memory, disks, runtime) tabs. The SSH shell may be cmd or PowerShell. Nothing is installed, written or changed there, and apart from ending the process you choose with `d` (F8) it only reads. **Ending a process there is a forced end**: over ssh a program cannot be asked to close, so what it has not saved is lost. The question says so and Cancel is the default. Right before it, the number, the name and the start time must still be those of the list. Processes that Windows needs (`csrss`, `lsass`, `svchost` and others, and any that Windows says so of), those this connection uses (`sshd`, `sftp-server` and others; where they cannot be told, nothing is ended) and those this login may not touch are refused. One PowerShell stays on the server while the window is open, answers every two seconds and ends when the window closes or the connection drops; it also ends when nothing reads it for a minute (an editor covers the screen) and starts again when you are back. In a window that stays open a new one takes over about every 13 minutes; none lives longer than 15. The first numbers take a few seconds (Windows loads the names of its counters). The ports, connections, network and system tabs ask only when you enter them and on `r`; each time one PowerShell answers and ends. That of the network and system tabs also ends when you leave the tab before it has answered. Not there: the user of a process, and going to its folder (as on every server). What a login without administrator rights may not read is named, and the rest shows. The rates leave out a tunnel (isatap and the like) and a network without a MAC address (a VPN); the network tab lists them. The gateway shown there is the first one of the adapter that leads outside; where an adapter has two, the one in use may be the other. Where a policy of the server (AppLocker, WDAC) limits PowerShell to its constrained language, the monitor does not work and says so.

### 외부 시스템 모니터 (btop)

시스템 모니터 실행(리더 키 `\ x b`, 명령 팔레트 `시스템 모니터 (btop)`): hdir를 잠시 멈추고(F4 편집과 같습니다) 터미널에서 btop을 실행하며, 끝나면 그대로 hdir로 돌아옵니다. 기본 키는 없습니다(`[keys.bind]`의 `system_monitor`로 정하세요. 쓸 만한 Alt 키는 터미널마다 다르게 먹혀서 정하지 않았습니다). 끝난 뒤 "아무 키나 누르세요" 프롬프트는 없습니다.

- **로컬 패널**: `btop`이 없으면 `htop`, 그것도 없으면 `top`을 찾아 `PATH`에서 처음 찾은 것을 실행합니다. 셋 다 없으면 설치하라는 안내만 상태줄에 나옵니다. 활성 패널 폴더에서 시작합니다.
- **서버(ssh) 패널**: 지금 보고 있는 서버에서 돌립니다. 이미 열려 있는 ControlMaster 연결로 `ssh -t`를 써서 서버의 `command -v btop >/dev/null 2>&1 && exec 'btop' || command -v htop >/dev/null 2>&1 && exec 'htop' || exec 'top'`을 실행하므로 비밀번호를 다시 묻지 않습니다. 연결이 끊긴 패널에서는 실행하지 않고 끊김을 알립니다.
- **Windows**: 로컬에서는 `btop`(btop4win)만 찾습니다. `htop`·`top`은 Windows에 없으므로 시도하지 않고, `btop`이 없으면 상태줄에 알린 뒤 내장 시스템 모니터 창(Alt+M)을 엽니다. 서버 패널(리눅스)에서는 위와 같이 서버의 btop을 돌립니다.
- 압축 파일 안과 휴지통 보기에서는 실행하지 않고 안내합니다. 찾은 파일 목록 패널은 그 검색 폴더에서 실행합니다.
- **설정** (`config.toml`): 문자열 하나 또는 배열로 우선순위를 정합니다. 앞에 둔 것부터 찾고 인자를 줄 수 있습니다(셸 규칙으로 나눔: `'a b'`, `\ `).
  ```toml
  [monitor]
  command = ["btop --utf-force", "htop"]   # 로컬 패널 (기본: btop, htop, top; Windows는 btop)
  remote_command = "htop"                    # 서버 패널 (기본: btop, htop, top)
  ```
  서버 쪽 단어는 모두 작은따옴표로 감싸 서버 셸에 넘기며, 마지막 항목은 있는지 확인하지 않고 바로 실행합니다. 잘못된 항목은 경고하고 무시합니다.

External system monitor (leader `\ x b`, command palette `System monitor (btop)`): hdir suspends (as F4 edit does), runs btop on the terminal, and comes back when it quits. No default key (bind `system_monitor` under `[keys.bind]`; Alt letters behave differently from terminal to terminal, so none was claimed). There is no "press a key" prompt afterwards.

- **Local panel**: runs the first of `btop`, `htop`, `top` found on `PATH`, from the active panel's folder. If none is installed the status line says so.
- **Server (ssh) panel**: runs on the server you are browsing, over the already open ControlMaster connection with `ssh -t` (no new password prompt), with `command -v btop >/dev/null 2>&1 && exec 'btop' || command -v htop >/dev/null 2>&1 && exec 'htop' || exec 'top'`. A disconnected panel refuses and says so.
- **Windows**: locally only `btop` (btop4win) is looked for; `htop` and `top` do not exist there so they are not tried. Without btop the status line says so and the built-in monitor pane (Alt+M) opens instead. A server panel (Linux) works as above.
- Refused inside an archive and in the trash view. A found-files list panel runs from the folder that was searched.
- **Config** (`config.toml`): a string or an array in order of preference, each entry may carry arguments (split with shell rules: `'a b'`, `\ `). `command` is for the local panel (default `btop`, `htop`, `top`; on Windows `btop`), `remote_command` for server panels (default `btop`, `htop`, `top`). Every word sent to the server is single-quoted for its shell, and the last entry is run without checking that it exists. Bad entries are warned about and ignored.

### 도구 창 (Git·예약 작업·Docker·서비스·패키지·디스크 사용량·실패 기록·작업 저널·설정)

이 창들은 시스템 모니터(Alt+M)처럼 반대편(활성이 아닌) 패널 자리에 열립니다. 옆의 파일 패널을 그대로 쓸 수 있습니다. 반대편 자리에는 하나만 서므로, 다른 도구 창·로그 따라가기·셸 패널을 열면 바뀝니다. Docker·서비스의 로그는 그 창 안에 열립니다.

- **파일과 오가기**: 열면 창이 키를 받습니다. Tab이나 파일 쪽을 향한 ←/→가 파일 패널로, 파일 패널의 Tab이나 창 쪽을 향한 ←/→가 다시 창으로 옮깁니다(로그 안에서 ←/→는 옆으로 넘기기라 Tab만). 키가 파일에 있으면 창의 테두리가 흐려지고 아래 줄에 돌아가는 키가 나옵니다. 파일 패널에서 `q`는 창을 먼저 닫습니다.
- **여는 키를 다시 누르면**: 창에서는 닫고, 파일 패널에서는 그 창으로 갑니다. 파일 패널이 그동안 다른 서버로, 또는 (Git·디스크 사용량은) 창이 보여 주는 폴더 밖으로 옮겨 갔으면 지금 있는 곳의 것으로 새로 엽니다.
- **`o`로 간 파일**(Git, 디스크 사용량)은 옆의 파일 패널에 보이고 키도 그리로 갑니다. 창은 그대로 있습니다(패널을 덮는 전체 화면·가운데 창이었으면 닫힙니다). 옆에서 한 복사·이동·삭제가 끝나면 Git과 디스크 사용량이 다시 읽습니다.

- **크기**: `f` 키 하나로 반쪽과 전체 화면을 바꾸며(F3, `+`, `\` 메뉴에는 크기 항목이 없음), 창마다 hdir가 떠 있는 동안 기억합니다(저장하지 않음). 80칸보다 좁거나 20줄보다 낮으면 모두 전체 화면이고 `f`는 아무것도 바꾸지 않습니다. 한 패널만 쓸 때(`\ z p`)는 그 위의 가운데 창(화면의 90%, 최대 160×48칸)입니다. 전체 화면과 가운데 창은 닫을 때까지 모든 키를 받습니다.
- **공통 키**: 모든 도구 창, 시스템 모니터, 로그 따라가기에서 같은 글자는 같은 일을 합니다. `f` 전체 화면, `q` 닫기, `Esc` 한 단계 뒤로, `?`·F1 도움말, `r` 새로고침, `/` 거르기(로그에서는 찾기, 줄 거르기는 `&`), `d`(F8·Delete) 삭제·종료(늘 묻습니다), `t`·Space 켜고 끄기(시작/중지), `R` 재시작, `o` 패널에서 보기, `y` 복사, `< > =` 정렬, `[` `]` 탭. 전체 표는 [docs/keys.md](docs/keys.md)에 있습니다.
- **거르기**: Docker, 서비스, 패키지, 모니터의 프로세스·포트·연결·네트워크, Git 목록, 실패 기록, 작업 저널은 `/`로만 거르기를 시작합니다. 모니터, Docker, 서비스에서는 쓰지 않는 글자를 누르면 상태줄에 알립니다.
- **Esc 안내**: 창 안으로 들어간 화면(로그, diff, Git의 목록, 디스크 사용량의 하위 폴더)에서는 아래 줄에 `Esc 위로`, 맨 위에서는 `Esc 닫기`가 나옵니다.
- **터미널을 쓰는 일**: 도구 창에서 필터·입력 칸을 치거나 확인 질문에 답하는 동안에는 편집기·실행·sudoedit·ssh 로그인이 터미널을 가져가지 않고, 끝난 뒤에 실행합니다. (커밋 폼에서 직접 부른 편집기는 바로 뜹니다.)
- **Esc**: 필터가 있으면 지우고, 없으면 안으로 들어간 화면(Docker·서비스의 로그, 컨테이너 자세히, Git의 목록, 디스크 사용량의 하위 폴더, 실패 기록·작업 저널 한 건의 내용, 패키지의 자세히)에서 나오고, 전체 화면이면 반대편 패널 자리로 돌아가고, 그다음 창을 닫습니다(`q`는 바로 닫음). 예약 작업의 입력 창은 Esc가 입력 창만 닫습니다.
- **작업 목록**: 도구 창에서도 `\ w`와 Alt+J가 작업 목록(숨긴 작업 창이 있으면 그 창)을 도구 창 위에 엽니다. 닫으면 도구 창으로 돌아옵니다. 필터를 입력하는 동안에는 Alt+J만 되고, 예약 작업의 입력 창에서는 둘 다 안 됩니다.
- **질문·작업 창**: 덮어쓰기 질문과 작업 창은 도구 창 위에 뜹니다. 필터나 입력 칸에 글자를 치는 동안에는 뜨지 않습니다. 질문이 쓰지 않는 키는 아래 창으로 넘어가지 않습니다.

### Tool windows

Tool windows (Git, scheduled jobs, Docker, services, packages, disk usage, failure log, journal, settings) open in the place of the other (inactive) panel, as the system monitor (Alt+M) does, and the files beside them stay in use. One thing has that place: opening another tool window, a followed log or the panel shell replaces it. The Docker and services logs open inside their window.

- **Between the window and the files**: a window has the keys when it opens. Tab, or the arrow towards the files, goes to the file panel; there Tab, or the arrow towards the window, goes back (inside a log the arrows scroll sideways, so only Tab). While the files have the keys the frame of the window is dim and its bottom line names the way back. `q` on the files closes the window first.
- **The key that opens it**, pressed again, closes it from the window and goes to it from the files. If the files have gone to another server meanwhile, or (Git, disk usage) out of the folder the window shows, it opens anew for where they are.
- **`o`** (Git, disk usage) shows the file in the panel beside it, with the keys; the window stays (one that covers the panels, in full screen or centred, closes). When a copy, move or delete done beside them ends, Git and disk usage read again.

- **Common keys**: a letter does the same in every tool window, the system monitor and a followed log. `f` full screen, `q` close, `Esc` one step back, `?` or F1 help, `r` refresh, `/` filter (in a log: search; `&` filters its lines), `d` (F8, Delete) delete or end (it always asks), `t` or Space on and off (start/stop), `R` restart, `o` show in the panel, `y` copy, `< > =` sort, `[` `]` tabs. The whole table is in [docs/keys.md](docs/keys.md) (Korean).
- **Filtering** starts with `/`, and only with it, in Docker, services, packages, the monitor's processes, ports, connections and network, the Git lists, the failure log and the journal. In the monitor, Docker and services a letter without a use says so on the status line.
- **Esc hint**: in a view inside a window (logs, a diff, a Git list, a folder gone into in disk usage) the bottom line says `Esc up`; at the top it says `Esc close`.
- **The terminal**: while you type a filter or in an input field, or answer a confirm question in a tool window, no editor, program, sudoedit or ssh login takes the terminal; it runs afterwards. (The editor the commit form itself asks for starts at once.)
- **Size**: `f`, and no other key, switches between half and full screen (F3, `+` and the `\` menu have no part in it), and each window remembers it while hdir runs (not saved). Under 80 columns or 20 rows all are full screen and `f` changes nothing. With one panel shown (`\ z p`) it is a centred window over that (90% of the screen, at most 160×48). Full screen and the centred window take every key until closed.
- **Esc**: clears the filter; else leaves the inner view (Docker or services logs, the details of a container, a Git list, a folder gone into in disk usage, one entry of the failure log or the journal, the details of a package); else goes from full screen back beside the files; else closes the window (`q` closes it at once). In the scheduled job form, Esc closes the form.
- **Jobs**: `\ w` and Alt+J open the job list (or a hidden job window) over a tool window, and closing it returns there. While a filter is typed only Alt+J does; in the scheduled job form neither does.
- **Questions and the job window** open over a tool window, but not while you type a filter or in an input field. A key the question has no use for does not reach the window under it.

### Docker 컨테이너 창

Docker 창(리더 키 `\ x k`, 명령 팔레트 `Docker 컨테이너`, `[keys.bind]`의 `docker`로 키를 정할 수 있고 기본 키는 없음): 도구 창에 컨테이너 목록을 보여 줍니다. 활성 패널이 서버(ssh) 패널이면 그 서버의 docker를, 아니면 이 컴퓨터의 것을 씁니다. 3초마다 작업 스레드에서 `docker ps -a --no-trunc --format '{{json .}}'`를 실행해 갱신하므로 화면은 멈추지 않습니다.

- **스택별로 묶기**: compose 프로젝트(`docker compose`, Portainer 스택, podman-compose)나 swarm 스택에 속한 컨테이너는 스택 이름 줄 아래에 모입니다. 스택 줄에는 실행 중인 수와 목록에 나온 수(`실행 3/4`, 거르는 동안에는 걸린 것만)가 나오고, 모두 실행 중이면 실행 파일 색, 일부만이면 심볼릭 링크 색, 모두 멈췄으면 숨김 파일 색, `unhealthy`나 재시작을 되풀이하는 것이 있으면 오류 색입니다. 스택은 이름 순이고 스택이 없는 컨테이너는 맨 아래입니다. 스택 줄에서 Enter는 접기·펴기이고(거르는 동안에는 모두 펴짐, 창을 닫으면 잊음), `s`는 묶지 않은 한 목록과 오갑니다(이것은 hdir가 떠 있는 동안 기억). `docker ps`가 주는 라벨로 알아내므로 명령이 늘지 않습니다. 시작·중지·삭제는 컨테이너 하나에만 합니다(스택 전체는 아직 없음).
- 줄마다 ID(12자, 100칸부터), 이름, 이미지와 포트(60칸부터), 상태가 나옵니다. 실행 중은 테마의 실행 파일 색, 일시정지·재시작 중은 심볼릭 링크 색, 멈춘 것은 숨김 파일 색, `unhealthy`는 오류 색입니다. 기본 정렬은 실행 중인 것이 위입니다.
- 키: ↑↓·PageUp/PageDown·Home·End 이동, `/`는 이름·이미지·ID·포트·상태·스택 필터(Enter 확정, Esc 지움), `< > =` 정렬 기준(상태·이름·이미지·생성)과 방향(묶었을 때는 스택 안에서), `r` 새로고침, `f` 전체 화면 전환, Esc는 필터 지우기 다음 닫기.
- **Enter 로그**: `docker logs -f --tail 500`을 같은 창 안에 창 전체 폭으로 열고 `docker logs -f`처럼 따라갑니다(서버는 ssh로). 위로 스크롤하면 멈추고 `G`나 End로 다시 따라갑니다(Space는 멈춤/재개). `f`는 목록과 같이 창 크기를 바꾸므로 로그 필터는 `&`(less처럼)이며 `\ f` 메뉴나 Ctrl+F로도 엽니다. `/`는 검색, `n`은 다음 결과, `J`는 JSON 줄입니다. 로그는 모든 키를 받으며 패널이나 목록으로 넘어가는 키는 없습니다. `\ w`와 Alt+J는 로그 위에 작업 목록을 열고, 질문과 작업 창은 검색·필터를 치는 중이 아니면 로그 위에 뜹니다. Esc는 검색·필터를 먼저 지우고, 그다음 로그를 닫아 목록(커서와 거르기 그대로)으로 돌아옵니다(`q`와 F10은 바로 목록으로). 컨테이너가 멈추는 등 로그가 끝나면 아래 줄이 알려 주며, Enter로 다시 따라가거나 Esc로 목록으로 갑니다. 로그·창·hdir을 닫으면 `docker logs -f`도 끝납니다(서버의 것도).
- **`t`(또는 Space) 시작/중지 · `R` 재시작**(F2 시작, F4 중지, F5 재시작도 됩니다): 먼저 확인을 묻고(중지·재시작은 빨간 두 버튼이고 Enter만 누르면 취소) 작업 스레드에서 실행한 뒤 결과를 상태줄에 보이고 목록을 다시 읽습니다.
- **F3·`i` 자세히**(vim 프리셋의 `v`도): `docker inspect` 결과를 창 안에 엽니다(서버는 ssh로, 읽는 동안 "읽는 중…"). 위에는 ID·이름·이미지·명령·라벨·마운트·포트 요약, 아래 `Full details:`에는 전체를 docker가 준 키 순서 그대로 접고 펼 수 있는 트리로 보여 줍니다. 문자열은 따옴표로 둘러 `"true"`와 `true`가 구별됩니다. 답이 2 MiB를 넘거나 항목이 20만 개를 넘으면 이유를 알리고 열지 않으며, 화면보다 긴 값은 `…`로 잘라 보입니다(`y`로는 전부 복사). 처음에는 첫 단계만 펴져 있습니다(스칼라 2개 이하인 작은 묶음은 펴 둠). `→`/`l` 펴기, `←`/`h` 접기(이미 접혔으면 위로), Enter·Space 전환, `+`·`*` 모두 펴기, `-` 모두 접기, `/` 검색과 `n`/`N`(접힌 곳은 펴서 보여 줌), `y` 커서 아래 항목의 JSON 복사(맨 위에서는 전체), `f` 창 크기, Esc·`q` 목록으로. **비밀로 보이는 값은 보여 달라고 하기 전까지 가립니다.** 환경 변수와 명령(`Cmd`·`Args`·`Entrypoint`, 요약의 `Command`)에서 이름에 `PASS`·`PWD`·`TOKEN`·`SECRET`·`KEY`·`CREDENTIAL`·`AUTH`·`PRIVATE`·`CERT`·`SESSION`·`COOKIE`·`DSN`이 들어간 것(`DB_PASSWORD=…`, `--token=…`, 대소문자 무관)의 값을 그 낱말 끝까지 가리고, 라벨과 로그 드라이버 옵션도 그렇게 합니다. 주소 속 비밀번호(`postgres://user:••••••••@host`)는 이름과 상관없이 어느 값에 있든 가리며, 웹 주소는 `@` 앞을 모두 가립니다. 이름은 보이고, `PATH`·`LANG`·`TZ` 같은 나머지는 그대로 보입니다. `v`는 커서 줄의 값, `V`는 전부를 보이거나 다시 가립니다. `y`는 보이는 그대로 복사하고, 가린 값이 들어 있으면 상태 줄에 알립니다. 검색은 가린 값을 찾지 않습니다. `-p 값`처럼 이름으로 알 수 없는 것은 가리지 않습니다.
- **`d`·F8·Delete 삭제**: 컨테이너 이름과 이미지를 보여 주는 확인을 거쳐 `docker rm`을 실행합니다. 실행 중(일시정지·재시작 중 포함)인 컨테이너는 "강제 삭제"를 눌러야만 `docker rm -f`로 지웁니다.
- **`o` 폴더·설정 파일로**: 컨테이너나 스택 줄에서 누르면 `docker compose`를 실행한 폴더, 설정 파일(여러 개면 모두), env 파일, 컨테이너에 연결한 폴더(bind mount) 가운데 고른 곳으로 파일 패널이 갑니다. 파일이면 그 폴더에서 커서가 파일에 놓이므로 F3 보기, F4 편집으로 이어집니다. 갈 곳이 하나면 바로 갑니다(네트워크 공유 `\\서버\…`는 하나여도 목록에서 고릅니다). 서버의 docker면 그 서버의 폴더로 갑니다. `o`는 `docker inspect`에 이 경로들만 물으므로 환경 변수 값(비밀번호 등)을 받지 않습니다(F3 자세히는 전부 받고, 비밀로 보이는 값은 보여 달라고 하기 전까지 가립니다). 경로는 compose를 실행한 컴퓨터의 것이라, 다른 컴퓨터나 WSL에서 띄운 스택은 폴더가 없다고 나올 수 있습니다. 컨테이너 안의 작업 폴더(WORKDIR)가 아닙니다.
- **F6 셸**: hdir를 잠시 멈추고(F4 편집과 같습니다) `docker exec -it`로 컨테이너 안에서 bash를, 없으면 sh를 엽니다. 서버는 `ssh -t`로 엽니다. 실행 중인 컨테이너에서만 됩니다.
- 컨테이너 ID는 docker의 출력이므로 믿지 않습니다. `[0-9a-f]{12,64}`인 것만 명령에 넣고 `--` 뒤에 둡니다. 이름은 화면에 그릴 때 제어 문자를 지웁니다.
- docker가 없거나 데몬에 닿지 못하거나(실행 안 함·소켓 권한 없음) 하면 오류 대신 그 이유를 창 안에 보여 줍니다. `docker`가 없으면 `podman`을 씁니다.
- **설정** (`config.toml`): 프로그램 하나(이름 또는 절대 경로)를 정하면 그것만 씁니다(`docker`가 없다고 `podman`으로 바꾸지 않음).
  ```toml
  [docker]
  command = "podman"   # 기본: docker, 없으면 podman
  ```
- 아직 없는 것: 컨테이너 파일 시스템을 패널로 열기(`docker cp`).

### Docker containers pane

Docker pane (leader `\ x k`, command palette `Docker containers`, bind `docker` under `[keys.bind]`; no default key): lists containers in a tool window. On a server (ssh) panel it is that server's docker, otherwise this computer's. A worker thread runs `docker ps -a --no-trunc --format '{{json .}}'` every 3 seconds, so the screen never waits.

- **Under their stacks**: containers of a compose project (`docker compose`, a Portainer stack, podman-compose) or a swarm stack are listed below a line with its name and how many of those listed run (`3/4 running`; with a filter on, of those it finds). That line has the executable colour while all run, the symlink colour when only some do, the hidden-file colour when none does, and the error colour when one is `unhealthy` or keeps restarting. Stacks go by name, containers without one come last. Enter on the line of a stack folds and opens it (all are open while a filter is on; closing the window forgets the folds); `s` switches to one plain list and back (this is remembered while hdir runs). It is read from the labels `docker ps` prints anyway, so no further command runs. Start, stop and remove are for one container (not for a whole stack yet).
- A row has the ID (12 characters, from 100 columns on), name, image and ports (from 60 columns on) and status. Running rows use the theme's executable colour, paused and restarting ones the symlink colour, stopped ones the hidden-file colour and `unhealthy` the error colour. The default sort puts running containers first.
- Keys: arrows, PageUp/PageDown, Home/End move; `/` filters by name, image, ID, ports, status or stack (Enter keeps it, Esc clears); `< > =` change the sort key (state, name, image, created) and direction (inside each stack); `r` refreshes; `f` switches the size; Esc clears the filter, then closes.
- **Enter, logs**: `docker logs -f --tail 500`, followed inside the same window at its full width, as in a terminal (over ssh on a server). Scrolling up pauses and `G` or End resumes (Space toggles). `f` changes the size of the window as in the list, so the log filter is `&` (as in less), also `\ f` in the menu, or Ctrl+F; `/` searches, `n` goes to the next hit, `J` reads JSON lines. The log takes every key and none goes to a panel or the list. `\ w` and Alt+J open the job list over it, and questions and the job window open over it unless a search or filter is being typed. Esc clears the search or filter first, then closes the log and returns to the list, with its cursor and filter (`q` and F10 return at once). When the log ends (the container stopped, say) the bottom line says so: Enter follows it again, Esc goes to the list. Closing the log, the window or hdir ends `docker logs -f`, on the server too.
- **`t` or Space start/stop, `R` restart** (also F2 start, F4 stop, F5 restart): a question first (stop and restart are red two-button questions where a bare Enter cancels), then a worker runs it, the result shows in the status line and the list is read again.
- **F3 or `i`, details** (also `v` with the vim preset): opens `docker inspect` of the container inside the window (over ssh on a server; "reading…" until it answers). On top a summary: ID, name, image, command, labels, mounts and ports. Under `Full details:` the whole object as a tree that folds, with docker's key order; strings are in quotes, so `"true"` and `true` differ; an answer over 2 MiB or of more than 200,000 entries is refused with the reason, and a value longer than the screen is cut with `…` (`y` copies all of it); at first only the top level is open (maps and lists of up to two scalars stay open). `→`/`l` unfold, `←`/`h` fold (or go to the parent), Enter or Space toggle, `+` or `*` unfold all, `-` fold all, `/` searches and `n`/`N` go on (a folded match is opened), `y` copies the JSON of the node under the cursor (everything on the top lines), `f` switches the size, Esc or `q` go back. **Values that look secret are hidden until asked.** In the environment and in a command (`Cmd`, `Args`, `Entrypoint`, the summary's `Command`), a value whose name has `PASS`, `PWD`, `TOKEN`, `SECRET`, `KEY`, `CREDENTIAL`, `AUTH`, `PRIVATE`, `CERT`, `SESSION`, `COOKIE` or `DSN` in it (`DB_PASSWORD=…`, `--token=…`, in either case) is hidden to the end of its word; so are labels and options of the log driver with such a name. A password in an address (`postgres://user:••••••••@host`) is hidden in any value, and in a web address all that stands before the `@`. Names stay, and the rest, such as `PATH`, `LANG` or `TZ`, is shown. `v` shows or hides the value on the cursor line, `V` all of them. `y` copies what is shown and says so when hidden values are in it; a search does not find a hidden value. What no name gives away, as in `-p value`, is not hidden.
- **`d`, F8 or Delete, remove**: a question naming the container and its image, then `docker rm`. A container that is running (or paused, or restarting) is only removed after you choose "Force remove", which runs `docker rm -f`.
- **`o`, its folder and files**: on a container or the line of a stack, the files panel goes to one of: the folder `docker compose` ran in, its config files (all of them), the env file, and the folders mounted in the container (bind mounts). A file is shown in its folder with the cursor on it, ready for F3 and F4. With one place only it goes there at once (a network share, `\\server\…`, is always chosen from the list). For a server's docker these are folders of that server. For `o`, `docker inspect` is asked for these paths alone, so it does not receive the values of the environment (passwords); the F3 details receive all of them and keep those that look secret hidden until asked. The paths are those of the computer compose ran on: for a stack started elsewhere, or in WSL, they may not be there, and hdir says so. This is not the working folder inside the container (WORKDIR).
- **F6, shell**: suspends hdir (as F4 edit does) and runs `docker exec -it` with bash, or sh when there is no bash; over `ssh -t` on a server. Running containers only.
- A container ID is docker's output, so it is not trusted: only `[0-9a-f]{12,64}` goes into a command, after `--`. Control characters in names are removed where they are drawn.
- Without docker, or when the daemon cannot be reached (not running, no permission on the socket), the pane shows the reason instead of failing. `podman` is used when there is no `docker`.
- **Config** (`config.toml`): name one program (a name or an absolute path) and only it is used (a missing `docker` is not swapped for `podman`).
  ```toml
  [docker]
  command = "podman"   # default: docker, else podman
  ```
- Not there yet: opening a container's file system in a panel (`docker cp`).

### systemd 서비스 창

서비스 창(리더 키 `\ x u`, 명령 팔레트 `systemd 서비스`, `[keys.bind]`의 `services`로 키를 정할 수 있고 기본 키는 없음): 도구 창에 systemd 서비스(유닛) 목록을 보여 줍니다. 활성 패널이 서버(ssh) 패널이면 그 서버의, 아니면 이 컴퓨터의 것을 씁니다(이 컴퓨터는 Linux만, `systemctl`이 없으면 이유를 창 안에 보여 줍니다). 3초마다 작업 스레드에서 `systemctl list-units --type=service --all --no-legend --no-pager --plain`(`LC_ALL=C SYSTEMD_COLORS=0`)을 실행해 갱신하므로 화면은 멈추지 않습니다.

- 줄마다 유닛, ACTIVE/SUB, LOAD, 설명이 나옵니다. 실행 중은 테마의 실행 파일 색, 시작·종료 중은 심볼릭 링크 색, 멈춘 것은 숨김 파일 색, `failed`는 오류 색입니다. 기본 정렬은 failed가 맨 위, 다음이 실행 중입니다.
- **F6 범위**: 시스템 유닛과 사용자 유닛(`systemctl --user`)을 오갑니다. 제목에 범위와 서버가 나옵니다. 사용자 세션 버스가 없으면 `systemctl`의 오류를 그대로 보여 줍니다.
- 키: ↑↓·PageUp/PageDown·Home·End 이동, `/`는 유닛·설명·상태 필터(Enter 확정, Esc 지움), `< > =` 정렬 기준(상태·이름·세부 상태)과 방향, `r` 새로고침, `f` 전체 화면 전환, Esc는 필터 지우기 다음 닫기.
- **Enter 로그**: `journalctl -f -n 500 --no-pager -o short-iso -u 유닛`(사용자 범위는 `--user-unit`)을 같은 창 안에 열고 따라갑니다. 키는 Docker 로그와 같습니다(`f` 크기, 필터는 `&`·`\ f`·Ctrl+F, `/` 검색, `G`·End 다시 따라가기, Esc 목록, `q`·F10 바로 목록, 끝난 로그는 Enter로 다시). 로그·창·hdir을 닫으면 `journalctl`도 끝납니다(서버의 것도).
- **`t`(또는 Space) 시작/중지 · `R` 재시작**(F2 시작, F4 중지, F5 재시작도 됩니다): 유닛과 서버 이름을 보여 주는 확인을 먼저 묻고(중지·재시작은 빨간 두 버튼이고 Enter만 누르면 취소) 실행합니다. 사용자 유닛과 root는 작업 스레드에서 `systemctl [--user] <동작> -- 유닛`을 실행합니다. root가 아닌 시스템 유닛은 hdir를 잠시 멈추고(F4 편집과 같습니다) 터미널에서 `sudo systemctl <동작> -- 유닛`을 실행해 sudo가 암호를 물을 수 있게 하고(서버는 `ssh -t`), 끝나면 목록을 다시 읽습니다. 실패하면 `systemctl`이 낸 첫 줄을 상태줄에 보입니다.
- 유닛 이름은 `systemctl`의 출력이므로 믿지 않습니다. `[A-Za-z0-9:_.@\-]+`이고 `.service`로 끝나며 `-`로 시작하지 않는 것만 명령에 넣고, `systemctl`에서는 `--` 뒤에 둡니다. 서버에 보내는 모든 단어는 작은따옴표로 감쌉니다.
- **설정** (`config.toml`): 창을 열 때의 범위.
  ```toml
  [services]
  scope = "user"   # 기본: "system"
  ```
- 아직 없는 것: 활성화·비활성화(enable/disable), 소켓·타이머 유닛.

### systemd services pane

Services pane (leader `\ x u`, command palette `systemd services`, bind `services` under `[keys.bind]`; no default key): lists systemd services (units) in a tool window. On a server (ssh) panel it is that server's systemd, otherwise this computer's (Linux only; without `systemctl` the pane says why). A worker thread runs `systemctl list-units --type=service --all --no-legend --no-pager --plain` (with `LC_ALL=C SYSTEMD_COLORS=0`) every 3 seconds, so the screen never waits.

- A row has the unit, ACTIVE/SUB, LOAD and the description. Running rows use the theme's executable colour, starting and stopping ones the symlink colour, stopped ones the hidden-file colour and `failed` the error colour. The default sort puts failed units first, then running ones.
- **F6, scope**: switches between system units and user units (`systemctl --user`). The title names the scope and the server. Without a user session bus the pane shows `systemctl`'s own error.
- Keys: arrows, PageUp/PageDown, Home/End move; `/` filters by unit, description or state (Enter keeps it, Esc clears); `< > =` change the sort key (state, name, sub state) and direction; `r` refreshes; `f` switches the size; Esc clears the filter, then closes.
- **Enter, logs**: `journalctl -f -n 500 --no-pager -o short-iso -u UNIT` (`--user-unit` in the user scope) followed inside the same window, with the keys of the Docker logs (`f` size; filter `&`, `\ f` or Ctrl+F; `/` search, `G` or End to follow again, Esc to the list, `q` or F10 at once, Enter to follow an ended log again). Closing the log, the window or hdir ends `journalctl`, on the server too.
- **`t` or Space start/stop, `R` restart** (also F2 start, F4 stop, F5 restart): a question naming the unit and the server first (stop and restart are red two-button questions where a bare Enter cancels). User units, and system units when you are root, run on a worker as `systemctl [--user] <verb> -- UNIT`. A system unit without root suspends hdir (as F4 edit does) and runs `sudo systemctl <verb> -- UNIT` on the terminal so that sudo can ask for a password (over `ssh -t` on a server), then the list is read again. A failure shows the first line `systemctl` printed in the status line.
- A unit name is `systemctl`'s output, so it is not trusted: only `[A-Za-z0-9:_.@\-]+` ending in `.service` and not starting with `-` goes into a command, after `--` for `systemctl`. Every word sent to a server is single-quoted.
- **Config** (`config.toml`): the scope the pane opens in.
  ```toml
  [services]
  scope = "user"   # default: "system"
  ```
- Not there yet: enable / disable, socket and timer units.

### 동반 도구 창

동반 도구 창(리더 키 `\ x z`, 명령 팔레트 `동반 도구`, F9 메뉴 `동반 도구`, `[keys.bind]`의 `companion_tools`): 이 컴퓨터에서 `lazygit`, `lazydocker`, `ripgrep`(`rg`), `fd`(`fd`·`fdfind`), `zoxide` 다섯 도구의 설치 여부를 작업 스레드에서 확인하고, 설치된 TUI 도구는 바로 실행하며, 없는 도구는 패키지 창과 같은 경로(`brew`, `apt`, `dnf`, `winget`, 취소 기본 확인창, `sudo`, `offline_mode` 준수)로 설치합니다.

- 창 키: `Enter` 실행/설치, `i` 설치, `r`/`F5` 새로고침, `f` 전체 화면, `Esc`/`q` 닫기 (`\` 리더 메뉴에서는 `e`·`i`·`r`·`x`·`5`·`0`).
- `lazygit`·`lazydocker`: 설치되어 있으면 `Enter`로 현재 로컬 폴더를 작업 폴더로 삼아 바로 실행하고, 닫으면 두 패널을 다시 읽습니다. `lazygit`은 현재 폴더가 Git 저장소가 아니거나 신뢰되지 않은 위험 git 설정이 있으면 실행하지 않고 이유를 알립니다. 압축 파일 안·휴지통·찾은 목록 패널에서는 실행하지 않습니다.
- `ripgrep`(`rg`)·`fd`: 명령줄에서 쓰는 빠른 검색·찾기 도구입니다. `zoxide`는 폴더 점프(`Alt+Z`)에 함께 쓰입니다.
- 설치(`Enter` 또는 `i`): 확인창을 열기 전에 먼저 현재 패키지 관리자의 저장소에 그 패키지가 있는지 확인합니다. 저장소에 없으면 설치 명령 대신 공식 안내 주소를 보여 주며(Rocky/RHEL `dnf`에서 EPEL 패키지인 경우 "EPEL에 있음"만 알리고 저장소를 대신 켜지 않음), 오프라인이나 오류로 묻지 못했을 때는 물어보지 못했다고 알립니다.
- **사용자 프로그램 등록 (`[[programs]]`)**: `config.toml`에 자주 쓰는 프로그램을 최대 50개까지 등록하면 동반 도구 창 위쪽에 먼저 표시됩니다. `program`에는 실행 파일 이름 하나, 절대 경로 또는 `~/` 경로만 쓸 수 있고(상대 경로는 무시), 셸을 거치지 않고 직접 실행합니다. `args`에서는 `{dir}`(현재 로컬 폴더), `{file}`(커서 항목 전체 경로), `{name}`(확장자를 뺀 이름, `-`로 시작하면 거절), `{{`/`}}`(리터럴 중괄호)를 한 번만 치환합니다. `background = true`는 배경으로 실행하고, `wait = true`는 종료 후 키 입력을 기다리며, 둘 다 없으면 화면을 넘겨 실행(Foreground)합니다.
  ```toml
  [[programs]]
  name = "Neovim"
  program = "nvim"
  args = ["{file}"]
  desc = "현재 파일 편집"

  [[programs]]
  name = "VS Code"
  program = "code"
  args = ["{dir}"]
  background = true
  desc = "현재 폴더 열기"
  ```

### Companion tools window

Companion tools (`\ x z`, command palette `Companion tools`, F9 menu, `[keys.bind]` `companion_tools`): checks local installation status of `lazygit`, `lazydocker`, `ripgrep` (`rg`), `fd` (`fd`/`fdfind`), and `zoxide` on a worker thread.

- Window keys: `Enter` run/install, `i` install, `r`/`F5` refresh, `f` full screen, `Esc`/`q` close (inside the `\` leader menu: `e`, `i`, `r`, `x`, `5`, `0`).
- `lazygit` and `lazydocker`: press `Enter` when installed to launch the full executable path with the active local folder as working directory, reloading both panels on return (`lazygit` checks that the folder is a Git repository and refuses untrusted git configs that may execute commands; launching is disabled inside archives, trash, and search results).
- `ripgrep` (`rg`) and `fd` are standalone CLI tools for command-line use; `zoxide` integrates with `Alt+Z` folder jump.
- Installing (`Enter` or `i`) queries the active system package manager (`brew`, `apt`, `dnf`, `winget`) before prompting through the packages confirmation dialog (Cancel default, `sudo`, `offline_mode` respected). If the package is not in active repos, the official install guide URL is shown instead (and on Rocky/RHEL without EPEL, it notes EPEL availability without enabling repos).
- **User programs (`[[programs]]`)**: register up to 50 frequently used programs in `config.toml` to show them at the top of the companion tools window. `program` accepts a bare executable name, an absolute path, or a `~/` path (other relative paths are skipped with a warning) and runs directly without a shell. `args` supports single-pass `{dir}` (active local folder), `{file}` (full path of the cursor item), `{name}` (stem without extension; refused if it starts with `-`), and `{{`/`}}` literals. Set `background = true` to launch detached, `wait = true` to wait for a key after exit, or omit both for foreground execution.

### 배포 레시피

배포 레시피 창(리더 키 `\ x D`, F9 메뉴와 명령 팔레트의 `배포 레시피`, `[keys.bind]`의 `recipes`): 파일 올리기, 명령, 서비스와 컨테이너 재시작, 확인, 로그 보기를 순서대로 적어 두고 확인 한 번으로 실행합니다. 작은 서버와 폐쇄망에서 손으로 하던 순서를 묶는 기능이고 CI/CD를 대신하지 않습니다.

레시피는 설정 폴더의 `recipes.toml`에 적습니다. 파일이 없으면 창에서 Enter를 눌러 예가 든 파일을 만들 수 있습니다.

```toml
[[recipes]]
name = "app 배포"
server = "web-1"              # ~/.ssh/config의 별칭 또는 [[servers]]의 name
base = "~/work/app"           # 이 컴퓨터의 기준 폴더. 없으면 recipes.toml의 폴더
ask = { version = "버전" }    # 실행 전에 묻는 값

[[recipes.steps]]
run = "./gradlew bootJar"
where = "local"               # 이 컴퓨터에서. "remote"는 서버에서
timeout = "5m"

[[recipes.steps]]
copy = "build/libs/app-*.jar" # 꼭 하나를 찾아야 함
to = "/opt/app/releases"

[[recipes.steps]]
run = 'ln -sfn "/opt/app/releases/$HDIR_FILE" /opt/app/app.jar'
where = "remote"
timeout = "30s"

[[recipes.steps]]
service = "app.service"
action = "restart"

[[recipes.steps]]
check = { url = "http://127.0.0.1:8080/health" }
timeout = "60s"

[[recipes.steps]]
log = { unit = "app.service" }
```

- **미리보기**: 레시피를 고르면 아무것도 실행하지 않고, 접속할 주소(`user@host:port`), 올라갈 파일의 이름·크기·시각, 실행할 명령과 값을 먼저 보여 줍니다. 파일이 없거나 여럿이면 이유를 알리고 실행하지 않습니다. 그 사이에 파일이 바뀌면 그 단계가 실패합니다.
- **확인**: 실행 전에 묻습니다. `confirm = "prod"`로 적으면 운영 서버일 때만 묻습니다. `[[servers]]`에 `prod = true`인 서버는 언제나 빨간 창으로 묻고 기본 단추는 취소입니다.
- **값**: `$HDIR_FILE`(앞에서 올린 파일의 이름), `$HDIR_DATE`, `ask`의 값(`$HDIR_VERSION`처럼 대문자)은 환경 변수로 넘어가므로 명령으로 해석되지 않습니다. 명령에서는 `"$HDIR_FILE"`처럼 큰따옴표로 감싸세요. 경로, 주소, 서비스와 컨테이너 이름, 묻는 글에는 `{file}`, `{date}`, `{version}`으로 씁니다.
- **비밀 값**: `run` 단계에 `secret = ["DEPLOY_TOKEN"]`을 적으면 명령이 `"$DEPLOY_TOKEN"`으로 읽습니다. 값은 hdir을 시작한 셸의 환경 변수에서 오고(`export DEPLOY_TOKEN=…`), 없으면 실행하지 않습니다. 서버로는 연결 안으로만 보내므로 서버의 다른 사용자가 `ps`로 볼 수 없습니다. 화면, 저널, 실패 기록에는 이름만 나오고, 명령이 값을 출력하면 `***`로 가립니다(4글자부터. base64처럼 바꿔 적은 것은 못 가림). Dock이나 시작 메뉴로 연 `hdir-gui`에는 셸의 환경 변수가 없습니다.
- **폴더 맞추기**: `sync = "dist"`와 `to = "/srv/app/static"`은 그 폴더의 내용을 서버의 폴더와 rsync로 맞춥니다(두 컴퓨터에 rsync가 있어야 하고, Windows에서는 되지 않습니다). 새것과 바뀐 것만 보내고, 미리보기가 새로 생길 것, 바뀔 것의 수를 먼저 셉니다. 서버에만 있는 것은 그대로 둡니다. `delete = true`를 적으면 지웁니다: 지울 것의 이름이 미리보기에 빨갛게 나오고, 하나라도 있으면 항상 빨간 창으로 묻습니다. 실행할 때 다시 세어서 미리보기에 없던 것을 지우게 되면, 아무것도 하기 전에 그 이름을 보이고 또 묻습니다. 보내는 동안 서버에 생긴 파일은 지우지 않습니다. 서버의 링크나 파일이 같은 이름의 폴더로 바뀌게 될 때는 `delete`가 없어도 똑같이 빨갛게 보이고 묻습니다. 보낼 폴더에 파일이 하나도 없거나(빌드가 실패한 폴더), `to`가 `/`, `/srv`처럼 `/` 바로 밑, 서버의 홈이나 그 위면 `delete`는 거절합니다.
- **컨테이너**: `docker = "web"`과 `action = "restart"`(`start`, `stop`)는 서버에서 이름이 똑같은 컨테이너 하나에 합니다. 지우지는 못합니다. `sudo`는 쓰지 않으므로, 접속한 사용자가 Docker를 쓸 수 있어야 합니다. 서버에 `docker`가 없으면 `podman`을 쓰고, `[docker] command`로 정할 수도 있습니다.
- **중간에 묻기**: `confirm = "DB를 옮겼나요?"` 단계는 창으로 묻고, `계속`을 골라야 다음 단계로 갑니다. 기본 단추는 `여기서 멈춤`입니다. Esc와 `n`은 답을 미루는 것이고, 배포 레시피 창에서 Enter를 누르면 다시 묻습니다(`x`: 여기서 멈춤). 그 창을 닫아 두면 기다린다고 맨 아랫줄에 계속 보입니다. 다른 일을 하는 중이면 손을 멈춘 때에 묻습니다.
- **실패**: 단계가 실패하면 멈추고 물어봅니다. `r` 다시 시도, `n` 건너뛰고 다음, `x` 여기서 중단. 같은 이름의 파일을 덮어쓰지 않고 건너뛰어도 그 단계는 실패입니다. 끝난 단계를 되돌리지는 않습니다.
- **멈추기**: `s`는 지금 단계가 끝나면 멈추고, 한 번 더 누르면 지금 단계를 끝낼지 묻습니다. 창을 닫아도(Esc) 실행은 계속됩니다. 실행 중에 hdir를 끝내려 하면 먼저 묻고, 업데이트는 끝난 뒤에만 할 수 있습니다.
- **폴더의 레시피**: 프로젝트 폴더에 `.hdir-recipe.toml`을 두면(형식은 같고 `base`만 못 적음: 늘 그 폴더) 그 폴더에서 창을 열었을 때 `이 폴더` 묶음으로 위에 나옵니다. 활성 패널의 폴더를 보고, 그 패널이 서버면 반대쪽 패널의 폴더를 봅니다. 저장소와 함께 받은, 남이 쓴 파일일 수 있어서 **허락하기 전에는 실행되지 않습니다**: Enter를 누르면 파일 전체가 나오고, 끝까지 본 뒤에 `a`로 허락합니다(기본 단추는 취소). 보이지 않는 글자는 빨간 줄에 풀어 적습니다. 허락은 그 폴더와 그 내용에만 하는 것이어서 한 글자라도 바뀌면 다시 읽고 허락해야 합니다. `v`는 파일 보기, `X`는 허락 거두기입니다. `confirm = "prod"`로 적혀 있어도 실행할 때마다 묻습니다. 서버 목록에 없는 이름이나 주소로는 연결하지 않고(직접 연결해 두면 실행됨), `copy`는 폴더 밖으로 나가는 링크를 따라가지 않습니다. 허락한 파일이 부르는 스크립트(`./build.sh`)의 내용까지 보여 주지는 않으니, 믿을 수 있는 폴더에서만 허락하세요.
- 서버는 두 패널 가운데 하나에 연결되어 있어야 합니다. 아니면 미리보기에서 Enter로 반대쪽 패널을 연결합니다. SFTP만 되는 서버에는 `copy`와 이 컴퓨터에서 실행하는 단계(`where = "local"`)만, `service`는 Linux 서버에서만 됩니다. `sudo` 암호는 `service` 단계에서만 물을 수 있고, 그때 다른 일을 하고 있으면 먼저 알립니다.
- 실패는 [실패 기록](#실패-기록)에 남기고, 명령과 그 출력은 적지 않습니다(올릴 파일의 이름과 `systemctl`이 말한 이유는 적습니다). 실행한 것은 [작업 저널](#작업-저널)에 단계별 결과와 함께 남습니다. 비밀 값은 `recipes.toml`에 적지 말고 `secret`을 쓰세요.
- 자세한 규칙(모든 단계와 키, 시간, PowerShell)은 [docs/recipes.md](docs/recipes.md)에 있습니다.

### Deploy recipes

The deploy recipes window (`\ x D`, the F9 menu and the command palette `Deploy recipes`; bind `recipes` under `[keys.bind]`) runs a saved list of steps after one confirmation: copy a file to the server, run commands here or there, restart a service or a container, check that it answers, follow its log. It bundles what is done by hand on small servers; it does not replace CI/CD.

Recipes are kept in `recipes.toml` in the config folder (see the example above; without a file, Enter in the window makes one with an example).

- **Preview**: choosing a recipe runs nothing. It shows the address (`user@host:port`), the file to be sent with its size and time, the commands and the values. No file, or more than one, stops it there; a file that changes after the preview fails its step.
- **Confirmation**: asked before every run; with `confirm = "prod"` only for a production server. A server with `prod = true` under `[[servers]]` always gets the red question with Cancel as the default.
- **Values**: `$HDIR_FILE` (the file just sent), `$HDIR_DATE` and the values of `ask` (`$HDIR_VERSION`) are environment variables, never part of a command; put them in double quotes. Paths, addresses, the names of services and containers and the text of a question take `{file}`, `{date}`, `{version}`.
- **Secrets**: with `secret = ["DEPLOY_TOKEN"]` a `run` step reads `"$DEPLOY_TOKEN"`. The value comes from the environment of the shell that started hdir (`export DEPLOY_TOKEN=…`); without one nothing is run. It goes to the server inside the connection only, so that other users there do not see it with `ps`. The screen, the journal and the failure log have the name only, and where a command prints the value it reads `***` (from 4 letters on; not when it is encoded, as in base64). A `hdir-gui` opened from the Dock or the start menu does not have the variables of your shell.
- **Syncing a folder**: `sync = "dist"` with `to = "/srv/app/static"` brings that folder of the server into line with yours through rsync (needed on both computers; not on Windows). Only what is new or changed is sent, and the preview counts it first. What only the server has stays, unless you write `delete = true`: then the preview names in red what goes, and the red question always comes when there is something to delete. It counts again when it runs, and before it deletes anything the preview did not show it names that and asks once more. A file that comes to the server while it sends stays. A link or file there that gives way to a folder of the same name is shown in red and asked about in the same way, also without `delete`. `delete` is refused when the folder has no file in it (a build that failed), and for `/`, folders directly below it, and the home folder on the server or what that is in.
- **Containers**: `docker = "web"` with `action = "restart"` (`start`, `stop`) acts on the one container of exactly that name on the server. It never removes one, and it does not use `sudo`: your user on the server has to be allowed to use Docker. Where the server has no `docker`, `podman` is used; `[docker] command` names one.
- **Asking in between**: a step `confirm = "Is the database migrated?"` opens a question, and only `Go on` leads to the next step. `Stop here` is the default. Esc and `n` put the answer off; Enter in the recipes window asks again, `x` stops there. With that window closed the bottom line goes on saying that it waits. While you are busy elsewhere it waits until you pause.
- **Failure**: a failed step stops the run and waits: `r` try again, `n` skip it, `x` stop here. Skipping a file in the overwrite question fails the step too. Nothing that was done is undone.
- **Stopping**: `s` stops after the current step, `s` again asks to end it now. The run goes on when the window is closed (Esc). Quitting hdir meanwhile asks first; an update has to wait.
- **Recipes of a folder**: a `.hdir-recipe.toml` in a project's folder (written the same way, without `base`: it is always that folder) is shown above the others, under `This folder`, when the window is opened there. That is the folder of the panel in use, or of the other one where that is on a server. It may have come with a repository, so **nothing in it runs before you allow it**: Enter shows the whole file, and `a` allows it once you have been to its end (Cancel is the default). Letters that are not seen are written out in red lines. The yes is for that folder and that text: after any change you read and allow it again. `v` shows the file, `X` takes the yes back. Every run is asked about, even with `confirm = "prod"`. A server that is not one of yours is not connected for it (connect a panel yourself first), and `copy` does not follow a link that leads out of the folder. What a script that it calls (`./build.sh`) does is not shown: allow only what you trust.
- The server has to be connected in one of the panels; if it is not, Enter in the preview connects the other one. SFTP-only servers take `copy` and the steps that run here (`where = "local"`), `service` needs Linux. Only `service` can ask for a `sudo` password, and hdir says so first when you are busy elsewhere.
- Failures go to the [failure log](#failure-log) without the commands and their output (the names of files to send and the reason `systemctl` gives are there). A run is in the [journal](#journal) with the result of each step. Do not write secrets into `recipes.toml`: use `secret`.
- All steps and keys: [docs/recipes.md](docs/recipes.md) (Korean).

### 패키지 창

패키지 창(리더 키 `\ x a`, 명령 팔레트 `설치된 패키지`, `[keys.bind]`의 `packages`로 키를 정할 수 있고 기본 키는 없음): 도구 창에 설치된 패키지(brew, apt, dnf, npm 전역 패키지, pipx, uv, Windows에서는 winget)를 보여 줍니다. 업그레이드, 삭제, 색인 새로 받기, 검색해서 설치를 할 수 있습니다. winget은 패키지마다 한 명령씩 실행하며, 하나가 실패해도 나머지를 계속하고 끝에 실패한 것을 모아 보여 줍니다(Ctrl-C는 전부 멈춤). 활성 패널이 서버(ssh) 패널이면 이미 열린 접속으로 그 서버의 것을, 아니면 이 컴퓨터의 것을 읽습니다. 창을 열 때, `r`, `m`을 눌렀을 때, 그리고 바꾼 뒤에만 작업 스레드에서 읽으며 저절로 다시 읽지 않습니다. 창을 닫으면 읽기도 멈춥니다.

- 제목에 관리자, 컴퓨터(서버 이름), 개수, 업데이트 수가 나옵니다. 열은 이름, 설치됨, 새 버전, 종류이고 업데이트할 수 있는 것이 위에 옵니다. 처음에는 직접 설치한 것만 보이고, `a`를 누르면 의존성까지 보이며 다시 누르면 숨깁니다(제목에 숨긴 수가 나옵니다. winget은 구분이 없어 모두 보입니다. 업데이트 수는 숨긴 것도 셉니다). 직접 설치한 것을 알 수 없으면 모두 보이고 그렇게 알립니다. 새 버전을 다 확인하지 못하면 제목에 "업데이트 확인 안 됨"(또는 "N개 이상"), 새 버전 칸에 `?`, 목록 위에 그 이유가 나옵니다. 색인이 오래됨, 읽지 못한 저장소, 알아보지 못한 줄, 잠긴 패키지 같은 안내도 목록 위에 나옵니다.
- 키: ↑↓·PageUp/PageDown·Home·End 이동, `/` 거르기(이름·ID·설명, 글자를 바꿀 때마다 커서는 첫 줄이고 이름이 같은 것, 이름이 맞는 것 순, Enter 확정, Esc는 커서의 패키지를 둔 채 지움), `s`(또는 `>` `<`) 정렬 기준(업데이트·이름·종류)과 `=` 방향, Space 선택(`*`, 필터·정렬·다시 읽기에도 유지), `m` 다음 관리자(둘 이상일 때), `r` 다시 읽기, `a` 의존성 보이기·숨기기, `f` 창 크기, Enter 모든 정보를 아래에 보기, `y` 이름 복사, Esc 자세히 닫기 다음 필터 지우기 다음 닫기.
- 관리자가 없거나 읽기에 실패하거나 접속이 끊기면 그 이유를 창 안에 보여 주고 `r`로 다시 시도합니다.
- 바꾸기: `u` 선택한 것(없으면 커서) 업그레이드, `U` 전부, `d` 삭제, `R` 색인 새로 받기(npm은 새 버전 확인). `u`는 새 버전이 없다고 확인된 것은 빼고 알립니다. 먼저 어디서(이 컴퓨터 또는 서버) 어떤 명령을 실행하는지, 함께 지워지는 것(알 수 없으면 그 이유), 뺀 것(고정, 쓸 수 없는 이름, winget이 설치된 버전을 모르는 것, hdir 자신)을 보여 주고 묻습니다. 어느 변경이든 '취소'가 골라져 있어 Enter만 누르면 취소이고, 화살표·Tab·`y`로 '예'를 고른 뒤 Enter로 답합니다(삭제는 빨간 창). '예'를 고르면 터미널로 나가 실행하고(apt·dnf는 root가 아니면 `sudo`, 서버는 `ssh -t`, `-y`는 붙이지 않음) 키를 누르면 돌아와 다시 읽습니다. 명령이 둘이면 처음 실패에서 멈추고 실행하지 않은 것을 적습니다(winget은 계속합니다). hdir 자신은 지우지 않으며 업그레이드는 업데이트 기능(`\ U`)을 씁니다. 목록을 읽는 중이나 복사 같은 작업이 도는 중에는 할 수 없습니다. `hdir-gui`에서는 [창 안의 작업 상자](#창에서-프로그램-쓰기)에서 실행합니다.
- 검색과 설치: `i`를 누르면 아래에 검색어 줄이 열립니다(한글도 글자. 여러 줄을 붙여 넣으면 첫 줄만 받고 Enter를 직접 눌러야 검색). Enter를 눌러야만 검색하고(작업 스레드, "검색 중…", Esc 취소) 결과가 목록 자리에 나옵니다. 제목은 `검색 · brew · 컴퓨터 · /검색어 · N개 찾음`이고 500개에서 잘리면 전체 수를 함께 적습니다. 열은 이름, 설치됨(검색할 때 확인: 버전 또는 예, 아니오, 확인하지 못하면 `?`), 설명(brew는 비어 있음), 종류입니다. "찾은 패키지가 없음", "검색하지 않음"(관리자가 찾을 수 없는 글자), 검색 실패는 서로 다르게 나옵니다. ↑↓ 이동, Enter 자세히, Space 선택, `/` 결과 거르기, `i` 이전 검색어를 고쳐 다시 검색, Esc는 커서와 선택을 그대로 둔 설치 목록으로 돌아갑니다. 설치는 `I`(대문자)입니다. 업그레이드와 같은 확인(명령, 컴퓨터, '취소' 기본)과 실행을 거치고, 이미 설치된 것은 빼고 알리며, 명령에 쓸 수 없는 이름은 보이기만 합니다. 마치면 설치 목록을 다시 읽고 새 패키지에 커서를 둡니다. 결과에서 `u` `U` `d` `R` `r` `m` `s`는 동작하지 않고 안내하며, 검색 중에는 Esc로만 멈춥니다. `/`에 가려진 선택은 제목에 `숨김 M`으로 나옵니다.
- 취약점 검사: `A`(대문자)를 누르면 설치된 것(의존성 포함) 중 알려진 문제가 있는 것만 심각한 순으로 보여 주고 Esc로 목록에 돌아갑니다. Enter는 설명입니다. brew는 `brew vulns`를 실행하며, 이때 **설치한 formula의 이름과 버전이 OSV.dev에 전송됩니다**(`A`를 누를 때만 보냅니다. 처음에는 묻고 `y`를 눌러야만 보냅니다. 동의는 기억하며, 캐시 폴더(`~/Library/Caches/hdir/` 또는 `~/.cache/hdir/`)의 `osv-send` 파일을 지우면 다시 묻습니다. cask는 검사하지 않음). apt는 받아 둔 색인에서 보안 저장소의 새 버전만 알려 주어 수정판이 아직 없는 취약점은 알 수 없고, dnf는 저장소의 보안 공지(`dnf updateinfo`)만 읽습니다. dnf는 열린 공지가 없으면 이미 고친 공지가 있는지 한 번 더 묻습니다. 그것도 없으면 저장소가 공지를 주지 않는 것일 수 있어 "다 검사하지 못함"으로 표시합니다. winget은 지원하지 않습니다. 실패하거나 다 검사하지 못하면 "찾지 못함"과 다르게 표시합니다.
- npm: `npm install -g`로 설치한 전역 패키지만 봅니다. 창을 열 때는 목록만 읽고 아무것도 보내지 않습니다. **새 버전을 확인하면 설치한 패키지의 이름이 npm 저장소로 전송되므로** `R`을 눌렀을 때 저장소 이름을 보이며 묻고, `y`를 눌러야만 보냅니다. 동의는 그 컴퓨터(서버)와 저장소에만 기억하고, 그 뒤로는 창을 열 때마다 확인합니다(캐시 폴더의 `npm-send-`로 시작하는 파일을 지우면 다시 묻습니다). 폴더를 링크해 설치한 것은 묻지 않지만, 압축 파일로 설치한 것은 구별할 수 없어 이름이 함께 갈 수 있고 업그레이드하면 저장소의 같은 이름으로 바뀝니다. npm은 실행한 뒤 다시 묻지 않으며 패키지의 설치 스크립트가 실행될 수 있습니다. `sudo`는 전역 폴더에 쓸 수 없을 때만 붙입니다. 서버에서 nvm처럼 로그인 셸에서만 잡히는 npm은 찾지 못할 수 있습니다. 취약점 검사는 지원하지 않습니다.
- pipx, uv(`uv tool`): 이 도구로 설치한 명령줄 프로그램을 봅니다. 고른 것을 `u`로 업그레이드하고 `d`로 지웁니다. 검색이 없어 `i`에 정확한 이름을 적고 `I`로 설치합니다. 새 버전은 확인하지 않아 `R`과 `U`는 안내만 합니다. 어느 저장소에서 받는지 알 수 없어 확인 창에 "알 수 없음"으로 나오고, 오프라인 모드에서는 받지 않습니다. pipx로 버전 제한을 두고 설치한 것(`black<25`)은 업그레이드하면 제한이 지워지므로 빼고 알립니다.
- `HDIR_NO_PACKAGES`를 비어 있지 않은 값으로 두면 이 컴퓨터의 패키지 관리자를 실행하지 않습니다.

### Packages window

Packages window (leader `\ x a`, command palette `Installed packages`, bind `packages` under `[keys.bind]`; no default key): lists the installed packages (brew, apt, dnf, npm's global ones, pipx, uv, and winget on Windows) in a tool window. It upgrades, removes, refreshes the index, searches and installs. winget runs one command per package; one that fails does not stop the others, and what failed is listed at the end (Ctrl-C stops all). On a server (ssh) panel it reads that server over the connection already open, otherwise this computer. A worker thread reads when the window opens, on `r` and `m` and after a change, never by itself; closing the window stops it.

- The title names the manager, the computer (the server's name), the count and the number of updates. The columns are name, installed, new and kind, those with an update first. At first only what you installed yourself is listed; `a` shows the dependencies too and hides them again (the title counts the hidden ones; winget does not tell them apart, so all show; the update count includes hidden ones). When what was asked for is not known, all show and the window says so. When the newer versions could not all be read the title says "updates not checked" (or "at least N updates"), the new column shows `?` and the reason stands above the list; so do an old index, repositories not read, lines not understood and held packages.
- Keys: arrows, PageUp/PageDown, Home/End move; `/` filters by name, ID or description; each change puts the cursor on the first row, an exact name first, then name matches (Enter keeps it, Esc clears and stays on the package); `s` (or `>` `<`) changes the sort key (updates, name, kind) and `=` the direction; Space selects (`*`, kept across filter, sort and re-read); `m` goes to the next manager when there is more than one; `r` reads again; `a` shows or hides dependencies; `f` switches the size; Enter shows every detail in the lower part; `y` copies the name; Esc closes the details, then clears the filter, then closes.
- No manager, a failed read or a lost connection is said in the window with the reason, and `r` tries again.
- Changing: `u` upgrades the selected packages (or the one under the cursor), `U` all, `d` removes, `R` refreshes the index (npm: checks for newer versions). `u` leaves out what is known to have no newer version and says so. A question first shows where it runs (this computer or the server), the real commands, what else would be removed (or why that is not known) and what is left out (held, unusable names, what winget does not know the installed version of, hdir itself). Cancel is chosen in every question, so Enter alone cancels; pick yes with the arrows, Tab or `y`, then press Enter (removing is a red question). On yes hdir leaves to the terminal and runs them (`sudo` for apt and dnf unless root, `ssh -t` on a server, never `-y`), then waits for a key and reads the list again. With two commands the first that fails ends it and the rest are named (winget goes on). hdir does not remove itself, and upgrading it is Update hdir (`\ U`). Nothing is changed while the list is being read or a job such as a copy runs. In `hdir-gui` they run in a [box in the window](#창에서-프로그램-쓰기).
- Searching and installing: `i` opens a line to type in (any text; of a pasted text only the first line is taken, and you press Enter yourself). Only Enter searches, on a worker ("searching…", Esc cancels), and the results take the place of the list. The title is `Search · brew · computer · /word · N found`, with the full number when cut at 500. The columns are name, installed (version, yes, no, or `?` when not known), description (empty for brew) and kind. "Nothing found", "not searched" (a text the manager cannot look for) and a failed search read differently. Arrows move, Enter shows details, Space selects, `/` filters the results, `i` searches again with the old text to edit, and Esc goes back to the installed list with its cursor and selection as they were. Install with `I` (capital): the same question (command, computer, Cancel chosen) and the same run as an upgrade; installed packages are left out and told, and a name no command takes is only shown. Afterwards the installed list is read again with the cursor on the new package. In the results `u` `U` `d` `R` `r` `m` `s` do nothing but say so, and only Esc stops a search. Selected rows that `/` hides are counted in the title (`M hidden`).
- Audit: `A` (capital) lists only the installed packages (dependencies included) with something known against them, the worst first; Enter shows the text, Esc goes back. brew runs `brew vulns`, which **sends the names and versions of your installed formulae to OSV.dev** (only when you press `A`; the first time you are asked and only `y` sends. A yes is remembered; delete `osv-send` in the cache folder, `~/Library/Caches/hdir/` or `~/.cache/hdir/`, to be asked again. Casks are not checked). apt only knows of newer versions from a security suite in the index it has, not of what has no fix yet; dnf only reads the repositories' advisories (`dnf updateinfo`). When dnf lists no open advisory, it is asked once more for those already fixed here; when there are none of these either, it is shown as not all checked, as the repositories may give no advisories. winget is not supported. A failed or partial check never reads as "nothing found".
- npm: only the global packages, those of `npm install -g`. Opening the window reads the list and sends nothing. **To check for newer versions the names of the installed packages go to the npm registry**, so `R` names the registry and asks, and only `y` sends. A yes is remembered for that computer (or server) and registry, and later windows check when they open (delete the files that start with `npm-send-` in the cache folder to be asked again). A package linked from a folder is left out; one installed from an archive cannot be told apart, so its name may go too, and an upgrade puts the registry's package of that name in its place. npm does not ask again once it runs, and may run the packages' install scripts. `sudo` is used only where the global folder cannot be written. On a server an npm that only a login shell finds (nvm) may not be found. There is no audit.
- pipx and uv (`uv tool`): the command line programs they installed. `u` upgrades and `d` removes what you selected. They have no search, so with `i` you type the exact name and press `I`. Newer versions are not checked, and `R` and `U` do nothing but say so. As the index they ask is not known, the question says "unknown", and the offline mode fetches nothing. What pipx installed with a version limit (`black<25`) is left out and named, as `pipx upgrade` would drop the limit.
- With `HDIR_NO_PACKAGES` set to a non-empty value this computer's package manager is never run.

### 예약 작업 (crontab) 창

예약 작업 창(리더 키 `\ x e`, 명령 팔레트 `예약 작업`, `[keys.bind]`의 `cron`으로 키를 정할 수 있고 기본 키는 없음): 도구 창에 내 crontab을 보여 줍니다. 열마다 켬/끔, 일정(말), 다음 실행, 명령이 있고, 작업에 주석이 있으면 명령 뒤에 흐린 색 `# 주석`이 붙습니다(좁으면 `…`로 자름). 아래에는 고른 작업의 주석과 원래 일정 표기가 보입니다. 그 아래에 `/etc/crontab`, `/etc/cron.d`, systemd 타이머(Linux)를 읽기 전용으로 보여 줍니다. macOS와 Linux에서 되고, Windows에서는 지원하지 않는다는 안내만 나옵니다.

| 키 | 동작 |
|---|---|
| `a` | 추가 |
| `e`, Enter | 편집 |
| `t`, Space | 켜기/끄기 (끄면 `#hdir-off# `를 앞에 붙임) |
| `d` | 삭제 (먼저 묻고, 기본은 취소. 바로 위의 이름 주석 한 줄도 함께 삭제) |
| `r` | 새로고침 |
| `f` | 전체 화면 전환 |
| `q`, Esc | 닫기 |

- 같은 동작이 창 안에서 `\` 메뉴에도 있습니다(`[keys.leader_cron]`).
- 추가와 편집 화면의 "주석" 칸은 작업 바로 위의 `# 주석` 줄입니다. 편집에서 바꾸면 그 줄만 고치고, 비우면 그 줄을 지우고, 없던 작업에 쓰면 작업 바로 위에 넣습니다. 주석이 여러 줄이면 바로 위 한 줄만 다루고 그 위 줄은 그대로 둡니다(바로 위 줄을 지우면 그 윗줄이 주석으로 보입니다). 빈 줄로 떨어진 주석, 주석 처리한 작업이나 설정(`# 0 * * * * cmd`, `# A=1`), Debian의 열 제목 줄은 작업의 주석으로 보지 않고 건드리지 않습니다. 작업 바로 위에 이런 줄이 있으면 편집 화면이 몇 줄인지 알려 줍니다. 열 제목 줄과 같은 글은 주석으로 저장할 수 없습니다. 주석을 비우면 윗줄이 주석이 되는 경우에는 묻는 화면에 그 줄도 보입니다. 주석은 한 줄이며 제어 문자와 보이지 않거나 글 방향을 바꾸는 문자(이모지 결합자 U+200D 포함)를 넣을 수 없습니다. UTF-8이 아닌 주석은 hdir에서 고치지 않습니다. 주석 처리한 작업이나 설정으로 읽히는 글(`0 * * * * rm x`, cron이 아는 `@` 이름(`@reboot @hourly @daily @midnight @weekly @monthly @yearly @annually`)으로 시작하는 글, `A=1`)은 추가와 편집에서 저장하지 않고 이유를 보여 줍니다. 앞에 글자를 붙이세요. 주석 칸을 비우고 저장하면 지워질 줄을 보여 주고 먼저 묻습니다(기본은 취소).
- 일정을 입력하는 동안 뜻과 다음 실행 3번을 보여 주고, 틀리면 이유를 보여 줍니다. 명령의 `%`는 표준 입력이 되므로 글자로 쓰려면 `\%`입니다. 새로 입력한 명령에 `\` 없는 `%`가 있으면 저장하기 전에 한 번 묻습니다(기본은 취소).
- 고친 줄만 바뀌고 나머지는 바이트 그대로입니다. 예외: 파일 끝에 줄바꿈이 없으면, 다른 줄만 고치거나 켜고 끄거나 지워도 설치할 때 마지막 줄에 줄바꿈(`\n`) 하나를 붙입니다. 그 줄의 다른 바이트는 그대로입니다. 나중에 더한 줄이 마지막 줄에 이어 붙지 않게 하려는 것이며, 줄바꿈만 붙이려고 쓰지는 않습니다. 편집 화면에서 아무것도 바꾸지 않고 저장하면 쓰지 않고 "바뀐 것이 없음"이라고 알립니다. Enter는 다음 칸으로 가고 마지막 주석 칸에서 저장합니다(추가와 편집 모두). 쓰기 직전에 다시 읽어 그사이 바뀌었으면 쓰지 않고, 이전 내용을 이 컴퓨터의 캐시 폴더 `hdir/cron-backup/`에 본인만 읽을 수 있게(0600) 남긴 뒤 `crontab -`로 설치하고 다시 읽어 확인합니다. 백업은 20개까지 남으며, **지운 작업의 명령(비밀번호가 들어 있으면 그것까지)도 백업에 남습니다.**
- hdir끼리는 한 번에 하나씩 씁니다. 다른 hdir가 같은 crontab을 10초 넘게 쓰고 있으면 쓰지 않고 알립니다. 홈이나 백업 폴더의 주인이 실행 사용자가 아니면(`sudo hdir`) 백업은 실행 사용자(root) 홈의 `.cache/hdir/cron-backup`에 남습니다. `crontab -e` 같은 다른 프로그램과는 잠금이 없어, 마지막 확인과 설치 사이에 바뀐 내용은 덮어쓰이며 백업에도 없습니다.
- 줄 끝이 CR(또는 글자 `\r`)인 줄이나 NUL 바이트가 있는 crontab은 읽기 전용입니다. Debian 12·Ubuntu 24.04의 `crontab -l`은 CR을 `\r` 두 글자로 내놓아, 다시 쓰면 내용이 바뀝니다. `crontab -e`로 고치세요.
- 상태 줄과 실패 상자는 작업을 일정으로만 부릅니다(주석이나 명령은 쓰지 않음). 창 제목에는 누구의 crontab인지 사용자 이름이 나오며 root는 눈에 띄게 표시합니다.
- 쓰는 중에는 종료할 수 없습니다(위 "작업 중 종료").
- 빈 내용은 설치하지 않습니다. 마지막 작업을 직접 삭제할 때만 crontab이 비게 됩니다.
- hdir가 읽을 수 없는 줄(예: `1~5`, `5-1`)은 읽기 전용으로 보여 줍니다.
- 서버(ssh) 패널에서는 접속한 사용자의 crontab을 같은 방식으로 고칩니다(시스템 작업은 읽기만, sudo는 쓰지 않음). 다음 실행은 서버 시각으로 보여 줍니다. 새 내용은 서버의 0600 임시 파일로 보내 다 도착했고 그사이에 바뀌지 않았을 때만 `crontab <파일>`로 설치하며, 백업은 이 컴퓨터에 남습니다. 연결이 끊기거나 시간이 초과되면 "결과를 확인하지 못함"으로 알립니다. 서버는 끊긴 뒤에도 설치할 수 있으니 잠시 뒤 `r`로 다시 읽으세요. 같은 계정을 다른 표기(별칭과 IP, `host`와 `host:22`)로 열면 서로 잠그지 않아, 동시에 쓰면 한쪽이 다른 쪽을 덮어쓸 수 있습니다.
- macOS에서 "Operation not permitted"가 나오면 시스템 설정 > 개인정보 보호 및 보안 > 전체 디스크 접근에서 터미널(또는 hdir.app)을 허용합니다.

### Scheduled jobs (crontab) pane

Scheduled jobs pane (leader `\ x e`, command palette `Scheduled jobs`, bind `cron` under `[keys.bind]`; no default key): your crontab in a tool window, with on/off, the schedule in words, the next run and the command, with the entry's comment dimmed as `# text` after the command (cut with `…` when narrow), and below them the comment of the chosen entry and the schedule as written. `/etc/crontab`, `/etc/cron.d` and systemd timers (Linux) follow, read-only. macOS and Linux; on Windows the pane only says it is not supported.

Keys: `a` add, `e` or Enter edit, `t` or Space on/off (off puts `#hdir-off# ` before the line), `d` delete (asks, Cancel by default; the one comment line naming the job goes with it), `r` reload, `f` switches the size, `q` or Esc close. The same actions are in the `\` menu of the pane (`[keys.leader_cron]`).

- The Comment field of the add and edit forms is the `# text` line just above the job. Editing changes only that line, emptying the field removes it, and a comment for a job without one goes just above the job. Of several comment lines only the nearest is edited (the ones above stay, and the next one up shows once the nearest is removed). A comment apart from the job by a blank line, a commented-out job or setting (`# 0 * * * * cmd`, `# A=1`) and Debian's column header are not the job's comment and are left alone; when such lines sit right above the job, the edit form says how many. The column header cannot be saved as a comment. When emptying the field would make the line above the job's comment, the question shows that line. A comment is one line without control characters or characters that are invisible or reorder text (the emoji joiner U+200D included); one that is not UTF-8 is not edited. Text that would read as a commented-out job or a setting (`0 * * * * rm x`, text starting with an `@` name cron knows (`@reboot @hourly @daily @midnight @weekly @monthly @yearly @annually`), `A=1`) is refused by both forms with the reason; put some text in front. Saving with the field emptied shows the line that will be deleted and asks first (Cancel by default).
- While a schedule is typed, its meaning and the next 3 runs are shown, or why it cannot be read. A `%` in a command starts its standard input; write `\%` for a percent sign. A newly typed command with a bare `%` is asked about once before it is saved (Cancel by default).
- Only the edited line changes, byte for byte. The exception: when the file does not end with a newline, installing any change (editing, switching or deleting another line too) adds one `\n` to the last line and leaves its other bytes alone, so that a line added later does not join it; nothing is written just to add it. Saving an edit that changes nothing writes nothing and says "Nothing changed". Enter moves to the next field and saves from the last one, Comment, in both forms. Right before writing, the crontab is read again and nothing is written if it changed; the old content is kept in `hdir/cron-backup/` in this computer's cache folder (0600, the last 20), installed with `crontab -`, then read back and checked. The backups keep the commands of deleted jobs too, **passwords in them included.**
- Two hdir take turns writing; if another one still writes the same crontab after 10 seconds, nothing is written and it says so. When the home or the backup folder is not owned by the running user (`sudo hdir`), backups go to `.cache/hdir/cron-backup` in that user's (root's) own home. There is no lock against `crontab -e` or other programs: what they change between the last check and the install is overwritten, and is not in the backup either.
- A crontab with a line ending in CR (or the two characters `\r`) or with a NUL byte is read-only: Debian 12 and Ubuntu 24.04 print a CR as `\r`, so writing it back would change it. Fix it with `crontab -e`.
- Status lines and the failure box name a job by its schedule only, never by comment or command. The pane title says whose crontab it is, and marks root.
- hdir cannot be quit while a write is under way (see "Quitting while jobs run" below).
- Empty content is never installed, except when you delete the last job.
- Lines hdir cannot read (such as `1~5` or `5-1`) are shown read-only.
- On a server (ssh) panel the crontab of the user you logged in as is edited the same way (system jobs are only read, sudo is never used), with next runs in the server's time. The new text is sent to a 0600 temp file on the server and installed with `crontab <file>` only when all of it arrived and the crontab did not change meanwhile; the backup stays on this computer. When the connection drops or time runs out, hdir says it could not confirm the result: the server may still install it, so read again with `r` in a moment. The same account opened under another name (an alias and an IP, `host` and `host:22`) does not share the lock: two writes at once may overwrite one another.
- On macOS, if you see "Operation not permitted", allow the terminal (or hdir.app) under System Settings > Privacy & Security > Full Disk Access.

**Quitting while jobs run** ("작업 중 종료" above). While something that quitting would cut short is running or waiting (the job queue, a background job that changes files, an archive being made, a permission or link change, an upload of an edited remote file, saving the ssh config, a crontab write), hdir cannot be quit or updated, whatever `confirm_quit` says. A window names the jobs; `X` cancels them all and quits (it asks once), Esc closes the window, `w` opens the job list. If a job has not stopped 5 seconds after it was told to, a red question asks whether to end hdir by force (Cancel by default). Signals end hdir without asking, and so do Quit from the macOS Dock and log-out for `hdir-gui`: running file jobs are cancelled and waiting ones dropped.

### Git 창

Git 창(리더 키 `\ x g`, 명령 팔레트 `Git`, `[keys.bind]`의 `git`으로 키를 정할 수 있고 기본 키는 없음): 활성 패널 폴더가 속한 저장소의 변경, 기록, 브랜치, stash를 도구 창에 보여 줍니다. 변경은 충돌, stage됨, 바뀜, 추적 안 함으로 묶고, 제목에 저장소, 브랜치, 원격보다 앞서거나(↑) 뒤처진(↓) 커밋 수, 병합·rebase 중인지를 적습니다. 파일을 stage하고 빼고, 커밋하고, 브랜치를 전환하거나 새로 만들고, 변경을 stash에 넣고 꺼낼 수 있습니다.

| 키 | 동작 |
|---|---|
| `g` `h` `b` `s` | 변경, 기록, 브랜치, stash 목록 (들어간 목록에서 같은 글자는 그 목록의 처음으로) |
| Enter | 파일은 차이 보기, 커밋과 stash는 파일 목록, 브랜치는 그 기록 (Esc로 돌아옴) |
| `t`, Space, F2 | stage 넣기/빼기. 묶음 제목에서는 그 묶음 모두 (변경 목록에서만) |
| `a`, F7 | "바뀜"의 파일 모두 stage. 추적 안 하는 파일은 넣지 않음. 브랜치 목록에서는 새 브랜치, stash 목록에서는 변경을 stash에 넣기 |
| `c` | 커밋: stage된 것을 제목과 본문을 써서 커밋 (변경 목록에서만) |
| `m` | 원격: fetch(`f`), pull(`l`), push(`p`) 중에서 고름. push는 어디로 무엇을 보낼지 보이고 다시 물음 |
| `n` | clone: 주소에서 저장소를 받아 패널 폴더 안의 새 폴더에 둠. 저장소가 아닌 폴더에서도 됨 |
| `u` | 브랜치 목록에서는 커서의 브랜치로 전환, stash 목록에서는 꺼내기 |
| `d`, F8 | 변경 목록에서는 변경 버리기, stash 목록에서는 stash 버리기 (먼저 물음) |
| `o` | 패널에서 그 파일로 가기 |
| `e` | 편집기로 열기 (변경 목록에서만) |
| `/` | 거르기: 경로, 커밋의 제목·작성자·해시, 이름 (읽어 둔 것 안에서. Enter 확정, Esc 지움) |
| `r` | 새로고침 |
| `f` | 전체 화면 전환 |
| `q`, Esc | 닫기 (Esc는 거르기, 들어간 목록, 창 순서로 닫음) |

- 같은 동작이 창 안에서 `\` 메뉴에도 있습니다(`[keys.leader_git]`, 목록 글자는 `"key_h"`처럼 적음). 들어가기와 차이 보기는 Enter입니다.
- 기록은 200개씩 읽고, 아래로 내려가면 이어서 읽습니다. 병합 커밋은 첫 부모와 비교합니다. 브랜치 목록의 `*`는 지금 브랜치, `+`는 다른 작업 폴더에서 쓰는 브랜치입니다.
- 저장소 밖을 가리키는 링크를 `e`로 열면 어디인지 보이고 먼저 묻습니다(기본은 취소).
- stage한 뒤 또 바꾼 파일은 두 묶음에 모두 나옵니다. stage됨의 diff는 HEAD와 stage를, 바뀜의 diff는 stage와 작업 폴더를 비교합니다. 충돌은 우리 쪽과 작업 폴더를 비교합니다.
- 창은 연 저장소에 머뭅니다. 패널에서 다른 저장소로 옮겨도 바뀌지 않으니 닫았다가 다시 여세요. 열 때, `r`, 편집기나 셸에서 돌아온 뒤에 다시 읽고 저절로 읽지는 않습니다.
- stage는 터미널의 git과 같게 훅과 필터를 실행합니다. 그래서 저장소에 훅이나 모르는 설정이 있으면 처음에 무엇이 실행되는지 보이고 묻습니다(기본은 취소, 설정의 값은 숨김). 허용은 보기의 허용과 따로 `git-write.toml`에 남고, 훅의 내용이나 설정이 바뀌면 다시 묻습니다. 훅이 부르는 다른 파일이 바뀐 것은 알 수 없습니다.
- 목록을 읽은 뒤 파일이 바뀌었으면 stage하지 않고 다시 읽습니다. 거르기를 했으면 보이는 파일만 넣습니다. 추적 안 하는 폴더는 안의 파일을 보이고 묻습니다.
- 커밋(`c`)은 브랜치, 파일 수, 작성자, 실행될 훅을 보이고 제목과 여러 줄 본문을 받습니다. Tab으로 `커밋` 버튼에 가서 Enter를 누릅니다. Esc로 닫거나 훅이 거절해도 쓴 글은 hdir를 끝낼 때까지 남고, `c`로 다시 엽니다. 폼을 연 뒤 stage한 것이나 브랜치가 바뀌었으면 커밋하지 않고 알립니다. 병합·rebase·cherry-pick·revert 중에는 터미널에서 하라고 알립니다. 폼에 없던 파일이 커밋에 들어갔으면(훅이 더했거나 다른 터미널에서 stage함) 이름을 알립니다.
- `편집기로`를 누르면 `$VISUAL`이나 `$EDITOR`로 글을 씁니다. 첫 줄이 제목입니다. 바로 돌아오는 편집기에는 기다리는 옵션을 주세요(`code --wait`). 커밋에 서명하는 저장소(`commit.gpgsign`)에서는 hdir 화면을 잠시 내리고 터미널에서 커밋하므로 암호를 물어도 됩니다. `hdir-gui`에서는 편집기와 서명하는 커밋이 [창 안의 작업 상자](#창에서-프로그램-쓰기)에서 돕니다.
- 브랜치 전환(`u`)은 묻지 않고 바로 합니다. 커밋하지 않은 변경은 그대로 따라가고, 덮어쓰게 되면 git이 거절하며 걸린 파일을 보입니다(강제하지 않음). 원격 브랜치에서 누르면 같은 이름의 로컬 브랜치를 만들어 따라가게 합니다. 새 브랜치(`a`)는 지금 커밋에서 시작합니다. git이 무시하는 파일도 덮어쓰지 않습니다. 저장소가 훅 폴더를 정했거나(`core.hooksPath`, husky 등) 훅이 작업 폴더 안의 파일이면 옮겨 갈 커밋의 훅이 실행될 수 있어 전환할 때마다 묻습니다. 어느 브랜치에도 없는 커밋을 떠나면 그 해시를 알립니다. 병합·rebase 등의 중간에는 전환하지 않습니다.
- 변경 버리기(`d`)는 지금 내용을 휴지통으로 옮긴 뒤 파일을 stage된(없으면 커밋된) 내용으로 되돌립니다. 추적 안 하는 파일과 폴더는 휴지통으로 가고, 폴더 안의 git이 무시하는 파일도 함께 가므로 따로 이름을 보여 줍니다. 휴지통에 넣지 못한 파일은 되돌리지 않습니다. stage한 변경, 충돌, 하위 저장소, Windows 네트워크 드라이브의 파일은 버리지 않습니다. 저장소의 훅은 실행하지 않습니다.
- stash에 넣을 때(`a`) 메시지를 묻고, 추적 안 하는 파일이 있으면 그것도 넣을지 묻습니다. 꺼내기(`u`)는 잘 되면 목록에서 지우고, 충돌하거나 문제가 있으면 남겨 둡니다. 바뀐 파일의 stage 구분은 돌아오지 않고("바뀜"으로 나옴, 새 파일은 stage된 채 나옴), 따로 stage해 둔 내용이 파일의 내용과 다르면 stash를 목록에 남겨 둡니다. git이 말없이 지우거나 덮어쓰는 경우(커밋된 파일의 자리에 추적 안 하는 것이 있을 때, 꺼낼 파일의 자리에 git이 무시하는 파일이 있을 때, assume-unchanged 표시)에는 넣거나 꺼내지 않고 걸린 파일을 알립니다. 버린 stash의 해시는 상태 줄에 나오고 한동안 `git stash apply <해시>`로 되살릴 수 있습니다. 안에 있는 다른 저장소는 넣지 않고 몇 개인지 알립니다. 하위 저장소를 꺼내 둔 저장소에서는 넣지 않고 터미널에서 하라고 알립니다. 훅을 묻는 규칙은 전환과 같습니다.
- fetch는 받기만 하고 파일과 브랜치를 바꾸지 않습니다. pull은 이 브랜치가 따라가는 원격 브랜치를 받아, 여기에만 있는 커밋이 없을 때만 이어 붙입니다(fast-forward). 갈라졌거나 바꾼 파일을 덮어쓰게 되면 합치지 않고 알립니다. 여기의 브랜치나 태그를 덮어쓸 수 있는 `remote.<이름>.fetch` 설정이 있으면 받지 않습니다. Windows에서 다른 컴퓨터의 공유 폴더(`//nas/…`)이면 처음에 주소를 보이고 묻습니다(그 컴퓨터가 내가 누구인지 알게 됩니다). `hdir-gui`에서는 묻지 않고 되는 로그인(ssh-agent, 저장된 비밀번호 등)이면 창에서 바로 하고, 비밀번호나 처음 보는 서버의 확인이 필요하면 [작업 상자](#창에서-프로그램-쓰기)에서 다시 해서 거기서 묻습니다.
- push는 원격 이름, 실제로 가는 주소 모두(로그인 정보는 가림), 커밋 수와 제목을 보이고 묻습니다. 기본은 취소이고 `y`가 push를 고릅니다. 창에서 본 커밋만 보내고, 묻는 사이 브랜치나 설정이 바뀌면 보내지 않습니다. hdir 화면을 잠시 내리고 git이 터미널에서 비밀번호 등을 직접 묻습니다. 강제 push, 태그, 원격 브랜치 삭제는 하지 않습니다. 원격에 여기 없는 커밋이 있거나, 따라가는 브랜치의 이름이 다르거나, 주소를 그대로 보여 줄 수 없으면 이유를 알리고 하지 않습니다. 첫 push 뒤에는 그 원격 브랜치를 따라가게 합니다. 원격이 여럿이고 정해지지 않았으면 고릅니다.
- clone(`n`)은 주소(`git clone …` 한 줄을 붙여 넣어도 됨)와 새 폴더 이름을 묻고 뒤에서 받습니다. 진행률이 보이고 그동안 hdir를 계속 쓸 수 있으며, Esc로 멈출지 묻습니다. 로그인하지 못했거나(비밀번호, 키, 저장된 로그인) 처음 보는 서버를 확인해야 할 때만 터미널(`hdir-gui`에서는 작업 상자)에서 다시 합니다. 끝나면 커서가 새 폴더로 가고, 창에 저장소가 없었으면 받은 저장소를 엽니다. 같은 이름이 이미 있으면 받지 않습니다. 하위 저장소는 받지 않고 받는 명령을 알립니다. 주소에 비밀번호나 토큰을 넣으면 git이 `.git/config`에 그대로 저장하므로 넣지 않는 것이 좋습니다. 이 컴퓨터의 폴더를 보는 패널에서만 됩니다.
- 충돌한 파일과 하위 저장소는 stage하지 않고 이유를 알립니다. 다른 git이 쓰는 중이면(`index.lock`) 알리기만 하고 잠금 파일을 지우지 않습니다.
- 오래 걸리면 걸린 시간과 마지막 출력(fetch와 push는 시간만, clone은 진행률)을 보이고, Esc로 멈출지 묻습니다. 창을 닫아도 끝까지 갑니다. hdir를 끝내면 멈춥니다. Windows에서 멈추면 `index.lock`이 남을 수 있고, 그때는 경로를 알립니다.
- 보기만으로 저장소가 정한 프로그램(필터, 훅, 서명, 외부 diff)이 실행되지 않게 합니다. 저장소 설정에 hdir가 모르는 키가 있으면 키 이름을 보이고 열지 묻습니다(기본은 취소, 값은 보이지 않음). 믿고 연 저장소는 설정 폴더의 `git-trust.toml`에 남고, 그 설정이 바뀌면 다시 묻습니다.
- 8 MiB가 넘는 파일과 git-lfs 파일은 비교하지 않고 이유를 보여 줍니다. 내려받지 않은 클라우드 파일은 내려받지 않고 빼고 보여 줍니다.
- 이 컴퓨터의 저장소만 됩니다. 서버·압축 패널에서는 안내만 나옵니다. `git`이 PATH에 있어야 합니다.

### Git pane

Git pane (leader `\ x g`, command palette `Git`, bind `git` under `[keys.bind]`; no default key): the changes, history, branches and stashes of the repository of the active panel's folder, in a tool window. Changes are grouped as conflicts, staged, changed and untracked. The title has the repository, the branch, how many commits it is ahead (↑) and behind (↓), and whether a merge or rebase is under way. Files can be staged and unstaged; staged changes can be committed; branches can be switched and made; changes can be stashed and taken out again.

Keys: `g` `h` `b` `s` the changes, history, branches and stashes (the same letter again goes back to the start of that list), Enter the diff of a file, the files of a commit or stash, or the history of a branch (Esc comes back), `t`, Space or F2 stage or unstage (on a heading, all below it), `a` or F7 stage every file under Changed (never untracked ones) or make a new branch or stash in their lists, `u` switch to the branch, or take out the stash, under the cursor, `d` or F8 discard the changes, or drop the stash, under the cursor (it asks), `c` commit what is staged, `m` fetch, pull or push, `n` clone an address into the panel's folder, `o` go to the file in the panel, `e` edit (staging and `e` in the changes only), `/` filter what was read by path, subject, author, hash or name, `r` reload, `f` switches the size, `[` `]` the list before and after, `q` or Esc close (Esc first clears the filter, then goes back up a list, then closes). The same actions are in the `\` menu of the pane (`[keys.leader_git]`, where a letter of the pane is `"key_h"`); going in and the diff are Enter.

- `m` opens a box: fetch (`f`), pull (`l`) or push (`p`); Cancel is chosen. A fetch changes no file and no branch. A pull gets the branch that this one follows and goes on to it only as a fast-forward: where both sides have commits, or a changed file would be written over, it says so and merges nothing. Nothing is fetched where `remote.<name>.fetch` could write over branches or tags here. On Windows a remote in a shared folder of another computer (`//nas/…`) is asked about once, with its address: that computer learns who you are. In `hdir-gui` all three work where nothing has to be typed (ssh-agent, a stored login); where git needs a password or a yes to a new server, it runs again in a [box in the window](#창에서-프로그램-쓰기) and asks there.
- A push shows the remote, every address it really goes to (without the login in it), and the number and subjects of the commits, and asks; Cancel is chosen, `y` picks the push. Only the commit you saw goes; if the branch or the settings changed meanwhile, nothing does. git gets the terminal and asks for passwords itself. There is no forced push, no tags and no removing of remote branches. It is refused, with the reason, when the remote has commits that are not here, the branch follows one of another name, or an address cannot be shown as it is. After a first push the branch follows the remote one. With several remotes and none set, you pick one.
- `n` clones: it asks for an address (a whole `git clone …` line can be pasted) and the name of the new folder in the panel's folder, also where there is no repository yet. It runs in the background with its percentage while you go on using hdir, and Esc asks whether to stop. Only when it could not log in (a password, a key, a stored login) or an unknown host has to be checked is it done again in the terminal (the work box in `hdir-gui`). Then the cursor goes to the new folder, and a pane that had no repository opens the new one. Nothing is done where the name exists. Submodules are not fetched; the command for them is shown. A password or token in the address is written to `.git/config` by git, so better leave it out. Only for a panel in a folder of this computer.
- The history is read 200 commits at a time, the next as you go down. A merge is compared with its first parent. In the branches `*` is the one checked out and `+` one that another work tree uses.
- `e` on a link that leads out of the repository shows where to and asks first, Cancel by default.
- A file changed again after staging is listed twice. Under Staged the diff is HEAD against the staged content, under Changed the staged content against the file, for a conflict our side against the file.
- The pane stays with the repository it was opened on: close and open it again for another one. It reads when opened, on `r`, and after an editor or shell gives the terminal back, never by itself.
- Staging runs hooks and filters, as git does in a terminal. When the repository has hooks or settings hdir does not know, it first shows what would run and asks, Cancel by default, the values of settings hidden. That yes is kept apart from the one for looking, in `git-write.toml`, and asked again when a hook or setting changes. A change of another file that a hook calls is not seen.
- Files that changed after the list was read are not staged; the list is read again. With a filter only the files shown are staged. For an untracked folder the files in it are shown first.
- A commit (`c`) shows the branch, the number of files, the author and the hooks that will run, and takes a title and a text of several lines. Tab goes to the `Commit` button, Enter presses it. After Esc, or when a hook says no, what you typed stays until hdir ends, and `c` opens it again. When what is staged or the branch changed since the form opened, nothing is committed and it says so. In the middle of a merge, rebase, cherry-pick or revert it asks you to use a terminal. Files in the commit that the form did not show (a hook added them, or another terminal staged them) are named after it.
- `u` switches at once, without a question. Changes that are not committed come along; where they would be overwritten git refuses, and the files are shown (it is never forced). On a branch of a remote it makes a local one of the same name that follows it. A new branch (`a`) starts at the commit checked out. Ignored files are not overwritten either. When the repository says where the hooks are (`core.hooksPath`, husky and the like), or they are files of the work tree, it asks before every switch, as those of the other commit may run. When you leave a commit that no branch has, its hash is told. No switch in the middle of a merge, rebase or the like.
- Discarding (`d`) moves what is there to the trash and puts the file back as it is staged (or committed). Untracked files and folders go to the trash, with the files that git ignores in a folder, which are named apart. What cannot go to the trash is not put back. Staged changes, conflicts, submodules and files on a Windows network drive are not discarded. No hook of the repository runs.
- A new stash (`a`) asks for a message, and whether untracked files go too when there are any. `u` takes a stash out and drops it when all went well; with a conflict or a problem it stays. Changes that were staged come back as changed only (new files come back staged); where a staged version differs from the file, the stash stays in the list. Where git would delete or overwrite something without a word (something untracked in the place of a committed file, an ignored file in the place of a stashed one, files marked assume-unchanged) nothing is done, and the file is named. The hash of a dropped stash is in the status line: `git stash apply <hash>` brings it back for a while. Other repositories inside are left out and counted. With a submodule checked out nothing is stashed from here. Hooks are asked about as for a switch.
- `Editor` opens the text in `$VISUAL` or `$EDITOR`; the first line is the title. Give an editor that comes back at once its option to wait (`code --wait`). Where commits are signed (`commit.gpgsign`) hdir leaves the screen for a moment and git commits in the terminal, so it can ask for a passphrase. In `hdir-gui` the editor, and a commit that is signed, run in a [box in the window](#창에서-프로그램-쓰기).
- A file in conflict and a submodule are not staged, and it says why. When another git is at work (`index.lock`) it only says so and never deletes the lock.
- When it takes long, the time and the last line of output (a fetch or a push: only the time, a clone: its percentage) are shown and Esc asks whether to stop. It goes on when the pane is closed, and is stopped when hdir quits. Stopping on Windows can leave an `index.lock`; hdir then shows where.
- Looking never runs a program the repository chose (filters, hooks, signatures, external diffs). When its settings have keys hdir does not know, it names them (never their values) and asks whether to open it, Cancel by default. A yes is kept in `git-trust.toml` in the settings folder and asked again when those settings change.
- Files over 8 MiB and git-lfs files are not compared; the reason is shown. Cloud files that are not downloaded are left out, not downloaded.
- Only repositories on this computer; a server or archive panel gets a message. `git` has to be on the PATH.

### 체크섬

리더 키의 체크섬·체크섬 비교와 속성 보기는 읽기 전후의 파일 ID, 크기, 수정 시각, 변경 시각(Unix), 읽은 양, 그리고 경로가 같은 파일을 가리키는지를 확인해, 어긋나면 SHA-256/MD5 대신 이유를 보여 줍니다(읽는 중의 chmod나 새 하드 링크도 변경으로 봅니다). 모든 변경을 잡지는 못합니다. 파일 시스템의 시각 해상도 안에서 같은 크기로 다시 쓴 경우, 속성을 캐시하는 네트워크 드라이브, Windows에서 수정 시각을 되돌려 놓은 같은 크기의 재작성은 놓칠 수 있습니다.

### Checksums

Checksum and compare checksums (leader key) and the properties window check the file id, size, modified time, change time (Unix), the number of bytes read, and that the path still leads to the same file; if anything is off, they show why instead of SHA-256/MD5 (a chmod or a new hard link during the read counts as a change). Not every change can be seen: a rewrite of the same size within the time resolution of the file system, network drives with cached attributes, and on Windows a rewrite of the same size with the modified time restored can be missed.

For a folder the properties window (Alt+I) also shows the total size of the files, the size on disk (not on Windows) and the number of files and folders, counted on a worker like the disk usage pane (links not followed, other file systems not entered, hard links once (on Windows once for each name), cloud folders below it and folders not downloaded left out and named; a cloud folder itself is counted); the numbers grow while `counting…` is shown, and closing the window stops the count. A folder on a server shows the one size its `du` gives. At most 4 local counts run at once, shared with the disk usage pane, and more wait for a free slot; each count can use several threads, and a count stuck on a dead mount holds its slot until hdir ends.

### 한 패널 (좁은 화면)

터미널 너비가 80칸보다 좁으면 활성 패널만 전체 너비로 보여 줍니다(80칸부터는 두 패널). 클래식 화면은 경로 줄 맨 앞에, 개발 모드는 패널 테두리 제목에 `1/2`(왼쪽) 또는 `2/2`(오른쪽)를 붙입니다. Tab으로 다른 쪽을 봅니다. 복사·이동의 대상은 그대로 안 보이는 쪽 패널이고 확인창에 대상 경로가 나옵니다. 창을 넓히면 두 패널이 폴더·커서·선택 그대로 돌아옵니다.

- `[ui] single_panel_width`: 이 너비보다 좁으면 한 패널(기본 80). `0`이면 너비로는 바꾸지 않고 늘 두 패널입니다.
- 이번 실행에서만 바꾸기: 리더 메뉴 `\ z p`(휴지통 보기는 `\ p`), 명령 팔레트, 동작 `panel_count`(기본 키 없음, `[keys.bind]`로 지정). 지금 보이는 개수의 반대로 바꾸며 저장하지 않습니다. `0`이어도 한 패널을 고를 수 있습니다.
- 빠른 보기는 60칸 이상이면 한 패널 옆 절반에 그대로 보입니다. 로그 따라가기는 한 패널일 때 전체 화면이 됩니다. 도구 창은 한 패널일 때 그 위의 가운데 창이고, 창 너비 80칸 미만이거나 높이 20줄 미만이면 항상 전체 화면입니다.
- 안 보이는 패널이 관련된 일: 반대 패널이 화면에 보이지 않을 때(한 패널, 또는 빠른 보기나 로그·디스크·모니터·Docker·서비스·예약 작업·Git 화면이 그 자리를 덮었을 때) 별칭에 `{other}`가 있으면 펼친 명령을 먼저 보여 주고 물어봅니다(기본 버튼은 실행). 체크섬 비교와 좌우 폴더 쌍 적용은 상태 줄에 두 쪽 이름을 보여 줍니다. 왼쪽/오른쪽 패널에 연결하면 그 쪽으로 먼저 옮깁니다.

### One panel (narrow terminals)

Under 80 columns only the active panel is shown, full width; from 80 both show. The path line (the box title in Dev mode) starts with `1/2` or `2/2`, and Tab shows the other one. Copy and move still go to the panel you do not see, and the question names the folder. Widening brings both back with folder, cursor and selection unchanged. `[ui] single_panel_width` sets the width (default 80; `0` never switches). `\ z p` (`\ p` in the trash view), the command palette or the `panel_count` action (no default key) picks one or two for this run. Quick view keeps its half beside the one panel from 60 columns; log follow takes the whole screen; a tool window is centred over the one panel, and full screen under 80 columns or 20 rows. When the other panel is not visible (one panel, or quick view or log follow in its place), an alias with `{other}` shows the expanded command and asks first.

### 내려받지 않은 클라우드 파일

OneDrive, iCloud Drive 같은 곳의 파일 중 내용이 이 컴퓨터에 없는 것(macOS dataless, Windows의 `RECALL_ON_DATA_ACCESS`·`RECALL_ON_OPEN`·`OFFLINE` 속성)은 읽는 것만으로 내려받기가 시작됩니다. 그래서 커서를 따라 저절로 읽는 곳은 이런 파일을 열지 않고 `내려받지 않은 클라우드 파일`(폴더는 `내려받지 않은 클라우드 폴더`)이라고만 보여 줍니다: 빠른 보기, 정보 열, 개발 모드 미리보기(앞뒤 항목 미리 읽기 포함; 파일·이미지 정보도 같은 읽기에서 나옵니다), 외부 미리보기 명령(`[[preview]]`, 실행하지 않음; macOS에서는 명령이 스스로 여는 파일도 내려받지 않게 시스템 설정으로 막음), 파일 찾기 결과의 미리보기, 내려받지 않은 압축 파일 안 항목의 미리보기. 직접 시킨 일(F3 보기, F4 편집, 복사·이동, 체크섬과 체크섬 비교)은 그대로 내려받습니다. 파일 내용 비교(Ctrl+K)는 예외로, 내려받지 않고 패널에서 F3로 먼저 열라고 알립니다. 파일 찾기의 내용 검색은 이런 파일을 읽지 않고 `내려받지 않아 검색 안 함`으로 따로 셉니다(이름 검색에는 나옵니다). 내려받지 않은 폴더는 목록을 읽는 것만으로 내려받아지므로 파일 찾기, 트리의 폴더 찾기, 파일 점프는 폴더 이름만 찾고 안에는 들어가지 않습니다. 들어가지 않은 폴더는 파일 찾기에서는 `내려받지 않아 검색 안 함`에, 나머지 둘에서는 `읽지 못함`에 셉니다(찾기를 시작한 폴더 자체는 읽습니다). 트리에서 모두 펼치기는 직접 시킨 일이라 그런 폴더도 읽습니다. 폴더 비교도 그런 폴더에 들어가지 않고 `?`로 두며, 한쪽에만 있어도 저절로 복사할 항목으로 고르지 않습니다. 폴더 비교의 내용 비교도 읽지 않고, 크기와 시간이 같으면 `=` 대신 `?`(확인 못 함)로 두며 상태 줄에 개수를 적고, 커서 줄이 그런 줄이면 이유도 보입니다(시간이 다르면 지금처럼 새로운 쪽을 표시). 다운로드 정리의 중복 검사는 이런 파일을 열거나 비교하지 않고 `[클라우드]`로 표시합니다. 속성 보기는 내용을 읽지 않고 알 수 있는 것만 보여 줍니다. Linux에는 이런 표시가 없어 해당하지 않습니다.

### Cloud files that are not downloaded

A file in OneDrive, iCloud Drive and the like whose content is not on this computer (dataless on macOS; the `RECALL_ON_DATA_ACCESS`, `RECALL_ON_OPEN` or `OFFLINE` attribute on Windows) is downloaded by the mere reading of it. So whatever reads on its own as the cursor moves does not open such a file and shows `cloud file, not downloaded` (`cloud folder, not downloaded` for a folder): quick view, the info column, the Dev mode preview (reading ahead included; file and image information comes from the same read), preview commands (`[[preview]]`, not run; on macOS a system setting also keeps the command itself from downloading files), the preview beside search results, and the preview of an entry of an archive that is not downloaded. What you ask for still downloads: F3, F4, copy and move, checksum and compare checksums. The exception is file compare (Ctrl+K), which does not download and says to open the file with F3 in the panel first. The content search of find files does not read such a file and counts it apart as `not downloaded, not searched` (a name search still finds it). The mere listing of a folder that is not downloaded downloads it, so find files, the folder search of the tree and the file jump find such a folder by its name and do not go into it. Find files counts it as `not downloaded, not searched`, the tree as `skipped` and the file jump as `not read` (the folder a search starts in is read). Expanding all of the tree is asked for, so it reads such folders too. Folder compare does not go into one either: its row is `?`, and it is not chosen for copying even when only one side has it. The content mode of folder compare does not read it either: with the same size and time the row is `?` (not known) instead of `=`, and the status line says how many, and says so of the row under the cursor (with different times the newer side is marked as usual). The duplicate finder of downloads cleanup never opens or compares it and marks it `[cloud]`. The properties window shows what is known without reading. Linux has no such mark, so none of this applies there.

### 정보 열 (넓은 화면)

클래식 화면에서 창이 충분히 넓으면(기본 180칸 이상) 두 패널 오른쪽에 정보 열이 하나 더 생겨 `왼쪽 패널 | 오른쪽 패널 | 정보 열` 세 칸이 됩니다. 너비는 창의 1/4이고 36~60칸 안으로 맞춥니다. 위쪽은 활성 패널 커서 항목의 미리보기(빠른 보기와 같은 읽기·캐시·작업 스레드를 쓰므로 화면이 멈추지 않음: 텍스트는 앞부분, 폴더는 파일·폴더 개수와 크기, 압축 파일 안의 파일과 원격 파일도 빠른 보기와 같음), 아래쪽은 지금 상황에 맞는 명령을 `키  이름` 한 줄씩 보여 줍니다. 명령은 선택한 항목이 있으면 복사·이동·삭제·압축·선택 반전·전체 선택 같은 선택용, 커서가 압축 파일이면 `압축 파일 열기`(Enter)·보기, 압축 파일 안에서는 `다른 패널로 풀기`(F5)처럼 읽기 전용 명령, 휴지통에서는 복원·영구 삭제·비우기이고, 그 뒤에 리더 키(`\`) 메뉴의 항목(`\ T` 휴지통, `\ V` 선택 ▸ ...)이 이어집니다. 키는 지금 키맵(사용자 설정 포함)의 첫 키이고 키가 없는 동작은 줄이 빠집니다. 칸이 모자라면 아래 줄이 잘립니다.

- `[ui] third_column`: `"auto"`(기본)는 창 너비가 `third_column_min_width`(기본 180) 이상일 때만, `true`는 120칸 이상이면 늘, `false`는 쓰지 않습니다. 120칸보다 좁으면 `true`여도 두 칸으로 두고, `third_column_min_width`를 120 아래로 줘도 120으로 칩니다. 기준보다 좁은 창에서는 화면이 예전과 똑같습니다.
- **필터·패턴 선택 안내와 `Tab` 자동완성**: 빠른 필터(`Ctrl+F` / `\ f`)나 패턴 선택(`+` / `-`)을 입력하는 동안에는 정보 열(명령 패널)이 평소 명령 대신 필터 문법(`ext:`, `kind:`, `>10M`, `newer:`, `;`)과 자동완성 후보를 보여 줍니다. `Tab` / `Shift+Tab`으로 조건 키워드·현재 폴더의 확장자(`ext:`)·파일/폴더 이름을 완성할 수 있고, 정보 열이 없는 좁은 화면에서는 상태줄에 후보가 표시됩니다(후보가 열린 상태에서 첫 `Esc`는 후보만 닫고 원래 입력을 복원하며, `Enter`는 후보를 확정한 뒤 다음 `Enter`로 적용합니다).
- 이번 실행에서만 켜고 끄기: 동작 `third_column`(리더 메뉴 `\ z t`, 명령 팔레트, 기본 키 없음; `[keys.bind]`의 `third_column`으로 키를 줄 수 있음). 끄면 `false`, 켜면 `true`처럼 동작합니다(좁은 창에서 켜면 넓힐 때까지 보이지 않는다고 알림).
- 정보 열은 두 패널 화면(클래식)에서만 나옵니다. 뷰어·트리·도움말 화면·검색 결과·파일 점프·파일/폴더 비교·이름 일괄 변경 같은 전체 화면이 덮는 동안, 로그 따라가기나 도구 창이 패널 자리를 쓰는 동안, 개발 모드에서는 보이지 않고 미리보기도 읽지 않습니다(뷰어는 닫으면 같은 파일을 다시 읽지 않도록 읽은 결과만 들고 있습니다). 휴지통 보기(패널 안)에서는 보이며 복원·영구 삭제 명령을 보여 줍니다.
- 활성 패널이 원격(ssh)이면 정보 열은 파일을 읽지 않고(커서를 멈출 때마다 서버를 부르지 않도록) 명령만 열 전체 높이로 보여 줍니다(폴더 위키가 있는 경우에는 위쪽에 위키를 보여 줌). 원격 미리보기는 Ctrl+Q(빠른 보기)로 켭니다.
- **서버·폴더별 공용 위키**: 서버의 공용 위키 폴더(기본 `/var/lib/hdir/wiki`, `[[servers]]`의 `wiki_dir`로 서버별 지정 가능; 이 컴퓨터는 기본 `<설정 폴더>/wiki`, 전역 `wiki_dir`로 변경 가능)에 마크다운 문서를 두면 해당 폴더에 들어갔을 때 자동으로 읽혀 보입니다. 매핑은 1:1로 `/`는 `index.md`, `/etc/nginx`는 `pages/etc/nginx.md`(Windows 로컬 `C:\Work`는 `pages/C/Work.md`)이며, 위키 안의 심볼릭 링크(파일·중간 폴더 모두)는 읽지 않습니다. 한도는 문서당 256 KiB, 목차 2,000개, `pages/` 아래 12단계 깊이, 파일명 255바이트(폴더명 252바이트)입니다(한도를 넘거나 일부 하위 폴더를 읽지 못하면 위키 상자 아래에 `목차 일부만 읽음`을 표시). 그 폴더 자체의 문서가 있으면 경로 줄에 `[W]`가 붙고 정보 열 맨 위에 위키 상자가 나오며(커서가 있는 파일의 미리보기는 그 아래에 최소 절반 이상 유지됨), 직접 문서가 없고 상위 폴더나 루트 `index.md` 문서만 있으면 경로 줄에 흐린 `[w]`만 붙고 미리보기가 비어 있을 때(원격 패널, 빠른 보기 중, 커서가 `..`일 때 등)만 본문을 보여 주어 파일 미리보기 자리를 뺏지 않습니다. 문서 본문은 다른 사용자가 작성한 글일 수 있으므로 ANSI·제어문자·방향 바꿈 문자를 걸러 표시하며, 외부 링크·그림을 자동으로 열거나 내려받지 않고 `[[경로|이름]]` 링크는 실제 경로를 함께 드러냅니다. `sh`가 없는 서버(Windows 서버 등)의 위키는 SFTP로 **읽기만** 합니다: Windows 서버의 기본 폴더는 그 PC의 hdir이 자기 위키를 두는 `AppData\Roaming\hdir\wiki`이고(`[[servers]]`에 `wiki_dir = 'D:\위키'`처럼 작은따옴표로 적을 수 있음), `/C:/Work`의 문서는 `pages/C/Work.md`입니다. 폴더 1,000개, 15초까지만 읽습니다. 쓰기(`a`·`e`·`d`)는 누가 쓸 수 있는 폴더인지 SFTP로는 확인할 수 없어 막아 두었으니, 위키 폴더의 `.md`를 패널에서 편집하세요. UTF-8이 아닌 문서는 읽지 않고 알려 줍니다. 열린 서버 패널(세션)마다 위키 목차를 읽는 명령(`find ... -print0`)이 한 번 실행되고(5분마다 갱신되어 한 시간에 12번, 또는 `Ctrl+R` 새로 고침 시 즉시 갱신), 문서가 있는 폴더를 열 때 그 문서를 한 번 읽습니다(같은 폴더에 머무는 동안에는 다시 읽지 않고, 읽기에 실패한 문서는 10초·60초·5분 간격으로 재시도하며, 1분 지난 뒤 다시 들어가거나 `Ctrl+R`을 누르면 새로 읽음). 위키 폴더에 읽기 권한이 없으면 배지가 나오지 않으므로 `\ x W`(또는 명령 팔레트의 `위키`)로 위키 도구 창을 열어 사유(권한 없음, 스캔 지연·응답 없음 등)를 확인하거나 `ls -ld <wiki_dir>`로 확인하세요(잘못된 상대 경로 등을 적으면 경고와 함께 해당 위키가 꺼짐). 위키 도구 창(`\ x W`)은 파일 패널 옆에 열리며(80열 미만은 전체 화면) `[`/`]`로 본문·목차 탭을 오갑니다. 본문에서는 `/` 찾기·`n`/`N` 다음·`m` 원문 전환·상하좌우 스크롤을, 목차에서는 `/` 필터·`Enter` 본문 열기(고정 표시, `Esc`로 고정 해제)·`o` 해당 폴더로 이동을 지원합니다. 두 탭 모두 `a`(F7) 현재 폴더 새 문서 작성, `e`(F4) 편집(상위 폴더 문서를 보고 있으면 그 상위 폴더 경로를 명시), `d`(F8·Delete) 삭제(서버는 빨간 영구 삭제 확인 창, 로컬은 휴지통으로 이동, 취소 기본 선택)를 지원하며, 편집 중 충돌이나 저장 실패·강제 종료 시 작성한 초안 파일을 지우지 않고 경로를 알려 줍니다. 쓰지 않으려면 전역 `wiki = false`(로컬·원격 모두 끔), 전역 `wiki_dir = ""`(로컬만 끔), 또는 `[[servers]]`에 `wiki_dir = ""`(그 서버 또는 `match` 규칙에 맞는 서버만 끔)를 적으면 명령을 보내지 않습니다. (In English: shared folder/server Markdown wiki pages live under `/var/lib/hdir/wiki` on remote servers by default — overridable via `wiki_dir` in `[[servers]]` — and `<config_dir>/wiki` locally (`wiki_dir` at top level). Mapping is strict 1:1: `index.md` maps to `/` and `pages/<rel>.md` maps to `/<rel>` (`pages/C/Work.md` for `C:\Work` on Windows); symlinks anywhere inside `wiki_dir` are not read. Limits: 256 KiB per page, 2,000 indexed pages, depth 12 under `pages/`, and 255-byte filenames (252-byte folder names); truncated or partially unreadable indexes show `some of the index could not be read` on the wiki box. An exact folder match adds `[W]` to the path bar and shows a `Wiki` box above the preview (leaving at least half of the upper area for the cursor preview); an inherited ancestor/root match adds a dim `[w]` and shows its body in the info column only when the preview is empty. Untrusted Markdown is sanitized against ANSI/controls/BiDi characters, external links/images are never opened or fetched, and `[[path|name]]` always reveals `path`. The wiki of a server without `sh`, such as a Windows server, is **only read**, over SFTP: on a Windows server the default folder is `AppData\Roaming\hdir\wiki`, where hdir on that PC keeps its own (or set `wiki_dir = 'D:\wiki'`, in single quotes, in `[[servers]]`), and `/C:/Work` is documented by `pages/C/Work.md`. At most 1,000 folders are read, within 15 seconds. Adding, editing and deleting (`a`, `e`, `d`) are refused there because SFTP cannot tell safely who may write in the folder: edit the `.md` in its folder in the panel instead. A page that is not UTF-8 is told, not shown. Each opened server panel runs one background TOC scan (`find ... -print0`, refreshed every 5 minutes — 12 lists per hour while open — or on `Ctrl+R`), and each visited documented folder reads its page once (no further page reads while staying in the same folder — a page that failed to read retries after 10 s, 60 s, then every 5 minutes — and re-reads on re-entry after 1 minute or on `Ctrl+R`). If `wiki_dir` lacks read permission no badge is shown — open the Wiki tool window (`\ x W` or `Wiki` in the command palette) to see diagnostics (disabled, scanning/unresponsive drive, permission denied, or read error) or check folder permissions/`wiki_dir` in `config.toml` (invalid/relative `wiki_dir` warns and disables that wiki). The Wiki tool window opens beside the files (full screen under 80 columns) with Body and Index tabs (`[`/`]`): Body supports `/` search (`n`/`N`), `m` raw toggle, and scrolling; Index supports `/` filter, `Enter` to open and pin a page (`Esc` unpins before closing), `o` to jump the panel to that folder, and `r`/`F5` to refresh. Both tabs support `a` (`F7`) to add a new page for the current folder, `e` (`F4`) to edit (naming the parent folder when editing an inherited page), and `d` (`F8`/`Delete`) to delete (red permanent-delete confirmation on servers, local trash on this computer, Cancel selected by default); on conflict, save failure, or forced quit, the edited draft file is kept and its path is reported. Set `wiki = false` globally or `wiki_dir = ""` globally/per-server to send no wiki commands.)
- 압축 파일 안이나 찾기 목록처럼 그 자리에서 거절되는 명령(압축·새 폴더·이름 변경 등)은 상황 줄과 `\` 항목에서 빠지고, 안의 명령이 모두 거절되는 묶음도 빠집니다. 커서가 `..`이면 복사·이동·삭제 같은 줄을 보이지 않고, `다른 패널로 풀기`는 반대편이 로컬 폴더일 때만 나옵니다.
- 빠른 보기(Ctrl+Q)가 켜져 있으면 같은 미리보기가 반대편 패널에 이미 있으므로 정보 열은 명령만 보여 주고 열 전체 높이를 씁니다.
- 마우스를 쓸 수 있습니다. 터미널에서 다른 점(글자 고르기, iTerm2 설정, 끄기)은 [마우스 쓰기](#마우스-쓰기)에 있습니다.

속성 보기(Alt+I / Alt+Enter): 커서 항목 하나(선택 항목이 아니고 `..`는 제외)의 속성을 가운데 팝업으로 보여 줍니다. 열자마자 목록이 이미 아는 값(종류, 크기, 수정 시각, 권한)을 먼저 그리고 `읽는 중…`을 붙이며, 작업 스레드가 나머지를 읽어 오면 표를 채웁니다(UI 스레드는 파일을 읽지 않습니다). 로컬 파일은 이름·전체 경로·종류(일반 파일은 앞 4 KiB로 텍스트/이미지/바이너리 등 구분)·크기(바이트와 단위)·수정/접근/생성/변경(ctime) 시각·권한(8진수와 `-rw-r--r--`)·소유자·그룹·하드 링크 수·아이노드를 보이고(Windows는 권한·소유자·그룹·하드 링크 수·아이노드·변경 시각 대신 읽기 전용/숨김/시스템/보관 속성), 심볼릭 링크는 링크에 적힌 대상, 실제 경로, 상태(정상/깨짐/순환), 대상의 종류와 크기를 더합니다. FIFO나 소켓은 열지 않고 종류만 봅니다. 원격(SSH) 패널은 열자마자 목록이 아는 값을 보이고, 이어서 서버에서 `stat`(GNU `-c` 또는 BSD `-f`)을 한 번 실행해 권한·소유자와 그룹(이름과 번호)·크기·수정/접근/변경/생성 시각·링크 수·아이노드·링크 대상과 상태·`file`이 있으면 MIME 유형을 채웁니다(워커 스레드, 명령은 `sh -c`로 감싸 fish·csh 로그인 셸에서도 같음; 실패하면 목록 값을 두고 이유를 안내). 압축 파일 안의 항목은 목록이 아는 값만 보여 주고 모르는 값의 행은 빼며, 읽는 중 닫거나 다른 항목을 열면 늦게 온 답은 버립니다. 로컬 zip·tar·tar.gz·7z·egg 파일 위에서는 항목 수(파일·폴더·링크)·압축 전/후 크기·압축률·가장 큰 항목을 더하고(압축 후 크기·압축률은 zip·tar.gz·7z·egg만, 앞쪽 5만 항목과 풀린 크기 1 GiB까지만 읽고 넘으면 `(앞쪽 항목만 읽음)`으로 표시, 256 MiB가 넘는 tar는 읽지 않음, zip 중앙 디렉터리가 64 MiB를 넘으면 읽지 않고 이유를 안내). 끝 기록(zip64 포함)이 항목 수·디렉터리 크기 한도를 넘는다고 적힌 조작된 zip은 속성 보기뿐 아니라 열어 보기에서도 거절합니다. 이름과 링크 대상의 제어 문자는 `?`로 바꾸고 긴 값(경로 등)은 여러 줄로 줄바꿈해 전체를 보여 주고(한 값은 512칸까지, 넘으면 `…`), 내용이 길면 ↑↓ / PageUp / PageDown / Home / End로 스크롤합니다. 아직 내려받지 않은 클라우드 파일은 읽으면 내려받기가 시작되므로 내용·체크섬·압축 파일 통계·확장 속성을 읽지 않고 종류에 `내려받지 않은 클라우드 파일`이라고 보입니다. 폴더는 종류 아래에 안에 든 것 전체의 `크기`(파일 길이의 합), `디스크 사용`(할당된 블록, Windows에는 없음), `항목`(`파일 1,234 · 폴더 56`)을 더합니다. 작업 스레드가 디스크 사용량 창과 같은 방식(링크는 따라가지 않고, 다른 파일 시스템은 들어가지 않으며, 하드 링크는 한 번만. Windows에서는 이름마다)으로 세고, 그동안 숫자가 늘며 `계산 중…`이 붙습니다. 읽지 못한 폴더, 건너뛴 파일 시스템, 제외한 클라우드 폴더(`클라우드 폴더 N개 제외`, 디스크 사용량 창과 같은 규칙)는 세기가 끝난 뒤 아래에 줄을 더해 알립니다. 창을 닫거나 다른 항목을 열면 세기를 멈춥니다. 로컬 폴더의 계산은 디스크 사용량 창과 합쳐 동시에 4개까지이며 넘으면 자리가 날 때까지 기다립니다. 원격 폴더는 서버의 `du`로 세어 크기 하나만 보입니다(GNU·BusyBox는 `디스크 사용`, BSD·macOS는 `크기`, 항목 수 없음). Esc, Enter, 같은 키로 닫고 열려 있는 동안 다른 키는 패널로 가지 않습니다. 네트워크 마운트처럼 느린 곳을 읽는 요청이 멈춰도 스레드가 쌓이지 않도록 읽기 스레드는 동시에 2개까지만 만들며, 가득 차면 목록의 값만 보여 주고 `자세한 정보를 읽는 중인 이전 요청이 끝나지 않음`이라고 알린 뒤, 자리가 나면 알아서 읽기 시작합니다. 확장 속성(macOS·Linux 로컬)은 `xattr 이름` 행으로 값 크기와 짧은 글자 값을 보이고(32개까지, 나머지는 개수만; 링크는 따라가지 않음), macOS의 `com.apple.quarantine`은 값 그대로, `kMDItemWhereFroms`는 URL 목록으로 풀어 보입니다. Windows의 대체 데이터 스트림은 아직 보여 주지 않습니다. 키는 `[keys.bind]`의 `properties`로 바꿀 수 있고, Windows Terminal은 Alt+Enter를 전체 화면 전환에 써서 앱에 전달하지 않을 수 있으니 거기서는 Alt+I를 쓰세요.

폴더 비교·선택 복사(Ctrl+Y / Alt+Y, F9 메뉴): 왼쪽 패널의 폴더와 오른쪽 패널의 폴더를 상대 경로로 맞춰 비교하고 전체 화면 결과 목록을 보여 줍니다. 비교는 작업 스레드에서 하며(`비교 중… N개 훑음`) Esc를 누르면 멈춥니다(한 번 더 누르면 닫기). 각 줄은 `왼쪽 이름·크기·시간 | 기호 | 오른쪽 이름·크기·시간`이고 기호는 `→` 왼쪽에서 오른쪽으로 복사(왼쪽에만 있음·왼쪽이 새로움), `←` 반대 방향, `=` 같음, `≠` 시간은 같은데 크기나 내용이 다름(기본은 아무것도 안 함), `!` 한쪽은 파일이고 다른 쪽은 폴더·링크이거나 이름이 모호함(복사하지 않음), `?` 확인 못 함(복사하지 않음), `·` 사용자가 건너뛰기로 한 줄입니다. 한쪽이 들여다보지 못한 폴더(읽을 권한 없음, 다른 파일시스템, 한쪽에서만 숨김)는 반대쪽에 같은 폴더가 있으면 안의 항목을 비교하지 않고 폴더 하나가 `?` 줄이 됩니다. 비어 있는 것으로 오해해 새 파일을 덮어쓰는 일을 막기 위해서이며 그 줄은 계획도 방향 지정도 할 수 없습니다. 비교하려는 폴더 자체를 읽지 못하거나 두 폴더가 같거나 한쪽이 다른 쪽 안에 있으면 목록 없이 이유만 보여 줍니다. 한쪽에만 있는 폴더(또는 파일과 이름이 겹친 폴더)는 안의 항목을 따로 펼치지 않고 전체 크기를 붙인 한 줄로 나오며, 복사하면 폴더 전체가 복사됩니다. 양쪽에 다 있는 폴더는 줄이 없고 그 안의 항목이 줄이 됩니다.

판정은 기본적으로 크기와 수정 시간입니다. 시간이 2초 이내로 차이 나면 같은 시간으로 봅니다(FAT·SMB의 2초 단위 때문). FAT에서 서머타임이 바뀌는 날짜 전후의 파일은 1시간 어긋나 새것으로 나올 수 있으며 이 기능은 그것을 보정하지 않습니다. `c`로 내용 비교를 켜면 크기가 같은 파일은 바이트를 비교해, 같으면 시간이 달라도 `=`, 다르면 시간이 같을 때 `≠`, 다를 때 더 새로운 쪽으로 판정합니다. 읽지 못한 파일은 시간으로 판정합니다. `s`는 하위 폴더 포함(기본 켬; 끄면 최상위 파일만 비교), `.`는 숨김 항목 포함(처음에는 활성 패널의 숨김 설정을 따름)이며 바꾸면 다시 비교하고 계획은 초기화됩니다. 이름은 macOS·Windows에서 대소문자를 무시하고(macOS는 NFC/NFD도 같게), Linux에서는 구분하되 철자가 똑같은 이름끼리 먼저 짝지은 뒤 남은 것만 접어서 짝짓습니다(`a.txt`·`A.txt` 대 `A.txt`에서 `A.txt`는 정확히 짝지어짐). 짝짓기는 폴더 단계마다 하며 항목은 짝지어진 폴더 안에서만 짝이 됩니다(`A/x`가 `a/x`와 섞이지 않음). 접으면 같아지는 이름이 여럿인데 정확히 맞는 짝이 없는 이름, 정확히 짝지어진 이름과 접으면 같아져 서로 덮어쓸 수 있는 이름, 한쪽에만 있지만 접으면 같아지는 이름 둘 이상은 `!`로 두고 복사하지 않습니다(그런 폴더는 안의 항목을 펼치지 않고 한 줄). 대소문자를 구분하는 Linux 볼륨에서 exFAT·SMB 공유처럼 대소문자를 구분하지 않는 쪽과 비교할 때 이런 경우가 나올 수 있습니다. 폴더 링크는 따라 들어가지 않고 링크는 가리키는 경로 문자열로 비교하며, FIFO·장치 파일은 열지 않고 건너뜁니다(`읽지 못함`으로 셈). 다른 파일시스템(마운트)의 폴더는 안으로 들어가지 않고 위의 `?` 줄이 됩니다(Unix. Windows에는 장치 확인이 없지만, 접합점은 링크로 보아 들어가지 않음). 원격 패널·휴지통 보기에서는 아직 지원하지 않습니다.

위 헤더에 그룹별 개수와 복사 크기(복사 크기는 보이는 줄만 셈; `1` 왼쪽만 · `2` 오른쪽만 · `3` 같음 · `4` 새것 · `5` 다름 — 이 숫자 키로 그룹을 숨기거나 보임, 숨긴 그룹은 괄호로 표시)와 방향별 복사 개수·바이트가 나옵니다. 줄마다 계획이 있고 처음에는 상태에서 정해집니다. `→`/`←`(vim 프리셋은 `l`/`h`)로 방향을 바꾸고(그쪽에 원본이 없거나 같음·`!` 줄은 안내만), Space는 건너뜀 전환, `=`/Delete는 계획 지우기입니다. F5 또는 Enter를 누르면 확인 대화상자(방향별 개수와 크기)가 나옵니다. 숨긴 그룹의 줄은 복사하지 않으며 대화상자에 그 개수가 나옵니다. 크기는 숨김·마운트된 폴더의 내용만큼 늘 수 있습니다. 확인하면 화면이 닫히며 계획한 파일이 F5 복사와 같은 작업 하나로 복사됩니다. 진행률·취소(Esc)·덮어쓰기 질문(이미 있는 파일은 하나씩 묻고 `모두 덮어쓰기`도 가능)이 그대로 동작하고, 비교한 뒤 크기·수정 시간·종류가 달라진 줄(원본이 지워진 경우 포함)은 복사 직전에(항목마다, `모두 덮어쓰기` 뒤에도) 확인해 건너뛰고 `비교 뒤 바뀜 N개 건너뜀`으로 알리며 작업 전체는 중단되지 않습니다. 한 폴더의 복사가 실패해도 나머지는 계속하고 끝에 실패를 알립니다(취소하면 모두 멈춤). 끝나면 양쪽 패널을 다시 읽으며 패널의 선택 표시는 건드리지 않습니다. 복사는 원본의 수정 시간을 그대로 옮기므로 다시 비교하면 `=`가 됩니다. 이 기능은 복사만 하며 어떤 파일도 지우지 않고(양쪽을 같게 맞추는 삭제 없음), 복사는 F5와 같이 되돌리기(Ctrl+Z) 대상이 아닙니다. 키는 `[keys.dircompare]`로 바꿀 수 있습니다(`dir_to_right`, `dir_to_left`, `dir_skip`, `dir_clear`, `dir_apply`, `dir_show_only_left` 등).

디렉터리 트리(Alt+F10): 활성 패널 폴더까지 펼친 트리가 열립니다. 서버 패널(ssh·SFTP)에서는 그 서버의 폴더가 나옵니다. 지금 폴더까지의 길과 펼친 폴더만 서버에서 읽고, 검색(`/`)은 펼친 폴더에서만 하며, 모두 펼치기(`*`)는 500개 폴더에서 멈추고 위에서 펼칠 때 `/proc`·`/sys`·`/dev`에는 들어가지 않습니다. 즐겨찾기·최근 방문·드라이브 목록은 이 컴퓨터의 것이라 서버의 트리에는 없습니다(Windows 서버의 드라이브는 `/` 아래에 나옵니다). 아래는 이 컴퓨터의 트리입니다. 왼쪽 위 칸에는 즐겨찾기(라벨이 있으면 라벨과 경로), 왼쪽 아래 칸에는 최근 방문한 폴더(지금 폴더를 빼고 최근 10개), 오른쪽 칸에는 트리가 나옵니다. Tab(`[keys.tree]`의 `switch_panel`)으로 트리 → 즐겨찾기 → 최근 방문 순서로 칸을 옮기며, 제목에 적힌 키(F11, F12 등 패널에서 두 목록을 여는 키)로 그 칸에 바로 갈 수도 있습니다. 칸마다 커서 자리를 기억합니다(즐겨찾기·최근 항목에 잠시 머물러 트리가 동기화되면 트리 칸의 커서는 그 폴더로 옮겨집니다). 즐겨찾기나 최근 폴더에서 Enter는 그 폴더로 이동하고, 커서를 잠시 멈추면(약 200ms) 포커스를 유지한 채 오른쪽 트리가 그 폴더를 임시로 펼쳐 굵은 밑줄로 위치를 보여 줍니다(다른 항목으로 옮기면 지나가며 열린 가지는 다시 닫히고, Tab이나 →로 트리로 옮기면 그대로 유지; 숨김 폴더나 링크를 지나는 길도 보임; 없어진 폴더나 아직 내려받지 않은 클라우드 폴더는 다시 읽지 않음; Windows에서 다른 드라이브의 폴더는 안내만). ↑↓는 칸 안에서만 움직이되 즐겨찾기의 끝과 최근 방문의 처음은 이어집니다. 목록이 비어 있으면 그 칸은 나오지 않습니다. 화면이 72칸이나 12줄보다 작거나, 검색 중에 일치 목록을 놓을 자리가 모자라면 칸을 나누지 않고 트리 위에 한 목록으로 이어 보여 줍니다(이때는 ↑로 올라가 고를 수 있음). `hdir-gui`에서는 어느 칸의 줄이든 눌러 고르고 두 번 눌러 이동합니다. 트리 칸의 커서는 줄 전체가 아니라 트리 연결선·표시(`[+]`/`[-]`)를 원래 색으로 둔 채 폴더 이름(`★` 포함) 영역만 강조합니다(폭이 좁아 이름이 보이지 않으면 줄 끝 칸을 강조). (In English: on a server panel (ssh, SFTP) it is the tree of that server: only the way down to the panel's folder and the folders you open are read, `/` searches the opened folders only, `*` stops at 500 folders and does not enter `/proc`, `/sys` and `/dev` from above, and there are no favorites, recent folders or drives. On this computer the tree has a box for the favorites and one for the recent folders at its left. Tab goes from box to box, Enter goes to the folder, resting the cursor on a place (~200 ms) previews its path in the tree with a bold underlined mark and moves the tree box's cursor there while closing branches opened only by passing (Tab or → keeps it open; missing or undownloaded cloud folders are not read), and → opens it in the tree. On a screen under 72 columns or 12 lines they are one list above the tree. In the tree pane, the cursor highlights only the folder label — `★` and name — leaving the connector lines and `[+]`/`[-]` mark in the row's normal colour; when the pane is too narrow for the name, the last cells of the row are highlighted so the cursor stays visible. Press `u` (or `Alt+F1`/`Alt+F2`, rebindable via `locations` in `[keys.tree]`) to open the drive/volume picker; with only one drive a notice is shown instead, and while searching `u` types into the search query.) ↑↓로 이동, →/`+`로 펼치기, ←/`-`로 접기(접혀 있으면 상위로), Backspace로 상위 폴더로 한 번에(열려 있는 폴더에서도 접지 않고 커서만 올라감; 뿌리나 즐겨찾기·최근 행에서는 아무 일도 없음. 키는 `[keys.tree]`의 `parent`), `\`(또는 Home, 한글 자판의 `₩`)로 최상위 폴더로(즐겨찾기·최근 행에서도; 키는 `home`), `u`(또는 패널의 드라이브 키 `Alt+F1`/`Alt+F2`, `[keys.tree]`의 `locations`)로 드라이브·볼륨을 고릅니다(드라이브가 하나뿐이면 목록 대신 안내만 표시; Linux·macOS에서는 같은 트리 안의 마운트 폴더로 이동하고, Windows에서는 트리 뿌리를 그 드라이브로 바꿉니다. 응답하지 않는 드라이브를 골라도 열려 있는 트리는 닫히지 않으며, 검색 입력 중에는 `u`가 글자로 들어갑니다), Enter로 그 폴더로 이동, Esc로 취소합니다. 이 키들은 맨 아래 줄에 나오며, 폭이 모자라면 덜 쓰는 것부터 줄입니다. 폴더 앞에는 `[+]`(닫힘)·`[-]`(열림) 표시가 붙고, 열려 있지만 안에 폴더가 없으면 표시가 비며, 폴더 링크는 펼치지 않습니다(` →` 표시). 다만 트리를 연 폴더로 가는 길 위의 링크는 보통 폴더처럼 `[+]`/`[-]`로 표시되고 ←, `*`, `_`도 됩니다(상위 폴더에서 `*`를 누르면 그 링크 안은 펼치지 않으니 그 링크 폴더에서 누르세요). `icons`가 켜져 있으면(아래 `icons` 참고) `[+]`·`[-]` 대신 Nerd Font의 더하기·빼기 네모(U+F0FE·U+F146)가 같은 폭으로 나옵니다. `*`는 커서가 있는 폴더 아래를 전부 펼치고 `_`는 그 아래를 전부 접습니다(트리의 뿌리는 파일시스템 루트이므로 커서 폴더 아래만 대상이며, 즐겨찾기·최근 행이나 링크에서는 안내만 나옵니다). 전체 펼치기는 작업 스레드 하나가 폴더를 너비 우선으로 읽으며 결과를 모아서 보내고, 읽은 폴더 수가 아래 줄에 나옵니다. 숨김 폴더는 활성 패널의 숨김 설정을 따르고, 링크와 다른 파일시스템(마운트)의 폴더는 따라 들어가지 않고(Unix; 들어가도 되는 곳은 시작 폴더·그 상위 폴더·커서 폴더가 있는 곳이며, macOS에서 `/System/Volumes/Data`는 `/Users` 등과 같은 폴더라 위에서 내려올 때 한 번 더 들어가지 않습니다), 읽을 수 없는 폴더는 오류 줄로 두고 계속합니다. 한 번에 최대 10,000개 폴더까지 읽고, 읽으며 나열한 하위 폴더가 모두 100,000개를 넘어도 거기서 멈추며(`N개에서 멈춤`; 멈춘 까닭이 폴더 수 한도인지 나열한 하위 폴더 한도인지 줄에 한도 값과 함께 나옴), 읽지 못한 폴더는 `[+]`로 닫힌 채 남습니다. 작업 스레드가 UI보다 앞서 가면 한정된 대기열에서 기다리고(UI는 한 틱에 폴더 512개까지만 반영), 대기열을 비우면(Esc) 풀려납니다. Esc는 먼저 전체 펼치기를 멈추고(트리는 그대로) 한 번 더 누르면 닫습니다. 트리를 닫거나 다시 열면 작업도 멈추고 대기 중이던 읽기도 버립니다. 응답하지 않는 마운트를 읽다 멈춘 작업은 기다리지 않고 버리며, 그런 작업이 둘 남아 있는 동안은 `*`를 거절합니다(파일 찾기도 같은 둘에 포함되어, 자리가 날 때까지 결과 화면에서 기다립니다). 전체 펼치기 중에 손으로 접은 폴더는 다시 열리지 않고, 손으로 펼치는 것도 그대로 됩니다. `_`는 커서 폴더와 그 아래의 펼침 상태를 모두 지우고(그 아래에서 도는 전체 펼치기도 멈춤) 커서를 그 폴더에 둡니다. 다시 펼치면 한 단계만 보입니다. `/`(또는 Ctrl+F)는 한 줄 검색을 엽니다. 글자를 칠 때마다 검색을 시작한 자리부터 아래로(끝에서 처음으로 돌아서) 처음 일치하는 폴더로 커서가 갑니다. 폴더 이름(즐겨찾기·최근 행은 보이는 글자)의 일부이면 일치하고 대소문자는 구분하지 않으며, macOS의 NFD 이름과 NFC로 친 한글도 일치합니다. 검색줄이 열려 있는 동안 `+ - * _ /`와 vim 프리셋의 `j k g G h l`, Backspace를 포함한 모든 글자 키는 검색어가 되고(←→·Home·End·Delete로 편집; 붙여넣기는 글자 입력과 같음), ↑↓는 이전·다음 일치(끝에서 처음으로 돌아감, `3/12` 표시), Enter는 그 자리에 커서를 둔 채 검색만 끝내고(트리는 그대로이며 한 번 더 누르면 그 폴더로 이동), Esc는 검색을 시작하기 전 커서와 스크롤로 돌아가 검색만 끝냅니다. 기본 검색은 이미 읽어서 보이는 폴더만 대상이므로 일치가 없으면 커서를 두고 `일치 없음. 열린 폴더만 검색 중 · Tab: 전체 폴더, `*`: 모두 펼침`을 알리며(`*`는 설정한 키로 나옴, 80칸 안에 들어옴), 전체 펼치기가 도는 동안 새로 보이는 행도 검색되지만 일치하는 곳에 있는 커서는 옮겨가지 않습니다. 일치하는 부분을 따로 칠하지는 않습니다. 검색어가 있으면 트리 영역(안쪽 폭 60칸 이상)이 반으로 나뉘어 왼쪽에 트리, 오른쪽에 `찾은 폴더 3/1000` 제목의 일치 목록이 나옵니다. 목록의 한 줄은 폴더 이름과 그 상위 경로(흐리게, 홈은 `~`; 모자라면 이름은 두고 경로의 왼쪽을 `…\foo\bar`처럼 줄임, 칸 폭 기준)이고, 순서는 ↑↓가 오가는 순서(열린 폴더 범위는 트리의 위에서 아래, 전체 범위는 찾은 순서, 퍼지는 점수 순)이며 강조된 줄이 현재 일치입니다. 목록은 현재 일치가 보이게 스크롤하고 왼쪽 트리는 같은 폴더를 펼쳐 보여 줍니다. 보이는 줄만 만들기 때문에 일치가 1,000개여도 그릴 때 디스크를 읽거나 다시 훑지 않습니다. PageUp/PageDown은 목록 높이만큼 건너뛰고(끝에서 멈추며 돌아가지 않음, 중간 일치마다 폴더를 열지 않고 도착한 폴더에만 내려앉음; 키는 `[keys.tree]`의 `page_up`·`page_down`이며 글자 키, ←→·Home·End·Delete·Backspace, Ctrl+G로 바꾼 것은 여기서 쓰지 않고, Ctrl+U로 바꾸면 검색어를 지우는 대신 건너뜀), Home/End는 검색어의 커서를 움직이므로 목록에는 쓰지 않습니다. 일치가 없으면 `없음`(훑는 중이면 `찾는 중…`)이 나오고, 60칸보다 좁으면 예전처럼 트리만 나옵니다. 아래 줄의 안내·한도 알림·`읽지 못함 N`은 그대로이고, Enter·Esc로 검색을 끝내면 목록은 사라집니다. 검색줄이 열려 있을 때 Tab은 검색 범위를 열린 폴더 ↔ 전체 폴더로 바꿉니다(Tab은 고정 키이고 설정하지 않으며, 범위 표시 `[열린 폴더]`·`[전체]`가 검색줄 오른쪽에 나옴; 선택은 이 트리가 열려 있는 동안만 유지되고 설정 항목은 없음). 전체 폴더 범위는 디스크를 `ignore` 크레이트의 병렬 워커(최대 4 스레드; `.gitignore`·`.ignore`로 폴더를 숨기지 않음)로 훑어 이름이 일치하는 폴더만 알려 주며(트리에 폴더를 모두 더하지 않음) 순서는 트리를 연 폴더 아래, 그다음 상위 폴더들을 루트까지 차례로(이미 훑은 곳은 건너뜀)입니다. 한 곳을 훑는 동안 일치는 정해진 순서 없이 도착하며, 이미 보인 일치의 번호와 자리는 바뀌지 않고 새 일치가 뒤에 붙습니다. 글자를 치다가 250ms쯤 멈추면 시작하고, 검색어나 범위가 바뀌면 이전 훑기는 멈추며 늦게 온 결과는 버립니다(빈 검색어는 훑지 않음). 일치는 최대 1,000개까지만 담고 넘으면 알리며, 줄 오른쪽에 `3/12+ · 찾는 중 120`(훑는 동안은 `+`)과 `완료`, 읽지 못해 건너뛴 폴더 수가 나옵니다. 링크는 따라가지 않고, 들어가는 파일시스템은 트리를 연 폴더와 그 상위 폴더들이 있는 곳으로 한정합니다(macOS는 `/`와 `/Users`가 다른 볼륨이라 이렇게 합니다. 전체 펼치기 `*`도 같은 규칙에 커서 폴더가 있는 곳을 더합니다). 다른 파일시스템의 폴더는 이름만 일치시키고 열어 보지 않으며(응답하지 않는 마운트를 확인하는 동안에는 그 폴더의 나머지 항목 확인이 함께 늦어질 수 있음), 숨김 폴더는 숨김 보기가 꺼져 있으면 열지도 일치시키지도 않고, `/System/Volumes/Data`와 이미 훑은 폴더도 열지 않습니다. 줄의 읽은 폴더 수와 건너뛴 수는 UI가 틱마다 읽으므로 훑기가 UI를 기다리지 않습니다. 일치하는 폴더로 가면 그 상위 폴더만 펼쳐 읽어 보이게 하고 커서를 옮기며, ↑↓는 찾은 순서대로 오가고(새 결과가 와도 현재 일치에서 커서가 떠나지 않음), Esc는 훑기를 멈추고 커서·스크롤을 검색 전으로 되돌리며 검색이 직접 연 폴더만 다시 닫고(그동안 전체 펼치기나 손으로 연 폴더는 그대로), Enter는 일치한 곳에 커서를 두고 훑기를 멈춥니다. 아직 이 검색어의 결과가 없을 때의 Enter는 검색을 닫지 않고 기다리는 시간 없이 바로 훑기를 시작합니다. 시계를 뒤로 돌려도 기다림이 멈추지 않으며, 찾은 폴더나 그리로 가는 길의 폴더가 이미 읽은 목록에 없으면 그 목록을 한 번 다시 읽습니다. 훑는 작업이 도중에 죽으면 줄에 `중단됨`이 나옵니다. 응답하지 않는 마운트에서 멈춘 훑기는 기다리지 않고 버리며(스레드 최대 4개가 붙잡힐 수 있고 모두 끝나야 한 자리가 비), 전체 펼치기·파일 찾기(Alt+F7)와 합쳐 두 개까지만 남길 수 있습니다. 훑기 스레드가 죽으면 `일치하는 폴더 없음` 대신 중단 안내가 나옵니다. 키는 `[keys.tree]`로 바꿀 수 있습니다(`expand_all`, `collapse_all`, `search` 등; 검색줄 안의 Esc·Enter·↑↓·Tab·Ctrl+G는 고정). 퍼지 검색: 검색줄에서 Ctrl+G를 누르면 부분 문자열 대신 퍼지(fzf 방식, `nucleo-matcher` 0.3, MPL-2.0 라이선스) 검색으로 바뀌고 한 번 더 누르면 돌아옵니다(기본은 끔이며 선택은 이 트리가 열려 있는 동안만 유지됨; 검색줄 오른쪽에 `[열린 폴더·퍼지]`·`[전체·퍼지]`, 아래 줄 도움말에 `Ctrl+G 퍼지`/`Ctrl+G 퍼지 끄기`가 나옴; 설정에서 Ctrl+G를 트리의 `cancel`에 연결했다면 그 설정이 우선해 닫기로 남음). 문법은 nucleo의 것입니다: 공백으로 나눈 단어는 모두 맞아야 하고(각 단어는 글자가 떨어져 있어도 됨), `'exact`는 틈 없이 포함, `^prefix`는 경로의 처음, `suffix$`는 경로의 끝, `!not`은 포함하면 제외, `\ `는 공백 자체입니다. 검색어는 앞 256자만 쓰고 나머지는 버립니다(nucleo의 점수가 넘치지 않도록). 대소문자는 nucleo의 스마트 케이스라 소문자만 쓴 단어는 구분하지 않고 대문자가 든 단어는 구분합니다(기본 검색은 늘 구분하지 않음). 검색어와 이름은 NFC로 합쳐 비교하므로 macOS의 NFD 이름과 NFC로 친 한글이 맞습니다(초성 검색은 없음). `!` 단어만 있거나 빈 `^`·`$`처럼 맞춰야 할 단어가 없는 검색어는 검색이 아니며(아무것도 찾지 않고 훑지도 않음) 매우 긴 경로·검색어도 안전합니다. 비교 대상은 트리 뿌리(파일시스템 루트) 아래의 경로를 `/`로 이은 글자(`hdir/src`)라 `hdsrc`로 `hdir/src`를 찾습니다. 다만 폴더의 상위 이름만으로 맞은 하위 폴더까지 모두 나오지 않도록, 맞는 단어 중 적어도 하나는 그 폴더 자기 이름 안에서 끝나야 합니다(`^`·`$` 단어는 nucleo가 맞춘 자리가 그 이름 안이어야 하고, 그냥 퍼지 단어는 이름만으로도 맞으면 됨; `'` 단어는 이름 안에서 끝나는 자리가 한 곳이라도 있으면 됨; `!` 단어는 경로 전체에 적용되어 걸러냄). nucleo가 단어를 상위 폴더의 글자에 맞춰 버린 경우도 놓치지 않도록, 그냥 퍼지 단어는 둘로 나눠 뒤쪽(두 글자 이상, 또는 이름의 첫 글자인 한글 같은 비ASCII 한 글자)이 이름 안에 이어져 있고 앞쪽이 그 앞의 경로에 흩어져 있어도 맞는 것으로 칩니다(`hdsrc`→`hdir/src/src`, `comfoo`→`java/com/foo/foo`, `자문`→`자료/문서/문서`). 그래서 `src`는 `src`·`a/src`·`a/src/src`·`src/source`를 찾고 `src/main`·`src/cache`는 찾지 않으며 `^hd`는 `hdir`만 찾습니다. 나눔으로만 맞은 폴더는 직접 맞은 폴더보다 항상 뒤에 놓입니다(점수가 더 높아도 `test`는 `x/mytest`를 `x/test/a/b/static`보다 앞에 두며, 1,000개 한도에서도 직접 맞은 것이 먼저 남습니다). 알려진 부작용: 이 나눔 때문에 `src`가 `src/arc`(상위의 `s`와 이름의 `rc`)처럼 상위가 맞은 폴더 아래에서 이름에 단어 끝부분이 든 폴더도 찾습니다. 결과는 점수가 높은 순, 점수가 같으면 더 짧은 경로, 그다음 경로 순이며 ↑↓는 그 순서로 오가고 `3/12`로 표시합니다. `!` 단어만 있는 검색어는 검색줄 아래에 `찾을 단어가 아직 없음`이 나옵니다. 열린 폴더 범위는 검색어나 행이 바뀔 때만 다시 점수를 매기고(화살표·빈 틱에는 다시 매기지 않음) 검색어를 칠 때 커서는 가장 좋은 일치로 갑니다. 전체 폴더 범위는 훑는 스레드마다 하나씩의 matcher로 그 스레드에서 점수를 매기고(UI 스레드는 점수를 매기지 않음), 점수 상위 1,000개만 담는데 더 좋은 것이 뒤에 나올 수 있어 한도에서 훑기를 멈추지 않고 끝까지 훑습니다. 일치는 건건이 보내지 않고 50ms마다(또는 256개가 모이면) 모아서 보내며, 받는 쪽 대기열이 차 있으면 기다리지 않고 나중으로 미루고(밀려난 것은 보내지 않음), 끝에서는 모으는 스레드를 먼저 멈추고 끝낸 뒤 남은 것이 모두 도착할 때까지 기다립니다. 그래서 UI가 느려도 훑기는 늦어지지 않고, 응답하지 않는 마운트에서 스레드 하나가 멈춰도 다른 스레드의 일치는 화면에 옵니다. 링크는 경로가 맞을 때만 대상을 확인합니다. UI는 한 틱에 온 것을 모아 한 번만 정렬합니다. 목록은 새 결과가 오면 점수 순으로 다시 정렬되지만 커서는 보던 폴더에서 움직이지 않으며(첫 결과가 오고 150ms 모은 뒤(또는 훑기가 그 전에 끝나면 끝날 때) 그 시점의 최고 점수 폴더에 한 번만 내려앉고, 그 전에 ↑↓를 누르면 그것이 내려앉기이며모으는 중에 Enter를 누르면 그 시점의 최고 점수 폴더에 내려앉은 뒤 검색을 끝내며, 그 폴더가 상위 1,000개 밖으로 밀려나도 커서는 그대로이고 번호 자리에 `0`이 나옴), 한도를 넘으면 `일치 4321개 중 점수 상위 1000개만 보여 줌 (한도)`처럼 일치한 전체 수를 알립니다. 서버의 트리에서는 펼친 폴더에서만 찾습니다.

압축 파일 탐색: 로컬 패널에서 `.zip`, `.tar`, `.tar.gz`/`.tgz`, `.7z`, `.egg` 파일에 Enter를 누르면 그 압축 파일이 읽기 전용 폴더처럼 열립니다. 제목에는 `압축파일.zip/안쪽/경로`가 보이고, 폴더는 평소처럼 들어가며, 맨 위의 `..`(또는 Backspace)는 압축 파일을 나가 커서를 그 파일에 둡니다. 이름·크기(풀었을 때)·시간이 보이며 정렬·필터·선택·숨김 파일 보기도 그대로 됩니다. 항목 목록은 작업 스레드에서 한 번 읽어 메모리에 두며(tar는 처음부터 끝까지 한 번 훑음) 20만 개를 넘으면 거기서 멈추고 알립니다. 폴더 항목이 없어도 경로에서 폴더를 만들어 보여 줍니다. F3(또는 파일에서 Enter)은 그 항목의 앞부분을 임시 파일로 꺼내 뷰어로 보여 줍니다(4 MiB까지, 읽은 뒤 삭제). F5는 선택한 파일·폴더(폴더는 안까지)를 반대쪽 로컬 패널(또는 입력한 폴더)로 풀어 냅니다. 진행률과 취소(Esc)가 있고, 같은 이름의 파일이 있으면 덮어쓰기를 묻습니다. 압축 파일을 바꾸는 동작(F4 편집, F6 이동, F7 새 폴더, F8 삭제, 이름 바꾸기, 일괄 이름 변경, 찾기, 비교, 되돌리기)과 압축 파일 패널로 복사·이동하는 동작은 `압축 파일 안에서는 읽기만 가능`으로 막히고, 명령줄·즐겨찾기·최근 경로·트리처럼 실제 폴더가 필요한 동작은 `지원하지 않음`으로 막힙니다. 이전에 Enter가 하던 일(연결 프로그램, 없으면 시스템 기본 프로그램)은 사용자가 `.zip` 등에 연결 규칙을 정해 두었으면 그대로 그 규칙이 우선하고, 규칙이 없을 때는 연결 프로그램 선택(Shift+Enter / Ctrl+O 또는 F9 메뉴)에서 `시스템 기본 프로그램`을 고르세요. 안전을 위해 `..`·절대 경로·드라이브 문자가 든 항목은 목록에서 빼고(개수를 알림) 풀 때도 대상 폴더 밖에는 절대 쓰지 않으며, 압축 파일 안의 링크는 보이기만 하고 따라가거나 만들지 않습니다. 암호가 걸린 zip 항목은 보이지만 `암호화된 항목은 지원하지 않음`이 나옵니다. 압축률이 1000:1(7z와 EGG는 10000:1)을 넘는 항목(1 MiB를 넘을 때부터 검사)과 헤더에 적힌 크기를 넘는 항목은 압축 폭탄으로 보고 중단하며, 풀기 전에 대상의 남은 공간을 확인해 모자라면 시작하지 않고, 풀었을 때 1 GiB 이상이면 계속할지 먼저 묻습니다. zip 시간은 만든 쪽의 벽시계 시간으로 보고 이 컴퓨터의 시간대로 읽습니다. 경로는 4096바이트·256단계까지만 받고 그보다 긴 항목은 목록에서 뺍니다. tar는 확장 헤더(GNU 긴 이름·긴 링크, PAX)를 hdir이 직접 읽어 64 KiB를 넘으면 그 압축 파일을 읽지 않고, 풀린 크기가 압축 크기의 1000배(최소 64 MiB)를 넘어도 읽지 않습니다. PAX `size` 지정과 GNU sparse tar는 지원하지 않아 안내만 보입니다. 이름이 차지하는 크기가 합쳐 64 MiB를 넘거나 폴더·파일 항목이 100만 개를 넘으면 거기서 목록을 멈추고 이유를 알립니다. zip은 목록(중앙 디렉터리)을 통째로 읽어 해석하므로, 항목 수가 20만 개를 넘는다고 적힌 zip은 읽기 전에 거절합니다. 압축 파일 자신을 덮어쓰는 항목은 건너뛰고, 풀린 파일은 그룹·기타 쓰기 권한 없이, umask를 따라 만듭니다(쓰는 동안은 본인만 읽고 쓸 수 있음). 이름이 UTF-8이 아닌 항목은 대체 문자로 보이고(zip은 UTF-8 플래그가 없으면 CP437) 그 이름으로 풀립니다. 원격 패널에서는 아직 지원하지 않아 Enter가 예전처럼 동작하고 안내만 보입니다. `.tar.bz2`·`.tar.xz`·`.rar`는 아직 지원하지 않습니다.

7z와 EGG: `.7z`와 `.egg`(분할 압축 `.vol1.egg`, `.vol2.egg`, …)도 zip과 같이 열고(F3, F5, 풀기, 속성) 같은 안전 규칙을 따릅니다. `.7z`는 만들 수도 있고, EGG는 풀기만 됩니다(압축 만들기 창에 `.egg`를 적으면 `EGG는 풀기만 됨`). 분할 EGG는 어느 조각에서 Enter를 눌러도 같은 폴더의 `.vol1.egg`부터 이어 읽으며, 같은 이름의 다음 번호인 일반 파일만 열고(링크는 따라가지 않음), 빠진 조각은 이름을 알립니다. 여러 조각을 함께 골라 풀어도 한 번만 풉니다. 제한:
- 암호가 걸린 항목은 보이지만 `암호화된 항목은 지원하지 않음`이 나옵니다. 목록까지 암호화한 7z는 `목록까지 암호화된 7z는 지원하지 않음`이 나옵니다.
- 7z는 LZMA·LZMA2·PPMd·BZip2·Deflate·Copy와 BCJ·BCJ2·Delta 필터를 풉니다. Zstandard·Brotli·LZ4·Deflate64 등은 그 압축 방식의 이름을 알리고 건너뜁니다. EGG는 저장·Deflate·BZip2·LZMA·AZO를 풉니다.
- 메모리: 한도는 512 MiB(Linux에서는 남은 메모리의 절반까지)이고, 넘으면 `풀려면 메모리가 너무 많이 필요함`을 알립니다. 7z는 푸는 데 필요한 사전 크기를, EGG의 LZMA 블록은 압축된 크기에 창(풀린 크기, 최대 256 MiB)을 더한 값을, 묶음(solid) EGG는 압축된 전체(LZMA면 창도)를 셉니다. 그 밖의 EGG 블록은 흘려 읽어 세지 않습니다. 7z와 EGG의 목록(헤더)은 64 MiB까지입니다. EGG 분할은 1000조각까지입니다.
- 압축률 제한은 LZMA가 zip의 방식보다 훨씬 잘 줄이므로 7z와 EGG만 10000:1입니다(zip·tar.gz는 1000:1). 0으로만 된 큰 파일도 hdir이 만든 7z에서 그대로 풀립니다.
- EGG는 Unix 권한을 담지 않은 것으로 보고, 링크 정보가 없어 링크는 만들 때 이미 파일이 된 대로 풀립니다. 7z의 심볼릭 링크는 보이기만 하고 만들지 않습니다.
- (In English: `.7z` and `.egg` archives, split `.vol1.egg` sets too, open and unpack like zip, under the same safety rules; `.7z` can also be made, EGG cannot. A split set opens from any of its volumes; only regular files named like the first one with the next numbers are read, and a missing one is named. Passwords are not supported: a 7z whose list is encrypted says so. Zstandard, Brotli, LZ4 and other methods not built in are named and skipped. Readers may use at most 512 MiB (on Linux at most half of the free memory). Counted against it: the dictionary of a 7z; the packed bytes of an LZMA block of an EGG plus its window (the unpacked size, at most 256 MiB); the whole packed stream of a solid EGG (plus the window for LZMA). Other EGG blocks are streamed and not counted. A split set may have 1000 volumes. The ratio limit is 10000:1 for 7z and EGG, as LZMA packs far better than the methods of zip and tar.gz, which keep 1000:1.)

압축 풀기(열지 않고): 압축 파일(`.zip`, `.tar`, `.tar.gz`/`.tgz`, `.7z`, `.egg`)에 커서를 두거나 여러 개를 고른 뒤 파일 메뉴(`|`)의 `압축 풀기`, 리더 키 `\ x P` 또는 명령 팔레트(`unpack`; 정해진 단축키는 없고 `[keys.bind]`의 `unpack`으로 묶습니다)를 쓰면 풀 폴더를 묻습니다. 하나면 `<폴더>/<압축 파일 이름에서 확장자를 뺀 것>`, 여러 개면 `<폴더>` 아래에 압축 파일마다 폴더를 하나씩 만듭니다. `<폴더>`는 반대쪽 패널이 보통의 로컬 폴더면 그 폴더이고, 아니면 압축 파일이 있는 폴더입니다. 패널에 보이는 이름과 겹치면 `이름 (2)`처럼 제안합니다. 폴더는 마지막 한 단계만 만들며(상위 폴더가 없으면 알리고 아무것도 하지 않음), 있는 폴더는 그대로 쓰고 같은 이름의 파일은 덮어쓸지 묻습니다. 압축 파일의 맨 위가 (macOS의 `__MACOSX`·`._x`를 빼면) 폴더 하나뿐이고 그 이름이 풀 폴더의 이름과 같으면(새로 만드는 폴더일 때는 압축 파일의 이름과 같아도) `a/a/…`가 되지 않도록 그 안의 것을 풉니다. 작업 대기열·진행률·취소·큰 압축 질문·암호·링크·안전하지 않은 경로의 처리는 F5로 푸는 것과 같고, 풀지 못해 새로 만든 폴더가 비면 지웁니다. 이 컴퓨터의 파일만 됩니다(서버의 압축 파일은 아직 안 됨). (In English: `Unpack` in the file menu, `\ x P` or the palette unpacks the archive under the cursor, or all selected ones, without opening them. You are asked for the folder: one named after the archive, in the other panel's folder when that is a plain folder of this computer, else beside the archive; a name the panel shows already gets a number. With several archives you give the folder below which each gets one of its own. Only the last part of the path is made, and a folder that is there is used as it is. An archive that holds just one folder of the same name does not become `a/a`. The rest is as with F5 inside an archive. Archives on a server cannot be unpacked yet.)

압축 만들기: Alt+F5(또는 `\ x p`)를 누르고 대상 파일 이름을 적습니다. 끝이 `.zip`(처음 제안), `.tar.gz`/`.tgz`, `.7z` 중 무엇인지에 따라 형식이 정해집니다. 7z는 LZMA2 기본 단계이며, 한 묶음(solid block)은 약 64 MiB까지라서 나중에 파일 하나만 열어도 빠릅니다. 빈 파일·빈 폴더·Unix 권한·수정 시간을 담고, 링크와 특수 파일은 빼고 개수를 알립니다. 읽는 동안 크기가 바뀌어 일부만 담긴 파일(커진 `.tar.gz` 원본, 줄어든 `.zip` 원본)이 있어도 끝까지 만들고 끝났을 때 개수와 이름을 알리며, 줄어든 `.tar.gz` 원본과 크기가 바뀐 `.7z` 원본은 오류로 멈춥니다. (In English: the ending of the name picks the format: `.zip`, `.tar.gz`/`.tgz` or `.7z` (LZMA2, solid blocks of about 64 MiB). Empty files and folders, Unix modes and modification times are kept; links and special files are left out and counted. A file of which only a part is stored, because its size changed while it was read (a `.tar.gz` source that grew, a `.zip` source that shrank), does not stop the job: the end of it says how many and names the first. A `.tar.gz` source that shrank, or a `.7z` source that changed size, is an error.)

F키가 터미널에서 막히면 Alt+숫자(Alt+3 = F3 …)로도 됩니다. `vim` 프리셋은 여기에 `j k h l g G v e y m a d r T u ? :` 같은 한 글자 키를 더합니다. 이 중 `y m d r a e v T u ? :`는 리더 키 메뉴에서도 같은 글자입니다(`\ y` = `y`, "리더 키" 참고).

### Git 상태 표시

패널이 git 저장소 안의 로컬 폴더이면 각 줄 맨 오른쪽(스크롤 막대 바로 왼쪽)에 한 글자 표시가 붙고, 패널 제목에는 브랜치와 상태 요약(아래 "제목의 git 요약")이 붙습니다. 화면에 보이는 항목(위아래로 조금 더)만 작업 스레드가 `git -C <폴더> status --porcelain=v1 -z --branch --ignored=matching --ignore-submodules=all --no-renames -- .`로 읽어 오며, 답이 오면 그때 그려 넣으므로 화면이 멈추지 않습니다. 폴더를 다시 읽을 때(파일 작업 뒤, 자동 새로 고침, 패널 새로 고침)마다 다시 가져오고, 다른 폴더나 예전 목록의 답은 버립니다.

| 표시 | 뜻 |
|---|---|
| `M` | 수정됨(아직 stage 안 함) |
| `+` | stage 된 변경(추가·삭제·이름 바꿈 포함: 이름 바꿈 감지는 끄므로 `R`은 나오지 않음) |
| `?` | 추적하지 않는 파일 |
| `!` | 충돌(unmerged) |
| `·` | `.gitignore`로 무시됨(어둡게) |
| `●` | 폴더 안에 변경이 있음(무시된 파일은 세지 않음) |

- git이 없거나 폴더가 저장소가 아니면 표시가 없고 화면은 예전과 똑같습니다(표시 열은 저장소 안에서만 한 칸을 차지합니다).
- 원격(ssh) 패널, 압축 파일 안, 휴지통 보기, 찾기 목록에서는 git을 실행하지 않습니다.
- **저장소를 열어 보기만 해도 저장소의 코드가 실행되지 않도록 합니다.** `git status`는 저장소가 지정한 프로그램을 실행할 수 있습니다: 상태가 달라 보이는 파일의 `filter.<이름>.clean`(`.gitattributes`도 저장소 안에 있음), 이름 바꿈 감지가 없는 객체를 읽으려 할 때 promisor 원격의 `core.sshCommand`·`uploadpack`, 서브모듈의 필터, fsmonitor 같은 것입니다. 위험한 키를 하나씩 막는 방식은 끝이 없으므로 **허용 목록**을 씁니다.
  - 저장소 자체 설정(local·worktree, 그리고 `include`로 끌어온 것)의 **모든** 키가 아래 목록에 있을 때만 git을 부릅니다: `core.`의 `repositoryformatversion` `filemode` `bare` `logallrefupdates` `ignorecase` `precomposeunicode` `symlinks` `autocrlf` `eol` `safecrlf` `quotepath` `abbrev` `whitespace` `hooksPath`(아래처럼 훅을 꺼 두고 실행), `remote.<이름>.`의 `url` `fetch` `pushurl` `gh-resolved`, `branch.<이름>.`의 `remote` `merge` `rebase` `pushremote` `description` `base` `gh-merge-base` `vscode-merge-base`, `submodule.<이름>.`의 `url` `active`, `user.name` `user.email` `user.signingkey`, `init.defaultbranch`, `pull.rebase`, `push.default` `push.autosetupremote`, `fetch.prune`, `commit.gpgsign`, `tag.gpgsign`, `gpg.format`, `gpg.ssh.allowedSignersFile`, `extensions.worktreeconfig`, `extensions.objectformat`, `gui.*`, `color.*`. 그 밖의 키가 하나라도 있으면(`remote.*.promisor`, `core.sshCommand`, `filter.*`, `lfs.*`, `diff.*`, `include*`, `protocol.*`, 그 밖의 `extensions.*` ...) 또는 설정을 읽지 못하면 표시가 없습니다. 보통의 `git init`·`git clone`이 만든 저장소와 GitHub CLI·VS Code·husky가 남기는 키는 이 목록 안에 있습니다. 사용자의 전역·시스템 설정은 사용자 것이라 검사하지 않습니다.
  - 필터는 파일을 찾아 막지 않고 **꺼 버립니다**. 저장소 자체 설정에 필터가 있으면 허용 목록이 거절하므로 저장소의 필터는 실행되지 않습니다(아래 "남는 틈"의 아주 짧은 순간은 예외). 사용자의 전역·시스템 설정에 있는 필터(git-lfs 등)는 `.gitattributes`가 어디에 있든(아래 폴더의 추적되지 않는 파일, 심볼릭 링크 폴더, `commondir`의 `info/attributes`) 저장소가 그 필터로 파일을 보낼 수 있으므로, 상태를 읽는 동안에만 `-c filter.<이름>.clean= -c filter.<이름>.smudge= -c filter.<이름>.process= -c filter.<이름>.required=false`로 꺼 둡니다(이름은 `git config --get-regexp '^filter\.'`로 찾고, 점이 든 이름도 처리). 읽기 전용 상태 표시라 필터가 필요 없습니다. 그래서 git-lfs 저장소와 연결된 워크트리(`git worktree add`)에도 표시가 나옵니다.
  - 그 위에 `--ignore-submodules=all`, `--no-renames`(`status.renames=false`), `core.fsmonitor=false`, `protocol.allow=never`, `core.hooksPath=/dev/null`, `GIT_NO_LAZY_FETCH=1`, 빈 `GIT_ALLOW_PROTOCOL`, `--no-optional-locks`로 실행하고, 폴더 이름은 셸을 거치지 않고 인자로 넘깁니다.
  - 남는 위험: 사용자의 전역·시스템 설정은 검사하지 않습니다(사용자 것이므로). 필터 외의 설정은 쉘 프롬프트의 git 상태 표시처럼 그대로 적용됩니다.
  - 남는 틈: 설정 검사와 필터 목록은 `git status` 직전에 매번 새로 읽지만, 읽은 뒤 `git status`가 설정을 스스로 다시 읽기까지의 짧은 사이에 다른 프로그램이 설정을 바꾸면 검사하지 못한 설정(필터 포함)이 적용될 수 있습니다.
- 저장소 안의 폴더는 표시 열이 한 칸 생기고(변경이 없는 깨끗한 저장소도 마찬가지) 제목에 브랜치가 붙습니다. 의도한 동작입니다.
- 폴더마다 저장소인지(어느 작업 트리의 어디인지) 여부는 30초 동안 기억합니다. 설정 검사 결과와 필터 이름은 기억하지 않고 `git status`를 부를 때마다 새로 읽습니다(git을 두 번 더 실행). git이 2초 안에 답하지 못하면 지난번 표시를 그대로 두고(표시가 깜박이지 않음) 그 저장소는 60초 동안 다시 부르지 않습니다. git 출력은 8 MiB까지만 읽고 넘으면 거기까지 읽은 줄로 표시합니다(무시된 항목이 맨 뒤라 먼저 빠집니다; `--ignored=matching`은 무시된 폴더를 한 줄로 묶어 크기를 줄여 주므로 그대로 둡니다). 실행 중인 git은 hdir가 끝날 때 함께 종료됩니다. Windows에서는 PATH의 절대 경로를 차례로 보며 `git.exe`나 `git.cmd`를 찾아 실행합니다(한 폴더에 둘 다 있으면 `git.exe`, 현재 폴더는 찾지 않음).
- **클라우드 폴더 안의 저장소** (iCloud Drive와 그 "데스크탑 및 문서" 폴더, OneDrive, Dropbox 등; macOS와 Windows): `git status`는 다른 컴퓨터에서 동기화된 파일의 내용을 읽을 수 있고, 내려받지 않은 파일이면 읽는 순간 내려받습니다. 그래서 자동으로 실행하기 전에 표식만으로(내용을 읽지 않고) 확인합니다.
  - 내려받지 않은 파일이 100개까지면 그 파일만 빼고 표시하며, 제목의 브랜치 뒤에 `(main, 3개 제외)`처럼 붙습니다. 뺀 파일은 바뀌었어도 표시가 없습니다.
  - 그보다 많거나, 내려받지 않은 폴더·서브모듈·`.gitignore`·`.gitattributes`·git 자체의 파일이 있으면 실행하지 않고 `(git: 내려받지 않은 파일)`로 알립니다. 확인할 파일이 2만 개를 넘거나 0.5초 안에 끝나지 않으면 `(git: 확인할 파일이 많음)`, 폴더나 git의 파일을 읽지 못해 알 수 없으면 `(git: 확인할 수 없음)`입니다.
  - 클라우드 밖의 작업 폴더라도 `.git` 파일이 클라우드 안의 저장소를 가리키면(worktree, 서브모듈) 똑같이 확인합니다. 추적하는 파일이 Windows 정션 너머에 있으면 `(git: 확인할 수 없음)`입니다.
  - 자리가 좁으면 경로를 먼저 보이고 이 안내는 생략합니다. 확인 결과는 5초 동안 기억합니다. 파일을 내려받은 뒤 5초가 지나 폴더를 다시 읽으면 표시가 돌아옵니다.
  - macOS에서는 자동으로 실행하는 git이 파일을 내려받지 못하게 시스템 설정(`setiopolicy_np`)으로 한 번 더 막습니다.
  - 확인하지 않는 것: git 객체의 낱개 파일, 추적하지 않는 하위 폴더의 목록과 그 안의 `.gitignore`·`.gitattributes`, `alternates`가 가리키는 저장소, 저장소 설정이 `include`로 부르는 파일, `origin`이 아닌 원격의 브랜치 정보. 클라우드라는 표식이 없는 예전 방식의 `~/Dropbox`·`~/OneDrive`는 알아보지 못합니다. Linux에는 내려받지 않은 파일의 표식이 없어 확인하지 않습니다.
- 끄기: `[ui] git_status = false`(기본 `true`). 끄면 git을 전혀 실행하지 않습니다.

#### 제목의 git 요약

패널 제목의 경로 뒤에 zsh(oh-my-zsh, powerlevel10k)처럼 `(main ⇡2 ⇣1 +3 !2 ?1 ~1)`, 병합 중이면 `(main merge ~2)`처럼 적습니다. 깨끗하면 `(main)`만 나옵니다. Classic과 dev(Ctrl+T) 화면이 같습니다.

| 요약 | 뜻 |
|---|---|
| `main` / `@abc1234` | 브랜치 / 브랜치에서 떨어진(detached) 커밋의 앞 7자 |
| `merge` `rebase` `am` `cherry-pick` `revert` `bisect` | 그 작업이 진행 중 (`am`은 `git am`). 여러 커밋을 옮기다 사이에서 멈춘 때는 남은 할 일을 보고 `cherry-pick`·`revert`, 알 수 없으면 `sequencer` |
| `⇡N` / `⇣N` | upstream보다 앞선 / 뒤처진 커밋 수 (upstream이 없거나 지워졌으면 없음) |
| `+N` | stage 된 파일 수 |
| `!N` | 바뀌었지만 stage 안 한 파일 수 |
| `?N` | 추적하지 않는 항목 수 |
| `~N` | 충돌 파일 수 |

- 줄 끝의 표시와 글자가 다릅니다: 제목의 `!`는 수정됨이고 충돌은 `~`이지만, 목록의 `!`는 충돌입니다.
- 파일 수는 **지금 폴더와 그 아래만** 셉니다(`git status … -- .`, 큰 저장소에서 빠르도록). `⇡` `⇣`와 진행 중인 작업은 브랜치·작업 트리 전체의 것입니다.
- stage 한 뒤 또 고친 파일은 `+`와 `!` 양쪽에 셉니다. 추적하지 않는 폴더는 안의 파일 수와 상관없이 한 개이고, 무시된 파일은 세지 않습니다. git 설정의 `status.showUntrackedFiles`는 따르지 않습니다: `no`여도 추적하지 않는 파일을 표시하고 셉니다.
- 자리가 좁으면 경로를 앞에서부터 줄이되 제목 폭의 절반(12칸 이상)은 경로에 남기고, 그래도 안 들어가는 것은 뒤에서부터 하나씩 뺍니다(`~` `?` `!` `+`, `⇣` `⇡`, 진행 중인 작업). 브랜치 이름은 남고, 긴 이름은 `…`로 줄입니다.
- 다 세지 못했을 때가 있습니다(git 출력이 상한에서 잘렸거나, 내려받지 않은 클라우드 파일을 뺀 때). 자리가 있으면 그 안내를 함께 적고, 없으면 `(main ?52113…)`, `(main …)`처럼 `…`를 붙입니다. 서브모듈 안의 변경은 세지 않습니다.
- upstream이 지워진 브랜치(`gone`)는 따로 표시하지 않습니다(`⇡` `⇣`가 없을 뿐입니다).
- 요약은 표시와 함께 폴더를 다시 읽을 때 새로 가져옵니다. `[ui] git_status = false`면 함께 꺼집니다.

(In English: the title of a panel in a repository reads like a zsh git prompt, e.g. `(main ⇡2 ⇣1 +3 !2 ?1 ~1)`, or `(main merge ~2)`; a clean repository shows `(main)`. `⇡N` / `⇣N` are the commits ahead of / behind the upstream (nothing without one; an upstream that is gone is not marked either), `+N` staged files, `!N` changed and not staged, `?N` untracked, `~N` conflicts, `@abc1234` a detached HEAD, and `merge`, `rebase`, `am` (`git am`), `cherry-pick`, `revert` or `bisect` an operation under way (a series of picks or reverts stopped between two commits is named by what is left to do, or `sequencer`). Note that in the rows of the list `!` marks a conflict. The file counts cover this folder and below only, like the badges; ahead/behind and the operation are those of the whole branch and work tree. A file staged and changed again counts in `+` and `!`; an untracked folder counts as one, whatever `status.showUntrackedFiles` says (also with `no` untracked files are marked and counted); ignored files do not count, and changes inside submodules are not counted. The counts can be partial (git's output cut at the cap, cloud files that are not downloaded left out): the note about that is shown where there is room, and otherwise the summary ends in `…`, as in `(main ?52113…)`. When the title is narrow the path is cut from the left, keeping half of the title (12 cells at least), and what still does not fit is dropped from the end (counts, then `⇣` `⇡`, then the operation); the branch name stays, shortened with `…`. `[ui] git_status = false` turns it off with the badges.)

### 실패 기록

실패 창에 뜨는 것은 이 컴퓨터의 파일 하나에도 남습니다. 어디에도 보내지 않습니다.

**실패 기록 창**(리더 키 `\ x h`, F9 메뉴, 명령 팔레트 `실패 기록`, `[keys.bind]`의 `failure_log`로 키를 정할 수 있고 기본 키 없음)은 [도구 창](#도구-창-git예약-작업docker서비스패키지디스크-사용량실패-기록작업-저널설정)입니다. 최신 것부터 시각(기록한 곳의 현지 시각)·작업·이유 첫 줄을 보여 줍니다.

| 키 | 하는 일 |
|---|---|
| Enter | 그 건의 전체 내용(줄바꿈, ↑↓·PgUp·PgDn·Home·End로 스크롤). Esc로 목록 |
| `/` | 거르기 (모든 내용에서 찾음) |
| `y` / `Y` | 커서의 한 건 / 보이는 전부를 일반 텍스트로 클립보드에 복사 (`clipboard` 설정을 따름. OSC 52는 한도를 넘으면 복사하지 않음) |
| `d`, Delete, F8 | 커서의 한 건 지우기 (빨간 확인 창, 기본은 취소) |
| `c` | 거르기와 상관없이 모두 지우기 (빨간 확인 창, 지워질 건수 표시, 기본은 취소). 창이 읽은 뒤에 적힌 것은 남고, 그사이 다른 hdir이 파일을 다시 썼으면 아무것도 지우지 않고 알립니다 |
| `r` | 다시 읽기 |
| `f` / Esc | 전체 화면 전환 / 필터 지우기, 내용에서 나가기, 닫기 |

기록이 꺼져 있으면 창이 켜는 법을 알리고, 이미 적은 것은 계속 볼 수 있습니다. 파일을 읽을 수 없거나 깨진 줄이 있으면 그렇게 알리고 읽을 수 있는 것을 보여 줍니다. 깨진 줄은 파일이 줄어들거나(크기 제한) 모두 지울 때까지 남습니다. 읽기가 3초 넘게 걸리면 알리고 `r`로 다시 읽을 수 있습니다(동시에 3개까지). 실패 창 아래에는 자리가 있으면 이 창을 여는 키가 함께 보입니다.

- 위치: 설정 폴더의 `log/failures.jsonl`(`visits.toml` 옆이라 캐시를 비워도 남습니다). 한 줄에 JSON 객체 하나입니다. 550건이나 2MB를 넘으면 최신 500건(1MB 이하)으로 줄입니다. 실패가 한꺼번에 몰려 다 적지 못하면 `N건 생략` 한 건을 남기고, 끝낼 때 2초 안에 다 쓰지 못한 것은 알리지 않고 버립니다.
- 적는 것: 시각(시간대 차이 포함), hdir 버전, `hdir`인지 `hdir-gui`인지, 작업 종류, 요약, 상세(어떤 파일이 왜, 그 폴더와 대상)와 안내, 서버 이름(연결, 업로드, 원격 삭제, 서버에서 가져오거나 서버 안에서 하는 복사·이동 실패). 긴 글과 상세 줄은 잘라 내고 몇 줄을 뺐는지 적습니다.
- 적지 않는 것: 비밀번호, 환경 변수, 명령의 본문. 시작하지 못한 프로그램은 인자 없이 프로그램 이름(경로 포함)만 적고, 가릴 수 없으면 `?`로 적습니다. 따옴표 없이 빈칸이 든 경로는 첫 빈칸에서 잘립니다(`C:\Program Files\...`는 `C:\Program`).
- 파일 이름·경로·서버 이름은 있는 그대로 적힙니다(제어 문자는 바꾸고 긴 것은 자릅니다). `ssh`·`scp`·`rsync` 등이 말한 오류 문장도 들어갑니다. 흔한 형태의 비밀 값은 `***`로 가립니다. URL의 사용자 부분(`scheme://***@host`), 이름이 `pass`·`password`·`passwd`·`passphrase`·`pwd`·`secret`·`token`·`apikey`·`api_key`·`api-key`·`access_key`·`secret_key`·`private_key`·`Authorization`으로 끝나는 것(`MYSQL_PWD`, `--password` 등)에 `=`나 `:`로 준 값, `--password 값`처럼 빈칸으로 준 값, `Bearer`·`Basic` 뒤의 12자 이상 토큰입니다. 파일 이름이나 시스템 오류 이유로 보이는 `:` 뒤의 글은 그대로 둡니다. 모든 형태를 알아볼 수는 없으므로, 기록을 남에게 보내기 전에는 직접 확인하세요.
- 홈이 네트워크 폴더이면 잠금이 듣지 않을 수 있어, 두 hdir이 동시에 쓸 때 한 건이 빠질 수 있습니다.
- 파일은 사용자만 읽을 수 있습니다(macOS·Linux: 파일 0600, `log` 폴더 0700). 심볼릭 링크는 따라가지 않고, 쓰지 못해도 따로 알리지 않습니다.
- 설정 폴더를 dotfiles 저장소나 동기화 폴더에 두었다면 `log/`는 빼 두세요(Windows의 `%APPDATA%`는 도메인 환경의 로밍 프로필에 포함될 수 있습니다).
- 끝낼 때 터미널에만 알리는 실패(파일 작업, 권한·소유자 변경, 끝나지 않은 업로드 등)도 적습니다. 상태 줄에만 뜨는 실패는 적지 않습니다.
- `sudo hdir`로 실행했고 설정 폴더(또는 그 위의 폴더)가 다른 사용자의 것이거나, 그룹·다른 사용자가 쓸 수 있으면(sticky 비트가 없을 때) 아무것도 적지 않습니다.
- 끄기: `config.toml`에 `failure_log = false`(기본 `true`). 이미 적은 것은 지우지 않습니다. `config.toml`의 다른 줄이 잘못돼도 계속 적지만, 파일을 아예 읽거나 해석할 수 없으면(원하는 값을 알 수 없으므로) 적지 않습니다.

### Failure log

What a failure box says is also kept in one file on this computer. It is never sent anywhere.

In the box of a failed server connection, `c` checks where it is stuck: the ssh settings, the name lookup, the port and the server's SSH line are added to the box one by one (nothing is sent to the server, and a route through a jump host is not tried). Press it again to start over. The check is not kept in the log.

**The failure log window** (leader `\ x h`, the F9 menu, the command palette `Failure log`; bind `failure_log` under `[keys.bind]`, no default key) is one of the [tool windows](#tool-windows). It lists the newest first: the time (local where it was recorded), the job and the first line of the reason.

| Key | Does |
|---|---|
| Enter | All of that entry, wrapped; Up/Down, PageUp/PageDown, Home/End scroll; Esc goes back |
| `/` | Filter (looks in all of the text) |
| `y` / `Y` | Copy the entry under the cursor / all that is shown, as plain text (follows the `clipboard` setting; over the OSC 52 limit nothing is copied) |
| `d`, Delete, F8 | Remove the entry under the cursor (a red question; Cancel is the default) |
| `c` | Clear all, whatever the filter shows (a red question with the number that will go; Cancel is the default). What was written after the window read the file stays; if another hdir rewrote the file meanwhile, nothing goes and it says so |
| `r` | Read again |
| `f` / Esc | Full screen on or off / clear the filter, leave the entry, close |

With the log switched off the window says how to switch it on, and old entries stay readable. A file that cannot be read, or damaged lines in it, are said so and what can be read is shown. Damaged lines stay until the file is cut back (its size limit) or cleared. A read that takes over 3 seconds is said to be slow and `r` starts another (at most 3 at once). The failure box names the keys of this window when there is room.

- Place: `log/failures.jsonl` in the config folder (beside `visits.toml`, so cleaning the cache does not lose it). One JSON object a line. Past 550 entries or 2 MB it is cut to the newest 500 (at most 1 MB). When failures come faster than they can be written, one entry `N more not recorded` says how many; what is not written within 2 seconds at quit is dropped without a word.
- Written: the time (with the zone offset), the hdir version, `hdir` or `hdir-gui`, the kind of job, the summary, the details (which file, why, its folder and destination) and the note, and the server's name (failed connection, upload, remote delete, and a copy or move from or within a server). Long texts and long lists are cut, and it says how many lines were left out.
- Not written: passwords, environment variables, the text of a command. A program that did not start is named without its arguments (the folder is kept), or `?` when that cannot be told for sure. An unquoted path with spaces is cut at the first space (`C:\Program Files\...` gives `C:\Program`).
- File names, paths and server names are recorded as they are (control characters are replaced, long ones cut). Messages of `ssh`, `scp`, `rsync` and the like are recorded too. Secrets in common forms are shown as `***`: the user part of a URL (`scheme://***@host`), the value given with `=` or `:` to a name ending in `pass`, `password`, `passwd`, `passphrase`, `pwd`, `secret`, `token`, `apikey`, `api_key`, `api-key`, `access_key`, `secret_key`, `private_key` or `Authorization` (`MYSQL_PWD`, `--password` and so on), the word after `--password` and the like, and a token of 12 characters or more after `Bearer` or `Basic`. What looks like a file name or a system error reason after `:` stays. It can not know every form, so look through the log before you send it to anyone.
- On a network home folder the lock may not work, and two hdir writing at once may lose an entry.
- Only you can read it (macOS and Linux: file 0600, the `log` folder 0700). A symbolic link is not followed, and nothing is said when it cannot be written.
- If the config folder is in a dotfiles repository or a synced folder, leave `log/` out (on Windows, `%APPDATA%` may be part of a roaming profile in a domain).
- What only the terminal is told while quitting (a file job, a permission or owner change, an unfinished upload and the like) is kept too. Failures that show in the status line only are not.
- Under `sudo hdir`, nothing is written when the config folder (or a folder above it) belongs to another user, or is writable by group or others without the sticky bit.
- Off: `failure_log = false` in `config.toml` (default `true`). What is there stays. A wrong line elsewhere in `config.toml` does not turn it off; nothing is written while the file cannot be read or parsed at all, since what you asked for is unknown.

### 작업 저널

hdir에서 한 파일 작업(복사·이동·삭제·이름 바꾸기·새 폴더와 파일·권한과 소유자 변경·휴지통 복원과 비우기)을 기록합니다. 작업 하나가 끝날 때마다 이 컴퓨터의 파일에 한 줄이 남습니다. 어디에도 보내지 않습니다.

**작업 저널 창**(리더 키 `\ x J`(대문자), F9 메뉴, 명령 팔레트 `작업 저널`, `[keys.bind]`의 `journal`로 키를 정할 수 있고 기본 키 없음)은 [도구 창](#도구-창-git예약-작업docker서비스패키지디스크-사용량실패-기록작업-저널설정)입니다. 최신 것부터 날짜(오늘, 어제, 그 앞은 날짜)별로, 시각·작업·항목 이름(여럿이면 첫 이름과 `외 N개`)·간 곳(지운 것과 만든 것은 그 폴더)·상태를 보여 주고, 위에는 오늘과 이번 주(월요일부터)의 건수가 나옵니다. 상태는 말로 적습니다: `되돌리기 가능`, `일부만 가능`, `되돌림 완료`, `일부 되돌림`, `되돌릴 수 없음`, `Finder에서 되돌리기`(휴지통 보기가 없는 macOS의 휴지통 기록), 그리고 `영구 삭제`와 `일부 실패`. 좁은 화면에서는 항목 이름을 남기려고 `일부 실패`를 먼저, 그다음 `영구 삭제`를 빼며, 하나만 남을 때는 언제나 되돌리기 상태입니다. 되돌릴 수 없는 줄은 흐리게 보입니다. 목록은 파일을 하나씩 확인하지 않으므로 `되돌리기 가능`은 그 종류의 작업을 되돌릴 수 있다는 뜻이고, 실제 확인은 `u`의 미리보기에서 합니다.

| 키 | 하는 일 |
|---|---|
| Enter | 그 건의 내용: 원래 폴더와 대상, 항목마다 됨/일부/실패(이유), 덮어썼거나 합쳤는지. ↑↓로 항목 선택, Esc로 목록 |
| `o` | 그 항목이 지금 있는 폴더로 활성 패널 이동. 복사·이동은 대상, 이름 변경은 그 폴더, 지우지 못한 항목은 원래 폴더, 휴지통은 휴지통 보기(없는 OS는 알림). 서버의 것은 그 서버를 연 패널이 있을 때 그 패널에서 열고, 없으면 그 서버에 있다고 알립니다. 없어졌으면 그렇게 알립니다. 지운 항목은 갈 곳이 없다고 알립니다 |
| `u` | 그 작업 전체 되돌리기 (먼저 [미리보기](#저널에서-되돌리기)를 묻고, 기본은 취소) |
| `/` | 거르기 (이름, 폴더, 서버, 작업) |
| `[` `]` | 오늘 / 이번 주 / 전부 (다른 창의 탭과 같은 키) |
| `y` / `Y` | 커서의 한 줄 / 보이는 줄 전부를 클립보드에 복사 (내용 화면의 `y`는 그 건 전체) |
| `d`, Delete, F8 | 기록 한 건 지우기 (빨간 확인 창, 기본은 취소). 파일은 건드리지 않습니다 |
| `c` | 모든 기록 지우기 (빨간 확인 창, 기본은 취소). 파일은 건드리지 않습니다 |
| `r` / `f` / Esc | 다시 읽기 / 전체 화면 전환 / 필터 지우기, 내용에서 나가기, 닫기 |

- **적는 것**: 복사·이동(이 컴퓨터끼리, 서버를 오가는 것), 휴지통으로 삭제, 영구 삭제(Shift+F8, `sudo`로 지운 것, 서버의 삭제), 이름 변경과 일괄 이름 변경, 새 폴더(F7)·새 파일(Shift+F7), 권한 변경(chmod, 실행 권한 켜고 끄기)과 소유자 변경(chown), 휴지통 보기의 복원·영구 삭제·비우기. 권한·소유자 변경은 이 컴퓨터의 것은 항목마다 전 값과 후 값을 적고(바뀌지 않은 항목은 적지 않음), `-R`로 바꾼 폴더는 그 폴더의 값만 적습니다. `sh`가 있는 서버에서 바꾼 것도 같게 적고(바꾸기 앞뒤로 한 번씩 더 살펴봅니다), SFTP만 되는 서버와 살펴보지 못한 것은 값 없이 적습니다. 서버의 이름 변경·새 폴더·새 파일은 같은 명령 안에서 식별값을 읽어 둡니다(저널을 꺼 두면 읽지 않음). 한 작업이 한 줄이고, 고른 최상위 항목만 적습니다(폴더 안의 파일은 늘어놓지 않음). 항목마다 결과(실패 이유는 비밀번호 꼴을 가려서), 뒷날 되돌리기 위한 값(크기, 수정 시각, 파일 식별값, 휴지통 항목 ID, 새 이름), 원래 있던 폴더에 합쳐졌는지·파일을 덮어썼는지, 서버 이름과 양쪽 폴더, hdir 버전이 들어갑니다. 1000개를 넘으면 된 것과 안 된 것을 골고루 1000개까지 이름으로 적고 나머지는 개수만 셉니다.
- **플러그인**: `quiet`·`screen` 동작을 한 번 실행할 때마다 한 건입니다. 플러그인, 동작 이름, 끝난 모양을 적고 명령, 출력, 고른 줄, 적은 값은 적지 않습니다(플러그인이 알린 파일 경로는 그대로 적습니다). 이 기록은 `u`로 되돌릴 수 없습니다. 플러그인이 [`HDIR_JOURNAL`](docs/plugins.md)로 알린 일은 항목으로 남고, 만든 파일과 옮긴 파일은 복사·이동 기록이 따로 남아 그 실행에서 새로 생긴 것만 되돌립니다.
- **배포 레시피**: 실행 한 번이 한 건입니다. 레시피 이름, 서버, 단계마다 종류(`2단계 서비스`)와 결과를 적고, 명령과 출력, 물어서 받은 값은 적지 않습니다. 실패한 단계의 이유는 [실패 기록](#실패-기록)과 같아서, 파일이나 서비스, 컨테이너의 이름에 넣은 값은 이유에 보일 수 있습니다. 명령, 폴더 맞추기, 서비스, 컨테이너 단계에는 `되돌릴 수 없음`이 붙고, 레시피 실행 한 건은 통째로 `u`로 되돌릴 수 없습니다. 도중에 실패한 명령, 폴더 맞추기, 서비스, 컨테이너 단계는 어디까지 했는지 알 수 없어 `일부`로 적습니다. 올린 파일은 복사로 따로 한 건이 남고, 다른 [올린 파일](#저널에서-되돌리기-서버)처럼 되돌립니다.
- **적지 않는 것**: 읽기(보기, 둘러보기, 검색), 셸과 바깥 프로그램(편집기 등)이 한 일(hdir은 그것들이 무엇을 했는지 모릅니다), 플러그인의 읽기(목록, `view` 동작), 압축 만들기·풀기, 심볼릭 링크 만들기, `.env` 창의 권한 줄이기(`P`). 되돌리기(Ctrl+Z, 저널의 `u`)는 새 기록이 아니라 그 기록에 "되돌렸다"는 줄을 덧붙입니다. 아무것도 되지 않은 작업은 [실패 기록](#실패-기록)에만 남고, 일부만 되면(한 항목이 반만 된 것도 포함) 저널에 `일부`로 남습니다.
- **서버의 삭제**: SFTP로 지울 때는 항목마다 지워졌는지 알 수 있어, 취소했거나 실패해도 지워진 것을 적습니다. 지우는 중에 hdir을 끝내면 그때까지 안 것을 적고 작업 중이던 항목은 `일부`로 적습니다. `sh`가 있는 서버(`rm -rf`)에서 취소했거나 실패하면 무엇이 지워졌는지 알 수 없어 이유와 함께 `일부`로 적습니다(이름이 아주 많아 명령을 여러 번에 나눴으면 그 명령의 항목만). 시작하기 전에 거부된 것은 적지 않습니다.
- **끝을 모르는 작업**: hdir을 끝낼 때 기다리는 시간(최대 5초) 안에 멈추지 않은 복사·이동·삭제와, 하던 중에 끊긴 작업은 어디까지 됐는지 알 수 없어 모든 항목을 `일부`로 적습니다(서버의 삭제는 위와 같음).
- **식별값은 참고용**: 크기·수정 시각·파일 식별값은 작업이 끝난 뒤에 읽은 것이라, 그 뒤에 다른 프로그램이 바꿨을 수 있습니다. 합쳐진 폴더에는 적지 않고, 느린 디스크에서 작업하자마자 hdir을 끝내면 빠질 수 있습니다. 되돌리기에 쓸 때는 파일을 다시 확인해야 합니다.
- **위치**: 설정 폴더의 `log/journal.jsonl`, 한 줄에 JSON 객체 하나. 파일은 사용자만 읽을 수 있고(macOS·Linux: 파일 0600, `log` 폴더 0700) 심볼릭 링크는 따라가지 않습니다. `sudo hdir`로 실행했고 설정 폴더(또는 그 위)가 다른 사용자의 것이거나 남이 쓸 수 있으면 적지 않습니다. 쓰지 못해도 작업은 막거나 실패시키지 않습니다. 여러 hdir을 함께 켜도 같은 파일에 적습니다.
- **한도**: 30일(`journal_keep_days`, 1~3650), 최대 5000건 또는 8MB. 넘으면 오래된 것부터 지웁니다.
- **끄기**: `config.toml`에 `journal = false`(기본 `true`). 이미 적은 것은 지우지 않고 창에서 계속 볼 수 있습니다. 꺼 둔 동안에도 이미 있는 기록을 되돌리면 그 표시 줄은 덧붙입니다(같은 작업을 두 번 되돌리지 않기 위해).

#### 저널에서 되돌리기

저널 창에서 `u`를 누르면 커서의 작업 전체를 되돌립니다. 이 컴퓨터에서 한 작업, 서버에서 이 컴퓨터로 받은 복사, 서버에 [올린 파일, 그리고 서버에서 한 이동·이름 변경·새 폴더·새 파일·권한과 소유자 변경](#저널에서-되돌리기-서버)이 됩니다. 규칙은 Ctrl+Z와 같습니다: 덮어쓰지 않고, 확실하지 않으면 그대로 두고 알립니다. 며칠 지난 작업일 수 있으므로 항목마다 다시 확인합니다.

| 작업 | 되돌리면 | 건너뛰는 경우 |
|---|---|---|
| 이동 | 원래 있던 곳으로 | 원래 자리에 다른 것이 있음, 원래 폴더(또는 그 위)가 링크로 바뀜, 지금 것이 기록한 것과 다름(파일 식별값·크기·수정 시각), 있던 폴더에 합쳐진 폴더 |
| 이름 변경, 일괄 이름 변경 | 옛 이름으로 (서로 바꾼 이름도) | 옛 이름을 다른 것이 씀, 새 이름의 것이 다른 것 |
| 새 폴더, 새 파일 | 휴지통으로 (빨간 확인 창) | 비어 있지 않거나 다른 것 |
| 휴지통 | 기록한 휴지통 항목을 복원 | 휴지통에 없음(비움), 원래 자리에 다른 것이 있음, 원래 폴더가 링크로 바뀜. 휴지통 보기가 없는 macOS는 Finder 휴지통을 열어 주며 '되돌려 놓기'로 복원합니다 |
| 복사(이 컴퓨터끼리, 서버에서 받은 것) | 복사본을 휴지통으로 (빨간 확인 창). 영구 삭제는 하지 않습니다 | 덮어썼는지 알 수 없는 예전의 서버에서 받은 기록(`덮어썼는지 알 수 없는 예전 기록`), 덮어쓴 파일(`덮어쓴 파일은 되돌릴 수 없음`: 옛 파일은 돌아오지 않음), 있던 폴더에 합쳐진 폴더, 지금 것이 다름(파일 식별값·크기·수정 시각), 복사본의 위 폴더가 링크(junction)로 바뀜, 폴더 안의 파일 수나 크기 합이 복사 때와 다르거나 세어 두지 않음(`그 뒤에 바뀌었을 수 있음`), 휴지통이 없는 곳(`휴지통이 없는 곳`: 그대로 둠) |
| 권한·소유자 변경 | 전 값으로 | 지금 값이 바꾼 값이 아님, 다른 것, 위 폴더가 링크, setuid·setgid를 돌려놓아야 하는데 그 뒤에 수정·상태 변경 시각이 달라짐(`그 뒤에 바뀌어 setuid·setgid는 되돌리지 않음`), `-R`로 바꾼 폴더(`하위 항목의 이전 값을 모름`), 다른 사용자에게서 받아 올 권한이 없음(소유자) |
| 휴지통에서 복원 | 다시 휴지통으로 (빨간 확인 창) | 지금 것이 다름(파일 식별값·크기·수정 시각), 위 폴더가 링크, 폴더 안의 파일 수나 크기 합이 복원 때와 다르거나 세어 두지 않음(`그 뒤에 바뀌었을 수 있음`), 휴지통이 없는 곳 |
| 서버의 이름 변경 | 옛 이름으로 | 그 자리에 없음, 다른 것, 옛 이름을 다른 것이 씀, 읽거나 들어갈 수 없음 |
| 서버의 새 폴더, 새 파일 | 서버에서 지움 (빨간 확인 창, 휴지통 없음). 빈 폴더는 `rmdir`, 파일은 빈 일반 파일일 때만 | 비어 있지 않음, 다른 것 |
| 서버의 권한·소유자 변경 | 전 값으로 | 지금 값이 바꾼 값이 아님, 다른 것, 링크, setuid·setgid를 돌려놓아야 함(서버에서는 언제나), `-R`, SFTP 서버 |
| 서버 안에서의 이동 | 원래 폴더로 이름을 바꿔서 | 원래 이름을 다른 것이 씀, 원래 폴더가 없거나 다른 폴더임, 지금 것이 다름, 무언가를 덮어썼거나 합쳐진 것 |
| 서버에 올린 파일 | 서버의 복사본을 **영구히** 지움 (빨간 확인 창) | 폴더, 링크, 덮어썼거나 합쳐졌거나 일부만 올린 것, 서버의 것이 다름, 이 컴퓨터의 원본이 없거나 바뀜 |
| 영구 삭제, 휴지통의 영구 삭제·비우기, 서버의 그 밖의 작업(서버의 삭제, 서버 안의 복사, 서버에서 서버로), 배포 레시피 실행 자체, 플러그인 실행 기록 | 되돌릴 수 없음 | |

- **복사한 폴더**: 파일 수와 크기 합은 이 컴퓨터끼리의 복사에서 폴더 하나만 골랐을 때에만 적어 둡니다. 여러 개를 함께 복사했거나 서버에서 받은 폴더는 세어 두지 않아 건너뜁니다(받은 파일은 되돌립니다). 안의 파일이 크기가 같은 채 바뀐 것은 알 수 없으며, 그래도 휴지통으로 갈 뿐 지워지지 않습니다. 휴지통에서 복원한 폴더는 복원한 직후에 세며, 3초 안에 다 세지 못하면 세어 두지 않습니다.
- **휴지통이 없는 곳**(Windows 네트워크 드라이브 등)은 실제로 보내 봐야 알 수 있어, 미리보기에는 되돌릴 수 있는 것으로 나오고 실행에서 `휴지통이 없는 곳`으로 건너뜁니다.
- **권한·소유자**: `sudo`는 쓰지 않습니다. 소유자를 바꾸며 지워진 setuid·setgid 비트는 돌려놓지 않습니다.
- **미리보기**: "N개 중 M개 되돌릴 수 있음, K개 건너뜀"과 옮길 개수와 파일 크기(세어 둔 복사 폴더는 포함, 나머지 폴더는 `크기 안 셈`), 휴지통으로 보낼 때는 보낼 항목의 이름과 건너뛰는 항목마다의 이유를 보여 줍니다. 없어져서 다시 만들어야 하는 폴더는 `만들 폴더`로 늘어놓습니다(원래 권한이 아니라 기본 권한). Ctrl+Z만 되돌릴 수 있는 것(합쳐진 폴더 등)이 있으면 알립니다. 복사를 되돌릴 때 원본이 제자리에 없는 것이 있으면 `원본이 이제 없음`과 개수, 항목을 알립니다(복사본이 마지막일 수 있음). 서버에서 받은 복사는 서버의 원본을 확인하지 않으며 그렇게 알립니다. 권한·소유자는 항목마다 지금 값과 돌아갈 값을 `0600 → 0644`처럼 보여 줍니다. 긴 목록은 ↑↓·PgUp·PgDn·Home·End로 넘깁니다. 기본은 취소입니다. 그 뒤의 작업이 같은 파일을 다시 옮겼으면 "이후 작업이 이 파일을 다시 옮겼습니다"라고 알리며, 그 뒤의 작업은 대신 되돌리지 않습니다.
- **실행**: 항목마다 직전에 다시 확인합니다. 미리보기 뒤에 달라진 것은 `바뀜`으로 건너뜁니다(그 뒤에 원본이 없어진 복사본도). 미리보기에 없던 것은 하지 않습니다. macOS에서는 Finder가 느리므로 휴지통으로 50개까지 한 번에 보내며, 다시 확인하는 것도 그 묶음 직전입니다. Finder가 암호를 물으며 기다리는 동안 바뀐 항목은 알아차리지 못합니다(휴지통으로 갈 뿐 지워지지 않습니다). Finder가 답하지 않으면 그렇게 알리고, 작업 목록에서 취소하면 기다리지 않습니다. 그때 Finder가 마저 옮긴 항목은 되돌리지 않은 것으로 적힙니다. 작업 목록(`w`)에 보이고, 그 줄을 취소하거나 hdir을 끝내면 하던 것까지 하고 멈추며 되돌린 것은 적습니다. 이동, 복사, 새 폴더와 파일, 휴지통에서 복원한 것, 권한·소유자 변경은 항목 사이에서 멈춥니다. 폴더를 세는 중에도 멈춥니다. 미리보기에서 센 폴더는 그 폴더(식별값·수정 시각)가 그대로면 다시 세지 않으므로, 확인 창이 떠 있는 동안 깊은 곳에만 더해진 파일은 알아차리지 못합니다(휴지통으로 갈 뿐 지워지지 않습니다). 이름 변경(일괄 포함)과 휴지통 복원은 한 묶음이라 시작한 뒤에는 중간에 멈추지 않으며, 다시 확인도 묶음을 시작하기 직전에 한 번 합니다.
- **일부만 처리된 항목**은 어디까지 됐는지 알 수 없어 건너뜁니다. 1000개를 넘어 이름을 적지 않은 항목도 건너뜁니다. 폴더는 안의 항목이 늘거나 줄면 수정 시각이 바뀌므로 `그 뒤에 바뀜`으로 둡니다.
- **Ctrl+Z와 함께**: 저널에서 다 되돌린 작업은 Ctrl+Z 목록에서도 빠집니다. 일부만 되돌렸으면 남은 것은 Ctrl+Z에 그대로 있습니다. Ctrl+Z로 되돌린 작업은 저널에 `되돌림 완료`나 `일부 되돌림`으로 보입니다. 두 번 되돌리지 않도록 둘이 같은 기록 ID를 쓰며, 되돌리는 도중에 hdir이 강제 종료되면 항목마다의 확인만이 이를 막습니다. 저널에서 되돌리다가 이름이 반만 바뀐 채 남으면 `u`를 다시 눌러 원래 이름을 줄 수 있습니다.
- **기록**: 원래 줄은 바꾸지 않고 `{"op":"undo","undoes":"<id>",…}` 줄을 덧붙입니다.

##### 저널에서 되돌리기: 서버

- **접속**: 왼쪽이나 오른쪽 패널이 그 서버(기록의 서버 이름)에 접속해 있어야 합니다. hdir이 되돌리려고 새로 접속하지는 않으며, 없으면 `web1에 접속한 패널이 있어야 되돌릴 수 있음`처럼 알립니다. SFTP만 되는 서버(Windows 서버 포함)는 되돌릴 수 없습니다. 식별값 없이 적은 예전 기록도 같습니다.
- **확인**: 미리보기에서 한 번에 살펴보고, 실행은 항목마다 한 번의 명령 안에서 확인하고 바로 바꿉니다(파일 식별값, 권한·소유자는 지금 값까지). 항목이 링크면 권한·소유자를 바꾸지 않고 따라가지도 않습니다. 위 폴더가 링크(`current` 같은 것)인 것은 괜찮으며, 링크가 다른 곳을 가리키게 되어 거기 있는 것이 다르면 그대로 둡니다. 읽을 수 없는 것은 `없음`이 아니라 오류로 알립니다.
- **지우기**: 새로 만든 빈 폴더와 빈 파일, 그리고 올린 파일만 지웁니다. 서버에는 휴지통이 없어 그대로 없어집니다. 그 밖의 것은 지우지 않습니다.
- **서버 안에서의 이동**: 같은 서버의 두 패널 사이에서 옮긴 파일과 폴더를 원래 폴더와 이름으로 돌려놓습니다. 그 경로에 옮길 때의 그 폴더가 그대로 있고(`current` 같은 링크가 이제 다른 폴더를 가리키면 하지 않음) 같은 파일시스템이며 이름이 비어 있을 때만 합니다(`mkdir`도 덮어쓰기도 하지 않음). Ctrl+Z로는 되돌리지 않습니다.
- **올린 파일**: `sh`가 있는 서버에 이 컴퓨터에서 올린 일반 파일(F5, 배포 레시피의 올리기)을 지웁니다. 확인 창에 `서버에서 영구히 지움 (휴지통 없음): N개`와 이름이 나오고 처음에는 취소가 골라져 있습니다. 서버의 파일이 올렸을 때의 그 파일(식별값·크기·수정 시각)이고 **이 컴퓨터의 원본이 같은 크기와 수정 시각으로 남아 있을 때만** 지웁니다. 미리보기와 항목마다 지우기 직전에 확인합니다. 폴더는 지우지 않습니다. 올린 직후에 서버의 것이 원본과 크기·시각이 다르면 식별값을 적지 않아 되돌릴 수 없습니다. 원본이 보낸 같은 초 안에 크기가 같게 바뀐 것은 알 수 없습니다.
- **한계**: 서버의 시각은 초 단위라 같은 초 안에 크기가 같게 바뀐 것은 알 수 없고, setuid·setgid는 돌려놓지 않습니다. 서버는 hdir에 적은 이름으로 알아보므로, 같은 이름이 다른 컴퓨터를 가리키게 됐다면 식별값과 시각(권한·소유자는 식별값과 지금 값)으로만 구별합니다. 명령 안에서 확인과 변경 사이에 다른 프로그램이 바꾼 것은 알 수 없습니다. 실행 중에 연결이 끊기면 하던 항목은 `되돌렸는지 알 수 없음`으로 알리고 나머지는 하지 않으며, 확인된 것만 되돌렸다고 적습니다.
- **Ctrl+Z**: 서버의 이름 변경·새 폴더·새 파일을 Ctrl+Z로 되돌려도 저널에 적히고, 저널에서 되돌리면 Ctrl+Z 목록에서 빠집니다.

### Journal

hdir keeps a record of what you do: each file operation done in hdir adds one line to a file on this computer when it ends. It is never sent anywhere.

**The journal window** (leader `\ x J` with a capital J, the F9 menu, the command palette `Journal`; bind `journal` under `[keys.bind]`, no default key) is one of the [tool windows](#tool-windows). It lists the newest first under its day (today, yesterday, then dates): time, operation, the item (the first one and how many more), where it went (for a deleted or new one its folder) and a state in words: `can undo`, `partly`, `undone`, `partly undone`, `cannot undo`, `put back in Finder` (a trash record on macOS, which has no trash view), and also `deleted for good` and `partly failed`. On a narrow screen `partly failed` goes first and then `deleted for good`, so that the name stays; the one word left is always whether it can be undone. What cannot be undone is greyed. The list does not look at each file, so `can undo` means the kind of operation can be undone; the real check is the preview of `u`. The top line counts today's and this week's (from Monday).

| Key | Does |
|---|---|
| Enter | The record in full: from and to, each item ok, partly or failed with why, and whether it replaced a file or was merged into a folder; Up/Down choose an item; Esc goes back |
| `o` | Moves the active panel to the folder where the item is now: the destination of a copy or move, the folder of a rename, where it was for one that was not deleted, the trash view for the trash (said where there is none). A server's item opens in a panel connected to that server, else it says where it is. Says when it is gone, and that a deleted item leads nowhere |
| `u` | Undo the whole operation ([preview](#undo-from-the-journal) first; Cancel is the default) |
| `/` | Filter (names, folders, server, operation) |
| `[` `]` | Today / this week / all (the tab keys of the other windows) |
| `y` / `Y` | Copy the line under the cursor / all visible lines (`y` inside copies the whole record) |
| `d`, Delete, F8 | Remove one record (red question, Cancel is the default). No file is touched |
| `c` | Clear all records (red question). No file is touched |
| `r` / `f` / Esc | Read again / full screen / clear the filter, leave the record, close |

- **Recorded**: copy and move (on this computer and to, from or between servers), delete to the trash, permanent delete (Shift+F8, with `sudo`, on a server), rename and batch rename, new folder and new file, permission changes (chmod, the execute toggle) and owner changes (chown), and restoring, deleting and emptying in the trash view. A permission or owner change on this computer keeps each item's value before and after (an item that did not change is left out), a folder changed with `-R` keeps its own values only. A change on a server with `sh` is recorded the same way (with one more look before and after it); one on an SFTP-only server, or one that could not be looked at, is recorded without values. A rename, new folder or new file on a server has its identity read in the same command (not while the journal is off). One operation is one line, with the top-level items you chose only, each with its result (the reason of a failure has credentials masked) and what a later undo needs (size, modified time, file identity, trash entry id, new name), whether a folder was merged into one that was there or a file replaced, the server's name and both folders, and the hdir version. Past 1000 items, a thousand are named, some of those that were done and some of those that were not, and the rest are counted.
- **Plugins**: each run of a `quiet` or `screen` action is one record: the plugin, the action and how it ended; no command, output, row or typed value (paths of files that the plugin names are kept as they are). `u` cannot undo it. What the plugin tells through [`HDIR_JOURNAL`](docs/plugins.md) is listed in it, and the files it made or moved have copy and move records of their own, which are undone only for what is new from that run.
- **Deploy recipes**: one run is one record: the name of the recipe, the server, and of each step its kind (`step 2, service`) and how it ended. Commands, their output and the values you were asked for are not in it. Why a step failed is told as in the [failure log](#failure-log): a value that is part of the name of a file, a service or a container may show there. Commands, services and containers are marked `cannot undo`, and `u` undoes nothing of a recipe run as a whole. One that failed midway is `partly`: how far it came is not known. The files that were sent have a copy record of their own, undone like any [uploaded file](#undo-from-the-journal-servers).
- **Not recorded**: reading; the shell and outside programs (hdir does not know what they did); what a plugin only reads (its list, a `view` action); making and extracting archives; making symbolic links; tightening permissions in the `.env` window (`P`). An undo (Ctrl+Z, or `u` here) is not a record of its own: it adds a line that says the record was undone. An operation where nothing was done is in the failure log only; one that was partly done (an item done by half, too) is here, marked `partly`.
- **Deletes on a server**: over SFTP what became of each item is known, so what is gone is recorded also after a cancel or a failure. If hdir quits while it runs, what is known by then is recorded and the item being worked on is `partly`. On a server with `sh` (`rm -rf`) what went is not known after a cancel or a failure: its items are recorded as `partly` with the reason (of very many names, sent in several commands, those of the command that failed). One that was refused before it began is not recorded.
- **When the end is not known**: a copy, move or delete that does not stop while hdir waits as it quits (5 seconds at most), or that broke off, has every item recorded as `partly` (a delete on a server: as above).
- **Identity is a hint**: size, modified time and file identity are read after the operation, so another program may have changed the file since; a merged folder has none, and it may be missing when hdir quits right after an operation on a slow drive. Whatever reverses an operation has to look at the file again.
- **Place**: `log/journal.jsonl` in the config folder, one JSON object a line, readable by you alone (macOS, Linux: file 0600, folder 0700); links are not followed, and under `sudo hdir` nothing is written in a folder owned or writable by someone else. A failed write never blocks or fails the operation. Several hdir at once write to the same file.
- **Limits**: 30 days (`journal_keep_days`, 1 to 3650), at most 5000 records or 8 MB; the oldest go first.
- **Off**: `journal = false` in `config.toml` (default `true`). What is there stays and can still be read in the window. Undoing a record that is there still adds its undo line, so that nothing is undone twice.

#### Undo from the journal

`u` in the journal window undoes the whole operation under the cursor, for what was done on this computer, for copies downloaded to it, and for [uploads to a server, and moves, renames, new folders and files and permission or owner changes on it](#undo-from-the-journal-servers). The rules are those of Ctrl+Z: nothing is overwritten, and what cannot be told for sure is left alone and said. The operation may be days old, so every item is checked again.

| Operation | Undone by | Skipped when |
|---|---|---|
| Move | moving back where it was | something else is at the old place, the old folder (or one above it) is a link now, what is there now is not what was recorded (file identity, size, modified time), a folder merged into one that was there |
| Rename, batch rename | the old names back (also swapped ones) | the old name is taken, or what has the new name is something else |
| New folder, new file | to the trash (red question) | not empty, or something else |
| Trash | restoring the recorded trash entry | it is not in the trash (emptied), something is at the old place, or the old folder is a link now. macOS has no trash view: the Finder trash is opened, restore with 'Put Back' |
| Copy (on this computer, or downloaded from a server) | the copies go to the trash (red question); nothing is ever deleted for good | a download recorded by an older version that may not have noted a replaced file (`an older record: it may have replaced a file`), it replaced a file (the old one would not come back), a folder merged into one that was there, what is there is not what was recorded (file identity, size, modified time), a folder above the copy is a link or junction now, a folder holds another number of files or bytes than were copied or was never counted (`may have changed after the operation`), the place has no trash (`no trash there`: it stays) |
| Permission or owner change | the old value back | the value is not the one that was set, it is something else, a folder above is a link, a folder changed with `-R` (`the previous values below are not known`), setuid or setgid would be set again on something modified or changed since (`changed since: setuid/setgid bits are not given back`), no right to take it back from another user (owner) |
| Restore from the trash view | to the trash again (red question) | what is there is not what was restored (file identity, size, modified time), a folder above is a link, a folder holds another number of files or bytes than were restored or was never counted (`may have changed after the operation`), the place has no trash |
| Rename on a server | the old name back | it is not there, it is something else, the old name is taken, it cannot be read or entered |
| New folder, new file on a server | removed there (red question, no trash): `rmdir` for the folder, the file only while it is an empty regular file | not empty, something else |
| Permission or owner change on a server | the old value back | the value is not the one that was set, it is something else, a link, setuid or setgid would be set again (always, on a server), `-R`, an SFTP server |
| A move within one server | renamed back into the old folder | the old name is taken, the old folder is gone or is another one, what is there differs, what replaced something or was merged |
| A file uploaded to a server | the copy on the server is removed **for good** (red question) | a folder, a link, what replaced a file, was merged or went up in part, a copy that differs, an original here that is gone or changed |
| Permanent delete, deleting or emptying in the trash view, anything else on a server (a delete there, a copy within it, server to server), a deploy recipe run itself, the record of a plugin run | cannot be undone | |

- **Copied folders**: the number of files and their size are kept only for a copy on this computer of one folder chosen alone. Folders copied with other items, and downloaded folders, were never counted and are skipped (downloaded files are undone). A file inside that was changed and kept its size is not noticed; it goes to the trash all the same, not for good. Folders restored from the trash are counted right after they were restored; what cannot be counted within 3 seconds stays uncounted.
- **A place without a trash** (a Windows network drive, for one) is only known by trying: the preview shows the item as one that can be undone, and the run skips it as `no trash there`.
- **Permissions and owners**: `sudo` is not used. The setuid and setgid bits that a change of owner took away are not set again.
- **Preview**: "M of N can be undone, K skipped", how many will move and the size of the files (counted copy folders are included, other folders are `not sized`), the names of what goes to the trash, and why each skipped item is. Folders that are gone and have to be made again are listed as `To make` (with the default permissions, not those they had). It says when some items can only be undone by Ctrl+Z (a merged folder, for one). When a copy is undone and its original is not at its place any more, `The original is gone`, how many and which are said (the copy may be the last one); of a download it is said that the originals on the server were not looked at. Of permissions and owners each item is listed with its value now and the one it gets back, `0600 → 0644`. A long list scrolls with Up/Down, PgUp/PgDn, Home and End. Cancel is the default. When a later operation moved the same file, it says "a later operation moved this file again"; that later one is not undone for you.
- **Run**: each item is checked again right before. What changed since the preview is skipped as `changed since` (also a copy whose original went meanwhile), and nothing the preview did not show is done. On macOS, where the Finder is slow, up to 50 items go to the trash in one call and are checked right before it; what changes while the Finder waits with a question for a password is not noticed (it goes to the trash, not for good). When the Finder does not answer, that is said, and a cancel in the job list does not wait for it; what the Finder still moves then is recorded as not undone. It is listed in the job list (`w`); cancelling it there, or quitting hdir, stops it after what it is at, and what is back is recorded. A move, a copy, new folders and files, restored items and permission or owner changes stop between two items, also while a folder is being counted. A folder counted for the preview is not counted again while it is the same one, modified at the same time, so a file added only deep inside while the question is open is not noticed (it goes to the trash, not for good). A rename (also a batch) and a restore from the trash are one step: once begun they are not stopped in the middle, and their check is made once, right before the step.
- **Partly done items** are skipped, as how far they went cannot be told, and so are items past 1000, which were not named. A folder's modified time changes when something is added to or removed from it, so such a folder is left as `changed after the operation`.
- **With Ctrl+Z**: an operation undone here in full leaves the Ctrl+Z list too; of one undone in part, what is left stays for Ctrl+Z. One undone with Ctrl+Z shows as `undone` or `partly undone`. The two share the id of the record so that nothing is undone twice; if hdir is killed while an undo runs, only the check of each item guards that. A name that an undo from the journal left half way can be given its old name with `u` again.
- **Record**: the original line is not changed; a line `{"op":"undo","undoes":"<id>",…}` is added.

##### Undo from the journal: servers

- **Connection**: the left or the right panel has to be connected to that server (the server name of the record). hdir opens no connection for an undo; without one it says, for one, `Undoing needs a panel connected to web1`. A server with SFTP only (Windows servers among them) cannot undo, and neither can an older record without an identity.
- **Checks**: the preview looks at everything at once; the run checks each item and changes it in one command (file identity, and for permissions and owners the value it has). The permissions and owner of a link are never changed, and it is not followed. A folder above may be a link (`current`, for one); when it leads somewhere else by now and something else is there, that is left alone. What cannot be read is an error, never `not there`.
- **Removing**: only an empty folder and an empty file that were made, and an uploaded file. A server has no trash: they are gone. Nothing else is removed.
- **A move within the server**: files and folders moved between two panels of one server go back to their folder and name, only while the folder at that path is still the one they came from (not when a link like `current` leads to another one by now), on the same file system, and the name is free (no `mkdir`, nothing is replaced). Ctrl+Z does not undo it.
- **Uploaded files**: a regular file sent from this computer to a server with `sh` (F5, or the upload of a deploy recipe) is removed. The question says `To remove from the server for good (no trash): N` with the names, and Cancel is the default. It is removed only while it is still the file that arrived (identity, size, time) **and the original is still on this computer with the same size and time**: looked at in the preview and again right before each item. No folder is removed. A file that does not have the size and time of the original right after it was sent is recorded without identity and cannot be undone. An original changed within the second it was sent in, its size as it was, is not noticed.
- **Limits**: times on a server are whole seconds, so a change of the same size within the same second is not noticed, and setuid and setgid are not given back. A server is known by its name in hdir: if that leads to another computer by now, only the file identity and the time (for permissions and owners, the identity and the value) tell its items apart. What another program changes between the check and the change inside the command is not noticed. When the connection is lost during a run, the item in progress is told as `whether it was undone is not known`, the rest are not done, and only what is known to be back is recorded as undone.
- **Ctrl+Z**: a rename, new folder or new file on a server that Ctrl+Z undoes is noted in the journal, and one undone in the journal leaves the Ctrl+Z list.

### `.env` 값 가리기

`.env`, `.envrc`, `.env.*`, `*.env` 파일(로컬·SSH 원격 패널과 이를 가리키는 심볼릭 링크, 압축 파일 안 모두 포함; 단 하드 링크는 이름만 다르므로 알아볼 수 없음)은 화면 공유나 탐색 중 비밀 값이 노출되지 않도록 미리보기(빠른 보기·개발자 모드·넓은 화면 정보 열), F3 뷰어, 파일 내용 찾기(`Alt+F7`) 결과·미리보기에서 값을 기본으로 가립니다(`••••••••`). `.env.example`·`.env.sample`·`.env.template`·`.env.dist`·`.env.schema`·`.env.defaults`(및 `*.example.env` 같은 템플릿 이름)는 가리지 않습니다.

- **안전 우선(fail-closed)**: `KEY=값`과 `export KEY=값`의 값(빈 값은 그대로; 단 밑줄 없는 8자 이상 비-대문자 빈 키 `S3BUCKET=`·`hostname=` 등은 base64 끝줄 오인을 막기 위해 줄 전체를 가림), 주석 처리된 변수(`# KEY=값`), 그 밖의 주석 줄, 여러 줄 값(따옴표·PEM 키·줄 끝 `\`), 닫히지 않은 따옴표, base64 끝 패딩 줄, 해석할 수 없는 줄, 큰 파일의 중간부터 읽은 창까지 모두 가립니다. `mask_env = true`인 동안 외부 미리보기 훅(`[[preview]]`)도 건너뛰어 원문이 새지 않도록 합니다.
- **F3 뷰어**: 처음에는 가린 상태로 열리고, `v`(또는 `\ v`, `[keys.viewer]`의 `toggle_env_mask`)로 원문과 가리기 상태를 오갑니다. 가린 상태에서는 `/` 검색이 보이는 키 이름만 찾고(비밀 값은 찾지 않음), JSON 보기(`J`)와 필드 필터(`f`/`&`)는 막힙니다.
- **`.env` 도구 창**(`\ x E` 또는 명령 팔레트 `Ctrl+E`에서 `env`): 로컬 폴더의 `.env*` 파일을 반대편 패널 자리에 열어 표로 보고 편집합니다(기본 가림). 지금 폴더에 `.env`, `.env.*`, `.envrc`, `*.env` 파일(숨긴 것도)이 있을 때만 열리고, 없으면 메뉴에 흐리게 나오며 이유를 알려 줍니다. `v`/`V`(한 줄·전체 보기 토글), `a`/`F7`(추가), `e`/`Enter`/`F4`(수정), `t`/`Space`/`F2`(주석 전환), `d`/`F8`/`Delete`(삭제, 취소 기본), `y`/`Y`(값·`KEY=VALUE` 복사, 상태 줄에 값 미표시), `u`(지금 탭의 프로필 `.env.dev`·`.env.staging` 등을 `.env` 자리에 넣기, 메뉴의 "이 파일을 .env로"; 아래 설명), `/`(필터, 비밀 파일은 키만 검색), `[`/`]`(파일 전환), `S`(`.env`↔`.env.example` 키 동기화, 취소 기본; `.env.example`에는 비밀 값·주석 없이 `KEY=`만 기록), `I`(`.gitignore` 추가, 취소 기본; 파일 위의 가장 가까운 `.gitignore`에, 없으면 저장소 맨 위에 그 파일만 가리키는 규칙을 적음. 링크인 `.gitignore`는 쓰지 않고, 뒤의 `!` 규칙 때문에 여전히 무시되지 않으면 알림. 신뢰하지 않은 Git 저장소는 건너뜀). `S`·`I`·`P`는 리더 메뉴에도 있음, `P`(Unix에서 나만 보게: 소유자의 읽기·쓰기 권한만 남김. `.env`는 프로그램이 아니므로 실행 권한도 뺌. `0644`→`0600`, `0750`→`0600`, `0440`→`0400`, 취소 기본; 질문에 보인 권한이 바뀌었으면 그대로 둠), `f`(전체 화면), `r`/`F5`(새로고침). 수정 창에는 값이 그대로 보입니다. 상단 경고 줄에 `.env.example` 누락·추가 키 수, `.gitignore` 누락·Git 추적 여부, 느슨한 권한(`0644!`/`0640!`)을 표시합니다. 저장 시 기존 권한(예: `0640`, Windows에서는 파일에 따로 준 접근 권한)을 유지하고, 새로 만드는 비밀 파일은 `0600`(템플릿·`.gitignore`는 `0644`)으로 생성하며(root로 실행하면 폴더 소유자의 것으로 만듦), 외부 변경이 감지되면 덮어쓰지 않고 알립니다. 여러 줄에 걸친 값은 창을 닫고(`q`) 패널에서 `F4` 편집기로 바꾸며, Windows에서 새로 만든 `.env`는 폴더의 권한을 받습니다. Windows에서 파일에 따로 준 권한을 옮기지 못하면 저장하지 않습니다. 예외: 권한이 없는 드라이브(FAT·exFAT)와, 권한 변경을 막는 네트워크 드라이브의 파일 가운데 폴더의 권한을 따르는 것은 따로 준 권한 없이 저장합니다.
- **프로필 전환(`u`)**: 프로필 파일의 바이트를 그대로 `.env`에 복사합니다(프로필 파일은 그대로). 먼저 더해지는·빠지는·값이 바뀌는 변수 이름만 보여 주고(값은 안 보임) `y`나 클릭일 때만 씁니다. 전의 `.env`는 같은 폴더의 `.env.hdir-bak` 하나에 남기며(소유자만 읽기. Windows에서는 사용자·SYSTEM·Administrators만이며 이를 지정하지 못하면 전환하지 않음. FAT·exFAT처럼 권한이 없는 드라이브는 예외. 매번 덮어씀) git이 이 파일을 무시하지 않거나 추적하면 알립니다. `.env.hdir-bak` 탭에서 `u`를 누르면 둘의 자리를 바꿉니다. `.env`·`.envrc`·템플릿 탭, `.env`가 링크인 경우, 묻는 사이에 `.env`나 `.env.hdir-bak`이 바뀐 경우에는 쓰지 않습니다. 자리를 바꾸는 동안에는 `.env.hdir-bak`의 내용을 `.env.hdir-swap`에도 같은 권한으로 두며, 그 내용이 다른 곳에 남지 않았을 때(쓰기와 되돌리기가 실패했거나 그사이 다른 프로그램이 파일을 바꾼 경우)에만 이 파일이 남습니다.
- **파일 내용 찾기(`Alt+F7`)**: `mask_env = true`인 동안 로컬·원격 내용 찾기에서 비밀 `.env` 파일은 가린 줄에서만 일치 여부를 검사하므로 비밀 값으로 검색되지 않으며, 결과 줄과 오른쪽 미리보기 창도 모두 가려 표시됩니다. 서버에서 찾을 때는 앞줄을 알 수 없어 주석 처리된 변수(`# KEY=값`)의 이름은 찾지 않습니다.
- **두 `.env` 파일의 비교(`Ctrl+K`)**: 줄 비교가 아니라 값을 가린 변수 비교로 열립니다(위 ".env 변수 비교").
- **`.env`와 다른 파일의 비교(`Ctrl+K`)**: 줄 비교에서 비밀 `.env` 쪽(이를 가리키는 링크 포함)의 줄은 값을 가려 보여 줍니다. 다른 줄은 `~`로 표시되지만 줄 안에서 어디가 다른지는 알 수 없습니다. 바이트로 비교하는 파일(이진·큰 파일 등)은 다르다고만 하고 위치는 알리지 않습니다.
- **가리지 않는 화면**: Git 창의 diff, 로그 따라가기(`Shift+F3`), 편집기(`F4`)는 값을 가리지 않습니다.
- **끄기**: `config.toml`에 `mask_env = false`(기본 `true`)를 넣으세요. 설정을 다시 읽으면 미리보기 캐시·현재 표시 중인 미리보기·열려 있는 F3 뷰어에 바로 반영되고, 열려 있는 내용 찾기는 처음부터 다시 찾습니다.

### Hiding `.env` values

Files named `.env`, `.envrc`, `.env.*` or `*.env` (local and SSH remote files as well as symlinks pointing to them, plus files inside archives; hard links cannot be detected by name) have their values hidden as `••••••••` by default in previews (Quick View, Dev mode, wide-screen info column), the F3 viewer, and content search (`Alt+F7`) results and preview. Template files ending in `example`, `sample`, `template`, `dist`, `schema` or `defaults` (such as `.env.example` or `app.template.env`) are left plain.

- **Fail-closed**: masks values of `KEY=value`, `export KEY=value`, commented assignments (`# KEY=value`), other comment lines, multiline values (quoted strings, PEM blocks, backslash continuations), unclosed quotes, base64 padding tails (for safety, empty non-all-uppercase keys of 8+ chars without `_`, such as `S3BUCKET=` or `hostname=`, are also masked in full), unparseable lines, and mid-file windows of large files. While `mask_env = true`, external preview hooks (`[[preview]]`) are skipped for secret `.env` files (and symlinks to them) so they cannot leak raw output.
- **F3 viewer**: opens hidden; press `v` (or `\ v`, `toggle_env_mask` under `[keys.viewer]`) to toggle plain text. While hidden, `/` searches only visible text (keys, never hidden values), and JSON mode (`J`) and field filters (`f`/`&`) are disabled.
- **`.env` tool window** (`\ x E` or `env` in the command palette `Ctrl+E`): opens local `.env*` files in a table beside the files (values hidden by default). Only in a folder with a `.env`, `.env.*`, `.envrc` or `*.env` file (hidden ones too); elsewhere it is dim in the menus and says why. Keys: `v`/`V` (reveal one/all), `a`/`F7` (add), `e`/`Enter`/`F4` (edit), `t`/`Space`/`F2` (toggle comment), `d`/`F8`/`Delete` (delete, Cancel default), `y`/`Y` (copy value or `KEY=VALUE`, status never shows the value), `u` (put the profile of the tab, such as `.env.dev` or `.env.staging`, into the place of `.env`; "Use as .env" in the menu, see below), `/` (filter; keys only on secret files), `[`/`]` (switch files), `S` (sync `.env` ↔ `.env.example`, Cancel default; `.env.example` receives only `KEY=` names, never secret values or comments), `I` (add to `.gitignore`, Cancel default; a rule for exactly this file in the nearest `.gitignore` above it, else at the top of the repository; a `.gitignore` that is a link is not written, and it says so when a later `!` rule still wins; skips untrusted Git repositories), `P` (only me, on Unix: only the owner's read and write stay, so the rights of others and the owner's execute go, a `.env` being no program; `0644` to `0600`, `0750` to `0600`, `0440` to `0400`, Cancel default; left as it is if the mode is no longer the one asked about), `f` (full screen), `r`/`F5` (reload). The edit box shows the value itself. A compact guard strip flags missing/extra keys vs `.env.example`, unignored or Git-tracked secret files, and loose Unix permissions (`0644!`/`0640!`). Saving preserves existing permissions (e.g. `0640`; on Windows the access rules given to the file itself), creates new secret files as `0600` (and templates/`.gitignore` as `0644`; run as root: owned by the owner of the folder), and refuses to overwrite if the file changed on disk. Values over several lines are changed in the editor (`q`, then `F4` in the panel), and on Windows a new `.env` gets the rights of its folder. When the rules given to a file itself cannot be carried over, Windows saves nothing. Exceptions, saved without them: drives without rules (FAT, exFAT), and files that follow their folder on a network drive that forbids changing rules.
- **Switching profiles (`u`)**: copies the bytes of the profile into `.env` (the profile file is not changed). It first lists the names of the variables added, gone and changed (never a value) and writes only on `y` or a click. The `.env` that was there is kept as one file, `.env.hdir-bak`, in the same folder (readable by the owner only; on Windows by you, SYSTEM and Administrators, and nothing is switched when that cannot be set; a drive without access rights, such as FAT or exFAT, keeps none; overwritten each time), with a warning when git does not ignore it or tracks it. `u` on the `.env.hdir-bak` tab swaps the two. Nothing is written from the `.env`, `.envrc` or a template tab, when `.env` is a link, or when `.env` or `.env.hdir-bak` changed after the question. During a swap the content of `.env.hdir-bak` is also held in `.env.hdir-swap`, (with the same rights), which stays only when that content is in no other place: the write and the way back failed, or another program changed a file meanwhile.
- **Content search (`Alt+F7`)**: while `mask_env = true`, both local and remote content searches match secret `.env` files only against their masked lines (so secret values cannot be probed or shown in hit lines), and the search result preview pane masks values too. On a server the lines before a match are not known, so names of commented-out variables (`# KEY=value`) are not found there.
- **Comparing two `.env` files (`Ctrl+K`)** opens a comparison by variable with the values hidden (see "Comparing `.env` files" above).
- **A `.env` against another file (`Ctrl+K`)**: the line compare shows the lines of a secret `.env` side (a link to one too) with the values hidden; a changed line is marked, not where it differs; for files compared by bytes (binary, big) it says only that they differ, without the place.
- **Not masked**: Git pane diffs, log follow (`Shift+F3`), and the external editor (`F4`) do not mask `.env` values.
- **Turn off**: set `mask_env = false` in `config.toml` (default `true`); reloading config clears the preview cache and updates the visible preview and any open F3 viewer immediately; an open content search starts again.

## 플러그인 (시험판)

도구 창을 hdir를 고치지 않고 더합니다. 아직 시험판이라 `api = 1`의 형식이 바뀔 수 있습니다.

- **여는 키**: `\` `x` `+`(플러그인 목록). 명령 팔레트의 `플러그인: <제목>`은 그 표를 바로 엽니다.
- **폴더**: `<설정 폴더>/plugins/<이름>/`에 `plugin.toml`과 프로그램을 둡니다. 설정 폴더 밖, 특히 지금 보고 있는 폴더나 저장소 안의 플러그인은 읽지 않습니다.
- **가장 작은 예** (`plugins/hello/plugin.toml`, 다른 파일 없이 됩니다. Windows에는 `printf`가 없으니 [PowerShell 예제](examples/plugins/windows-services)를 보세요):

  ```toml
  api = 1
  title = "인사"
  list = ["printf", "안녕\\n세계\\n"]
  ```

- **처음 한 번 묻습니다**: 폴더와 실행할 명령을 모두 보여 줍니다. 취소가 골라져 있고, `y` 다음 Enter로 허락합니다. `plugin.toml`이나 명령이 가리키는 파일이 바뀌면 다시 묻습니다.
- **주의: 플러그인은 내 권한으로 도는 프로그램이고 hdir는 가두지 않습니다.** 읽어 보고 믿을 수 있는 것만 넣으세요.
- **검사**: `hdir plugin check <폴더>`는 오류와 경고, 권한, 지문에 들어가는 파일, 명령을 보여 줍니다. 아무것도 실행하지 않고 허락하지도 않습니다.
- **예제**: S3 버킷(아래), [Kubernetes 파드](examples/plugins/k8s-pods)(`sh`, `kubectl`), [Windows 서비스](examples/plugins/windows-services)(PowerShell, 보기만). `hdir plugin add`가 이 컴퓨터에서 쓸 수 있는 것의 목록을 보여 주고, `hdir plugin add s3`처럼 쓰면 설정 폴더에 넣습니다. 이미 있는 폴더는 건드리지 않습니다.
- 오프라인 모드는 플러그인에 `HDIR_OFFLINE=1`로 알려 줄 뿐입니다. 지키는지는 플러그인에 달렸습니다.
- **자료 폴더**: 플러그인은 `HDIR_PLUGIN_DATA`(`<설정 폴더>/plugin-data/<이름>`)에 자료를 둡니다. 업데이트하거나 플러그인을 지워도 남습니다. 비밀번호를 평문으로 두는 곳이 아닙니다.
- **저널**: `quiet`·`screen` 동작은 `HDIR_JOURNAL`로 만든 파일과 한 일을 [작업 저널](#저널에서-되돌리기)에 남길 수 있습니다([형식](docs/plugins.md)).
- **실행 전에 값을 적는 동작** (0.1.64부터): 플러그인이 입력 칸을 정해 두면 양식 창이 열립니다. Tab으로 칸을 옮기고, 한 줄 칸에서 Enter를 누르면 "실행" 버튼으로 갑니다. 붙여넣기도 됩니다. 적은 값은 명령줄이 아닌 환경 변수로 넘기고, hdir를 끌 때까지 메모리에만 남습니다. 저장소의 `curl` 플러그인은 이 양식(`n`)으로 `.http` 파일 없이 HTTP 요청을 보냅니다.
- 서버(ssh) 패널에서 실행하기와 실시간 갱신은 안 됩니다. 자세한 것은 [docs/plugins.md](docs/plugins.md).

### 플러그인 저장소

[hdir_plugins](https://github.com/hunchulchoi/hdir_plugins)의 플러그인을 찾고, 넣고, 업데이트합니다. 저장소에서 바로 받습니다(`curl`, HTTPS만).

```sh
hdir plugin search
hdir plugin install s3
hdir plugin update
hdir plugin remove s3
```

hdir 안에서는 플러그인 창(`\` `x` `+`, F9 메뉴, 명령 팔레트)의 목록에 저장소의 플러그인도 보입니다. `i` 설치, `u` 업데이트, `d` 제거, `r` 지금 확인, `/` 찾기. 직접 고친 플러그인을 업데이트할 때는 빨간 창으로 묻습니다. 저장소는 창을 열 때와 하루 한 번 확인하며, `config.toml`의 `[plugins] check_updates = false`로 끄면 `r`을 누를 때만 확인합니다.

인터넷이 없는 곳에서는 [`signed` 가지의 zip](https://github.com/hunchulchoi/hdir_plugins/archive/refs/heads/signed.zip)을 받아 옮긴 다음 `--from`에 그대로 줍니다(폴더와 tar.gz도 됩니다). 오프라인 모드(`offline_mode = true`)에서는 저장소에 아무것도 묻지 않고 `--from`만 됩니다.

```sh
hdir plugin search --from signed.zip
hdir plugin install --from signed.zip s3
hdir plugin update --from signed.zip
```

- 목록은 **서명(minisign)**이 맞아야 하고, 파일은 목록의 크기와 SHA-256이 맞아야 합니다. 하나라도 틀리면 아무것도 쓰지 않습니다.
- 저장소에서 바로 받을 때 해시가 다르면 저장소가 바뀌는 중일 수 있습니다. 몇 분 뒤에 다시 하세요. 설치된 플러그인은 그대로입니다.
- 설치와 업데이트는 아무것도 실행하지 않습니다. 처음 열 때(업데이트한 뒤에도) 명령을 보이고 묻습니다.
- 직접 고친(파일을 더한 것도) 플러그인은 `--overwrite-edited` 없이는 업데이트하지 않습니다. 이 옵션은 고친 것을 버립니다.
- **제거**: `hdir plugin remove <이름>`이나 플러그인 목록의 `d`(묻습니다, 취소가 기본). 저장소에서 넣은 그대로면 폴더를 지웁니다. 직접 고쳤거나 직접 넣은 것은 지우지 않고 `<설정 폴더>/plugin-staging/removed-<이름>-…`로 옮기고 그 자리를 알립니다. 설치 기록과 허락은 지워집니다. 자료 폴더(`plugin-data/<이름>`)는 남고, `--with-data`(창에서는 "자료까지 제거")면 함께 지웁니다. 링크는 지우지 않습니다. 저장소도 네트워크도 필요 없습니다.
- 서명은 저장소가 냈다는 것만 보증합니다. 플러그인이 안전하다는 보증은 아닙니다. 자세한 것은 [docs/plugin-registry.md](docs/plugin-registry.md).

### S3 버킷 (플러그인)

AWS S3, MinIO, Cloudflare R2처럼 S3로 말하는 저장소를 폴더처럼 다닙니다. [`aws` 명령](https://aws.amazon.com/cli/)이 있어야 합니다.

```sh
hdir plugin add s3
```

hdir에서 `\` `x` `+` → `S3`. 프로필 → 버킷 → 폴더 순서로 `Enter`로 들어가고 `Esc`로 올라옵니다.

| 키 | 하는 일 |
|---|---|
| `v` / `t` | 앞부분 보기 / 끝부분 256 KiB 보기(로그). `.gz`는 풀어서 보입니다(Windows에서 끝부분은 압축된 크기가 64 MiB인 것까지) |
| `i` | 크기, 형식, 바뀐 때 등 |
| `c` | 패널의 폴더로 내려받기(폴더는 통째로). 이미 있는 이름은 덮어쓰지 않습니다 |
| `u` | 패널에서 고른 파일과 폴더를 지금 있는 곳에 올리기. 버킷에 이미 있으면 올리지 않습니다 |
| `d` | 파일 하나 삭제. 폴더와 버킷은 지우지 않습니다 |
| `y` | `s3://버킷/키` 복사 |

- 내려받기, 올리기, 삭제는 [작업 저널](#저널에서-되돌리기)에 남습니다. 내려받은 것은 거기서 `u`를 눌러 휴지통으로 보낼 수 있습니다. 올린 것과 지운 것은 기록만 남습니다.
- **접속 정보**는 `aws`가 `~/.aws/config`, `~/.aws/credentials`와 `AWS_` 환경 변수에서 직접 읽습니다. 플러그인은 프로필의 이름만 읽습니다. AWS가 아닌 서버는 프로필에 주소를 적습니다:

  ```ini
  [profile minio]
  region = us-east-1
  endpoint_url = https://minio.example.com:9000
  ```

  `endpoint_url`은 `aws` 2.13(1판은 1.29)부터 압니다. **더 오래된 `aws`는 이 줄을 말없이 지나치고 아마존으로 접속합니다.** `aws --version`으로 확인하세요(Ubuntu 22.04의 `apt`가 주는 1.22는 더 오래됐습니다).

- **버킷 목록을 볼 권한이 없으면** 플러그인 폴더의 `places` 파일에 갈 곳을 한 줄에 하나씩 적습니다: `minio/my-bucket/`이나 `minio/my-bucket/logs/`.
- 한 폴더에서 앞의 5,000개까지 보입니다. 시각은 UTC입니다. 이름에 탭이나 줄바꿈이 든 것은 빼고 몇 개인지 알립니다.
- 올리기 전에 같은 이름이 있는지 확인하지만, 확인과 올리기 사이에 다른 사람이 올린 것은 덮어쓸 수 있습니다. 여러 개를 올리다 실패하면 앞의 것은 버킷에 남습니다.
- 고른 파일이 심볼릭 링크면 가리키는 파일의 내용을 올립니다. 폴더로 가는 링크와 폴더 안의 링크는 올리지 않습니다(Windows에서 폴더 안의 정션은 `aws`가 폴더로 보고 올립니다).
- 폴더를 내려받을 때 안에 `..`로 폴더 밖을 가리키는 이름이 있으면 내려받지 않습니다. Windows에서는 `:`이나 `NUL`처럼 저장할 수 없는 이름이 있어도 그렇습니다.
- 오래된 서버가 올리기를 `trailing checksum is not supported` 같은 오류로 거절하면 프로필에 `request_checksum_calculation = when_required`를 적으세요.

### Plugins (experimental)

A plugin adds a tool window without changing hdir. It is a trial: the format of `api = 1` may still change.

- **Keys**: `\` `x` `+` lists the plugins; `Plugin: <title>` in the command palette opens its table.
- **Folder**: `plugin.toml` and its programs in `<config folder>/plugins/<name>/`. Nothing outside the config folder is read, never a plugin in the folder or repository you are looking at. The smallest one is the example above.
- **Asked once**: the folder and every command are shown, Cancel is selected, `y` then Enter allows. It asks again when `plugin.toml` or a file its commands name changes.
- **A plugin is a program that runs with your rights. hdir does not confine it.** Add only what you have read and trust.
- **Check**: `hdir plugin check <folder>` shows errors, warnings, permissions, the files of the fingerprint and the commands. It runs and allows nothing.
- **Examples**: S3 buckets (below), [Kubernetes pods](examples/plugins/k8s-pods), [Windows services](examples/plugins/windows-services) (view only). `hdir plugin add` lists those for this system and `hdir plugin add s3` puts one into the config folder; a folder that is there is left alone.
- **S3 buckets** (AWS, MinIO, R2; needs the [`aws` program](https://aws.amazon.com/cli/)): `hdir plugin add s3`, then `\` `x` `+`. Enter goes from the profiles into buckets and folders, Esc goes up. `v` view, `t` the last 256 KiB, `i` details, `c` download into the panel's folder, `u` upload what is selected in the panel, `d` delete one object, `y` copy `s3://bucket/key`. Nothing that exists is written over (an object another person uploads between the check and the upload is the exception). Downloads, uploads and deletes are in the [journal](#undo-from-the-journal), where `u` sends what was downloaded to the trash. `aws` reads your keys from `~/.aws` and the `AWS_` variables; the plugin reads only the names of the profiles. For a server that is not Amazon's set `endpoint_url` in the profile (`aws` 2.13 or 1.29 and later: older ones pass over the line and go to Amazon). If your key may not list the buckets, write `profile/bucket/` lines into the file `places` in the plugin's folder.
- Offline mode only tells a plugin (`HDIR_OFFLINE=1`); keeping to it is up to the plugin.
- **Data folder**: a plugin keeps its data in `HDIR_PLUGIN_DATA` (`<config folder>/plugin-data/<name>`). It stays through updates and after the plugin is deleted. It is no place for plain-text secrets.
- **Journal**: through `HDIR_JOURNAL`, `quiet` and `screen` actions can tell the [journal](#undo-from-the-journal) what they made and did ([format](docs/plugins.md), in Korean).
- **Actions that ask for values** (from 0.1.64): a plugin may name fields, and hdir opens a form for them. Tab goes to the next field, Enter in a one-line field to the "Run" button, and pasting works. The values go to the command in its environment, not on its command line, and are kept in memory until hdir ends. The `curl` plugin of the registry sends HTTP requests from this form (`n`), without a `.http` file.
- Plugins do not run on a server panel and do not update live. See [docs/plugins.md](docs/plugins.md) (Korean).

### Plugin registry

Search, install and update the plugins of [hdir_plugins](https://github.com/hunchulchoi/hdir_plugins). hdir fetches them itself (`curl`, HTTPS only).

```sh
hdir plugin search
hdir plugin install s3
hdir plugin update
hdir plugin remove s3
```

Inside hdir the plugin window (`\` `x` `+`, the F9 menu, the command palette) lists the registry's plugins too: `i` installs, `u` updates, `d` removes, `r` looks now, `/` searches. Updating a plugin you changed asks in red first. The registry is looked at when the window opens and once a day; with `[plugins] check_updates = false` in `config.toml` only `r` does.

Without internet, take the [zip of the branch `signed`](https://github.com/hunchulchoi/hdir_plugins/archive/refs/heads/signed.zip) there and give it to `--from` as it is (a folder or a tar.gz works too). In the offline mode (`offline_mode = true`) the registry is never asked and only `--from` works.

```sh
hdir plugin search --from signed.zip
hdir plugin install --from signed.zip s3
hdir plugin update --from signed.zip
```

- **Removing**: `hdir plugin remove <name>`, or `d` on the list of the plugin window (it asks, Cancel is selected). A folder that is as installed from the registry is deleted. One you edited or made yourself is not deleted: it moves to `<config folder>/plugin-staging/removed-<name>-…` and you are told where. The install record and your yes are dropped. The data folder (`plugin-data/<name>`) stays; `--with-data` (in the window "Remove with data") deletes it too. A link is not removed. Neither the registry nor the network is needed.
- The list of plugins must carry a good **minisign signature**, and every file the size and SHA-256 the index gives. If one is wrong, nothing is written.
- When a hash differs on a fetch from the registry, it may be changing: try again in a few minutes. What is installed stays as it is.
- Install and update run nothing. hdir shows the commands and asks before the first run, and again after an update.
- A plugin you changed (added files too) is not updated without `--overwrite-edited`, which throws the changes away.
- The signature says that the registry issued the files, not that a plugin is safe. More in [docs/plugin-registry.md](docs/plugin-registry.md) (Korean).

## 설정

설정 파일은 다음 위치에 있습니다. 없으면 기본값으로 동작합니다.
- macOS·Linux: `$XDG_CONFIG_HOME/hdir/config.toml`, 없으면 `~/.config/hdir/config.toml`
- Windows: `%APPDATA%\hdir\config.toml`

잘못된 값이 있어도 hdir는 멈추지 않습니다. 해당 부분만 기본값으로 돌아가고, 상태줄에 경고가 뜹니다(F9 메뉴에서 전체 경고 보기). 메뉴에서 설정을 다시 읽거나 테마를 바꿀 수 있습니다.

**설정 창**: `\` `z` `o`, F9 메뉴의 `설정`, 명령 팔레트(`settings`)로 모든 설정을 목록으로 보고 바꿉니다. 커서가 있는 설정은 아래에 설명, 파일의 키, 기본값인지 파일의 몇 번째 줄인지, 언제부터 쓰이는지가 나옵니다.

- Enter로 값을 고르거나(숫자와 색은 적기) Space나 `t`로 켜고 끕니다. 고르면 바로 `config.toml`에 저장하고 설정을 다시 읽습니다. 그 설정의 줄만 바꾸고 주석과 순서는 그대로 둡니다. 목록의 `기본값으로`(숫자와 색은 비우기)는 그 줄을 지웁니다.
- `/` 거르기(이름, 키, 설명), `e` 편집기로 열기, `r` 파일 다시 읽기, `f` 전체 화면, Esc 닫기.
- 명령(`ide`, `terminal`, `monitor` 등)과 키·서버·확장자 표는 정해 두었는지만 보이고 편집기로 고칩니다.
- `지금은 다름`은 이번 실행에서만 바꾼 것(`\` `z` `s`의 마우스 등)이 있다는 뜻입니다. 창에서 같은 설정을 고르면 그 값이 쓰입니다.
- 파일을 해석할 수 없으면 틀린 줄을 알리고 아무것도 쓰지 않습니다. 켤 때 설정 파일을 읽지 못했으면 설정을 다시 읽을 때까지 저장하지 않습니다. 창이 보여 준 뒤에 같은 설정이 파일에서 바뀌었으면 쓰지 않고 다시 보여 줍니다.

**Settings window**: `\` `z` `o`, the F9 menu entry `Settings` or the command palette (`settings`) lists every setting. Below the list: what the one under the cursor is about, its key, whether it is the default or on which line of the file it is, and from when a change counts.

- Enter picks a value (numbers and colours are typed), Space or `t` turns on and off. It is saved in `config.toml` at once and the config is read again. Only the line of that setting changes; comments and order stay. `Back to the default` (for numbers and colours: leave it empty) takes the line out.
- `/` filters (name, key, description), `e` opens the editor, `r` reads the file again, `f` full screen, Esc closes.
- Commands (`ide`, `terminal`, `monitor`, …) and the tables of keys, servers and extensions only show whether they are set; change them in the editor.
- `Now it is another` means that something was changed for this run only (the mouse by `\` `z` `s`, for one). Picking the same setting in the window ends that.
- A file that cannot be parsed is not written; the window names the line. If the config file could not be read at the start, nothing is saved until the config is reloaded. If the same setting was changed in the file after the window showed it, it is not written but shown again.

**설정 파일 편집**: F9 메뉴의 `설정 파일 편집`, 리더 키 `\` `z` `e`, 명령 팔레트(`edit_config`)로 `config.toml`을 F4와 같은 편집기(`$VISUAL`, `$EDITOR`)에서 엽니다. 원격 패널이나 압축 파일 안에서도 항상 이 컴퓨터의 파일입니다. 파일이 없으면 편집기를 실행하기 직전에 주석으로 된 예시를 담아 새로 만들고(폴더도 만들며, Linux·macOS에서는 0600) 상태줄에 `설정 파일을 새로 만들었습니다: <경로>`를 보입니다. 편집기가 실행되지 않으면 만들지 않습니다. 이미 있는 파일은 심볼릭 링크이거나 읽을 수 없어도 덮어쓰거나 다시 만들지 않습니다. 편집기를 닫으면 설정을 다시 읽습니다. 파일에 오류가 있으면 지금 설정을 그대로 쓰고 오류가 난 줄을 알려 줍니다(설정 경고 보기). 기본 직접 키는 없고 `[keys.bind]`의 `edit_config`로 묶을 수 있습니다.

**Edit config file**: the F9 menu entry `Edit config file`, `\` `z` `e` in the leader menu, or the command palette (`edit_config`) opens `config.toml` in the editor F4 uses (`$VISUAL`, `$EDITOR`). It is always the file of this computer, from a remote panel or inside an archive too. A missing file is made just before the editor starts, with commented examples (the folder too; 0600 on Linux and macOS), and the status line says `Made a new config file: <path>`; if the editor does not start, no file is left. An existing file, a symlink or one that cannot be read included, is never replaced or made again. When the editor closes the config is read again; a file with an error leaves the current settings in force and the warnings name the line. There is no direct key by default; bind `edit_config` under `[keys.bind]`.

`image_preview`는 빠른 보기·개발 모드 미리보기·정보 열·F3 뷰어에서 그림 파일을 그림으로 보여 줄지 정합니다. `true`(기본)는 반칸 문자 그림을 그리고 iTerm2·WezTerm·kitty·Ghostty와 `hdir-gui` 창에서는 그 위에 실제 화소 그림을 겹칩니다(Windows의 터미널에서는 WezTerm이라도 반칸 문자만). F3으로 그림 파일을 열면 그림 정보 한 줄 아래에 화면 크기에 맞춘 큰 그림이 나옵니다(원격 패널과 압축 파일 안의 그림은 전과 같이 글자 줄). `"blocks"`는 반칸 문자만, `false`는 `바이너리 파일 (PNG 이미지, …)` 같은 글자 줄만 나옵니다. Sixel(Windows Terminal은 반칸 문자)과 tmux 안의 실제 그림은 지원하지 않습니다. kitty·Ghostty에서 480 px로 줄여도 1 MiB를 넘는 그림은 반칸 문자만 나옵니다. 설정을 다시 읽으면 바로 반영됩니다.

**Pictures in the preview** (`image_preview`: `true` by default, `"blocks"` for half blocks only, `false` for the text line): Quick View, the Dev preview, the info column and the F3 viewer show a local PNG, JPEG, GIF, WebP or BMP file (known by its first bytes, not its name) as one line, `PNG · 1920×1080 · 1.2M`, with the picture below it made of half blocks (`▀`, `▄`: two pixels in a cell), in proportion, centred and never larger than itself. The JPEG orientation (EXIF) is applied, a GIF shows its first frame, and the preview background shows through where the picture is less than half opaque. It works in any terminal with colours, through tmux and ssh, and in `hdir-gui` (256 colours without 24-bit colour). F3 on a picture file shows its line with a picture as big as the screen has room for under it. Where the terminal can show pixels (iTerm2 and WezTerm with the iTerm2 protocol, kitty and Ghostty with the Kitty protocol), the real picture (up to 1280 px on the longer side) is laid over the half-block one; while a window or menu covers it, it is taken away. `hdir-gui` uses none of these protocols and draws the real picture in its window itself, never larger than the file's picture (so a very small one is smaller than its half-block form). The terminal is not asked: the environment decides (`KITTY_WINDOW_ID`, `TERM`, `TERM_PROGRAM`, `GHOSTTY_RESOURCES_DIR`, `LC_TERMINAL`; `LC_TERMINAL=iTerm2` crosses ssh; `TERM=xterm-kitty` or `xterm-ghostty` decides first, then `TERM_PROGRAM`, and the other variables count only when `TERM_PROGRAM` is empty). The real picture is put up once the same one has been wanted for about 0.15 s. Over ssh (`SSH_TTY`, `SSH_CONNECTION`) one placement stays below 256 KiB: the picture is made smaller (down to 320 px), and one still too heavy is shown in half blocks only. The terminal stretches the real picture over all the cells the half blocks take, so a small preview may look up to half a row taller; `hdir-gui` does not enlarge small pictures. Half blocks only in tmux, screen and zellij, on Windows and in hdir's own shell pane; Sixel is not supported (Windows Terminal stays with half blocks). A picture that stays over 1 MiB for Kitty even at 480 px is shown in half blocks only. The picture is shaped by the cell size the terminal reports (1:2 when it reports none). Below 8 columns or 3 rows inside the preview only the line is shown. A file over 64 MiB, or a picture over 67,108,864 pixels (8192×8192; 32768 on a side) or 256 MiB of memory, says `the picture is too big to show`; a broken one `the picture cannot be read`. On Linux a picture that may need more than half of the free memory is not decoded: `too little free memory to show the picture`. Not drawn: pictures on a remote panel or inside an archive (only their first bytes are read), HEIC, SVG, animation. With `mask_env` on, a picture under a secret `.env` name is not decoded. A matching `[[preview]]` rule goes first. `false` leaves the text line only; reloading the config applies it at once.

`color`는 터미널에서 쓸 색 수를 정합니다. 값은 `"auto"`(기본, 빈 문자열 `""`도 같음, `COLORTERM`이 `truecolor`·`24bit`일 때 24비트, Windows는 기본 24비트), `"truecolor"`(항상 24비트), `"256"`(또는 따옴표 없는 `256`, 항상 256색)입니다. 알 수 없는 값은 경고하고 `"auto"`로 동작하며, 저장하거나 다시 읽으면 바로 적용되고 패널 셸의 `COLORTERM`도 이 설정을 따릅니다. 256색일 때는 미리보기 명령(`[[preview]]`)이나 패널 셸 안의 프로그램이 24비트 색을 내보내도 가장 가까운 256색으로 그립니다. SSH로 접속하면 보통 `COLORTERM`이 서버로 전달되지 않아 256색으로 내려가므로, 원격 서버에서 실행하는 `hdir`의 `config.toml`에 `color = "truecolor"`를 적어 두면 환경 변수 없이도 원래 RGB 테마 색이 나옵니다. 창 버전 `hdir-gui`는 늘 24비트로 그리므로 이 설정의 영향을 받지 않습니다. (In English: `color` sets the terminal colour depth: `"auto"` (default, also `""`, follows `COLORTERM=truecolor`/`24bit`, defaulting to truecolor on Windows), `"truecolor"` (always 24-bit RGB), or `"256"` (also accepted as unquoted `256`, always xterm-256). Unknown values warn and fall back to `"auto"`; a saved change takes effect at once and the panel shell receives `COLORTERM` according to it. With 256 colours, 24-bit colours printed by a `[[preview]]` command or by a program in the panel shell are drawn in the nearest of the 256. Over SSH, `COLORTERM` is usually not forwarded so `hdir` falls back to 256 colours; set `color = "truecolor"` in the `config.toml` of the computer `hdir` runs on to keep 24-bit themes without setting `COLORTERM`. `hdir-gui` always draws in 24-bit and ignores this setting.)

`icons`는 패널 목록(Classic·Dev, 원격 패널, 휴지통 보기)에서 이름 앞에 붙는 파일 종류 아이콘을 정합니다. 값은 `"auto"`(기본), `"nerd"`(항상 켬), `"none"`(항상 끔)입니다. `auto`는 Windows Terminal(`settings.json`의 현재 프로필 `font.face`, 없으면 `profiles.defaults`)이나 macOS iTerm2(`TERM_PROGRAM=iTerm.app`, `~/Library/Preferences/com.googlecode.iterm2.plist` 또는 절대 경로·`~/` 사용자 지정 설정 폴더의 현재 프로필에서 `Use Non-ASCII Font`가 켜져 있으면 `Non Ascii Font`만, 꺼져 있으면 `Normal Font`만 확인)의 글꼴이 Nerd Font일 때 켭니다. 글꼴 이름에 "Nerd Font"·"NerdFont"가 들어 있거나 `NF`·`NFM`·`NFP` 표기(`CaskaydiaCove NF`, `MesloLGS-NF-Regular`, `HackNFM-Regular` 등)가 있는 경우입니다. Windows Terminal에서 프로필을 찾지 못하는 경우(`WT_PROFILE_ID`가 없는 예전 버전, `settings.json`에 없는 프로필)에는 기본값(`profiles.defaults`)의 글꼴을 보고, iTerm2에서 `ITERM_PROFILE`이 없으면 기본 프로필(`Default Bookmark Guid`)을 봅니다. iTerm2에서 세션에서만 바꾼 글꼴, 동적 프로필(Dynamic Profiles), 같은 이름의 프로필이 서로 다른 글꼴을 쓰는 경우, `tmux` 안(`TERM_PROGRAM`이 바뀜 — `icons = "nerd"`로 직접 켜기), 1 MiB를 넘는 plist 파일은 감지하지 않고 꺼진 채로 둡니다. Windows Terminal 안에서 실행한 프로그램은 세션 환경 변수를 물려받으므로, 거기서 아이콘이 네모로 보이면 `icons = "none"`으로 끄세요. 그 밖의 터미널(conhost, Apple Terminal, Linux 터미널 등)은 글꼴을 알 수 없어 꺼진 채로 두므로, Nerd Font를 쓰고 있다면 `icons = "nerd"`로 직접 켜세요. 창 버전 `hdir-gui`에는 Nerd Font가 들어 있어 `auto`면 켜집니다. 아이콘은 글리프 한 칸과 공백 한 칸, 모두 2칸을 차지하며 이름 칸에서 그만큼 줄어듭니다. 글꼴은 [Nerd Font](https://www.nerdfonts.com/) v3여야 하며, 아니면 깨져 보입니다. 모호한 폭 문자를 2칸으로 그리는 터미널에서는 열이 어긋날 수 있습니다. 한중일 글꼴을 쓰는 예전 Windows 콘솔, iTerm2의 "Ambiguous characters are double-width", VTE의 ambiguous-width=2가 그렇습니다. Windows Terminal이나 기본 설정을 권합니다. 디렉터리 트리(Alt+F10)에서는 파일 아이콘 대신 폴더의 열림·닫힘 표시(`[+]`·`[-]`)가 같은 설정을 따라 Nerd Font 네모로 바뀌고, 클래식 화면 왼쪽 위의 컴퓨터 이름 배지(`[ui] show_host`) 앞에도 이 컴퓨터의 OS 아이콘이 붙습니다. (In English: `icons = "auto"` turns Nerd Font icons on in `hdir-gui`, in Windows Terminal when the active profile's `font.face` or `profiles.defaults` is a Nerd Font, and in macOS iTerm2 when `TERM_PROGRAM=iTerm.app` and the active profile in `~/Library/Preferences/com.googlecode.iterm2.plist` or a local custom preferences folder uses a Nerd Font — checking `Non Ascii Font` only when "Use a different font for non-ASCII text" is on, and `Normal Font` only when it is off. When icons are on, the top-left computer name badge in Classic mode also shows this computer's OS icon. In iTerm2, `auto` stays off for a font changed for the current session only, dynamic profiles, duplicate profile names with conflicting fonts, inside `tmux` — set `icons = "nerd"` there — and plist files over 1 MiB.)

`clipboard`는 경로 복사(Ctrl+Insert / Alt+C)가 쓸 방법을 정합니다. `"auto"`(기본)는 hdir이 SSH 세션 안에서 돌면(`SSH_CONNECTION`·`SSH_TTY`) 터미널에 OSC 52 시퀀스를 보내고, 아니면 OS 명령(macOS `pbcopy`, Linux `wl-copy`·`xclip`·`xsel`, Windows와 WSL `clip.exe`)을 쓰며, 명령이 없으면 OSC 52로 갑니다. GNOME(우분투 기본 데스크톱)의 Wayland 화면에서는 `wl-copy`가 창 포커스를 받지 못해 답하지 않을 수 있습니다. 그러면 1초 뒤 `xclip`·`xsel`로 넘어가고, hdir이 도는 동안은 답한 명령을 먼저 씁니다. 그런 화면에서는 `xclip`을 설치하세요(`sudo apt install xclip`, `sudo dnf install xclip`). 답한 명령이 하나도 없으면 터미널에 OSC 52로도 보내고 상태 줄에 알리는데, GNOME 터미널은 OSC 52를 받지 않습니다. `"osc52"`는 항상 OSC 52, `"off"`는 OS 명령만 씁니다. 선택한 항목(없으면 커서 항목, `..` 제외)의 전체 경로를 줄바꿈으로 이어 복사하며, 원격 패널에서는 원격 경로 문자열 그대로입니다. 이름에 제어 문자(개행 포함)가 있거나 UTF-8이 아니면 붙여 넣을 때 줄이 갈리거나 셸에서 실행될 수 있어 전체를 복사하지 않고 알립니다. OSC 52는 base64로 약 75000바이트까지이며 넘으면 자르지 않고 복사를 거부합니다. OSC 52를 쓰려면 터미널이 지원·허용해야 하고, tmux 안에서는 `set -g set-clipboard on`과 `set -g allow-passthrough on` 중 하나만 켜져 있으면 됩니다(두 형식을 모두 보냅니다). Linux에서 화면(`WAYLAND_DISPLAY`·`DISPLAY`)이 없으면 `xclip` 등이 설치돼 있어도 OS 명령이 없는 것으로 봅니다. OS 명령은 별도 스레드에서 3초 안에 끝나야 하며 실패하면 상태 줄에 알립니다.

`job_window`는 0.5초 넘게 걸리는 작업의 창을 저절로 띄울지 정합니다. 기본은 `true`이고 `false`면 띄우지 않습니다(위 "작업 창"). `true`·`false`가 아닌 값은 경고하고 기본값을 쓰며 나머지 설정은 그대로 읽습니다.

`confirm_quit`는 종료 전에 확인을 물을지 정합니다. `true`(기본)이면 묻고 `false`이면 종료 키를 누르는 즉시 끝납니다. 작업, 무언가를 바꾸는 백그라운드 작업, 압축 만들기, 업로드가 진행 중이면 이 값과 관계없이 끝낼 수 없습니다(위 "작업 중 종료"). `true`·`false`가 아닌 값은 경고하고 기본값(`true`)을 쓰며, 나머지 설정은 그대로 읽습니다. 설정을 다시 읽으면 바로 적용됩니다. 자세한 동작은 위 "종료 확인"을 보세요.

`journal`은 [작업 저널](#작업-저널)을 남길지 정합니다. `true`(기본) 또는 `false`이고, `journal_keep_days`(기본 30, 1~3650)는 보관 일수입니다. 잘못된 값은 경고하고 기본값을 씁니다. 설정을 다시 읽으면 바로 적용됩니다.

`failure_log`는 실패 기록을 남길지 정합니다. `true`(기본) 또는 `false`이며, 다른 값은 경고하고 `true`를 씁니다. 자세한 것은 위 "실패 기록"을 보세요.

`auto_refresh`는 패널이 보여 주는 로컬 폴더를 감시해, hdir 밖에서 파일이 생기거나 바뀌거나 지워지면 잠시(약 0.2초) 조용해진 뒤 그 패널을 다시 읽습니다. 커서·선택·빠른 필터는 그대로 유지됩니다. 기본은 `true`이고 `false`면 감시하지 않습니다(설정 다시 읽기로 켜고 끌 수 있음). 원격(SSH) 패널, 압축 파일 안, 휴지통 보기는 감시하지 않습니다. 원격 패널은 아래의 패널 새로 고침으로 다시 읽습니다. 압축 파일 안에서의 패널 새로 고침은 들어올 때 읽은 목록을 다시 보여 줄 뿐이고, 휴지통 보기에서는 쓸 수 없습니다. 대화상자·이름 바꾸기·메뉴·뷰어 같은 창이 열려 있는 동안은 닫힐 때까지 미루고, 복사·이동 같은 작업 중에는 재로딩을 1.5초에 한 번 이하로 제한합니다. Windows에서는 감시가 폴더를 붙잡아 두면 그 폴더나 상위 폴더의 이름을 바꿀 수 없으므로, 이벤트 대신 약 1초 간격(훑는 데 매번 오래 걸리는 큰 폴더는 그 시간의 30배, 최대 60초)으로 목록의 이름·종류·크기·수정 시각·속성을 비교해 바뀐 것을 찾습니다. 그래서 다른 프로그램이 쓰는 중인 파일의 크기는 닫힐 때까지 늦게 보일 수 있고, 크기와 시각이 그대로인 덮어쓰기는 알아채지 못합니다. 네트워크 폴더(Windows의 UNC 경로와 매핑된 네트워크 드라이브, Linux의 NFS·SMB/CIFS·9p(WSL2의 `/mnt/c` 등)·Ceph·AFS 마운트, macOS의 NFS·SMB·AFP·WebDAV 마운트)는 다른 컴퓨터의 변경을 알려 주는 이벤트가 없으므로 긴 간격으로 목록을 비교합니다. 기본은 5초이고, 훑는 데 매번 오래 걸리면 그 시간의 30배까지, 읽지 못하면(연결 끊김) 간격을 두 배씩 늘려 최대 120초까지 벌어집니다(훑는 데만 매번 몇 분이 걸리면 그 시간의 3배). 5분 동안 키나 마우스 입력이 없으면(`[ui] idle_rest_minutes`) 10분에 한 번만 살피고, 다음 입력에 바로 한 번 살핍니다. 읽지 못하는 동안에는 메시지를 내지도 다시 읽지도 않고, 다시 읽히게 되면 한 번 새로 고칩니다. 그래서 다른 컴퓨터에서 폴더 자체를 지운 것은 알아채지 못할 수 있습니다. 시작 간격은 `auto_refresh_network_seconds`(2~120), 끄는 것은 `auto_refresh_network = false`입니다(`auto_refresh = false`면 함께 꺼집니다). Linux·macOS의 네트워크 마운트는 끄더라도 이 컴퓨터에서 바꾼 것은 계속 감시합니다. sshfs를 비롯한 FUSE 마운트는 네트워크 폴더로 알아보지 못합니다. Linux에서 감시 개수가 `fs.inotify.max_user_watches`를 넘으면 상태줄에 한 번 알리고 그 폴더는 감시하지 않습니다.

패널 새로 고침: 활성 패널의 폴더를 다시 읽습니다. 커서·선택·빠른 필터는 유지됩니다. `Ctrl+F5`(F5는 복사), 리더 키 `\` `z` `r`, F9 메뉴의 `패널 새로 고침`, 명령 팔레트(`Ctrl+E`)에서 실행합니다. macOS는 `Ctrl+F5`를 먼저 가져갈 수 있으므로, 그럴 때는 `[keys.bind]`에 `reload = ["Alt+U"]`처럼 다른 키를 묶으세요. 로컬·네트워크·원격(SSH) 패널과 찾기 목록에서 동작합니다. 압축 파일 안에서는 들어올 때 읽은 목록을 다시 보여 줄 뿐이라, 밖에서 바뀐 압축 파일은 나갔다가 다시 들어가야 보입니다. 휴지통 보기에서는 쓸 수 없습니다.

Reload the panel: reads the active panel's folder again, keeping the cursor, the selection and the quick filter. Press `Ctrl+F5` (F5 is Copy), or `\` `z` `r` in the leader menu, the F9 menu or the command palette (`Ctrl+E`). macOS may take `Ctrl+F5` first; there, bind another key, such as `reload = ["Alt+U"]`, under `[keys.bind]`. It works on local, network and remote (SSH) panels and on lists of found files. Inside an archive it only shows the listing read on the way in, so leave and enter again to see an archive changed outside. It is not available in the trash view.

Folders on the network (UNC paths and mapped network drives on Windows, NFS, SMB/CIFS, 9p (WSL2's `/mnt/c`), Ceph and AFS mounts on Linux, NFS, SMB, AFP and WebDAV mounts on macOS) send no events for other computers' changes, so `auto_refresh` polls them: every 5 seconds to start with, less often when a listing is slow (30 times as long as it takes) or fails (twice as long each time), up to 120 seconds, or three times as long as a listing takes when that alone is minutes. After 5 minutes without a key or the mouse (`[ui] idle_rest_minutes`) they are looked at only every 10 minutes, and once right away at the next input. A failed read says nothing and reloads nothing, and the panel is read once more when the folder answers again; so a folder deleted on the other computer may go unnoticed. `auto_refresh_network_seconds` (2 to 120) sets the start, `auto_refresh_network = false` switches it off (so does `auto_refresh = false`). With it off, Linux and macOS network mounts are still watched for changes made on this computer. FUSE mounts such as sshfs are not recognised as network folders.

`splash`는 시작할 때 보이는 시작 화면을 정합니다. `true`(기본)이면 파란 상자에 로고, 버전, 헌사, 저장소 주소, 주요 키를 담아 패널 위에 띄우고, `false`이면 띄우지 않습니다. 아무 키나 누르면 닫히고 그 키는 평소대로 동작합니다(아래 화살표는 커서를 옮기고, F8은 삭제 확인을 열고, F10은 종료를 묻습니다). Esc, Enter, Space는 닫기만 합니다. Enter가 커서 위치의 항목을 열어 버리지 않게 하려는 것입니다. 키를 떼는 입력과 Shift 같은 보조키만 누른 것은 닫지 않습니다. 키를 누르지 않으면 처음 그려진 때부터 4초 뒤에 저절로 닫힙니다. 창 닫기 버튼(GUI)은 시작 화면을 닫고 평소처럼 종료를 묻습니다. 패널은 시작 화면 뒤에서 그대로 읽히고 그려지며, 시작 화면은 목록 읽기를 기다리게 하지 않습니다. 시작할 때 설정 경고가 있으면 경고를 읽을 수 있도록 시작 화면을 건너뛰고, 시작 화면이 떠 있는 동안 대화상자나 다른 화면이 열리면 그쪽이 우선합니다. 터미널이 너무 작으면 내용을 줄여서(빈 줄, 주소와 키, 안내 문구, 헌사, 로고 순) 보이고, 그래도 들어가지 않으면 건너뜁니다. 색은 테마와 상관없이 DOS 팔레트(파란 바탕, 흰 이중 테두리, 노란 로고)이며, truecolor가 아닌 터미널에서는 256색으로 가장 가까운 색을 씁니다. `true`·`false`가 아닌 값은 경고하고 기본값(`true`)을 씁니다.

**설정 폴더가 응답하지 않을 때**: 설정 폴더(`config.toml`이 있는 곳)가 끊긴 네트워크 드라이브 등에 있으면, 최대 2초 기다린 뒤 기본 설정으로 시작하고 상태 줄에 알립니다.

- 나중에 읽히면 즐겨찾기, 별칭, 폴더 기록은 바로 들어옵니다. 그동안 더한 것은 파일의 것과 합쳐 저장합니다. 파일에 이미 있는 이름의 별칭은 넣지 않고 알려 줍니다.
- 설정은 다음에 시작할 때 적용됩니다(F9 메뉴의 `설정 다시 읽기`로 바로 적용). `[dir_jump]`만 바로 따릅니다.
- 읽지 못한 파일에는 쓰지 않습니다. 끝까지 읽지 못하면 그동안 더한 즐겨찾기·별칭·기록은 저장되지 않고, 끝낼 때 알립니다.
- 이때는 마지막 위치로 돌아가지 않고, 새로 저장하지도 않습니다(저장하는 설정이면 알립니다: 터미널에서는 끝낼 때, 창은 다음에 시작할 때. 설정을 끝내 읽지 못했으면 알리지 않습니다). 새 버전 확인도 하지 않습니다.
- 설정 폴더의 드라이브가 빠져 있거나 잠겨 있을 때, 폴더가 끊어진 링크일 때도 같습니다. `/Volumes`, `/media`, `/run/media`, `/mnt` 바로 아래의 폴더(예: `/mnt/usb`, `/media/<사용자>/usb`)가 없으면 드라이브가 빠진 것으로 봅니다. 로컬 디스크에 새로 쓸 폴더라면 먼저 만들어 두세요. 빈 폴더로 남는 마운트 자리는 처음 실행과 구별하지 못합니다.
- 파일 하나만 끊어진 링크이면 그 파일만 읽지 못한 것으로 보고, 링크를 바꾸지 않습니다(대상 파일을 아직 만들지 않았다면 빈 파일로 만들어 두세요).
- `config.toml`, `favorites.toml`, `aliases.toml`, `visits.toml`, `last-place.toml`이 심볼릭 링크이면(dotfiles 등) 저장할 때 링크는 두고 링크가 가리키는 파일을 바꿉니다. root로 실행했을 때 다른 사용자가 만든 링크(설정 폴더까지 가는 길의 링크도)는 따라가지 않고, 저장하지 않았다고 알립니다.
- `sudo hdir`가 사용자의 홈에 새로 만드는 설정·캐시 파일과 폴더, 서버를 추가할 때 만드는 `~/.ssh`와 그 안의 파일은 그 홈의 사용자 것이 됩니다. 0.1.11까지는 root의 것으로 남아 `sudo` 없이는 읽지 못했습니다. 그런 파일이 있으면 `sudo chown -R "$(id -un)" ~/.config/hdir ~/.cache/hdir`로 되돌리세요(macOS의 캐시 폴더는 `~/Library/Caches/hdir`). 상위 폴더인 `~/.config`나 `~/.cache`도 root의 것이면 `-R` 없이 같은 방법으로 되돌리고, `~/.ssh`는 `sudo chown -R "$(id -un)" ~/.ssh`로 되돌립니다.
- 다른 사용자의 홈에서 root로 hdir를 실행하지 마세요. 그 홈의 설정에 적힌 명령이 root로 실행될 수 있습니다.
- `config.toml`이 있는데 읽거나 해석할 수 없으면 새 버전을 저절로 확인하지 않습니다(끄도록 적어 두었을 수 있어서).
- `~/.ssh/config`가 응답하지 않으면 서버 목록 없이 시작하고, 읽히면 넣습니다.

`restore`는 닫았다가 다시 열 때 마지막 위치로 돌아갈지 정합니다. 값은 `"gui"`(기본, `hdir-gui` 창만 돌아가고 터미널 `hdir`는 지금 폴더에서 시작), `true`(터미널 `hdir`의 오른쪽 패널도), `false`(둘 다 안 함)입니다. 프로그램은 돌아가는 설정일 때만 종료할 때 저장하므로, 기본 설정으로 터미널에서 쓴 것이 창이 저장한 위치를 덮어쓰지 않고, `false`이면 아무것도 기록하지 않습니다. 정상 종료 때 두 패널의 로컬 폴더, 각 패널의 커서가 있던 이름, 활성 패널을 설정 폴더의 `last-place.toml`에 씁니다(임시 파일에 쓴 뒤 바꿔치기하므로 두 창이 동시에 닫혀도 마지막 것이 남고 반쯤 쓰인 파일은 없으며, 최대 2초 기다리고 실패해도 종료는 막지 않고 알립니다. `hdir-gui` 창은 다음에 시작할 때 알리며, 그때까지 캐시 폴더의 `hdir/last-place-error`에 이유를 둡니다). 크래시나 `kill -9`처럼 비정상 종료하면 저장하지 않으므로 이전에 저장한 위치가 그대로 남습니다. 원격·압축 파일·찾은 파일 패널은 그 패널의 마지막 로컬 폴더(압축 파일은 그것이 든 폴더, 찾은 파일은 검색한 폴더)를, 휴지통 보기는 그 아래 폴더를 저장합니다. 명령줄에 폴더를 주면 왼쪽 패널은 그 폴더가 이기고(활성 패널도 왼쪽), 오른쪽 패널은 그대로 저장된 위치로 돌아갑니다. 저장된 폴더는 창을 띄운 뒤 워커에서 확인하므로 끊어진 네트워크 드라이브나 뽑은 디스크가 시작을 막지 않습니다. 그동안은 시작 폴더가 보이고, 폴더가 없으면 가장 가까운 상위 폴더로(그때는 커서 이름 없이), 하나도 없거나 3초 안에 답이 없으면 시작 폴더에 머물며 알립니다. 그렇게 가지 못한 위치는 사용자가 그 패널을 옮기기 전까지 파일에 그대로 남습니다(드라이브가 잠시 빠졌을 때를 위해). `hdir-gui` 창의 크기(최대화 포함)와 글자 크기도 함께 저장하고, 창의 위치는 저장하지 않습니다. `true`여도 터미널 `hdir`(셸 통합으로 실행한 것 포함)의 왼쪽 패널은 셸의 현재 폴더에서 시작하고 활성 패널이 되며, 오른쪽 패널만 마지막 위치로 돌아갑니다. 시작할 때 저절로 돌아간 폴더는 최근 경로와 폴더 점프의 방문 횟수에 세지 않습니다. 이 기능은 `[dir_jump]`의 `history`와 별개입니다. `history = false`여도 `restore`는 마지막 위치 하나(방문 기록이 아님, 실행마다 덮어씀)를 저장하므로, 아무 폴더도 남기고 싶지 않으면 `restore = false`로 끄세요. `last-place.toml`이 깨졌거나 더 새 버전이면 무시하고 평소처럼 시작합니다. `"gui"`·`true`·`false`가 아닌 값은 경고하고 기본값(`"gui"`)을 씁니다.

`[columns]`는 클래식 화면 목록에 보일 열과 그 순서를 정합니다. `classic`은 기본 열 구성이고 `sets`는 Ctrl+L(Alt+L, F9 메뉴)로 넘겨 보는 추가 구성들입니다. 설정이 없으면 지금까지와 똑같은 `["name", "ext", "size", "date", "time"]`입니다. 열 이름은 `name`(이름, 항상 있어야 하며 빠지면 맨 앞에 넣고 경고), `ext`(확장자), `size`(크기, 폴더는 `[ SubDir ]`), `date`, `time`, `mtime`(날짜+시간), `perm`(권한: 유닛스는 `rwxr-xr-x`, setuid/setgid/sticky는 `s`/`t`; Windows 로컬 폴더는 읽기 전용·숨김·시스템·보관 속성 `RHSA`), `owner`(소유자 이름, 유닛스 로컬 폴더만. 목록이 먼저 뜨고 이름은 찾는 대로 채워짐), `link`(심볼릭 링크가 가리키는 경로)입니다. 모르는 이름이나 중복은 경고하고 무시하며, 빈 목록이면 경고하고 기본값을 씁니다. `sets`는 목록의 목록이라 첫 번째가 구성 2, 두 번째가 구성 3이고, 키를 누를 때마다 기본 → 2 → 3 → 기본으로 돕니다. 구성은 패널마다 따로이며 이번 실행에서만 유지되고(설정을 다시 읽어 구성이 줄면 기본으로 돌아감), 기본이 아니면 경로 옆에 `[열 2]`처럼 표시됩니다. `name`은 남는 폭을 모두 쓰고 나머지 열은 제 폭을 가지며, 목록이 좁아지면 `name`을 뺀 열이 오른쪽부터 사라집니다. 기본 구성은 예전과 같은 규칙으로 좁아집니다. 소유자·링크 대상·속성은 폴더를 읽는 작업 스레드가 모으므로 화면을 그릴 때 따로 파일을 읽지 않습니다. 원격 패널은 권한만 보여 주고 소유자·링크 대상은 비워 두며, 압축 파일 안은 권한만 있으면 보여 줍니다. 휴지통 보기와 개발 모드(Ctrl+T) 목록은 이 설정을 따르지 않습니다. 키는 `[keys.bind]`의 `cycle_columns`로 바꿀 수 있습니다.

`[dir_jump]`는 폴더 점프(Alt+Z)의 zoxide 연동을 정합니다. `zoxide = true`(기본)는 zoxide가 설치돼 있으면 그 데이터베이스를 후보로 읽고(`PATH`의 절대 경로 폴더에서만 `zoxide`를 찾고, Windows는 `zoxide.exe`만 찾아 `.bat`/`.cmd`나 현재 폴더의 파일은 실행하지 않음), `false`면 zoxide를 찾지도 실행하지도 않습니다. `update_zoxide = false`(기본)는 hdir가 zoxide 데이터베이스에 아무것도 쓰지 않는다는 뜻입니다(읽을 때 `--all`을 붙여, 지금 없는 폴더의 행도 zoxide가 지우지 않으므로 읽기만으로는 아무것도 더하거나 지우지 않습니다. 단 zoxide가 파일을 같은 내용으로 다시 쓸 수는 있습니다). `history = true`(기본)는 hdir 자체 방문 기록을 남기고 읽으며, `false`면 기록하지도 읽지도 않고 즐겨찾기·zoxide만 후보로 씁니다. `update_zoxide = true`로 하면 방문으로 센 폴더를 작업 스레드에서 `zoxide add -- <경로>`로 알려 줍니다(경로는 인자 하나, 쓰는 동안에는 기다리지 않고 최대 16개까지 대기, 끝낼 때만 마지막 폴더가 전달되도록 최대 0.3초 기다림, 실패나 시간 초과는 조용히 무시). zoxide 데이터베이스는 사용자의 것이라 기본은 끕니다. 방문 기록으로 세는 것을 그대로 알려 주므로 `history = false`면 `update_zoxide = true`도 아무것도 쓰지 않고, Windows에서 점이나 공백으로 끝나는 폴더는 zoxide가 다른 폴더로 읽으므로 알리지 않습니다. 검색 결과 목록 패널에 3초 머물면 검색한 폴더를 방문한 것으로 셉니다. 실행 중에 `history`를 다시 켜면 예전 기록은 다시 시작해야 보입니다.
```toml
[dir_jump]
zoxide = true
update_zoxide = false
history = true
```

전체 예시입니다(이 블록은 테스트에서 경고 없이 읽히는지 검사합니다).

<!-- example: config.toml -->
```toml
# 화면 언어: "ko", "en", "auto"(기본, 로케일을 따름)
lang = "ko"

# 파일 아이콘: "auto"(기본, Windows Terminal·iTerm2의 글꼴이 Nerd Font일 때와 hdir-gui에서 켬), "nerd"(항상), "none"(끔)
icons = "auto"
# 터미널 색 수: "auto"(기본, COLORTERM 감지), "truecolor"(24비트 강제, SSH에 유용), "256"
color = "auto"

# 경로 복사(Ctrl+Insert / Alt+C): "auto"(기본, SSH 안이면 OSC 52, 아니면 OS 명령), "osc52", "off"
clipboard = "auto"
# 종료할 때 확인: true(기본), false면 종료 키를 누르는 즉시 끝남 (실행·대기 중인 작업이 있으면 이 값과 관계없이 끝낼 수 없다)
confirm_quit = true
job_window = true

# 서버에 있는 hdir 설정(즐겨찾기·최근 폴더·테마)을 그 서버의 패널에서 쓰기: true(기본), false
server_config = true

# 패널 셸에서 cd하면 옆의 패널도 그 폴더로: false(기본), true
# panel_follows_shell = true

# 패널 셸(\ ;)로 쓸 셸: 이름이나 전체 경로. 적지 않으면 평소의 셸($SHELL, 없으면 Windows는 pwsh나 powershell)
# panel_shell = "fish"
# 패널 셸이 남겨 두는 지난 출력의 줄 수: 0~10000, 기본 2000
# panel_shell_lines = 5000

# 오프라인 모드(폐쇄망): true면 인터넷에 아무것도 묻지 않음. 사내 네트워크는 그대로 씀. 기본 false
offline_mode = false

# 실패 기록: true(기본) 또는 false. 설정 폴더의 log/failures.jsonl에 남깁니다
failure_log = true

# 작업 저널: true(기본) 또는 false. 설정 폴더의 log/journal.jsonl에 남깁니다
journal = true
# 저널을 보관하는 날수: 1~3650, 기본 30
journal_keep_days = 30

# 로그의 수준·시각·주소 등을 색으로: true(기본) 또는 false
log_colors = true

# 미리보기·F3 뷰어에서 .env 비밀 값 가리기: true(기본) 또는 false
mask_env = true

# 서버·폴더별 공용 위키 읽기: true(기본) 또는 false(로컬·원격 모두 끔)
wiki = true
# 로컬 폴더용 위키 경로 (생략 시 <설정 폴더>/wiki, ""이면 로컬 위키 끔)
# wiki_dir = "~/wiki"

# 미리보기에서 그림 파일(PNG·JPEG·GIF·WebP·BMP)을 그림으로: true(기본), "blocks"(반칸 문자만), false
image_preview = true

# 외부 변경 자동 새로고침: true(기본) 또는 false
auto_refresh = true
# 네트워크 폴더도 긴 간격으로 확인: true(기본) 또는 false, 시작 간격(초) 2~120
auto_refresh_network = true
auto_refresh_network_seconds = 5

# 터미널에서 마우스 쓰기: true(기본) 또는 false (hdir-gui에서는 언제나 켜짐)
mouse = true

# 시작 화면: true(기본), false면 띄우지 않음
splash = true

# 명령 키 자리에 한글이 들어오면 안내 창: true(기본), false면 띄우지 않음
hangul_notice = true

# 닫았다가 다시 열 때 마지막 위치로: "gui"(기본, hdir-gui 창만), true(터미널의 오른쪽 패널도), false(안 함)
restore = "gui"

# 새 버전 확인: check = true(기본), interval_hours = 6(1 이상),
# notify = "window"(기본, 가운데 창) 또는 "status"(상태 줄에 한 번)
[update]
check = true
interval_hours = 6
notify = "window"

# 용량 알림: 다운로드 폴더·휴지통이 몇 GB부터(1~100000), 디스크의 남은 용량이 몇 % 미만이면(1~90) 알릴지.
# downloads, trash, disk = true(기본) 또는 false
[space_notice]
downloads = true
downloads_gb = 10
trash = true
trash_gb = 10
disk = true
disk_free_percent = 10

# 터미널 키 보고(Alt/Ctrl을 누르고 있으면 키 목록): "auto"(기본, kitty·WezTerm·Ghostty·foot에서만. Windows의 터미널에서는 늘 끔),
# true(어떤 터미널이든 물어 보고 켬), false(끔)
[ui]
keyboard_enhancement = "auto"
# 넓은 화면의 정보 열(오른쪽 패널 옆): "auto"(기본, third_column_min_width 이상일 때), true(120칸부터), false(끔)
third_column = "auto"
third_column_min_width = 180
# 저장소 안의 로컬 폴더에 git 상태 표시(M + ? ! · ●)와 브랜치: true(기본), false(git을 실행하지 않음)
git_status = true
# 클래식 화면 맨 윗줄 앞의 OS·컴퓨터 이름: true(기본), false
show_host = true
# 그 옆의 CPU·메모리 사용량: "spinner"(기본, CPU가 바쁠수록 빨리 도는 점), "numbers"(숫자만), false(끔). 서버는 늘 숫자만, 1분에 한 번
show_load = "spinner"
# 이만큼(분) 키나 마우스 입력이 없으면 그 점과 재는 일이 쉬고(숫자는 --%) 네트워크 폴더도 드물게 살핌: 5(기본), 0(쉬지 않음)
idle_rest_minutes = 5
# 이름과 사용량 칸의 글자색과 바탕색(기본: 테마의 색). 컴퓨터마다 다르게 두면 알아보기 쉬움
# host_fg = "white"
# host_bg = "#AA0000"
# 이 너비보다 좁으면 활성 패널만 보여 줌: 80(기본), 0(늘 두 패널)
single_panel_width = 80
# 서버 패널에서는 그 서버의 OS·이름이 나오고 바탕색은 OS별(글자색은 자동)
# 이 컴퓨터와 같게: host_remote = "same", 모든 서버에 한 색: host_remote = "#AA0000"
# OS별로 정하려면 위의 한 줄 대신 표로 (기본값):
# [ui.host_remote]
# linux = "#F5C04A"
# windows = "#0067C0"
# macos = "#BD93F9"
# bsd = "#B84E14"
# other = "#5F6B7A"

# 테마: 모드별 (classic = 기본 화면, dev = Ctrl+T 개발자 모드)
[theme]
classic = "my-blue"     # 아래 사용자 테마
dev = "dark"
# 원격 패널 기본 테마 (서버별 지정 테마와 서버의 config.toml 테마가 모두 없을 때 적용)
# 한 줄로 끄기: remote = "same" (또는 모든 원격 서버에 같은 테마: remote = "nord")
# OS별로 따로 지정하려면 [theme.remote] 표 사용 (기본: linux = "night-owl", windows = "mdir-blue", macos/bsd/other = "dracula";
# 로컬 테마와 바탕색이 같으면 mdir 기본 테마로 자동 회피)
# [theme.remote]
# linux = "night-owl"
# windows = "mdir-blue"
# macos = "dracula"
# bsd = "dracula"
# other = "dracula"

# 클래식 화면의 열: name ext size date time mtime perm owner link
[columns]
classic = ["name", "ext", "size", "date", "time"]   # 기본값
sets = [["name", "size", "mtime", "perm"], ["name", "ext", "size", "owner", "link"]]

# 키: 프리셋을 고른 뒤 동작별로 덮어쓴다. 동작 이름은 snake_case.
# 값은 키 하나 또는 목록, []는 그 동작을 끈다.
[keys]
preset = "mdir"         # "mdir" | "vim"

[keys.bind]
copy = ["F5", "c"]
delete = ["F8", "Delete"]
delete_permanent = ["Shift+F8", "Shift+Delete"]   # 휴지통을 거치지 않고 삭제 (기본값)
quit = ["F10", "Ctrl+W"]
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

# 외부 미리보기: 맞는 로컬 파일은 내장 미리보기 대신 이 명령의 출력을 보여준다(빠른 보기, 3번째 열).
# 위에서부터 먼저 맞는 규칙. ext는 대소문자를 가리지 않고, glob은 파일 이름에 맞춘다.
# 셸을 거치지 않고 단어로 나눠 직접 실행한다. {file}은 파일 경로 하나(인자 하나)로 들어가고,
# 없으면 경로가 끝에 붙는다. ANSI 색(SGR)만 그리고 나머지 제어 문자는 버린다.
# timeout_ms(기본 2000, 최대 30000)가 지나거나 출력이 256KiB·2000줄을 넘으면 명령을 끝낸다.
# 명령이 없거나 실패하거나 시간이 지나면 내장 미리보기를 보여주고 맨 위에 한 줄로 알린다.
# 원격 패널과 압축 파일 안의 파일에는 쓰지 않는다. 기본 규칙은 없다.
# Windows의 [[preview]]에는 .exe만 쓸 수 있다(.cmd, .bat 규칙은 알리고 건너뜀).
[[preview]]
ext = ["md", "markdown"]
cmd = "glow -s dark {file}"       # 또는 bat

[[preview]]
glob = "*.log"
cmd = "bat --color=always --style=plain --paging=never --line-range=:200 {file}"

[[preview]]
ext = ["json"]
cmd = "jq -C . {file}"
timeout_ms = 1500

[[preview]]
ext = ["pdf"]
cmd = "pdftotext -layout {file} -"   # 글자만 뽑아 보여준다

[[preview]]
ext = ["jpg", "jpeg", "png", "heic"]
cmd = "exiftool {file}"

# 서버: Alt+F1/Alt+F2 목록. ~/.ssh/config의 Host 별칭도 자동으로 나온다.
[[servers]]
name = "prod"
host = "deploy@prod.example.com"   # ssh 대상 (별칭 또는 user@host)
port = 22
path = "/srv/app"                  # 연결 직후 열 폴더 (없으면 홈)
theme = "mdir-red"                 # 이 서버를 보는 패널의 테마
prod = true                        # 운영 서버: 배포 레시피가 항상 빨간 창으로 묻는다
wiki_dir = "/srv/hdir-wiki"        # 공용 위키 폴더 (기본 /var/lib/hdir/wiki, Windows 서버는 그 PC의 hdir 위키, ""이면 끔)

[[servers]]
match = "stg-*"                    # host 없이 match만: ssh 별칭에 테마만 지정
theme = "mdir-green"
```

`theme`과 `wiki_dir`는 이름이 같은 항목, 접속 주소(`host`와 `port`)가 같은 항목, `match`가 맞는 첫 항목, 사용자나 별칭만 다르고 같은 컴퓨터로 가는 항목 순으로 찾습니다. `:ssh deploy@prod.example.com`처럼 주소로 바로 열거나 `:ssh prod -p 2222`처럼 옵션을 붙여도 위의 `prod` 설정이 쓰입니다.

### 언어

화면 문구는 한국어와 영어를 지원합니다. 다음 순서로 고릅니다.
1. 설정 파일의 `lang` (`ko`, `en`, `auto`)
2. 환경 변수 `HDIR_LANG` (`ko`, `en`)
3. 로케일 `LC_ALL` → `LC_MESSAGES` → `LANG`: `ko`로 시작하면 한국어, 그 밖에는 영어
4. Windows에서 로케일 변수가 없으면 Windows 표시 언어
5. 아무것도 없으면 영어

macOS 터미널은 시스템 언어가 영어면 `LANG=en_US.UTF-8`이라 영어로 뜹니다. 한국어로 쓰려면 `lang = "ko"`를 설정하세요.

### 테마

내장 테마: `mdir`(기본, 검은 목록과 청록 막대), `mdir-blue`(예전 hdir의 파란 화면), `mdir-red`, `mdir-green`, `dark`, `light`, `dracula`, `night-owl`, `nord`, `tokyo-night`, `gruvbox-dark` (외부 팔레트 출처·MIT 라이선스는 [`themes/THIRD_PARTY_LICENSES.md`](themes/THIRD_PARTY_LICENSES.md) 참고).

클래식 화면은 위에서부터 F2~F9 막대, 패널별 경로, 목록(오른쪽에 스크롤바), 파일·폴더 수와 남은 용량, 현재 항목 정보·오늘 날짜·시각·F1/F10 순서입니다. 목록 열은 화면이 좁아지면 시간, 날짜, 확장자 순으로 빠집니다.

사용자 테마는 설정 폴더의 `themes/*.toml` 또는 [Windows Terminal 테마](https://windowsterminalthemes.dev) 형식의 `themes/*.json`으로 둡니다(예: `~/.config/hdir/themes/my-blue.toml`, `~/.config/hdir/themes/cobalt2.json`). JSON은 단일 테마 객체, 테마 배열(`themes.json`), Windows Terminal `settings.json`의 `"schemes"` 배열(`//`·`/* */` 주석과 끝 쉼표, UTF-8 BOM 포함)을 모두 지원하며, 사이트에서 **Get theme**으로 복사한 뒤 `F9 → 테마 선택 → + 클립보드에서 테마 가져오기`로 바로 저장하고 적용할 수도 있습니다. 클립보드를 읽지 못하거나 거기에 테마가 없으면 **테마 붙여넣기** 창이 열리고, SSH로 접속해 쓸 때는(hdir이 읽을 수 있는 것은 서버의 클립보드뿐이라) 처음부터 이 창이 열립니다. 거기서 터미널의 붙여넣기(맥 Cmd+V, 그 밖에는 Ctrl+Shift+V나 마우스 오른쪽 버튼)를 하면 됩니다. 테마 목록이 열려 있을 때 바로 붙여넣어도 됩니다. 같은 이름이면 내장 테마보다 우선합니다. TOML에서 `base`를 지정하면 적지 않은 색은 그 테마(내장·사용자 TOML·사용자 JSON 포함)에서 가져옵니다. 사용자 테마끼리 돌고 돌거나 8단계 넘게 이어지면 그 테마는 `mdir` 색으로 나오고 알려 줍니다. 색은 `#RRGGBB`이고, 256색 터미널에서는 가장 가까운 색으로 바뀝니다.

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

### Themes

Built-in themes: `mdir` (default), `mdir-blue`, `mdir-red`, `mdir-green`, `dark`, `light`, `dracula`, `night-owl`, `nord`, `tokyo-night`, `gruvbox-dark` (see [`themes/THIRD_PARTY_LICENSES.md`](themes/THIRD_PARTY_LICENSES.md) for upstream MIT notices).

User themes live in `themes/*.toml` or Windows Terminal JSON files (`themes/*.json`, compatible with [windowsterminalthemes.dev](https://windowsterminalthemes.dev)) inside the config directory. JSON files accept a single scheme object, an array of schemes (`themes.json`), or a Windows Terminal `settings.json` with `"schemes"` (including UTF-8 BOM, `//`/`/* */` comments, and trailing commas). You can also copy a scheme via **Get theme** and choose `F9 → Choose theme → + Import theme from clipboard` to save and apply it immediately without overwriting unrelated files. When the clipboard cannot be read or holds no theme, a **Paste a theme** window opens; over SSH, where hdir could only read the server's clipboard, it opens at once. Paste there as your terminal does (Cmd+V on a Mac, elsewhere Ctrl+Shift+V or the right mouse button). Pasting onto the open list of themes works too. A user theme overrides a built-in of the same name, and a TOML theme's `base` can inherit from built-in, user TOML, or user JSON themes (user themes based on one another in a circle, or more than 8 deep, get the colours of `mdir` and a warning).

### 오프라인 모드 (폐쇄망)

인터넷이 없거나 나가면 안 되는 곳에서는 `config.toml`의 맨 위(표 `[...]`보다 앞)에 `offline_mode = true`를 적으세요. 상태 줄의 버전 옆에 `오프라인`이 나옵니다.

새 버전 확인이 연달아 2번 아무 데도 연결되지 못하면(1분 안의 실패는 한 번으로 셉니다) 오프라인 모드를 켤지 묻습니다. 직접 고른 확인의 실패도 세지만, 묻는 것은 hdir이 스스로 확인한 뒤에만 합니다. 기본은 아니오입니다. 예를 고르면 바로 켜지고 `config.toml`에 이 줄을 써 줍니다(다른 줄과 주석은 그대로). 아니오를 고르면 인터넷에 다시 연결되고 30일이 지날 때까지 묻지 않습니다. 답하지 않고 닫은 창도 아니오입니다. 서버가 오류로라도 답하면 인터넷에 연결된 것이므로 센 횟수가 0으로 돌아가고, 인증서 오류는 세지도 0으로 돌리지도 않습니다. 센 횟수와 답은 캐시 폴더의 `net-fails`에 있습니다. `[update]`의 `notify = "status"`이면 창 대신 상태 줄에 켜는 방법만 알립니다.

- **하지 않는 일**: 새 버전 확인(시작할 때, 6시간마다, 직접 고를 때)과 업데이트, brew의 취약점 확인(`A`, OSV.dev에 물음. 전에 허락했어도 보내지 않음), Windows의 winget(Microsoft 서버에만 물음. npm이 있으면 패키지 창은 npm으로 열림), npm의 공개 저장소(`npmjs.org`, `yarnpkg.com`, GitHub·GitLab Packages처럼 알려진 곳)나 알 수 없는 저장소에 가는 새 버전 확인·검색·설치·업그레이드(목록은 그대로 보임. 그 밖의 주소는 사내 저장소로 보고 그대로 씀), pipx와 uv의 설치·업그레이드(1.5보다 오래된 pipx는 목록과 삭제도), 도움말의 F3(GitHub의 README. 내장 README는 F2로 볼 수 있음), 시스템 모니터의 macOS·Windows OS 업데이트 확인(`u`, Apple·Microsoft에 물음. Linux는 이 컴퓨터의 색인만 읽으므로 그대로 보임). 고르면 이유를 말합니다.
- **그대로 하는 일**: SSH 서버 패널과 연결 점검, git의 fetch·pull·push·clone, 네트워크 드라이브, Docker, apt와 dnf(설정된 저장소에 묻습니다. 사내 미러를 쓰면 그 미러). brew의 목록은 이 컴퓨터에 있는 자료로 읽습니다. 그 자료가 아직 없으면 brew가 받으러 가니, 사내 미러를 환경 변수 `HOMEBREW_API_DOMAIN`에 적어 두세요.
- hdir이 직접 묻는 일만 막습니다. `:`나 셸에서 실행한 명령, 확장자에 연결한 프로그램, 외부 미리보기(`[[preview]]`), 패키지 창에서 확인한 뒤 실행하는 `brew upgrade` 같은 명령은 각자의 설정대로 나갑니다.
- 안전한 쪽으로 읽습니다. 값이 `true`나 `false`가 아니면 켠 것으로 보고 경고하며, `config.toml`을 해석하지 못해도 이 줄은 지킵니다(다시 읽을 때도). 시작할 때 파일이 있는데 읽을 수 없으면 켠 것으로 봅니다.
- 설정을 다시 읽으면 바로 바뀝니다. 그때 돌던 새 버전 확인과 취약점 확인은 끝내고, 떠 있던 업데이트 질문은 닫고, winget을 보던 창은 npm으로 바꾸거나 이유를 보여 줍니다.

### Offline mode (closed networks)

Where there is no internet, or nothing may go out, write `offline_mode = true` at the top of `config.toml`, before any `[table]`. The status row then says `offline` beside the version.

When the check for a new version reaches nobody twice in a row (failures within a minute are one), hdir asks whether to turn the offline mode on. One you asked for counts too, but only one that hdir makes by itself brings the question. No is the default. Yes turns it on at once and writes this line into `config.toml`, leaving your other lines and comments as they are. After a no it does not ask again until the internet was reached and 30 days have passed. A question that is left without an answer is a no too. An answer of the server, even an error, means that the internet was reached and sets the count back to none; a refused certificate neither counts nor sets it back. The count and the answer are kept in `net-fails` in the cache folder. With `notify = "status"` in `[update]` there is no window: the status line says how to turn it on.

- **Not done**: looking for a new version (at the start, every 6 hours, or by hand) and updating; brew's vulnerability check (`A` asks OSV.dev; nothing is sent even if it was allowed before); winget on Windows (it only asks Microsoft's servers; with npm there the packages window opens on that); checks for newer versions, searches, installs and upgrades of npm at a known public registry (`npmjs.org`, `yarnpkg.com`, GitHub and GitLab packages and the like) or one that is not known (the list still shows; any other address counts as a registry of your own and is used as ever); installs and upgrades of pipx and uv (of a pipx older than 1.5 also the list and removing); F3 in the help (the README on GitHub; F2 shows the built-in one); the macOS and Windows OS update check of the system monitor (`u`, asks Apple or Microsoft; Linux only reads the index on the computer, so it still shows). Choosing one of them says why.
- **Done as ever**: server panels over SSH and the check of a connection, git fetch, pull, push and clone, network drives, Docker, apt and dnf (they ask the repositories they are set up with, such as a mirror of your own). brew reads its list from the data on this computer; without any yet brew goes to fetch it, so set the environment variable `HOMEBREW_API_DOMAIN` to a mirror of your own.
- It is about what hdir asks by itself. Commands run with `:` or in the shell, programs opened for a file, preview commands (`[[preview]]`), and those of the packages window that it asks about first, such as `brew upgrade`, go where they are set up to.
- It is read on the safe side: a value other than `true` or `false` counts as on, with a warning, and the line is kept to even when `config.toml` cannot be parsed, also in a reload. A file that is there but cannot be read at the start counts as on.
- Reloading the config changes it at once: a check for a new version or for vulnerabilities that is under way is ended, an open question about an update is closed, and a window on winget goes to npm or says why it is empty.

### 맨 윗줄의 CPU·메모리 사용량

클래식 화면 맨 윗줄의 컴퓨터 이름 옆에 `[ ⣷ ] CPU  29% RAM  58%`처럼 도는 점과 사용량이 나옵니다.

- 점은 CPU가 바쁠수록 빨리 돕니다(10%부터 1초에 두 칸, 100%에서 열 칸. 한 바퀴는 여덟 칸). CPU가 한가하면 멈추고, 그때는 화면을 다시 그리지 않습니다. 확인창이나 메뉴, 뷰어처럼 파일 위에 뜬 것이 있는 동안에는 멈춥니다(옆에 선 도구 창과 셸은 상관없습니다).
- CPU 85%, 메모리 90%부터 그 칸이 경고색으로 바뀌고, 각각 75%, 85% 아래로 내려가면 돌아옵니다.
- hdir이 도는 컴퓨터의 값입니다. 서버 패널에서는 이름 칸이 그 서버의 OS와 이름으로(Linux는 배포판 이름, `server_config = false`이면 `Linux`, SFTP만 되고 Windows가 아닌 서버는 `SFTP`), 색은 OS별 색(`[ui.host_remote]`)으로 바뀌고, 이 칸도 그 서버의 값이 됩니다(아래). `hdir-gui`에서 이 칸을 누르면 활성 패널이 보여 주는 컴퓨터의 시스템 모니터가 열립니다.
- **서버의 값**은 이미 열린 SSH 연결로 1분에 한 번만 묻습니다. Linux의 CPU는 앞의 답과 그 사이의 평균이라 처음에는 `--%`이고 3초쯤 뒤에 한 번 더 물어 채웁니다(macOS는 `ps`가 알려 주는 값이라 첫 답에 바로 나옵니다). 지금 재는 값으로 보이지 않게 도는 점 없이 숫자만 나옵니다. 그 서버의 패널이 활성이고 이 칸이 화면에 있을 때만 묻고, 입력이 없어 쉬는 동안에는 묻지 않습니다. 서버에는 `/proc/stat`과 `/proc/meminfo`(macOS는 `sysctl`, `vm_stat`, `ps`)를 읽는 짧은 명령 하나가 돌고 바로 끝납니다. 답이 없거나 연결이 끊기면 다시 `--%`가 됩니다. SFTP만 되는 서버, Windows 서버, 값을 알려 주지 않는 서버, 그리고 연결을 나눠 쓰지 못하는 Windows의 hdir(물을 때마다 새로 로그인하게 됨)에서는 칸이 나오지 않습니다. 자주 바뀌는 값은 시스템 모니터(Alt+M)로 보세요.
- 기능키 줄의 글자는 줄이지 않습니다. 남는 자리에 맞춰 OS 이름이나 숫자를 빼고, 더 좁으면 이름만 보입니다.
- 이 컴퓨터의 값은 2초에 한 번 재고, 칸이 화면에 없으면 재지 않습니다.
- 5분 동안 키나 마우스 입력이 없으면 점이 멈추고 재지도 않으며, 옛 숫자가 남지 않게 `--%`로 보입니다(서버의 칸도 같음). 다음 입력에 바로 다시 재고, 그 키는 평소대로 일합니다. 새 숫자는 1초쯤 뒤에(서버는 3초쯤 뒤에) 나옵니다. [네트워크 폴더](#설정)도 그동안 10분에 한 번만 살핍니다. 작업, 로그 따라가기, 모니터, 셸, 로컬 폴더 감시는 쉬지 않습니다. 시간은 `[ui] idle_rest_minutes`(분, 0이면 쉬지 않음)로 바꿉니다.
- 점은 점자 문자입니다. 글꼴에 그 문자가 없어 네모로 보이면 `show_load = "numbers"`로 바꾸세요. 0.1.32의 고양이 대신 나오며, 설정에 적어 둔 `"cat"`은 `"spinner"`와 같습니다.

### Processor and memory in the top row

Dots that turn and the use of processor and memory stand beside the computer's name in the Classic screen's top row, as in `[ ⣷ ] CPU  29% RAM  58%`.

- The dots turn the faster the busier the processor is (from two steps a second at 10% to ten at 100%; eight make a turn). They stop while there is little to do, and then nothing is drawn for them. They also stop while something is over the files, such as a question, a menu or the viewer (not for a tool window or the shell beside them).
- From 85% (processor) and 90% (memory) on, the number turns into the warning colours, until it is below 75% and 85%.
- The numbers are those of the computer hdir runs on. In a server's panel the cell with the name shows that server's OS and name (for Linux the distribution, or `Linux` with `server_config = false`; `SFTP` for a server that has nothing else and is not Windows), in a colour by its OS (`[ui.host_remote]`), and the numbers are that server's too (see below). In `hdir-gui` a click on them opens the monitor of the computer the active panel shows.
- **A server** is asked once a minute only, over the SSH connection that is already open. On Linux the use of its processor is the average since the answer before, so it is `--%` at first and filled by a second question about 3 seconds later (on macOS `ps` tells it, with the first answer). The numbers stand without the turning dots, which would look as if they were measured now. It is asked only while its panel is the active one and the cell is on the screen, and not while hdir rests for want of input. A short command reads `/proc/stat` and `/proc/meminfo` there (macOS: `sysctl`, `vm_stat` and `ps`) and ends at once. Without an answer, or with the connection lost, it is `--%` again. The cell is left out for a server with SFTP only, a Windows server, one that does not tell, and in hdir on Windows, where ssh shares no connection and every question would be a login. For numbers that follow closely, use the system monitor (Alt+M).
- The key bar keeps its labels. In the room that is left the name of the OS or the numbers are dropped, and with still less only the name is shown.
- This computer is measured every two seconds, and only while it is on the screen.
- After 5 minutes without a key or the mouse the dots stop, nothing is measured and the cell shows `--%`, so that no old number stays (a server's cell too). The next input starts it again at once and does its usual work; new numbers follow after about a second (a server's after about three). Network folders are looked at only every 10 minutes meanwhile. Jobs, a followed log, the monitor, the shell and the watch on local folders go on. `[ui] idle_rest_minutes` sets the time (in minutes; 0: never).
- `[ui] show_load`: `"spinner"` (default; `"cat"`, the figure of 0.1.32, means the same), `"numbers"` (nothing moves; also for a font without braille characters) or `false`. `[ui] host_fg` and `host_bg` set the colours of this computer's name and these numbers. `[ui] host_remote` sets the background of a server's name: `"same"` (as this computer's), one colour, or a table `[ui.host_remote]` with `linux`, `windows`, `macos`, `bsd` and `other`; the text is black or white, whichever is easier to read.

## SSH 원격 패널

Alt+F1(왼쪽) / Alt+F2(오른쪽), 또는 활성 패널은 `\` `g` `d`(F9 메뉴와 명령 팔레트의 "드라이브·서버")로 로컬·드라이브·서버를 고릅니다. 서버 목록은 `[[servers]]`와 `~/.ssh/config`(`Include` 포함)의 Host 별칭을 합친 것입니다.

- 명령줄로 열기: `:ssh 서버`, `:ssh 서버:/경로`, `:ssh user@host`. 목록에 없는 서버도 됩니다. 옵션은 `-p 포트`와 `-l 사용자`만 받으며 서버 이름의 앞이나 뒤에 적습니다(`:ssh web -p 2222`, 경로가 있으면 `:ssh -p 2222 web:/srv`. `:` 뒤는 모두 경로입니다). 다른 옵션은 받지 않는다고 알리고 연결하지 않습니다. `~/.ssh/config`에 적으면 적용됩니다. `:local`은 로컬로 돌아옵니다.
- **서버에서 나오기**: `\` `R` `x`, F9 메뉴나 파일 메뉴(`|`)의 "서버에서 나오기", 또는 명령줄에서 `exit`(`logout`도 같음). 서버에 들어가기 전에 보던 이 컴퓨터의 폴더로 돌아가며, 없으면 홈으로 갑니다. 연결이 끊긴 패널에서도 됩니다. 다른 패널과 돌고 있는 작업은 그대로입니다. 연결됐을 때의 상태 줄과, 서버의 맨 위 폴더에서 Backspace를 눌렀을 때의 안내에 키가 나옵니다. `[keys]`의 이름은 `leave_server`이고 기본 단축키는 없습니다. (In English: **leaving a server**: `\` `R` `x`, "Leave the server" in the F9 menu or the file menu (`|`), or `exit` / `logout` on the command line. The panel goes back to the folder of this computer it showed before, or home; it works on a lost connection too, and leaves the other panel and running jobs alone. `leave_server` in `[keys]`, no default key.)
- 서버 추가·편집·삭제 (HDIR-307): 글자는 늘 거르기이므로 동작은 글자가 아닌 키로 합니다. **Tab**은 고른 행의 동작 메뉴(추가·편집·삭제·에디터로 열기), **Delete**는 삭제(묻고, 기본은 취소), **F4**는 그 서버를 적은 파일의 그 줄을 에디터로 엽니다. F 키 없이도, 아직 아무것도 치지 않았으면 리더 키 `\` 다음 `a`(추가)·`e`(편집)·`d`(삭제)·`o`(에디터)로 됩니다(글자를 친 뒤의 `\`는 거르기 글자). 로컬·드라이브 행은 추가만, `config.toml`의 `[[servers]]` 행은 에디터로 열기와 추가만 됩니다.
  - 폼은 이름(Host)·주소(HostName)·사용자(User)·포트(Port)·키 파일(IdentityFile)이고, 비밀번호는 묻지도 저장하지도 않습니다. Enter는 다음 칸(마지막 칸에서 저장), Ctrl+S는 바로 저장, Esc는 취소하고 목록으로 돌아갑니다(아무것도 고치지 않았으면 칸 맨 앞의 ←도 같음). 동작 메뉴와 삭제 확인창에서도 Esc와 ←는 목록으로 돌아가며, 확인창의 삭제 버튼은 →·Tab·`y`로 고릅니다. 이름·주소에는 `$ ; & | < > ( ) { }`, 백틱, `@`를 쓸 수 없습니다. `ProxyCommand` 같은 명령 설정은 폼에 없습니다.
  - 그 Host 블록의 바뀐 줄만 고칩니다(주석·순서·들여쓰기·다른 설정·CRLF 유지). 새 Host는 와일드카드(`Host *`)와 `Match` 앞에 넣고, `Include`로 들어온 Host는 그 파일을 고칩니다. 삭제는 그 블록과 뒤의 빈 줄을 지우며, 다음 블록의 주석은 남깁니다.
  - 이름이 여럿인 Host 줄(`Host a b`), 같은 이름의 Host 블록이 둘 이상인 경우, 블록 안의 `Include`, 같은 설정이 두 번 있는 블록, 해석이 불분명한 줄, `Match`·`Host` 블록 안에서 `Include`된 파일은 에디터에서만 고칩니다.
  - 쓰기 전에 파일과 Host를 다시 읽고, 그사이 다른 프로그램이 바꿨으면 쓰지 않습니다. 백업을 만든 뒤(권한 0600. `config.hdir-bak`은 hdir이 처음 고치기 전의 파일로 다시 덮어쓰지 않고, `config.hdir-bak.1`은 마지막으로 고치기 직전의 파일입니다. Include된 파일은 `.이름.hdir-bak`, `.이름.hdir-bak.1`. `config.hdir-bak`을 지우면 다음에 고칠 때 그때의 파일을 새로 백업합니다) 같은 폴더의 임시 파일로 바꿔치기하며, 권한·소유자는 유지하고 심볼릭 링크면 가리키는 파일을 고칩니다. root로 실행 중이면(Unix) 다른 사용자가 만든 링크나 그런 폴더에 있는 링크는 따라가지 않고, 아무것도 쓰지 않은 채 이유를 알립니다(`~/.ssh` 자체와 `Include` 포함). 강제 종료로 남은 `.hdir-check-*` 사본은 다음 저장 때 지웁니다(이름 형식이 맞는 일반 파일 중 1시간 이상 지난 것만. 링크는 두며, Unix에서는 자기 소유만 지우고 Windows에서는 소유자를 확인하지 않습니다). Windows에서는 다른 프로그램이 파일을 바꾸는 순간이면 잠깐 다시 읽고, 그래도 읽지 못하면 고치지 않고 알립니다. 저장 중에는 Esc를 무시하며, 저장이 15초 넘게 끝나지 않으면 Esc로 닫을 수 있습니다. `~/.ssh`나 설정 파일이 없으면 0700 / 0600으로 만듭니다.
  - `ssh -G -F <설정> <이름>`으로 확인합니다. 설정 파일 자체는 같은 폴더의 임시 사본(0600)을 먼저 확인해 통과해야 쓰고, `Include`된 파일은 쓴 뒤 확인해 읽지 못하면 되돌립니다. 원래부터 ssh가 읽지 못하던 설정이면 그렇게 알리고 고치지 않습니다. 4초 안에 답이 없으면 파일은 두고 확인하지 못했다고 알립니다. 저장 중에 끝내려 하면 먼저 묻고, 저장이 끝나기를 최대 10초 기다립니다. 저장이 멈춰 있는 동안의 새 편집은 거절합니다. 설정을 15초 안에 읽지 못하면 그만두며 그 뒤에는 쓰지 않습니다. 앞선 설정이 새 값을 가리면 알려 줍니다. `Match exec`이 있거나(따라갈 수 없는 `Include` 포함) ssh가 없으면 확인을 건너뛰고 알립니다.
- 목록은 열 때마다 드라이브와 `~/.ssh/config`를 다시 읽습니다(작업 스레드; `[[servers]]`는 "설정 다시 읽기"로 읽습니다). 글자를 치면 이름·경로·주소로 거르고 Backspace로 지우며, Esc는 닫습니다. 그래서 이 목록에서는 vim 프리셋의 `j k h l`도 글자입니다(이동은 ↑↓).
- 드라이브: macOS는 `/`와 `/Volumes` 아래, 그 밖에 마운트한 네트워크·FUSE 파일시스템(nfs, smbfs, webdav, macFUSE 등; `/System`·`/private`·`/dev` 제외), Linux는 `/`와 `/media`·`/run/media`·`/mnt` 아래, 그 밖에 마운트한 디스크(`/dev/*`, zfs, btrfs, 9p, virtiofs)와 네트워크 파일시스템(nfs, cifs, sshfs 등; `/boot`·`/usr`·`/var`·`/opt`·`/tmp`·`/etc`·`/run` 같은 시스템 폴더 제외; ostree 배포판(Silverblue 등)의 `/var/home`·`/var/mnt`·`/var/media`·`/var/srv`·`/var/opt`는 나옴; 같은 폴더를 두 곳에 마운트한 bind mount는 `/` 또는 더 짧은 경로 한 줄), Windows는 드라이브 문자와 볼륨 이름입니다. 마운트와 꺼내기는 하지 않습니다.
- 여유/전체 용량은 드라이브마다 따로 물어 답이 오는 대로 채웁니다. 1.5초 안에 답이 없으면 빈칸으로 두고(늦게 오면 채움), 답하지 않은 드라이브는 마운트 목록에 있는 동안 다시 열어도 또 묻지 않고(사라졌다가 돌아오면 다시 물음), 답 없는 읽기는 모두 8개까지만 둡니다. `-`로 시작하는 Host 이름은 목록에 넣지 않습니다. 드라이브를 고르면 최상위 폴더로 가며, 열리는지 먼저 확인하므로 응답하지 않는 드라이브를 골라도 화면이 멈추지 않습니다.

- 연결은 OpenSSH ControlMaster 하나를 패널들이 함께 씁니다. 비밀번호나 호스트 키 확인이 필요하면 한 번만 터미널에서 묻습니다.
  - 마스터가 강제로 끝나 남은 소켓은 다음 연결 때 지우고 다시 만듭니다(내 소켓이 세 번 연속 연결을 거절할 때만). 소켓 자리에 지울 수 없는 것(일반 파일, 링크, root의 소켓)이 있으면 공유 없이 연결하고 한 줄로 알립니다. 공유 없는 연결은 명령마다 로그인하므로 키 인증이 필요합니다.
- 맥 서버의 문서·데스크탑·다운로드 폴더에서 "권한 없음"이 나오면, macOS가 SSH로 들어온 프로그램에 그 폴더를 막은 것입니다. 그 맥의 시스템 설정 > 일반 > 공유 > 원격 로그인(ⓘ)에서 "원격 사용자의 전체 디스크 접근 허용"을 켜고 다시 접속하세요.
- 연결 소켓을 쓸 수 없으면(상태줄에 `연결 공유 안 함`과 이유) 공유 없이 접속합니다. 키 인증(ssh-agent)이 필요하고, 터미널에서 실행하는 명령(`ssh -t`: 명령줄, 모니터, 셸 등)은 비밀번호를 쓰는 서버라면 매번 비밀번호를 묻습니다.
- 연결이 끊기면 패널에 "연결 끊김"이 뜹니다. Enter로 다시 연결합니다.
- F3 보기, F4 편집: 편집은 내려받아 로컬 `$EDITOR`로 열고 저장하면 다시 올립니다. 편집하는 동안 원격 파일이 바뀌었거나, 다른 사용자가 쓸 수 있는 폴더라 바꿔치기될 수 있으면 올리지 않고 로컬 사본을 남깁니다. 올리는 동안에는 그 파일을 다시 편집하거나, 그 파일이나 그 파일이 든 폴더의 이름·권한·소유자를 바꾸거나(되돌리기 포함) 지울 수 없고(`저장하는 중`), 복사·이동은 다 올린 뒤에 시작합니다. 링크를 지나 다른 경로로 연 같은 파일은 알아보지 못합니다. (While an edited file goes back to the server it is not edited again, and neither it nor a folder it lies in is renamed, deleted or given other rights, also not by an undo; a copy or move of it starts after that. The same file reached by another path, through a link, is not recognized.)
- F7 폴더, Shift+F7 빈 파일, F2 이름 바꾸기, F8 삭제를 지원합니다. 원격 삭제는 휴지통 없이 영구 삭제이며(확인 창은 처음에 `취소`가 골라져 있고, `삭제`로 옮긴 뒤 Enter를 눌러야 지움), 홈·`/`와 그 상위 폴더는 거부합니다.
- F5/F6 복사·이동은 패널 조합에 따라 방식이 다릅니다.

  | 출발 → 도착 | 방식 |
  |---|---|
  | 로컬 ↔ 서버 | tar 스트림 (`tar -c \| ssh 서버 tar -x`) |
  | 같은 서버의 두 패널(따로 접속했어도) | 서버 안에서 복사, 이동은 이름 바꾸기 |
  | 서버 A → 서버 B | `ssh A tar -c \| ssh B tar -x` (각 서버의 기존 연결을 그대로 사용) |

  - 각 항목은 대상 폴더 안의 임시 폴더로 먼저 받고, 다 받은 뒤에 제자리로 옮깁니다. 그래서 Esc로 취소하거나 연결이 끊겨도 기존 파일은 그대로이고 부분 파일도 남지 않습니다.
  - 이미 있는 이름은 덮어쓰기를 묻습니다. 폴더끼리 겹치면 합치지 않고 건너뜁니다.
  - 심볼릭 링크는 링크 그대로 보냅니다. 링크가 가리키는 바깥 파일은 읽지 않습니다.
  - 맥의 exFAT·FAT 디스크에서 macOS가 파일마다 옆에 만드는 `._이름` 파일은 서버로 보내지 않습니다. 직접 만든 `._` 파일과, 따로 골라서 보내는 `._` 파일은 보냅니다. 맥이나 맥 서버가 받을 때는 원본의 `._` 파일이 파일 그대로 도착하며, 맥끼리는 속성과 리소스 포크도 함께 갑니다. 다만 받는 디스크가 exFAT·FAT이면 macOS가 `._이름`을 옆에 있는 `이름`의 속성으로 씁니다. 맥 서버의 exFAT·FAT 디스크에 있는 `._` 파일도 속성으로 다룹니다. 249바이트를 넘는 `._` 이름은 맥이 받지 못하고 알려 주며, 원본은 남습니다.
  - 이동은 사본이 제자리에 있고 원본이 그동안 바뀌지 않았을 때만 원본을 지웁니다. 로컬 원본은 휴지통으로, 원격 원본은 영구 삭제합니다. 원격 원본을 지우는 중에 Esc를 누르면 복사본은 그대로 두고, 덜 지워진 원본은 그 폴더의 `.hdir-del.…` 안에 남기고 어디인지 알립니다(제자리에 돌려놓으면 온전한 것으로 보이므로). 원본이 휴지통으로 갈 수 없으면(Windows에서 휴지통 한도보다 큰 항목 등) 원본을 남기고 알립니다. Windows에서 여러 항목을 옮길 때 원본의 합은 한도와 비교하지 않습니다: 합이 한도를 넘으면 Windows가 먼저 들어간 것부터 휴지통에서 비웁니다.
  - 다른 사용자가 바꿀 수 있는 대상 폴더에는 보내지 않습니다.
  - `[rsync]` (`enabled = true`, `compress`, `partial`, `respect_gitignore`, `exclude`): macOS·Linux의 로컬 ↔ 서버 복사(F5)에서 대상 폴더에 겹치는 이름이 없고 양쪽 모두 `rsync`가 있을 때 증분 동기화·이어받기·제외 패턴을 사용합니다. 겹치는 이름이 있거나 `rsync`가 없거나 Windows(드라이브 경로 `C:\`가 rsync `host:path` 구문과 충돌)에서는 자동으로 내장 tar 스트림 경로로 폴백합니다.

Windows의 OpenSSH는 연결 유지(ControlMaster)를 지원하지 않아 명령마다 새로 로그인합니다. 그래서 **키 인증(ssh-agent)이 필요**하고 macOS·Linux보다 느립니다. 경유 서버(`ProxyJump`)도 같습니다. 경유 서버의 ssh가 물어볼 것이 있으면(모르는 호스트 키, 암호 있는 키, 비밀번호) 묻지 않고 바로 실패합니다(ssh 8.4부터). 서버 간 직접 복사는 Windows에서 지원하지 않습니다(로컬을 거쳐 복사). 원격 이름에 `\`나 `C:` 같은 접두사가 있으면 Windows에서는 목록에 나오지 않습니다. 업로드할 항목의 이름에 시스템 코드 페이지로 나타낼 수 없는 글자가 있으면(예: 영문 Windows의 한글 이름) `tar.exe`가 다른 파일을 집을 수 있어 보내지 않고 알려 줍니다. 이름을 바꿔서 올리세요. 올리는 폴더 안에 코드 페이지에 없는 글자(한국어 Windows의 이모지·태국어 등)가 든 이름이 있으면 그 폴더의 업로드가 실패할 수 있습니다. 받을 때는 `tar.exe`를 쓰지 않고 hdir이 직접 풀어서, 코드 페이지와 상관없이 이름을 보낸 그대로(맥에서 만든 자모 분리 한글 포함) 만듭니다. 다만 Windows가 그대로 만들 수 없는 항목(UTF-8이 아닌 이름, `:`·`?`·`\`·`CON`·끝의 점이나 공백 등이 든 이름, 대상이 절대 경로이거나 `:`·`CON`·UTF-8이 아닌 이름 등 Windows가 쓸 수 없는 이름인 심볼릭 링크, 건너뛴 항목을 가리키는 하드 링크, FIFO·장치 파일 같은 종류, 그리고 개발자 모드나 관리자 권한이 없어 만들 수 없는 심볼릭 링크)은 그 항목만 건너뛰고 나머지를 받은 뒤 건너뛴 개수와 이유를 경고로 알려 줍니다(폴더를 건너뛰면 그 안의 항목도 함께 건너뜁니다). 링크도 받으려면 설정에서 개발자 모드를 켜세요. 건너뛴 것이 있으면 이동(F6)은 원본을 지우지 않고 일부만 옮긴 것으로 알립니다. 받을 항목 전체가 건너뛰어지면 받지 못한 것으로 알립니다. 서버가 보낸 스트림이 `/`로 시작하거나 `..`로 나가는 이름이거나 링크 아래에 쓰려 하거나 손상된 경우는 항목 전체를 받지 않습니다.

Windows로 받은 항목은 대상 폴더의 권한을 따릅니다. 다만 서버에서 다른 사용자가 읽을 수 없던 파일·폴더(예: `0600`, `0640`, `0700`)는 현재 사용자(와 시스템·관리자)만 쓸 수 있게 받습니다. 항목 자신의 권한만 보고, 서버에서 그 위 폴더가 막혀 있었는지는 보지 않습니다. 권한을 다 확인하지 못하면 항목 전체를 현재 사용자 전용으로 받고, FAT·exFAT 디스크나 권한 변경을 막는 네트워크 폴더처럼 권한을 지정할 수 없는 곳에서는 대상 폴더를 따르며, 두 경우 모두 알려 줍니다. `sh`가 없어 SFTP로 연 서버에서 받을 때도 같습니다. 다만 Windows 서버가 SFTP로 알려 주는 권한은 실제 권한이 아니어서, 그때는 대상 폴더의 권한을 따릅니다.

Windows에서 서버로 올린 항목은 서버의 기본 권한(umask)으로 풀립니다. SFTP로 연 서버(Windows 서버 제외)에는 파일 0600, 폴더 0700으로 올라갑니다. 이 PC에서 권한을 따로 정해 둔(폴더 권한 상속을 끊은) 항목이 들어 있으면 올린 뒤 알려 주니, 필요하면 서버에서 `chmod`로 막으세요. 링크·정션 뒤는 보내지 않으므로 보지 않습니다.

Windows에서 hdir가 임시 폴더에 두는 것(편집하거나 다른 프로그램으로 여는 서버 파일의 사본, 업로드 꾸러미, 위키 초안, 커밋 글, 실행용 스크립트, git과 ssh가 쓰는 파일)은 임시 폴더가 다른 사용자에게 열려 있어도 현재 사용자(와 시스템·관리자)만 볼 수 있습니다. FAT처럼 권한이 없는 디스크에서는 임시 폴더의 권한을 따릅니다.

On Windows, what hdir puts in the temp folder (copies of a server's files to edit or open, upload packages, wiki drafts, commit texts, start scripts, files for git and ssh) is for you only (and SYSTEM and administrators), even if the temp folder is open to other users. On a disk without permissions (FAT) it follows the temp folder.

원격 서버는 POSIX `sh`와 기본 유틸리티(`tar`, `find`, `stat`, `du`, `mktemp`)가 있는 Linux·macOS·BSD를 가정합니다. Linux가 아닌 서버에서는 `/tmp` 같은 공유(sticky) 폴더로 보낼 수 없습니다.

### 서버에 있는 hdir 설정

접속한 서버에 내 hdir 설정이 있으면 그 서버를 보는 패널에서만 씁니다. 접속한 뒤 뒤에서 한 번 읽고, 다 읽으면 상태 줄에 무엇을 찾았는지 나옵니다.

- **즐겨찾기**(F11, `\` `g` `f`)와 **최근 경로**(F12)는 서버의 목록을 엽니다. 고르면 접속한 채로 그 폴더로 갑니다. 즐겨찾기는 `1`~`9`로도 고릅니다. 맨 아래 줄은 이 컴퓨터의 내 목록을 엽니다. Ctrl+1~9는 늘 내 즐겨찾기입니다.
- **테마**는 그 패널과 그 서버에서 연 도구 창(모니터·디스크 사용량·Docker·서비스·예약 작업·패키지·위키·로그 따라가기, 셸 패널 테두리)에 씁니다. 상태 줄과 F키 줄, 확인 창, F3 보기·비교·도움말과 로컬 창은 내 테마 그대로입니다. 우선순위는 ① 이 컴퓨터의 `[[servers]]`에 그 서버의 `theme` → ② 서버의 `config.toml` 테마(서버의 `themes/`에 직접 만든 테마도 가능) → ③ 서버 OS별 기본 테마(`linux = "night-owl"`, `windows = "mdir-blue"`, `macos`·`bsd`·`other = "dracula"`; 로컬 테마와 바탕색이 같으면 `mdir` 우선 회피) → ④ 이 컴퓨터 테마 순입니다. `config.toml`에 `[theme] remote = "same"`으로 끄거나 `[theme.remote]`에서 OS별로 바꿀 수 있고, SFTP 전용 서버는 Windows가 아니면 `other`로 봅니다.
- 서버의 목록은 읽기만 합니다. 편집 키는 서버의 파일도 내 즐겨찾기도 고치지 않습니다. 다른 서버의 폴더(`user@host:/경로`)와 두 패널 묶음은 흐리게 나오고 열리지 않습니다. 서버의 단축키나 명령 설정은 쓰지 않습니다.
- 읽는 곳은 접속한 사용자의 `$XDG_CONFIG_HOME/hdir`, 없으면 `~/.config/hdir`입니다. macOS도 같습니다. `sh`가 없는 Windows 서버에서는 접속한 사용자의 `AppData\Roaming\hdir`입니다(이 폴더를 다른 곳으로 옮긴 PC에서는 찾지 못합니다). `XDG_CONFIG_HOME`은 절대 경로일 때만 씁니다. `.bashrc` 같은 셸 설정에서만 정하면, SSH로 명령을 실행할 때는 읽히지 않아 `~/.config/hdir`을 봅니다.
- 파일 하나가 256 KB를 넘거나 읽을 수 없으면 그 파일만 빼고 상태 줄에 알립니다. `themes/`의 파일은 40개까지 읽고, `config.toml`이 고른 테마의 파일일 때만 알립니다. 즐겨찾기는 200개, 최근 경로는 50개까지 보입니다.
- `sh`가 없어 SFTP로 연 서버(Windows 서버 등)에서는 같은 파일을 SFTP로 읽습니다. 목록의 `C:\폴더`는 패널에서처럼 `/C:/폴더`로 나오고, 네트워크 공유(`\\서버\폴더`)는 흐리게 나오고 열리지 않습니다. `XDG_CONFIG_HOME`은 SFTP로 알 수 없어 보지 않습니다. 읽는 도중 접속이 끊긴 때처럼 서버에 물어보지 못했으면 화면에는 알리지 않고 [실패 기록](#실패-기록)에만 적습니다.
- 오프라인 모드에서도 읽습니다. 인터넷이 아니라 이미 연결된 SSH로 묻기 때문입니다.
- 끄려면 `config.toml`에 `server_config = false`를 적습니다.

### hdir settings on the server

If the server has your hdir settings, the panel that shows the server uses them, and no other panel does. They are read once, in the background, after connecting; the status line then says what was found.

- **Favorites** (F11, `\` `g` `f`) and **History** (F12) open the lists of the server. Choosing a folder goes there over the same connection; `1`-`9` choose a favorite. The last row opens your own list of this computer. Ctrl+1-9 are always your own favorites.
- The **theme** is for that panel and the tool windows opened for that server (monitor, disk usage, Docker, services, cron, packages, wiki, log follow, and the panel shell's frame); the status line, F-key bar, confirmation dialogs, F3 view, diff, help and local windows keep yours. Priority: (1) a `theme` for the server in `[[servers]]` here, (2) the server's own theme from its `config.toml` (including custom themes in `themes/` on the server), (3) the default theme by server OS (`linux = "night-owl"`, `windows = "mdir-blue"`, `macos`/`bsd`/`other = "dracula"`; falls back to `mdir` first if the background matches your local theme), (4) this computer's theme. Set `[theme] remote = "same"` to disable or `[theme.remote]` to customize per OS; an SFTP-only server counts as `other` unless it is Windows.
- The lists of the server are only read: the editing keys change neither the server's files nor your own favorites. A folder of another server (`user@host:/path`) and a pair of folders are shown dimmed and do not open. Keys and commands set on the server are not used.
- They are read from `$XDG_CONFIG_HOME/hdir` of the user you log in as, or else `~/.config/hdir`, on macOS too. On a Windows server without `sh` it is `AppData\Roaming\hdir` of that user (not found on a PC where that folder was moved elsewhere). `XDG_CONFIG_HOME` counts only as an absolute path, and one that is set only in a shell file such as `.bashrc` is not seen by commands over SSH.
- A file longer than 256 KB, or one that cannot be read, is left out and the status line says so. Up to 40 files of `themes/` are read, and only the one of the theme that `config.toml` names is told. Up to 200 favorites and 50 recent folders are shown.
- From a server without `sh`, such as a Windows server, the same files are read over SFTP. `C:\folder` in a list is shown as `/C:/folder`, as in the panel, and a network share (`\\server\folder`) is dimmed and does not open. `XDG_CONFIG_HOME` cannot be known over SFTP and is not looked at. Where the server could not be asked, as when the connection is lost meanwhile, only the failure log says so.
- Offline mode does not stop it: it goes over the SSH connection that is already there, not to the internet.
- `server_config = false` in `config.toml` turns this off.

### `sh`가 없는 서버 (SFTP)

SSH의 기본 셸이 PowerShell·cmd인 Windows 서버, SFTP만 허용한 계정은 ssh의 `sftp` 하위 시스템으로 엽니다(상태줄에 `연결됨 (SFTP: 파일만)`). 목록, 폴더 이동, `cd`와 경로 입력(Windows 서버의 드라이브는 `/` 아래 `C:`, `D:`), 미리보기, F3 보기, 연결 프로그램으로 열기, 속성을 씁니다. 이 컴퓨터의 패널과 사이의 복사(F5)·이동(F6)도 됩니다(Windows 서버의 `C:\폴더` 꼴 대상 입력 포함). 삭제, 이름 바꾸기, 새 폴더·파일, F4 편집도 됩니다. 권한·소유자 바꾸기, 링크 만들기, 이름 일괄 변경, 압축, 압축 풀어 보내기는 아직 안 되고, 서버에서 다른 서버로는 바로 보낼 수 없습니다(이 컴퓨터를 거쳐 두 번에). 셸, 명령줄의 명령, btop, Docker·서비스·cron·패키지 창, 파일 찾기, 용량 분석, 로그 따라가기, 플러그인은 `sh`가 있어야 되므로 쓸 수 없습니다. [Windows 서버의 시스템 모니터](#windows-서버의-모니터)(Alt+M, `\ x m`)는 됩니다(SFTP 전용 계정은 안 됨).

  복사하는 것과 끊겼을 때: 파일 내용, 폴더, 수정 시각, 권한(서버도 이 컴퓨터도 Windows가 아닐 때. setuid 등은 빼고), 링크(양쪽 다 Windows가 아닐 때)를 옮기고 확장 속성·ACL·검역 표시는 옮기지 않습니다. 장치·파이프는 건너뛰고, Windows의 junction은 들어가지 않고 이름을 알립니다. 서버로 보내는 파일은 옆에 `.hdir-part-…`로 다 쓴 뒤 이름을 바꾸므로 끊겨도 기존 파일은 그대로입니다(연결이 끊기면 임시 파일이 남을 수 있고 그 이름을 알립니다). Windows 서버가 그대로 만들 수 없는 이름(`:`, 끝의 점, `CON` 등)은 보내지 않습니다. 받는 파일은 대상 옆의 임시 폴더에 다 받은 뒤 옮기며, 덮어쓰기는 물어본 뒤에만 하고 폴더는 덮어쓰지 않습니다. 보낼 때는 같은 이름의 폴더를 합치며 파일마다 묻습니다. 이동은 온전히 옮겨졌고 그동안 바뀌지 않은 원본만 지웁니다(이 컴퓨터의 원본은 휴지통으로, 서버의 원본은 영구 삭제).

On a server without `sh` (a Windows server whose SSH shell is PowerShell or cmd, or an SFTP-only account) the panel is opened over ssh's `sftp` subsystem (the status line says `connected (SFTP: files only)`). Listing, moving about, `cd` and typed paths (a Windows server's drives are `C:`, `D:` under `/`), previews, the F3 viewer, "open with" and properties work. Copying (F5) and moving (F6) between it and a local panel work too, also to a destination typed as `C:\folder` for a Windows server. Deleting, renaming, new folders and files and F4 editing work too. Permissions, owner, links, batch rename, packing and copying out of an archive do not work yet, and one server cannot send to another directly (copy through this computer). The shell, commands on the command line, btop, the Docker, services, cron and packages windows, file search, disk usage, log following and plugins need `sh` and are not available. The [system monitor of a Windows server](#windows-서버의-모니터) (Alt+M, `\ x m`) works (not for an SFTP-only account).

  What a copy carries and what a break leaves: contents, folders, modification times, rights (when neither side is Windows, and never setuid) and links (when neither side is Windows). Extended attributes, ACLs and quarantine marks are not carried. Devices and pipes are left out; a Windows junction is not entered and is named. A file sent to the server is written beside its place as `.hdir-part-…` and renamed once whole, so a break keeps the old file (a lost connection may leave the part file, and it is named). Names a Windows server would change (`:`, a trailing dot, `CON`) are not sent. A received item is moved into place from a private folder once it is whole; a file is replaced only after you agree, a folder never. Sending merges folders of the same name and asks for each file. A move deletes only sources that went through completely and did not change meanwhile (to the trash on this computer, for good on the server).

  삭제·이름·새로 만들기·편집: 삭제는 휴지통 없이 영구 삭제이며 Esc로 멈춥니다(이미 지운 것은 돌아오지 않습니다). 링크와 junction은 그것만 지우고 가리키는 곳은 두며, 지우지 못한 것(Windows의 읽기 전용 등)은 건너뛰고 끝에 알립니다. `/`, 드라이브, 홈과 그 상위, Windows의 시스템 폴더(`Program Files`, `ProgramData`, `Users`와 그 바로 아래 폴더, `Windows`와 `Windows\Temp`의 내용이 아닌 그 안의 모든 것 등)는 지우지 않고, 이동(F6)으로 옮겨 가지도 않습니다. Windows 서버에서는 가는 길에 junction·링크·짧은 이름(`~1`)이 있으면 폴더를 지우거나 옮겨 가지 않습니다(파일은 고른 대로 합니다. 그 길이 시스템 폴더로 가는지는 알 수 없습니다). Windows가 아닌 서버에서 누구나 쓸 수 있고 sticky가 아닌 폴더는 삭제도 저장도 거절합니다(그룹이 쓸 수 있는 폴더는 허용하므로, 같은 그룹 사용자가 도중에 바꿔치는 것까지는 막지 못합니다). 이름 바꾸기는 있는 이름을 덮어쓰지 않습니다. F4 저장은 새 내용을 옆에 `.hdir-edit-…`로 다 올린 뒤 원래 파일에 그대로 씁니다(하드 링크·권한·ACL이 남습니다). 그동안 파일이 바뀌었으면 손대지 않습니다. 쓰다가 실패하면 원래 내용을 되돌려 놓고, 연결이 끊겨 되돌리지 못하면 원래 파일은 덜 쓴 상태일 수 있으며 `.hdir-edit-…`(새 내용)와 편집한 사본·원래 내용의 사본이 남고 그 위치를 알립니다.

  Deleting, naming, making and editing: a delete is for good, there is no trash; Esc stops it (what went does not come back). A link or junction is removed alone, what it leads to stays; what cannot be removed (read-only on Windows) is passed over and told at the end. `/`, a drive, the home and what is above it, and on Windows the system folders (`Program Files`, `ProgramData`, `Users` and the folders right in it, `Windows` and all that is in it but for the content of `Windows\Temp`, and so on) are never deleted, nor moved away by F6. On a Windows server a folder is neither deleted nor moved away through a junction, a link or a short name (`~1`); a file is, as you chose it, and hdir cannot tell whether that way leads into a system folder. On a server other than Windows, a folder everybody can write to without the sticky bit is refused for deleting and saving (one the group can write to is allowed, so another of the group could still swap things meanwhile). A rename never replaces a name that is there. F4 saves by uploading the new content beside the file as `.hdir-edit-…` and then writing it into the file itself, so hard links, rights and ACLs stay. A file that changed meanwhile is not touched. When the write fails the old content is put back; when the line breaks and it cannot be, the file may be half written, and `.hdir-edit-…` (the new content), your edited copy and a copy of the old content are kept and named.

## GUI 창 (`hdir-gui`)

같은 화면을 터미널 대신 네이티브 창에 그리는 `hdir-gui`입니다. Windows의 zip과 `get.ps1`에는 함께 들어 있고, macOS에는 따로 설치하는 Homebrew formula가 있습니다. apt·dnf 패키지와 소스 설치 스크립트(`scripts/install.*`)에는 들어 있지 않으며, 소스에서는 `gui` 기능을 켜야 빌드됩니다. 창 제목에 현재 버전(`hdir v<버전>`)이 표시되고, Windows에서는 창·작업 표시줄·`hdir-gui.exe` 파일에, Linux X11에서는 창에 hdir 아이콘이 보입니다. macOS의 [`hdir.app`](#macos-앱-hdirapp)에는 아이콘이 들어 있습니다(Wayland는 아직). 글자는 GPU 없이 CPU로 그려서 창이 쓰는 메모리가 작습니다.

Homebrew (macOS 전용, v0.1.10부터; v0.1.61부터 macOS 15 이상의 Apple 실리콘은 미리 만든 것을 받고, 그 밖에는 소스에서 빌드하므로 몇 분 걸립니다):

```sh
brew install hunchulchoi/tap/hdir-gui
```

`hdir-gui` 하나만 설치하며, 터미널용 `hdir` formula와 함께 설치할 수 있습니다. 업데이트는 서로 따로 합니다(`brew upgrade hunchulchoi/tap/hdir-gui`).

저장소에서 바로 실행하려면:

```sh
cargo run --release --features gui --bin hdir-gui [폴더]
```

### macOS 앱 (hdir.app)

Finder나 Dock에서 여는 앱 묶음입니다. Apple 개발자 계정이 없어 배포용 앱(cask, 공증)은 없고, 사용하는 Mac에서 직접 만들어 임시(ad hoc) 서명합니다.

**만들기.** Homebrew의 `hdir-gui` formula는 빌드할 때 `hdir.app`을 자기 폴더 안에 만듭니다(0.1.12부터). `/Applications`나 `~/Applications`에는 아무것도 쓰지 않습니다. 저장소에서 직접 만들려면:

```sh
cargo build --release --features gui --bin hdir-gui
scripts/build-app.sh target/release/hdir-gui dist   # dist/hdir.app (있던 dist/hdir.app은 바꿈)
```

**링크(권장).** 버전이 올라가도 그대로인 `opt` 경로를 링크합니다. `brew upgrade` 뒤에 다시 할 일이 없습니다.

```sh
mkdir -p ~/Applications
ln -sf "$(brew --prefix hdir-gui)/hdir.app" ~/Applications/
```

전에 복사해 둔 `~/Applications/hdir.app` 폴더가 있으면 `ln`이 실패하니 먼저 지우세요(`rm -rf ~/Applications/hdir.app`).

**복사.** 링크 대신 복사해도 됩니다. 단, 복사본은 `brew upgrade`로 **바뀌지 않으니** 업데이트할 때마다 다시 복사하세요. hdir의 **업데이트**는 이런 앱에는 릴리스 페이지 대신 `brew upgrade` 뒤 다시 복사하거나 `scripts/build-app.sh`로 다시 만드는 방법을 알려 줍니다.

```sh
rm -rf ~/Applications/hdir.app
cp -R "$(brew --prefix hdir-gui)/hdir.app" ~/Applications/
```

**처음 열 때.** 이 Mac에서 직접 만든 앱이라 그대로 열릴 것으로 예상합니다(아직 확인하지 않았습니다). 다른 Mac에서 쓰려면 그 Mac에서 만드세요. 데스크탑·문서·다운로드 폴더를 처음 읽을 때 macOS가 허용 여부를 물을 수 있고, 임시 서명은 빌드마다 달라지므로 업데이트 뒤에 다시 물을 수 있습니다.

**Finder·Dock에서 열었을 때.** 이때 macOS는 `/` 폴더, 짧은 `PATH`(`/usr/bin:/bin:/usr/sbin:/sbin`), 셸 환경 없이 앱을 시작합니다. hdir는 이렇게 맞춥니다.

- 홈 폴더에서 시작합니다(`restore` 설정으로 마지막 위치가 있으면 그곳으로 돌아갑니다).
- 로그인 대화형 셸(`$SHELL -i -l`, `SHELL`이 없으면 계정의 셸, 그것도 없으면 `/bin/zsh`)을 한 번 실행해 읽습니다(창을 열기 전, 3초 제한). 읽는 것은 `PATH`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`(절대 경로만), 모든 `HDIR_*` 변수이고, 앱에 이미 있는 변수는 바꾸지 않습니다. `PATH`에는 `/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin`이 있는데 빠졌으면 더합니다. 읽지 못하면 이 목록만 더합니다. 셸 설정(`.zprofile`·`.zshrc` 등)이 3초 안에 끝나지 않으면 `PATH`를 포함해 아무 값도 가져오지 못하고 이 목록만 더하므로, 시작이 그만큼 늦고 설정 폴더 위치도 기본값이 됩니다. 셸 설정이 느리면 창이 뜨는 것이 최대 3초 늦어질 수 있고, 3초 안에 끝나지 않으면 읽지 못한 것으로 봅니다. 다른 환경 변수는 가져오지 않습니다.
- `LANG`이 없으면 macOS의 첫 번째 선호 언어로 정합니다(한국어면 `ko_KR.UTF-8`, 그 밖에는 `en_US.UTF-8`). `language` 설정이 있으면 그것이 우선합니다.
- 시작하지 못하거나 오류로 끝나면 알림 창으로 알립니다.

**지우기.** 링크나 복사본을 지우면 됩니다(`rm -rf ~/Applications/hdir.app`, 끝에 `/`를 붙이지 마세요). 프로그램까지 지우려면 `brew uninstall hdir-gui`를 실행합니다. 설정(`~/.config/hdir`)은 남습니다.

### 창의 동작

세 운영체제에 모두 해당합니다. 다른 점은 그 자리에 적었습니다.

- 글꼴은 `hdir-gui` 안에 들어 있습니다(0.1.42부터): Nerd Fonts의 D2Coding(`D2KodingLigature Nerd Font Mono`) Regular와 Bold. 설치하지 않아도 어느 OS에서나 한글과 파일 아이콘이 같은 모양으로 나옵니다. 아이콘을 끄려면 `config.toml`에 `icons = "none"`을 넣으세요. 다른 글꼴은 `HDIR_GUI_FONT=글꼴 파일 경로`로 고릅니다. 그 글꼴이 칸 크기를 정하고, 거기에 없는 글자만 들어 있는 글꼴에서 가져옵니다. 파일이 없거나 글꼴이 아니거나, 중간에 잘렸거나(표가 파일 밖을 가리킴), 가장 작은 크기에서 칸 너비가 0이 되면 표준 오류에 알리고 들어 있는 글꼴을 씁니다. 들어 있는 글꼴에는 한글 전체와 가나, 그리고 한자 약 7,700자가 있습니다. 중국어 간체처럼 거기에 없는 글자는 컴퓨터에 설치된 글꼴에서 가져옵니다(그런 글자가 처음 나올 때 읽음). Windows는 `Microsoft YaHei`·`SimSun`, macOS는 `Hiragino Sans GB`·`STHeiti`·`Arial Unicode`, Linux는 `Noto Sans CJK`·`Droid Sans Fallback`·`WenQuanYi`입니다. 찾는 곳은 Windows의 사용자·시스템 글꼴 폴더, macOS의 `~/Library/Fonts`·`/Library/Fonts`·`/System/Library/Fonts`, Linux의 `~/.local/share/fonts`(`XDG_DATA_HOME`)·`~/.fonts`·`/usr/local/share/fonts`·`/usr/share/fonts`입니다(macOS·Linux는 하위 폴더 4단계까지, 링크된 하위 폴더는 따라가지 않음). 파일 이름의 영문 대소문자는 가리지 않습니다. 이런 글꼴이 깨졌거나 중국어 글자가 없으면 표준 오류에 알리고 다음 후보를 쓰며, 후보가 모두 안 되면 그 글자는 빈 상자로 보입니다. 글꼴이 특정 글자를 그리다 실패하면 창은 계속 동작하고 그 글자만 빈 상자로 보입니다. 하위 폴더를 찾다가 한 곳에서 5,000개 한도에 걸리면 표준 오류에 알립니다.
- 색은 DOS 16색(VGA) 팔레트로 그립니다.
- 닫았다가 다시 열면 마지막 위치(두 패널의 폴더, 커서, 활성 패널)로 돌아갑니다. 터미널 `hdir`는 기본 설정에서는 돌아가지 않습니다. `restore` 설정과 규칙은 위 설정 설명을 보세요. 창의 크기(최대화 포함)와 글자 크기도 같은 설정을 따라 돌아갑니다. 화면이 전보다 작으면 들어가는 만큼만 엽니다. 창의 위치는 저장하지 않습니다.
- 글자 크기는 Cmd와 `+`(또는 `=`)·`-`(Linux와 Windows는 Ctrl)로 바꾸고 `0`으로 되돌립니다(10~48, 기본 20). 창의 크기는 그대로이고 보이는 칸 수가 바뀝니다. 40×10칸이 들어가지 않으면 키우지 않고 알립니다. `[keys.bind]`에서 Ctrl과 이 키들을 다른 일에 정해 두었으면 그것이 먼저입니다.
- 붙여넣기는 Cmd+V(Linux와 Windows는 Ctrl+Shift+V나 Shift+Insert)입니다. 글을 적는 곳 어디서나 됩니다: 이름, 명령줄, 거르기와 찾기, 커밋 메시지, 서버·크론·`.env` 양식, 플러그인 양식, 패널 셸. 한 줄짜리 칸에서는 줄바꿈과 탭이 빈칸이 되므로 붙여넣은 글이 확인이나 저장을 누르지 않습니다. 보이지 않는 문자(폭 없는 빈칸, 글의 방향을 바꾸는 문자)는 뺍니다. 한 줄 칸에는 4,000자, 거르기와 찾기에는 255자, `.env` 값에는 16,000자까지이고, 넘으면 넣지 않고 상태 줄에 알립니다. 파일 목록처럼 글을 적지 않는 곳에서는 아무 일도 하지 않습니다.
- 글자는 한 글자씩 칸에 맞춰 그립니다(합자 없음). 글꼴이 알리는 너비와 상관없이 한글·전각은 두 칸, 나머지는 한 칸 상자에 글자 본래 크기로 그리고, 상자보다 클 때만 줄입니다. 글꼴에 없는 글자는 빈 상자로 보입니다. 상자 그리기 선(─│┌┐└┘├┤┬┴┼, ═║╔╗╚╝╠╣╦╩╬)과 블록(█▀▄▌▐░▒▓ 등)은 글꼴 대신 직접 그려서 칸 사이에 틈이 없습니다. 굵게는 굵은 글꼴이 있으면 그것을, 없으면 덧그려서 굵게 하고, 기울임은 글꼴과 상관없이 비스듬히 기울여 그립니다.
- 창 닫기 버튼(Alt+F4)도 F10처럼 종료 여부를 묻고(`confirm_quit = false`면 바로 닫힘), 묻는 동안 한 번 더 닫으면 종료합니다. 작업 중이면 몇 번을 닫아도 닫히지 않고 "작업 중 종료" 창이 열립니다. 입력 중이던 대화상자나 명령줄은 그 창을 닫으면 그대로 돌아옵니다. 작업이 없을 때 다른 대화상자나 명령줄이 열려 있으면 그것을 지우지 않고 상태줄로 알리며, 키를 누르지 않고 닫기를 한 번 더 하면 종료합니다. 화면을 그릴 수 없는 상태(창에 그림을 못 보내는 오류)에서는 묻지 않고 바로 닫습니다. 이때 끊기는 작업이 있으면 그 내용을 콘솔(표준 오류)에 출력하고, 대기 중인 작업은 실행하지 않고 버립니다.
- macOS의 Cmd+Q와 앱 메뉴의 Quit은 창 닫기 버튼과 같습니다(묻는 것도 같고, 최소화한 창은 되살려서 묻습니다). Dock의 종료와 로그아웃은 묻지 않고 끝냅니다. 즐겨찾기·마지막 위치·cwd 파일은 똑같이 저장하며 cwd 파일까지 먼저 씁니다. 실행 중인 파일 작업은 취소되고 대기 중인 작업은 버려지며, 작업 정리와 업로드는 합쳐서 10초까지만 기다립니다.
- macOS의 `hdir-gui` 창에서는 왼쪽 Option이 Alt이고(왼쪽 Option+J는 Alt+J), 오른쪽 Option은 자판의 기호와 악센트를 입력합니다(예: 독일어 자판의 `@ [ ] { } ~`, 데드 키). 오른쪽 Option과 화살표·F키는 그 키만 누른 것과 같습니다(예: 오른쪽 Option+F8은 F8이라 삭제 확인이 뜹니다). 데드 키는 다음 글자를 칠 때까지 화면에 보이지 않습니다. 두 Option을 함께 누르면 Alt입니다. Cmd 조합은 글자로 입력되지 않습니다.
- 편집기(F4), 명령줄(`:`), 확장자 연결 프로그램(`background = true` 제외)은 [창 안에서](#창에서-프로그램-쓰기) 돕니다. 셸은 [패널에서](#패널에서-셸-쓰기) 쓸 수 있습니다.
- 패널, 메뉴, 확인창의 단추를 [마우스로](#마우스-쓰기) 누를 수 있습니다.
- 아직 안 되는 것: OSC 52 클립보드 복사(상태줄에 안내하고 취소합니다).
- 창과 함께 콘솔 창도 하나 열립니다(Windows). 콘솔 창을 닫으면 hdir도 끝납니다. [다시 시작](#hdir-다시-시작)한 뒤에는 콘솔 창이 없습니다.
- 배율이 다른 모니터로 창을 옮기면 글자 크기도 그 배율에 맞춰 바뀝니다.
- SSH 서버에는 먼저 묻지 않고(`BatchMode=yes`, ssh-agent나 암호 없는 키) 접속해 보고, ssh가 물어볼 것이 있으면 창 안의 작업 상자에서 다시 접속해 비밀번호 등을 받습니다. 연결을 함께 쓰지 못하는 곳(Windows의 ssh, 소켓을 만들 수 없는 경우)에서는 명령마다 다시 물어야 하므로 **키 인증만** 되고, 거절되면 ssh가 말한 이유를 보여 줍니다. 호스트 키가 바뀐 서버에는 접속하지 않습니다.
- 창에 그림을 보내지 못하면(softbuffer가 오류로 알려 주는 경우: 창 크기를 바꾸는 중이거나 화면이 사라질 때) 다시 보내 보고, 계속 실패하면 오류로 끝납니다. 그림이 없는 동안은 키 입력을 받지 않습니다. Windows에서는 softbuffer가 화면 복사 실패를 알리지 않아 그런 실패는 감지하지 못하고, softbuffer가 버퍼를 만들지 못하면 패닉이 되는데, 이것만 오류로 바꿔 보고한 뒤 즐겨찾기·업로드·cwd 파일 정리를 하고 끝납니다. 그림을 그리는 쪽(글자 그림 캐시, 그림 버퍼)의 메모리 부족은 잡히지 않고 프로그램이 바로 중단됩니다.
- 창 크기는 40x10 칸보다 작게 줄일 수 없습니다.
- `HDIR_GUI_DEBUG=1`이면 첫 화면의 글자를 stderr에 찍습니다.

### 마우스 쓰기

`hdir-gui`와 터미널의 `hdir`에서 같습니다([터미널에서 다른 점](#터미널에서-마우스-쓰기)). 누르는 것은 언제나 어떤 키와 같으므로, 마우스가 없어도 못 하는 일은 없습니다.

- **목록**: 누르면 그 패널로 가고 커서가 그 줄에 놓입니다. 두 번 누르면 Enter와 같습니다(폴더로 들어가기, 파일 열기). Cmd(Linux와 Windows는 Ctrl)를 누른 채 누르면 고르거나 고르기를 풉니다. 오른쪽 단추는 [파일 메뉴](#파일-메뉴)를 엽니다. 고른 줄 위에서 누르면 고른 것 모두의 메뉴이고, 다른 줄 위에서 누르면 그 줄 하나의 메뉴입니다. 휠은 포인터가 있는 목록을 한 칸에 세 줄씩 움직입니다.
- **기능키 줄**: 누르면 그 F키입니다. Shift·Ctrl·Alt를 누른 채 누르면 그 조합입니다.
- **메뉴**(`\` 메뉴, F9 메뉴, 즐겨찾기 등): 항목을 누르면 실행합니다.
- **확인창과 실패 창**: 단추나 맨 아래 줄의 `Enter: Yes`, `N/Esc: No`, `Enter/Esc: 닫기`를 누릅니다. 영구 삭제 같은 빨간 확인창도 단추로 답하지만, 키로 답할 때 기다리는 시간과 대상 확인은 똑같이 거칩니다.
- 방금 뜬 창과 메뉴는 0.5초 동안 눌리지 않습니다. 다른 것을 누르려던 순간에 뜬 창에 답하지 않게 하려는 것입니다. 창 밖을 눌러도 창은 닫히지 않습니다(파일 메뉴만 닫힙니다).
- macOS에서 뒤에 있던 창을 앞으로 가져오는 누름은 그 일만 합니다.
- **도구 창**(Docker, 서비스, 패키지, 모니터, Git 등)과 이동·검색 창: 줄을 누르면 커서가 가고, 두 번 누르면 Enter입니다. 폴더 비교와 정리 화면에서는 두 번 눌러도 커서만 갑니다(거기서 Enter는 복사와 삭제입니다). 글자를 입력하는 동안에는 줄이 눌리지 않습니다.
- **뷰어, 도움말, 비교, 속성**: 휠로 넘깁니다. 도움말의 주제와 탭은 누르면 고릅니다. 도움말 위 테두리의 `[F2 README]`·`[F3 웹]`을 누르면 내장 마크다운 뷰어나 브라우저로 README를 엽니다.
- **옆 패널의 로그·도구 창·셸**: 누르면 키가 그리로 가고, 파일 목록이나 기능키 줄을 누르면 돌아옵니다. 휠은 키를 옮기지 않고 포인터가 있는 쪽을 움직입니다.
- **셸과 작업 상자**: 휠로 지난 출력을 봅니다. 글자를 입력하면 맨 아래로 돌아옵니다. `less`나 `vim`처럼 화면 전체를 쓰는 프로그램에는 휠이 화살표로 갑니다. 누르는 것은 프로그램에 전하지 않습니다.
- **글자 고르고 복사하기**: 왼쪽 단추를 누른 채 끌면 글자가 골라지고(반대 색), Cmd+C(Linux와 Windows는 Ctrl+Shift+C나 Ctrl+Insert)로 복사합니다. 끌기를 시작한 자리(한 패널, 셸, 뷰어 등) 안에서만 골라지므로 옆 패널의 글이 섞이지 않습니다. 셸에서 너비 때문에 나뉜 줄은 한 줄로 복사됩니다. 누르거나 키를 치거나 그 자리의 글이 바뀌면 풀립니다. 화면에 보이는 것만 고를 수 있습니다.
- 아직 안 되는 것: 패널에서 패널로 파일 끌어 옮기기. 다른 프로그램과 주고받는 것은 [파일 끌어다 놓기](#파일-끌어다-놓기)에 있습니다.

#### 터미널에서 마우스 쓰기

기본으로 켜져 있습니다. `\ z s`나 명령 팔레트(동작 `toggle_mouse`)로 이번 실행에서만 끄고 켜고, 늘 끄려면 `config.toml`에 `mouse = false`를 적으세요.

- **글자 고르고 복사하기**: 끌어서 고르고 단추를 놓으면 바로 복사됩니다(터미널의 복사 키는 hdir에 오지 않으므로). 두 칸 이상 끌어야 고르기가 시작됩니다. 복사하는 방법은 `clipboard` 설정을 따릅니다.
- **터미널의 글자 고르기**: iTerm2는 Option, macOS의 터미널은 Fn, Windows Terminal·WezTerm·kitty·Ghostty·GNOME 터미널 등은 Shift를 누른 채 끕니다.
- **iTerm2**: Settings > Profiles > Terminal의 "Enable mouse reporting"이 켜져 있어야 합니다(기본으로 켜져 있음). Ctrl+누름과 오른쪽 단추(두 손가락 누름)는 iTerm2가 자기 메뉴를 여는 데 씁니다. hdir에서 쓰려면 Settings > Pointer에서 "^-Click reported to apps, does not open menu"와 오른쪽 단추의 같은 항목을 켜세요. 켜지 않아도 고르기는 Space, 파일 메뉴는 `|`로 합니다.
- **휠**: 한 칸에 세 줄입니다. 돌린 만큼 여러 번 알려 주는 iTerm2, macOS의 터미널, kitty, Ghostty에서는 터미널이 알려 준 만큼 움직입니다.
- 편집기나 셸처럼 hdir이 화면을 넘겨준 프로그램이 도는 동안과 끝난 뒤에는 마우스를 터미널에 돌려줍니다. tmux 안에서도, SSH로 접속한 서버의 hdir에서도 됩니다. hdir이 `kill -9`처럼 치울 틈 없이 끝나 터미널을 누를 때마다 글자가 찍히면 `reset`을 치세요.
- **Windows**: 오른쪽 단추로 붙여넣기와 옛 콘솔 창의 끌어서 고르기(빠른 편집)는 마우스가 켜져 있는 동안 hdir의 것이 됩니다. 콘솔의 것을 쓰려면 끄세요.

The mouse works the same in `hdir-gui` and in the terminal's `hdir` ([what differs in a terminal](#mouse-in-a-terminal)). A press is always the same as some key.

- **Lists**: a click goes to that panel and puts the cursor on the row; a double click is Enter. A click with Cmd (Ctrl on Linux and Windows) held selects the entry or takes the mark off. The right button opens the [file menu](#파일-메뉴): on a selected row that of all selected entries, on another row that of this one alone. The wheel moves the list under the pointer, three rows a notch.
- **Key bar**: a slot is its F key, together with Shift, Ctrl or Alt if held.
- **Menus** (the `\` menu, F9, favorites and so on): a click on an entry runs it.
- **Questions and the failure box**: click a button, or `Enter: Yes`, `N/Esc: No`, `Enter/Esc: close` on the last line. A red question, such as for a permanent delete, can be answered this way too, after the same wait and the same check of what is deleted as with the keys.
- A window or menu that has just come up cannot be clicked for half a second, so that a click meant for what was there before does not answer it. A click outside a window does not close it (only the file menu closes).
- On macOS the click that brings the window to the front does nothing else.
- **Tool windows** (Docker, services, packages, the monitor, Git and so on) and the jump and search windows: a click puts the cursor on the row, a double click is Enter. In the folder compare and the cleanup view a double click only moves the cursor (Enter copies or deletes there). While something is being typed the rows cannot be clicked.
- **Viewer, help, compare, properties**: the wheel turns the text. In the help a press picks a topic or the other tab. Clicking `[F2 README]` or `[F3 Web]` on the help box's top border opens the README in the built-in viewer or browser.
- **A log, a tool window or the shell in the other panel's place**: a click brings the keys there, a click on the files or on the key bar takes them back. The wheel moves what is under the pointer and leaves the keys where they are.
- **The shell and the box for programs**: the wheel shows earlier output, and typing goes back to the end. A program that has the whole screen, such as `less` or `vim`, gets the wheel as arrow keys. Clicks are not passed on to programs.
- **Selecting and copying text**: drag with the left button (the text is shown in reverse), then Cmd+C (on Linux and Windows Ctrl+Shift+C or Ctrl+Insert). The selection stays within the place it began in, such as one panel, the shell or the viewer, so the text of the panel beside it is not mixed in. A line of the shell that was too long for its width is copied as one line. A click, a key or new text there ends the selection. Only what is on the screen can be selected.
- Not yet: dragging files from panel to panel. For other programs see [Drag and drop](#drag-and-drop).

#### Mouse in a terminal

It is on by default. `\ z s` or the command palette (action `toggle_mouse`) turns it off and on for this run; `mouse = false` in `config.toml` keeps it off.

- **Selecting and copying text**: drag, and it is copied as the button is let go (a terminal's own copy key does not reach hdir). The selection begins once the pointer is two cells away. How it is copied follows the `clipboard` setting.
- **Selecting as the terminal does**: drag with Option held in iTerm2, Fn in the Terminal of macOS, Shift in Windows Terminal, WezTerm, kitty, Ghostty, GNOME Terminal and most others.
- **iTerm2**: "Enable mouse reporting" in Settings > Profiles > Terminal has to be on (it is by default). iTerm2 opens its own menu for Ctrl+click and for the right button (a tap with two fingers). To have them in hdir, turn on "^-Click reported to apps, does not open menu" and the same for the right button in Settings > Pointer. Without that Space selects and `|` opens the file menu.
- **The wheel**: three rows a notch. iTerm2, the Terminal of macOS, kitty and Ghostty tell of a turn several times, by how far it is: there the list moves as often as they do.
- A program that hdir hands the screen to, such as an editor or a shell, finds the mouse as it was, and so does the terminal after hdir. It works inside tmux, and in an hdir on a server over SSH. If hdir ended without a chance to clean up (`kill -9`) and every click types something, run `reset`.
- **Windows**: pasting with the right button, and selecting by a drag in the old console window (quick edit), are hdir's while the mouse is on. Turn it off to have those of the console.

### 파일 끌어다 놓기

**넣기 (터미널 `hdir`).** 탐색기·Finder 등에서 터미널에 파일을 끌어다 놓으면 터미널이 경로를 붙여넣습니다. 파일 패널에 있을 때 붙여넣은 글이 **모두 있는 파일·폴더의 절대 경로**이면, 활성 패널의 폴더로 **복사(c) / 이동(m) / 취소(n, Esc)** 를 묻습니다(미리 골라져 있는 것은 복사, 붙여넣기와 함께 들어온 키나 창이 뜨자마자 누른 키는 답으로 치지 않습니다). 이미 그 폴더에 있는 항목이나 폴더를 자신 안으로 넣는 것은 거절합니다. 복사·이동은 F5·F6과 같은 작업 줄과 겹침 규칙을 따릅니다. 그 밖의 붙여넣기는 전처럼 키로 읽습니다. 따옴표, 역슬래시로 뗀 공백, `file://` 주소를 읽습니다. **Windows의 터미널용 `hdir`** 에서도 됩니다. 콘솔은 붙여넣기를 키로만 알려 주므로, 한꺼번에 들어온 키가 `C:\`나 `\\서버`로 시작하면(따옴표가 있어도) 다 올 때까지 0.2초쯤 기다렸다가 경로인지 봅니다. 옛 콘솔 창은 여러 파일을 놓아도 첫 파일의 경로만 넣어 줍니다.

**넣기 (`hdir-gui`).** 창에 파일을 끌어다 놓으면 같은 것을 묻습니다. 놓은 자리와 상관없이 활성 패널의 폴더가 대상입니다. Linux Wayland에서는 창이 끌어다 놓기를 받지 못합니다(X11은 됨).

**끌어내기 (`hdir-gui`, Windows만).** 로컬 패널의 파일 줄에서 왼쪽 단추를 누른 채 창 밖으로 끌면 다른 프로그램에 놓을 수 있습니다. **복사만 됩니다**(다른 프로그램이 원본을 옮기거나 지울 수 없습니다). 네트워크 드라이브·공유 폴더의 파일은 끌어낼 수 없습니다. Space로 선택한 줄을 잡으면 선택한 것 전부, 아니면 잡은 줄 하나입니다. `..`은 끌 수 없습니다. 끄는 중에 Esc나 오른쪽 단추를 누르면 그만둡니다. macOS와 Linux에서는 아직 안 됩니다.

원격(SSH) 패널, 압축 파일 안, 휴지통 보기, 찾기 결과 목록에는 끌어다 놓을 수 없고, 거기서 끌어낼 수도 없습니다.

### Drag and drop

**In, terminal `hdir`.** Dropping files from Explorer, Finder or a file manager onto the terminal pastes their paths. On a file panel, a paste that is **nothing but absolute paths of existing files and folders** asks whether to **copy (c), move (m) or cancel (n, Esc)** them into the active panel's folder (Copy is preselected, and keys that come with the paste or right after the question opens answer nothing). Items already in that folder, or a folder dropped into itself, are refused. It uses the job queue and conflict rules of F5 and F6. Any other paste is read as keys, as before. Quotes, backslash-escaped spaces and `file://` addresses are understood. It works in the **terminal `hdir` on Windows** too. The console only reports a paste as keys, so keys that arrive all at once and begin with `C:\` or `\\server` (quoted or not) are held back for about 0.2 seconds, until no more come, to see whether they are paths. The old console window passes on only the first of several files.

**In, `hdir-gui`.** Dropping files onto the window asks the same. The target is the active panel's folder wherever they are dropped. Under Linux Wayland the window gets no drops (X11 does).

**Out, `hdir-gui` on Windows only.** Drag a file row of a local panel out of the window with the left button to drop it on another program. **It is always a copy**: the other program cannot move the originals away. Files on a network drive or share cannot be dragged out. A row selected with Space takes the whole selection, another row only itself; `..` is never taken. Esc or the right button gives up. Not yet on macOS and Linux.

Remote (SSH) panels, archives, the trash view and find-results lists take no drops and give no drags.

### 창에서 프로그램 쓰기

`hdir-gui`에는 터미널이 없으므로, 터미널이 필요한 프로그램은 창 전체를 쓰는 작업 상자에서 돕니다. 터미널의 `hdir`는 전처럼 화면을 프로그램에 내주었다가 되찾습니다.

- **무엇이**: SSH 로그인(비밀번호, 키 암호, 처음 접속하는 서버의 호스트 키 확인), 편집기(F4, 서버 파일과 Git 커밋 글도), 명령줄(`:`)의 명령, 모니터·서비스 창이 실행하는 명령, 확장자 연결(`[[assoc]]`)로 실행하는 프로그램(`background = true`는 빼고), 서명하는 Git 커밋, 비밀번호 등을 묻는 fetch·pull·push·clone, 패키지 변경, hdir 업데이트, 서버의 셸(`\` `!`)입니다.
- **키**: 상자가 열려 있는 동안 모든 키가 프로그램으로 갑니다. `\`와 F10, Esc도 그렇습니다. 창이 쓰는 것은 붙여넣기(macOS Cmd+V, Linux와 Windows Ctrl+Shift+V나 Shift+Insert), 글자를 골랐을 때의 복사(Cmd+C, Ctrl+Shift+C), 글자 크기 키뿐입니다. 상자가 그려지기 전에 누른 키와 그때부터 누르고 있던 키는 버립니다.
- **맨 아래 줄**은 실행 중인 것의 이름을 보여 줍니다. 편집기는 끝나면 바로 돌아오고, 명령은 종료 코드를 보여 주고 아무 키나 기다립니다. 기다리는 동안 `↑` `↓` `PgUp` `PgDn` `Home` `End`로 지나간 출력을 볼 수 있습니다.
- **창 닫기 버튼**(macOS는 Cmd+Q도)은 프로그램만 끝낼지 묻습니다. "취소"가 골라져 있고, hdir는 끝나지 않습니다. 묻는 동안 한 번 더 닫으면 프로그램을 끝냅니다. 끝낸 프로그램에서 저장하지 않은 것은 사라집니다. 패키지를 바꾸는 중에 끝내면 설치가 반쯤 된 채 남을 수 있으니, 먼저 `Ctrl+C`를 누르세요.
- 상자가 열려 있는 동안에도 파일 작업은 계속되고, 그 질문은 상자가 닫힌 뒤에 보입니다. 패키지 변경과 업데이트는 도는 작업이 없을 때만 시작하고, 그동안에는 새 작업도 시작하지 않습니다. 프로그램은 한 번에 하나만 실행합니다.
- 명령이 뒤에 남긴 프로그램(`x &`)은 상자가 닫혀도 계속 돕니다. 단추로 끝낼 때는 함께 끝납니다.
- 프로그램은 마우스를 쓸 수 없습니다.

In `hdir-gui` a program that needs a terminal runs in a box over the whole window: an SSH login that asks (for a password, a key's passphrase, or whether an unknown host is the right one), the editor (F4, also for a file on a server and for the text of a Git commit), a command of the command line (`:`), a command of the monitor and service windows, an association (`[[assoc]]`) without `background = true`, a Git commit that is signed, a fetch, pull, push or clone that asks for something, a change of packages, the update of hdir, and a shell on a server (`\` `!`). In a terminal `hdir` gives the screen away and takes it back, as before.

- Every key goes to the program, also `\`, F10 and Esc. The window keeps only its paste keys (Cmd+V; on Linux and Windows Ctrl+Shift+V or Shift+Insert), the copy key while text is selected (Cmd+C, Ctrl+Shift+C) and the keys for the size of the letters. A key pressed before the box is drawn, or held since then, is dropped.
- The last row names what runs. An editor comes back at once when it ends; a command shows its exit code and waits for a key, and `↑` `↓` `PgUp` `PgDn` `Home` `End` look back through its output meanwhile.
- The window's close button (on macOS also Cmd+Q) asks whether to end the program; "Cancel" is chosen and hdir goes on. Closing once more while it asks ends the program. What it had not saved is lost, and a change of packages may be left half done: try `Ctrl+C` first.
- File jobs go on behind the box, and their questions are shown once it has closed. A change of packages or an update starts only while no job runs, and none starts beside it. One program runs at a time.
- What a command leaves in the background (`x &`) goes on after the box has closed; ending it with the button ends that too.
- Programs cannot use the mouse.

## 개발

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
# 실제 ssh 왕복 (키 인증이 되는 서버)
HDIR_SSH_HOST=user@host cargo test --test ssh_real -- --ignored
# 같은 테스트를 일회용 OpenSSH 컨테이너로 (Docker 필요)
scripts/ssh-docker-test.sh
# GUI 창(hdir-gui)까지
cargo clippy --all-targets --features gui -- -D warnings && cargo test --features gui
```

- [구현 계획](docs/plan.md) · [초기 구상](docs/mvp계획.md) · [개발 룰](CLAUDE.md) · [인수인계](docs/HANDOFF.md)

## 개인정보

hdir은 **사용자의 정보를 모으지 않습니다.** 사용 통계, 오류 보고, 광고 식별자를 비롯해 어떤 추적도 하지 않고, 파일 이름·경로·폴더 내용·키 입력·명령·서버 주소를 어디에도 보내지 않습니다. 계정도 가입도 없습니다. 실패 기록(`log/failures.jsonl`), 작업 저널(`log/journal.jsonl`)과 설정·즐겨찾기·최근 폴더는 모두 이 컴퓨터의 설정 폴더에만 있습니다. 작업 저널에는 hdir에서 한 모든 파일 작업의 경로가 들어 있으므로, 설정 폴더를 dotfiles 저장소나 동기화 폴더에 두었다면 [실패 기록](#실패-기록)처럼 `log/`는 빼 두세요.

hdir이 스스로 인터넷에 묻는 일은 아래의 새 버전 확인과 플러그인 저장소뿐이고, 둘 다 시스템의 `curl`로 https만 씁니다(User-Agent는 `hdir`). 식별자·버전·시스템 정보는 보내지 않습니다.

- **새 버전 확인**: 버전 번호 한 줄(`hunchulchoi.github.io/hdir/latest.txt`, winget·Homebrew로 설치했으면 그 패키지 목록)과, 새 버전이 있을 때 바뀐 점(`hunchulchoi.github.io/hdir/changes.txt`)을 읽기만 합니다. `[update] check = false`로 끕니다.
- **플러그인 저장소**: 플러그인 창을 열 때와 하루 한 번 서명된 목록을 읽습니다. `[plugins] check_updates = false`로 끕니다.
- **물어본 뒤에만**: 패키지 창의 brew 취약점 확인(설치한 formula의 이름과 버전이 OSV.dev로 감)과 npm의 새 버전 확인(설치한 패키지 이름이 npm 저장소로 감)은 무엇이 어디로 가는지 보여 주고 `y`를 눌러야 보냅니다. 업데이트도 물어본 뒤에만 하며, 그때 패키지 관리자나(Windows의 zip이면) hdir이 새 버전을 받습니다.
- **키를 눌렀을 때만**: 시스템 모니터 개요의 OS 업데이트 확인(`u`)은 macOS에서는 `softwareupdate`가 Apple에, Windows에서는 Windows Update가 Microsoft(또는 관리자가 정한 업데이트 서버)에 묻습니다. 무엇을 보내는지는 그 운영체제가 정합니다. 오프라인 모드에서는 하지 않습니다.
- **오프라인 모드**(`offline_mode = true`)에서는 이것들을 하나도 하지 않습니다. [오프라인 모드](#오프라인-모드-폐쇄망)를 보세요.

SSH 서버, git의 fetch·pull·push·clone, 네트워크 드라이브, Docker, 패키지 관리자처럼 사용자가 고른 곳에 연결하는 일은 그 도구와 그 곳의 설정대로 나갑니다.

**Privacy.** hdir **collects nothing about you**: no usage statistics, crash reports, advertising ids or tracking of any kind, and no file names, paths, folder contents, keys, commands or server addresses are sent anywhere. There is no account. The failure log, the journal, the settings, favorites and recent folders stay in the config folder of this computer. The journal holds the paths of every file operation done in hdir, so leave `log/` out of a dotfiles repository or a sync folder, as for the failure log. hdir itself only asks the internet for a new version (one line, and what is new in it when there is one; `[update] check = false` turns it off) and for the signed plugin list (when the plugin window opens and once a day; `[plugins] check_updates = false`), with the system's `curl`, https only, User-Agent `hdir`, and no id, version or system information. The brew audit (OSV.dev) and the npm check of new versions show what goes where and send only after `y`. An update is fetched only after you agree, by the package manager or, for the Windows zip, by hdir. The OS update check of the system monitor's overview asks Apple (`softwareupdate`, macOS) or Microsoft (Windows Update, or the update server the administrator set), only when you press `u`; what is sent is up to that system; never in the offline mode. In the offline mode (`offline_mode = true`) none of this happens. Connections you make yourself (SSH servers, git fetch/pull/push, network drives, Docker, package managers) go out as those tools and places are set up.

## 감사의 말

hdir은 많은 사람이 공들여 만들고 나눠 준 오픈소스 위에 서 있습니다. 아래 모든 프로젝트와 만든 분들께 **깊은 존경과 감사**를 전합니다. 각 프로젝트는 저마다의 라이선스를 따릅니다.

**바탕이 된 것**: 최정한님의 [Mdir](https://ko.wikipedia.org/wiki/Mdir)이 hdir의 시작입니다. Norton Commander와 Total Commander의 두 패널 방식, [lazydocker](https://github.com/jesseduffield/lazydocker)·[lazygit](https://github.com/jesseduffield/lazygit)의 창 구성, [fx](https://github.com/antonmedv/fx)·[jless](https://github.com/PaulJuliusMartinez/jless)의 접었다 펴는 보기, [fzf](https://github.com/junegunn/fzf)의 퍼지 찾기에서 많이 배웠습니다.

**hdir에 들어 있는 Rust 라이브러리** (`Cargo.toml`이 직접 쓰는 것. 이들이 쓰는 라이브러리까지 전부는 [`Cargo.lock`](Cargo.lock)에 있습니다)

| 라이브러리 | 쓰는 곳 | 라이선스 |
|---|---|---|
| [Ratatui](https://github.com/ratatui/ratatui) | 화면 전체 | MIT |
| [crossterm](https://github.com/crossterm-rs/crossterm) | 터미널 입력·출력 | MIT |
| [serde](https://github.com/serde-rs/serde), [serde_json](https://github.com/serde-rs/json) | 설정·자료 읽고 쓰기 | MIT OR Apache-2.0 |
| [toml, toml_edit](https://github.com/toml-rs/toml) | `config.toml` 읽기와 주석을 지키며 고치기 | MIT OR Apache-2.0 |
| [saphyr-parser](https://github.com/saphyr-rs/saphyr) | YAML 보기 | MIT OR Apache-2.0 |
| [pulldown-cmark](https://github.com/raphlinus/pulldown-cmark) | 마크다운 보기 | MIT |
| [anyhow](https://github.com/dtolnay/anyhow) | 오류 전달 | MIT OR Apache-2.0 |
| [dirs](https://codeberg.org/dirs/dirs-rs) | 설정·캐시 폴더 위치 | MIT OR Apache-2.0 |
| [tempfile](https://github.com/Stebalien/tempfile) | 임시 파일·폴더 | MIT OR Apache-2.0 |
| [trash](https://github.com/ArturKovacs/trash) | 휴지통 | MIT |
| [notify](https://github.com/notify-rs/notify) | 폴더 감시 (macOS·Linux) | CC0-1.0 |
| [ignore](https://github.com/BurntSushi/ripgrep/tree/master/crates/ignore) | `.gitignore`를 따르는 훑기 | Unlicense OR MIT |
| [nucleo-matcher](https://github.com/helix-editor/nucleo) | 퍼지 찾기 | MPL-2.0 |
| [regex](https://github.com/rust-lang/regex) | 정규식 | MIT OR Apache-2.0 |
| [similar](https://github.com/mitsuhiko/similar) | 파일 비교 | Apache-2.0 |
| [tailspin](https://github.com/bensadeh/tailspin) | 로그 색 | MIT |
| [unicode-width](https://github.com/unicode-rs/unicode-width), [unicode-segmentation](https://github.com/unicode-rs/unicode-segmentation), [unicode-normalization](https://github.com/unicode-rs/unicode-normalization) | 한글·이모지 너비, 글자 나누기, NFC | MIT OR Apache-2.0 (unicode-normalization은 Unicode-3.0도) |
| [zip](https://github.com/zip-rs/zip2) | zip 압축 파일 | MIT |
| [tar](https://github.com/composefs/tar-rs) | tar 압축 파일 | MIT OR Apache-2.0 |
| [flate2](https://github.com/rust-lang/flate2-rs) | gzip·deflate | MIT OR Apache-2.0 |
| [sevenz-rust2](https://github.com/hasenbanck/sevenz-rust) | 7z 압축 파일 | Apache-2.0 |
| [unegg](https://github.com/alkegi/unegg) | 알집 egg 압축 파일 | MIT |
| [image](https://github.com/image-rs/image) | 그림 미리보기 | MIT OR Apache-2.0 |
| [sysinfo](https://github.com/GuillaumeGomez/sysinfo) | 시스템 모니터 | MIT |
| [portable-pty](https://github.com/wezterm/wezterm) | 패널 셸·창 안 작업 상자 | MIT |
| [vt100](https://github.com/doy/vt100-rust) | 패널 셸 화면 해석 | MIT |
| [minisign-verify](https://github.com/jedisct1/rust-minisign-verify) | 플러그인 목록 서명 확인 | MIT |
| [libc](https://github.com/rust-lang/libc) | Unix 시스템 호출 | MIT OR Apache-2.0 |
| [windows-rs](https://github.com/microsoft/windows-rs) (`windows`, `windows-core`, `windows-sys`) | Windows API | MIT OR Apache-2.0 |
| [winit](https://github.com/rust-windowing/winit) | `hdir-gui` 창 | Apache-2.0 |
| [softbuffer](https://github.com/rust-windowing/softbuffer) | `hdir-gui` 그리기 | MIT OR Apache-2.0 |
| [ab_glyph](https://github.com/alexheretic/ab-glyph), [ttf-parser](https://github.com/harfbuzz/ttf-parser) | `hdir-gui` 글꼴 | Apache-2.0 / MIT OR Apache-2.0 |
| [objc2](https://github.com/madsmtm/objc2) (`objc2`, `objc2-app-kit`, `objc2-foundation`) | `hdir-gui`의 macOS 메뉴·한글 입력 | MIT |

**글꼴과 테마**

- [D2Coding](https://github.com/naver/d2codingfont)(NAVER)과 [Nerd Fonts](https://github.com/ryanoasis/nerd-fonts): `hdir-gui`의 글꼴과 파일 아이콘, SIL Open Font License 1.1 ([assets/fonts/README.md](assets/fonts/README.md))
- [Dracula](https://github.com/dracula/dracula-theme), [Night Owl](https://github.com/sdras/night-owl-vscode-theme), [Nord](https://github.com/nordtheme/nord), [Tokyo Night](https://github.com/enkia/tokyo-night-vscode-theme), [Gruvbox](https://github.com/morhetz/gruvbox): 내장 테마, MIT ([themes/THIRD_PARTY_LICENSES.md](themes/THIRD_PARTY_LICENSES.md)). 사용자 테마는 [windowsterminalthemes.dev](https://windowsterminalthemes.dev)의 형식을 그대로 읽습니다.

**함께 쓰는 프로그램** (hdir에 들어 있지 않고, 설치되어 있으면 hdir이 실행합니다): [Git](https://git-scm.com), [OpenSSH](https://www.openssh.com), [rsync](https://rsync.samba.org), [curl](https://curl.se), [lazygit](https://github.com/jesseduffield/lazygit), [lazydocker](https://github.com/jesseduffield/lazydocker), [ripgrep](https://github.com/BurntSushi/ripgrep), [fd](https://github.com/sharkdp/fd), [zoxide](https://github.com/ajeetdsouza/zoxide), [Docker](https://www.docker.com), [Homebrew](https://brew.sh) 등.

그리고 Rust 언어와 그 생태계를 만들고 지켜 온 모든 분께 감사드립니다.

**Thanks.** hdir stands on open source that many people built with care and gave away. To every project and person below goes our **deep respect and gratitude**; each project keeps its own license. hdir began with Mdir by 최정한 (Choi Jeong-han), and learned much from Norton Commander, Total Commander, lazydocker, lazygit, fx, jless and fzf. The Rust libraries it holds are those in the table above (all of them, with what they use, are in [`Cargo.lock`](Cargo.lock)); the `hdir-gui` font is D2Coding (NAVER) patched by Nerd Fonts (SIL OFL 1.1); the built-in themes come from Dracula, Night Owl, Nord, Tokyo Night and Gruvbox (MIT); and the programs it runs when they are installed include Git, OpenSSH, rsync, curl, lazygit, lazydocker, ripgrep, fd, zoxide, Docker and Homebrew. Thanks too to everyone who made and keeps the Rust language and its ecosystem.

## 라이선스

[MIT](LICENSE)

`hdir-gui`에 들어 있는 글꼴 D2Coding(NAVER)은 [SIL Open Font License 1.1](assets/fonts/OFL.txt)입니다. 출처와 버전은 [assets/fonts/README.md](assets/fonts/README.md)에 있습니다.
