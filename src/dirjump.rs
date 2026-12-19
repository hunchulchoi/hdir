//! The candidates of the folder jump and their order: favorites (with
//! labels), hdir's own visits ([`crate::frecency`]) and zoxide's database
//! ([`crate::zoxide`]), merged into one row per folder, and ranked against
//! what the user typed. Pure: no file IO, no clock, no external program.
//!
//! # Merging
//! Two spellings are one folder when [`crate::frecency::path_key_with`] says
//! so. The row keeps the first spelling seen (favorites, then hdir's own,
//! then zoxide's), the first label, and a flag for every source it is in.
//!
//! # Scores
//! hdir's scores and zoxide's are on different scales (each grows with how
//! much its own database holds). So each is divided by the best score of its
//! own source first: a source's favourite folder is 1.0 whatever the units
//! were. A folder known to both gets the larger of the two, not the sum
//! (with zoxide updating turned on a visit is in both databases: summing
//! would count it twice). A favorite gets [`FAVORITE_BONUS`] on top, so it
//! stays among the top rows without history, but a folder that is hot in a
//! source still stands above a favorite never used.
//!
//! # Order
//! - With text typed: the folder's own name (its last part) is what has to
//!   match (see [`crate::fuzzy::Scorer::score_tail_ranked`]; a label may
//!   match instead). Matches the name holds directly come before the ones
//!   only the parents' letters reach; then the fit of the match, in steps of
//!   [`FIT_STEP`] points (nucleo's scores for the same name in two parents
//!   differ by a few points: that must not decide); then the frecency; then
//!   the shorter path, then the path itself.
//! - With nothing typed: the frecency, then the path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::frecency::{Frecency, Rules, path_key_with};
use crate::fuzzy::{DIRECT_BAND, Query};
use crate::zoxide::Row;

/// What a favorite adds to its frecency (which is at most 1.0 per source).
pub const FAVORITE_BONUS: f64 = 0.5;

/// Two fits closer than this count as equal; frecency decides between them.
pub const FIT_STEP: u32 = 16;

/// The most rows [`Pool::rank`] gives.
pub const TOP: usize = 1000;

/// The most zoxide folders taken (the best by its own score).
pub const MAX_ZOXIDE: usize = 5000;

/// A source's scores are divided by its best score, but by at least this
/// (four visits within the hour): a history of one visit is thin, and its
/// only folder must not count as the best there is.
pub const MIN_TOP: f64 = 16.0;

/// Where a folder comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sources {
    pub favorite: bool,
    pub own: bool,
    pub zoxide: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub path: PathBuf,
    pub label: Option<String>,
    pub sources: Sources,
    own: f64,
    zox: f64,
    /// What is matched: the path with `/` between the parts.
    text: String,
}

impl Candidate {
    /// 0 to 1 (the best folder of a source), plus the favorite bonus.
    pub fn frecency(&self) -> f64 {
        let bonus = if self.sources.favorite {
            FAVORITE_BONUS
        } else {
            0.0
        };
        self.own.max(self.zox) + bonus
    }
}

#[derive(Debug, Clone)]
pub struct Pool {
    rules: Rules,
    cands: Vec<Candidate>,
    index: HashMap<String, usize>,
}

impl Pool {
    pub fn new(rules: Rules) -> Pool {
        Pool {
            rules,
            cands: Vec::new(),
            index: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.cands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cands.is_empty()
    }

    pub fn get(&self, i: usize) -> Option<&Candidate> {
        self.cands.get(i)
    }

    /// The row of `path`, if it is in.
    pub fn find(&self, path: &Path) -> Option<usize> {
        self.index.get(&path_key_with(path, self.rules)).copied()
    }

    /// The row of `path`, made when it is not there yet.
    fn upsert(&mut self, path: &Path, label: Option<&str>) -> usize {
        let key = path_key_with(path, self.rules);
        let i = match self.index.get(&key) {
            Some(&i) => i,
            None => {
                self.cands.push(Candidate {
                    path: path.to_path_buf(),
                    label: None,
                    sources: Sources::default(),
                    own: 0.0,
                    zox: 0.0,
                    text: match_text(path, self.rules),
                });
                self.index.insert(key, self.cands.len() - 1);
                self.cands.len() - 1
            }
        };
        let c = &mut self.cands[i];
        if c.label.is_none() {
            c.label = label.map(String::from);
        }
        i
    }

    /// Drop the rows `keep` says no to and number the rest again.
    fn retain(&mut self, keep: impl Fn(&Candidate) -> bool) {
        self.cands.retain(keep);
        self.index = self
            .cands
            .iter()
            .enumerate()
            .map(|(i, c)| (path_key_with(&c.path, self.rules), i))
            .collect();
    }

    pub fn add_favorites(&mut self, favorites: &[(PathBuf, Option<String>)]) {
        for (path, label) in favorites {
            let i = self.upsert(path, label.as_deref());
            self.cands[i].sources.favorite = true;
        }
    }

    pub fn add_own(&mut self, own: &Frecency, now: u64) {
        let top = own.top_score(now).max(MIN_TOP);
        for e in own.entries() {
            let i = self.upsert(&e.path, None);
            let c = &mut self.cands[i];
            c.sources.own = true;
            c.own = e.score(now) / top;
        }
    }

    /// Add (or, when asked again, replace) zoxide's rows.
    pub fn add_zoxide(&mut self, rows: &[Row]) {
        self.retain(|c| c.sources.favorite || c.sources.own);
        for c in &mut self.cands {
            c.sources.zoxide = false;
            c.zox = 0.0;
        }
        let mut best: Vec<&Row> = rows.iter().collect();
        best.sort_by(|a, b| b.score.total_cmp(&a.score));
        best.truncate(MAX_ZOXIDE);
        let top = best.first().map_or(0.0, |r| r.score).max(MIN_TOP);
        for r in best {
            let i = self.upsert(&r.path, None);
            let c = &mut self.cands[i];
            c.sources.zoxide = true;
            c.zox = r.score / top;
        }
    }

    /// Take hdir's own record of row `i` away. The row stays when a
    /// favorite or zoxide still has the folder. `false` when it had none.
    pub fn forget_own(&mut self, i: usize) -> bool {
        let Some(c) = self.cands.get_mut(i).filter(|c| c.sources.own) else {
            return false;
        };
        c.sources.own = false;
        c.own = 0.0;
        if !(c.sources.favorite || c.sources.zoxide) {
            self.retain(|c| c.sources.favorite || c.sources.own || c.sources.zoxide);
        }
        true
    }

    /// The rows to show for `query`, best first (at most [`TOP`]).
    pub fn rank(&self, query: &str) -> Vec<usize> {
        let q = Query::parse(query);
        let by_frecency = |a: &usize, b: &usize| {
            let (a, b) = (&self.cands[*a], &self.cands[*b]);
            b.frecency().total_cmp(&a.frecency())
        };
        if q.is_empty() {
            let mut all: Vec<usize> = (0..self.cands.len()).collect();
            all.sort_by(|a, b| {
                by_frecency(a, b).then_with(|| self.cands[*a].text.cmp(&self.cands[*b].text))
            });
            all.truncate(TOP);
            return all;
        }
        let exact = exact_word(query);
        let mut hits: Vec<(usize, u32, bool)> = crate::fuzzy::with_thread_scorer(|sc| {
            self.cands
                .iter()
                .enumerate()
                .filter_map(|(i, c)| {
                    let (head, tail) = split_name(&c.text);
                    let by_path = sc.score_tail_ranked(&q, head, tail);
                    let by_label = c
                        .label
                        .as_deref()
                        .and_then(|l| sc.score(&q, l))
                        .map(|s| s.saturating_add(DIRECT_BAND));
                    let is_exact = by_path.is_some() && exact.as_ref().is_some_and(|w| w.is(tail));
                    by_path.max(by_label).map(|s| (i, s, is_exact))
                })
                .collect()
        });
        hits.sort_by(|(a, sa, ea), (b, sb, eb)| {
            let (da, fa) = fit_class(*sa);
            let (db, fb) = fit_class(*sb);
            (db, eb, fb)
                .cmp(&(da, ea, fa))
                .then_with(|| by_frecency(a, b))
                .then_with(|| self.cands[*a].text.len().cmp(&self.cands[*b].text.len()))
                .then_with(|| self.cands[*a].text.cmp(&self.cands[*b].text))
        });
        hits.truncate(TOP);
        hits.into_iter().map(|(i, _, _)| i).collect()
    }
}

/// What the fit of a score is worth: direct or not, and which step of
/// [`FIT_STEP`] points.
pub(crate) fn fit_class(score: u32) -> (bool, u32) {
    (score >= DIRECT_BAND, (score & (DIRECT_BAND - 1)) / FIT_STEP)
}

/// A query that is one plain word: the name it asks for, whole.
struct ExactWord {
    word: String,
    ignore_case: bool,
}

impl ExactWord {
    fn is(&self, name: &str) -> bool {
        use unicode_normalization::UnicodeNormalization;
        let name: String = name.nfc().collect();
        if self.ignore_case {
            name.to_lowercase() == self.word
        } else {
            name == self.word
        }
    }
}

/// The query as an exact name, when it is one word with no search syntax.
/// Smart case, as the fuzzy match has it: a capital makes it exact in case.
fn exact_word(query: &str) -> Option<ExactWord> {
    use unicode_normalization::UnicodeNormalization;
    let q = query.trim();
    if q.is_empty() || q.chars().any(|c| c.is_whitespace() || "'^$!\\".contains(c)) {
        return None;
    }
    let word: String = q.nfc().collect();
    let ignore_case = !word.chars().any(char::is_uppercase);
    Some(ExactWord {
        word: if ignore_case {
            word.to_lowercase()
        } else {
            word
        },
        ignore_case,
    })
}

/// The path as matched: `/` between the parts on every system, no trailing
/// one.
fn match_text(path: &Path, rules: Rules) -> String {
    let mut s = path.to_string_lossy().into_owned();
    if rules.windows {
        s = s.replace('\\', "/");
    }
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s
}

/// `head` (with its slash) and the last part; a root has only a tail.
fn split_name(text: &str) -> (&str, &str) {
    match text.rfind('/') {
        Some(i) if i + 1 < text.len() => text.split_at(i + 1),
        _ => ("", text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_700_000_000;

    const UNIX: Rules = Rules {
        windows: false,
        fold_case: false,
        compose: false,
    };
    const WIN: Rules = Rules {
        windows: true,
        fold_case: true,
        compose: false,
    };
    const MAC: Rules = Rules {
        windows: false,
        fold_case: true,
        compose: true,
    };

    fn own(visits: &[(&str, usize)]) -> Frecency {
        let mut db = Frecency::default();
        for (p, n) in visits {
            for _ in 0..*n {
                db.visit(Path::new(p), T0);
            }
        }
        db
    }

    fn zrow(p: &str, s: f64) -> Row {
        Row {
            path: PathBuf::from(p),
            score: s,
        }
    }

    fn fav(p: &str, l: Option<&str>) -> (PathBuf, Option<String>) {
        (PathBuf::from(p), l.map(String::from))
    }

    fn pool(
        rules: Rules,
        favs: &[(PathBuf, Option<String>)],
        visits: &[(&str, usize)],
        zox: &[Row],
    ) -> Pool {
        let mut p = Pool::new(rules);
        p.add_favorites(favs);
        p.add_own(&own(visits), T0 + 10);
        p.add_zoxide(zox);
        p
    }

    fn order(p: &Pool, q: &str) -> Vec<String> {
        p.rank(q)
            .into_iter()
            .map(|i| p.get(i).unwrap().path.display().to_string())
            .collect()
    }

    #[test]
    fn dirjump_one_row_per_folder_with_every_source_and_the_first_label() {
        let p = pool(
            UNIX,
            &[fav("/w/proj", Some("일"))],
            &[("/w/proj/", 2), ("/w/other", 1)],
            &[zrow("/w/proj", 9.0), zrow("/w/zonly", 3.0)],
        );
        assert_eq!(p.len(), 3);
        let c = p.get(p.find(Path::new("/w/proj")).unwrap()).unwrap();
        assert_eq!(
            c.sources,
            Sources {
                favorite: true,
                own: true,
                zoxide: true
            }
        );
        assert_eq!(c.label.as_deref(), Some("일"));
        assert_eq!(c.path, Path::new("/w/proj"), "the favorite's spelling");
        let o = p.get(p.find(Path::new("/w/other")).unwrap()).unwrap();
        assert_eq!(
            o.sources,
            Sources {
                favorite: false,
                own: true,
                zoxide: false
            }
        );
        let z = p.get(p.find(Path::new("/w/zonly/")).unwrap()).unwrap();
        assert!(z.sources.zoxide && !z.sources.own && !z.sources.favorite);
        assert!(p.find(Path::new("/nope")).is_none());
    }

    #[test]
    fn dirjump_case_and_composition_merge_only_where_the_rules_say() {
        let nfc = "/자료/월간";
        let nfd: String = nfc.chars().flat_map(unicode_nfd).collect();
        let on_unix = pool(UNIX, &[], &[("/Work/Src", 1)], &[zrow("/work/src", 1.0)]);
        assert_eq!(on_unix.len(), 2, "Linux tells them apart");
        let on_mac = pool(MAC, &[], &[("/Work/Src", 1)], &[zrow("/work/src", 1.0)]);
        assert_eq!(on_mac.len(), 1);
        assert_eq!(on_mac.get(0).unwrap().path, Path::new("/Work/Src"));
        let hangul = pool(MAC, &[], &[(nfc, 1)], &[zrow(&nfd, 1.0)]);
        assert_eq!(hangul.len(), 1);
        let win = pool(
            WIN,
            &[fav("C:\\Work\\Src", None)],
            &[],
            &[zrow("c:/work/src/", 1.0)],
        );
        assert_eq!(win.len(), 1);
    }

    fn unicode_nfd(c: char) -> Vec<char> {
        use unicode_normalization::UnicodeNormalization;
        std::iter::once(c).nfd().collect()
    }

    #[test]
    fn dirjump_each_source_is_scaled_to_its_own_best_and_a_folder_in_two_is_not_summed() {
        let p = pool(
            UNIX,
            &[],
            &[("/o/top", 8), ("/o/half", 4)],
            &[
                zrow("/z/top", 5000.0),
                zrow("/z/half", 2500.0),
                zrow("/o/top", 5000.0),
            ],
        );
        let f = |s: &str| p.get(p.find(Path::new(s)).unwrap()).unwrap().frecency();
        assert!((f("/o/top") - 1.0).abs() < 1e-9, "max of the two, not 2.0");
        assert!((f("/z/top") - 1.0).abs() < 1e-9, "zoxide's best is 1.0 too");
        assert!((f("/o/half") - 0.5).abs() < 1e-9);
        assert!((f("/z/half") - 0.5).abs() < 1e-9);
    }

    #[test]
    fn dirjump_nothing_typed_lists_by_frecency_and_lifts_favorites_without_history() {
        let p = pool(
            UNIX,
            &[fav("/fav/new", Some("새 폴더")), fav("/fav/hot", None)],
            &[("/hot", 10), ("/warm", 3), ("/fav/hot", 10), ("/cool", 1)],
            &[],
        );
        // hot 1.0 (and /fav/hot 1.0 + bonus), warm 0.3, cool 0.1; /fav/new 0.5
        assert_eq!(
            order(&p, ""),
            ["/fav/hot", "/hot", "/fav/new", "/warm", "/cool"]
        );
        assert_eq!(order(&p, "   "), order(&p, ""), "blank is nothing typed");
    }

    #[test]
    fn dirjump_a_thin_history_does_not_outrank_zoxide_or_favorites() {
        // one visit is 4 points: against zoxide's 500 it is nothing
        let p = pool(
            UNIX,
            &[fav("/fav", None)],
            &[("/thin", 1)],
            &[zrow("/z/one", 500.0)],
        );
        assert_eq!(order(&p, ""), ["/z/one", "/fav", "/thin"]);
        // and the same the other way: zoxide with one low row
        let p = pool(UNIX, &[fav("/fav", None)], &[], &[zrow("/z/one", 2.0)]);
        assert_eq!(order(&p, ""), ["/fav", "/z/one"]);
        let f = |p: &Pool, s: &str| p.get(p.find(Path::new(s)).unwrap()).unwrap().frecency();
        assert!(f(&p, "/z/one") < 0.5, "{}", f(&p, "/z/one"));
    }

    #[test]
    fn dirjump_the_fit_is_counted_in_steps_and_direct_matches_are_a_class_of_their_own() {
        assert_eq!(FIT_STEP, 16);
        assert_eq!(fit_class(0), (false, 0));
        assert_eq!(fit_class(15), (false, 0));
        assert_eq!(fit_class(16), (false, 1));
        assert_eq!(fit_class(DIRECT_BAND + 15), (true, 0));
        assert_eq!(fit_class(DIRECT_BAND + 16), (true, 1));
        assert_eq!(fit_class(DIRECT_BAND + 47), (true, 2));
    }

    #[test]
    fn dirjump_with_equal_fit_and_frecency_the_shorter_path_comes_first() {
        let p = pool(UNIX, &[], &[("/aaaa/aaaa/docs", 1), ("/b/docs", 1)], &[]);
        assert_eq!(order(&p, "docs"), ["/b/docs", "/aaaa/aaaa/docs"]);
    }

    #[test]
    fn dirjump_ties_in_frecency_fall_back_to_the_path_so_the_order_is_stable() {
        let p = pool(UNIX, &[], &[("/b", 1), ("/a", 1), ("/c", 1)], &[]);
        assert_eq!(order(&p, ""), ["/a", "/b", "/c"]);
        assert_eq!(order(&p, ""), order(&p, ""));
    }

    #[test]
    fn dirjump_a_good_name_match_beats_a_weak_one_whatever_their_frecency() {
        let p = pool(UNIX, &[], &[("/w/s_r_c_extra", 50), ("/w/src", 1)], &[]);
        assert_eq!(order(&p, "src"), ["/w/src", "/w/s_r_c_extra"]);
    }

    #[test]
    fn dirjump_equally_good_name_matches_are_ordered_by_frecency() {
        let p = pool(
            UNIX,
            &[],
            &[("/a/docs", 1), ("/b/docs", 9), ("/long/er/parent/docs", 3)],
            &[zrow("/c/docs", 1.0)],
        );
        let got = order(&p, "docs");
        assert_eq!(got[0], "/b/docs", "{got:?}");
        assert_eq!(got.len(), 4);
    }

    #[test]
    fn dirjump_a_name_that_is_exactly_the_query_beats_a_longer_one_with_more_history() {
        let p = pool(
            UNIX,
            &[],
            &[("/c/srcs-old", 9), ("/a/src", 1), ("/b/SRC", 1)],
            &[],
        );
        let got = order(&p, "src");
        assert_eq!(got[2], "/c/srcs-old", "{got:?}");
        // a query with syntax or several words is not an exact name
        assert_eq!(order(&p, "src$").len(), 2);
        assert_eq!(order(&p, "src !old").len(), 2);
        // a capital asks for that case
        assert_eq!(order(&p, "SRC")[0], "/b/SRC");
    }

    #[test]
    fn dirjump_the_folders_own_name_must_match_not_only_a_parent() {
        let p = pool(
            UNIX,
            &[],
            &[("/a/src", 1), ("/a/src/inner", 1), ("/a/src/x/y", 1)],
            &[],
        );
        assert_eq!(order(&p, "src"), ["/a/src"]);
        // across the parent and the name
        assert_eq!(order(&p, "asrc"), ["/a/src"]);
        assert!(order(&p, "zzz").is_empty());
    }

    #[test]
    fn dirjump_a_negated_word_leaves_out_what_it_names() {
        let p = pool(UNIX, &[], &[("/old/proj", 1), ("/new/proj", 1)], &[]);
        assert_eq!(order(&p, "proj !old"), ["/new/proj"]);
    }

    #[test]
    fn dirjump_the_label_is_searched_and_counts_as_a_name_match() {
        let p = pool(
            UNIX,
            &[fav("/x/y", Some("회사 문서")), fav("/q/zzz", Some("집"))],
            &[("/x/other", 5)],
            &[],
        );
        assert_eq!(order(&p, "회사"), ["/x/y"]);
        assert_eq!(order(&p, "문서"), ["/x/y"]);
        assert_eq!(order(&p, "집"), ["/q/zzz"]);
        // the folder name works as it does without a label
        assert_eq!(order(&p, "other"), ["/x/other"]);
    }

    #[test]
    fn dirjump_windows_paths_are_matched_with_slashes() {
        let p = pool(
            WIN,
            &[fav("C:\\Users\\a\\Proj Notes", None)],
            &[("D:\\work\\proj", 2)],
            &[zrow("\\\\srv\\share\\proj", 3.0)],
        );
        let got = order(&p, "proj");
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(order(&p, "usersproj").len(), 1, "across the separator");
    }

    #[test]
    fn dirjump_decomposed_hangul_names_match_a_composed_query() {
        let nfd: String = "/자료/월간 보고서".chars().flat_map(unicode_nfd).collect();
        let p = pool(MAC, &[], &[(&nfd, 1)], &[]);
        assert_eq!(order(&p, "보고서").len(), 1);
        assert_eq!(order(&p, "월보").len(), 1);
    }

    #[test]
    fn dirjump_spaces_quotes_and_newlines_in_names_are_just_text() {
        let p = pool(
            UNIX,
            &[],
            &[("/a b/it's \"q\"", 1), ("/new\nline/x", 1)],
            &[],
        );
        assert_eq!(order(&p, "it's").len(), 1);
        assert_eq!(order(&p, "x").len(), 1);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn dirjump_the_answer_is_capped_and_zoxide_rows_are_the_best_of_its_list() {
        let rows: Vec<Row> = (0..MAX_ZOXIDE + 500)
            .map(|i| zrow(&format!("/z/d{i}"), (MAX_ZOXIDE + 500 - i) as f64))
            .collect();
        let mut p = Pool::new(UNIX);
        p.add_zoxide(&rows);
        assert_eq!(p.len(), MAX_ZOXIDE);
        assert!(p.find(Path::new("/z/d0")).is_some());
        assert!(
            p.find(Path::new(&format!("/z/d{}", MAX_ZOXIDE + 100)))
                .is_none()
        );
        assert_eq!(p.rank("").len(), TOP);
        assert!(p.rank("d").len() <= TOP);
        // asking again replaces, it does not add rows
        p.add_zoxide(&rows);
        assert_eq!(p.len(), MAX_ZOXIDE);
    }

    #[test]
    fn dirjump_forgetting_the_own_record_keeps_a_folder_others_know() {
        let mut p = pool(
            UNIX,
            &[fav("/both", None)],
            &[("/both", 3), ("/mine", 3), ("/zx", 1)],
            &[zrow("/zx", 2.0)],
        );
        let i = p.find(Path::new("/both")).unwrap();
        assert!(p.forget_own(i));
        let i = p.find(Path::new("/both")).unwrap();
        assert!(!p.get(i).unwrap().sources.own);
        assert!(!p.forget_own(i), "nothing left to forget");
        let i = p.find(Path::new("/mine")).unwrap();
        assert!(p.forget_own(i));
        assert!(p.find(Path::new("/mine")).is_none(), "only hdir had it");
        let i = p.find(Path::new("/zx")).unwrap();
        assert!(p.forget_own(i));
        assert!(p.find(Path::new("/zx")).is_some(), "zoxide still has it");
        assert_eq!(p.len(), 2);
        // the index still finds what is left, after rows moved
        assert!(p.find(Path::new("/both")).is_some());
    }
}
