//! Where the cursor and the scroll of a list go when the list changes under
//! them (something was deleted, moved away or restored): one rule for every
//! view.

use std::collections::HashMap;
use std::hash::Hash;

/// The cursor in `new` for the one that was at `cursor` in `old`.
///
/// The entry under the cursor keeps it. If it is gone, the next one below
/// (in the old order) that is still there takes it, else the nearest above.
/// The first `top` rows (`..`) are only taken when nothing else can be. When
/// none of the old entries is left, the cursor keeps its row number.
pub fn cursor<K: Eq + Hash>(old: &[K], cursor: usize, new: &[K], top: usize) -> usize {
    #[cfg(test)]
    SEARCHES.with(|n| n.set(n.get() + 1));
    let at: HashMap<&K, usize> = new.iter().enumerate().map(|(i, k)| (k, i)).collect();
    let found = |k: &K| at.get(k).copied();
    if let Some(i) = old.get(cursor).and_then(found) {
        return i;
    }
    let below = old.iter().skip(cursor + 1).find_map(found);
    let above = || {
        let end = cursor.min(old.len());
        old[top.min(end)..end].iter().rev().find_map(found)
    };
    below.or_else(above).unwrap_or_else(|| {
        let last = new.len().saturating_sub(1);
        // an old list that was empty had no cursor to speak of
        let first = if old.is_empty() { 0 } else { top.min(last) };
        cursor.clamp(first, last)
    })
}

#[cfg(test)]
thread_local! {
    static SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How often [`cursor`] ran on this thread.
#[cfg(test)]
pub(crate) fn neighbour_searches() -> usize {
    SEARCHES.with(std::cell::Cell::get)
}

/// The scroll offset that shows `new_cursor` on the screen row the cursor
/// was on. (The view clamps it so the list's end leaves no empty rows: see
/// [`end_scroll`].)
pub fn scroll(old_cursor: usize, old_scroll: usize, new_cursor: usize) -> usize {
    new_cursor.saturating_sub(old_cursor.saturating_sub(old_scroll))
}

/// `scroll` pulled back so `height` rows are filled while there are entries
/// above.
pub fn end_scroll(scroll: usize, len: usize, height: usize) -> usize {
    scroll.min(len.saturating_sub(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: std::ops::Range<usize>) -> Vec<String> {
        std::iter::once("..".to_string())
            .chain(n.map(|i| format!("f{i:02}")))
            .collect()
    }

    fn without(list: &[String], gone: &[&str]) -> Vec<String> {
        list.iter()
            .filter(|n| !gone.contains(&n.as_str()))
            .cloned()
            .collect()
    }

    /// The name under the cursor after `gone` left a `..`-topped list.
    fn after(old: &[String], on: &str, gone: &[&str]) -> String {
        let new = without(old, gone);
        let at = old.iter().position(|n| n == on).unwrap();
        new[cursor(old, at, &new, 1)].clone()
    }

    #[test]
    fn the_cursor_entry_keeps_the_cursor() {
        let old = names(1..10);
        assert_eq!(after(&old, "f05", &["f01", "f02"]), "f05");
        assert_eq!(after(&old, "..", &["f01"]), "..");
    }

    #[test]
    fn a_block_deleted_around_the_cursor_goes_to_the_next_entry() {
        let old = names(1..41);
        let gone = ["f15", "f16", "f17", "f18", "f19"];
        assert_eq!(after(&old, "f18", &gone), "f20");
        assert_eq!(after(&old, "f15", &gone), "f20");
    }

    #[test]
    fn everything_below_deleted_goes_to_the_nearest_above() {
        let old = names(1..6);
        assert_eq!(after(&old, "f04", &["f03", "f04", "f05"]), "f02");
    }

    #[test]
    fn everything_deleted_leaves_the_parent_and_an_empty_list_index_zero() {
        let old = names(1..4);
        assert_eq!(after(&old, "f02", &["f01", "f02", "f03"]), "..");
        assert_eq!(cursor(&["a", "b"], 1, &[], 0), 0);
    }

    #[test]
    fn new_entries_do_not_disturb_and_never_hand_the_cursor_to_the_parent() {
        let old = names(1..6);
        let mut new = without(&old, &["f03"]);
        new.insert(1, "a-new".into());
        assert_eq!(new[cursor(&old, 3, &new, 1)], "f04");
        // nothing of the old list survives (renamed outside hdir)
        let renamed: Vec<String> = vec!["..".into(), "g".into(), "h".into()];
        assert_eq!(cursor(&["..".to_string(), "a".into()], 1, &renamed, 1), 1);
    }

    #[test]
    fn the_order_shown_counts_not_the_names() {
        // newest first, as a list sorted by date shows it
        let old = ["..", "c", "a", "d", "b"];
        let new = ["..", "c", "d", "b"];
        assert_eq!(new[cursor(&old, 2, &new, 1)], "d");
    }

    #[test]
    fn a_first_listing_leaves_the_cursor_where_it_is() {
        let empty: [&str; 0] = [];
        assert_eq!(cursor(&empty, 0, &["..", "a"], 1), 0);
    }

    #[test]
    fn scroll_keeps_the_screen_row_and_fills_the_end() {
        assert_eq!(scroll(18, 10, 15), 7);
        assert_eq!(scroll(3, 0, 1), 0);
        assert_eq!(end_scroll(7, 36, 10), 7);
        assert_eq!(end_scroll(30, 36, 10), 26);
        assert_eq!(end_scroll(3, 5, 10), 0);
    }
}
