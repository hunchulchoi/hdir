//! Deciding whether `icons = "auto"` turns icons on: only when the terminal
//! font is known to be a Nerd Font. Today that covers Windows Terminal
//! (`settings.json`) and iTerm2 (`com.googlecode.iterm2.plist`). Everything
//! else is "off".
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

/// Whether `face` names a Nerd Font (patched fonts say so in the family or
/// PostScript name, e.g. `"JetBrainsMono Nerd Font"`, `"MesloLGS-NF-Regular"`,
/// `"HackNFM-Regular"`).
pub fn is_nerd_font(face: &str) -> bool {
    let trimmed = face.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("nerd font") || lower.contains("nerdfont") {
        return true;
    }
    // Word-delimited NF / NFM / NFP alongside a family name (e.g.
    // "CaskaydiaCove NF", "MesloLGS-NF-Regular", "FiraCode NF Mono").
    let mut token_count = 0usize;
    let mut has_nf_token = false;
    for tok in lower.split(|c: char| c.is_whitespace() || c == '-' || c == '_') {
        if tok.is_empty() {
            continue;
        }
        token_count += 1;
        if matches!(tok, "nf" | "nfm" | "nfp") {
            has_nf_token = true;
        }
    }
    if has_nf_token && token_count >= 2 {
        return true;
    }
    // PostScript camelCase suffix before `-Style` or end (e.g. "HackNF-Regular",
    // "HackNFM-Bold", "JetBrainsMonoNFP-Regular", "JetBrainsMonoNLNF-Regular").
    // Case-sensitive so names like "Inf-Regular" do not match.
    let ps_base = trimmed.split('-').next().unwrap_or("");
    ["NF", "NFM", "NFP"]
        .iter()
        .any(|suf| ps_base.len() > suf.len() && ps_base.ends_with(suf))
}

/// Whether the file lists show icons for `mode`. `env` reads an environment
/// variable, `read` reads a small settings file (`None` when missing or
/// unreadable). `Auto` is on inside Windows Terminal, or inside macOS iTerm2
/// (`TERM_PROGRAM=iTerm.app`) when the active profile uses a Nerd Font.
pub fn resolve(
    mode: IconMode,
    env: &dyn Fn(&str) -> Option<String>,
    read: &dyn Fn(&Path) -> Option<Vec<u8>>,
) -> bool {
    resolve_for(mode, cfg!(target_os = "macos"), env, read)
}

/// [`resolve`] with `is_macos` injected so iTerm2 behavior is testable on every OS.
pub fn resolve_for(
    mode: IconMode,
    is_macos: bool,
    env: &dyn Fn(&str) -> Option<String>,
    read: &dyn Fn(&Path) -> Option<Vec<u8>>,
) -> bool {
    match mode {
        IconMode::Nerd => true,
        IconMode::None => false,
        IconMode::Auto => {
            let set = |k: &str| env(k).filter(|v| !v.is_empty());
            if set("WT_SESSION").is_some() {
                let Some(local) = set("LOCALAPPDATA") else {
                    return false;
                };
                let profile = set("WT_PROFILE_ID");
                return wt_settings_paths(Path::new(&local))
                    .iter()
                    .find_map(|p| read(p).and_then(|b| String::from_utf8(b).ok()))
                    .filter(|text| text.len() <= MAX_SETTINGS_BYTES)
                    .and_then(|text| wt_font_faces(&text, profile.as_deref()))
                    .is_some_and(|faces| faces.iter().any(|f| is_nerd_font(f)));
            }
            if is_macos && set("TERM_PROGRAM").as_deref() == Some("iTerm.app") {
                return resolve_iterm2(&set, read);
            }
            false
        }
    }
}

fn resolve_iterm2(
    set: &dyn Fn(&str) -> Option<String>,
    read: &dyn Fn(&Path) -> Option<Vec<u8>>,
) -> bool {
    let Some(home_str) = set("HOME") else {
        return false;
    };
    let home = Path::new(&home_str);
    let Some(default_bytes) = read(&iterm2_plist_path(home)) else {
        return false;
    };
    if default_bytes.len() > MAX_SETTINGS_BYTES {
        return false;
    }
    let Some(default_prefs) = parse_iterm2_plist(&default_bytes) else {
        return false;
    };
    let active_prefs = match custom_prefs_path(&default_prefs, home) {
        Some(custom_path) => {
            let Some(bytes) = read(&custom_path) else {
                return false;
            };
            if bytes.len() > MAX_SETTINGS_BYTES {
                return false;
            }
            let Some(prefs) = parse_iterm2_plist(&bytes) else {
                return false;
            };
            prefs
        }
        None => default_prefs,
    };
    let profile = set("ITERM_PROFILE");
    select_iterm2_faces(&active_prefs, profile.as_deref())
        .is_some_and(|faces| faces.iter().any(|f| is_nerd_font(f)))
}

/// [`resolve`] against the real environment and file system. Uses
/// `Asks::UNBIDDEN` so FIFOs/special files are refused and cloud placeholders
/// are never downloaded, and reads at most one byte past the limit.
pub fn system_resolve(mode: IconMode) -> bool {
    resolve(mode, &|k| std::env::var(k).ok(), &read_settings_file)
}

fn read_settings_file(p: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let (file, _) = crate::cloud::open_here(p, &crate::cloud::Asks::UNBIDDEN).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

/// Where iTerm2 keeps its preferences plist under `home`.
pub fn iterm2_plist_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Preferences")
        .join("com.googlecode.iterm2.plist")
}

/// The font names iTerm2 uses for profile `profile_name` (from `ITERM_PROFILE`,
/// or the default profile by `Default Bookmark Guid` when `None`) in a binary
/// or XML `com.googlecode.iterm2.plist`. `None` when the plist does not parse
/// or the named profile is not found.
pub fn iterm2_font_faces(plist_bytes: &[u8], profile_name: Option<&str>) -> Option<Vec<String>> {
    let prefs = parse_iterm2_plist(plist_bytes)?;
    select_iterm2_faces(&prefs, profile_name)
}

#[derive(Default)]
struct ItermBookmark {
    guid: Option<String>,
    name: Option<String>,
    normal_font: Option<String>,
    non_ascii_font: Option<String>,
    use_non_ascii: bool,
}

#[derive(Default)]
struct ItermPrefs {
    load_custom: bool,
    custom_folder: Option<String>,
    default_guid: Option<String>,
    bookmarks: Vec<ItermBookmark>,
}

fn custom_prefs_path(prefs: &ItermPrefs, home: &Path) -> Option<PathBuf> {
    if !prefs.load_custom {
        return None;
    }
    let raw = prefs.custom_folder.as_deref()?.trim();
    if raw.is_empty() || raw.contains("://") {
        return None;
    }
    let path = if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else if raw.starts_with('/') {
        PathBuf::from(raw)
    } else {
        return None;
    };
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("plist"))
    {
        Some(path)
    } else {
        Some(path.join("com.googlecode.iterm2.plist"))
    }
}

/// Strip a single trailing numeric point size from an iTerm2 font spec
/// (e.g. `"MesloLGS-NF-Regular 13"` -> `"MesloLGS-NF-Regular"`,
/// `"Menlo-Regular 12.5"` -> `"Menlo-Regular"`).
fn strip_iterm_font_size(spec: &str) -> &str {
    let trimmed = spec.trim();
    if let Some((head, tail)) = trimmed.rsplit_once(char::is_whitespace)
        && is_font_size(tail)
    {
        return head.trim_end();
    }
    trimmed
}

fn is_font_size(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let mut seen_dot = false;
    let mut seen_digit = false;
    for b in s.bytes() {
        match b {
            b'0'..=b'9' => seen_digit = true,
            b'.' if !seen_dot => seen_dot = true,
            _ => return false,
        }
    }
    seen_digit
}

fn bookmark_icon_faces(bookmark: &ItermBookmark) -> Vec<String> {
    // Nerd Font icons are Private Use Area (non-ASCII) glyphs. When "Use a
    // different font for non-ASCII text" is on, iTerm2 renders them with
    // `Non Ascii Font` only; when off, with `Normal Font` only.
    let raw = if bookmark.use_non_ascii {
        bookmark.non_ascii_font.as_deref()
    } else {
        bookmark.normal_font.as_deref()
    };
    let Some(font) = raw else {
        return Vec::new();
    };
    let name = strip_iterm_font_size(font);
    if name.is_empty() {
        Vec::new()
    } else {
        vec![name.to_string()]
    }
}

fn select_iterm2_faces(prefs: &ItermPrefs, profile_name: Option<&str>) -> Option<Vec<String>> {
    match profile_name {
        Some(name) => {
            let mut matches = prefs
                .bookmarks
                .iter()
                .filter(|b| b.name.as_deref() == Some(name));
            let first = matches.next()?;
            let first_faces = bookmark_icon_faces(first);
            let first_nerd = first_faces.iter().any(|f| is_nerd_font(f));
            for other in matches {
                let other_nerd = bookmark_icon_faces(other).iter().any(|f| is_nerd_font(f));
                if other_nerd != first_nerd {
                    return None;
                }
            }
            Some(first_faces)
        }
        None => {
            let guid = prefs.default_guid.as_deref()?;
            let bookmark = prefs.bookmarks.iter().find(|b| {
                b.guid
                    .as_deref()
                    .is_some_and(|g| g.eq_ignore_ascii_case(guid))
            })?;
            Some(bookmark_icon_faces(bookmark))
        }
    }
}

const MAX_PLIST_DEPTH: usize = 32;
const MAX_XML_NODES: usize = 65_536;

fn parse_iterm2_plist(bytes: &[u8]) -> Option<ItermPrefs> {
    if bytes.starts_with(b"bplist00") {
        parse_bplist_iterm2(bytes)
    } else {
        let text = std::str::from_utf8(bytes).ok()?;
        parse_xml_plist_iterm2(text)
    }
}

// --- Apple binary property list (`bplist00`) targeted reader ---

struct Bplist<'a> {
    data: &'a [u8],
    offset_int_size: usize,
    object_ref_size: usize,
    num_objects: usize,
    top_object: usize,
    offset_table_offset: usize,
}

impl<'a> Bplist<'a> {
    fn open(data: &'a [u8]) -> Option<Self> {
        // 8-byte header ("bplist00") + 32-byte trailer minimum
        if data.len() < 40 || !data.starts_with(b"bplist00") {
            return None;
        }
        let trailer = &data[data.len() - 32..];
        let offset_int_size = trailer[6] as usize;
        let object_ref_size = trailer[7] as usize;
        if !matches!(offset_int_size, 1 | 2 | 4 | 8) || !matches!(object_ref_size, 1 | 2 | 4 | 8) {
            return None;
        }
        let num_objects = u64::from_be_bytes(trailer[8..16].try_into().ok()?);
        let top_object = u64::from_be_bytes(trailer[16..24].try_into().ok()?);
        let offset_table_offset = u64::from_be_bytes(trailer[24..32].try_into().ok()?);
        if num_objects == 0 || top_object >= num_objects {
            return None;
        }
        let table_bytes = num_objects.checked_mul(offset_int_size as u64)?;
        let table_end = offset_table_offset.checked_add(table_bytes)?;
        if offset_table_offset < 8 || table_end > (data.len() - 32) as u64 {
            return None;
        }
        Some(Self {
            data,
            offset_int_size,
            object_ref_size,
            num_objects: usize::try_from(num_objects).ok()?,
            top_object: usize::try_from(top_object).ok()?,
            offset_table_offset: usize::try_from(offset_table_offset).ok()?,
        })
    }

    fn read_be_usize(&self, pos: usize, size: usize) -> Option<usize> {
        let slice = self.data.get(pos..pos.checked_add(size)?)?;
        let mut val: u64 = 0;
        for &b in slice {
            val = (val << 8) | u64::from(b);
        }
        usize::try_from(val).ok()
    }

    fn object_offset(&self, idx: usize) -> Option<usize> {
        if idx >= self.num_objects {
            return None;
        }
        let pos = self
            .offset_table_offset
            .checked_add(idx.checked_mul(self.offset_int_size)?)?;
        let off = self.read_be_usize(pos, self.offset_int_size)?;
        if off < 8 || off >= self.offset_table_offset {
            return None;
        }
        Some(off)
    }

    fn read_len(&self, off: usize, info: u8) -> Option<(usize, usize)> {
        if info < 0x0f {
            return Some((info as usize, off.checked_add(1)?));
        }
        let int_marker = *self.data.get(off.checked_add(1)?)?;
        if (int_marker >> 4) != 0x1 {
            return None;
        }
        let pow = int_marker & 0x0f;
        if pow > 3 {
            return None;
        }
        let size = 1usize << pow;
        let len_pos = off.checked_add(2)?;
        let len = self.read_be_usize(len_pos, size)?;
        Some((len, len_pos.checked_add(size)?))
    }

    fn read_bool(&self, idx: usize) -> Option<bool> {
        let off = self.object_offset(idx)?;
        let marker = *self.data.get(off)?;
        match marker {
            0x08 => Some(false),
            0x09 => Some(true),
            _ if (marker >> 4) == 0x1 => {
                let pow = marker & 0x0f;
                if pow > 3 {
                    return None;
                }
                let val = self.read_be_usize(off.checked_add(1)?, 1usize << pow)?;
                Some(val != 0)
            }
            _ => None,
        }
    }

    fn read_string(&self, idx: usize) -> Option<String> {
        let off = self.object_offset(idx)?;
        let marker = *self.data.get(off)?;
        let kind = marker >> 4;
        let info = marker & 0x0f;
        match kind {
            0x5 | 0x7 => {
                let (len, start) = self.read_len(off, info)?;
                let slice = self.data.get(start..start.checked_add(len)?)?;
                Some(String::from_utf8_lossy(slice).into_owned())
            }
            0x6 => {
                let (units, start) = self.read_len(off, info)?;
                let byte_len = units.checked_mul(2)?;
                let slice = self.data.get(start..start.checked_add(byte_len)?)?;
                let iter = slice
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_be_bytes);
                let s: String = char::decode_utf16(iter)
                    .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect();
                Some(s)
            }
            _ => None,
        }
    }

    fn read_array_refs(&self, idx: usize) -> Option<Vec<usize>> {
        let off = self.object_offset(idx)?;
        let marker = *self.data.get(off)?;
        if (marker >> 4) != 0xA {
            return None;
        }
        let (count, start) = self.read_len(off, marker & 0x0f)?;
        let total = count.checked_mul(self.object_ref_size)?;
        let end = start.checked_add(total)?;
        if end > self.offset_table_offset {
            return None;
        }
        let mut refs = Vec::with_capacity(count);
        for i in 0..count {
            let r = self.read_be_usize(start + i * self.object_ref_size, self.object_ref_size)?;
            if r >= self.num_objects {
                return None;
            }
            refs.push(r);
        }
        Some(refs)
    }

    fn read_dict_entries(&self, idx: usize) -> Option<Vec<(usize, usize)>> {
        let off = self.object_offset(idx)?;
        let marker = *self.data.get(off)?;
        if (marker >> 4) != 0xD {
            return None;
        }
        let (count, start) = self.read_len(off, marker & 0x0f)?;
        let half = count.checked_mul(self.object_ref_size)?;
        let vals_start = start.checked_add(half)?;
        let end = vals_start.checked_add(half)?;
        if end > self.offset_table_offset {
            return None;
        }
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let k = self.read_be_usize(start + i * self.object_ref_size, self.object_ref_size)?;
            let v =
                self.read_be_usize(vals_start + i * self.object_ref_size, self.object_ref_size)?;
            if k >= self.num_objects || v >= self.num_objects {
                return None;
            }
            entries.push((k, v));
        }
        Some(entries)
    }
}

fn parse_bplist_iterm2(bytes: &[u8]) -> Option<ItermPrefs> {
    let bp = Bplist::open(bytes)?;
    let root_entries = bp.read_dict_entries(bp.top_object)?;
    let mut prefs = ItermPrefs::default();
    for (k_ref, v_ref) in root_entries {
        let Some(key) = bp.read_string(k_ref) else {
            continue;
        };
        match key.as_str() {
            "LoadPrefsFromCustomFolder" => {
                prefs.load_custom = bp.read_bool(v_ref).unwrap_or(false);
            }
            "PrefsCustomFolder" => {
                prefs.custom_folder = bp.read_string(v_ref);
            }
            "Default Bookmark Guid" => {
                prefs.default_guid = bp.read_string(v_ref);
            }
            "New Bookmarks" => {
                let item_refs = bp.read_array_refs(v_ref)?;
                for item_ref in item_refs {
                    let Some(bm_entries) = bp.read_dict_entries(item_ref) else {
                        continue;
                    };
                    let mut bm = ItermBookmark::default();
                    for (bk, bv) in bm_entries {
                        let Some(bkey) = bp.read_string(bk) else {
                            continue;
                        };
                        match bkey.as_str() {
                            "Guid" => bm.guid = bp.read_string(bv),
                            "Name" => bm.name = bp.read_string(bv),
                            "Normal Font" => bm.normal_font = bp.read_string(bv),
                            "Non Ascii Font" => bm.non_ascii_font = bp.read_string(bv),
                            "Use Non-ASCII Font" => {
                                bm.use_non_ascii = bp.read_bool(bv).unwrap_or(false);
                            }
                            _ => {}
                        }
                    }
                    prefs.bookmarks.push(bm);
                }
            }
            _ => {}
        }
    }
    Some(prefs)
}

// --- Apple XML property list reader ---

enum XmlVal {
    Bool(bool),
    Int(i64),
    Str(String),
    Arr(Vec<XmlVal>),
    Dict(Vec<(String, XmlVal)>),
    Other,
}

impl XmlVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            XmlVal::Str(s) => Some(s),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            XmlVal::Bool(b) => Some(*b),
            XmlVal::Int(n) => Some(*n != 0),
            _ => None,
        }
    }
}

struct XmlParser<'a> {
    src: &'a str,
    pos: usize,
    nodes: usize,
}

impl<'a> XmlParser<'a> {
    fn new(src: &'a str) -> Self {
        let src = src.strip_prefix('\u{feff}').unwrap_or(src);
        Self {
            src,
            pos: 0,
            nodes: 0,
        }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws_and_misc(&mut self) {
        loop {
            let trimmed = self.rest().trim_start();
            self.pos = self.src.len() - trimmed.len();
            if self.rest().starts_with("<!--") {
                if let Some(end) = self.rest().find("-->") {
                    self.pos += end + 3;
                    continue;
                }
                self.pos = self.src.len();
                return;
            }
            if self.rest().starts_with("<?") {
                if let Some(end) = self.rest().find("?>") {
                    self.pos += end + 2;
                    continue;
                }
                self.pos = self.src.len();
                return;
            }
            if self.rest().starts_with("<!") {
                if let Some(end) = self.rest().find('>') {
                    self.pos += end + 1;
                    continue;
                }
                self.pos = self.src.len();
                return;
            }
            break;
        }
    }

    /// Reads the next XML tag `<...>` and returns `(name, is_closing, is_self_closing)`.
    fn next_tag(&mut self) -> Option<(&'a str, bool, bool)> {
        self.skip_ws_and_misc();
        if !self.rest().starts_with('<') {
            return None;
        }
        let end = self.rest().find('>')?;
        let inner = self.rest()[1..end].trim();
        self.pos += end + 1;
        if let Some(name) = inner.strip_prefix('/') {
            let name = name.split_whitespace().next()?;
            Some((name, true, false))
        } else {
            let (body, self_closing) = match inner.strip_suffix('/') {
                Some(b) => (b.trim(), true),
                None => (inner, false),
            };
            let name = body.split_whitespace().next()?;
            Some((name, false, self_closing))
        }
    }

    fn read_text_until_close(&mut self, tag: &str) -> Option<String> {
        let start = self.pos;
        let close = format!("</{tag}>");
        let end = self.rest().find(&close)?;
        let raw = &self.src[start..start + end];
        self.pos += end + close.len();
        Some(unescape_xml(raw))
    }

    fn skip_until_close(&mut self, tag: &str) -> Option<()> {
        let close = format!("</{tag}>");
        let end = self.rest().find(&close)?;
        self.pos += end + close.len();
        Some(())
    }

    fn parse_value(&mut self, depth: usize) -> Option<XmlVal> {
        if depth > MAX_PLIST_DEPTH || self.nodes >= MAX_XML_NODES {
            return None;
        }
        self.nodes += 1;
        let (tag, is_close, self_closing) = self.next_tag()?;
        if is_close {
            return None;
        }
        self.parse_value_after_open(tag, self_closing, depth)
    }

    fn parse_value_after_open(
        &mut self,
        tag: &str,
        self_closing: bool,
        depth: usize,
    ) -> Option<XmlVal> {
        match tag {
            "true" => {
                if !self_closing {
                    self.skip_until_close("true")?;
                }
                Some(XmlVal::Bool(true))
            }
            "false" => {
                if !self_closing {
                    self.skip_until_close("false")?;
                }
                Some(XmlVal::Bool(false))
            }
            "string" => {
                if self_closing {
                    Some(XmlVal::Str(String::new()))
                } else {
                    Some(XmlVal::Str(self.read_text_until_close("string")?))
                }
            }
            "integer" => {
                if self_closing {
                    Some(XmlVal::Other)
                } else {
                    let text = self.read_text_until_close("integer")?;
                    Some(
                        text.trim()
                            .parse::<i64>()
                            .map_or(XmlVal::Other, XmlVal::Int),
                    )
                }
            }
            "real" | "date" | "data" => {
                if !self_closing {
                    self.skip_until_close(tag)?;
                }
                Some(XmlVal::Other)
            }
            "array" => {
                if self_closing {
                    return Some(XmlVal::Arr(Vec::new()));
                }
                let mut items = Vec::new();
                loop {
                    let (t, is_close, sc) = self.next_tag()?;
                    if is_close {
                        if t == "array" {
                            return Some(XmlVal::Arr(items));
                        }
                        return None;
                    }
                    if depth + 1 > MAX_PLIST_DEPTH || self.nodes >= MAX_XML_NODES {
                        return None;
                    }
                    self.nodes += 1;
                    items.push(self.parse_value_after_open(t, sc, depth + 1)?);
                }
            }
            "dict" => {
                if self_closing {
                    return Some(XmlVal::Dict(Vec::new()));
                }
                let mut entries = Vec::new();
                loop {
                    let (t, is_close, sc) = self.next_tag()?;
                    if is_close {
                        if t == "dict" {
                            return Some(XmlVal::Dict(entries));
                        }
                        return None;
                    }
                    if t != "key" {
                        return None;
                    }
                    let key = if sc {
                        String::new()
                    } else {
                        self.read_text_until_close("key")?
                    };
                    let val = self.parse_value(depth + 1)?;
                    entries.push((key, val));
                }
            }
            _ => None,
        }
    }
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        if let Some(semi) = rest.bytes().take(12).position(|b| b == b';') {
            let entity = &rest[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
    }
    out.push_str(rest);
    out
}

fn parse_xml_plist_iterm2(text: &str) -> Option<ItermPrefs> {
    let mut p = XmlParser::new(text);
    let (tag, is_close, self_closing) = p.next_tag()?;
    if tag != "plist" || is_close || self_closing {
        return None;
    }
    let XmlVal::Dict(entries) = p.parse_value(0)? else {
        return None;
    };
    let mut prefs = ItermPrefs::default();
    for (key, val) in entries {
        match key.as_str() {
            "LoadPrefsFromCustomFolder" => {
                prefs.load_custom = val.as_bool().unwrap_or(false);
            }
            "PrefsCustomFolder" => {
                prefs.custom_folder = val.as_str().map(str::to_string);
            }
            "Default Bookmark Guid" => {
                prefs.default_guid = val.as_str().map(str::to_string);
            }
            "New Bookmarks" => {
                let XmlVal::Arr(items) = val else {
                    return None;
                };
                for item in items {
                    let XmlVal::Dict(bm_entries) = item else {
                        continue;
                    };
                    let mut bm = ItermBookmark::default();
                    for (bk, bv) in bm_entries {
                        match bk.as_str() {
                            "Guid" => bm.guid = bv.as_str().map(str::to_string),
                            "Name" => bm.name = bv.as_str().map(str::to_string),
                            "Normal Font" => bm.normal_font = bv.as_str().map(str::to_string),
                            "Non Ascii Font" => {
                                bm.non_ascii_font = bv.as_str().map(str::to_string);
                            }
                            "Use Non-ASCII Font" => {
                                bm.use_non_ascii = bv.as_bool().unwrap_or(false);
                            }
                            _ => {}
                        }
                    }
                    prefs.bookmarks.push(bm);
                }
            }
            _ => {}
        }
    }
    Some(prefs)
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
        assert!(resolve(IconMode::Auto, &env, &|_: &Path| Some(
            t.as_bytes().to_vec()
        )));
        let plain = wt_text("Cascadia Code, Segoe UI Emoji");
        assert!(!resolve(IconMode::Auto, &env, &|_: &Path| Some(
            plain.as_bytes().to_vec()
        )));
    }

    #[test]
    fn an_oversized_settings_file_means_off() {
        let env = env_of(&[("WT_SESSION", "x"), ("LOCALAPPDATA", "L")]);
        let mut big = wt_text("X Nerd Font");
        big.push_str(&" ".repeat(MAX_SETTINGS_BYTES));
        assert!(!resolve(IconMode::Auto, &env, &|_: &Path| Some(
            big.as_bytes().to_vec()
        )));
        // right at the limit still reads
        let mut ok = wt_text("X Nerd Font");
        ok.push_str(&" ".repeat(MAX_SETTINGS_BYTES - ok.len()));
        assert_eq!(ok.len(), MAX_SETTINGS_BYTES);
        assert!(resolve(IconMode::Auto, &env, &|_: &Path| Some(
            ok.as_bytes().to_vec()
        )));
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
            "MesloLGS-NF-Regular",
            "MesloLGS-NF-Bold-Italic",
            "HackNF-Regular",
            "HackNFM-Regular",
            "HackNFP-Regular",
            "JetBrainsMonoNF-Regular",
            "JetBrainsMonoNFM-BoldItalic",
            "JetBrainsMonoNLNF-Regular",
            "JetBrainsMonoNerdFont-Regular",
            "SymbolsNerdFontMono-Regular",
            "D2CodingLigatureNerdFontMono-Regular",
        ] {
            assert!(is_nerd_font(n), "{n}");
        }
        for n in [
            "Cascadia Mono",
            "D2Coding",
            "Consolas",
            "",
            "Inf Sans",
            "Inf-Regular",
            "NFL Gothic",
            "NF",
            "Monaco",
            "Menlo-Regular",
            "SFMono-Regular",
            "MesloLGMDZForPowerline-Regular",
            "FiraCode-Regular",
            "Hack-Regular",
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
        let nerd_file = |_: &Path| Some(wt_text("D2KodingLigature Nerd Font Mono").into_bytes());
        let plain_file = |_: &Path| Some(wt_text("Cascadia Mono").into_bytes());
        let no_file = |_: &Path| None;
        assert!(resolve(IconMode::Auto, &wt, &nerd_file));
        assert!(!resolve(IconMode::Auto, &wt, &plain_file));
        assert!(!resolve(IconMode::Auto, &wt, &no_file));
        assert!(!resolve(IconMode::Auto, &wt, &|_: &Path| Some(
            b"garbage".to_vec()
        )));
        // not Windows Terminal or iTerm2: off, and the file is not even read
        let none = env_of(&[("LOCALAPPDATA", "L")]);
        let boom = |_: &Path| -> Option<Vec<u8>> { panic!("must not read") };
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
                Some(wt_text("Preview Nerd Font").into_bytes())
            } else if s.contains("Windows Terminal/") {
                Some(wt_text("Cascadia Mono").into_bytes())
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
        let read = |_: &Path| Some(text.as_bytes().to_vec());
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

    /// Minimal test-only bplist00 encoder so binary plist tests run on every OS.
    enum Bp {
        Bool(bool),
        Int(u64),
        Str(String),
        Arr(Vec<Bp>),
        Dict(Vec<(String, Bp)>),
    }

    fn encode_bplist(root: &Bp) -> Vec<u8> {
        let mut objects: Vec<Vec<u8>> = Vec::new();
        fn write_len(buf: &mut Vec<u8>, tag: u8, n: usize) {
            if n < 15 {
                buf.push((tag << 4) | (n as u8));
            } else {
                buf.push((tag << 4) | 0x0f);
                if n <= u8::MAX as usize {
                    buf.push(0x10);
                    buf.push(n as u8);
                } else if n <= u16::MAX as usize {
                    buf.push(0x11);
                    buf.extend_from_slice(&(n as u16).to_be_bytes());
                } else {
                    buf.push(0x12);
                    buf.extend_from_slice(&(n as u32).to_be_bytes());
                }
            }
        }
        fn push(node: &Bp, objects: &mut Vec<Vec<u8>>) -> usize {
            let idx = objects.len();
            objects.push(Vec::new());
            let mut buf = Vec::new();
            match node {
                Bp::Bool(false) => buf.push(0x08),
                Bp::Bool(true) => buf.push(0x09),
                Bp::Int(v) => {
                    buf.push(0x13);
                    buf.extend_from_slice(&v.to_be_bytes());
                }
                Bp::Str(s) => {
                    if s.is_ascii() {
                        write_len(&mut buf, 0x5, s.len());
                        buf.extend_from_slice(s.as_bytes());
                    } else {
                        let units: Vec<u16> = s.encode_utf16().collect();
                        write_len(&mut buf, 0x6, units.len());
                        for u in units {
                            buf.extend_from_slice(&u.to_be_bytes());
                        }
                    }
                }
                Bp::Arr(items) => {
                    let refs: Vec<usize> = items.iter().map(|it| push(it, objects)).collect();
                    write_len(&mut buf, 0xA, refs.len());
                    for r in refs {
                        buf.extend_from_slice(&(r as u16).to_be_bytes());
                    }
                }
                Bp::Dict(entries) => {
                    let mut krefs = Vec::with_capacity(entries.len());
                    let mut vrefs = Vec::with_capacity(entries.len());
                    for (k, v) in entries {
                        krefs.push(push(&Bp::Str(k.clone()), objects));
                        vrefs.push(push(v, objects));
                    }
                    write_len(&mut buf, 0xD, entries.len());
                    for r in krefs.into_iter().chain(vrefs) {
                        buf.extend_from_slice(&(r as u16).to_be_bytes());
                    }
                }
            }
            objects[idx] = buf;
            idx
        }

        let top = push(root, &mut objects);
        let mut out = b"bplist00".to_vec();
        let mut offsets = Vec::with_capacity(objects.len());
        for obj in &objects {
            offsets.push(out.len() as u32);
            out.extend_from_slice(obj);
        }
        let offset_table_offset = out.len() as u64;
        for off in &offsets {
            out.extend_from_slice(&off.to_be_bytes());
        }
        // 32-byte trailer: 6 unused, offset_int_size=4, object_ref_size=2,
        // num_objects, top_object, offset_table_offset
        out.extend_from_slice(&[0u8; 6]);
        out.push(4);
        out.push(2);
        out.extend_from_slice(&(objects.len() as u64).to_be_bytes());
        out.extend_from_slice(&(top as u64).to_be_bytes());
        out.extend_from_slice(&offset_table_offset.to_be_bytes());
        out
    }

    fn iterm2_xml_plist() -> Vec<u8> {
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Default Bookmark Guid</key>
  <string>AAA-111</string>
  <key>New Bookmarks</key>
  <array>
    <dict>
      <key>Guid</key>
      <string>AAA-111</string>
      <key>Name</key>
      <string>Default</string>
      <key>Normal Font</key>
      <string>MesloLGS-NF-Regular 13</string>
      <key>Use Non-ASCII Font</key>
      <false/>
      <key>Non Ascii Font</key>
      <string>Monaco 12</string>
    </dict>
    <dict>
      <key>Guid</key>
      <string>BBB-222</string>
      <key>Name</key>
      <string>Plain &amp; Clean</string>
      <key>Normal Font</key>
      <string>Menlo-Regular 12.5</string>
      <key>Use Non-ASCII Font</key>
      <false/>
      <key>Non Ascii Font</key>
      <string>HackNFM-Regular 12</string>
    </dict>
    <dict>
      <key>Guid</key>
      <string>CCC-333</string>
      <key>Name</key>
      <string>Split</string>
      <key>Normal Font</key>
      <string>Menlo-Regular 13</string>
      <key>Use Non-ASCII Font</key>
      <true/>
      <key>Non Ascii Font</key>
      <string>SymbolsNerdFontMono-Regular 13</string>
    </dict>
  </array>
</dict>
</plist>"#
            .as_bytes()
            .to_vec()
    }

    #[test]
    fn iterm2_plist_path_lives_in_macos_preferences() {
        let p = iterm2_plist_path(Path::new("/Users/me"));
        assert_eq!(
            p,
            PathBuf::from("/Users/me/Library/Preferences/com.googlecode.iterm2.plist")
        );
    }

    #[test]
    fn iterm2_xml_plist_extracts_fonts_by_profile_and_non_ascii_flag() {
        let xml = iterm2_xml_plist();
        // Default via Default Bookmark Guid when profile_name is None
        assert_eq!(
            iterm2_font_faces(&xml, None).as_deref(),
            Some(&["MesloLGS-NF-Regular".to_string()][..])
        );
        // Named profile with Use Non-ASCII Font = false ignores Non Ascii Font
        assert_eq!(
            iterm2_font_faces(&xml, Some("Plain & Clean")).as_deref(),
            Some(&["Menlo-Regular".to_string()][..])
        );
        // Named profile with Use Non-ASCII Font = true uses ONLY Non Ascii Font
        assert_eq!(
            iterm2_font_faces(&xml, Some("Split")).as_deref(),
            Some(&["SymbolsNerdFontMono-Regular".to_string()][..])
        );
        // Unknown profile name returns None (does not guess Default)
        assert_eq!(iterm2_font_faces(&xml, Some("Missing")), None);
    }

    #[test]
    fn iterm2_non_ascii_on_with_plain_non_ascii_font_stays_off_and_unknown_or_ambiguous_profile_is_none()
     {
        // MUST 1: Normal = HackNFM, Use Non-ASCII Font = true, Non Ascii Font = Monaco -> ONLY Monaco (off!)
        let plist = encode_bplist(&Bp::Dict(vec![
            (
                "Default Bookmark Guid".into(),
                Bp::Str("MISSING-GUID".into()),
            ),
            (
                "New Bookmarks".into(),
                Bp::Arr(vec![
                    Bp::Dict(vec![
                        ("Guid".into(), Bp::Str("AAA".into())),
                        ("Name".into(), Bp::Str("Mixed".into())),
                        ("Normal Font".into(), Bp::Str("HackNFM-Regular 13".into())),
                        ("Use Non-ASCII Font".into(), Bp::Bool(true)),
                        ("Non Ascii Font".into(), Bp::Str("Monaco 12".into())),
                    ]),
                    Bp::Dict(vec![
                        ("Guid".into(), Bp::Str("BBB".into())),
                        ("Name".into(), Bp::Str("DupDisagree".into())),
                        ("Normal Font".into(), Bp::Str("HackNFM-Regular 13".into())),
                    ]),
                    Bp::Dict(vec![
                        ("Guid".into(), Bp::Str("CCC".into())),
                        ("Name".into(), Bp::Str("DupDisagree".into())),
                        ("Normal Font".into(), Bp::Str("Monaco 12".into())),
                    ]),
                    Bp::Dict(vec![
                        ("Guid".into(), Bp::Str("DDD".into())),
                        ("Name".into(), Bp::Str("DupAgree".into())),
                        ("Normal Font".into(), Bp::Str("HackNFM-Regular 13".into())),
                    ]),
                    Bp::Dict(vec![
                        ("Guid".into(), Bp::Str("EEE".into())),
                        ("Name".into(), Bp::Str("DupAgree".into())),
                        (
                            "Normal Font".into(),
                            Bp::Str("MesloLGS-NF-Regular 13".into()),
                        ),
                    ]),
                ]),
            ),
        ]));
        assert_eq!(
            iterm2_font_faces(&plist, Some("Mixed")).as_deref(),
            Some(&["Monaco".to_string()][..])
        );
        let env_mixed = env_of(&[
            ("TERM_PROGRAM", "iTerm.app"),
            ("HOME", "/Users/me"),
            ("ITERM_PROFILE", "Mixed"),
        ]);
        assert!(!resolve_for(IconMode::Auto, true, &env_mixed, &|_| Some(
            plist.clone()
        )));

        // MUST 2: Default Bookmark Guid not in plist (dynamic profile) -> None (never falls back to first bookmark)
        assert_eq!(iterm2_font_faces(&plist, None), None);
        // MUST 2: Duplicate profile names that disagree -> None; duplicate names that agree -> Some
        assert_eq!(iterm2_font_faces(&plist, Some("DupDisagree")), None);
        assert!(iterm2_font_faces(&plist, Some("DupAgree")).is_some());
    }

    #[test]
    fn iterm2_binary_plist_handles_ascii_utf16_and_integer_booleans() {
        let plist = encode_bplist(&Bp::Dict(vec![
            ("Default Bookmark Guid".into(), Bp::Str("AAA-111".into())),
            (
                "New Bookmarks".into(),
                Bp::Arr(vec![
                    Bp::Dict(vec![
                        ("Guid".into(), Bp::Str("aaa-111".into())),
                        ("Name".into(), Bp::Str("Default".into())),
                        ("Normal Font".into(), Bp::Str("HackNFM-Regular 13".into())),
                        ("Use Non-ASCII Font".into(), Bp::Bool(false)),
                        ("Non Ascii Font".into(), Bp::Str("Monaco 12".into())),
                    ]),
                    Bp::Dict(vec![
                        ("Guid".into(), Bp::Str("bbb-222".into())),
                        ("Name".into(), Bp::Str("개발".into())),
                        ("Normal Font".into(), Bp::Str("Menlo-Regular 13".into())),
                        ("Use Non-ASCII Font".into(), Bp::Int(1)),
                        (
                            "Non Ascii Font".into(),
                            Bp::Str("D2CodingLigatureNerdFontMono-Regular 13".into()),
                        ),
                    ]),
                ]),
            ),
        ]));
        // case-insensitive Default Bookmark Guid
        assert_eq!(
            iterm2_font_faces(&plist, None).as_deref(),
            Some(&["HackNFM-Regular".to_string()][..])
        );
        // UTF-16BE Korean profile name + integer boolean 1 -> ONLY Non Ascii Font
        assert_eq!(
            iterm2_font_faces(&plist, Some("개발")).as_deref(),
            Some(&["D2CodingLigatureNerdFontMono-Regular".to_string()][..])
        );
    }

    #[test]
    fn iterm2_malformed_and_cyclic_bplist_never_panics() {
        assert_eq!(iterm2_font_faces(b"", None), None);
        assert_eq!(iterm2_font_faces(b"not a plist", None), None);
        assert_eq!(iterm2_font_faces(b"bplist00truncated", None), None);
        // SMALL 9: Real cycle inside "New Bookmarks":
        // obj 0: root dict { obj 1 ("New Bookmarks") => obj 2 (array) }
        // obj 2: array [ obj 3 (dict) ]
        // obj 3: dict { obj 4 ("Name") => obj 3 (self cycle!) }
        let mut cyc = b"bplist00".to_vec();
        let mut offs = Vec::new();
        // obj 0: dict (1 entry: key=1, val=2)
        offs.push(cyc.len() as u8);
        cyc.extend_from_slice(&[0xD1, 0x01, 0x02]);
        // obj 1: ASCII string "New Bookmarks" (13 bytes)
        offs.push(cyc.len() as u8);
        cyc.push(0x5D);
        cyc.extend_from_slice(b"New Bookmarks");
        // obj 2: array (1 item: ref 3)
        offs.push(cyc.len() as u8);
        cyc.extend_from_slice(&[0xA1, 0x03]);
        // obj 3: dict (1 entry: key=4, val=3 -> cycle inside bookmark!)
        offs.push(cyc.len() as u8);
        cyc.extend_from_slice(&[0xD1, 0x04, 0x03]);
        // obj 4: ASCII string "Name" (4 bytes)
        offs.push(cyc.len() as u8);
        cyc.push(0x54);
        cyc.extend_from_slice(b"Name");

        let off_table = cyc.len() as u64;
        cyc.extend_from_slice(&offs);
        cyc.extend_from_slice(&[0u8; 6]);
        cyc.push(1); // offset_int_size
        cyc.push(1); // object_ref_size
        cyc.extend_from_slice(&(offs.len() as u64).to_be_bytes());
        cyc.extend_from_slice(&0u64.to_be_bytes()); // top_object
        cyc.extend_from_slice(&off_table.to_be_bytes());
        assert_eq!(iterm2_font_faces(&cyc, None), None);
    }

    #[test]
    fn resolve_detects_iterm2_profiles_and_session_env() {
        let plist = iterm2_xml_plist();
        let read = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            if s.ends_with("/Library/Preferences/com.googlecode.iterm2.plist") {
                Some(plist.clone())
            } else {
                None
            }
        };
        // Default profile (MesloLGS-NF-Regular) -> on (macOS)
        let on = env_of(&[
            ("TERM_PROGRAM", "iTerm.app"),
            ("HOME", "/Users/me"),
            ("ITERM_PROFILE", "Default"),
        ]);
        assert!(resolve_for(IconMode::Auto, true, &on, &read));
        // SMALL 7: non-macOS stays off even with iTerm2 env vars
        assert!(!resolve_for(IconMode::Auto, false, &on, &read));

        // Plain profile (Menlo, Use Non-ASCII Font = false even though Non Ascii Font is HackNFM) -> off
        let plain = env_of(&[
            ("TERM_PROGRAM", "iTerm.app"),
            ("HOME", "/Users/me"),
            ("ITERM_PROFILE", "Plain & Clean"),
        ]);
        assert!(!resolve_for(IconMode::Auto, true, &plain, &read));

        // Split profile (Menlo + Use Non-ASCII Font = true + SymbolsNerdFontMono) -> on
        let split = env_of(&[
            ("TERM_PROGRAM", "iTerm.app"),
            ("HOME", "/Users/me"),
            ("ITERM_PROFILE", "Split"),
        ]);
        assert!(resolve_for(IconMode::Auto, true, &split, &read));

        // MUST 3: inherited ITERM_SESSION_ID in tmux / VS Code / WezTerm stays off
        let boom = |_: &Path| -> Option<Vec<u8>> { panic!("must not read") };
        for prog in ["tmux", "vscode", "WezTerm"] {
            let pairs = [
                ("TERM_PROGRAM", prog),
                ("ITERM_SESSION_ID", "w0t0p0:1234"),
                ("HOME", "/Users/me"),
            ];
            let inherited = env_of(&pairs);
            assert!(!resolve_for(IconMode::Auto, true, &inherited, &boom));
        }

        // Apple Terminal -> off, and does not even read plist
        let apple_term = env_of(&[("TERM_PROGRAM", "Apple_Terminal"), ("HOME", "/Users/me")]);
        assert!(!resolve_for(IconMode::Auto, true, &apple_term, &boom));

        // Missing HOME -> off
        let no_home = env_of(&[("TERM_PROGRAM", "iTerm.app")]);
        assert!(!resolve_for(IconMode::Auto, true, &no_home, &boom));
    }

    #[test]
    fn resolve_follows_iterm2_custom_prefs_folder_and_ignores_urls() {
        let main_local = encode_bplist(&Bp::Dict(vec![
            ("LoadPrefsFromCustomFolder".into(), Bp::Bool(true)),
            (
                "PrefsCustomFolder".into(),
                Bp::Str("~/dotfiles/iterm".into()),
            ),
            ("Default Bookmark Guid".into(), Bp::Str("AAA".into())),
            (
                "New Bookmarks".into(),
                Bp::Arr(vec![Bp::Dict(vec![
                    ("Guid".into(), Bp::Str("AAA".into())),
                    ("Name".into(), Bp::Str("Default".into())),
                    ("Normal Font".into(), Bp::Str("Monaco 12".into())),
                ])]),
            ),
        ]));
        let custom_plist = encode_bplist(&Bp::Dict(vec![
            ("Default Bookmark Guid".into(), Bp::Str("AAA".into())),
            (
                "New Bookmarks".into(),
                Bp::Arr(vec![Bp::Dict(vec![
                    ("Guid".into(), Bp::Str("AAA".into())),
                    ("Name".into(), Bp::Str("Default".into())),
                    (
                        "Normal Font".into(),
                        Bp::Str("JetBrainsMonoNF-Regular 13".into()),
                    ),
                ])]),
            ),
        ]));
        let env = env_of(&[("TERM_PROGRAM", "iTerm.app"), ("HOME", "/Users/me")]);
        let read = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            if s == "/Users/me/Library/Preferences/com.googlecode.iterm2.plist" {
                Some(main_local.clone())
            } else if s == "/Users/me/dotfiles/iterm/com.googlecode.iterm2.plist" {
                Some(custom_plist.clone())
            } else {
                None
            }
        };
        assert!(resolve_for(IconMode::Auto, true, &env, &read));

        // URL and relative custom prefs must never be read as a path
        for bad_custom in ["https://example.com/iterm", "relative/iterm", "./iterm"] {
            let main_bad = encode_bplist(&Bp::Dict(vec![
                ("LoadPrefsFromCustomFolder".into(), Bp::Bool(true)),
                ("PrefsCustomFolder".into(), Bp::Str(bad_custom.into())),
                ("Default Bookmark Guid".into(), Bp::Str("AAA".into())),
                (
                    "New Bookmarks".into(),
                    Bp::Arr(vec![Bp::Dict(vec![
                        ("Guid".into(), Bp::Str("AAA".into())),
                        ("Name".into(), Bp::Str("Default".into())),
                        ("Normal Font".into(), Bp::Str("Monaco 12".into())),
                    ])]),
                ),
            ]));
            let read_bad = |p: &Path| {
                let s = p.to_string_lossy().replace('\\', "/");
                assert!(
                    s == "/Users/me/Library/Preferences/com.googlecode.iterm2.plist",
                    "must not read URL or relative custom prefs path: {s}"
                );
                Some(main_bad.clone())
            };
            assert!(!resolve_for(IconMode::Auto, true, &env, &read_bad));
        }
    }

    #[test]
    fn resolve_rejects_oversized_iterm2_plist() {
        let env = env_of(&[("TERM_PROGRAM", "iTerm.app"), ("HOME", "/Users/me")]);
        let mut big = iterm2_xml_plist();
        big.resize(MAX_SETTINGS_BYTES + 1, b' ');
        assert!(!resolve_for(IconMode::Auto, true, &env, &|_: &Path| Some(
            big.clone()
        )));
    }

    #[test]
    fn iterm2_bplist_extended_lengths_and_custom_folder_fallbacks() {
        // Root dict with >15 entries exercises bplist00 0x0f extended length encoding
        let mut entries: Vec<(String, Bp)> = (0..16)
            .map(|i| (format!("ExtraKey{i:02}"), Bp::Int(i)))
            .collect();
        entries.push(("LoadPrefsFromCustomFolder".into(), Bp::Int(1)));
        entries.push(("PrefsCustomFolder".into(), Bp::Str("/missing/dir".into())));
        entries.push(("Default Bookmark Guid".into(), Bp::Str("AAA".into())));
        entries.push((
            "New Bookmarks".into(),
            Bp::Arr(vec![Bp::Dict(vec![
                ("Guid".into(), Bp::Str("AAA".into())),
                ("Name".into(), Bp::Str("Default".into())),
                (
                    "Normal Font".into(),
                    Bp::Str("JetBrainsMonoNerdFont-Regular 13".into()),
                ),
            ])]),
        ));
        let main = encode_bplist(&Bp::Dict(entries));
        let env = env_of(&[("TERM_PROGRAM", "iTerm.app"), ("HOME", "/Users/me")]);

        // Missing/unreadable custom folder file fails closed (does not fall
        // back to the default plist, which may name a different font).
        let read_missing = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            if s == "/Users/me/Library/Preferences/com.googlecode.iterm2.plist" {
                Some(main.clone())
            } else {
                None
            }
        };
        assert!(!resolve_for(IconMode::Auto, true, &env, &read_missing));

        // Oversized custom plist fails closed (does not fall back)
        let read_oversized = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            if s == "/Users/me/Library/Preferences/com.googlecode.iterm2.plist" {
                Some(main.clone())
            } else if s == "/missing/dir/com.googlecode.iterm2.plist" {
                Some(vec![b' '; MAX_SETTINGS_BYTES + 1])
            } else {
                None
            }
        };
        assert!(!resolve_for(IconMode::Auto, true, &env, &read_oversized));
    }

    #[test]
    fn wt_non_utf8_first_settings_falls_through_to_next_path() {
        let paths = wt_settings_paths(Path::new("/local"));
        let env = env_of(&[("WT_SESSION", "1"), ("LOCALAPPDATA", "/local")]);
        let good = br#"{"profiles":{"defaults":{"font":{"face":"CaskaydiaCove NF"}}}}"#.to_vec();
        let read = |p: &Path| {
            if p == paths[0] {
                Some(vec![0xFF, 0xFE, 0x00, 0x80])
            } else if p == paths[1] {
                Some(good.clone())
            } else {
                None
            }
        };
        assert!(resolve_for(IconMode::Auto, false, &env, &read));
    }

    #[test]
    fn unescape_xml_is_linear_on_damaged_1mib_ampersands() {
        let damaged = "&".repeat(MAX_SETTINGS_BYTES);
        let t0 = std::time::Instant::now();
        let out = unescape_xml(&damaged);
        assert_eq!(out.len(), damaged.len());
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(20),
            "unescape_xml must not be quadratic on damaged '&' input"
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_settings_file_refuses_fifo_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let fifo = tmp.path().join("com.googlecode.iterm2.plist");
        let c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read_settings_file(&fifo));
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("read_settings_file hung on FIFO");
        assert!(got.is_none());
    }
}
