//! The folders to look for fonts in: the one part of the search that lists
//! directories. Which file wins is [`super::font`]'s business.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::font::{Os, match_name};

/// Levels of subfolders looked into below a root.
pub const MAX_DEPTH: usize = 4;
/// Folders looked into below one root; also the names kept of one folder.
pub const MAX_ENTRIES: usize = 5000;

/// `roots` and their subfolders, root by root, the shallow ones first. A root
/// that cannot be read is left out. Symlinked subfolders are not followed (no
/// loops). `capped` is told, once, each root that has more folders than
/// `max_entries`.
pub fn font_folders(
    roots: &[PathBuf],
    max_depth: usize,
    max_entries: usize,
    capped: &mut dyn FnMut(&Path),
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in roots {
        let mut left = max_entries;
        let mut cut = false;
        let mut queue = VecDeque::from([(root.clone(), 0)]);
        while let Some((dir, depth)) = queue.pop_front() {
            let Ok(listing) = std::fs::read_dir(&dir) else {
                continue;
            };
            if depth < max_depth {
                // only folders count: many files hide none of them.
                // `file_type` does not follow links: no loops
                let subfolders = listing
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
                // one more than fits tells whether any is left out
                let mut subfolders =
                    first_by(subfolders, left.saturating_add(1), |e| e.file_name());
                cut |= subfolders.len() > left;
                subfolders.truncate(left);
                left -= subfolders.len();
                queue.extend(subfolders.iter().map(|e| (e.path(), depth + 1)));
            }
            found.push(dir);
        }
        if cut {
            capped(root);
        }
    }
    found
}

/// At most `max` of `items`: the first in `key` order, however they came.
fn first_by<T, K: Ord>(
    items: impl Iterator<Item = T>,
    max: usize,
    key: impl FnMut(&T) -> K,
) -> Vec<T> {
    let mut kept: Vec<_> = items.collect();
    kept.sort_by_cached_key(key);
    kept.truncate(max);
    kept
}

/// The folders to choose from: Windows fonts sit in the roots themselves,
/// elsewhere the subfolders count too.
/// `warn` is told of a root that was too large to search completely.
pub fn search_folders(os: Os, roots: &[PathBuf], warn: &mut dyn FnMut(String)) -> Vec<PathBuf> {
    match os {
        Os::Windows => roots.to_vec(),
        Os::Mac | Os::Linux => font_folders(roots, MAX_DEPTH, MAX_ENTRIES, &mut |root| {
            let root = root.display();
            warn(crate::tr!(
                "{root}: 글꼴 폴더는 {MAX_ENTRIES}개까지만 찾습니다. 나머지는 건너뜁니다",
                "{root}: only {MAX_ENTRIES} font folders are searched, the rest is skipped"
            ));
        }),
    }
}

/// The lookup [`super::font::choose_fonts`] uses on the real file system.
/// Windows asks for the name (its file system ignores case); elsewhere the
/// folder is listed, once, so that the file is found however it is spelled.
pub fn finder(os: Os) -> impl Fn(&Path, &str) -> Option<PathBuf> {
    let listings: RefCell<HashMap<PathBuf, Vec<OsString>>> = RefCell::default();
    move |dir, name| {
        let path = match os {
            Os::Windows => dir.join(name),
            Os::Mac | Os::Linux => {
                let mut listings = listings.borrow_mut();
                let listing = listings
                    .entry(dir.to_path_buf())
                    .or_insert_with(|| file_names(dir, MAX_ENTRIES));
                // a name past the listing's limit is still found as spelled
                match match_name(name, listing) {
                    Some(found) => dir.join(found),
                    None if listing.len() >= MAX_ENTRIES => dir.join(name),
                    None => return None,
                }
            }
        };
        path.is_file().then_some(path)
    }
}

/// The first `max` names in `dir`, sorted; empty when it cannot be read.
fn file_names(dir: &Path, max: usize) -> Vec<OsString> {
    let Ok(listing) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    first_by(listing.flatten().map(|e| e.file_name()), max, Clone::clone)
}

#[cfg(test)]
mod tests {
    use super::super::font::{FontChoice, choose_fonts};
    use super::*;
    use std::fs;

    fn fake(root: &Path, file: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"not really a font").unwrap();
    }

    fn walk(root: &Path, depth: usize, entries: usize) -> Vec<PathBuf> {
        font_folders(&[root.to_path_buf()], depth, entries, &mut |_| {})
    }

    #[test]
    fn fonts_in_subfolders_are_found() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("내 글꼴 'x'");
        fake(&root, "truetype/dejavu/DejaVuSansMono.ttf");
        fake(&root, "opentype/noto/NotoSansCJK-Regular.ttc");
        let dirs = font_folders(
            &[tmp.path().join("missing"), root.clone()],
            MAX_DEPTH,
            MAX_ENTRIES,
            &mut |_| {},
        );
        assert_eq!(dirs[0], root);
        let c = choose(&dirs, Os::Linux).unwrap();
        assert_eq!(
            c.regular,
            vec![root.join("truetype/dejavu").join("DejaVuSansMono.ttf")]
        );
        assert_eq!(
            c.lazy,
            vec![root.join("opentype/noto").join("NotoSansCJK-Regular.ttc")]
        );
    }

    fn choose_in(root: &Path, os: Os) -> Option<FontChoice<PathBuf>> {
        choose(&search_folders(os, &[root.to_path_buf()], &mut |_| {}), os)
    }

    /// Every file found counts as a good font.
    fn choose(dirs: &[PathBuf], os: Os) -> Option<FontChoice<PathBuf>> {
        choose_fonts(
            os,
            dirs,
            None,
            &finder(os),
            &mut |p, _| Ok(p.to_path_buf()),
            &mut |_| {},
        )
    }

    #[test]
    fn a_font_is_found_whatever_the_case_of_its_file_name() {
        let tmp = tempfile::tempdir().unwrap();
        fake(tmp.path(), "dejavu/dejavusansmono.ttf");
        fake(tmp.path(), "dejavu/DEJAVUSANSMONO-BOLD.TTF");
        let c = choose_in(tmp.path(), Os::Linux).expect("found");
        // as the file is spelled: Linux cannot open it by another spelling
        let dir = tmp.path().join("dejavu");
        assert_eq!(c.regular, vec![dir.join("dejavusansmono.ttf")]);
        assert_eq!(c.bold, vec![dir.join("DEJAVUSANSMONO-BOLD.TTF")]);
    }

    #[test]
    fn a_separate_korean_noto_file_is_the_hangul_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        fake(tmp.path(), "dejavu/DejaVuSansMono.ttf");
        fake(tmp.path(), "noto/NotoSansCJKkr-Regular.otf");
        let c = choose_in(tmp.path(), Os::Linux).unwrap();
        assert_eq!(
            c.lazy,
            vec![tmp.path().join("noto").join("NotoSansCJKkr-Regular.otf")]
        );
    }

    #[test]
    fn windows_asks_for_the_name_as_before() {
        let tmp = tempfile::tempdir().unwrap();
        fake(tmp.path(), "consola.ttf");
        let c = choose_in(tmp.path(), Os::Windows).unwrap();
        assert_eq!(c.regular, vec![tmp.path().join("consola.ttf")]);
    }

    #[test]
    fn what_a_limit_cuts_does_not_depend_on_the_listing_order() {
        for listing in [[3, 1, 4, 5, 2], [5, 4, 3, 2, 1]] {
            assert_eq!(first_by(listing.into_iter(), 3, |&n| n), vec![1, 2, 3]);
        }
    }

    #[test]
    fn a_folders_names_are_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["d", "b", "e", "a", "c"] {
            fake(tmp.path(), name);
        }
        assert_eq!(file_names(tmp.path(), 3), ["a", "b", "c"]);
        assert_eq!(file_names(tmp.path(), 9).len(), 5);
    }

    #[test]
    fn many_files_do_not_hide_a_late_named_subfolder() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..6000 {
            fs::write(tmp.path().join(format!("f{i:04}.ttf")), b"x").unwrap();
        }
        fake(tmp.path(), "zzz/DejaVuSansMono.ttf");
        let c = choose_in(tmp.path(), Os::Linux).expect("found");
        assert_eq!(
            c.regular,
            vec![tmp.path().join("zzz").join("DejaVuSansMono.ttf")]
        );
    }

    #[test]
    fn a_wanted_name_is_found_past_the_listing_limit() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..MAX_ENTRIES {
            fs::write(tmp.path().join(format!("A{i:04}.ttf")), b"x").unwrap();
        }
        fake(tmp.path(), "DejaVuSansMono.ttf");
        let c = choose_in(tmp.path(), Os::Linux).expect("found");
        assert_eq!(c.regular, vec![tmp.path().join("DejaVuSansMono.ttf")]);
    }

    #[test]
    fn windows_is_not_walked() {
        let tmp = tempfile::tempdir().unwrap();
        fake(tmp.path(), "sub/D2Coding.ttf");
        let roots = vec![tmp.path().to_path_buf(), tmp.path().join("missing")];
        assert_eq!(search_folders(Os::Windows, &roots, &mut |_| {}), roots);
        for os in [Os::Mac, Os::Linux] {
            assert_eq!(
                search_folders(os, &roots, &mut |_| {}),
                vec![tmp.path().to_path_buf(), tmp.path().join("sub")]
            );
        }
    }

    #[test]
    fn the_walk_stops_at_the_depth_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fake(root, "1/2/3/4/5/6/x.ttf");
        let dirs = walk(root, 4, MAX_ENTRIES);
        assert_eq!(dirs.len(), 5);
        assert_eq!(dirs.last(), Some(&root.join("1/2/3/4")));
        assert_eq!(walk(root, 0, MAX_ENTRIES), vec![root.to_path_buf()]);
    }

    #[test]
    fn the_walk_stops_at_the_folder_limit() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..20 {
            fake(tmp.path(), &format!("d{i:02}/x.ttf"));
        }
        // the root, then as many of its entries as allowed
        // ... the first by name, however the folder lists them
        let mut first = vec![tmp.path().to_path_buf()];
        first.extend((0..5).map(|i| tmp.path().join(format!("d{i:02}"))));
        assert_eq!(walk(tmp.path(), 4, 5), first);
        assert_eq!(walk(tmp.path(), 4, 0).len(), 1);
        // the limit is per root: a full one does not starve the next
        let roots = [tmp.path().to_path_buf(), tmp.path().join("d00")];
        assert_eq!(font_folders(&roots, 4, 3, &mut |_| {}).len(), 5);
    }

    #[test]
    fn a_root_that_hits_the_folder_limit_is_named_once() {
        let tmp = tempfile::tempdir().unwrap();
        let full = tmp.path().join("가득 'full'");
        let exact = tmp.path().join("exact");
        // two folders of the full root are past the limit
        for i in 0..5 {
            fake(&full, &format!("d{i}/sub/x.ttf"));
        }
        for i in 0..3 {
            fake(&exact, &format!("d{i}/x.ttf"));
        }
        let mut capped = Vec::new();
        font_folders(&[full.clone(), exact], 4, 3, &mut |r| {
            capped.push(r.to_path_buf())
        });
        assert_eq!(capped, vec![full]);
    }

    #[test]
    fn the_search_says_which_root_was_cut_short() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..=MAX_ENTRIES {
            fs::create_dir(tmp.path().join(format!("d{i:04}"))).unwrap();
        }
        let roots = [tmp.path().to_path_buf()];
        let mut notes = Vec::new();
        search_folders(Os::Linux, &roots, &mut |n| notes.push(n));
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains(&tmp.path().display().to_string()),
            "{notes:?}"
        );
        assert!(notes[0].contains("5000"), "{notes:?}");
        // Windows is not walked
        notes.clear();
        search_folders(Os::Windows, &roots, &mut |n| notes.push(n));
        assert!(notes.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_folders_are_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fake(&root, "sub/x.ttf");
        std::os::unix::fs::symlink(&root, root.join("sub/loop")).unwrap();
        assert_eq!(
            walk(&root, 4, MAX_ENTRIES),
            vec![root.clone(), root.join("sub")]
        );
        // a root that is itself a link is read
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert_eq!(
            walk(&link, 4, MAX_ENTRIES),
            vec![link.clone(), link.join("sub")]
        );
    }
}
