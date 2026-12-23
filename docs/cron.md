# 예약 작업 창 (cron, HDIR-326)

서비스 창(`services*.rs`, `app/services_glue.rs`)과 같은 모양의 창이다. 이 컴퓨터(macOS, Linux)와 ssh 패널의 서버에서 사용자의 crontab을 보고 고친다. Windows는 안내 문구만 보인다.

v1에서 하지 않는 것: launchd, Windows 작업 스케줄러, 지금 실행, 시스템 파일 편집, 다른 사용자의 crontab.

1단계(이 문서)는 설계와 순수 함수만이다. `app.rs`, `ui.rs`, `leader.rs`는 2단계에서 고친다.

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
- 아래 두 줄은 선택한 항목의 바로 위 주석, 원래 일정 표기, 전체 명령이다. `%`가 있으면 셸에 가는 부분과 표준 입력을 나눠 보인다(`percent_split`).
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

- 줄마다 원래 바이트와 줄 끝(`\n`, `\r\n`, 없음)을 그대로 가진다. `to_bytes()`는 읽은 것과 같다.
- 줄 종류: Job, Disabled, Env, Comment, Blank, Unknown. 알 수 없는 줄(`~` 일정 등)은 보이지 않고 건드리지도 않는다.
- 바뀌는 곳은 대상 줄뿐이다. 예외 두 가지:
  - 추가할 때 마지막 줄에 줄바꿈이 없으면 붙인다.
  - 설치할 때(`install_bytes`) 마지막 줄바꿈이 없으면 붙인다. Debian `crontab`은 없으면 거절한다.
- 삭제는 작업 줄 하나만 지운다. 위의 주석은 남는다(질문 2).
- "바로 위 주석"은 바로 윗줄 하나다(끈 작업 줄 제외).
- 추가·편집으로 만든 줄이 같은 작업으로 다시 읽히지 않으면 거절한다. 예: `@daily =x`는 cron에게 환경 설정이다.
- 명령은 로그에 남기지 않는다. `Debug` 출력에도 없고, 상태 줄은 `job_label`(주석, 없으면 일정)로 부른다.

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

근거로 삼은 문구:

| 구현 | 빈 crontab | 거절 |
|---|---|---|
| macOS (cron-52) | `crontab: no crontab for U` | `you (U) are not allowed to use this program` |
| Debian vixie | `no crontab for U` | `You (U) are not allowed to use this program (crontab)` |
| cronie | `no crontab for U` | `You (U) are not allowed to use this program (crontab)` |

macOS 문구는 `strings /usr/bin/crontab`로 형식 문자열(`no crontab for %s`)을 확인했다. `crontab: ` 접두어와 Debian, cronie 문구는 **기억에 의한 것**이라 컨테이너에서 확인해야 한다. 틀려도 결과는 Failed(쓰지 않음)라 안전한 쪽이다.

### 쓰기 순서

1. 창이 읽어 둔 `loaded`를 가진다. Failed면 편집 동작 자체를 막는다.
2. 고친 줄을 반영해 새 내용을 만든다(`install_bytes`).
3. 쓰기 직전에 `crontab -l`을 다시 읽고 `check_unchanged`. 다르거나 읽기 실패면 거절하고 다시 읽게 한다.
4. 백업: 이 컴퓨터의 `<cache>/hdir/cron-backup/`(폴더 0700, 파일 0600, `create_new`, `config::make_cache_dir`)에 `backup_name()`으로 저장한다. 원격 crontab의 백업도 **이 컴퓨터**에 둔다. 내용이 Empty면 백업하지 않는다. 백업에 실패하면 쓰지 않는다. 최근 20개만 남긴다.
5. 설치: `crontab -`에 표준 입력으로 넣는다. 종료 코드가 0이 아니면 `install_error`(아는 진단 줄만 보임).
6. 다시 읽어 `verify`. 다르면 "설치 후 내용이 다름, 백업: 경로"를 알린다. 되돌리기는 자동으로 하지 않는다.

- 전부 작업 스레드에서 하고, 동시에 하나만 한다.
- 3과 5 사이에 다른 곳에서 바꾸면 덮어쓴다. `crontab`에는 잠금이 없어 막을 수 없다. 백업이 남는다.
- macOS에서 개인정보 보호 창이 뜨면 `crontab`이 기다릴 수 있다. 설치의 시간 제한은 120초다. 시간 초과면 결과를 다시 읽어 판정한다.
- Debian `crontab -l`은 자기가 붙인 머리말 세 줄을 떼고 보인다. 사용자가 같은 머리말로 시작하는 내용을 쓰면 `verify`가 다르다고 할 수 있다.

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

## 10. 메인이 정할 것

1. **원격 시간대.** (a) 고정 오프셋 `date +%z`, (b) 서버의 TZif를 받아 해석. 제안: v1은 (a)로 하고 "서버 시각(UTC+09:00)"을 밝힌다. 서버가 DST 지역이면 전환을 넘는 다음 실행이 1시간 틀릴 수 있다. (b)는 `CRON_TZ`도 풀어 주므로 후속 이슈로 둔다.
2. **삭제할 때 위의 주석.** 제안: 남긴다(바이트 보존 원칙). 확인 창에 "주석은 남음"을 적는다.
3. **편집에서 주석 고치기.** 제안: v1은 추가할 때만.
4. **서버의 백업 위치.** 제안: 이 컴퓨터에만 둔다(서버에 파일을 남기지 않음).
5. **여는 키.** 제안: `x e`.
6. **`Dst`의 판별.** 로컬 Linux의 busybox cron 등은 다를 수 있다. 제안: Linux는 모두 `CatchUp`.
7. **표준 입력이 있는 원격 exec (2단계의 가장 큰 결정).** (a) `run_through_files`로 `RemoteSession`을 건너뛴다: `session.rs`를 안 고치지만 `Cmd` 가짜와 세션 생존 판정(255)을 거치지 않는다. (b) `session.rs`에 stdin을 받는 메서드를 더한다. 제안: (b). `session.rs`를 고치는 다른 작업이 끝난 뒤 한다. 급하면 (a)를 `Transport` 뒤에 둔다.
8. **알 수 없는 줄.** cron은 돌리는데 hdir이 못 읽는 줄(cronie `~` 등)은 보이지 않는다. 제안: "읽을 수 없는 줄" 읽기 전용 행으로 보인다.
9. **문구 확인.** cronie(Rocky 9), Debian vixie(Ubuntu 24.04) 컨테이너에서 빈 crontab, `cron.allow` 거절의 stderr와 종료 코드, 줄바꿈 없는 파일 설치, `crontab -l`의 머리말을 확인해야 한다. 제안: 2단계 전에 한다(시험 사용자로).
10. **`cron_d_name`.** Debian 규칙(점이 든 이름 무시)만 구현했다. cronie는 점이 든 이름도 읽는 것으로 기억한다. 제안: Rocky에서 확인하고 다르면 OS별로 나눈다.
11. **Debian 기본 머리 주석.** 첫 작업이 `# m h dom mon dow command` 바로 아래면 `job_label`과 주석 줄이 그 글이 된다. 제안: 이 문구는 주석으로 치지 않는다.
