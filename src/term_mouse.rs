//! The mouse of a terminal -> what `hdir-gui` makes of its own (docs/mouse.md):
//! a press, a drag that goes far enough, its end, and one event for each row
//! the wheel turns. Pure.

use crate::term::TermEnv;
use ratatui::crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};

/// Rows for one turn of the wheel, where a terminal tells of each notch once.
const NOTCH: usize = 3;
/// So many cells away from the press it is a drag: a hand that shakes as it
/// presses must not copy anything.
const FAR: u16 = 2;

#[derive(Debug)]
pub struct TermMouse {
    rows: usize,
    held: Option<Held>,
}

/// The left button is down.
#[derive(Debug)]
struct Held {
    from: (u16, u16),
    /// The drag has gone far enough.
    far: bool,
}

/// How many rows one turn of the wheel is. Some terminals tell of every line
/// of a turn, more of them the faster it is: there it is one.
fn rows_a_turn(env: &TermEnv) -> usize {
    let each_line = env.kitty_window_id
        || env.ghostty_dir
        || env.term == "xterm-kitty"
        || env.lc_terminal == "iTerm2"
        || matches!(
            env.term_program.as_str(),
            "iTerm.app" | "Apple_Terminal" | "ghostty"
        );
    if each_line { 1 } else { NOTCH }
}

/// The key with which a drag is the terminal's own, not that of the program
/// in it.
pub fn own_key(env: &TermEnv) -> &'static str {
    if env.lc_terminal == "iTerm2" || env.term_program == "iTerm.app" {
        "Option"
    } else if env.term_program == "Apple_Terminal" {
        "Fn"
    } else {
        "Shift"
    }
}

impl TermMouse {
    pub fn new(env: &TermEnv) -> TermMouse {
        TermMouse {
            rows: rows_a_turn(env),
            held: None,
        }
    }

    /// What `event` is for the app: nothing, itself, or several.
    pub fn read(&mut self, event: Event) -> Vec<Event> {
        let Event::Mouse(MouseEvent {
            kind, column, row, ..
        }) = event
        else {
            return vec![event];
        };
        let times = match kind {
            MouseEventKind::Down(button) => {
                let left = button == MouseButton::Left;
                self.held = left.then_some(Held {
                    from: (column, row),
                    far: false,
                });
                1
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let far = self.held.as_mut().is_some_and(|held| {
                    let (x, y) = held.from;
                    held.far |= column.abs_diff(x).max(row.abs_diff(y)) >= FAR;
                    held.far
                });
                usize::from(far)
            }
            MouseEventKind::Up(MouseButton::Left) => {
                usize::from(self.held.take().is_some_and(|held| held.far))
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => self.rows,
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => 1,
            MouseEventKind::Up(_) | MouseEventKind::Drag(_) | MouseEventKind::Moved => 0,
        };
        vec![event; times]
    }

    /// Another program had the terminal: no release will come.
    pub fn forget(&mut self) {
        self.held = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    const LEFT: MouseButton = MouseButton::Left;

    fn event(kind: MouseEventKind, column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn mouse() -> TermMouse {
        TermMouse::new(&TermEnv::default())
    }

    /// What is left of `events`.
    fn read(mouse: &mut TermMouse, events: &[Event]) -> Vec<Event> {
        let read = |e: &Event| mouse.read(e.clone());
        events.iter().flat_map(read).collect()
    }

    #[test]
    fn a_click_is_its_press() {
        for button in [LEFT, MouseButton::Right, MouseButton::Middle] {
            let down = event(MouseEventKind::Down(button), 4, 5);
            let up = event(MouseEventKind::Up(button), 4, 5);
            assert_eq!(read(&mut mouse(), &[down.clone(), up]), [down]);
        }
    }

    #[test]
    fn a_hand_that_shakes_does_not_drag() {
        let down = event(MouseEventKind::Down(LEFT), 4, 5);
        let drag = |x, y| event(MouseEventKind::Drag(LEFT), x, y);
        let up = |x, y| event(MouseEventKind::Up(LEFT), x, y);
        let near = [down.clone(), drag(5, 5), drag(4, 6), drag(3, 4), up(3, 4)];
        assert_eq!(read(&mut mouse(), &near), near[..1]);
        // far enough, and from then on also back near to where it began
        for (x, y) in [(6, 5), (2, 5), (4, 7), (4, 3)] {
            let far = [down.clone(), drag(5, 5), drag(x, y), drag(5, 5), up(5, 5)];
            let want = [down.clone(), drag(x, y), drag(5, 5), up(5, 5)];
            assert_eq!(read(&mut mouse(), &far), want, "{x},{y}");
        }
    }

    #[test]
    fn a_drag_belongs_to_its_press() {
        let drag = event(MouseEventKind::Drag(LEFT), 40, 5);
        let up = event(MouseEventKind::Up(LEFT), 40, 5);
        // the press went to another program, or was of another button
        assert_eq!(read(&mut mouse(), &[drag.clone(), up.clone()]), []);
        let right = event(MouseEventKind::Down(MouseButton::Right), 4, 5);
        let turned = event(MouseEventKind::Drag(MouseButton::Right), 40, 5);
        let events = [right.clone(), turned, drag.clone()];
        assert_eq!(read(&mut mouse(), &events), [right]);
        let mut m = mouse();
        let down = event(MouseEventKind::Down(LEFT), 4, 5);
        assert_eq!(read(&mut m, &[down, drag.clone()]).len(), 2);
        m.forget();
        assert_eq!(read(&mut m, &[drag, up]), []);
    }

    #[test]
    fn a_turn_of_the_wheel_is_so_many_rows() {
        let env = |f: &dyn Fn(&mut TermEnv)| {
            let mut e = TermEnv::default();
            f(&mut e);
            e
        };
        let each_line = [
            env(&|e| e.term_program = "iTerm.app".into()),
            env(&|e| e.lc_terminal = "iTerm2".into()),
            env(&|e| e.term_program = "Apple_Terminal".into()),
            env(&|e| e.term_program = "ghostty".into()),
            env(&|e| e.ghostty_dir = true),
            env(&|e| e.kitty_window_id = true),
            env(&|e| e.term = "xterm-kitty".into()),
        ];
        let each_notch = [
            TermEnv::default(),
            env(&|e| e.term_program = "WezTerm".into()),
            env(&|e| e.windows = true),
        ];
        for (envs, rows) in [(&each_line[..], 1), (&each_notch[..], 3)] {
            for env in envs {
                for kind in [MouseEventKind::ScrollUp, MouseEventKind::ScrollDown] {
                    let turn = event(kind, 1, 2);
                    let got = TermMouse::new(env).read(turn.clone());
                    assert_eq!(got, vec![turn; rows], "{env:?}");
                }
            }
        }
    }

    #[test]
    fn the_rest_goes_by() {
        let key = Event::Key(KeyEvent::from(KeyCode::Char('a')));
        let keys = [key, Event::Resize(1, 2), Event::Paste("x".into())];
        assert_eq!(read(&mut mouse(), &keys), keys);
        // a pointer that only moves is told by the console of Windows
        let moved = event(MouseEventKind::Moved, 1, 2);
        assert_eq!(read(&mut mouse(), &[moved]), []);
    }

    #[test]
    fn the_key_for_the_terminals_own_selection_is_that_of_the_terminal() {
        let program = |name: &str| TermEnv {
            term_program: name.into(),
            ..TermEnv::default()
        };
        assert_eq!(own_key(&program("iTerm.app")), "Option");
        assert_eq!(own_key(&program("Apple_Terminal")), "Fn");
        assert_eq!(own_key(&program("WezTerm")), "Shift");
        let over_ssh = TermEnv {
            lc_terminal: "iTerm2".into(),
            ..TermEnv::default()
        };
        assert_eq!(own_key(&over_ssh), "Option");
    }
}
