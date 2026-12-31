//! What the list of the window has of the registry: its filter, `i`, `u` and
//! `d`, and what stands above it.

use ratatui::crossterm::event::{KeyCode, KeyEvent};

use super::{Outcome, PluginPane};
use crate::i18n::t;
use crate::plugin::catalog::{Mark, Row};
use crate::plugin::registry::Status;

/// What the app says of the registry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Told {
    pub offline: bool,
    /// The registry is being asked.
    pub checking: bool,
    /// Names of the registries of the config, which are not fetched from yet.
    pub others: Vec<String>,
    /// The plugin that is being installed or updated.
    pub writing: Option<String>,
    /// The one that is being removed.
    pub removing: Option<String>,
}

impl PluginPane {
    /// True when something that is drawn changed.
    pub fn tell(&mut self, told: Told) -> bool {
        let changed = self.registry != told;
        self.registry = told;
        changed
    }

    /// Read the plugins and the kept index again.
    pub fn rescan(&mut self) {
        self.scan();
    }

    /// The rows the filter leaves, as indices.
    pub(super) fn visible(&self) -> Vec<usize> {
        let word = self.list_filter.to_lowercase();
        let has = |r: &Row| {
            let texts = [&r.name, &r.title, &r.about.0, &r.about.1];
            texts.iter().any(|t| t.to_lowercase().contains(&word))
        };
        let rows = self.listing.rows.iter().enumerate();
        rows.filter(|(_, r)| word.is_empty() || has(r))
            .map(|(i, _)| i)
            .collect()
    }

    /// The row under the cursor of the list.
    pub(super) fn current(&self) -> Option<&Row> {
        let at = *self.visible().get(self.cursor)?;
        self.listing.rows.get(at)
    }

    pub(super) fn set_list_filter(&mut self, filter: String) {
        self.list_filter = filter;
        self.cursor = 0;
        self.top = 0;
    }

    /// True when the key was taken by the filter; the others move the cursor.
    pub(super) fn list_typing_key(&mut self, key: &KeyEvent, plain: bool) -> bool {
        match key.code {
            KeyCode::Enter => self.list_typing = false,
            KeyCode::Esc => {
                self.list_typing = false;
                self.set_list_filter(String::new());
            }
            KeyCode::Backspace => {
                let mut filter = self.list_filter.clone();
                filter.pop();
                self.set_list_filter(filter);
            }
            KeyCode::Char(c) if plain && !c.is_control() => {
                let filter = format!("{}{c}", self.list_filter);
                self.set_list_filter(filter);
            }
            // they ask to remove: not in the press that ends the typing
            KeyCode::F(8) | KeyCode::Delete => self.list_typing = false,
            _ => return false,
        }
        true
    }

    /// Why the plugin of this name cannot be opened or written now.
    pub(super) fn locked(&self, name: &str) -> Option<String> {
        if self.registry.removing.as_deref() == Some(name) {
            return Some(crate::tr!("{name}: 제거하는 중", "{name}: being removed"));
        }
        let writing = self.registry.writing.as_deref() == Some(name);
        writing.then(|| {
            crate::tr!(
                "{name}: 설치하거나 업데이트하는 중",
                "{name}: being installed or updated"
            )
        })
    }

    /// Why nothing of the registry can be done.
    fn no_registry(&self) -> Option<String> {
        if self.source.is_none() {
            return Some(t("저장소를 쓸 수 없음", "The registry is not available").into());
        }
        self.registry.offline.then(|| {
            t(
                "오프라인 모드: 저장소를 보지 않음 (내려받은 묶음은 hdir plugin install --from)",
                "Offline mode: the registry is not asked (hdir plugin install --from takes a downloaded bundle)",
            )
            .into()
        })
    }

    pub(super) fn install_row(&self) -> Outcome {
        if let Some(why) = self.no_registry() {
            return Outcome::Notice(why);
        }
        let Some(row) = self.current() else {
            return Outcome::None;
        };
        let name = &row.name;
        let why = match row.mark {
            Some(Mark::Is(Status::NotInstalled)) if row.dir.is_none() => {
                return Outcome::Install(Box::new(row.clone()));
            }
            Some(Mark::Is(Status::Withdrawn)) => {
                let why = row.withdrawn.clone().unwrap_or_default();
                crate::tr!("{name}: 철회됨 ({why})", "{name}: withdrawn ({why})")
            }
            Some(Mark::Is(Status::NeedsNewer)) => {
                crate::tr!("{name}: 더 새 hdir가 필요함", "{name}: needs a newer hdir")
            }
            Some(Mark::Is(Status::OldFormat)) => {
                crate::tr!("{name}: 옛 플러그인 형식", "{name}: an older plugin format")
            }
            Some(Mark::NotForOs) => {
                crate::tr!("{name}: 이 OS용이 아님", "{name}: not for this system")
            }
            None => crate::tr!(
                "{name}: 저장소 목록에 없음",
                "{name}: not in the registry's list"
            ),
            Some(_) => crate::tr!("{name}: 이미 있음", "{name}: it is there already"),
        };
        Outcome::Notice(why)
    }

    pub(super) fn update_row(&self) -> Outcome {
        if let Some(why) = self.no_registry() {
            return Outcome::Notice(why);
        }
        let Some(row) = self.current() else {
            return Outcome::None;
        };
        let name = &row.name;
        if row.installed.is_some() && row.dir.is_some() {
            return Outcome::Update(name.clone());
        }
        Outcome::Notice(match row.dir {
            Some(_) => crate::tr!(
                "{name}: 저장소에서 넣은 것이 아님",
                "{name}: not installed from the registry"
            ),
            None => crate::tr!(
                "{name}: 설치되지 않음 (i로 설치)",
                "{name}: not installed (i installs)"
            ),
        })
    }

    /// `d`: of this computer alone, so also in the offline mode.
    pub(super) fn remove_row(&self) -> Outcome {
        let Some(row) = self.current() else {
            return Outcome::None;
        };
        let absent = matches!(
            row.mark,
            Some(Mark::Is(Status::NotInstalled) | Mark::NotForOs)
        );
        if row.dir.is_none() && absent {
            let name = &row.name;
            return Outcome::Notice(crate::tr!(
                "{name}: 설치되어 있지 않음",
                "{name}: not installed"
            ));
        }
        // (the name that is drawn may be another folder's)
        let folder = row.dir.as_ref().and_then(|d| d.file_name());
        let name = folder.map(|n| n.to_string_lossy().into_owned());
        Outcome::Remove(name.unwrap_or_else(|| row.name.clone()))
    }

    /// What is said of the registry above the list, and whether it is a
    /// warning.
    pub(super) fn registry_notes(&self) -> Vec<(String, bool)> {
        let mut notes = Vec::new();
        if self.source.is_none() {
            return notes;
        }
        if self.registry.offline {
            let said = t(
                "오프라인 모드: 저장소를 보지 않음",
                "Offline mode: the registry is not asked",
            );
            notes.push((said.into(), false));
        } else if self.registry.checking {
            let said = t("저장소 확인 중…", "Looking at the registry…");
            notes.push((said.into(), false));
        } else if let Some(why) = &self.listing.why {
            let when = match self.listing.checked {
                0 => t("받은 적 없음", "never").to_string(),
                secs => crate::dircmp_view::local_time(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs),
                ),
            };
            let said = crate::tr!(
                "저장소를 볼 수 없음 ({why}) · 마지막으로 받은 때 {when}",
                "Cannot see the registry ({why}) · last fetched {when}"
            );
            notes.push((said, true));
        }
        if !self.registry.others.is_empty() {
            let names = self.registry.others.join(", ");
            let said = crate::tr!(
                "더한 저장소(아직 받지 않음): {names}",
                "Added registries (not fetched yet): {names}"
            );
            notes.push((said, false));
        }
        notes
    }
}
