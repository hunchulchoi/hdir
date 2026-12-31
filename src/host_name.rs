//! What the screen says about who and where: the OS and the name of the
//! computer hdir runs on (in front of the Classic F-key bar), and the owner
//! of the entry under the cursor (in the bottom bar).

use crate::owner::{OwnerName, OwnerNames};
use crate::panel::Entry;
use crate::session::RemoteSession;
use crate::top_load::{Form, LoadStyle, TopLoad};
use crate::ui::{fit_width, fkey_bodies};
use ratatui::style::Color;
use unicode_width::UnicodeWidthStr;

/// Widest the computer name and an owner name are drawn.
const NAME_MAX: usize = 24;
const OWNER_MAX: usize = 12;

/// The OS and the computer name, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    os: String,
    name: String,
    icon: Option<&'static str>,
}

/// `s` with unsafe characters replaced, cut with `…` to `max` columns;
/// `None` when nothing is left.
fn label(s: &str, max: usize) -> Option<String> {
    let s = crate::dialog::clean(s);
    let s = match s.width() > max {
        true => fit_width(&s, max).trim_end().to_string(),
        false => s,
    };
    (!s.is_empty()).then_some(s)
}

impl Host {
    /// `None` for a computer without a name. Only the first label of the
    /// host name is kept (`macbook.local` is `macbook`).
    pub fn new(os: &str, host_name: &str) -> Option<Host> {
        let icon = crate::icons::os_icon(os);
        Self::with_icon(os, host_name, icon)
    }

    /// Build a Linux host from `/etc/os-release`, choosing the distribution
    /// icon from `ID` / `ID_LIKE` (generic penguin for unknown distributions).
    pub fn from_os_release(os_release: &str, host_name: &str) -> Option<Host> {
        let os = linux_name(os_release);
        let icon = Some(crate::icons::os_icon_from_release(os_release));
        Self::with_icon(&os, host_name, icon)
    }

    fn with_icon(os: &str, host_name: &str, icon: Option<&'static str>) -> Option<Host> {
        // (an address used as a name stays whole)
        let first = match host_name.trim().parse::<std::net::IpAddr>() {
            Ok(_) => host_name.trim(),
            Err(_) => host_name.split('.').next().unwrap_or_default().trim(),
        };
        Some(Host {
            os: label(os, NAME_MAX)?,
            name: label(first, NAME_MAX)?,
            icon,
        })
    }

    /// The computer that a panel on `server` shows: its system as far as the
    /// connection and the worker that looks at the server have told it, and
    /// the name that the path line has.
    pub fn of_server(server: &crate::session::RemoteSession) -> Option<Host> {
        use crate::icons::{os_icon, os_icon_from_release};
        use crate::theme::RemoteOsThemeKey as Os;
        let release = || server.server_home()?.os_release.as_deref();
        let (os, icon) = match server.os_theme_key() {
            Os::Windows => ("Windows".to_string(), os_icon("windows")),
            Os::MacOs => ("macOS".to_string(), os_icon("macos")),
            Os::Linux => match release() {
                Some(text) => (linux_name(text), Some(os_icon_from_release(text))),
                None => ("Linux".to_string(), os_icon("linux")),
            },
            Os::Bsd | Os::Other => {
                let system = server.system_name();
                let os = match (system.is_empty(), server.is_sftp()) {
                    (false, _) => system,
                    (true, true) => "SFTP",
                    (true, false) => "Unix",
                };
                (os.to_string(), os_icon(system))
            }
        };
        Some(Host {
            os: label(&os, NAME_MAX)?,
            name: label(&server.name, NAME_MAX)?,
            icon,
        })
    }

    /// The computer hdir runs on. Reads a file and asks the system: once, at
    /// start-up.
    pub fn this() -> Option<Host> {
        #[cfg(target_os = "linux")]
        {
            let text = ["/etc/os-release", "/usr/lib/os-release"]
                .iter()
                .find_map(|p| std::fs::read_to_string(p).ok())
                .unwrap_or_default();
            Host::from_os_release(&text, &computer_name())
        }
        #[cfg(not(target_os = "linux"))]
        {
            Host::new(&os_name(), &computer_name())
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn os_name() -> String {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        other => other,
    }
    .to_string()
}

#[cfg(unix)]
fn computer_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `gethostname` writes at most `buf.len()` bytes into `buf`.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return String::new();
    }
    let len = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..len]).into_owned()
}

#[cfg(not(unix))]
fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// The `NAME` of an os-release file, `Linux` without one.
pub fn linux_name(os_release: &str) -> String {
    os_release
        .lines()
        .find_map(|l| l.strip_prefix("NAME="))
        .map(|v| v.trim().trim_matches(['"', '\'']))
        .filter(|v| !v.is_empty())
        .unwrap_or("Linux")
        .to_string()
}

/// Whether the keys keep, on `width - taken` columns, all they show on
/// `width`.
fn keys_fit(width: usize, taken: usize, keys: &[(String, String)]) -> bool {
    let Some(rest) = width.checked_sub(taken) else {
        return false;
    };
    let today = fkey_bodies(width, keys.len());
    let left = fkey_bodies(rest, keys.len());
    keys.iter()
        .zip(today.zip(left))
        .all(|((k, l), (today, left))| (k.width() + l.width()).min(today) <= left)
}

/// The background of a server's name by its system; `None`: the colours of
/// this computer's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerColors {
    pub linux: Option<Color>,
    pub windows: Option<Color>,
    pub macos: Option<Color>,
    pub bsd: Option<Color>,
    pub other: Option<Color>,
}

impl Default for ServerColors {
    fn default() -> Self {
        ServerColors {
            linux: Some(Color::Rgb(0xF5, 0xC0, 0x4A)),
            windows: Some(Color::Rgb(0x00, 0x67, 0xC0)),
            macos: Some(Color::Rgb(0xBD, 0x93, 0xF9)),
            bsd: Some(Color::Rgb(0xB8, 0x4E, 0x14)),
            other: Some(Color::Rgb(0x5F, 0x6B, 0x7A)),
        }
    }
}

impl ServerColors {
    /// One for every system.
    pub fn all(color: Option<Color>) -> Self {
        ServerColors {
            linux: color,
            windows: color,
            macos: color,
            bsd: color,
            other: color,
        }
    }

    /// Text and background of the name of a server that runs `os`.
    pub fn of(&self, os: crate::theme::RemoteOsThemeKey) -> Option<(Color, Color)> {
        use crate::theme::RemoteOsThemeKey as Os;
        let back = match os {
            Os::Linux => self.linux,
            Os::Windows => self.windows,
            Os::MacOs => self.macos,
            Os::Bsd => self.bsd,
            Os::Other => self.other,
        }?;
        Some((text_on(back), back))
    }
}

/// Black or white, whichever is easier to read on `back`.
fn text_on(back: Color) -> Color {
    use crate::compare_view::contrast;
    let (black, white) = (Color::Rgb(0, 0, 0), Color::Rgb(0xFF, 0xFF, 0xFF));
    match (contrast(black, back), contrast(white, back)) {
        (Some(b), Some(w)) if b >= w => black,
        (Some(_), Some(_)) => white,
        _ => Color::Reset,
    }
}

/// What stands in front of the F-key bar.
#[derive(Default)]
pub struct Top<'a> {
    pub host: Option<&'a Host>,
    pub load: Option<(&'a TopLoad, LoadStyle)>,
    /// Text and background; `None`: the theme's.
    pub colors: (Option<Color>, Option<Color>),
}

/// The cells in front of the F-key bar `keys` on a screen `width` wide: the
/// text of the name's, and the form of the load's. The first of the list that
/// leaves the keys all they show: the load rather than the OS, and the OS
/// again where there is room for it but not for a load.
#[cfg(test)]
pub fn cells(
    host: Option<&Host>,
    load: impl Fn(Form) -> usize,
    width: usize,
    keys: &[(String, String)],
) -> (Option<String>, Option<Form>) {
    cells_with_icons(host, load, width, keys, false)
}

/// Like [`cells`], prefixing the OS Nerd Font icon when `icons` is true.
/// When `icons` is false, the output is byte-for-byte identical to plain text.
pub fn cells_with_icons(
    host: Option<&Host>,
    load: impl Fn(Form) -> usize,
    width: usize,
    keys: &[(String, String)],
    icons: bool,
) -> (Option<String>, Option<Form>) {
    let icon = host
        .and_then(|h| icons.then_some(h.icon).flatten())
        .unwrap_or("");
    let long = host.map(|h| format!(" {icon}{} {} ", h.os, h.name));
    let short_icon = host
        .filter(|_| !icon.is_empty())
        .map(|h| format!(" {icon}{} ", h.name));
    let short = host.map(|h| format!(" {} ", h.name));
    let (full, small) = (Some(Form::Full), Some(Form::Small));
    let loads = |form| load(form) > 0;
    let choices: Vec<(&Option<String>, Option<Form>)> = if short_icon.is_some() {
        vec![
            (&long, full),
            (&short_icon, full),
            (&short, full),
            (&long, small),
            (&short_icon, small),
            (&short, small),
            (&long, None),
            (&short_icon, None),
            (&short, None),
        ]
    } else {
        vec![
            (&long, full),
            (&short, full),
            (&long, small),
            (&short, small),
            (&long, None),
            (&short, None),
        ]
    };
    choices
        .into_iter()
        .filter(|(_, form)| form.is_none_or(loads))
        .find(|(name, form)| {
            // one more column for each divider
            let name = name.as_ref().map_or(0, |t| t.width() + 1);
            keys_fit(width, name + form.map_or(0, |f| load(f) + 1), keys)
        })
        .map_or((None, None), |(name, form)| (name.clone(), form))
}

/// An owner name as the bottom bar shows it.
pub fn owner_label(owner: OwnerName) -> Option<String> {
    label(&owner.get()?, OWNER_MAX)
}

/// The cells of the bottom bar: the entry's, its owner, and today's (date,
/// weekday, clock). For the owner the weekday goes first, then the date, then
/// the clock; what is said of the entry itself always stays.
pub(crate) fn info_cells(
    mut entry: Vec<String>,
    owner: Option<String>,
    mut today: Vec<String>,
    room: usize,
) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    // a cell is the text, a space each side and the divider
    let width = |cells: &[String]| cells.iter().map(|c| c.width() + 3).sum::<usize>();
    if let Some(owner) = owner {
        let own = width(&entry) + owner.width() + 3;
        if own <= room {
            for spare in [1, 0, 0] {
                if own + width(&today) > room && spare < today.len() {
                    today.remove(spare);
                }
            }
            entry.push(owner);
        }
    }
    entry.append(&mut today);
    entry
}

/// The owner names on the screen: they come some time after a listing, and
/// the bottom bar has its own asked for as the cursor meets a new user.
#[derive(Default)]
pub struct Owners {
    /// Ask for the entry under the cursor.
    follow: bool,
    /// The names of the loader, and how many answers were drawn.
    names: Option<OwnerNames>,
    drawn: u64,
}

impl Owners {
    /// The owner of `entry`, if known by now.
    pub fn of(&self, entry: &Entry) -> Option<OwnerName> {
        let own = entry.extra.owner.clone().filter(|o| o.get().is_some());
        own.or_else(|| self.names.as_ref()?.known(entry.extra.uid?))
    }

    /// Ask for `uid`, the user under the cursor; `true` when an answer came
    /// since the last time.
    fn tick(&mut self, names: &OwnerNames, uid: Option<u32>) -> bool {
        if let Some(uid) = uid.filter(|_| self.follow) {
            names.ask(uid);
        }
        let answers = names.answers();
        self.names = Some(names.clone());
        std::mem::replace(&mut self.drawn, answers) != answers
    }
}

impl crate::app::App {
    /// What only the real program asks for: the computer's name, and the
    /// owner of the entry under the cursor.
    pub fn enable_host_info(&mut self) {
        self.set_host(Host::this());
        self.owners.follow = true;
        self.top_load = TopLoad::this_computer();
    }

    /// All that the last tick changed is the computer's load in the top row:
    /// a picture that says nothing a key could be the answer to.
    pub fn only_the_load_changed(&self) -> bool {
        self.load_only
    }

    /// A person has done something just now.
    pub fn note_input(&mut self) {
        self.last_touch = Some((self.mono)());
    }

    /// Nobody has touched hdir for `[ui] idle_rest_minutes`: see
    /// [`crate::idle`].
    pub fn rests(&self) -> bool {
        let last = self.last_touch.unwrap_or(self.mono_epoch);
        crate::idle::rests(last, (self.mono)(), self.settings.ui.idle_rest_minutes)
    }

    /// The cell with the computer's load: what was measured, a step of the dots.
    pub(crate) fn tick_top_load(&mut self) -> bool {
        self.top_load.rest(self.rests());
        let still = !self.files_take_presses();
        let now = (self.mono)();
        let server = self.tick_server_loads(now, still);
        self.top_load.tick(now, self.settings.ui.show_load, still) || server
    }

    /// The server that is named in the top row.
    pub(crate) fn named_server(&self) -> Option<&std::sync::Arc<RemoteSession>> {
        let session = self.panels[self.active].location.session();
        // (names are shown at all: `enable_host_info`)
        session.filter(|_| {
            self.mode == crate::config::Mode::Classic
                && self.trash_views[self.active].is_none()
                && self.host.is_some()
                && self.settings.ui.show_host
        })
    }

    /// The loads of the servers: only the one whose name stands in the top
    /// row is asked for.
    fn tick_server_loads(&mut self, now: std::time::Instant, still: bool) -> bool {
        use crate::server_load::ServerLoad;
        let (rests, style) = (self.rests(), self.settings.ui.show_load);
        self.server_loads.retain(ServerLoad::is_needed);
        let named = self.named_server().filter(|_| style != LoadStyle::Off);
        let known = |s| self.server_loads.iter().any(|load| load.is_of(s));
        let new = named.filter(|s| !known(s)).and_then(ServerLoad::of);
        let mut news = new.is_some() && !still;
        self.server_loads.extend(new);
        for load in &mut self.server_loads {
            load.rest(rests);
            news |= load.tick(now, style, still, &self.list_readers);
        }
        news
    }

    /// Replace the computer named in front of the F-key bar.
    pub fn set_host(&mut self, host: Option<Host>) {
        self.host = host;
    }

    pub(crate) fn tick_owner(&mut self) -> bool {
        let current = self.panels[self.active].current();
        let uid = current.and_then(|e| e.extra.uid.filter(|_| e.extra.owner.is_none()));
        self.owners.tick(self.loader.owners(), uid)
    }
}

#[cfg(test)]
mod tests;
