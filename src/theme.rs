//! Theme slots, color parsing, base inheritance, built-in and user themes.

use ratatui::style::Color;
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct ExtGroup {
    pub name: String,
    pub exts: Vec<String>,
    pub color: Color,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub name: String,
    pub bg: Color,
    pub fg: Color,
    pub border: Color,
    pub border_active: Color,
    pub title: Color,
    pub dir: Color,
    pub file: Color,
    pub exec: Color,
    pub symlink: Color,
    pub hidden: Color,
    pub assoc_file: Color,
    /// A folder that is in the favorites (name and ★).
    pub favorite: Color,
    pub selected: Color,
    pub cursor_bg: Color,
    pub cursor_fg: Color,
    pub status_bg: Color,
    pub status_fg: Color,
    pub fkey_num_fg: Color,
    pub fkey_num_bg: Color,
    pub fkey_label_fg: Color,
    pub fkey_label_bg: Color,
    pub dialog_bg: Color,
    pub dialog_fg: Color,
    pub danger_bg: Color,
    pub danger_fg: Color,
    pub preview_bg: Color,
    pub error: Color,
    pub dir_bold: bool,
    pub ext_colors: Vec<ExtGroup>,
}

impl Theme {
    /// All slots set to `Reset`; only used as the starting point for `mdir`,
    /// which has no base and must define everything itself.
    fn blank(name: &str) -> Theme {
        let c = Color::Reset;
        Theme {
            name: name.to_string(),
            bg: c,
            fg: c,
            border: c,
            border_active: c,
            title: c,
            dir: c,
            file: c,
            exec: c,
            symlink: c,
            hidden: c,
            assoc_file: c,
            favorite: c,
            selected: c,
            cursor_bg: c,
            cursor_fg: c,
            status_bg: c,
            status_fg: c,
            fkey_num_fg: c,
            fkey_num_bg: c,
            fkey_label_fg: c,
            fkey_label_bg: c,
            dialog_bg: c,
            dialog_fg: c,
            danger_bg: c,
            danger_fg: c,
            preview_bg: c,
            error: c,
            dir_bold: false,
            ext_colors: Vec::new(),
        }
    }

    fn slot_mut(&mut self, slot: &str) -> Option<&mut Color> {
        Some(match slot {
            "bg" => &mut self.bg,
            "fg" => &mut self.fg,
            "border" => &mut self.border,
            "border_active" => &mut self.border_active,
            "title" => &mut self.title,
            "dir" => &mut self.dir,
            "file" => &mut self.file,
            "exec" => &mut self.exec,
            "symlink" => &mut self.symlink,
            "hidden" => &mut self.hidden,
            "assoc_file" => &mut self.assoc_file,
            "favorite" => &mut self.favorite,
            "selected" => &mut self.selected,
            "cursor_bg" => &mut self.cursor_bg,
            "cursor_fg" => &mut self.cursor_fg,
            "status_bg" => &mut self.status_bg,
            "status_fg" => &mut self.status_fg,
            "fkey_num_fg" => &mut self.fkey_num_fg,
            "fkey_num_bg" => &mut self.fkey_num_bg,
            "fkey_label_fg" => &mut self.fkey_label_fg,
            "fkey_label_bg" => &mut self.fkey_label_bg,
            "dialog_bg" => &mut self.dialog_bg,
            "dialog_fg" => &mut self.dialog_fg,
            "danger_bg" => &mut self.danger_bg,
            "danger_fg" => &mut self.danger_fg,
            "preview_bg" => &mut self.preview_bg,
            "error" => &mut self.error,
            _ => return None,
        })
    }

    /// The colour of text that is written in `fg` on `bg` and stands for
    /// something that does not work now: less than the text around it, still
    /// readable.
    pub fn faded(&self, fg: Color, bg: Color) -> Color {
        use crate::compare_view::{contrast, rgb_of};
        const READABLE: f64 = 2.2;
        let named = |c| !matches!(c, Color::Rgb(..) | Color::Indexed(_));
        let (Some(f), Some(b)) = (rgb_of(fg), rgb_of(bg)) else {
            return Color::DarkGray;
        };
        if named(fg) || named(bg) {
            // the terminal's own 16 colours: nothing between them to mix
            let gray = |c: &Color| contrast(*c, bg).is_some_and(|c| c >= 1.5) && *c != fg;
            let known = [Color::DarkGray, Color::Gray, self.hidden];
            return known.into_iter().find(gray).unwrap_or(fg);
        }
        // where the text itself hardly stands out (white on the bar's cyan)
        // there is no room below it: a shade of the background on its other
        // side, as DOS drew what could not be chosen
        let weak = contrast(fg, bg).is_some_and(|c| c < 4.0);
        let lighter = contrast(fg, Color::Rgb(0, 0, 0)) > contrast(bg, Color::Rgb(0, 0, 0));
        let to = match (weak, lighter) {
            (false, _) => f,
            (true, true) => (0, 0, 0),
            (true, false) => (255, 255, 255),
        };
        let mix = |share: u32| {
            let one = |f: u8, b: u8| {
                let sum = u32::from(f) * share + u32::from(b) * (100 - share);
                u8::try_from(sum / 100).unwrap_or(u8::MAX)
            };
            let c = Color::Rgb(one(to.0, b.0), one(to.1, b.1), one(to.2, b.2));
            match (fg, bg) {
                (Color::Rgb(..), Color::Rgb(..)) => c,
                _ => to_256(c),
            }
        };
        let picked = (30..95)
            .step_by(5)
            .map(mix)
            .find(|c| contrast(*c, bg).is_some_and(|c| c >= READABLE));
        // On a 256-color palette, a saturated tint (e.g. Tokyo Night) can jump
        // over the readable-but-faded band (> 3.2) onto a bright cube cell, or
        // land close to the text itself (a key of `dark` or `light` on the
        // Classic bar): a gray then.
        if let Some(c @ Color::Indexed(_)) = picked
            && (contrast(c, bg).is_some_and(|r| r > 3.2)
                || contrast(c, fg).is_some_and(|r| r < 1.8))
            && let Some(gray) = (232u8..=255).map(Color::Indexed).find(|&g| {
                contrast(g, bg).is_some_and(|r| (READABLE..=3.2).contains(&r))
                    && contrast(g, fg).is_some_and(|r| r >= 1.8)
            })
        {
            return gray;
        }
        picked.unwrap_or(fg)
    }

    /// Key-hint foreground on `surface` (e.g. `fkey_label_bg`, `bg`, or `border`
    /// in Classic mode). Modern dark/light themes set `fkey_num_fg` to contrast
    /// with the bright `fkey_num_bg` badge (often matching `bg`), which makes
    /// keys unreadable on `fkey_label_bg` or `bg`. Keeps `fkey_num_fg` when it
    /// already contrasts with `surface` (e.g. DOS `mdir` yellow-on-cyan);
    /// otherwise picks the best readable accent/foreground from the theme.
    pub fn key_fg_on(&self, surface: Color) -> Color {
        use crate::compare_view::contrast;
        const READABLE: f64 = 2.5;
        if contrast(self.fkey_num_fg, surface).is_none_or(|r| r >= READABLE) {
            return self.fkey_num_fg;
        }
        let candidates = [
            self.fkey_num_bg,
            self.border_active,
            self.selected,
            self.fkey_label_fg,
            self.fg,
            self.bg,
        ];
        for min in [4.5, 3.0] {
            if let Some(c) = candidates
                .into_iter()
                .find(|&c| contrast(c, surface).is_some_and(|r| r >= min))
            {
                return c;
            }
        }
        candidates
            .into_iter()
            .chain(std::iter::once(self.fkey_num_fg))
            .max_by(|&a, &b| {
                let ca = contrast(a, surface).unwrap_or(0.0);
                let cb = contrast(b, surface).unwrap_or(0.0);
                ca.total_cmp(&cb)
            })
            .unwrap_or(self.fkey_num_fg)
    }

    /// Copy with every RGB color approximated by the nearest xterm-256 index
    /// (for terminals without truecolor).
    pub fn to_256(&self) -> Theme {
        let mut t = self.clone();
        t.bg = to_256(t.bg);
        t.fg = to_256(t.fg);
        t.border = to_256(t.border);
        t.border_active = to_256(t.border_active);
        t.title = to_256(t.title);
        t.dir = to_256(t.dir);
        t.file = to_256(t.file);
        t.exec = to_256(t.exec);
        t.symlink = to_256(t.symlink);
        t.hidden = to_256(t.hidden);
        t.assoc_file = to_256(t.assoc_file);
        t.favorite = to_256(t.favorite);
        t.selected = to_256(t.selected);
        t.cursor_bg = to_256(t.cursor_bg);
        t.cursor_fg = to_256(t.cursor_fg);
        t.status_bg = to_256(t.status_bg);
        t.status_fg = to_256(t.status_fg);
        t.fkey_num_fg = to_256(t.fkey_num_fg);
        t.fkey_num_bg = to_256(t.fkey_num_bg);
        t.fkey_label_fg = to_256(t.fkey_label_fg);
        t.fkey_label_bg = to_256(t.fkey_label_bg);
        t.dialog_bg = to_256(t.dialog_bg);
        t.dialog_fg = to_256(t.dialog_fg);
        t.danger_bg = to_256(t.danger_bg);
        t.danger_fg = to_256(t.danger_fg);
        t.preview_bg = to_256(t.preview_bg);
        t.error = to_256(t.error);
        for g in &mut t.ext_colors {
            g.color = to_256(g.color);
        }
        t
    }

    /// Color for a file name's last extension (case-insensitive); `.tar.gz` -> "gz".
    /// Dotfiles without a further extension (`.zip`) and trailing dots have none.
    pub fn color_for_ext(&self, name: &str) -> Option<Color> {
        self.group_for_ext(name).map(|g| g.color)
    }

    /// The first extension group listing `name`'s extension.
    pub fn group_for_ext(&self, name: &str) -> Option<&ExtGroup> {
        let (stem, ext) = name.rsplit_once('.')?;
        if stem.is_empty() || ext.is_empty() {
            return None;
        }
        let ext = ext.to_lowercase();
        self.ext_colors.iter().find(|g| g.exts.contains(&ext))
    }
}

/// Parse a color: name, `#RRGGBB`, `#RGB`, or 256-color index `0..=255`.
pub fn parse_color(s: &str) -> Result<Color, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err("empty color".into());
    }
    if let Some(h) = t.strip_prefix('#') {
        if !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("invalid hex color {s:?}"));
        }
        let v = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n], 16).unwrap_or(0);
        return match h.len() {
            6 => Ok(Color::Rgb(v(0, 2), v(2, 2), v(4, 2))),
            3 => Ok(Color::Rgb(v(0, 1) * 17, v(1, 1) * 17, v(2, 1) * 17)),
            _ => Err(format!("invalid hex color {s:?}")),
        };
    }
    if t.bytes().all(|b| b.is_ascii_digit()) {
        return t
            .parse::<u8>()
            .map(Color::Indexed)
            .map_err(|_| format!("color index out of range {s:?}"));
    }
    let key: String = t
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .collect::<String>()
        .to_lowercase();
    Ok(match key.as_str() {
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" | "grey" => Color::Gray,
        "darkgray" | "darkgrey" => Color::DarkGray,
        "lightred" => Color::LightRed,
        "lightgreen" => Color::LightGreen,
        "lightyellow" => Color::LightYellow,
        "lightblue" => Color::LightBlue,
        "lightmagenta" => Color::LightMagenta,
        "lightcyan" => Color::LightCyan,
        "white" => Color::White,
        "reset" => Color::Reset,
        _ => return Err(format!("unknown color {s:?}")),
    })
}

fn mdir_fallback(resolve_base: &impl Fn(&str) -> Option<Theme>) -> Theme {
    resolve_base("mdir")
        .or_else(|| builtin("mdir"))
        .unwrap_or_else(|| Theme::blank("mdir"))
}

/// Parse a theme from TOML. Never fails: problems become warnings and the
/// affected values are inherited from the base theme.
pub fn from_toml(src: &str, resolve_base: impl Fn(&str) -> Option<Theme>) -> (Theme, Vec<String>) {
    from_toml_named(src, "custom", resolve_base)
}

fn from_toml_named(
    src: &str,
    default_name: &str,
    resolve_base: impl Fn(&str) -> Option<Theme>,
) -> (Theme, Vec<String>) {
    let mut warnings = Vec::new();
    let table: toml::Table = match src.parse() {
        Ok(t) => t,
        Err(e) => {
            warnings.push(format!("theme {default_name}: invalid TOML: {e}"));
            let mut t = mdir_fallback(&resolve_base);
            t.name = default_name.to_string();
            return (t, warnings);
        }
    };
    let name = table
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(default_name)
        .to_string();

    let mut theme = match table.get("base").and_then(|v| v.as_str()) {
        Some(base) => resolve_base(base).unwrap_or_else(|| {
            warnings.push(format!("theme {name}: unknown base {base:?}, using mdir"));
            mdir_fallback(&resolve_base)
        }),
        // `mdir` is the root of the hierarchy and defines every slot itself.
        None if name == "mdir" => Theme::blank("mdir"),
        None => mdir_fallback(&resolve_base),
    };
    theme.name = name.clone();

    for key in table.keys() {
        match key.as_str() {
            "name" | "base" | "colors" | "ext_colors" => {}
            other => warnings.push(format!("theme {name}: unknown key {other:?}")),
        }
    }

    if let Some(colors) = table.get("colors") {
        match colors.as_table() {
            Some(colors) => {
                for (slot, val) in colors {
                    if slot == "dir_bold" {
                        match val.as_bool() {
                            Some(b) => theme.dir_bold = b,
                            None => warnings
                                .push(format!("theme {name}: dir_bold must be true or false")),
                        }
                        continue;
                    }
                    let Some(target) = theme.slot_mut(slot) else {
                        warnings.push(format!("theme {name}: unknown slot {slot:?}"));
                        continue;
                    };
                    match val.as_str().map(parse_color) {
                        Some(Ok(c)) => *target = c,
                        Some(Err(e)) => warnings.push(format!("theme {name}: slot {slot}: {e}")),
                        None => {
                            warnings.push(format!("theme {name}: slot {slot}: expected a string"))
                        }
                    }
                }
            }
            None => warnings.push(format!("theme {name}: [colors] must be a table")),
        }
    }

    if let Some(groups) = table.get("ext_colors") {
        match groups.as_table() {
            Some(groups) => {
                for (gname, g) in groups {
                    match parse_group(gname, g) {
                        Ok(group) => {
                            match theme.ext_colors.iter_mut().find(|x| x.name == group.name) {
                                Some(slot) => *slot = group,
                                None => theme.ext_colors.push(group),
                            }
                        }
                        Err(e) => warnings.push(format!("theme {name}: ext_colors.{gname}: {e}")),
                    }
                }
            }
            None => warnings.push(format!("theme {name}: [ext_colors] must be a table")),
        }
    }
    (theme, warnings)
}

fn parse_group(name: &str, v: &toml::Value) -> Result<ExtGroup, String> {
    let exts = v
        .get("exts")
        .and_then(|e| e.as_array())
        .ok_or("missing exts array")?
        .iter()
        .map(|e| {
            e.as_str()
                .map(|s| s.trim_start_matches('.').to_lowercase())
                .ok_or_else(|| "exts must be strings".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let color = v
        .get("color")
        .and_then(|c| c.as_str())
        .ok_or("missing color")?;
    Ok(ExtGroup {
        name: name.to_string(),
        exts,
        color: parse_color(color)?,
    })
}

const BUILTINS: [(&str, &str); 6] = [
    ("mdir", include_str!("../themes/mdir.toml")),
    ("mdir-blue", include_str!("../themes/mdir-blue.toml")),
    ("mdir-red", include_str!("../themes/mdir-red.toml")),
    ("mdir-green", include_str!("../themes/mdir-green.toml")),
    ("dark", include_str!("../themes/dark.toml")),
    ("light", include_str!("../themes/light.toml")),
];

const BUILTINS_WT: [(&str, &str); 5] = [
    ("dracula", include_str!("../themes/dracula.json")),
    ("night-owl", include_str!("../themes/night-owl.json")),
    ("nord", include_str!("../themes/nord.json")),
    ("tokyo-night", include_str!("../themes/tokyo-night.json")),
    ("gruvbox-dark", include_str!("../themes/gruvbox-dark.json")),
];

pub fn builtin_names() -> &'static [&'static str] {
    &[
        "mdir",
        "mdir-red",
        "mdir-green",
        "mdir-blue",
        "dark",
        "light",
        "dracula",
        "night-owl",
        "nord",
        "tokyo-night",
        "gruvbox-dark",
    ]
}

pub fn builtin(name: &str) -> Option<Theme> {
    if let Some((_, src)) = BUILTINS.iter().find(|(n, _)| *n == name) {
        // Built-in bases only point at other built-ins and form no cycles.
        return Some(from_toml_named(src, name, builtin).0);
    }
    let (_, src) = BUILTINS_WT.iter().find(|(n, _)| *n == name)?;
    crate::theme_wt::load_json_themes(src, name)
        .0
        .into_iter()
        .next()
}

/// Load `*.toml` and Windows Terminal `*.json` themes from `dir`. A missing
/// directory is not an error. A TOML theme's `base` may be another user theme
/// or a built-in (a user theme may extend the built-in of the same name).
pub fn load_user_themes(dir: &Path) -> (Vec<Theme>, Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (Vec::new(), Vec::new());
    };
    let files = rd
        .flatten()
        .filter_map(|entry| {
            let p = entry.path();
            let text = match p.extension().and_then(|x| x.to_str()) {
                Some("toml") => std::fs::read_to_string(&p).map_err(|e| e.to_string()),
                Some("json") => read_regular_utf8(&p, crate::theme_wt::MAX_JSON_BYTES),
                _ => return None,
            };
            Some((p, text))
        })
        .collect();
    themes_of_files(files)
}

/// So many user themes may be based on one another, one after the other.
const MAX_BASES: usize = 8;

/// The themes of the files in a folder `themes` of another computer: their
/// names, and what is in them.
pub fn themes_of(files: Vec<(String, Result<String, String>)>) -> (Vec<Theme>, Vec<String>) {
    let files = files.into_iter().map(|(name, text)| (name.into(), text));
    themes_of_files(files.collect())
}

fn themes_of_files(
    mut files: Vec<(std::path::PathBuf, Result<String, String>)>,
) -> (Vec<Theme>, Vec<String>) {
    let mut warnings = Vec::new();
    files.sort_by(|(a, _), (b, _)| a.cmp(b));
    let (json, toml): (Vec<_>, Vec<_>) =
        (files.into_iter()).partition(|(p, _)| p.extension().is_some_and(|x| x == "json"));
    let stem_of = |p: &Path| {
        p.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    };

    let mut json_themes: Vec<Theme> = Vec::new();
    // where each name is in it (a file may hold thousands of themes)
    let mut at: HashMap<String, usize> = HashMap::new();
    for (p, text) in json {
        let stem = stem_of(&p);
        match text {
            Ok(src) => {
                let (loaded, ws) = crate::theme_wt::load_json_themes(&src, &stem);
                warnings.extend(ws);
                for t in loaded {
                    if builtin(&t.name).is_some() {
                        warnings.push(format!(
                            "{}: user theme {:?} hides the built-in theme of the same name",
                            p.display(),
                            t.name
                        ));
                    }
                    if let Some(&existing) = at.get(&t.name) {
                        warnings.push(format!(
                            "{}: duplicate user theme {:?}, replacing earlier definition",
                            p.display(),
                            t.name
                        ));
                        json_themes[existing] = t;
                    } else {
                        at.insert(t.name.clone(), json_themes.len());
                        json_themes.push(t);
                    }
                }
            }
            Err(e) => warnings.push(format!("{}: {e}", p.display())),
        }
    }

    let mut sources: Vec<(String, String)> = Vec::new();
    for (p, text) in toml {
        let stem = stem_of(&p);
        match text {
            Ok(src) => match src.parse::<toml::Table>() {
                Ok(t) => {
                    let name = t
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&stem)
                        .to_string();
                    sources.push((name, src));
                }
                Err(e) => warnings.push(format!("{}: invalid TOML: {e}", p.display())),
            },
            Err(e) => warnings.push(format!("{}: {e}", p.display())),
        }
    }

    /// What the themes are built from.
    struct Files<'a> {
        /// The first source of each name.
        toml: HashMap<&'a str, &'a str>,
        json: HashMap<&'a str, &'a Theme>,
        warnings: std::cell::RefCell<Vec<String>>,
        /// The theme being built is based on too many others.
        too_deep: std::cell::Cell<bool>,
    }

    /// `below` holds the themes that are based on this one, one on the other.
    fn build(name: &str, files: &Files, below: &mut Vec<String>) -> Option<Theme> {
        let not_toml = || (files.json.get(name).map(|t| (*t).clone())).or_else(|| builtin(name));
        // A theme extending its own name means the built-in (or user JSON of that name).
        if below.last().is_some_and(|n| n == name) {
            return not_toml();
        }
        // Not a user TOML theme: fall through to user JSON themes, then built-ins.
        let Some(src) = files.toml.get(name) else {
            return not_toml();
        };
        // counted here and not by what `base` says: a theme without one, or
        // with one that is nowhere, is based on `mdir`, maybe a user's
        if below.len() > MAX_BASES {
            files.too_deep.set(true);
            return builtin("mdir");
        }
        below.push(name.to_string());
        let below = std::cell::RefCell::new(below);
        let (t, w) = from_toml_named(src, name, |b| build(b, files, &mut below.borrow_mut()));
        below.borrow_mut().pop();
        files.warnings.borrow_mut().extend(w);
        Some(t)
    }

    let mut files = Files {
        toml: HashMap::new(),
        json: json_themes.iter().map(|t| (t.name.as_str(), t)).collect(),
        warnings: Default::default(),
        too_deep: Default::default(),
    };
    for (name, src) in &sources {
        files.toml.entry(name).or_insert(src);
    }
    let mut themes = Vec::new();
    for (name, _) in &sources {
        let Some(mut t) = build(name, &files, &mut Vec::new()) else {
            continue;
        };
        if files.too_deep.take() {
            t = builtin("mdir").unwrap_or(t);
            t.name = name.clone();
            files.warnings.borrow_mut().push(format!(
                "theme {name}: a base cycle, or more than {MAX_BASES} themes based on one another; using mdir"
            ));
        }
        themes.push(t);
    }
    let names: HashSet<String> = files.toml.keys().map(|n| n.to_string()).collect();
    // Base resolution for names that are not user themes falls through to
    // built-ins.
    warnings.extend(files.warnings.into_inner());

    for t in json_themes {
        if names.contains(&t.name) {
            warnings.push(format!(
                "theme {:?}: JSON theme ignored because a user TOML theme has the same name",
                t.name
            ));
        } else {
            themes.push(t);
        }
    }

    (themes, warnings)
}

/// Read a regular UTF-8 file up to `limit` bytes without blocking on a FIFO
/// or triggering a cloud download.
pub(crate) fn read_regular_utf8(path: &Path, limit: u64) -> Result<String, String> {
    use crate::cloud::{Asks, Refused, open_here};
    use std::io::Read;
    let (file, meta) = match open_here(path, &Asks::UNBIDDEN) {
        Ok(opened) => opened,
        Err(Refused::Io(e)) => return Err(e.to_string()),
        Err(Refused::NotRegular) => return Err("not a regular file".into()),
        Err(Refused::NotDownloaded) => return Err(crate::cloud::not_downloaded_note(false)),
    };
    if meta.len() > limit {
        return Err(format!("exceeds {} MiB limit", limit / (1024 * 1024)));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit {
        return Err(format!("exceeds {} MiB limit", limit / (1024 * 1024)));
    }
    String::from_utf8(bytes).map_err(|_| "file is not valid UTF-8".into())
}

/// Pick a theme by name: user themes override built-ins; unknown -> mdir + warning.
pub fn resolve(name: &str, user: &[Theme]) -> (Theme, Vec<String>) {
    if let Some(t) = user.iter().find(|t| t.name == name) {
        return (t.clone(), Vec::new());
    }
    if let Some(t) = builtin(name) {
        return (t, Vec::new());
    }
    (
        builtin("mdir").expect("mdir is built in"),
        vec![format!("unknown theme {name:?}, using mdir")],
    )
}

/// Whether a `COLORTERM` value announces 24-bit color.
pub fn supports_truecolor(colorterm: Option<&str>) -> bool {
    colorterm.is_some_and(|v| {
        let v = v.trim();
        v.eq_ignore_ascii_case("truecolor") || v.eq_ignore_ascii_case("24bit")
    })
}

/// Convert an RGB color to the nearest xterm-256 index (other colors pass through).
/// Candidates: the 6x6x6 cube (16..=231, levels 0,95,135,175,215,255) and the
/// grayscale ramp (232..=255, 8+10*i). Nearest by squared RGB distance; ties go
/// to the cube. The 16 system colors are skipped because terminals redefine them.
pub fn to_256(c: Color) -> Color {
    let Color::Rgb(r, g, b) = c else { return c };
    const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let (r, g, b) = (r as i32, g as i32, b as i32);
    let dist = |(x, y, z): (i32, i32, i32)| (x - r).pow(2) + (y - g).pow(2) + (z - b).pow(2);
    let nearest = |v: i32| (0..6).min_by_key(|&i| (LEVELS[i] - v).abs()).unwrap_or(0);
    let (ci, cj, ck) = (nearest(r), nearest(g), nearest(b));
    let cube_d = dist((LEVELS[ci], LEVELS[cj], LEVELS[ck]));
    let cube_idx = 16 + 36 * ci + 6 * cj + ck;
    let avg = (r + g + b) / 3;
    let gi = (0..24)
        .min_by_key(|&i| (8 + 10 * i as i32 - avg).abs())
        .unwrap_or(0);
    let gv = 8 + 10 * gi as i32;
    if dist((gv, gv, gv)) < cube_d {
        Color::Indexed(232 + gi)
    } else {
        Color::Indexed(cube_idx as u8)
    }
}

/// [`to_256`] for every cell of a picture that is ready to go out.
pub fn cells_to_256(buf: &mut ratatui::buffer::Buffer) {
    for cell in &mut buf.content {
        cell.fg = to_256(cell.fg);
        cell.bg = to_256(cell.bg);
    }
}

/// Which OS a remote server runs, used to pick the default remote panel theme
/// when neither a per-server theme nor the server's own theme is set (HDIR-546).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteOsThemeKey {
    Linux,
    Windows,
    MacOs,
    Bsd,
    Other,
}

/// Configured remote theme choice for one OS slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteThemeSlot {
    /// Explicitly keep this computer's own theme (`"same"`).
    Same,
    /// Use a named theme (built-in or user theme).
    Named(String),
}

/// Per-OS default theme policy for remote panels (`[theme.remote]` or
/// `[theme] remote = "same"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteThemePolicy {
    pub linux: RemoteThemeSlot,
    pub windows: RemoteThemeSlot,
    pub macos: RemoteThemeSlot,
    pub bsd: RemoteThemeSlot,
    pub other: RemoteThemeSlot,
}

impl Default for RemoteThemePolicy {
    fn default() -> Self {
        Self {
            linux: RemoteThemeSlot::Named("night-owl".into()),
            windows: RemoteThemeSlot::Named("mdir-blue".into()),
            macos: RemoteThemeSlot::Named("dracula".into()),
            bsd: RemoteThemeSlot::Named("dracula".into()),
            other: RemoteThemeSlot::Named("dracula".into()),
        }
    }
}

impl RemoteThemePolicy {
    pub fn all_same() -> Self {
        Self {
            linux: RemoteThemeSlot::Same,
            windows: RemoteThemeSlot::Same,
            macos: RemoteThemeSlot::Same,
            bsd: RemoteThemeSlot::Same,
            other: RemoteThemeSlot::Same,
        }
    }

    pub fn all_named(name: String) -> Self {
        Self {
            linux: RemoteThemeSlot::Named(name.clone()),
            windows: RemoteThemeSlot::Named(name.clone()),
            macos: RemoteThemeSlot::Named(name.clone()),
            bsd: RemoteThemeSlot::Named(name.clone()),
            other: RemoteThemeSlot::Named(name),
        }
    }

    pub fn for_os(&self, os: RemoteOsThemeKey) -> &RemoteThemeSlot {
        match os {
            RemoteOsThemeKey::Linux => &self.linux,
            RemoteOsThemeKey::Windows => &self.windows,
            RemoteOsThemeKey::MacOs => &self.macos,
            RemoteOsThemeKey::Bsd => &self.bsd,
            RemoteOsThemeKey::Other => &self.other,
        }
    }
}

/// Fixed distinct fallback order when the chosen OS default has the same
/// background as this computer's theme (`mdir` first, then the next distinct).
const REMOTE_FALLBACKS: &[&str] = &[
    "mdir",
    "night-owl",
    "mdir-blue",
    "dracula",
    "nord",
    "gruvbox-dark",
    "mdir-green",
];

/// Precomputed remote OS default themes for the current local theme, mode,
/// and terminal colour depth so drawing never parses themes per frame.
#[derive(Debug, Clone)]
pub struct RemoteThemeCache {
    linux: Theme,
    windows: Theme,
    macos: Theme,
    bsd: Theme,
    other: Theme,
}

impl RemoteThemeCache {
    pub fn build(
        policy: &RemoteThemePolicy,
        local: &Theme,
        user_themes: &[Theme],
        truecolor: bool,
    ) -> Self {
        Self {
            linux: pick_remote_os_theme_for_depth(
                RemoteOsThemeKey::Linux,
                policy,
                local,
                user_themes,
                truecolor,
            ),
            windows: pick_remote_os_theme_for_depth(
                RemoteOsThemeKey::Windows,
                policy,
                local,
                user_themes,
                truecolor,
            ),
            macos: pick_remote_os_theme_for_depth(
                RemoteOsThemeKey::MacOs,
                policy,
                local,
                user_themes,
                truecolor,
            ),
            bsd: pick_remote_os_theme_for_depth(
                RemoteOsThemeKey::Bsd,
                policy,
                local,
                user_themes,
                truecolor,
            ),
            other: pick_remote_os_theme_for_depth(
                RemoteOsThemeKey::Other,
                policy,
                local,
                user_themes,
                truecolor,
            ),
        }
    }

    pub fn for_os(&self, os: RemoteOsThemeKey) -> &Theme {
        match os {
            RemoteOsThemeKey::Linux => &self.linux,
            RemoteOsThemeKey::Windows => &self.windows,
            RemoteOsThemeKey::MacOs => &self.macos,
            RemoteOsThemeKey::Bsd => &self.bsd,
            RemoteOsThemeKey::Other => &self.other,
        }
    }
}

/// Pick the default theme for a remote panel of `os` (truecolor).
pub fn pick_remote_os_theme(
    os: RemoteOsThemeKey,
    policy: &RemoteThemePolicy,
    local: &Theme,
    user_themes: &[Theme],
) -> Theme {
    pick_remote_os_theme_for_depth(os, policy, local, user_themes, true)
}

/// Pick the default theme for a remote panel of `os` at the given colour depth.
/// Compares the drawn background colour (after `to_256` when `!truecolor`), not
/// just theme names, so a user theme or a 256-colour collision still gets a
/// visually distinct remote theme.
pub fn pick_remote_os_theme_for_depth(
    os: RemoteOsThemeKey,
    policy: &RemoteThemePolicy,
    local: &Theme,
    user_themes: &[Theme],
    truecolor: bool,
) -> Theme {
    let adapt = |t: Theme| if truecolor { t } else { t.to_256() };
    let local_drawn = adapt(local.clone());
    let RemoteThemeSlot::Named(name) = policy.for_os(os) else {
        return local_drawn;
    };
    let cand = adapt(resolve(name, user_themes).0);
    if cand.bg != local_drawn.bg {
        return cand;
    }
    for &fallback in REMOTE_FALLBACKS {
        if let Some(t) = builtin(fallback) {
            let fb = adapt(t);
            if fb.bg != local_drawn.bg {
                return fb;
            }
        }
    }
    cand
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color::Rgb(r, g, b)
    }

    #[test]
    fn parse_color_names() {
        assert_eq!(parse_color("black"), Ok(Color::Black));
        assert_eq!(parse_color("Red"), Ok(Color::Red));
        assert_eq!(parse_color("GREEN"), Ok(Color::Green));
        assert_eq!(parse_color("yellow"), Ok(Color::Yellow));
        assert_eq!(parse_color("blue"), Ok(Color::Blue));
        assert_eq!(parse_color("magenta"), Ok(Color::Magenta));
        assert_eq!(parse_color("cyan"), Ok(Color::Cyan));
        assert_eq!(parse_color("gray"), Ok(Color::Gray));
        assert_eq!(parse_color("grey"), Ok(Color::Gray));
        assert_eq!(parse_color("darkgray"), Ok(Color::DarkGray));
        assert_eq!(parse_color("dark_gray"), Ok(Color::DarkGray));
        assert_eq!(parse_color("lightred"), Ok(Color::LightRed));
        assert_eq!(parse_color("lightgreen"), Ok(Color::LightGreen));
        assert_eq!(parse_color("lightyellow"), Ok(Color::LightYellow));
        assert_eq!(parse_color("lightblue"), Ok(Color::LightBlue));
        assert_eq!(parse_color("lightmagenta"), Ok(Color::LightMagenta));
        assert_eq!(parse_color("lightcyan"), Ok(Color::LightCyan));
        assert_eq!(parse_color("white"), Ok(Color::White));
        assert_eq!(parse_color("reset"), Ok(Color::Reset));
        assert_eq!(parse_color("  White "), Ok(Color::White));
    }

    #[test]
    fn parse_color_hex() {
        assert_eq!(parse_color("#0000AA"), Ok(rgb(0, 0, 0xAA)));
        assert_eq!(parse_color("#ffaa00"), Ok(rgb(0xFF, 0xAA, 0)));
        assert_eq!(parse_color("#1e3a8a"), Ok(rgb(0x1E, 0x3A, 0x8A)));
        assert_eq!(parse_color("#F80"), Ok(rgb(0xFF, 0x88, 0)));
        assert_eq!(parse_color("#abc"), Ok(rgb(0xAA, 0xBB, 0xCC)));
    }

    #[test]
    fn parse_color_indexed() {
        assert_eq!(parse_color("0"), Ok(Color::Indexed(0)));
        assert_eq!(parse_color("236"), Ok(Color::Indexed(236)));
        assert_eq!(parse_color("255"), Ok(Color::Indexed(255)));
    }

    #[test]
    fn parse_color_errors() {
        for bad in [
            "", "#", "#12", "#12345", "#1234567", "#GGGGGG", "256", "-1", "purple", "#00 000",
            "1.5", "#+12", "#é12",
        ] {
            assert!(parse_color(bad).is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn mdir_matches_the_dos_mdir_screen() {
        let t = builtin("mdir").unwrap();
        assert_eq!(t.name, "mdir");
        assert_eq!(t.bg, rgb(0, 0, 0), "black list");
        assert_eq!(t.border, rgb(0x00, 0xAA, 0xAA), "cyan lines");
        assert_eq!(t.dir, rgb(0xFF, 0x55, 0x55), "red folders");
        assert!(!t.dir_bold);
        assert_eq!(t.cursor_bg, rgb(0xFF, 0x55, 0x55), "red cursor row");
        assert_eq!(t.cursor_fg, rgb(0xAA, 0x00, 0x00));
        assert_eq!(t.status_bg, rgb(0xAA, 0xAA, 0xAA), "gray path and status");
        assert_eq!(t.status_fg, rgb(0, 0, 0));
        assert_eq!(t.fkey_label_bg, rgb(0x00, 0xAA, 0xAA), "cyan key bar");
        assert_eq!(t.fkey_num_fg, rgb(0xFF, 0xFF, 0x55), "yellow key numbers");
        assert_eq!(t.color_for_ext("a.EXE"), Some(rgb(0x55, 0xFF, 0x55)));
        assert_eq!(t.color_for_ext("a.com"), Some(rgb(0x55, 0xFF, 0xFF)));
        assert_eq!(t.color_for_ext("a.bat"), Some(rgb(0xFF, 0xFF, 0x55)));
        assert_eq!(t.color_for_ext("a.zip"), Some(rgb(0xFF, 0x55, 0xFF)));
        assert_eq!(t.color_for_ext("a.jpg"), Some(rgb(0x55, 0x55, 0xFF)));
        assert_eq!(t.color_for_ext("a.hwp"), Some(rgb(0xFF, 0xFF, 0xFF)));
        assert_eq!(t.file, rgb(0xAA, 0xAA, 0xAA), "other files gray");
    }

    #[test]
    fn mdir_blue_keeps_the_earlier_look() {
        let t = builtin("mdir-blue").unwrap();
        assert_eq!(t.name, "mdir-blue");
        assert_eq!(t.bg, rgb(0x00, 0x00, 0xAA));
        assert_eq!(t.fg, rgb(0xAA, 0xAA, 0xAA));
        assert_eq!(t.border, rgb(0x55, 0xFF, 0xFF));
        assert_eq!(t.border_active, rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(t.dir, rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(t.exec, rgb(0x55, 0xFF, 0x55));
        assert_eq!(t.hidden, rgb(0x55, 0x55, 0x55));
        assert_eq!(t.selected, rgb(0xFF, 0xFF, 0x55));
        assert_eq!(t.cursor_bg, rgb(0x00, 0xAA, 0xAA));
        assert_eq!(t.cursor_fg, rgb(0x00, 0x00, 0x00));
        assert_eq!(t.status_bg, rgb(0x00, 0xAA, 0xAA));
        assert_eq!(t.status_fg, rgb(0x00, 0x00, 0x00));
        assert_eq!(t.fkey_num_fg, rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(t.fkey_num_bg, rgb(0x00, 0x00, 0x00));
        assert_eq!(t.fkey_label_fg, rgb(0x00, 0x00, 0x00));
        assert_eq!(t.fkey_label_bg, rgb(0x00, 0xAA, 0xAA));
        assert_eq!(t.error, rgb(0xFF, 0x55, 0x55));
        assert_eq!(t.file, rgb(0xAA, 0xAA, 0xAA));
        assert_eq!(t.assoc_file, rgb(0x55, 0xFF, 0xFF));
        assert_eq!(t.dialog_bg, rgb(0xAA, 0xAA, 0xAA));
        assert_eq!(t.dialog_fg, rgb(0, 0, 0));
        assert!(t.dir_bold);
        assert_eq!(t.color_for_ext("a.sh"), Some(rgb(0x55, 0xFF, 0x55)));
        assert_eq!(t.color_for_ext("a.zip"), Some(rgb(0xFF, 0x55, 0xFF)));
        assert_eq!(t.color_for_ext("a.md"), Some(rgb(0x55, 0xFF, 0xFF)));
    }

    #[test]
    fn inherits_missing_slots_from_base() {
        let src = "name = \"x\"\nbase = \"mdir\"\n[colors]\nbg = \"red\"\n";
        let (t, w) = from_toml(src, builtin);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(t.name, "x");
        assert_eq!(t.bg, Color::Red);
        assert_eq!(t.fg, builtin("mdir").unwrap().fg);
        assert_eq!(t.ext_colors, builtin("mdir").unwrap().ext_colors);
    }

    #[test]
    fn default_base_is_mdir() {
        let (t, w) = from_toml("name = \"x\"\n", builtin);
        assert!(w.is_empty(), "{w:?}");
        let mut expect = builtin("mdir").unwrap();
        expect.name = "x".into();
        assert_eq!(t, expect);
    }

    #[test]
    fn custom_base_is_used() {
        let (t, _) = from_toml("name = \"x\"\nbase = \"dark\"\n", builtin);
        assert_eq!(t.bg, builtin("dark").unwrap().bg);
    }

    #[test]
    fn invalid_color_warns_and_inherits() {
        let src = "[colors]\nbg = \"notacolor\"\nfg = \"#00FF00\"\n";
        let (t, w) = from_toml(src, builtin);
        assert_eq!(t.bg, builtin("mdir").unwrap().bg);
        assert_eq!(t.fg, rgb(0, 0xFF, 0));
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("bg"), "{w:?}");
    }

    #[test]
    fn unknown_slot_warns() {
        let (t, w) = from_toml("[colors]\nbogus = \"red\"\n", builtin);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("bogus"));
        assert_eq!(t.bg, builtin("mdir").unwrap().bg);
    }

    #[test]
    fn unknown_base_falls_back_to_mdir_with_warning() {
        let (t, w) = from_toml("base = \"nope\"\n", builtin);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("nope"));
        assert_eq!(t.bg, builtin("mdir").unwrap().bg);
    }

    #[test]
    fn invalid_toml_warns_and_yields_mdir() {
        let (t, w) = from_toml("this is = = not toml", builtin);
        assert_eq!(w.len(), 1);
        assert_eq!(t.bg, builtin("mdir").unwrap().bg);
    }

    #[test]
    fn ext_group_override_and_add() {
        let src = "[ext_colors.archive]\nexts = [\"ZIP\", \".Rar\"]\ncolor = \"red\"\n\
                   [ext_colors.img]\nexts = [\"xyz\"]\ncolor = \"#F80\"\n";
        let (t, w) = from_toml(src, builtin);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(t.color_for_ext("a.zip"), Some(Color::Red));
        assert_eq!(t.color_for_ext("a.rar"), Some(Color::Red));
        assert_eq!(t.color_for_ext("a.tar"), None); // replaced group
        assert_eq!(t.color_for_ext("x.XYZ"), Some(rgb(0xFF, 0x88, 0)));
        assert_eq!(t.color_for_ext("a.sh"), Some(rgb(0xFF, 0xFF, 0x55)));
    }

    #[test]
    fn ext_group_invalid_color_warns() {
        let src = "[ext_colors.img]\nexts = [\"xyz\"]\ncolor = \"zzz\"\n";
        let (t, w) = from_toml(src, builtin);
        assert_eq!(w.len(), 1);
        assert_eq!(t.color_for_ext("a.xyz"), None);
    }

    #[test]
    fn dir_bold_can_be_disabled() {
        let (t, w) = from_toml("[colors]\ndir_bold = false\n", builtin);
        assert!(w.is_empty(), "{w:?}");
        assert!(!t.dir_bold);
    }

    #[test]
    fn color_for_ext_rules() {
        let t = builtin("mdir").unwrap();
        assert_eq!(t.color_for_ext("a.tar.gz"), Some(rgb(0xFF, 0x55, 0xFF)));
        assert_eq!(t.color_for_ext("README.MD"), Some(rgb(0xFF, 0xFF, 0xFF)));
        assert_eq!(t.color_for_ext("noext"), None);
        assert_eq!(t.color_for_ext(".zip"), None); // dotfile, no extension
        assert_eq!(t.color_for_ext("trailing."), None);
        assert_eq!(t.color_for_ext("한글 파일.rs"), Some(rgb(0x55, 0xFF, 0xFF)));
    }

    #[test]
    fn builtins_load_without_warnings() {
        let names = builtin_names();
        for n in ["mdir", "mdir-red", "mdir-green", "dark", "light"] {
            assert!(names.contains(&n), "{n}");
        }
        for n in names {
            let t = builtin(n).unwrap_or_else(|| panic!("{n} missing"));
            assert_eq!(&t.name, n);
            let (_, w) = resolve(n, &[]);
            assert!(w.is_empty(), "{n}: {w:?}");
        }
        assert!(builtin("nope").is_none());
    }

    #[test]
    fn builtin_mdir_defines_every_slot() {
        // mdir has no base: no slot may be left at the Reset placeholder.
        let t = builtin("mdir").unwrap();
        for c in [
            t.bg,
            t.fg,
            t.border,
            t.border_active,
            t.title,
            t.dir,
            t.file,
            t.exec,
            t.symlink,
            t.hidden,
            t.assoc_file,
            t.selected,
            t.cursor_bg,
            t.cursor_fg,
            t.status_bg,
            t.status_fg,
            t.fkey_num_fg,
            t.fkey_num_bg,
            t.fkey_label_fg,
            t.fkey_label_bg,
            t.dialog_bg,
            t.dialog_fg,
            t.danger_bg,
            t.danger_fg,
            t.preview_bg,
            t.error,
        ] {
            assert_ne!(c, Color::Reset);
        }
    }

    #[test]
    fn variants_differ_from_mdir() {
        let m = builtin("mdir").unwrap();
        assert_eq!(builtin("mdir-red").unwrap().bg, rgb(0xAA, 0, 0));
        assert_eq!(builtin("mdir-green").unwrap().bg, rgb(0, 0xAA, 0));
        assert_eq!(builtin("mdir-red").unwrap().fg, m.fg);
        assert_ne!(builtin("dark").unwrap().bg, m.bg);
        assert_ne!(builtin("light").unwrap().bg, builtin("dark").unwrap().bg);
    }

    #[test]
    fn load_user_themes_and_override() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("mine.toml"),
            "base = \"dark\"\n[colors]\nbg = \"#010203\"\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("dark.toml"),
            "name = \"dark\"\n[colors]\nbg = \"#FF0000\"\n",
        )
        .unwrap();
        std::fs::write(d.path().join("readme.txt"), "ignored").unwrap();
        std::fs::write(d.path().join("broken.toml"), "= = =").unwrap();
        let (themes, warnings) = load_user_themes(d.path());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let mut names: Vec<_> = themes.iter().map(|t| t.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["dark", "mine"]);
        let mine = themes.iter().find(|t| t.name == "mine").unwrap();
        assert_eq!(mine.bg, rgb(1, 2, 3)); // name from file stem
        // "mine" extends the user "dark" (which overrides builtin dark and inherits mdir).
        assert_eq!(mine.fg, builtin("mdir").unwrap().fg);
        let (t, w) = resolve("dark", &themes);
        assert!(w.is_empty());
        assert_eq!(t.bg, rgb(0xFF, 0, 0)); // user overrides built-in
        let (t, _) = resolve("light", &themes);
        assert_eq!(t, builtin("light").unwrap());
    }

    #[test]
    fn user_theme_can_extend_a_builtin_it_does_not_override() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("mine.toml"),
            "base = \"dark\"\n[colors]\nbg = \"#010203\"\n",
        )
        .unwrap();
        let (themes, warnings) = load_user_themes(d.path());
        assert!(warnings.is_empty(), "{warnings:?}");
        let mine = &themes[0];
        assert_eq!(mine.bg, rgb(1, 2, 3));
        assert_eq!(mine.fg, builtin("dark").unwrap().fg);
    }

    #[test]
    fn user_theme_can_extend_user_theme() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("a.toml"),
            "base = \"b\"\n[colors]\nfg = \"red\"\n",
        )
        .unwrap();
        std::fs::write(d.path().join("b.toml"), "[colors]\nbg = \"blue\"\n").unwrap();
        let (themes, w) = load_user_themes(d.path());
        assert!(w.is_empty(), "{w:?}");
        let a = themes.iter().find(|t| t.name == "a").unwrap();
        assert_eq!((a.fg, a.bg), (Color::Red, Color::Blue));
    }

    #[test]
    fn base_cycle_warns_and_uses_mdir() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.toml"), "base = \"b\"\n").unwrap();
        std::fs::write(d.path().join("b.toml"), "base = \"a\"\n").unwrap();
        let (themes, w) = load_user_themes(d.path());
        assert!(w.iter().any(|m| m.contains("cycle")), "{w:?}");
        assert_eq!(themes.len(), 2);
        for t in themes {
            assert_eq!(t.bg, builtin("mdir").unwrap().bg);
        }
    }

    /// Building follows the bases, so the files of a server must not decide
    /// how deep it goes.
    #[test]
    fn themes_based_on_one_another_end_after_a_few() {
        let chain = |n: usize| {
            let file = |i| {
                let text = match i {
                    0 => "[colors]\nbg = \"#010203\"\n".to_string(),
                    _ => format!("base = \"t{}\"\n", i - 1),
                };
                (format!("t{i}.toml"), Ok(text))
            };
            themes_of((0..n).map(file).collect())
        };
        let bg = |themes: &[Theme], name: &str| {
            let t = themes.iter().find(|t| t.name == name);
            t.unwrap_or_else(|| panic!("no {name}")).bg
        };
        let (themes, w) = chain(MAX_BASES + 1);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(bg(&themes, "t8"), rgb(1, 2, 3));
        let (themes, w) = chain(MAX_BASES + 2);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].starts_with("theme t9: "), "{w:?}");
        assert_eq!(bg(&themes, "t8"), rgb(1, 2, 3));
        assert_eq!(bg(&themes, "t9"), builtin("mdir").unwrap().bg);
        // a stack does not hold as many
        let (themes, w) = chain(1000);
        assert_eq!((themes.len(), w.len()), (1000, 1000 - MAX_BASES - 1));
    }

    /// A theme that names no base, or one that is nowhere, is based on
    /// `mdir`, which may be a file too.
    #[test]
    fn a_circle_through_the_base_that_nobody_wrote_ends() {
        for a in ["", "base = \"nowhere\"\n", "base = \"a\"\n"] {
            let files = [("mdir.toml", "base = \"a\"\n"), ("a.toml", a)];
            let files = files.map(|(name, text)| (name.to_string(), Ok(text.to_string())));
            let (themes, w) = themes_of(files.to_vec());
            assert_eq!(themes.len(), 2, "{a}");
            for t in &themes {
                assert_eq!(t.bg, builtin("mdir").unwrap().bg);
                let told = format!("theme {}: a base cycle", t.name);
                assert!(w.iter().any(|w| w.starts_with(&told)), "{a} {w:?}");
            }
        }
    }

    #[test]
    fn missing_user_dir_is_empty_without_warning() {
        let d = tempfile::tempdir().unwrap();
        let (t, w) = load_user_themes(&d.path().join("nope"));
        assert!(t.is_empty() && w.is_empty());
    }

    #[test]
    fn resolve_unknown_falls_back_with_warning() {
        let (t, w) = resolve("ghost", &[]);
        assert_eq!(t, builtin("mdir").unwrap());
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("ghost"));
    }

    #[test]
    fn to_256_known_colors() {
        // Rule: candidates are the 6x6x6 cube (16..=231, levels 0,95,135,175,215,255)
        // and the grayscale ramp (232..=255, 8+10*i); nearest by squared RGB distance,
        // ties go to the cube. The 16 system colors are never chosen (terminal-defined).
        assert_eq!(to_256(rgb(0x00, 0x00, 0xAA)), Color::Indexed(19));
        assert_eq!(to_256(rgb(0xFF, 0xFF, 0xFF)), Color::Indexed(231));
        assert_eq!(to_256(rgb(0x00, 0x00, 0x00)), Color::Indexed(16));
        assert_eq!(to_256(rgb(0xAA, 0xAA, 0xAA)), Color::Indexed(248));
        assert_eq!(to_256(rgb(0x55, 0x55, 0x55)), Color::Indexed(240));
        assert_eq!(to_256(rgb(0xFF, 0x55, 0x55)), Color::Indexed(203));
        assert_eq!(to_256(rgb(0x00, 0xAA, 0xAA)), Color::Indexed(37));
    }

    #[test]
    fn to_256_passes_non_rgb_through() {
        assert_eq!(to_256(Color::Red), Color::Red);
        assert_eq!(to_256(Color::Indexed(7)), Color::Indexed(7));
        assert_eq!(to_256(Color::Reset), Color::Reset);
    }

    // ---- HDIR-25: 256-color fallback ----

    #[test]
    fn truecolor_detection() {
        for v in ["truecolor", "24bit", "TrueColor", " 24BIT "] {
            assert!(supports_truecolor(Some(v)), "{v}");
        }
        for v in [None, Some(""), Some("256color"), Some("yes")] {
            assert!(!supports_truecolor(v), "{v:?}");
        }
    }

    #[test]
    fn theme_to_256_maps_every_rgb_slot_and_ext_group() {
        let t = builtin("mdir").unwrap();
        let m = t.to_256();
        assert_eq!(m.name, t.name);
        assert_eq!(m.dir_bold, t.dir_bold);
        assert_eq!(m.bg, to_256(t.bg));
        assert!(matches!(m.bg, Color::Indexed(_)));
        assert!(matches!(m.cursor_fg, Color::Indexed(_)));
        assert!(matches!(m.error, Color::Indexed(_)));
        assert_eq!(m.ext_colors.len(), t.ext_colors.len());
        for (a, b) in t.ext_colors.iter().zip(&m.ext_colors) {
            assert_eq!(b.color, to_256(a.color));
            assert_eq!(a.exts, b.exts);
        }
    }

    #[test]
    fn theme_to_256_keeps_named_and_indexed_colors() {
        let mut t = builtin("mdir").unwrap();
        t.fg = Color::Red;
        t.bg = Color::Indexed(17);
        t.border = Color::Reset;
        let m = t.to_256();
        assert_eq!(
            (m.fg, m.bg, m.border),
            (Color::Red, Color::Indexed(17), Color::Reset)
        );
    }

    #[test]
    fn every_builtin_can_be_chosen_in_the_list() {
        let names = BUILTINS.iter().chain(BUILTINS_WT.iter()).map(|b| b.0);
        for name in names {
            assert!(builtin_names().contains(&name), "{name}");
        }
    }

    #[test]
    fn every_builtin_has_a_readable_favorite_color() {
        for (name, _) in BUILTINS {
            let t = builtin(name).unwrap();
            let c = crate::compare_view::contrast(t.favorite, t.bg);
            assert!(c.is_some_and(|c| c >= 3.0), "{name}: {c:?}");
            for other in [t.dir, t.selected, t.symlink, t.title] {
                assert_ne!(t.favorite, other, "{name}");
            }
        }
    }

    #[test]
    fn faded_colors_of_original_builtins_are_unchanged() {
        use Color::Indexed as Idx;
        // Exact faded(fg, bg) outputs of all 6 original built-in themes (in
        // both truecolor and 256-color) across every (fg, bg) pair the app
        // passes to `Theme::faded`, verified identical to `origin/main`.
        let cases: &[(&str, [Color; 5], [Color; 5])] = &[
            (
                "mdir",
                [
                    rgb(102, 102, 102),
                    rgb(76, 76, 76),
                    rgb(0, 102, 102),
                    rgb(0, 102, 102),
                    rgb(0, 102, 102),
                ],
                [Idx(242), Idx(239), Idx(23), Idx(23), Idx(23)],
            ),
            (
                "mdir-blue",
                [
                    rgb(102, 102, 102),
                    rgb(93, 93, 170),
                    rgb(0, 102, 102),
                    rgb(0, 102, 102),
                    rgb(76, 76, 76),
                ],
                [Idx(242), Idx(61), Idx(23), Idx(23), Idx(239)],
            ),
            (
                "mdir-red",
                [
                    rgb(102, 102, 102),
                    rgb(59, 0, 0),
                    rgb(0, 102, 102),
                    rgb(0, 102, 102),
                    rgb(0, 102, 102),
                ],
                [Idx(242), Idx(233), Idx(23), Idx(23), Idx(23)],
            ),
            (
                "mdir-green",
                [
                    rgb(102, 102, 102),
                    rgb(0, 102, 0),
                    rgb(0, 102, 102),
                    rgb(0, 102, 102),
                    rgb(0, 102, 102),
                ],
                [Idx(242), Idx(22), Idx(23), Idx(23), Idx(23)],
            ),
            (
                "dark",
                [
                    rgb(103, 107, 129),
                    rgb(82, 85, 105),
                    rgb(103, 107, 129),
                    rgb(110, 111, 124),
                    rgb(88, 112, 158),
                ],
                [Idx(243), Idx(59), Idx(243), Idx(243), Idx(61)],
            ),
            (
                "light",
                [
                    rgb(162, 165, 168),
                    rgb(167, 169, 171),
                    rgb(154, 159, 164),
                    rgb(152, 154, 157),
                    rgb(132, 180, 236),
                ],
                [Idx(248), Idx(248), Idx(247), Idx(247), Idx(74)],
            ),
        ];
        for &(name, want_rgb, want_256) in cases {
            let t = builtin(name).unwrap();
            for (tag, th, want) in [("rgb", t.clone(), want_rgb), ("256", t.to_256(), want_256)] {
                let pairs = [
                    (th.dialog_fg, th.dialog_bg),
                    (th.fg, th.bg),
                    (th.fkey_label_fg, th.fkey_label_bg),
                    (th.fkey_num_fg, th.fkey_label_bg),
                    (th.fkey_num_fg, th.fkey_num_bg),
                ];
                let got: Vec<Color> = pairs.iter().map(|&(f, b)| th.faded(f, b)).collect();
                assert_eq!(got, want, "{name} ({tag})");
            }
        }
    }

    #[test]
    fn key_fg_on_keeps_classic_mdir_and_rescues_low_contrast_themes() {
        use crate::compare_view::contrast;
        for name in ["mdir", "mdir-blue", "mdir-red", "mdir-green"] {
            let t = builtin(name).unwrap();
            for surface in [t.fkey_label_bg, t.bg] {
                assert_eq!(
                    t.key_fg_on(surface),
                    t.fkey_num_fg,
                    "{name} keeps classic key color on bar/bg"
                );
            }
        }
        let mdir = builtin("mdir").unwrap();
        assert_eq!(
            mdir.key_fg_on(mdir.border),
            mdir.fkey_num_fg,
            "mdir keeps classic scrollbar arrow color"
        );
        for name in builtin_names() {
            let base = builtin(name).unwrap();
            for (tag, t) in [("rgb", base.clone()), ("256", base.to_256())] {
                for (label, surface) in [
                    ("fkey_label_bg", t.fkey_label_bg),
                    ("bg", t.bg),
                    ("border", t.border),
                ] {
                    let fg = t.key_fg_on(surface);
                    let ratio = contrast(fg, surface).unwrap();
                    assert!(
                        ratio >= 2.5,
                        "{name} ({tag}) key_fg_on({label}): {fg:?} on {surface:?} has contrast {ratio:.2}"
                    );
                }
            }
        }
        let tn = builtin("tokyo-night").unwrap();
        assert_ne!(tn.key_fg_on(tn.bg), tn.bg);
        assert!(contrast(tn.key_fg_on(tn.fkey_label_bg), tn.fkey_label_bg).unwrap() >= 4.5);
        assert!(contrast(tn.key_fg_on(tn.bg), tn.bg).unwrap() >= 4.5);
    }

    #[test]
    fn user_toml_theme_can_inherit_from_user_json_theme() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("base-wt.json"),
            r##"{"name":"MyJsonBase","background":"#102030","foreground":"#E0E8F0","blue":"#66AAFF"}"##,
        )
        .unwrap();
        std::fs::write(
            d.path().join("child.toml"),
            "name = \"ChildToml\"\nbase = \"MyJsonBase\"\n[colors]\nerror = \"#FF0055\"\n",
        )
        .unwrap();
        let (themes, warnings) = load_user_themes(d.path());
        assert!(warnings.is_empty(), "{warnings:?}");
        let child = themes.iter().find(|t| t.name == "ChildToml").unwrap();
        assert_eq!(child.bg, rgb(0x10, 0x20, 0x30));
        assert_eq!(child.error, rgb(0xFF, 0x00, 0x55));
    }

    #[cfg(unix)]
    #[test]
    fn json_theme_loader_skips_fifo_and_oversized_files_without_blocking() {
        let d = tempfile::tempdir().unwrap();
        let fifo = d.path().join("pipe.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());

        let big = d.path().join("huge.json");
        std::fs::write(
            &big,
            vec![b' '; (crate::theme_wt::MAX_JSON_BYTES as usize) + 16],
        )
        .unwrap();

        let dir_path = d.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(load_user_themes(&dir_path));
        });
        let (themes, warnings) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("load_user_themes hung on FIFO");
        assert!(themes.is_empty());
        assert!(warnings.len() >= 2, "{warnings:?}");
    }

    #[test]
    fn remote_os_theme_defaults_and_distinct_fallback_for_every_builtin() {
        let policy = RemoteThemePolicy::default();
        let mdir = builtin("mdir").unwrap();
        assert_eq!(
            pick_remote_os_theme(RemoteOsThemeKey::Linux, &policy, &mdir, &[]).name,
            "night-owl"
        );
        assert_eq!(
            pick_remote_os_theme(RemoteOsThemeKey::Windows, &policy, &mdir, &[]).name,
            "mdir-blue"
        );
        assert_eq!(
            pick_remote_os_theme(RemoteOsThemeKey::MacOs, &policy, &mdir, &[]).name,
            "dracula"
        );
        assert_eq!(
            pick_remote_os_theme(RemoteOsThemeKey::Bsd, &policy, &mdir, &[]).name,
            "dracula"
        );
        assert_eq!(
            pick_remote_os_theme(RemoteOsThemeKey::Other, &policy, &mdir, &[]).name,
            "dracula"
        );

        // When local theme equals the OS default (e.g. night-owl on Linux),
        // it falls back to `mdir` first.
        let night_owl = builtin("night-owl").unwrap();
        assert_eq!(
            pick_remote_os_theme(RemoteOsThemeKey::Linux, &policy, &night_owl, &[]).name,
            "mdir"
        );

        // A user theme copying night-owl's background is detected by bg color,
        // not by name alone, and falls back to `mdir`.
        let mut copy_bg = night_owl.clone();
        copy_bg.name = "my-custom-owl".into();
        assert_eq!(
            pick_remote_os_theme(RemoteOsThemeKey::Linux, &policy, &copy_bg, &[]).name,
            "mdir"
        );

        // For EVERY built-in theme as local, every OS key produces a distinct background.
        for name in builtin_names() {
            let local = builtin(name).unwrap();
            for os in [
                RemoteOsThemeKey::Linux,
                RemoteOsThemeKey::Windows,
                RemoteOsThemeKey::MacOs,
                RemoteOsThemeKey::Bsd,
                RemoteOsThemeKey::Other,
            ] {
                let got = pick_remote_os_theme(os, &policy, &local, &[]);
                assert_ne!(
                    got.bg, local.bg,
                    "local={name} os={os:?} got={} must have distinct bg",
                    got.name
                );
            }
        }

        // `Same` explicitly keeps the local theme unchanged.
        let same = RemoteThemePolicy::all_same();
        assert_eq!(
            pick_remote_os_theme(RemoteOsThemeKey::Linux, &same, &mdir, &[]).name,
            "mdir"
        );
    }

    #[test]
    fn remote_default_themes_have_readable_selection_cursor_and_error_contrast() {
        use crate::compare_view::contrast;
        let policy = RemoteThemePolicy::default();
        let mdir = builtin("mdir").unwrap();
        for os in [
            RemoteOsThemeKey::Linux,
            RemoteOsThemeKey::Windows,
            RemoteOsThemeKey::MacOs,
            RemoteOsThemeKey::Bsd,
            RemoteOsThemeKey::Other,
        ] {
            for truecolor in [true, false] {
                let t = pick_remote_os_theme_for_depth(os, &policy, &mdir, &[], truecolor);
                let sel = contrast(t.selected, t.bg).unwrap();
                let cur = contrast(t.cursor_fg, t.cursor_bg).unwrap();
                let err = contrast(t.error, t.bg).unwrap();
                let err_prev = contrast(t.error, t.preview_bg).unwrap();
                let sel_prev = contrast(t.selected, t.preview_bg).unwrap();
                let danger = contrast(t.danger_fg, t.danger_bg).unwrap();
                assert!(sel >= 3.0, "{os:?} tc={truecolor} selected on bg: {sel:.2}");
                assert!(
                    cur >= 3.0,
                    "{os:?} tc={truecolor} cursor_fg on cursor_bg: {cur:.2}"
                );
                assert!(err >= 3.0, "{os:?} tc={truecolor} error on bg: {err:.2}");
                assert!(
                    err_prev >= 3.0,
                    "{os:?} tc={truecolor} error on preview_bg: {err_prev:.2}"
                );
                assert!(
                    sel_prev >= 3.0,
                    "{os:?} tc={truecolor} selected on preview_bg: {sel_prev:.2}"
                );
                assert!(
                    danger >= 3.0,
                    "{os:?} tc={truecolor} danger_fg on danger_bg: {danger:.2}"
                );
            }
        }
    }

    #[test]
    fn every_builtin_has_readable_log_warn_and_error_colors_in_rgb_and_256() {
        use crate::compare_view::contrast;
        use crate::logcolor::{Colours, Part};
        for name in builtin_names() {
            let base = builtin(name).unwrap();
            for (tag, t) in [("rgb", base.clone()), ("256", base.to_256())] {
                for bg in [t.bg, t.preview_bg] {
                    let c = Colours::new(&t, bg);
                    for part in [Part::Warn, Part::Error] {
                        let fg = c.style(part).fg.unwrap();
                        let ratio = contrast(fg, bg).unwrap();
                        assert!(
                            ratio >= 3.0,
                            "{name} ({tag}) log {part:?} contrast {ratio:.2}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn remote_os_theme_detects_256_color_background_collision() {
        let policy = RemoteThemePolicy::default();
        let night_owl = builtin("night-owl").unwrap();
        // Shift night-owl's RGB background by 1 bit: distinct in truecolor,
        // identical after to_256().
        let Color::Rgb(r, g, b) = night_owl.bg else {
            panic!("expected RGB bg");
        };
        let mut near = night_owl.clone();
        near.name = "near-owl".into();
        near.bg = Color::Rgb(r.saturating_add(1), g, b);
        assert_ne!(near.bg, night_owl.bg);
        assert_eq!(to_256(near.bg), to_256(night_owl.bg));

        // In truecolor, RGBs differ -> night-owl is kept.
        let tc = pick_remote_os_theme_for_depth(RemoteOsThemeKey::Linux, &policy, &near, &[], true);
        assert_eq!(tc.name, "night-owl");
        // In 256-color, backgrounds collide -> falls back to mdir!
        let c256 =
            pick_remote_os_theme_for_depth(RemoteOsThemeKey::Linux, &policy, &near, &[], false);
        assert_eq!(c256.name, "mdir");
        assert_ne!(c256.bg, to_256(near.bg));
    }
}
