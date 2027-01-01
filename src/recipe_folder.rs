//! The recipes of a folder (HDIR-572, docs/recipes.md §7): what its
//! `.hdir-recipe.toml` says is somebody else's code until the person has read
//! all of it and allowed it. It is read once: what is shown, allowed and run
//! is that. Blocking, for a worker.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::checksum::Sha256;
use crate::dialog::cell_unsafe;
use crate::i18n::t;
use crate::plugin::approval::RECIPES;
use crate::recipes::{Entry, Problem, parse_folder};
use crate::search_view::is_unsafe;

/// Seen only from the folder that it is in.
pub const FOLDER_FILE: &str = ".hdir-recipe.toml";

/// More than this nobody reads before saying yes.
const MOST: u64 = 64 * 1024;

/// The file as it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub folder: PathBuf,
    pub text: String,
    /// The hash of its bytes.
    print: String,
}

/// What `folder` has; `None`: no such file.
pub fn read(folder: &Path) -> Result<Option<Text>, String> {
    let file = folder.join(FOLDER_FILE);
    match std::fs::metadata(&file) {
        Err(e) if crate::config::no_file(&file, &e) => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(_) => {}
    }
    // (a FIFO in its place holds up nobody)
    let from = crate::archive_io::open_regular(&file)?;
    let mut bytes = Vec::new();
    (from.take(MOST + 1).read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MOST {
        let most = MOST / 1024;
        return Err(crate::tr!(
            "{most} KiB보다 커서 읽지 않음",
            "larger than {most} KiB: not read"
        ));
    }
    let mut sha = Sha256::new();
    sha.update(&bytes);
    let text = String::from_utf8(bytes)
        .map_err(|_| t("UTF-8 글자가 아님", "it is not UTF-8 text").to_string())?;
    Ok(Some(Text {
        folder: folder.to_path_buf(),
        text,
        print: sha.finalize_hex(),
    }))
}

/// What a folder has, as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Here {
    /// No file, or no folder to look in.
    Nothing,
    /// There is one that cannot be read.
    Unread(String),
    File(Found),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub text: Arc<Text>,
    pub allowed: bool,
    /// Why no yes counts, not even one that was given.
    pub distrust: Option<String>,
    pub entries: Result<Vec<Entry>, Problem>,
}

/// Read what `folder` has and whether it was allowed.
pub fn look(folder: &Path, config_dir: &Path) -> Here {
    let text = match read(folder) {
        Ok(Some(text)) => text,
        Ok(None) => return Here::Nothing,
        Err(why) => return Here::Unread(why),
    };
    Here::File(Found {
        allowed: text.allowed(config_dir),
        distrust: RECIPES.usable(config_dir).err(),
        entries: parse_folder(&text.text, folder),
        text: Arc::new(text),
    })
}

/// `c` shows nothing, or looks like a space and is none. More than what a
/// name in a list is cleaned of: an emoji there may have its U+FE0F.
/// (Unicode's Default_Ignorable_Code_Point and White_Space.)
fn is_unseen(c: char) -> bool {
    c.is_whitespace() && c != ' '
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFF8}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

impl Text {
    pub fn file(&self) -> PathBuf {
        self.folder.join(FOLDER_FILE)
    }

    /// Whether just this, in this folder, was allowed.
    pub fn allowed(&self, config_dir: &Path) -> bool {
        RECIPES.approved(config_dir, &self.folder, &self.print)
    }

    pub fn allow(&self, config_dir: &Path) -> Result<(), String> {
        RECIPES.remember(config_dir, &self.folder, &self.print)
    }

    /// Take back the yes to the folder.
    pub fn forbid(&self, config_dir: &Path) -> Result<(), String> {
        RECIPES.forget(config_dir, &self.folder)
    }

    /// Its lines as they are shown: a character that is not seen, or makes a
    /// line look like another, is written out. With each, whether it has one.
    pub fn lines(&self) -> Vec<(String, bool)> {
        let line = |line: &str| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let (mut shown, mut odd) = (String::with_capacity(line.len()), false);
            for g in line.graphemes(true) {
                // drawn as one: in no cell at all, or more than there is room for
                let hides = !matches!(g.width(), 1..=4) || g.chars().count() > 6;
                for c in g.chars() {
                    if c == '\t' {
                        shown.push_str("    ");
                    } else if hides || is_unsafe(c) || cell_unsafe(c) || is_unseen(c) {
                        shown.extend(c.escape_default());
                        odd = true;
                    } else {
                        shown.push(c);
                    }
                }
            }
            (shown, odd)
        };
        let text = self.text.strip_suffix('\n').unwrap_or(&self.text);
        text.split('\n').map(line).collect()
    }
}

#[cfg(test)]
#[path = "recipe_folder_tests.rs"]
mod tests;
