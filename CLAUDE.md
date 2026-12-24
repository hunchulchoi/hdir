# hdir 프로젝트 룰

Mdir 스타일 듀얼 패널 TUI 파일 관리자 (Rust + Ratatui). 전체 계획: `docs/plan.md`, 원 구상: `docs/mvp계획.md`. 인수인계: `docs/HANDOFF.md`.

## 1. TDD 필수
- 모든 기능 이슈는 Red → Green → Refactor 순서.
  - Red: 실패하는 테스트를 먼저 작성하고 `cargo test`로 실패를 확인한다.
  - Green: 테스트를 통과시키는 최소 구현.
  - Refactor: 테스트 통과 상태를 유지하며 정리.
- 테스트 없는 프로덕션 코드 커밋 금지. TUI 렌더링 레이아웃은 `ratatui::backend::TestBackend` 버퍼 스냅샷 테스트로 검증.
- 로직은 렌더링/IO와 분리(순수 함수·trait). 외부 명령(ssh/scp/$EDITOR)은 "명령 생성"과 "실행"을 분리하고 생성부를 테스트.
- 파일시스템 테스트는 `tempfile` 임시 디렉터리에서만.
- 커밋 전 게이트 (전부 통과해야 커밋):
  ```sh
  cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
  ```

## 2. 체크포인트 커밋
- 커밋 시점: (a) Green+Refactor 완료된 의미 단위, (b) 이슈 완료, (c) 리뷰 반영 완료. Red 상태 커밋 금지.
- 브랜치: 모듈 단위 `m<N>-<slug>` (예: `m1-core-tui`). `main` 직접 커밋 금지. 모듈 완료 → PR → 리뷰 → merge.
- 메시지: Conventional Commits (`feat:`, `fix:`, `test:`, `refactor:`, `docs:`, `chore:`). 본문에 Plane 이슈 ID (`Refs: HDIR-12`).
- `.env` 등 비밀 파일 커밋 금지. 커밋 전 `git diff --cached --name-only` 확인. 공개 리포임.

## 3. Plane 업데이트
- CLI: `plane` (`set -a; . ./.env; set +a` 후 `$PLANE_PROJECT` 사용).
- State ID:
  | State | ID |
  |---|---|
  | Backlog | `163c484e-7f59-46b6-8f6d-eb2a5cef1814` |
  | Todo | `1dba0214-c797-40d6-8d9a-d406b0ddc4bf` |
  | In Progress | `c602bd20-e8a4-4b05-ab17-39cd1bae36dd` |
  | Done | `6df7a108-aebb-4dca-98ab-6092627cfa20` |
  | Cancelled | `c5df0cd3-c2e2-4889-9ca3-f70cd1a59935` |
- 헬퍼: `scripts/plane.sh state <NN> <todo|progress|done|backlog>`, `scripts/plane.sh comment <NN> "..."`, `scripts/plane.sh status`.
- 이슈 착수 → In Progress. 체크포인트 커밋마다 이슈 코멘트(커밋 SHA·요약·테스트 결과). PR 생성 → PR URL 코멘트. merge → Done.
- 계획 변경·새 작업 발견 → 이슈 추가 후 모듈에 연결, Plane 계획 페이지 갱신.

## 4. 에이전트 협업
| 담당 | 모델 | 역할 |
|---|---|---|
| 메인 세션 | Opus | 이슈 분해, 설계 판단, 서브에이전트 지시, 결과 통합, 리뷰 판정, 커밋·PR |
| `hdir-impl` | Sonnet | 이슈 단위 TDD 구현. 파일이 겹치지 않는 독립 이슈는 `isolation: worktree`로 병렬 |
| `hdir-ops` | Haiku | Plane 상태·코멘트 갱신, 게이트 실행·요약, 문서, 단순 수정 |
- 서브에이전트 지시에는 이슈 ID·완료 조건·관련 파일·TDD 룰을 명시. 결과는 메인이 diff 검토 후 채택.
- 같은 파일 동시 수정 금지.
- 서브에이전트는 커밋·Plane 갱신을 하지 않는다(메인 또는 hdir-ops가 수행).

## 5. 리뷰 (PR마다 필수)
- 구현에 참여하지 않은 Claude 서브에이전트가 `git diff main...HEAD`를 읽기 전용으로 검토 (정확성 / 테스트·TDD / 보안·성능).
- 판정(메인): Critical/High → 수정 후 재리뷰. Medium → 수정 또는 Plane 이슈 등록. 오탐 → PR 코멘트에 사유.
- 리뷰 요약을 PR 본문과 Plane 이슈 코멘트에 기록.

## 6. Linux 테스트
- 로컬은 macOS. Linux 동작(renameat2, non-UTF-8 파일명, FIFO, 대소문자 구분 FS, 원격 `find -printf` 등)은 Linux 컴퓨터에서 검증한다.
- 기본: 맥북의 리눅스 컨테이너 두 대(Ubuntu 24.04, Rocky 9, arm64). 접속 정보는 `.env`의 `TEST_UBUNTU_*`, `TEST_ROCKY_*`에 있다. 일반 사용자 `hdir`의 `~/hdir`에서 아래 stage와 같은 순서로 실행한다(root로 돌리면 권한 테스트가 틀린다).
- x86_64는 GitHub Actions(`.github/workflows/linux.yml`)가 PR·main push마다 `ubuntu-24.04`에서 확인한다. PR의 `linux-x86_64` 체크가 초록이어야 merge.
- 예비: stage 서버. 컨테이너를 쓸 수 없을 때만 쓴다(2026-12-19 유선 랜 끊김이 잦았음). 실제 ssh 테스트의 접속 상대는 계속 stage다.
  - `ssh choi@stage.devfor.link`, 경로 `/home/choi/workspace/project/hdir` (origin = GitHub 리포 clone)
  ```sh
  git push
  ssh choi@stage.devfor.link 'cd /home/choi/workspace/project/hdir && git fetch -q origin && git checkout -q <branch> && git reset -q --hard origin/<branch> && source ~/.cargo/env && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test'
  ```
- 시점: PR 생성 전 필수, `#[cfg(target_os = "linux")]`·플랫폼 분기 코드를 바꾼 체크포인트마다 실행.
- 결과(통과 수, 실패 원문)를 PR 본문과 Plane 이슈 코멘트에 `[linux]` 태그로 기록.
- 서버 작업 디렉터리에서는 테스트만 한다. 서버에서 커밋·push 금지, 리포 밖 파일 수정 금지.

### Windows / PowerShell 테스트
- **기본 게이트: GitHub Actions** (`.github/workflows/windows.yml`). PR·main push마다 `windows-latest`에서 fmt·clippy(stable)·`test --features gui`가 자동으로 돈다(약 5~6분). PR의 `gate` 체크(windows workflow)가 초록이어야 merge.
  - 결과 확인: `gh pr checks <N>`, 실패 로그 `gh run view <run-id> --log-failed`.
  - 러너는 Windows Server·관리자·`%TEMP%`가 8.3 짧은 경로(`RUNNER~1`)다. 경로 비교는 `==` 대신 `platform::same_dir`.
  - 러너에서만 다르게 도는 테스트는 `HDIR_HOSTED_WINDOWS_RUNNER`로 건너뛰고 이슈를 남긴다.
- **실기기 확인: Windows PC** (ssh). `cfg(windows)`·`cfg(unix)` 분기, 휴지통, symlink 권한, PowerShell 셸 통합, Windows Terminal 키 입력, 설치 스크립트처럼 실제 환경이 필요한 변경은 PR 전에 실기기에서도 돌린다.
  - 현재: `ssh choi@amd5500u-book` (Tailscale, 기본 셸 Windows PowerShell 5.1, 6코어), 경로 `C:\Users\choi\workspace\project\hdir`. 전체 테스트 약 5분.
  - PowerShell 7은 MSI판이 있어야 한다. 스토어판은 ssh 세션에서 "액세스가 거부되었습니다"로 실행되지 않아 테스트 42개가 실패한다.
  - 디스크가 작다. 빌드 전에 여유를 보고(5GB 이상), `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`으로 돌린다(target 약 1.2GB).
  - 예비: `ssh win11.dgst` (기본 셸 PowerShell 7, 1 vCPU라 느림), 경로 `C:\Users\Docker\workspace\project\hdir`.
  - 절차 (PowerShell 문법):
  ```sh
  git push
  ssh choi@amd5500u-book '$env:CARGO_INCREMENTAL=0; $env:CARGO_PROFILE_DEV_DEBUG=0; Set-Location C:\Users\choi\workspace\project\hdir; git fetch -q origin; git checkout -q -f --detach origin/<branch>; cargo fmt --check; if ($LASTEXITCODE -eq 0) { cargo clippy --all-targets --features gui -- -D warnings }; if ($LASTEXITCODE -eq 0) { cargo test --features gui }'
  ```
- Windows PC에서 실제 서버에 접속하는 테스트(`--ignored` ssh)는 `ssh -tt <PC> '...'`로 돌린다. 콘솔이 없으면 Windows의 `ssh.exe`가 첫 줄 뒤의 출력을 넘기지 않아 따라가기 테스트가 항상 실패한다(HDIR-276).
- 결과를 PR 본문과 Plane 코멘트에 `[windows]`(CI) / `[windows-pc]`(실기기) 태그로 기록. 실기기에서 커밋·push 금지, 리포 밖 파일 수정 금지.
- 플랫폼 전용 코드는 `#[cfg(unix)]` / `#[cfg(windows)]`로 분리하고, 공통 로직은 플랫폼 독립 순수 함수로 둔다.
- **Windows 지원 범위**: 휴지통 보기, PowerShell 셸 통합, 확장자 연결, 드라이브 이동, SSH 원격 패널까지 지원한다(HDIR-66~72 완료). 무리하지 않는다: 지원하지 못하는 기능(서버 간 직접 복사 등)은 안내 메시지로 막고 README에 적는다. 남은 이슈는 Plane M10 Backlog.

## 7. 코드 원칙
- 반응성 최우선: UI 스레드에서 블로킹 IO(원격 명령, 큰 복사) 금지 → 워커 스레드 + mpsc.
- 외부 명령 인자는 셸 이스케이프 필수. 파일명은 공백·한글·따옴표·개행 포함을 가정.
- 기본 테마는 `mdir` (DOS 16색 팔레트).
