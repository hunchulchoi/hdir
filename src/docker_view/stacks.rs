//! The containers under their stacks (HDIR-436): a line above each compose
//! project or swarm stack that says how much of it runs, and folds it.

use super::*;
use std::collections::HashMap;
use unicode_width::UnicodeWidthStr;

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Line {
    Stack(Head),
    /// An index into the pane's rows.
    One(usize),
}

/// The line above the containers of a stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Head {
    /// None: the containers that belong to no stack.
    pub name: Option<String>,
    pub running: usize,
    /// How many of it are listed (the filter leaves some out).
    pub total: usize,
    pub folded: bool,
    /// One of it says that it is not healthy, or it keeps restarting.
    pub trouble: bool,
}

impl Head {
    /// Green as long as all of it runs.
    pub fn colour(&self, theme: &Theme) -> Color {
        if self.trouble {
            theme.error
        } else if self.running == self.total {
            theme.exec
        } else if self.running == 0 {
            theme.hidden
        } else {
            theme.symlink
        }
    }
}

/// What the cursor stands on, to find it again in another list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum At {
    Stack(Option<String>),
    One(String),
}

pub(super) fn stack_text(head: &Head, width: usize) -> String {
    let mark = if head.folded { "[+]" } else { "[-]" };
    let name = match &head.name {
        Some(name) => sanitize(name),
        None => t("(스택 없음)", "(no stack)").into(),
    };
    let runs = crate::tr!("실행 {}/{}", "{}/{} running", head.running, head.total);
    let room = width.saturating_sub(runs.width() + 8);
    let name = crate::dialog::middle(&name, room);
    fit_width(&format!(" {mark} {name}  {runs}"), width)
}

impl DockerPane {
    /// Is the list under stacks now?
    pub(super) fn grouped(&self) -> bool {
        self.by_stack && self.rows.iter().any(|c| c.stack.is_some())
    }

    pub(super) fn at(&self) -> Option<At> {
        Some(match self.lines.get(self.cursor)? {
            Line::Stack(head) => At::Stack(head.name.clone()),
            Line::One(i) => At::One(self.rows[*i].id.clone()),
        })
    }

    /// The lines of what `order` holds; the cursor goes to `keep`.
    pub(super) fn lay_out(&mut self, keep: Option<At>) {
        let all = |order: &[usize]| order.iter().map(|&i| Line::One(i)).collect();
        self.lines = if self.grouped() {
            self.stacked()
        } else {
            all(&self.order)
        };
        // an empty list (a filter that finds nothing, an error) is no place:
        // the cursor goes back to where it was before
        let keep = keep.or(self.lost.take());
        if self.lines.is_empty() {
            self.lost = keep;
            self.cursor = 0;
            return;
        }
        let at = match &keep {
            // the first list: on what Enter shows the log of
            None => self.lines.iter().position(|l| matches!(l, Line::One(_))),
            Some(at) => self.line_of_place(at),
        };
        self.cursor = at
            .unwrap_or(self.cursor)
            .min(self.lines.len().saturating_sub(1));
    }

    /// By the names of the stacks, what has none last; the sort is for the
    /// containers of each.
    fn stacked(&self) -> Vec<Line> {
        let mut stacks: HashMap<&Option<String>, Vec<usize>> = HashMap::new();
        for &i in &self.order {
            stacks.entry(&self.rows[i].stack).or_default().push(i);
        }
        let mut stacks: Vec<_> = stacks.into_iter().collect();
        stacks.sort_by_cached_key(|(n, _)| {
            let name = n.as_deref().unwrap_or_default();
            (n.is_none(), name.to_lowercase(), name.to_string())
        });
        let mut lines = Vec::with_capacity(self.order.len() + stacks.len());
        for (name, of) in stacks {
            // what a filter finds is always in sight
            let folded = self.filter.is_empty() && self.folded.contains(name);
            let of_it = || of.iter().map(|&i| &self.rows[i]);
            lines.push(Line::Stack(Head {
                name: name.clone(),
                running: of_it().filter(|c| c.state == State::Running).count(),
                total: of.len(),
                folded,
                trouble: of_it().any(|c| {
                    c.state == State::Restarting || c.status.to_lowercase().contains("unhealthy")
                }),
            }));
            if !folded {
                lines.extend(of.into_iter().map(Line::One));
            }
        }
        lines
    }

    /// The line `at` is on now; for a container that is folded away, the one
    /// of its stack.
    fn line_of_place(&self, at: &At) -> Option<usize> {
        let head = |name: &Option<String>| {
            let is = |l: &Line| matches!(l, Line::Stack(h) if h.name == *name);
            self.lines.iter().position(is)
        };
        match at {
            At::Stack(name) => head(name).or_else(|| {
                // no lines of stacks any more: its first container
                let of = |l: &Line| matches!(l, Line::One(i) if self.rows[*i].stack == *name);
                self.lines.iter().position(of)
            }),
            At::One(id) => {
                let is = |l: &Line| matches!(l, Line::One(i) if self.rows[*i].id == *id);
                self.lines.iter().position(is).or_else(|| {
                    let i = *self.order.iter().find(|&&i| self.rows[i].id == *id)?;
                    head(&self.rows[i].stack)
                })
            }
        }
    }

    /// `s`: under their stacks, or one list.
    pub(super) fn toggle_stacks(&mut self) -> Outcome {
        if let Some(why) = self.why_no_stacks() {
            return Outcome::Notice(why);
        }
        let keep = self.at();
        self.by_stack = !self.by_stack;
        self.lay_out(keep);
        Outcome::None
    }

    pub(super) fn why_no_stacks(&self) -> Option<String> {
        (!self.rows.iter().any(|c| c.stack.is_some())).then(|| {
            t(
                "compose나 swarm 스택에 속한 컨테이너가 없음",
                "No container belongs to a compose or swarm stack",
            )
            .into()
        })
    }

    /// Why Enter neither folds nor shows a log.
    pub(super) fn why_no_enter(&self) -> Option<String> {
        match self.lines.get(self.cursor) {
            Some(Line::Stack(_)) => (!self.filter.is_empty()).then(|| {
                t(
                    "거르는 동안에는 접지 않음 (Esc로 거르기를 지움)",
                    "Not folded while a filter is on (Esc clears it)",
                )
                .into()
            }),
            Some(Line::One(_)) => None,
            None => Some(self.no_rows()),
        }
    }

    /// Enter: the logs of a container; a stack folds and opens.
    pub(super) fn enter(&mut self) -> Outcome {
        let Some(Line::Stack(head)) = self.lines.get(self.cursor) else {
            return self.logs_request();
        };
        if let Some(why) = self.why_no_enter() {
            return Outcome::Notice(why);
        }
        let name = head.name.clone();
        if !self.folded.remove(&name) {
            self.folded.insert(name.clone());
        }
        self.lay_out(Some(At::Stack(name)));
        Outcome::None
    }

    /// What a key for one container says where there is none.
    pub(super) fn on_a_stack(&self) -> Outcome {
        if self.lines.is_empty() {
            return Outcome::Notice(self.no_rows());
        }
        Outcome::Notice(
            t(
                "컨테이너 하나에 하는 일: 컨테이너 줄에서 누름",
                "This is for one container: press it on a container's row",
            )
            .into(),
        )
    }
}
