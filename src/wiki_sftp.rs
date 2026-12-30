//! The shared wiki of a server without `sh`, over SFTP (HDIR-544). It is only
//! read: docs/wiki-write.md says why nothing is written there.
//!
//! The index asks for one thing at a time, so that whatever the panel asks
//! for meanwhile on the same connection waits for one answer at most.

use crate::dircmp::NameRule;
use crate::i18n::t;
use crate::session::RemoteSession;
use crate::sftp::{Sftp, SftpError};
use crate::sftp_panel::{
    DIR, FILE, LINK, NotRead, kind_of, on_conn, open_file, plain_folder, typed, wire, within,
};
use crate::wiki::{
    MAX_COMPONENT_BYTES, MAX_SCAN_DEPTH, MAX_WIKI_BYTES, MAX_WIKI_PAGES, WikiIndex, rel_to_folder,
    valid_segment,
};
use crate::wiki_io::{ReadOutcome, ScanOutcome, WIKI_REMOTE_TIMEOUT, decode_windows_doc};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// So many folders are looked into, and so many names of each.
const MAX_FOLDERS: usize = 1000;
const MAX_NAMES: usize = 5000;

fn rule(windows: bool) -> NameRule {
    NameRule {
        fold_case: windows,
        nfc: false,
    }
}

/// The wiki folder as it is sent to the server.
fn root(s: &RemoteSession, wiki_dir: &Path) -> Vec<u8> {
    let (dir, windows) = (wiki_dir.to_string_lossy(), s.sftp_windows());
    wire(&typed(b"/", s.sftp_home(), &dir, windows), windows)
}

fn below(dir: &[u8], name: &str) -> Vec<u8> {
    let dir = dir.strip_suffix(b"/").unwrap_or(dir);
    [dir, b"/", name.as_bytes()].concat()
}

/// A page that may be opened: on Windows none that stands for a device or a
/// stream, or for a folder whose name Windows would shorten.
fn may_open(rel: &Path, windows: bool) -> bool {
    let plain = |name: &str| {
        let stem = name.strip_suffix(".md").unwrap_or(name);
        [name, stem].into_iter().all(crate::fs_ops::windows_name_ok)
    };
    let names = rel.to_string_lossy().replace('\\', "/");
    rel_to_folder(rel, windows).is_some() && (!windows || names.split('/').all(plain))
}

/// The pages of `wiki_dir`.
pub fn scan(s: &RemoteSession, wiki_dir: &Path, cancel: &AtomicBool) -> ScanOutcome {
    scan_within(s, wiki_dir, cancel, WIKI_REMOTE_TIMEOUT)
}

fn scan_within(
    s: &RemoteSession,
    wiki_dir: &Path,
    cancel: &AtomicBool,
    limit: Duration,
) -> ScanOutcome {
    let (at, windows) = (root(s, wiki_dir), s.sftp_windows());
    let found = within(limit, cancel, |over| {
        on_conn(s, |sftp| walk(sftp, &at, windows, over))
    });
    match found {
        Ok(index) => ScanOutcome::Ready(index),
        Err(NotRead::Sftp(SftpError::Cancelled)) => {
            ScanOutcome::Denied(crate::session::timeout_msg().into())
        }
        Err(NotRead::Folder) => {
            ScanOutcome::Denied(t("위키 경로가 폴더가 아님", "Wiki path is not a directory").into())
        }
        Err(e) => ScanOutcome::Denied(crate::dialog::clean(&e.message(s))),
    }
}

/// A folder that cannot be read, or a limit, leaves the rest of the index;
/// only the wiki folder itself is an error.
fn walk(sftp: &Sftp, root: &[u8], windows: bool, over: &AtomicBool) -> Result<WikiIndex, NotRead> {
    let empty = WikiIndex::new(windows, rule(windows));
    // most servers have none: that is one question
    let mut attrs = match sftp.lstat(root, over) {
        Err(SftpError::NoSuchFile) => return Ok(empty),
        a => a?,
    };
    if kind_of(&attrs) == LINK {
        attrs = match sftp.stat(root, over) {
            Err(SftpError::NoSuchFile) => return Err(NotRead::Broken),
            a => a?,
        };
    }
    if kind_of(&attrs) != DIR {
        return Err(NotRead::Folder);
    }
    // (asked by name: the server knows whether the case of a letter counts)
    let has = |name: &str, kind| match sftp.lstat(&below(root, name), over) {
        Ok(attrs) => Ok(kind_of(&attrs) == kind),
        Err(SftpError::NoSuchFile) => Ok(false),
        Err(e) => Err(e),
    };
    let (mut truncated, mut late, mut errors, mut seen) = (false, false, 0, 0);
    let mut pages = Vec::new();
    match has("index.md", FILE) {
        Ok(true) => pages.push(PathBuf::from("index.md")),
        Ok(false) => {}
        // (the pages of the folders may be read all the same)
        Err(SftpError::Denied | SftpError::Failure { .. }) => errors += 1,
        Err(e) => return Err(e.into()),
    }
    let mut folders = VecDeque::new();
    if has("pages", DIR)? {
        folders.push_back(("pages".to_string(), 1));
    }
    'folders: while let Some((rel, depth)) = folders.pop_front() {
        seen += 1;
        let at = below(root, &rel);
        let listed = plain_folder(sftp, &at, windows, over).and_then(|plain| match plain {
            true => sftp.read_dir(&at, MAX_NAMES, over),
            // (what is behind a link is not read)
            false => Ok((Vec::new(), false)),
        });
        let mut list = match listed {
            Ok((list, more)) => {
                truncated |= more;
                list
            }
            Err(SftpError::Cancelled) => {
                (truncated, late) = (true, true);
                break;
            }
            Err(e) if !sftp.is_alive() => return Err(e.into()),
            Err(_) => {
                errors += 1;
                continue;
            }
        };
        list.sort_by(|a, b| a.name.cmp(&b.name));
        for e in list {
            let Ok(name) = String::from_utf8(e.name) else {
                continue;
            };
            // (a long name would be kept once for each folder in it)
            if !valid_segment(&name, MAX_COMPONENT_BYTES, windows) {
                continue;
            }
            let rel = format!("{rel}/{name}");
            match kind_of(&e.attrs) {
                DIR if depth < MAX_SCAN_DEPTH => {
                    if windows && !crate::fs_ops::windows_name_ok(&name) {
                        continue;
                    }
                    if seen + folders.len() == MAX_FOLDERS {
                        truncated = true;
                        continue;
                    }
                    folders.push_back((rel, depth + 1));
                }
                FILE if name.ends_with(".md") => {
                    let rel = PathBuf::from(rel);
                    if !may_open(&rel, windows) {
                        continue;
                    }
                    if pages.len() == MAX_WIKI_PAGES {
                        truncated = true;
                        break 'folders;
                    }
                    pages.push(rel);
                }
                _ => {}
            }
        }
    }
    let mut index = WikiIndex::from_rel_files(pages, windows, rule(windows));
    index.truncated = truncated;
    index.late = late;
    index.scan_errors = errors;
    Ok(index)
}

/// One page of `wiki_dir`; no link or junction below it is gone through.
pub fn read(
    s: &RemoteSession,
    wiki_dir: &Path,
    rel_file: &Path,
    cancel: &AtomicBool,
) -> ReadOutcome {
    let (at, windows) = (root(s, wiki_dir), s.sftp_windows());
    if !may_open(rel_file, windows) {
        return ReadOutcome::Error(t("잘못된 위키 경로", "Invalid wiki path").into());
    }
    let rel = rel_file.to_string_lossy().replace('\\', "/");
    let bytes = within(WIKI_REMOTE_TIMEOUT, cancel, |over| {
        on_conn(s, |sftp| page(sftp, &at, &rel, windows, over))
    });
    match bytes {
        Ok(Some(bytes)) => decode_windows_doc(&bytes),
        Ok(None) => ReadOutcome::Error(
            t(
                "위키 안의 심볼릭 링크는 읽지 않음",
                "Symlinks inside wiki are not read",
            )
            .into(),
        ),
        Err(NotRead::Missing) => ReadOutcome::Missing,
        Err(NotRead::Sftp(SftpError::Cancelled)) => {
            ReadOutcome::Error(crate::session::timeout_msg().into())
        }
        Err(e) => ReadOutcome::Error(crate::dialog::clean(&e.message(s))),
    }
}

/// `None`: a link is on the way, or the page is one.
fn page(
    sftp: &Sftp,
    root: &[u8],
    rel: &str,
    windows: bool,
    over: &AtomicBool,
) -> Result<Option<Vec<u8>>, NotRead> {
    let mut at = root.to_vec();
    let mut names = rel.split('/').peekable();
    while let Some(name) = names.next() {
        at = below(&at, name);
        let kind = kind_of(&sftp.lstat(&at, over)?);
        let folder = names.peek().is_some();
        if kind == LINK || folder && !plain_folder(sftp, &at, windows, over)? {
            return Ok(None);
        }
    }
    let mut bytes = Vec::new();
    open_file(sftp, &at, over)?.copy(MAX_WIKI_BYTES as u64 + 1, &mut bytes, over)?;
    match over.load(Ordering::SeqCst) {
        true => Err(NotRead::Sftp(SftpError::Cancelled)),
        false => Ok(Some(bytes)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp_fake::{FakeFs, Node};
    use crate::testutil::{FakeCmd, ok, sftp_session};
    use crate::wiki::MatchKind;
    use std::sync::Arc;

    const AT: &str = "/C:/Users/me/AppData/Roaming/hdir/wiki";
    const DIR_OF: &str = "~/AppData/Roaming/hdir/wiki";
    const LONG: Duration = Duration::from_secs(600);

    fn server(nodes: &[(&str, Node)]) -> (FakeFs, Arc<RemoteSession>) {
        let nodes: Vec<(String, Node)> = nodes
            .iter()
            .map(|(at, node)| (format!("{AT}/{at}"), node.clone()))
            .collect();
        let mut nodes: Vec<(&str, Node)> = nodes
            .iter()
            .map(|(at, node)| (at.as_str(), node.clone()))
            .collect();
        nodes.push(("/C:/Users/me/x", Node::Dir));
        nodes.push(("/C:/else/a.md", text("# secret\n")));
        let fs = FakeFs::new("/C:/Users/me", &nodes);
        let session = sftp_session(FakeCmd::new(|_| ok("")), &fs);
        (fs, session)
    }

    fn text(text: &str) -> Node {
        Node::File(text.as_bytes().to_vec())
    }

    fn index(s: &RemoteSession) -> WikiIndex {
        let never = AtomicBool::new(false);
        match scan_within(s, Path::new(DIR_OF), &never, LONG) {
            ScanOutcome::Ready(index) if !index.late => index,
            ScanOutcome::Ready(_) => panic!("cut short"),
            ScanOutcome::Denied(why) => panic!("{why}"),
        }
    }

    fn files(index: &WikiIndex) -> Vec<String> {
        index
            .entries()
            .map(|e| e.rel_file.to_string_lossy().into_owned())
            .collect()
    }

    fn page_of(s: &RemoteSession, rel: &str) -> Result<String, String> {
        let never = AtomicBool::new(false);
        match read(s, Path::new(DIR_OF), Path::new(rel), &never) {
            ReadOutcome::Doc(doc) => Ok(doc.clean_source.clone()),
            ReadOutcome::Missing => Err("missing".into()),
            ReadOutcome::Error(why) => Err(why),
        }
    }

    #[test]
    fn pages_of_a_windows_server_belong_to_the_folders_of_its_panel() {
        let (fs, s) = server(&[
            ("index.md", text("# all\n")),
            ("pages/C/Work.md", text("# work\n")),
            ("pages/C/Work/deep/a b.md", text("# deep\n")),
            ("pages/C/readme.txt", text("no")),
            ("other/x.md", text("no")),
        ]);
        let index = index(&s);
        assert!(!index.truncated && index.scan_errors == 0);
        assert_eq!(index.len(), 3, "{:?}", files(&index));
        // the panel says `/C:/…`, and the case of a name does not count
        for (cwd, rel, kind) in [
            ("/C:/Work", "pages/C/Work.md", MatchKind::Exact),
            ("/C:/work", "pages/C/Work.md", MatchKind::Exact),
            ("/C:/Work/src", "pages/C/Work.md", MatchKind::Inherited),
            ("/D:", "index.md", MatchKind::Inherited),
            ("/", "index.md", MatchKind::Exact),
        ] {
            let found = index.resolve(Path::new(cwd)).unwrap();
            assert_eq!(
                (found.entry.rel_file.to_str(), found.kind),
                (Some(rel), kind)
            );
        }
        assert_eq!(page_of(&s, "pages/C/Work.md").unwrap().trim(), "# work");
        assert_eq!(page_of(&s, "pages/C/gone.md"), Err("missing".into()));
        // nothing is written, made, renamed or taken away
        let log = &fs.tree.lock().unwrap().log;
        let writes = |kind: &u8| matches!(kind, 6 | 9 | 10 | 13 | 14 | 15 | 18 | 20 | 200);
        assert!(!log.iter().any(|(kind, _)| writes(kind)));
    }

    #[test]
    fn the_case_of_a_letter_does_not_count_on_windows_at_the_top_either() {
        let (fs, s) = server(&[("Index.md", text("# a\n")), ("Pages/C/a.md", text("# b\n"))]);
        fs.tree.lock().unwrap().folds = true;
        assert_eq!(files(&index(&s)), ["index.md", "pages/C/a.md"]);
        assert_eq!(page_of(&s, "pages/C/a.md").unwrap().trim(), "# b");
        // an overview that may not be read leaves the pages
        fs.tree
            .lock()
            .unwrap()
            .denied
            .push(format!("{AT}/index.md"));
        let part = index(&s);
        assert_eq!((files(&part).len(), part.scan_errors), (1, 1));
    }

    #[test]
    fn a_server_without_a_wiki_is_asked_one_thing() {
        let (fs, s) = server(&[]);
        assert!(index(&s).is_empty());
        assert_eq!(fs.tree.lock().unwrap().log.len(), 1);
    }

    #[test]
    fn links_and_junctions_inside_are_not_gone_through() {
        let (_fs, s) = server(&[
            ("pages/C/plain.md", text("# plain\n")),
            ("pages/C/link.md", Node::Link("/C:/else/a.md")),
            ("pages/C/junction", Node::Junction("/C:/else")),
        ]);
        assert_eq!(files(&index(&s)), ["pages/C/plain.md"]);
        // nor when the list is older than the link
        for rel in ["pages/C/link.md", "pages/C/junction/a.md"] {
            let why = page_of(&s, rel).unwrap_err();
            assert!(why.contains("링크") || why.contains("link"), "{why}");
        }
    }

    #[test]
    fn names_that_windows_takes_for_something_else_are_never_opened() {
        let nodes = [
            ("pages/C/ok.md", text("# ok\n")),
            ("pages/C/CON.md", text("x")),
            ("pages/C/com1/a.md", text("x")),
            ("pages/C/a:b.md", text("x")),
            ("pages/C/dot./a.md", text("x")),
            ("pages/C/end .md", text("x")),
        ];
        assert_eq!(files(&index(&server(&nodes).1)), ["pages/C/ok.md"]);
        let (fs, s) = server(&nodes);
        for rel in ["CON.md", "com1/a.md", "a:b.md", "dot./a.md", "end .md"] {
            assert!(page_of(&s, &format!("pages/C/{rel}")).is_err(), "{rel}");
        }
        assert!(fs.tree.lock().unwrap().log.is_empty(), "not even asked for");
    }

    #[test]
    fn a_part_that_cannot_be_read_or_is_too_much_is_told() {
        let (fs, s) = server(&[("pages/C/a.md", text("x")), ("pages/D/b.md", text("x"))]);
        fs.tree.lock().unwrap().denied.push(format!("{AT}/pages/C"));
        let part = index(&s);
        assert_eq!((files(&part).len(), part.scan_errors), (1, 1));
        // also where the answer is that the path is not there
        fs.tree.lock().unwrap().denied.clear();
        fs.tree.lock().unwrap().too_long = Some(format!("{AT}/pages/D"));
        let part = index(&s);
        assert_eq!((files(&part).len(), part.scan_errors), (1, 1));
        assert_eq!(page_of(&s, "pages/D/b.md"), Err("missing".into()));
        // the wiki folder itself is an error
        fs.tree.lock().unwrap().denied.push(AT.into());
        let never = AtomicBool::new(false);
        let out = scan(&s, Path::new(DIR_OF), &never);
        assert!(matches!(out, ScanOutcome::Denied(_)));

        let many: Vec<String> = (0..=MAX_WIKI_PAGES)
            .map(|n| format!("pages/C/{n}.md"))
            .collect();
        let many: Vec<(&str, Node)> = many.iter().map(|at| (at.as_str(), text("x"))).collect();
        let (_fs, s) = server(&many);
        let all = index(&s);
        assert_eq!((all.len(), all.truncated), (MAX_WIKI_PAGES, true));

        // so many folders with `pages` and `C`, and no more
        for (more, truncated) in [(0, false), (1, true)] {
            let many: Vec<String> = (0..MAX_FOLDERS - 2 + more)
                .map(|n| format!("pages/C/{n}"))
                .collect();
            let many: Vec<(&str, Node)> = many.iter().map(|at| (at.as_str(), Node::Dir)).collect();
            assert_eq!(index(&server(&many).1).truncated, truncated, "{more}");
        }
        let deep = |n: usize| format!("pages/C/{}a.md", "d/".repeat(n - 2));
        let (last, over) = (deep(MAX_SCAN_DEPTH), deep(MAX_SCAN_DEPTH + 1));
        let (_fs, s) = server(&[(&last, text("x")), (&over, text("x"))]);
        assert_eq!(files(&index(&s)), [last.as_str()]);
    }

    /// The names of folders are kept: one that no folder of a panel can have
    /// is not.
    #[test]
    fn a_name_that_is_too_long_or_not_plain_text_is_left_out() {
        let long = format!("pages/C/{}/a.md", "x".repeat(300));
        let odd = "pages/C/a\u{1b}[31m/a.md";
        let (fs, s) = server(&[
            (&long, text("x")),
            (odd, text("x")),
            ("pages/C/a.md", text("x")),
        ]);
        assert_eq!(files(&index(&s)), ["pages/C/a.md"]);
        let log = &fs.tree.lock().unwrap().log;
        assert!(
            !log.iter()
                .any(|(_, at)| at.contains("xxx") || at.contains('\u{1b}'))
        );
    }

    #[test]
    fn a_page_over_the_limit_is_cut_and_read_no_further() {
        let (fs, s) = server(&[("index.md", text(&"가 ".repeat(MAX_WIKI_BYTES)))]);
        let shown = page_of(&s, "index.md").unwrap();
        assert!(shown.len() <= MAX_WIKI_BYTES && shown.len() > MAX_WIKI_BYTES / 2);
        // the file is four times as long, in pieces of 32 KiB or more
        let log = &fs.tree.lock().unwrap().log;
        let reads = log.iter().filter(|(kind, _)| *kind == 5).count();
        assert!((1..=MAX_WIKI_BYTES / 32768 + 1).contains(&reads), "{reads}");
    }

    /// The wiki folder itself may be a link; one to nowhere, or a file, is told.
    #[test]
    fn the_wiki_folder_may_be_a_link() {
        let of = |node: Node| {
            let nodes = [
                ("/C:/else/pages/C/a.md", text("# a\n")),
                ("/C:/Users/me/x", Node::Dir),
                (AT, node),
            ];
            let fs = FakeFs::new("/C:/Users/me", &nodes);
            let s = sftp_session(FakeCmd::new(|_| ok("")), &fs);
            let never = AtomicBool::new(false);
            match scan_within(&s, Path::new(DIR_OF), &never, LONG) {
                ScanOutcome::Ready(index) => Ok(files(&index)),
                _ => Err(()),
            }
        };
        assert_eq!(of(Node::Link("/C:/else")), Ok(vec!["pages/C/a.md".into()]));
        assert_eq!(of(Node::Link("/C:/gone")), Err(()));
        assert_eq!(of(text("x")), Err(()));
    }

    /// A listing the person asks for does not wait for the end of the index.
    #[test]
    fn the_panel_is_answered_while_the_index_is_read() {
        let many: Vec<String> = (0..900).map(|n| format!("pages/C/{n}/a.md")).collect();
        let many: Vec<(&str, Node)> = many.iter().map(|at| (at.as_str(), text("x"))).collect();
        let (fs, s) = server(&many);
        fs.tree.lock().unwrap().slow = Duration::from_millis(10);
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let index = scope.spawn(|| scan_within(&s, Path::new(DIR_OF), &stop, LONG));
            let begun = std::time::Instant::now();
            while fs.tree.lock().unwrap().log.len() < 20 {
                assert!(begun.elapsed() < Duration::from_secs(60), "no index");
                std::thread::sleep(Duration::from_millis(2));
            }
            let (list, _) = crate::sftp_panel::list(&s, Path::new("/C:/Users/me"), true).unwrap();
            let still = !index.is_finished();
            stop.store(true, Ordering::SeqCst);
            assert!(!list.is_empty() && still, "it waited for the whole index");
            // and the index ends when the panel leaves, with what it has
            let part = index.join().unwrap();
            assert!(
                matches!(part, ScanOutcome::Ready(i) if i.late && i.truncated && i.len() < 900)
            );
        });
        assert!(s.is_alive());
    }

    #[test]
    fn a_server_that_does_not_answer_is_given_up() {
        let (fs, s) = server(&[("index.md", text("x"))]);
        let never = AtomicBool::new(false);
        let held = fs.tree.lock().unwrap();
        let begun = std::time::Instant::now();
        let out = scan_within(&s, Path::new(DIR_OF), &never, Duration::from_millis(50));
        drop(held);
        // (each request has a longer limit of its own)
        assert!(begun.elapsed() < Duration::from_secs(30));
        assert!(matches!(out, ScanOutcome::Denied(why) if why == crate::session::timeout_msg()));
        assert!(s.is_alive(), "the panel goes on");
    }
}
