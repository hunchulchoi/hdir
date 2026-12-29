//! Pieces of the native-window front end (`hdir-gui`) that need no window.
//!
//! Key translation, grid math, font choice and the CPU renderer (`raster`)
//! are plain code over small own types, so the default test gate covers them.
//! Only `fontset` (ab_glyph), `window` (winit, softbuffer) and `winit_keys`
//! (behind the `gui` feature) talk to those crates.

pub mod boxdraw;
pub mod bundle;
pub mod color;
#[cfg(all(feature = "gui", windows))]
mod dragout_win;
pub mod dropped;
pub mod ending;
#[cfg(test)]
mod fakefont;
pub mod font;
pub mod fontwalk;
pub mod glyphs;
pub mod grid;
pub mod guard;
pub mod icon;
pub mod input;
#[cfg(feature = "gui")]
mod macos_keys;
#[cfg(all(feature = "gui", target_os = "macos"))]
mod macos_menu;
pub mod mask;
pub mod mouse;
pub mod palette;
pub mod picture;
pub mod raster;
pub mod syllable;

#[cfg(feature = "gui")]
pub mod fontset;
#[cfg(feature = "gui")]
pub mod window;
#[cfg(feature = "gui")]
pub mod winit_keys;
