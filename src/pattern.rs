//! File name patterns for the quick filter and `+` / `-` selection.
//!
//! A text holds one or more patterns separated by `;` (any may match). A
//! pattern with `*` or `?` is a glob over the whole name; any other pattern
//! is a part of the name. Case does not matter. A pattern ending in `/` is
//! about folders only (see [`Matcher::filters`] and [`Matcher::selects`]).

/// Names compare composed (NFC) and lowercase: a Finder name in NFD
/// matches typed Hangul, and `?` is one syllable, not one jamo.
fn fold(s: &str) -> Vec<char> {
    use unicode_normalization::UnicodeNormalization;
    if s.is_ascii() {
        // nothing to compose
        return s.to_ascii_lowercase().chars().collect();
    }
    s.nfc().collect::<String>().to_lowercase().chars().collect()
}

/// [`fold`] as a string, for a case-blind text search.
pub fn fold_text(s: &str) -> String {
    fold(s).into_iter().collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pat {
    /// Lowercased, without the trailing `/`.
    chars: Vec<char>,
    glob: bool,
    dirs: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matcher {
    pats: Vec<Pat>,
}

impl Matcher {
    pub fn new(text: &str) -> Matcher {
        let pats = text
            .split(';')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (body, dirs) = match p.strip_suffix('/') {
                    Some(b) => (b, true),
                    None => (p, false),
                };
                Pat {
                    chars: fold(body),
                    glob: body.contains(['*', '?']),
                    dirs,
                }
            })
            .collect();
        Matcher { pats }
    }

    /// No pattern at all (empty text).
    pub fn is_empty(&self) -> bool {
        self.pats.is_empty()
    }

    fn name_matches(p: &Pat, name: &[char]) -> bool {
        if p.glob {
            glob(&p.chars, name)
        } else {
            p.chars.is_empty() || name.windows(p.chars.len()).any(|w| w == p.chars)
        }
    }

    fn any(&self, name: &str, is_dir: bool, strict_files: bool) -> bool {
        let name = fold(name);
        self.pats.iter().any(|p| {
            let kind_ok = if p.dirs {
                is_dir
            } else {
                !strict_files || !is_dir
            };
            kind_ok && Self::name_matches(p, &name)
        })
    }

    /// The filter: a name pattern matches files and folders alike; one
    /// ending in `/` only folders. An empty matcher matches everything.
    pub fn filters(&self, name: &str, is_dir: bool) -> bool {
        self.is_empty() || self.any(name, is_dir, false)
    }

    /// Selection: a name pattern matches files only; one ending in `/`
    /// matches folders only. An empty matcher matches nothing.
    pub fn selects(&self, name: &str, is_dir: bool) -> bool {
        self.any(name, is_dir, true)
    }
}

/// `*` = any run of chars (also none), `?` = one char; the whole name.
fn glob(pat: &[char], name: &[char]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match pat.get(p) {
            Some('*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(&c) if c == '?' || c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((sp, sn)) => {
                    star = Some((sp, sn + 1));
                    p = sp + 1;
                    n = sn + 1;
                }
                None => return false,
            },
        }
    }
    pat[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(pat: &str, name: &str) -> bool {
        Matcher::new(pat).filters(name, false)
    }

    #[test]
    fn plain_text_is_a_case_insensitive_part_of_the_name() {
        assert!(f("rs", "main.rs"));
        assert!(f("RS", "main.rs"));
        assert!(f("MAIN", "Main.RS"));
        assert!(!f("rs", "readme.md"));
    }

    #[test]
    fn star_and_question_mark_match_the_whole_name() {
        assert!(f("*.rs", "main.rs"));
        assert!(f("*.RS", "main.rs"));
        assert!(!f("*.rs", "main.rs.bak"));
        assert!(f("*.rs*", "main.rs.bak"));
        assert!(f("a?c", "abc"));
        assert!(!f("a?c", "ac"));
        assert!(!f("a?c", "abbc"));
        assert!(f("*", ""));
        assert!(f("a*b*c", "a--b--c"));
        assert!(!f("a*b*c", "a--b--"));
        assert!(f("m*", "main.rs"));
        assert!(!f("m*", "amain"));
    }

    #[test]
    fn korean_names_and_names_with_spaces_and_dots() {
        assert!(f("보고", "월간 보고서.txt"));
        assert!(f("*보고서.txt", "월간 보고서.txt"));
        assert!(f("월?", "월간"));
        assert!(!f("월?", "월"));
        assert!(f("a b", "x a b.c"));
        assert!(f("..", "a..b"));
        assert!(f("*.tar.gz", "x y.tar.gz"));
        assert!(f("it's", "IT'S \"q\""));
    }

    #[test]
    fn composed_and_decomposed_hangul_match_each_other() {
        use unicode_normalization::UnicodeNormalization;
        let nfd: String = "월간 보고서.txt".nfd().collect();
        assert_ne!(nfd, "월간 보고서.txt");
        assert!(f("보고", &nfd), "typed NFC, name NFD");
        assert!(f("*보고서.txt", &nfd));
        assert!(f("월간?보고서*", &nfd), "? is one syllable, not one jamo");
        assert!(!f("월???보고서*", &nfd));
        let pat: String = "보고".nfd().collect();
        assert!(f(&pat, "월간 보고서.txt"), "typed NFD, name NFC");
    }

    #[test]
    fn semicolons_list_alternatives() {
        assert!(f("*.rs;*.md", "a.md"));
        assert!(f("*.rs; *.md ", "a.md"));
        assert!(f("*.rs;*.md", "a.rs"));
        assert!(!f("*.rs;*.md", "a.txt"));
        assert!(f("txt;;rs", "a.rs"));
    }

    #[test]
    fn empty_text_filters_nothing_and_selects_nothing() {
        for t in ["", " ", ";", " ; "] {
            let m = Matcher::new(t);
            assert!(m.is_empty(), "{t:?}");
            assert!(m.filters("a", false));
            assert!(!m.selects("a", false));
        }
    }

    #[test]
    fn selection_takes_files_and_a_trailing_slash_takes_folders() {
        let m = Matcher::new("*");
        assert!(m.selects("a.txt", false));
        assert!(!m.selects("dir", true));
        let m = Matcher::new("d*/");
        assert!(m.selects("docs", true));
        assert!(!m.selects("docs", false));
        assert!(!m.selects("a", true));
        let m = Matcher::new("*.rs;src/");
        assert!(m.selects("src", true) && m.selects("x.rs", false));
        assert!(!m.selects("srcfile", false));
    }

    #[test]
    fn the_filter_matches_folders_by_name_too() {
        let m = Matcher::new("rs");
        assert!(m.filters("rsdir", true));
        let m = Matcher::new("d/");
        assert!(m.filters("docs", true));
        assert!(!m.filters("d.txt", false));
    }
}
