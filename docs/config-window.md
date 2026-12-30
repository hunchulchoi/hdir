# 설정 창 (HDIR-492)

`config.toml`의 설정을 목록으로 보고, 값이 정해져 있는 것은 그 자리에서 바꾸는 창이다. 나머지는 지금처럼 편집기(`\ z e`)로 고친다. 파일을 손으로 고치는 길은 그대로이고, 창은 그 파일의 한 줄만 바꾼다.

## 1. 여는 곳과 키

`\ z o`, F9 메뉴 `설정`, 명령 팔레트 `설정`, `[keys.bind]`의 `settings`(기본 단축키 없음). 다른 도구 창과 같은 창이다: 파일 옆이나 전체 화면, 80칸 미만이면 늘 전체 화면. 원격 패널에서 열어도 이 컴퓨터의 파일이다.

| 키 | 하는 일 |
|---|---|
| `Enter` | 바꾸기. 고를 값이 정해진 것은 목록, 숫자와 색은 입력 창. 보기만 하는 것은 편집기로 열지 묻지 않고 `e`를 알려 준다 |
| `t`, Space | 켜고 끄기. 값이 셋 이상이면 목록 |
| `/` | 이름, 키, 설명으로 거르기 |
| `e` | `config.toml`을 편집기로 열기 |
| `r` | 파일 다시 읽기 |
| `f`, `Esc` | 전체 화면, 닫기 |

모두 글자나 Enter라 iTerm에서도 된다. 한글 입력 상태에서 글자 키를 누르면 다른 창처럼 한/영 안내가 뜨고 아무것도 바뀌지 않는다(찾는 글을 적는 동안에는 한글도 글자다). 기본값으로 돌리는 것은 키가 아니라 목록의 마지막 줄(파일에 적힌 때만), 숫자와 색은 빈 입력이다. `d`는 다른 창에서 "삭제, 늘 묻는다"라서 쓰지 않는다([keys.md](keys.md)). 값 하나를 고르면 바로 저장한다. 되돌리기 쉬운 일이라 묻지 않는다.

목록의 한 줄은 이름과 지금 값이다. 커서가 있는 설정은 아래에 설명, 파일의 키, 상태, 언제부터 쓰이는지가 보인다.

| 상태 | 뜻 |
|---|---|
| 기본값 | 파일에 없음 |
| 파일 N번째 줄 | 파일에 적힌 값 |
| 잘못된 값 (N번째 줄) | 읽을 때 경고하고 기본값을 쓰는 값. 경고의 글을 그대로 보인다 |
| 지금은 다름 | 이번 실행에서만 바꾼 것이 앞선다: `\ z s`의 마우스, `\ z t`의 정보 열, `\ z p`의 패널 수, 저장하지 못한 오프라인 모드. 창에서 같은 설정을 고르면(값이 같아도) 끝난다 |

## 2. 목록에 있는 설정

**고르기** (값마다 뜻을 함께 보인다)

| 키 | 값 (굵은 것이 기본) |
|---|---|
| `lang` | **`"auto"`** `"ko"` `"en"` |
| `theme.classic`, `theme.dev` | **`"mdir"`**, 내장 테마와 `themes/`의 테마 이름 |
| `icons` | **`"auto"`** `"nerd"` `"none"` |
| `color` | **`"auto"`** `"truecolor"` `"256"` |
| `clipboard` | **`"auto"`** `"osc52"` `"off"` |
| `image_preview` | **`true`** `"blocks"` `false` |
| `restore` | **`"gui"`** `true` `false` |
| `confirm_quit` `job_window` `mask_env` `log_colors` `splash` `hangul_notice` `mouse` `failure_log` `server_config` `auto_refresh` `auto_refresh_network` `wiki` | **`true`** `false` |
| `offline_mode` `panel_follows_shell` | `true` **`false`** |
| `ui.keyboard_enhancement`, `ui.third_column` | **`"auto"`** `true` `false` |
| `ui.show_load` | **`"spinner"`** `"numbers"` `false` |
| `ui.show_host`, `ui.git_status` | **`true`** `false` |
| `dir_jump.zoxide`, `dir_jump.history` | **`true`** `false` |
| `dir_jump.update_zoxide` | `true` **`false`** |
| `rsync.enabled` `compress` `partial` `respect_gitignore` | `true` `false` |
| `update.check`, `update.notify` | **`true`** `false`, **`"window"`** `"status"` |
| `space_notice.downloads` `trash` `disk` | **`true`** `false` |
| `services.scope` | **`"system"`** `"user"` |
| `keys.preset` | **`"mdir"`** `"vim"` |

**숫자**: `panel_shell_lines`, `auto_refresh_network_seconds`, `ui.third_column_min_width`, `ui.single_panel_width`, `ui.idle_rest_minutes`, `update.interval_hours`, `space_notice.downloads_gb`, `space_notice.trash_gb`, `space_notice.disk_free_percent`. 범위는 읽는 쪽과 같고 입력 창에 적혀 있다.

**색**: `ui.host_fg`, `ui.host_bg`. `red`, `#AA0000`, 0~255. 읽는 쪽의 `parse_color`로 확인한다.

**보기만**: 명령을 정하는 `ide` `terminal` `panel_shell` `monitor.*` `docker.command`와, 표인 `theme.remote` `ui.host_remote` `keys` `assoc` `preview` `programs` `servers` `columns` `rsync.exclude`, 폴더인 `wiki_dir`. 창에서 명령을 바꿀 수 있으면 잘못 누른 키가 나중에 도는 명령을 바꾼다. 적힌 글에는 비밀번호가 있을 수 있어 보이지 않고, `정해 둠`이나 개수만 보인다.

## 3. 목록과 읽는 쪽이 어긋나지 않게

읽는 함수(`config::resolve_*`)는 고치지 않는다. 설정마다 경고의 글이 다르고, 지금 시험이 그것을 지킨다. 목록은 따로 있는 표(`setting_table.rs`)이고, 시험이 둘을 맞춘다.

- 표의 값 하나하나를 창이 쓰는 함수로 임시 파일에 적고 `load_settings`로 읽어, 경고가 없고 그 값이 되는지 본다.
- 표의 키마다 틀린 형을 적어 경고가 나오는지 본다(읽는 쪽이 모르는 키면 아무 말도 없다).
- 범위의 양 끝은 되고, 읽는 쪽에도 끝이 있으면 하나 밖은 안 된다.
- `Config`의 키 이름을 모두 모아 표에 없는 것이 있으면 실패한다. 새 설정을 더하면 표에도 더해야 한다.

값이 맞는지, 기본이 무엇인지도 표가 스스로 정하지 않는다. 그 키 하나만 든 설정을 읽는 쪽에 넣어 보고 그 답(값과 경고)을 쓴다. 그래서 `"KO"`나 `"cat"`처럼 다르게 적은 값도 읽는 쪽과 같게 보인다.

## 4. 쓰기

`save_theme`, `save_offline`과 이 창이 한 함수를 쓴다: `글, 키, 값(없으면 지우기) → 새 글`. 파일 읽기와 쓰기는 지금의 `save_setting`이다(링크를 따라감, 권한 유지, 임시 파일로 바꿔치기, 그 사이 파일이 바뀌면 다시 읽음). 모두 작업 스레드에서 한다.

- **있는 값**: 값만 바꾼다. 줄의 주석, 빈칸, 순서, 줄바꿈(CRLF), 맨 앞의 BOM은 그대로다. `[ui]` 표, `ui.x = …`, `ui = { … }` 어느 꼴이어도 된다.
- **없는 값**: `[ui]`가 있으면 그 안에, 없으면 파일 끝에 만든다. 표에 들지 않는 키는 첫 표보다 앞에 적는다(뒤에 적으면 그 표의 키가 된다).
- **기본값으로**: 그 줄을 지운다. 같은 줄 뒤의 주석도 지우고, 위의 주석은 남긴다. 빈 `[ui]`도 남긴다.
- **`ui = { … }` 안의 주석**: 줄을 지우거나 더할 때 주석이 함께 사라지거나 다른 키 옆으로 가게 되면 쓰지 않고 편집기로 고치라고 한다.
- **쓰기 전에** 새 글을 다시 읽어 그 키만 달라졌는지 본다. 아니면 쓰지 않는다.
- **그 사이 파일이 바뀌었으면**: 다른 줄이 바뀐 것은 그대로 두고 이 줄만 바꾼다. 이 키의 값이 창이 보인 것과 다르면 쓰지 않고, 다시 읽어 보여 주며 그렇게 말한다. 창이 보인 값을 그대로 골랐을 때도 파일을 다시 본다. 테마 메뉴나 닫힌 창이 저장하는 동안에는 고를 수 없다.

저장이 끝나면 설정을 다시 읽어(`reload_config`) 바로 쓴다. 다음에 켤 때부터인 것은 `splash`, `restore`, `ui.keyboard_enhancement`이고, 셸·서비스 창처럼 새로 열 때부터인 것도 그렇게 적는다.

## 5. 특별한 경우

- **`offline_mode`**: 켜는 일은 HDIR-491의 질문에 "예"라고 답한 것과 한 함수다(`offline_mode_chosen`). 저장되기 전에도 바로 인터넷을 쓰지 않고, 하고 있던 확인과 내려받기를 멈추고, 실패를 센 기록에도 답을 적는다. 끄면 다시 읽은 뒤 확인을 이어 간다. 값이 `true`나 `false`가 아니면 켠 것으로 보인다(읽는 쪽과 같다). 켤 때만은 창이 보인 값과 파일을 견주지 않는다: 그사이 누가 `false`라고 적었어도 켠 사람의 뜻이 앞선다. 저장이 끝날 때까지 창에서 다른 값을 고를 수 없다.
- **설정 파일을 읽지 못한 채 도는 hdir**: 아무도 보지 못한 설정을 덮어쓸 수 있으므로 저장하지 않고 까닭을 말한다. 설정을 다시 읽으면 된다.
- **키를 두 번 적음, 잘못된 글**: TOML로 읽을 수 없는 파일이다. 창은 몇 번째 줄이 왜 틀렸는지 위에 보이고 아무것도 쓰지 않는다. `e`로 고친다.
- **주석 안의 키** (`# splash = false`): 적힌 것으로 치지 않는다. 주석은 건드리지 않고 새 줄을 적는다.
- **형이 틀려 파일 전체를 쓰지 못함** (`auto_refresh = "x"`): TOML로는 읽히므로 그 줄을 `잘못된 값`으로 보이고 여기서 고칠 수 있다.
- **다른 파일을 불러오는 설정은 없다.** `themes/*.toml`의 `base`는 테마끼리의 일이고, 이 창은 테마의 이름만 고르며 테마 파일은 읽지도 쓰지도 않는다(이름은 이미 읽은 것을 쓴다).
- **파일이 없음**: 모두 기본값이다. 처음 저장할 때 그 한 줄로 만든다.
- **설정 폴더가 답하지 않음**: 창은 열리고 `읽기가 오래 걸림`이라고 말한다. 읽기가 끝나지 않는 동안에는 쓰지 않는다.
- **root**: 다른 사용자가 만든 링크는 따라가지 않는다(지금의 규칙).

## 6. 하지 않는 것

키 바꾸기, 명령 고치기, 테마 만들기, 서버의 `config.toml` 고치기, 되돌리기(Ctrl+Z).
