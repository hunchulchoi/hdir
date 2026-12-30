//! HDIR-13: the F3 viewer.

use super::*;
use crate::config::ImagePreview;

impl ViewerLoaded {
    /// `read`: the content and, where it is the whole of the file at `path`,
    /// its text ([`preview::with_text`]). `stop`: nobody waits for it now.
    pub(super) fn new(
        path: &Path,
        read: (Preview, Option<String>),
        skipped: usize,
        (env_secret, mask_env): (bool, bool),
        stop: &std::sync::atomic::AtomicBool,
    ) -> Self {
        let (preview, text) = read;
        let hide = env_secret && mask_env;
        let masked = hide
            .then(|| crate::viewer::MaskedEnv::from_preview(&preview, skipped))
            .flatten();
        let fold =
            (text.filter(|_| !hide)).and_then(|text| crate::fold_doc::view(path, &text, stop));
        Self {
            preview,
            skipped,
            env_secret,
            masked,
            fold,
        }
    }
}

impl App {
    /// F3: view the current file (directories and `..` do nothing).
    pub(super) fn open_viewer(&mut self) {
        if self.active_panel().location.is_archive() {
            self.view_archive_entry();
            return;
        }
        if let Some(path) = self.current_file() {
            match self.active_panel().location.session().cloned() {
                Some(session) => self.view_remote(session, path),
                None => self.view_path(path),
            }
        }
    }

    /// The active panel's cursor entry when it is a file (not `..`/a dir).
    pub(super) fn current_file(&self) -> Option<PathBuf> {
        let panel = self.active_panel();
        let e = panel.current()?;
        let is_dir = match e.kind {
            EntryKind::Parent | EntryKind::Dir => true,
            EntryKind::Symlink { target_is_dir } => target_is_dir,
            EntryKind::File => false,
        };
        (!is_dir).then(|| panel.entry_path(e))
    }

    /// F3 / Enter on a file inside an archive: a worker takes the start of
    /// the entry out to a temp file, reads it like any file, and removes it.
    pub(super) fn view_archive_entry(&mut self) {
        // (Enter comes here too, without having asked)
        if let Some(why) = self.why_no_view() {
            self.status = Some(why);
            return;
        }
        let panel = self.active_panel();
        let (Some(e), Some(sess)) = (panel.current(), panel.location.archive().cloned()) else {
            return;
        };
        let Some(inner) = crate::archive::inner_of(&panel.cwd, &sess.path) else {
            return;
        };
        let (name, shown) = (e.name.clone(), panel.cwd.join(&e.os_name));
        self.status = None;
        self.viewer_session = None;
        self.viewer_readonly = Some(ViewerReadOnly::Archive);
        let mut v = Viewer::loading(shown.clone());
        let mask_env = self.settings.mask_env;
        v.mask_env = mask_env;
        v.truecolor = self.truecolor;
        self.viewer = Some(v);
        let (tx, rx) = mpsc::channel();
        let loader = Arc::clone(&self.viewer_loader);
        let load = ViewerLoad::new(rx);
        let dropped = Arc::clone(&load.dropped);
        std::thread::spawn(move || {
            // one byte more than the viewer shows: it marks the cut
            let max = preview::Limits::VIEWER.max_bytes as u64 + 1;
            let never = std::sync::atomic::AtomicBool::new(false);
            let read = preview::with_text(|| {
                archive_entry_preview(&sess, &inner, &name, &loader, max, &never)
            });
            let secret = (crate::env_guard::is_secret_env_path(&shown), mask_env);
            let _ = tx.send(ViewerLoaded::new(&shown, read, 0, secret, &dropped));
        });
        self.viewer_load = Some(load);
    }

    pub(super) fn view_path(&mut self, path: PathBuf) {
        self.status = None;
        self.viewer_session = None;
        self.viewer_readonly = None;
        let mut v = Viewer::loading(path.clone());
        v.mask_env = self.settings.mask_env;
        v.truecolor = self.truecolor;
        self.viewer = Some(v);
        self.start_viewer_load(path);
    }

    /// Open the bundled `README.md` in the built-in Markdown viewer
    /// (read-only). The file that was being viewed comes back after it.
    pub(super) fn open_bundled_readme(&mut self) {
        self.status = None;
        if self.viewer_readonly != Some(ViewerReadOnly::BundledDoc) {
            self.viewer_back = self.viewer.take().map(|viewer| {
                Box::new(ViewerBack {
                    viewer,
                    readonly: self.viewer_readonly,
                    session: self.viewer_session.take(),
                    load: self.viewer_load.take(),
                })
            });
        }
        self.viewer_session = None;
        self.viewer_load = None;
        self.viewer_readonly = Some(ViewerReadOnly::BundledDoc);
        let mut v = Viewer::from_markdown(
            // (no file: nothing may read or edit one of this name)
            PathBuf::from("(hdir)/README.md"),
            crate::BUNDLED_README,
        );
        v.truecolor = self.truecolor;
        self.viewer = Some(v);
    }

    /// The viewer opened at `line` (a search hit), `query` what `n` finds.
    /// `expect` is the text the line held when found (the file may have
    /// changed since). A line past what the viewer reads at once is read
    /// as a window around it.
    pub(super) fn view_path_at(
        &mut self,
        path: PathBuf,
        line: usize,
        query: Option<String>,
        expect: Option<String>,
    ) {
        self.status = None;
        self.viewer_session = None;
        self.viewer_readonly = None;
        let mut v = Viewer::loading_at(path.clone(), line, query).expecting(expect);
        let mask_env = self.settings.mask_env;
        v.mask_env = mask_env;
        v.truecolor = self.truecolor;
        self.viewer = Some(v);
        let (tx, rx) = mpsc::channel();
        let loader = Arc::clone(&self.viewer_loader);
        let load = ViewerLoad::new(rx);
        let dropped = Arc::clone(&load.dropped);
        std::thread::spawn(move || {
            let env_secret = if mask_env {
                crate::env_guard::is_secret_env_resolved(&path)
            } else {
                crate::env_guard::is_secret_env_path(&path)
            };
            let (whole, text) = preview::with_text(|| loader(&path));
            let short =
                matches!(&whole, Preview::Text { lines, truncated: true } if lines.len() < line);
            let (preview, skipped) = match short {
                false => (whole, 0),
                true => match crate::search_view::read_view_window(&path, line) {
                    Ok(w) => (
                        Preview::Text {
                            lines: w.lines,
                            truncated: true,
                        },
                        w.first - 1,
                    ),
                    Err(_) => (whole, 0),
                },
            };
            let (read, secret) = ((preview, text), (env_secret, mask_env));
            let _ = tx.send(ViewerLoaded::new(&path, read, skipped, secret, &dropped));
        });
        self.viewer_load = Some(load);
    }

    /// F3 / Enter / Open-with on a remote file: read its head over ssh.
    pub(super) fn view_remote(&mut self, session: Arc<RemoteSession>, path: PathBuf) {
        self.status = None;
        self.viewer_readonly = None;
        self.viewer_session = Some(session);
        let mut v = Viewer::loading(path.clone());
        v.mask_env = self.settings.mask_env;
        v.truecolor = self.truecolor;
        self.viewer = Some(v);
        self.start_viewer_load(path);
    }

    /// The viewer on a server's file at `line` (a line found there): its
    /// head as F3 reads it, or past that, the lines around `line`
    /// ([`crate::grep_remote::window_cmd`]).
    pub(super) fn view_remote_at(
        &mut self,
        session: Arc<RemoteSession>,
        path: PathBuf,
        line: usize,
        query: Option<String>,
        expect: Option<String>,
    ) {
        self.status = None;
        self.viewer_readonly = None;
        self.viewer_session = Some(Arc::clone(&session));
        let mut v = Viewer::loading_at(path.clone(), line, query).expecting(expect);
        let mask_env = self.settings.mask_env;
        v.mask_env = mask_env;
        v.truecolor = self.truecolor;
        self.viewer = Some(v);
        let (tx, rx) = mpsc::channel();
        let load = ViewerLoad::new(rx);
        let dropped = Arc::clone(&load.dropped);
        std::thread::spawn(move || {
            let env_secret = if mask_env {
                remote_ops::is_secret_env_remote_probe(&session, &path)
            } else {
                crate::env_guard::is_secret_env_path(&path)
            };
            let (head, text) = preview::with_text(|| {
                remote_ops::preview(&session, &path, preview::Limits::VIEWER)
            });
            let short =
                matches!(&head, Preview::Text { lines, truncated: true } if lines.len() < line);
            let (preview, skipped) = if short {
                let bytes = crate::platform::remote_bytes(path.as_os_str());
                let (cmd, first) = crate::grep_remote::window_cmd(&bytes, line);
                match session.exec(&cmd) {
                    Ok(out) if out.code == Some(0) && !out.stdout.is_empty() => (
                        Preview::Text {
                            lines: crate::grep_remote::window_lines(&out.stdout),
                            truncated: true,
                        },
                        first - 1,
                    ),
                    _ => (head, 0),
                }
            } else {
                (head, 0)
            };
            let (read, secret) = ((preview, text), (env_secret, mask_env));
            let _ = tx.send(ViewerLoaded::new(&path, read, skipped, secret, &dropped));
        });
        self.viewer_load = Some(load);
    }

    /// Read `path` for the open viewer on a worker; replaces (abandons) any
    /// load still running.
    pub(super) fn start_viewer_load(&mut self, path: PathBuf) {
        let (tx, rx) = mpsc::channel();
        let loader = Arc::clone(&self.viewer_loader);
        let session = self.viewer_session.clone();
        let mask_env = self.settings.mask_env;
        let pictures = self.settings.image_preview;
        let wish = self.picture_wish();
        let load = ViewerLoad::new(rx);
        let dropped = Arc::clone(&load.dropped);
        std::thread::spawn(move || {
            let env_secret = match (&session, mask_env) {
                (Some(s), true) => remote_ops::is_secret_env_remote_probe(s, &path),
                (Some(_), false) => crate::env_guard::is_secret_env_path(&path),
                (None, true) => crate::env_guard::is_secret_env_resolved(&path),
                (None, false) => crate::env_guard::is_secret_env_path(&path),
            };
            let read = preview::with_text(|| match session {
                Some(s) => remote_ops::preview(&s, &path, preview::Limits::VIEWER),
                None => {
                    // a secret file is not even decoded
                    let asked = pictures != ImagePreview::Off && !(mask_env && env_secret);
                    crate::picture::sending(wish, || {
                        crate::picture::asked_if(asked, &dropped, || loader(&path))
                    })
                }
            });
            let secret = (env_secret, mask_env);
            let _ = tx.send(ViewerLoaded::new(&path, read, 0, secret, &dropped));
        });
        self.viewer_load = Some(load);
    }

    fn close_viewer(&mut self) {
        let seen = self.viewer.as_mut().and_then(|v| v.seen.take());
        self.status = self.status.take().or(seen);
        if self.viewer_readonly == Some(ViewerReadOnly::BundledDoc)
            && let Some(back) = self.viewer_back.take()
        {
            self.viewer = Some(back.viewer);
            self.viewer_readonly = back.readonly;
            self.viewer_session = back.session;
            self.viewer_load = back.load;
            return;
        }
        self.viewer_back = None;
        self.viewer = None;
        self.viewer_readonly = None;
        self.viewer_session = None;
        self.viewer_load = None; // abandon: the worker's send just fails
        // the viewer may have downloaded what the preview left unread
        self.reread_local_note();
    }

    /// Read again when the preview says its content is not downloaded: it may
    /// be here now, with the size and time it had.
    pub(super) fn reread_local_note(&mut self) {
        if matches!(&self.preview.shown, Some((t, p)) if t.session.is_none() && is_away_note(p)) {
            self.preview_refresh();
        }
    }

    /// Apply a finished viewer load; returns true when the screen changed.
    pub(super) fn tick_viewer_load(&mut self) -> bool {
        let Some(load) = self.viewer_load.as_ref() else {
            return false;
        };
        let got = match load.rx.try_recv() {
            Ok(got) => got,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => ViewerLoaded {
                preview: Preview::Error(crate::i18n::t("읽기 중단됨", "Read aborted").into()),
                skipped: 0,
                env_secret: false,
                masked: None,
                fold: None,
            },
        };
        self.viewer_load = None;
        let Some(v) = self.viewer.as_mut() else {
            return false;
        };
        // (a line that was asked for is one of the source)
        let raw = v.waits_for_line();
        v.set_preview_at_with_env(got.preview, got.skipped, got.env_secret, got.masked);
        if let Some(tree) = got.fold {
            v.set_fold(tree, raw);
        }
        true
    }

    /// F1 inside the viewer: help for the viewer keys only.
    pub(super) fn open_viewer_help(&mut self) {
        self.open_help_box(Page::ViewerHelp);
    }

    pub(super) fn handle_viewer_key(&mut self, key: KeyEvent) {
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        if v.typing() && v.input_key(key) {
            return;
        }
        // what was said is read by now
        v.notice = None;
        v.seen = self.status.take().or(v.seen.take());
        let Some(action) = self.settings.keymap.lookup(Context::Viewer, &key) else {
            if let Some(out) = v.fold_key(&key) {
                if let crate::fold_view::Outcome::Copy(text, _) = out {
                    let done = crate::i18n::t("JSON으로 복사", "Copied as JSON");
                    self.copy_raw_text(&text, done.into());
                }
                return;
            }
            if !self.open_leader(&key, Context::Viewer) {
                self.hint_unbound(&key, Context::Viewer);
            }
            return;
        };
        self.viewer_action(action);
    }

    /// An action of the viewer's keymap (a key, or the leader menu).
    pub(super) fn viewer_action(&mut self, action: Action) {
        if let Some(why) = self.why_not(Context::Viewer, action) {
            self.status = Some(why);
            return;
        }
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        match action {
            Action::Edit if self.viewer_session.is_some() => {
                let path = v.path.clone();
                if let Some(session) = self.viewer_session.clone() {
                    self.start_remote_fetch(session, path, FetchPurpose::ViewerEdit);
                }
            }
            Action::Edit => {
                let path = v.path.clone();
                self.queue_edit(&path);
            }
            Action::Help => self.open_viewer_help(),
            _ if v.apply(action) => self.close_viewer(),
            _ => {}
        }
    }
}
