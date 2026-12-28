//! Dragging files out to another program: whether a drag starts, and with
//! which files. Pure; the window does the rest.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// What the panel dragged from shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Local,
    Remote,
    Archive,
    List,
    Trash,
}

/// The row the button went down on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grabbed {
    pub name: OsString,
    /// The `..` row.
    pub parent: bool,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Nothing,
    /// Not on this system yet.
    NotHere,
    Refused(Source),
    /// The names to take.
    Files(Vec<OsString>),
}

/// `selection`: the selected names, in the order shown.
pub fn decide(
    outside: bool,
    supported: bool,
    source: Source,
    grabbed: Option<&Grabbed>,
    selection: &[OsString],
) -> Decision {
    let Some(grabbed) = grabbed.filter(|g| outside && !g.parent) else {
        return Decision::Nothing;
    };
    if !supported {
        return Decision::NotHere;
    }
    if source != Source::Local {
        return Decision::Refused(source);
    }
    Decision::Files(match grabbed.selected {
        true => selection.to_vec(),
        false => vec![grabbed.name.clone()],
    })
}

/// Why the system's drag must not be given `paths`, if it must not. `far`:
/// on a network drive (the drag reads each name on the window's thread,
/// which a server that is gone would hang). `plain`: whether the path can be
/// handed to something that reads it as it is spelled.
pub fn refusal(
    paths: &[PathBuf],
    far: impl Fn(&Path) -> bool,
    plain: impl Fn(&Path) -> Result<(), String>,
) -> Option<String> {
    if paths.iter().any(|p| far(p)) {
        return Some(
            crate::i18n::t(
                "네트워크 드라이브의 파일은 창 밖으로 끌어낼 수 없습니다",
                "Files on a network drive cannot be dragged out",
            )
            .into(),
        );
    }
    paths.iter().find_map(|p| plain(p).err())
}

/// What leaving the window with the button down led to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Left {
    Nothing,
    /// A line for the status bar: draw again.
    Said,
    /// Start the system's drag of these.
    Drag(Vec<PathBuf>),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grabbed(name: &str, parent: bool, selected: bool) -> Grabbed {
        Grabbed {
            name: name.into(),
            parent,
            selected,
        }
    }

    fn names(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_drag_starts_outside_the_window_on_a_row_of_local_files() {
        let row = grabbed("a b 한글'.txt", false, false);
        let sel = names(&["x", "y"]);
        let at = |outside, row| decide(outside, true, Source::Local, row, &sel);
        assert_eq!(at(false, Some(&row)), Decision::Nothing);
        assert_eq!(at(true, None), Decision::Nothing);
        assert_eq!(
            at(true, Some(&row)),
            Decision::Files(names(&["a b 한글'.txt"])),
            "a row that is not selected goes alone"
        );
        let picked = grabbed("y", false, true);
        assert_eq!(at(true, Some(&picked)), Decision::Files(sel.clone()));
        let up = grabbed("..", true, false);
        assert_eq!(at(true, Some(&up)), Decision::Nothing);
    }

    fn listed(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    fn spelled(p: &Path) -> Result<(), String> {
        match crate::platform::has_alias_part(p) {
            true => Err("alias".into()),
            false => Ok(()),
        }
    }

    #[test]
    fn one_file_on_a_network_drive_stops_the_whole_drag() {
        let far = |p: &Path| p.starts_with("/net");
        let why = |list: &[&str]| refusal(&listed(list), far, spelled);
        assert_eq!(why(&["/a b", "/c/한글's"]), None);
        assert!(why(&["/a b", "/net/x"]).is_some());
        assert_eq!(why(&[]), None);
    }

    #[test]
    fn a_name_the_shell_would_read_as_another_is_not_dragged() {
        for name in ["/a/x.", "/a/x ", "/a./x"] {
            let why = refusal(&listed(&["/ok", name]), |_| false, spelled);
            assert_eq!(why.as_deref(), Some("alias"), "{name:?}");
        }
    }

    /// The very check the window uses, where it says something.
    #[cfg(windows)]
    #[test]
    fn windows_refuses_a_name_ending_in_a_dot() {
        let paths = listed(&[r"C:\a\x."]);
        assert!(refusal(&paths, |_| false, crate::platform::plain_only).is_some());
    }

    #[test]
    fn other_places_and_other_systems_say_no() {
        let row = grabbed("a", false, false);
        for source in [Source::Remote, Source::Archive, Source::List, Source::Trash] {
            let got = decide(true, true, source, Some(&row), &[]);
            assert_eq!(got, Decision::Refused(source));
        }
        let got = decide(true, false, Source::Local, Some(&row), &[]);
        assert_eq!(got, Decision::NotHere);
        assert_eq!(
            decide(false, false, Source::Local, Some(&row), &[]),
            Decision::Nothing
        );
    }
}
