//! `config.toml` loading and the settings derived from it (theme, keymap, assoc).
//!
//! Nothing here aborts on bad input: problems become warning strings and the
//! offending part falls back to its default. The config directory is injected
//! so tests never touch the real one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ratatui::style::Color;
use serde::Deserialize;

use crate::assoc::{AssocRule, AssocTable};
use crate::classic::{Column, Columns};
use crate::i18n::{self, Lang};
use crate::icons::{self, IconMode};
use crate::keymap::{self, Keymap, KeysConfig};
use crate::servers::ServerConfig;
use crate::setting_text::{self, Key};
use crate::theme::{self, Theme};
use crate::top_load::LoadStyle;

/// Layout mode; the color comes from the per-mode theme setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Classic,
    Dev,
}

impl Mode {
    /// Key of this mode inside the `[theme]` table.
    pub fn key(self) -> &'static str {
        match self {
            Mode::Classic => "classic",
            Mode::Dev => "dev",
        }
    }

    pub fn toggled(self) -> Mode {
        match self {
            Mode::Classic => Mode::Dev,
            Mode::Dev => Mode::Classic,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub classic: String,
    pub dev: String,
    /// Per-OS default theme for remote panels (`[theme.remote]` table or
    /// `[theme] remote = "same"` / theme name). Read leniently by
    /// [`resolve_remote_theme`].
    pub remote: Option<toml::Value>,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            classic: "mdir".into(),
            dev: "mdir".into(),
            remote: None,
        }
    }
}

impl ThemeConfig {
    pub fn name_for(&self, mode: Mode) -> &str {
        match mode {
            Mode::Classic => &self.classic,
            Mode::Dev => &self.dev,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: ThemeConfig,
    pub keys: KeysConfig,
    pub assoc: Vec<AssocRule>,
    /// `[[preview]]` rules, read leniently by [`crate::preview_hook::resolve`].
    pub preview: Option<toml::Value>,
    /// `[[programs]]` user-registered programs for the companion tools window (`HDIR-468`).
    pub programs: Option<toml::Value>,
    pub servers: Vec<ServerConfig>,
    /// `ko`, `en` or `auto`; see [`crate::i18n`].
    pub lang: Option<String>,
    /// `auto` (default), `nerd` or `none`; see [`crate::icons`].
    pub icons: Option<String>,
    /// `auto` (default), `truecolor` or `256` (string or integer `256`); see [`ColorMode`].
    pub color: Option<toml::Value>,
    /// `auto` (default), `osc52` or `off`; see [`crate::clipboard`].
    pub clipboard: Option<String>,
    /// Optional IDE command opened at the active panel's folder (e.g. `"code"`).
    pub ide: Option<String>,
    /// Optional terminal command opened at the active panel's folder.
    pub terminal: Option<String>,
    /// `true` (default) or `false`: ask before quitting. Read leniently by
    /// [`resolve_confirm_quit`], so a wrong type never costs the rest.
    pub confirm_quit: Option<toml::Value>,
    /// `true` (default) or `false`: the window of a long job opens by
    /// itself. Read like `confirm_quit`.
    pub job_window: Option<toml::Value>,
    /// `true` (default) or `false`: favorites, recent folders and theme that
    /// hdir has on a server, for its panel. Read like `confirm_quit`.
    pub server_config: Option<toml::Value>,
    /// `true` or `false` (default): the panel beside the shell in the other
    /// one's place goes where a `cd` in it goes. Read like `confirm_quit`.
    pub panel_follows_shell: Option<toml::Value>,
    /// The program of the shell in the panel (default: the user's shell).
    pub panel_shell: Option<toml::Value>,
    /// How many lines of earlier output that shell keeps.
    pub panel_shell_lines: Option<toml::Value>,
    /// Reload a panel when its folder changes on disk (default true); see
    /// [`crate::watch`].
    pub auto_refresh: Option<bool>,
    /// `true` (default) or `false`: watch folders on the network too, by
    /// looking at them now and then. Read like `confirm_quit`.
    pub auto_refresh_network: Option<toml::Value>,
    /// The seconds between two looks at such a folder (default 5).
    pub auto_refresh_network_seconds: Option<toml::Value>,
    /// `true` (default) or `false`: the mouse in a terminal. Read like
    /// `confirm_quit`.
    pub mouse: Option<toml::Value>,
    /// `true` (default) or `false`: the start screen. Read like `confirm_quit`.
    pub splash: Option<toml::Value>,
    /// `true` (default) or `false`: the box for a key that arrives as Hangul.
    pub hangul_notice: Option<toml::Value>,
    /// `true` (default) or `false`: colours for the parts of a log line; see
    /// [`crate::logcolor`]. Read like `confirm_quit`.
    pub log_colors: Option<toml::Value>,
    /// `true` (default) or `false`: hide `.env` values in preview and the F3
    /// viewer; see [`crate::envfile`]. Read like `confirm_quit`.
    pub mask_env: Option<toml::Value>,
    /// `true` (default) or `false`: shared server/folder wiki lookup and info
    /// column display; see [`crate::wiki`].
    pub wiki: Option<toml::Value>,
    /// Local wiki folder path (`""` disables local wiki; default `<config_dir>/wiki`).
    pub wiki_dir: Option<toml::Value>,
    /// `true` (default), `"blocks"` or `false`: show picture files as
    /// pictures in the preview; see [`crate::picture`]. Read like
    /// `confirm_quit`.
    pub image_preview: Option<toml::Value>,
    /// `"gui"` (default), `true` or `false`: go back to the last place at
    /// start; see [`crate::restore`]. Read like `confirm_quit`.
    pub restore: Option<toml::Value>,
    /// `true` (default) or `false`: keep a record of failures; see
    /// [`crate::failure_log`]. Read like `confirm_quit`.
    pub failure_log: Option<toml::Value>,
    /// `true` (default) or `false`: keep a journal of what was done; see
    /// [`crate::journal`]. Read like `confirm_quit`.
    pub journal: Option<toml::Value>,
    /// Days the journal keeps a record (default 30).
    pub journal_keep_days: Option<toml::Value>,
    /// Ask nothing of the internet; see [`resolve_offline_mode`].
    pub offline_mode: Option<toml::Value>,
    /// `[columns]`, read leniently by [`resolve_columns`] so a wrong type
    /// there never costs the rest of the config.
    pub columns: Option<toml::Value>,
    /// `[dir_jump]`, read leniently by [`resolve_dir_jump`].
    pub dir_jump: Option<toml::Value>,
    /// `[rsync]`, read leniently by [`resolve_rsync`].
    pub rsync: Option<toml::Value>,
    /// `[ui]`, read leniently by [`resolve_ui`].
    pub ui: Option<toml::Value>,
    /// `[monitor]`, read leniently by [`resolve_monitor`].
    pub monitor: Option<toml::Value>,
    /// `[docker]`, read leniently by [`crate::docker::resolve_docker`].
    pub docker: Option<toml::Value>,
    /// `[services]`, read leniently by [`crate::services::resolve_services`].
    pub services: Option<toml::Value>,
    /// `[update]`, read leniently by [`resolve_update`].
    pub update: Option<toml::Value>,
    /// `[plugins]`, read leniently by [`crate::plugin::prefs::resolve_plugins`].
    pub plugins: Option<toml::Value>,
    /// `[space_notice]`, read leniently by [`crate::space::resolve_space`].
    pub space_notice: Option<toml::Value>,
}

/// `$XDG_CONFIG_HOME/hdir` if set (and non-empty), else `<home>/.config/hdir`.
/// Used on unix including macOS.
pub fn config_dir_from(xdg: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    match xdg.filter(|v| !v.is_empty()) {
        Some(x) => Some(PathBuf::from(x).join(crate::APP_NAME)),
        None => home.map(|h| h.join(".config").join(crate::APP_NAME)),
    }
}

/// Where that is on Windows, seen from the home folder: for a server, whose
/// `%APPDATA%` is not known here.
pub const WINDOWS_CONFIG_BELOW_HOME: &str = "AppData/Roaming/hdir";

/// The folder of the wiki in the config folder.
pub const WIKI_FOLDER: &str = "wiki";

/// The real config directory: `%APPDATA%\hdir` on Windows, else see [`config_dir_from`].
pub fn default_config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        dirs::config_dir().map(|d| d.join(crate::APP_NAME))
    }
    #[cfg(not(windows))]
    {
        config_dir_from(std::env::var_os("XDG_CONFIG_HOME"), dirs::home_dir())
    }
}

/// `COLORTERM` to base the color depth on. Windows Terminal does not set it
/// but handles 24-bit color, so it defaults to `truecolor` there.
pub fn colorterm_value(env: Option<String>, windows: bool) -> Option<String> {
    env.filter(|v| !v.is_empty())
        .or_else(|| windows.then(|| "truecolor".to_string()))
}

pub fn config_file(dir: &Path) -> PathBuf {
    dir.join("config.toml")
}

/// Whether `e`, from opening `path`, says that there is no such file. A link
/// to a file that is gone is there: its drive may come back.
pub fn no_file(path: &Path, e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound && path.symlink_metadata().is_err()
}

/// Why `config.toml` gave no config.
pub enum Unread {
    Io(std::io::Error),
    /// The first line of the parser's message.
    Parse(String),
}

/// Read `<dir>/config.toml`. Missing file or no dir: the defaults.
fn read_config(dir: Option<&Path>) -> Result<Config, Unread> {
    let Some(dir) = dir else {
        return Ok(Config::default());
    };
    let path = config_file(dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if no_file(&path, &e) => return Ok(Config::default()),
        Err(e) => return Err(Unread::Io(e)),
    };
    match toml::from_str::<Config>(&text) {
        Ok(mut c) => {
            number_servers(&mut c.servers, &text);
            Ok(c)
        }
        Err(e) => {
            let msg = e.to_string();
            let first = msg.lines().next().unwrap_or("parse error");
            Err(Unread::Parse(first.to_string()))
        }
    }
}

/// Read `<dir>/config.toml`. Missing file or no dir: defaults, no warning.
/// Unreadable or invalid: defaults plus a warning.
pub fn load_config(dir: Option<&Path>) -> (Config, Vec<String>) {
    or_defaults(dir, read_config(dir))
}

fn or_defaults(dir: Option<&Path>, read: Result<Config, Unread>) -> (Config, Vec<String>) {
    let why = match read {
        Ok(c) => return (c, Vec::new()),
        Err(why) => why,
    };
    // (without a folder there is no file to fail on)
    let path = dir.map(config_file).unwrap_or_default();
    let warning = match why {
        Unread::Io(e) => crate::tr!(
            "config: {} 읽기 실패: {e}",
            "config: could not read {}: {e}",
            path.display()
        ),
        Unread::Parse(first) => crate::tr!(
            "config: {} 해석 실패, 기본값 사용: {first}",
            "config: could not parse {}, using defaults: {first}",
            path.display()
        ),
    };
    (Config::default(), vec![warning])
}

/// Give each `[[servers]]` entry the line it starts on in `text`.
fn number_servers(servers: &mut [ServerConfig], text: &str) {
    if servers.is_empty() {
        return;
    }
    let Ok(doc) = toml_edit::Document::parse(text) else {
        return;
    };
    let spans: Vec<_> = match doc.get("servers") {
        Some(toml_edit::Item::ArrayOfTables(a)) => a.iter().map(|t| t.span()).collect(),
        Some(toml_edit::Item::Value(toml_edit::Value::Array(a))) => {
            a.iter().map(|v| v.span()).collect()
        }
        _ => return,
    };
    for (server, span) in servers.iter_mut().zip(spans) {
        if let Some(before) = span.and_then(|s| text.get(..s.start)) {
            server.line = before.matches('\n').count() + 1;
        }
    }
}

/// The Classic column sets of a session: index 0 is the one `[columns]
/// classic` names (today's layout by default), the rest are `sets` in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSets {
    sets: Vec<Columns>,
}

impl Default for ColumnSets {
    fn default() -> Self {
        ColumnSets {
            sets: vec![Columns::default_set()],
        }
    }
}

impl ColumnSets {
    pub fn len(&self) -> usize {
        self.sets.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// Whether any set shows `col`.
    pub fn uses(&self, col: Column) -> bool {
        self.sets.iter().any(|s| s.list().contains(&col))
    }

    /// Set `i`; the default for an index that is out of range (a reload may
    /// have removed sets).
    pub fn get(&self, i: usize) -> &Columns {
        self.sets.get(i).unwrap_or(&self.sets[0])
    }

    /// The set after `i`, wrapping to the default.
    pub fn next(&self, i: usize) -> usize {
        if i + 1 < self.sets.len() { i + 1 } else { 0 }
    }
}

/// One column list of `[columns]`: unknown and repeated names are dropped
/// and a missing `name` is put in front, each with a warning. `None` when
/// nothing usable is left. `what` names the list in warnings.
fn parse_column_list(
    what: &str,
    names: &[toml::Value],
    warnings: &mut Vec<String>,
) -> Option<Columns> {
    let mut list: Vec<Column> = Vec::new();
    for v in names {
        let Some(text) = v.as_str() else {
            warnings.push(crate::tr!(
                "config: [columns] {what}: 문자열이 아닌 값은 무시",
                "config: [columns] {what}: ignoring a value that is not a string"
            ));
            continue;
        };
        match Column::parse(text) {
            None => warnings.push(crate::tr!(
                "config: [columns] {what}: 알 수 없는 열 '{text}' 무시",
                "config: [columns] {what}: ignoring unknown column '{text}'"
            )),
            Some(c) if list.contains(&c) => warnings.push(crate::tr!(
                "config: [columns] {what}: 열 '{text}' 중복, 무시",
                "config: [columns] {what}: ignoring repeated column '{text}'"
            )),
            Some(c) => list.push(c),
        }
    }
    if list.is_empty() {
        warnings.push(crate::tr!(
            "config: [columns] {what}: 쓸 수 있는 열이 없어 건너뜀",
            "config: [columns] {what}: no usable column, skipped"
        ));
        return None;
    }
    if !list.contains(&Column::Name) {
        warnings.push(crate::tr!(
            "config: [columns] {what}: name 열이 없어 맨 앞에 추가",
            "config: [columns] {what}: no name column, added in front"
        ));
        list.insert(0, Column::Name);
    }
    Some(Columns::new(list))
}

/// Read `[columns]`: `classic = [..]` is the default set and `sets = [[..],
/// ..]` the extra ones the column key cycles through. Anything unusable
/// is skipped with a warning.
pub fn resolve_columns(v: Option<&toml::Value>) -> (ColumnSets, Vec<String>) {
    let mut out = ColumnSets::default();
    let mut warnings = Vec::new();
    let Some(v) = v else {
        return (out, warnings);
    };
    let Some(table) = v.as_table() else {
        warnings.push(crate::tr!(
            "config: columns는 [columns] 표여야 함, 무시",
            "config: columns must be a [columns] table, ignored"
        ));
        return (out, warnings);
    };
    for (key, val) in table {
        match key.as_str() {
            "classic" => match val.as_array() {
                Some(a) => {
                    if let Some(c) = parse_column_list("classic", a, &mut warnings) {
                        out.sets[0] = c;
                    }
                }
                None => warnings.push(crate::tr!(
                    "config: [columns] classic은 문자열 목록이어야 함, 무시",
                    "config: [columns] classic must be a list of names, ignored"
                )),
            },
            "sets" => match val.as_array() {
                Some(list) => {
                    for (i, item) in list.iter().enumerate() {
                        let what = format!("sets[{}]", i + 1);
                        match item.as_array() {
                            Some(a) => {
                                if let Some(c) = parse_column_list(&what, a, &mut warnings) {
                                    out.sets.push(c);
                                }
                            }
                            None => warnings.push(crate::tr!(
                                "config: [columns] {what}은 문자열 목록이어야 함, 무시",
                                "config: [columns] {what} must be a list of names, ignored"
                            )),
                        }
                    }
                }
                None => warnings.push(crate::tr!(
                    "config: [columns] sets는 목록의 목록이어야 함, 무시",
                    "config: [columns] sets must be a list of lists, ignored"
                )),
            },
            other => warnings.push(crate::tr!(
                "config: [columns]의 알 수 없는 키 '{other}' 무시",
                "config: ignoring unknown [columns] key '{other}'"
            )),
        }
    }
    (out, warnings)
}

/// `[dir_jump]`: how the folder jump (Alt+Z) treats zoxide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirJumpConfig {
    /// Read zoxide's database when the program is installed (default on).
    /// Off: zoxide is never looked for or run.
    pub zoxide: bool,
    /// Tell zoxide about the folders you stay in (`zoxide add`). Default
    /// off: it changes the zoxide database, which is the user's own.
    pub update_zoxide: bool,
    /// Keep hdir's own record of visited folders (`visits.toml`). Off: it is
    /// neither written nor read, and the jump lists favorites and zoxide only.
    pub history: bool,
}

impl Default for DirJumpConfig {
    fn default() -> Self {
        DirJumpConfig {
            zoxide: true,
            update_zoxide: false,
            history: true,
        }
    }
}

/// Read `[dir_jump]`; a wrong type or an unknown key is a warning and the
/// default stays.
pub fn resolve_dir_jump(v: Option<&toml::Value>) -> (DirJumpConfig, Vec<String>) {
    let mut out = DirJumpConfig::default();
    let mut warnings = Vec::new();
    let Some(v) = v else {
        return (out, warnings);
    };
    let Some(table) = v.as_table() else {
        warnings.push(crate::tr!(
            "config: dir_jump는 [dir_jump] 표여야 함, 무시",
            "config: dir_jump must be a [dir_jump] table, ignored"
        ));
        return (out, warnings);
    };
    for (key, val) in table {
        let slot = match key.as_str() {
            "zoxide" => &mut out.zoxide,
            "update_zoxide" => &mut out.update_zoxide,
            "history" => &mut out.history,
            other => {
                warnings.push(crate::tr!(
                    "config: [dir_jump]의 알 수 없는 키 '{other}' 무시",
                    "config: ignoring unknown [dir_jump] key '{other}'"
                ));
                continue;
            }
        };
        match val.as_bool() {
            Some(b) => *slot = b,
            None => warnings.push(crate::tr!(
                "config: [dir_jump] {key}는 true/false여야 함, 무시",
                "config: [dir_jump] {key} must be true or false, ignored"
            )),
        }
    }
    (out, warnings)
}

/// `[ui] keyboard_enhancement`: asking the terminal for key release and
/// modifier-only events (kitty keyboard protocol), for the held-modifier key
/// list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyboardMode {
    /// `"auto"` (default): only in terminals known to have it, never in
    /// tmux or screen, and without waiting for an answer.
    #[default]
    Auto,
    /// `true`: ask in any terminal (and wait up to 2 s for the answer).
    On,
    /// `false`: never ask.
    Off,
}

/// `[ui] third_column`: the info column right of the two panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThirdColumn {
    /// `"auto"` (default): shown when the window is wide enough
    /// (`third_column_min_width`).
    #[default]
    Auto,
    /// `true`: shown whenever it fits at all.
    On,
    /// `false`: never.
    Off,
}

/// Width from which `third_column = "auto"` shows the column.
pub const THIRD_COLUMN_MIN_WIDTH: u16 = 180;

/// `[ui]`: how the terminal is driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiConfig {
    pub keyboard_enhancement: KeyboardMode,
    pub third_column: ThirdColumn,
    pub third_column_min_width: u16,
    /// Git status badges in the panel rows (local folders in a repository).
    pub git_status: bool,
    /// The OS and the computer name in front of the Classic F-key bar.
    pub show_host: bool,
    /// The use of processor and memory beside it.
    pub show_load: LoadStyle,
    /// The colours of these cells; `None`: the theme's.
    pub host_fg: Option<Color>,
    pub host_bg: Option<Color>,
    /// The background of a server's name in its panel, by its system.
    pub host_remote: crate::host_name::ServerColors,
    /// Narrower than this shows only the active panel; 0: always two.
    pub single_panel_width: u16,
    /// Without input for so many minutes the load beside the name rests and
    /// network folders are looked at seldom; 0: never.
    pub idle_rest_minutes: u16,
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            keyboard_enhancement: KeyboardMode::default(),
            third_column: ThirdColumn::default(),
            third_column_min_width: THIRD_COLUMN_MIN_WIDTH,
            git_status: true,
            show_host: true,
            show_load: LoadStyle::Spinner,
            host_fg: None,
            host_bg: None,
            host_remote: Default::default(),
            single_panel_width: crate::panels_layout::DEFAULT_SINGLE_WIDTH,
            idle_rest_minutes: crate::idle::REST_MINUTES,
        }
    }
}

/// Read `[ui]`; a wrong type or an unknown key is a warning and the default
/// stays.
pub fn resolve_ui(v: Option<&toml::Value>) -> (UiConfig, Vec<String>) {
    let mut out = UiConfig::default();
    let mut warnings = Vec::new();
    let Some(v) = v else {
        return (out, warnings);
    };
    let Some(table) = v.as_table() else {
        warnings.push(crate::tr!(
            "config: ui는 [ui] 표여야 함, 무시",
            "config: ui must be a [ui] table, ignored"
        ));
        return (out, warnings);
    };
    for (key, val) in table {
        match key.as_str() {
            "keyboard_enhancement" => match val.as_bool() {
                None if val.as_str() == Some("auto") => {
                    out.keyboard_enhancement = KeyboardMode::Auto
                }
                Some(true) => out.keyboard_enhancement = KeyboardMode::On,
                Some(false) => out.keyboard_enhancement = KeyboardMode::Off,
                None => warnings.push(crate::tr!(
                    "config: [ui] keyboard_enhancement는 \"auto\"/true/false여야 함, 무시",
                    "config: [ui] keyboard_enhancement must be \"auto\", true or false, ignored"
                )),
            },
            "third_column" => match val.as_bool() {
                None if val.as_str() == Some("auto") => out.third_column = ThirdColumn::Auto,
                Some(true) => out.third_column = ThirdColumn::On,
                Some(false) => out.third_column = ThirdColumn::Off,
                None => warnings.push(crate::tr!(
                    "config: [ui] third_column은 \"auto\"/true/false여야 함, 무시",
                    "config: [ui] third_column must be \"auto\", true or false, ignored"
                )),
            },
            "third_column_min_width" => match val.as_integer().map(u16::try_from) {
                Some(Ok(n)) if n > 0 => out.third_column_min_width = n,
                _ => warnings.push(crate::tr!(
                    "config: [ui] third_column_min_width는 1~65535 정수여야 함, 무시",
                    "config: [ui] third_column_min_width must be an integer from 1 to 65535, ignored"
                )),
            },
            "single_panel_width" => match val.as_integer().map(u16::try_from) {
                Some(Ok(n)) => out.single_panel_width = n,
                _ => warnings.push(crate::tr!(
                    "config: [ui] single_panel_width는 0~65535 정수여야 함, 무시",
                    "config: [ui] single_panel_width must be an integer from 0 to 65535, ignored"
                )),
            },
            "idle_rest_minutes" => match val.as_integer().map(u16::try_from) {
                Some(Ok(n)) => out.idle_rest_minutes = n,
                _ => warnings.push(crate::tr!(
                    "config: [ui] idle_rest_minutes는 0~65535 정수여야 함, 무시",
                    "config: [ui] idle_rest_minutes must be an integer from 0 to 65535, ignored"
                )),
            },
            "show_host" => match val.as_bool() {
                Some(b) => out.show_host = b,
                None => warnings.push(crate::tr!(
                    "config: [ui] show_host는 true/false여야 함, 무시",
                    "config: [ui] show_host must be true or false, ignored"
                )),
            },
            "show_load" => match (val.as_bool(), val.as_str()) {
                (Some(true), _) | (_, Some("spinner" | "cat")) => out.show_load = LoadStyle::Spinner,
                (_, Some("numbers")) => out.show_load = LoadStyle::Numbers,
                (Some(false), _) => out.show_load = LoadStyle::Off,
                _ => warnings.push(crate::tr!(
                    "config: [ui] show_load는 \"spinner\"/\"numbers\"/true/false여야 함, 무시",
                    "config: [ui] show_load must be \"spinner\", \"numbers\", true or false, ignored"
                )),
            },
            "host_fg" | "host_bg" => {
                let color = val.as_str().ok_or_else(|| {
                    crate::i18n::t("글자(\"red\", \"#AA0000\")여야 함", "must be text (\"red\", \"#AA0000\")")
                        .to_string()
                });
                match color.and_then(crate::theme::parse_color) {
                    Ok(c) if key == "host_fg" => out.host_fg = Some(c),
                    Ok(c) => out.host_bg = Some(c),
                    Err(e) => warnings.push(crate::tr!(
                        "config: [ui] {key} 색을 읽을 수 없음, 무시: {e}",
                        "config: [ui] {key} is not a color, ignored: {e}"
                    )),
                }
            }
            "host_remote" => out.host_remote = resolve_host_remote(val, &mut warnings),
            "git_status" => match val.as_bool() {
                Some(b) => out.git_status = b,
                None => warnings.push(crate::tr!(
                    "config: [ui] git_status는 true/false여야 함, 무시",
                    "config: [ui] git_status must be true or false, ignored"
                )),
            },
            other => warnings.push(crate::tr!(
                "config: [ui]의 알 수 없는 키 '{other}' 무시",
                "config: ignoring unknown [ui] key '{other}'"
            )),
        }
    }
    (out, warnings)
}

pub fn resolve_rsync(v: Option<&toml::Value>) -> (crate::rsync::RsyncConfig, Vec<String>) {
    let mut out = crate::rsync::RsyncConfig::default();
    let mut warnings = Vec::new();
    let Some(v) = v else {
        return (out, warnings);
    };
    let Some(table) = v.as_table() else {
        warnings.push(crate::tr!(
            "config: rsync는 [rsync] 표여야 함, 무시",
            "config: rsync must be an [rsync] table, ignored"
        ));
        return (out, warnings);
    };
    for (key, val) in table {
        match key.as_str() {
            "enabled" | "compress" | "partial" | "respect_gitignore" => match val.as_bool() {
                Some(b) => match key.as_str() {
                    "enabled" => out.enabled = b,
                    "compress" => out.compress = b,
                    "partial" => out.partial = b,
                    "respect_gitignore" => out.respect_gitignore = b,
                    _ => unreachable!(),
                },
                None => warnings.push(crate::tr!(
                    "config: [rsync] {key}는 true/false여야 함, 무시",
                    "config: [rsync] {key} must be true or false, ignored"
                )),
            },
            "exclude" => match val.as_array() {
                Some(arr) => {
                    let mut list = Vec::with_capacity(arr.len());
                    for item in arr {
                        match item.as_str() {
                            Some(s)
                                if !s.is_empty()
                                    && !s.contains('\0')
                                    && !s.contains('\n')
                                    && !s.contains('\r') =>
                            {
                                list.push(s.to_string());
                            }
                            _ => warnings.push(crate::tr!(
                                "config: [rsync] exclude 항목은 비어 있지 않은 문자열이어야 함, 무시",
                                "config: [rsync] exclude entries must be non-empty strings, ignored"
                            )),
                        }
                    }
                    out.exclude = list;
                }
                None => warnings.push(crate::tr!(
                    "config: [rsync] exclude는 문자열 배열이어야 함, 무시",
                    "config: [rsync] exclude must be an array of strings, ignored"
                )),
            },
            other => warnings.push(crate::tr!(
                "config: [rsync]의 알 수 없는 키 '{other}' 무시",
                "config: ignoring unknown [rsync] key '{other}'"
            )),
        }
    }
    (out, warnings)
}

/// `[monitor]`: `command` and `remote_command`, each a string or a list of
/// strings (the programs to try in turn, see [`crate::sysmon`]). Wrong
/// types are warned about and ignored one by one.
pub fn resolve_monitor(v: Option<&toml::Value>) -> (crate::sysmon::MonitorConfig, Vec<String>) {
    let mut out = crate::sysmon::MonitorConfig::default();
    let mut warnings = Vec::new();
    let Some(v) = v else {
        return (out, warnings);
    };
    let Some(table) = v.as_table() else {
        warnings.push(crate::tr!(
            "config: monitor는 [monitor] 표여야 함, 무시",
            "config: monitor must be a [monitor] table, ignored"
        ));
        return (out, warnings);
    };
    for (key, val) in table {
        let slot = match key.as_str() {
            "command" => &mut out.command,
            "remote_command" => &mut out.remote_command,
            other => {
                warnings.push(crate::tr!(
                    "config: [monitor]의 알 수 없는 키 '{other}' 무시",
                    "config: ignoring unknown [monitor] key '{other}'"
                ));
                continue;
            }
        };
        let items: Vec<&toml::Value> = match val {
            toml::Value::Array(a) => a.iter().collect(),
            one => vec![one],
        };
        let mut bad = false;
        for item in items {
            // not trimmed: `my\ ` ends in an escaped space that is part of it
            match item.as_str() {
                Some(s) if !s.trim().is_empty() && !s.contains(['\0', '\n', '\r']) => {
                    slot.push(s.to_string())
                }
                // an empty string is "nothing", not a mistake
                Some(s) if s.trim().is_empty() => {}
                _ => bad = true,
            }
        }
        if bad {
            warnings.push(crate::tr!(
                "config: [monitor] {key}는 문자열 또는 문자열 배열이어야 함, 틀린 항목 무시",
                "config: [monitor] {key} must be a string or an array of strings, bad entries ignored"
            ));
        }
    }
    (out, warnings)
}

/// Read `[update]`; a wrong type or an unknown key is a warning and the
/// default stays.
pub fn resolve_update(v: Option<&toml::Value>) -> (crate::update::UpdateConfig, Vec<String>) {
    let mut out = crate::update::UpdateConfig::default();
    let mut warnings = Vec::new();
    let Some(v) = v else {
        return (out, warnings);
    };
    let Some(table) = v.as_table() else {
        warnings.push(crate::tr!(
            "config: update는 [update] 표여야 함, 무시",
            "config: update must be an [update] table, ignored"
        ));
        return (out, warnings);
    };
    for (key, val) in table {
        match key.as_str() {
            "check" => match val.as_bool() {
                Some(b) => out.check = b,
                None => warnings.push(crate::tr!(
                    "config: [update] check는 true/false여야 함, 무시",
                    "config: [update] check must be true or false, ignored"
                )),
            },
            "interval_hours" => match val.as_integer().map(u64::try_from) {
                Some(Ok(n)) if n > 0 => out.interval_hours = n,
                _ => warnings.push(crate::tr!(
                    "config: [update] interval_hours는 1 이상의 정수여야 함, 무시",
                    "config: [update] interval_hours must be an integer of at least 1, ignored"
                )),
            },
            "notify" => match val.as_str() {
                Some("window") => out.notify = crate::update::Notify::Window,
                Some("status") => out.notify = crate::update::Notify::Status,
                _ => warnings.push(crate::tr!(
                    "config: [update] notify는 \"window\" 또는 \"status\"여야 함, 무시",
                    "config: [update] notify must be \"window\" or \"status\", ignored"
                )),
            },
            other => warnings.push(crate::tr!(
                "config: [update]의 알 수 없는 키 '{other}' 무시",
                "config: ignoring unknown [update] key '{other}'"
            )),
        }
    }
    (out, warnings)
}

#[cfg(test)]
#[test]
fn the_space_notice_is_read_turned_off_and_silent_with_a_broken_config() {
    use crate::space::{SpaceConfig, What};
    let t = tempfile::tempdir().unwrap();
    let settings = || load_settings(Some(t.path()));
    assert_eq!(settings().space, SpaceConfig::default());
    save_space_off(t.path(), &[What::Trash]).unwrap();
    assert!(!settings().space.trash && settings().space.downloads);
    let text = "# 내 것\nlang = \"ko\"\n[space_notice]\ndownloads_gb = 3 # 셋\n";
    std::fs::write(config_file(t.path()), text).unwrap();
    save_space_off(t.path(), &[What::Downloads, What::Disk]).unwrap();
    let s = settings();
    assert_eq!(s.warnings, Vec::<String>::new());
    let want = SpaceConfig {
        downloads: false,
        downloads_gb: 3,
        disk: false,
        ..SpaceConfig::default()
    };
    assert_eq!(s.space, want);
    let now = std::fs::read_to_string(config_file(t.path())).unwrap();
    assert!(now.starts_with(text), "{now}");
    std::fs::write(config_file(t.path()), "[space_notice]\nsurprise = 1\n").unwrap();
    assert!(settings().warnings.iter().any(|w| w.contains("surprise")));
    // (it may be turned off in there)
    std::fs::write(config_file(t.path()), "a = \n").unwrap();
    assert!(!settings().space.any());
}

#[cfg(test)]
#[test]
fn the_plugins_table_is_read_and_a_broken_config_looks_up_nothing() {
    let t = tempfile::tempdir().unwrap();
    let settings = || load_settings(Some(t.path()));
    assert!(settings().plugins.check_updates, "no file");
    std::fs::write(config_file(t.path()), "[plugins]\ncheck_updates = false\n").unwrap();
    assert!(!settings().plugins.check_updates);
    std::fs::write(config_file(t.path()), "[plugins]\nsurprise = 1\n").unwrap();
    assert!(settings().warnings.iter().any(|w| w.contains("surprise")));
    std::fs::write(config_file(t.path()), "a = \n").unwrap();
    assert!(!settings().plugins.check_updates);
}

#[cfg(test)]
#[test]
fn a_config_that_cannot_be_read_asks_no_server() {
    let t = tempfile::tempdir().unwrap();
    let check = || load_settings(Some(t.path())).update.check;
    assert!(check(), "no file");
    std::fs::write(config_file(t.path()), "splash = true\n").unwrap();
    assert!(check());
    // it may say so further down
    std::fs::write(config_file(t.path()), "a = \n[update]\ncheck = false\n").unwrap();
    assert!(!check());
    std::fs::remove_file(config_file(t.path())).unwrap();
    std::fs::create_dir(config_file(t.path())).unwrap();
    assert!(!check());
}

/// Everything derived from the config directory, ready for the app to adopt.
#[derive(Debug, Clone)]
pub struct Settings {
    pub config: Config,
    pub keymap: Keymap,
    /// The leader key menus (`[keys.leader]`); see [`crate::leader`].
    pub leader: crate::leader::Leader,
    pub user_themes: Vec<Theme>,
    pub classic: Theme,
    pub dev: Theme,
    /// Per-OS default theme policy for remote panels (`[theme.remote]` / `theme.remote`).
    pub remote_theme: crate::theme::RemoteThemePolicy,
    pub assoc: AssocTable,
    /// The `[[preview]]` hooks (shared with the preview workers).
    pub preview: std::sync::Arc<crate::preview_hook::PreviewHooks>,
    /// User-registered `[[programs]]` shown in the companion tools window (`HDIR-468`).
    pub programs: Vec<crate::companion::UserProgram>,
    /// Screen language from the config; `None` keeps the startup language.
    pub lang: Option<Lang>,
    /// The `icons` setting; whether it means on is [`crate::nerdfont::resolve`].
    pub icons: IconMode,
    /// The `color` setting: terminal colour depth (`auto`, `truecolor`, `256`).
    pub color: ColorMode,
    /// The `clipboard` setting.
    pub clipboard: crate::clipboard::Mode,
    /// Configured IDE command (trimmed, non-empty).
    pub ide: Option<String>,
    /// Configured terminal command (trimmed, non-empty).
    pub terminal: Option<String>,
    /// The `confirm_quit` setting: ask before the app stops (default on).
    pub confirm_quit: bool,
    /// The `mouse` setting: hdir takes the mouse of the terminal it is in
    /// (default on). The window version has its own.
    pub mouse: bool,
    /// The `job_window` setting: a long job opens its window (default on).
    pub job_window: bool,
    /// The `server_config` setting: what hdir has on a server is used in its
    /// panel (default on).
    pub server_config: bool,
    /// The `panel_follows_shell` setting (default off).
    pub panel_follows_shell: bool,
    /// The `panel_shell` setting (default: the shell hdir finds itself).
    pub panel_shell: Option<OsString>,
    /// The `panel_shell_lines` setting.
    pub panel_shell_lines: usize,
    /// The `failure_log` setting (default on).
    pub failure_log: bool,
    /// The `journal` setting (default on).
    pub journal: bool,
    /// The `journal_keep_days` setting.
    pub journal_keep_days: u32,
    /// The `auto_refresh_network` and `auto_refresh_network_seconds` settings.
    pub network_refresh: crate::watch::NetworkRefresh,
    /// The `offline_mode` setting (default off): this computer has no
    /// internet, or must not ask it anything. Its own network is used.
    /// The `[plugins]` table.
    pub plugins: crate::plugin::prefs::PluginsConfig,
    pub offline: bool,
    /// The `splash` setting: show the start screen at startup (default on).
    pub splash: bool,
    /// The `hangul_notice` setting: say that the Korean input source is on
    /// when a command key arrives as Hangul (default on).
    pub hangul_notice: bool,
    /// The `log_colors` setting: levels, times, addresses … of a log line in
    /// their own colours (default on).
    pub log_colors: bool,
    /// The `mask_env` setting: hide secret `.env` values in preview and F3
    /// viewer by default (default on).
    pub mask_env: bool,
    /// The `wiki` setting: enable server/folder wiki lookup (default on).
    pub wiki: bool,
    /// The `wiki_dir` setting for local folders.
    pub wiki_dir: LocalWikiDir,
    /// The `image_preview` setting: picture files as pictures in the preview
    /// (default on).
    pub image_preview: ImagePreview,
    /// The `restore` setting: which program goes back to the last place.
    pub restore: crate::restore::Mode,
    /// The Classic column sets (`[columns]`).
    pub columns: ColumnSets,
    /// The folder jump's zoxide settings (`[dir_jump]`).
    pub dir_jump: DirJumpConfig,
    /// Optional rsync remote transfer settings (`[rsync]`).
    pub rsync: crate::rsync::RsyncConfig,
    /// How the terminal is driven (`[ui]`).
    pub ui: UiConfig,
    /// The external system monitor to launch (`[monitor]`).
    pub monitor: crate::sysmon::MonitorConfig,
    /// Which container program the Docker pane runs (`[docker]`).
    pub docker: crate::docker::DockerConfig,
    /// Where the Services pane starts (`[services]`).
    pub services: crate::services::ServicesConfig,
    /// The new version check (`[update]`).
    pub update: crate::update::UpdateConfig,
    /// When Downloads, the trash or the disk is spoken of (`[space_notice]`).
    pub space: crate::space::SpaceConfig,
    /// `false`: nothing is told, for the file could not be taken.
    pub space_known: bool,
    /// config, keymap, theme, assoc and column warnings, in that order.
    pub warnings: Vec<String>,
    /// The file is there, but could not be read (not: not be parsed).
    pub unread: bool,
    /// The one of `warnings` that says a reload kept these settings.
    pub kept_note: Option<String>,
}

impl Settings {
    pub fn theme_for(&self, mode: Mode) -> &Theme {
        match mode {
            Mode::Classic => &self.classic,
            Mode::Dev => &self.dev,
        }
    }
}

/// `[ui] host_remote`: `"same"` (the colours of this computer's name), a
/// colour, or a table with one of these for each system. What cannot be read
/// is a warning and keeps the default.
fn resolve_host_remote(
    v: &toml::Value,
    warnings: &mut Vec<String>,
) -> crate::host_name::ServerColors {
    use crate::host_name::ServerColors;
    let mut colors = ServerColors::default();
    let read = |key: &str, v: &toml::Value, warnings: &mut Vec<String>| {
        let read = match v.as_str().map(str::trim) {
            Some(s) if s.eq_ignore_ascii_case("same") => Ok(None),
            Some(s) => crate::theme::parse_color(s).map(Some),
            None => Err(crate::i18n::t(
                "글자(\"red\", \"#AA0000\", \"same\")여야 함",
                "must be text (\"red\", \"#AA0000\", \"same\")",
            )
            .to_string()),
        };
        read.map_err(|e| {
            warnings.push(crate::tr!(
                "config: [ui] {key} 색을 읽을 수 없음, 무시: {e}",
                "config: [ui] {key} is not a color, ignored: {e}"
            ))
        })
        .ok()
    };
    let Some(table) = v.as_table() else {
        return read("host_remote", v, warnings).map_or(colors, ServerColors::all);
    };
    for (os, v) in table {
        let slot = match os.as_str() {
            "linux" => &mut colors.linux,
            "windows" => &mut colors.windows,
            "macos" => &mut colors.macos,
            "bsd" => &mut colors.bsd,
            "other" => &mut colors.other,
            other => {
                warnings.push(crate::tr!(
                    "config: [ui.host_remote]의 알 수 없는 OS '{other}' 무시",
                    "config: [ui.host_remote]: unknown OS '{other}', ignored"
                ));
                continue;
            }
        };
        if let Some(color) = read(&format!("host_remote.{os}"), v, warnings) {
            *slot = color;
        }
    }
    colors
}

/// Parse `[theme] remote = "same" | "<name>"` or `[theme.remote]` per-OS table
/// (`linux`, `windows`, `macos`, `bsd`, `other`). Unknown theme names or keys
/// warn and fall back to the default for that OS.
pub fn resolve_remote_theme(
    raw: Option<&toml::Value>,
    user_themes: &[Theme],
) -> (crate::theme::RemoteThemePolicy, Vec<String>) {
    use crate::theme::{RemoteThemePolicy, RemoteThemeSlot};
    let mut policy = RemoteThemePolicy::default();
    let mut warnings = Vec::new();
    let Some(val) = raw else {
        return (policy, warnings);
    };
    let parse_slot = |key: &str, s: &str, warnings: &mut Vec<String>| -> Option<RemoteThemeSlot> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("same") {
            return Some(RemoteThemeSlot::Same);
        }
        if trimmed.is_empty() {
            warnings.push(crate::tr!(
                "{key}: 빈 테마 이름 (기본값 사용; 끄려면 \"same\")",
                "{key}: empty theme name (using default; use \"same\" to disable)"
            ));
            return None;
        }
        let (_, w) = theme::resolve(trimmed, user_themes);
        if !w.is_empty() {
            warnings.push(crate::tr!(
                "{key}: 알 수 없는 테마 \"{trimmed}\" (기본값 사용)",
                "{key}: unknown theme \"{trimmed}\" (using default)"
            ));
            return None;
        }
        Some(RemoteThemeSlot::Named(trimmed.to_string()))
    };
    match val {
        toml::Value::String(s) => {
            if let Some(slot) = parse_slot("theme.remote", s, &mut warnings) {
                policy = match slot {
                    RemoteThemeSlot::Same => RemoteThemePolicy::all_same(),
                    RemoteThemeSlot::Named(name) => RemoteThemePolicy::all_named(name),
                };
            }
        }
        toml::Value::Table(tbl) => {
            for (k, v) in tbl {
                let target = match k.as_str() {
                    "linux" => &mut policy.linux,
                    "windows" => &mut policy.windows,
                    "macos" => &mut policy.macos,
                    "bsd" => &mut policy.bsd,
                    "other" => &mut policy.other,
                    other => {
                        warnings.push(crate::tr!(
                            "theme.remote.{other}: 알 수 없는 OS 키 (무시함)",
                            "theme.remote.{other}: unknown OS key (ignored)"
                        ));
                        continue;
                    }
                };
                match v.as_str() {
                    Some(s) => {
                        let key = format!("theme.remote.{k}");
                        if let Some(slot) = parse_slot(&key, s, &mut warnings) {
                            *target = slot;
                        }
                    }
                    None => {
                        warnings.push(crate::tr!(
                            "theme.remote.{k}: 문자열 테마 이름 또는 \"same\"이어야 함 (기본값 사용)",
                            "theme.remote.{k}: must be a theme name string or \"same\" (using default)"
                        ));
                    }
                }
            }
        }
        _ => {
            warnings.push(
                crate::i18n::t(
                    "theme.remote: 문자열(\"same\"·테마 이름) 또는 [theme.remote] 표여야 함 (기본값 사용)",
                    "theme.remote: must be a string (\"same\" or theme name) or [theme.remote] table (using default)",
                )
                .into(),
            );
        }
    }
    (policy, warnings)
}

/// The `panel_follows_shell` value, read like `confirm_quit`; off unless set.
fn resolve_panel_follows_shell(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(false),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: panel_follows_shell은 true 또는 false여야 함, 기본값(false) 사용",
            "config: panel_follows_shell must be true or false, using the default (false)"
        )),
    }
}

/// The `panel_shell` value: the name of a program or its whole path (`~/` is
/// the home folder). A relative path is not taken: it would be a file in the
/// folder the shell starts in, which is any folder the user looks at.
fn resolve_panel_shell(value: Option<&toml::Value>) -> Result<Option<OsString>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let program = value.as_str().filter(|s| !s.trim().is_empty());
    let program = program.map(crate::places::expand_tilde);
    let taken = program.filter(|p| p.is_absolute() || p.components().count() == 1 && named(p));
    match taken {
        Some(p) => Ok(Some(p.into_os_string())),
        None => Err(crate::tr!(
            "config: panel_shell은 셸의 이름이나 전체 경로여야 함, 평소의 셸 사용",
            "config: panel_shell must be the name of a shell or its whole path, using your usual shell"
        )),
    }
}

/// A name, not `.`, `..`, `C:` or one that ends in a separator.
fn named(path: &Path) -> bool {
    path.file_name() == Some(path.as_os_str())
}

/// The `panel_shell_lines` value.
fn resolve_panel_shell_lines(value: Option<&toml::Value>) -> Result<usize, String> {
    use crate::shellpane::screen::{MAX_SCROLLBACK, SCROLLBACK};
    let Some(value) = value else {
        return Ok(SCROLLBACK);
    };
    let lines = value.as_integer().and_then(|n| usize::try_from(n).ok());
    lines.filter(|n| *n <= MAX_SCROLLBACK).ok_or_else(|| {
        crate::tr!(
            "config: panel_shell_lines는 0~{MAX_SCROLLBACK} 정수여야 함, 기본값({SCROLLBACK}) 사용",
            "config: panel_shell_lines must be an integer from 0 to {MAX_SCROLLBACK}, using the default ({SCROLLBACK})"
        )
    })
}

/// The `auto_refresh_network` value, read like `confirm_quit`.
fn resolve_auto_refresh_network(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: auto_refresh_network는 true 또는 false여야 함, 기본값(true) 사용",
            "config: auto_refresh_network must be true or false, using the default (true)"
        )),
    }
}

/// The `auto_refresh_network_seconds` value.
fn resolve_network_seconds(value: Option<&toml::Value>) -> Result<std::time::Duration, String> {
    let default = crate::watch::NetworkRefresh::default().start;
    let Some(value) = value else {
        return Ok(default);
    };
    let max = crate::watch::NET_MAX.as_secs();
    let secs = value.as_integer().and_then(|n| u64::try_from(n).ok());
    secs.filter(|n| (2..=max).contains(n))
        .map(std::time::Duration::from_secs)
        .ok_or_else(|| {
            let default = default.as_secs();
            crate::tr!(
                "config: auto_refresh_network_seconds는 2~{max} 정수여야 함, 기본값({default}) 사용",
                "config: auto_refresh_network_seconds must be an integer from 2 to {max}, using the default ({default})"
            )
        })
}

/// The `job_window` value, read like `confirm_quit`.
fn resolve_job_window(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: job_window는 true 또는 false여야 함, 기본값(true) 사용",
            "config: job_window must be true or false, using the default (true)"
        )),
    }
}

/// The `server_config` value, read like `confirm_quit`.
fn resolve_server_config(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: server_config는 true 또는 false여야 함, 기본값(true) 사용",
            "config: server_config must be true or false, using the default (true)"
        )),
    }
}

/// `failure_log` of a config that could not be taken whole (a wrong type
/// elsewhere): off only if it says so, or if nothing of the file can be read.
fn failure_log_in_broken(dir: &Path) -> bool {
    on_in_broken(dir, "failure_log")
}

/// [`failure_log_in_broken`] for the switch `key`.
fn on_in_broken(dir: &Path, key: &str) -> bool {
    std::fs::read_to_string(config_file(dir))
        .ok()
        .and_then(|text| toml::from_str::<toml::Table>(&text).ok())
        .is_some_and(|t| t.get(key) != Some(&toml::Value::Boolean(false)))
}

/// The text of a file that need not be UTF-8: UTF-16 where it says so, as
/// Windows PowerShell writes what is sent to a file, or else with what cannot
/// be read replaced (a comment in another encoding spoils the file, not the
/// lines in plain letters).
fn any_text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    let unit: fn([u8; 2]) -> u16 = match bytes {
        [0xFF, 0xFE, ..] => u16::from_le_bytes,
        [0xFE, 0xFF, ..] => u16::from_be_bytes,
        _ => return String::from_utf8_lossy(bytes),
    };
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| unit(*b)).collect();
    String::from_utf16_lossy(&units).into()
}

/// `offline_mode` of a config that could not be taken whole, or not even be
/// parsed: on where a line of it may mean so. `None`: it cannot be read.
pub(crate) fn offline_in_broken(dir: &Path) -> Option<bool> {
    let path = config_file(dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if no_file(&path, &e) => return Some(false),
        Err(_) => return None,
    };
    let text = any_text(&bytes);
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    // (UTF-16 that does not say so, or no text at all)
    if text.contains('\0') {
        return Some(true);
    }
    if let Ok(table) = toml::from_str::<toml::Table>(text) {
        let on = resolve_offline_mode(table.get("offline_mode"));
        return Some(on.unwrap_or(true));
    }
    let on = text
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("offline_mode"))
        .filter_map(|l| l.trim_start().strip_prefix('='))
        .any(|value| !value.trim_start().starts_with("false"));
    Some(on)
}

/// Why nothing is asked of the internet, `what` being left undone.
pub(crate) fn offline_msg(what: &str) -> String {
    crate::tr!(
        "오프라인 모드(offline_mode)라 {what}",
        "Offline mode (offline_mode): {what}"
    )
}

/// The `offline_mode` value: absent means off. Whoever wrote it wants nothing
/// to go out, so anything but a boolean is a warning (the `Err`) and on.
fn resolve_offline_mode(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(false),
        Some(toml::Value::Boolean(on)) => Ok(*on),
        Some(_) => Err(crate::tr!(
            "config: offline_mode는 true 또는 false여야 함, true로 봄",
            "config: offline_mode must be true or false, taken as true"
        )),
    }
}

/// The `failure_log` value, read like `confirm_quit`.
fn resolve_failure_log(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(on)) => Ok(*on),
        Some(_) => Err(crate::tr!(
            "config: failure_log는 true 또는 false여야 함, 기본값(true) 사용",
            "config: failure_log must be true or false, using the default (true)"
        )),
    }
}

/// The `journal` value, read like `confirm_quit`.
fn resolve_journal(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(on)) => Ok(*on),
        Some(_) => Err(crate::tr!(
            "config: journal은 true 또는 false여야 함, 기본값(true) 사용",
            "config: journal must be true or false, using the default (true)"
        )),
    }
}

/// The most days the journal can be told to keep.
pub const MAX_JOURNAL_DAYS: u32 = 3650;

/// The `journal_keep_days` value.
fn resolve_journal_keep_days(value: Option<&toml::Value>) -> Result<u32, String> {
    let default = crate::journal::KEEP_DAYS;
    let Some(value) = value else {
        return Ok(default);
    };
    let days = value.as_integer().and_then(|n| u32::try_from(n).ok());
    days.filter(|n| (1..=MAX_JOURNAL_DAYS).contains(n))
        .ok_or_else(|| {
            crate::tr!(
                "config: journal_keep_days는 1~{MAX_JOURNAL_DAYS} 정수여야 함, 기본값({default}) 사용",
                "config: journal_keep_days must be an integer from 1 to {MAX_JOURNAL_DAYS}, using the default ({default})"
            )
        })
}

/// The `confirm_quit` value: absent means on; anything but a boolean is a
/// warning (the `Err`) and the default stays.
fn resolve_confirm_quit(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: confirm_quit은 true 또는 false여야 함, 기본값(true) 사용",
            "config: confirm_quit must be true or false, using the default (true)"
        )),
    }
}

/// The `mouse` value, read the same way.
fn resolve_mouse(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: mouse는 true 또는 false여야 함, 기본값(true) 사용",
            "config: mouse must be true or false, using the default (true)"
        )),
    }
}

/// The `splash` value, read the same way.
fn resolve_splash(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: splash는 true 또는 false여야 함, 기본값(true) 사용",
            "config: splash must be true or false, using the default (true)"
        )),
    }
}

/// The `hangul_notice` value, read the same way.
fn resolve_hangul_notice(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: hangul_notice는 true 또는 false여야 함, 기본값(true) 사용",
            "config: hangul_notice must be true or false, using the default (true)"
        )),
    }
}

/// The `log_colors` value, read the same way.
fn resolve_log_colors(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: log_colors는 true 또는 false여야 함, 기본값(true) 사용",
            "config: log_colors must be true or false, using the default (true)"
        )),
    }
}

/// The `mask_env` value, read the same way.
fn resolve_mask_env(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: mask_env는 true 또는 false여야 함, 기본값(true) 사용",
            "config: mask_env must be true or false, using the default (true)"
        )),
    }
}

/// Where local panels read wiki pages (`wiki_dir` in `config.toml`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LocalWikiDir {
    /// `<config_dir>/wiki` when `config_dir` is present.
    #[default]
    Default,
    /// Explicitly disabled (`wiki_dir = ""`).
    Disabled,
    /// Explicit absolute (or `~/`-expanded) folder path.
    Custom(PathBuf),
}

impl LocalWikiDir {
    /// Effective local wiki directory given `config_dir`.
    pub fn resolve(&self, config_dir: Option<&Path>) -> Option<PathBuf> {
        match self {
            LocalWikiDir::Default => config_dir.map(|d| d.join(WIKI_FOLDER)),
            LocalWikiDir::Disabled => None,
            LocalWikiDir::Custom(p) => Some(p.clone()),
        }
    }
}

fn resolve_wiki(value: Option<&toml::Value>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(toml::Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(crate::tr!(
            "config: wiki는 true 또는 false여야 함, 기본값(true) 사용",
            "config: wiki must be true or false, using the default (true)"
        )),
    }
}

fn resolve_local_wiki_dir(value: Option<&toml::Value>) -> Result<LocalWikiDir, String> {
    let Some(value) = value else {
        return Ok(LocalWikiDir::Default);
    };
    let Some(raw) = value.as_str() else {
        return Err(crate::tr!(
            "config: wiki_dir는 경로 문자열 또는 \"\"여야 함, 로컬 위키 끔",
            "config: wiki_dir must be a path string or \"\", local wiki disabled"
        ));
    };
    if raw.is_empty() {
        return Ok(LocalWikiDir::Disabled);
    }
    if raw.chars().any(char::is_control) {
        return Err(crate::tr!(
            "config: wiki_dir에 제어문자가 들어 있음, 로컬 위키 끔",
            "config: wiki_dir contains control characters, local wiki disabled"
        ));
    }
    let expanded = if raw == "~" {
        dirs::home_dir()
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| {
        if cfg!(windows) {
            raw.strip_prefix(r"~\")
        } else {
            None
        }
    }) {
        dirs::home_dir().map(|h| h.join(rest))
    } else {
        Some(PathBuf::from(raw))
    };
    match expanded.filter(|p| p.is_absolute()) {
        Some(p) => Ok(LocalWikiDir::Custom(p)),
        None => Err(crate::tr!(
            "config: wiki_dir는 절대 경로, ~/ 경로, 또는 \"\"여야 함, 로컬 위키 끔",
            "config: wiki_dir must be an absolute path, ~/ path, or \"\", local wiki disabled"
        )),
    }
}

/// What the preview does with a picture file (`image_preview`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ImagePreview {
    /// A picture, in real pixels where the terminal can.
    #[default]
    On,
    /// Half blocks only.
    Blocks,
    /// The text line.
    Off,
}

/// Terminal colour mode from `config.toml`'s `color` setting (HDIR-534).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorMode {
    /// Follow `COLORTERM` (and Windows default truecolor).
    #[default]
    Auto,
    /// Always emit 24-bit RGB colours (useful over SSH when `COLORTERM` is not forwarded).
    Truecolor,
    /// Map RGB colours down to the xterm-256 palette.
    Color256,
}

/// Resolve top-level `color = "auto" | "truecolor" | "256"` (also accepts
/// unquoted integer `256` and empty string `""` as `auto`).
pub fn resolve_color(value: Option<&toml::Value>) -> Result<ColorMode, String> {
    match value {
        None => Ok(ColorMode::Auto),
        Some(toml::Value::Integer(256)) => Ok(ColorMode::Color256),
        Some(toml::Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(ColorMode::Auto),
            "truecolor" => Ok(ColorMode::Truecolor),
            "256" => Ok(ColorMode::Color256),
            other => {
                let mut shown: String = other.chars().take(32).collect();
                if other.chars().count() > 32 {
                    shown.push('…');
                }
                Err(crate::tr!(
                    "config: 알 수 없는 color 값 {:?} (\"auto\", \"truecolor\", \"256\" 중 하나), 기본값(\"auto\") 사용",
                    "config: unknown color {:?} (expected \"auto\", \"truecolor\" or \"256\"), using the default (\"auto\")",
                    shown
                ))
            }
        },
        Some(_) => Err(crate::tr!(
            "config: color는 \"auto\", \"truecolor\", \"256\" 중 하나여야 함, 기본값(\"auto\") 사용",
            "config: color must be \"auto\", \"truecolor\" or \"256\", using the default (\"auto\")"
        )),
    }
}

/// The `image_preview` value.
fn resolve_image_preview(value: Option<&toml::Value>) -> Result<ImagePreview, String> {
    match value {
        None => Ok(ImagePreview::On),
        Some(toml::Value::Boolean(true)) => Ok(ImagePreview::On),
        Some(toml::Value::Boolean(false)) => Ok(ImagePreview::Off),
        Some(toml::Value::String(s)) if s == "blocks" => Ok(ImagePreview::Blocks),
        Some(_) => Err(crate::tr!(
            "config: image_preview는 true, \"blocks\", false 중 하나여야 함, 기본값(true) 사용",
            "config: image_preview must be true, \"blocks\" or false, using the default (true)"
        )),
    }
}

pub fn load_settings(dir: Option<&Path>) -> Settings {
    settings_from(dir, read_config(dir))
}

/// [`load_settings`] for a reload while hdir runs: a file that is there but
/// can not be read or parsed gives `Err`, and the settings in force are to
/// stay. So does a folder whose drive is gone, where the file only seems not
/// to be there.
pub fn reload_settings(dir: Option<&Path>) -> Result<Settings, Unread> {
    let config = read_config(dir)?;
    // (asked after the read: the drive may go while it is under way)
    if let Some(dir) = dir.filter(|d| crate::start_files::is_lost(d)) {
        let gone = std::fs::metadata(dir).err();
        return Err(Unread::Io(
            gone.unwrap_or_else(|| std::io::ErrorKind::NotFound.into()),
        ));
    }
    Ok(settings_from(dir, Ok(config)))
}

/// What a file that says `table` comes to, without the themes of a folder.
/// An error: it could not be taken at all.
pub(crate) fn settings_of(table: toml::Table) -> Result<Settings, String> {
    // (by way of the text: from the table a date would pass for a text)
    let text = toml::to_string(&table).map_err(|e| e.to_string())?;
    let config = toml::from_str(&text).map_err(|e| e.message().to_string())?;
    Ok(settings_from(None, Ok(config)))
}

fn settings_from(dir: Option<&Path>, read: Result<Config, Unread>) -> Settings {
    let unread = matches!(read, Err(Unread::Io(_)));
    let (config, mut warnings) = or_defaults(dir, read);
    // (nothing but a file that cannot be read warns there)
    let broken = !warnings.is_empty();
    let lang = match config.lang.as_deref().map(i18n::parse_setting) {
        Some(Ok(l)) => l,
        Some(Err(e)) => {
            warnings.push(format!("config: {e}"));
            None
        }
        None => None,
    };
    let icons = match config.icons.as_deref().map(icons::parse_setting) {
        Some(Ok(m)) => m,
        Some(Err(e)) => {
            warnings.push(format!("config: {e}"));
            IconMode::Auto
        }
        None => IconMode::Auto,
    };
    let color = match resolve_color(config.color.as_ref()) {
        Ok(m) => m,
        Err(w) => {
            warnings.push(w);
            ColorMode::Auto
        }
    };
    let clipboard = match config
        .clipboard
        .as_deref()
        .map(crate::clipboard::parse_setting)
    {
        Some(Ok(m)) => m,
        Some(Err(e)) => {
            warnings.push(format!("config: {e}"));
            crate::clipboard::Mode::Auto
        }
        None => crate::clipboard::Mode::Auto,
    };
    let ide = config
        .ide
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let terminal = config
        .terminal
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let confirm_quit = match resolve_confirm_quit(config.confirm_quit.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            true
        }
    };
    let mouse = resolve_mouse(config.mouse.as_ref()).unwrap_or_else(|w| {
        warnings.push(w);
        true
    });
    let job_window = match resolve_job_window(config.job_window.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            true
        }
    };
    let server_config = match resolve_server_config(config.server_config.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            true
        }
    };
    let panel_follows_shell = match resolve_panel_follows_shell(config.panel_follows_shell.as_ref())
    {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            false
        }
    };
    let panel_shell = resolve_panel_shell(config.panel_shell.as_ref()).unwrap_or_else(|w| {
        warnings.push(w);
        None
    });
    let lines = resolve_panel_shell_lines(config.panel_shell_lines.as_ref());
    let panel_shell_lines = lines.unwrap_or_else(|w| {
        warnings.push(w);
        crate::shellpane::screen::SCROLLBACK
    });
    let mut network_refresh = crate::watch::NetworkRefresh::default();
    match resolve_auto_refresh_network(config.auto_refresh_network.as_ref()) {
        Ok(on) => network_refresh.enabled = on,
        Err(w) => warnings.push(w),
    }
    match resolve_network_seconds(config.auto_refresh_network_seconds.as_ref()) {
        Ok(start) => network_refresh.start = start,
        Err(w) => warnings.push(w),
    }
    let mut offline = match resolve_offline_mode(config.offline_mode.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            true
        }
    };
    let mut failure_log = match resolve_failure_log(config.failure_log.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            true
        }
    };
    let mut journal = resolve_journal(config.journal.as_ref()).unwrap_or_else(|w| {
        warnings.push(w);
        true
    });
    let journal_keep_days = resolve_journal_keep_days(config.journal_keep_days.as_ref())
        .unwrap_or_else(|w| {
            warnings.push(w);
            crate::journal::KEEP_DAYS
        });
    let splash = match resolve_splash(config.splash.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            true
        }
    };
    let hangul_notice = match resolve_hangul_notice(config.hangul_notice.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            true
        }
    };
    let log_colors = match resolve_log_colors(config.log_colors.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            true
        }
    };
    let mask_env = match resolve_mask_env(config.mask_env.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            true
        }
    };
    let wiki = match resolve_wiki(config.wiki.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            true
        }
    };
    let wiki_dir = match resolve_local_wiki_dir(config.wiki_dir.as_ref()) {
        Ok(d) => d,
        Err(w) => {
            warnings.push(w);
            LocalWikiDir::Disabled
        }
    };
    let image_preview = match resolve_image_preview(config.image_preview.as_ref()) {
        Ok(on) => on,
        Err(w) => {
            warnings.push(w);
            ImagePreview::On
        }
    };
    let restore = match crate::restore::resolve_setting(config.restore.as_ref()) {
        Ok(m) => m,
        Err(w) => {
            warnings.push(w);
            crate::restore::Mode::default()
        }
    };
    let (keymap, w) = keymap::build(&config.keys);
    warnings.extend(w);
    let (leader, w) = crate::leader::build(&config.keys, &keymap);
    warnings.extend(w);
    let (user_themes, w) = match dir {
        Some(d) => theme::load_user_themes(&d.join("themes")),
        None => (Vec::new(), Vec::new()),
    };
    warnings.extend(w);
    let (classic, w) = theme::resolve(&config.theme.classic, &user_themes);
    warnings.extend(w);
    let (dev, w) = if config.theme.dev == config.theme.classic {
        (classic.clone(), Vec::new())
    } else {
        theme::resolve(&config.theme.dev, &user_themes)
    };
    warnings.extend(w);
    let (remote_theme, w) = resolve_remote_theme(config.theme.remote.as_ref(), &user_themes);
    warnings.extend(w);
    let (assoc, w) = AssocTable::from_rules(config.assoc.clone());
    warnings.extend(w);
    let (preview, w) = crate::preview_hook::resolve(config.preview.as_ref());
    warnings.extend(w);
    let preview = std::sync::Arc::new(preview);
    let (programs, w) = crate::companion::resolve_programs(config.programs.as_ref());
    warnings.extend(w);
    let (columns, w) = resolve_columns(config.columns.as_ref());
    warnings.extend(w);
    let (dir_jump, w) = resolve_dir_jump(config.dir_jump.as_ref());
    warnings.extend(w);
    let (rsync, w) = resolve_rsync(config.rsync.as_ref());
    warnings.extend(w);
    let (ui, w) = resolve_ui(config.ui.as_ref());
    warnings.extend(w);
    let (monitor, w) = resolve_monitor(config.monitor.as_ref());
    warnings.extend(w);
    let (docker, w) = crate::docker::resolve_docker(config.docker.as_ref());
    warnings.extend(w);
    let (services, w) = crate::services::resolve_services(config.services.as_ref());
    warnings.extend(w);
    let (mut plugins, w) = crate::plugin::prefs::resolve_plugins(config.plugins.as_ref());
    warnings.extend(w);
    let (mut update, w) = resolve_update(config.update.as_ref());
    let (mut space, odd) = crate::space::resolve_space(config.space_notice.as_ref());
    warnings.extend(odd);
    // (it may be turned off in there)
    if broken {
        space = crate::space::SpaceConfig::off();
    }
    update.check &= !broken;
    plugins.check_updates &= !broken;
    if broken {
        failure_log = dir.is_some_and(failure_log_in_broken);
        journal = dir.is_some_and(|d| on_in_broken(d, "journal"));
        offline = dir.is_some_and(|d| offline_in_broken(d).unwrap_or(true));
    }
    warnings.extend(w);
    Settings {
        config,
        keymap,
        leader,
        user_themes,
        classic,
        dev,
        remote_theme,
        assoc,
        preview,
        programs,
        lang,
        icons,
        color,
        clipboard,
        ide,
        terminal,
        confirm_quit,
        mouse,
        job_window,
        server_config,
        panel_follows_shell,
        panel_shell,
        panel_shell_lines,
        failure_log,
        journal,
        journal_keep_days,
        network_refresh,
        offline,
        splash,
        hangul_notice,
        log_colors,
        mask_env,
        wiki,
        wiki_dir,
        image_preview,
        restore,
        columns,
        dir_jump,
        rsync,
        ui,
        plugins,
        monitor,
        docker,
        services,
        update,
        space,
        space_known: !broken,
        warnings,
        unread,
        kept_note: None,
    }
}

/// Status-line text for startup/reload warnings: the first one plus "(외 N개)".
pub fn warning_summary(warnings: &[String]) -> Option<String> {
    let first = warnings.first()?;
    Some(match warnings.len() - 1 {
        0 => crate::tr!("설정 경고: {first}", "Config warning: {first}"),
        n => crate::tr!(
            "설정 경고: {first} (외 {n}개)",
            "Config warning: {first} (+{n} more)"
        ),
    })
}

/// Set `theme.<key> = "<name>"` in `text`; everything else in it stays as it
/// is. An error (unparsable file, `theme` not a table) means that nothing is
/// to be written.
pub fn set_theme_in_text(text: &str, key: &'static str, name: &str) -> Result<String, String> {
    let name = toml::Value::String(name.into());
    setting_text::changed(text, Key::of("theme", key), Some(&name))
}

/// [`write_atomic`] to the file that a symlinked `path` leads to: the link of
/// a dotfiles folder stays.
pub(crate) fn write_through(path: &Path, text: &str) -> Result<(), String> {
    write_atomic(&real_config_path(path)?, text)
}

/// Resolve a symlinked `config.toml` to its real file so a save replaces the
/// target and leaves the link intact.
pub(crate) fn real_config_path(path: &Path) -> Result<PathBuf, String> {
    #[cfg(unix)]
    // SAFETY: geteuid has no preconditions and cannot fail.
    return real_path_as(path, unsafe { libc::geteuid() });
    #[cfg(windows)]
    followed(path)
}

/// [`real_config_path`] for the user `euid`. Root goes exactly where the
/// links that were looked at lead: asked again, they could be others.
#[cfg(unix)]
pub(crate) fn real_path_as(path: &Path, euid: u32) -> Result<PathBuf, String> {
    if euid != 0 {
        return followed(path);
    }
    let real = walked(path, euid)?;
    if path.is_symlink() && !real.parent().is_some_and(Path::is_dir) {
        return Err(leads_nowhere(path, &real));
    }
    Ok(real)
}

/// Where `path` leads, looking at every link on the way, also those of the
/// folders. What is missing is taken as it is written.
#[cfg(unix)]
fn walked(path: &Path, euid: u32) -> Result<PathBuf, String> {
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;
    let parts = |p: &Path| -> Vec<std::ffi::OsString> {
        let parts = p.components().rev().filter_map(|c| match c {
            Component::Normal(p) => Some(p.to_owned()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        });
        parts.collect()
    };
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let mut at = PathBuf::from("/");
    let mut rest = parts(&path);
    let mut links = 0;
    while let Some(part) = rest.pop() {
        if part == ".." {
            // (as the system: not out of what is no folder)
            if !at.is_dir() {
                return Err(leads_nowhere(&path, &at));
            }
            at.pop();
            continue;
        }
        let next = at.join(&part);
        let meta = match next.symlink_metadata() {
            Ok(m) if m.is_symlink() => m,
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", next.display()));
            }
            _ => {
                at = next;
                continue;
            }
        };
        // who owns the folder can put any link of root's there
        let folder = at.metadata().map_err(|e| e.to_string())?;
        links += 1;
        if links > MAX_LINKS {
            return Err(too_many_links(&path));
        }
        let trusted = |m: &std::fs::Metadata| crate::platform::may_follow_link(euid, m.uid());
        if !trusted(&meta) || !trusted(&folder) {
            return Err(crate::tr!(
                "{}: 다른 사용자가 만든 링크라 root로는 따라가지 않음",
                "{}: root does not follow a link that another user made",
                next.display()
            ));
        }
        let target = std::fs::read_link(&next).map_err(|e| e.to_string())?;
        if target.is_absolute() {
            at = PathBuf::from("/");
        }
        rest.extend(parts(&target));
    }
    Ok(at)
}

fn leads_nowhere(path: &Path, real: &Path) -> String {
    crate::tr!(
        "{}: 링크가 가리키는 폴더가 없음: {}",
        "{}: the folder its link leads to is missing: {}",
        path.display(),
        real.display()
    )
}

fn too_many_links(path: &Path) -> String {
    crate::tr!(
        "{}: 링크가 너무 많이 이어짐",
        "{}: too many links in a row",
        path.display()
    )
}

fn not_lost(dir: &Path) -> Result<(), String> {
    let is_lost = crate::start_files::is_lost(dir);
    // a link to nowhere, not a drive
    #[cfg(unix)]
    if is_lost {
        let gone = |d: &&Path| d.is_symlink() && !d.exists();
        if let Some(link) = dir.ancestors().find(gone) {
            let to = std::fs::read_link(link).unwrap_or_default();
            return Err(leads_nowhere(link, &to));
        }
    }
    if is_lost {
        return Err(crate::tr!(
            "{}: 드라이브가 빠져 있음",
            "{}: its drive is not there",
            dir.display()
        ));
    }
    Ok(())
}

/// Make the config folder for a save, but not where its drive is missing.
/// Blocking.
pub(crate) fn make_dir(dir: &Path) -> Result<(), String> {
    make_as(dir, false)
}

/// Make hdir's folder in the cache, for this user alone: whichever part of
/// hdir makes it, ssh's control sockets go there too, and need that (see
/// [`crate::session::ensure_control_dir`]). Blocking.
pub(crate) fn make_cache_dir(dir: &Path) -> Result<(), String> {
    make_as(dir, true)
}

fn make_as(dir: &Path, private: bool) -> Result<(), String> {
    not_lost(dir)?;
    crate::platform::make_dirs(&real_dir(dir)?, private).map_err(|e| e.to_string())
}

/// The config folder to write in: for root where its links were seen to lead.
pub(crate) fn real_dir(dir: &Path) -> Result<PathBuf, String> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    #[cfg(unix)]
    if let euid @ 0 = unsafe { libc::geteuid() } {
        return walked(dir, euid);
    }
    Ok(dir.to_path_buf())
}

/// As many links as the system follows.
const MAX_LINKS: usize = 40;

/// Where `path` leads, over as many links as it takes.
fn followed(path: &Path) -> Result<PathBuf, String> {
    let mut real = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        if !real.is_symlink() {
            // (without its folder the drive is gone: the file may come back)
            if real == path || real.parent().is_some_and(Path::is_dir) {
                return Ok(real);
            }
            return Err(leads_nowhere(path, &real));
        }
        match std::fs::canonicalize(&real) {
            Ok(p) => return Ok(p),
            // Dangling link: the file it points to can be created.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let target = std::fs::read_link(&real).map_err(|e| {
                    crate::tr!(
                        "{} 링크 읽기 실패: {e}",
                        "could not read link {}: {e}",
                        real.display()
                    )
                })?;
                real = real.parent().map_or(target.clone(), |p| p.join(&target));
            }
            Err(e) => {
                return Err(crate::tr!(
                    "{} 경로 확인 실패: {e}",
                    "could not resolve {}: {e}",
                    path.display()
                ));
            }
        }
    }
    Err(too_many_links(path))
}

/// Write `text` to `real` via an exclusively created sibling temp file
/// (0600 on unix, never a fixed name, never follows a symlink), give it the
/// existing file's permissions, then atomically replace.
pub(crate) fn write_atomic(real: &Path, text: &str) -> Result<(), String> {
    write_atomic_bytes(real, text.as_bytes())
}

/// [`write_atomic`] of what need not be text.
pub(crate) fn write_atomic_bytes(real: &Path, bytes: &[u8]) -> Result<(), String> {
    write_atomic_bytes_if(real, bytes, || true).map(drop)
}

/// [`write_atomic_bytes_if`] with explicit permissions for a newly created
/// file: `private_if_new = true` keeps `0600` (secrets), `false` uses standard
/// `0644` (e.g. `.gitignore`, `.env.example`). Existing files always keep
/// their current permissions via `same_access`.
pub(crate) fn write_atomic_bytes_with(
    real: &Path,
    bytes: &[u8],
    private_if_new: bool,
    still: impl FnOnce() -> bool,
) -> Result<bool, String> {
    let folder = real.parent().unwrap_or(Path::new("."));
    let heir = crate::platform::Heir::of(folder);
    write_atomic_bytes_as(real, bytes, heir, private_if_new, still)
}

/// [`write_atomic_bytes`], unless `still` says no once the new file is written:
/// `false` then, and `real` is left as it is.
pub(crate) fn write_atomic_bytes_if(
    real: &Path,
    bytes: &[u8],
    still: impl FnOnce() -> bool,
) -> Result<bool, String> {
    write_atomic_bytes_with(real, bytes, true, still)
}

/// A new private file beside `real`, to be written and renamed over it.
fn new_temp(real: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    (0..16)
        .find_map(|_| {
            let tmp = crate::fs_ops::temp_sibling(real);
            match crate::platform::create_private_file(&tmp) {
                Ok(f) => Some(Ok((tmp, f))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .unwrap_or_else(|| {
            Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                crate::i18n::t(
                    "임시 파일 이름을 정하지 못함",
                    "Could not pick a temporary file name",
                ),
            ))
        })
}

/// Fill the private file `file` just made at `path`, which stays the owner's
/// to read and write only, whatever the umask took (on Windows: whatever its
/// folder hands down). Nothing is written when that cannot be seen to.
fn fill_private(
    path: &Path,
    file: &mut std::fs::File,
    bytes: &[u8],
    heir: &crate::platform::Heir,
) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    crate::platform::keep_to_owner(path)?;
    file.write_all(bytes)?;
    heir.give(file);
    file.sync_all()
}

/// Atomically put `bytes` at `real` for the owner alone, whatever the rights of
/// a file there were; a link there is replaced, never written through. `false`:
/// `still` said no once the new file was written.
pub(crate) fn write_owner_only(
    real: &Path,
    bytes: &[u8],
    still: impl FnOnce() -> bool,
) -> Result<bool, String> {
    let err = |e: std::io::Error| crate::tr!("저장 실패: {e}", "Save failed: {e}");
    let heir = crate::platform::Heir::of(real.parent().unwrap_or(Path::new(".")));
    let (tmp, mut file) = new_temp(real).map_err(err)?;
    let result = (|| {
        fill_private(&tmp, &mut file, bytes, &heir)?;
        drop(file);
        if !still() {
            std::fs::remove_file(&tmp)?;
            return Ok(false);
        }
        crate::platform::rename_saved(&tmp, real)?;
        Ok(true)
    })();
    result.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        err(e)
    })
}

/// A new file at `path` for the owner alone; nothing that is there, a link
/// included, is touched.
pub(crate) fn create_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let heir = crate::platform::Heir::of(path.parent().unwrap_or(Path::new(".")));
    let mut file = crate::platform::create_private_file(path)?;
    fill_private(path, &mut file, bytes, &heir).inspect_err(|_| {
        let _ = std::fs::remove_file(path);
    })
}

fn write_atomic_bytes_as(
    real: &Path,
    bytes: &[u8],
    heir: crate::platform::Heir,
    private_if_new: bool,
    still: impl FnOnce() -> bool,
) -> Result<bool, String> {
    use std::io::Write;
    let err = |e: std::io::Error| crate::tr!("저장 실패: {e}", "Save failed: {e}");
    let (tmp, mut file) = new_temp(real).map_err(err)?;
    let result = (|| {
        crate::platform::keep_rules(&tmp, real)?;
        file.write_all(bytes)?;
        if let Ok(meta) = std::fs::metadata(real) {
            crate::platform::same_access(&file, &meta)?;
        } else {
            if !private_if_new {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
                }
            }
            heir.give(&file);
        }
        file.sync_all()?;
        drop(file);
        if !still() {
            std::fs::remove_file(&tmp)?;
            return Ok(false);
        }
        crate::platform::rename_saved(&tmp, real)?;
        Ok(true)
    })();
    result.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        err(e)
    })
}

/// The text of a config.toml that [`create_starter`] makes: comments only,
/// so it changes nothing until a line is uncommented.
pub fn starter_text() -> String {
    let (what, readme, how) = (
        crate::i18n::t(
            "hdir 설정 파일. 편집기를 닫으면 hdir가 다시 읽습니다.",
            "The hdir config file. hdir reads it again when the editor closes.",
        ),
        crate::i18n::t(
            "모든 설정은 README의 \"설정\" 절을 보세요.",
            "Every setting is in the \"설정\" (settings) section of the README.",
        ),
        crate::i18n::t(
            "쓰려는 줄의 맨 앞 \"# \"을 지우세요.",
            "Remove the leading \"# \" of a line to use it.",
        ),
    );
    let (jless, fx) = (
        crate::i18n::t("jless로 보기", "View with jless"),
        crate::i18n::t("fx로 보기", "View with fx"),
    );
    format!(
        r#"# {what}
# {readme}
# {how}

# [theme]
# classic = "dark"

# [keys.bind]
# copy = ["F5", "Ctrl+J"]

# [[assoc]]
# ext = ["json"]
# cmd = "jless {{}}"
# name = "{jless}"

# [[assoc]]
# ext = ["json"]
# cmd = "fx {{}}"
# name = "{fx}"
"#
    )
}

/// Make `<dir>/config.toml` (and the folder) with [`starter_text`], private as
/// the other files hdir writes there and owned as they are ([`Heir`]): the
/// path of the file made. `None` when something is at that path already, a
/// link included: it is neither followed nor written. Blocking.
///
/// [`Heir`]: crate::platform::Heir
pub fn create_starter(dir: &Path) -> Result<Option<PathBuf>, String> {
    // (first: a file that is there needs nothing of its folder)
    if std::fs::symlink_metadata(config_file(dir)).is_ok() {
        return Ok(None);
    }
    make_dir(dir)?;
    let real = real_dir(dir)?;
    let heir = crate::platform::Heir::of(&real);
    create_starter_as(&config_file(&real), heir, &starter_text())
}

/// The same for the deploy recipes: an example, all of it a comment.
pub fn create_recipes(dir: &Path) -> Result<Option<PathBuf>, String> {
    let name = crate::recipes::FILE;
    if std::fs::symlink_metadata(dir.join(name)).is_ok() {
        return Ok(None);
    }
    make_dir(dir)?;
    let real = real_dir(dir)?;
    let heir = crate::platform::Heir::of(&real);
    create_starter_as(&real.join(name), heir, &crate::recipe_text::starter())
}

fn create_starter_as(
    file: &Path,
    heir: crate::platform::Heir,
    text: &str,
) -> Result<Option<PathBuf>, String> {
    use std::io::Write;
    let failed = |e: std::io::Error| {
        crate::tr!(
            "{} 생성 실패: {e}",
            "could not create {}: {e}",
            file.display()
        )
    };
    let mut made = match crate::platform::create_private_file(file) {
        Ok(f) => f,
        // (Windows says something else for a folder in the way)
        Err(_) if std::fs::symlink_metadata(file).is_ok() => return Ok(None),
        Err(e) => return Err(failed(e)),
    };
    if let Err(e) = made.write_all(text.as_bytes()) {
        let _ = std::fs::remove_file(file);
        return Err(failed(e));
    }
    heir.give(&made);
    Ok(Some(file.to_path_buf()))
}

/// Persist `theme.<mode> = name` into `<dir>/config.toml` (created if missing;
/// a symlinked file is edited in place at its target).
pub fn save_theme(dir: &Path, mode: Mode, name: &str) -> Result<(), String> {
    save_setting(dir, |text| set_theme_in_text(text, mode.key(), name))
}

/// Persist `offline_mode = true` as [`save_theme`] does a theme.
pub fn save_offline(dir: &Path) -> Result<(), String> {
    save_setting(dir, set_offline_in_text)
}

/// Make the change of the settings window in `<dir>/config.toml`, unless that
/// says something else there than the window showed.
pub fn save_value(dir: &Path, change: &crate::setting_view::Change) -> Result<(), String> {
    let key = change.key;
    let set = |text: &str| {
        let text = setting_text::Text::parse(text).map_err(|e| e.to_string())?;
        if text.value(key) != change.shown.as_ref() {
            return Err(crate::tr!(
                "그사이 파일의 {key}이(가) 바뀜, 다시 읽었으니 보고 고르세요",
                "{key} was changed in the file meanwhile; it was read again, look and pick"
            ));
        }
        text.with(key, change.value.as_ref())
    };
    if change.stays() {
        // (nothing to write, but the window may show an old value)
        return set(&read_text(dir)?).map(drop);
    }
    save_setting(dir, set)
}

/// Turn off the notices about `whats` in `[space_notice]`.
pub fn save_space_off(dir: &Path, whats: &[crate::space::What]) -> Result<(), String> {
    let off = toml::Value::Boolean(false);
    save_setting(dir, |text| {
        whats.iter().try_fold(text.to_string(), |text, what| {
            setting_text::changed(&text, Key::of("space_notice", what.key()), Some(&off))
        })
    })
}

/// The text of `<dir>/config.toml`, empty where there is no file.
pub(crate) fn read_text(dir: &Path) -> Result<String, String> {
    let path = config_file(dir);
    let failed = |e: std::io::Error| {
        crate::tr!(
            "{} 읽기 실패: {e}",
            "could not read {}: {e}",
            path.display()
        )
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(e) if no_file(&path, &e) => not_lost(dir).map(|()| String::new()),
        Err(e) => Err(failed(e)),
    }
}

/// `text` of a config.toml with the offline mode on, everything else in it as
/// it was.
fn set_offline_in_text(text: &str) -> Result<String, String> {
    let on = toml::Value::Boolean(true);
    setting_text::changed(text, Key::top("offline_mode"), Some(&on))
}

/// One write of config.toml by this program at a time: each reads the file,
/// changes its own line and writes all of it.
static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// So often is a config.toml read anew that another program wrote meanwhile.
const SAVE_TRIES: usize = 5;

/// Write what `change` makes of the text of `<dir>/config.toml`. What an
/// editor or another hdir saves in between is not overwritten: `change` is
/// asked again with that.
fn save_setting(dir: &Path, change: impl Fn(&str) -> Result<String, String>) -> Result<(), String> {
    let _alone = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let path = config_file(dir);
    // `None`: there is no file
    let read = |real: &Path| match std::fs::read_to_string(real) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(crate::tr!(
            "{} 읽기 실패: {e}",
            "could not read {}: {e}",
            real.display()
        )),
    };
    for _ in 0..SAVE_TRIES {
        let real = real_config_path(&path)?;
        let existing = read(&real)?;
        let updated = change(existing.as_deref().unwrap_or_default())?;
        if let Some(parent) = real.parent() {
            make_dir(parent).map_err(|e| {
                crate::tr!(
                    "{} 생성 실패: {e}",
                    "could not create {}: {e}",
                    parent.display()
                )
            })?;
        }
        let still = || read(&real).is_ok_and(|now| now == existing);
        if write_atomic_bytes_if(&real, updated.as_bytes(), still)? {
            return Ok(());
        }
    }
    Err(crate::tr!(
        "{}: 다른 프로그램이 계속 고치고 있어 저장하지 못함",
        "{} was not saved: another program keeps changing it",
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_cfg(dir: &Path, text: &str) {
        fs::write(config_file(dir), text).unwrap();
    }

    #[test]
    fn server_entries_keep_their_line() {
        let d = tempfile::tempdir().unwrap();
        let write = |t: &str| std::fs::write(config_file(d.path()), t).unwrap();
        write("# 서버\n[[servers]]\nhost = \"a\"\n\n[[servers]]\nname = \"b\"\nhost = \"b\"\n");
        let (c, w) = load_config(Some(d.path()));
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.servers.iter().map(|s| s.line).collect::<Vec<_>>(), [2, 5]);
        write("servers = [\n  { host = \"a\" },\n  { host = \"b\" },\n]\n");
        let (c, _) = load_config(Some(d.path()));
        assert_eq!(c.servers.iter().map(|s| s.line).collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    #[cfg(windows)]
    fn a_windows_server_is_looked_at_where_hdir_on_windows_keeps_its_files() {
        let home = dirs::home_dir().unwrap();
        // (it may have been moved on this computer)
        if !dirs::config_dir().unwrap().starts_with(&home) {
            return;
        }
        assert_eq!(
            default_config_dir().unwrap(),
            home.join(WINDOWS_CONFIG_BELOW_HOME.replace('/', "\\"))
        );
    }

    #[test]
    fn config_dir_prefers_xdg_then_home_dot_config() {
        assert_eq!(
            config_dir_from(Some("/x/cfg".into()), Some("/home/u".into())),
            Some(PathBuf::from("/x/cfg/hdir"))
        );
        assert_eq!(
            config_dir_from(None, Some("/home/u".into())),
            Some(PathBuf::from("/home/u/.config/hdir"))
        );
        // empty XDG_CONFIG_HOME counts as unset
        assert_eq!(
            config_dir_from(Some("".into()), Some("/home/u".into())),
            Some(PathBuf::from("/home/u/.config/hdir"))
        );
        assert_eq!(config_dir_from(None, None), None);
    }

    #[test]
    fn defaults_are_mdir_for_both_modes() {
        let c = Config::default();
        assert_eq!(c.theme.classic, "mdir");
        assert_eq!(c.theme.dev, "mdir");
        assert!(c.assoc.is_empty() && c.servers.is_empty());
    }

    #[test]
    fn missing_file_gives_defaults_without_warning() {
        let tmp = tempfile::tempdir().unwrap();
        let (c, w) = load_config(Some(tmp.path()));
        assert!(w.is_empty());
        assert_eq!(c.theme, ThemeConfig::default());
        let (_, w) = load_config(None);
        assert!(w.is_empty());
    }

    #[test]
    fn a_key_can_be_written_as_a_mac_calls_it() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(
            tmp.path(),
            "[keys.bind]\nhelp = [\"Opt+F11\", \"Option+F12\"]\n",
        );
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        for code in [KeyCode::F(11), KeyCode::F(12)] {
            assert_eq!(
                s.keymap.lookup(
                    crate::keymap::Context::Panel,
                    &KeyEvent::new(code, KeyModifiers::ALT)
                ),
                Some(crate::keymap::Action::Help)
            );
        }
    }

    #[test]
    fn leader_key_beside_a_leader_table_keeps_the_other_bindings() {
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(
            tmp.path(),
            "[keys]\nleader_key = \",\"\n[keys.bind]\nhelp = [\"Ctrl+J\"]\n[keys.leader]\nk = \"undo\"\n",
        );
        let (c, w) = load_config(Some(tmp.path()));
        assert!(w.is_empty(), "{w:?}");
        assert!(c.keys.bind.contains_key("help"), "the bindings survived");
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.leader.keys, vec![',']);
        assert!(s.leader.panel.get('k').is_some());
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(
            s.keymap.lookup(
                crate::keymap::Context::Panel,
                &ratatui::crossterm::event::KeyEvent::new(
                    ratatui::crossterm::event::KeyCode::Char('j'),
                    ratatui::crossterm::event::KeyModifiers::CONTROL
                )
            ),
            Some(crate::keymap::Action::Help)
        );
    }

    #[test]
    fn a_plain_leader_value_warns_instead_of_setting_the_key() {
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(tmp.path(), "[keys]\nleader = \";\"\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.leader.is_leader('\\'), "the default key stays");
        assert!(
            s.warnings.iter().any(|w| w.contains("leader_key")),
            "{:?}",
            s.warnings
        );
    }

    #[test]
    fn parses_all_sections() {
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(
            tmp.path(),
            r#"
[theme]
classic = "dark"
dev = "light"
[keys]
preset = "vim"
[keys.bind]
copy = ["c"]
[[assoc]]
ext = ["md"]
cmd = "$EDITOR {}"
[[servers]]
name = "prod"
host = "prod-web"
theme = "mdir-red"
"#,
        );
        let (c, w) = load_config(Some(tmp.path()));
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.theme.classic, "dark");
        assert_eq!(c.theme.name_for(Mode::Dev), "light");
        assert_eq!(c.keys.preset.as_deref(), Some("vim"));
        assert_eq!(c.assoc.len(), 1);
        assert_eq!(c.servers[0].name.as_deref(), Some("prod"));
    }

    #[test]
    fn preview_rules_load_into_settings_and_bad_ones_warn_after_assoc() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_settings(Some(tmp.path())).preview.is_empty());
        write_cfg(
            tmp.path(),
            r#"
[[assoc]]
cmd = "x {}"
[[preview]]
ext = ["json"]
cmd = "jq -C . {file}"
timeout_ms = 1500
[[preview]]
ext = ["bad"]
"#,
        );
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.preview.len(), 1);
        let h = s.preview.find(std::path::Path::new("/a/b.JSON")).unwrap();
        assert_eq!(h.timeout(), std::time::Duration::from_millis(1500));
        let joined = s.warnings.join("\n");
        assert!(joined.contains("preview"), "{joined}");
        assert!(joined.find("assoc").unwrap() < joined.find("preview").unwrap());
    }

    #[test]
    fn partial_theme_table_keeps_other_default() {
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(tmp.path(), "[theme]\ndev = \"dark\"\n");
        let (c, w) = load_config(Some(tmp.path()));
        assert!(w.is_empty());
        assert_eq!(
            (c.theme.classic.as_str(), c.theme.dev.as_str()),
            ("mdir", "dark")
        );
    }

    #[test]
    fn parse_error_gives_defaults_and_one_warning() {
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(tmp.path(), "[theme\nclassic = ");
        let (c, w) = load_config(Some(tmp.path()));
        assert_eq!(c.theme, ThemeConfig::default());
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("config.toml"), "{}", w[0]);
    }

    #[test]
    fn settings_collect_warnings_from_every_source_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(
            tmp.path(),
            r#"
[theme]
classic = "nope"
[keys.bind]
frobnicate = "F5"
[[assoc]]
cmd = "x {}"
"#,
        );
        fs::create_dir(tmp.path().join("themes")).unwrap();
        fs::write(tmp.path().join("themes/bad.toml"), "[colors\n").unwrap();
        let s = load_settings(Some(tmp.path()));
        let joined = s.warnings.join("\n");
        assert!(s.warnings.len() >= 4, "{joined}");
        let pos = |needle: &str| {
            joined
                .find(needle)
                .unwrap_or_else(|| panic!("{needle}: {joined}"))
        };
        assert!(pos("frobnicate") < pos("bad"));
        assert!(pos("bad") < pos("nope"));
        assert!(pos("nope") < pos("assoc"));
        assert_eq!(s.classic.name, "mdir", "unknown theme falls back to mdir");
    }

    #[test]
    fn settings_resolve_user_theme_and_keymap() {
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(
            tmp.path(),
            "[theme]\nclassic = \"mine\"\ndev = \"dark\"\n[keys.bind]\ncopy = [\"c\"]\n",
        );
        fs::create_dir(tmp.path().join("themes")).unwrap();
        fs::write(
            tmp.path().join("themes/mine.toml"),
            "base = \"mdir\"\n[colors]\nbg = \"#112233\"\n",
        )
        .unwrap();
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(s.classic.name, "mine");
        assert_eq!(s.dev.name, "dark");
        assert_eq!(s.theme_for(Mode::Classic).name, "mine");
        assert_eq!(s.user_themes.len(), 1);
        let ev = ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char('c'),
            ratatui::crossterm::event::KeyModifiers::NONE,
        );
        assert_eq!(
            s.keymap.lookup(keymap::Context::Panel, &ev),
            Some(keymap::Action::Copy)
        );
    }

    #[test]
    fn auto_refresh_network_defaults_and_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let s = load_settings(Some(tmp.path()));
        assert!(s.network_refresh.enabled);
        assert_eq!(s.network_refresh.start.as_secs(), 5);
        write_cfg(
            tmp.path(),
            "auto_refresh_network = false\nauto_refresh_network_seconds = 30\n",
        );
        let s = load_settings(Some(tmp.path()));
        assert!(!s.network_refresh.enabled);
        assert_eq!(s.network_refresh.start.as_secs(), 30);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        for good in [2, 120] {
            write_cfg(
                tmp.path(),
                &format!("auto_refresh_network_seconds = {good}\n"),
            );
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.network_refresh.start.as_secs(), good);
        }
    }

    #[test]
    fn auto_refresh_network_bad_values_warn_and_keep_the_default() {
        let tmp = tempfile::tempdir().unwrap();
        for bad in ["1", "0", "-5", "121", "\"10\"", "2.5"] {
            write_cfg(
                tmp.path(),
                &format!("auto_refresh_network_seconds = {bad}\nsplash = false\n"),
            );
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.network_refresh.start.as_secs(), 5, "{bad}");
            assert!(!s.splash, "the rest is kept");
            let said = |w: &String| w.contains("auto_refresh_network_seconds");
            assert!(s.warnings.iter().any(said), "{bad}: {:?}", s.warnings);
        }
        write_cfg(tmp.path(), "auto_refresh_network = \"no\"\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.network_refresh.enabled);
        assert!(
            s.warnings
                .iter()
                .any(|w| w.contains("auto_refresh_network"))
        );
    }

    #[test]
    fn auto_refresh_setting_defaults_to_unset_and_reads_a_bool() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(load_settings(Some(tmp.path())).config.auto_refresh, None);
        write_cfg(tmp.path(), "auto_refresh = false\n");
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.config.auto_refresh, Some(false));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        write_cfg(tmp.path(), "auto_refresh = true\n");
        assert_eq!(
            load_settings(Some(tmp.path())).config.auto_refresh,
            Some(true)
        );
    }

    #[test]
    fn clipboard_setting_defaults_to_auto_is_read_and_a_bad_one_warns() {
        use crate::clipboard::Mode;
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(load_settings(Some(tmp.path())).clipboard, Mode::Auto);
        assert_eq!(load_settings(None).clipboard, Mode::Auto);
        write_cfg(tmp.path(), "clipboard = \"osc52\"\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(s.clipboard, Mode::Osc52);
        write_cfg(tmp.path(), "clipboard = \"off\"\n");
        assert_eq!(load_settings(Some(tmp.path())).clipboard, Mode::Off);
        write_cfg(tmp.path(), "clipboard = \"yes\"\n");
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.clipboard, Mode::Auto);
        assert!(
            s.warnings.iter().any(|w| w.contains("yes")),
            "{:?}",
            s.warnings
        );
    }

    #[test]
    fn rsync_setting_defaults_reads_and_warns_on_bad_values() {
        let tmp = tempfile::tempdir().unwrap();
        let def = load_settings(Some(tmp.path())).rsync;
        assert!(!def.enabled);
        assert!(def.compress && def.partial && !def.respect_gitignore);
        assert!(def.exclude.is_empty());

        write_cfg(
            tmp.path(),
            "[rsync]\nenabled = true\ncompress = false\npartial = true\nrespect_gitignore = true\nexclude = [\"node_modules\", \".git\"]\n",
        );
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert!(
            s.rsync.enabled && !s.rsync.compress && s.rsync.partial && s.rsync.respect_gitignore
        );
        assert_eq!(s.rsync.exclude, vec!["node_modules", ".git"]);

        write_cfg(
            tmp.path(),
            "[rsync]\nenabled = \"yes\"\nunknown = 1\nexclude = [\"ok\", \"bad\\rpat\"]\n",
        );
        let s = load_settings(Some(tmp.path()));
        assert!(!s.rsync.enabled);
        assert_eq!(s.rsync.exclude, vec!["ok"]);
        assert_eq!(s.warnings.len(), 3, "{:?}", s.warnings);
    }

    #[test]
    fn docker_setting_is_one_program_and_bad_values_warn() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(load_settings(Some(tmp.path())).docker.command, None);
        write_cfg(tmp.path(), "[docker]\ncommand = \"podman\"\n");
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.docker.command.as_deref(), Some("podman"));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        write_cfg(tmp.path(), "[docker]\ncommand = [\"a\", \"b\"]\n");
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.docker.command, None);
        assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
    }

    #[test]
    fn monitor_setting_reads_a_string_or_a_list_and_warns_on_bad_values() {
        let tmp = tempfile::tempdir().unwrap();
        let def = load_settings(Some(tmp.path())).monitor;
        assert!(def.command.is_empty() && def.remote_command.is_empty());

        write_cfg(
            tmp.path(),
            "[monitor]\ncommand = \"btop --utf-force\"\nremote_command = [\"htop\", \"top\"]\n",
        );
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(s.monitor.command, vec!["btop --utf-force"]);
        assert_eq!(s.monitor.remote_command, vec!["htop", "top"]);

        write_cfg(
            tmp.path(),
            "[monitor]\ncommand = 3\nremote_command = [\"ok\", 1, \" \"]\nunknown = true\n",
        );
        let s = load_settings(Some(tmp.path()));
        assert!(s.monitor.command.is_empty());
        assert_eq!(s.monitor.remote_command, vec!["ok"]);
        assert_eq!(s.warnings.len(), 3, "{:?}", s.warnings);

        // an escaped trailing space is part of the word, not padding
        write_cfg(tmp.path(), "[monitor]\ncommand = [\"my\\\\ \", \"  \"]\n");
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.monitor.command, vec!["my\\ "]);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);

        write_cfg(tmp.path(), "monitor = \"btop\"\n");
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.monitor, Default::default());
        assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
    }

    #[test]
    fn ide_and_terminal_settings_are_trimmed_and_empty_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.ide, None);
        assert_eq!(s.terminal, None);
        write_cfg(tmp.path(), "ide = \"  cursor  \"\nterminal = \"   \"\n");
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.ide.as_deref(), Some("cursor"));
        assert_eq!(s.terminal, None);
        write_cfg(tmp.path(), "terminal = \"wezterm start --cwd {dir}\"\n");
        assert_eq!(
            load_settings(Some(tmp.path())).terminal.as_deref(),
            Some("wezterm start --cwd {dir}")
        );
    }

    #[test]
    fn icons_setting_defaults_to_auto_is_read_and_a_bad_one_warns() {
        use crate::icons::IconMode;
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(load_settings(Some(tmp.path())).icons, IconMode::Auto);
        assert_eq!(load_settings(None).icons, IconMode::Auto);

        write_cfg(tmp.path(), "icons = \"nerd\"\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(s.icons, IconMode::Nerd);

        write_cfg(tmp.path(), "icons = \"none\"\n");
        assert_eq!(load_settings(Some(tmp.path())).icons, IconMode::None);

        write_cfg(tmp.path(), "icons = \"auto\"\n");
        assert_eq!(load_settings(Some(tmp.path())).icons, IconMode::Auto);

        write_cfg(tmp.path(), "icons = \"emoji\"\n");
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.icons, IconMode::Auto);
        assert!(
            s.warnings.iter().any(|w| w.contains("emoji")),
            "{:?}",
            s.warnings
        );
    }

    #[test]
    fn the_mouse_is_on_unless_turned_off_and_a_bad_one_warns() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_settings(None).mouse);
        for (text, on, warned) in [
            ("mouse = false\n", false, false),
            ("mouse = true\n", true, false),
            ("mouse = \"off\"\n", true, true),
        ] {
            write_cfg(tmp.path(), text);
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.mouse, on, "{text}");
            assert_eq!(s.warnings.iter().any(|w| w.contains("mouse")), warned);
        }
    }

    #[test]
    fn panel_follows_shell_is_off_unless_set_and_a_bad_one_warns() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!load_settings(None).panel_follows_shell);
        write_cfg(tmp.path(), "panel_follows_shell = true\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.panel_follows_shell && s.warnings.is_empty());
        write_cfg(tmp.path(), "panel_follows_shell = \"on\"\n");
        let s = load_settings(Some(tmp.path()));
        assert!(!s.panel_follows_shell);
        assert!(s.warnings.iter().any(|w| w.contains("panel_follows_shell")));
    }

    #[test]
    fn the_shell_of_the_panel_is_a_name_or_a_whole_path() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(load_settings(None).panel_shell, None);
        let whole = if cfg!(windows) {
            "C:\\Tools\\fish.exe"
        } else {
            "/opt/tools/bin/fish"
        };
        for good in ["fish", "pwsh.exe", whole] {
            write_cfg(tmp.path(), &format!("panel_shell = '{good}'\n"));
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.panel_shell, Some(good.into()));
            assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        }
        for bad in [
            "''",
            "' '",
            "'.'",
            "'..'",
            "'./fish'",
            "'bin/fish'",
            "'fish/'",
            "1",
        ] {
            write_cfg(tmp.path(), &format!("panel_shell = {bad}\n"));
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.panel_shell, None, "{bad}");
            assert!(
                s.warnings.iter().any(|w| w.contains("panel_shell")),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_lines_the_panel_shell_keeps_are_read_and_a_bad_number_warns() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(load_settings(None).panel_shell_lines, 2000);
        for (good, lines) in [("0", 0), ("500", 500), ("10000", 10_000)] {
            write_cfg(tmp.path(), &format!("panel_shell_lines = {good}\n"));
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.panel_shell_lines, lines);
            assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        }
        for bad in ["10001", "-1", "'500'", "5.5"] {
            write_cfg(tmp.path(), &format!("panel_shell_lines = {bad}\n"));
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.panel_shell_lines, 2000, "{bad}");
            assert!(
                s.warnings.iter().any(|w| w.contains("panel_shell_lines")),
                "{bad}"
            );
        }
    }

    #[test]
    fn server_config_defaults_to_on_is_read_and_a_bad_one_warns() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_settings(Some(tmp.path())).server_config);
        write_cfg(tmp.path(), "server_config = false\n");
        let s = load_settings(Some(tmp.path()));
        assert!(!s.server_config && s.warnings.is_empty());
        write_cfg(tmp.path(), "server_config = \"no\"\nicons = \"nerd\"\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.server_config);
        assert!(s.warnings.iter().any(|w| w.contains("server_config")));
        assert_eq!(s.config.icons.as_deref(), Some("nerd"));
    }

    #[test]
    fn job_window_defaults_to_on_is_read_and_a_bad_one_warns() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_settings(Some(tmp.path())).job_window);
        assert!(load_settings(None).job_window);
        write_cfg(tmp.path(), "job_window = false\n");
        let s = load_settings(Some(tmp.path()));
        assert!(!s.job_window && s.warnings.is_empty(), "{:?}", s.warnings);
        for bad in ["\"off\"", "0", "[]"] {
            write_cfg(
                tmp.path(),
                &format!("job_window = {bad}\nicons = \"nerd\"\n"),
            );
            let s = load_settings(Some(tmp.path()));
            assert!(s.job_window, "{bad}: stays on");
            assert!(
                s.warnings.iter().any(|w| w.contains("job_window")),
                "{bad}: {:?}",
                s.warnings
            );
            assert_eq!(s.config.icons.as_deref(), Some("nerd"), "{bad}");
        }
    }

    #[test]
    fn failure_log_defaults_to_on_is_read_and_a_bad_one_warns() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_settings(Some(tmp.path())).failure_log);
        assert!(load_settings(None).failure_log);
        write_cfg(tmp.path(), "failure_log = false\n");
        let s = load_settings(Some(tmp.path()));
        assert!(!s.failure_log && s.warnings.is_empty(), "{:?}", s.warnings);
        for bad in ["\"off\"", "0"] {
            write_cfg(
                tmp.path(),
                &format!("failure_log = {bad}\nicons = \"nerd\"\n"),
            );
            let s = load_settings(Some(tmp.path()));
            assert!(s.failure_log, "{bad}: stays on");
            assert!(s.warnings.iter().any(|w| w.contains("failure_log")));
            assert_eq!(s.icons, crate::icons::IconMode::Nerd);
        }
        // a bad line elsewhere does not turn it off; a `false` there does
        for (text, on) in [
            ("lang = 3\n", true),
            ("lang = 3\nfailure_log = true\n", true),
            ("lang = 3\nfailure_log = false\n", false),
            // nothing can be read: what the user wants is not known
            ("failure_log = false\n]", false),
            ("]", false),
        ] {
            write_cfg(tmp.path(), text);
            let s = load_settings(Some(tmp.path()));
            assert!(!s.warnings.is_empty(), "{text}");
            assert_eq!(s.failure_log, on, "{text}");
        }
    }

    #[test]
    fn a_new_theme_leaves_the_comment_above_it() {
        for (before, after) in [
            (
                "[theme]\n# 밝은 곳\nclassic  = \"dark\" # 밤\n# 개발\ndev = \"dark\"\n",
                "[theme]\n# 밝은 곳\nclassic  = \"light\" # 밤\n# 개발\ndev = \"dark\"\n",
            ),
            (
                "# 테마\ntheme.classic = \"dark\"\n",
                "# 테마\ntheme.classic = \"light\"\n",
            ),
        ] {
            assert_eq!(
                set_theme_in_text(before, "classic", "light").unwrap(),
                after
            );
        }
    }

    #[test]
    fn turning_the_offline_mode_on_leaves_the_rest_of_the_file() {
        for (before, after) in [
            ("", "offline_mode = true\n"),
            (
                "# mine\n[theme]\ndev = \"dark\" # so\n",
                "offline_mode = true\n\n# mine\n[theme]\ndev = \"dark\" # so\n",
            ),
            (
                "lang = \"ko\"\n# offline_mode = false\n",
                "offline_mode = true\n\nlang = \"ko\"\n# offline_mode = false\n",
            ),
            (
                "# 폐쇄망\nlang = \"ko\"\noffline_mode   =  false  # 집\n\n[ui]\n",
                "# 폐쇄망\nlang = \"ko\"\noffline_mode   =  true  # 집\n\n[ui]\n",
            ),
            (
                "lang = \"ko\"\n\n# 폐쇄망: true\noffline_mode = false\n",
                "lang = \"ko\"\n\n# 폐쇄망: true\noffline_mode = true\n",
            ),
            ("offline_mode = \"no\"\n", "offline_mode = true\n"),
            ("offline_mode = true", "offline_mode = true"),
            // the one of a table is another
            (
                "[x]\r\noffline_mode = false\r\n",
                "offline_mode = true\r\n\r\n[x]\r\noffline_mode = false\r\n",
            ),
            (
                "\u{FEFF}lang = \"ko\"\r\noffline_mode = false\r\n",
                "\u{FEFF}lang = \"ko\"\r\noffline_mode = true\r\n",
            ),
            // two kinds of line ends
            (
                "a = 1\r\noffline_mode = false\nb = 2\n",
                "a = 1\r\noffline_mode = true\nb = 2\n",
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            write_cfg(d.path(), before);
            save_offline(d.path()).unwrap();
            let text = fs::read_to_string(config_file(d.path())).unwrap();
            assert_eq!(text, after);
            assert!(load_settings(Some(d.path())).offline, "{before:?}");
        }
        // no file yet, nor the folder
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("새 폴더");
        save_offline(&dir).unwrap();
        assert!(load_settings(Some(&dir)).offline);
    }

    #[test]
    fn a_config_that_cannot_be_edited_is_left_alone() {
        let utf16: Vec<u8> = ("\u{FEFF}lang = \"ko\"\r\n".encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        for before in [&b"[ui\n"[..], &b"[offline_mode]\nx = 1\n"[..], &utf16[..]] {
            let d = tempfile::tempdir().unwrap();
            fs::write(config_file(d.path()), before).unwrap();
            assert!(save_offline(d.path()).is_err());
            assert_eq!(fs::read(config_file(d.path())).unwrap(), before);
        }
    }

    /// An editor that saves between our reading and our writing.
    #[test]
    fn what_another_program_saves_meanwhile_is_kept() {
        for (before, meanwhile) in [
            (Some("lang = \"ko\"\n"), "lang = \"en\"\n# 새 줄\n"),
            (None, "# 새 파일\n"),
        ] {
            let d = tempfile::tempdir().unwrap();
            if let Some(before) = before {
                write_cfg(d.path(), before);
            }
            let asked = std::cell::Cell::new(0);
            save_setting(d.path(), |text| {
                asked.set(asked.get() + 1);
                if asked.get() == 1 {
                    write_cfg(d.path(), meanwhile);
                }
                set_offline_in_text(text)
            })
            .unwrap();
            assert_eq!(asked.get(), 2);
            assert_eq!(
                fs::read_to_string(config_file(d.path())).unwrap(),
                format!("offline_mode = true\n\n{meanwhile}")
            );
        }
    }

    #[test]
    fn a_config_that_keeps_changing_is_given_up_and_left_as_it_is() {
        let d = tempfile::tempdir().unwrap();
        let asked = std::cell::Cell::new(0);
        let saved = save_setting(d.path(), |text| {
            asked.set(asked.get() + 1);
            write_cfg(d.path(), &format!("# {}\n", asked.get()));
            set_offline_in_text(text)
        });
        assert!(saved.is_err());
        assert_eq!(asked.get(), SAVE_TRIES);
        let left: Vec<_> = fs::read_dir(d.path()).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "no temporary file stays: {left:?}");
        assert_eq!(
            fs::read_to_string(config_file(d.path())).unwrap(),
            format!("# {SAVE_TRIES}\n")
        );
    }

    /// Read wrongly, it must not send anything out of a closed network.
    #[test]
    fn offline_mode_is_off_until_set_and_a_doubtful_one_is_on() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!load_settings(None).offline);
        assert!(!load_settings(Some(tmp.path())).offline);
        for (text, on, warns) in [
            ("offline_mode = true\n", true, false),
            ("offline_mode = false\n", false, false),
            ("offline_mode = \"yes\"\n", true, true),
            ("offline_mode = 1\n", true, true),
            // a wrong type elsewhere: the whole file is not taken
            ("lang = 3\noffline_mode = true\n", true, true),
            ("lang = 3\noffline_mode = \"on\"\n", true, true),
            ("lang = 3\noffline_mode = false\n", false, true),
            ("lang = 3\n", false, true),
            // no TOML at all
            ("offline_mode = true\n]", true, true),
            ("  offline_mode=true # here\n[ui\n", true, true),
            ("offline_mode = false\n]", false, true),
            ("# offline_mode = true\n]", false, true),
        ] {
            write_cfg(tmp.path(), text);
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.offline, on, "{text}");
            assert_eq!(!s.warnings.is_empty(), warns, "{text}: {:?}", s.warnings);
        }
        // a Korean comment as an old editor saves it (CP949)
        for (line, on) in [
            ("offline_mode = true", true),
            ("offline_mode = false", false),
        ] {
            let mut bytes = b"# \xc6\xf3\xbc\xe2\xb8\xc1\n".to_vec();
            bytes.extend_from_slice(line.as_bytes());
            std::fs::write(tmp.path().join("config.toml"), bytes).unwrap();
            assert_eq!(load_settings(Some(tmp.path())).offline, on, "{line}");
        }
        std::fs::write(
            tmp.path().join("config.toml"),
            "\u{FEFF}offline_mode = true\n]",
        )
        .unwrap();
        assert!(load_settings(Some(tmp.path())).offline);
        // UTF-16, as `'offline_mode = true' > config.toml` writes in Windows
        // PowerShell
        for (line, on) in [
            ("offline_mode = true\r\n", true),
            ("lang = \"ko\"\r\n", false),
        ] {
            let units = || "\u{FEFF}".encode_utf16().chain(line.encode_utf16());
            let le: Vec<u8> = units().flat_map(u16::to_le_bytes).collect();
            let be: Vec<u8> = units().flat_map(u16::to_be_bytes).collect();
            for bytes in [le, be] {
                std::fs::write(tmp.path().join("config.toml"), bytes).unwrap();
                assert_eq!(load_settings(Some(tmp.path())).offline, on, "{line}");
            }
            // without the mark it is not looked into
            let bare: Vec<u8> = line.encode_utf16().flat_map(u16::to_le_bytes).collect();
            std::fs::write(tmp.path().join("config.toml"), bare).unwrap();
            assert!(load_settings(Some(tmp.path())).offline, "{line}");
        }
        // it is there and cannot be read (a folder: no rights are needed)
        std::fs::remove_file(tmp.path().join("config.toml")).unwrap();
        std::fs::create_dir(tmp.path().join("config.toml")).unwrap();
        assert!(load_settings(Some(tmp.path())).offline);
        // a link to where nothing is, such as a drive that is not there
        #[cfg(unix)]
        {
            std::fs::remove_dir(tmp.path().join("config.toml")).unwrap();
            let gone = tmp.path().join("gone").join("config.toml");
            std::os::unix::fs::symlink(gone, tmp.path().join("config.toml")).unwrap();
            assert!(load_settings(Some(tmp.path())).offline);
        }
    }

    #[test]
    fn the_readme_says_what_the_failure_log_keeps() {
        let readme = include_str!("../README.md");
        for want in ["failure_log = true", "failures.jsonl", "500", "0600"] {
            assert!(readme.contains(want), "README lacks {want}");
        }
    }

    #[test]
    fn journal_settings_default_are_read_and_bad_ones_warn() {
        let tmp = tempfile::tempdir().unwrap();
        let read = |text: &str| {
            write_cfg(tmp.path(), text);
            load_settings(Some(tmp.path()))
        };
        let s = load_settings(Some(tmp.path()));
        assert!(s.journal);
        assert_eq!(s.journal_keep_days, 30);
        let s = read("journal = false\njournal_keep_days = 7\n");
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!((s.journal, s.journal_keep_days), (false, 7));
        for bad in ["0", "3651", "\"7\"", "-1"] {
            let s = read(&format!("journal_keep_days = {bad}\n"));
            assert_eq!(s.journal_keep_days, 30, "{bad}");
            assert_eq!(s.warnings.len(), 1, "{bad}: {:?}", s.warnings);
        }
        let s = read("journal = \"no\"\n");
        assert!(s.journal);
        assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
        // a file that can not be parsed does not turn it back on
        assert!(!read("journal = false\n]").journal);
    }

    #[test]
    fn journal_is_in_the_readme() {
        let readme = include_str!("../README.md");
        for want in [
            "journal = true",
            "journal_keep_days = 30",
            "journal.jsonl",
            "5000",
            "8MB",
        ] {
            assert!(readme.contains(want), "README lacks {want}");
        }
    }

    #[test]
    fn confirm_quit_defaults_to_on_is_read_and_a_bad_one_warns() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_settings(Some(tmp.path())).confirm_quit);
        assert!(load_settings(None).confirm_quit);

        write_cfg(tmp.path(), "confirm_quit = false\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert!(!s.confirm_quit);

        write_cfg(tmp.path(), "confirm_quit = true\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert!(s.confirm_quit);

        // a wrong type warns and keeps the default, and the rest of the
        // config still counts
        for bad in ["\"no\"", "0", "[]"] {
            write_cfg(
                tmp.path(),
                &format!("confirm_quit = {bad}\nicons = \"nerd\"\n"),
            );
            let s = load_settings(Some(tmp.path()));
            assert!(s.confirm_quit, "{bad}: stays on");
            assert!(
                s.warnings.iter().any(|w| w.contains("confirm_quit")),
                "{bad}: {:?}",
                s.warnings
            );
            assert_eq!(s.icons, crate::icons::IconMode::Nerd, "{bad}: rest kept");
        }
    }

    #[test]
    fn restore_defaults_to_gui_is_read_and_a_bad_one_warns() {
        use crate::restore::Mode;
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(load_settings(Some(tmp.path())).restore, Mode::Gui);
        assert_eq!(load_settings(None).restore, Mode::Gui);
        for (text, want) in [
            ("restore = true\n", Mode::All),
            ("restore = false\n", Mode::Off),
            ("restore = \"gui\"\n", Mode::Gui),
        ] {
            write_cfg(tmp.path(), text);
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.restore, want, "{text}");
            assert!(s.warnings.is_empty(), "{text}: {:?}", s.warnings);
        }
        for bad in ["\"maybe\"", "3", "[1]"] {
            write_cfg(tmp.path(), &format!("restore = {bad}\nicons = \"nerd\"\n"));
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.restore, Mode::Gui, "{bad}: stays on the default");
            assert!(s.warnings.iter().any(|w| w.contains("restore")), "{bad}");
            assert_eq!(s.icons, IconMode::Nerd, "{bad}: the rest is read");
        }
    }

    #[test]
    fn log_colors_default_to_on_are_read_and_a_bad_one_warns() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_settings(None).log_colors);
        write_cfg(tmp.path(), "log_colors = false\n");
        let s = load_settings(Some(tmp.path()));
        assert!(!s.log_colors && s.warnings.is_empty(), "{:?}", s.warnings);
        write_cfg(tmp.path(), "log_colors = \"no\"\nicons = \"nerd\"\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.log_colors);
        assert_eq!(s.icons, IconMode::Nerd, "the rest is read");
        assert!(s.warnings.iter().any(|w| w.contains("log_colors")));
    }

    #[test]
    fn hangul_notice_defaults_to_on_is_read_and_a_bad_one_warns() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_settings(None).hangul_notice);
        write_cfg(tmp.path(), "hangul_notice = false\n");
        assert!(!load_settings(Some(tmp.path())).hangul_notice);
        write_cfg(tmp.path(), "hangul_notice = \"off\"\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.hangul_notice);
        assert!(s.warnings.iter().any(|w| w.contains("hangul_notice")));
    }

    #[test]
    fn splash_defaults_to_on_is_read_and_a_bad_one_warns() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_settings(Some(tmp.path())).splash);
        assert!(load_settings(None).splash);

        write_cfg(tmp.path(), "splash = false\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert!(!s.splash);

        write_cfg(tmp.path(), "splash = true\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert!(s.splash);

        // a wrong type warns and keeps the default, and the rest of the
        // config still counts
        for bad in ["\"no\"", "0", "[]"] {
            write_cfg(tmp.path(), &format!("splash = {bad}\nicons = \"nerd\"\n"));
            let s = load_settings(Some(tmp.path()));
            assert!(s.splash, "{bad}: stays on");
            assert!(
                s.warnings.iter().any(|w| w.contains("splash")),
                "{bad}: {:?}",
                s.warnings
            );
            assert_eq!(s.icons, crate::icons::IconMode::Nerd, "{bad}: rest kept");
        }
    }

    #[test]
    fn lang_setting_is_read_and_a_bad_one_warns() {
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(tmp.path(), "lang = \"en\"\n");
        let s = load_settings(Some(tmp.path()));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(s.lang, Some(crate::i18n::Lang::En));

        write_cfg(tmp.path(), "lang = \"auto\"\n");
        assert_eq!(load_settings(Some(tmp.path())).lang, None);

        write_cfg(tmp.path(), "lang = \"fr\"\n");
        let s = load_settings(Some(tmp.path()));
        assert_eq!(s.lang, None);
        assert!(
            s.warnings.iter().any(|w| w.contains("fr")),
            "{:?}",
            s.warnings
        );
    }

    #[test]
    fn no_dir_gives_all_defaults() {
        let s = load_settings(None);
        assert!(s.warnings.is_empty());
        assert_eq!(s.classic.name, "mdir");
        assert_eq!(s.dev.name, "mdir");
    }

    #[test]
    fn warning_summary_counts_the_rest() {
        assert_eq!(warning_summary(&[]), None);
        assert_eq!(warning_summary(&["a".into()]).unwrap(), "설정 경고: a");
        assert_eq!(
            warning_summary(&["a".into(), "b".into(), "c".into()]).unwrap(),
            "설정 경고: a (외 2개)"
        );
    }

    #[test]
    fn set_theme_replaces_existing_key_and_preserves_the_rest() {
        let src = "# my config\n[theme]\nclassic = \"mdir\" \ndev = \"dark\"\n\n[keys]\npreset = \"vim\"\n";
        let out = set_theme_in_text(src, "classic", "light").unwrap();
        assert_eq!(
            out,
            "# my config\n[theme]\nclassic = \"light\" \ndev = \"dark\"\n\n[keys]\npreset = \"vim\"\n"
        );
    }

    #[test]
    fn set_theme_adds_key_to_existing_table_or_new_table() {
        let out =
            set_theme_in_text("[theme]\ndev = \"dark\"\n[keys]\n", "classic", "light").unwrap();
        assert_eq!(
            out,
            "[theme]\ndev = \"dark\"\nclassic = \"light\"\n[keys]\n"
        );
        let out = set_theme_in_text("[keys]\npreset = \"vim\"", "dev", "dark").unwrap();
        assert_eq!(out, "[keys]\npreset = \"vim\"\n\n[theme]\ndev = \"dark\"\n");
        assert_eq!(
            set_theme_in_text("", "classic", "x").unwrap(),
            "[theme]\nclassic = \"x\"\n"
        );
    }

    #[test]
    fn set_theme_ignores_same_key_in_other_tables() {
        let src = "[servers.x]\nclassic = 1\n[theme]\n";
        let out = set_theme_in_text(src, "classic", "dark").unwrap();
        assert_eq!(
            out,
            "[servers.x]\nclassic = 1\n[theme]\nclassic = \"dark\"\n"
        );
    }

    #[test]
    fn set_theme_escapes_and_keeps_crlf() {
        let out = set_theme_in_text("[theme]\r\n", "classic", "a\"b").unwrap();
        assert!(!out.replace("\r\n", "").contains('\n'), "{out:?}");
        let t: toml::Table = out.parse().unwrap();
        assert_eq!(t["theme"]["classic"].as_str(), Some("a\"b"));
    }

    #[test]
    fn set_theme_leaves_multiline_strings_and_comments_alone() {
        let src = "# top\nnote = \"\"\"\n[theme]\nclassic = \"x\"\n\"\"\"\n\n[theme] # mine\nclassic = \"mdir\" # keep me\n";
        let out = set_theme_in_text(src, "classic", "dark").unwrap();
        assert_eq!(
            out,
            "# top\nnote = \"\"\"\n[theme]\nclassic = \"x\"\n\"\"\"\n\n[theme] # mine\nclassic = \"dark\" # keep me\n"
        );
        let t: toml::Table = out.parse().unwrap();
        assert!(t["note"].as_str().unwrap().contains("classic = \"x\""));
    }

    #[test]
    fn set_theme_updates_inline_table_and_dotted_keys() {
        let out = set_theme_in_text("theme = { classic = \"mdir\" }\n", "classic", "dark").unwrap();
        assert_eq!(out, "theme = { classic = \"dark\" }\n");
        let out = set_theme_in_text("theme = { dev = \"x\" }\n", "classic", "dark").unwrap();
        let t: toml::Table = out.parse().unwrap();
        assert_eq!(t["theme"]["classic"].as_str(), Some("dark"));
        assert_eq!(t["theme"]["dev"].as_str(), Some("x"));
        let out =
            set_theme_in_text("theme.classic = \"mdir\"\n[keys]\n", "classic", "dark").unwrap();
        assert_eq!(out, "theme.classic = \"dark\"\n[keys]\n");
        let out = set_theme_in_text("theme.dev = \"x\"\n", "classic", "dark").unwrap();
        let t: toml::Table = out.parse().unwrap();
        assert_eq!(t["theme"]["classic"].as_str(), Some("dark"));
    }

    #[test]
    fn set_theme_rejects_a_non_table_theme() {
        assert!(set_theme_in_text("theme = 3\n", "classic", "dark").is_err());
        assert!(set_theme_in_text("[theme\n", "classic", "dark").is_err());
    }

    #[test]
    fn cfgedit_the_starter_is_all_comments_and_its_examples_load() {
        let text = starter_text();
        assert!(!text.is_empty());
        for line in text.lines() {
            assert!(line.is_empty() || line.starts_with('#'), "{line}");
        }
        for want in ["README", "theme", "jless {}", "fx {}"] {
            assert!(text.contains(want), "{want}: {text}");
        }
        assert!(text.find("jless {}") < text.find("fx {}"));
        // the examples are the commented lines that are TOML: a table head
        // or `key = value`
        let is_toml = |l: &&str| {
            let key = l.split(" = ").next().unwrap_or_default();
            l.starts_with('[')
                || (l.contains(" = ") && key.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
        };
        let on: String = text
            .lines()
            .filter_map(|l| l.strip_prefix("# "))
            .filter(is_toml)
            .map(|l| format!("{l}\n"))
            .collect();
        let tmp = tempfile::tempdir().unwrap();
        for body in [&text, &on] {
            write_cfg(tmp.path(), body);
            let s = load_settings(Some(tmp.path()));
            assert!(s.warnings.is_empty(), "{:?}\n{body}", s.warnings);
        }
        write_cfg(tmp.path(), &on);
        let (c, _) = load_config(Some(tmp.path()));
        assert_eq!(c.theme.classic, "dark");
        assert_eq!(c.assoc.len(), 2);
    }

    #[test]
    fn cfgedit_create_starter_makes_only_a_missing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("새 '폴더'").join("hdir");
        let file = config_file(&dir);
        assert_eq!(create_starter(&dir), Ok(Some(file.clone())));
        assert_eq!(fs::read_to_string(&file).unwrap(), starter_text());
        fs::write(&file, "mine").unwrap();
        assert_eq!(create_starter(&dir), Ok(None));
        assert_eq!(fs::read_to_string(&file).unwrap(), "mine");
    }

    #[test]
    fn cfgedit_create_starter_leaves_whatever_is_at_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        let file = config_file(tmp.path());
        fs::create_dir(&file).unwrap();
        assert_eq!(create_starter(tmp.path()), Ok(None));
        assert!(file.is_dir());
        #[cfg(unix)]
        {
            fs::remove_dir(&file).unwrap();
            let target = tmp.path().join("없는 'a' b.toml");
            std::os::unix::fs::symlink(&target, &file).unwrap();
            assert_eq!(create_starter(tmp.path()), Ok(None));
            assert!(file.is_symlink() && !target.exists());
        }
    }

    /// As [`a_new_private_file_goes_to_the_heir_of_its_folder`].
    #[cfg(unix)]
    #[test]
    fn cfgedit_the_starter_goes_to_the_heir_of_its_folder() {
        use std::os::unix::fs::MetadataExt;
        let d = tempfile::tempdir().unwrap();
        let usual = fs::metadata(d.path()).unwrap().gid();
        let mut groups = [0 as libc::gid_t; 256];
        // SAFETY: the buffer holds as many groups as said.
        let n = unsafe { libc::getgroups(256, groups.as_mut_ptr()) };
        let Some(&other) = groups[..n.max(0) as usize].iter().find(|&&g| g != usual) else {
            eprintln!("skipped: no second group");
            return;
        };
        // SAFETY: geteuid has no preconditions and cannot fail.
        let heir = crate::platform::Heir::to(unsafe { libc::geteuid() }, other);
        let file = config_file(d.path());
        assert_eq!(create_starter_as(&file, heir, "x"), Ok(Some(file.clone())));
        let made = fs::metadata(&file).unwrap();
        assert_eq!((made.gid(), made.mode() & 0o777), (other, 0o600));
    }

    #[test]
    fn save_theme_writes_file_and_reload_sees_it() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("nested/hdir"); // created on demand
        save_theme(&dir, Mode::Dev, "dark").unwrap();
        save_theme(&dir, Mode::Classic, "light").unwrap();
        let (c, w) = load_config(Some(&dir));
        assert!(w.is_empty());
        assert_eq!(
            (c.theme.classic.as_str(), c.theme.dev.as_str()),
            ("light", "dark")
        );
        assert!(leftovers(&dir).is_empty());
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != "config.toml")
            .collect();
        v.sort();
        v
    }

    #[cfg(unix)]
    #[test]
    fn save_theme_never_writes_through_a_planted_symlink_at_a_fixed_temp_name() {
        let tmp = tempfile::tempdir().unwrap();
        let victim = tmp.path().join("victim");
        fs::write(&victim, "precious").unwrap();
        let dir = tmp.path().join("cfg");
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("config.toml.tmp")).unwrap();
        save_theme(&dir, Mode::Classic, "dark").unwrap();
        assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
        assert!(
            fs::read_to_string(dir.join("config.toml"))
                .unwrap()
                .contains("dark")
        );
        assert_eq!(
            leftovers(&dir),
            ["config.toml.tmp"],
            "only the planted link remains"
        );
    }

    #[cfg(unix)]
    #[test]
    fn save_theme_creates_new_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        save_theme(tmp.path(), Mode::Classic, "dark").unwrap();
        let mode = fs::metadata(config_file(tmp.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn save_theme_preserves_existing_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        for m in [0o600, 0o644] {
            let f = config_file(tmp.path());
            fs::write(&f, "[keys]\n").unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(m)).unwrap();
            save_theme(tmp.path(), Mode::Dev, "dark").unwrap();
            assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, m);
            assert!(fs::read_to_string(&f).unwrap().contains("dark"));
        }
        assert!(leftovers(tmp.path()).is_empty());
    }

    /// Two links, and the drive behind them is gone: neither is replaced.
    #[cfg(unix)]
    #[test]
    fn a_chain_of_links_is_followed_to_its_end() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |n: &str| tmp.path().join(n);
        std::os::unix::fs::symlink("second", at("first")).unwrap();
        std::os::unix::fs::symlink("drive/file", at("second")).unwrap();
        write_through(&at("first"), "x").unwrap_err();
        assert!(at("first").is_symlink() && at("second").is_symlink());
        fs::create_dir(at("drive")).unwrap();
        write_through(&at("first"), "x").unwrap();
        assert!(at("first").is_symlink() && at("second").is_symlink());
        assert_eq!(fs::read_to_string(at("drive/file")).unwrap(), "x");
        std::os::unix::fs::symlink("loop", at("loop")).unwrap();
        write_through(&at("loop"), "x").unwrap_err();
    }

    /// Links that come with the system: `/bin` on Linux, `/var` on macOS.
    #[cfg(unix)]
    #[test]
    fn root_follows_the_links_of_the_system() {
        for link in ["/bin", "/var"] {
            let real = Path::new(link).canonicalize().unwrap();
            assert_eq!(walked(Path::new(link), 0), Ok(real), "{link}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_behind_a_broken_link_is_not_called_a_missing_drive() {
        let tmp = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("gone", tmp.path().join("link")).unwrap();
        for dir in ["link", "link/hdir"] {
            let e = make_dir(&tmp.path().join(dir)).unwrap_err();
            assert!(e.contains("링크가 가리키는 폴더가 없음"), "{e}");
            assert!(e.ends_with("gone"), "{e}");
        }
    }

    /// Root does not go where a user points it.
    #[cfg(unix)]
    #[test]
    fn root_follows_only_links_of_root() {
        use std::os::unix::fs::{MetadataExt, symlink};
        for (euid, owner, follows) in [
            (0, 0, true),
            (0, 1000, false),
            (1000, 0, true),
            (1000, 1000, true),
            (1000, 1001, true),
        ] {
            assert_eq!(
                crate::platform::may_follow_link(euid, owner),
                follows,
                "{euid} {owner}"
            );
        }
        let tmp = tempfile::tempdir().unwrap();
        let at = |n: &str| tmp.path().join(n);
        if tmp.path().metadata().unwrap().uid() == 0 {
            return; // no link of a user's
        }
        fs::create_dir(at("real")).unwrap();
        fs::write(at("real/there"), "").unwrap();
        fs::write(at("plain"), "").unwrap();
        for (link, target) in [
            ("a", "real/there"),
            ("dangling", "real/new"),
            ("second", "a"),
            ("folder", "real"),
            ("through", "./folder/../plain"),
        ] {
            symlink(target, at(link)).unwrap();
            assert!(real_path_as(&at(link), 1000).is_ok(), "{link}");
            assert!(real_path_as(&at(link), 0).is_err(), "{link}");
        }
        // a folder on the way to it, also to one that is not there yet
        for below in ["folder/there", "folder/new", "folder/new/hdir"] {
            assert!(real_path_as(&at(below), 1000).is_ok(), "{below}");
            assert!(walked(&at(below), 0).is_err(), "{below}");
        }
        let real = tmp.path().canonicalize().unwrap();
        for plain in ["plain", "none", "none/hdir", "real/there"] {
            assert_eq!(real_path_as(&at(plain), 0), Ok(real.join(plain)));
        }
        // the same ways are found when the links may be followed
        for (link, end) in [
            ("second", "real/there"),
            ("dangling", "real/new"),
            ("through", "plain"),
            ("folder/new/hdir", "real/new/hdir"),
        ] {
            assert_eq!(walked(&at(link), 1000), Ok(real.join(end)), "{link}");
        }
        for wrong in ["plain/x", "plain/../plain", "none/../plain"] {
            assert!(walked(&at(wrong), 0).is_err(), "{wrong}");
        }
        symlink("loop", at("loop")).unwrap();
        assert!(walked(&at("loop"), 1000).is_err());
    }

    /// The drive went while hdir was running: nothing is made in its place.
    #[cfg(unix)]
    #[test]
    fn no_save_makes_the_folder_of_a_drive_that_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let drive = tmp.path().join("drive");
        let dir = tmp.path().join("cfg");
        std::os::unix::fs::symlink(&drive, &dir).unwrap();
        for dir in [&dir, &dir.join("hdir")] {
            let place = crate::restore::Saved {
                panels: [None, None],
                active: 0,
                window: None,
            };
            crate::places::save_favorites(dir, &Default::default()).unwrap_err();
            crate::frecency::save(dir, &Default::default()).unwrap_err();
            crate::restore::save(dir, &place).unwrap_err();
            crate::aliases::save_and_export(dir, &Default::default()).unwrap_err();
            save_theme(dir, Mode::Dev, "dark").unwrap_err();
            let e = make_dir(dir).unwrap_err();
            assert!(e.contains("cfg"), "{e}");
        }
        assert!(!drive.exists());
        make_dir(&tmp.path().join("new/hdir")).unwrap();
        assert!(tmp.path().join("new/hdir").is_dir());
    }

    /// Seen with a group, as only root can give a file to another user.
    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_owner_and_group() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("f");
        fs::write(&file, "old").unwrap();
        let mine = file.metadata().unwrap().gid();
        let mut groups = [0; 64];
        // SAFETY: the buffer has room for the 64 groups it is said to.
        let n = unsafe { libc::getgroups(64, groups.as_mut_ptr()) };
        let groups = groups.iter().take(usize::try_from(n).unwrap_or(0));
        let Some(other) = groups.copied().find(|g| *g != mine) else {
            return; // a user of one group
        };
        if std::os::unix::fs::chown(&file, None, Some(other)).is_err() {
            return; // a group that a container does not know
        }
        write_atomic(&file, "new").unwrap();
        assert_eq!(file.metadata().unwrap().gid(), other);
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    }

    #[cfg(unix)]
    #[test]
    fn save_theme_makes_no_file_where_a_drive_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, drive) = (tmp.path().join("cfg"), tmp.path().join("drive"));
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(drive.join("config.toml"), config_file(&dir)).unwrap();
        save_theme(&dir, Mode::Dev, "dark").unwrap_err();
        assert!(!drive.exists());
        // only the file is missing
        fs::create_dir(&drive).unwrap();
        save_theme(&dir, Mode::Dev, "dark").unwrap();
        assert!(drive.join("config.toml").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn save_theme_through_a_symlinked_config_keeps_the_link() {
        let tmp = tempfile::tempdir().unwrap();
        let real_dir = tmp.path().join("dotfiles");
        fs::create_dir(&real_dir).unwrap();
        fs::write(real_dir.join("hdir.toml"), "# mine\n").unwrap();
        let dir = tmp.path().join("cfg");
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(real_dir.join("hdir.toml"), config_file(&dir)).unwrap();
        save_theme(&dir, Mode::Classic, "dark").unwrap();
        assert!(
            fs::symlink_metadata(config_file(&dir))
                .unwrap()
                .is_symlink()
        );
        let real = fs::read_to_string(real_dir.join("hdir.toml")).unwrap();
        assert!(
            real.starts_with("# mine\n") && real.contains("dark"),
            "{real}"
        );
        let names: Vec<_> = fs::read_dir(&real_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "no temp left in the target dir: {names:?}");
        assert!(leftovers(&dir).is_empty());
    }

    #[test]
    fn colorterm_defaults_to_truecolor_only_on_windows() {
        assert_eq!(colorterm_value(None, false), None);
        assert_eq!(colorterm_value(Some(String::new()), false), None);
        assert_eq!(colorterm_value(None, true).as_deref(), Some("truecolor"));
        assert_eq!(
            colorterm_value(Some("24bit".into()), true).as_deref(),
            Some("24bit")
        );
        assert_eq!(
            colorterm_value(Some("256color".into()), true).as_deref(),
            Some("256color")
        );
    }

    #[test]
    fn mode_helpers() {
        assert_eq!(Mode::default(), Mode::Classic);
        assert_eq!(Mode::Classic.toggled(), Mode::Dev);
        assert_eq!(Mode::Dev.key(), "dev");
    }

    #[test]
    fn warning_summary_in_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            assert_eq!(warning_summary(&["a".into()]).unwrap(), "Config warning: a");
            assert_eq!(
                warning_summary(&["a".into(), "b".into(), "c".into()]).unwrap(),
                "Config warning: a (+2 more)"
            );
        });
    }

    // ---- HDIR-154: [columns] ----

    fn columns_of(text: &str) -> (ColumnSets, Vec<String>) {
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(tmp.path(), text);
        let s = load_settings(Some(tmp.path()));
        (s.columns, s.warnings)
    }

    fn keys(c: &Columns) -> Vec<&'static str> {
        c.list().iter().map(|c| c.key()).collect()
    }

    #[test]
    fn without_a_columns_table_there_is_only_todays_layout() {
        let (c, w) = columns_of("");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.len(), 1);
        assert!(c.get(0).is_default());
        assert!(load_settings(None).columns.get(0).is_default());
        // an out-of-range set falls back to the default
        assert!(c.get(5).is_default());
        // with one set the key has nowhere to go
        assert_eq!(c.next(0), 0);
    }

    #[test]
    fn columns_classic_sets_the_order_and_names_are_case_insensitive() {
        let (c, w) = columns_of("[columns]\nclassic = [\"size\", \"Name\", \"mtime\"]\n");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(keys(c.get(0)), ["size", "name", "mtime"]);
        assert!(!c.get(0).is_default());
        // spelling the default out is the default
        let (c, w) =
            columns_of("[columns]\nclassic = [\"name\", \"ext\", \"size\", \"date\", \"time\"]\n");
        assert!(w.is_empty(), "{w:?}");
        assert!(c.get(0).is_default());
    }

    #[test]
    fn unknown_duplicate_and_missing_names_warn() {
        let (c, w) = columns_of("[columns]\nclassic = [\"size\", \"bogus\", \"size\", \"perm\"]\n");
        // name is added in front; the unknown and the repeated one are dropped
        assert_eq!(keys(c.get(0)), ["name", "size", "perm"]);
        assert_eq!(w.len(), 3, "{w:?}");
        assert!(w.iter().any(|m| m.contains("bogus")), "{w:?}");
        assert!(w.iter().any(|m| m.contains("name")), "{w:?}");
        assert!(w.iter().any(|m| m.contains("size")), "{w:?}");
    }

    #[test]
    fn an_empty_or_all_unknown_list_falls_back_to_the_default_with_a_warning() {
        for text in [
            "[columns]\nclassic = []\n",
            "[columns]\nclassic = [\"bogus\"]\n",
        ] {
            let (c, w) = columns_of(text);
            assert!(c.get(0).is_default(), "{text}");
            assert!(!w.is_empty(), "{text}");
        }
    }

    #[test]
    fn extra_sets_follow_the_default_in_order_and_cycle_back() {
        let (c, w) = columns_of(
            "[columns]\nsets = [[\"name\", \"size\", \"mtime\", \"perm\"], [\"name\", \"ext\", \"size\"]]\n",
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.len(), 3);
        assert!(c.get(0).is_default());
        assert_eq!(keys(c.get(1)), ["name", "size", "mtime", "perm"]);
        assert_eq!(keys(c.get(2)), ["name", "ext", "size"]);
        assert_eq!((c.next(0), c.next(1), c.next(2)), (1, 2, 0));
        assert_eq!(c.next(9), 0);
    }

    #[test]
    fn a_bad_set_is_skipped_with_a_warning_and_the_rest_stay() {
        let (c, w) = columns_of(
            "[columns]\nsets = [[], [\"size\", \"nope\"], \"name\", [\"name\", \"link\"]]\n",
        );
        assert_eq!(c.len(), 3, "{w:?}");
        assert_eq!(keys(c.get(1)), ["name", "size"]);
        assert_eq!(keys(c.get(2)), ["name", "link"]);
        assert!(w.len() >= 4, "{w:?}");
    }

    #[test]
    fn wrong_types_in_columns_warn_without_losing_the_rest_of_the_config() {
        for text in [
            "[columns]\nclassic = \"name\"\n",
            "[columns]\nclassic = [1, 2]\n",
            "[columns]\nsets = 3\n",
            "[columns]\nclasic = [\"name\"]\n",
            "columns = 3\n",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_cfg(tmp.path(), &format!("icons = \"nerd\"\n{text}"));
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.icons, IconMode::Nerd, "{text}: config survived");
            assert!(s.columns.get(0).is_default(), "{text}");
            assert!(!s.warnings.is_empty(), "{text}");
        }
    }

    #[test]
    fn column_sets_know_whether_a_column_is_used() {
        let (c, _) = columns_of("");
        assert!(!c.uses(Column::Owner));
        assert!(c.uses(Column::Size));
        let (c, _) = columns_of("[columns]\nsets = [[\"name\", \"owner\"]]\n");
        assert!(c.uses(Column::Owner));
        let (c, _) = columns_of("[columns]\nclassic = [\"name\", \"owner\"]\n");
        assert!(c.uses(Column::Owner));
    }

    // ---- HDIR-176: [dir_jump] ----

    fn ui_of(text: &str) -> (UiConfig, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        write_cfg(dir.path(), text);
        let s = load_settings(Some(dir.path()));
        (s.ui, s.warnings)
    }

    #[test]
    fn ui_settings_come_from_the_ui_table_and_default_without_a_file() {
        assert_eq!(
            load_settings(None).ui.keyboard_enhancement,
            KeyboardMode::Auto
        );
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load_settings(Some(dir.path())).ui.keyboard_enhancement,
            KeyboardMode::Auto
        );
        write_cfg(dir.path(), "[ui]\nkeyboard_enhancement = false\n");
        assert_eq!(
            load_settings(Some(dir.path())).ui.keyboard_enhancement,
            KeyboardMode::Off
        );
        write_cfg(dir.path(), "[ui\n");
        assert_eq!(
            load_settings(Some(dir.path())).ui.keyboard_enhancement,
            KeyboardMode::Auto,
            "bad file: default"
        );
    }

    #[test]
    fn ui_keyboard_enhancement_is_auto_by_default_and_takes_auto_true_false() {
        assert_eq!(ui_of("").0.keyboard_enhancement, KeyboardMode::Auto);
        assert_eq!(
            load_settings(None).ui.keyboard_enhancement,
            KeyboardMode::Auto
        );
        for (text, want) in [
            ("false", KeyboardMode::Off),
            ("true", KeyboardMode::On),
            ("\"auto\"", KeyboardMode::Auto),
        ] {
            let (ui, w) = ui_of(&format!("[ui]\nkeyboard_enhancement = {text}\n"));
            assert_eq!(ui.keyboard_enhancement, want, "{text}");
            assert!(w.is_empty(), "{text}: {w:?}");
        }
    }

    #[test]
    fn ui_show_host_is_on_unless_turned_off() {
        assert!(ui_of("").0.show_host);
        let (ui, w) = ui_of("[ui]\nshow_host = false\n");
        assert!(!ui.show_host && w.is_empty(), "{w:?}");
        let (ui, w) = ui_of("[ui]\nshow_host = 1\n");
        assert!(ui.show_host);
        assert!(w.iter().any(|w| w.contains("show_host")), "{w:?}");
    }

    #[test]
    fn ui_host_remote_is_same_or_a_colour_or_one_for_each_system() {
        use crate::host_name::ServerColors;
        let of = |text: &str| {
            let (ui, w) = ui_of(text);
            (ui.host_remote, w)
        };
        let default = ServerColors::default();
        let red = Some(Color::Rgb(0xAA, 0, 0));
        assert_eq!(of(""), (default, vec![]));
        let (got, w) = of("[ui]\nhost_remote = \"Same\"\n");
        assert_eq!((got, w.len()), (ServerColors::all(None), 0));
        let (got, w) = of("[ui]\nhost_remote = \"#AA0000\"\n");
        assert_eq!((got, w.len()), (ServerColors::all(red), 0));
        let (got, w) = of("[ui.host_remote]\nlinux = \"#AA0000\"\nwindows = \"same\"\n");
        let want = ServerColors {
            linux: red,
            windows: None,
            ..default
        };
        assert_eq!((got, w.len()), (want, 0));
        for (bad, word) in [
            ("[ui]\nhost_remote = 7\n", "host_remote"),
            ("[ui]\nhost_remote = \"no colour\"\n", "host_remote"),
            ("[ui.host_remote]\nlinux = \"\"\n", "host_remote.linux"),
            ("[ui.host_remote]\nplan9 = \"red\"\n", "plan9"),
        ] {
            let (got, w) = of(bad);
            assert_eq!((got, w.len()), (default, 1), "{bad}");
            assert!(w[0].contains(word), "{w:?}");
        }
    }

    #[test]
    fn ui_show_load_is_the_dots_the_numbers_or_nothing() {
        use LoadStyle::{Numbers, Off, Spinner};
        assert_eq!(ui_of("").0.show_load, Spinner);
        for (text, want) in [
            ("\"spinner\"", Spinner),
            // (what 0.1.32 had and called it)
            ("\"cat\"", Spinner),
            ("true", Spinner),
            ("\"numbers\"", Numbers),
            ("false", Off),
        ] {
            let (ui, w) = ui_of(&format!("[ui]\nshow_load = {text}\n"));
            assert_eq!((ui.show_load, w.len()), (want, 0), "{text}");
        }
        for text in ["\"dog\"", "3"] {
            let (ui, w) = ui_of(&format!("[ui]\nshow_load = {text}\n"));
            assert_eq!(ui.show_load, Spinner);
            assert!(w.iter().any(|w| w.contains("show_load")), "{w:?}");
        }
    }

    #[test]
    fn ui_the_name_has_colors_of_its_own_when_set() {
        let (ui, w) = ui_of("");
        assert_eq!((ui.host_fg, ui.host_bg, w.len()), (None, None, 0));
        let (ui, w) = ui_of("[ui]\nhost_fg = \"white\"\nhost_bg = \"#AA0000\"\n");
        let red = Color::Rgb(0xAA, 0, 0);
        assert_eq!((ui.host_fg, ui.host_bg), (Some(Color::White), Some(red)));
        assert!(w.is_empty(), "{w:?}");
        for text in ["\"reddish\"", "\"#12\"", "7", "\"\""] {
            let (ui, w) = ui_of(&format!("[ui]\nhost_bg = {text}\n"));
            assert_eq!(ui.host_bg, None, "{text}");
            assert!(w.iter().any(|w| w.contains("host_bg")), "{text}: {w:?}");
        }
    }

    #[test]
    fn ui_idle_rest_minutes_defaults_to_5_and_takes_0() {
        let (ui, w) = ui_of("");
        assert_eq!((ui.idle_rest_minutes, w.len()), (5, 0));
        for (text, want) in [("0", 0), ("1", 1), ("65535", 65535)] {
            let (ui, w) = ui_of(&format!("[ui]\nidle_rest_minutes = {text}\n"));
            assert_eq!((ui.idle_rest_minutes, w.len()), (want, 0), "{text}");
        }
        for bad in ["-1", "65536", "\"5\"", "true", "2.5"] {
            let (ui, w) = ui_of(&format!("[ui]\nidle_rest_minutes = {bad}\n"));
            assert_eq!((ui.idle_rest_minutes, w.len()), (5, 1), "{bad}");
            assert!(w[0].contains("idle_rest_minutes"), "{w:?}");
        }
    }

    #[test]
    fn ui_single_panel_width_defaults_to_80_and_takes_0() {
        let (ui, w) = ui_of("");
        assert_eq!((ui.single_panel_width, w.len()), (80, 0));
        for (text, want) in [("0", 0), ("100", 100), ("65535", 65535)] {
            let (ui, w) = ui_of(&format!("[ui]\nsingle_panel_width = {text}\n"));
            assert_eq!((ui.single_panel_width, w.len()), (want, 0), "{text}");
        }
        for bad in ["-1", "65536", "\"80\"", "true", "8.5"] {
            let (ui, w) = ui_of(&format!("[ui]\nsingle_panel_width = {bad}\n"));
            assert_eq!((ui.single_panel_width, w.len()), (80, 1), "{bad}");
            assert!(w[0].contains("single_panel_width"), "{w:?}");
        }
    }

    #[test]
    fn ui_third_column_defaults_to_auto_at_180_and_reads_auto_true_false() {
        let (ui, w) = ui_of("");
        assert_eq!(ui.third_column, ThirdColumn::Auto);
        assert_eq!(ui.third_column_min_width, 180);
        assert!(w.is_empty());
        assert_eq!(load_settings(None).ui.third_column, ThirdColumn::Auto);
        for (text, want) in [
            ("false", ThirdColumn::Off),
            ("true", ThirdColumn::On),
            ("\"auto\"", ThirdColumn::Auto),
        ] {
            let (ui, w) = ui_of(&format!("[ui]\nthird_column = {text}\n"));
            assert_eq!(ui.third_column, want, "{text}");
            assert!(w.is_empty(), "{text}: {w:?}");
        }
        let (ui, w) = ui_of("[ui]\nthird_column_min_width = 150\n");
        assert_eq!(ui.third_column_min_width, 150);
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn ui_git_status_is_on_by_default_and_reads_a_bool() {
        assert!(ui_of("").0.git_status);
        let (ui, w) = ui_of("[ui]\ngit_status = false\n");
        assert!(!ui.git_status);
        assert!(w.is_empty(), "{w:?}");
        assert!(ui_of("[ui]\ngit_status = true\n").0.git_status);
        let (ui, w) = ui_of("[ui]\ngit_status = \"no\"\n");
        assert!(ui.git_status, "a bad value keeps the default");
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("git_status"));
    }

    #[test]
    fn ui_third_column_bad_values_warn_and_keep_the_default() {
        for bad in ["\"no\"", "3"] {
            let (ui, w) = ui_of(&format!("[ui]\nthird_column = {bad}\n"));
            assert_eq!(ui.third_column, ThirdColumn::Auto, "{bad}");
            assert_eq!(w.len(), 1, "{bad}: {w:?}");
        }
        for bad in ["\"wide\"", "-5", "0", "70000", "true"] {
            let (ui, w) = ui_of(&format!("[ui]\nthird_column_min_width = {bad}\n"));
            assert_eq!(ui.third_column_min_width, 180, "{bad}");
            assert_eq!(w.len(), 1, "{bad}: {w:?}");
        }
    }

    #[test]
    fn ui_wrong_types_and_unknown_keys_warn_and_keep_the_rest() {
        for bad in ["\"no\"", "3", "\"On\" "] {
            let (ui, w) = ui_of(&format!(
                "icons = \"none\"\n[ui]\nkeyboard_enhancement = {bad}\n"
            ));
            assert_eq!(ui.keyboard_enhancement, KeyboardMode::Auto, "{bad}");
            assert_eq!(w.len(), 1, "{bad}: {w:?}");
            assert!(w[0].contains("keyboard_enhancement"));
        }
        let (_, w) = ui_of("[ui]\nnope = 1\n");
        assert!(w.iter().any(|m| m.contains("nope")), "{w:?}");
        let (ui, w) = ui_of("ui = 3\n");
        assert_eq!(ui.keyboard_enhancement, KeyboardMode::Auto);
        assert_eq!(w.len(), 1, "{w:?}");
    }

    fn dir_jump_of(text: &str) -> (DirJumpConfig, Vec<String>) {
        let tmp = tempfile::tempdir().unwrap();
        write_cfg(tmp.path(), text);
        let s = load_settings(Some(tmp.path()));
        (s.dir_jump, s.warnings)
    }

    #[test]
    fn dir_jump_reads_zoxide_but_never_writes_to_it_by_default() {
        let (c, w) = dir_jump_of("");
        assert_eq!(
            c,
            DirJumpConfig {
                zoxide: true,
                update_zoxide: false,
                history: true
            }
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(DirJumpConfig::default(), c);
        let (c, w) = dir_jump_of(
            "[dir_jump]
",
        );
        assert_eq!(c, DirJumpConfig::default());
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn dir_jump_options_turn_zoxide_off_or_updating_on() {
        let (c, w) = dir_jump_of(
            "[dir_jump]
zoxide = false
",
        );
        assert_eq!((c.zoxide, c.update_zoxide), (false, false));
        assert!(w.is_empty(), "{w:?}");
        let (c, w) = dir_jump_of(
            "[dir_jump]
update_zoxide = true
",
        );
        assert_eq!((c.zoxide, c.update_zoxide), (true, true));
        assert!(w.is_empty(), "{w:?}");
        let (c, _) = dir_jump_of(
            "[dir_jump]
zoxide = true
update_zoxide = false
",
        );
        assert_eq!(c, DirJumpConfig::default());
        let (c, w) = dir_jump_of("[dir_jump]\nhistory = false\n");
        assert!(!c.history && c.zoxide && !c.update_zoxide);
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn dir_jump_wrong_types_and_unknown_keys_warn_and_keep_the_rest_of_the_config() {
        for text in [
            "[dir_jump]\nzoxide = \"yes\"\n",
            "[dir_jump]\nupdate_zoxide = 1\n",
            "[dir_jump]\nhistory = \"no\"\n",
            "[dir_jump]\nupdate = true\n",
            "dir_jump = 3\n",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_cfg(tmp.path(), &format!("icons = \"nerd\"\n{text}"));
            let s = load_settings(Some(tmp.path()));
            assert_eq!(s.icons, IconMode::Nerd, "{text}: config survived");
            assert_eq!(s.dir_jump, DirJumpConfig::default(), "{text}");
            assert_eq!(s.warnings.len(), 1, "{text}: {:?}", s.warnings);
            assert!(s.warnings[0].contains("dir_jump"), "{text}");
        }
        // the good key next to a bad one still counts
        let (c, w) = dir_jump_of("[dir_jump]\nzoxide = false\nupdate_zoxide = \"x\"\n");
        assert_eq!((c.zoxide, c.update_zoxide), (false, false));
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn the_update_table_has_defaults_and_warns_about_odd_values() {
        let read = |text: &str| {
            let t: toml::Table = text.parse().unwrap();
            resolve_update(t.get("update"))
        };
        let default = crate::update::UpdateConfig {
            check: true,
            interval_hours: 6,
            notify: crate::update::Notify::Window,
        };
        assert_eq!(read(""), (default, Vec::new()));
        let (c, w) = read("[update]\ncheck = false\ninterval_hours = 1\n");
        assert_eq!((c.check, c.interval_hours, w.len()), (false, 1, 0));
        let (c, w) = read("[update]\nnotify = \"status\"\n");
        assert_eq!((c.notify, w.len()), (crate::update::Notify::Status, 0));
        for bad in [
            "update = 1",
            "[update]\ncheck = \"no\"",
            "[update]\ninterval_hours = 0",
            "[update]\ninterval_hours = -3",
            "[update]\ninterval_hours = 1.5",
            "[update]\nnotify = \"modal\"",
            "[update]\nnotify = false",
            "[update]\nchek = false",
        ] {
            let (c, w) = read(bad);
            assert_eq!((c, w.len()), (default, 1), "{bad}");
        }
    }

    /// Root makes the file for the owner of the folder; here a group of the
    /// user's own stands in for that owner.
    #[cfg(unix)]
    #[test]
    fn a_new_private_file_goes_to_the_heir_of_its_folder() {
        use std::os::unix::fs::MetadataExt;
        let d = tempfile::tempdir().unwrap();
        let usual = fs::metadata(d.path()).unwrap().gid();
        let mut groups = [0 as libc::gid_t; 256];
        // SAFETY: the buffer holds as many groups as said.
        let n = unsafe { libc::getgroups(256, groups.as_mut_ptr()) };
        let Some(&other) = groups[..n.max(0) as usize].iter().find(|&&g| g != usual) else {
            return;
        };
        // SAFETY: geteuid has no preconditions and cannot fail.
        let heir = crate::platform::Heir::to(unsafe { libc::geteuid() }, other);
        let file = d.path().join(".env");
        assert!(write_atomic_bytes_as(&file, b"A=1\n", heir, true, || true).unwrap());
        let made = fs::metadata(&file).unwrap();
        assert_eq!((made.gid(), made.mode() & 0o777), (other, 0o600));
    }

    #[test]
    fn resolve_remote_theme_parses_same_single_table_and_warns_on_invalid() {
        use crate::theme::{RemoteThemePolicy, RemoteThemeSlot};
        let parse = |toml_str: &str| {
            let cfg: Config = toml::from_str(toml_str).unwrap();
            resolve_remote_theme(cfg.theme.remote.as_ref(), &[])
        };

        // Default when omitted
        let (p, w) = parse("");
        assert!(w.is_empty());
        assert_eq!(p, RemoteThemePolicy::default());

        // One-line off switch
        let (p, w) = parse("[theme]\nremote = \"same\"\n");
        assert!(w.is_empty());
        assert_eq!(p, RemoteThemePolicy::all_same());

        // Single theme name for all remote OSes
        let (p, w) = parse("[theme]\nremote = \"nord\"\n");
        assert!(w.is_empty());
        assert_eq!(p, RemoteThemePolicy::all_named("nord".into()));

        // Per-OS table overriding individual entries
        let (p, w) = parse("[theme.remote]\nlinux = \"gruvbox-dark\"\nwindows = \"same\"\n");
        assert!(w.is_empty());
        assert_eq!(p.linux, RemoteThemeSlot::Named("gruvbox-dark".into()));
        assert_eq!(p.windows, RemoteThemeSlot::Same);
        assert_eq!(p.macos, RemoteThemeSlot::Named("dracula".into()));

        // Unknown theme warns and keeps default
        let (p, w) = parse("[theme.remote]\nlinux = \"no-such-theme\"\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(p.linux, RemoteThemeSlot::Named("night-owl".into()));

        // Unknown OS key warns
        let (_, w) = parse("[theme.remote]\nsolaris = \"nord\"\n");
        assert_eq!(w.len(), 1, "{w:?}");

        // Wrong type warns and falls back to default
        let (p, w) = parse("[theme]\nremote = 42\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(p, RemoteThemePolicy::default());

        // Empty string warns (must use "same" to disable)
        let (p, w) = parse("[theme]\nremote = \"\"\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(p, RemoteThemePolicy::default());

        // Saving theme.classic preserves [theme.remote] table intact
        let dir = tempfile::tempdir().unwrap();
        let file = config_file(dir.path());
        let orig =
            "[theme]\nclassic = \"mdir\"\n\n[theme.remote]\nlinux = \"nord\"\nwindows = \"same\"\n";
        fs::write(&file, orig).unwrap();
        save_theme(dir.path(), Mode::Classic, "dracula").unwrap();
        let after = fs::read_to_string(&file).unwrap();
        let cfg: Config = toml::from_str(&after).unwrap();
        assert_eq!(cfg.theme.classic, "dracula");
        let (p, w) = resolve_remote_theme(cfg.theme.remote.as_ref(), &[]);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(p.linux, RemoteThemeSlot::Named("nord".into()));
        assert_eq!(p.windows, RemoteThemeSlot::Same);
    }
}
