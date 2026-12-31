//! The settings the settings window lists (HDIR-492): what each is called,
//! which values it takes and when a change counts. Whether a value of the
//! file is right, and what it means, is asked of the readers in `config`;
//! the tests hold this table and them together.

use toml::Value::{self, Boolean as Bool};

use crate::config::{ColorMode, ImagePreview, KeyboardMode, Settings, ThirdColumn};
use crate::i18n::{Lang, t};
use crate::icons::IconMode;
use crate::keymap::Keymap;
use crate::services::Scope;
use crate::setting_text::{Broken, Key, Text};
use crate::shellpane::screen::MAX_SCROLLBACK;
use crate::space::{MAX_GB, MAX_PERCENT};
use crate::top_load::LoadStyle;
use crate::update::Notify;
use crate::{clipboard, restore};

/// A value as the file has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V {
    Bool(bool),
    Str(&'static str),
}

impl V {
    pub fn toml(self) -> Value {
        match self {
            V::Bool(b) => Bool(b),
            V::Str(s) => text(s),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    pub value: V,
    pub ko: &'static str,
    pub en: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Choice(&'static [Choice]),
    /// The name of a theme, one of those there are.
    Theme,
    Number {
        min: i64,
        max: i64,
    },
    Color,
    /// Only said to be set or not: it names a command, or is a table.
    Shown,
}

/// From when on a change counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Now,
    /// The shell, the window or the connection opened next.
    NextOpen,
    NextStart,
}

impl When {
    pub fn text(self) -> &'static str {
        match self {
            When::Now => t("바로 쓰임", "counts at once"),
            When::NextOpen => t("다음에 열 때부터", "from the next one opened"),
            When::NextStart => t("다음에 켤 때부터", "from the next start"),
        }
    }
}

pub struct Row {
    pub key: Key,
    name: (&'static str, &'static str),
    about: (&'static str, &'static str),
    pub kind: Kind,
    pub when: When,
    /// The value in `Settings`, as it is written in the file.
    now: fn(&Settings) -> Value,
}

pub struct Group {
    name: (&'static str, &'static str),
    pub rows: &'static [Row],
}

impl Group {
    pub fn name(&self) -> &'static str {
        t(self.name.0, self.name.1)
    }
}

const ON_OFF: &[Choice] = &[
    Choice {
        value: V::Bool(true),
        ko: "켬",
        en: "on",
    },
    Choice {
        value: V::Bool(false),
        ko: "끔",
        en: "off",
    },
];

fn text(s: &str) -> Value {
    Value::String(s.into())
}

fn number(n: impl Into<u64>) -> Value {
    Value::Integer(i64::try_from(n.into()).unwrap_or(i64::MAX))
}

/// The colour as it was written: the settings keep only what it means.
fn colour(s: &Settings, key: &str) -> Value {
    let ui = s.config.ui.as_ref();
    let written = ui.and_then(|ui| ui.get(key)).and_then(Value::as_str);
    let read = match key {
        "host_fg" => s.ui.host_fg,
        _ => s.ui.host_bg,
    };
    text(read.and(written).unwrap_or_default())
}

pub const GROUPS: &[Group] = &[
    Group {
        name: ("화면", "Screen"),
        rows: &[
            Row {
                key: Key::top("lang"),
                name: ("언어", "Language"),
                about: ("화면의 언어", "The language of the screen"),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("auto"),
                        ko: "시스템을 따름",
                        en: "as the system",
                    },
                    Choice {
                        value: V::Str("ko"),
                        ko: "한국어",
                        en: "Korean",
                    },
                    Choice {
                        value: V::Str("en"),
                        ko: "영어",
                        en: "English",
                    },
                ]),
                when: When::Now,
                now: |s| match s.lang {
                    None => text("auto"),
                    Some(Lang::Ko) => text("ko"),
                    Some(Lang::En) => text("en"),
                },
            },
            Row {
                key: Key::of("theme", "classic"),
                name: ("테마 (기본 화면)", "Theme (classic)"),
                about: (
                    "기본 화면의 색. 새 테마는 F9 메뉴의 테마 선택에서 가져옵니다",
                    "The colours of the classic screen. Themes are imported in the F9 menu",
                ),
                kind: Kind::Theme,
                when: When::Now,
                now: |s| text(&s.classic.name),
            },
            Row {
                key: Key::of("theme", "dev"),
                name: ("테마 (개발자 모드)", "Theme (developer mode)"),
                about: (
                    "Ctrl+T 개발자 모드의 색",
                    "The colours of the developer mode (Ctrl+T)",
                ),
                kind: Kind::Theme,
                when: When::Now,
                now: |s| text(&s.dev.name),
            },
            Row {
                key: Key::of("theme", "remote"),
                name: ("원격 패널 기본 테마", "Default theme for remote panels"),
                about: (
                    "서버에 테마가 없을 때 OS별 기본 테마 (`\"same\"`이면 이 컴퓨터와 같게)",
                    "Default theme by server OS when a server has none (`\"same\"` keeps this computer's)",
                ),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::top("icons"),
                name: ("파일 아이콘", "File icons"),
                about: (
                    "이름 앞의 아이콘. Nerd Font 글꼴이 있어야 보입니다",
                    "Icons before the names. They need a Nerd Font",
                ),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("auto"),
                        ko: "글꼴에 있을 때만",
                        en: "when the font has them",
                    },
                    Choice {
                        value: V::Str("nerd"),
                        ko: "항상",
                        en: "always",
                    },
                    Choice {
                        value: V::Str("none"),
                        ko: "끔",
                        en: "off",
                    },
                ]),
                when: When::Now,
                now: |s| match s.icons {
                    IconMode::Auto => text("auto"),
                    IconMode::Nerd => text("nerd"),
                    IconMode::None => text("none"),
                },
            },
            Row {
                key: Key::top("color"),
                name: ("터미널 색", "Terminal colours"),
                about: (
                    "터미널의 색 수. hdir-gui에서는 늘 24비트로 그립니다",
                    "Terminal colour depth. In hdir-gui it is always 24-bit",
                ),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("auto"),
                        ko: "자동 (COLORTERM)",
                        en: "auto (COLORTERM)",
                    },
                    Choice {
                        value: V::Str("truecolor"),
                        ko: "트루컬러 (24비트)",
                        en: "truecolor (24-bit)",
                    },
                    Choice {
                        value: V::Str("256"),
                        ko: "256색",
                        en: "256 colours",
                    },
                ]),
                when: When::Now,
                now: |s| match s.color {
                    ColorMode::Auto => text("auto"),
                    ColorMode::Truecolor => text("truecolor"),
                    ColorMode::Color256 => text("256"),
                },
            },
            Row {
                key: Key::top("splash"),
                name: ("시작 화면", "Start screen"),
                about: (
                    "켤 때 로고와 주요 키를 보임",
                    "The logo and the main keys at the start",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::NextStart,
                now: |s| Bool(s.splash),
            },
            Row {
                key: Key::of("ui", "single_panel_width"),
                name: ("한 패널로 바뀌는 너비", "Width for one panel"),
                about: (
                    "이보다 좁으면 활성 패널만 보임. 0은 늘 두 패널",
                    "Narrower shows the active panel only. 0: always two",
                ),
                kind: Kind::Number {
                    min: 0,
                    max: 65_535,
                },
                when: When::Now,
                now: |s| number(s.ui.single_panel_width),
            },
            Row {
                key: Key::of("ui", "third_column"),
                name: ("정보 열", "Info column"),
                about: (
                    "넓은 화면에서 두 패널 옆의 정보 열",
                    "The column beside the panels on a wide screen",
                ),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("auto"),
                        ko: "넓을 때만",
                        en: "when it is wide",
                    },
                    Choice {
                        value: V::Bool(true),
                        ko: "들어갈 자리가 있으면",
                        en: "where there is room",
                    },
                    Choice {
                        value: V::Bool(false),
                        ko: "끔",
                        en: "off",
                    },
                ]),
                when: When::Now,
                now: |s| match s.ui.third_column {
                    ThirdColumn::Auto => text("auto"),
                    ThirdColumn::On => Bool(true),
                    ThirdColumn::Off => Bool(false),
                },
            },
            Row {
                key: Key::of("ui", "third_column_min_width"),
                name: ("정보 열이 보이는 너비", "Width for the info column"),
                about: (
                    "정보 열이 자동일 때, 이 너비부터 보임",
                    "From this width on, where the info column is automatic",
                ),
                kind: Kind::Number {
                    min: 1,
                    max: 65_535,
                },
                when: When::Now,
                now: |s| number(s.ui.third_column_min_width),
            },
            Row {
                key: Key::of("ui", "git_status"),
                name: ("git 상태 표시", "Git status"),
                about: (
                    "저장소 안의 파일에 바뀐 표시와 브랜치를 보임",
                    "Marks changed files in a repository, and its branch",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.ui.git_status),
            },
            Row {
                key: Key::of("ui", "show_host"),
                name: ("컴퓨터 이름", "Computer name"),
                about: (
                    "맨 윗줄 앞의 OS와 컴퓨터 이름",
                    "The system and the computer's name on the top line",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.ui.show_host),
            },
            Row {
                key: Key::of("ui", "show_load"),
                name: ("CPU·메모리 사용량", "Processor and memory"),
                about: (
                    "컴퓨터 이름 옆의 사용량",
                    "How busy they are, beside the name",
                ),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("spinner"),
                        ko: "도는 점과 숫자",
                        en: "turning dots and numbers",
                    },
                    Choice {
                        value: V::Str("numbers"),
                        ko: "숫자만",
                        en: "numbers only",
                    },
                    Choice {
                        value: V::Bool(false),
                        ko: "끔",
                        en: "off",
                    },
                ]),
                when: When::Now,
                now: |s| match s.ui.show_load {
                    LoadStyle::Spinner => text("spinner"),
                    LoadStyle::Numbers => text("numbers"),
                    LoadStyle::Off => Bool(false),
                },
            },
            Row {
                key: Key::of("ui", "host_fg"),
                name: ("이름 칸의 글자색", "Name: text colour"),
                about: (
                    "컴퓨터마다 다르게 두면 알아보기 쉽습니다. 기본은 테마의 색",
                    "Another one on each computer tells them apart. The theme's by default",
                ),
                kind: Kind::Color,
                when: When::Now,
                now: |s| colour(s, "host_fg"),
            },
            Row {
                key: Key::of("ui", "host_bg"),
                name: ("이름 칸의 바탕색", "Name: background"),
                about: (
                    "컴퓨터마다 다르게 두면 알아보기 쉽습니다. 기본은 테마의 색",
                    "Another one on each computer tells them apart. The theme's by default",
                ),
                kind: Kind::Color,
                when: When::Now,
                now: |s| colour(s, "host_bg"),
            },
            Row {
                key: Key::of("ui", "host_remote"),
                name: ("서버 이름의 바탕색", "Server names: background"),
                about: (
                    "서버 패널에서 이름 칸의 바탕색. OS별로 정하거나, `\"same\"`이면 이 컴퓨터와 같게",
                    "Behind the name in a server's panel, by its OS (`\"same\"`: as this computer's)",
                ),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::of("ui", "idle_rest_minutes"),
                name: ("쉬는 시간(분)", "Rest after (minutes)"),
                about: (
                    "이만큼 입력이 없으면 사용량 재기와 네트워크 폴더 확인을 쉼. 0은 쉬지 않음",
                    "Without input for so long, the load and network folders are looked at seldom. 0: never rest",
                ),
                kind: Kind::Number {
                    min: 0,
                    max: 65_535,
                },
                when: When::Now,
                now: |s| number(s.ui.idle_rest_minutes),
            },
            Row {
                key: Key::top("columns"),
                name: ("목록의 열", "Columns of the list"),
                about: ("보일 열과 순서", "Which columns, and in what order"),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
        ],
    },
    Group {
        name: ("파일 보기", "Viewing files"),
        rows: &[
            Row {
                key: Key::top("image_preview"),
                name: ("그림 미리보기", "Pictures"),
                about: (
                    "그림 파일을 그림으로 보임",
                    "Shows picture files as pictures",
                ),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Bool(true),
                        ko: "켬",
                        en: "on",
                    },
                    Choice {
                        value: V::Str("blocks"),
                        ko: "반칸 문자로만",
                        en: "half blocks only",
                    },
                    Choice {
                        value: V::Bool(false),
                        ko: "끔",
                        en: "off",
                    },
                ]),
                when: When::Now,
                now: |s| match s.image_preview {
                    ImagePreview::On => Bool(true),
                    ImagePreview::Blocks => text("blocks"),
                    ImagePreview::Off => Bool(false),
                },
            },
            Row {
                key: Key::top("mask_env"),
                name: (".env 비밀 값 가리기", "Hide .env secrets"),
                about: (
                    "미리보기와 F3 뷰어에서 .env의 비밀 값을 가림",
                    "Hides the secret values of .env files in the preview and the viewer",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.mask_env),
            },
            Row {
                key: Key::top("log_colors"),
                name: ("로그에 색", "Colours in logs"),
                about: (
                    "로그의 수준, 시각, 주소를 색으로",
                    "Levels, times and addresses of a log in colours",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.log_colors),
            },
            Row {
                key: Key::top("auto_refresh"),
                name: ("자동 새로고침", "Refresh by itself"),
                about: (
                    "hdir 밖에서 폴더가 바뀌면 다시 읽음",
                    "Reads a folder again when something else changes it",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.config.auto_refresh.unwrap_or(true)),
            },
            Row {
                key: Key::top("auto_refresh_network"),
                name: ("네트워크 폴더 새로고침", "Refresh network folders"),
                about: (
                    "네트워크 폴더는 가끔 다시 살핌",
                    "Looks at folders on the network now and then",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.network_refresh.enabled),
            },
            Row {
                key: Key::top("auto_refresh_network_seconds"),
                name: (
                    "네트워크 폴더를 살피는 간격(초)",
                    "Seconds between two looks",
                ),
                about: (
                    "느린 폴더는 저절로 더 드물게 살핍니다",
                    "A slow folder is looked at less often by itself",
                ),
                kind: Kind::Number { min: 2, max: 120 },
                when: When::Now,
                now: |s| number(s.network_refresh.start.as_secs()),
            },
            Row {
                key: Key::top("wiki"),
                name: ("폴더 위키", "Folder wiki"),
                about: (
                    "폴더에 딸린 문서를 공용 위키 폴더에서 찾아 보임. 서버에서도",
                    "Shows a folder's page from the shared wiki folder, on servers too",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.wiki),
            },
            Row {
                key: Key::top("wiki_dir"),
                name: ("이 컴퓨터의 위키 폴더", "Wiki folder of this computer"),
                about: (
                    "기본은 설정 폴더의 wiki. 서버의 것은 [[servers]]에 적습니다",
                    "The folder wiki beside the config file by default. A server's is set in [[servers]]",
                ),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
        ],
    },
    Group {
        name: ("동작", "Behaviour"),
        rows: &[
            Row {
                key: Key::top("confirm_quit"),
                name: ("끝낼 때 확인", "Ask before quitting"),
                about: (
                    "작업이 있으면 이 값과 상관없이 묻습니다",
                    "With jobs running it asks in any case",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.confirm_quit),
            },
            Row {
                key: Key::top("job_window"),
                name: ("작업 창", "Job window"),
                about: (
                    "오래 걸리는 작업의 창을 저절로 엶",
                    "Opens the window of a long job by itself",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.job_window),
            },
            Row {
                key: Key::top("restore"),
                name: ("마지막 위치로", "Back to the last place"),
                about: (
                    "다시 켤 때 마지막 폴더로 돌아감",
                    "Goes back to the last folder at the next start",
                ),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("gui"),
                        ko: "hdir-gui 창만",
                        en: "the window hdir-gui only",
                    },
                    Choice {
                        value: V::Bool(true),
                        ko: "터미널에서도",
                        en: "in a terminal too",
                    },
                    Choice {
                        value: V::Bool(false),
                        ko: "끔",
                        en: "off",
                    },
                ]),
                when: When::NextStart,
                now: |s| match s.restore {
                    restore::Mode::Gui => text("gui"),
                    restore::Mode::All => Bool(true),
                    restore::Mode::Off => Bool(false),
                },
            },
            Row {
                key: Key::top("mouse"),
                name: ("마우스", "Mouse"),
                about: (
                    "터미널에서 마우스를 씀. hdir-gui에서는 늘 켜져 있습니다",
                    "Uses the mouse in a terminal. In hdir-gui it is always on",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.mouse),
            },
            Row {
                key: Key::top("hangul_notice"),
                name: ("한글 입력 안내", "Korean input notice"),
                about: (
                    "명령 키 자리에 한글이 들어오면 알림",
                    "Says so when a command key arrives as Hangul",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.hangul_notice),
            },
            Row {
                key: Key::top("clipboard"),
                name: ("경로 복사 방법", "How paths are copied"),
                about: ("클립보드에 넣는 방법", "The way to the clipboard"),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("auto"),
                        ko: "자동",
                        en: "automatic",
                    },
                    Choice {
                        value: V::Str("osc52"),
                        ko: "터미널에 맡김 (OSC 52)",
                        en: "by the terminal (OSC 52)",
                    },
                    Choice {
                        value: V::Str("off"),
                        ko: "OS 명령만",
                        en: "by the system only",
                    },
                ]),
                when: When::Now,
                now: |s| match s.clipboard {
                    clipboard::Mode::Auto => text("auto"),
                    clipboard::Mode::Osc52 => text("osc52"),
                    clipboard::Mode::Off => text("off"),
                },
            },
            Row {
                key: Key::top("failure_log"),
                name: ("실패 기록", "Failure log"),
                about: (
                    "실패한 작업을 설정 폴더의 log에 남김",
                    "Keeps a record of failures in the config folder",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.failure_log),
            },
            Row {
                key: Key::top("journal"),
                name: ("작업 저널", "Journal"),
                about: (
                    "파일 작업을 설정 폴더의 log에 기록",
                    "Records file operations in the config folder",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.journal),
            },
            Row {
                key: Key::top("journal_keep_days"),
                name: ("저널 보관(일)", "Days the journal keeps"),
                about: (
                    "이보다 오래된 작업 기록은 지움",
                    "Records older than this are thrown away",
                ),
                kind: Kind::Number {
                    min: 1,
                    max: crate::config::MAX_JOURNAL_DAYS as i64,
                },
                when: When::Now,
                now: |s| number(u64::from(s.journal_keep_days)),
            },
            Row {
                key: Key::of("dir_jump", "history"),
                name: ("간 폴더 기억", "Remember folders"),
                about: (
                    "폴더 점프(Alt+Z)에 쓸 방문 기록",
                    "The visits the folder jump (Alt+Z) goes by",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.dir_jump.history),
            },
            Row {
                key: Key::of("dir_jump", "zoxide"),
                name: ("zoxide 읽기", "Read zoxide"),
                about: (
                    "zoxide가 있으면 폴더 점프에 그 기록도 씀",
                    "The folder jump also knows zoxide's folders, if it is installed",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.dir_jump.zoxide),
            },
            Row {
                key: Key::of("dir_jump", "update_zoxide"),
                name: ("zoxide에 알리기", "Tell zoxide"),
                about: (
                    "머문 폴더를 zoxide의 기록에도 더함",
                    "Adds the folders you stay in to zoxide's own record",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.dir_jump.update_zoxide),
            },
        ],
    },
    Group {
        name: ("용량 알림", "Space notices"),
        rows: &[
            Row {
                key: Key::of("space_notice", "downloads"),
                name: ("다운로드가 크면 알림", "Tell of a big Downloads"),
                about: (
                    "하루에 한 번 재서 기준을 넘으면 창으로 알림. 지우지는 않음",
                    "Looked at once a day; a window tells it, nothing is deleted",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.space.downloads),
            },
            Row {
                key: Key::of("space_notice", "downloads_gb"),
                name: ("다운로드 기준(GB)", "Downloads: from (GB)"),
                about: (
                    "다운로드 폴더가 이만큼 되면 알림",
                    "Tells once the Downloads folder is this big",
                ),
                kind: Kind::Number {
                    min: 1,
                    max: MAX_GB as i64,
                },
                when: When::Now,
                now: |s| number(s.space.downloads_gb),
            },
            Row {
                key: Key::of("space_notice", "trash"),
                name: ("휴지통이 크면 알림", "Tell of a big trash"),
                about: (
                    "macOS에서는 터미널에 전체 디스크 접근을 준 때만 잴 수 있음",
                    "On macOS only with full disk access for the terminal",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.space.trash),
            },
            Row {
                key: Key::of("space_notice", "trash_gb"),
                name: ("휴지통 기준(GB)", "Trash: from (GB)"),
                about: (
                    "휴지통이 이만큼 되면 알림",
                    "Tells once the trash is this big",
                ),
                kind: Kind::Number {
                    min: 1,
                    max: MAX_GB as i64,
                },
                when: When::Now,
                now: |s| number(s.space.trash_gb),
            },
            Row {
                key: Key::of("space_notice", "disk"),
                name: ("디스크가 차면 알림", "Tell of a full disk"),
                about: (
                    "홈 폴더가 있는 디스크. 100GB 넘게 남았으면 알리지 않음",
                    "The disk with the home folder; not while 100 GB are free",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.space.disk),
            },
            Row {
                key: Key::of("space_notice", "disk_free_percent"),
                name: ("남은 용량 기준(%)", "Disk: free below (%)"),
                about: (
                    "디스크의 남은 용량이 이보다 적으면 알림",
                    "Tells when less than this share of the disk is free",
                ),
                kind: Kind::Number {
                    min: 1,
                    max: MAX_PERCENT as i64,
                },
                when: When::Now,
                now: |s| number(s.space.disk_free_percent),
            },
        ],
    },
    Group {
        name: ("키와 명령", "Keys and commands"),
        rows: &[
            Row {
                key: Key::of("keys", "preset"),
                name: ("키 묶음", "Key preset"),
                about: (
                    "기본 단축키의 묶음. 따로 정한 키는 그 위에 덮입니다",
                    "The set of default keys. Keys of your own go on top",
                ),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("mdir"),
                        ko: "Mdir 방식",
                        en: "as in Mdir",
                    },
                    Choice {
                        value: V::Str("vim"),
                        ko: "vim 방식 추가",
                        en: "with those of vim",
                    },
                ]),
                when: When::Now,
                now: |s| {
                    let preset = s.config.keys.preset.as_deref();
                    text(
                        preset
                            .filter(|p| Keymap::preset(p).is_some())
                            .unwrap_or("mdir"),
                    )
                },
            },
            Row {
                key: Key::of("ui", "keyboard_enhancement"),
                name: ("터미널의 키 보고", "Key reports"),
                about: (
                    "Alt나 Ctrl을 누르고 있으면 키 목록을 보이는 데 쓰임",
                    "Lets hdir list the keys while Alt or Ctrl is held",
                ),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("auto"),
                        ko: "아는 터미널에서만",
                        en: "in terminals known to have it",
                    },
                    Choice {
                        value: V::Bool(true),
                        ko: "터미널에 물어 봄",
                        en: "ask the terminal",
                    },
                    Choice {
                        value: V::Bool(false),
                        ko: "끔",
                        en: "off",
                    },
                ]),
                when: When::NextStart,
                now: |s| match s.ui.keyboard_enhancement {
                    KeyboardMode::Auto => text("auto"),
                    KeyboardMode::On => Bool(true),
                    KeyboardMode::Off => Bool(false),
                },
            },
            Row {
                key: Key::top("keys"),
                name: ("단축키", "Keys"),
                about: ("바꾼 단축키와 메뉴", "Keys and menus of your own"),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::top("assoc"),
                name: ("연결 프로그램", "File associations"),
                about: (
                    "확장자마다 Enter로 돌릴 명령",
                    "What Enter runs, by extension",
                ),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::top("preview"),
                name: ("미리보기 명령", "Preview commands"),
                about: ("미리보기를 만드는 명령", "Commands that make the preview"),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::top("programs"),
                name: ("도구 창의 프로그램", "Programs of the tools window"),
                about: (
                    "동반 도구 창에 더한 프로그램",
                    "Programs added to the companion tools",
                ),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::top("ide"),
                name: ("편집 도구(IDE)", "IDE"),
                about: ("이 폴더를 여는 IDE", "The IDE that opens the folder"),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::top("terminal"),
                name: ("터미널 프로그램", "Terminal program"),
                about: (
                    "이 폴더에서 여는 터미널",
                    "The terminal that opens in the folder",
                ),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::of("monitor", "command"),
                name: ("시스템 모니터", "System monitor"),
                about: ("바깥 모니터 프로그램", "The monitor program to run"),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::of("monitor", "remote_command"),
                name: ("서버의 시스템 모니터", "System monitor on a server"),
                about: (
                    "서버에서 돌리는 모니터 프로그램",
                    "The monitor program to run on a server",
                ),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::of("docker", "command"),
                name: ("Docker 프로그램", "Docker program"),
                about: (
                    "Docker 창이 쓰는 프로그램",
                    "The program of the Docker window",
                ),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
        ],
    },
    Group {
        name: ("패널 셸", "Shell in the panel"),
        rows: &[
            Row {
                key: Key::top("panel_follows_shell"),
                name: ("패널이 셸을 따라감", "Panel follows the shell"),
                about: (
                    "셸에서 cd하면 옆의 패널도 그 폴더로",
                    "A cd in the shell takes the panel beside it along",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.panel_follows_shell),
            },
            Row {
                key: Key::top("panel_shell_lines"),
                name: ("셸이 남기는 줄 수", "Lines the shell keeps"),
                about: (
                    "지난 출력을 몇 줄까지 다시 볼지",
                    "How much earlier output can be seen again",
                ),
                kind: Kind::Number {
                    min: 0,
                    max: MAX_SCROLLBACK as i64,
                },
                when: When::NextOpen,
                now: |s| number(s.panel_shell_lines as u64),
            },
            Row {
                key: Key::top("panel_shell"),
                name: ("쓸 셸", "Which shell"),
                about: ("적지 않으면 평소의 셸", "Your usual one unless set"),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
        ],
    },
    Group {
        name: ("서버와 인터넷", "Servers and internet"),
        rows: &[
            Row {
                key: Key::top("server_config"),
                name: ("서버의 hdir 설정", "Settings on a server"),
                about: (
                    "서버에 있는 즐겨찾기, 최근 폴더, 테마를 그 서버의 패널에서 씀",
                    "Favorites, recent folders and theme that hdir has on a server, for its panel",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::NextOpen,
                now: |s| Bool(s.server_config),
            },
            Row {
                key: Key::top("servers"),
                name: ("서버", "Servers"),
                about: (
                    "이름을 붙인 서버와 그 테마",
                    "Servers with a name, and their themes",
                ),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::of("services", "scope"),
                name: ("서비스 창", "Services window"),
                about: ("처음에 보일 서비스", "Which services it shows first"),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("system"),
                        ko: "시스템",
                        en: "of the system",
                    },
                    Choice {
                        value: V::Str("user"),
                        ko: "사용자",
                        en: "of the user",
                    },
                ]),
                when: When::NextOpen,
                now: |s| match s.services.scope {
                    Scope::System => text("system"),
                    Scope::User => text("user"),
                },
            },
            Row {
                key: Key::of("rsync", "enabled"),
                name: ("rsync로 복사", "Copy with rsync"),
                about: (
                    "서버와 주고받을 때 rsync가 있으면 씀",
                    "Between a server and here, where both have rsync",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.rsync.enabled),
            },
            Row {
                key: Key::of("rsync", "compress"),
                name: ("rsync: 압축", "rsync: compress"),
                about: ("보내는 동안 압축 (-z)", "Compresses on the way (-z)"),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.rsync.compress),
            },
            Row {
                key: Key::of("rsync", "partial"),
                name: ("rsync: 이어 받기", "rsync: go on"),
                about: (
                    "끊긴 파일을 남겨 이어서 보냄 (--partial)",
                    "Keeps what was sent of a file, to go on (--partial)",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.rsync.partial),
            },
            Row {
                key: Key::of("rsync", "respect_gitignore"),
                name: ("rsync: .gitignore 따르기", "rsync: .gitignore"),
                about: (
                    ".gitignore에 적힌 파일은 보내지 않음",
                    "Leaves out what .gitignore names",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.rsync.respect_gitignore),
            },
            Row {
                key: Key::of("rsync", "exclude"),
                name: ("rsync: 뺄 이름", "rsync: left out"),
                about: ("보내지 않을 이름", "Names that are not sent"),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
            Row {
                key: Key::top("offline_mode"),
                name: ("오프라인 모드", "Offline mode"),
                about: (
                    "인터넷에 아무것도 묻지 않음. SSH 서버와 git은 그대로 됩니다",
                    "Asks nothing of the internet. SSH servers and git work as ever",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.offline),
            },
            Row {
                key: Key::of("update", "check"),
                name: ("새 버전 확인", "Look for new versions"),
                about: (
                    "켤 때와 몇 시간마다 새 버전이 있는지 확인",
                    "At the start and every few hours",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.update.check),
            },
            Row {
                key: Key::of("update", "interval_hours"),
                name: ("확인 간격(시간)", "Hours between two looks"),
                about: (
                    "새 버전을 다시 확인하기까지",
                    "Until it looks for a new version again",
                ),
                kind: Kind::Number { min: 1, max: 8_760 },
                when: When::Now,
                now: |s| number(s.update.interval_hours),
            },
            Row {
                key: Key::of("update", "notify"),
                name: ("새 버전 알림", "How it tells"),
                about: ("새 버전이 있을 때", "When there is a new version"),
                kind: Kind::Choice(&[
                    Choice {
                        value: V::Str("window"),
                        ko: "가운데 창",
                        en: "a window",
                    },
                    Choice {
                        value: V::Str("status"),
                        ko: "상태 줄에 한 번",
                        en: "once on the status line",
                    },
                ]),
                when: When::Now,
                now: |s| match s.update.notify {
                    Notify::Window => text("window"),
                    Notify::Status => text("status"),
                },
            },
            Row {
                key: Key::of("plugins", "check_updates"),
                name: ("플러그인 업데이트 확인", "Look for plugin updates"),
                about: (
                    "하루 한 번과 플러그인 창을 열 때 저장소를 확인. 오프라인 모드에서는 안 함",
                    "Once a day and when the plugin window opens; never in the offline mode",
                ),
                kind: Kind::Choice(ON_OFF),
                when: When::Now,
                now: |s| Bool(s.plugins.check_updates),
            },
            Row {
                key: Key::of("plugins", "registries"),
                name: ("플러그인 저장소 추가", "More plugin registries"),
                about: (
                    "기본 저장소에 더한 곳 (아직 받지 않음)",
                    "Besides the one of hdir (not fetched yet)",
                ),
                kind: Kind::Shown,
                when: When::Now,
                now: |_| Bool(false),
            },
        ],
    },
];

/// All of them, in the order of the window.
pub fn rows() -> impl Iterator<Item = &'static Row> {
    GROUPS.iter().flat_map(|g| g.rows)
}

pub fn row(key: Key) -> Option<&'static Row> {
    rows().find(|r| r.key == key)
}

/// Where the value of a setting comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Default,
    /// The line of the file.
    File(usize),
    /// The file has something there that the reader does not take: its line
    /// and the warning.
    Wrong(usize, String),
}

/// What the file says of one setting.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    /// What counts, as it would be written; `None` for [`Kind::Shown`].
    pub value: Option<Value>,
    pub from: Origin,
    /// What is written there.
    pub raw: Option<Value>,
}

/// All that a file says of the settings, in the order of [`rows`].
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub states: Vec<State>,
    defaults: Vec<Option<Value>>,
    /// The names of the themes there are.
    pub themes: Vec<String>,
}

impl Report {
    /// `themes`: the names of the user's themes.
    pub fn of(text: &str, themes: Vec<String>) -> Result<Report, Broken> {
        let mut all: Vec<String> = crate::theme::builtin_names()
            .iter()
            .map(|n| n.to_string())
            .collect();
        for name in themes {
            if !all.contains(&name) {
                all.push(name);
            }
        }
        let text = Text::parse(text)?;
        let defaults = crate::config::load_settings(None);
        let states = rows().map(|r| r.state(&text, &defaults, &all)).collect();
        let defaults = rows().map(|r| r.default(&defaults)).collect();
        Ok(Report {
            states,
            defaults,
            themes: all,
        })
    }

    pub fn state(&self, key: Key) -> Option<&State> {
        let at = rows().position(|r| r.key == key)?;
        self.states.get(at)
    }

    pub fn default(&self, key: Key) -> Option<&Value> {
        let at = rows().position(|r| r.key == key)?;
        self.defaults.get(at)?.as_ref()
    }
}

/// The reader does not take a value.
#[derive(Debug, Clone, PartialEq)]
pub struct Wrong {
    /// What it goes by instead; `None`: the default.
    counts: Option<Value>,
    /// Its warning.
    why: String,
}

impl From<String> for Wrong {
    fn from(why: String) -> Self {
        Wrong { counts: None, why }
    }
}

impl Row {
    pub fn name(&self) -> &'static str {
        t(self.name.0, self.name.1)
    }

    pub fn about(&self) -> &'static str {
        t(self.about.0, self.about.1)
    }

    /// Everything a filter may find it by, lower case, in both languages.
    pub fn searched(&self) -> String {
        let (name, about) = (self.name, self.about);
        format!("{} {} {} {} {}", self.key, name.0, name.1, about.0, about.1).to_lowercase()
    }

    /// What `settings` have for it, as it would be written.
    pub fn now(&self, settings: &Settings) -> Value {
        (self.now)(settings)
    }

    fn default(&self, defaults: &Settings) -> Option<Value> {
        (self.kind != Kind::Shown).then(|| self.now(defaults))
    }

    fn state(&self, file: &Text, defaults: &Settings, themes: &[String]) -> State {
        let shown = matches!(self.kind, Kind::Shown);
        let default = self.default(defaults);
        let Some(raw) = file.value(self.key) else {
            return State {
                value: default,
                from: Origin::Default,
                raw: None,
            };
        };
        let line = file.line(self.key).unwrap_or(1);
        let (value, from) = match self.reading(raw, themes) {
            Ok(value) => ((!shown).then_some(value), Origin::File(line)),
            // (the warning may repeat what is written there)
            Err(_) if shown => {
                let why = t("읽을 수 없는 값", "Not a value it can have");
                (None, Origin::Wrong(line, why.into()))
            }
            Err(Wrong { counts, why }) => (counts.or(default), Origin::Wrong(line, why)),
        };
        State {
            value,
            from,
            raw: Some(raw.clone()),
        }
    }

    /// What the reader makes of `raw`, asked with a file of nothing else.
    pub fn reading(&self, raw: &Value, themes: &[String]) -> Result<Value, Wrong> {
        if self.kind == Kind::Theme {
            return match raw.as_str() {
                Some(name) if themes.iter().any(|t| t == name) => Ok(raw.clone()),
                Some(name) => Err(crate::tr!("없는 테마: {name}", "No such theme: {name}").into()),
                None => Err(t("테마의 이름이 아님", "Not the name of a theme")
                    .to_string()
                    .into()),
            };
        }
        let mut file = toml::Table::new();
        match self.key.table {
            None => file.insert(self.key.name.into(), raw.clone()),
            Some(table) => {
                let one = toml::Table::from_iter([(self.key.name.to_string(), raw.clone())]);
                file.insert(table.into(), Value::Table(one))
            }
        };
        let settings = crate::config::settings_of(file)?;
        match settings.warnings.first() {
            Some(why) => Err(Wrong {
                counts: Some(self.now(&settings)),
                why: why.clone(),
            }),
            None => Ok(self.now(&settings)),
        }
    }

    /// `value` as the window shows it.
    pub fn label(&self, value: &Value) -> String {
        if let Kind::Choice(choices) = self.kind {
            let known = choices.iter().find(|c| c.value.toml() == *value);
            if let Some(c) = known {
                return t(c.ko, c.en).to_string();
            }
        }
        plain(value)
    }

    /// What was typed for a number or a colour as a value of the file.
    pub fn typed(&self, typed: &str) -> Result<Value, String> {
        let typed = typed.trim();
        match self.kind {
            Kind::Number { min, max } => typed
                .parse()
                .ok()
                .filter(|n| (min..=max).contains(n))
                .map(Value::Integer)
                .ok_or_else(|| {
                    crate::tr!(
                        "{min}~{max} 사이의 수를 적으세요",
                        "Type a number from {min} to {max}"
                    )
                }),
            Kind::Color => crate::theme::parse_color(typed)
                .map(|_| text(typed))
                .map_err(|_| {
                    t(
                        "색이 아님: red, #AA0000, 0~255",
                        "Not a colour: red, #AA0000, 0 to 255",
                    )
                    .into()
                }),
            _ => Err(String::new()),
        }
    }
}

/// A value without the quotes of the file.
fn plain(value: &Value) -> String {
    match value {
        Value::String(s) => crate::compare_view::sanitize(s),
        other => crate::compare_view::sanitize(&other.to_string()),
    }
}

/// How much is set, for what is not shown: a command may hold a password.
pub fn amount(raw: Option<&Value>) -> String {
    let count = match raw {
        None => return t("없음", "none").into(),
        Some(Value::Array(a)) => a.len(),
        Some(Value::Table(t)) => t.len(),
        Some(_) => return t("정해 둠", "set").into(),
    };
    crate::tr!("{count}개", "{count}")
}

#[cfg(test)]
#[path = "setting_table_tests.rs"]
mod tests;
