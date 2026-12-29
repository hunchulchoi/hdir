//! Work that takes the terminal: an editor, a command, a login. Each piece is
//! two halves (docs/gui-terminal.md): the work, which knows nothing of the
//! [`App`] and could be done on another thread, and what follows from it.

use std::io::Write;
use std::sync::Arc;

use super::App;
use crate::editor::{EditResult, EditorRunner};
use crate::launcher::Launcher;
use crate::session::Cmd;

type Writes = dyn Fn(&[u8]) + Send + Sync;

/// All that the work touches besides what it was given.
pub(super) struct Hands {
    pub(super) launcher: Arc<dyn Launcher>,
    pub(super) cmd: Arc<dyn Cmd>,
    pub(super) editor: EditorRunner,
    /// See [`Self::discard`].
    pub(super) discard: Arc<dyn Fn() + Send + Sync>,
    /// Writes where the programs do.
    pub(super) write: Arc<Writes>,
    /// For what starts its program itself: the terminal to run it on, where
    /// that is not hdir's own.
    pub(super) terminal: Option<Arc<crate::git_do::OnTerminal>>,
}

impl Hands {
    /// Throw away what was typed so far: it is no answer to the program that
    /// comes next.
    pub(super) fn discard(&self) {
        (self.discard)();
    }

    /// One line, after an empty one.
    pub(super) fn say(&self, line: &str) {
        self.launcher.say(&format!("\r\n{line}"));
    }

    /// Where `ssh` writes what it says.
    pub(super) fn out(&self) -> impl Write + '_ {
        struct Out<'a>(&'a Hands);
        impl Write for Out<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                (self.0.write)(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        Out(self)
    }
}

trait Halves: Send {
    fn run(&mut self, hands: &Hands);
    fn after(self: Box<Self>, app: &mut App, left: std::io::Result<()>);
}

struct Piece<J, T, R, A> {
    job: J,
    run: Option<R>,
    came: Option<T>,
    after: A,
}

impl<J, T, R, A> Halves for Piece<J, T, R, A>
where
    J: Send,
    T: Send,
    R: FnOnce(&mut J, &Hands) -> T + Send,
    A: FnOnce(&mut App, J, Option<T>, std::io::Result<()>) + Send,
{
    fn run(&mut self, hands: &Hands) {
        if let Some(run) = self.run.take() {
            self.came = Some(run(&mut self.job, hands));
        }
    }

    fn after(self: Box<Self>, app: &mut App, left: std::io::Result<()>) {
        (self.after)(app, self.job, self.came, left);
    }
}

/// One piece of it.
pub(super) struct Work {
    halves: Box<dyn Halves>,
    /// What it is, for whoever waits for it.
    title: String,
    /// A Ctrl+C meanwhile is the program's (see
    /// [`crate::term::ChildInterrupts`]).
    holds: bool,
    /// No queued job starts meanwhile.
    alone: bool,
}

impl Work {
    /// `run` does it, with `job`. `after` gets the job back, what came of it
    /// (`None`: it was not run) and whether the terminal could be handed over
    /// and taken back.
    pub(super) fn new<J, T>(
        job: J,
        run: impl FnOnce(&mut J, &Hands) -> T + Send + 'static,
        after: impl FnOnce(&mut App, J, Option<T>, std::io::Result<()>) + Send + 'static,
    ) -> Self
    where
        J: Send + 'static,
        T: Send + 'static,
    {
        let piece = Piece {
            job,
            run: Some(run),
            came: None,
            after,
        };
        Work {
            halves: Box::new(piece),
            title: String::new(),
            holds: false,
            alone: false,
        }
    }

    pub(super) fn holding_interrupts(mut self) -> Self {
        self.holds = true;
        self
    }

    pub(super) fn titled(mut self, title: String) -> Self {
        self.title = title;
        self
    }

    /// It replaces programs, hdir's own perhaps: no queued job starts beside
    /// it (in a terminal nothing does anyway).
    pub(super) fn alone(mut self) -> Self {
        self.alone = true;
        self
    }

    pub(super) fn is_alone(&self) -> bool {
        self.alone
    }

    pub(super) fn title(&self) -> &str {
        &self.title
    }

    pub(super) fn run(&mut self, hands: &Hands) {
        self.halves.run(hands);
    }

    pub(super) fn after(self, app: &mut App, left: std::io::Result<()>) {
        self.halves.after(app, left);
    }
}

/// What came of a program that was to run.
pub(super) fn or_not_run<T>(came: Option<Result<T, String>>) -> Result<T, String> {
    came.unwrap_or_else(|| Err(crate::i18n::t("실행되지 않음", "Not run").into()))
}

impl App {
    /// The programs run on the terminal hdir itself has.
    pub(super) fn hands(&self) -> Hands {
        Hands {
            launcher: Arc::clone(&self.launcher),
            cmd: Arc::clone(&self.cmd),
            editor: Arc::clone(&self.editor_runner),
            discard: Arc::clone(&self.discard_input),
            write: Arc::new(|bytes| {
                let _ = std::io::stderr().write_all(bytes);
            }),
            terminal: None,
        }
    }

    /// Do it here and now: `suspend` leaves the screen, calls what it is
    /// given and takes the screen back.
    pub(super) fn run_here(
        &mut self,
        work: Option<Work>,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let Some(mut work) = work else {
            return;
        };
        let hands = self.hands();
        let held = work.holds.then(crate::term::ChildInterrupts::hold);
        let left = suspend(&mut || {
            work.run(&hands);
            Ok(())
        });
        drop(held);
        work.after(self, left.map(drop));
    }
}
