//! Putting a `.env` profile (`.env.dev`, `.env.staging`) into the place of
//! `.env` (HDIR-442). The `.env` that was there is kept as [`BACKUP`].
//!
//! Every disk step goes through [`EnvDisk`]; [`look`] and [`switch`] block and
//! run on workers. No value is ever in a message, an error or a `Debug`.

use std::path::{Path, PathBuf};

use crate::compare_view::sanitize;
use crate::env_compare::{self, Kind};
use crate::env_run::{At, ContentHash, EnvDisk, WriteError, Written};
use crate::envfile::EnvDoc;
use crate::git_run::EnvGitStatus;
use crate::i18n::t;

/// Where the `.env` that was there is kept, readable by the owner alone.
pub const BACKUP: &str = ".env.hdir-bak";
/// Holds what [`BACKUP`] held while the two are swapped; it stays only when
/// that could not be put back.
pub const SPARE: &str = ".env.hdir-swap";

/// What [`switch`] is to write, as [`look`] found it.
#[derive(Clone, PartialEq, Eq)]
pub struct Job {
    pub dir: PathBuf,
    /// The name of the profile's file, fit to be shown.
    pub name: String,
    /// The profile's content.
    pub bytes: Vec<u8>,
    /// What `.env` and the backup held; `None`: there was none.
    pub env: Option<ContentHash>,
    pub backup: Option<ContentHash>,
    /// The profile is the backup: the two change places.
    pub swaps: bool,
    pub warning: Option<String>,
}

/// Never the content.
impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("name", &self.name)
            .field("swaps", &self.swaps)
            .finish_non_exhaustive()
    }
}

/// The question to ask before [`switch`].
#[derive(Clone, PartialEq, Eq)]
pub struct Ask {
    /// The tab and its content, as the question is about them.
    pub profile: PathBuf,
    pub shown: ContentHash,
    pub message: Vec<String>,
    pub job: Job,
}

/// What [`switch`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switched {
    pub written: Written,
    /// The `.env` that was there is in [`BACKUP`] now.
    pub kept: bool,
    /// A [`SPARE`] that could not be removed.
    pub leftover: Option<PathBuf>,
}

/// So many names of one kind are listed.
const NAMES: usize = 8;

/// What changes for the variables when `new` takes the place of `old`: names
/// only.
pub fn summary(old: &[u8], new: &[u8]) -> Vec<String> {
    let doc = |bytes: &[u8]| {
        let doc = EnvDoc::parse(&String::from_utf8_lossy(bytes));
        let flawed = std::str::from_utf8(bytes).is_err()
            || env_compare::flaws(&doc) != env_compare::Flaws::default();
        (doc, flawed)
    };
    let ((old, old_flawed), (new, new_flawed)) = (doc(old), doc(new));
    let rows = env_compare::compare(&old, &new);
    let of = |kind| {
        let of = rows.iter().filter(|r| r.kind == kind);
        of.map(|r| sanitize(&r.name)).collect::<Vec<_>>()
    };
    let mut lines = Vec::new();
    for (names, what) in [
        (of(Kind::RightOnly), t("추가", "Added")),
        (of(Kind::LeftOnly), t("빠짐", "Gone")),
        (of(Kind::Differs), t("값이 바뀜", "Value changes")),
    ] {
        let count = names.len();
        if count == 0 {
            continue;
        }
        let mut list = names[..count.min(NAMES)].join(", ");
        if count > NAMES {
            let more = count - NAMES;
            list.push_str(&crate::tr!(", 외 {more}개", ", {more} more"));
        }
        lines.push(format!("{what} {count}: {list}"));
    }
    if old_flawed || new_flawed {
        // (what cannot be read cannot be called the same)
        lines.push(t("읽을 수 없는 줄 있음", "Some lines cannot be read").into());
    } else if lines.is_empty() {
        lines.push(
            t(
                "변수는 같고 글만 다름",
                "Same variables, only the text differs",
            )
            .into(),
        );
    }
    lines
}

/// What stands at the name of `.env` or of the backup, when it may be
/// replaced.
fn replaceable(disk: &dyn EnvDisk, dir: &Path, name: &str) -> Result<Option<Vec<u8>>, String> {
    match disk.look_at(&dir.join(name)) {
        Ok(At::Absent) => Ok(None),
        Ok(At::File(bytes)) => Ok(Some(bytes)),
        Ok(At::Link) => Err(crate::tr!(
            "{name}: 링크라 바꾸지 않음 (쓰면 링크가 가리키는 파일이 바뀜)",
            "{name} is a link: not replaced (a write would change what it points to)"
        )),
        Ok(At::Other) => Err(crate::tr!(
            "{name}: 폴더이거나 일반 파일이 아님",
            "{name} is a folder or no regular file"
        )),
        Err(e) => Err(format!("{name}: {e}")),
    }
}

/// Read both files anew and say what there is to ask. `shown` is what the
/// window shows of `profile`; `git` says what git thinks of a file.
pub fn look(
    disk: &dyn EnvDisk,
    dir: &Path,
    profile: &Path,
    shown: ContentHash,
    git: &dyn Fn(&Path) -> EnvGitStatus,
) -> Result<Ask, String> {
    let name = profile
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let safe = sanitize(&name);
    let bytes = disk
        .read_through(profile)
        .map_err(|e| format!("{safe}: {e}"))?;
    let Some(bytes) = bytes.filter(|b| ContentHash::of(b) == shown) else {
        return Err(crate::tr!(
            "{safe} 파일이 화면과 다름: r로 다시 읽기",
            "{safe} is not what is shown: press r to reload"
        ));
    };
    let env = replaceable(disk, dir, ".env")?;
    let backup = replaceable(disk, dir, BACKUP)?;
    if disk.same_file(profile, &dir.join(".env")) {
        return Err(crate::tr!(
            "{safe}: .env와 같은 파일임",
            "{safe} and .env are the same file"
        ));
    }
    if env.as_ref() == Some(&bytes) {
        return Err(t("이미 같은 내용", "The content is the same already").into());
    }
    let swaps = disk.same_file(profile, &dir.join(BACKUP));
    // the two were read one after the other
    if swaps && backup.as_ref() != Some(&bytes) {
        return Err(crate::tr!(
            "{safe} 파일이 방금 바뀜: r로 다시 읽기",
            "{safe} has just changed: press r to reload"
        ));
    }
    let mut message = vec![format!("{safe} → .env")];
    message.extend(summary(env.as_deref().unwrap_or_default(), &bytes));
    let mut warning = None;
    if env.is_some() {
        message.push(if swaps {
            t("지금 .env와 자리를 바꿈", "It swaps places with .env").into()
        } else {
            let mut line = crate::tr!("지금 .env는 {BACKUP}에 남김", ".env is kept as {BACKUP}");
            if backup.is_some() {
                line.push_str(t(
                    " (전에 남긴 것은 덮어씀)",
                    " (the one kept before is overwritten)",
                ));
            }
            line
        });
        warning = git_warning(&git(&dir.join(BACKUP)));
        message.extend(warning.clone());
    }
    // (only shown from here on: nothing in it that a terminal would obey)
    let name = safe;
    Ok(Ask {
        profile: profile.to_path_buf(),
        shown,
        message,
        job: Job {
            dir: dir.to_path_buf(),
            name,
            env: env.as_deref().map(ContentHash::of),
            backup: backup.as_deref().map(ContentHash::of),
            bytes,
            swaps,
            warning,
        },
    })
}

fn git_warning(status: &EnvGitStatus) -> Option<String> {
    Some(match status {
        EnvGitStatus::NotRepo | EnvGitStatus::Ignored => return None,
        EnvGitStatus::NotIgnored { .. } => crate::tr!(
            "주의: git이 {BACKUP}을 무시하지 않음 (바꾼 뒤 그 탭에서 I)",
            "Warning: git does not ignore {BACKUP} (after the switch, I on its tab)"
        ),
        EnvGitStatus::Tracked { .. } => crate::tr!(
            "주의: git이 {BACKUP}을 추적함: 비밀이 커밋될 수 있음",
            "Warning: git tracks {BACKUP}: a secret may be committed"
        ),
        EnvGitStatus::Untrusted | EnvGitStatus::Unknown => t(
            "git이 무시하는지 확인하지 못함",
            "Could not tell whether git ignores the backup",
        )
        .into(),
    })
}

/// Keep `.env`, then write the profile into it. No last copy of what `.env`
/// or the backup held is overwritten or removed, also when another program
/// writes meanwhile: each write looks right before its rename whether what it
/// takes away is still somewhere else. (Between that look and the rename there
/// is a gap, as with every save.)
///
/// Where they swap places, the backup's content is in a [`SPARE`] file while
/// `.env` is written: the backup holds the old `.env` by then.
pub fn switch(disk: &dyn EnvDisk, job: &Job) -> Result<Switched, WriteError> {
    let env_path = job.dir.join(".env");
    let backup_path = job.dir.join(BACKUP);
    let now = |name: &str, expected: Option<ContentHash>| match disk.look_at(&job.dir.join(name)) {
        Ok(At::Absent) if expected.is_none() => Ok(None),
        Ok(At::File(bytes)) if expected == Some(ContentHash::of(&bytes)) => Ok(Some(bytes)),
        Ok(_) => Err(WriteError::ChangedOnDisk),
        Err(e) => Err(WriteError::Io(format!("{name}: {e}"))),
    };
    let holds = |path: &Path, hash: ContentHash| matches!(disk.look_at(path), Ok(At::File(bytes)) if ContentHash::of(&bytes) == hash);
    let profile = ContentHash::of(&job.bytes);
    // whether it is still the spare that was made (when that cannot be told,
    // it counts as there)
    let there = |spare: &Path| match disk.look_at(spare) {
        Ok(At::File(bytes)) => ContentHash::of(&bytes) == profile,
        Ok(_) => false,
        Err(_) => true,
    };
    // the spare goes only when `at` holds what it holds; else it stays
    let release = |spare: Option<PathBuf>, at: &Path| {
        spare
            .filter(|spare| !(holds(at, profile) && (!there(spare) || disk.discard(spare).is_ok())))
    };
    // where the content of the backup is, when the backup has it no more
    let held_in = |spare: &Path| {
        if !there(spare) {
            return crate::tr!(
                " · {BACKUP}에 있던 내용은 남기지 못함",
                " · what {BACKUP} held could not be kept"
            );
        }
        let spare = sanitize(&spare.file_name().unwrap_or_default().to_string_lossy());
        crate::tr!(
            " · {BACKUP}에 있던 내용은 {spare}에 있음",
            " · what {BACKUP} held is in {spare}"
        )
    };
    let env = now(".env", job.env)?;
    now(BACKUP, job.backup)?;
    let old = env.as_deref().map(ContentHash::of);
    let mut spare = None;
    if let (Some(env), Some(old)) = (&env, old) {
        if job.swaps {
            let made = disk.set_aside(&job.dir, &job.bytes).map_err(|e| {
                WriteError::Io(crate::tr!(
                    "바꾸지 않음: {BACKUP}의 임시 사본을 만들지 못함: {e}",
                    "Not switched: no spare copy of {BACKUP} could be made: {e}"
                ))
            })?;
            spare = Some(made);
        }
        let still = || {
            let spared = spare.as_ref().is_none_or(|spare| holds(spare, profile));
            spared && holds(&env_path, old)
        };
        if let Err(why) = disk.keep_private(&backup_path, job.backup, env, &still) {
            let why = why.message();
            let mut said = crate::tr!(
                ".env를 바꾸지 않음: {BACKUP}에 남기지 못함: {why}",
                ".env was not switched: it could not be kept as {BACKUP}: {why}"
            );
            if let Some(spare) = release(spare, &backup_path) {
                said.push_str(&held_in(&spare));
            }
            return Err(WriteError::Io(said));
        }
    }
    // `.env` is taken away only while the backup holds what it holds
    let kept_too = || old.is_none_or(|old| holds(&backup_path, old));
    if let Err(why) = disk.put_in_place(&env_path, job.env, &job.bytes, &kept_too) {
        let why = why.message();
        let Some(old) = old else {
            return Err(WriteError::Io(crate::tr!(
                ".env를 만들지 못함: {why}",
                ".env could not be made: {why}"
            )));
        };
        let failed = crate::tr!(".env에 쓰지 못함: {why}", ".env was not written: {why}");
        let env_changed = crate::tr!("다른 것이 .env를 바꿈", "something else changed .env");
        let backup_changed = crate::tr!(
            "다른 것이 {BACKUP}을 바꿈",
            "something else changed {BACKUP}"
        );
        let env_as_was = t(".env는 그대로", ".env is as it was");
        // (two writes of others: not even the backup has it)
        let env_gone = t(
            "바꾸기 전 .env의 내용은 남기지 못함",
            "what .env held before could not be kept",
        );
        let Some(spare) = spare else {
            let rest = if holds(&backup_path, old) {
                crate::tr!(
                    "바꾸기 전 .env의 사본은 {BACKUP}에 있음",
                    "a copy of .env as it was is in {BACKUP}"
                )
            } else if holds(&env_path, old) {
                format!("{backup_changed} · {env_as_was}")
            } else {
                format!("{env_changed} · {backup_changed} · {env_gone}")
            };
            return Err(WriteError::Io(format!("{failed} · {rest}")));
        };
        // back only while `.env` still holds what the backup holds for it
        let still = || holds(&env_path, old);
        if still() {
            // (how it went is seen below)
            let _ = disk.keep_private(&backup_path, Some(old), &job.bytes, &still);
        }
        let mut said = vec![failed];
        if holds(&backup_path, profile) {
            said.push(crate::tr!(
                "{BACKUP}은 전대로",
                "{BACKUP} is as it was before"
            ));
            if !holds(&env_path, old) {
                said.push(env_changed);
            }
        } else {
            let as_was = holds(&env_path, old);
            said.push(if as_was {
                env_as_was.into()
            } else {
                env_changed
            });
            if holds(&backup_path, old) {
                said.push(crate::tr!(
                    "{BACKUP}에는 바꾸기 전 .env가 있음",
                    "{BACKUP} holds .env as it was"
                ));
            } else {
                said.push(backup_changed);
                if !as_was {
                    said.push(env_gone.into());
                }
            }
        }
        let mut said = said.join(" · ");
        if let Some(spare) = release(Some(spare), &backup_path) {
            said.push_str(&held_in(&spare));
        }
        return Err(WriteError::Io(said));
    }
    // (should `.env` be another one already, the spare is the last copy)
    let leftover = release(spare, &env_path).filter(|spare| there(spare));
    let kept = env.is_some();
    Ok(Switched {
        written: Written {
            hash: profile,
            created: !kept || job.backup.is_none(),
        },
        kept,
        leftover,
    })
}

#[cfg(test)]
#[path = "env_profile_tests.rs"]
mod tests;
