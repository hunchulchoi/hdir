use super::*;
use crate::i18n::{Lang, with_lang};

fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

const TEXT: &str = "# about\n\n## 0.1.4\nko: 넷\nen: four\n\n## 0.1.3\nko: 셋 하나\nen: three one\nko: 셋 둘\nen: three two\n## 0.1.2\nko: 둘\nen: two\n";

#[test]
fn a_file_is_read_into_versions() {
    let all = parse(TEXT);
    let versions: Vec<_> = all.iter().map(|r| r.version.to_string()).collect();
    assert_eq!(versions, ["0.1.4", "0.1.3", "0.1.2"]);
    assert_eq!(all[1].ko, ["셋 하나", "셋 둘"]);
    assert_eq!(all[1].en, ["three one", "three two"]);
    // (as a Windows checkout has it)
    assert_eq!(parse(&TEXT.replace('\n', "\r\n")), all);
}

#[test]
fn only_what_came_after_the_old_version_is_shown_newest_first() {
    let all = parse(TEXT);
    with_lang(Lang::Ko, || {
        assert_eq!(
            lines(&all, Some(v("0.1.2")), v("0.1.4")),
            ["0.1.4", "- 넷", "0.1.3", "- 셋 하나", "- 셋 둘"]
        );
        // one version needs no name above it: the window says it
        assert_eq!(
            lines(&all, Some(v("0.1.2")), v("0.1.3")),
            ["- 셋 하나", "- 셋 둘"]
        );
        assert!(lines(&all, Some(v("0.1.4")), v("0.1.4")).is_empty());
        assert!(lines(&all, Some(v("0.1.4")), v("0.1.2")).is_empty());
        // one version alone
        assert_eq!(lines(&all, None, v("0.1.2")), ["- 둘"]);
        assert!(lines(&all, None, v("0.1.1")).is_empty());
    });
    with_lang(Lang::En, || {
        assert_eq!(lines(&all, Some(v("0.1.3")), v("0.1.9")), ["- four"]);
    });
    // in whatever order a file has them
    let mut mixed = parse("## 0.1.3\nen: a\n## 0.1.10\nen: b\n");
    with_lang(Lang::En, || {
        let want = ["0.1.10", "- b", "0.1.3", "- a"];
        assert_eq!(lines(&mixed, Some(v("0.1.2")), v("0.2.0")), want);
        mixed.reverse();
        assert_eq!(lines(&mixed, Some(v("0.1.2")), v("0.2.0")), want);
    });
}

/// A version whose changes are there in one language only shows those.
#[test]
fn a_missing_language_shows_the_other_one() {
    let all = parse("## 0.1.3\nen: only english\n");
    with_lang(Lang::Ko, || {
        assert_eq!(
            lines(&all, Some(v("0.1.2")), v("0.1.3")),
            ["- only english"]
        );
    });
    let all = parse("## 0.1.3\nko: 한국어만\n");
    with_lang(Lang::En, || {
        assert_eq!(lines(&all, Some(v("0.1.2")), v("0.1.3")), ["- 한국어만"]);
    });
}

#[test]
fn what_a_server_sends_is_cleaned_and_bounded() {
    // not a file of ours at all
    for bad in [
        "",
        "<html><body>404</body></html>",
        "en: before any version\n",
        "## 0.1\nen: no version\n",
        "## 0.1.3 beta\nen: no version\n",
        "## 0.1.3\n",
        "## 0.1.3\nen:\nen:   \nnew: unknown\n",
    ] {
        assert!(parse(bad).is_empty(), "{bad}");
    }
    // a heading that is none ends the version before it
    let all = parse("## 0.1.3\nen: a\n## next\nen: b\n");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].en, ["a"]);
    // no control characters, no text that runs the other way
    let all = parse("## 0.1.3\nen: a\u{1b}[31mb\u{202e}c\td\n");
    let line = &all[0].en[0];
    assert!(!line.chars().any(char::is_control), "{line:?}");
    assert!(!line.contains('\u{202e}'), "{line:?}");
    // bounded in every direction
    let long = format!("## 0.1.3\nen: {}\n", "가".repeat(MAX_CHARS * 2));
    let line = &parse(&long)[0].en[0];
    assert_eq!(line.chars().count(), MAX_CHARS);
    assert!(line.ends_with('…'));
    let many = format!("## 0.1.3\n{}", "en: x\n".repeat(MAX_CHANGES * 2));
    assert_eq!(parse(&many)[0].en.len(), MAX_CHANGES);
    let versions: String = (0..MAX_VERSIONS * 2)
        .map(|i| format!("## 0.1.{i}\nen: x\n"))
        .collect();
    assert_eq!(parse(&versions).len(), MAX_VERSIONS);
    // the same version twice is one
    let twice = parse("## 0.1.3\nen: a\n## 0.1.3\nen: b\n");
    assert_eq!(twice.len(), 1);
    assert_eq!(twice[0].en, ["a"]);
}

/// A release without its lines would show an empty window: this fails when
/// the version is raised and `changes.txt` is not.
#[test]
fn the_file_of_this_program_is_whole() {
    let all = parse(OWN);
    let headings = OWN.lines().filter(|l| l.starts_with("## ")).count();
    assert_eq!(all.len(), headings, "a heading was not read");
    assert!(
        all.iter().any(|r| r.version == v(crate::VERSION)),
        "changes.txt has nothing about {}",
        crate::VERSION
    );
    assert!(all.is_sorted_by(|a, b| a.version > b.version));
    for r in &all {
        assert_eq!(r.ko.len(), r.en.len(), "{}", r.version);
        for l in r.ko.iter().chain(&r.en) {
            assert!(l.chars().count() <= 140, "{}: {l}", r.version);
        }
    }
    let known = |l: &str| ["#", "ko: ", "en: "].iter().any(|p| l.starts_with(p));
    for l in OWN.lines().filter(|l| !l.is_empty()) {
        assert!(known(l), "{l}");
    }
    // an older hdir reads no more than this of it
    assert!(OWN.len() < 48 * 1024, "take the oldest versions out");
}

struct Kept {
    _dir: tempfile::TempDir,
    state: PathBuf,
}

impl Kept {
    fn new() -> Kept {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("상태 'x'").join("update-check");
        std::fs::create_dir(state.parent().unwrap()).unwrap();
        Kept { _dir: dir, state }
    }

    fn seen(&self) -> Option<String> {
        std::fs::read_to_string(seen_path(&self.state)).ok()
    }

    fn checked(&self, at: u64) {
        let file = self.state.with_file_name("update-check-site");
        std::fs::write(file, format!("{at} site 0.1.3\n")).unwrap();
    }
}

#[test]
fn a_first_start_ever_is_no_update() {
    let k = Kept::new();
    // the check of this very start may have been faster
    k.checked(1000);
    assert_eq!(after_update(&k.state, v("0.1.3"), 1000, false), None);
    assert_eq!(k.seen().as_deref(), Some("0.1.3\n"), "written at once");
    assert_eq!(after_update(&k.state, v("0.1.3"), 2000, false), None);
}

#[test]
fn an_hdir_that_wrote_nothing_down_was_there_before() {
    let k = Kept::new();
    k.checked(999);
    let first = after_update(&k.state, v("0.1.3"), 1000, false);
    assert_eq!(first, Some(Before::Unknown));
    assert_eq!(k.seen(), None, "only looked");
    let taken = after_update(&k.state, v("0.1.3"), 1000, true);
    assert_eq!(taken, Some(Before::Unknown));
    assert_eq!(k.seen().as_deref(), Some("0.1.3\n"));
}

#[test]
fn an_update_is_shown_by_one_hdir_and_once() {
    let k = Kept::new();
    std::fs::write(seen_path(&k.state), "0.1.1\n").unwrap();
    let was = Some(Before::Version(v("0.1.1")));
    // both looked before either had taken it
    assert_eq!(after_update(&k.state, v("0.1.3"), 1000, false), was);
    assert_eq!(after_update(&k.state, v("0.1.3"), 1000, false), was);
    assert_eq!(k.seen().as_deref(), Some("0.1.1\n"), "only looked");
    assert_eq!(after_update(&k.state, v("0.1.3"), 1000, true), was);
    assert_eq!(after_update(&k.state, v("0.1.3"), 1000, true), None);
    assert_eq!(after_update(&k.state, v("0.1.3"), 1000, false), None);
    assert_eq!(k.seen().as_deref(), Some("0.1.3\n"));
}

/// `hdir` and `hdir-gui` need not be the same version.
#[test]
fn an_older_one_beside_it_shows_nothing_and_changes_nothing() {
    let k = Kept::new();
    std::fs::write(seen_path(&k.state), "0.1.3\n").unwrap();
    for take in [false, true] {
        assert_eq!(after_update(&k.state, v("0.1.2"), 1000, take), None);
    }
    assert_eq!(k.seen().as_deref(), Some("0.1.3\n"));
}

#[test]
fn a_broken_file_is_an_hdir_before_and_is_mended() {
    let k = Kept::new();
    std::fs::write(seen_path(&k.state), "\u{0}\u{0}\n").unwrap();
    let was = Some(Before::Unknown);
    assert_eq!(after_update(&k.state, v("0.1.3"), 1000, false), was);
    assert_eq!(after_update(&k.state, v("0.1.3"), 1000, true), was);
    assert_eq!(after_update(&k.state, v("0.1.3"), 1000, true), None);
}

/// It would come at every start.
#[test]
fn what_cannot_be_written_down_is_not_shown() {
    let k = Kept::new();
    // (a folder in its place)
    std::fs::create_dir(seen_path(&k.state)).unwrap();
    assert_eq!(after_update(&k.state, v("0.1.3"), 1000, true), None);
}
