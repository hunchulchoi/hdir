//! The six tool windows in the app: the one that is open, its size, its keys
//! and how it is drawn. A tool window lies over both panels and takes all
//! keys until it is closed.

use super::*;
use crate::toolwin::{self, Kind, MODAL_MIN_WIDTH};
use unicode_width::UnicodeWidthStr;

impl App {
    /// The tool window on screen. A log follow takes the place of the one
    /// its logs were opened from.
    pub(super) fn tool_window(&self) -> Option<Kind> {
        if self.du.is_some() {
            Some(Kind::DiskUsage)
        } else if self.monitor.is_some() {
            Some(Kind::Monitor)
        } else if self.follow.is_some() {
            None
        } else if self.docker.is_some() {
            Some(Kind::Docker)
        } else if self.services.is_some() {
            Some(Kind::Services)
        } else if self.cron.is_some() {
            Some(Kind::Cron)
        } else if self.git.is_some() {
            Some(Kind::Git)
        } else {
            None
        }
    }

    pub(super) fn du_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::DiskUsage)
    }

    pub(super) fn monitor_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Monitor)
    }

    pub(super) fn docker_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Docker)
    }

    pub(super) fn services_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Services)
    }

    pub(super) fn cron_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Cron)
    }

    pub(super) fn git_takes_keys(&self) -> bool {
        self.tool_window() == Some(Kind::Git)
    }

    /// The size flag of the pane of `kind`, when it is open.
    fn tool_pane_size(&mut self, kind: Kind) -> Option<&mut bool> {
        match kind {
            Kind::DiskUsage => self.du.as_mut().map(|p| &mut p.full),
            Kind::Monitor => self.monitor.as_mut().map(|p| &mut p.full),
            Kind::Docker => self.docker.as_mut().map(|p| &mut p.full),
            Kind::Services => self.services.as_mut().map(|p| &mut p.full),
            Kind::Cron => self.cron.as_mut().map(|p| &mut p.full),
            Kind::Git => self.git.as_mut().map(|p| &mut p.full),
        }
    }

    /// The open window covers the whole screen: its size says so, or the
    /// screen has no room around a smaller one.
    pub(super) fn tool_full(&self) -> bool {
        let asked = match self.tool_window() {
            Some(Kind::DiskUsage) => self.du.as_ref().is_some_and(|p| p.full),
            Some(Kind::Monitor) => self.monitor.as_ref().is_some_and(|p| p.full),
            Some(Kind::Docker) => self.docker.as_ref().is_some_and(|p| p.full),
            Some(Kind::Services) => self.services.as_ref().is_some_and(|p| p.full),
            Some(Kind::Cron) => self.cron.as_ref().is_some_and(|p| p.full),
            Some(Kind::Git) => self.git.as_ref().is_some_and(|p| p.full),
            None => return false,
        };
        asked || self.term_width < MODAL_MIN_WIDTH
    }

    /// After a key: keep the size the window is in now for the next time. On
    /// a screen too narrow to show the other one, `f` changes nothing.
    pub(super) fn keep_tool_size(&mut self) {
        let Some(kind) = self.tool_window() else {
            return;
        };
        let narrow = self.term_width < MODAL_MIN_WIDTH;
        let kept = self.tool_sizes.full(kind);
        let Some(size) = self.tool_pane_size(kind) else {
            return;
        };
        if narrow {
            *size = kept;
        } else {
            let now = *size;
            self.tool_sizes.set(kind, now);
        }
    }

    pub(super) fn handle_tool_key(&mut self, kind: Kind, key: KeyEvent) {
        match kind {
            Kind::DiskUsage => self.handle_du_key(key),
            Kind::Monitor => self.handle_monitor_key(key),
            Kind::Docker => self.handle_docker_key(key),
            Kind::Services => self.handle_services_key(key),
            Kind::Cron => self.handle_cron_key(key),
            Kind::Git => self.handle_git_key(key),
        }
    }

    /// The key hint of the window, `width` columns for it.
    fn tool_hint(&self, kind: Kind, width: usize) -> String {
        let km = &self.settings.keymap;
        let menu = self.settings.leader.keys.first().copied();
        match kind {
            Kind::DiskUsage => du_view::hint(km, width),
            Kind::Monitor => {
                let tab = self.monitor.as_ref().map(MonitorPane::tab);
                monitor_view::hint(width, tab.unwrap_or(self.monitor_tab))
            }
            Kind::Docker => crate::docker_view::hint(width, menu),
            Kind::Services => crate::services_view::hint(width, menu),
            Kind::Cron => crate::cron_view::hint(width, menu),
            Kind::Git => self
                .git
                .as_ref()
                .map_or_else(String::new, |p| p.hint(width, menu)),
        }
    }

    /// The bottom line of the window. It covers the status line, so what that
    /// says (and a question that waits) goes in front of the keys, and leaves
    /// room for the way out.
    fn tool_footer(&self, kind: Kind, width: usize, notice: &Option<String>) -> String {
        let said = self
            .status_with_notice(self.status.as_deref())
            .or_else(|| notice.clone())
            .filter(|said| !said.is_empty());
        let Some(said) = said else {
            return self.tool_hint(kind, width);
        };
        let least = match kind {
            Kind::Git => self.git.as_ref().map_or(0, |p| p.way_out().width()),
            _ => "Esc ".width() + crate::i18n::t("닫기", "close").width(),
        };
        let said = crate::dialog::middle(&said, width.saturating_sub(least + 3));
        let left = width.saturating_sub(said.width() + 3);
        format!("{said} · {}", self.tool_hint(kind, left))
    }

    pub(super) fn draw_tool_window(
        &mut self,
        frame: &mut Frame,
        kind: Kind,
        notice: &Option<String>,
    ) {
        let full = self.tool_full();
        let area = if full {
            frame.area()
        } else {
            toolwin::modal_rect(frame.area())
        };
        // the box and the leading space are not for the hint
        let hint = self.tool_footer(kind, area.width.saturating_sub(3).into(), notice);
        if !full {
            crate::dialog::clear(frame, area);
        }
        let theme = &self.theme;
        match kind {
            Kind::DiskUsage => {
                if let Some(p) = self.du.as_mut() {
                    du_view::render(frame, area, p, theme, &hint);
                }
            }
            Kind::Monitor => {
                if let Some(p) = self.monitor.as_mut() {
                    monitor_view::render(frame, area, p, theme, &hint);
                }
            }
            Kind::Docker => {
                if let Some(p) = self.docker.as_mut() {
                    crate::docker_view::render(frame, area, p, theme, &hint);
                }
            }
            Kind::Services => {
                if let Some(p) = self.services.as_mut() {
                    crate::services_view::render(frame, area, p, theme, &hint);
                }
            }
            Kind::Cron => {
                if let Some(p) = self.cron.as_mut() {
                    crate::cron_view::render(frame, area, p, theme, &hint);
                }
            }
            Kind::Git => {
                if let Some(p) = self.git.as_mut() {
                    crate::git_view::render(frame, area, p, theme, &hint);
                }
            }
        }
    }
}
