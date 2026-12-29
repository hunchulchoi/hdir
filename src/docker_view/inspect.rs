//! F3 / `i`: all `docker inspect` says of one container (HDIR-515), asked
//! for on a worker and shown in a [`FoldView`] inside the pane.

use super::*;
use crate::docker_run::fetch_inspect;
use crate::fold_view::{self, FoldView};

type Answer = Result<FoldView, String>;

/// The details of a container; `view` is `None` until docker has answered.
pub struct InspectPane {
    pub view: Option<FoldView>,
    name: String,
    rx: Receiver<Answer>,
    cancel: Arc<AtomicBool>,
}

/// Closed, its command ends.
impl Drop for InspectPane {
    fn drop(&mut self) {
        self.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl DockerPane {
    pub(super) fn inspect_request(&self) -> Outcome {
        match self.selected() {
            Some(c) => Outcome::Inspect {
                id: c.id.clone(),
                name: c.name.clone(),
            },
            None => self.on_a_stack(),
        }
    }

    /// Ask about container `id` (listed as `name`) and show the window.
    pub fn open_inspect(&mut self, id: &str, name: &str) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (t, stop) = (Arc::clone(&self.transport), Arc::clone(&cancel));
        // (quitting waits for it as for a reader of the list)
        let counted = self.readers.upgrade();
        let id = id.to_string();
        // a thread that cannot start leaves `rx` disconnected: it is said
        let _ = std::thread::Builder::new()
            .name("hdir-inspect".into())
            .spawn(move || {
                let _counted = counted;
                // (the tree is built here too: the answer may be large)
                let view = fetch_inspect(&*t, &id, &stop).map(|c| {
                    let head = crate::docker_inspect::summary(&c);
                    FoldView::new(head, "Full details", c)
                });
                let _ = tx.send(view);
            });
        self.inspect = Some(InspectPane {
            view: None,
            name: name.to_string(),
            rx,
            cancel,
        });
    }

    /// Take the answer, if it came: `Err` has closed the window.
    pub fn tick_inspect(&mut self) -> Option<Result<(), String>> {
        let pane = self.inspect.as_mut().filter(|p| p.view.is_none())?;
        let answer = match pane.rx.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err(t("실행 중 내부 오류", "internal error while running it").into())
            }
        };
        Some(match answer {
            Ok(view) => {
                pane.view = Some(view);
                Ok(())
            }
            Err(why) => {
                self.inspect = None;
                Err(sanitize(&why))
            }
        })
    }

    /// The keys while the details are up: none reaches the list behind them.
    pub(super) fn inspect_key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let action = km.lookup(Context::Panel, &key);
        if action == Some(Action::Docker) {
            return Outcome::Close;
        }
        let Some(pane) = self.inspect.as_mut() else {
            return Outcome::None;
        };
        let typing = pane.view.as_ref().is_some_and(FoldView::typing);
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if plain && !typing && key.code == KeyCode::Char('f') {
            self.full = !self.full;
            return Outcome::None;
        }
        let out = match pane.view.as_mut() {
            Some(view) => view.key(key, km),
            None if matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))
                || matches!(action, Some(Action::Cancel | Action::Quit)) =>
            {
                fold_view::Outcome::Close
            }
            None => fold_view::Outcome::None,
        };
        match out {
            fold_view::Outcome::None => Outcome::None,
            fold_view::Outcome::Copy(text) => Outcome::Copy(text),
            fold_view::Outcome::Close => {
                self.inspect = None;
                Outcome::None
            }
        }
    }

    pub(super) fn render_inspect(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        hint: &str,
    ) {
        let icons = self.icons;
        let Some(pane) = self.inspect.as_mut() else {
            return;
        };
        let title = format!("docker inspect {}", pane.name);
        match pane.view.as_mut() {
            Some(view) => {
                view.icons = icons;
                fold_view::render(frame, area, view, theme, &title, hint);
            }
            None => {
                let reading = vec![vec![(
                    t("읽는 중…", "reading…").to_string(),
                    fold_view::Ink::Plain,
                )]];
                let mut view = FoldView::new(reading, "", fold_view::Node::Null);
                view.only_head();
                fold_view::render(frame, area, &mut view, theme, &title, hint);
            }
        }
    }
}
