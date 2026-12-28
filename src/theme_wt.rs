//! Windows Terminal color scheme JSON/JSONC parser and `hdir` [`Theme`] mapper.
//!
//! Supports the exact JSON format exported by `https://windowsterminalthemes.dev`
//! and Windows Terminal `settings.json` (including UTF-8 BOM, `//` and `/* */`
//! comments, and trailing commas):
//! - a single scheme object (`{ "name": "Dracula", "background": ..., ... }`),
//! - an array of scheme objects (`themes.json`),
//! - or a Windows Terminal `settings.json` object containing `"schemes": [...]`.

use ratatui::style::Color;
use serde_json::Value;

use crate::compare_view::{contrast, rgb_of};
use crate::theme::{ExtGroup, Theme};

/// Maximum size of a user `.json` theme file (2 MiB).
pub const MAX_JSON_BYTES: u64 = 2 * 1024 * 1024;

/// Parsed Windows Terminal color scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WtScheme {
    pub name: String,
    pub background: Color,
    pub foreground: Color,
    pub cursor_color: Option<Color>,
    pub selection_background: Option<Color>,
    pub black: Option<Color>,
    pub red: Option<Color>,
    pub green: Option<Color>,
    pub yellow: Option<Color>,
    pub blue: Option<Color>,
    pub purple: Option<Color>,
    pub cyan: Option<Color>,
    pub white: Option<Color>,
    pub bright_black: Option<Color>,
    pub bright_red: Option<Color>,
    pub bright_green: Option<Color>,
    pub bright_yellow: Option<Color>,
    pub bright_blue: Option<Color>,
    pub bright_purple: Option<Color>,
    pub bright_cyan: Option<Color>,
    pub bright_white: Option<Color>,
}

/// Strip a leading UTF-8 BOM, `//` and `/* */` JSONC comments, and trailing
/// commas before `}` or `]`, while preserving string literals (including URLs
/// containing `//` and escaped quotes).
pub fn strip_jsonc(src: &str) -> String {
    let s = src.strip_prefix('\u{FEFF}').unwrap_or(src);
    let mut no_comments = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut in_str = false;
    let mut escaped = false;

    while let Some(c) = chars.next() {
        if in_str {
            no_comments.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        if c == '"' {
            in_str = true;
            no_comments.push(c);
            continue;
        }
        if c == '/' {
            if chars.peek() == Some(&'/') {
                chars.next();
                for nc in chars.by_ref() {
                    if nc == '\n' {
                        no_comments.push('\n');
                        break;
                    }
                }
                continue;
            }
            if chars.peek() == Some(&'*') {
                chars.next();
                let mut prev = '\0';
                for nc in chars.by_ref() {
                    if nc == '\n' {
                        no_comments.push('\n');
                    }
                    if prev == '*' && nc == '/' {
                        break;
                    }
                    prev = nc;
                }
                continue;
            }
        }
        no_comments.push(c);
    }

    // Second pass: remove trailing commas before `}` or `]` outside strings.
    let mut out = String::with_capacity(no_comments.len());
    let mut chars = no_comments.chars().peekable();
    in_str = false;
    escaped = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            continue;
        }
        if c == ',' {
            let mut look = chars.clone();
            let mut next_sig = None;
            for lc in look.by_ref() {
                if !lc.is_whitespace() {
                    next_sig = Some(lc);
                    break;
                }
            }
            if matches!(next_sig, Some('}' | ']')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// Parse `#RGB`, `#RRGGBB`, or `#RRGGBBAA` (alpha ignored) into [`Color::Rgb`].
pub fn parse_hex_color(s: &str) -> Result<Color, String> {
    let t = s.trim();
    let Some(h) = t.strip_prefix('#') else {
        return Err("expected #hex color".into());
    };
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid hex color".into());
    }
    let v = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n], 16).unwrap_or(0);
    match h.len() {
        6 | 8 => Ok(Color::Rgb(v(0, 2), v(2, 2), v(4, 2))),
        3 => Ok(Color::Rgb(v(0, 1) * 17, v(1, 1) * 17, v(2, 1) * 17)),
        _ => Err("invalid hex color".into()),
    }
}

fn clean_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn opt_color(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    warnings: &mut Vec<String>,
) -> Option<Color> {
    let val = obj.get(key)?;
    let Some(s) = val.as_str() else {
        warnings.push(format!("{key}: expected string"));
        return None;
    };
    match parse_hex_color(s) {
        Ok(c) => Some(c),
        Err(e) => {
            warnings.push(format!("{key}: {e}"));
            None
        }
    }
}

fn parse_one_scheme(
    obj: &serde_json::Map<String, Value>,
    default_name: &str,
) -> Result<(WtScheme, Vec<String>), String> {
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(clean_name)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let fallback = clean_name(default_name);
            if fallback.is_empty() {
                "imported".into()
            } else {
                fallback
            }
        });

    let background = obj
        .get("background")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("scheme {name:?}: missing \"background\""))
        .and_then(|s| {
            parse_hex_color(s).map_err(|e| format!("scheme {name:?}: background: {e}"))
        })?;
    let foreground = obj
        .get("foreground")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("scheme {name:?}: missing \"foreground\""))
        .and_then(|s| {
            parse_hex_color(s).map_err(|e| format!("scheme {name:?}: foreground: {e}"))
        })?;

    let mut warnings = Vec::new();
    let scheme = WtScheme {
        name,
        background,
        foreground,
        cursor_color: opt_color(obj, "cursorColor", &mut warnings),
        selection_background: opt_color(obj, "selectionBackground", &mut warnings),
        black: opt_color(obj, "black", &mut warnings),
        red: opt_color(obj, "red", &mut warnings),
        green: opt_color(obj, "green", &mut warnings),
        yellow: opt_color(obj, "yellow", &mut warnings),
        blue: opt_color(obj, "blue", &mut warnings),
        purple: opt_color(obj, "purple", &mut warnings),
        cyan: opt_color(obj, "cyan", &mut warnings),
        white: opt_color(obj, "white", &mut warnings),
        bright_black: opt_color(obj, "brightBlack", &mut warnings),
        bright_red: opt_color(obj, "brightRed", &mut warnings),
        bright_green: opt_color(obj, "brightGreen", &mut warnings),
        bright_yellow: opt_color(obj, "brightYellow", &mut warnings),
        bright_blue: opt_color(obj, "brightBlue", &mut warnings),
        bright_purple: opt_color(obj, "brightPurple", &mut warnings),
        bright_cyan: opt_color(obj, "brightCyan", &mut warnings),
        bright_white: opt_color(obj, "brightWhite", &mut warnings),
    };
    Ok((scheme, warnings))
}

/// Load one or more Windows Terminal themes from JSON or JSONC text.
///
/// Accepts:
/// 1. A single scheme object (`{ "name": ..., "background": ..., "foreground": ... }`),
/// 2. A JSON array of scheme objects (`themes.json`),
/// 3. A Windows Terminal `settings.json` object with `"schemes": [...]` (with
///    optional UTF-8 BOM, `//`/`/* */` comments, and trailing commas).
pub fn load_json_themes(src: &str, default_name: &str) -> (Vec<Theme>, Vec<String>) {
    let mut warnings = Vec::new();
    let cleaned = strip_jsonc(src);
    let root: Value = match serde_json::from_str(&cleaned) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!("theme {default_name}: invalid JSON: {e}"));
            return (Vec::new(), warnings);
        }
    };

    let items: Vec<&Value> = match &root {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(map) => {
            if let Some(Value::Array(schemes)) = map.get("schemes") {
                schemes.iter().collect()
            } else {
                vec![&root]
            }
        }
        _ => {
            warnings.push(format!(
                "theme {default_name}: expected a JSON object or array"
            ));
            return (Vec::new(), warnings);
        }
    };

    if items.is_empty() {
        warnings.push(format!("theme {default_name}: no color schemes found"));
        return (Vec::new(), warnings);
    }

    let mut themes = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            warnings.push(format!(
                "theme {default_name}[{idx}]: expected a scheme object"
            ));
            continue;
        };
        let fallback_name = if items.len() == 1 {
            default_name.to_string()
        } else {
            format!("{default_name}-{}", idx + 1)
        };
        match parse_one_scheme(obj, &fallback_name) {
            Ok((scheme, mut ws)) => {
                for w in ws.drain(..) {
                    warnings.push(format!("theme {}: {w}", scheme.name));
                }
                themes.push(scheme_to_theme(&scheme));
            }
            Err(e) => warnings.push(e),
        }
    }
    (themes, warnings)
}

/// Blend `pct_a`% of `a` with `(100 - pct_a)`% of `b`.
fn mix(a: Color, b: Color, pct_a: u32) -> Color {
    let (Some(ar), Some(br)) = (rgb_of(a), rgb_of(b)) else {
        return a;
    };
    let p = pct_a.min(100);
    let q = 100 - p;
    let ch = |x: u8, y: u8| ((u32::from(x) * p + u32::from(y) * q) / 100) as u8;
    Color::Rgb(ch(ar.0, br.0), ch(ar.1, br.1), ch(ar.2, br.2))
}

fn is_dark(bg: Color) -> bool {
    let black = Color::Rgb(0, 0, 0);
    let white = Color::Rgb(255, 255, 255);
    contrast(white, bg).unwrap_or(21.0) >= contrast(black, bg).unwrap_or(1.0)
}

/// Pick the candidate with highest WCAG contrast ratio against `bg`, falling
/// back to pure black/white if none reaches 4.5.
fn best_fg(bg: Color, candidates: &[Color]) -> Color {
    let mut best = candidates
        .first()
        .copied()
        .unwrap_or(Color::Rgb(255, 255, 255));
    let mut best_c = contrast(best, bg).unwrap_or(0.0);
    for &c in candidates.iter().skip(1) {
        let r = contrast(c, bg).unwrap_or(0.0);
        if r > best_c {
            best = c;
            best_c = r;
        }
    }
    if best_c >= 4.5 {
        return best;
    }
    for &extreme in &[Color::Rgb(255, 255, 255), Color::Rgb(0, 0, 0)] {
        let r = contrast(extreme, bg).unwrap_or(0.0);
        if r > best_c {
            best = extreme;
            best_c = r;
        }
    }
    best
}

/// Return `preferred` if its contrast against `bg` is at least `min_ratio`,
/// otherwise try `alt`, otherwise `fallback`.
fn readable(
    bg: Color,
    preferred: Option<Color>,
    alt: Option<Color>,
    min_ratio: f64,
    fallback: Color,
) -> Color {
    for cand in [preferred, alt].into_iter().flatten() {
        if contrast(cand, bg).is_some_and(|r| r >= min_ratio) {
            return cand;
        }
    }
    fallback
}

/// Convert a Windows Terminal [`WtScheme`] into a readable [`Theme`], handling
/// both dark and light color schemes cleanly.
pub fn scheme_to_theme(s: &WtScheme) -> Theme {
    let bg = s.background;
    let fg = s.foreground;
    let dark = is_dark(bg);

    // Subtle elevated surface for status bar, dialogs, and F-key labels.
    let surface = if dark {
        mix(bg, fg, 88)
    } else {
        mix(bg, fg, 92)
    };
    let preview_bg = if dark {
        mix(bg, Color::Rgb(0, 0, 0), 82)
    } else {
        mix(bg, fg, 96)
    };

    let border = readable(bg, s.bright_black, s.black, 2.2, mix(fg, bg, 45));
    let hidden = readable(bg, s.bright_black, s.black, 2.5, mix(fg, bg, 50));

    let accent_blue = readable(bg, s.bright_blue, s.blue, 3.0, fg);
    let exec = readable(bg, s.bright_green, s.green, 3.0, fg);
    let symlink = readable(bg, s.bright_cyan, s.cyan, 3.0, fg);
    let yellow = readable(bg, s.bright_yellow, s.yellow, 3.0, fg);
    let assoc_file = readable(bg, s.yellow, s.bright_yellow, 3.0, yellow);
    let favorite = readable(bg, s.bright_purple, s.purple, 3.0, yellow);
    let archive = readable(bg, s.purple, s.bright_purple, 3.0, favorite);
    let error = readable(bg, s.bright_red, s.red, 3.0, fg);

    let cursor_bg = s
        .selection_background
        .filter(|&c| contrast(c, bg).is_some_and(|r| r >= 1.25))
        .unwrap_or_else(|| mix(accent_blue, bg, 32));
    let cursor_fg = best_fg(
        cursor_bg,
        &[
            fg,
            s.bright_white.unwrap_or(fg),
            bg,
            s.black.unwrap_or(Color::Rgb(0, 0, 0)),
        ],
    );

    let surface_fg = best_fg(
        surface,
        &[
            fg,
            s.bright_white.unwrap_or(fg),
            s.black.unwrap_or(Color::Rgb(0, 0, 0)),
        ],
    );

    let fkey_num_bg = accent_blue;
    let fkey_num_fg = best_fg(
        fkey_num_bg,
        &[
            bg,
            s.black.unwrap_or(Color::Rgb(0, 0, 0)),
            s.bright_white.unwrap_or(Color::Rgb(255, 255, 255)),
            fg,
        ],
    );

    let danger_bg = s
        .red
        .or(s.bright_red)
        .unwrap_or(Color::Rgb(0xCC, 0x24, 0x1D));
    let danger_fg = best_fg(
        danger_bg,
        &[
            bg,
            s.bright_white.unwrap_or(Color::Rgb(255, 255, 255)),
            s.black.unwrap_or(Color::Rgb(0, 0, 0)),
            fg,
        ],
    );

    let ext_colors = vec![
        ExtGroup {
            name: "exec".into(),
            exts: vec!["sh".into(), "command".into()],
            color: exec,
        },
        ExtGroup {
            name: "archive".into(),
            exts: vec![
                "zip".into(),
                "tar".into(),
                "gz".into(),
                "tgz".into(),
                "bz2".into(),
                "xz".into(),
                "7z".into(),
                "egg".into(),
                "rar".into(),
            ],
            color: archive,
        },
        ExtGroup {
            name: "doc".into(),
            exts: vec![
                "md".into(),
                "txt".into(),
                "rs".into(),
                "toml".into(),
                "json".into(),
                "yaml".into(),
                "yml".into(),
                "js".into(),
                "ts".into(),
                "py".into(),
                "go".into(),
                "java".into(),
                "c".into(),
                "h".into(),
            ],
            color: symlink,
        },
    ];

    Theme {
        name: s.name.clone(),
        bg,
        fg,
        border,
        border_active: accent_blue,
        title: fg,
        dir: accent_blue,
        file: fg,
        exec,
        symlink,
        hidden,
        assoc_file,
        favorite,
        selected: yellow,
        cursor_bg,
        cursor_fg,
        status_bg: surface,
        status_fg: surface_fg,
        fkey_num_fg,
        fkey_num_bg,
        fkey_label_fg: surface_fg,
        fkey_label_bg: surface,
        dialog_bg: surface,
        dialog_fg: surface_fg,
        danger_bg,
        danger_fg,
        preview_bg,
        error,
        dir_bold: false,
        ext_colors,
    }
}

fn is_windows_reserved(stem: &str) -> bool {
    matches!(
        stem,
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

/// Convert a theme name into a safe lowercase filename stem (no path
/// separators, no `..`, no Windows reserved device names, ASCII alphanumeric + `-`).
pub fn slug_for_filename(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed: String = out.trim_matches('-').chars().take(60).collect();
    if trimmed.is_empty() {
        "imported-theme".into()
    } else if is_windows_reserved(&trimmed) {
        format!("{trimmed}-theme")
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_SINGLE: &str = r##"{
        "name": "Sample Dark",
        "background": "#1E1E2E",
        "foreground": "#CDD6F4",
        "selectionBackground": "#45475A",
        "black": "#45475A",
        "red": "#F38BA8",
        "green": "#A6E3A1",
        "yellow": "#F9E2AF",
        "blue": "#89B4FA",
        "purple": "#F5C2E7",
        "cyan": "#94E2D5",
        "white": "#BAC2DE",
        "brightBlack": "#585B70",
        "brightRed": "#F38BA8",
        "brightGreen": "#A6E3A1",
        "brightYellow": "#F9E2AF",
        "brightBlue": "#89B4FA",
        "brightPurple": "#F5C2E7",
        "brightCyan": "#94E2D5",
        "brightWhite": "#A6ADC8"
    }"##;

    #[test]
    fn parses_single_array_and_windows_terminal_settings_jsonc_with_bom() {
        let (t1, w1) = load_json_themes(SAMPLE_SINGLE, "fallback");
        assert!(w1.is_empty(), "{w1:?}");
        assert_eq!(t1.len(), 1);
        assert_eq!(t1[0].name, "Sample Dark");
        assert_eq!(t1[0].bg, Color::Rgb(0x1E, 0x1E, 0x2E));
        assert_eq!(t1[0].fg, Color::Rgb(0xCD, 0xD6, 0xF4));
        assert_eq!(t1[0].cursor_bg, Color::Rgb(0x45, 0x47, 0x5A));

        let arr = format!("[{SAMPLE_SINGLE}]");
        let (t2, w2) = load_json_themes(&arr, "bundle");
        assert!(w2.is_empty(), "{w2:?}");
        assert_eq!(t2, t1);

        // Realistic Windows Terminal settings.json with BOM, URL `//`, comments, trailing commas
        let settings = format!(
            "\u{FEFF}{{
                // Windows Terminal settings comment
                \"$schema\": \"https://aka.ms/terminal-profiles-schema\",
                /* block comment with \"quotes\" and // */
                \"schemes\": [
                    {SAMPLE_SINGLE},
                ],
            }}"
        );
        let (t3, w3) = load_json_themes(&settings, "settings");
        assert!(w3.is_empty(), "{w3:?}");
        assert_eq!(t3, t1);
    }

    #[test]
    fn supports_short_and_alpha_hex_and_guarantees_contrast_on_light_schemes() {
        let light = r##"{
            "name": "Paper\u001b[31m Light\n",
            "background": "#FFF",
            "foreground": "#24292FFF",
            "blue": "#0969DA",
            "red": "#CF222E",
            "green": "#1A7F37",
            "yellow": "#9A6700",
            "brightBlack": "#EEEEEE"
        }"##;
        let (themes, warnings) = load_json_themes(light, "paper");
        assert!(warnings.is_empty(), "{warnings:?}");
        let t = &themes[0];
        assert!(!t.name.chars().any(char::is_control), "{:?}", t.name);
        assert_eq!(t.bg, Color::Rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(t.fg, Color::Rgb(0x24, 0x29, 0x2F));
        assert!(contrast(t.border, t.bg).unwrap() >= 2.2);
        assert!(contrast(t.cursor_fg, t.cursor_bg).unwrap() >= 4.5);
        assert!(contrast(t.fkey_num_fg, t.fkey_num_bg).unwrap() >= 4.5);
        assert!(contrast(t.danger_fg, t.danger_bg).unwrap() >= 4.5);
    }

    #[test]
    fn rejects_invalid_or_incomplete_json_cleanly() {
        let (t, w) = load_json_themes("{not json", "bad");
        assert!(t.is_empty() && !w.is_empty());

        let (t, w) = load_json_themes(r#"{"name": "Only Name"}"#, "empty");
        assert!(t.is_empty() && !w.is_empty());
    }

    #[test]
    fn slug_for_filename_strips_unsafe_and_windows_reserved_names() {
        assert_eq!(slug_for_filename("Night Owl"), "night-owl");
        assert_eq!(slug_for_filename("../../etc/passwd"), "etc-passwd");
        assert_eq!(slug_for_filename("   "), "imported-theme");
        assert_eq!(slug_for_filename("CON"), "con-theme");
        assert_eq!(slug_for_filename("nul"), "nul-theme");
        assert_eq!(slug_for_filename("COM1"), "com1-theme");
        assert_eq!(slug_for_filename("lpt9"), "lpt9-theme");
    }
}
