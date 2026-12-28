//! The rows of the location list (Alt+F1/F2, HDIR-306): local, the drives,
//! a divider, the servers, narrowed by what was typed. Pure.

use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;
use unicode_width::UnicodeWidthStr;

use crate::drives::{Drive, Info};
use crate::search_view::clean;
use crate::servers::{self, Server, ServerConfig, SshHost};
use crate::ui::{human_size, tail_width};

/// Where a server row was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub file: PathBuf,
    /// From 1; 0 = unknown.
    pub line: usize,
}

/// One row and what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Local,
    Drive(Drive),
    /// The line between the drives and the servers.
    Rule,
    /// An alias of the ssh config.
    Host {
        server: Server,
        origin: Origin,
    },
    /// A `[[servers]]` entry of `config.toml`.
    Server {
        server: Server,
        origin: Option<Origin>,
    },
}

/// The rows that match `query`, in the order shown. `config_file` is the
/// `config.toml` the `[[servers]]` entries came from.
pub fn rows(
    drives: &[Drive],
    hosts: &[SshHost],
    config: &[ServerConfig],
    config_file: Option<&Path>,
    query: &str,
) -> Vec<Row> {
    let query = folded(query);
    let found = |text: &str| folded(text).contains(&query);
    let mut rows = Vec::new();
    if found("로컬") || found("local") {
        rows.push(Row::Local);
    }
    rows.extend(
        drives
            .iter()
            .filter(|d| found(&d.name) || found(&d.root.to_string_lossy()))
            .map(|d| Row::Drive(d.clone())),
    );
    let servers: Vec<Row> = servers::merge(hosts, config)
        .0
        .into_iter()
        .filter(|s| found(&s.name) || found(&address(s, hosts)))
        .filter_map(|server| {
            // (as in `merge`: an entry without a host is only a theme rule)
            let entry = config.iter().find(|c| {
                c.host.is_some() && c.name.as_ref().or(c.host.as_ref()) == Some(&server.name)
            });
            if let Some(entry) = entry {
                let origin = config_file.map(|file| Origin {
                    file: file.to_path_buf(),
                    line: entry.line,
                });
                return Some(Row::Server { server, origin });
            }
            // the first `Host` line of an alias is the one ssh reads first
            let host = hosts.iter().find(|h| h.alias == server.name)?;
            let origin = Origin {
                file: host.source.clone(),
                line: host.line,
            };
            Some(Row::Host { server, origin })
        })
        .collect();
    if !servers.is_empty() && rows.iter().any(|r| matches!(r, Row::Drive(_))) {
        rows.push(Row::Rule);
    }
    rows.extend(servers);
    rows
}

/// The drive rows matching `query`, in the order given (for the directory tree
/// drive picker: drives only, no Local entry and no servers).
pub fn drive_rows(drives: &[Drive], query: &str) -> Vec<Row> {
    let query = folded(query);
    let found = |text: &str| folded(text).contains(&query);
    drives
        .iter()
        .filter(|d| found(&d.name) || found(&d.root.to_string_lossy()))
        .map(|d| Row::Drive(d.clone()))
        .collect()
}

/// Composed and lower case: a macOS volume name can be decomposed.
fn folded(s: &str) -> String {
    s.nfc().collect::<String>().to_lowercase()
}

/// Where a server leads: `user@hostname` for an ssh alias, when known.
pub fn address(server: &Server, hosts: &[SshHost]) -> String {
    hosts
        .iter()
        .find(|h| server.from_ssh_config && h.alias == server.host)
        .and_then(|h| {
            let host = h.hostname.as_deref()?;
            Some(match &h.user {
                Some(u) => format!("{u}@{host}"),
                None => host.to_string(),
            })
        })
        .unwrap_or_else(|| server.host.clone())
}

/// Columns of a drive row before its space; a longer path loses its start.
const DRIVE_WIDTH: usize = 44;

/// The text of each row (the space of a drive is apart, see [`space_text`]).
/// The drive rows are padded to one width, so that the space lines up.
pub fn labels(rows: &[Row], hosts: &[SshHost]) -> Vec<String> {
    // composed: a decomposed name takes other widths than it is drawn with
    let composed = |s: &str| clean(&s.nfc().collect::<String>());
    let drive = |d: &Drive| {
        let name = composed(&d.name);
        let path = composed(&d.root.to_string_lossy());
        if name.is_empty() {
            return path;
        }
        let room = DRIVE_WIDTH.saturating_sub(name.width() + 2).max(12);
        format!("{name}  {}", tail_width(&path, room))
    };
    let widest = rows
        .iter()
        .filter_map(|r| match r {
            Row::Drive(d) => Some(drive(d).width()),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    rows.iter()
        .map(|r| match r {
            Row::Local => crate::i18n::t("로컬", "Local").to_string(),
            Row::Drive(d) => {
                let text = drive(d);
                let pad = " ".repeat(widest.saturating_sub(text.width()));
                text + &pad
            }
            Row::Rule => String::new(),
            Row::Host { server, .. } | Row::Server { server, .. } => {
                let (name, at) = (clean(&server.name), clean(&address(server, hosts)));
                if name == at {
                    name
                } else {
                    format!("{name}  ({at})")
                }
            }
        })
        .collect()
}

/// The text of the space column: the answer, `…` while `pending`, else blank
/// (slow or unknown). Always one width.
pub fn space_text(info: Option<&Info>, pending: bool) -> String {
    let text = match info.and_then(|i| i.space) {
        Some((free, total)) => {
            let (free, total) = (human_size(free), human_size(total));
            crate::tr!("{free:>7} 여유 / {total:>7}", "{free:>7} free / {total:>7}")
        }
        None if pending => "…".to_string(),
        None => String::new(),
    };
    let pad = " ".repeat(SPACE_WIDTH.saturating_sub(text.width()));
    text + &pad
}

/// The widest space text (`1023.9G free / 1023.9G`).
const SPACE_WIDTH: usize = 22;

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(name: &str, root: &str) -> Drive {
        Drive {
            name: name.into(),
            root: root.into(),
        }
    }

    fn host(alias: &str, file: &str, line: usize) -> SshHost {
        SshHost {
            alias: alias.into(),
            hostname: Some(format!("{alias}.example")),
            user: Some("me".into()),
            port: None,
            source: file.into(),
            line,
        }
    }

    fn entry(name: &str, host: &str, line: usize) -> ServerConfig {
        ServerConfig {
            name: Some(name.into()),
            host: Some(host.into()),
            line,
            ..Default::default()
        }
    }

    fn kinds(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Local => "local".into(),
                Row::Drive(d) => format!("drive {}", d.root.display()),
                Row::Rule => "rule".into(),
                Row::Host { server, origin } => {
                    format!(
                        "host {} {}:{}",
                        server.name,
                        origin.file.display(),
                        origin.line
                    )
                }
                Row::Server { server, origin } => format!(
                    "server {} {}",
                    server.name,
                    origin.as_ref().map_or("?".into(), |o| format!(
                        "{}:{}",
                        o.file.display(),
                        o.line
                    ))
                ),
            })
            .collect()
    }

    #[test]
    fn every_row_has_its_kind_and_where_it_was_written() {
        let drives = [drive("Root", "/")];
        // the first `Host` line of an alias is the one that counts
        let hosts = [host("web", "/s/config", 3), host("web", "/s/more", 9)];
        let cfg = [entry("prod", "p", 2), entry("web", "web", 7)];
        let got = rows(&drives, &hosts, &cfg, Some(Path::new("/c/config.toml")), "");
        assert_eq!(
            kinds(&got),
            [
                "local",
                "drive /",
                "rule",
                "server prod /c/config.toml:2",
                "server web /c/config.toml:7",
            ]
        );
        let got = rows(&[], &hosts, &[], None, "");
        assert_eq!(kinds(&got), ["local", "host web /s/config:3"]);
        let got = rows(&drives, &[], &[], None, "");
        assert_eq!(
            kinds(&got),
            ["local", "drive /"],
            "no line below the drives"
        );
    }

    #[test]
    fn typing_narrows_by_name_path_and_address() {
        // a macOS volume name can be decomposed: 한글 typed composed
        let nfd = "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}";
        let drives = [
            drive(nfd, &format!("/Volumes/{nfd}")),
            drive("My Stick", "/Volumes/My Stick"),
        ];
        let hosts = [host("web", "/s/config", 1)];
        let narrowed = |q: &str| kinds(&rows(&drives, &hosts, &[], None, q));
        assert_eq!(narrowed("한글").len(), 1);
        assert_eq!(narrowed("my st"), ["drive /Volumes/My Stick"]);
        assert_eq!(narrowed("WEB.EXAMPLE"), ["host web /s/config:1"]);
        assert_eq!(
            narrowed("e"),
            [
                "drive /Volumes/".to_string() + nfd,
                "drive /Volumes/My Stick".into(),
                "rule".into(),
                "host web /s/config:1".into()
            ]
        );
        assert_eq!(narrowed("local"), ["local"]);
        assert_eq!(narrowed("로컬"), ["local"]);
        assert!(narrowed("zzz").is_empty());
    }

    #[test]
    fn the_space_column_is_blank_for_a_drive_that_does_not_answer() {
        let info = Info {
            space: Some((5 * 1024 * 1024 * 1024, 2_000_000_000_000)),
            name: None,
        };
        let got = space_text(Some(&info), false);
        assert!(got.contains("5.0G") && got.contains("1.8T"), "{got}");
        let wait = space_text(None, true);
        assert_eq!(wait.trim(), "…");
        let blank = space_text(None, false);
        assert_eq!(blank.trim(), "");
        // one width, so the box does not jump when answers arrive
        for other in [&wait, &blank] {
            assert_eq!(
                unicode_width::UnicodeWidthStr::width(other.as_str()),
                unicode_width::UnicodeWidthStr::width(got.as_str())
            );
        }
        assert_eq!(space_text(Some(&Info::default()), false), blank);
    }

    #[test]
    fn a_decomposed_name_is_shown_composed_and_the_path_is_kept() {
        let nfd = "\u{1112}\u{1161}\u{11ab}";
        let drives = [drive(nfd, &format!("/Volumes/{nfd}"))];
        let got = rows(&drives, &[], &[], None, "");
        assert_eq!(labels(&got, &[])[1], "\u{d55c}  /Volumes/\u{d55c}");
        assert_eq!(got[1], Row::Drive(drives[0].clone()), "the path as it is");
    }
}
