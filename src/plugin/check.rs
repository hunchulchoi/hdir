//! `hdir plugin check <folder>`: what hdir reads of a plugin, for the person
//! who makes one. Nothing is started and nothing is allowed.

use std::path::Path;

use super::fields::Field;
use super::manifest::{Action, Show};
use super::{find, run, trust};
use crate::i18n::t;
use crate::search_view::escaped;

/// What is to be printed, and whether the plugin can be used.
pub struct Report {
    pub text: String,
    pub ok: bool,
}

pub fn check(dir: &Path) -> Report {
    // `.` has a name too
    let dir = crate::platform::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let name = dir.file_name().unwrap_or_default();
    let plugin = find::load(&dir, name);
    let mut lines = vec![crate::tr!(
        "플러그인: {}",
        "Plugin: {}",
        escaped(&dir.to_string_lossy())
    )];
    lines.extend(plugin.warnings.iter().map(|w| warning(w)));
    let read = plugin
        .manifest
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|m| {
            let files = trust::folder_files(&dir, m, cfg!(windows))?;
            trust::check_safety(&dir, &files)?;
            Ok((m, files))
        });
    let ok = read.is_ok();
    match read {
        Err(why) => lines.push(crate::tr!("오류: {why}", "Error: {why}")),
        Ok((manifest, files)) => {
            lines.extend(
                trust::outside_files(&dir, manifest)
                    .into_iter()
                    .map(|file| {
                        warning(&crate::tr!(
                            "폴더 밖의 파일이라 바뀌어도 알지 못함: {file}",
                            "outside the folder, so a change of it is not noticed: {file}"
                        ))
                    }),
            );
            lines.push(crate::tr!("제목: {}", "Title: {}", manifest.title));
            let places = match manifest.places {
                true => t("있음", "yes"),
                false => t("없음", "no"),
            };
            lines.push(crate::tr!("곳(places): {places}", "Places: {places}"));
            lines.push(t("지문에 들어가는 파일:", "Files of the fingerprint:").into());
            lines.push("  plugin.toml".into());
            let shown = files.iter().map(|f| escaped(&f.to_string_lossy()));
            lines.extend(shown.map(|f| format!("  {f}")));
            lines.push(t("명령:", "Commands:").into());
            let commands = run::commands(manifest);
            lines.extend(commands.iter().take(1).map(|c| format!("  {c}")));
            for (command, action) in commands.iter().skip(1).zip(&manifest.actions) {
                lines.push(format!("  {command}"));
                lines.push(format!("    {}", how(action)));
                lines.extend(
                    action
                        .fields
                        .iter()
                        .map(|f| format!("    {}", asked_for(f))),
                );
            }
        }
    }
    let mut text = lines.join("\n");
    text.push('\n');
    Report { text, ok }
}

fn warning(why: &str) -> String {
    crate::tr!("경고: {why}", "Warning: {why}")
}

/// A field of the form before the action.
fn asked_for(field: &Field) -> String {
    let what = match (field.choices.is_empty(), field.many_lines()) {
        (false, _) => escaped(&field.choices.join(", ")),
        (true, true) => t("여러 줄", "several lines").into(),
        (true, false) => t("한 줄", "one line").into(),
    };
    let must = if field.required {
        t(" · 필수", " · required")
    } else {
        ""
    };
    let (label, name) = (escaped(&field.label), field.variable());
    crate::tr!(
        "입력 칸: {label} · {name} · {what}{must}",
        "Field: {label} · {name} · {what}{must}"
    )
}

/// Key, how it is shown and whether it is asked about.
fn how(action: &Action) -> String {
    let none = t("없음", "none").to_string();
    let key = action.key.map_or(none, |c| escaped(&c.to_string()));
    let show = match action.show {
        Show::View => "view",
        Show::Quiet => "quiet",
        Show::Screen => "screen",
    };
    let asks = match action.asks() {
        true => t("물음", "asks first"),
        false => t("묻지 않음", "does not ask"),
    };
    crate::tr!("키 {key} · {show} · {asks}", "key {key} · {show} · {asks}")
}

#[cfg(test)]
mod tests;
