//! Fuzzy matching (fzf-like), shared by the features that pick from a list.
//!
//! A [`Query`] is parsed once (nucleo's syntax: words are ANDed, `'exact`,
//! `^prefix`, `suffix$`, `!not`, `\ ` for a literal space); a [`Scorer`] (one
//! per thread: its matcher keeps a large scratch buffer) scores candidates
//! against it. Both the query and the candidate are composed (NFC) first, so
//! a name macOS stores decomposed matches a query typed composed. Case is
//! nucleo's smart case: a lowercase word ignores case, a word with a capital
//! insists on it. Positions count composed characters (grapheme clusters).
//!
//! A query with no word that has to match (empty, only `!` words, a lone `^`)
//! is no search: it scores nothing.

use nucleo_matcher::chars::{graphemes, is_upper_case, normalize, to_lower_case};
use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::borrow::Cow;
use unicode_normalization::UnicodeNormalization;

/// Composed (NFC); plain ASCII is left alone.
fn compose(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.nfc().collect())
    }
}

/// The most characters of a query that count: the rest is dropped (a word
/// of thousands of letters would overflow nucleo's 16-bit scores).
pub const MAX_QUERY_CHARS: usize = 256;

/// What [`Scorer::score_tail_ranked`] adds to a direct match: above every
/// score a match only the split rule admits can have (scores are below 2^24:
/// 256 characters of words, each atom a 16-bit score).
pub const DIRECT_BAND: u32 = 1 << 24;

/// A parsed query.
#[derive(Debug, Clone)]
pub struct Query {
    pattern: Pattern,
    /// Words that have to match (a `!word` only excludes).
    positive: usize,
}

impl Query {
    /// Parse `text`; what is past [`MAX_QUERY_CHARS`] characters is dropped.
    pub fn parse(text: &str) -> Query {
        let text = compose(text);
        let text = match text.char_indices().nth(MAX_QUERY_CHARS) {
            Some((at, _)) => &text[..at],
            None => &text[..],
        };
        let pattern = Pattern::parse(text, CaseMatching::Smart, Normalization::Smart);
        let positive = pattern.atoms.iter().filter(|a| !a.negative).count();
        Query { pattern, positive }
    }

    /// No word has to match: no search.
    pub fn is_empty(&self) -> bool {
        self.positive == 0
    }
}

/// Scores candidates. Not cheap to make (see [`with_thread_scorer`]).
pub struct Scorer {
    matcher: Matcher,
    chars: Vec<char>,
    tail_chars: Vec<char>,
    hits: Vec<u32>,
}

impl Scorer {
    pub fn new() -> Scorer {
        Scorer {
            matcher: Matcher::new(Config::DEFAULT.match_paths()),
            chars: Vec::new(),
            tail_chars: Vec::new(),
            hits: Vec::new(),
        }
    }

    /// The score of `text` (higher is better), None when it does not match
    /// (or the query is empty).
    pub fn score(&mut self, q: &Query, text: &str) -> Option<u32> {
        if q.is_empty() {
            return None;
        }
        let text = compose(text);
        let hay = Utf32Str::new(&text, &mut self.chars);
        q.pattern.score(hay, &mut self.matcher)
    }

    /// [`Scorer::score`] with the positions that matched: sorted, once each.
    pub fn indices(&mut self, q: &Query, text: &str) -> Option<(u32, Vec<u32>)> {
        if q.is_empty() {
            return None;
        }
        let text = compose(text);
        let hay = Utf32Str::new(&text, &mut self.chars);
        let mut at = Vec::new();
        let score = q.pattern.indices(hay, &mut self.matcher, &mut at)?;
        at.sort_unstable();
        at.dedup();
        Some((score, at))
    }

    /// The score of a whole relative path (`/` separated) with the file
    /// name counted twice: a query scores what it scores on the path plus
    /// what each of its words scores on the last part alone, so `app`
    /// puts `src/app.rs` before `application/x/y.txt` (nucleo's own path
    /// bonus prefers a match at the very start of the text). A path that
    /// matches only through its folders is still a match, with its path
    /// score. None when the path does not match.
    pub fn score_path(&mut self, q: &Query, path: &str) -> Option<u32> {
        if q.is_empty() {
            return None;
        }
        let whole = compose(path);
        let hay = Utf32Str::new(&whole, &mut self.chars);
        let score = q.pattern.score(hay, &mut self.matcher)?;
        let name = whole.rsplit_once('/').map_or(&*whole, |(_, n)| n);
        let name_hay = Utf32Str::new(name, &mut self.tail_chars);
        // each word on its own: `src app` still credits `app` in `src/app.rs`
        let in_name = q
            .pattern
            .atoms
            .iter()
            .filter(|a| !a.negative)
            .filter_map(|a| a.score(name_hay, &mut self.matcher))
            .fold(0u32, |sum, s| sum.saturating_add(u32::from(s)));
        Some(score.saturating_add(in_name))
    }

    /// The score of the candidate `head` + `tail`, where the match has to
    /// reach `tail`: a path whose last part is the thing picked (`head` is
    /// the part before it, with its separator). Without that, everything
    /// below a match would match through its parent.
    ///
    /// The rule: every word matches the whole text (a `!word` must not), and
    /// at least one word ends inside `tail`: the way nucleo aligned it, or,
    /// for a word that is not anchored, `tail` alone holds it. Where nucleo
    /// chose to align a plain word with the parents' letters, a word also
    /// counts when it splits in two: the end (two characters at least, or
    /// one non-ASCII character that starts the name) a run in `tail`, the
    /// start letters in the path before that run. A `'word` counts when it
    /// occurs anywhere with its end in `tail`. (So `src` finds `src/arc`:
    /// `s` above, `rc` in the name.)
    /// [`Scorer::score_tail`] as a rank to sort by: a match nucleo aligned
    /// into the name (or that the name alone holds) gets [`DIRECT_BAND`]
    /// added, one only the other alignments admit does not, so it ranks
    /// below every direct match of the same query, whatever the parents'
    /// letters scored.
    pub fn score_tail_ranked(&mut self, q: &Query, head: &str, tail: &str) -> Option<u32> {
        let (score, direct) = self.tail_match(q, head, tail)?;
        Some(score + if direct { DIRECT_BAND } else { 0 })
    }

    pub fn score_tail(&mut self, q: &Query, head: &str, tail: &str) -> Option<u32> {
        self.tail_match(q, head, tail).map(|(score, _)| score)
    }

    /// The score, and whether the match is a direct one.
    fn tail_match(&mut self, q: &Query, head: &str, tail: &str) -> Option<(u32, bool)> {
        if q.is_empty() {
            return None;
        }
        let (head, tail) = (compose(head), compose(tail));
        let whole = format!("{head}{tail}");
        let hay = Utf32Str::new(&whole, &mut self.chars);
        let score = q.pattern.score(hay, &mut self.matcher)?;
        let from = Utf32Str::new(&head, &mut self.tail_chars).len();
        let tail_hay = Utf32Str::new(&tail, &mut self.tail_chars);
        for atom in q.pattern.atoms.iter().filter(|a| !a.negative) {
            self.hits.clear();
            atom.indices(hay, &mut self.matcher, &mut self.hits)?;
            if self.hits.iter().any(|i| *i as usize >= from) {
                return Some((score, true));
            }
            let free = matches!(atom.kind, AtomKind::Fuzzy | AtomKind::Substring);
            if free && atom.score(tail_hay, &mut self.matcher).is_some() {
                return Some((score, true));
            }
        }
        // the other alignments, for the words nucleo placed above `tail`
        let (head_text, tail_text) = (head.as_ref(), tail.as_ref());
        for atom in q.pattern.atoms.iter().filter(|a| !a.negative) {
            if matches!(atom.kind, AtomKind::Fuzzy | AtomKind::Substring)
                && reaches_elsewhere(atom, head_text, tail_text)
            {
                return Some((score, false));
            }
        }
        None
    }
}

/// Can `atom` (a plain or `'` word, already known to match the whole
/// `head` + `tail`) end inside `tail` some other way than nucleo aligned it?
/// Case and accents follow nucleo's smart rules for the word.
fn reaches_elsewhere(atom: &Atom, head: &str, tail: &str) -> bool {
    let word: Vec<char> = atom.needle_text().chars().collect();
    let ignore_case = !word.iter().any(|c| is_upper_case(*c));
    let accents = word.iter().all(|c| normalize(*c) == *c);
    let fold = |c: char| {
        let c = if accents { normalize(c) } else { c };
        if ignore_case { to_lower_case(c) } else { c }
    };
    let head: Vec<char> = graphemes(head).map(fold).collect();
    let tail: Vec<char> = graphemes(tail).map(fold).collect();
    let from = head.len();
    let path: Vec<char> = head.into_iter().chain(tail.iter().copied()).collect();
    if word.is_empty() || word.len() > path.len() {
        return false;
    }
    if atom.kind == AtomKind::Substring {
        // any occurrence whose last character is in the name
        let first = (from + 1).saturating_sub(word.len());
        return path
            .windows(word.len())
            .skip(first)
            .any(|w| w == word.as_slice());
    }
    // `used[k]`: path characters the first `k` of the word take, greedily
    let mut used = vec![0usize; word.len() + 1];
    let mut at = 0;
    let mut matched = 0;
    for (k, c) in word.iter().enumerate() {
        match path[at..].iter().position(|p| p == c) {
            Some(i) => {
                at += i + 1;
                used[k + 1] = at;
                matched = k + 1;
            }
            None => break,
        }
    }
    (0..=matched).any(|k| {
        let end = &word[k..];
        let run = match end.len() {
            0 => return false,
            1 if !end[0].is_ascii() && tail.first() == Some(&end[0]) => Some(0),
            1 => None,
            n => tail.windows(n).position(|w| w == end),
        };
        run.is_some_and(|p| used[k] <= from + p)
    })
}

impl Default for Scorer {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    static SCORER: std::cell::RefCell<Scorer> = std::cell::RefCell::new(Scorer::new());
}

/// Run `f` with this thread's scorer, made on first use and kept: threads
/// that score a lot (a walk's) make one matcher each, not one per candidate.
pub fn with_thread_scorer<R>(f: impl FnOnce(&mut Scorer) -> R) -> R {
    SCORER.with_borrow_mut(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_normalization::UnicodeNormalization;

    fn score(q: &str, text: &str) -> Option<u32> {
        Scorer::new().score(&Query::parse(q), text)
    }

    /// The folder `path` (below the root, `/` separated) against `q`.
    fn hit(q: &str, path: &str) -> bool {
        let (head, tail) = match path.rfind('/') {
            Some(i) => path.split_at(i + 1),
            None => ("", path),
        };
        Scorer::new()
            .score_tail(&Query::parse(q), head, tail)
            .is_some()
    }

    #[test]
    fn fuzzy_words_are_anded_and_gaps_are_allowed() {
        assert!(score("hdsrc", "hdir/src").is_some());
        assert!(score("hd src", "hdir/src").is_some());
        assert!(score("src hd", "hdir/src").is_some(), "any order");
        assert!(score("hd src", "hdir/docs").is_none());
        assert!(score("zzz", "hdir/src").is_none());
    }

    #[test]
    fn fuzzy_syntax_is_nucleos_exact_prefix_suffix_not_and_escaped_space() {
        assert!(score("'ir/s", "hdir/src").is_some());
        assert!(score("'hsr", "hdir/src").is_none(), "exact has no gaps");
        assert!(score("^hd", "hdir/src").is_some());
        assert!(score("^src", "hdir/src").is_none());
        assert!(score("src$", "hdir/src").is_some());
        assert!(score("src$", "hdir/srcx").is_none());
        assert!(score("src !test", "a/src").is_some());
        assert!(score("src !test", "test/src").is_none());
        assert!(score("a\\ b", "x/a b").is_some());
        assert!(score("a\\ b", "x/ab").is_none(), "the space is literal");
    }

    #[test]
    fn fuzzy_case_is_smart_lowercase_ignores_and_capitals_insist() {
        assert!(score("src", "A/SRC").is_some());
        assert!(score("Src", "a/src").is_none());
        assert!(score("Src", "a/Src").is_some());
    }

    #[test]
    fn fuzzy_korean_matches_composed_and_decomposed_names_alike() {
        let composed = "자료/월간 보고서";
        let decomposed: String = composed.nfd().collect();
        assert_ne!(composed, decomposed);
        for q in ["보고서", "월보", "자월"] {
            let nfc_q: String = q.nfc().collect();
            let nfd_q: String = q.nfd().collect();
            for text in [composed, decomposed.as_str()] {
                for query in [&nfc_q, &nfd_q] {
                    assert!(score(query, text).is_some(), "{q:?} in {text:?}");
                }
            }
        }
        assert!(score("보서고", composed).is_none(), "order still counts");
    }

    #[test]
    fn fuzzy_a_closer_match_scores_higher() {
        let tight = score("src", "a/src").unwrap();
        let loose = score("src", "a/s-r-c").unwrap();
        assert!(tight > loose, "{tight} vs {loose}");
    }

    #[test]
    fn fuzzy_indices_are_sorted_and_count_composed_characters() {
        let (s, idx) = Scorer::new()
            .indices(&Query::parse("src"), "hdir/src")
            .unwrap();
        assert!(s > 0);
        assert_eq!(idx, [5, 6, 7]);
        let decomposed: String = "월간/보고서".nfd().collect();
        let (_, idx) = Scorer::new()
            .indices(&Query::parse("보고"), &decomposed)
            .unwrap();
        assert_eq!(idx, [3, 4], "a syllable is one position, composed or not");
    }

    #[test]
    fn fuzzy_empty_and_negation_only_queries_are_no_search() {
        for q in ["", "   ", "!", "^", "$", "!foo", "! !", "!foo !bar", "'"] {
            let parsed = Query::parse(q);
            assert!(parsed.is_empty(), "{q:?}");
            assert!(Scorer::new().score(&parsed, "hdir/src").is_none(), "{q:?}");
            assert!(Scorer::new().indices(&parsed, "hdir/src").is_none());
            assert!(!hit(q, "hdir/src"), "{q:?}");
        }
        assert!(!Query::parse("foo").is_empty());
        assert!(!Query::parse("!foo bar").is_empty());
    }

    #[test]
    fn fuzzy_copes_with_very_long_candidates_and_queries() {
        // far past any real path, and past the size the optimal matcher takes
        let long = "dir/".repeat(25_000);
        assert!(score("dirdir", &long).is_some());
        assert!(score("zzz", &long).is_none());
        let tail = format!("{long}needle");
        assert!(score("needle", &tail).is_some());
        let (_, idx) = Scorer::new()
            .indices(&Query::parse("needle"), &tail)
            .unwrap();
        assert_eq!(idx.len(), 6);
        // a pasted wall of text as the query
        let wall = "abc ".repeat(1_250);
        assert!(score(&wall, "hdir/src").is_none());
        assert!(!Query::parse(&wall).is_empty());
        // many words: the query is cut, the u32 sum of the rest holds
        let many = vec!["a"; 5_000].join(" ");
        assert!(score(&many, &"a".repeat(64)).is_some());
    }

    #[test]
    fn fuzzy_a_folder_matches_only_when_its_own_name_takes_part() {
        // the plain word: the folder, not what is under it
        assert!(hit("src", "src"));
        assert!(hit("src", "a/src"));
        assert!(hit("src", "a/src/src"), "its own name matches too");
        assert!(hit("src", "src/source"));
        assert!(!hit("src", "src/main"));
        assert!(!hit("src", "a/src/b/c"));
        // across the separator: the match ends in the folder's own name
        assert!(hit("hdsrc", "hdir/src"));
        assert!(!hit("hdsrc", "hdir/src/x"));
        assert!(!hit("hdsrc", "hdir/docs"));
        assert!(hit("hd src", "hdir/src"));
        assert!(!hit("hd src", "hdir/src/x"));
        assert!(!hit("hd src", "hdir/docs"));
        // anchors
        assert!(hit("^hd", "hdir"));
        assert!(!hit("^hd", "hdir/src"));
        assert!(!hit("^hd", "a/hdir"));
        assert!(hit("^hd src", "hdir/src"));
        assert!(!hit("^hd src", "hdir/src/x"));
        assert!(hit("src$", "a/src"));
        assert!(!hit("src$", "a/src/x"));
        assert!(hit("'src", "a/xsrc"));
        assert!(!hit("'src", "a/src/x"));
        assert!(hit("b/x$", "a/b/x"));
        // negation: it narrows, it never lets the folder in
        assert!(hit("src !test", "a/src"));
        assert!(!hit("src !test", "test/src"));
        assert!(!hit("src !test", "src/test"));
        assert!(!hit("!test", "a/src"));
        // Korean, the way macOS stores it
        let nfd: String = "자료/문서".nfd().collect();
        assert!(hit("문서", &nfd));
        assert!(hit("자문", &nfd));
        assert!(!hit("자문", &format!("{nfd}/x")));
    }

    #[test]
    fn fuzzy_a_folder_in_a_folder_of_the_same_name_is_not_lost_to_the_first() {
        // whichever copy nucleo aligns the word with, the inner one is a hit
        for q in ["foo", "'foo", "oo$"] {
            assert!(hit(q, "foo/foo"), "{q}");
        }
        // an anchored word is where it is anchored: the path starts with foo
        // through the parent, so only the parent is that hit
        assert!(hit("^foo", "foo"));
        assert!(!hit("^foo", "foo/foo"));
        // a lone backslash is a backslash to look for
        assert!(!Query::parse("\\").is_empty());
        assert!(!hit("foo", "foo/bar"));
    }

    #[test]
    fn path_score_prefers_a_match_in_the_file_name() {
        let mut sc = Scorer::new();
        let q = Query::parse("app");
        let name = sc.score_path(&q, "src/app.rs").unwrap();
        let folder = sc.score_path(&q, "application/x/y.txt").unwrap();
        assert!(name > folder, "{name} vs {folder}");
        // the same holds when the name match is deep and the other is a
        // shorter path
        let deep = sc.score_path(&q, "a/b/c/d/e/app.rs").unwrap();
        assert!(deep > sc.score_path(&q, "app/x").unwrap());
        // a name that matches better beats one that only contains it
        let exact = sc.score_path(&q, "x/app").unwrap();
        let loose = sc.score_path(&q, "x/a-p-p").unwrap();
        assert!(exact > loose);
    }

    #[test]
    fn path_score_counts_every_word_that_the_file_name_holds() {
        let mut sc = Scorer::new();
        let q = Query::parse("src app");
        // `src` is in the folder, `app` in the name: the name still counts
        let plain = sc.score(&q, "src/app.rs").unwrap();
        let ranked = sc.score_path(&q, "src/app.rs").unwrap();
        assert!(ranked > plain, "{ranked} vs {plain}");
        // the bonus is the sum of what each word scores in the name
        let app = sc.score_path(&Query::parse("app"), "app.rs").unwrap()
            - sc.score(&Query::parse("app"), "app.rs").unwrap();
        assert_eq!(ranked - plain, app);
        // a word the name lacks adds nothing, one it has adds its own
        let both =
            sc.score_path(&q, "x/src_app.rs").unwrap() - sc.score(&q, "x/src_app.rs").unwrap();
        assert!(both > ranked - plain, "{both}");
        // negated words give no bonus
        let q = Query::parse("app !zzz");
        assert!(sc.score_path(&q, "a/app.rs").unwrap() > sc.score(&q, "a/app.rs").unwrap());
    }

    #[test]
    fn path_score_without_a_name_match_is_the_path_score() {
        let mut sc = Scorer::new();
        let q = Query::parse("srcmain");
        let path = "src/main.rs";
        assert!(sc.score(&q, path).is_some(), "matches through the folder");
        assert_eq!(sc.score_path(&q, path), sc.score(&q, path));
        assert!(sc.score_path(&q, "src/other.rs").is_none());
        // a path with no folder is all name
        let q = Query::parse("main");
        assert!(sc.score_path(&q, "main.rs") > sc.score(&q, "main.rs"));
    }

    #[test]
    fn path_score_is_blind_to_composition_and_empty_queries_score_nothing() {
        let mut sc = Scorer::new();
        let nfd: String = "자료/월간 보고서.txt".nfd().collect();
        let nfc: String = nfd.nfc().collect();
        let q = Query::parse("보고서");
        assert!(sc.score_path(&q, &nfd).is_some());
        assert_eq!(sc.score_path(&q, &nfd), sc.score_path(&q, &nfc));
        assert!(
            sc.score_path(&q, &nfc) > sc.score(&q, &nfc),
            "the name counts"
        );
        for q in ["", "!x", "^"] {
            assert!(sc.score_path(&Query::parse(q), "a/b").is_none(), "{q:?}");
        }
        // a negated word excludes whole paths
        let q = Query::parse("app !test");
        assert!(sc.score_path(&q, "src/app.rs").is_some());
        assert!(sc.score_path(&q, "test/app.rs").is_none());
        assert!(sc.score_path(&q, "src/app_test.rs").is_none());
    }

    #[test]
    fn fuzzy_a_match_aligned_to_the_parent_still_finds_the_folder_with_the_name() {
        // nucleo aligns the word with the parent's letters; the folder's own
        // name holds the end of it, so it is a hit
        assert!(hit("hdsrc", "hdir/src/src"));
        assert!(hit("hdsrc", "hdir/src/old-src"));
        assert!(hit("comfoo", "java/com/foo/foo"));
        assert!(hit("docsapi", "docs/api/v2-api"));
        assert!(hit("'a/b", "a/b/a/b"));
        let nfd: String = "자료/문서/문서".nfd().collect();
        assert!(hit("자문", &nfd));
        assert!(hit("자문", "자료/문서/문서"));
        // case is the word's, as in the main match
        assert!(hit("hdSrc", "hdir/Src/Src"));
        assert!(!hit("hdSrc", "hdir/src/src"));
        // and nothing is let in by it that was not before
        assert!(!hit("src", "src/cache"));
        assert!(!hit("src", "src/lib"));
        assert!(!hit("src", "src/c"), "one ASCII letter is no name part");
        assert!(!hit("hdsrc", "hdir/src/lib"));
        assert!(!hit("'a/b", "a/b/c"));
        assert!(
            !hit("자문", "자료/문서/x문"),
            "a lone syllable must start the name"
        );
        assert!(!hit("src !old", "src/src-old"));
        // a known false positive: the end of the word inside any child name
        assert!(hit("src", "src/arc"), "s from the parent, `rc` in the name");
    }

    #[test]
    fn fuzzy_a_query_is_cut_at_a_limit_so_scores_cannot_overflow() {
        assert_eq!(MAX_QUERY_CHARS, 256);
        let word = "a".repeat(3_000);
        // cut to 256 letters: found where the whole 3000 never could be
        assert!(score(&word, &"a".repeat(256)).is_some());
        assert!(
            score(&word, &"a".repeat(3_000)).is_some(),
            "no overflow panic"
        );
        assert!(!Query::parse(&word).is_empty());
        // the cut is by characters, not bytes
        let korean = "가".repeat(1_000);
        assert!(score(&korean, &"가".repeat(256)).is_some());
        assert!(score(&korean, &"가".repeat(255)).is_none());
    }

    #[test]
    fn fuzzy_a_match_only_the_split_rule_admits_ranks_below_every_direct_match() {
        let ranked = |q: &str, path: &str| {
            let (head, tail) = path.rsplit_once('/').map_or(("", path), |(h, t)| (h, t));
            let head = if head.is_empty() {
                String::new()
            } else {
                format!("{head}/")
            };
            Scorer::new().score_tail_ranked(&Query::parse(q), &head, tail)
        };
        // the parent's whole score would put the first above the second
        let split = ranked("test", "x/test/a/b/static").unwrap();
        let direct = ranked("test", "x/mytest").unwrap();
        let weak = ranked("test", "x/t-e-s-t").unwrap();
        assert!(
            split < weak && weak < direct + DIRECT_BAND,
            "{split} {weak} {direct}"
        );
        assert!(split < DIRECT_BAND && direct >= DIRECT_BAND && weak >= DIRECT_BAND);
        // what score_tail says is as it was
        let plain = Scorer::new()
            .score_tail(&Query::parse("test"), "x/", "mytest")
            .unwrap();
        assert_eq!(plain + DIRECT_BAND, direct);
    }

    #[test]
    fn fuzzy_each_thread_has_its_own_scorer_and_keeps_it() {
        let here = |_: ()| with_thread_scorer(|s| std::ptr::from_ref(s) as usize);
        let a = here(());
        assert_eq!(a, here(()), "reused on a thread");
        let other = std::thread::spawn(move || here(())).join().unwrap();
        assert_ne!(a, other);
        let q = Query::parse("src");
        assert!(with_thread_scorer(|s| s.score(&q, "a/src")).is_some());
    }
}
