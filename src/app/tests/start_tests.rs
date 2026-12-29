//! A start with files that come late, or never (HDIR-290).

use std::fs;
use std::sync::mpsc::{Sender, channel};

use super::*;
use crate::frecency::Frecency;
use crate::restore::{Place, Program, Saved};

struct Late {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    cfg: PathBuf,
    app: App,
    config: Sender<Part>,
    home: Sender<Part>,
}

const SETTINGS: &str = "confirm_quit = false\n[theme]\nclassic = \"mdir\"\n";
const FAVORITES: &str = "[[entries]]\npath = \"/from/file\"\n";
const ALIASES: &str = "[[alias]]\nname = \"gs\"\ncmd = \"git status\"\n";

/// An app that started while neither folder answered. The files are there:
/// what hdir writes over them shows.
fn late() -> Late {
    late_after(&[])
}

/// The same, but the first `parts` came in time.
fn late_after(parts: &[fn(&Path) -> Part]) -> Late {
    start(parts, false)
}

fn start(parts: &[fn(&Path) -> Part], healthy: bool) -> Late {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("work");
    let cfg = tmp.path().join("cfg");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::create_dir(&cfg).unwrap();
    for (name, text) in [
        ("config.toml", SETTINGS),
        ("favorites.toml", FAVORITES),
        ("aliases.toml", ALIASES),
    ] {
        fs::write(cfg.join(name), text).unwrap();
    }
    crate::restore::save(&cfg, &saved_place(&root)).unwrap();
    let mut app = App::new(root.clone(), root.clone());
    app.want_restore(Program::Gui, false);
    app.want_splash();
    app.ssh_config_path = Some(tmp.path().join(".ssh/config"));
    let ((config, crx), (home, hrx)) = (channel(), channel());
    for part in parts {
        config.send(part(&cfg)).unwrap();
    }
    let reads = Reads {
        config: crx,
        home: hrx,
    };
    if healthy {
        home.send(Part::Hosts(Vec::new(), Vec::new())).unwrap();
        home.send(Part::Report(None)).unwrap();
    }
    app.configure_from(Some(cfg.clone()), None, reads, Duration::from_millis(1));
    Late {
        _tmp: tmp,
        root,
        cfg,
        app,
        config,
        home,
    }
}

fn saved_place(root: &Path) -> Saved {
    let at = Place {
        dir: root.join("sub"),
        name: None,
    };
    Saved {
        panels: [Some(at.clone()), Some(at)],
        active: 1,
        window: None,
    }
}

fn settings(cfg: &Path) -> Part {
    Part::Settings(Box::new(config::load_settings(Some(cfg))))
}
fn place(cfg: &Path) -> Part {
    Part::Place(crate::restore::find(cfg))
}
fn favorites(cfg: &Path) -> Part {
    Part::Favorites(crate::places::load_favorites_checked(Some(cfg)))
}
fn aliases(cfg: &Path) -> Part {
    Part::Aliases(crate::aliases::load_aliases_checked(Some(cfg)))
}
fn visits(cfg: &Path) -> Part {
    Part::Visits(crate::frecency::load(cfg).db)
}
const ALL: [fn(&Path) -> Part; 5] = [settings, place, favorites, aliases, visits];

impl Late {
    fn arrive(&mut self, parts: &[fn(&Path) -> Part]) {
        for part in parts {
            self.config.send(part(&self.cfg)).unwrap();
        }
        self.app.tick();
    }

    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.cfg.join(name)).unwrap_or_default()
    }

    fn untouched(&self) {
        assert_eq!(self.text("config.toml"), SETTINGS);
        assert_eq!(self.text("favorites.toml"), FAVORITES);
        assert_eq!(self.text("aliases.toml"), ALIASES);
        assert_eq!(
            crate::restore::load(&self.cfg),
            Some(saved_place(&self.root))
        );
        assert!(!self.cfg.join("visits.toml").exists());
        let kept = fs::read_dir(&self.cfg).unwrap().count();
        assert_eq!(kept, 4, "nothing else was written");
    }

    fn status(&self) -> &str {
        self.app.status.as_deref().unwrap_or_default()
    }

    fn add_favorite(&mut self, path: &str) {
        self.app.favorites.add(Path::new(path), None);
        self.app.save_favorites();
    }

    fn add_alias(&mut self, name: &str, cmd: &str) {
        self.app.aliases.add(name, cmd).unwrap();
        self.app.save_aliases();
    }

    /// The end of the run, as `startup::finish` does it.
    fn quit(&mut self) -> [bool; 3] {
        // (what cannot come is not waited for long)
        let max = match self.app.config_hangs() {
            true => Duration::from_millis(100),
            false => LONG,
        };
        self.app.finish_visits();
        let done = [
            self.app.flush_visits(max),
            self.app.flush_favorites(max),
            self.app.flush_aliases(max),
        ];
        if let Some((dir, saved)) = self.app.place_to_save() {
            crate::restore::save(&dir, &saved).unwrap();
        }
        done
    }

    fn visit(&mut self, dir: &Path) {
        if !self.app.settings.dir_jump.history {
            return; // as `record_visit` does
        }
        let change = crate::frecency::Change::Visit {
            path: dir.to_path_buf(),
            at: 1_700_000_000,
        };
        self.app.visits.visit(dir, 1_700_000_000);
        self.app.send_visit_changes(vec![change]);
    }
}

fn paths(list: &crate::places::Hotlist) -> Vec<String> {
    let dirs = list.entries().iter().filter_map(|e| e.path());
    dirs.map(|p| p.to_string_lossy().into_owned()).collect()
}

fn names(l: &Late) -> Vec<(String, String)> {
    let all = l.app.aliases.entries().iter();
    all.map(|a| (a.name.clone(), a.cmd.clone())).collect()
}

#[test]
fn a_folder_that_does_not_answer_is_said_and_the_defaults_are_used() {
    let l = late();
    assert!(l.status().contains("설정 폴더"), "{:?}", l.app.status);
    assert!(l.app.settings.confirm_quit, "the default");
    assert!(!l.app.splash_active(), "the notice is to be read");
    // no last place either, neither now nor later
    assert!(l.app.restore.pending.is_none());
}

#[test]
fn a_folder_that_answers_says_nothing() {
    let mut l = start(&ALL, true);
    assert_eq!(l.app.status, None);
    assert!(l.app.splash_active() && !l.app.settings.confirm_quit);
    assert_eq!(paths(&l.app.favorites), ["/from/file"]);
    assert!(l.app.restore.pending.is_some());
    l.app.tick();
    assert_eq!(l.app.status, None);
}

#[test]
fn an_end_before_the_folder_answers_writes_nothing() {
    let mut l = late();
    l.visit(&l.root.clone());
    l.add_favorite("/mine");
    l.add_alias("ll", "ls -l");
    l.app.commit_theme("mono");
    assert!(!l.app.busy(), "nothing hangs on the folder");
    assert_eq!(l.quit(), [false; 3], "and it says so");
    l.untouched();
    // nothing to save is nothing lost
    assert_eq!(late().quit(), [true; 3]);
}

#[test]
fn an_end_with_only_some_files_read_leaves_the_others() {
    let mut l = late_after(&[settings]);
    l.visit(&l.root.clone());
    assert!(!l.app.settings.confirm_quit, "the settings came in time");
    assert!(l.status().contains("설정 폴더"), "{:?}", l.app.status);
    l.add_favorite("/mine");
    l.add_alias("ll", "ls -l");
    assert_eq!(l.quit(), [false; 3]);
    l.untouched();
}

#[test]
fn late_settings_wait_for_the_next_start_and_the_lists_come_in() {
    let mut l = late();
    l.arrive(&ALL);
    assert!(l.app.settings.confirm_quit, "not in the middle of a run");
    assert!(l.status().contains("다음"), "{:?}", l.app.status);
    let mut notes = l.app.settings.warnings.iter();
    assert!(!notes.any(|w| w.contains("설정 폴더")), "it answers now");
    assert_eq!(paths(&l.app.favorites), ["/from/file"]);
    assert_eq!(names(&l), [("gs".into(), "git status".into())]);
    assert!(l.app.restore.pending.is_none(), "no jump to the last place");
    assert_eq!(l.quit(), [true; 3]);
    // where this run ended is not the place to come back to: it was not asked
    let kept = crate::restore::load(&l.cfg);
    assert_eq!(kept, Some(saved_place(&l.root)));
}

#[test]
fn a_list_changed_before_its_file_came_is_joined_with_it() {
    let mut l = late();
    l.add_favorite("/mine");
    l.add_favorite("/from/file");
    l.add_alias("ll", "ls -l");
    l.add_alias("gs", "git stash");
    assert!(l.status().contains("설정 폴더"), "{:?}", l.app.status);
    l.arrive(&ALL);
    assert_eq!(paths(&l.app.favorites), ["/from/file", "/mine"]);
    let want = [("gs", "git status"), ("ll", "ls -l")];
    assert_eq!(names(&l), want.map(|(n, c)| (n.into(), c.into())));
    // what was typed is not lost without a word
    let said = l.status();
    assert!(said.contains("gs = git stash"), "{said}");
    assert!(l.app.flush_favorites(LONG) && l.app.flush_aliases(LONG));
    let list = crate::places::load_favorites(Some(&l.cfg)).0;
    assert_eq!(paths(&list), ["/from/file", "/mine"]);
    assert!(l.text("aliases.toml").contains("git status"));
    assert!(l.text("aliases.toml").contains("ls -l"));
}

const LONG: Duration = Duration::from_secs(30);

#[test]
fn a_list_that_comes_as_hdir_ends_is_still_joined_and_saved() {
    let mut l = late();
    l.add_favorite("/mine");
    for part in ALL {
        l.config.send(part(&l.cfg)).unwrap();
    }
    assert!(l.app.flush_favorites(LONG));
    let list = crate::places::load_favorites(Some(&l.cfg)).0;
    assert_eq!(paths(&list), ["/from/file", "/mine"]);
}

#[test]
fn a_list_does_not_change_under_an_open_window() {
    let mut l = late();
    l.app.open_favorites(0);
    l.arrive(&ALL);
    assert!(l.app.favorites.is_empty());
    l.app.menu = None;
    l.app.tick();
    assert_eq!(paths(&l.app.favorites), ["/from/file"]);
}

#[test]
fn visits_wait_for_the_setting_that_allows_them() {
    let at = |l: &Late| l.root.join("sub");
    // allowed: they go to the file, with the ones that are in it
    let mut l = late();
    let mut db = Frecency::default();
    db.visit(Path::new("/before"), 1_700_000_000);
    crate::frecency::save(&l.cfg, &db).unwrap();
    l.visit(&at(&l));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(crate::frecency::load(&l.cfg).db.len(), 1, "not yet");
    l.arrive(&ALL);
    assert_eq!(l.app.visits.len(), 2);
    assert!(l.app.flush_visits(LONG));
    assert_eq!(crate::frecency::load(&l.cfg).db.len(), 2);
    // not allowed: not written, and forgotten
    let mut l = late();
    fs::write(l.cfg.join("config.toml"), "[dir_jump]\nhistory = false\n").unwrap();
    l.visit(&at(&l));
    l.arrive(&ALL);
    l.visit(&at(&l));
    assert!(l.app.flush_visits(LONG));
    assert!(l.app.visits.is_empty() && !l.cfg.join("visits.toml").exists());
}

#[test]
fn a_theme_or_a_reload_does_not_wait_for_the_folder() {
    let mut l = late();
    l.app.commit_theme("mono");
    assert!(!l.app.busy() && l.status().contains("설정 폴더"));
    l.app.reload_config();
    assert!(!l.app.busy() && l.status().contains("설정 폴더"));
    l.app.commit_theme("mono");
    assert!(l.status().contains("테마"), "{:?}", l.app.status);
    // read: both work again, on the file as it is
    l.arrive(&ALL);
    l.app.reload_config();
    assert!(l.app.busy());
    let start = Instant::now();
    while l.app.busy() && start.elapsed() < LONG {
        l.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!l.app.settings.confirm_quit, "asked for: applied");
}

/// Only `~/.ssh/config` hangs: the servers are missing, and it is said.
#[test]
fn a_home_that_does_not_answer_is_said_too() {
    let l = late_after(&ALL);
    assert!(l.status().contains(".ssh/config"), "{:?}", l.app.status);
    assert!(!l.app.settings.confirm_quit && !l.app.splash_active());
}

/// The folder jump asks zoxide by default: not when the user may have
/// turned that off.
#[test]
fn zoxide_is_not_asked_before_the_settings_allow_it() {
    let mut l = late();
    assert!(!l.app.settings.dir_jump.zoxide);
    l.arrive(&ALL);
    assert!(l.app.settings.dir_jump.zoxide);
    let mut l = late();
    fs::write(l.cfg.join("config.toml"), "[dir_jump]\nzoxide = false\n").unwrap();
    l.arrive(&ALL);
    assert!(!l.app.settings.dir_jump.zoxide);
}

#[test]
fn what_was_done_to_the_favorites_meanwhile_is_kept() {
    let mut l = late();
    l.add_favorite("/from/file");
    let sep = |e: &crate::places::HotEntry| e.is_separator();
    l.app.favorites = crate::places::Hotlist::from_entries(vec![
        crate::places::HotEntry::dir("/from/file", Some("named")),
        crate::places::HotEntry::dir("/mine", None),
        crate::places::HotEntry::Separator,
        crate::places::HotEntry::dir("/other", None),
    ]);
    l.arrive(&ALL);
    assert_eq!(paths(&l.app.favorites), ["/from/file", "/mine", "/other"]);
    let list = l.app.favorites.entries();
    assert_eq!(list[0].label(), Some("named"));
    assert!(sep(&list[2]), "{list:?}");
}

#[test]
fn each_thing_is_said_once() {
    let mut l = late();
    l.add_favorite("/mine");
    l.add_favorite("/other");
    let later = l.status().matches("읽은 뒤에 저장").count();
    assert_eq!(later, 1, "{:?}", l.app.status);
    // the favorites still hang: the note stays
    l.app.status = l.app.settings.warnings.first().cloned();
    l.arrive(&[settings]);
    assert!(!l.status().contains("응답하지"), "{:?}", l.app.status);
    let noted = |l: &Late| {
        let mut all = l.app.settings.warnings.iter();
        all.any(|w| w.contains("설정 폴더"))
    };
    assert!(noted(&l));
    l.arrive(&ALL[1..]);
    assert!(!noted(&l));
}

/// A drive that was not there at the start looks like an empty folder. The
/// favorites on it are kept when it is back.
#[test]
fn favorites_that_appear_after_the_start_are_kept_aside() {
    let mut l = late();
    let file = l.cfg.join("favorites.toml");
    fs::remove_file(&file).unwrap();
    l.arrive(&ALL);
    fs::write(&file, FAVORITES).unwrap();
    l.add_favorite("/mine");
    assert!(l.app.flush_favorites(LONG));
    assert!(l.text("favorites.toml").contains("/mine"));
    assert_eq!(l.text("favorites.toml.bak"), FAVORITES);
    // only then: the next save is of what hdir wrote itself
    l.add_favorite("/more");
    assert!(l.app.flush_favorites(LONG));
    assert!(!l.cfg.join("favorites.toml.bak.1").exists());
}

/// The first save fails, or goes to the empty place of the drive; then the
/// drive is there. What is on it was never read.
#[test]
fn favorites_that_come_back_after_a_save_are_kept_aside_too() {
    for saved_first in [false, true] {
        let mut l = late();
        let file = l.cfg.join("favorites.toml");
        fs::remove_file(&file).unwrap();
        l.arrive(&ALL);
        if !saved_first {
            // no file can be put here
            fs::create_dir(&file).unwrap();
        }
        l.add_favorite("/mine");
        l.app.flush_favorites(LONG);
        if !saved_first {
            fs::remove_dir(&file).unwrap();
        }
        fs::write(&file, FAVORITES).unwrap();
        l.add_favorite("/more");
        assert!(l.app.flush_favorites(LONG));
        assert_eq!(l.text("favorites.toml.bak"), FAVORITES, "{saved_first}");
        assert!(l.text("favorites.toml").contains("/more"));
    }
}

#[test]
fn a_last_place_that_could_not_be_read_is_not_replaced() {
    let newer = |_: &Path| {
        Part::Place(crate::restore::Found {
            unread: true,
            ..Default::default()
        })
    };
    let l = start(&[settings, newer, favorites, aliases, visits], true);
    assert!(l.app.place_to_save().is_none());
    let none = |_: &Path| {
        Part::Place(crate::restore::Found {
            absent: true,
            ..Default::default()
        })
    };
    let l = start(&[settings, none, favorites, aliases, visits], true);
    assert!(l.app.place_to_save().is_some() && l.app.place_absent().is_some());
    let l = start(&ALL, true);
    assert!(l.app.place_to_save().is_some() && l.app.place_absent().is_none());
}

/// HDIR-492: the window reads the file, but this run goes by the defaults: it
/// saves nothing before the settings have come, nor when they came unread.
#[test]
fn the_settings_window_saves_nothing_before_the_settings_were_read() {
    let mut l = late();
    let mouse = crate::setting_text::Key::top("mouse");
    let pick = |l: &mut Late| {
        let until = Instant::now() + Duration::from_secs(30);
        let settle = |l: &mut Late| {
            while (l.app.setting_win.as_ref()).is_some_and(|p| p.loading()) {
                assert!(Instant::now() < until);
                l.app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        settle(l);
        l.app.pick_setting(mouse, Some(toml::Value::Boolean(false)));
        settle(l);
        l.text("config.toml").contains("mouse")
    };
    l.app.panel_action(Action::Settings);
    assert!(!pick(&mut l), "not read yet");
    let mut unread = config::load_settings(None);
    unread.unread = true;
    l.config.send(Part::Settings(Box::new(unread))).unwrap();
    l.app.tick();
    assert!(!pick(&mut l), "could not be read");
    l.arrive(&[settings]);
    assert!(pick(&mut l), "{:?}", l.app.status);
}

#[test]
fn the_warnings_of_late_settings_are_shown() {
    let mut l = late();
    fs::write(l.cfg.join("config.toml"), "splash = 3\n").unwrap();
    l.arrive(&ALL);
    let about = |w: &str| w.contains("splash");
    assert!(about(l.status()), "{:?}", l.app.status);
    assert!(l.app.settings.warnings.iter().any(|w| about(w)));
}

/// What the run started with is only the default.
#[test]
fn a_place_not_saved_is_told_to_who_wants_it_saved() {
    for (config, told) in [("", true), ("restore = false\n", false)] {
        let mut l = late();
        l.app.restore.run = Some(crate::restore::Run {
            program: Program::Gui,
            ..l.app.restore.run.unwrap()
        });
        assert!(!l.app.place_kept(), "not known yet");
        fs::write(l.cfg.join("config.toml"), config).unwrap();
        l.arrive(&ALL);
        assert_eq!(l.app.place_kept(), told, "{config:?}");
        // read again, the settings count as a whole
        let other = if told { "restore = false\n" } else { "" };
        fs::write(l.cfg.join("config.toml"), other).unwrap();
        l.app.reload_config();
        let until = Instant::now() + Duration::from_secs(30);
        while l.app.task.is_some() && Instant::now() < until {
            l.app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(l.app.place_kept(), !told, "{other:?}");
    }
}

#[test]
fn no_last_place_is_not_one_that_was_kept() {
    let mut l = late();
    l.app.restore.run = Some(crate::restore::Run {
        program: Program::Gui,
        ..l.app.restore.run.unwrap()
    });
    fs::write(l.cfg.join("config.toml"), "").unwrap();
    fs::remove_file(crate::restore::file(&l.cfg)).unwrap();
    l.arrive(&ALL);
    assert!(!l.app.place_kept());
}

#[test]
fn the_note_of_the_start_goes_with_what_it_says() {
    let mut l = late();
    let notes = |l: &Late| {
        let all = l.app.settings.warnings.iter();
        let notes = all.filter(|w| w.contains("설정 폴더가 응답하지 않음"));
        notes.cloned().collect::<Vec<_>>()
    };
    assert!(notes(&l).iter().any(|w| w.contains("기본 설정으로 시작")));
    l.arrive(&[settings]);
    // the settings are here, the lists are not
    let left = notes(&l);
    assert!(
        !left.is_empty() && left.iter().all(|w| w.contains("아직 읽지 못함")),
        "{left:?}"
    );
    l.arrive(&[place, favorites, aliases, visits]);
    assert_eq!(notes(&l), [""; 0]);
}

#[test]
fn a_reader_that_died_is_said_and_no_save_is_promised() {
    let mut l = late();
    l.add_favorite("/mine");
    assert!(l.status().contains("읽은 뒤에 저장"));
    l.config = channel().0;
    assert!(l.app.tick(), "to be drawn");
    let promised = |l: &Late| l.status().contains("읽은 뒤에 저장");
    assert!(
        !promised(&l) && l.status().contains("저장하지 않음"),
        "{:?}",
        l.app.status
    );
    l.app.status = None;
    l.add_favorite("/other");
    assert!(
        !promised(&l) && l.status().contains("저장하지 않음"),
        "{:?}",
        l.app.status
    );
}

#[test]
fn a_dead_reader_is_not_waited_for_at_the_end() {
    let mut l = late();
    let (gone, _) = channel();
    l.config = gone;
    l.add_favorite("/mine");
    let start = Instant::now();
    assert!(!l.app.flush_favorites(LONG));
    assert!(start.elapsed() < LONG / 2);
}

#[test]
fn servers_that_come_late_are_taken_in() {
    let mut l = late();
    let host = |name: &str| SshHost {
        alias: name.into(),
        hostname: None,
        user: None,
        port: None,
        source: PathBuf::new(),
        line: 0,
    };
    l.home
        .send(Part::Hosts(vec![host("box")], vec!["ssh warning".into()]))
        .unwrap();
    l.home.send(Part::Report(Some("disk full".into()))).unwrap();
    l.app.tick();
    assert_eq!(l.app.ssh_hosts.len(), 1);
    let warnings = &l.app.settings.warnings;
    assert!(warnings.iter().any(|w| w == "ssh warning"));
    assert!(!warnings.iter().any(|w| w.contains(".ssh")), "it answered");
    assert!(l.status().contains("disk full"), "{:?}", l.app.status);
}

#[test]
fn a_reader_that_died_leaves_everything_unread() {
    let mut l = late();
    let (gone, _) = channel();
    l.config = gone;
    l.app.tick();
    l.add_favorite("/mine");
    // (the folder it was in is a visit too)
    assert_eq!(l.quit(), [false, false, true]);
    l.untouched();
}

#[test]
fn no_update_check_while_it_is_not_known_to_be_wanted() {
    let mut l = late();
    l.app.enable_update_check();
    assert!(l.app.update.is_none());
}

/// The registry is there for later, and asks nothing until then.
#[test]
fn no_plugin_registry_request_while_the_settings_are_unknown() {
    use crate::plugin::catalog::Trigger;
    let mut l = late();
    let web = Arc::new(crate::plugin::testkit::FakeWeb::default());
    l.app
        .enable_plugin_registry(crate::plugin::testkit::source(&web));
    l.app.config_dir = Some(l.cfg.clone());
    for trigger in [Trigger::Daily, Trigger::Open, Trigger::Press] {
        l.app.look_at_registry(trigger);
    }
    assert!(!l.app.plugin_repo_busy());
    assert!(web.asked().is_empty());
}

/// As the version check, which a slow start never turns on: hdir's own looks
/// stay off for the whole session.
#[test]
fn a_slow_start_never_looks_at_the_plugin_registry_by_itself() {
    use crate::plugin::catalog::Trigger;
    for off in ["[plugins]\ncheck_updates = false\n", ""] {
        let mut l = late();
        let web = Arc::new(crate::plugin::testkit::FakeWeb::default());
        l.app.enable_update_check();
        l.app
            .enable_plugin_registry(crate::plugin::testkit::source(&web));
        l.app.config_dir = Some(l.cfg.clone());
        fs::write(l.cfg.join("config.toml"), format!("{SETTINGS}{off}")).unwrap();
        l.arrive(&[settings]);
        assert!(!l.app.starts_blind(), "the settings have come");
        for _ in 0..5 {
            l.app.tick();
        }
        l.app.look_at_registry(Trigger::Open);
        l.app.look_at_registry(Trigger::Daily);
        assert!(!l.app.plugin_repo_busy(), "{off:?}");
        assert!(web.asked().is_empty(), "{off:?}");
        // asked for by the user it is; a failure is recorded nowhere
        assert!(l.app.net_fails_file().is_none());
        web.fail(Some(crate::update::Ended::Code(Some(6))));
        l.app.look_at_registry(Trigger::Press);
        for _ in 0..2000 {
            l.app.tick();
            if !l.app.plugin_repo_busy() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(web.asked().len(), 1, "{off:?}");
        assert!(l.app.dialog.is_none());
    }
}

#[test]
fn the_real_program_has_the_plugin_registry_after_any_start() {
    let mut l = late();
    l.app.enable_update_check();
    assert!(l.app.plugin_registry_source().is_some(), "a slow start");
    let mut app = App::new(l.root.clone(), l.root.clone());
    app.enable_update_check();
    assert!(app.plugin_registry_source().is_some());
}

#[test]
fn the_workers_read_what_the_app_would() {
    let l = late();
    let mut app = App::new(l.root.clone(), l.root.clone());
    app.want_restore(Program::Gui, false);
    app.configure_within(Some(l.cfg.clone()), None, LONG);
    assert!(!app.settings.confirm_quit && app.status.is_none());
    assert_eq!(paths(&app.favorites), ["/from/file"]);
    assert_eq!(app.aliases.entries().len(), 1);
    assert!(app.restore.pending.is_some());
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn listed_host(name: &str) -> SshHost {
    SshHost {
        alias: name.into(),
        hostname: None,
        user: None,
        port: None,
        source: PathBuf::new(),
        line: 1,
    }
}

fn aliases_of(app: &App) -> Vec<&str> {
    app.ssh_hosts.iter().map(|h| h.alias.as_str()).collect()
}

fn tick_while(app: &mut App, waiting: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while waiting(app) {
        assert!(start.elapsed() < LONG, "timed out: {:?}", app.status);
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// An app whose startup read of the ssh config is still out, with the list
/// open on what was read again since.
fn listed_late() -> Late {
    let mut l = late();
    let ssh = l._tmp.path().join(".ssh/config");
    fs::create_dir_all(ssh.parent().unwrap()).unwrap();
    fs::write(&ssh, "Host newer\n").unwrap();
    for c in "\\gd".chars() {
        press(&mut l.app, KeyCode::Char(c));
    }
    tick_while(&mut l.app, |a| !aliases_of(a).contains(&"newer"));
    l
}

#[test]
fn the_late_answer_of_the_start_does_not_bring_back_old_servers() {
    let mut l = listed_late();
    press(&mut l.app, KeyCode::Esc);
    l.home
        .send(Part::Hosts(vec![listed_host("older")], Vec::new()))
        .unwrap();
    l.home.send(Part::Report(None)).unwrap();
    for _ in 0..5 {
        l.app.tick();
    }
    assert_eq!(aliases_of(&l.app), ["newer"]);
}

#[test]
fn a_server_added_is_not_undone_by_the_late_answer_of_the_start() {
    let mut l = listed_late();
    // Tab on the local row, "add"
    press(&mut l.app, KeyCode::Tab);
    press(&mut l.app, KeyCode::Enter);
    for c in "added".chars() {
        press(&mut l.app, KeyCode::Char(c));
    }
    l.app
        .handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    tick_while(&mut l.app, |a| a.server_ui.form.is_some());
    press(&mut l.app, KeyCode::Esc);
    l.home
        .send(Part::Hosts(vec![listed_host("newer")], Vec::new()))
        .unwrap();
    for _ in 0..5 {
        l.app.tick();
    }
    assert_eq!(aliases_of(&l.app), ["newer", "added"]);
}

/// HDIR-347: the window came back while the file was still on its way.
#[test]
fn a_look_asked_for_before_the_first_read_is_made_after_it() {
    let mut l = late();
    l.app.note_return();
    // read before another hdir wrote
    let early = favorites(&l.cfg);
    let newer = format!("{FAVORITES}[[entries]]\npath = \"/from/other\"\n");
    fs::write(l.cfg.join("favorites.toml"), newer).unwrap();
    l.config.send(early).unwrap();
    let start = Instant::now();
    while paths(&l.app.favorites) != ["/from/file", "/from/other"] {
        assert!(start.elapsed() < LONG, "{:?}", l.app.favorites);
        l.app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}
