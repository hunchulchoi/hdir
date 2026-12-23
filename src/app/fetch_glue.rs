//! The viewport fetcher in the app: what each local folder panel shows is
//! sent in a batch to the background worker ([`crate::fetcher`]) and the
//! answers (git badges, [`crate::gitstat`]) are applied on tick.

use super::*;
use crate::fetcher::{Fetcher, Provider};
use crate::gitstat::Badge;

/// Rows beyond the visible ones that are fetched too, so a short scroll
/// finds its badges ready.
pub(super) const FETCH_MARGIN: usize = 10;

impl App {
    /// Replace what computes the badges (`None`: nothing is computed); tests
    /// swap in a counting one.
    pub fn set_badge_provider(&mut self, provider: Option<Provider<Badge>>) {
        self.fetcher = provider.map(Fetcher::new);
    }

    /// Ask for the badges of what is on screen and apply the answers;
    /// true when a panel changed.
    pub(super) fn tick_fetch(&mut self) -> bool {
        let on = self.settings.ui.git_status;
        let Some(fetcher) = self.fetcher.as_mut() else {
            return false;
        };
        let mut changed = false;
        for res in fetcher.try_results() {
            if let Some(p) = self.panels.get_mut(res.key) {
                changed |= p.marks.apply(res);
            }
        }
        fetcher.keep(self.panels.len());
        let rows = self.page_height.max(1);
        for (idx, p) in self.panels.iter_mut().enumerate() {
            // a folder on this computer, listed: not a remote, archive or
            // trash view, not a list of found files
            let shown = self.trash_views.get(idx).is_none_or(Option::is_none);
            if !(on && shown && matches!(p.location, Location::Local) && !p.is_list()) {
                changed |= p.marks.reset();
                fetcher.look(idx, None);
                continue;
            }
            fetcher.look(idx, Some(&p.cwd));
            let generation = p.listing_gen;
            let off = ui::visible_offset(p.cursor, p.scroll, rows);
            let (lo, hi) = (
                off.saturating_sub(FETCH_MARGIN),
                (off + rows + FETCH_MARGIN).min(p.entries.len()),
            );
            let visible: Vec<OsString> = p
                .entries
                .get(lo..hi)
                .unwrap_or_default()
                .iter()
                .filter(|e| e.kind != EntryKind::Parent)
                .map(|e| e.os_name.clone())
                .collect();
            let want = p.marks.plan(&p.cwd, generation, &visible);
            if !want.is_empty() {
                fetcher.submit(idx, p.cwd.clone(), generation, want);
            }
        }
        changed
    }
}
