//! When hdir may rest: nobody has touched it for a while, so what only
//! decorates the screen need not cost anything, and what other computers
//! change on the network can wait until somebody looks.

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyEventKind, MouseEventKind};

/// `[ui] idle_rest_minutes` when it is not set.
pub const REST_MINUTES: u16 = 5;

/// Whether `minutes` have passed since the `last` input; 0: never.
pub fn rests(last: Instant, now: Instant, minutes: u16) -> bool {
    let after = Duration::from_secs(60 * u64::from(minutes));
    minutes > 0 && now.saturating_duration_since(last) >= after
}

/// Whether a person did this. What is let go does not count: it was pressed
/// before, and the window reports it by itself when it loses the focus.
pub fn is_input(event: &Event) -> bool {
    match event {
        Event::Key(key) => key.kind != KeyEventKind::Release,
        Event::Mouse(m) => !matches!(m.kind, MouseEventKind::Up(_)),
        Event::Paste(_) => true,
        Event::Resize(..) | Event::FocusGained | Event::FocusLost => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, ModifierKeyCode};
    use crossterm::event::{MouseButton, MouseEvent};

    #[test]
    fn it_rests_from_the_minute_on_and_never_with_0() {
        let last = Instant::now();
        let after = |secs, minutes| rests(last, last + Duration::from_secs(secs), minutes);
        assert_eq!([after(299, 5), after(300, 5)], [false, true]);
        assert_eq!([after(59, 1), after(60, 1)], [false, true]);
        assert_eq!([after(0, 0), after(1_000_000, 0)], [false, false]);
        assert!(!after(60 * 65534, u16::MAX) && after(60 * 65535, u16::MAX));
        // a clock that stands before the input
        assert!(!rests(last + Duration::from_secs(900), last, 5));
    }

    #[test]
    fn only_what_a_person_does_is_input() {
        let key = |code, kind| Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind));
        let mouse = |kind| {
            Event::Mouse(MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            })
        };
        let shift = KeyCode::Modifier(ModifierKeyCode::LeftShift);
        for event in [
            key(KeyCode::Char('a'), KeyEventKind::Press),
            key(KeyCode::Down, KeyEventKind::Repeat),
            key(shift, KeyEventKind::Press),
            mouse(MouseEventKind::Down(MouseButton::Left)),
            mouse(MouseEventKind::ScrollDown),
            mouse(MouseEventKind::Moved),
            Event::Paste("x".into()),
        ] {
            assert!(is_input(&event), "{event:?}");
        }
        for event in [
            key(KeyCode::Char('a'), KeyEventKind::Release),
            key(shift, KeyEventKind::Release),
            mouse(MouseEventKind::Up(MouseButton::Left)),
            Event::Resize(80, 24),
            Event::FocusGained,
            Event::FocusLost,
        ] {
            assert!(!is_input(&event), "{event:?}");
        }
    }
}
