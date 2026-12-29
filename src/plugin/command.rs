//! `hdir plugin search`, `install` and `update`: what they print and the exit
//! code. The bundle is on this computer; nothing asks the network.

use std::path::Path;

use super::bundle::Bundle;
use super::install::{self, Updated};
use super::registry::{Entry, SOURCE, Status, status};
use crate::cli::Repo;
use crate::i18n::{Lang, lang, t};
use crate::search_view::escaped;
use crate::update::Version;

#[derive(Debug, Default)]
pub struct Output {
    pub out: String,
    pub err: String,
    pub code: u8,
}

pub(super) type Open = fn(&Path) -> Result<Bundle, String>;

pub fn run(command: &Repo, config_dir: Option<&Path>) -> Output {
    let hdir = Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version(0, 0, 0));
    let os = std::env::consts::OS;
    run_with(command, config_dir, os, hdir, super::bundle::open)
}

fn run_with(
    command: &Repo,
    config_dir: Option<&Path>,
    os: &str,
    hdir: Version,
    open: Open,
) -> Output {
    let mut o = Output::default();
    if let Err(why) = attempt(&mut o, command, config_dir, os, hdir, open) {
        o.fail(&why);
    }
    o
}

impl Output {
    fn say(&mut self, line: &str) {
        self.out.push_str(line);
        self.out.push('\n');
    }

    fn warn(&mut self, why: &str) {
        let line = crate::tr!("경고: {why}", "Warning: {why}");
        self.err.push_str(&line);
        self.err.push('\n');
    }

    fn fail(&mut self, why: &str) {
        self.err.push_str("hdir: ");
        self.err.push_str(why.trim_end());
        self.err.push('\n');
        self.code = 1;
    }
}

/// Where there is no `--from`. (The next part gets it from the registry.)
fn online_not_yet() -> String {
    t(
        "온라인에서 받아 넣는 것은 다음 판에서 됩니다. 지금은 --from <묶음>으로 폴더, zip, tar.gz를 주세요.",
        "Installing from the internet comes with the next part. For now give a folder, zip or tar.gz with --from <bundle>.",
    )
    .into()
}

/// `2026122901` is the first of 2026-12-29.
fn date_of(serial: u64) -> String {
    let day = serial / 100;
    let (y, m, d) = (day / 10_000, day / 100 % 100, day % 100);
    match (2000..3000).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
        true => format!("{y}-{m:02}-{d:02}"),
        false => format!("serial {serial}"),
    }
}

fn label(status: Status) -> &'static str {
    match status {
        Status::NotInstalled => t("설치 안 됨", "not installed"),
        Status::Installed => t("설치됨", "installed"),
        Status::Update => t("업데이트 있음", "update available"),
        Status::Edited => t("직접 고침", "edited"),
        Status::Own => t("직접 넣음", "your own"),
        Status::Withdrawn => t("철회됨", "withdrawn"),
        Status::NeedsNewer => t("새 hdir 필요", "needs a newer hdir"),
        Status::OldFormat => t("옛 플러그인 형식", "older plugin format"),
    }
}

fn attempt(
    o: &mut Output,
    command: &Repo,
    config_dir: Option<&Path>,
    os: &str,
    hdir: Version,
    open: Open,
) -> Result<(), String> {
    let (Repo::Search { from, .. } | Repo::Install { from, .. } | Repo::Update { from, .. }) =
        command;
    let from = from.as_deref().ok_or_else(online_not_yet)?;
    let config = config_dir
        .ok_or_else(|| t("설정 폴더를 알 수 없음", "There is no config folder").to_string())?;
    let bundle = open(from)?;
    let serial = bundle.index.serial;
    let path = escaped(&from.to_string_lossy());
    o.say(&crate::tr!(
        "저장소: {SOURCE} · serial {serial}\n묶음: {path}",
        "registry: {SOURCE} · serial {serial}\nbundle: {path}"
    ));
    let seen = install::seen_serial(config, SOURCE)?;
    if seen.is_some_and(|seen| serial < seen) {
        let date = date_of(serial);
        o.say(&crate::tr!(
            "이 묶음은 {date}의 것, 이미 본 것보다 오래됨: 설치한 것보다 오래된 것으로는 바꾸지 않고, 그 뒤 철회된 것은 넣지 않음",
            "this bundle is of {date}, older than one seen before: nothing installed goes back to it, and what was withdrawn since is not taken"
        ));
    }
    install::remember(config, SOURCE, &bundle.index)?;
    if !matches!(command, Repo::Search { .. }) {
        for warning in install::tidy(config)? {
            o.warn(&warning);
        }
    }
    let (entries, twice) = bundle.index.for_os(os);
    for warning in bundle.index.warnings.iter().chain(&twice) {
        o.warn(warning);
    }
    match command {
        Repo::Search { word, .. } => {
            let word = word.as_ref().map(|w| w.to_string_lossy().into_owned());
            search(o, config, serial, hdir, &entries, word.as_deref())
        }
        Repo::Install { name, .. } => {
            let entry = find(&entries, &name.to_string_lossy())?;
            let done = install::install(config, &bundle, entry, hdir)?;
            let dir = escaped(&install::plugin_dir(config, &entry.name).to_string_lossy());
            let what = what(entry, serial);
            o.say(&crate::tr!(
                "넣음: {what}\n{dir}",
                "installed: {what}\n{dir}"
            ));
            if !entry.needs.is_empty() {
                o.say(&needs(entry));
            }
            done.warnings.iter().for_each(|w| o.warn(w));
            o.say(t(
                "플러그인은 내 권한으로 도는 프로그램입니다. hdir에서 \\ x + 로 열면 실행할 명령을 보이고 먼저 묻습니다.",
                "A plugin is a program that runs as you. Open it in hdir with \\ x + ; it shows the commands and asks first.",
            ));
            Ok(())
        }
        Repo::Update {
            name, overwrite, ..
        } => {
            let named = name.is_some();
            if !named {
                for gone in install::forget_gone(config)? {
                    o.warn(&crate::tr!(
                        "{gone}: 폴더가 없어 설치 기록에서 지움",
                        "{gone}: its folder is gone, dropped from the install records"
                    ));
                }
            }
            let names: Vec<String> = match name {
                Some(name) => vec![name.to_string_lossy().into_owned()],
                None => install::records(config)?
                    .into_iter()
                    .map(|r| r.name)
                    .collect(),
            };
            if names.is_empty() {
                o.say(t(
                    "저장소에서 넣은 플러그인이 없음",
                    "no plugin was installed from the registry",
                ));
            }
            for name in names {
                let entry = match find(&entries, &name) {
                    Ok(entry) => entry,
                    Err(why) if named => return Err(why),
                    Err(why) => {
                        o.warn(&why);
                        continue;
                    }
                };
                match install::update(config, &bundle, entry, hdir, *overwrite) {
                    Ok(Updated::Current) => {
                        o.say(&crate::tr!("{name}: 이미 최신", "{name}: up to date"));
                        if let Some(why) = &entry.withdrawn {
                            o.warn(&crate::tr!(
                                "{name}: 철회됨 ({why})",
                                "{name}: withdrawn ({why})"
                            ));
                        }
                    }
                    Ok(Updated::Updated(done)) => {
                        let what = what(entry, serial);
                        o.say(&crate::tr!(
                            "업데이트함: {what} (처음 열 때 다시 묻습니다)",
                            "updated: {what} (hdir asks again before it runs)"
                        ));
                        done.warnings.iter().for_each(|w| o.warn(w));
                    }
                    // the others are still done
                    Err(why) => o.fail(&why),
                }
            }
            Ok(())
        }
    }
}

fn what(entry: &Entry, serial: u64) -> String {
    let (name, version) = (&entry.name, entry.version);
    format!("{name} {version} ({SOURCE}, serial {serial})")
}

fn needs(entry: &Entry) -> String {
    let needs = entry.needs.join(", ");
    crate::tr!("      필요한 프로그램: {needs}", "      needs: {needs}")
}

fn find<'a>(entries: &[&'a Entry], name: &str) -> Result<&'a Entry, String> {
    entries
        .iter()
        .copied()
        .find(|e| e.name == name)
        .ok_or_else(|| {
            let name = escaped(name);
            crate::tr!(
                "이 컴퓨터에 맞는 그런 플러그인이 묶음에 없음: {name}",
                "the bundle has no such plugin for this computer: {name}"
            )
        })
}

fn search(
    o: &mut Output,
    config: &Path,
    serial: u64,
    hdir: Version,
    entries: &[&Entry],
    word: Option<&str>,
) -> Result<(), String> {
    let records = install::records(config)?;
    let since = install::withdrawn_since(config, SOURCE, serial)?;
    let word = word.unwrap_or_default().to_lowercase();
    let mut any = false;
    for entry in entries {
        let texts = [&entry.name, &entry.title, &entry.about_ko, &entry.about_en];
        if !texts.iter().any(|t| t.to_lowercase().contains(&word)) {
            continue;
        }
        any = true;
        // what a newer index withdrew is so in an older bundle too
        let mut entry = (*entry).clone();
        if let Some(why) = since.get(&entry.name) {
            entry.withdrawn = Some(why.clone());
        }
        let here = install::here(config, &records, &entry.name);
        let state = label(status(&entry, serial, hdir, here));
        let about = match lang() {
            Lang::Ko => &entry.about_ko,
            Lang::En => &entry.about_en,
        };
        let (name, version, title) = (&entry.name, entry.version, &entry.title);
        o.say(&format!(
            "  {name:<18} {version}  [{state}]  {title}: {about}"
        ));
        if !entry.needs.is_empty() {
            o.say(&needs(&entry));
        }
        if let Some(why) = &entry.withdrawn {
            o.say(&crate::tr!("      철회: {why}", "      withdrawn: {why}"));
        }
    }
    if !any {
        o.say(t("맞는 플러그인이 없음", "no plugin matches"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
