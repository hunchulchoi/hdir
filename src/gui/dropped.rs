//! What the window needs for dragging files in and out, without a window.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The window reports dropped files one at a time: a drop is over once none
/// came for this long.
pub const QUIET: Duration = Duration::from_millis(100);

#[derive(Debug, Default)]
pub struct Dropped {
    files: Vec<PathBuf>,
    last: Option<Instant>,
}

impl Dropped {
    pub fn push(&mut self, path: PathBuf, now: Instant) {
        self.files.push(path);
        self.last = Some(now);
    }

    /// When to look again; `None`: nothing is waiting.
    pub fn due(&self) -> Option<Instant> {
        self.last.map(|last| last + QUIET)
    }

    /// The files of a drop that is over.
    pub fn take(&mut self, now: Instant) -> Option<Vec<PathBuf>> {
        if now < self.due()? {
            return None;
        }
        self.last = None;
        Some(std::mem::take(&mut self.files))
    }
}

/// Is `path` one of those hdir itself has just dragged out?
pub fn is_own(path: &Path, own: &[PathBuf]) -> bool {
    own.iter().any(|o| unprefixed(o) == unprefixed(path))
}

/// Without the `\\?\` of Windows: a path comes back in the plain spelling.
/// For comparing only.
fn unprefixed(path: &Path) -> std::borrow::Cow<'_, str> {
    let text = path.to_string_lossy();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}").into();
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => rest.to_string().into(),
        None => text,
    }
}

/// Is the pointer (in pixels of the window) off it?
pub fn outside((x, y): (f64, f64), (w, h): (u32, u32)) -> bool {
    x < 0.0 || y < 0.0 || x >= f64::from(w) || y >= f64::from(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_that_come_close_together_are_one_drop() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut dropped = Dropped::default();
        assert_eq!(dropped.due(), None);
        assert_eq!(dropped.take(ms(0)), None);
        dropped.push("/a b".into(), ms(0));
        dropped.push("/한글'".into(), ms(60));
        assert_eq!(dropped.take(ms(120)), None, "the last one is fresh");
        assert_eq!(dropped.due(), Some(ms(160)));
        assert_eq!(
            dropped.take(ms(160)),
            Some(vec!["/a b".into(), "/한글'".into()])
        );
        assert_eq!(dropped.take(ms(900)), None, "once");
        assert_eq!(dropped.due(), None);
    }

    #[test]
    fn what_hdir_dragged_is_known_in_either_spelling() {
        let own: Vec<PathBuf> = vec![r"\\?\C:\a\x y".into(), r"\\host\share\z".into()];
        assert!(is_own(Path::new(r"C:\a\x y"), &own));
        assert!(is_own(Path::new(r"\\?\UNC\host\share\z"), &own));
        assert!(!is_own(Path::new(r"C:\a\x"), &own));
    }

    #[test]
    fn outside_is_beyond_an_edge() {
        let window = (800, 600);
        assert!(!outside((0.0, 0.0), window));
        assert!(!outside((799.5, 599.5), window));
        for at in [(-1.0, 5.0), (5.0, -1.0), (800.0, 5.0), (5.0, 600.0)] {
            assert!(outside(at, window), "{at:?}");
        }
    }
}
