//! HDIR-15: the preview.

use super::*;
use crate::config::ImagePreview;

/// The preview hook for a target: plain local files only (a remote or
/// archive entry gets the built-in preview, and nothing runs for it).
/// Secret `.env` files also skip external hooks while `mask_env` is enabled so
/// hooks cannot leak raw values.
pub(super) fn hook_for<'a>(
    hooks: &'a crate::preview_hook::PreviewHooks,
    target: &PreviewTarget,
    mask_env: bool,
) -> Option<&'a crate::preview_hook::Hook> {
    if target.session.is_some()
        || target.archive.is_some()
        || (mask_env && crate::env_guard::is_secret_env_path(&target.path))
    {
        return None;
    }
    hooks.find(&target.path)
}

/// What the preview shows instead of reading `path`, when reading it would
/// download it (blocking: ask on a worker).
fn away_note(away: &crate::cloud::AwayPath, path: &std::path::Path) -> Option<Preview> {
    away(path).then(|| {
        // (looking at the entry itself could open it)
        let dir = crate::cloud::listed_away(path).map_or_else(|| path.is_dir(), |e| e.dir);
        Preview::Info(crate::cloud::not_downloaded_note(dir))
    })
}

/// One local preview read, on a worker: the hook's output when a rule
/// matches a plain file, else (or when the hook fails) the built-in read;
/// neither for what is not downloaded. The flag says the result is shown but
/// not cached: the hook failed, or the content may arrive without the size
/// or time of the file changing.
pub(super) fn read_local(
    away: &crate::cloud::AwayPath,
    opened: &dyn Fn(&std::fs::Metadata) -> bool,
    runner: &PreviewRunner,
    hook: Option<&crate::preview_hook::Hook>,
    path: &std::path::Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> (Preview, bool) {
    if let Some(note) = away_note(away, path) {
        return (note, true);
    }
    match hook {
        // a folder named like a match is not run through the command
        Some(h) if std::fs::metadata(path).is_ok_and(|m| m.is_file()) => {
            // asked again of the opened file: the command opens it itself,
            // which nothing here can ask about
            let asks = crate::cloud::Asks {
                path: &|_| false,
                opened,
            };
            let now = crate::cloud::open_here(path, &asks);
            if matches!(now, Err(crate::cloud::Refused::NotDownloaded)) {
                return (
                    Preview::Info(crate::cloud::not_downloaded_note(false)),
                    true,
                );
            }
            drop(now);
            let r = crate::preview_hook::preview(h, path, cancel, || runner(path));
            (r.preview, r.failed)
        }
        _ => {
            let p = runner(path);
            // the read itself may find it gone to the cloud
            let keep_out = is_away_note(&p);
            (p, keep_out)
        }
    }
}

impl App {
    /// The finished preview for the entry under the cursor, if any.
    pub fn preview_shown(&self) -> Option<&Preview> {
        self.preview.shown_for_wanted()
    }

    /// The terminal shows pixels this way.
    pub fn show_pixels(&mut self, protocol: Option<crate::picture_term::Protocol>) {
        self.pixels = protocol;
    }

    /// Keep what places a picture below `budget` bytes.
    pub fn limit_pictures(&mut self, budget: usize) {
        self.picture_budget = budget;
    }

    /// The screen is hdir's own window (`hdir-gui`): pictures are kept at
    /// its size, and more of them.
    pub fn show_in_window(&mut self) {
        self.in_window = true;
        self.sync_truecolor();
        self.apply_theme();
        self.preview
            .cache
            .set_max_bytes(preview_sched::WINDOW_CACHE_BYTES);
    }

    /// What a worker is to make of a picture for this screen.
    pub(super) fn picture_wish(&self) -> crate::picture::Wish {
        let real = self.settings.image_preview == ImagePreview::On;
        crate::picture::Wish {
            protocol: self.pixels.filter(|_| real),
            side: if self.in_window {
                crate::picture::WINDOW_THUMB
            } else {
                crate::picture::THUMB
            },
            budget: self.picture_budget,
        }
    }

    /// The size of a cell of the screen, width and height.
    pub fn set_cell_size(&mut self, cell: (u32, u32)) {
        self.cell = cell;
    }

    /// The picture that is whole on the last frame.
    pub fn picture_shown(&self) -> Option<&crate::picture_layer::Shown> {
        self.picture_shown.as_ref()
    }

    /// The flag the running preview worker watches (tests).
    #[cfg(test)]
    pub(super) fn preview_cancel_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.preview.cancel)
    }

    /// A preview is on screen (Dev's area or Quick View's half), so it is
    /// worth computing. Otherwise nothing is read.
    pub(super) fn preview_enabled(&self) -> bool {
        self.preview_full_shown()
            || !self.tool_full()
                && (self.mode == Mode::Dev || self.quick_live() || self.third_preview_wanted())
    }

    /// A preview is wanted and has not arrived yet.
    pub fn preview_pending(&self) -> bool {
        self.preview_enabled() && self.preview.wanted.is_some() && self.preview_shown().is_none()
    }

    /// Path the preview should show: the active panel's cursor entry.
    pub(super) fn preview_target(&self) -> Option<PreviewTarget> {
        if !self.preview_enabled() || self.trash_views[self.active].is_some() {
            return None;
        }
        if self.viewer.is_some() {
            // Keep the answer while the viewer covers the screen: closing it
            // on the same file needs no second read.
            return self.preview.wanted.clone();
        }
        if let Some(jump) = &self.jump
            && self.quick_live()
        {
            // the popup covers the panels: the preview follows its cursor
            return jump.current().map(|hit| PreviewTarget {
                path: jump.path_of(hit),
                session: None,
                archive: None,
                is_symlink: false,
            });
        }
        let panel = self.active_panel();
        if panel.location.is_archive() && self.mode == Mode::Dev {
            return None;
        }
        if panel.loading.is_some() {
            // Navigating: keep what we had instead of flickering.
            return self.preview.wanted.clone();
        }
        let e = panel.current().filter(|e| e.kind != EntryKind::Parent)?;
        let archive = match panel.location.archive() {
            Some(sess) => Some(ArchiveItem {
                sess: Arc::clone(sess),
                inner: crate::archive::inner_of(&panel.cwd, &sess.path)?,
                name: e.name.clone(),
                file: e.kind == EntryKind::File,
            }),
            None => None,
        };
        Some(PreviewTarget {
            path: panel.entry_path(e),
            session: panel.location.session().cloned(),
            archive,
            is_symlink: matches!(e.kind, EntryKind::Symlink { .. }),
        })
    }

    /// Drop in-flight results and recompute for the current target (the old
    /// result stays on screen until the new one lands).
    pub(super) fn preview_refresh(&mut self) {
        self.preview.latest_id += 1;
        self.preview.cancel_in_flight();
        self.drop_read_ahead(self.preview.wanted.clone().as_ref());
        // what was dropped is read ahead again
        self.preview.preloader.reset();
        self.preview.requested = false;
        self.preview.wanted_at = Instant::now();
    }

    /// The read-ahead goes on only when it reads the file of `target`.
    fn drop_read_ahead(&mut self, target: Option<&PreviewTarget>) {
        let key = target.and_then(|t| self.preview_key(t));
        self.preview.drop_read_ahead(key.as_ref());
    }

    /// Track the cursor, dispatch a debounced worker for the latest position
    /// and apply fresh results; returns true when a result changed the screen.
    pub(super) fn tick_preview(&mut self) -> bool {
        self.sync_preview_full();
        let target = self.preview_target();
        let visible = target.is_some();
        if target != self.preview.wanted {
            self.drop_read_ahead(target.as_ref());
        }
        let st = &mut self.preview;
        if target != st.wanted {
            st.wanted = target;
            st.wanted_at = Instant::now();
            st.requested = false;
            st.wanted_worker = None;
            st.latest_id += 1; // anything in flight is now stale
            st.cancel_in_flight();
            st.preloader.reset();
            if st.wanted.is_none() {
                st.shown = None;
            }
        }
        let mut changed = false;
        let mut ahead_came = false;
        while let Ok((id, path, result, key, read)) = st.rx.try_recv() {
            let reader = match read {
                PreviewRead::Ahead(r) => {
                    st.preloader.finish(r);
                    ahead_came = true;
                    None
                }
                PreviewRead::Shown(w) => {
                    st.workers.finish(w);
                    Some(w)
                }
            };
            let current = reader.filter(|_| id == st.latest_id);
            if current.is_some_and(|w| w <= st.answered) {
                continue; // a read that was given up, and a newer one has answered
            }
            if let Some(k) = key {
                if matches!(result, Preview::Error(_)) {
                    if current.is_some() {
                        st.cache.remove(&k); // an older answer: no longer so
                    }
                } else if k.mask_env() == self.settings.mask_env
                    && (current.is_some() || !st.cache.contains(&k))
                {
                    // (a read for an earlier position may be the older one;
                    // never cache a late read from before a mask_env change)
                    st.cache.put(k, result.clone());
                }
            }
            if let Some(w) = current {
                // (also when the read had been given up: here is its answer.
                // The read that took its place is not waited for, unless
                // the answer is an error: that one may do better)
                if st.wanted.as_ref() == Some(&path) {
                    st.requested = true;
                    st.answered = w;
                    if st.wanted_worker == Some(w) || !matches!(result, Preview::Error(_)) {
                        st.wanted_worker = None;
                    }
                }
                st.shown = Some((path, result));
                changed = true;
            }
        }
        if ahead_came
            && self.preview.wanted_worker.is_some()
            && self.preview.shown_for_wanted().is_none()
            && let Some(target) = &self.preview.wanted
            && let Some(key) = self.preview_key(target)
            && self.preview.cache.contains(&key)
        {
            // the cursor went to the file that was being read ahead: that
            // answer is shown (from the cache, below), and the read that began
            // for the same file meanwhile is not looked at any more
            let st = &mut self.preview;
            st.answered = st.wanted_worker.take().unwrap_or(st.answered);
            st.cancel_in_flight();
            st.requested = false;
        }
        let now = self.preview.now();
        let gave_up = self.preview.workers.expire(now);
        if let Some(w) = self.preview.wanted_worker
            && gave_up.contains(&w)
        {
            // the read for this position is stuck: ask again on a free slot
            self.preview.wanted_worker = None;
            self.preview.requested = false;
        }
        if let Some(target) = self.preview.wanted.clone()
            && self.viewer.is_none()
            && !self.preview.requested
        {
            let key = self.preview_key(&target);
            let mask_env = self.settings.mask_env;
            let pictures = self.settings.image_preview;
            let wish = self.picture_wish();
            let hook = hook_for(&self.settings.preview, &target, mask_env).cloned();
            let st = &mut self.preview;
            // remote and archive reads carry their own timeouts; a hook has
            // its own, and the worker is not given up before it ends
            let limit = if target.session.is_some() || target.archive.is_some() {
                preview_sched::REMOTE_STUCK_AFTER
            } else if let Some(h) = &hook {
                st.stuck_after.max(h.timeout() + Duration::from_secs(1))
            } else {
                st.stuck_after
            };
            if let Some(hit) = key.as_ref().and_then(|k| st.cache.get(k)) {
                st.shown = Some((target, hit));
                st.requested = true;
                changed = true;
            } else if key.as_ref().is_some_and(|k| st.preloader.reading(k, now)) {
                // the read-ahead has this file in hand: its answer is waited
                // for, rather than reading (and decoding) it twice
            } else if st.wanted_at.elapsed() >= self.preview_debounce
                && let Some(w) = st.workers.try_start(now, limit)
            {
                st.requested = true;
                st.wanted_worker = Some(w);
                let (id, tx) = (st.latest_id, st.tx.clone());
                let runner = Arc::clone(&self.preview_runner);
                let away = Arc::clone(&self.away);
                let cancel = Arc::clone(&st.cancel);
                std::thread::spawn(move || {
                    let uncached = std::cell::Cell::new(false);
                    let result = preview_sched::guarded(|| {
                        let is_secret = mask_env
                            && match (&target.archive, &target.session) {
                                (Some(_), _) => crate::env_guard::is_secret_env_path(&target.path),
                                (None, Some(sess)) => remote_ops::is_secret_env_remote(
                                    sess,
                                    &target.path,
                                    target.is_symlink,
                                ),
                                (None, None) => {
                                    crate::env_guard::is_secret_env_resolved(&target.path)
                                }
                            };
                        let effective_hook = (!is_secret).then_some(hook.as_ref()).flatten();
                        let raw = match (&target.archive, &target.session) {
                            (Some(a), _) if !a.file => Preview::Info(
                                crate::i18n::t("압축 파일 안의 폴더", "Folder in an archive")
                                    .into(),
                            ),
                            (Some(a), _) => away_note(&away, &a.sess.path).unwrap_or_else(|| {
                                // 4 bytes past the shown part: a split 4-byte char still leaves the cut visible
                                let max = preview::Limits::PREVIEW.max_bytes as u64 + 4;
                                archive_entry_preview(
                                    &a.sess, &a.inner, &a.name, &runner, max, &cancel,
                                )
                            }),
                            (None, Some(sess)) => {
                                remote_ops::preview(sess, &target.path, preview::Limits::PREVIEW)
                            }
                            (None, None) => {
                                // a secret file is not even decoded
                                let read = || {
                                    read_local(
                                        &away,
                                        &crate::cloud::is_not_downloaded,
                                        &runner,
                                        effective_hook,
                                        &target.path,
                                        &cancel,
                                    )
                                };
                                let asked = pictures != ImagePreview::Off && !is_secret;
                                let (p, keep_out) = crate::picture::sending(wish, || {
                                    crate::picture::asked_if(asked, &cancel, read)
                                });
                                uncached.set(keep_out);
                                p
                            }
                        };
                        preview::mask_env_preview_if(is_secret, raw)
                    });
                    // a failed hook is not cached: it may work next time
                    let key = key.filter(|_| !uncached.get());
                    let _ = tx.send((id, target, result, key, PreviewRead::Shown(w)));
                });
            } else if st.workers.locked() && st.shown_for_wanted().is_none() {
                // say why nothing comes, instead of "reading" forever
                st.shown = Some((
                    target,
                    Preview::Info(
                        crate::i18n::t(
                            "이전 미리보기 읽기가 끝나지 않아 기다리는 중 (느린 디스크·마운트)",
                            "Waiting: earlier preview reads have not ended (slow disk or mount)",
                        )
                        .into(),
                    ),
                ));
                changed = true;
            }
        }
        if visible
            && self.viewer.is_none()
            && self.preview.shown_for_wanted().is_some()
            && self.preview.wanted_at.elapsed() >= self.preview.ahead_delay
        {
            self.start_read_ahead();
        }
        changed
    }

    /// The cursor entry's cache key when it is a plain local file.
    fn preview_key(&self, target: &PreviewTarget) -> Option<CacheKey> {
        let panel = self.active_panel();
        if panel.loading.is_some() {
            return None;
        }
        let c = Self::local_file_candidate(panel, panel.current()?)?;
        let rule = hook_for(&self.settings.preview, target, self.settings.mask_env).map(|h| h.id());
        (c.path == target.path).then(|| {
            c.key
                .with_rule(rule)
                .with_mask_env(self.settings.mask_env)
                .with_pictures(self.settings.image_preview)
        })
    }

    /// A local, plain-file entry as something to read and cache.
    fn local_file_candidate(panel: &Panel, e: &crate::panel::Entry) -> Option<Candidate> {
        if e.kind != EntryKind::File
            || panel.location.session().is_some()
            || panel.location.is_archive()
        {
            return None;
        }
        // the same path preview_target reads, so cache keys match it
        let path = panel.entry_path(e);
        let key = CacheKey::new(path.clone(), e.size, e.modified)?;
        Some(Candidate { path, key })
    }

    /// The idle screen reads the file below the cursor, then the one above.
    fn start_read_ahead(&mut self) {
        let panel = self.active_panel();
        if panel.loading.is_some()
            || self.trash_views[self.active].is_some()
            // the cursor of the popup moves, not the one of the panel behind it
            || self.jump.is_some()
            // (asked on every tick: before anything is gathered)
            || self.preview.preloader.busy(self.preview.now())
        {
            return;
        }
        let at = panel.cursor;
        let mask_env = self.settings.mask_env;
        let pictures = self.settings.image_preview;
        let wish = self.picture_wish();
        let cands: Vec<Candidate> = [at.checked_add(1), at.checked_sub(1)]
            .into_iter()
            .flatten()
            .filter_map(|i| panel.entries.get(i))
            .filter_map(|e| Self::local_file_candidate(panel, e))
            .map(|mut c| {
                c.key = c.key.with_mask_env(mask_env).with_pictures(pictures);
                c
            })
            // a hook runs only for the shown file, never ahead of the cursor
            .filter(|c| self.settings.preview.find(&c.path).is_none())
            .collect();
        let st = &mut self.preview;
        let now = st.now();
        let Some((r, c)) = st.preloader.next(&cands, &st.cache, now, st.stuck_after) else {
            return;
        };
        let (id, tx) = (st.latest_id, st.tx.clone());
        // (one given up on may still be in the line)
        st.ahead_cancel
            .store(true, std::sync::atomic::Ordering::SeqCst);
        st.ahead_cancel = Arc::default();
        let cancel = Arc::clone(&st.ahead_cancel);
        let runner = Arc::clone(&self.preview_runner);
        let away = Arc::clone(&self.away);
        std::thread::spawn(move || {
            let mut key = Some(c.key);
            let result = preview_sched::guarded(|| {
                let is_secret = mask_env && crate::env_guard::is_secret_env_resolved(&c.path);
                let p = away_note(&away, &c.path).unwrap_or_else(|| {
                    let asked = pictures != ImagePreview::Off && !is_secret;
                    crate::picture::sending(wish, || {
                        crate::picture::asked_if(asked, &cancel, || runner(&c.path))
                    })
                });
                if is_away_note(&p) {
                    key = None;
                }
                preview::mask_env_preview_if(is_secret, p)
            });
            let target = PreviewTarget {
                path: c.path,
                session: None,
                archive: None,
                is_symlink: false,
            };
            let _ = tx.send((id, target, result, key, PreviewRead::Ahead(r)));
        });
    }
}
