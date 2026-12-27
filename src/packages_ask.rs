//! What a change of packages (HDIR-340, `docs/packages.md` §3) comes to: its
//! commands and what goes with them, worked out on a worker thread, and the
//! lines of the question that is asked before it. Nothing here changes
//! anything.

use std::ffi::OsString;
use std::sync::atomic::AtomicBool;

use crate::compare_view::sanitize;
use crate::dialog::wrap;
use crate::i18n::t;
use crate::packages::Manager;
use crate::packages_change::{AlsoRemoved, Change, Steps, commands, shown_lines};
use crate::packages_npm::is_public;
use crate::packages_py;
use crate::packages_run::{Runner, npm_change, pipx_is_old, preview, root_for};

/// Which change was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Upgrade,
    UpgradeAll,
    Remove,
    Install,
    Refresh,
}

/// A change that waits for the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub verb: Verb,
    pub manager: Manager,
    /// The server it runs on (`None`: this computer).
    pub host: Option<String>,
    /// The hosts npm fetches from, also what comes along (`None`: one that
    /// is not known).
    pub from: Vec<Option<String>>,
    /// The commands and what is to be told about them.
    pub steps: Steps,
    /// What the terminal runs for each command of `steps`.
    pub argv: Vec<Vec<OsString>>,
    pub also: AlsoRemoved,
    /// Chosen and left out: an upgrade of what has no newer version, an
    /// install of what is already installed.
    pub current: Vec<String>,
    /// How hdir itself is updated, where the leader menu has a way to it.
    pub update_way: Option<String>,
}

impl Ask {
    /// It fetches from the internet, or may: not in the offline mode.
    pub fn is_public(&self) -> bool {
        self.from.iter().any(|h| h.as_deref().is_none_or(is_public))
    }
}

/// The commands of `change` and what they take away, or why there is no
/// question to ask. Blocks: a worker thread only.
pub fn work_out(
    runner: &dyn Runner,
    manager: Manager,
    verb: Verb,
    change: &Change,
    cancel: &AtomicBool,
    update_way: Option<&str>,
    offline: bool,
) -> Result<Ask, Vec<String>> {
    let root = manager
        .needs_root()
        .then(|| root_for(runner, manager, cancel))
        .flatten();
    let mut steps = commands(manager, change, root).map_err(|e| vec![e.message()])?;
    let host = runner.host();
    if steps.commands.is_empty() {
        let mut why = left_out(manager, &steps, host.is_some(), update_way);
        if steps.nothing_outdated {
            why.push(t("업그레이드할 것이 없음", "Nothing to upgrade").into());
        } else {
            why.push(t("실행할 명령이 없음", "There is nothing to run").into());
        }
        return Err(why);
    }
    let from = match manager {
        Manager::Npm => {
            npm_change(runner, &mut steps.commands, offline, cancel).map_err(|why| vec![why])?
        }
        // which index they ask is not known
        Manager::Pipx | Manager::Uv if verb != Verb::Remove => {
            if offline {
                return Err(vec![packages_py::offline_why()]);
            }
            vec![None]
        }
        // (also when the offline mode is off: it can be turned on over the
        // question)
        Manager::Pipx => match pipx_is_old(runner, cancel) {
            Ok(true) if offline => return Err(vec![packages_py::old_pipx_offline()]),
            Ok(true) => vec![None],
            Ok(false) => Vec::new(),
            Err(e) => return Err(vec![e.message()]),
        },
        _ => Vec::new(),
    };
    let also = preview(runner, manager, change, cancel).map_err(|e| vec![e.message()])?;
    let argv: Option<Vec<_>> = steps
        .commands
        .iter()
        .map(|c| runner.on_terminal(c))
        .collect();
    let Some(argv) = argv else {
        return Err(vec![
            t("터미널에서 실행할 수 없음", "Cannot run on the terminal").into(),
        ]);
    };
    Ok(Ask {
        verb,
        manager,
        host,
        from,
        steps,
        argv,
        also,
        current: Vec::new(),
        update_way: update_way.map(str::to_string),
    })
}

/// What was chosen and has nothing to upgrade to, or to install.
fn current_part(ask: &Ask) -> Option<Part> {
    let head = match ask.verb {
        Verb::Install => t("이미 설치되어 뺌:", "Already installed, left out:"),
        _ => t("새 버전이 없어 뺌:", "No newer version, left out:"),
    };
    (!ask.current.is_empty()).then(|| Part::names(head, &ask.current))
}

/// A heading and the names that go after it, as many as fit.
struct Part {
    head: String,
    names: Vec<String>,
}

impl Part {
    fn text(said: impl Into<String>) -> Self {
        Part {
            head: said.into(),
            names: Vec::new(),
        }
    }

    fn names(head: impl Into<String>, names: &[String]) -> Self {
        Part {
            head: head.into(),
            names: names.iter().map(|n| sanitize(n)).collect(),
        }
    }

    /// In at most `most` rows of `width` cells: names that do not fit are
    /// counted, and a text that does not fit ends in `…`.
    fn rows(&self, width: usize, most: usize) -> Vec<String> {
        let with = |shown: usize| {
            let mut words = vec![self.head.as_str()];
            words.extend(self.names[..shown].iter().map(String::as_str));
            let mut text = words.join(" ");
            let more = self.names.len() - shown;
            if more > 0 {
                text = format!(
                    "{text} {}",
                    crate::tr!("… 외 {more}개", "… and {more} more")
                );
            }
            wrap(&text, width)
        };
        // the most names that fit
        let (mut low, mut high) = (0, self.names.len());
        while low < high {
            let mid = (low + high).div_ceil(2);
            if with(mid).len() <= most {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let mut rows = with(low);
        if self.names.is_empty() && rows.len() > most {
            rows.truncate(most);
            if let Some(last) = rows.last_mut() {
                *last = crate::dialog::middle(&format!("{last} …"), width);
            }
        }
        rows
    }
}

/// What the commands leave alone, or may miss.
fn left_out(
    manager: Manager,
    steps: &Steps,
    server: bool,
    update_way: Option<&str>,
) -> Vec<String> {
    parts_left_out(manager, steps, server, update_way)
        .iter()
        .map(|p| {
            let mut words = vec![p.head.clone()];
            words.extend(p.names.iter().cloned());
            words.join(" ")
        })
        .collect()
}

fn parts_left_out(
    manager: Manager,
    steps: &Steps,
    server: bool,
    update_way: Option<&str>,
) -> Vec<Part> {
    let mut parts = Vec::new();
    if !steps.pinned.is_empty() {
        let head = match manager {
            // (its upgrade drops the limit for good)
            Manager::Pipx => t(
                "고정했거나, 버전 제한이 있거나(pipx가 지움), 저장소에서 온 것이 아니라 뺌:",
                "Pinned, with a version limit (pipx would drop it), or not from an index, left out:",
            ),
            Manager::Uv => t(
                "한 버전으로 정했거나 저장소에서 온 것이 아니라 뺌:",
                "Kept at one version or not from an index, left out:",
            ),
            _ => t("고정되어 뺌:", "Held, left out:"),
        };
        parts.push(Part::names(head, &steps.pinned));
    }
    if !steps.unusable.is_empty() {
        let head = t(
            "명령에 넣을 수 없는 이름이라 뺌:",
            "Names no command takes, left out:",
        );
        parts.push(Part::names(head, &steps.unusable));
    }
    if steps.hdir {
        parts.push(Part::text(if server {
            t("hdir는 명령에서 뺌", "hdir is left out of the command").to_string()
        } else {
            let way = update_way.unwrap_or(t("명령 팔레트", "palette"));
            crate::tr!(
                "hdir 자신은 뺌: 업데이트 기능({way})으로",
                "hdir is left out: use Update hdir ({way})"
            )
        }));
    }
    if !steps.unknown.is_empty() {
        let head = t(
            "설치된 버전을 알 수 없어 뺌:",
            "Installed version not known, left out:",
        );
        parts.push(Part::names(head, &steps.unknown));
    }
    if steps.pins_unread {
        parts.push(Part::text(t(
            "고정(pin) 목록을 다 읽지 못함: 고정한 것이 들어 있을 수 있음",
            "The pins could not all be read: a pinned package may be among these",
        )));
    }
    if steps.held_back {
        parts.push(Part::text(t(
            "잠긴 패키지에 새 버전이 있을 수 있음",
            "Locked packages may have newer versions",
        )));
    }
    if steps.unchecked {
        parts.push(Part::text(t(
            "새 버전을 다 확인하지 못함: 더 있을 수 있음",
            "Newer versions not all checked: there may be more",
        )));
    }
    parts
}

fn also_part(ask: &Ask) -> Option<Part> {
    let winget = ask.manager == Manager::Winget;
    if ask.verb == Verb::Refresh || (winget && ask.verb != Verb::Remove) {
        return None;
    }
    Some(match &ask.also {
        AlsoRemoved::Names(names) if names.is_empty() => {
            Part::text(t("함께 지워지는 것 없음", "Nothing else is removed"))
        }
        AlsoRemoved::Names(names) => {
            let n = names.len();
            let head = crate::tr!("함께 지워지는 것 {n}개:", "Also removed ({n}):");
            Part::names(head, names)
        }
        AlsoRemoved::Unknown(why) => {
            let why = sanitize(why);
            Part::text(crate::tr!(
                "함께 지워지는 것을 알 수 없음: {why}",
                "What else is removed is not known: {why}"
            ))
        }
        AlsoRemoved::NotAsked => Part::text(match ask.manager {
            Manager::Winget => t(
                "winget은 다시 묻지 않고, 함께 지워지는 것을 알려 주지 않음",
                "winget does not ask again, nor tell what else is removed",
            ),
            Manager::Npm if ask.verb == Verb::Remove => t(
                "npm은 다시 묻지 않고 바로 지움",
                "npm does not ask again: it removes at once",
            ),
            Manager::Npm => t(
                "npm은 다시 묻지 않음. 패키지가 가진 설치 스크립트도 실행될 수 있음",
                "npm does not ask again, and may run the packages' own install scripts",
            ),
            Manager::Pipx if ask.verb == Verb::Remove && !ask.from.is_empty() => t(
                "다시 묻지 않고 바로 지움. 1.5보다 오래된 pipx는 이때 pip를 새로 받을 수 있음",
                "It does not ask again: it removes at once. A pipx older than 1.5 may fetch a newer pip then",
            ),
            Manager::Pipx | Manager::Uv if ask.verb == Verb::Remove => t(
                "다시 묻지 않고 바로 지움",
                "It does not ask again: it removes at once",
            ),
            Manager::Pipx | Manager::Uv => t(
                "다시 묻지 않음. 받은 패키지의 빌드 코드가 실행될 수 있음",
                "It does not ask again, and may run build code of what it fetches",
            ),
            Manager::Brew => t(
                "함께 지워지는 것은 미리 확인하지 않음",
                "What else is removed is not checked in advance",
            ),
            _ => t(
                "함께 지워지는 것은 관리자의 질문에서 확인",
                "See the manager's own question for what else is removed",
            ),
        }),
    })
}

/// The commands as parts: what is after `--` is the names.
fn command_parts(commands: &[Vec<String>]) -> impl Iterator<Item = Part> {
    commands.iter().map(|c| {
        let line = shown_lines(std::slice::from_ref(c), None).concat();
        match line.split_once(" -- ") {
            Some((head, names)) => Part {
                head: format!("{head} --"),
                names: names.split(' ').map(sanitize).collect(),
            },
            None => Part::text(sanitize(&line)),
        }
    })
}

/// winget's commands, one for each package, as one part.
fn winget_part(verb: Verb, commands: &[Vec<String>]) -> Option<Part> {
    let ids: Option<Vec<String>> = commands.iter().map(|c| id_of(c).map(sanitize)).collect();
    let ids = ids.filter(|ids| ids.len() > 1)?;
    let mut one = commands[0].clone();
    one[3] = t("이름", "NAME").into();
    let (line, n) = (one.join(" "), ids.len());
    let head = if verb == Verb::UpgradeAll {
        crate::tr!(
            "$ {line} ({n}개, 하나씩. 전부는 창의 목록에):",
            "$ {line} ({n}, one by one; all are in the window's list):"
        )
    } else {
        crate::tr!("$ {line} ({n}개, 하나씩):", "$ {line} ({n}, one by one):")
    };
    Some(Part { head, names: ids })
}

/// The commands of pipx or uv that are one for each name, as one part.
fn py_part(commands: &[Vec<String>]) -> Option<Part> {
    let (_, head) = commands.first()?.split_last()?;
    let names: Option<Vec<String>> = commands
        .iter()
        .map(|c| c.split_last().filter(|(_, h)| *h == head))
        .map(|c| c.map(|(name, _)| sanitize(name)))
        .collect();
    let names = names.filter(|names| names.len() > 1)?;
    let (line, n) = (head.join(" "), names.len());
    let name = t("이름", "NAME");
    let head = crate::tr!(
        "$ {line} {name} ({n}개, 하나씩):",
        "$ {line} {name} ({n}, one by one):"
    );
    Some(Part { head, names })
}

/// The id a command of winget is about.
pub fn id_of(command: &[String]) -> Option<&str> {
    let flag = command.get(2).filter(|f| *f == "--id");
    flag.and(command.get(3)).map(String::as_str)
}

fn place(host: Option<&str>) -> String {
    match host {
        Some(h) => {
            let h = sanitize(h);
            crate::tr!("서버 {h}에서 실행:", "Runs on {h}:")
        }
        None => t("이 컴퓨터에서 실행:", "Runs on this computer:").into(),
    }
}

/// The lines of the question, at most `most` of them, none wider than
/// `width`; `None` when they cannot be that few.
pub fn lines(ask: &Ask, width: usize, most: usize) -> Option<Vec<String>> {
    if width < 20 {
        return None;
    }
    let mut parts = vec![Part::text(place(ask.host.as_deref()))];
    let before = usize::from(!ask.from.is_empty());
    if before > 0 {
        let from: Vec<String> = (ask.from.iter())
            .map(|h| {
                h.clone()
                    .unwrap_or_else(|| t("알 수 없음", "unknown").into())
            })
            .collect();
        parts.push(Part::names(t("저장소:", "Registry:"), &from));
    }
    let together = match ask.manager.py() {
        Some(_) => py_part(&ask.steps.commands),
        None => winget_part(ask.verb, &ask.steps.commands),
    };
    match together {
        Some(all) => parts.push(all),
        None => parts.extend(command_parts(&ask.steps.commands)),
    }
    // winget and npm remove without a question of their own, and winget's one
    // command is about one package: which must be seen here
    let commands = &ask.steps.commands;
    let whole = match ask.manager {
        Manager::Winget => {
            !commands.is_empty() && (commands.len() == 1 || ask.verb == Verb::Remove)
        }
        Manager::Npm | Manager::Pipx | Manager::Uv => ask.verb != Verb::UpgradeAll,
        _ => false,
    };
    parts.extend(also_part(ask));
    parts.extend(current_part(ask));
    let way = ask.update_way.as_deref();
    parts.extend(parts_left_out(
        ask.manager,
        &ask.steps,
        ask.host.is_some(),
        way,
    ));
    // fewer rows for each until it all fits
    (1..=most.min(8)).rev().find_map(|each| {
        let rows = |(i, p): (usize, &Part)| {
            let most = if whole && i == 1 + before {
                usize::MAX
            } else {
                each
            };
            p.rows(width, most)
        };
        let rows: Vec<String> = parts.iter().enumerate().flat_map(rows).collect();
        (rows.len() <= most).then_some(rows)
    })
}

/// The title of the question and its yes button.
pub fn words_of(verb: Verb) -> (&'static str, &'static str) {
    match verb {
        Verb::Upgrade => (
            t("패키지 업그레이드", "Upgrade packages"),
            t("업그레이드", "Upgrade"),
        ),
        Verb::UpgradeAll => (
            t("전부 업그레이드", "Upgrade everything"),
            t("업그레이드", "Upgrade"),
        ),
        Verb::Remove => (t("패키지 삭제", "Remove packages"), t("삭제", "Remove")),
        Verb::Install => (t("패키지 설치", "Install packages"), t("설치", "Install")),
        Verb::Refresh => (
            t("패키지 색인 새로 받기", "Refresh the package index"),
            t("새로 받기", "Refresh"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use unicode_width::UnicodeWidthStr;

    fn ask(names: usize) -> Ask {
        let mut command: Vec<String> = ["sudo", "apt-get", "remove", "--"].map(String::from).into();
        command.extend((0..names).map(|i| format!("package-{i}-")));
        Ask {
            verb: Verb::Remove,
            manager: Manager::Apt,
            from: Vec::new(),
            host: Some("web\u{202e}1".into()),
            steps: Steps {
                commands: vec![command],
                ..Steps::default()
            },
            argv: Vec::new(),
            also: AlsoRemoved::Names((0..names).map(|i| format!("lib{i}")).collect()),
            current: Vec::new(),
            update_way: None,
        }
    }

    #[test]
    fn packages_hdir_left_out_names_the_menus_way_to_update_it() {
        with_lang(Lang::En, || {
            let mut q = ask(1);
            q.host = None;
            q.steps.hdir = true;
            for (way, want) in [(Some(", W"), "(, W)"), (None, "(palette)")] {
                q.update_way = way.map(String::from);
                let text = lines(&q, 200, 18).unwrap().join("\n");
                assert!(text.contains(want), "{text}");
            }
        });
    }

    #[test]
    fn packages_a_short_question_is_whole() {
        with_lang(Lang::Ko, || {
            assert_eq!(
                lines(&ask(2), 72, 18).unwrap(),
                [
                    "서버 web?1에서 실행:",
                    "$ sudo apt-get remove -- package-0- package-1-",
                    "함께 지워지는 것 2개: lib0 lib1",
                ]
            );
        });
    }

    /// npm asks nothing itself: all that goes must be seen here.
    #[test]
    fn npm_s_question_names_the_registry_and_everything_it_changes() {
        with_lang(Lang::Ko, || {
            let mut q = ask(0);
            (q.manager, q.host, q.also) = (Manager::Npm, None, AlsoRemoved::NotAsked);
            q.from = vec![None, Some("npm.corp".into())];
            assert!(q.is_public());
            let mut command = vec!["npm".to_string(), "uninstall".into(), "--".into()];
            command.extend((0..40).map(|i| format!("package-{i}")));
            q.steps.commands = vec![command];
            let text = lines(&q, 72, 18).unwrap().join("\n");
            assert!(text.contains("저장소: 알 수 없음 npm.corp"), "{text}");
            assert!(
                text.contains("package-39") && !text.contains("외 "),
                "{text}"
            );
            assert!(text.contains("다시 묻지 않고"), "{text}");
            assert_eq!(lines(&q, 72, 6), None);
            q.from = vec![Some("npm.corp".into())];
            assert!(!q.is_public());
        });
    }

    /// It does not ask again: all that go must be seen here.
    #[test]
    fn pipx_s_question_shows_every_name() {
        with_lang(Lang::Ko, || {
            let mut q = ask(0);
            (q.manager, q.host, q.also) = (Manager::Pipx, None, AlsoRemoved::NotAsked);
            q.from = Vec::new();
            let one = |i| words_of_line(&format!("pipx uninstall package-{i}"));
            // each with its own command, and the names in one place
            q.steps.commands = (0..40).map(one).collect();
            let text = lines(&q, 72, 18).unwrap().join("\n");
            assert!(
                text.contains("pipx uninstall 이름 (40개, 하나씩)"),
                "{text}"
            );
            for i in 0..40 {
                assert!(text.contains(&format!("package-{i}")), "{text}");
            }
            assert_eq!(lines(&q, 72, 6), None);
        });
    }

    fn words_of_line(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    #[test]
    fn packages_long_lists_say_how_many_more_and_stay_in_the_room() {
        with_lang(Lang::En, || {
            for (width, most) in [(72, 18), (36, 6), (30, 8)] {
                let got = lines(&ask(300), width, most).unwrap();
                let all = got.join("\n");
                assert!(got.len() <= most, "{width}x{most}\n{all}");
                assert!(got.iter().all(|l| l.width() <= width), "{all}");
                assert_eq!(all.matches("more").count(), 2, "{all}");
                assert!(all.contains("apt-get remove"), "{all}");
                assert!(all.contains("Also removed (300)"), "{all}");
            }
            assert_eq!(lines(&ask(300), 30, 2), None);
        });
    }

    #[test]
    fn packages_many_of_winget_fit_a_small_screen() {
        with_lang(Lang::Ko, || {
            let id = |i: usize| format!("Made-Up.Tool{i}");
            let command = |i| {
                let id = id(i);
                [
                    "winget", "upgrade", "--id", &id, "--exact", "--source", "winget",
                ]
                .map(String::from)
                .to_vec()
            };
            let mut a = ask(0);
            (a.verb, a.manager, a.host) = (Verb::UpgradeAll, Manager::Winget, None);
            a.also = AlsoRemoved::NotAsked;
            a.steps.commands = (0..21).map(command).collect();
            a.steps.pinned = vec!["Made.Pinned".into()];
            a.steps.pins_unread = true;
            for (width, most) in [(72, 18), (40, 14)] {
                let got = lines(&a, width, most).unwrap();
                let all = got.join(" ");
                assert!(got.len() <= most && got.iter().all(|l| l.width() <= width));
                for part in ["21개", "Made-Up.Tool0", "Made.Pinned", "고정(pin)"] {
                    assert!(all.contains(part), "{part}\n{all}");
                }
                assert!(!all.contains("함께 지워지는"), "{all}");
            }
            // winget does not ask before it removes: all are named, or it
            // cannot be answered
            a.verb = Verb::Remove;
            assert_eq!(lines(&a, 40, 14), None);
            let all = lines(&a, 72, 30).unwrap().join(" ");
            assert!(
                all.contains("Made-Up.Tool20") && !all.contains("외 "),
                "{all}"
            );
            assert!(!all.contains("창의 목록"), "{all}");
            // one alone is shown as it is
            a.steps.commands.truncate(1);
            a.verb = Verb::Remove;
            let one = lines(&a, 72, 18).unwrap().join(" ");
            assert!(one.contains("--id Made-Up.Tool0 --exact"), "{one}");
            assert!(one.contains("다시 묻지 않고"), "{one}");
            // its id is never cut
            let long = "Made-Up.Redistributable.2015Plus.With.A.Name.x64";
            a.steps.commands[0][3] = long.into();
            for (width, most) in [(52, 4), (32, 5), (32, 9), (72, 18)] {
                let got = lines(&a, width, most);
                let shown = got.is_none_or(|l| l.concat().replace(' ', "").contains(long));
                assert!(shown, "{width}x{most}");
            }
        });
    }

    #[test]
    fn packages_what_is_not_known_is_never_nothing_else() {
        with_lang(Lang::Ko, || {
            let mut a = ask(1);
            a.also = AlsoRemoved::Unknown("root가 아님".into());
            let all = lines(&a, 72, 18).unwrap().join("\n");
            assert!(all.contains("알 수 없음: root가 아님"), "{all}");
            assert!(!all.contains("지워지는 것 없음"), "{all}");
            a.also = AlsoRemoved::NotAsked;
            let all = lines(&a, 72, 18).unwrap().join("\n");
            assert!(!all.contains("지워지는 것 없음"), "{all}");
        });
    }
}
