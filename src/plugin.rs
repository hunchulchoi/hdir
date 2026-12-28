//! Plugins that add tool windows (docs/plugins.md), the reading part: the
//! `plugin.toml`, where plugins are, what may be run, and what a list command
//! printed. Nothing here starts a program or draws.

pub mod approval;
pub mod args;
pub mod bundled;
pub mod check;
#[cfg(test)]
mod examples_tests;
pub mod find;
pub mod manifest;
pub mod output;
pub mod run;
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
