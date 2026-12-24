//! What the lists of the Git pane hold (HDIR-329): reading each of them, and
//! what a line of it says. No state of the pane and no keys: see `git_view`.

use std::ffi::OsString;

use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::git::{self, Branch, Change, Commit, Item, Oid, Section, Stash, Status};
use crate::git_do::Stamp;
use crate::git_run::{Listed, Reader, Repo, Trouble};
use crate::i18n::t;
use crate::ui::{fit_width, tail_width};

/// What a list is of. It names commits by their hash, never by a name that
/// may be another commit by the time it is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    Changes,
    /// The commits from `tip` back (`None`: from the one checked out), and
    /// the name of the branch they are of.
    Log {
        tip: Option<Oid>,
        of: String,
    },
    Branches,
    Stashes,
    /// The files of a commit, or of a stash.
    Commit(Commit),
    Stash(Stash),
}

/// The commit checked out, as far as it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    Unknown,
    /// Before the first commit.
    None,
    At(Oid),
}

impl Head {
    pub fn of(status: &Status) -> Head {
        status.head.clone().map_or(Head::None, Head::At)
    }
}

pub enum Data {
    Changes {
        status: Status,
        /// Files that are not downloaded, which the status leaves out.
        left_out: usize,
        /// The files as they were then, a [`Stamp`] for each item.
        stamps: Vec<Option<Stamp>>,
    },
    Log {
        tip: Option<Oid>,
        list: Listed<Commit>,
    },
    Branches(Listed<Branch>),
    Stashes(Listed<Stash>),
    /// `None`: the commit before this one is not on this computer.
    Files(Option<Listed<Change>>),
}

/// What a line is about, to find it again after a read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    File(Option<Section>, OsString),
    Commit(Oid),
    Branch(Vec<u8>),
}

/// How a line is told from the others by its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Bad,
    Good,
    Dim,
}

/// Read the list `what`, of a history `count` commits. Blocking.
pub fn read(
    reader: &Reader,
    repo: &Repo,
    what: &What,
    head: &Head,
    count: usize,
    stop: &dyn Fn() -> bool,
) -> Result<Data, Trouble> {
    Ok(match what {
        What::Changes => {
            let (status, left_out) = reader.status(repo, stop)?;
            let stamps = status
                .items
                .iter()
                .map(|i| Stamp::of(&repo.top, &i.change.path))
                .collect();
            Data::Changes {
                status,
                left_out,
                stamps,
            }
        }
        What::Log { tip: Some(tip), .. } => Data::Log {
            tip: Some(tip.clone()),
            list: reader.log(repo, tip, 0, count, stop)?,
        },
        What::Log { tip: None, .. } => {
            let tip = match head {
                Head::At(tip) => Some(tip.clone()),
                Head::None => None,
                // the status could not be read: the branches know it too
                Head::Unknown => {
                    let branches = reader.branches(repo, stop)?.items;
                    let current = branches.into_iter().find(|b| b.current);
                    Some(current.ok_or_else(no_head)?.oid)
                }
            };
            let list = match &tip {
                Some(tip) => reader.log(repo, tip, 0, count, stop)?,
                // (git fails to list no commits)
                None => Listed {
                    items: Vec::new(),
                    more: false,
                },
            };
            Data::Log { tip, list }
        }
        What::Branches => Data::Branches(reader.branches(repo, stop)?),
        What::Stashes => Data::Stashes(reader.stashes(repo, stop)?),
        What::Commit(commit) => Data::Files(reader.commit_files(repo, commit, stop)?),
        What::Stash(stash) => Data::Files(Some(reader.stash_files(repo, stash, stop)?)),
    })
}

fn no_head() -> Trouble {
    Trouble::Failed(
        t(
            "지금 커밋을 알 수 없음",
            "the commit checked out is not known",
        )
        .into(),
    )
}

impl What {
    /// What the pane says it is in: for a list that was entered.
    pub fn crumb(&self) -> String {
        match self {
            What::Changes => t("변경", "Changes").into(),
            What::Log { tip: None, .. } => t("기록", "History").into(),
            What::Log { of, .. } => of.clone(),
            What::Branches => t("브랜치", "Branches").into(),
            What::Stashes => "stash".into(),
            What::Commit(c) => format!("{} {}", c.oid.short(), c.subject),
            What::Stash(s) => format!("{} {}", s.place, s.message),
        }
    }

    /// What Enter does with a line, for the key hint.
    pub fn enter_name(&self) -> &'static str {
        match self {
            What::Changes | What::Commit(_) | What::Stash(_) => t("차이 보기", "diff"),
            What::Log { .. } | What::Stashes => t("파일 보기", "files"),
            What::Branches => t("기록 보기", "history"),
        }
    }

    /// What its hashes name does not change: it need not be read again.
    pub fn is_fixed(&self) -> bool {
        matches!(
            self,
            What::Commit(_) | What::Stash(_) | What::Log { tip: Some(_), .. }
        )
    }

    /// What the two sides of a file in it are called.
    pub fn sides(&self) -> [String; 2] {
        match self {
            What::Commit(c) => [
                c.parents
                    .first()
                    .map_or_else(|| t("없음", "none").into(), |p| p.short().to_string()),
                c.oid.short().into(),
            ],
            What::Stash(s) => [s.base.short().into(), s.place.clone()],
            _ => Default::default(),
        }
    }

    /// Said above the list.
    fn note(&self) -> Option<String> {
        match self {
            What::Commit(c) if c.parents.len() > 1 => Some(crate::tr!(
                "병합 커밋: 첫 부모와 비교 ({})",
                "A merge: compared with its first parent {}",
                c.parents[0].short()
            )),
            _ => None,
        }
    }
}

fn day(time: i64) -> String {
    let at = (time != 0).then(|| crate::clock::local(time)).flatten();
    at.map(|l| l.short_date()).unwrap_or_default()
}

fn moment(time: i64) -> String {
    let at = (time != 0).then(|| crate::clock::local(time)).flatten();
    at.map(|l| l.long()).unwrap_or_default()
}

/// The parts that are not empty.
fn parts<const N: usize>(all: [&str; N]) -> String {
    let some: Vec<&str> = all.into_iter().filter(|p| !p.is_empty()).collect();
    some.join(" · ")
}

/// `text` in a column of `width` cells.
fn column(text: &str, width: usize) -> String {
    fit_width(&crate::dialog::middle(text, width), width)
}

/// From these widths on there is room for the day, and for the author too.
const WITH_DAY: usize = 44;
const WITH_AUTHOR: usize = 70;

fn change_line(change: &Change, folder: bool, width: usize) -> String {
    let path = sanitize(&change.path.to_string_lossy());
    let folder = if folder { "/" } else { "" };
    let path = tail_width(&format!("{path}{folder}"), width.saturating_sub(4));
    format!(" {}  {path}", change.letter)
}

fn change_detail(change: &Change, state: &str, width: usize) -> String {
    let mut state = state.to_string();
    if change.is_submodule() {
        state += t(" · 하위 저장소", " · submodule");
    }
    let path = sanitize(&change.path.to_string_lossy());
    let room = width.saturating_sub(state.width() + 3);
    format!("{} · {state}", tail_width(&path, room))
}

/// What git's letter means, for the files of a commit.
fn letter_name(letter: char) -> &'static str {
    match letter {
        'A' => t("추가됨", "added"),
        'D' => t("지워짐", "deleted"),
        'T' => t("종류가 바뀜", "another type"),
        _ => t("바뀜", "changed"),
    }
}

pub fn section_name(section: Section) -> &'static str {
    match section {
        Section::Conflict => t("충돌", "Conflicts"),
        Section::Staged => t("stage됨", "Staged"),
        Section::Changed => t("바뀜", "Changed"),
        Section::Untracked => t("추적 안 함", "Untracked"),
    }
}

/// `5`, `200+`.
fn count(n: usize, more: bool) -> String {
    format!("{n}{}", if more { "+" } else { "" })
}

/// `text` for the filter: without case, and Hangul in whole syllables
/// however it was stored.
pub fn folded(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    text.nfc().collect::<String>().to_lowercase()
}

impl Data {
    pub fn size(&self) -> usize {
        match self {
            Data::Changes { status, .. } => status.items.len(),
            Data::Log { list, .. } => list.items.len(),
            Data::Branches(list) => list.items.len(),
            Data::Stashes(list) => list.items.len(),
            Data::Files(list) => list.as_ref().map_or(0, |l| l.items.len()),
        }
    }

    /// git had more than was read.
    pub fn more(&self) -> bool {
        match self {
            Data::Changes { status, .. } => status.cut,
            Data::Log { list, .. } => list.more,
            Data::Branches(list) => list.more,
            Data::Stashes(list) => list.more,
            Data::Files(list) => list.as_ref().is_some_and(|l| l.more),
        }
    }

    pub fn count(&self) -> String {
        count(self.size(), self.more())
    }

    pub fn item(&self, i: usize) -> Option<&Item> {
        match self {
            Data::Changes { status, .. } => status.items.get(i),
            _ => None,
        }
    }

    /// The change that line `i` is about, in a list of files.
    pub fn change(&self, i: usize) -> Option<&Change> {
        match self {
            Data::Changes { status, .. } => status.items.get(i).map(|item| &item.change),
            Data::Files(list) => list.as_ref()?.items.get(i),
            _ => None,
        }
    }

    pub fn key(&self, i: usize) -> Option<Key> {
        match self {
            Data::Changes { status, .. } => status
                .items
                .get(i)
                .map(|item| Key::File(Some(item.section), item.change.path.clone())),
            Data::Files(list) => {
                let change = list.as_ref()?.items.get(i)?;
                Some(Key::File(None, change.path.clone()))
            }
            Data::Log { list, .. } => list.items.get(i).map(|c| Key::Commit(c.oid.clone())),
            Data::Branches(list) => list.items.get(i).map(|b| Key::Branch(b.refname.clone())),
            Data::Stashes(list) => list.items.get(i).map(|s| Key::Commit(s.oid.clone())),
        }
    }

    /// The heading line `i` stands under.
    pub fn heading(&self, i: usize) -> Option<&'static str> {
        match self {
            Data::Changes { status, .. } => status.items.get(i).map(|i| section_name(i.section)),
            Data::Branches(list) => list.items.get(i).map(|b| {
                if b.remote {
                    t("원격", "Remote")
                } else {
                    t("로컬", "Local")
                }
            }),
            _ => None,
        }
    }

    pub fn tone(&self, i: usize) -> Tone {
        match self {
            Data::Changes { status, .. } => match status.items.get(i).map(|i| i.section) {
                Some(Section::Conflict) => Tone::Bad,
                Some(Section::Staged) => Tone::Good,
                Some(Section::Untracked) => Tone::Dim,
                _ => Tone::Plain,
            },
            Data::Branches(list) => match list.items.get(i) {
                Some(b) if b.current => Tone::Good,
                Some(b) if b.remote => Tone::Dim,
                _ => Tone::Plain,
            },
            _ => Tone::Plain,
        }
    }

    /// Does line `i` match `needle`, which is in lower case?
    /// (`needle` is [`folded`].)
    pub fn matches(&self, i: usize, needle: &str) -> bool {
        let has = |text: &str| folded(text).contains(needle);
        match self {
            _ if needle.is_empty() => true,
            Data::Changes { .. } | Data::Files(_) => self
                .change(i)
                .is_some_and(|c| has(&c.path.to_string_lossy())),
            Data::Log { list, .. } => list.items.get(i).is_some_and(|c| {
                has(&c.subject) || has(&c.author) || c.oid.as_str().starts_with(needle)
            }),
            Data::Branches(list) => list
                .items
                .get(i)
                .is_some_and(|b| has(&b.name) || has(&b.subject)),
            Data::Stashes(list) => list.items.get(i).is_some_and(|s| has(&s.message)),
        }
    }

    /// Line `i`, for `width` cells.
    pub fn line(&self, i: usize, width: usize) -> String {
        let line = match self {
            Data::Changes { status, .. } => status
                .items
                .get(i)
                .map(|item| change_line(&item.change, item.folder, width)),
            Data::Files(_) => self.change(i).map(|c| change_line(c, false, width)),
            Data::Log { list, .. } => list.items.get(i).map(|c| {
                let mut line = format!(" {} ", c.oid.short());
                if width >= WITH_DAY {
                    line += &format!("{} ", column(&day(c.time), 8));
                }
                if width >= WITH_AUTHOR {
                    line += &format!("{} ", column(&sanitize(&c.author), 14));
                }
                line + &sanitize(&c.subject)
            }),
            Data::Branches(list) => list.items.get(i).map(|b| {
                let mark = match (b.current, b.in_worktree) {
                    (true, _) => '*',
                    (_, true) => '+',
                    _ => ' ',
                };
                let name = sanitize(&b.name);
                if width >= WITH_AUTHOR {
                    let name = column(&name, 28);
                    format!(
                        " {mark} {name} {} {}",
                        column(&day(b.time), 8),
                        sanitize(&b.subject)
                    )
                } else if width >= WITH_DAY {
                    format!(" {mark} {} {}", column(&name, width - 13), day(b.time))
                } else {
                    format!(
                        " {mark} {}",
                        crate::dialog::middle(&name, width.saturating_sub(4))
                    )
                }
            }),
            Data::Stashes(list) => list.items.get(i).map(|s| {
                // `stash@{3}`: all that differs is the number
                let number = s.place.trim_start_matches("stash@{").trim_end_matches('}');
                let mut line = format!(" {} ", column(&sanitize(number), 3));
                if width >= WITH_DAY {
                    line += &format!("{} ", column(&day(s.time), 8));
                }
                line + &sanitize(&s.message)
            }),
        };
        fit_width(&line.unwrap_or_default(), width)
    }

    /// The line under the list: what line `i` is.
    pub fn detail(&self, i: usize, width: usize) -> String {
        let text = match self {
            Data::Changes { status, .. } => status
                .items
                .get(i)
                .map(|item| change_detail(&item.change, &state(status, item), width)),
            Data::Files(_) => self
                .change(i)
                .map(|c| change_detail(c, letter_name(c.letter), width)),
            Data::Log { list, .. } => list.items.get(i).map(|c| {
                let merge = if c.parents.len() > 1 {
                    t("병합", "merge")
                } else {
                    ""
                };
                let all = [c.oid.short(), &moment(c.time), &c.author, merge, &c.subject];
                sanitize(&parts(all))
            }),
            Data::Branches(list) => list.items.get(i).map(|b| {
                let elsewhere = if b.in_worktree && !b.current {
                    t("다른 작업 폴더에서 씀", "in another work tree")
                } else {
                    ""
                };
                let link = b
                    .upstream
                    .as_ref()
                    .map(|u| format!("→ {u}"))
                    .unwrap_or_default();
                let all = [&b.name, link.as_str(), elsewhere, b.oid.short(), &b.subject];
                sanitize(&parts(all))
            }),
            Data::Stashes(list) => list
                .items
                .get(i)
                .map(|s| sanitize(&parts([&s.place, &moment(s.time), &s.message]))),
        };
        text.unwrap_or_default()
    }

    /// Said in place of a list without a line.
    pub fn empty(&self) -> &'static str {
        match self {
            Data::Changes { .. } => t("변경 없음", "No changes"),
            Data::Log { .. } => t("아직 커밋이 없음", "No commits yet"),
            Data::Branches(_) => t("브랜치 없음", "No branches"),
            Data::Stashes(_) => t("stash 없음", "No stashes"),
            Data::Files(Some(_)) => t("바뀐 파일 없음", "No file changed"),
            Data::Files(None) => t(
                "부모 커밋이 이 컴퓨터에 없음 (얕은 복제의 끝)",
                "The commit before this one is not on this computer (a shallow clone)",
            ),
        }
    }

    /// What is said above the list of `what`: what it is compared with, and
    /// what it lacks.
    pub fn notes(&self, what: &What) -> Vec<String> {
        let mut notes: Vec<String> = what.note().into_iter().collect();
        // (more of the history comes by going down)
        if self.more() && !matches!(self, Data::Log { .. }) {
            notes.push(
                t(
                    "더 있음: 너무 많아 일부만 읽음",
                    "There are more: too many, some read",
                )
                .into(),
            );
        }
        if let Data::Changes { left_out, .. } = self
            && *left_out > 0
        {
            notes.push(crate::tr!(
                "내려받지 않은 파일 {left_out}개는 확인하지 않음",
                "{left_out} files that are not downloaded were not looked at"
            ));
        }
        notes
    }
}

/// Which part of the changes `item` is in, and whether it is in another too.
fn state(status: &Status, item: &Item) -> String {
    let also = |section| {
        let same = |i: &Item| i.section == section && i.change.path == item.change.path;
        status.items.iter().any(same)
    };
    let more = match item.section {
        Section::Changed if also(Section::Staged) => {
            t(" (stage한 뒤 또 바뀜)", " (again after staging)")
        }
        Section::Staged if also(Section::Changed) => {
            t(" (그 뒤 또 바뀜)", " (changed again since)")
        }
        _ => "",
    };
    format!("{}{more}", section_name(item.section))
}

/// Is `item` staged, and then deleted in the work tree?
pub fn gone_since(status: &Status, item: &Item) -> bool {
    let gone = |i: &Item| {
        i.section == Section::Changed
            && i.change.new == git::Side::None
            && i.change.path == item.change.path
    };
    item.section == Section::Staged && status.items.iter().any(gone)
}
