//! hdir: Mdir-style dual-panel TUI file manager.

pub mod app;
pub mod assoc;
pub mod classic;
pub mod cli;
pub mod clock;
pub mod cmdline;
pub mod config;
pub mod dialog;
pub mod editor;
pub mod fs_ops;
pub mod i18n;
pub mod icons;
pub mod job;
pub mod keymap;
pub mod launcher;
pub mod loader;
pub mod markdown;
pub mod menu;
pub mod nerdfont;
pub mod panel;
pub mod pattern;
pub mod places;
pub mod platform;
pub mod preview;
pub mod remote;
pub mod remote_ops;
pub mod screen;
pub mod search;
pub mod search_view;
pub mod servers;
pub mod session;
pub mod term;
#[cfg(test)]
pub mod testutil;
pub mod theme;
pub mod transfer;
pub mod trash;
pub mod tree;
pub mod ui;
pub mod undo;
pub mod untar;
pub mod vfs;
pub mod viewer;

pub const APP_NAME: &str = "hdir";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
