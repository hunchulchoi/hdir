use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::env_run::{EnvRunner, LocalEnvRunner};

const DEV: &[u8] = b"A=hush_dev\nB=hush_same\nNEW=hush_new\n";
const PROD: &[u8] = b"A=hush_prod\nB=hush_same\nOLD=hush_old\n";

fn folder(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    for (name, bytes) in files {
        fs::write(t.path().join(name), bytes).unwrap();
    }
    t
}

fn read(t: &tempfile::TempDir, name: &str) -> Option<Vec<u8>> {
    fs::read(t.path().join(name)).ok()
}

fn names(t: &tempfile::TempDir) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(t.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn no_git(_: &Path) -> EnvGitStatus {
    EnvGitStatus::NotRepo
}

fn asked(t: &tempfile::TempDir, name: &str) -> Result<Ask, String> {
    let path = t.path().join(name);
    let shown = ContentHash::of(&fs::read(&path).unwrap());
    look(&LocalEnvRunner, t.path(), &path, shown, &no_git)
}

fn job(t: &tempfile::TempDir, name: &str) -> Job {
    asked(t, name).unwrap_or_else(|why| panic!("{why}")).job
}

fn refusal(t: &tempfile::TempDir, name: &str) -> String {
    match asked(t, name) {
        Ok(_) => panic!("not refused"),
        Err(why) => {
            assert!(!why.contains("hush"), "{why}");
            why
        }
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn the_summary_names_what_is_added_gone_and_changed() {
    let lines = summary(PROD, DEV);
    assert_eq!(lines, ["추가 1: NEW", "빠짐 1: OLD", "값이 바뀜 1: A"]);
    // without a `.env` every variable is new
    assert_eq!(summary(b"", b"A=hush\nB=hush\n"), ["추가 2: A, B"]);
}

#[test]
fn the_summary_cuts_a_long_list_after_eight_names() {
    let new: String = (1..=11).map(|n| format!("K{n}=hush\n")).collect();
    let lines = summary(b"", new.as_bytes());
    assert_eq!(lines, ["추가 11: K1, K2, K3, K4, K5, K6, K7, K8, 외 3개"]);
}

#[test]
fn the_summary_counts_the_last_active_line_only() {
    let lines = summary(b"A=1\nA=2\n# B=hush\n", b"A=2\nB=hush\n");
    assert_eq!(lines, ["추가 1: B"]);
}

#[test]
fn the_summary_says_when_only_the_text_differs() {
    let lines = summary(b"# old\nA=1\nB=2\n", b"B=2\nA=\"1\"\n");
    assert_eq!(lines, ["변수는 같고 글만 다름"]);
}

#[test]
fn the_summary_lists_no_name_whose_end_is_unknown() {
    let lines = summary(b"A=1\n", b"A=1\nOPEN=\"hush\nnot a line\n");
    assert_eq!(lines, ["읽을 수 없는 줄 있음"]);
    let lines = summary(b"", b"A=1\nnot a line\n");
    assert_eq!(lines, ["추가 1: A", "읽을 수 없는 줄 있음"]);
    assert!(summary(b"A=1\n", b"A=1\n\xff\n").contains(&"읽을 수 없는 줄 있음".to_string()));
}

#[test]
fn the_question_names_both_files_and_what_is_kept() {
    let t = folder(&[(".env", PROD), (".env.dev", DEV)]);
    let ask = asked(&t, ".env.dev").ok().unwrap();
    assert_eq!(
        ask.message,
        [
            ".env.dev → .env",
            "추가 1: NEW",
            "빠짐 1: OLD",
            "값이 바뀜 1: A",
            "지금 .env는 .env.hdir-bak에 남김",
        ]
    );
    fs::write(t.path().join(BACKUP), b"C=hush\n").unwrap();
    let ask = asked(&t, ".env.dev").ok().unwrap();
    assert_eq!(
        ask.message.last().unwrap(),
        "지금 .env는 .env.hdir-bak에 남김 (전에 남긴 것은 덮어씀)"
    );
    let ask = asked(&t, BACKUP).ok().unwrap();
    assert_eq!(ask.message.last().unwrap(), "지금 .env와 자리를 바꿈");
    fs::remove_file(t.path().join(".env")).unwrap();
    for name in [".env.dev", BACKUP] {
        let ask = asked(&t, name).ok().unwrap();
        assert!(
            ask.message.iter().all(|l| !l.contains("지금")),
            "{:?}",
            ask.message
        );
    }
}

#[test]
fn what_git_says_of_the_backup_is_in_the_question() {
    let t = folder(&[(".env", PROD), (".env.dev", DEV)]);
    let path = t.path().join(".env.dev");
    let at = |status: EnvGitStatus| {
        let git = |p: &Path| {
            assert_eq!(p, t.path().join(BACKUP));
            status.clone()
        };
        let ask = look(&LocalEnvRunner, t.path(), &path, ContentHash::of(DEV), &git);
        let ask = ask.ok().unwrap();
        assert_eq!(
            ask.job
                .warning
                .as_ref()
                .is_some_and(|w| ask.message.contains(w)),
            ask.job.warning.is_some()
        );
        ask.job.warning
    };
    let (repo_top, rel) = (PathBuf::new(), PathBuf::new());
    assert_eq!(at(EnvGitStatus::NotRepo), None);
    assert_eq!(at(EnvGitStatus::Ignored), None);
    let not = EnvGitStatus::NotIgnored {
        repo_top: repo_top.clone(),
        rel: rel.clone(),
    };
    assert!(at(not).unwrap().contains("무시하지 않음"));
    let tracked = EnvGitStatus::Tracked { repo_top, rel };
    assert!(at(tracked).unwrap().contains("추적함"));
    for status in [EnvGitStatus::Untrusted, EnvGitStatus::Unknown] {
        assert!(at(status).unwrap().contains("확인하지 못함"));
    }
    // without a `.env` there is nothing to keep, and git is not asked
    fs::remove_file(t.path().join(".env")).unwrap();
    let git = |_: &Path| -> EnvGitStatus { panic!("asked git") };
    assert!(look(&LocalEnvRunner, t.path(), &path, ContentHash::of(DEV), &git).is_ok());
}

/// git itself, in a repository of its own, also for a backup that is not there
/// yet.
#[test]
fn git_is_asked_of_a_backup_that_does_not_exist_yet() {
    use crate::git_run::testrepo;
    let Some(repo) = testrepo::repo() else {
        return;
    };
    let reader = testrepo::reader();
    // (a folder name that a pathspec would read as magic)
    for sub in ["", "내 설정's [x]"] {
        let dir = repo.path().join(sub);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".env"), PROD).unwrap();
        fs::write(dir.join(".env.dev"), DEV).unwrap();
        let ask = |rules: &str| {
            testrepo::write(repo.path(), ".gitignore", rules);
            let git = |p: &Path| reader.check_env_git(&dir, p, None, &|| false);
            let ask = look(
                &LocalEnvRunner,
                &dir,
                &dir.join(".env.dev"),
                ContentHash::of(DEV),
                &git,
            );
            ask.ok().unwrap().job.warning
        };
        for there in [false, true] {
            if there {
                fs::write(dir.join(BACKUP), b"C=hush\n").unwrap();
            }
            assert!(
                ask("other\n").unwrap().contains("무시하지 않음"),
                "{sub} {there}"
            );
            assert_eq!(ask(".env*\n"), None, "{sub} {there}");
            let negated = ask(".env*\n!.env.hdir-bak\n").unwrap();
            assert!(negated.contains("무시하지 않음"), "{sub} {there}");
        }
    }
    testrepo::commit_all(repo.path(), "one");
    testrepo::write(repo.path(), ".gitignore", ".env*\n");
    testrepo::write(repo.path(), BACKUP, "C=hush\n");
    crate::gitstat::testgit::git(repo.path(), &["add", "-f", BACKUP]);
    fs::remove_file(repo.path().join(BACKUP)).unwrap();
    let dir = repo.path();
    let git = |p: &Path| reader.check_env_git(dir, p, None, &|| false);
    let ask = look(
        &LocalEnvRunner,
        dir,
        &dir.join(".env.dev"),
        ContentHash::of(DEV),
        &git,
    );
    assert!(ask.ok().unwrap().job.warning.unwrap().contains("추적함"));
}

#[test]
fn a_switch_keeps_the_old_env_and_leaves_the_profile() {
    let t = folder(&[(".env", PROD), (".env.dev", DEV)]);
    let done = switch(&LocalEnvRunner, &job(&t, ".env.dev")).unwrap();
    assert!(done.kept && done.written.created && done.leftover.is_none());
    assert_eq!(read(&t, ".env").unwrap(), DEV);
    assert_eq!(read(&t, ".env.dev").unwrap(), DEV);
    assert_eq!(read(&t, BACKUP).unwrap(), PROD);
    assert_eq!(names(&t), [".env", ".env.dev", BACKUP]);
}

#[test]
fn without_an_env_it_is_made_and_nothing_is_kept() {
    let t = folder(&[(".env.dev", DEV)]);
    let done = switch(&LocalEnvRunner, &job(&t, ".env.dev")).unwrap();
    assert!(!done.kept && done.written.created);
    assert_eq!(read(&t, ".env").unwrap(), DEV);
    assert_eq!(names(&t), [".env", ".env.dev"]);
    #[cfg(unix)]
    assert_eq!(mode_of(&t.path().join(".env")), 0o600);
}

#[cfg(unix)]
#[test]
fn the_backup_is_the_owners_only_and_env_keeps_its_rights() {
    let t = folder(&[(".env", PROD), (".env.dev", DEV), (BACKUP, b"C=hush\n")]);
    set_mode(&t.path().join(".env"), 0o640);
    set_mode(&t.path().join(BACKUP), 0o644);
    switch(&LocalEnvRunner, &job(&t, ".env.dev")).unwrap();
    assert_eq!(mode_of(&t.path().join(BACKUP)), 0o600);
    assert_eq!(mode_of(&t.path().join(".env")), 0o640);
}

#[cfg(unix)]
#[test]
fn an_env_that_is_a_link_is_refused_and_its_target_kept() {
    let t = folder(&[(".env.prod", PROD), (".env.dev", DEV)]);
    std::os::unix::fs::symlink(".env.prod", t.path().join(".env")).unwrap();
    assert!(refusal(&t, ".env.dev").contains("링크"));
    assert_eq!(read(&t, ".env.prod").unwrap(), PROD);
    // also one that comes after the question, and one that leads nowhere
    fs::remove_file(t.path().join(".env")).unwrap();
    let asked = job(&t, ".env.dev");
    for target in [".env.prod", "gone"] {
        std::os::unix::fs::symlink(target, t.path().join(".env")).unwrap();
        assert_eq!(
            switch(&LocalEnvRunner, &asked),
            Err(WriteError::ChangedOnDisk)
        );
        assert_eq!(read(&t, ".env.prod").unwrap(), PROD);
        assert_eq!(names(&t), [".env", ".env.dev", ".env.prod"]);
        fs::remove_file(t.path().join(".env")).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_backup_that_is_a_link_is_refused_and_its_target_kept() {
    let t = folder(&[(".env", PROD), (".env.dev", DEV), ("other", b"C=hush\n")]);
    let link = t.path().join(BACKUP);
    let before = job(&t, ".env.dev");
    std::os::unix::fs::symlink("other", &link).unwrap();
    assert!(refusal(&t, ".env.dev").contains(BACKUP));
    assert!(switch(&LocalEnvRunner, &before).is_err());
    assert_eq!(read(&t, "other").unwrap(), b"C=hush\n");
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn what_is_no_file_to_switch_is_refused() {
    let t = folder(&[(".env.dev", DEV)]);
    fs::create_dir(t.path().join(".env")).unwrap();
    assert!(refusal(&t, ".env.dev").contains(".env"));
    fs::remove_dir(t.path().join(".env")).unwrap();
    fs::write(t.path().join(".env"), vec![b'#'; (1 << 20) + 1]).unwrap();
    assert!(refusal(&t, ".env.dev").contains("1 MiB"));
    fs::write(t.path().join(".env"), DEV).unwrap();
    assert!(refusal(&t, ".env.dev").contains("이미 같은 내용"));
    fs::write(t.path().join(".env"), PROD).unwrap();
    fs::create_dir(t.path().join(BACKUP)).unwrap();
    assert!(refusal(&t, ".env.dev").contains(BACKUP));
}

#[cfg(unix)]
#[test]
fn a_profile_that_leads_to_env_is_refused() {
    let t = folder(&[(".env", PROD)]);
    std::os::unix::fs::symlink(".env", t.path().join(".env.dev")).unwrap();
    assert!(refusal(&t, ".env.dev").contains("같은 파일"));
}

#[test]
fn a_profile_that_is_not_what_the_window_shows_is_refused() {
    let t = folder(&[(".env", PROD), (".env.dev", DEV)]);
    let path = t.path().join(".env.dev");
    let old = ContentHash::of(b"A=before\n");
    let why = look(&LocalEnvRunner, t.path(), &path, old, &no_git)
        .err()
        .unwrap();
    assert!(why.contains('r'), "{why}");
}

#[test]
fn an_env_changed_after_the_question_leaves_everything_as_it_is() {
    for backup in [None, Some(&b"C=hush\n"[..])] {
        let t = folder(&[(".env", PROD), (".env.dev", DEV)]);
        if let Some(bytes) = backup {
            fs::write(t.path().join(BACKUP), bytes).unwrap();
        }
        for name in [".env.dev"].into_iter().chain(backup.map(|_| BACKUP)) {
            let asked = job(&t, name);
            let before = names(&t);
            fs::write(t.path().join(".env"), "A=hush_theirs\n").unwrap();
            assert_eq!(
                switch(&LocalEnvRunner, &asked),
                Err(WriteError::ChangedOnDisk)
            );
            fs::remove_file(t.path().join(".env")).unwrap();
            assert_eq!(
                switch(&LocalEnvRunner, &asked),
                Err(WriteError::ChangedOnDisk)
            );
            assert_eq!(read(&t, BACKUP).as_deref(), backup);
            fs::write(t.path().join(".env"), PROD).unwrap();
            assert_eq!(names(&t), before);
        }
    }
}

#[test]
fn a_backup_changed_after_the_question_is_not_overwritten() {
    for name in [".env.dev", BACKUP] {
        let t = folder(&[(".env", PROD), (".env.dev", DEV), (BACKUP, b"C=hush\n")]);
        let asked = job(&t, name);
        fs::write(t.path().join(BACKUP), "C=hush_theirs\n").unwrap();
        assert_eq!(
            switch(&LocalEnvRunner, &asked),
            Err(WriteError::ChangedOnDisk)
        );
        assert_eq!(read(&t, BACKUP).unwrap(), b"C=hush_theirs\n");
        assert_eq!(read(&t, ".env").unwrap(), PROD);
    }
}

#[cfg(unix)]
#[test]
fn a_backup_that_cannot_be_written_leaves_env_untouched() {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    for name in [".env.dev", BACKUP] {
        let t = folder(&[(".env", PROD), (".env.dev", DEV), (BACKUP, b"C=hush\n")]);
        let asked = job(&t, name);
        set_mode(t.path(), 0o500);
        let done = switch(&LocalEnvRunner, &asked);
        set_mode(t.path(), 0o700);
        let why = done.unwrap_err().message();
        assert!(!why.contains("hush"), "{why}");
        assert_eq!(read(&t, ".env").unwrap(), PROD);
        assert_eq!(read(&t, BACKUP).unwrap(), b"C=hush\n");
        assert_eq!(names(&t).len(), 3);
    }
}

#[test]
fn the_swap_and_back_gives_the_first_state_byte_for_byte() {
    let first: &[u8] = b"A=hush_one\r\nnot a line\r\nOPEN=\"hush";
    let second: &[u8] = b"# c\nB=hush_two \xff";
    let t = folder(&[(".env", first), (BACKUP, second)]);
    let done = switch(&LocalEnvRunner, &job(&t, BACKUP)).unwrap();
    assert!(done.kept && !done.written.created);
    assert_eq!(read(&t, ".env").unwrap(), second);
    assert_eq!(read(&t, BACKUP).unwrap(), first);
    switch(&LocalEnvRunner, &job(&t, BACKUP)).unwrap();
    assert_eq!(read(&t, ".env").unwrap(), first);
    assert_eq!(read(&t, BACKUP).unwrap(), second);
    assert_eq!(names(&t), [".env", BACKUP]);
}

#[test]
fn from_the_backup_without_an_env_both_hold_it() {
    let t = folder(&[(BACKUP, PROD)]);
    switch(&LocalEnvRunner, &job(&t, BACKUP)).unwrap();
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    assert_eq!(read(&t, BACKUP).unwrap(), PROD);
}

/// The local disk, where writing `.env` fails, and after `keeps` also the
/// backup.
struct Failing {
    keeps: AtomicUsize,
}

impl Failing {
    fn after(keeps: usize) -> Failing {
        Failing {
            keeps: AtomicUsize::new(keeps),
        }
    }
}

impl EnvDisk for Failing {
    fn look_at(&self, path: &Path) -> Result<At, String> {
        LocalEnvRunner.look_at(path)
    }
    fn read_through(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        LocalEnvRunner.read_through(path)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        LocalEnvRunner.same_file(a, b)
    }
    fn keep_private(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
        also: &dyn Fn() -> bool,
    ) -> Result<(), WriteError> {
        let left = self.keeps.load(Ordering::Relaxed);
        if left == 0 {
            return Err(WriteError::Io("no room".into()));
        }
        self.keeps.store(left - 1, Ordering::Relaxed);
        LocalEnvRunner.keep_private(path, expected, bytes, also)
    }
    fn put_in_place(
        &self,
        _: &Path,
        _: Option<ContentHash>,
        _: &[u8],
        _: &dyn Fn() -> bool,
    ) -> Result<(), WriteError> {
        Err(WriteError::Io("cannot write".into()))
    }
    fn set_aside(&self, dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
        LocalEnvRunner.set_aside(dir, bytes)
    }
    fn discard(&self, path: &Path) -> Result<(), String> {
        LocalEnvRunner.discard(path)
    }
}

#[test]
fn a_failed_write_of_env_leaves_the_backup_equal_to_it() {
    let t = folder(&[(".env", PROD), (".env.dev", DEV)]);
    let why = switch(&Failing::after(9), &job(&t, ".env.dev"))
        .unwrap_err()
        .message();
    assert!(
        why.contains("cannot write") && why.contains(BACKUP),
        "{why}"
    );
    assert!(!why.contains("hush"), "{why}");
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    assert_eq!(read(&t, BACKUP).unwrap(), PROD);
    assert_eq!(names(&t), [".env", ".env.dev", BACKUP]);
}

#[test]
fn a_failed_swap_puts_the_backup_back() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let why = switch(&Failing::after(9), &job(&t, BACKUP))
        .unwrap_err()
        .message();
    assert!(
        why.contains("cannot write") && why.contains("전대로"),
        "{why}"
    );
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    assert_eq!(read(&t, BACKUP).unwrap(), DEV);
    assert_eq!(names(&t), [".env", BACKUP]);
}

#[test]
fn a_swap_that_cannot_be_undone_keeps_the_kept_content_in_a_spare_file() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let why = switch(&Failing::after(1), &job(&t, BACKUP))
        .unwrap_err()
        .message();
    assert!(why.contains("cannot write") && why.contains(SPARE), "{why}");
    assert!(!why.contains("hush"), "{why}");
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    assert_eq!(read(&t, BACKUP).unwrap(), PROD);
    assert_eq!(read(&t, SPARE).unwrap(), DEV);
    #[cfg(unix)]
    assert_eq!(mode_of(&t.path().join(SPARE)), 0o600);
    // a spare of an earlier failure is not replaced
    fs::write(t.path().join(BACKUP), DEV).unwrap();
    fs::write(t.path().join(SPARE), b"C=hush_earlier\n").unwrap();
    let why = switch(&Failing::after(1), &job(&t, BACKUP))
        .unwrap_err()
        .message();
    assert!(why.contains(&format!("{SPARE}-1")), "{why}");
    assert_eq!(read(&t, SPARE).unwrap(), b"C=hush_earlier\n");
    assert_eq!(read(&t, &format!("{SPARE}-1")).unwrap(), DEV);
}

#[test]
fn a_keep_that_fails_in_a_swap_changes_nothing() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let why = switch(&Failing::after(0), &job(&t, BACKUP))
        .unwrap_err()
        .message();
    assert!(why.contains("no room"), "{why}");
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    assert_eq!(read(&t, BACKUP).unwrap(), DEV);
    assert_eq!(names(&t), [".env", BACKUP]);
}

#[cfg(unix)]
#[test]
fn a_profile_that_leads_to_the_backup_swaps_as_the_backup_does() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    std::os::unix::fs::symlink(BACKUP, t.path().join(".env.old")).unwrap();
    let asked = job(&t, ".env.old");
    assert!(asked.swaps);
    let why = switch(&Failing::after(9), &asked).unwrap_err().message();
    assert!(why.contains("전대로"), "{why}");
    assert_eq!(read(&t, BACKUP).unwrap(), DEV);
}

/// A backup that is another one by the time it is read than it was when it
/// was read as the profile.
struct Moving;

impl EnvDisk for Moving {
    fn look_at(&self, path: &Path) -> Result<At, String> {
        if path.ends_with(BACKUP) {
            fs::write(path, "C=hush_between\n").unwrap();
        }
        LocalEnvRunner.look_at(path)
    }
    fn read_through(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        LocalEnvRunner.read_through(path)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        LocalEnvRunner.same_file(a, b)
    }
    fn keep_private(
        &self,
        _: &Path,
        _: Option<ContentHash>,
        _: &[u8],
        _: &dyn Fn() -> bool,
    ) -> Result<(), WriteError> {
        unreachable!()
    }
    fn put_in_place(
        &self,
        _: &Path,
        _: Option<ContentHash>,
        _: &[u8],
        _: &dyn Fn() -> bool,
    ) -> Result<(), WriteError> {
        unreachable!()
    }
    fn set_aside(&self, _: &Path, _: &[u8]) -> Result<PathBuf, String> {
        unreachable!()
    }
    fn discard(&self, _: &Path) -> Result<(), String> {
        unreachable!()
    }
}

#[test]
fn a_backup_that_changes_while_it_is_looked_at_is_not_asked_about() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let path = t.path().join(BACKUP);
    let why = look(&Moving, t.path(), &path, ContentHash::of(DEV), &no_git)
        .err()
        .unwrap();
    assert!(why.contains('r') && !why.contains("hush"), "{why}");
}

/// The local disk with another program at work beside it.
#[derive(Default)]
struct Meddled<'a> {
    /// Before the keep of this number (the first is 1).
    before_keep: Option<(usize, &'a (dyn Fn() + Sync))>,
    keeps: AtomicUsize,
    before_put: Option<&'a (dyn Fn() + Sync)>,
    after_put: Option<&'a (dyn Fn() + Sync)>,
    /// The write of `.env` fails of itself.
    put_fails: bool,
}

impl EnvDisk for Meddled<'_> {
    fn look_at(&self, path: &Path) -> Result<At, String> {
        LocalEnvRunner.look_at(path)
    }
    fn read_through(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        LocalEnvRunner.read_through(path)
    }
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        LocalEnvRunner.same_file(a, b)
    }
    fn keep_private(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
        also: &dyn Fn() -> bool,
    ) -> Result<(), WriteError> {
        let n = self.keeps.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some((at, meddle)) = self.before_keep
            && at == n
        {
            meddle();
        }
        LocalEnvRunner.keep_private(path, expected, bytes, also)
    }
    fn put_in_place(
        &self,
        path: &Path,
        expected: Option<ContentHash>,
        bytes: &[u8],
        also: &dyn Fn() -> bool,
    ) -> Result<(), WriteError> {
        if let Some(meddle) = self.before_put {
            meddle();
        }
        if self.put_fails {
            return Err(WriteError::Io("cannot write".into()));
        }
        let done = LocalEnvRunner.put_in_place(path, expected, bytes, also);
        if let Some(meddle) = self.after_put {
            meddle();
        }
        done
    }
    fn set_aside(&self, dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
        LocalEnvRunner.set_aside(dir, bytes)
    }
    fn discard(&self, path: &Path) -> Result<(), String> {
        LocalEnvRunner.discard(path)
    }
}

const THEIRS: &[u8] = b"G=hush_theirs\n";

/// What another program writes at `name`.
fn writes<'a>(t: &'a tempfile::TempDir, names: &'a [&'a str]) -> impl Fn() + Sync + 'a {
    move || {
        for name in names {
            fs::write(t.path().join(name), THEIRS).unwrap();
        }
    }
}

fn failed(disk: &Meddled, job: &Job) -> String {
    let why = switch(disk, job).unwrap_err().message();
    assert!(!why.contains("hush"), "{why}");
    why
}

#[test]
fn a_swap_is_not_undone_when_env_has_been_replaced_meanwhile() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let asked = job(&t, BACKUP);
    let meddle = writes(&t, &[".env"]);
    let why = failed(
        &Meddled {
            before_put: Some(&meddle),
            ..Default::default()
        },
        &asked,
    );
    assert_eq!(read(&t, ".env").unwrap(), THEIRS);
    assert_eq!(read(&t, BACKUP).unwrap(), PROD);
    assert_eq!(read(&t, SPARE).unwrap(), DEV);
    assert!(why.contains(BACKUP) && why.contains(SPARE), "{why}");
    assert!(!why.contains("전대로"), "{why}");
}

#[test]
fn a_restore_does_not_overwrite_the_only_copy_of_env() {
    // `.env` is replaced after the restore was decided on
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let asked = job(&t, BACKUP);
    let meddle = writes(&t, &[".env"]);
    let why = failed(
        &Meddled {
            before_keep: Some((2, &meddle)),
            put_fails: true,
            ..Default::default()
        },
        &asked,
    );
    assert_eq!(read(&t, BACKUP).unwrap(), PROD);
    assert_eq!(read(&t, SPARE).unwrap(), DEV);
    assert!(why.contains(SPARE), "{why}");
}

#[test]
fn a_backup_changed_before_the_restore_is_said_to_be_changed() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let asked = job(&t, BACKUP);
    let meddle = writes(&t, &[BACKUP]);
    let why = failed(
        &Meddled {
            before_put: Some(&meddle),
            put_fails: true,
            ..Default::default()
        },
        &asked,
    );
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    assert_eq!(read(&t, BACKUP).unwrap(), THEIRS);
    assert_eq!(read(&t, SPARE).unwrap(), DEV);
    assert!(why.contains("다른 것이 .env.hdir-bak을 바꿈"), "{why}");
    assert!(
        why.contains(SPARE) && why.contains(".env는 그대로"),
        "{why}"
    );
    assert!(!why.contains("바꾸기 전 .env가 있"), "{why}");
}

#[test]
fn when_both_were_changed_only_the_spare_is_promised() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let asked = job(&t, BACKUP);
    let meddle = writes(&t, &[".env", BACKUP]);
    let why = failed(
        &Meddled {
            before_put: Some(&meddle),
            ..Default::default()
        },
        &asked,
    );
    assert_eq!(read(&t, ".env").unwrap(), THEIRS);
    assert_eq!(read(&t, BACKUP).unwrap(), THEIRS);
    assert_eq!(read(&t, SPARE).unwrap(), DEV);
    assert!(why.contains(SPARE) && why.contains("다른 것이"), "{why}");
    assert!(why.contains("전 .env의 내용은 남기지 못함"), "{why}");
    assert!(!why.contains("그대로"), "{why}");
}

#[test]
fn an_env_that_two_foreign_writes_took_away_is_said_to_be_gone() {
    let t = folder(&[(".env", PROD), (".env.dev", DEV)]);
    let asked = job(&t, ".env.dev");
    let meddle = writes(&t, &[".env", BACKUP]);
    let why = failed(
        &Meddled {
            before_put: Some(&meddle),
            ..Default::default()
        },
        &asked,
    );
    assert!(why.contains("전 .env의 내용은 남기지 못함"), "{why}");
}

#[test]
fn the_backup_is_not_taken_away_once_the_spare_is_gone() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let asked = job(&t, BACKUP);
    let meddle = || fs::remove_file(t.path().join(SPARE)).unwrap();
    let why = failed(
        &Meddled {
            before_keep: Some((1, &meddle)),
            ..Default::default()
        },
        &asked,
    );
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    assert_eq!(read(&t, BACKUP).unwrap(), DEV);
    assert!(!why.contains(SPARE), "{why}");
}

#[test]
fn a_spare_that_is_gone_or_another_file_is_not_named() {
    for gone in [true, false] {
        let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
        let asked = job(&t, BACKUP);
        let meddle = || {
            fs::write(t.path().join(BACKUP), THEIRS).unwrap();
            let spare = t.path().join(SPARE);
            if gone {
                fs::remove_file(spare).unwrap();
            } else {
                fs::write(spare, THEIRS).unwrap();
            }
        };
        let why = failed(
            &Meddled {
                before_put: Some(&meddle),
                ..Default::default()
            },
            &asked,
        );
        assert!(!why.contains(SPARE), "{why}");
        assert!(why.contains("있던 내용은 남기지 못함"), "{why}");
    }
}

#[test]
fn after_a_swap_only_the_own_spare_is_removed_or_told() {
    for gone in [true, false] {
        let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
        let asked = job(&t, BACKUP);
        let spare = t.path().join(SPARE);
        let meddle = || {
            if gone {
                fs::remove_file(&spare).unwrap();
            } else {
                fs::write(&spare, THEIRS).unwrap();
            }
        };
        let disk = Meddled {
            after_put: Some(&meddle),
            ..Default::default()
        };
        assert_eq!(switch(&disk, &asked).unwrap().leftover, None);
        assert_eq!(read(&t, SPARE), (!gone).then(|| THEIRS.to_vec()));
        assert_eq!(read(&t, ".env").unwrap(), DEV);
    }
}

#[test]
fn env_is_not_written_once_the_backup_no_longer_holds_it() {
    for name in [".env.dev", BACKUP] {
        let t = folder(&[(".env", PROD), (".env.dev", DEV), (BACKUP, DEV)]);
        let asked = job(&t, name);
        let meddle = writes(&t, &[BACKUP]);
        let why = failed(
            &Meddled {
                before_put: Some(&meddle),
                ..Default::default()
            },
            &asked,
        );
        assert_eq!(read(&t, ".env").unwrap(), PROD, "{name}");
        assert_eq!(read(&t, BACKUP).unwrap(), THEIRS, "{name}");
        assert!(why.contains(".env는 그대로"), "{name}: {why}");
        assert!(!why.contains("사본은"), "{name}: {why}");
        assert_eq!(read(&t, SPARE).is_some(), name == BACKUP);
    }
}

#[test]
fn a_keep_is_not_made_once_env_is_another() {
    let t = folder(&[(".env", PROD), (".env.dev", DEV), (BACKUP, b"C=hush\n")]);
    let asked = job(&t, ".env.dev");
    let meddle = writes(&t, &[".env"]);
    failed(
        &Meddled {
            before_keep: Some((1, &meddle)),
            ..Default::default()
        },
        &asked,
    );
    assert_eq!(read(&t, ".env").unwrap(), THEIRS);
    assert_eq!(read(&t, BACKUP).unwrap(), b"C=hush\n");
}

#[test]
fn a_failed_keep_in_a_swap_holds_on_to_a_spare_that_is_the_last_copy() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let asked = job(&t, BACKUP);
    let meddle = writes(&t, &[BACKUP]);
    let why = failed(
        &Meddled {
            before_keep: Some((1, &meddle)),
            ..Default::default()
        },
        &asked,
    );
    assert_eq!(read(&t, ".env").unwrap(), PROD);
    assert_eq!(read(&t, SPARE).unwrap(), DEV);
    assert!(why.contains(SPARE), "{why}");
}

#[test]
fn a_spare_stays_when_env_is_replaced_right_after_the_swap() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    let asked = job(&t, BACKUP);
    let meddle = writes(&t, &[".env"]);
    let disk = Meddled {
        after_put: Some(&meddle),
        ..Default::default()
    };
    let done = switch(&disk, &asked).unwrap();
    assert_eq!(done.leftover, Some(t.path().join(SPARE)));
    assert_eq!(read(&t, SPARE).unwrap(), DEV);
    assert_eq!(read(&t, BACKUP).unwrap(), PROD);
}

/// As root a link of another user would copy a file that only root may read
/// into the user's `.env` (the test runs as a user, and asks for root).
#[cfg(unix)]
#[test]
fn root_does_not_read_a_profile_through_a_users_link() {
    use crate::env_run::read_as;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if euid == 0 {
        return;
    }
    let t = folder(&[("secret", b"S=hush\n"), (".env.dev", DEV)]);
    let link = t.path().join(".env.link");
    std::os::unix::fs::symlink("secret", &link).unwrap();
    let why = read_as(&link, 0).unwrap_err();
    assert!(why.contains("root") && !why.contains("hush"), "{why}");
    assert_eq!(read_as(&link, euid).unwrap().unwrap(), b"S=hush\n");
    assert_eq!(
        read_as(&t.path().join(".env.dev"), 0).unwrap().unwrap(),
        DEV
    );
}

#[cfg(unix)]
#[test]
fn the_name_of_a_job_has_nothing_that_a_terminal_would_obey() {
    let name = ".env.\u{1b}[31m\nx";
    let t = folder(&[(".env", PROD), (name, DEV)]);
    let job = job(&t, name);
    assert!(!job.name.chars().any(char::is_control), "{:?}", job.name);
    assert!(job.name.starts_with(".env."));
}

#[cfg(windows)]
#[test]
fn the_backup_and_the_spare_are_this_users_only() {
    let t = folder(&[(".env", PROD), (BACKUP, DEV)]);
    switch(&LocalEnvRunner, &job(&t, BACKUP)).unwrap();
    let spare = LocalEnvRunner.set_aside(t.path(), DEV).unwrap();
    for path in [t.path().join(BACKUP), spare] {
        let id = crate::platform::ItemId::of_path(&path).unwrap();
        assert!(id.is_private(), "{path:?}");
    }
}

#[test]
fn debug_of_a_job_prints_no_value() {
    let t = folder(&[(".env", PROD), (".env.dev", DEV)]);
    let job = job(&t, ".env.dev");
    let shown = format!("{job:?}");
    assert!(
        shown.contains(".env.dev") && !shown.contains("hush"),
        "{shown}"
    );
}

#[test]
fn the_fake_switches_too() {
    let dir = Path::new("/fake");
    let fake = crate::env_run::fake::Fake::with(dir, &[(".env", "A=1\n"), (".env.dev", "A=2\n")]);
    let ask = look(
        fake.disk(),
        dir,
        &dir.join(".env.dev"),
        ContentHash::of(b"A=2\n"),
        &no_git,
    );
    switch(fake.disk(), &ask.ok().unwrap().job).unwrap();
    assert_eq!(fake.text(&dir.join(".env")).unwrap(), "A=2\n");
    assert_eq!(fake.text(&dir.join(BACKUP)).unwrap(), "A=1\n");
}
