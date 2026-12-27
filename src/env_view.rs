//! Dedicated `.env` tool window (`HDIR-439`): view, filter, reveal/hide, add,
//! edit, delete, toggle comment, and safely copy values without ever leaving
//! secret values in status lines, debug output, or failure logs.
//!
//! All disk reads and writes run on worker threads via [`EnvRunner`].

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::env_run::{ContentHash, EnvFileEntry, EnvRunner, EnvSnapshot, WriteError, Written};
use crate::envfile::{EnvDoc, LineKind, MASK, is_valid_key, way_out};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::spots;
use crate::theme::Theme;
use crate::toolwin::{self, HintKey};
use crate::ui::fit_width;

/// What a write did, for the status line (names the key only, never the value).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Add,
    Edit,
    ToggleOn,
    ToggleOff,
    Delete,
}

impl Verb {
    pub fn done(self, key: &str) -> String {
        let key = sanitize(key);
        match self {
            Verb::Add => crate::tr!(".env 추가함: {key}", "Added to .env: {key}"),
            Verb::Edit => crate::tr!(".env 저장함: {key}", "Saved in .env: {key}"),
            Verb::ToggleOn => crate::tr!(".env 활성화함: {key}", "Enabled in .env: {key}"),
            Verb::ToggleOff => crate::tr!(".env 주석 처리함: {key}", "Commented in .env: {key}"),
            Verb::Delete => crate::tr!(".env 삭제함: {key}", "Deleted from .env: {key}"),
        }
    }
}

/// One pending write to disk. `Debug` intentionally omits `new_bytes` so
/// secrets never reach debug logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub expected: Option<ContentHash>,
    pub new_bytes: Vec<u8>,
    pub verb: Verb,
    pub key: String,
}

impl std::fmt::Debug for Change {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Change")
            .field("path", &self.path)
            .field("verb", &self.verb)
            .field("key", &self.key)
            .finish()
    }
}

/// Confirmation prompt payload before deleting an entry (never includes value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteAsk {
    pub change: Change,
    pub message: Vec<String>,
}

/// Completed background write. (No `Debug`: `bytes` hold the secrets.)
pub struct Done {
    pub path: PathBuf,
    pub verb: Verb,
    pub key: String,
    /// What was to be written; empty when the worker died.
    pub bytes: Vec<u8>,
    pub result: Result<Written, WriteError>,
}

/// A write under way.
pub struct PendingWrite {
    rx: Receiver<Done>,
    path: PathBuf,
    verb: Verb,
    key: String,
}

impl PendingWrite {
    /// Its end, once: also that of a worker that died without a word.
    pub fn poll(&self) -> Option<Done> {
        match self.rx.try_recv() {
            Ok(done) => Some(done),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Done {
                path: self.path.clone(),
                verb: self.verb,
                key: self.key.clone(),
                bytes: Vec::new(),
                result: Err(WriteError::Io(
                    t("저장 작업이 중단됨", "The save was cut off").into(),
                )),
            }),
        }
    }
}

/// Result of a background discovery + file read.
struct Loaded {
    files: Vec<EnvFileEntry>,
    tab: usize,
    snapshot: Result<EnvSnapshot, String>,
}

/// What the app must do after a key press in [`EnvPane`].
#[derive(Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    OpenForm(EnvForm),
    AskDelete(DeleteAsk),
    Copy(String),
    Notice(String),
}

/// (`Copy` holds a value: it is not printed.)
impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Outcome::None => f.write_str("None"),
            Outcome::Close => f.write_str("Close"),
            Outcome::OpenForm(form) => f.debug_tuple("OpenForm").field(form).finish(),
            Outcome::AskDelete(ask) => f.debug_tuple("AskDelete").field(ask).finish(),
            Outcome::Copy(_) => f.write_str("Copy"),
            Outcome::Notice(msg) => f.debug_tuple("Notice").field(msg).finish(),
        }
    }
}

/// Which input box is focused in [`EnvForm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Key,
    Value,
}

/// Inline modal form for adding or editing a `.env` entry.
#[derive(Clone, PartialEq, Eq)]
pub struct EnvForm {
    /// Item index in `EnvDoc::items` when editing; `None` when adding.
    pub item_idx: Option<usize>,
    pub file_name: String,
    pub key: String,
    pub key_cursor: usize,
    pub value: String,
    pub value_cursor: usize,
    pub field: Field,
    pub error: Option<String>,
    pub saving: bool,
}

impl std::fmt::Debug for EnvForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvForm")
            .field("item_idx", &self.item_idx)
            .field("file_name", &self.file_name)
            .field("key", &self.key)
            .field("field", &self.field)
            .finish()
    }
}

/// Outcome of a key press inside [`EnvForm`].
#[derive(Clone, PartialEq, Eq)]
pub enum FormEvent {
    Stay,
    Cancel,
    Submit {
        item_idx: Option<usize>,
        key: String,
        value: String,
    },
}

impl std::fmt::Debug for FormEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FormEvent::Stay => f.write_str("Stay"),
            FormEvent::Cancel => f.write_str("Cancel"),
            FormEvent::Submit { item_idx, key, .. } => f
                .debug_struct("Submit")
                .field("item_idx", item_idx)
                .field("key", key)
                .finish(),
        }
    }
}

impl EnvForm {
    pub fn add(file_name: impl Into<String>) -> Self {
        Self {
            item_idx: None,
            file_name: file_name.into(),
            key: String::new(),
            key_cursor: 0,
            value: String::new(),
            value_cursor: 0,
            field: Field::Key,
            error: None,
            saving: false,
        }
    }

    pub fn edit(file_name: impl Into<String>, item_idx: usize, key: &str, value: &str) -> Self {
        Self {
            item_idx: Some(item_idx),
            file_name: file_name.into(),
            key: key.to_string(),
            key_cursor: key.chars().count(),
            value: value.to_string(),
            value_cursor: value.chars().count(),
            field: Field::Value,
            error: None,
            saving: false,
        }
    }

    fn active_mut(&mut self) -> (&mut String, &mut usize) {
        match self.field {
            Field::Key => (&mut self.key, &mut self.key_cursor),
            Field::Value => (&mut self.value, &mut self.value_cursor),
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> FormEvent {
        if self.saving {
            return if key.code == KeyCode::Esc {
                FormEvent::Cancel
            } else {
                FormEvent::Stay
            };
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => return FormEvent::Cancel,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down => {
                self.field = match self.field {
                    Field::Key => Field::Value,
                    Field::Value => Field::Key,
                };
            }
            KeyCode::Enter => {
                let trimmed = self.key.trim();
                if !is_valid_key(trimmed) {
                    self.error = Some(if trimmed.is_empty() {
                        t("키 이름을 입력하세요", "Enter a key name").to_string()
                    } else {
                        t(
                            "키는 영문·숫자·밑줄(_)만 가능 (숫자 시작 불가)",
                            "Key: ASCII letters, digits, or _ (no leading digit)",
                        )
                        .to_string()
                    });
                    self.field = Field::Key;
                    return FormEvent::Stay;
                }
                return FormEvent::Submit {
                    item_idx: self.item_idx,
                    key: trimmed.to_string(),
                    value: self.value.clone(),
                };
            }
            KeyCode::Left => {
                let (_, cur) = self.active_mut();
                *cur = cur.saturating_sub(1);
            }
            KeyCode::Right => {
                let (buf, cur) = self.active_mut();
                let len = buf.chars().count();
                *cur = (*cur + 1).min(len);
            }
            KeyCode::Home => {
                let (_, cur) = self.active_mut();
                *cur = 0;
            }
            KeyCode::End => {
                let (buf, cur) = self.active_mut();
                *cur = buf.chars().count();
            }
            KeyCode::Backspace => {
                let (buf, cur) = self.active_mut();
                if *cur > 0 {
                    *cur -= 1;
                    if let Some((b, _)) = buf.char_indices().nth(*cur) {
                        buf.remove(b);
                    }
                    self.error = None;
                }
            }
            KeyCode::Delete => {
                let (buf, cur) = self.active_mut();
                if let Some((b, _)) = buf.char_indices().nth(*cur) {
                    buf.remove(b);
                    self.error = None;
                }
            }
            KeyCode::Char('u') if ctrl && !alt => {
                let (buf, cur) = self.active_mut();
                buf.clear();
                *cur = 0;
                self.error = None;
            }
            KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                let (buf, cur) = self.active_mut();
                let byte = buf.char_indices().nth(*cur).map_or(buf.len(), |(b, _)| b);
                buf.insert(byte, c);
                *cur += 1;
                self.error = None;
            }
            _ => {}
        }
        FormEvent::Stay
    }
}

/// Message shown while a background save is still in flight.
pub fn busy() -> &'static str {
    t("저장 중입니다…", "Saving…")
}

/// Whether a screen of this size has room for the fields of [`EnvForm`].
pub fn form_fits(width: u16, height: u16) -> bool {
    width >= 20 && height >= 7
}

/// State of the `.env` tool window.
pub struct EnvPane {
    pub full: bool,
    pub dir: PathBuf,
    files: Vec<EnvFileEntry>,
    tab: usize,
    snapshot: Option<EnvSnapshot>,
    doc: EnvDoc,
    duplicates: HashSet<String>,
    pub cursor: usize,
    pub scroll: usize,
    rows: usize,
    pub filter: String,
    pub typing: bool,
    reveal_all: bool,
    revealed_item: Option<usize>,
    load_rx: Option<Receiver<Loaded>>,
    write_rx: Option<PendingWrite>,
    /// The rows are not (or no longer) those of the file: no row is acted on.
    stale: bool,
    /// Other content has come than was there.
    replaced: bool,
    error: Option<String>,
    runner: Arc<dyn EnvRunner>,
}

impl EnvPane {
    pub fn open(dir: PathBuf, runner: Arc<dyn EnvRunner>) -> Self {
        let mut pane = Self {
            full: false,
            dir,
            files: Vec::new(),
            tab: 0,
            snapshot: None,
            doc: EnvDoc::parse(""),
            duplicates: HashSet::new(),
            cursor: 0,
            scroll: 0,
            rows: 10,
            filter: String::new(),
            typing: false,
            reveal_all: false,
            revealed_item: None,
            load_rx: None,
            write_rx: None,
            stale: false,
            replaced: false,
            error: None,
            runner,
        };
        pane.start_load(None);
        pane
    }

    pub fn loading(&self) -> bool {
        self.load_rx.is_some()
    }

    pub fn busy(&self) -> bool {
        self.write_rx.is_some()
    }

    pub fn typing(&self) -> bool {
        self.typing
    }

    pub fn take_write(&mut self) -> Option<PendingWrite> {
        self.write_rx.take()
    }

    pub fn current_file_name(&self) -> String {
        self.files
            .get(self.tab)
            .map(|f| f.name.clone())
            .or_else(|| self.snapshot.as_ref().map(|s| s.name.clone()))
            .unwrap_or_else(|| ".env".into())
    }

    pub fn current_path(&self) -> PathBuf {
        self.files
            .get(self.tab)
            .map(|f| f.path.clone())
            .or_else(|| self.snapshot.as_ref().map(|s| s.path.clone()))
            .unwrap_or_else(|| self.dir.join(".env"))
    }

    fn is_secret_current(&self) -> bool {
        self.snapshot
            .as_ref()
            .map(|s| s.is_secret)
            .or_else(|| self.files.get(self.tab).map(|f| f.is_secret))
            .unwrap_or(true)
    }

    /// Whether other content has come since this was asked last.
    pub fn take_replaced(&mut self) -> bool {
        std::mem::take(&mut self.replaced)
    }

    /// Read anew, when the rows may be those of the file no longer.
    pub fn start_load(&mut self, prefer_name: Option<String>) {
        self.stale = true;
        self.load(prefer_name);
    }

    /// Read anew after a save of our own: the rows are right meanwhile.
    pub fn refresh(&mut self) {
        self.load(Some(self.current_file_name()));
    }

    /// Start async discovery + read; preserves `prefer_name` if still present.
    fn load(&mut self, prefer_name: Option<String>) {
        let dir = self.dir.clone();
        let runner = Arc::clone(&self.runner);
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("hdir-env-read".into())
            .spawn(move || {
                let loaded = match runner.discover(&dir) {
                    Ok(files) => {
                        let tab = prefer_name
                            .as_deref()
                            .and_then(|n| files.iter().position(|f| f.name == n))
                            .unwrap_or(0);
                        let path = files
                            .get(tab)
                            .map(|f| f.path.clone())
                            .unwrap_or_else(|| dir.join(".env"));
                        let snapshot = runner.read(&path);
                        Loaded {
                            files,
                            tab,
                            snapshot,
                        }
                    }
                    Err(e) => Loaded {
                        files: Vec::new(),
                        tab: 0,
                        snapshot: Err(e),
                    },
                };
                let _ = tx.send(loaded);
            });
        self.load_rx = Some(rx);
    }

    fn reload(&mut self) {
        let name = self.current_file_name();
        self.error = None;
        self.start_load(Some(name));
    }

    fn switch_tab(&mut self, delta: isize) {
        if self.files.len() <= 1 {
            return;
        }
        let n = self.files.len() as isize;
        let next = (self.tab as isize + delta).rem_euclid(n) as usize;
        if next == self.tab {
            return;
        }
        self.tab = next;
        self.forget();
        self.error = None;
        self.cursor = 0;
        self.scroll = 0;
        let name = self.files[next].name.clone();
        self.start_load(Some(name));
    }

    /// Drop all that was read.
    fn forget(&mut self) {
        self.doc = EnvDoc::parse("");
        self.duplicates.clear();
        self.snapshot = None;
        self.reveal_all = false;
        self.revealed_item = None;
    }

    /// The file could not be read.
    fn fail(&mut self, why: String) {
        self.forget();
        self.replaced = true;
        self.error = Some(why);
    }

    fn show(&mut self, snap: EnvSnapshot) {
        if self
            .snapshot
            .as_ref()
            .is_none_or(|old| old.path != snap.path || old.text != snap.text)
        {
            self.replaced = true;
            self.revealed_item = None;
        }
        self.doc = EnvDoc::parse(&snap.text);
        self.duplicates = self.doc.duplicate_keys();
        self.snapshot = Some(snap);
        self.error = None;
        self.clamp_cursor();
    }

    /// The end of a write of our own: what was written is what is there now.
    fn saved(&mut self, done: &Done) {
        let Ok(written) = &done.result else {
            return;
        };
        if let Some(snap) = self.snapshot.as_mut().filter(|s| s.path == done.path) {
            snap.text = String::from_utf8_lossy(&done.bytes).into_owned();
            snap.base_hash = Some(written.hash);
            snap.exists = true;
            self.doc = EnvDoc::parse(&snap.text);
            self.duplicates = self.doc.duplicate_keys();
            if done.verb == Verb::Delete {
                // (the lines below it have moved up)
                self.revealed_item = None;
            }
            self.clamp_cursor();
        }
        self.refresh();
    }

    /// Poll background load and write workers. Returns `(changed, completed_write)`.
    pub fn tick(&mut self) -> (bool, Option<Done>) {
        let mut changed = false;
        if let Some(rx) = &self.load_rx {
            match rx.try_recv() {
                Ok(loaded) => {
                    self.load_rx = None;
                    self.stale = false;
                    self.files = loaded.files;
                    self.tab = loaded.tab;
                    match loaded.snapshot {
                        Ok(snap) => self.show(snap),
                        Err(e) => self.fail(e),
                    }
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    self.load_rx = None;
                    self.stale = false;
                    self.fail(t("읽기 중단됨", "Read aborted").to_string());
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let done = self.write_rx.as_ref().and_then(PendingWrite::poll);
        if let Some(done) = &done {
            self.write_rx = None;
            self.saved(done);
            changed = true;
        }
        (changed, done)
    }

    /// Indices into `self.doc.items` shown in the table (entries, disabled
    /// entries, and invalid lines, filtered by key name).
    pub fn visible_items(&self) -> Vec<usize> {
        let q = self.filter.to_lowercase();
        let secret = self.is_secret_current();
        self.doc
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let show = match item {
                    LineKind::Entry { key, value, .. } | LineKind::Disabled { key, value, .. } => {
                        if q.is_empty() {
                            true
                        } else if secret {
                            // Never search hidden secret values!
                            key.to_lowercase().contains(&q)
                        } else {
                            key.to_lowercase().contains(&q) || value.to_lowercase().contains(&q)
                        }
                    }
                    LineKind::Invalid { .. } => q.is_empty(),
                    LineKind::Blank { .. } | LineKind::Comment { .. } => false,
                };
                show.then_some(i)
            })
            .collect()
    }

    fn clamp_cursor(&mut self) {
        let len = self.visible_items().len();
        if len == 0 {
            self.cursor = 0;
            self.scroll = 0;
        } else {
            self.cursor = self.cursor.min(len - 1);
        }
    }

    fn current_item_index(&self) -> Option<usize> {
        self.visible_items().get(self.cursor).copied()
    }

    fn base_hash(&self) -> Option<ContentHash> {
        self.snapshot.as_ref().and_then(|s| s.base_hash)
    }

    pub fn start_write(&mut self, change: Change) -> bool {
        if self.write_rx.is_some() {
            return false;
        }
        let runner = Arc::clone(&self.runner);
        let (tx, rx) = mpsc::channel();
        let pending = PendingWrite {
            rx,
            path: change.path.clone(),
            verb: change.verb,
            key: change.key.clone(),
        };
        let _ = std::thread::Builder::new()
            .name("hdir-env-write".into())
            .spawn(move || {
                let result = runner.write(&change.path, change.expected, &change.new_bytes);
                let _ = tx.send(Done {
                    path: change.path,
                    verb: change.verb,
                    key: change.key,
                    bytes: change.new_bytes,
                    result,
                });
            });
        self.write_rx = Some(pending);
        true
    }

    /// Build a [`Change`] from submitting [`EnvForm`]; `None`: nothing is new.
    pub fn build_form_change(
        &self,
        item_idx: Option<usize>,
        key: &str,
        value: &str,
    ) -> Result<Option<Change>, String> {
        if let Some(why) = self.why_not_ready() {
            return Err(why);
        }
        let mut next = self.doc.clone();
        let verb = match item_idx {
            Some(idx) => {
                next.update_entry(idx, key, value)?;
                Verb::Edit
            }
            None => {
                next.add_entry(key, value)?;
                Verb::Add
            }
        };
        if next == self.doc {
            return Ok(None);
        }
        Ok(Some(Change {
            path: self.current_path(),
            expected: self.base_hash(),
            new_bytes: next.serialize().into_bytes(),
            verb,
            key: key.to_string(),
        }))
    }

    /// Handle a key press inside the `.env` window.
    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let plain = !ctrl && !alt;

        if self.typing {
            if toolwin::end_typing(&mut self.typing, key.code) {
                return Outcome::None;
            }
            if self.typing {
                match key.code {
                    KeyCode::Esc => {
                        self.typing = false;
                        self.filter.clear();
                        self.clamp_cursor();
                        return Outcome::None;
                    }
                    KeyCode::Enter => {
                        self.typing = false;
                        return Outcome::None;
                    }
                    KeyCode::Backspace => {
                        self.filter.pop();
                        self.clamp_cursor();
                        return Outcome::None;
                    }
                    KeyCode::Char('u') if ctrl && !alt => {
                        self.filter.clear();
                        self.clamp_cursor();
                        return Outcome::None;
                    }
                    KeyCode::Char(c) if plain && !c.is_control() => {
                        self.filter.push(c);
                        self.clamp_cursor();
                        return Outcome::None;
                    }
                    _ => return Outcome::None,
                }
            }
        }

        // Pane command keys run before the panel keymap so vim single-letter
        // panel bindings (`v`, `y`, `e`, `a`, `d`, `r`) keep their `.env` role.
        if plain && let Some(out) = self.command_key(key.code) {
            return out;
        }

        // Standard movement and toggle/close via panel keymap (arrows, PageUp/Down,
        // Home/End, vim j/k/g/G/Ctrl+D/Ctrl+U, F10, custom Action::Env).
        if let Some(action) = km.lookup(Context::Panel, &key)
            && let Some(out) = self.act_if_handled(action)
        {
            return out;
        }

        if let KeyCode::Char(c) = key.code
            && plain
            && !c.is_control()
        {
            return Outcome::Notice(toolwin::no_such_key(c));
        }
        Outcome::None
    }

    /// Why no row can be acted on just now.
    fn not_ready(&self) -> Option<Outcome> {
        self.why_not_ready().map(Outcome::Notice)
    }

    fn why_not_ready(&self) -> Option<String> {
        if self.stale {
            return Some(t("읽는 중…", "Loading…").to_string());
        }
        self.error.clone()
    }

    fn add_form(&self) -> Outcome {
        if self.busy() {
            return Outcome::Notice(busy().into());
        }
        if let Some(why) = self.not_ready() {
            return why;
        }
        match self.doc.add_refusal() {
            Some(why) => Outcome::Notice(why),
            None => Outcome::OpenForm(EnvForm::add(self.current_file_name())),
        }
    }

    fn command_key(&mut self, code: KeyCode) -> Option<Outcome> {
        let out = match code {
            KeyCode::Esc => {
                if !self.filter.is_empty() {
                    self.filter.clear();
                    self.clamp_cursor();
                    Outcome::None
                } else {
                    Outcome::Close
                }
            }
            KeyCode::Char('q') => Outcome::Close,
            KeyCode::Char('f') => {
                self.full = !self.full;
                Outcome::None
            }
            KeyCode::Char('/') => {
                self.typing = true;
                Outcome::None
            }
            KeyCode::Char('r') | KeyCode::F(5) => {
                self.reload();
                Outcome::None
            }
            KeyCode::Char('[') => {
                self.switch_tab(-1);
                Outcome::None
            }
            KeyCode::Char(']') => {
                self.switch_tab(1);
                Outcome::None
            }
            KeyCode::Char('v') => self.toggle_reveal_one(),
            KeyCode::Char('V') => self.toggle_reveal_all(),
            KeyCode::Char('a') | KeyCode::F(7) => self.add_form(),
            KeyCode::Char('e') | KeyCode::Enter | KeyCode::F(4) => self.open_edit_form(),
            KeyCode::Char('t' | ' ') | KeyCode::F(2) => self.toggle_comment_current(),
            KeyCode::Char('d') | KeyCode::F(8) | KeyCode::Delete => self.ask_delete_current(),
            KeyCode::Char('y') => self.copy_current(false),
            KeyCode::Char('Y') => self.copy_current(true),
            _ => return None,
        };
        Some(out)
    }

    pub fn act(&mut self, action: Action) -> Outcome {
        self.act_if_handled(action).unwrap_or(Outcome::None)
    }

    fn act_if_handled(&mut self, action: Action) -> Option<Outcome> {
        let len = self.visible_items().len();
        let last = len.saturating_sub(1);
        let page = self.rows.max(1);
        match action {
            Action::CursorUp => self.cursor = self.cursor.saturating_sub(1),
            Action::CursorDown => self.cursor = (self.cursor + 1).min(last),
            Action::PageUp => self.cursor = self.cursor.saturating_sub(page),
            Action::PageDown => self.cursor = (self.cursor + page).min(last),
            Action::Home => self.cursor = 0,
            Action::End => self.cursor = last,
            Action::Enter => return Some(self.open_edit_form()),
            Action::Filter => self.typing = true,
            Action::Quit | Action::Env => return Some(Outcome::Close),
            Action::Cancel => {
                if !self.filter.is_empty() {
                    self.filter.clear();
                    self.clamp_cursor();
                } else {
                    return Some(Outcome::Close);
                }
            }
            _ => return None,
        }
        Some(Outcome::None)
    }

    fn toggle_reveal_one(&mut self) -> Outcome {
        if !self.is_secret_current() {
            return Outcome::Notice(
                t(
                    "템플릿 파일은 이미 원문이 보임",
                    "Template file is already plain",
                )
                .into(),
            );
        }
        let Some(idx) = self.current_item_index() else {
            return Outcome::None;
        };
        if self.revealed_item == Some(idx) {
            self.revealed_item = None;
        } else {
            self.revealed_item = Some(idx);
        }
        Outcome::None
    }

    fn toggle_reveal_all(&mut self) -> Outcome {
        if !self.is_secret_current() {
            return Outcome::Notice(
                t(
                    "템플릿 파일은 이미 원문이 보임",
                    "Template file is already plain",
                )
                .into(),
            );
        }
        self.reveal_all = !self.reveal_all;
        if !self.reveal_all {
            self.revealed_item = None;
        }
        Outcome::None
    }

    fn open_edit_form(&self) -> Outcome {
        if self.busy() {
            return Outcome::Notice(busy().into());
        }
        if let Some(why) = self.not_ready() {
            return why;
        }
        let Some(idx) = self.current_item_index() else {
            return Outcome::None;
        };
        if let Some(why) = self.doc.edit_refusal(idx) {
            return Outcome::Notice(why);
        }
        match &self.doc.items[idx] {
            LineKind::Entry { key, value, .. } | LineKind::Disabled { key, value, .. } => {
                Outcome::OpenForm(EnvForm::edit(self.current_file_name(), idx, key, value))
            }
            LineKind::Invalid { .. } => {
                let out = way_out();
                Outcome::Notice(crate::tr!(
                    "해석할 수 없는 줄: {out}",
                    "Unparseable line: {out}"
                ))
            }
            _ => Outcome::None,
        }
    }

    fn toggle_comment_current(&mut self) -> Outcome {
        if self.busy() {
            return Outcome::Notice(busy().into());
        }
        if let Some(why) = self.not_ready() {
            return why;
        }
        let Some(idx) = self.current_item_index() else {
            return Outcome::None;
        };
        let key = match &self.doc.items[idx] {
            LineKind::Entry { key, .. } | LineKind::Disabled { key, .. } => key.clone(),
            _ => {
                return Outcome::Notice(
                    t("주석 전환할 수 없는 줄임", "Cannot toggle comment here").into(),
                );
            }
        };
        let mut next = self.doc.clone();
        let active = match next.toggle_comment(idx) {
            Ok(a) => a,
            Err(e) => return Outcome::Notice(e),
        };
        let verb = if active {
            Verb::ToggleOn
        } else {
            Verb::ToggleOff
        };
        let change = Change {
            path: self.current_path(),
            expected: self.base_hash(),
            new_bytes: next.serialize().into_bytes(),
            verb,
            key,
        };
        if !self.start_write(change) {
            return Outcome::Notice(busy().into());
        }
        Outcome::None
    }

    fn ask_delete_current(&self) -> Outcome {
        if self.busy() {
            return Outcome::Notice(busy().into());
        }
        if let Some(why) = self.not_ready() {
            return why;
        }
        let Some(idx) = self.current_item_index() else {
            return Outcome::None;
        };
        let label = match &self.doc.items[idx] {
            LineKind::Entry { key, .. } | LineKind::Disabled { key, .. } => key.clone(),
            LineKind::Invalid { .. } => t("해석 불가 줄", "unparseable line").to_string(),
            _ => return Outcome::None,
        };
        let mut next = self.doc.clone();
        if let Err(why) = next.remove_item(idx) {
            return Outcome::Notice(why);
        }
        let file = sanitize(&self.current_file_name());
        let safe_label = sanitize(&label);
        let message = vec![crate::tr!(
            "{file}에서 {safe_label} 항목을 지울까요?",
            "Delete {safe_label} from {file}?"
        )];
        Outcome::AskDelete(DeleteAsk {
            change: Change {
                path: self.current_path(),
                expected: self.base_hash(),
                new_bytes: next.serialize().into_bytes(),
                verb: Verb::Delete,
                key: label,
            },
            message,
        })
    }

    fn copy_current(&self, with_key: bool) -> Outcome {
        if let Some(why) = self.not_ready() {
            return why;
        }
        let Some(idx) = self.current_item_index() else {
            return Outcome::None;
        };
        match &self.doc.items[idx] {
            LineKind::Entry { key, value, .. } | LineKind::Disabled { key, value, .. } => {
                let text = if with_key {
                    format!("{key}={value}")
                } else {
                    value.clone()
                };
                Outcome::Copy(text)
            }
            _ => Outcome::Notice(t("복사할 변수가 아님", "Not a variable entry").into()),
        }
    }

    fn is_revealed(&self, item_idx: usize) -> bool {
        !self.is_secret_current() || self.reveal_all || self.revealed_item == Some(item_idx)
    }
}

/// Bottom-bar hint for the `.env` window, prioritizing essential keys on narrow widths.
pub fn hint(width: usize, menu: Option<char>) -> String {
    let mut items: Vec<HintKey> = vec![
        (0, "Esc".into(), t("닫기", "close")),
        (1, "v".into(), t("보기", "show")),
        (2, "a".into(), t("추가", "add")),
        (3, "e".into(), t("수정", "edit")),
        (4, "d".into(), t("삭제", "del")),
        (5, "t".into(), t("주석", "toggle")),
        (6, "y".into(), t("복사", "copy")),
        (7, "/".into(), t("거르기", "filter")),
        (8, "[]".into(), t("파일", "files")),
        (9, "f".into(), t("전체", "full")),
    ];
    if let Some(m) = menu {
        items.push((10, m.to_string(), t("메뉴", "menu")));
    }
    toolwin::hint_line(&items, width, width < 55)
}

/// Render the `.env` tool window into `area`.
pub fn render(frame: &mut Frame, area: Rect, pane: &mut EnvPane, theme: &Theme, hint: &str) {
    if area.width < 3 || area.height < 3 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let accent = Style::default().fg(theme.title).bg(theme.bg);
    let sel = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    let dim = Style::default().fg(theme.hidden).bg(theme.bg);
    let warn = Style::default().fg(theme.error).bg(theme.bg);

    let file = sanitize(&pane.current_file_name());
    let title = if pane.loading() {
        crate::tr!(" .env: {file} (읽는 중…) ", " .env: {file} (loading…) ")
    } else if pane.busy() {
        crate::tr!(" .env: {file} (저장 중…) ", " .env: {file} (saving…) ")
    } else if !pane.filter.is_empty() {
        let f = sanitize(&pane.filter);
        format!(" .env: {file} · /{f} ")
    } else {
        format!(" .env: {file} ")
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(Span::styled(title, accent))
        .title_bottom(Span::styled(format!(" {hint} "), accent))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let w = inner.width as usize;
    let mut y = inner.y;

    // File tabs row when multiple `.env*` files exist
    if pane.files.len() > 1 && inner.height >= 3 {
        let mut spans = Vec::new();
        let mut used = 0usize;
        for (i, f) in pane.files.iter().enumerate() {
            let label = if i == pane.tab {
                format!("[{}]", sanitize(&f.name))
            } else {
                sanitize(&f.name)
            };
            let need = label.width() + usize::from(used > 0);
            if used + need > w && used > 0 {
                break;
            }
            if used > 0 {
                spans.push(Span::styled(" ", base));
                used += 1;
            }
            let st = if i == pane.tab {
                accent.add_modifier(Modifier::BOLD)
            } else {
                dim
            };
            let piece = fit_width(&label, w.saturating_sub(used))
                .trim_end()
                .to_string();
            used += piece.width();
            spans.push(Span::styled(piece, st));
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(base),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }

    // Reserve last row for filter input when typing
    let filter_row = pane.typing && inner.bottom().saturating_sub(y) >= 2;
    let list_h = inner
        .bottom()
        .saturating_sub(y)
        .saturating_sub(u16::from(filter_row));
    let list_area = Rect::new(inner.x, y, inner.width, list_h);
    pane.rows = usize::from(list_h).max(1);

    let visible = pane.visible_items();
    if visible.is_empty() {
        pane.cursor = 0;
        pane.scroll = 0;
        let msg = if let Some(e) = &pane.error {
            crate::tr!("오류: {}", "Error: {}", sanitize(e))
        } else if pane.loading() {
            t("읽는 중…", "Loading…").to_string()
        } else if !pane.filter.is_empty() {
            t("일치하는 키가 없음", "No matching keys").to_string()
        } else if pane.snapshot.as_ref().is_some_and(|s| !s.exists) {
            t(
                ".env 파일이 없음 (a로 새 항목 추가)",
                "No .env file yet (press a to add)",
            )
            .to_string()
        } else {
            t("항목 없음 (a로 추가)", "No entries (press a to add)").to_string()
        };
        frame.render_widget(
            Paragraph::new(Line::styled(fit_width(&msg, w), dim)).style(base),
            list_area,
        );
    } else {
        pane.cursor = pane.cursor.min(visible.len() - 1);
        pane.scroll = crate::ui::visible_offset(pane.cursor, pane.scroll, pane.rows);
        spots::note_lines(list_area, pane.scroll, pane.cursor, visible.len());

        // Column sizing: prioritize readable key names even at 38 inner cols
        let badge_w = 2usize;
        let avail = w.saturating_sub(badge_w);
        let (key_w, val_w) = if avail < 14 {
            (avail, 0)
        } else if avail <= 44 {
            // 38 inner cols -> avail=36 -> val_w=10 (fits 8-col mask), key_w=25!
            let vw = 10.min(avail / 3).max(8);
            (avail.saturating_sub(vw + 1), vw)
        } else {
            let kw = (avail * 2 / 5).clamp(24, 38);
            (kw, avail.saturating_sub(kw + 1))
        };

        let mut lines = Vec::with_capacity(pane.rows);
        for (row_idx, &item_idx) in visible.iter().enumerate().skip(pane.scroll).take(pane.rows) {
            let is_cur = row_idx == pane.cursor;
            let revealed = pane.is_revealed(item_idx);
            let (badge, key_text, val_text, badge_st, key_st, val_st) =
                match &pane.doc.items[item_idx] {
                    LineKind::Entry {
                        key,
                        value,
                        unclosed,
                        ..
                    } => {
                        let is_dup = pane.duplicates.contains(key) || *unclosed;
                        let b = if is_dup { "! " } else { "  " };
                        let v = if value.is_empty() {
                            String::new()
                        } else if revealed {
                            sanitize(value)
                        } else {
                            MASK.to_string()
                        };
                        (
                            b,
                            sanitize(key),
                            v,
                            if is_cur {
                                sel
                            } else if is_dup {
                                warn
                            } else {
                                base
                            },
                            if is_cur { sel } else { base },
                            if is_cur {
                                sel
                            } else if revealed {
                                base
                            } else {
                                dim
                            },
                        )
                    }
                    LineKind::Disabled { key, value, .. } => {
                        let v = if value.is_empty() {
                            String::new()
                        } else if revealed {
                            sanitize(value)
                        } else {
                            MASK.to_string()
                        };
                        (
                            "# ",
                            sanitize(key),
                            v,
                            if is_cur { sel } else { dim },
                            if is_cur { sel } else { dim },
                            if is_cur { sel } else { dim },
                        )
                    }
                    LineKind::Invalid { raw, .. } => {
                        let label = if revealed {
                            sanitize(raw)
                        } else {
                            t("(해석 불가 줄)", "(unparseable)").to_string()
                        };
                        (
                            "! ",
                            label,
                            if revealed {
                                String::new()
                            } else {
                                MASK.to_string()
                            },
                            if is_cur { sel } else { warn },
                            if is_cur { sel } else { warn },
                            if is_cur { sel } else { dim },
                        )
                    }
                    _ => continue,
                };

            let mut spans = vec![
                Span::styled(badge, badge_st),
                Span::styled(fit_width(&key_text, key_w), key_st),
            ];
            if val_w > 0 {
                spans.push(Span::styled(" ", if is_cur { sel } else { base }));
                spans.push(Span::styled(fit_width(&val_text, val_w), val_st));
            }
            lines.push(Line::from(spans));
        }
        frame.render_widget(Paragraph::new(lines).style(base), list_area);
    }

    if filter_row {
        let fy = inner.bottom() - 1;
        let prompt = "/";
        let room = w.saturating_sub(prompt.len() + 1);
        let tail = crate::ui::tail_width(&pane.filter, room);
        let line = Line::from(vec![
            Span::styled(prompt, accent),
            Span::styled(tail, base),
            Span::styled("▏", base.add_modifier(Modifier::RAPID_BLINK)),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(base),
            Rect::new(inner.x, fy, inner.width, 1),
        );
    }
}

/// Render [`EnvForm`] as a centered modal box over the current screen.
pub fn render_form(frame: &mut Frame, form: &EnvForm, theme: &Theme) {
    let area = frame.area();
    let w = (area.width.saturating_sub(4)).clamp(30.min(area.width), 64.min(area.width));
    let h = (if form.error.is_some() { 8 } else { 7 }).min(area.height);
    if w < 10 || h < 5 {
        return;
    }
    let rect = crate::dialog::centered(area, w, h);
    let base = Style::default().fg(theme.dialog_fg).bg(theme.dialog_bg);
    let accent = Style::default().fg(theme.title).bg(theme.dialog_bg);
    let warn = Style::default().fg(theme.error).bg(theme.dialog_bg);
    let active = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);

    let file = sanitize(&form.file_name);
    let title = match form.item_idx {
        Some(_) => crate::tr!(" .env 수정 ({file}) ", " Edit .env ({file}) "),
        None => crate::tr!(" .env 추가 ({file}) ", " Add to .env ({file}) "),
    };
    let footer = t(
        " Tab 이동 · Enter 저장 · Esc 취소 ",
        " Tab switch · Enter save · Esc cancel ",
    );
    spots::note_modal();
    crate::dialog::clear(frame, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(accent)
        .title(Span::styled(title, accent))
        .title_bottom(Span::styled(footer, accent))
        .style(base);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let iw = inner.width as usize;

    let draw_field =
        |label: &str, text: &str, cursor: usize, focused: bool| -> (Line<'static>, Option<u16>) {
            let lw = label.width();
            let avail = iw.saturating_sub(lw + 1);
            let start = crate::dialog::input_window_start(text, cursor, avail);
            let shown: String = text.chars().skip(start).collect();
            let before: usize = text
                .chars()
                .skip(start)
                .take(cursor.saturating_sub(start))
                .map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0))
                .sum();
            let st = if focused { active } else { base };
            let line = Line::from(vec![
                Span::styled(label.to_string(), if focused { accent } else { base }),
                Span::styled(" ", base),
                Span::styled(fit_width(&shown, avail), st),
            ]);
            let caret = focused.then_some((lw + 1 + before).min(iw.saturating_sub(1)) as u16);
            (line, caret)
        };

    let (k_line, k_caret) = draw_field(
        "KEY  ",
        &form.key,
        form.key_cursor,
        form.field == Field::Key,
    );
    let (v_line, v_caret) = draw_field(
        "VALUE",
        &form.value,
        form.value_cursor,
        form.field == Field::Value,
    );

    let mut rows = vec![Line::from(""), k_line, Line::from(""), v_line];
    if let Some(err) = &form.error {
        rows.push(Line::styled(fit_width(err, iw), warn));
    }
    frame.render_widget(Paragraph::new(rows).style(base), inner);
    if let Some(cx) = k_caret {
        frame.set_cursor_position((inner.x + cx, inner.y + 1));
    } else if let Some(cx) = v_caret {
        frame.set_cursor_position((inner.x + cx, inner.y + 3));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env_run::fake::Fake;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::{Duration, Instant};

    fn wait_load(p: &mut EnvPane) {
        let end = Instant::now() + Duration::from_secs(2);
        while p.loading() && Instant::now() < end {
            p.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!p.loading());
    }

    fn wait_write(p: &mut EnvPane) -> Done {
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            if let (_, Some(done)) = p.tick() {
                return done;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("write did not finish");
    }

    fn render_text(p: &mut EnvPane, w: u16, h: u16) -> String {
        let th = crate::theme::builtin("mdir").unwrap();
        let hint = hint(w.saturating_sub(3) as usize, Some('\\'));
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| render(f, f.area(), p, &th, &hint)).unwrap();
        let buf = term.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn opens_masked_readable_at_38_inner_cols_and_toggles_reveal() {
        let dir = PathBuf::from("/fake");
        let fake = Fake::with(
            &dir,
            &[
                (
                    ".env",
                    "DATABASE_CONNECTION_URL=postgres://secret_pass@db/app\n# OLD_API_KEY=old_secret\n",
                ),
                (".env.example", "DATABASE_CONNECTION_URL=example_url\n"),
            ],
        );
        let km = Keymap::preset("mdir").unwrap();
        let mut p = EnvPane::open(dir, fake);
        wait_load(&mut p);

        // Half of an 80-col screen: 40 outer cols = 38 inner cols
        let text = render_text(&mut p, 40, 14);
        assert!(text.contains("DATABASE_CONNECTION_URL"), "{text}");
        assert!(text.contains(MASK), "{text}");
        assert!(!text.contains("secret_pass"), "{text}");
        assert!(!text.contains("old_secret"), "{text}");

        // `v` reveals only cursor row
        p.key(KeyEvent::from(KeyCode::Char('v')), &km);
        let rev = render_text(&mut p, 100, 14);
        assert!(rev.contains("secret_pass"), "{rev}");
        assert!(!rev.contains("old_secret"), "{rev}");

        // `V` reveals all, again hides all
        p.key(KeyEvent::from(KeyCode::Char('V')), &km);
        let all = render_text(&mut p, 100, 14);
        assert!(all.contains("old_secret"), "{all}");
        p.key(KeyEvent::from(KeyCode::Char('V')), &km);
        let hid = render_text(&mut p, 100, 14);
        assert!(
            !hid.contains("secret_pass") && !hid.contains("old_secret"),
            "{hid}"
        );

        // `]` switches to .env.example (template: shown plain)
        p.key(KeyEvent::from(KeyCode::Char(']')), &km);
        wait_load(&mut p);
        let ex = render_text(&mut p, 80, 14);
        assert!(ex.contains("example_url"), "{ex}");
    }

    #[test]
    fn filter_searches_only_keys_on_secret_files() {
        let dir = PathBuf::from("/fake");
        let fake = Fake::with(&dir, &[(".env", "API_KEY=super_secret_xyz\nPORT=8080\n")]);
        let km = Keymap::preset("mdir").unwrap();
        let mut p = EnvPane::open(dir, fake);
        wait_load(&mut p);

        p.key(KeyEvent::from(KeyCode::Char('/')), &km);
        for c in "super_secret".chars() {
            p.key(KeyEvent::from(KeyCode::Char(c)), &km);
        }
        assert!(p.visible_items().is_empty(), "must not match hidden values");

        p.key(KeyEvent::from(KeyCode::Esc), &km);
        assert_eq!(p.visible_items().len(), 2);

        p.key(KeyEvent::from(KeyCode::Char('/')), &km);
        for c in "port".chars() {
            p.key(KeyEvent::from(KeyCode::Char(c)), &km);
        }
        assert_eq!(p.visible_items().len(), 1);
    }

    #[test]
    fn comment_toggle_delete_ask_and_copy_never_leak_values_in_metadata() {
        let dir = PathBuf::from("/fake");
        let fake = Fake::with(&dir, &[(".env", "API_KEY=top_secret_val\n")]);
        let km = Keymap::preset("mdir").unwrap();
        let runner: Arc<dyn EnvRunner> = fake.clone();
        let mut p = EnvPane::open(dir.clone(), runner);
        wait_load(&mut p);

        // Copy value (`y`) and KEY=VALUE (`Y`)
        assert_eq!(
            p.key(KeyEvent::from(KeyCode::Char('y')), &km),
            Outcome::Copy("top_secret_val".into())
        );
        assert_eq!(
            p.key(KeyEvent::from(KeyCode::Char('Y')), &km),
            Outcome::Copy("API_KEY=top_secret_val".into())
        );

        // Delete confirmation message and Debug output must NOT contain the secret
        let Outcome::AskDelete(ask) = p.key(KeyEvent::from(KeyCode::Char('d')), &km) else {
            panic!("expected AskDelete");
        };
        assert!(ask.message.join(" ").contains("API_KEY"));
        assert!(!ask.message.join(" ").contains("top_secret_val"));
        assert!(!format!("{ask:?}").contains("top_secret_val"));

        // Toggle comment (`t`) writes `# API_KEY=top_secret_val`
        p.key(KeyEvent::from(KeyCode::Char('t')), &km);
        let done = wait_write(&mut p);
        assert!(done.result.is_ok());
        assert_eq!(
            fake.text(&dir.join(".env")).as_deref(),
            Some("# API_KEY=top_secret_val\n")
        );
    }

    #[test]
    fn form_validates_key_and_submits() {
        let mut f = EnvForm::add(".env");
        assert_eq!(f.key(KeyEvent::from(KeyCode::Enter)), FormEvent::Stay);
        assert!(f.error.is_some());
        for c in "NEW_KEY".chars() {
            f.key(KeyEvent::from(KeyCode::Char(c)));
        }
        f.key(KeyEvent::from(KeyCode::Tab));
        for c in "my val".chars() {
            f.key(KeyEvent::from(KeyCode::Char(c)));
        }
        assert_eq!(
            f.key(KeyEvent::from(KeyCode::Enter)),
            FormEvent::Submit {
                item_idx: None,
                key: "NEW_KEY".into(),
                value: "my val".into(),
            }
        );
    }

    fn press(p: &mut EnvPane, c: char) -> Outcome {
        let km = Keymap::preset("mdir").unwrap();
        p.key(KeyEvent::from(KeyCode::Char(c)), &km)
    }

    fn opened(text: &str) -> (PathBuf, Arc<Fake>, EnvPane) {
        let dir = PathBuf::from("/fake");
        let fake = Fake::with(&dir, &[(".env", text)]);
        let mut p = EnvPane::open(dir.clone(), fake.clone());
        wait_load(&mut p);
        (dir, fake, p)
    }

    /// No row is there to act on, and no form or question comes.
    fn rows_refused(p: &mut EnvPane) {
        for c in ['a', 'e', 'd', 't', 'y', 'Y'] {
            let out = press(p, c);
            assert!(
                matches!(out, Outcome::Notice(_) | Outcome::None),
                "{c}: {out:?}"
            );
        }
        assert!(!p.busy());
    }

    #[test]
    fn a_reload_that_fails_leaves_no_rows_and_shows_why() {
        let (_, fake, mut p) = opened("A=sec1\n");
        press(&mut p, 'v');
        *fake.read_error.lock().unwrap() = Some("gone away".into());
        press(&mut p, 'r');
        rows_refused(&mut p);
        wait_load(&mut p);
        assert!(p.visible_items().is_empty());
        rows_refused(&mut p);
        let text = render_text(&mut p, 60, 12);
        assert!(
            text.contains("gone away") && !text.contains("sec1"),
            "{text}"
        );
    }

    #[test]
    fn the_rows_of_the_tab_left_behind_are_gone_at_once() {
        let dir = PathBuf::from("/fake");
        let fake = Fake::with(&dir, &[(".env", "A=1\n"), (".env.local", "B=2\n")]);
        let mut p = EnvPane::open(dir, fake);
        wait_load(&mut p);
        press(&mut p, ']');
        assert!(p.visible_items().is_empty());
        rows_refused(&mut p);
    }

    #[test]
    fn a_second_save_right_after_the_first_is_no_conflict() {
        let (dir, fake, mut p) = opened("A=1\nB=2\n");
        press(&mut p, 't');
        wait_write(&mut p).result.unwrap();
        p.act(Action::CursorDown);
        press(&mut p, 't');
        wait_write(&mut p).result.unwrap();
        assert_eq!(fake.text(&dir.join(".env")).unwrap(), "# A=1\n# B=2\n");
    }

    struct Dies(Arc<Fake>);

    impl EnvRunner for Dies {
        fn discover(&self, dir: &std::path::Path) -> Result<Vec<EnvFileEntry>, String> {
            self.0.discover(dir)
        }
        fn read(&self, path: &std::path::Path) -> Result<EnvSnapshot, String> {
            self.0.read(path)
        }
        fn write(
            &self,
            _: &std::path::Path,
            _: Option<ContentHash>,
            _: &[u8],
        ) -> Result<Written, WriteError> {
            panic!("the writer dies (on purpose)")
        }
    }

    #[test]
    fn a_writer_that_dies_ends_as_an_error() {
        let dir = PathBuf::from("/fake");
        let fake = Fake::with(&dir, &[(".env", "A=1\n")]);
        let mut p = EnvPane::open(dir, Arc::new(Dies(fake)));
        wait_load(&mut p);
        press(&mut p, 't');
        assert!(matches!(wait_write(&mut p).result, Err(WriteError::Io(_))));
    }

    #[test]
    fn debug_of_what_a_key_does_prints_no_value() {
        let (_, _, mut p) = opened("A=sec1\n");
        for c in ['y', 'Y', 'e', 'd'] {
            let shown = format!("{:?}", press(&mut p, c));
            assert!(!shown.contains("sec1"), "{c}: {shown}");
        }
    }
}
