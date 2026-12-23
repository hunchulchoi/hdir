//! What the screen says about who and where: the OS and the name of the
//! computer hdir runs on (in front of the Classic F-key bar), and the owner
//! of the entry under the cursor (in the bottom bar).

use crate::panel::Entry;
use crate::ui::{fit_width, fkey_bodies};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use unicode_width::UnicodeWidthStr;

/// Widest the computer name and an owner name are drawn.
const NAME_MAX: usize = 24;
const OWNER_MAX: usize = 12;

/// The OS and the computer name, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    os: String,
    name: String,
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
        // (an address used as a name stays whole)
        let first = match host_name.trim().parse::<std::net::IpAddr>() {
            Ok(_) => host_name.trim(),
            Err(_) => host_name.split('.').next().unwrap_or_default().trim(),
        };
        Some(Host {
            os: label(os, NAME_MAX)?,
            name: label(first, NAME_MAX)?,
        })
    }

    /// The computer hdir runs on. Reads a file and asks the system: once, at
    /// start-up.
    pub fn this() -> Option<Host> {
        Host::new(&os_name(), &computer_name())
    }
}

#[cfg(target_os = "linux")]
fn os_name() -> String {
    let text = ["/etc/os-release", "/usr/lib/os-release"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    linux_name(&text)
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

/// The text of the cell in front of the F-key bar `keys` on a screen `width`
/// wide: OS and name, the name alone, or `None` when there is no room.
pub fn cell(host: &Host, width: usize, keys: &[(String, String)]) -> Option<String> {
    [
        format!(" {} {} ", host.os, host.name),
        format!(" {} ", host.name),
    ]
    .into_iter()
    // one more column for the divider
    .find(|text| keys_fit(width, text.width() + 1, keys))
}

/// An owner name as the bottom bar shows it.
pub fn owner_label(owner: &str) -> Option<String> {
    label(owner, OWNER_MAX)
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

/// Finds the name of a user; may block.
type Lookup = Arc<dyn Fn(u32) -> Arc<str> + Send + Sync>;

/// A user and the name found.
type Answer = (u32, Arc<str>);

/// The owner names the bottom bar shows, asked for one at a time as the
/// cursor meets a new user, on a thread of their own: a slow directory
/// service holds up neither the screen nor a listing.
#[derive(Default)]
pub struct Owners {
    worker: Option<(Sender<u32>, Receiver<Answer>)>,
    /// `None`: asked, no answer yet.
    names: HashMap<u32, Option<Arc<str>>>,
}

impl Owners {
    fn start(lookup: Lookup) -> Owners {
        let (ask, asked) = channel::<u32>();
        let (tx, answers) = channel();
        // (ends with the program, or once `ask` is dropped)
        let work = move || {
            for uid in asked {
                if tx.send((uid, lookup(uid))).is_err() {
                    return;
                }
            }
        };
        let started = std::thread::Builder::new()
            .name("hdir-owner".into())
            .spawn(work);
        Owners {
            worker: started.is_ok().then_some((ask, answers)),
            names: HashMap::new(),
        }
    }

    /// The owner of `entry`, if known by now.
    pub fn of<'a>(&'a self, entry: &'a Entry) -> Option<&'a str> {
        let known = |uid| self.names.get(&uid)?.as_deref();
        entry
            .extra
            .owner
            .as_deref()
            .or_else(|| entry.extra.uid.and_then(known))
    }

    /// Ask for `uid` if nobody did, and take the answers in; `true` when one
    /// came.
    fn tick(&mut self, uid: Option<u32>) -> bool {
        let Some((ask, answers)) = &self.worker else {
            return false;
        };
        if let Some(uid) = uid
            && !self.names.contains_key(&uid)
        {
            self.names.insert(uid, None);
            let _ = ask.send(uid);
        }
        let mut came = false;
        for (uid, name) in answers.try_iter() {
            self.names.insert(uid, Some(name));
            came = true;
        }
        came
    }
}

impl crate::app::App {
    /// What only the real program asks for: the computer's name, and the
    /// owner of the entry under the cursor.
    pub fn enable_host_info(&mut self) {
        self.set_host(Host::this());
        self.owners = Owners::start(Arc::new(crate::panel::owner_for));
    }

    /// Replace the computer named in front of the F-key bar.
    pub fn set_host(&mut self, host: Option<Host>) {
        self.host = host;
    }

    pub(crate) fn tick_owner(&mut self) -> bool {
        let current = self.panels[self.active].current();
        let uid = current.and_then(|e| e.extra.uid.filter(|_| e.extra.owner.is_none()));
        self.owners.tick(uid)
    }
}

#[cfg(test)]
mod tests;
