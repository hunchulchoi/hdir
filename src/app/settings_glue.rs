//! Settings: reading them again, themes, icons, and the pages that show them (help, keys, warnings).

use super::*;

/// Whether icons are on for `mode`: a front end's own answer for `auto`,
/// otherwise the terminal check.
fn resolve_icons_with(
    resolve: fn(crate::icons::IconMode) -> bool,
    auto: Option<bool>,
    mode: crate::icons::IconMode,
) -> bool {
    match (mode, auto) {
        (crate::icons::IconMode::Auto, Some(on)) => on,
        _ => resolve(mode),
    }
}

impl App {
    /// Use the OS file watcher for `auto_refresh` (the real program; `new`
    /// leaves it off so tests never start one).
    pub fn enable_auto_refresh(&mut self) {
        self.watch = crate::watch::WatchState::real();
    }

    /// Tell the loader whether any column set shows owners. Returns true when
    /// it was just switched on (listings already shown have no owner names).
    pub(super) fn apply_owner_lookup(&mut self) -> bool {
        let want = self.settings.columns.uses(crate::classic::Column::Owner);
        let was = self.loader.wants_owner();
        self.loader.set_want_owner(want);
        want && !was
    }

    /// Re-read config, themes, keymap and assoc on the background runner; the
    /// result is applied from [`App::tick`].
    pub fn reload_config(&mut self) {
        if self.task.is_some() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        if self.settings_unread(crate::i18n::t("다시 읽을 수 없음", "cannot be read again"))
        {
            return;
        }
        let dir = self.config_dir.clone();
        let (resolve_icons, auto) = (self.icons_resolve, self.icons_auto);
        self.task = Some(BgTask::spawn(BgKind::ConfigReload, move || {
            match config::reload_settings(dir.as_deref()) {
                Ok(settings) => {
                    // `auto` reads a file, so it is decided here, off the UI thread
                    let icons_on = resolve_icons_with(resolve_icons, auto, settings.icons);
                    BgResult::Settings(Box::new(settings), icons_on)
                }
                Err(why) => {
                    let offline = dir.as_deref().and_then(config::offline_in_broken);
                    BgResult::SettingsKept(why, offline == Some(true))
                }
            }
        }));
        self.status = Some(crate::i18n::t("설정 읽는 중…", "Reloading config…").into());
    }

    /// `offline_mode` as it is now has been read: what it forbids and is
    /// under way or asked about ends, and says so.
    pub(super) fn settle_offline(&mut self) {
        let offline = self.settings.offline;
        self.settle_update(offline);
        self.settle_offline_offer(offline);
        self.settle_plugin_repo(offline);
        let blind = self.starts_blind();
        if let Some(pane) = self.monitor.as_mut() {
            pane.set_offline(offline);
            pane.set_blind(blind);
        }
        if let Some(pane) = self.companion.as_mut() {
            pane.set_offline(offline);
        }
        if let Some(pane) = self.packages.as_mut() {
            pane.set_offline(offline);
            self.settle_packages_question();
        }
    }

    /// A reload found a config that can not be read or parsed: nothing
    /// changes but the warnings, which say so once, and the offline mode
    /// where a line of the file turns it on.
    pub(super) fn keep_settings(&mut self, why: config::Unread, offline: bool) {
        self.settings.unread = matches!(why, config::Unread::Io(_));
        self.read_setting_win();
        let note = match why {
            config::Unread::Io(e) => crate::tr!(
                "config: config.toml 읽기 실패, 지금 설정을 그대로 씀: {e}",
                "config: could not read config.toml, keeping the current settings: {e}"
            ),
            config::Unread::Parse(why) => crate::tr!(
                "config: config.toml 해석 실패, 지금 설정을 그대로 씀: {why}",
                "config: config.toml could not be parsed, keeping the current settings: {why}"
            ),
        };
        let settings = &mut self.settings;
        if let Some(old) = settings.kept_note.replace(note.clone()) {
            settings.warnings.retain(|w| *w != old);
        }
        settings.warnings.insert(0, note);
        self.status = config::warning_summary(&settings.warnings);
        if offline {
            self.settings.offline = true;
            // (what it closed says why)
            self.settle_offline();
        }
    }

    pub(super) fn close_hint(&self) -> String {
        let keys: Vec<String> = self
            .settings
            .keymap
            .keys_for(Context::Viewer, Action::Quit)
            .iter()
            .map(ToString::to_string)
            .collect();
        crate::tr!("{}: 닫기", "{}: close", keys.join("/"))
    }

    fn open_screen(&mut self, title: &str, lines: Vec<String>) {
        self.status = None;
        self.invalidate_probe();
        self.screen = Some(TextScreen::new(title, lines, self.close_hint()));
    }

    /// The help box: a searchable modal over the current screen.
    pub(super) fn open_help_box(&mut self, kind: Page) {
        let (title, sets) = self.page_tables(kind);
        self.status = None;
        self.invalidate_probe();
        let mut page = TextScreen::help(title, sets);
        page.page_kind = kind;
        self.screen = Some(page);
    }

    /// All of the help, whichever tab it is under.
    #[cfg(test)]
    pub(super) fn page_tables_for_tests(&self) -> Vec<help_table::Section> {
        let sets = self.help_sets_for_tests().into_iter();
        sets.flat_map(|s| s.sections).collect()
    }

    #[cfg(test)]
    pub(super) fn help_sets_for_tests(&self) -> Vec<screen::Set> {
        self.page_tables(Page::Help).1
    }

    /// The plain keys, and those of the leader key where there is one: the
    /// two tabs of the help box.
    fn help_sets(
        &self,
        mut keys: Vec<help_table::Section>,
        leader: Vec<help_table::Section>,
    ) -> Vec<screen::Set> {
        keys.extend(self.hangul_help());
        let mut sets = vec![(crate::i18n::t("일반 단축키", "Keys").to_string(), keys)];
        let lead = self.settings.leader.keys.first();
        if let Some(lead) = lead.filter(|_| !leader.is_empty()) {
            sets.push((crate::tr!("{lead} 단축키", "{lead} keys"), leader));
        }
        let set = |(name, mut sections): (String, Vec<_>)| {
            screen::explain_dim(&mut sections);
            screen::Set { name, sections }
        };
        sets.into_iter().map(set).collect()
    }

    /// The title and tables of a page of kind `kind`, from the settings in
    /// force.
    fn page_tables(&self, kind: Page) -> (&'static str, Vec<screen::Set>) {
        match kind {
            Page::Text => ("", Vec::new()),
            Page::Help => {
                let off =
                    |ctx, action| ctx == Context::Panel && self.why_not(ctx, action).is_some();
                let keys =
                    screen::help_sections_off(&self.settings.keymap, &self.settings.leader, &off);
                let mut leader = self.leader_help(Context::Panel);
                leader.extend(crate::leader::help_other_sections(
                    &self.settings.leader,
                    &|ctx, cmd| self.why_not_cmd(ctx, cmd).is_some(),
                ));
                (
                    crate::i18n::t("도움말", "Help"),
                    self.help_sets(keys, leader),
                )
            }
            Page::ViewerHelp => {
                let off = |ctx, action| self.why_not(ctx, action).is_some();
                let keys = screen::viewer_help_sections(&self.settings.keymap, &off);
                let sets = self.help_sets(keys, self.leader_help(Context::Viewer));
                (crate::i18n::t("도움말 (뷰어)", "Help (viewer)"), sets)
            }
            Page::KeySettings { file_exists } => {
                let path = self.config_dir.as_deref().map(config::config_file);
                let preset = self.settings.config.keys.preset.as_deref();
                let sections = screen::key_settings_sections(
                    path.as_deref(),
                    file_exists,
                    preset.unwrap_or("mdir"),
                    &self.settings.keymap,
                    &self.settings.leader,
                );
                let name = String::new();
                let set = screen::Set { name, sections };
                (crate::i18n::t("키 설정", "Key settings"), vec![set])
            }
        }
    }

    /// F1: every binding of the current keymap.
    pub fn open_help(&mut self) {
        self.open_help_box(Page::Help);
    }

    /// Config file location plus the current bindings.
    pub fn open_key_settings(&mut self) {
        let path = self.config_dir.as_deref().map(config::config_file);
        // (a folder that does not answer is not asked again on this thread)
        let file_exists =
            !self.config_hangs() && path.as_deref().is_some_and(std::path::Path::is_file);
        let kind = Page::KeySettings { file_exists };
        let (title, sets) = self.page_tables(kind);
        let sections = sets.into_iter().flat_map(|s| s.sections).collect();
        self.status = None;
        self.invalidate_probe();
        let mut page = TextScreen::table(title, sections, self.close_hint());
        page.page_kind = kind;
        self.screen = Some(page);
    }

    /// The keymap changed: what an open window copied from the old one is
    /// made again, without moving the user. (Everything else reads the
    /// settings as it is drawn.)
    pub(super) fn renew_key_texts(&mut self) {
        if let Some(kind) = self.screen.as_ref().map(|s| s.page_kind) {
            let tables = (kind != Page::Text).then(|| self.page_tables(kind));
            let hint = self.close_hint();
            if let Some(page) = self.screen.as_mut() {
                // (the help box has its own line under it)
                if !page.is_modal() {
                    page.footer = hint;
                }
                if let Some((title, sets)) = tables {
                    page.renew(title, sets);
                }
            }
        }
        if let Some(palette) = self.palette.as_mut() {
            palette.rekey(&self.settings.keymap);
        }
        // an open leader menu: without a leader key or a menu for this screen
        // it is not drawn, so it must not take the next key either
        if let Some((ctx, mut nav)) = self.leader.take()
            && !self.settings.leader.keys.is_empty()
            && let Some(root) = self.leader_group(ctx)
        {
            // (its title names the keys that led into it)
            if root.at(&nav.path).is_none() {
                nav = Default::default();
            }
            self.leader = Some((ctx, nav));
        }
        let [favorites, history] = self.tree_place_keys();
        if let Some(tree) = self.tree.as_mut() {
            tree.set_place_keys(favorites, history);
        }
        let favorites = self.favorites_hint();
        match self
            .menu
            .as_ref()
            .map(|open| (&open.kind, open.menu.cursor))
        {
            // built again as a whole: its lines name keys, in one language
            Some((MenuKind::Main, cursor)) => {
                self.open_main_menu();
                if let Some(open) = self.menu.as_mut() {
                    open.menu.cursor = cursor;
                }
            }
            // changed in place: its cursor and rows stay
            Some((MenuKind::Favorites, _)) => {
                if let Some(open) = self.menu.as_mut() {
                    open.menu.title = favorites_title().to_string();
                    if let Some(add) = open.menu.items.first_mut() {
                        *add = favorites_add_row();
                    }
                    open.menu.hint = favorites;
                }
            }
            Some((MenuKind::Context(_), _)) => self.relabel_context_menu(),
            // the rules listed stay as they were chosen; its own lines follow
            Some((MenuKind::OpenWith { .. }, _)) => {
                let viewer = self.viewer_choice();
                if let Some(open) = self.menu.as_mut()
                    && let [.., system, last] = open.menu.items.as_mut_slice()
                {
                    *system = system_choice();
                    *last = viewer;
                    open.menu.title = choose_program_title().to_string();
                }
            }
            _ => {}
        }
    }

    /// How a label names the way to `action` (see `Leader::label_for`).
    pub(super) fn label_for(&self, ctx: Context, action: Action) -> Option<String> {
        self.settings
            .leader
            .label_for(&self.settings.keymap, ctx, action)
    }

    /// The keys the tree's lists of favorites and recent folders name.
    pub(super) fn tree_place_keys(&self) -> [Option<String>; 2] {
        [Action::Favorites, Action::History].map(|a| self.label_for(Context::Panel, a))
    }

    /// The last line of the program chooser.
    pub(super) fn viewer_choice(&self) -> String {
        let label = crate::i18n::t("뷰어", "Viewer");
        match self.label_for(Context::Panel, Action::View) {
            // (Korean puts no space before the bracket here)
            Some(key) => format!("{label}{}({key})", crate::i18n::t("", " ")),
            None => label.to_string(),
        }
    }

    pub fn open_warnings(&mut self) {
        let lines = if self.settings.warnings.is_empty() {
            vec![crate::i18n::t("경고 없음", "No warnings").to_string()]
        } else {
            self.settings.warnings.clone()
        };
        self.open_screen(crate::i18n::t("설정 경고", "Config warnings"), lines);
    }

    pub(super) fn open_theme_menu(&mut self) {
        let mut names: Vec<String> = theme::builtin_names()
            .iter()
            .map(|n| n.to_string())
            .collect();
        for t in &self.settings.user_themes {
            if !names.contains(&t.name) {
                names.push(t.name.clone());
            }
        }
        let current = self.settings.config.theme.name_for(self.mode);
        let cursor = names.iter().position(|n| n == current).unwrap_or(0);
        let mut items = names.clone();
        items.push(
            crate::i18n::t(
                "+ 클립보드에서 테마 가져오기",
                "+ Import theme from clipboard",
            )
            .to_string(),
        );
        self.menu = Some(OpenMenu {
            menu: Menu::new(
                &crate::tr!("테마 선택 ({})", "Choose theme ({})", self.mode.key()),
                items,
                cursor,
            ),
            kind: MenuKind::Theme(names),
        });
    }

    pub(super) fn preview_theme(&mut self, name: &str) {
        let (t, _) = theme::resolve(name, &self.settings.user_themes);
        self.set_active_theme(&t);
    }

    /// Adopt `name` for the current mode and write it to config.toml.
    pub(super) fn commit_theme(&mut self, name: &str) {
        if self.task.is_some() {
            // Leave the picker's preview and keep the saved choice.
            self.apply_theme();
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let (t, _) = theme::resolve(name, &self.settings.user_themes);
        match self.mode {
            Mode::Classic => {
                self.settings.config.theme.classic = name.to_string();
                self.settings.classic = t;
            }
            Mode::Dev => {
                self.settings.config.theme.dev = name.to_string();
                self.settings.dev = t;
            }
        }
        self.apply_theme();
        if self.settings_unread(crate::i18n::t(
            "테마를 이번에만 쓰고 저장하지 않음",
            "the theme is for this run, not saved",
        )) {
            return;
        }
        let Some(dir) = self.config_dir.clone() else {
            self.status = Some(
                crate::i18n::t(
                    "테마 저장 실패: 설정 디렉터리를 알 수 없음",
                    "Theme save failed: config directory unknown",
                )
                .into(),
            );
            return;
        };
        let (mode, owned) = (self.mode, name.to_string());
        self.task = Some(BgTask::spawn(
            BgKind::ThemeSave {
                mode,
                name: owned.clone(),
            },
            move || BgResult::ThemeSaved(config::save_theme(&dir, mode, &owned)),
        ));
        self.status = Some(crate::i18n::t("테마 저장 중…", "Saving theme…").into());
    }

    /// Import a theme from the clipboard. Where hdir could only read the
    /// server's, the window to paste into opens at once.
    pub(super) fn import_theme_from_clipboard(&mut self) {
        use crate::clipboard::{Platform, is_the_servers};
        if is_the_servers(&self.clip_env, Platform::current()) {
            self.open_theme_paste(None);
            return;
        }
        self.read_theme_from_clipboard();
    }

    pub(super) fn read_theme_from_clipboard(&mut self) {
        let read_clip = self.clipboard_read;
        self.import_theme(false, move || read_clip(Duration::from_secs(3)));
    }

    /// Take the Windows Terminal JSON theme that `read` gives (on a worker),
    /// save it under `<config_dir>/themes/<slug>.json` without overwriting
    /// unrelated files, and apply it to the current mode. `pasted`: it is the
    /// text of the window to paste into.
    pub(super) fn import_theme(
        &mut self,
        pasted: bool,
        read: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) {
        use super::theme_paste_glue::NoTheme;
        if self.task.is_some() {
            self.apply_theme();
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let Some(dir) = self.config_dir.clone() else {
            let why = crate::i18n::t(
                "테마 가져오기 실패: 설정 디렉터리를 알 수 없음",
                "Theme import failed: config directory unknown",
            );
            if !self.no_theme_came(&NoTheme::Disk(why.into()), pasted) {
                self.status = Some(why.into());
            }
            return;
        };
        let mode = self.mode;
        self.task = Some(BgTask::spawn(
            BgKind::ThemeImport { mode, pasted },
            move || {
                let res = (|| -> Result<(Vec<crate::theme::Theme>, String), NoTheme> {
                    let t = |ko, en| NoTheme::Text(crate::i18n::t(ko, en).into());
                    // (what is missing to read it is of no use to somebody who
                    // can paste)
                    let text = read().map_err(|_| {
                        t(
                            "이 컴퓨터의 클립보드를 읽지 못함",
                            "The clipboard of this computer cannot be read",
                        )
                    })?;
                    if text.trim().is_empty() {
                        return Err(t("클립보드가 비어 있음", "The clipboard is empty"));
                    }
                    if text.len() > crate::clipboard::MAX_READ {
                        return Err(t("테마가 1 MiB를 넘음", "The theme is larger than 1 MiB"));
                    }
                    let (themes, warnings) = crate::theme_wt::load_json_themes(&text, "imported");
                    if themes.is_empty() {
                        let hint = crate::i18n::t(
                            "Windows Terminal 테마 JSON이 아님",
                            "Not a Windows Terminal theme JSON",
                        );
                        return Err(NoTheme::Text(match warnings.first() {
                            None => hint.to_string(),
                            Some(why) => format!("{hint}: {why}"),
                        }));
                    }
                    let first_name = themes[0].name.clone();
                    let slug = crate::theme_wt::slug_for_filename(&first_name);
                    let themes_dir = dir.join("themes");
                    std::fs::create_dir_all(&themes_dir)
                        .map_err(|e| e.to_string())
                        .and_then(|()| {
                            save_imported_json(&themes_dir, &slug, &first_name, text.as_bytes())?;
                            crate::config::save_theme(&dir, mode, &first_name)
                        })
                        .map_err(NoTheme::Disk)?;
                    Ok((themes, first_name))
                })();
                BgResult::ThemeImported(res)
            },
        ));
        self.status = Some(crate::i18n::t("테마 가져오는 중…", "Importing the theme…").into());
    }

    /// Switch layout mode; the theme follows the per-mode setting.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        // Dev always previews; coming back to Classic starts without it.
        self.quick_view = false;
        self.apply_theme();
    }

    /// A front end that knows its font (the GUI) says what `icons = auto`
    /// means: `Some(true)` on, `Some(false)` off. `None` (the default) asks the
    /// terminal. Call before [`App::configure`].
    pub fn set_auto_icons(&mut self, auto: Option<bool>) {
        self.icons_auto = auto;
    }

    /// For a front end that has no terminal (the window): ssh is to log in
    /// without asking first, and only where it cannot the box opens for it.
    pub fn log_in_without_a_terminal(&mut self) {
        self.batch_login = true;
    }

    /// Drop what was to be copied by way of a terminal, for a front end that
    /// has none. Returns whether there was any; the status line then says
    /// `why`.
    pub fn drop_osc52(&mut self, why: &str) -> bool {
        let any = !self.osc_out.is_empty();
        self.osc_out.clear();
        if any {
            self.status = Some(why.to_string());
        }
        any
    }

    /// The config's `lang`, or the startup language when it has none.
    pub(super) fn apply_lang(&self) {
        crate::i18n::set_lang(self.settings.lang.unwrap_or(self.base_lang));
    }

    /// Compute `self.truecolor` from `(in_window, settings.color, env_truecolor)`
    /// in one place and propagate it to any open viewer (`viewer`, `viewer_back`).
    pub(super) fn sync_truecolor(&mut self) {
        self.truecolor = if self.in_window {
            true
        } else {
            match self.settings.color {
                config::ColorMode::Auto => self.env_truecolor,
                config::ColorMode::Truecolor => true,
                config::ColorMode::Color256 => false,
            }
        };
        if let Some(v) = self.viewer.as_mut() {
            v.truecolor = self.truecolor;
        }
        if let Some(back) = self.viewer_back.as_mut() {
            back.viewer.truecolor = self.truecolor;
        }
    }

    fn set_active_theme(&mut self, base: &Theme) {
        self.theme = if self.truecolor {
            base.clone()
        } else {
            base.to_256()
        };
        self.remote_theme_cache = theme::RemoteThemeCache::build(
            &self.settings.remote_theme,
            base,
            &self.settings.user_themes,
            self.truecolor,
        );
    }

    pub(super) fn apply_theme(&mut self) {
        let base = self.settings.theme_for(self.mode).clone();
        self.set_active_theme(&base);
    }
}

/// Write imported Windows Terminal JSON to `<themes_dir>/<slug>.json` as a
/// private file (0600 on Unix), never overwriting any existing file or writing
/// through a symlink:
/// - exact same bytes already there: reuse the file without writing;
/// - same scheme name with different content: write nothing and report the path;
/// - symlink, different scheme name (slug collision), or non-theme file: pick
///   the next free name (`<slug>-2.json`, `<slug>-3.json`, ...).
fn save_imported_json(
    themes_dir: &Path,
    slug: &str,
    scheme_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    use std::io::Write;
    for idx in 1u32..=1000 {
        let name = if idx == 1 {
            format!("{slug}.json")
        } else {
            format!("{slug}-{idx}.json")
        };
        let path = themes_dir.join(&name);
        match crate::platform::create_private_file(&path) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
                    let _ = std::fs::remove_file(&path);
                    return Err(e.to_string());
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // A symlink counts as taken; never read or write through it.
                if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                    continue;
                }
                if let Ok(existing) =
                    crate::theme::read_regular_utf8(&path, crate::theme_wt::MAX_JSON_BYTES)
                {
                    if existing.as_bytes() == bytes {
                        return Ok(path);
                    }
                    let (parsed, _) = crate::theme_wt::load_json_themes(&existing, slug);
                    if parsed.iter().any(|t| t.name == scheme_name) {
                        return Err(crate::tr!(
                            "같은 이름의 테마가 이미 있음: themes/{name} (지우거나 이름을 바꾼 뒤 다시 시도하세요)",
                            "Theme already exists with different content: themes/{name} (remove or rename it first)"
                        ));
                    }
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(crate::i18n::t(
        "저장할 빈 파일 이름을 찾지 못함",
        "Could not find a free filename",
    )
    .into())
}
