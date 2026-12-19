//! Pieces of the native-window front end (`hdir-gui`) that need no window.
//!
//! Key translation, grid math and font choice are plain functions over small
//! own types, so the default test gate covers them. Only `window` (behind the
//! `gui` feature) talks to winit and wgpu.

pub mod font;
pub mod gpu;
pub mod grid;
pub mod health;
pub mod input;
pub mod palette;

pub mod wide;
#[cfg(feature = "gui")]
pub mod window;
#[cfg(feature = "gui")]
pub mod winit_keys;
