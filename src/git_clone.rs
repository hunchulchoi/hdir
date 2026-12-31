//! A new repository from an address, for the Git pane (HDIR-555,
//! `docs/git.md` §6). There is no repository to look at before: what git runs
//! here is the user's own, and the address says where it connects to.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::fs_ops;
use crate::git_commit::Place;
use crate::git_do::{Allowed, End, Order, Progress, Verb, Writer};
use crate::git_fetch::Share;
use crate::git_push::{self, Kind};
use crate::git_run::{PLAIN, Reader, Stop, Trouble};
use crate::git_write;
use crate::gitstat;
use crate::i18n::t;
use crate::places;

/// What the user asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wanted {
    pub address: String,
    /// The folder that gets the new one.
    pub into: PathBuf,
    /// Of the new folder.
    pub name: String,
    pub place: Place,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Cloned {
    /// The new folder.
    pub path: PathBuf,
    /// The address had a login in it: git has written it down.
    pub login: bool,
    /// It has submodules, which were not fetched.
    pub submodules: bool,
}

impl Order {
    pub fn clone_of(wanted: Wanted) -> Order {
        Order {
            clone: Some(wanted),
            ..Order::of(Verb::Clone)
        }
    }
}

/// The address in what was typed: the whole line of a web page may be pasted
/// (`git clone …`). `Err`: why it is none.
pub fn address(typed: &str) -> Result<String, String> {
    let mut text = typed.trim();
    let line = text.strip_prefix("$ ").unwrap_or(text).trim_start();
    let mut words = line.split_whitespace();
    if (words.next(), words.next()) == (Some("git"), Some("clone")) {
        let after = line["git".len()..].trim_start();
        text = after["clone".len()..].trim_start();
    }
    if text.is_empty() {
        return Err(t("주소가 비어 있음", "There is no address").into());
    }
    if text.starts_with('-') {
        return Err(t(
            "옵션은 쓸 수 없음: 주소만 넣으세요",
            "No options here: only the address",
        )
        .into());
    }
    if text.contains(char::is_control) {
        return Err(t(
            "주소에 쓸 수 없는 글자가 있음",
            "The address has a character that cannot be there",
        )
        .into());
    }
    match git_push::kind(text)? {
        Kind::Server if text.contains(char::is_whitespace) => Err(t(
            "주소에 빈칸이 있음: 주소만 넣으세요",
            "There is a blank in the address: only the address",
        )
        .into()),
        Kind::Server => Ok(text.into()),
        Kind::Folder => match text.starts_with('~') {
            true => Ok(places::expand_tilde(text).to_string_lossy().into_owned()),
            false => Ok(text.into()),
        },
    }
}

/// What git would call the folder; empty where that is no name here.
pub fn name_of(address: &str) -> String {
    let server = matches!(git_push::kind(address), Ok(Kind::Server));
    let slash = |c: char| c == '/' || cfg!(windows) && !server && c == '\\';
    let path = match address.split_once("://") {
        // (before the first `/` there is the server, and a login)
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, path)| path),
        None if server => {
            // (`me@[fe80::1]:path`)
            let host = address.split_once('@').map_or(address, |(_, host)| host);
            let end = if host.starts_with('[') { "]:" } else { ":" };
            host.split_once(end).map_or("", |(_, path)| path)
        }
        None => address,
    };
    // (a folder may have these in its name)
    let end = path.find(['?', '#']).filter(|_| server);
    let path = path[..end.unwrap_or(path.len())].trim_end_matches(slash);
    let path = match path.strip_suffix(".git") {
        Some(above) if above.ends_with(slash) => above.trim_end_matches(slash),
        _ => path,
    };
    let last = path.rsplit(slash).next().unwrap_or_default();
    let name = last.strip_suffix(".git").filter(|name| !name.is_empty());
    let name = name.unwrap_or(last);
    match why_no_name(name) {
        None => name.into(),
        Some(_) => String::new(),
    }
}

fn why_no_name(name: &str) -> Option<String> {
    // (what a stranger put in the repository would be the settings and hooks
    // of one around it)
    if name.eq_ignore_ascii_case(".git") {
        let why = t(
            ".git은 git이 쓰는 이름이라 쓸 수 없음",
            ".git is a name that git uses itself",
        );
        return Some(why.into());
    }
    fs_ops::validate_name(name).err().map(|e| e.to_string())
}

/// Why no folder `name` can be made in `into`. Blocking.
fn why_no_folder(into: &Path, name: &str) -> Option<String> {
    if let Some(why) = why_no_name(name) {
        return Some(why);
    }
    let path = into.join(name);
    let e = match path.symlink_metadata() {
        // (git would write into an empty folder; it is somebody's)
        Ok(_) => {
            let name = crate::compare_view::sanitize(name);
            return Some(crate::tr!("이미 있음: {name}", "Already there: {name}"));
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => e,
        Err(_) => crate::apple_double::spare_new(&path).err()?,
    };
    Some(e.to_string())
}

/// How far it is, from the last line that git said. Nothing else of that is
/// shown while it runs: git and a server may write a login there.
pub fn stage(line: &str) -> Option<String> {
    let (what, rest) = line
        .split_once(": ")
        .filter(|(what, _)| *what != "remote")
        .or_else(|| line.strip_prefix("remote: ")?.split_once(": "))?;
    let of_the_server = line.starts_with("remote: ");
    let what = match (what, of_the_server) {
        ("Counting objects" | "Compressing objects", true) => {
            t("서버가 준비", "the server gets it ready")
        }
        ("Receiving objects", false) => t("내려받기", "downloading"),
        ("Resolving deltas", false) => t("변경 풀기", "unpacking"),
        ("Updating files", false) => t("파일 쓰기", "writing files"),
        _ => return None,
    };
    let (percent, rest) = rest.trim_start().split_once("% (")?;
    let percent: u8 = percent.parse().ok().filter(|p| *p <= 100)?;
    let (count, rest) = rest.split_once(')')?;
    let number = |c: char| c.is_ascii_digit() || c == '/';
    let rest = rest.trim().trim_start_matches(',').trim_start();
    let speed = rest.strip_suffix("done.").unwrap_or(rest);
    let speed = speed.trim_end().trim_end_matches(',');
    let unit = |word: &str| {
        let unit = word.strip_suffix("/s").unwrap_or(word);
        matches!(unit, "|" | "bytes" | "KiB" | "MiB" | "GiB")
            || unit.parse::<f64>().is_ok_and(f64::is_finite)
    };
    if !count.chars().all(number) || !speed.split_whitespace().all(unit) {
        return None;
    }
    let gap = if speed.is_empty() { "" } else { " · " };
    Some(format!("{what} {percent}%{gap}{speed}"))
}

/// What git said without its numbers on the way, which are no reason.
fn without_numbers(said: &str) -> String {
    let lines = said.split(['\n', '\r']);
    let kept: Vec<&str> = lines.filter(|line| stage(line.trim()).is_none()).collect();
    kept.join("\n")
}

impl Writer {
    pub(crate) fn try_clone_of(
        &self,
        reader: &Reader,
        wanted: &Wanted,
        allowed: Allowed,
        progress: &Progress,
        stop: Stop,
    ) -> Result<End, Trouble> {
        let Wanted {
            address,
            into,
            name,
            place,
        } = wanted;
        if let Err(why) = git_push::kind(address) {
            return Ok(End::Refused(why));
        }
        if let Some(share) = Share::of(address, into)
            && !allowed(&share.seal)
        {
            return Ok(End::AskShare(Box::new(share)));
        }
        if let Some(why) = why_no_folder(into, name) {
            return Ok(End::Refused(why));
        }
        // (a proxy with a login, and the commands of filters)
        let not_cloned = t("멈춤: clone하지 않음", "Stopped: not cloned");
        let set = match reader.ok(&gitstat::settings_args(into), PLAIN, stop) {
            Err(Trouble::Stopped) => return Ok(End::Refused(not_cloned.into())),
            set => set?,
        };
        let commands = git_write::commands(&gitstat::settings(&set.out), into);
        let mut args: Vec<OsString> = vec!["-C".into(), into.into(), "clone".into()];
        if *place != Place::Terminal {
            args.push("--progress".into());
        }
        // (`--no-local`: from a folder of another user too it is a copy, made
        // as from a server; `submodule.recurse` may be on)
        let options = ["--no-local", "--no-recurse-submodules", "--"];
        args.extend(options.map(OsString::from));
        args.extend([address.into(), name.into()]);
        let mut ran = match place {
            Place::Terminal => self.in_terminal(&args, progress, false)?,
            _ => self.talk_alone(&args, progress)?,
        };
        let path = into.join(name);
        let there = path.symlink_metadata().is_ok();
        let secrets = git_push::secrets(std::iter::once(address));
        if ran.code == Some(0) && there {
            return Ok(End::Cloned(Box::new(Cloned {
                login: !secrets.is_empty(),
                submodules: path.join(".gitmodules").symlink_metadata().is_ok(),
                path,
            })));
        }
        let left = there.then(|| {
            let name = crate::compare_view::sanitize(name);
            crate::tr!(
                "받다 만 폴더가 남아 있음: {name}",
                "The unfinished folder is left: {name}"
            )
        });
        if ran.stopped || !ran.started {
            let why = [Some(not_cloned.to_string()), left];
            return Ok(End::Refused(
                Vec::from_iter(why.into_iter().flatten()).join(" · "),
            ));
        }
        ran.rewrite(without_numbers);
        let hidden: Vec<_> = secrets
            .into_iter()
            .chain(commands.secrets.clone())
            .collect();
        ran.hide(&hidden);
        let mut end = git_push::no_talk(ran, &commands);
        if let End::Failed { why, said, .. } = &mut end {
            // (with a folder there, as when a filter could not log in, git
            // would not do it again)
            if *place != Place::Terminal && !there && git_push::wants_an_answer(&said.join("\n")) {
                return Ok(End::Sign);
            }
            if let Some(left) = left {
                *why = format!("{why} · {left}");
                said.push(left);
            }
        }
        Ok(end)
    }
}

#[cfg(test)]
#[path = "git_clone_tests.rs"]
mod tests;
