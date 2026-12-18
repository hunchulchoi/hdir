//! Deciding whether `icons = "auto"` turns icons on: only when the terminal
//! font is known to be a Nerd Font. Today that is Windows Terminal, whose
//! `settings.json` names the profile's font face. Everything else is "off".
//!
//! All decisions are pure functions; the env and file access are injected into
//! [`resolve`] and wired up by [`system_resolve`].

use std::path::{Path, PathBuf};

use crate::icons::IconMode;

/// Settings files over this size are not read: `auto` stays off.
pub const MAX_SETTINGS_BYTES: usize = 1 << 20;

/// WT's font when no profile sets one; not a Nerd Font.
pub const WT_DEFAULT_FACE: &str = "Cascadia Mono";

/// `text` without `//` and `/* */` comments, a BOM and trailing commas, so a
/// JSONC file parses as JSON. Strings (with escapes) are left untouched.
pub fn strip_jsonc(text: &str) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = String::with_capacity(text.len());
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' => {
                out.push(c);
                while let Some(d) = it.next() {
                    out.push(d);
                    match d {
                        '\\' => out.extend(it.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '/' if it.peek() == Some(&'/') => while it.next_if(|&d| d != '\n').is_some() {},
            '/' if it.peek() == Some(&'*') => {
                it.next();
                let mut prev = ' ';
                for d in it.by_ref() {
                    if prev == '*' && d == '/' {
                        break;
                    }
                    prev = d;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    drop_trailing_commas(&out)
}

/// `json` (comment-free) without a `,` that only whitespace separates from a
/// closing `}` or `]`.
fn drop_trailing_commas(json: &str) -> String {
    let chars: Vec<char> = json.chars().collect();
    let mut out = String::with_capacity(json.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '"' => {
                out.push('"');
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    match chars[i - 1] {
                        '\\' if i < chars.len() => {
                            out.push(chars[i]);
                            i += 1;
                        }
                        '"' => break,
                        _ => {}
                    }
                }
            }
            ',' => {
                let next = chars[i + 1..].iter().find(|c| !c.is_whitespace());
                if !matches!(next, Some('}' | ']')) {
                    out.push(',');
                }
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// The `font.face` or legacy `fontFace` of a profile-like JSON object.
fn face_of(obj: &serde_json::Value) -> Option<&str> {
    obj.get("font")
        .and_then(|f| f.get("face"))
        .or_else(|| obj.get("fontFace"))
        .and_then(|f| f.as_str())
}

/// The font families WT uses for profile `profile_id` (a GUID, braces as written
/// in the file, case-insensitive) in `settings_text`. `None` when the text does
/// not parse. A face list like `"A, B"` gives every family, trimmed: WT falls
/// back to the later ones for glyphs the first lacks.
pub fn wt_font_faces(settings_text: &str, profile_id: Option<&str>) -> Option<Vec<String>> {
    let root: serde_json::Value = serde_json::from_str(&strip_jsonc(settings_text)).ok()?;
    let profiles = root.get("profiles");
    // current layout: profiles { defaults, list }; old: profiles is the list
    // and `defaults` sits at the top level
    let (defaults, list) = match profiles {
        Some(p) if p.is_object() => (p.get("defaults"), p.get("list")),
        other => (root.get("defaults"), other),
    };
    let profile = profile_id.and_then(|id| {
        list?.as_array()?.iter().find(|p| {
            p.get("guid")
                .and_then(|g| g.as_str())
                .is_some_and(|g| g.eq_ignore_ascii_case(id))
        })
    });
    let face = profile
        .and_then(face_of)
        .or_else(|| defaults.and_then(face_of))
        .unwrap_or(WT_DEFAULT_FACE);
    Some(face.split(',').map(|f| f.trim().to_string()).collect())
}

/// Whether `face` names a Nerd Font (patched fonts say so in the family name).
pub fn is_nerd_font(face: &str) -> bool {
    let f = face.trim().to_lowercase();
    f.contains("nerd font")
        || [" nf", " nfm", " nfp"].iter().any(|s| f.ends_with(s))
        || f.contains(" nf ")
}

/// Whether the file lists show icons for `mode`. `env` reads an environment
/// variable, `read` a small text file (`None` when missing or unreadable).
/// `Auto` is on only inside Windows Terminal with a Nerd Font profile.
pub fn resolve(
    mode: IconMode,
    env: &dyn Fn(&str) -> Option<String>,
    read: &dyn Fn(&Path) -> Option<String>,
) -> bool {
    match mode {
        IconMode::Nerd => true,
        IconMode::None => false,
        IconMode::Auto => {
            let set = |k: &str| env(k).filter(|v| !v.is_empty());
            let (Some(_), Some(local)) = (set("WT_SESSION"), set("LOCALAPPDATA")) else {
                return false;
            };
            let profile = set("WT_PROFILE_ID");
            wt_settings_paths(Path::new(&local))
                .iter()
                .find_map(|p| read(p))
                .filter(|text| text.len() <= MAX_SETTINGS_BYTES)
                .and_then(|text| wt_font_faces(&text, profile.as_deref()))
                .is_some_and(|faces| faces.iter().any(|f| is_nerd_font(f)))
        }
    }
}

/// [`resolve`] against the real environment and file system. A file is read
/// only up to one byte past the limit, so a huge one costs no more than that.
pub fn system_resolve(mode: IconMode) -> bool {
    use std::io::Read;
    resolve(mode, &|k| std::env::var(k).ok(), &|p| {
        let mut text = String::new();
        std::fs::File::open(p)
            .ok()?
            .take(MAX_SETTINGS_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .ok()?;
        Some(text)
    })
}

/// Where WT keeps `settings.json`, packaged stable first.
pub fn wt_settings_paths(local_app_data: &Path) -> Vec<PathBuf> {
    let pkg = |name: &str| {
        local_app_data
            .join("Packages")
            .join(name)
            .join("LocalState")
            .join("settings.json")
    };
    vec![
        pkg("Microsoft.WindowsTerminal_8wekyb3d8bbwe"),
        pkg("Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe"),
        local_app_data
            .join("Microsoft")
            .join("Windows Terminal")
            .join("settings.json"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn parse(s: &str) -> serde_json::Value {
        serde_json::from_str(&strip_jsonc(s)).unwrap()
    }

    #[test]
    fn strips_comments_and_trailing_commas() {
        let v = parse(
            "\u{feff}{\n // line\n \"a\": 1, /* block\n comment */ \"b\": [1, 2,],\n \"c\": {\"x\": 1,},\n}",
        );
        assert_eq!(v["a"], 1);
        assert_eq!(v["b"], serde_json::json!([1, 2]));
        assert_eq!(v["c"]["x"], 1);
    }

    #[test]
    fn strings_keep_comment_markers_commas_and_escaped_quotes() {
        let v = parse(
            r#"{
  "url": "https://example.com/a//b", // trailing
  "blk": "a /* not a comment */ b",
  "q": "say \"hi\" // still text",
  "bs": "ends with backslash \\",  // real comment
  "comma": "a,]",
  "list": ["x,", "y",],
}"#,
        );
        assert_eq!(v["url"], "https://example.com/a//b");
        assert_eq!(v["blk"], "a /* not a comment */ b");
        assert_eq!(v["q"], "say \"hi\" // still text");
        assert_eq!(v["bs"], "ends with backslash \\");
        assert_eq!(v["comma"], "a,]");
        assert_eq!(v["list"], serde_json::json!(["x,", "y"]));
    }

    #[test]
    fn strip_keeps_plain_json_and_line_structure() {
        assert_eq!(strip_jsonc("{\"a\": 1}"), "{\"a\": 1}");
        // a comment between a comma and the closing bracket
        let v = parse("[1, // c\n]");
        assert_eq!(v, serde_json::json!([1]));
    }

    const GUID: &str = "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}";

    /// The families joined with `|` (one family: just its name).
    fn face(text: &str, id: Option<&str>) -> Option<String> {
        wt_font_faces(text, id).map(|f| f.join("|"))
    }

    #[test]
    fn profile_font_face_wins() {
        let t = format!(
            r#"{{ "profiles": {{ "defaults": {{ "font": {{ "face": "Def" }} }},
              "list": [ {{ "guid": "{GUID}", "font": {{ "face": "Prof Nerd Font" }} }} ] }} }}"#
        );
        assert_eq!(face(&t, Some(GUID)).as_deref(), Some("Prof Nerd Font"));
        // case-insensitive guid
        assert_eq!(
            face(&t, Some(&GUID.to_uppercase())).as_deref(),
            Some("Prof Nerd Font")
        );
    }

    #[test]
    fn legacy_font_face_keys_and_defaults() {
        let legacy = format!(
            r#"{{ "profiles": {{ "defaults": {{ "fontFace": "DefLegacy" }},
              "list": [ {{ "guid": "{GUID}", "fontFace": "ProfLegacy" }} ] }} }}"#
        );
        assert_eq!(face(&legacy, Some(GUID)).as_deref(), Some("ProfLegacy"));
        assert_eq!(face(&legacy, None).as_deref(), Some("DefLegacy"));
        let defaults = r#"{ "profiles": { "defaults": { "font": { "face": "D2Koding Nerd Font Mono" } }, "list": [] } }"#;
        assert_eq!(
            face(defaults, Some(GUID)).as_deref(),
            Some("D2Koding Nerd Font Mono"),
            "a profile that is not listed uses the defaults"
        );
        // a listed profile without its own font uses the defaults too
        let t = format!(
            r#"{{ "profiles": {{ "defaults": {{ "font": {{ "face": "Dflt" }} }}, "list": [ {{ "guid": "{GUID}" }} ] }} }}"#
        );
        assert_eq!(face(&t, Some(GUID)).as_deref(), Some("Dflt"));
        // old layout: profiles is the list, defaults at the top level
        let old = format!(
            r#"{{ "defaults": {{ "fontFace": "OldDef" }}, "profiles": [ {{ "guid": "{GUID}" }} ] }}"#
        );
        assert_eq!(face(&old, Some(GUID)).as_deref(), Some("OldDef"));
    }

    #[test]
    fn built_in_default_and_unparsable_text() {
        assert_eq!(
            face(r#"{ "profiles": { "list": [] } }"#, None).as_deref(),
            Some(WT_DEFAULT_FACE)
        );
        assert_eq!(face("{}", Some(GUID)).as_deref(), Some(WT_DEFAULT_FACE));
        assert_eq!(face("not json", None), None);
        assert_eq!(face("", None), None);
    }

    #[test]
    fn jsonc_settings_and_font_fallback_lists() {
        let t = r#"{
  // WT settings
  "$schema": "https://aka.ms/terminal-profiles-schema",
  "profiles": {
    "defaults": { "font": { "face": " Cascadia Code NF , Segoe UI Emoji ", }, },
    "list": [],
  },
}"#;
        assert_eq!(
            face(t, None).as_deref(),
            Some("Cascadia Code NF|Segoe UI Emoji")
        );
    }

    #[test]
    fn a_symbols_font_in_the_fallback_list_counts() {
        let t = wt_text("Cascadia Code, Symbols Nerd Font Mono");
        let faces = wt_font_faces(&t, None).unwrap();
        assert_eq!(faces, ["Cascadia Code", "Symbols Nerd Font Mono"]);
        let env = env_of(&[("WT_SESSION", "x"), ("LOCALAPPDATA", "L")]);
        assert!(resolve(IconMode::Auto, &env, &|_: &Path| Some(t.clone())));
        let plain = wt_text("Cascadia Code, Segoe UI Emoji");
        assert!(!resolve(IconMode::Auto, &env, &|_: &Path| Some(
            plain.clone()
        )));
    }

    #[test]
    fn an_oversized_settings_file_means_off() {
        let env = env_of(&[("WT_SESSION", "x"), ("LOCALAPPDATA", "L")]);
        let mut big = wt_text("X Nerd Font");
        big.push_str(&" ".repeat(MAX_SETTINGS_BYTES));
        assert!(!resolve(IconMode::Auto, &env, &|_: &Path| Some(
            big.clone()
        )));
        // right at the limit still reads
        let mut ok = wt_text("X Nerd Font");
        ok.push_str(&" ".repeat(MAX_SETTINGS_BYTES - ok.len()));
        assert_eq!(ok.len(), MAX_SETTINGS_BYTES);
        assert!(resolve(IconMode::Auto, &env, &|_: &Path| Some(ok.clone())));
    }

    #[test]
    fn nerd_font_names() {
        for n in [
            "D2KodingLigature Nerd Font Mono",
            "CaskaydiaCove NF",
            "JetBrainsMono Nerd Font",
            "CaskaydiaCove NFM",
            "Hack NFP",
            "FiraCode NF Mono",
            "Hack nerd font propo",
        ] {
            assert!(is_nerd_font(n), "{n}");
        }
        for n in [
            "Cascadia Mono",
            "D2Coding",
            "Consolas",
            "",
            "Inf Sans",
            "NFL Gothic",
        ] {
            assert!(!is_nerd_font(n), "{n}");
        }
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    fn wt_text(face: &str) -> String {
        format!(r#"{{ "profiles": {{ "defaults": {{ "font": {{ "face": "{face}" }} }} }} }}"#)
    }

    #[test]
    fn the_settings_paths_are_tried_stable_preview_then_unpackaged() {
        let p = wt_settings_paths(Path::new("L"));
        assert_eq!(p.len(), 3);
        assert!(p[0].ends_with("Microsoft.WindowsTerminal_8wekyb3d8bbwe/LocalState/settings.json"));
        assert!(
            p[1].ends_with(
                "Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe/LocalState/settings.json"
            )
        );
        assert!(p[2].ends_with("Microsoft/Windows Terminal/settings.json"));
        assert!(p.iter().all(|x| x.starts_with("L")));
    }

    #[test]
    fn resolve_modes() {
        let wt = env_of(&[
            ("WT_SESSION", "x"),
            ("LOCALAPPDATA", "L"),
            ("WT_PROFILE_ID", "{g}"),
        ]);
        let nerd_file = |_: &Path| Some(wt_text("D2KodingLigature Nerd Font Mono"));
        let plain_file = |_: &Path| Some(wt_text("Cascadia Mono"));
        let no_file = |_: &Path| None;
        assert!(resolve(IconMode::Auto, &wt, &nerd_file));
        assert!(!resolve(IconMode::Auto, &wt, &plain_file));
        assert!(!resolve(IconMode::Auto, &wt, &no_file));
        assert!(!resolve(IconMode::Auto, &wt, &|_: &Path| Some(
            "garbage".into()
        )));
        // not Windows Terminal: off, and the file is not even read
        let none = env_of(&[("LOCALAPPDATA", "L")]);
        let boom = |_: &Path| -> Option<String> { panic!("must not read") };
        assert!(!resolve(IconMode::Auto, &none, &boom));
        assert!(!resolve(IconMode::Auto, &env_of(&[]), &boom));
        // WT without LOCALAPPDATA: off
        assert!(!resolve(
            IconMode::Auto,
            &env_of(&[("WT_SESSION", "x")]),
            &nerd_file
        ));
        // forced
        assert!(resolve(IconMode::Nerd, &none, &boom));
        assert!(!resolve(IconMode::None, &wt, &nerd_file));
    }

    #[test]
    fn resolve_uses_the_first_settings_file_that_exists() {
        let wt = env_of(&[("WT_SESSION", "x"), ("LOCALAPPDATA", "L")]);
        let read = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            if s.contains("WindowsTerminalPreview") {
                Some(wt_text("Preview Nerd Font"))
            } else if s.contains("Windows Terminal/") {
                Some(wt_text("Cascadia Mono"))
            } else {
                None
            }
        };
        assert!(resolve(IconMode::Auto, &wt, &read));
    }

    #[test]
    fn resolve_picks_the_profile_from_wt_profile_id() {
        let text = format!(
            r#"{{ "profiles": {{ "defaults": {{ "font": {{ "face": "Plain" }} }},
               "list": [ {{ "guid": "{GUID}", "font": {{ "face": "X Nerd Font" }} }} ] }} }}"#
        );
        let read = |_: &Path| Some(text.clone());
        let on = env_of(&[
            ("WT_SESSION", "x"),
            ("LOCALAPPDATA", "L"),
            ("WT_PROFILE_ID", GUID),
        ]);
        let off = env_of(&[
            ("WT_SESSION", "x"),
            ("LOCALAPPDATA", "L"),
            ("WT_PROFILE_ID", "{other}"),
        ]);
        assert!(resolve(IconMode::Auto, &on, &read));
        assert!(!resolve(IconMode::Auto, &off, &read));
    }
}
