//! New file, new folder, rename.

use super::*;

impl App {
    pub(super) fn open_new_file(&mut self) {
        self.status = None;
        let at = self.panels_at();
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("새 파일", "New file"),
                crate::i18n::t("파일 이름:", "File name:"),
                "",
            ),
            PendingAction::NewFile { at },
        ));
    }

    pub(super) fn open_mkdir(&mut self) {
        self.status = None;
        let at = self.panels_at();
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("새 폴더", "New folder"),
                crate::i18n::t("폴더 이름:", "Folder name:"),
                "",
            ),
            PendingAction::Mkdir { at },
        ));
    }

    pub(super) fn open_rename(&mut self) {
        let panel = self.active_panel();
        let Some(e) = panel.current().filter(|e| e.kind != EntryKind::Parent) else {
            return;
        };
        let from = panel.entry_path(e);
        // a list's entries are named by their paths: the name is the file's
        let name = if panel.is_list() {
            e.name.clone()
        } else {
            e.os_name.to_string_lossy().into_owned()
        };
        self.status = None;
        let at = self.panels_at();
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("이름 변경", "Rename"),
                crate::i18n::t("새 이름:", "New name:"),
                &name,
            ),
            PendingAction::Rename { from, at },
        ));
    }
}
