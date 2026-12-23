# 예약 작업 창 (cron, HDIR-326)

서비스 창(`services*.rs`, `app/services_glue.rs`)과 같은 모양의 창이다. 이 컴퓨터(macOS, Linux)와 ssh 패널의 서버에서 사용자의 crontab을 보고 고친다. Windows는 안내 문구만 보인다.

v1에서 하지 않는 것: launchd, Windows 작업 스케줄러, 지금 실행, 시스템 파일 편집, 다른 사용자의 crontab.

1단계는 설계와 순수 함수, 2단계는 이 컴퓨터의 창(`cron_run.rs`, `cron_view.rs`, `app/cron_glue.rs`)이다. 서버의 crontab 쓰기는 다음 PR이다.

## 1. 화면

```
┌ 예약 작업 · 이 컴퓨터 · 3개 ───────────────────────────────────────┐
│ 상태 일정              다음 실행          명령                      │
│  켬  평일 09:30        12-24(수) 09:30    /usr/local/bin/report     │
│  끔  매일 02:00        -                  backup.sh --full          │
│  켬  부팅할 때         -                  start-agent               │
│ ── 시스템 (읽기 전용) ──                                            │
│  root  매시 17분       12-23(화) 18:17    cd / && run-parts ...     │
│ ── systemd 타이머 (읽기 전용) ──                                    │
│        logrotate.timer 12-24 00:00        logrotate.service         │
├────────────────────────────────────────────────────────────────────┤
│ # 야간 백업                                                         │
│ 30 2 * * *  ·  표준 입력 있음                                       │
└────────────────────────────────────────────────────────────────────┘
```

- 열은 상태, 일정(말), 다음 실행, 명령 순이다. 좁으면 다음 실행부터 숨기고 명령은 잘라서 `…`를 붙인다.
- 패널 하나 모드(HDIR-323, 기본 80칸 미만)에서는 창이 전체 화면이다.
- 쓰는 중에 창을 닫아도 쓰기는 끝까지 가고, 결과(성공, 경고, 실패)는 작업 이름과 함께 상태 줄에 나온다. 실패는 실패 상자에도 담긴다.
- 아래 두 줄은 선택한 항목의 바로 위 주석, 원래 일정 표기, 전체 명령이다. 항목 줄은 명령을 적힌 그대로 보이고 표준 입력이 있다고만 알린다. 폼은 명령 아래에 셸에 가는 부분과 표준 입력을 나눠 보인다(`percent_split`). 명령에 `\\`가 있으면 해석하지 않고 나뉘는 자리만 적힌 그대로 보인다.
- `%` 처리 실측(Ubuntu 24.04 cron, Rocky 9 cronie): 나뉘는 자리와 표준 입력의 줄은 같고, 표준 입력 끝에 줄바꿈이 하나 붙는다. `a\\%b`의 셸 부분은 Ubuntu가 `a\`, Rocky가 `a\\`이다. macOS는 재지 않았다. 저장은 항상 원래 바이트로 하며 이 해석을 거치지 않는다.
- UTF-8이 아닌 명령은 폼에서 읽기 전용이고 그 이유를 보인다. 일정만 고치면 명령의 바이트는 그대로이며, 켜기/끄기와 삭제도 바이트를 지킨다.
- 다음 실행은 그 cron이 도는 컴퓨터의 시각이다. 원격은 "서버 시각"을 제목에 밝힌다.
- `CRON_TZ`가 걸린 항목은 다음 실행 대신 `CRON_TZ=...`를 보인다. Debian cron과 macOS cron은 이 값을 무시하고 cronie만 적용하므로, 틀린 시각을 보이지 않는다.
- 시스템 항목은 `/etc/crontab`, `/etc/cron.d/*`, `systemctl list-timers`(시스템, 사용자)다. 읽지 못한 원본은 그 자리에 이유 한 줄을 보인다. 그 실패는 사용자 crontab 편집을 막지 않는다.

## 2. 키

글자 키와 리더 메뉴로 모든 동작이 된다. F 키는 같은 동작의 다른 길이다.

| 글자 | F | 동작 |
|---|---|---|
| `a` | F7 | 추가 |
| `e`, Enter | F4 | 편집 |
| `t`, Space | F2 | 켜기/끄기 |
| `d` | F8 | 삭제 (확인, 기본 선택은 취소) |
| `r` | F5 | 다시 읽기 |
| `f` | F3 | 전체 화면 |
| `x`, Esc | F10 | 닫기 |

- 리더 메뉴는 새 `Context::Cron`과 `[keys.leader_cron]`이다. 서비스 메뉴처럼 `kk`/`fk`로 위 글자와 F 번호를 넣는다. `A::View`는 전체 화면, `A::Quit`은 닫기다.
- 창 열기: 패널 메뉴의 도구 그룹 `x`에서 비어 있는 글자는 `a e g h q z`다. **`x e`(예약)** 를 제안한다. 새 `Action::Cron`(설정 이름 `cron`)을 만들고 팔레트에도 넣는다.
- 알 수 없는 줄은 v1 순수 함수에서는 목록에 없다(질문 8).
- 읽기 전용 행에서 `e t d`는 "읽기 전용" 안내만 한다.

## 3. 추가/편집 폼

```
┌ 예약 작업 추가 ──────────────────────────┐
│ 일정  [30 9 * * 1-5              ]        │
│        평일 09:30                         │
│        다음: 12-24 09:30, 12-25 09:30, ... │
│ 명령  [                          ]        │
│ 주석  [                          ]        │
│        [ 저장 ]   [ 취소 ]                │
└──────────────────────────────────────────┘
```

- 키를 누를 때마다 `Schedule::parse` → `describe()` + `next_runs(now, 3, ...)`. 틀리면 `ScheduleError::message()`를 그 자리에 보인다. 저장은 막는다.
- 안내: `%`는 `\%`로 써야 글자 `%`가 된다. 입력에 `%`가 있으면 결과를 미리 보인다.
- 편집은 그 작업 줄만 바꾼다. 주석 칸은 추가할 때만 쓴다(질문 3).
- 명령을 바꾸지 않고 저장하면 원래 바이트를 그대로 둔다(UTF-8이 아닌 명령 포함). 폼은 손대지 않은 명령을 문자열로 다시 만들지 않는다.

## 4. 끈 작업 표시

```
#hdir-off# 0 9 * * 1-5 report
```

- 줄 맨 앞에 정확히 `#hdir-off# `(공백까지)가 있고, 나머지가 작업 줄로 읽힐 때만 "끔"이다. 그 밖의 `#` 줄은 모두 사용자 주석이다. 주석 처리된 cron 줄처럼 보여도 작업으로 보이지 않는다.
- 끄기는 표시를 앞에 붙이고, 켜기는 표시만 뗀다. 두 번 바꾸면 바이트가 같다.
- cron에게는 그냥 주석이다.

## 5. 파일 모델 (`src/cron.rs`)

- 줄마다 원래 바이트와 줄 끝(`\n`, `\r\n`, 없음)을 그대로 가진다. `to_bytes()`는 읽은 것과 같고, 고친 줄은 자기 줄 끝을 지킨다. CR로 끝나는 줄이 있는 crontab은 쓰지 않는다(아래 "쓰지 않는 crontab").
- 줄 종류: Job, Disabled, Env, Comment, Blank, Unknown. 알 수 없는 줄(`~` 일정 등)은 보이지 않고 건드리지도 않는다.
- 바뀌는 곳은 대상 줄뿐이다. 예외 두 가지:
  - 추가할 때 마지막 줄에 줄바꿈이 없으면 붙인다.
  - 설치할 때(`install_bytes`) 마지막 줄바꿈이 없으면 `\n`을 붙인다. 세 배포판 모두 없어도 받지만, 뒤에 더한 줄이 마지막 줄에 붙지 않게 한다.
- 삭제는 작업 줄과, 바로 위의 이름 주석 한 줄(주석 처리한 작업·설정과 열 머리말이 아닌 것)을 함께 지운다. 남기면 다음 작업의 이름이 되기 때문이다. 확인 창에 그 줄을 보인다.
- "바로 위 주석"은 바로 윗줄 하나다(끈 작업 줄 제외).
- 추가·편집으로 만든 줄이 같은 작업으로 다시 읽히지 않으면 거절한다. 예: `@daily =x`는 cron에게 환경 설정이다.
- 명령은 로그에 남기지 않는다. `Debug` 출력에도 없고, 상태 줄과 실패 상자는 `job_label`(일정만)로 부른다. 주석에도 URL이나 비밀번호가 있을 수 있다. 목록에는 주석을 보인다.

## 6. 일정 (`src/cron_schedule.rs`)

- 다섯 필드, 범위, `*/n`, `a-b/n`, 목록, 월/요일 이름(대소문자 무관), 0과 7은 일요일.
- `@reboot @yearly @annually @monthly @weekly @daily @midnight @hourly`. `@reboot`은 다음 실행이 없다.
- `5/10`, `~`, 거꾸로 된 범위는 거절한다. cron이 받아들이더라도 그 줄은 Unknown으로 보존된다.
- 일과 요일: 어느 한쪽이 **`*`로 시작하면** 둘 다 맞아야 하고(AND), 둘 다 아니면 하나만 맞아도 된다(OR). vixie와 cronie의 `DOM_STAR`/`DOW_STAR` 방식이다. 그래서 `*/2`도 "별"이다.
- DST (`Dst` 인자):
  - `CatchUp` (cronie, Debian): 분과 시가 `*`로 시작하지 않는 작업은, 사라진 시간대의 실행을 전환 직후에 한 번 하고, 반복되는 시간대에는 첫 번째만 실행한다. 별로 시작하는 작업은 시계를 따른다(건너뛰고, 두 번).
  - `Clock` (macOS): 항상 시계를 따른다. `com.vix.cron.plist`가 `-s` 없이 `cron`을 띄운다.
- 시간대는 함수(`ts -> LocalTime`)로 받는다. 이 컴퓨터는 `clock::local`이다. 새 의존성은 없다.

## 7. 읽기, 쓰기 (`src/cron_sys.rs`)

### 읽기 판정

| 결과 | 조건 |
|---|---|
| Content | 종료 0이고 출력이 상한보다 작다 |
| Empty | 종료 1, 표준 출력 없음, stderr가 **한 줄** `[crontab: ]no crontab for <이름>` |
| Failed | 그 밖의 전부 (127, 255, 시간 초과, 신호, 경고가 섞인 것 포함) |

컨테이너에서 확인한 것(Ubuntu 24.04 cron 3.0pl1-184, Debian 12 3.0pl1-162, Rocky 9 cronie 1.5.7):

- 빈 crontab: 세 곳 모두 종료 1, 표준 출력 없음, stderr `no crontab for U` 한 줄(접두어 없음).
- Rocky에서 `/var/spool/cron`이 없으면 첫 `crontab -l`의 stderr가 세 줄이다. 규칙을 넓히지 않고, **읽기 실패면 한 번 더 읽어** 다시 판정한다(읽기, 쓰기 전, 확인 모두).
- `cron.deny` 거절: 종료 1, `You (U) are not allowed to use this program (crontab)`와 `See crontab(1) for more information`.
- 문법 거절: 종료 1, `"-":1: bad command` + `errors in crontab file, can't install.`(Debian 계열), `"-":1: bad minute` + `Invalid crontab file, can't install.`(cronie). 옛 crontab은 그대로다.
- 종료 0이어도 `Warning: ...`가 올 수 있다. 성공으로 보고 경고를 보인다.
- **`crontab -`에 빈 입력을 주면 종료 0으로 crontab이 비워진다.** 마지막 작업을 삭제할 때(`allow_empty`)가 아니면 빈 내용(공백만 포함)은 설치하지 않는다.
- `1~5`, `5-1`, `@reboot`, `mon-fri`, `jan,FEB`는 모두 받고, `-5`는 Debian 계열만 받는다. hdir가 뜻을 모르는 것은 Unknown(읽기 전용 행)이고, 폼에서는 "미리 볼 수 없음"이라고 한다.
- `/etc/cron.d`: Debian/Ubuntu는 글자, 숫자, `_`, `-`로만 된 이름을 읽는다. cronie는 점이 든 이름(`a.bak`, `a.swp`, `a.cfsaved`, `x.dpkg-old`)과 `a,v`도 읽고, `.hidden`, `#x`, `tilde~`, `.rpmsave`, `.rpmorig`, `.rpmnew`는 건너뛴다.

macOS의 문구(`crontab: no crontab for U`)는 `strings /usr/bin/crontab`의 형식 문자열로만 확인했다.

### 쓰기 순서

1. 창이 읽어 둔 `loaded`를 가진다. Failed면 편집 동작 자체를 막는다.
2. 고친 줄을 반영해 새 내용을 만든다(`install_bytes`).
3. 쓰기 직전에 `crontab -l`을 다시 읽고 `check_unchanged`. 다르거나 읽기 실패면 거절하고 다시 읽게 한다.
4. 백업: 이 컴퓨터의 `<cache>/hdir/cron-backup/`(폴더 0700, 파일 0600, `create_new`, `config::make_cache_dir`)에 `backup_name()`으로 저장한다. 원격 crontab의 백업도 **이 컴퓨터**에 둔다. 내용이 Empty면 백업하지 않는다. 백업에 실패하면 쓰지 않는다. 수정 시각으로 최근 20개만 남기고, 방금 만든 것은 지우지 않는다.
5. 백업을 디스크에 쓴(fsync) 뒤 한 번 더 읽어 백업한 내용과 같은지 보고, 곧바로 설치: `crontab -`에 표준 입력으로 넣는다. 종료 코드가 0이 아니면 `install_error`(아는 진단 줄만 보임).
6. 다시 읽어 `verify`. 다르면 "설치 후 내용이 다름, 백업: 경로"를 알린다. 되돌리기는 자동으로 하지 않는다.

- 전부 작업 스레드에서 하고, 동시에 하나만 한다.
- 마지막으로 읽은 것과 설치 사이에 다른 곳에서 바꾸면 덮어쓴다. `crontab`에는 잠금이 없고, hdir끼리는 백업 폴더의 `.lock-<uid>`에 `flock`을 걸고 쓰기 전체를 한다(사용자마다 하나: `sudo`로 만든 root 파일이 사용자의 쓰기를 막지 않게). 남이 잡고 있으면 쓰기 스레드에서 10초까지 기다리고, 그래도 안 풀리면 쓰지 않고 알린다. 홈부터 백업 폴더까지(홈 밖이면 가장 가까운 존재 폴더) 실행 사용자(euid)의 것이 아닌 것이 있으면(`sudo hdir`) 백업과 잠금은 실행 사용자 자신의 홈(`getpwuid_r`) 아래 `.cache/hdir/cron-backup`에 둔다. `crontab -e`는 이 잠금을 보지 않는다. 그 틈에 바뀐 내용은 백업에도 없다.
- 서버와 지원하지 않는 곳에서는 `write()` 자체가 거절한다.
- macOS에서 개인정보 보호 창이 뜨면 `crontab`이 기다릴 수 있다. 설치의 시간 제한은 120초다. 시간 초과면 결과를 다시 읽어 판정한다.
- `crontab -l`의 머리말은 Ubuntu와 Debian에서 설치한 그대로 돌아온다.

### 쓰지 않는 crontab

- 실측: Debian 12(3.0pl1-162)와 Ubuntu 24.04(3.0pl1-184ubuntu2)의 `crontab -l`은 CR 바이트를 글자 `\r`, 백스페이스를 `\b`로 내놓는다. Ubuntu 22.04와 Rocky 9는 그대로다. 나머지 바이트는 모두 그대로였다.
- 어떤 줄이 CR이나 글자 `\r`로 끝나면 전체를 읽기 전용으로 한다. 줄 가운데의 `\r`은 흔해서 막지 않는다. 그래서 Debian 12·Ubuntu 24.04에서는 줄 가운데의 CR과 백스페이스가 `crontab -l`에서 글자 `\r`, `\b`로 돌아오고, hdir가 무엇이든 저장하면 그 글자로 저장된다.
- `\b`는 막지 않는다. 글자로 쓴 것(정규식)이 흔하고, 줄 끝의 백스페이스는 사실상 없다.
- NUL: Ubuntu는 설치하지만 NUL 뒤의 작업을 실행하지 않고, Rocky는 설치를 거절한다. 읽은 내용에 NUL이 있으면 쓰지 않는다.

### 실패 경우

| 상황 | 처리 |
|---|---|
| `crontab` 없음 | 창에 안내 |
| `cron.allow`/PAM 거절 | 이유를 보이고 편집 막음 |
| "Operation not permitted" | 그대로 알리고, macOS면 전체 디스크 접근을 안내 |
| 출력이 상한에서 잘림 | 읽기 실패 (잘린 것을 다시 쓰지 않음) |
| 문법 거절 | 진단 줄을 보이고 crontab은 그대로 |
| 연결 끊김 | 읽기 실패, 설치 중이었다면 "결과 확인 못 함" |

## 8. 원격

- 읽기: `services::remote_script(&list_args(), Mode::Capped(cap))`를 `monitor_remote::run_bounded`로 보낸다(`LC_ALL=C`, `command -v`, `sh_quote`, `login_safe`가 그대로 적용).
- 설치: 스크립트는 `crontab -`뿐이고 **내용은 표준 입력**으로 보낸다. 내용을 명령에 넣으면 서버의 `ps`에 비밀이 보이고 `login_safe` 예산(100 KiB)도 넘는다.
- 표준 입력이 있는 exec은 `RemoteSession`에 없다. `remote::exec_argv`와 `session::run_through_files(argv, Some(백업과 같은 0600 임시 파일), ...)`로 `session.rs`를 고치지 않고 할 수 있다. 다만 `Cmd` 가짜를 거치지 않으므로, 전송부를 trait(`Transport::install(bytes)`)로 두고 시험은 가짜로 한다.
- **설치는 `run_action`/`Mode::Follow`(`until_stdin_closes`)로 보내면 안 된다.** 그 틀은 프로그램을 셸의 배경 작업으로 띄우고 감시 루프가 원래 stdin을 읽는다. `crontab -`가 내용을 못 받거나 일부만 받아 **빈 crontab이 설치될 수 있다.** 서비스의 동작 실행을 본뜨지 말고 `Mode::Plain`(또는 `Capped`)로 만든다. 이때 시간 초과는 로컬 `ssh`만 죽이고 서버의 `crontab`은 멈추지 못하므로, 다시 읽어 결과를 판정한다.
- 읽기와 설치 모두 pty를 쓰지 않는다(`exec_argv`). pty는 LF를 CRLF로 바꾸고 stderr를 섞어 바이트 비교와 판정이 깨진다.
- 시간대: 서버의 시각이 필요하다. 읽을 때 `date +%z`를 같이 받아 고정 오프셋으로 계산하는 것이 v1 제안이다(질문 1).
- 서버의 DST 방식은 `uname`(이미 있는 `RemoteOs`)으로 고른다: Linux는 `CatchUp`, BSD(macOS)는 `Clock`.

## 9. 서비스 모듈에서 가져올 것

| 새 모듈 (2단계) | 본뜰 것 |
|---|---|
| `cron_run.rs` | `services_run.rs`: `Transport`, `Unavailable`(시험이 진짜 `crontab`을 못 띄우게), `fake`, 작업 스레드와 `CloseGuard`. 주기 갱신은 하지 않는다 |
| `cron_view.rs` | `services_view.rs`: 창, 선택, 확인 창, 필터 |
| `app/cron_glue.rs` | `app/services_glue.rs`: 열기/닫기, 포커스, 전체 화면, `HDIR_NO_CRON` |

`services_run`의 `run_action`(`Mode::Follow`)은 설치에 쓰지 않는다(§8).

그대로 쓰는 것: `services::remote_script`, `docker_run::run_capped`, `docker::{Notes, clip}`, `services::MISSING_CODE`.

## 10. 정한 것

1. 원격 시간대는 `date +%z`의 고정 오프셋이고 "서버 시각(UTC+09:00)"을 밝힌다.
2. 원격 crontab 쓰기(stdin exec)는 HDIR-325 merge 뒤의 PR에서 한다. 지금은 읽기 전용이다.
3. 삭제하면 이름 주석 한 줄도 함께 지우고, 확인 창에 그 줄을 보인다.
4. 주석은 추가할 때만 쓴다.
5. 백업은 이 컴퓨터에만, 0600.
6. 여는 키는 `\ x e`.
7. DST 규칙은 모든 Linux에 같다.
8. 읽을 수 없는 줄은 읽기 전용 행으로 보인다.
9. `cron.d` 이름은 §7의 OS 규칙을 따른다.
10. Debian 기본 머리 주석(`# m h dom mon dow command`)은 작업의 주석으로 보지 않는다. 상태 줄의 이름은 일정만이다.
