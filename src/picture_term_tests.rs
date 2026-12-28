use super::*;
use crate::picture::SEQUENCE_MAX;
use crate::picture::{Format, Picture};
use crate::picture_layer::SETTLE;
use ratatui::layout::Rect;
use ratatui::style::Style;
use std::sync::Arc;
use std::time::Instant;

fn env(set: impl FnOnce(&mut TermEnv)) -> TermEnv {
    let mut e = TermEnv {
        term: "xterm-256color".into(),
        ..TermEnv::default()
    };
    set(&mut e);
    e
}

#[test]
fn the_protocol_comes_from_the_environment() {
    use Protocol::{Iterm, Kitty};
    type Set = fn(&mut TermEnv);
    let table: [(&str, Set, Option<Protocol>); 30] = [
        ("plain", |_| {}, None),
        ("kitty window", |e| e.kitty_window_id = true, Some(Kitty)),
        ("kitty term", |e| e.term = "xterm-kitty".into(), Some(Kitty)),
        (
            "ghostty term",
            |e| e.term = "xterm-ghostty".into(),
            Some(Kitty),
        ),
        (
            "ghostty",
            |e| e.term_program = "ghostty".into(),
            Some(Kitty),
        ),
        ("ghostty dir", |e| e.ghostty_dir = true, Some(Kitty)),
        (
            "iTerm2",
            |e| e.term_program = "iTerm.app".into(),
            Some(Iterm),
        ),
        (
            "WezTerm",
            |e| e.term_program = "WezTerm".into(),
            Some(Iterm),
        ),
        (
            "ssh from iTerm2",
            |e| e.lc_terminal = "iTerm2".into(),
            Some(Iterm),
        ),
        ("Apple", |e| e.term_program = "Apple_Terminal".into(), None),
        (
            "both",
            |e| {
                e.kitty_window_id = true;
                e.lc_terminal = "iTerm2".into();
            },
            Some(Kitty),
        ),
        (
            "tmux in iTerm2",
            |e| {
                e.tmux = true;
                e.term_program = "tmux".into();
                e.lc_terminal = "iTerm2".into();
                e.term = "screen-256color".into();
            },
            None,
        ),
        (
            "ssh from tmux in iTerm2",
            |e| {
                e.lc_terminal = "iTerm2".into();
                e.term = "tmux-256color".into();
            },
            None,
        ),
        (
            "tmux in kitty",
            |e| {
                e.tmux = true;
                e.kitty_window_id = true;
            },
            None,
        ),
        (
            "screen",
            |e| {
                e.sty = true;
                e.kitty_window_id = true;
            },
            None,
        ),
        (
            "zellij",
            |e| {
                e.zellij = true;
                e.kitty_window_id = true;
            },
            None,
        ),
        (
            "screen TERM",
            |e| {
                e.term = "screen".into();
                e.kitty_window_id = true;
            },
            None,
        ),
        (
            "tmux TERM",
            |e| {
                e.term = "tmux".into();
                e.kitty_window_id = true;
            },
            None,
        ),
        (
            "dumb",
            |e| {
                e.term = "dumb".into();
                e.lc_terminal = "iTerm2".into();
            },
            None,
        ),
        (
            "Windows",
            |e| {
                e.windows = true;
                e.term_program = "WezTerm".into();
            },
            None,
        ),
        (
            "hdir's own shell in kitty",
            |e| {
                e.term_program = "hdir".into();
                e.kitty_window_id = true;
            },
            None,
        ),
        (
            "hdir's own shell in iTerm2",
            |e| {
                e.term_program = "hdir".into();
                e.lc_terminal = "iTerm2".into();
            },
            None,
        ),
        ("foot", |e| e.term = "foot".into(), None),
        (
            "kitty from Terminal.app",
            |e| {
                e.term = "xterm-kitty".into();
                e.term_program = "Apple_Terminal".into();
            },
            Some(Kitty),
        ),
        (
            "ghostty from vscode",
            |e| {
                e.term = "xterm-ghostty".into();
                e.term_program = "vscode".into();
            },
            Some(Kitty),
        ),
        (
            "WezTerm from kitty",
            |e| {
                e.term_program = "WezTerm".into();
                e.kitty_window_id = true;
            },
            Some(Iterm),
        ),
        ("vscode", |e| e.term_program = "vscode".into(), None),
        (
            "vscode started from iTerm2",
            |e| {
                e.term_program = "vscode".into();
                e.lc_terminal = "iTerm2".into();
            },
            None,
        ),
        (
            "vscode started from kitty",
            |e| {
                e.term_program = "vscode".into();
                e.kitty_window_id = true;
                e.ghostty_dir = true;
            },
            None,
        ),
        (
            "Apple started from iTerm2",
            |e| {
                e.term_program = "Apple_Terminal".into();
                e.lc_terminal = "iTerm2".into();
            },
            None,
        ),
    ];
    for (name, set, want) in table {
        assert_eq!(detect(&env(set)), want, "{name}");
    }
}

#[test]
fn the_kitty_image_of_a_process_is_never_zero() {
    assert_eq!(kitty_id(0), 1);
    assert_eq!(kitty_id(4321), 4321);
    assert_ne!(kitty_id(1), kitty_id(2));
}

#[test]
fn the_iterm_sequence_byte_by_byte() {
    let pixels = Pixels {
        protocol: Protocol::Iterm,
        bytes: 3,
        base64: "QUJD".into(),
    };
    assert_eq!(
        String::from_utf8(iterm_place(&pixels, 40, 12)).unwrap(),
        "\x1b]1337;File=inline=1;size=3;width=40;height=12;\
         preserveAspectRatio=0;doNotMoveCursor=1:QUJD\x07"
    );
}

#[test]
fn the_kitty_sequences_byte_by_byte() {
    assert_eq!(
        String::from_utf8(kitty_place("QUJD", 40, 12, 7)).unwrap(),
        "\x1b_Ga=T,f=100,t=d,i=7,p=1,c=40,r=12,C=1,q=2;QUJD\x1b\\"
    );
    assert_eq!(
        String::from_utf8(kitty_delete(7)).unwrap(),
        "\x1b_Ga=d,d=I,i=7,q=2\x1b\\"
    );
}

/// The keys and the data of each command.
fn commands(bytes: Vec<u8>) -> Vec<(String, String)> {
    let text = String::from_utf8(bytes).unwrap();
    text.split_terminator("\x1b\\")
        .map(|c| {
            let c = c.strip_prefix("\x1b_G").unwrap();
            let (keys, data) = c.split_once(';').unwrap();
            (keys.to_string(), data.to_string())
        })
        .collect()
}

#[test]
fn kitty_data_goes_in_chunks_of_at_most_4096() {
    let first = "a=T,f=100,t=d,i=7,p=1,c=2,r=1,C=1,q=2";
    for (len, sizes) in [
        (4095, vec![4095]),
        (4096, vec![4096]),
        (4097, vec![4096, 1]),
        (8193, vec![4096, 4096, 1]),
    ] {
        let data: String = "abcd".chars().cycle().take(len).collect();
        let got = commands(kitty_place(&data, 2, 1, 7));
        assert_eq!(
            got.iter().map(|c| c.1.len()).collect::<Vec<_>>(),
            sizes,
            "{len}"
        );
        assert_eq!(got.iter().map(|c| c.1.as_str()).collect::<String>(), data);
        if sizes.len() == 1 {
            assert_eq!(got[0].0, first);
        } else {
            assert_eq!(got[0].0, format!("{first},m=1"));
            // every chunk asks for no reply
            assert_eq!(got.last().unwrap().0, "m=0,q=2");
            assert!(got[1..got.len() - 1].iter().all(|c| c.0 == "m=1,q=2"));
        }
    }
}

fn pictured(protocol: Protocol) -> Arc<Picture> {
    Arc::new(Picture {
        format: Format::Png,
        width: 2,
        height: 2,
        size: 9,
        thumb_width: 1,
        thumb_height: 1,
        rgba: vec![0; 4],
        pixels: Some(Pixels {
            protocol,
            bytes: 3,
            base64: "QUJD".into(),
        }),
    })
}

/// A screen with a Korean name on each side of the picture's rows.
fn screen() -> Buffer {
    let mut b = Buffer::empty(Rect::new(0, 0, 20, 4));
    b.set_string(0, 1, "한글 파일", Style::default());
    b.set_string(10, 1, "▀▀▀▀", Style::default());
    b.set_string(10, 2, "한글", Style::default());
    b.set_string(0, 3, "below", Style::default());
    b
}

fn shown(picture: &Arc<Picture>, area: Rect, buffer: &Buffer) -> Shown {
    Shown {
        area,
        picture: Arc::clone(picture),
        background: ratatui::style::Color::Reset,
        cells: area.positions().map(|p| buffer[p].clone()).collect(),
    }
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap()
}

/// `text` without its cursor moves.
#[cfg(unix)]
fn unmoved(text: &str) -> String {
    let mut parts = text.split("\x1b[");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        match part.split_once('H') {
            Some((at, rest)) if at.chars().all(|c| c.is_ascii_digit() || c == ';') => {
                out.push_str(rest)
            }
            _ => {
                out.push_str("\x1b[");
                out.push_str(part);
            }
        }
    }
    out
}

const BEGIN: &str = "\x1b[?2026h\x1b7";
const END: &str = "\x1b8\x1b[?2026l";

/// The frame that first wants `wanted`, and the one that places it.
fn settle(p: &mut Painter, wanted: &Shown, buffer: &Buffer) -> String {
    let t = Instant::now();
    assert!(p.frame(Some(wanted), buffer, t).is_empty(), "not at once");
    text(p.frame(Some(wanted), buffer, t + SETTLE))
}

fn now() -> Instant {
    Instant::now()
}

#[test]
fn a_picture_is_placed_once() {
    let buffer = screen();
    let picture = pictured(Protocol::Kitty);
    let want = shown(&picture, Rect::new(10, 1, 4, 2), &buffer);
    let mut p = Painter::new(Protocol::Kitty, 7);
    let want_bytes = format!(
        "{BEGIN}{}\x1b[2;11H{}{END}",
        text(kitty_delete(7)),
        text(kitty_place("QUJD", 4, 2, 7))
    );
    assert_eq!(settle(&mut p, &want, &buffer), want_bytes);
    assert!(p.frame(Some(&want), &buffer, now()).is_empty());
    // gone: deleted once
    let gone = format!("{BEGIN}{}{END}", text(kitty_delete(7)));
    assert_eq!(text(p.frame(None, &buffer, now())), gone);
    assert!(p.frame(None, &buffer, now()).is_empty());
}

#[test]
fn a_picture_that_is_due_is_placed_without_a_new_frame() {
    let buffer = screen();
    let picture = pictured(Protocol::Kitty);
    let want = shown(&picture, Rect::new(10, 1, 4, 2), &buffer);
    let mut p = Painter::new(Protocol::Kitty, 7);
    let t = Instant::now();
    assert_eq!(p.due(), None);
    p.frame(Some(&want), &buffer, t);
    assert_eq!(p.due(), Some(t + SETTLE));
    assert!(p.tick(t, buffer.area).is_empty());
    let placed = text(p.tick(t + SETTLE, buffer.area));
    assert!(
        placed.contains("a=T") && placed.ends_with(END),
        "{placed:?}"
    );
    assert_eq!(p.due(), None);
    assert!(p.tick(t + SETTLE, buffer.area).is_empty());
    assert!(p.frame(Some(&want), &buffer, t + SETTLE).is_empty());
}

/// The old one is deleted at once; the new one comes as delete, move, show.
#[test]
fn a_kitty_picture_replaced_byte_by_byte() {
    let buffer = screen();
    let (a, b) = (pictured(Protocol::Kitty), pictured(Protocol::Kitty));
    let first = shown(&a, Rect::new(10, 1, 4, 2), &buffer);
    let second = shown(&b, Rect::new(11, 1, 3, 2), &buffer);
    let mut p = Painter::new(Protocol::Kitty, 7);
    settle(&mut p, &first, &buffer);
    let t = Instant::now();
    assert_eq!(
        text(p.frame(Some(&second), &buffer, t)),
        "\x1b[?2026h\x1b7\x1b_Ga=d,d=I,i=7,q=2\x1b\\\x1b8\x1b[?2026l"
    );
    assert_eq!(
        text(p.tick(t + SETTLE, buffer.area)),
        "\x1b[?2026h\x1b7\x1b_Ga=d,d=I,i=7,q=2\x1b\\\x1b[2;12H\
         \x1b_Ga=T,f=100,t=d,i=7,p=1,c=3,r=2,C=1,q=2;QUJD\x1b\\\x1b8\x1b[?2026l"
    );
}

#[test]
fn a_cleared_screen_gets_the_picture_again() {
    let buffer = screen();
    let picture = pictured(Protocol::Kitty);
    let want = shown(&picture, Rect::new(10, 1, 4, 2), &buffer);
    let mut p = Painter::new(Protocol::Kitty, 7);
    let placed = settle(&mut p, &want, &buffer);
    p.forget();
    assert_eq!(settle(&mut p, &want, &buffer), placed);
    p.forget();
    assert!(p.frame(None, &buffer, now()).is_empty());
}

#[test]
fn over_ssh_the_budget_is_smaller() {
    let vars = |set: &'static [(&str, &str)]| {
        TermEnv::from_vars(
            move |k| set.iter().find(|v| v.0 == k).map(|v| v.1.into()),
            false,
        )
    };
    let table: [(&[(&str, &str)], usize); 4] = [
        (&[("TERM", "xterm-256color")], SEQUENCE_MAX),
        (&[("SSH_TTY", "/dev/pts/0")], SSH_SEQUENCE_MAX),
        (
            &[("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22")],
            SSH_SEQUENCE_MAX,
        ),
        (&[("SSH_TTY", "")], SEQUENCE_MAX),
    ];
    for (set, want) in table {
        assert_eq!(budget(&vars(set)), want, "{set:?}");
    }
    assert_eq!(SSH_SEQUENCE_MAX, 256 * 1024);
}

#[test]
fn a_picture_made_for_another_protocol_is_not_sent() {
    let buffer = screen();
    let picture = pictured(Protocol::Iterm);
    let want = shown(&picture, Rect::new(10, 1, 4, 2), &buffer);
    let mut p = Painter::new(Protocol::Kitty, 7);
    assert!(p.frame(Some(&want), &buffer, now()).is_empty());
    assert_eq!(p.due(), None);
}

/// iTerm2 keeps what of a picture is not written over: the whole rows are
/// written again, wide characters as one.
/// Unix only, this one and the next: on a Windows console without ANSI
/// support crossterm sets colours through the console API, not the writer
/// (and no protocol is detected on Windows).
#[cfg(unix)]
#[test]
fn iterm_removes_a_picture_by_writing_its_rows_again() {
    let buffer = screen();
    let picture = pictured(Protocol::Iterm);
    let want = shown(&picture, Rect::new(11, 1, 2, 2), &buffer);
    let mut p = Painter::new(Protocol::Iterm, 7);
    let placed = settle(&mut p, &want, &buffer);
    let pixels = picture.pixels.as_ref().unwrap();
    assert_eq!(
        placed,
        format!("{BEGIN}\x1b[2;12H{}{END}", text(iterm_place(pixels, 2, 2)))
    );
    let removed = text(p.frame(None, &buffer, now()));
    assert!(
        removed.starts_with(BEGIN) && removed.ends_with(END),
        "{removed:?}"
    );
    // rows 2 and 3 of the terminal from their first column
    assert!(removed.contains("\x1b[2;1H"), "{removed:?}");
    assert!(removed.contains("\x1b[3;1H"), "{removed:?}");
    assert!(!removed.contains("\x1b[1;1H") && !removed.contains("below"));
    // nothing is written into the second half of a wide character
    let said = unmoved(&removed);
    assert!(said.contains("한글 파일"), "{removed:?}");
    assert_eq!(removed.matches("▀▀▀▀").count(), 1, "{removed:?}");
    assert_eq!(removed.matches('글').count(), 2);
    assert!(p.frame(None, &buffer, now()).is_empty());
}

#[cfg(unix)]
#[test]
fn iterm_removes_the_old_picture_before_it_places_the_new_one() {
    let buffer = screen();
    let (a, b) = (pictured(Protocol::Iterm), pictured(Protocol::Iterm));
    let area = Rect::new(10, 1, 4, 2);
    let mut p = Painter::new(Protocol::Iterm, 7);
    settle(&mut p, &shown(&a, area, &buffer), &buffer);
    let t = Instant::now();
    let out = text(p.frame(Some(&shown(&b, area, &buffer)), &buffer, t));
    assert!(
        out.contains("▀▀▀▀") && !out.contains("\x1b]1337;"),
        "{out:?}"
    );
    assert_eq!(out.matches(BEGIN).count(), 1);
    let placed = text(p.tick(t + SETTLE, buffer.area));
    assert!(placed.contains("\x1b]1337;"), "{placed:?}");
}

#[test]
fn a_resize_deletes_the_kitty_picture() {
    let buffer = screen();
    let wider = Buffer::empty(Rect::new(0, 0, 30, 4));
    let delete = format!("{BEGIN}{}{END}", text(kitty_delete(7)));
    for wanted_again in [false, true] {
        for (protocol, want) in [(Protocol::Kitty, delete.as_str()), (Protocol::Iterm, "")] {
            let picture = pictured(protocol);
            let want_shown = shown(&picture, Rect::new(10, 1, 4, 2), &buffer);
            let mut p = Painter::new(protocol, 7);
            settle(&mut p, &want_shown, &buffer);
            let after = wanted_again.then_some(&want_shown);
            assert_eq!(text(p.frame(after, &wider, now())), want, "{protocol:?}");
            assert!(p.frame(after, &wider, now()).is_empty());
        }
    }
}

/// The screen changed, and no frame of it has been drawn yet.
#[test]
fn nothing_is_placed_at_the_places_of_another_screen() {
    let buffer = screen();
    let picture = pictured(Protocol::Kitty);
    let want = shown(&picture, Rect::new(10, 1, 4, 2), &buffer);
    let mut p = Painter::new(Protocol::Kitty, 7);
    let t = Instant::now();
    p.frame(Some(&want), &buffer, t);
    assert!(p.tick(t + SETTLE, Rect::new(0, 0, 12, 3)).is_empty());
    // (not asked for again and again)
    assert_eq!(p.due(), None);
    assert!(p.tick(t + SETTLE, buffer.area).is_empty());
}
