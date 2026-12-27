# hdir 핸드오프

작성: 2026-12-18 · 기준 커밋: `main` 00644ce (PR #60 merge) + 이 문서가 든 PR

Mdir 스타일 듀얼 패널 TUI 파일 관리자 (Rust + Ratatui). 원 구상 `docs/mvp계획.md`, 전체 설계 `docs/plan.md`, 개발 룰 `CLAUDE.md`.

## 1. 한눈에 보는 상태

- Plane 이슈 136개 중 Done 130, 진행 1(HDIR-131), Backlog 5 (4절). 남은 것 중 High는 없다.
- M1~M9의 처음 계획한 기능은 끝났고, 이후 M10 Windows(PR #25~#28), M11 한국어·영어(PR #29), 클래식 화면(#31), 즐겨찾기·최근 경로(#33), 디렉터리 트리(#34), Markdown 뷰어(#35)가 더해졌다.
- 원격 전송은 tar 스트림. ACL·확장 속성은 옮길 수 있으면 옮기고, 못 옮기면 복사는 경고·이동은 원본 유지(PR #30, #39~#43, #48, #51).
- 열린 PR: #57 (HDIR-131, Windows 세션이 작업). 릴리스·태그·CI(GitHub Actions) 없음: 게이트는 손으로 돌린다.
- 테스트 (lib): macOS 1233, Linux 1234, Windows 886 통과. Windows 서버는 코어가 1개라 확장자 연결 테스트까지 4~6분 걸린다. 실제 ssh 6(`#[ignore]`) 통과. 그 밖에 셸 통합, pwsh, i18n, README 예시, 휴지통 테스트가 `tests/`에 있다.
- 최소 Rust 1.95 (`rust-version`). 모니터 패널의 sysinfo 0.40이 1.95를 요구함(HDIR-187). 그 전에는 1.88(1.87은 의존성이 거부함).

## 2. 새 서버 준비

| 항목 | 내용 |
|---|---|
| 리포 | `git@github.com:hunchulchoi/hdir.git` (공개). 이전 머신은 SSH 키 미등록이라 HTTPS + `gh auth setup-git` 사용 |
| Rust | 1.95+ (stable). 2026-12-17 기준 Mac 1.100.1, Linux 서버 1.99, Windows 서버 1.96.1. 버전을 고정하지 않아 새 clippy 경고로 게이트가 깨질 수 있음 |
| `.env` (리포 루트, git 무시) | `PLANE_PROJECT=2574e50f-48e1-473e-9f73-4823cd87aee0` — 새 서버에 직접 만들 것 |
| Plane CLI | `plane` (`~/.local/bin/plane`), 설정 `~/.config/plane` 에 `PLANE_BASE_URL=https://plane.devfor.link`, `PLANE_WORKSPACE=zodiac`, API 키. 봇 계정(codex bot)으로 동작. Python 3을 쓰므로 `unknown url type: https`가 나오면 그 Python의 `ssl`(Homebrew `openssl@3`)을 확인 |
| GitHub CLI | `gh auth login` (repo scope) |
| SSH | `choi@stage.devfor.link` (Linux 테스트 + 원격 패널 실서버), `choi@amd5500u-book` (Windows 테스트, 기본 셸 PowerShell 5.1), `win11.dgst` (Windows 예비). 새 서버의 공개키를 세 곳에 등록해야 함 |
| 선택 | `zsh`, `bash` (셸 통합 테스트), `fish` (미설치 시 건너뜀) |

확인 명령:
```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
scripts/plane.sh status | head
ssh -o BatchMode=yes choi@stage.devfor.link true && ssh -o BatchMode=yes choi@amd5500u-book 'echo ok'
```

## 3. 작업 방식 (CLAUDE.md 요약)

1. **TDD**: 실패하는 테스트 먼저 → 실패 확인 → 최소 구현 → 정리. 커밋 전 `fmt --check / clippy -D warnings / test` 게이트.
2. **브랜치**: 모듈 단위 `m<N>-<slug>` → 체크포인트 커밋(`Refs: HDIR-NN`, Co-Authored-By 라인) → PR → 리뷰 → squash merge. `main` 직접 커밋 금지.
3. **Plane**: 착수 `progress`, 체크포인트마다 코멘트(`[checkpoint] <sha> ...`), merge 후 `[pr] <url>` 코멘트 + `done`.
   ```sh
   scripts/plane.sh state 45 progress
   scripts/plane.sh comment 45 "[checkpoint] abc1234 ... · tests: N"
   scripts/plane.sh state 45 done
   ```
   새 이슈는 `plane issues create` + `plane modules add-issue` (모듈 ID는 `plane modules list -p $PLANE_PROJECT`).
4. **에이전트**: 메인(Opus)은 분해·판단·통합, `hdir-impl`(Sonnet)은 이슈 단위 TDD 구현, `hdir-ops`(Haiku)는 Plane·게이트. 서브에이전트에게는 이슈 ID·완료 조건·관련 파일을 명시.
5. **리뷰 (PR마다)**: 구현에 참여하지 않은 Claude 서브에이전트가 diff를 검토. Critical/High는 수정 후 재리뷰, Medium은 수정 또는 이슈 등록, 반박은 PR에 사유 기록.
6. **3개 플랫폼 게이트 (PR 전 필수)**: CLAUDE.md 6절 명령 그대로. 원격 코드를 바꿨으면 실제 ssh 테스트(6절)도 돌린다.
7. **서버에서 정리할 때 `rm -rf <변수>` 금지**: 만든 파일만 지정해서 지우고 `rmdir`.

## 4. 전송 설계와 남은 작업

### M8 설계 요지
`src/transfer.rs` 모듈 문서 참고. 로컬↔서버·서버↔서버는 tar 스트림(링크는 링크로, 각 서버 자기 ControlMaster), 같은 서버는 `cp -Rp`/rename. 대상 안 비공개 임시 폴더(`.hdir-xfer.*`)로 받고 no-replace 배치, 대상 폴더 안전 검사(`remote::safe_dirs_check` 공용), 자기 안으로 보내기는 dev:inode 체인으로 차단, BSD 원격은 sticky 대상 거부. 이동은 트리 지문이 같을 때만 원본 삭제(원격 원본은 `.hdir-del.*`로 격리 후 재확인). Codex 리뷰 이력은 PR #16, #18 본문.

### Backlog (2026-12-18)
최신 상태는 `scripts/plane.sh status`로 확인.

| 이슈 | 내용 | 상태 |
|---|---|---|
| HDIR-139 | Windows 받기: 쓸 수 없는 이름이 하나라도 있으면 폴더 전체를 받지 않음 (#63 리뷰 Medium) | Backlog |
| HDIR-115 | user.* 스캔의 getfattr 경로 실제 테스트 | 테스트는 브랜치 `m10-getfattr-test`, 서버에 `attr` 설치 필요 |

결정된 것(2026-12-18): #57(HDIR-131) 머지, HDIR-126 취소, HDIR-128은 서버 기본 권한 유지 + 따로 막아 둔 항목이 있으면 안내(#62), HDIR-132는 받기만 `tar` 크레이트로.

## 5. 구조 지도

| 파일 | 역할 |
|---|---|
| `main.rs`, `cli.rs`, `term.rs` | 인자(`--cwd-file`, START_DIR), 이벤트 루프, 터미널 init/restore/suspend (`term::reenter`로 커서 질의 없이 복귀) |
| `app.rs` | 앱의 상태(`struct App`)와 만드는 곳, `PendingAction`·`BgTask`처럼 여러 곳이 쓰는 타입 |
| `app/*_glue.rs` | 주제별 `impl App`. 첫 줄 설명에 맡은 일이 있다. 키는 `input_glue.rs`, 패널 동작은 `action_glue.rs`, 확인 창의 답은 `dialog_glue.rs`, 끝난 작업은 `tick_glue.rs`·`job_end_glue.rs`, 화면은 `draw_glue.rs` |
| `app/tests/` | 앱 전체 테스트. 주제별 파일, 같이 쓰는 도우미는 `mod.rs` |
| `panel.rs`, `loader.rs`, `vfs.rs` | 패널 목록·탐색, 비동기 로딩(패널당 1+1, 최대 4), Local/Ssh Vfs |
| `fs_ops.rs`, `platform.rs`, `job.rs`, `undo.rs` | 안전한 복사·이동(O_EXCL 임시, no-replace rename, 백업), 플랫폼 원시 함수, 워커, undo |
| `trash.rs` | OS 휴지통만 사용 (Linux `trash::os_limited`, macOS Finder) |
| `ui.rs`, `dialog.rs`, `menu.rs`, `screen.rs`, `viewer.rs` | 렌더링, dialog, F9 메뉴, F1 도움말 등 화면, F3 뷰어 |
| `classic.rs`, `clock.rs` | 클래식 화면의 목록 열, 날짜·시각·크기 표기 |
| `places.rs`, `tree.rs`, `markdown.rs` | 즐겨찾기(`favorites.toml`)·최근 경로, 디렉터리 트리, Markdown 렌더링 |
| `i18n.rs` | 화면 문구 한국어·영어 (`tr!`). 새 문구는 두 언어를 함께 넣는다 |
| `config.rs`, `theme.rs`, `keymap.rs` | config.toml(toml_edit 저장), 테마(기본 mdir), 키맵(mdir/vim 프리셋) |
| `preview.rs`, `assoc.rs`, `launcher.rs`, `editor.rs`, `cmdline.rs` | 미리보기, 확장자 연결, 프로세스 실행, $EDITOR, `:` 명령줄 |
| `servers.rs`, `session.rs`, `remote.rs`, `remote_ops.rs`, `transfer.rs` | ssh config·서버 목록, ControlMaster 세션(취소 가능한 실행), 원격 명령·scp argv·파서, 원격 파일 작업, 원격이 낀 F5/F6 |
| `untar.rs` | Windows 받기: tar 스트림을 프로세스 안에서 풀기(이름 그대로, Windows 이름 검사). `session::run_pipe_through_file`이 `[UNTAR, stage]`를 보고 부름 |
| `shell/hdir.{zsh,bash,fish,ps1}` | `h` 함수 (종료 시 cd) |
| `themes/*.toml` | 내장 테마 |
| `tests/` | smoke, shell·shell_pwsh(셸 함수 E2E), linux_trash(XDG 격리 실제 휴지통), windows_trash, i18n_global, ssh_real·ssh_real_nomaster(`HDIR_SSH_HOST`, 또는 `scripts/ssh-docker-test.sh`), readme(README 설정 예시가 경고 없이 읽히는지) |

## 6. 꼭 알아야 할 결정·함정

- **휴지통은 OS 기능만 사용** (사용자 결정). 자체 인덱스·freedesktop 직접 구현 금지. trash crate `restore_all`은 디렉터리 symlink를 복원 못 함(IsADirectory, Linux 실측) → symlink 항목 복원 거부 가드.
- **Windows**: 휴지통·PowerShell 셸 통합·확장자 연결·드라이브·SSH 패널까지 구현됨(HDIR-66~72 완료). ssh 연결 유지가 없어 명령마다 로그인하고, 서버 간 직접 복사는 지원하지 않는다. 제한은 README 참고.
- **Windows의 tar.exe**: 이름을 시스템 코드 페이지로 다룬다. 업로드(묶기)에만 쓰며, 업로드할 이름에 그 코드 페이지에 없는 글자가 있으면 거부한다. 받기(풀기)는 `src/untar.rs`가 `tar` 크레이트로 프로세스 안에서 한다(HDIR-132): 이름을 보낸 그대로 만들고(NFD 유지), `..`·`:`·`\\`·장치 이름·끝 점/공백은 거부.
- **Windows 확장자 연결**: cmd.exe는 배치 파일의 인자를 다시 해석한다. `assoc::PS_GUARD`가 특수 문자가 든 이름에서 안전한 인자만 허용한다. 규칙 스크립트를 고치면 `names_that_would_not_stay_names_are_not_run` 테스트에 사례를 더할 것.
- **Windows 실제 휴지통 테스트**는 `#[ignore]`라 게이트에서 빠진다. `trash.rs`를 바꾸면 Windows에서 `cargo test --test windows_trash -- --ignored`를 돌릴 것(자기가 만든 항목만 지움).
- **scp (OpenSSH 9+ SFTP 모드)**: 원격 경로는 따옴표 없이 raw, 다운로드 원본의 `* ? [ ] \`는 backslash escape. legacy 모드(-O)는 stage 서버에서 실패 → 미검증. `remote::ScpMode`, `scp_mode_from_version`.
- **TUI 복귀**: `Terminal::clear()`는 커서 위치를 질의해 느린 터미널에서 실패 → `term::reenter`가 Terminal을 새로 만듦. 다시 `clear()` 쓰지 말 것.
- **ssh 소켓 경로 길이**: macOS 캐시 경로가 길면 `/tmp/hdir-<uid>/` 사용 (소유자·0700·symlink 아님 검증).
- **ssh_real 테스트**: `HDIR_SSH_HOST=choi@stage.devfor.link cargo test --test ssh_real --test ssh_real_nomaster -- --ignored --test-threads=1`. 서버의 `mktemp -d` 안에서만 작업하고 만든 것만 정리.
- **macOS 서버**: `tar`는 확장 속성을 `._이름`(AppleDouble)으로 싣는다. Mac이 아닌 쪽으로는 빼고 보내고, Mac끼리는 싣되 도착한 개수·크기를 확인한다(`transfer::XattrPlan`). 실제 macOS ssh 서버로는 검증하지 못함: 가짜 서버와 로컬 macOS tar로만 확인.
- **Linux 휴지통 테스트**는 `XDG_DATA_HOME`을 임시 폴더로 바꿔 실제 사용자 휴지통을 건드리지 않음.
- **Plane rate limit**: 429면 30초 대기 (`scripts/plane.sh`가 처리). 웹 모듈 화면이 비어 보이면 강력 새로고침.
- **macOS 휴지통 테스트 잔여물**: 이전 머신 Finder 휴지통에 `hdir-trash-test-<pid>.txt` 1개가 남아 있을 수 있음 (권한 문제로 미삭제).
- `.reviews/`, `.claude/worktrees/`, `.env`는 git 무시.

## 7. 링크

- GitHub: https://github.com/hunchulchoi/hdir (PR #1~#60 merge, #57 제외)
- Plane: https://plane.devfor.link/zodiac/projects/2574e50f-48e1-473e-9f73-4823cd87aee0/ (모듈 M1~M11, 페이지 "hdir MVP 구현 계획")
