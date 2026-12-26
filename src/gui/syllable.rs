//! The first Hangul letter typed into a window on macOS (HDIR-416).
//!
//! The Korean input method hands the first letter over as text instead of
//! composing it. winit takes that for a plain key, and the input method begins
//! with the second letter: 한글 comes as the key `ㅎ`, then `ㅏ`, `ㄴ` and `글`
//! composed. What is left out is kept here and joined with what follows, until
//! the input method makes syllables of its own.

use crate::hangul;

/// A key that did not come through the input method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plain {
    /// A Hangul letter, in its compatibility form.
    Jamo(char),
    Backspace,
    /// Shift and the like, held for the next letter.
    Modifier,
    Other,
}

/// The letter that is not finished yet.
#[derive(Debug, Default)]
pub struct Loose(Option<char>);

impl Loose {
    /// `key` was pressed where text is typed: what is finished by it, to be
    /// typed first, and whether the key itself is kept.
    pub fn key(&mut self, key: Plain) -> (String, bool) {
        match key {
            Plain::Modifier => (String::new(), false),
            Plain::Other => (self.take(), false),
            Plain::Backspace => {
                let had = self.0.is_some();
                self.0 = self.0.and_then(|c| hangul::split(c).0);
                (String::new(), had)
            }
            Plain::Jamo(c) => {
                let (done, open) = add(self.0, c);
                self.0 = open.or(Some(c));
                // (one that does not join is not lost: it is the open one)
                (done.map(String::from).unwrap_or_default(), true)
            }
        }
    }

    /// The input method is done with `text`: what is finished of it.
    pub fn commit(&mut self, text: &str) -> String {
        let mut out = String::new();
        for c in text.chars() {
            let had = self.0.is_some();
            let (done, open) = add(self.0, c);
            out.extend(done);
            self.0 = open;
            // what the input method made is whole
            if !had || open.is_none() {
                out.push(c);
            }
        }
        out
    }

    /// What to show as being composed while the input method has `made`.
    pub fn shown(&self, made: &str) -> String {
        let mut next = Loose(self.0);
        next.commit(made) + &next.take()
    }

    /// What there is is finished ("" for nothing).
    pub fn take(&mut self) -> String {
        self.0.take().map(String::from).unwrap_or_default()
    }
}

/// `c` behind the letter that is `open`: what is finished by it, and the
/// letter it is part of now; `None` for that where it stands alone.
fn add(open: Option<char>, c: char) -> (Option<char>, Option<char>) {
    let Some(a) = open else {
        return (None, None);
    };
    if let Some(joined) = hangul::join(a, c) {
        return (None, Some(joined));
    }
    // a vowel takes the consonant before it along: 한 and ㅏ are 하나
    if let (Some(rest), last) = hangul::split(a)
        && let Some(next) = hangul::join(last, c)
        && !hangul::is_vowel(last)
    {
        return (Some(rest), Some(next));
    }
    (Some(a), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a window hears: `k…` a plain key (`<` Backspace, `^` Shift), `p…`
    /// being composed, `c…` done.
    fn typed(events: &[&str]) -> (String, String) {
        let (mut loose, mut text, mut shown) = (Loose::default(), String::new(), String::new());
        for e in events {
            let (kind, what) = e.split_at(1);
            match kind {
                "k" => {
                    let c = what.chars().next().unwrap();
                    let key = match c {
                        '<' => Plain::Backspace,
                        '^' => Plain::Modifier,
                        c if hangul::is_hangul(c) => Plain::Jamo(c),
                        _ => Plain::Other,
                    };
                    let (done, kept) = loose.key(key);
                    text += &done;
                    match key {
                        _ if kept => {}
                        Plain::Backspace => drop(text.pop()),
                        Plain::Modifier => {}
                        _ => text.push(c),
                    }
                    shown = loose.shown("");
                }
                "p" => shown = loose.shown(what),
                _ => {
                    text += &loose.commit(what);
                    shown = loose.shown("");
                }
            }
        }
        (text, shown)
    }

    #[track_caller]
    fn gives(events: &[&str], text: &str, shown: &str) {
        let (t, s) = typed(events);
        assert_eq!((t.as_str(), s.as_str()), (text, shown), "{events:?}");
    }

    /// Recorded on macOS 27 (winit 0.30.13), the Korean 2-set input source.
    #[test]
    fn the_first_letter_joins_what_the_input_method_makes_without_it() {
        let han = [
            "kㅎ", "pㅏ", "pㅏ", "p", "cㅏ", "p", "pㄴ", "pㄴ", "p", "cㄴ",
        ];
        gives(&han[..1], "", "ㅎ");
        gives(&han[..2], "", "하");
        gives(&han[..6], "", "하");
        gives(&han[..7], "", "한");
        gives(&han, "", "한");
        let mut all = han.to_vec();
        all.extend(["p", "pㄱ"]);
        gives(&all, "", "한ㄱ");
        all.push("p그");
        gives(&all, "", "한그");
        all.extend(["p글", "p", "c글"]);
        gives(&all, "한글", "");
        all.extend(["p", "k\r"]);
        gives(&all, "한글\r", "");

        let hana = [
            "kㅎ", "pㅏ", "p", "cㅏ", "p", "pㄴ", "p나", "p", "c나", "k\r",
        ];
        gives(&hana[..6], "", "한");
        gives(&hana[..7], "", "하나");
        gives(&hana, "하나\r", "");

        let space = [
            "kㅎ", "pㅏ", "pㅏ ", "p", "cㅏ ", "p", "pㅎ", "p하", "p", "c하",
        ];
        gives(&space[..5], "하 ", "");
        gives(&space, "하 하", "");

        let wa = [
            "kㅇ", "pㅗ", "pㅘ", "p", "cㅘ", "p", "pㄴ", "p", "cㄴ", "p", "pㅈ",
        ];
        gives(&wa[..2], "", "오");
        gives(&wa[..3], "", "와");
        gives(&wa[..9], "", "완");
        // as anywhere: it moves on to the next syllable with a vowel
        gives(&wa, "", "왅");
        let mut all = wa.to_vec();
        all.extend(["p자", "p", "c자"]);
        gives(&all, "완자", "");
    }

    #[test]
    fn a_letter_alone_is_typed_by_the_key_after_it() {
        gives(&["kㅁ"], "", "ㅁ");
        gives(&["kㅁ", "k\r"], "ㅁ\r", "");
        gives(&["kㅋ", "pㅋ", "p", "cㅋ", "pㅋ", "cㅋ"], "ㅋㅋㅋ", "");
        gives(&["ka", "pㅎ", "p하", "c하"], "a하", "");
        gives(&["cㅏ"], "ㅏ", "");
        let mut loose = Loose::default();
        assert_eq!(loose.key(Plain::Jamo('ㅎ')), (String::new(), true));
        assert_eq!(loose.take(), "ㅎ");
        assert_eq!(loose.take(), "");
    }

    #[test]
    fn shift_is_no_end_and_backspace_takes_one_letter_off() {
        gives(
            &["kㅇ", "pㅣ", "cㅣ", "k^", "pㅆ", "cㅆ", "k\r"],
            "있\r",
            "",
        );
        let han = ["kㅎ", "pㅏ", "cㅏ", "pㄴ", "cㄴ", "k<", "k<", "k<", "k<"];
        gives(&han[..6], "", "하");
        gives(&han[..7], "", "ㅎ");
        gives(&han[..8], "", "");
        // the next one is not for the letter: it is gone
        assert_eq!(
            Loose::default().key(Plain::Backspace),
            (String::new(), false)
        );
        gives(&["ka", "kㅎ", "k<", "k<"], "", "");
        gives(
            &["kㅎ", "pㅏ", "cㅏ", "k<", "pㅗ", "cㅗ", "k\r"],
            "호\r",
            "",
        );
    }

    /// Where the input method composes nothing at all, every letter is a key.
    #[test]
    fn letters_that_all_come_as_keys_are_syllables_too() {
        let keys = |s: &str| -> Vec<String> { s.chars().map(|c| format!("k{c}")).collect() };
        for (typed, text) in [
            ("ㅎㅏㄴㄱㅡㄹ ", "한글 "),
            ("ㅎㅏㄴㅏ ", "하나 "),
            ("ㅇㅏㄴㅎㅏ ", "안하 "),
            ("ㄱㅏㅂㅅㅣ ", "갑시 "),
            ("ㄲㅗㅊ ", "꽃 "),
        ] {
            let k = keys(typed);
            let k: Vec<&str> = k.iter().map(String::as_str).collect();
            gives(&k, text, "");
        }
    }
}
