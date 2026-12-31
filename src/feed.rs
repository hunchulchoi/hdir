//! Search results shown as a panel list ("feed to panel").
//!
//! The list is an ordinary [`Panel`](crate::panel::Panel) whose `cwd` stays
//! the folder that was searched and whose entries are named by their path
//! below it: `os_name` is the unique path relative to `cwd`, `name` is the
//! file name alone. So `cwd.join(os_name)` is the entry's real file
//! everywhere, two files with one name in different folders are different
//! entries, and the selection (keyed by `os_name`) cannot point at the wrong
//! one. What does not fit a list is refused by [`list_block`], which decides
//! every action.
//!
//! Everything here is free of terminal and panel state, except [`ListVfs`],
//! which stats files and so runs on a loader worker.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::keymap::Action;
use crate::loader::Listing;
use crate::panel::{Entry, EntryKind, Extra, Sort, sort_entries};
use crate::search::Hit;
use crate::vfs::Vfs;

/// What a list says about itself; shared by the panel's location.
#[derive(Debug)]
pub struct ListSession {
    /// Told apart from every other list ever shown (an address could be reused).
    pub id: u64,
    /// The folder that was searched (the panel's `cwd` while it is shown).
    pub root: PathBuf,
    /// The search as typed: name pattern and text, for the title.
    pub query: String,
    /// The search stopped at its hit limit: more files matched.
    pub capped: bool,
    /// The entry the cursor was on in the folder before, to go back to.
    pub back_focus: Option<OsString>,
    /// The whole computer was searched: an entry has its full path for a
    /// name, and `root` is only the folder the panel is in.
    pub whole: bool,
}

static NEXT_LIST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl ListSession {
    pub fn new(root: PathBuf, query: String, capped: bool, back_focus: Option<OsString>) -> Self {
        ListSession {
            id: NEXT_LIST.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            root,
            query,
            capped,
            back_focus,
            whole: false,
        }
    }
}

/// Re-reads the files of a list: each known path below `root` is looked at
/// again, those gone are left out. Never searches.
#[derive(Debug, Clone, Default)]
pub struct ListVfs {
    pub root: PathBuf,
    pub rels: Vec<OsString>,
}

impl Vfs for ListVfs {
    fn list(&self, _dir: &Path, _show_hidden: bool) -> Listing {
        // `_dir` is the root the panel asked about: the list is not read
        // from it, only the files it knows
        let mut skipped = 0;
        let mut items = Vec::with_capacity(self.rels.len());
        for rel in &self.rels {
            let path = crate::platform::exact(&self.root.join(rel));
            match std::fs::symlink_metadata(&path) {
                Ok(meta) => {
                    let name = base_name(rel);
                    let hidden = crate::panel::is_hidden(&name, &meta);
                    items.push(crate::panel::entry_from_meta(
                        &path,
                        name,
                        rel.clone(),
                        &meta,
                        hidden,
                    ));
                }
                // gone since: it simply leaves the list
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => skipped += 1,
            }
        }
        sort_entries(&mut items, Sort::default());
        Ok(crate::panel::Listed::new(items, skipped))
    }

    fn display_path(&self, _dir: &Path) -> String {
        self.root.to_string_lossy().into_owned()
    }
}

/// Placeholder entries for hits (before the first re-read fills in sizes and
/// times): one per file, in the list's default order.
pub fn entries_from_hits(hits: &[Hit]) -> Vec<Entry> {
    // a file with many matching lines is one entry
    let mut seen = std::collections::HashSet::new();
    let mut items: Vec<Entry> = hits
        .iter()
        .filter(|h| seen.insert(h.rel.clone()))
        .map(|h| {
            let name = base_name(h.rel.as_os_str());
            Entry {
                hidden: name.starts_with('.'),
                name,
                os_name: h.rel.clone().into_os_string(),
                kind: if h.is_dir {
                    EntryKind::Dir
                } else {
                    EntryKind::File
                },
                size: 0,
                modified: None,
                mode: 0,
                // not read yet: no size to show or to check a job against
                extra: Extra {
                    no_size: true,
                    no_mode: true,
                    ..Extra::default()
                },
            }
        })
        .collect();
    sort_entries(&mut items, Sort::default());
    items
}

/// The last part of a relative path, lossy.
fn base_name(rel: &std::ffi::OsStr) -> String {
    Path::new(rel)
        .file_name()
        .unwrap_or(rel)
        .to_string_lossy()
        .into_owned()
}

/// `paths` without those that lie inside another of them (a folder and a
/// file in it both picked: the folder takes the file along), without
/// repeats, in the order given. Compared by path components.
pub fn drop_nested(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    // each path asks for its own ancestors: depth lookups, not a pass over
    // every other path (a list holds thousands)
    let all: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let mut seen: HashSet<&Path> = HashSet::new();
    let mut out = Vec::with_capacity(paths.len());
    for p in &paths {
        let inside = p.ancestors().skip(1).any(|a| all.contains(a));
        if !inside && seen.insert(p.as_path()) {
            out.push(p.clone());
        }
    }
    out
}

/// A file name two of `paths` share (compared without regard to case, since
/// a case-blind file system sees them as one): they would land on each other
/// in one destination folder.
pub fn same_name_clash(paths: &[PathBuf]) -> Option<OsString> {
    use unicode_normalization::UnicodeNormalization;
    let mut seen: HashSet<String> = HashSet::new();
    for p in paths {
        let name = p.file_name()?;
        // composed first: a file system may keep one name decomposed (NFD)
        let folded: String = name
            .to_string_lossy()
            .nfc()
            .collect::<String>()
            .to_lowercase();
        if !seen.insert(folded) {
            return Some(name.to_os_string());
        }
    }
    None
}

/// The path of an entry below the search root, as shown (control characters
/// of a name show as `?`): the status row of the panel says it for the entry
/// under the cursor.
pub fn path_text(e: &Entry) -> String {
    crate::search_view::clean(&Path::new(&e.os_name).to_string_lossy())
}

/// How a row of a list names its entry where the whole name is drawn at
/// once: the file name first (it stays when the row is cut short), then its
/// folder below the search root.
pub fn row_name(e: &Entry) -> String {
    let name = crate::search_view::clean(&e.name);
    match Path::new(&e.os_name).parent() {
        Some(dir) if !dir.as_os_str().is_empty() => {
            format!(
                "{name}  ({})",
                crate::search_view::clean(&dir.to_string_lossy())
            )
        }
        _ => name,
    }
}

/// The title of a list panel: what was searched, how many, where.
///
/// `width` is the room there is: the searched folder gives way first (cut
/// from the left, or left out), the rest is cut from the end.
pub fn title(session: &ListSession, shown: usize, width: usize) -> String {
    let query = crate::search_view::clean(&session.query);
    let mut head = crate::tr!("찾기 {query} · {shown}개", "Found {query} · {shown}");
    if session.capped {
        head.push_str(crate::i18n::t(" · 일부만", " · partial"));
    }
    let head = crate::ui::fit_width(&head, width).trim_end().to_string();
    let root = match session.whole {
        true => crate::i18n::t("컴퓨터 전체", "the whole computer").to_string(),
        false => crate::ui::tilde_path(&session.root),
    };
    let room = width.saturating_sub(unicode_width::UnicodeWidthStr::width(head.as_str()) + 3);
    if room >= 8 {
        format!("{head} · {}", crate::ui::tail_width(&root, room))
    } else {
        head
    }
}

/// Why an action does not run on a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListBlock {
    /// A list is not a folder: nothing can be made, copied or compared into it.
    NotAFolder,
    /// The action has no meaning (or is not done yet) for a list.
    Unsupported,
}

impl ListBlock {
    pub fn text(self) -> &'static str {
        match self {
            ListBlock::NotAFolder => crate::i18n::t(
                "찾기 목록은 폴더가 아님: 여기에 만들거나 복사해 넣을 수 없음",
                "A found-files list is not a folder: nothing can be made or put in it",
            ),
            ListBlock::Unsupported => crate::i18n::t(
                "찾기 목록에서는 지원하지 않음",
                "Not supported on a found-files list",
            ),
        }
    }
}

/// Whether `action` may run when the active panel (`here`) or the other one
/// (`other`) shows a list. Every action is decided in [`when_here`] and
/// [`when_other`] without a wildcard: a new one does not compile until it is
/// put on a side.
pub fn list_block(action: Action, here: bool, other: bool) -> Option<ListBlock> {
    let on_here = here.then(|| when_here(action)).flatten();
    on_here.or_else(|| other.then(|| when_other(action)).flatten())
}

/// The active panel shows a list.
fn when_here(action: Action) -> Option<ListBlock> {
    use Action::*;
    match action {
        // there is no folder to make something in, to read the trash into
        // or to compare
        Mkdir | NewFile | TrashView | CompareDirs | Pack | MakeSymlink | CleanFolder => {
            Some(ListBlock::NotAFolder)
        }
        // the files are from the search, not from a listing of hidden ones;
        // a permanent delete checks against the folder's listing on screen
        ToggleHidden | DeletePermanent => Some(ListBlock::Unsupported),
        // a list has no folder whose children could be measured
        DiskUsage => Some(ListBlock::Unsupported),
        // the ports are the system's, not the folder's; a typed path leads
        // away from the list, as `~` does
        Monitor | SystemMonitor | Docker | Services | Packages | Cron | Env | CompanionTools
        | Recipes | Wiki | Git | FailureLog | Journal | Settings | Plugins | Readme | GoToPath
        | CleanDownloads | Update | EditConfig | Reload => None,
        // only the trash view has it
        EmptyTrash | SelectOlder => None,
        // acting on the files, moving about, leaving the list, or having no
        // meaning on the panel at all
        CursorUp | CursorDown | PageUp | PageDown | Home | End | Enter | Parent | SwitchPanel
        | FocusLeft | FocusRight | ToggleSelect | View | Edit | Copy | Move | Rename
        | MultiRename | Delete | Menu | Help | Quit | QuitNoCd | Restart | Undo | CommandLine
        | ToggleMode | ConnectLeft | ConnectRight | LeaveServer | Locations | OpenWith
        | Favorites | History | Tree | FindFiles | FindComputer | FileJump | DirJump
        | CommandPalette | Aliases | FeedPanel | SearchRegex | SearchCase | ShowFolder | Sort
        | Filter | SelectPattern | UnselectPattern | InvertSelect | SelectAll | SelectSameExt
        | UnselectSameExt | Properties | CompareFiles | QuickView | PreviewFull | ThirdColumn
        | PanelCount | ToggleMouse | FollowLog | FollowPause | FollowFilter | FollowFull
        | CycleColumns | CopyPath | Checksum | CompareChecksum | OpenIde | OpenTerminal
        | Subshell | PanelShell | DirToRight | DirToLeft | DirSkip | DirClear | DirApply
        | DirShowOnlyLeft | DirShowOnlyRight | DirShowSame | DirShowNewer | DirShowDiffer
        | DirSubdirs | DirContent | NextHunk | PrevHunk | ToggleEqual | ToggleMarkdown
        | ToggleJson | ToggleEnvMask | Expand | Collapse | ExpandAll | CollapseAll | CancelJob
        | JobList | ScrollLeft | ScrollRight | Search | SearchNext | ItemUp | ItemDown
        | Separator | AddLabeled | AddPair | AddPairLabeled | Hotlist1 | Hotlist2 | Hotlist3
        | Hotlist4 | Hotlist5 | Hotlist6 | Hotlist7 | Hotlist8 | Hotlist9 | GoHome | Confirm
        | Cancel | CopyPathMenu | ContextMenu | ToggleExec | Chmod | Chown | Unpack => None,
    }
}

/// The other panel shows a list: it is not a place to put anything.
fn when_other(action: Action) -> Option<ListBlock> {
    use Action::*;
    match action {
        Copy | Move | CompareDirs => Some(ListBlock::NotAFolder),
        CleanDownloads | CleanFolder | Update | GoHome | CursorUp | CursorDown | PageUp
        | PageDown | Home | End | Enter | Parent | SwitchPanel | FocusLeft | FocusRight
        | ToggleSelect | ToggleHidden | View | Edit | Mkdir | NewFile | Rename | Delete
        | DeletePermanent | TrashView | Menu | Help | Quit | QuitNoCd | Restart | Undo
        | CommandLine | ToggleMode | ConnectLeft | ConnectRight | LeaveServer | Locations
        | OpenWith | Favorites | History | Tree | FindFiles | FindComputer | FileJump | DirJump
        | Aliases | CommandPalette | FeedPanel | SearchRegex | SearchCase | ShowFolder | Sort
        | Filter | SelectPattern | UnselectPattern | InvertSelect | SelectAll | SelectSameExt
        | UnselectSameExt | Properties | MultiRename | CompareFiles | QuickView | PreviewFull
        | ThirdColumn | PanelCount | ToggleMouse | FollowLog | DiskUsage | Monitor
        | SystemMonitor | Docker | Services | Packages | Cron | Env | CompanionTools | Recipes
        | Wiki | Git | FailureLog | Journal | Settings | Plugins | Readme | GoToPath
        | FollowPause | FollowFilter | FollowFull | CycleColumns | CopyPath | Checksum
        | CompareChecksum | DirToRight | DirToLeft | DirSkip | DirClear | DirApply
        | DirShowOnlyLeft | DirShowOnlyRight | DirShowSame | DirShowNewer | DirShowDiffer
        | DirSubdirs | DirContent | NextHunk | PrevHunk | OpenIde | OpenTerminal | Subshell
        | PanelShell | CopyPathMenu | ContextMenu | ToggleEqual | ToggleMarkdown | ToggleJson
        | ToggleEnvMask | Expand | Collapse | ExpandAll | CollapseAll | CancelJob | JobList
        | ScrollLeft | ScrollRight | Search | SearchNext | ItemUp | ItemDown | Separator
        | AddLabeled | AddPair | AddPairLabeled | Hotlist1 | Hotlist2 | Hotlist3 | Hotlist4
        | Hotlist5 | Hotlist6 | Hotlist7 | Hotlist8 | Hotlist9 | Pack | Unpack | ToggleExec
        | Chmod | Chown | MakeSymlink | Confirm | Cancel | EmptyTrash | SelectOlder
        | EditConfig | Reload => None,
    }
}

/// The keys of `selected` whose path lies at or below one of `paths`
/// (all below `cwd`).
pub fn selected_inside(
    selected: &std::collections::HashSet<OsString>,
    cwd: &Path,
    paths: &[PathBuf],
) -> Vec<OsString> {
    // each key looks up its own ancestors: depth lookups, not a pass over
    // every path
    // (Windows: some paths have a `\\?\`, so both sides in one spelling)
    let shown = crate::platform::shown_path;
    let sent: HashSet<PathBuf> = paths.iter().map(|p| shown(p)).collect();
    selected
        .iter()
        .filter(|k| shown(&cwd.join(k)).ancestors().any(|a| sent.contains(a)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::EntryKind;
    use std::fs;

    fn p(s: &str) -> PathBuf {
        Path::new(s).components().collect()
    }

    fn hit(rel: &str, is_dir: bool) -> Hit {
        Hit {
            rel: PathBuf::from(rel),
            is_dir,
            line: None,
            ..Default::default()
        }
    }

    #[test]
    fn nested_sources_are_dropped_by_components_not_by_text() {
        let got = drop_nested(vec![
            p("/r/a"),
            p("/r/a/b.txt"),
            p("/r/ab"),
            p("/r/c/d"),
            p("/r/c"),
            p("/r/a"),
        ]);
        assert_eq!(got, vec![p("/r/a"), p("/r/ab"), p("/r/c")]);
    }

    #[test]
    fn a_composed_and_a_decomposed_name_are_one_name() {
        // Korean 한: one syllable, or its jamo
        let composed = "\u{d55c}.txt";
        let decomposed = "\u{1112}\u{1161}\u{11ab}.txt";
        assert_ne!(composed, decomposed);
        assert!(same_name_clash(&[p("/r/x").join(composed), p("/r/y").join(decomposed)]).is_some());
    }

    #[test]
    fn the_size_and_time_a_search_saw_never_reach_the_panel_as_facts() {
        let seen = Hit {
            size: Some(4096),
            modified: Some(std::time::UNIX_EPOCH),
            ..hit("a.txt", false)
        };
        let got = entries_from_hits(&[seen]);
        assert_eq!(got[0].size, 0);
        assert_eq!(got[0].modified, None);
        assert!(got[0].extra.no_size, "still unread until the first re-read");
    }

    #[test]
    fn a_file_with_many_matching_lines_is_one_entry() {
        let line = |n| Hit {
            line: Some((n, "x".into())),
            ..hit("a.txt", false)
        };
        let got = entries_from_hits(&[line(1), line(5), hit("b.txt", false), line(9)]);
        let names: Vec<_> = got.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, ["a.txt", "b.txt"]);
    }

    #[test]
    fn hits_are_not_read_yet_so_no_size_is_there_to_check_against() {
        let got = entries_from_hits(&[hit("a.txt", false)]);
        assert!(got[0].extra.no_size);
    }

    #[test]
    fn every_list_gets_a_number_of_its_own() {
        let a = ListSession::new(PathBuf::from("/r"), String::new(), false, None);
        let b = ListSession::new(PathBuf::from("/r"), String::new(), false, None);
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn what_is_inside_a_sent_folder_is_found_among_5000_in_no_time() {
        let cwd = p("/r");
        let selected: std::collections::HashSet<OsString> = (0..5000)
            .map(|i| Path::new(&format!("d{i}")).join("f.txt").into_os_string())
            .collect();
        let paths: Vec<PathBuf> = (0..5000)
            .step_by(2)
            .map(|i| cwd.join(format!("d{i}")))
            .collect();
        let t = std::time::Instant::now();
        let got = selected_inside(&selected, &cwd, &paths);
        assert_eq!(got.len(), 2500);
        assert!(
            t.elapsed() < std::time::Duration::from_secs(3),
            "{:?}",
            t.elapsed()
        );
    }

    #[test]
    fn unrelated_sources_keep_their_order() {
        let got = drop_nested(vec![p("/r/z"), p("/r/y/a"), p("/r/x/a")]);
        assert_eq!(got, vec![p("/r/z"), p("/r/y/a"), p("/r/x/a")]);
    }

    #[test]
    fn two_sources_with_one_name_clash_even_in_another_case() {
        assert_eq!(
            same_name_clash(&[p("/r/x/a.txt"), p("/r/y/a.txt")]),
            Some(OsString::from("a.txt"))
        );
        assert!(same_name_clash(&[p("/r/x/a.txt"), p("/r/y/A.TXT")]).is_some());
        assert_eq!(same_name_clash(&[p("/r/x/a.txt"), p("/r/y/b.txt")]), None);
        assert_eq!(same_name_clash(&[]), None);
    }

    #[test]
    fn hits_become_entries_named_by_their_relative_path() {
        let rel = Path::new("sub").join("한글 'q'.txt");
        let hits = vec![
            hit(&rel.to_string_lossy(), false),
            hit("dir", true),
            hit("a.txt", false),
        ];
        let got = entries_from_hits(&hits);
        let keys: Vec<&OsString> = got.iter().map(|e| &e.os_name).collect();
        assert_eq!(got.len(), 3);
        assert_eq!(keys[0], &OsString::from("dir"), "folders first");
        assert!(keys.contains(&&rel.clone().into_os_string()));
        let e = got.iter().find(|e| e.os_name == rel.as_os_str()).unwrap();
        assert_eq!(e.name, "한글 'q'.txt");
        assert_eq!(e.kind, EntryKind::File);
        assert_eq!(got[0].kind, EntryKind::Dir);
    }

    #[test]
    fn a_row_names_the_file_first_and_its_folder_after_and_the_status_the_whole_path() {
        let rel = Path::new("sub").join("deep.d").join("a.txt");
        let got = entries_from_hits(&[hit(&rel.to_string_lossy(), false), hit("b.txt", false)]);
        let rows: Vec<String> = got.iter().map(row_name).collect();
        let deep = format!("a.txt  ({})", Path::new("sub").join("deep.d").display());
        assert!(rows.contains(&deep), "{rows:?}");
        assert!(rows.contains(&"b.txt".to_string()), "{rows:?}");
        let paths: Vec<String> = got.iter().map(path_text).collect();
        assert!(paths.contains(&rel.display().to_string()), "{paths:?}");
        assert!(paths.contains(&"b.txt".to_string()), "{paths:?}");
        let mut odd = got[0].clone();
        odd.os_name = "a\nb".into();
        odd.name = "a\nb".into();
        assert_eq!(path_text(&odd), "a?b");
        assert_eq!(row_name(&odd), "a?b");
    }

    #[test]
    fn the_title_says_what_where_and_how_many() {
        let s = ListSession::new(PathBuf::from("/r"), "*.rs \"needle\"".into(), false, None);
        let t = title(&s, 3, 60);
        assert!(
            t.contains("*.rs \"needle\"") && t.contains('3') && t.contains("/r"),
            "{t}"
        );
        assert!(!t.contains("일부만") && !t.contains("partial"), "{t}");
        let capped = ListSession { capped: true, ..s };
        let t = title(&capped, 3, 60);
        assert!(t.contains("일부만") || t.contains("partial"), "{t}");
    }

    #[test]
    fn a_narrow_title_keeps_what_was_searched_and_gives_up_the_folder_first() {
        let s = ListSession::new(
            PathBuf::from("/a/very/long/folder/that/was/searched"),
            "*.rs".into(),
            true,
            None,
        );
        let w = |t: &str| unicode_width::UnicodeWidthStr::width(t);
        for width in [60, 34, 26, 20, 12, 6] {
            let t = title(&s, 12, width);
            assert!(w(&t) <= width, "{width}: {t:?}");
            assert!(t.starts_with("찾기") || t.starts_with("Found"), "{t}");
        }
        let t = title(&s, 12, 44);
        assert!(t.contains("12") && t.contains("*.rs"), "{t}");
        assert!(t.contains("searched"), "the end of the folder shows: {t}");
    }

    fn two_same_names() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let (x, y) = (t.path().join("x"), t.path().join("y y"));
        fs::create_dir(&x).unwrap();
        fs::create_dir(&y).unwrap();
        fs::write(x.join("a.txt"), "XX").unwrap();
        fs::write(y.join("a.txt"), "Y").unwrap();
        (t, x, y)
    }

    #[test]
    fn the_vfs_stats_each_known_path_and_drops_the_gone_ones() {
        let (t, _, _) = two_same_names();
        let rels: Vec<OsString> = vec![
            Path::new("x").join("a.txt").into_os_string(),
            Path::new("y y").join("a.txt").into_os_string(),
            Path::new("x").join("gone.txt").into_os_string(),
        ];
        let vfs = ListVfs {
            root: t.path().to_path_buf(),
            rels: rels.clone(),
        };
        let crate::panel::Listed {
            entries: got,
            skipped,
            ..
        } = vfs.list(t.path(), false).unwrap();
        assert_eq!(skipped, 0, "a vanished file is not an error");
        assert_eq!(got.len(), 2);
        let sizes: Vec<(OsString, u64, String)> = got
            .iter()
            .map(|e| (e.os_name.clone(), e.size, e.name.clone()))
            .collect();
        assert!(
            sizes.contains(&(rels[0].clone(), 2, "a.txt".into())),
            "{sizes:?}"
        );
        assert!(
            sizes.contains(&(rels[1].clone(), 1, "a.txt".into())),
            "{sizes:?}"
        );
        assert!(got.iter().all(|e| e.kind != EntryKind::Parent));
    }

    #[test]
    fn the_vfs_never_lists_the_root_and_lists_nothing_for_no_paths() {
        let (t, _, _) = two_same_names();
        let vfs = ListVfs {
            root: t.path().to_path_buf(),
            rels: Vec::new(),
        };
        assert!(vfs.list(t.path(), true).unwrap().entries.is_empty());
    }

    #[test]
    fn the_vfs_keeps_folders_first_then_names_like_a_listing() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("zdir")).unwrap();
        fs::write(t.path().join("b.txt"), "").unwrap();
        fs::write(t.path().join("A.txt"), "").unwrap();
        let vfs = ListVfs {
            root: t.path().to_path_buf(),
            rels: vec!["b.txt".into(), "zdir".into(), "A.txt".into()],
        };
        let names: Vec<String> = vfs
            .list(t.path(), false)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, vec!["zdir", "A.txt", "b.txt"]);
    }

    /// The actions a list refuses, whichever side it is on.
    #[test]
    fn a_list_refuses_what_needs_a_folder_and_allows_what_acts_on_files() {
        for a in [Action::Mkdir, Action::TrashView, Action::CompareDirs] {
            assert_eq!(
                list_block(a, true, false),
                Some(ListBlock::NotAFolder),
                "{a:?}"
            );
        }
        assert_eq!(list_block(Action::MultiRename, true, true), None);
        for a in [Action::ToggleHidden, Action::DeletePermanent] {
            assert_eq!(
                list_block(a, true, false),
                Some(ListBlock::Unsupported),
                "{a:?}"
            );
        }
        for a in [
            Action::View,
            Action::Edit,
            Action::Copy,
            Action::Move,
            Action::Delete,
            Action::Rename,
            Action::Properties,
            Action::CopyPath,
            Action::ToggleSelect,
            Action::Enter,
            Action::Parent,
            Action::ShowFolder,
            Action::GoHome,
            Action::CompareFiles,
            Action::Sort,
            Action::Filter,
            Action::QuickView,
            Action::FollowLog,
        ] {
            assert_eq!(list_block(a, true, false), None, "{a:?}");
        }
        // measuring needs a folder: not on a list, and no matter on the other side
        assert_eq!(
            list_block(Action::DiskUsage, true, false),
            Some(ListBlock::Unsupported)
        );
        assert_eq!(list_block(Action::DiskUsage, false, true), None);
        // following a log acts on the cursor file, wherever the list is
        assert_eq!(list_block(Action::FollowLog, true, true), None);
        assert_eq!(list_block(Action::FollowLog, false, true), None);
        for a in [Action::Copy, Action::Move, Action::CompareDirs] {
            assert_eq!(
                list_block(a, false, true),
                Some(ListBlock::NotAFolder),
                "{a:?} into a list"
            );
        }
        for a in [
            Action::View,
            Action::Delete,
            Action::CompareFiles,
            Action::Mkdir,
        ] {
            assert_eq!(list_block(a, false, true), None, "{a:?} with a list aside");
        }
        // neither side is a list: nothing is blocked
        for a in [Action::Mkdir, Action::Copy, Action::MultiRename] {
            assert_eq!(list_block(a, false, false), None);
        }
    }

    #[test]
    fn one_action_blocked_on_either_side_wins_and_here_is_checked_first() {
        assert_eq!(
            list_block(Action::CompareDirs, true, true),
            Some(ListBlock::NotAFolder)
        );
        assert_eq!(
            list_block(Action::ToggleHidden, true, true),
            Some(ListBlock::Unsupported)
        );
    }
}
