//! Taking a plugin out of the config folder again. Blocking.

use super::*;
use crate::cleanup::is_link;
use crate::plugin::data;

/// What a removal is going to do, for the question before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    pub name: String,
    pub dir: PathBuf,
    /// The folder is not as installed: it is kept aside, not deleted.
    pub keeps: bool,
    /// The data folder, when it is there.
    pub data: Option<PathBuf>,
}

/// What became of `plugin-data/<name>`.
#[derive(Debug, PartialEq, Eq)]
pub enum DataFolder {
    None,
    Left(PathBuf),
    Deleted(PathBuf),
}

#[derive(Debug)]
pub struct Removed {
    /// Where it was; `None`: it was gone before, only its data was there.
    pub dir: Option<PathBuf>,
    /// Where the folder was kept; `None`: it was deleted.
    pub kept: Option<PathBuf>,
    pub data: DataFolder,
    pub warnings: Vec<String>,
}

/// `plugins/<name>`, when it is a folder that can be removed. Nothing is made
/// or changed.
fn removable(config_dir: &Path, name: &str) -> Result<PathBuf, String> {
    if !registry::valid_name(name) {
        let name = drawable(name);
        return Err(crate::tr!(
            "{name}: 플러그인 이름이 아님",
            "{name}: not a plugin's name"
        ));
    }
    let dir = plugin_dir(config_dir, name);
    match fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() && !is_link(&m) => Ok(dir),
        Ok(_) => Err(cannot(
            &dir,
            t(
                "링크이거나 폴더가 아니라 지우지 않음",
                "a link, or not a folder: not removed",
            ),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(crate::tr!(
            "{name}: 설치되어 있지 않음",
            "{name}: not installed"
        )),
        Err(e) => Err(cannot(&dir, e)),
    }
}

/// Whether the folder has what its record has and nothing else. One that
/// cannot be looked at is the user's.
fn as_installed(dir: &Path, record: Option<&Record>) -> bool {
    record.is_some_and(|r| edited(dir, r).is_ok_and(|changed| changed.is_empty()))
}

/// What is in the place of the data folder.
fn data_there(config_dir: &Path, name: &str) -> Option<PathBuf> {
    data::dir(config_dir, name.as_ref()).filter(|d| fs::symlink_metadata(d).is_ok())
}

/// What [`remove`] would do now.
pub fn plan_remove(config_dir: &Path, name: &str) -> Result<Removal, String> {
    root::refusal(config_dir)?;
    let dir = removable(config_dir, name)?;
    let records = records(config_dir)?;
    // (said before the question; taken again to remove)
    alone(config_dir, name)?;
    let keeps = !as_installed(&dir, records.iter().find(|r| r.name == name));
    Ok(Removal {
        name: name.into(),
        keeps,
        data: data_there(config_dir, name),
        dir,
    })
}

/// Takes `plugins/<name>` away, with its install record and the approval. A
/// folder that is as installed is deleted; any other is kept in
/// `plugin-staging/removed-<name>-*`, which nothing clears. The data folder
/// stays unless `with_data`.
pub fn remove(config_dir: &Path, name: &str, with_data: bool) -> Result<Removed, String> {
    remove_with(config_dir, name, with_data, save_all, |_| {})
}

type SaveAll = fn(&Path, Vec<Record>) -> Result<(), String>;

fn save_all(config_dir: &Path, plugin: Vec<Record>) -> Result<(), String> {
    save_state(config_dir, &records_file(config_dir), &Installs { plugin })
}

fn remove_with(
    config_dir: &Path,
    name: &str,
    with_data: bool,
    save: SaveAll,
    // the folder has just left `plugins`: tests stop here
    moved: fn(&Path),
) -> Result<Removed, String> {
    root::refusal(config_dir)?;
    // before the folders of an install are made
    if let Err(why) = removable(config_dir, name) {
        return match data_alone(config_dir, name) {
            Some(at) if with_data => remove_data(config_dir, name, at),
            Some(at) => {
                let at = shown(&at);
                Err(crate::tr!(
                    "{why}\n자료 폴더는 남아 있음: {at}\n--with-data로 지울 수 있음",
                    "{why}\nits data folder is still there: {at}\n--with-data deletes it"
                ))
            }
            None => Err(why),
        };
    }
    let (_lock, mut warnings) = prepare(config_dir)?;
    let dest = removable(config_dir, name)?;
    // to the end: nobody opens or runs it while it goes
    let _alone = alone(config_dir, name)?;
    let mut records = records(config_dir)?;
    let staging = staging_dir(config_dir);
    // one that `clean_staging` left for later would be deleted by it once the
    // record is gone
    let old = staging.join(format!("{name}.old"));
    if fs::symlink_metadata(&old).is_ok() {
        let at = shown(&keep_edited(config_dir, name, &old)?);
        warnings.push(crate::tr!(
            "{name}: 끊긴 업데이트가 남긴 폴더를 남겨 둠: {at}",
            "{name}: what an interrupted update left is kept: {at}"
        ));
    }
    // (first: a plugin that is still there after this is only asked about)
    approval::forget(config_dir, &dest)?;
    // not a `TempDir`, which deletes what is in it when dropped
    let holder = tempfile::Builder::new()
        .prefix(&format!("removed-{name}-"))
        .tempdir_in(&staging)
        .map_err(|e| cannot(&staging, e))?
        .keep();
    let aside = holder.join(name);
    // (`remove_dir` takes an empty folder alone)
    let drop_holder = || {
        let _ = fs::remove_dir(&holder);
    };
    if let Err(e) = retried(TRIES, || rename_noreplace(&dest, &aside)) {
        drop_holder();
        return Err(cannot(&dest, e));
    }
    moved(&aside);
    let back = |why: String| match retried(TRIES, || rename_noreplace(&aside, &dest)) {
        Ok(()) => {
            drop_holder();
            why
        }
        Err(_) => {
            let at = shown(&aside);
            crate::tr!(
                "{why}\n플러그인 폴더가 있는 곳: {at}",
                "{why}\nthe plugin's folder is at: {at}"
            )
        }
    };
    // looked at again where nothing is to change it
    if !fs::symlink_metadata(&aside).is_ok_and(|m| m.is_dir() && !is_link(&m)) {
        return Err(back(cannot(&dest, t("폴더가 아님", "not a folder"))));
    }
    let before = records.len();
    let record = records.iter().position(|r| r.name == name);
    let unchanged = as_installed(&aside, record.map(|i| &records[i]));
    records.retain(|r| r.name != name);
    if records.len() != before
        && let Err(why) = save(config_dir, records)
    {
        return Err(back(why));
    }
    let kept = match unchanged {
        true => {
            discard(config_dir, &aside);
            drop_holder();
            None
        }
        false => Some(aside.clone()),
    };
    let data = match data_there(config_dir, name) {
        None => DataFolder::None,
        Some(at) if !with_data => DataFolder::Left(at),
        Some(at) => data_deleted(at, &mut warnings),
    };
    Ok(Removed {
        dir: Some(dest),
        kept,
        data,
        warnings,
    })
}

/// The data of a plugin that is not there any more.
fn data_alone(config_dir: &Path, name: &str) -> Option<PathBuf> {
    let gone = |e: io::Error| e.kind() == io::ErrorKind::NotFound;
    let absent = registry::valid_name(name)
        && fs::symlink_metadata(plugin_dir(config_dir, name)).is_err_and(gone);
    absent.then(|| data_there(config_dir, name)).flatten()
}

fn remove_data(config_dir: &Path, name: &str, at: PathBuf) -> Result<Removed, String> {
    let (_lock, mut warnings) = prepare(config_dir)?;
    // (a command of it may still run, after the folder was taken away by hand)
    let _alone = alone(config_dir, name)?;
    // (installed again, or put back, since)
    let data = match data_alone(config_dir, name) {
        Some(at) => data_deleted(at, &mut warnings),
        None => DataFolder::Left(at),
    };
    Ok(Removed {
        dir: None,
        kept: None,
        data,
        warnings,
    })
}

fn data_deleted(at: PathBuf, warnings: &mut Vec<String>) -> DataFolder {
    match delete_data(&at) {
        Ok(()) => DataFolder::Deleted(at),
        Err(why) => {
            warnings.push(why);
            DataFolder::Left(at)
        }
    }
}

/// Only a real folder in a real `plugin-data`: nothing is deleted through a
/// link.
fn delete_data(dir: &Path) -> Result<(), String> {
    let real = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !is_link(&m));
    let done = match dir.parent().is_some_and(real) && real(dir) {
        true => fs::remove_dir_all(dir).map_err(|e| e.to_string()),
        false => Err(t("링크이거나 폴더가 아님", "a link, or not a folder").into()),
    };
    done.map_err(|why| {
        let (dir, why) = (shown(dir), drawable(&why));
        crate::tr!(
            "자료 폴더를 다 지우지 못함: {dir}: {why}",
            "the data folder was not deleted: {dir}: {why}"
        )
    })
}

#[cfg(test)]
mod tests;
