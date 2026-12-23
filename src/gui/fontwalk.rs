//! The folders to look for fonts in: the one part of the search that lists
//! directories. Which file wins is [`super::font`]'s business.

use std::collections::VecDeque;
use std::path::PathBuf;

use super::font::Os;

/// Levels of subfolders looked into below a root.
pub const MAX_DEPTH: usize = 4;
/// Directory entries looked at below one root.
pub const MAX_ENTRIES: usize = 5000;

/// `roots` and their subfolders, root by root, the shallow ones first. A root
/// that cannot be read is left out. Symlinked subfolders are not followed (no
/// loops).
pub fn font_folders(roots: &[PathBuf], max_depth: usize, max_entries: usize) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in roots {
        let mut left = max_entries;
        let mut queue = VecDeque::from([(root.clone(), 0)]);
        while let Some((dir, depth)) = queue.pop_front() {
            let Ok(listing) = std::fs::read_dir(&dir) else {
                continue;
            };
            if depth < max_depth {
                let mut entries: Vec<_> = listing.take(left).flatten().collect();
                left = left.saturating_sub(entries.len());
                entries.sort_by_key(|e| e.file_name());
                // `file_type` does not follow links: no loops
                queue.extend(
                    entries
                        .iter()
                        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                        .map(|e| (e.path(), depth + 1)),
                );
            }
            found.push(dir);
        }
    }
    found
}

/// The folders to choose from: Windows fonts sit in the roots themselves,
/// elsewhere the subfolders count too.
pub fn search_folders(os: Os, roots: &[PathBuf]) -> Vec<PathBuf> {
    match os {
        Os::Windows => roots.to_vec(),
        Os::Mac | Os::Linux => font_folders(roots, MAX_DEPTH, MAX_ENTRIES),
    }
}

#[cfg(test)]
mod tests {
    use super::super::font::choose_fonts;
    use super::*;
    use std::fs;
    use std::path::Path;

    fn fake(root: &Path, file: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"not really a font").unwrap();
    }

    fn walk(root: &Path, depth: usize, entries: usize) -> Vec<PathBuf> {
        font_folders(&[root.to_path_buf()], depth, entries)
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
        );
        assert_eq!(dirs[0], root);
        let c = choose_fonts(Os::Linux, &dirs, None, &|p| p.is_file()).unwrap();
        assert_eq!(
            c.regular,
            vec![root.join("truetype/dejavu").join("DejaVuSansMono.ttf")]
        );
        assert_eq!(
            c.lazy_for(false),
            Some(root.join("opentype/noto").join("NotoSansCJK-Regular.ttc"))
        );
    }

    #[test]
    fn windows_is_not_walked() {
        let tmp = tempfile::tempdir().unwrap();
        fake(tmp.path(), "sub/D2Coding.ttf");
        let roots = vec![tmp.path().to_path_buf(), tmp.path().join("missing")];
        assert_eq!(search_folders(Os::Windows, &roots), roots);
        for os in [Os::Mac, Os::Linux] {
            assert_eq!(
                search_folders(os, &roots),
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
    fn the_walk_stops_at_the_entry_limit() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..20 {
            fake(tmp.path(), &format!("d{i:02}/x.ttf"));
        }
        // the root, then as many of its entries as allowed
        assert_eq!(walk(tmp.path(), 4, 5).len(), 6);
        assert_eq!(walk(tmp.path(), 4, 0).len(), 1);
        // the limit is per root: a full one does not starve the next
        let roots = [tmp.path().to_path_buf(), tmp.path().join("d00")];
        assert_eq!(font_folders(&roots, 4, 3).len(), 5);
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
