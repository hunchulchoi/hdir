//! Pure `.env` <-> `.env.example` key diffing, sync planning, and appending to
//! `.gitignore` (`HDIR-440`).
//!
//! No IO lives here. Secret values and raw `.env` comments are NEVER copied
//! into `.env.example` (only key names with empty `KEY=` placeholders via
//! [`EnvDoc::add_names`]).

use std::path::{Path, PathBuf};

use crate::envfile::{EnvDoc, LineKind, missing_keys};

/// Key comparison between a secret `.env` file and its `.env.example` template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncDiff {
    /// Active keys in `.env.example` missing (neither active nor commented)
    /// from the secret `.env`, as `(item_idx_in_example, key_name)`.
    pub missing: Vec<(usize, String)>,
    /// Active keys in the secret `.env` missing (neither active nor commented)
    /// from `.env.example`, as `(item_idx_in_secret, key_name)`.
    pub extra: Vec<(usize, String)>,
    /// Whether the template file currently exists in the folder.
    pub example_exists: bool,
}

impl SyncDiff {
    pub fn in_sync(&self) -> bool {
        self.example_exists && self.missing.is_empty() && self.extra.is_empty()
    }
}

fn key_name(doc: &EnvDoc, idx: usize) -> Option<String> {
    match doc.items.get(idx) {
        Some(LineKind::Entry { key, .. }) => Some(key.clone()),
        _ => None,
    }
}

fn is_single_line_closed(doc: &EnvDoc, idx: usize) -> bool {
    matches!(
        doc.items.get(idx),
        Some(LineKind::Entry {
            raw_lines,
            unclosed: false,
            ..
        }) if raw_lines.len() == 1
    )
}

/// Compare keys between `secret` and optional `example` using
/// [`crate::envfile::missing_keys`] (so commented-out keys in the target are
/// respected and not duplicated).
pub fn diff(secret: &EnvDoc, example: Option<&EnvDoc>) -> SyncDiff {
    let empty = EnvDoc::parse("");
    let ex_doc = example.unwrap_or(&empty);
    let missing = if example.is_some() {
        missing_keys(secret, ex_doc)
            .into_iter()
            .filter_map(|i| key_name(ex_doc, i).map(|k| (i, k)))
            .collect()
    } else {
        Vec::new()
    };
    let extra = missing_keys(ex_doc, secret)
        .into_iter()
        .filter_map(|i| key_name(secret, i).map(|k| (i, k)))
        .collect();
    SyncDiff {
        missing,
        extra,
        example_exists: example.is_some(),
    }
}

/// Direction of a `.env` <-> `.env.example` sync write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncDirection {
    /// Copy missing single-line template entries from `.env.example` into the
    /// active secret `.env` via [`EnvDoc::add_from`].
    MissingToEnv,
    /// Append extra keys from the secret `.env` into `.env.example` as empty
    /// `KEY=` lines via [`EnvDoc::add_names`] (never copies values/comments).
    ExtraToExample { create: bool },
}

/// Planned sync write ready for user confirmation (contains no secret values).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPlan {
    pub direction: SyncDirection,
    pub target_path: PathBuf,
    pub target_name: String,
    /// Indices in the source document to copy/extract.
    pub source_indices: Vec<usize>,
    /// Key names corresponding to `source_indices`.
    pub keys: Vec<String>,
    /// Missing entries skipped because they span multiple lines or are unclosed.
    pub skipped: usize,
}

/// Choose the sync plan for the currently open tab (`current_is_secret`).
/// Returns `Ok(None)` when the two files are already in sync (or both empty),
/// or `Err` when missing entries exist only as uncopyable multiline/unclosed
/// blocks.
pub fn plan_sync(
    current_is_secret: bool,
    secret_path: &Path,
    example_path: &Path,
    secret_doc: &EnvDoc,
    example_doc: Option<&EnvDoc>,
) -> Result<Option<SyncPlan>, &'static str> {
    let d = diff(secret_doc, example_doc);
    let secret_name = secret_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".env".into());
    let example_name = example_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".env.example".into());

    let make_missing = || -> Result<Option<SyncPlan>, &'static str> {
        let Some(ex) = example_doc else {
            return Ok(None);
        };
        if d.missing.is_empty() {
            return Ok(None);
        }
        let mut indices = Vec::new();
        let mut keys = Vec::new();
        let mut skipped = 0usize;
        for &(i, ref k) in &d.missing {
            if is_single_line_closed(ex, i) {
                indices.push(i);
                keys.push(k.clone());
            } else {
                skipped += 1;
            }
        }
        if indices.is_empty() {
            return Err("multiline_only");
        }
        Ok(Some(SyncPlan {
            direction: SyncDirection::MissingToEnv,
            target_path: secret_path.to_path_buf(),
            target_name: secret_name.clone(),
            source_indices: indices,
            keys,
            skipped,
        }))
    };

    let make_extra = || -> Option<SyncPlan> {
        if d.extra.is_empty() {
            return None;
        }
        let (source_indices, keys): (Vec<_>, Vec<_>) = d.extra.iter().cloned().unzip();
        Some(SyncPlan {
            direction: SyncDirection::ExtraToExample {
                create: !d.example_exists,
            },
            target_path: example_path.to_path_buf(),
            target_name: example_name.clone(),
            source_indices,
            keys,
            skipped: 0,
        })
    };

    if current_is_secret {
        match make_missing() {
            Ok(Some(plan)) => Ok(Some(plan)),
            Ok(None) => Ok(make_extra()),
            // none of the missing can be copied: the other way still can
            Err(why) => {
                let skipped = d.missing.len();
                let other = make_extra().map(|plan| SyncPlan { skipped, ..plan });
                other.map(Some).ok_or(why)
            }
        }
    } else {
        if let Some(plan) = make_extra() {
            return Ok(Some(plan));
        }
        make_missing()
    }
}

/// Apply `plan` to build updated file bytes (and how many entries it adds), preserving untouched lines, BOM,
/// and per-line endings. Refuses if the target file ends with an unclosed quote.
pub fn build_sync_bytes(
    plan: &SyncPlan,
    secret_doc: &EnvDoc,
    example_doc: Option<&EnvDoc>,
) -> Result<(Vec<u8>, usize), String> {
    match plan.direction {
        SyncDirection::MissingToEnv => {
            let ex = example_doc.ok_or_else(|| "missing template".to_string())?;
            let mut next = secret_doc.clone();
            let added = next.add_from(ex, &plan.source_indices)?;
            Ok((next.serialize().into_bytes(), added))
        }
        SyncDirection::ExtraToExample { .. } => {
            let mut next = example_doc.cloned().unwrap_or_else(|| EnvDoc::parse(""));
            let added = next.add_names(secret_doc, &plan.source_indices)?;
            Ok((next.serialize().into_bytes(), added))
        }
    }
}

/// A line of `.gitignore` as git reads it: without the spaces at its end,
/// but with an escaped one (behind an odd number of backslashes).
fn as_git_reads(line: &str) -> &str {
    let body = line.trim_end_matches(' ');
    let backslashes = body.len() - body.trim_end_matches('\\').len();
    let kept = usize::from(backslashes % 2 == 1 && body.len() < line.len());
    &line[..body.len() + kept]
}

/// Append `pattern` to `.gitignore` bytes, preserving existing EOL style.
/// Returns `None` if `pattern` (or an equivalent leading-slash form at repo
/// root) is already present as a line.
pub fn append_gitignore_bytes(existing: Option<&[u8]>, pattern: &str) -> Option<Vec<u8>> {
    let raw = existing.unwrap_or(&[]);
    let text = String::from_utf8_lossy(raw);
    let alt = pattern
        .strip_prefix('/')
        .map(str::to_string)
        .unwrap_or_else(|| format!("/{pattern}"));
    for line in text.strip_prefix('\u{feff}').unwrap_or(&text).lines() {
        let trimmed = as_git_reads(line);
        if trimmed == pattern || trimmed == alt {
            return None;
        }
    }
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = raw.to_vec();
    if out.ends_with(b"\r") {
        // git ends no line at a lone one
        out.push(b'\n');
    } else if !out.is_empty() && !out.ends_with(b"\n") {
        out.extend_from_slice(eol.as_bytes());
    }
    out.extend_from_slice(pattern.as_bytes());
    out.extend_from_slice(eol.as_bytes());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_and_sync_plan_never_copy_secret_values_or_comments() {
        let secret = EnvDoc::parse(
            "# db: postgres://admin:hunter2@prod/db\nAPI_KEY=super_secret_123\nexport EXTRA_KEY=secret_456 # secret comment\n# DISABLED_KEY=old\n",
        );
        let example = EnvDoc::parse(
            "# Template\nAPI_KEY=example_val\nDISABLED_KEY=skip_me\nMISSING_KEY=placeholder # example note\n",
        );

        let d = diff(&secret, Some(&example));
        assert_eq!(d.missing.len(), 1);
        assert_eq!(d.missing[0].1, "MISSING_KEY");
        assert_eq!(d.extra.len(), 1);
        assert_eq!(d.extra[0].1, "EXTRA_KEY");
        assert!(d.example_exists);

        // From secret tab with missing keys -> copies MISSING_KEY line from .env.example into .env
        let plan1 = plan_sync(
            true,
            Path::new("/app/.env"),
            Path::new("/app/.env.example"),
            &secret,
            Some(&example),
        )
        .unwrap()
        .unwrap();
        assert_eq!(plan1.direction, SyncDirection::MissingToEnv);
        assert_eq!(plan1.keys, vec!["MISSING_KEY"]);
        let bytes1 =
            String::from_utf8(build_sync_bytes(&plan1, &secret, Some(&example)).unwrap().0)
                .unwrap();
        assert!(bytes1.ends_with("# DISABLED_KEY=old\nMISSING_KEY=placeholder # example note\n"));

        // Generating new .env.example from secret .env copies ONLY key names (no values, no comments!)
        let plan2 = plan_sync(
            true,
            Path::new("/app/.env"),
            Path::new("/app/.env.example"),
            &secret,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            plan2.direction,
            SyncDirection::ExtraToExample { create: true }
        );
        let bytes2 = String::from_utf8(build_sync_bytes(&plan2, &secret, None).unwrap().0).unwrap();
        assert_eq!(bytes2, "API_KEY=\nexport EXTRA_KEY=\n");
        assert!(!bytes2.contains("hunter2"));
        assert!(!bytes2.contains("super_secret_123"));
        assert!(!bytes2.contains("secret_456"));
        assert!(!bytes2.contains("secret comment"));
    }

    #[test]
    fn appending_a_rule_is_idempotent_and_preserves_eol() {
        let created = append_gitignore_bytes(None, ".env").unwrap();
        assert_eq!(created, b".env\n");

        // Already present (exact or with leading `/`) -> None
        assert!(append_gitignore_bytes(Some(b".env\n"), ".env").is_none());
        assert!(append_gitignore_bytes(Some(b"/.env\n"), ".env").is_none());
        assert!(append_gitignore_bytes(Some(b"\xef\xbb\xbf.env  \n"), "/.env").is_none());
        // (git reads another name in these)
        assert!(append_gitignore_bytes(Some(b"  .env\n"), "/.env").is_some());
        assert!(append_gitignore_bytes(Some(b"/x\\ \n"), "/x").is_some());

        // Appends after missing trailing newline and preserves CRLF
        let crlf = append_gitignore_bytes(Some(b"target/\r\n*.log"), ".env.local").unwrap();
        assert_eq!(crlf, b"target/\r\n*.log\r\n.env.local\r\n");
    }

    fn planned(secret: &str, example: &str) -> Result<Option<SyncPlan>, &'static str> {
        plan_sync(
            true,
            Path::new("/app/.env"),
            Path::new("/app/.env.example"),
            &EnvDoc::parse(secret),
            Some(&EnvDoc::parse(example)),
        )
    }

    #[test]
    fn the_count_is_of_what_was_really_added() {
        let example = EnvDoc::parse("A=1\nB=\"two\nlines\"\n");
        let secret = EnvDoc::parse("");
        let mut plan = planned("", "A=1\n").unwrap().unwrap();
        // one more than can be copied
        plan.source_indices = vec![0, 1];
        plan.keys = vec!["A".into(), "B".into()];
        let (_, added) = build_sync_bytes(&plan, &secret, Some(&example)).unwrap();
        assert_eq!(added, 1);
    }

    #[test]
    fn missing_entries_that_cannot_be_copied_do_not_hide_the_other_direction() {
        let example = "B=\"two\nlines\"\n";
        let plan = planned("OWN=1\n", example).unwrap().unwrap();
        assert_eq!(
            plan.direction,
            SyncDirection::ExtraToExample { create: false }
        );
        assert_eq!((plan.keys, plan.skipped), (vec!["OWN".to_string()], 1));
        // with nothing the other way the reason is told
        assert_eq!(planned("", example), Err("multiline_only"));
    }

    #[test]
    fn a_rule_gets_a_line_of_its_own_after_a_lone_carriage_return() {
        let add = |old: &[u8]| append_gitignore_bytes(Some(old), "/.env").unwrap();
        assert_eq!(add(b"a\r"), b"a\r\n/.env\n");
        assert_eq!(add(b"a\r\nb\r"), b"a\r\nb\r\n/.env\r\n");
    }

    #[test]
    fn a_space_after_two_backslashes_is_one_git_drops() {
        let there = |line: &[u8]| append_gitignore_bytes(Some(line), r"/x\\").is_none();
        // the pair is one backslash of the name, so the spaces are dropped
        assert!(there(b"/x\\\\ \n"));
        assert!(there(b"/x\\\\  \n"));
        // three: the first space behind them belongs to the name
        assert!(!there(b"/x\\\\\\ \n"));
        assert!(append_gitignore_bytes(Some(b"/x\\\\\\  \n"), r"/x\\\ ").is_none());
    }
}
