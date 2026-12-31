//! Paths and texts to the clipboard.

use super::*;
use crate::clipboard::{self as clip, Method, Mode, OsCommand, Wrap};

/// What a worker copies with: the programs of the system, and the terminal
/// when none of them did it.
struct Copying {
    cmds: Vec<OsCommand>,
    runner: Arc<dyn clip::ClipRunner>,
    slow: Arc<clip::Slow>,
    /// Not where the setting is to use only programs, nor in the window.
    terminal: Option<Wrap>,
    to_terminal: Sender<(Vec<u8>, String)>,
    misses_xclip: bool,
    say: Sender<String>,
}

impl Copying {
    /// Blocking. Says why, when it is not done.
    fn copy(&self, text: &str) -> bool {
        let Err(e) = clip::copy(&*self.runner, &self.cmds, text, &self.slow) else {
            return true;
        };
        let mut said = crate::tr!("클립보드 복사 실패: {e}", "Clipboard copy failed: {e}");
        if self.misses_xclip {
            said += crate::i18n::t(
                " · xclip을 설치하면 됩니다 (apt/dnf install xclip)",
                " · installing xclip helps (apt/dnf install xclip)",
            );
        }
        // (a terminal does not tell whether it took it)
        let sent = (self.terminal).and_then(|wrap| clip::emit(text.as_bytes(), wrap).ok());
        let _ = match sent {
            Some(bytes) => {
                said += crate::i18n::t(
                    " · 터미널로도 보냄 (OSC 52)",
                    " · sent to the terminal too (OSC 52)",
                );
                self.to_terminal.send((bytes, said)).is_ok()
            }
            None => self.say.send(said).is_ok(),
        };
        false
    }
}

/// Frees the slot however the worker ends.
struct Busy(Arc<AtomicBool>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl App {
    fn copying(&self, cmds: Vec<OsCommand>) -> Copying {
        let wrap = match self.clip_env.tmux {
            true => Wrap::Tmux,
            false => Wrap::Plain,
        };
        let too = self.settings.clipboard != Mode::Off && !self.in_window;
        Copying {
            cmds,
            runner: Arc::clone(&self.clip_runner),
            slow: Arc::clone(&self.clip_slow),
            terminal: too.then_some(wrap),
            to_terminal: self.clip_osc_tx.clone(),
            misses_xclip: self.clip_env.misses_xclip,
            say: self.spawn_tx.clone(),
        }
    }

    /// Copy `text` with `cmds` on a worker; `copied` is said at once.
    fn copy_with(&mut self, cmds: Vec<OsCommand>, text: &str, copied: String) {
        if self.clip_busy.swap(true, Ordering::SeqCst) {
            self.status = Some(
                crate::i18n::t(
                    "이전 클립보드 복사가 아직 진행 중",
                    "The previous clipboard copy is still running",
                )
                .into(),
            );
            return;
        }
        let busy = Busy(Arc::clone(&self.clip_busy));
        let (copying, text) = (self.copying(cmds), text.to_string());
        let started = std::thread::Builder::new()
            .name("hdir-clipboard".into())
            .spawn(move || {
                let _busy = busy;
                copying.copy(&text);
            });
        // a thread that could not start dropped `busy` with its closure
        self.status = Some(match started {
            Ok(_) => copied,
            Err(e) => crate::tr!("클립보드 복사 실패: {e}", "Clipboard copy failed: {e}"),
        });
    }

    /// The OSC 52 sequence queued by [`App::copy_path`], for the main loop to
    /// write between frames (a frontend without a terminal just never calls it).
    pub fn take_osc52(&mut self) -> Option<Vec<u8>> {
        self.osc_out.pop_front()
    }

    pub(super) fn copy_raw_text(&mut self, text: &str, ok_status: String) {
        match clip::decide(self.settings.clipboard, &self.clip_env) {
            Method::Unavailable => {
                self.status = Some(
                    crate::i18n::t(
                        "사용할 수 있는 클립보드 명령이 없음 (clipboard = \"osc52\" 참고)",
                        "No clipboard command available (see clipboard = \"osc52\")",
                    )
                    .into(),
                );
            }
            Method::Osc52(wrap) => match clip::emit(text.as_bytes(), wrap) {
                Ok(bytes) => {
                    self.osc_out.push_back(bytes);
                    self.status = Some(ok_status);
                }
                Err(clip::TooLarge) => {
                    self.status = Some(
                        crate::i18n::t(
                            "너무 많아 복사하지 않음 (OSC 52 한도 초과)",
                            "Too much to copy (over the OSC 52 limit)",
                        )
                        .into(),
                    );
                }
            },
            Method::Os(cmds) => self.copy_with(cmds, text, ok_status),
        }
    }

    /// Ctrl+Insert / Alt+C: copy the full paths of the selection (else the
    /// cursor entry) to the clipboard. A remote panel copies the remote path.
    pub(super) fn copy_path(&mut self) {
        use crate::clipboard::{JoinSep, PathFormat};
        self.copy_paths_as(PathFormat::Absolute, JoinSep::Newline);
    }

    /// Alt+W: open a menu to copy paths in another format and separator.
    pub(super) fn open_copy_path_menu(&mut self) {
        use crate::clipboard::{JoinSep, PathFormat};
        let remote_host = self
            .active_panel()
            .location
            .session()
            .map(|s| s.name.clone());
        let mut choices = vec![
            (PathFormat::Absolute, JoinSep::Newline),
            (PathFormat::Absolute, JoinSep::Space),
            (PathFormat::Relative, JoinSep::Newline),
            (PathFormat::Relative, JoinSep::Space),
            (PathFormat::Name, JoinSep::Newline),
            (PathFormat::Name, JoinSep::Space),
        ];
        let mut items = vec![
            crate::i18n::t("절대 경로 (줄바꿈)", "Absolute path (newline)").to_string(),
            crate::i18n::t("절대 경로 (공백)", "Absolute path (space)").to_string(),
            crate::i18n::t("상대 경로 (줄바꿈)", "Relative path (newline)").to_string(),
            crate::i18n::t("상대 경로 (공백)", "Relative path (space)").to_string(),
            crate::i18n::t("파일명만 (줄바꿈)", "File name only (newline)").to_string(),
            crate::i18n::t("파일명만 (공백)", "File name only (space)").to_string(),
        ];
        if let Some(host) = remote_host {
            choices.push((PathFormat::Remote, JoinSep::Newline));
            choices.push((PathFormat::Remote, JoinSep::Space));
            items.push(crate::tr!(
                "원격 {host}:/경로 (줄바꿈)",
                "Remote {host}:/path (newline)"
            ));
            items.push(crate::tr!(
                "원격 {host}:/경로 (공백)",
                "Remote {host}:/path (space)"
            ));
        }
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(crate::i18n::t("경로 복사", "Copy path"), items, 0),
            kind: MenuKind::CopyPath(choices),
        });
    }

    pub(super) fn copy_paths_as(
        &mut self,
        format: crate::clipboard::PathFormat,
        sep: crate::clipboard::JoinSep,
    ) {
        use crate::clipboard::{self as clip, BadPath, Method, PathFormat};
        let names = self.selected_or_current();
        if names.is_empty() {
            return;
        }
        let panel = self.active_panel();
        let remote_host = panel.location.session().map(|s| s.name.clone());
        let cwd = panel.cwd.clone();

        // For local panels, refuse Windows alias paths (trailing dot/space or \\?\)
        // so plain-text clipboard content never names a different item.
        if remote_host.is_none() {
            for n in &names {
                let p = panel.path_of(n);
                if let Err(msg) = crate::platform::plain_only(&p) {
                    self.status = Some(msg);
                    return;
                }
            }
        }

        // Local Relative needs project_root (.git walk), which calls stat(); run it
        // off the UI thread so slow NFS/SMB mounts never freeze the UI.
        if format == PathFormat::Relative && remote_host.is_none() {
            let method = clip::decide(self.settings.clipboard, &self.clip_env);
            if matches!(method, Method::Unavailable) {
                self.status = Some(
                    crate::i18n::t(
                        "사용할 수 있는 클립보드 명령이 없음 (clipboard = \"osc52\" 참고)",
                        "No clipboard command available (see clipboard = \"osc52\")",
                    )
                    .into(),
                );
                return;
            }
            if self.clip_busy.swap(true, Ordering::SeqCst) {
                self.status = Some(
                    crate::i18n::t(
                        "이전 클립보드 복사가 아직 진행 중",
                        "The previous clipboard copy is still running",
                    )
                    .into(),
                );
                return;
            }
            let copying = self.copying(match &method {
                Method::Os(cmds) => cmds.clone(),
                _ => Vec::new(),
            });
            let tx = self.spawn_tx.clone();
            let osc_tx = self.clip_osc_tx.clone();
            let busy = Busy(Arc::clone(&self.clip_busy));
            let n = names.len();
            let started = std::thread::Builder::new()
                .name("hdir-clipboard".into())
                .spawn(move || {
                    let _busy = busy;
                    let base = clip::project_root(&cwd).unwrap_or_else(|| cwd.clone());
                    let mut formatted = Vec::with_capacity(names.len());
                    for name in &names {
                        match clip::format_path(&cwd, name, PathFormat::Relative, Some(&base), None)
                        {
                            Ok(s) => formatted.push(s),
                            Err(e) => {
                                let why = match e {
                                    BadPath::NotUtf8 => {
                                        crate::i18n::t("UTF-8이 아닌 이름", "a name is not UTF-8")
                                    }
                                    BadPath::Control => crate::i18n::t(
                                        "제어 문자가 든 이름",
                                        "a name has control characters",
                                    ),
                                };
                                let _ = tx.send(crate::tr!(
                                    "복사할 수 없음 ({why}): 붙여 넣을 때 줄이 갈리거나 실행될 수 있음",
                                    "Not copied ({why}): pasting could split lines or run commands"
                                ));
                                return;
                            }
                        }
                    }
                    let text = match clip::format_many(&formatted, sep) {
                        Ok(t) => t,
                        Err(_) => {
                            let _ = tx.send(
                                crate::i18n::t(
                                    "복사할 수 없음 (제어 문자가 든 이름): 붙여 넣을 때 줄이 갈리거나 실행될 수 있음",
                                    "Not copied (a name has control characters): pasting could split lines or run commands",
                                )
                                .into(),
                            );
                            return;
                        }
                    };
                    match method {
                        Method::Unavailable => {}
                        Method::Osc52(wrap) => match clip::emit(text.as_bytes(), wrap) {
                            Ok(bytes) => {
                                let n = formatted.len();
                                let said = crate::tr!(
                                    "{n}개 경로를 터미널로 보냄 (OSC 52)",
                                    "Sent {n} path(s) to the terminal (OSC 52)"
                                );
                                let _ = osc_tx.send((bytes, said));
                            }
                            Err(clip::TooLarge) => {
                                let _ = tx.send(
                                    crate::i18n::t(
                                        "너무 많아 복사하지 않음 (OSC 52 한도 초과)",
                                        "Too much to copy (over the OSC 52 limit)",
                                    )
                                    .into(),
                                );
                            }
                        },
                        Method::Os(_) => {
                            if copying.copy(&text) {
                                let n = formatted.len();
                                let _ = tx.send(crate::tr!(
                                    "{n}개 경로 복사",
                                    "Copied {n} path(s)"
                                ));
                            }
                        }
                    }
                });
            self.status = Some(match started {
                Ok(_) => crate::tr!("{n}개 경로 복사 중…", "Copying {n} path(s)…"),
                Err(e) => crate::tr!("클립보드 복사 실패: {e}", "Clipboard copy failed: {e}"),
            });
            return;
        }

        let base = (format == PathFormat::Relative).then_some(cwd.as_path());
        let mut formatted = Vec::with_capacity(names.len());
        for n in &names {
            match clip::format_path(&cwd, n, format, base, remote_host.as_deref()) {
                Ok(s) => formatted.push(s),
                Err(e) => {
                    let why = match e {
                        BadPath::NotUtf8 => {
                            crate::i18n::t("UTF-8이 아닌 이름", "a name is not UTF-8")
                        }
                        BadPath::Control => {
                            crate::i18n::t("제어 문자가 든 이름", "a name has control characters")
                        }
                    };
                    self.status = Some(crate::tr!(
                        "복사할 수 없음 ({why}): 붙여 넣을 때 줄이 갈리거나 실행될 수 있음",
                        "Not copied ({why}): pasting could split lines or run commands"
                    ));
                    return;
                }
            }
        }
        let text = match clip::format_many(&formatted, sep) {
            Ok(t) => t,
            Err(_) => {
                self.status = Some(
                    crate::i18n::t(
                        "복사할 수 없음 (제어 문자가 든 이름): 붙여 넣을 때 줄이 갈리거나 실행될 수 있음",
                        "Not copied (a name has control characters): pasting could split lines or run commands",
                    )
                    .into(),
                );
                return;
            }
        };
        self.send_to_clipboard(&text, formatted.len());
    }

    fn send_to_clipboard(&mut self, text: &str, n: usize) {
        self.put_on_clipboard(
            text,
            crate::tr!(
                "{n}개 경로를 터미널로 보냄 (OSC 52)",
                "Sent {n} path(s) to the terminal (OSC 52)"
            ),
            crate::tr!("{n}개 경로 복사", "Copied {n} path(s)"),
        );
    }

    /// Copy one value that is no path (an address).
    pub(super) fn copy_value(&mut self, value: &str) {
        self.put_on_clipboard(
            value,
            crate::tr!(
                "{value}: 터미널로 보냄 (OSC 52)",
                "{value}: sent to the terminal (OSC 52)"
            ),
            crate::tr!("복사: {value}", "Copied {value}"),
        );
    }

    /// Copy one value without repeating the value in the status line.
    pub(super) fn copy_value_quiet(&mut self, value: &str) {
        self.put_on_clipboard(
            value,
            crate::i18n::t(
                "값을 터미널로 보냄 (OSC 52)",
                "Sent value to the terminal (OSC 52)",
            )
            .into(),
            crate::i18n::t("값을 복사함", "Copied value").into(),
        );
    }

    /// Put `text` on the clipboard; `sent` and `copied` say what was done.
    fn put_on_clipboard(&mut self, text: &str, sent: String, copied: String) {
        match clip::decide(self.settings.clipboard, &self.clip_env) {
            Method::Unavailable => {
                self.status = Some(
                    crate::i18n::t(
                        "사용할 수 있는 클립보드 명령이 없음 (clipboard = \"osc52\" 참고)",
                        "No clipboard command available (see clipboard = \"osc52\")",
                    )
                    .into(),
                );
            }
            Method::Osc52(wrap) => match clip::emit(text.as_bytes(), wrap) {
                Ok(bytes) => {
                    self.osc_out.push_back(bytes);
                    self.status = Some(sent);
                }
                Err(clip::TooLarge) => {
                    self.status = Some(
                        crate::i18n::t(
                            "너무 많아 복사하지 않음 (OSC 52 한도 초과)",
                            "Too much to copy (over the OSC 52 limit)",
                        )
                        .into(),
                    );
                }
            },
            Method::Os(cmds) => self.copy_with(cmds, text, copied),
        }
    }
}
