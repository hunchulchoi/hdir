//! Real pictures on terminals that can show them (HDIR-183): which one the
//! terminal speaks, and the bytes that place and remove a picture.

use std::time::Instant;

use crate::picture::{Pixels, SEQUENCE_MAX};
use crate::picture_layer::{Layer, Shown, Step};
use crate::term::TermEnv;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;

/// How pixels are sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// iTerm2's `OSC 1337;File=`.
    Iterm,
    /// The Kitty graphics protocol.
    Kitty,
}

/// What the environment says the terminal can show. The terminal is never
/// asked. Nothing inside a multiplexer, on Windows, or in hdir's own shell
/// pane: what they inherit says nothing of the screen.
pub fn detect(env: &TermEnv) -> Option<Protocol> {
    let term = env.term.as_str();
    let program = env.term_program.as_str();
    if env.windows
        || env.tmux
        || env.sty
        || env.zellij
        || term.starts_with("screen")
        || term.starts_with("tmux")
        || term == "dumb"
        || program == "hdir"
    {
        return None;
    }
    // TERM is this terminal's own, and so is a TERM_PROGRAM; the other
    // variables may come from the terminal this one was started in
    if matches!(term, "xterm-kitty" | "xterm-ghostty") {
        return Some(Protocol::Kitty);
    }
    match program {
        "iTerm.app" | "WezTerm" => Some(Protocol::Iterm),
        "ghostty" => Some(Protocol::Kitty),
        "" if env.kitty_window_id || env.ghostty_dir => Some(Protocol::Kitty),
        "" if env.lc_terminal == "iTerm2" => Some(Protocol::Iterm),
        _ => None,
    }
}

/// Over ssh every byte of a picture crosses the network.
pub const SSH_SEQUENCE_MAX: usize = 256 * 1024;

/// The most bytes that place one picture on the terminal of `env`.
pub fn budget(env: &TermEnv) -> usize {
    if env.ssh {
        SSH_SEQUENCE_MAX
    } else {
        SEQUENCE_MAX
    }
}

/// The Kitty image of a process: never 0.
pub fn kitty_id(pid: u32) -> u32 {
    pid.max(1)
}

/// `OSC 1337;File=`: the file over `columns` × `rows` cells from the cursor,
/// which stays.
pub fn iterm_place(pixels: &Pixels, columns: u16, rows: u16) -> Vec<u8> {
    format!(
        "\x1b]1337;File=inline=1;size={};width={columns};height={rows};\
         preserveAspectRatio=0;doNotMoveCursor=1:{}\x07",
        pixels.bytes, pixels.base64
    )
    .into_bytes()
}

/// The data of one Kitty command at most.
const CHUNK: usize = 4096;

/// Send the PNG in `data` (base64) as image `id` and show it over `columns` ×
/// `rows` cells from the cursor, which stays. The keys go with the first
/// chunk; `m=1` says another follows. Each command carries `q=2`: a reply
/// would arrive as keys.
pub fn kitty_place(data: &str, columns: u16, rows: u16, id: u32) -> Vec<u8> {
    let keys = format!("a=T,f=100,t=d,i={id},p=1,c={columns},r={rows},C=1,q=2");
    let chunks: Vec<&[u8]> = data.as_bytes().chunks(CHUNK).collect();
    let mut out = Vec::with_capacity(data.len() + 16 * chunks.len() + keys.len());
    for (i, chunk) in chunks.iter().enumerate() {
        let more = i + 1 < chunks.len();
        out.extend_from_slice(b"\x1b_G");
        match (i, more) {
            (0, false) => out.extend_from_slice(keys.as_bytes()),
            (0, true) => out.extend_from_slice(format!("{keys},m=1").as_bytes()),
            (_, more) => out.extend_from_slice(if more { b"m=1,q=2" } else { b"m=0,q=2" }),
        }
        out.push(b';');
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

/// Delete image `id` and its data.
pub fn kitty_delete(id: u32) -> Vec<u8> {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").into_bytes()
}

/// Write the rows of `area` again as `buffer` has them: iTerm2 keeps the parts
/// of a picture that no text was written over, and ratatui does not write a
/// cell that is as it was.
fn rewrite(out: &mut Vec<u8>, buffer: &Buffer, area: Rect) {
    let rows = Rect {
        x: buffer.area.x,
        width: buffer.area.width,
        ..area
    }
    .intersection(buffer.area);
    if rows.is_empty() {
        return;
    }
    let mut now = Buffer::empty(rows);
    for at in rows.positions() {
        now[at] = buffer[at].clone();
    }
    // unlike every cell of a screen, so that the difference is all of them
    // (but the second halves of wide characters)
    let mut unlike = Cell::default();
    unlike.set_symbol("\u{10FFFD}");
    let before = Buffer::filled(rows, unlike);
    // (writing to memory cannot fail)
    let _ = CrosstermBackend::new(out).draw(before.diff(&now).into_iter());
}

/// What is on the terminal, and what has to be written for the next frame.
pub struct Painter {
    protocol: Protocol,
    id: u32,
    layer: Layer,
}

impl Painter {
    pub fn new(protocol: Protocol, pid: u32) -> Painter {
        Painter {
            protocol,
            id: kitty_id(pid),
            layer: Layer::default(),
        }
    }

    pub fn protocol(&self) -> Protocol {
        self.protocol
    }

    /// The Kitty image to delete at the end, when this is Kitty.
    pub fn image_id(&self) -> Option<u32> {
        (self.protocol == Protocol::Kitty).then_some(self.id)
    }

    /// The screen was cleared: nothing is on it.
    pub fn forget(&mut self) {
        self.layer.forget();
    }

    /// The bytes for a frame: `buffer` is what was just drawn, `wanted` the
    /// picture that is whole on it. Nothing when nothing changes.
    pub fn due(&self) -> Option<Instant> {
        self.layer.due()
    }

    /// The bytes that are due at `now` without a new frame.
    pub fn tick(&mut self, now: Instant, screen: Rect) -> Vec<u8> {
        match self.layer.ripen(now, screen) {
            Step::Place(new) => {
                let mut out = begin();
                self.place(&mut out, &new);
                end(out)
            }
            _ => Vec::new(),
        }
    }

    /// The bytes for a frame drawn at `now`: `buffer` is what was just drawn,
    /// `wanted` the picture that is whole on it. Nothing when nothing changes.
    pub fn frame(&mut self, wanted: Option<&Shown>, buffer: &Buffer, now: Instant) -> Vec<u8> {
        let wanted = wanted.filter(|w| {
            let pixels = w.picture.pixels.as_ref();
            pixels.is_some_and(|p| p.protocol == self.protocol)
        });
        match self.layer.step(wanted, buffer.area, now) {
            Step::Nothing => Vec::new(),
            // ratatui's clearing takes iTerm2's picture, not surely Kitty's
            Step::Cleared if self.protocol == Protocol::Iterm => Vec::new(),
            Step::Cleared => {
                let mut out = begin();
                out.extend(kitty_delete(self.id));
                end(out)
            }
            Step::Remove(old) => {
                let mut out = begin();
                match self.protocol {
                    Protocol::Kitty => out.extend(kitty_delete(self.id)),
                    Protocol::Iterm => rewrite(&mut out, buffer, old),
                }
                end(out)
            }
            Step::Place(new) => {
                let mut out = begin();
                self.place(&mut out, &new);
                end(out)
            }
        }
    }

    fn place(&self, out: &mut Vec<u8>, new: &Shown) {
        let Some(pixels) = &new.picture.pixels else {
            return;
        };
        let Rect {
            x,
            y,
            width,
            height,
        } = new.area;
        // one from before a resize may still be there
        if self.protocol == Protocol::Kitty {
            out.extend(kitty_delete(self.id));
        }
        out.extend(format!("\x1b[{};{}H", y + 1, x + 1).into_bytes());
        out.extend(match self.protocol {
            Protocol::Kitty => kitty_place(&pixels.base64, width, height, self.id),
            Protocol::Iterm => iterm_place(pixels, width, height),
        });
    }
}

/// Drawn at once, the cursor where it was.
fn begin() -> Vec<u8> {
    b"\x1b[?2026h\x1b7".to_vec()
}

fn end(mut out: Vec<u8>) -> Vec<u8> {
    out.extend_from_slice(b"\x1b8\x1b[?2026l");
    out
}

#[cfg(test)]
#[path = "picture_term_tests.rs"]
mod tests;
