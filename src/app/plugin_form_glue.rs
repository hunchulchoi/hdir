//! The form before an action of a plugin that asks for something (HDIR-550,
//! docs/plugins.md 3.4). What was typed is kept until hdir ends, in memory
//! only: it may hold a token. The values of a deploy recipe are asked for in
//! the same form (HDIR-571).

use std::collections::HashMap;
use std::path::PathBuf;

use super::plugin_action_glue::Pending;
use super::*;
use crate::i18n::t;
use crate::plugin::fields::Field;
use crate::plugin_form::{Event, PluginForm};
use crate::recipes::Recipe;

/// What the form is for.
pub(super) enum For {
    Action(Box<Pending>),
    Recipe(String, Arc<Recipe>),
}

pub(super) struct Open {
    pub(super) form: PluginForm,
    pub(super) of: For,
    /// To know it again by, when the clipboard has been read.
    began: Instant,
}

/// Name and answer of each field, by the plugin's folder and the action.
pub(super) type Drafts = HashMap<(PathBuf, String), Vec<(String, String)>>;

fn draft_of(pending: &Pending) -> (PathBuf, String) {
    let action = pending.order.action.title.clone();
    (pending.job.plugin_dir.clone(), action)
}

impl App {
    /// `why`: the command did not take what was filled in the last time.
    pub(super) fn open_plugin_form(&mut self, pending: Pending, why: Option<String>) {
        if self.plugin_acts.form.is_some() {
            return;
        }
        let last = self.plugin_acts.drafts.get(&draft_of(&pending));
        let mut form = PluginForm::new(
            pending.name(),
            pending.order.action.fields.clone(),
            last.map_or(&[], Vec::as_slice),
            self.mono_ms(),
        );
        if why.is_some() {
            // (it is said in the form now)
            self.status = None;
        }
        form.error = why;
        self.plugin_acts.form = Some(Open {
            form,
            of: For::Action(Box::new(pending)),
            began: (self.mono)(),
        });
    }

    /// The same for what the recipe `name` asks for; `last`: what was typed
    /// before.
    pub(super) fn open_recipe_form(
        &mut self,
        name: String,
        recipe: Arc<Recipe>,
        fields: Vec<Field>,
        last: &[(String, String)],
        why: Option<String>,
    ) {
        if self.plugin_acts.form.is_some() {
            return;
        }
        let title = crate::compare_view::sanitize(&name);
        let mut form = PluginForm::new(title, fields, last, self.mono_ms());
        form.error = why;
        form.verb = t("미리보기", "Preview");
        self.plugin_acts.form = Some(Open {
            form,
            of: For::Recipe(name, recipe),
            began: (self.mono)(),
        });
    }

    /// The next key goes to the form.
    pub(super) fn plugin_form_has_keys(&self) -> bool {
        self.plugin_acts.form.is_some()
            && !self.box_is_open()
            && !self.jobwin.is_open()
            && !self.quit_block.is_open()
            && self.dialog.is_none()
            && self.cmdline.is_none()
            && self.filter_input.is_none()
    }

    pub(super) fn plugin_form_began(&self) -> Option<Instant> {
        self.plugin_acts.form.as_ref().map(|open| open.began)
    }

    /// A paste in one piece.
    pub(super) fn paste_into_plugin_form(&mut self, text: &str) -> bool {
        let now = self.mono_ms();
        if let Some(open) = self.plugin_acts.form.as_mut() {
            open.form.paste(text, now);
        }
        true
    }

    pub(super) fn handle_plugin_form_key(&mut self, key: KeyEvent) {
        let now = self.mono_ms();
        let burst = self.key_is_pasted();
        let Some(open) = self.plugin_acts.form.as_mut() else {
            return;
        };
        let many = open.form.on_text();
        match key.code {
            // keys that queued up, or were pasted: this Enter was not meant
            // for it. (The end of a pasted line is no way to the button.)
            KeyCode::Enter if burst && many != Some(true) => return,
            KeyCode::Tab if burst && many.is_some() => return open.form.pasted_tab(now),
            _ => {}
        }
        let event = open.form.key(key, now);
        if event == Event::None {
            return;
        }
        let Some(Open { form, of, .. }) = self.plugin_acts.form.take() else {
            return;
        };
        let mut pending = match of {
            For::Action(pending) => *pending,
            For::Recipe(name, recipe) => {
                if event == Event::Run {
                    let names = recipe.ask.iter().map(|a| a.name.clone());
                    let typed = names.zip(form.answers()).collect();
                    self.recipe_values(name, recipe, typed);
                }
                return;
            }
        };
        let typed = form.typed();
        let kept = !typed.is_empty();
        match kept {
            true => (self.plugin_acts.drafts).insert(draft_of(&pending), typed),
            false => self.plugin_acts.drafts.remove(&draft_of(&pending)),
        };
        if event == Event::Run {
            pending.order.answers = form.answers();
            self.run_plugin_worker(pending);
        } else if kept {
            let name = pending.name();
            self.status = Some(crate::tr!(
                "{name}: 실행하지 않음 · 쓴 글은 hdir를 끌 때까지 남아 있음",
                "{name}: not run · the text you typed is kept until hdir ends"
            ));
        }
    }

    /// The form of a window that is gone goes with it.
    pub(super) fn tick_plugin_form(&mut self) -> bool {
        let Some(open) = &self.plugin_acts.form else {
            return false;
        };
        let there = match &open.of {
            For::Action(pending) => self.plugin_window_is(pending.serial),
            For::Recipe(..) => self.recipes.is_some(),
        };
        if there {
            return false;
        }
        self.plugin_acts.form = None;
        self.status = Some(t("창이 닫혀 실행하지 않음", "The window closed: not run").into());
        true
    }
}
