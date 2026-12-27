//! Opening a folder in an editor or a terminal of its own.

use super::*;

impl App {
    /// Alt+E: open the active panel's folder in the configured (or default) IDE.
    pub(super) fn open_in_ide(&mut self) {
        let panel = self.active_panel();
        if panel.location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 IDE를 열 수 없음",
                    "Cannot open an IDE on a remote panel",
                )
                .into(),
            );
            return;
        }
        if panel.location.is_list() {
            self.status = Some(
                crate::i18n::t(
                    "검색 결과 목록에서는 IDE를 열 수 없음",
                    "Cannot open an IDE on a search result list",
                )
                .into(),
            );
            return;
        }
        let cwd = panel.cwd.clone();
        if let Err(msg) = crate::platform::plain_only(&cwd) {
            self.status = Some(msg);
            return;
        }
        let path_env = std::env::var_os("PATH");
        let ide_cmd = self.settings.ide.clone().or_else(|| {
            launcher::find_default_ide(|p| crate::clipboard::on_path(p, path_env.as_deref()))
                .map(str::to_owned)
        });
        let Some(cmd) = ide_cmd else {
            self.status = Some(
                crate::i18n::t(
                    "설치된 IDE를 찾을 수 없음 (config.toml의 ide 설정 참고)",
                    "No IDE found (see ide setting in config.toml)",
                )
                .into(),
            );
            return;
        };
        let argv = match launcher::ide_argv(&cmd, &cwd) {
            Ok(a) => a,
            Err(e) => {
                self.status = Some(e);
                return;
            }
        };
        let started = self.launcher.spawn_detached(&argv, &cwd);
        if let Err(e) = &started {
            self.tell_not_started(&cmd, e);
        }
        self.status = Some(match started {
            Ok(()) => crate::tr!("IDE로 열기: {cmd}", "Opened in IDE: {cmd}"),
            Err(e) => crate::tr!("IDE 실행 실패: {e}", "Failed to open IDE: {e}"),
        });
    }

    /// Alt+N: open a new terminal window at the active panel's folder.
    pub(super) fn open_in_terminal(&mut self) {
        let panel = self.active_panel();
        if panel.location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 새 터미널을 열 수 없음",
                    "Cannot open a terminal on a remote panel",
                )
                .into(),
            );
            return;
        }
        if panel.location.is_list() {
            self.status = Some(
                crate::i18n::t(
                    "검색 결과 목록에서는 새 터미널을 열 수 없음",
                    "Cannot open a terminal on a search result list",
                )
                .into(),
            );
            return;
        }
        let cwd = panel.cwd.clone();
        self.open_terminal_at(cwd);
    }

    pub(super) fn open_terminal_at(&mut self, cwd: PathBuf) {
        if let Err(msg) = crate::platform::plain_only(&cwd) {
            self.status = Some(msg);
            return;
        }
        let path_env = std::env::var_os("PATH");
        let argv = match launcher::terminal_argv(
            launcher::TargetOs::current(),
            self.settings.terminal.as_deref(),
            &cwd,
            |p| crate::clipboard::on_path(p, path_env.as_deref()),
        ) {
            Ok(a) => a,
            Err(e) => {
                self.status = Some(e);
                return;
            }
        };
        let name = argv[0].to_string_lossy().into_owned();
        let started = self.launcher.spawn_detached(&argv, &cwd);
        if let Err(e) = &started {
            self.tell_not_started(&name, e);
        }
        self.status = Some(match started {
            Ok(()) => crate::tr!("새 터미널 열기: {name}", "Opened terminal: {name}"),
            Err(e) => crate::tr!("터미널 실행 실패: {e}", "Failed to open terminal: {e}"),
        });
    }
}
