//! Drawing the whole screen.

use super::*;
use crate::config::ImagePreview;
use crate::host_name::Top;
use ratatui::style::Color;

impl App {
    pub fn draw(&mut self, frame: &mut Frame) {
        // (what another picture on this thread noted is not of this one)
        crate::spots::take();
        crate::picture_layer::begin(self.cell);
        self.draw_all(frame);
        self.top_load.end_picture();
        for load in &mut self.server_loads {
            load.end_picture();
        }
        let now = (self.mono)();
        self.mouse.spots = crate::spots::take().following(&self.mouse.spots, now);
        self.draw_chosen(frame);
        // (half blocks only: nothing is laid over them)
        self.picture_shown = crate::picture_layer::finish(frame.buffer_mut())
            .filter(|_| self.settings.image_preview == ImagePreview::On);
        self.mouse.moved = false;
        // The theme is mapped already; what a preview command or a program in
        // the panel's shell prints is not (HDIR-538). Last of all: what is
        // above compares the colours of cells with those they were drawn in.
        if !self.truecolor {
            crate::theme::cells_to_256(frame.buffer_mut());
        }
    }

    fn draw_all(&mut self, frame: &mut Frame) {
        self.settle_splash();
        self.term_width = frame.area().width;
        self.term_height = frame.area().height;
        self.sync_preview_full();
        if self.box_is_open() {
            return self.draw_box(frame);
        }
        // (it puts the cursor back on its entry)
        self.renew_context_menu();
        let now_secs = crate::clock::unix_secs((self.clock)());
        self.drawn_minute = Some(now_secs.div_euclid(60));
        let rows = panel_rows(self.mode, frame.area().height);
        self.page_height = rows.max(1);
        for p in &mut self.panels {
            p.ensure_visible(rows);
        }
        for v in self.trash_views.iter_mut().flatten() {
            v.ensure_visible(rows);
        }
        let bar_ctx = if self.trash_views[self.active].is_some() {
            Context::Trash
        } else {
            Context::Panel
        };
        let (fkeys, bar_actions) = self.hint_fkeys().unwrap_or_else(|| {
            (
                ui::fkey_bar(&self.settings.keymap, bar_ctx),
                ui::bar_actions(bar_ctx),
            )
        });
        let fkeys_off: Vec<bool> = bar_actions
            .into_iter()
            .map(|a| a.is_some_and(|a| self.why_not(bar_ctx, a).is_some()))
            .collect();
        let quick = self.quick_live();
        let trash_note = Preview::Info(
            crate::i18n::t(
                "휴지통에서는 미리보기가 없음",
                "No preview in the trash view",
            )
            .into(),
        );
        let in_trash = self.trash_views[self.active].is_some();
        let full_preview = self.preview_full_shown();
        // Quick View says so; Dev keeps what it had instead of flickering.
        let loading = (quick || full_preview && self.mode == Mode::Classic)
            && self.active_panel().loading_visible();
        let place = self.place_in_list().filter(|_| full_preview);
        let preview_view = self.preview_enabled().then(|| {
            // Nothing to name while the answer is a note or "loading".
            let now = in_trash || loading;
            let title = self
                .preview
                .wanted
                .as_ref()
                .filter(|_| !now)
                .and_then(|t| t.path.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let title = match &place {
                Some(place) if !title.is_empty() => format!("{title} {place}"),
                _ => title,
            };
            let body = if in_trash {
                PreviewBody::Ready(&trash_note)
            } else if loading {
                PreviewBody::Loading
            } else {
                match (&self.preview.wanted, self.preview.shown_for_wanted()) {
                    (None, _) => PreviewBody::Idle,
                    (Some(_), Some(p)) => PreviewBody::Ready(p),
                    (Some(_), None) => PreviewBody::Loading,
                }
            };
            PreviewView {
                title,
                body,
                truecolor: self.truecolor,
            }
        });
        let notice = self.ask_notice();
        let spared = self.esc_hint();
        let status_text = self.status_with_notice(spared.as_deref().or(self.status.as_deref()));
        let status_view = status_text.clone().or_else(|| self.leader_status_hint());
        let held_in_diff = (self.compare.is_some() && self.git.is_some())
            .then(|| self.status_with_notice(None))
            .flatten();
        let jump_preview = if self.jump.is_some() && quick {
            preview_view.clone()
        } else {
            None
        };
        let whole_preview = preview_view.clone().filter(|_| full_preview);
        let themes = [self.panel_theme(0), self.panel_theme(1)];
        let third_w = self.third_width_now();
        let third_rows = if third_w > 0 {
            self.third_commands()
        } else {
            Vec::new()
        };
        let update_mark = self.update_mark();
        let favorites = self.favorites.marks();
        let (clear_filter, clear_sort) = self.clear_keys();
        let wiki_marks = self.panel_wiki_marks();
        let third_wiki = (third_w > 0).then(|| self.active_third_wiki()).flatten();
        let view = View {
            panels: [&self.panels[0], &self.panels[1]],
            active: self.active,
            status: status_view.as_deref(),
            shell: &self.shell,
            assoc: &self.settings.assoc,
            os: std::env::consts::OS,
            mode: self.mode,
            preview: preview_view,
            quick,
            rule: Rule {
                threshold: self.settings.ui.single_panel_width,
                user: self.panel_count,
            },
            trash: [self.trash_views[0].as_ref(), self.trash_views[1].as_ref()],
            // (only a theme the user explicitly chose for the server colours
            // the chrome; server_home and OS defaults are for the panel only)
            theme: match self.chosen_theme(self.active) {
                Some(_) => &themes[self.active],
                None => &self.theme,
            },
            panel_themes: [&themes[0], &themes[1]],
            fkeys: &fkeys,
            fkeys_off: &fkeys_off,
            cmdline: self
                .cmdline
                .as_ref()
                .map(|c| (c.value.as_str(), c.cursor, None))
                .or_else(|| {
                    self.filter_input.as_ref().map(|f| {
                        (
                            f.value.as_str(),
                            f.cursor,
                            Some(crate::i18n::t("필터", "Filter")),
                        )
                    })
                }),
            now: crate::clock::local(now_secs),
            update: update_mark.as_deref(),
            icons: self.icons_on,
            columns: [
                self.settings.columns.get(self.panels[0].col_set),
                self.settings.columns.get(self.panels[1].col_set),
            ],
            favorites: Some(&favorites),
            clear: ui::ClearKeys {
                filter: clear_filter.as_deref(),
                sort: clear_sort.as_deref(),
            },
            third: (third_w > 0).then_some(ui::ThirdView {
                width: third_w,
                commands_only: quick || self.third_remote(),
                commands: &third_rows,
                wiki: third_wiki.as_ref().map(|w| ui::ThirdWiki {
                    title: &w.title,
                    kind: w.kind,
                    doc: &w.doc,
                    partial_note: w.partial_note.as_deref(),
                }),
            }),
        };
        let feed = self.search_feed_keys();
        let leader_key = self.leader_hint_key(Context::Search);
        let follow_full = self.follow_full();
        let follow_rect =
            (self.follow.is_some() && !follow_full && !(self.no_side() && self.follow_makes_way()))
                .then(|| ui::follow_area(self.mode, frame.area(), self.active));
        // the box and the leading space are not for the hint
        let follow_width = follow_rect.unwrap_or(frame.area()).width.saturating_sub(3);
        let follow_hint = if self.follow_takes_keys() {
            follow_view::hint(&self.settings.keymap, follow_width.into(), false)
        } else {
            let to = crate::i18n::t("로그로", "to the log");
            self.side_hint(Context::Follow, to, follow_width.into())
        };
        // a job's question is not seen under a full screen pane otherwise
        let follow_hint = match (&notice, follow_full) {
            (Some(n), true) => format!("{n} · {follow_hint}"),
            _ => follow_hint,
        };
        let window = self.tool_window();
        let window_full = self.tool_full();
        let viewer_hint = crate::tr!(
            "{} · /: 검색 · n: 다음",
            "{} · /: search · n: next",
            self.close_hint()
        );
        // (there is no status line under it)
        let viewer_hint = match notice.as_ref().or(self.status.as_ref()) {
            Some(n) => format!("{n} · {viewer_hint}"),
            None => viewer_hint,
        };
        if let Some(tree) = self.tree.as_mut() {
            let walking = self.tree_walk.as_ref().map(|w| w.folders);
            let server = tree.is_on_server();
            let mode = match (tree.search_active(), walking) {
                (true, _) if server => crate::tree::HintMode::ServerSearch(tree.search_fuzzy()),
                (false, None) if server => crate::tree::HintMode::Server,
                (true, _) if tree.search_fuzzy() => {
                    crate::tree::HintMode::Fuzzy(tree.search_scope())
                }
                (true, _) => crate::tree::HintMode::Search(tree.search_scope()),
                (false, Some(n)) => crate::tree::HintMode::Walking(n),
                (false, None) => match tree.part() {
                    crate::tree::Part::Tree if tree.has_places() => crate::tree::HintMode::Lists,
                    crate::tree::Part::Tree => crate::tree::HintMode::Idle,
                    _ => crate::tree::HintMode::Place,
                },
            };
            let hint = crate::tree::hint(&self.settings.keymap, mode, frame.area().width);
            let mut footer = crate::tree::Footer {
                note: notice.clone().or_else(|| self.tree_note.clone()),
                search: None,
            };
            if tree.search_active() {
                let scope = tree.search_scope();
                let (pos, total) = tree.search_status();
                let find = crate::tree::FindProgress {
                    searching: self.find_due.is_some()
                        || self.tree_find.as_ref().is_some_and(|f| !f.done),
                    scanned: self.tree_find.as_ref().map_or(0, |f| f.scanned),
                    skipped: self.tree_find.as_ref().map_or(0, |f| f.errors),
                    failed: self.tree_find.as_ref().is_some_and(|f| f.failed),
                };
                // a fuzzy query of only `!` words looks for nothing yet
                let idle = tree.search_fuzzy() && !tree.search_effective();
                let mut count = crate::tree::search_count_mode(
                    scope,
                    tree.search_fuzzy(),
                    tree.search_query().is_empty() || idle,
                    pos,
                    total,
                    find,
                );
                if let Some(n) = walking {
                    let progress = crate::tr!("펼치는 중 {n}개", "expanding {n}");
                    count = format!("{count} · {progress}");
                }
                let queried = !tree.search_query().is_empty();
                let over = self.tree_find.as_ref().map_or(0, |f| f.matched);
                if idle && queried {
                    footer.note = Some(crate::tree::fuzzy_blank_note());
                } else if tree.search_fuzzy()
                    && scope == crate::tree::Scope::All
                    && over > self.tree_find_cap
                {
                    // the best ones are kept: not "the first"
                    footer.note = Some(crate::tree::fuzzy_cap_note(self.tree_find_cap, over));
                } else if self.tree_find.as_ref().is_some_and(|f| f.capped) {
                    let cap = self.tree_find_cap;
                    footer.note = Some(crate::tr!(
                        "앞의 {cap}개만 보여 줌 (한도)",
                        "Showing the first {cap} matches (limit)"
                    ));
                } else if find.failed {
                    footer.note = Some(
                        crate::i18n::t(
                            "검색이 도중에 멈춤 (결과가 모자랄 수 있음)",
                            "The search ended unexpectedly (results may be missing)",
                        )
                        .to_string(),
                    );
                } else if scope == crate::tree::Scope::Opened && queried && total == 0 {
                    footer.note = Some(crate::tree::no_match_note(&self.settings.keymap, server));
                } else if scope == crate::tree::Scope::All
                    && queried
                    && total == 0
                    && !find.searching
                    && self.tree_find.is_some()
                {
                    footer.note =
                        Some(crate::i18n::t("일치하는 폴더 없음", "No folder matches").to_string());
                }
                footer.search = Some(crate::tree::SearchLine {
                    query: tree.search_query().to_string(),
                    caret: tree.search_caret(),
                    count,
                    searching: find.searching,
                });
            }
            // (folders of this computer: not those of a server)
            tree.favorites = match server {
                true => Default::default(),
                false => favorites.clone(),
            };
            crate::tree::render(frame, tree, &self.theme, &hint, self.icons_on, &footer);
        } else if let Some(scr) = self.screen.as_mut().filter(|s| !s.is_modal()) {
            screen::render(frame, scr, &self.theme);
        } else if let Some(v) = self.viewer.as_mut() {
            let hint = &viewer_hint;
            v.log_colours = self.settings.log_colors;
            v.truecolor = self.truecolor;
            v.icons = self.icons_on;
            viewer::render(frame, v, &self.theme, hint);
        } else if let Some(sv) = self.search.as_mut() {
            let menu = leader_key
                .map(|c| crate::tr!("{c} 메뉴 · ", "{c} menu · "))
                .unwrap_or_default();
            let alt = crate::keymap::alt_name();
            let hint = crate::tr!(
                "Enter 보기/이동 · {feed} 패널로 · {menu}F4 편집 · Esc 닫기 · {alt}+O 폴더 · {alt}+Q 미리보기 · {alt}+R 정규식 · {alt}+C 대소문자",
                "Enter view/go · {feed} to panel · {menu}F4 edit · Esc close · {alt}+O folder · {alt}+Q preview · {alt}+R regex · {alt}+C case"
            );
            // a message set here (an editor that cannot start) shows too
            let hint = match status_text.as_ref() {
                Some(msg) => format!("{} · {hint}", crate::search_view::clean(msg)),
                None => hint.to_string(),
            };
            crate::search_view::render(frame, sv, &self.theme, &hint);
        } else if let Some(jv) = self.jump.as_mut() {
            let hint = crate::jump_view::hint_line(
                self.status.as_deref(),
                notice.as_deref(),
                frame.area().width.into(),
            );
            crate::jump_view::render(frame, jv, &self.theme, &hint, jump_preview);
        } else if let Some(ev) = self.env_compare.as_mut() {
            let said = status_text.as_deref();
            crate::env_compare_view::render(frame, ev, &self.theme, said);
        } else if let Some(cv) = self.compare.as_mut() {
            // over the Git window it is a view inside it
            let hint = if self.git.is_some() {
                crate::i18n::t(
                    "↑↓ 스크롤 · n/p 다음·이전 차이 · e 같은 줄 숨김 · Esc 위로",
                    "↑↓ scroll · n/p next·prev diff · e hide equal · Esc up",
                )
            } else {
                crate::i18n::t(
                    "↑↓ 스크롤 · n/p 다음·이전 차이 · e 같은 줄 숨김 · Esc 닫기",
                    "↑↓ scroll · n/p next·prev diff · e hide equal · Esc close",
                )
            };
            // the way to the jobs, half gone: what it waits for; else what
            // waits for the user, as the window itself would say
            let waits = self.tool_lead.and(self.status.as_deref());
            let waits = waits.or(held_in_diff.as_deref());
            crate::compare_view::render(frame, cv, &self.theme, waits.unwrap_or(hint));
        } else if let Some(dv) = self.dircmp.as_mut() {
            let hint = crate::i18n::t(
                "F5/Enter 복사(삭제 안 함) · Esc 닫기 · ←→ 방향 · Space 건너뜀 · = 지움",
                "F5/Enter copy (no deletes) · Esc close · ←→ way · Space skip · = clear",
            );
            // a message set here (a direction that cannot be) shows too
            let hint = match status_text.as_ref() {
                Some(msg) => format!("{} · {hint}", crate::search_view::clean(msg)),
                None => hint.to_string(),
            };
            crate::dircmp_view::render(frame, dv, &self.theme, &hint);
        } else if self.cleanup.is_some() {
            self.draw_cleanup(frame, status_text.as_deref());
        } else if let Some(form) = self.rename.as_mut() {
            crate::rename_view::render(frame, form, &self.theme);
        } else if full_preview {
            // (a message, not the panel's counts)
            let said = status_text
                .clone()
                .unwrap_or_else(|| self.preview_full_hint());
            let area = frame.area();
            crate::spots::note_modal();
            // (the wheel moves the cursor)
            crate::spots::note(area, crate::spots::Spot::Turns);
            let pv = whole_preview.as_ref();
            ui::draw_full_preview(frame, area, pv, &self.theme, &said);
        } else if follow_full && self.follow.is_some() {
            let ft = self.follow_theme();
            if let Some(pane) = self.follow.as_mut() {
                pane.colours = self.settings.log_colors;
                follow_view::render(frame, frame.area(), pane, &ft, &follow_hint);
            }
        } else if let Some(kind) = window.filter(|_| window_full) {
            self.draw_tool_window(frame, kind, &notice);
        } else if self.shell_full() {
            let said = notice.clone().or_else(|| self.status.clone());
            self.draw_shell(frame, frame.area(), said.as_deref());
            if let Some(kind) = window {
                self.draw_tool_window(frame, kind, &notice);
            }
        } else {
            let set = &self.settings.ui;
            let own = |c: Option<Color>| match self.truecolor {
                true => c,
                false => c.map(crate::theme::to_256),
            };
            // The computer of the active panel, and the load of the same one.
            let server = (self.panels[self.active].location.session())
                .filter(|_| self.trash_views[self.active].is_none());
            // (names are shown at all: `enable_host_info`)
            let there = (server.filter(|_| self.host.is_some()))
                .and_then(|s| crate::host_name::Host::of_server(s));
            let load = (self.top_load.runs()).then_some((&self.top_load, set.show_load));
            let theirs = (self.named_server())
                .and_then(|s| self.server_loads.iter().find(|load| load.is_of(s)))
                .and_then(|load| load.cell(set.show_load));
            let (host, load, colors) = match server {
                Some(s) => (
                    there.as_ref(),
                    theirs,
                    set.host_remote.of(s.os_theme_key()).unzip(),
                ),
                None => (self.host.as_ref(), load, (None, None)),
            };
            let top = Top {
                host: host.filter(|_| set.show_host),
                load,
                colors: (own(colors.0.or(set.host_fg)), own(colors.1.or(set.host_bg))),
            };
            ui::draw_hosted_with_wiki(frame, &view, &top, &self.owners, wiki_marks);
            if let Some(rect) = follow_rect
                && self.follow.is_some()
            {
                let ft = self.follow_theme();
                if let Some(pane) = self.follow.as_mut() {
                    pane.colours = self.settings.log_colors;
                    ui::cover_side(self.mode, frame.area(), self.active);
                    follow_view::render(frame, rect, pane, &ft, &follow_hint);
                    let name = pane.path.file_name().map_or_else(String::new, |n| {
                        crate::compare_view::sanitize(&n.to_string_lossy())
                    });
                    ui::draw_follow_path(frame, self.mode, self.active, &name, &ft);
                }
            }
            if self.shell_shown() && !self.no_side() {
                let st = self.shell_theme();
                ui::cover_side(self.mode, frame.area(), self.active);
                self.draw_shell(frame, frame.area(), None);
                let label = crate::i18n::t("셸", "Shell");
                let name = self.shell_name();
                ui::draw_side_path(frame, self.mode, self.active, label, &name, &st);
            }
            // beside the active panel, or over the one that is shown
            if let Some(kind) = window.filter(|_| !window_full).or(self.tool_beside()) {
                self.draw_tool_window(frame, kind, &notice);
            }
        }
        // (what is drawn over it later may have a field of its own)
        let typed = self.takes_text();
        ui::show_caret(frame, typed);
        self.renew_main_menu();
        let area = self.menu_area(frame.area());
        if let Some(open) = &self.menu {
            menu::render(frame, area, &open.menu, &self.theme);
        }
        if let Some(scr) = self.screen.as_mut().filter(|s| s.is_modal()) {
            screen::render_modal(frame, scr, &self.theme);
        }
        if let Some(dv) = self.dir_jump.as_mut() {
            let hint = crate::dirjump_view::hint_line(
                dv.on_list,
                self.status.as_deref(),
                notice.as_deref(),
                crate::dirjump_view::popup_width(frame.area().width),
            );
            crate::dirjump_view::render(frame, dv, &self.theme, &hint);
        }
        if self.job_list.is_some() {
            let cur = self.list_row();
            // what the popup has room for was seen
            let room = usize::from(frame.area().height.saturating_sub(4)).max(cur + 1);
            let beside = self.beside();
            // what runs beside the queue is drawn above the finished jobs
            self.queue.mark_seen(room.saturating_sub(beside.len()));
            menu::render(
                frame,
                frame.area(),
                &tasks::list_menu(&self.queue, &beside, cur),
                &self.theme,
            );
        }
        if let Some(form) = &self.server_ui.form {
            crate::server_form::render(frame, form, &self.theme);
        }
        if let (Some(form), Some(pane)) = (&self.cron_form, &self.cron) {
            crate::cron_view::render_form(frame, form, pane, &self.theme);
        }
        if let Some(form) = &self.env_form {
            crate::env_view::render_form(frame, form, &self.theme);
        }
        if let Some(open) = self.git_write.form.as_mut() {
            crate::git_forms::render(frame, &mut open.form, &self.theme);
        }
        if let Some(open) = self.plugin_acts.form.as_mut() {
            crate::plugin_form::render(frame, &mut open.form, &self.theme);
        }
        let alias_menu = self.leader_hint_key(Context::Aliases);
        if let Some(v) = self.alias_view.as_mut() {
            let mut keys = crate::alias_view::Keys::of(&self.settings.keymap);
            keys.menu = alias_menu.map(String::from).unwrap_or_default();
            crate::alias_view::render(frame, v, &self.aliases, &self.theme, &keys);
        }
        if let Some(p) = self.props.open.as_mut() {
            crate::props_view::render(frame, p, &self.theme);
        }
        let off: Vec<(Action, String)> = (self.palette.iter())
            .flat_map(|p| p.actions())
            .filter_map(|a| Some((a, self.why_not(Context::Panel, a)?)))
            .collect();
        if let Some(p) = self.palette.as_mut() {
            p.off = off;
            let keys = crate::i18n::t("Enter 실행 · Esc 닫기", "Enter run · Esc close");
            // the popup is at most 76 wide
            let width = usize::from(frame.area().width.min(76));
            // (what does nothing here says why in the keys' place)
            let why = p.current().and_then(|e| p.why_off(e.action));
            let why = why.map(|w| ui::fit_width(w, width.saturating_sub(4)));
            let keys = why.as_deref().map_or(keys, str::trim_end);
            let hint = crate::jump_view::hint_line_with(
                keys,
                keys,
                self.status.as_deref(),
                notice.as_deref(),
                width,
            );
            crate::palette::render(frame, p, &self.theme, &hint);
        }
        self.draw_completion(frame);
        self.draw_job_window(frame);
        ui::show_caret(frame, typed);
        if let Some((dlg, _)) = &self.dialog {
            dialog::render_themed(frame, frame.area(), dlg, &self.theme);
            ui::show_caret(frame, typed);
        }
        self.draw_fail_box(frame);
        self.draw_hints(frame);
        self.draw_leader(frame);
        self.draw_hangul_notice(frame);
        ui::show_caret(frame, false);
        if let Some(state) = self.splash.as_mut() {
            state.stamp((self.clock)());
            let palette = crate::splash::Palette::dos(self.truecolor);
            let area = frame.area();
            let (lang, version, url) = (crate::i18n::lang(), crate::VERSION, crate::splash::URL);
            // too small to show: nothing to see, so nothing to close either
            if !crate::splash::render(frame, area, lang, version, url, &palette) {
                self.splash = None;
            }
        }
    }
}
