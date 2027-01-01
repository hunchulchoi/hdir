//! Plugins that add tool windows (docs/plugins.md), the reading part: the
//! `plugin.toml`, where plugins are, what may be run, and what a list command
//! printed. Nothing here starts a program or draws.

pub mod approval;
pub mod args;
pub mod bundle;
pub mod bundled;
pub mod catalog;
pub mod check;
pub mod command;
pub mod data;
#[cfg(test)]
mod examples_tests;
pub mod fields;
pub mod find;
pub mod install;
pub mod manifest;
pub mod online;
pub mod output;
pub mod prefs;
pub mod registry;
pub mod registry_key;
pub mod report;
pub mod root;
pub mod run;
#[cfg(test)]
pub(crate) mod testkit;
pub mod trust;
pub mod words;

/// The only `api` of a `plugin.toml` this hdir reads.
pub const API: i64 = 1;
/// Columns of a list; the rest is cut.
pub const MAX_COLUMNS: usize = 12;

/// Text from a plugin as it may be drawn: the preview hooks' reader drops
/// escape sequences, controls and bidi characters, and the dialogs' cleaner
/// takes what that one lets through (line separators, blank fillers).
pub(crate) fn drawable(s: &str) -> String {
    // the reader makes lines; here a newline only parts two words
    let lines = crate::ansi::parse_lines(&s.replace('\n', " "));
    let plain: String = lines.iter().map(crate::ansi::plain).collect();
    crate::dialog::clean(&plain)
}
