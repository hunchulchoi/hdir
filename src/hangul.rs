//! Hangul arriving from the keyboard (HDIR-274): what it is, and the Latin
//! letter on the key of a two-set (두벌식) jamo. What is done with it is the
//! app's business (`app/hangul_glue.rs`).

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The compatibility jamo (U+3131..U+3163) a single key types, by Latin key.
const TWO_SET: [(char, char); 33] = [
    ('ㅂ', 'q'),
    ('ㅈ', 'w'),
    ('ㄷ', 'e'),
    ('ㄱ', 'r'),
    ('ㅅ', 't'),
    ('ㅛ', 'y'),
    ('ㅕ', 'u'),
    ('ㅑ', 'i'),
    ('ㅐ', 'o'),
    ('ㅔ', 'p'),
    ('ㅁ', 'a'),
    ('ㄴ', 's'),
    ('ㅇ', 'd'),
    ('ㄹ', 'f'),
    ('ㅎ', 'g'),
    ('ㅗ', 'h'),
    ('ㅓ', 'j'),
    ('ㅏ', 'k'),
    ('ㅣ', 'l'),
    ('ㅋ', 'z'),
    ('ㅌ', 'x'),
    ('ㅊ', 'c'),
    ('ㅍ', 'v'),
    ('ㅠ', 'b'),
    ('ㅜ', 'n'),
    ('ㅡ', 'm'),
    ('ㅃ', 'Q'),
    ('ㅉ', 'W'),
    ('ㄸ', 'E'),
    ('ㄲ', 'R'),
    ('ㅆ', 'T'),
    ('ㅒ', 'O'),
    ('ㅖ', 'P'),
];

// the parts of a syllable, in the order of their numbers in Unicode
const LEAD: &str = "ㄱㄲㄴㄷㄸㄹㅁㅂㅃㅅㅆㅇㅈㅉㅊㅋㅌㅍㅎ";
const VOWEL: &str = "ㅏㅐㅑㅒㅓㅔㅕㅖㅗㅘㅙㅚㅛㅜㅝㅞㅟㅠㅡㅢㅣ";
const TAIL: &str = "ㄱㄲㄳㄴㄵㄶㄷㄹㄺㄻㄼㄽㄾㄿㅀㅁㅂㅄㅅㅆㅇㅈㅊㅋㅌㅍㅎ";

/// Vowels and final consonants typed with two keys: both, and what they make.
const PAIRS: [&str; 18] = [
    "ㅗㅏㅘ",
    "ㅗㅐㅙ",
    "ㅗㅣㅚ",
    "ㅜㅓㅝ",
    "ㅜㅔㅞ",
    "ㅜㅣㅟ",
    "ㅡㅣㅢ",
    "ㄱㅅㄳ",
    "ㄴㅈㄵ",
    "ㄴㅎㄶ",
    "ㄹㄱㄺ",
    "ㄹㅁㄻ",
    "ㄹㅂㄼ",
    "ㄹㅅㄽ",
    "ㄹㅌㄾ",
    "ㄹㅍㄿ",
    "ㄹㅎㅀ",
    "ㅂㅅㅄ",
];

pub fn is_vowel(c: char) -> bool {
    VOWEL.contains(c)
}

/// `a`, a syllable or a jamo, with the jamo `b` typed behind it, as one
/// letter; `None` where `b` begins the next one.
pub fn join(a: char, b: char) -> Option<char> {
    if let Some((lead, vowel, tail)) = parts(a) {
        return match tail {
            None if is_vowel(b) => syllable(lead, pair(vowel, b)?, None),
            None => syllable(lead, vowel, Some(b)),
            Some(tail) => syllable(lead, vowel, Some(pair(tail, b)?)),
        };
    }
    if is_vowel(a) {
        return pair(a, b).filter(|_| is_vowel(b));
    }
    // (two consonants are not joined by the keyboard either)
    syllable(a, b, None)
}

/// `c` as it was before the jamo typed last, and that jamo: 한 is 하 and ㄴ.
pub fn split(c: char) -> (Option<char>, char) {
    let Some((lead, vowel, tail)) = parts(c) else {
        return match unpair(c).filter(|_| is_vowel(c)) {
            Some((a, b)) => (Some(a), b),
            None => (None, c),
        };
    };
    let last = tail.unwrap_or(vowel);
    let (rest, last) = match unpair(last) {
        Some((a, b)) => (Some(a), b),
        None => (None, last),
    };
    let before = match (tail, rest) {
        (Some(_), rest) => syllable(lead, vowel, rest),
        (None, Some(vowel)) => syllable(lead, vowel, None),
        (None, None) => Some(lead),
    };
    (before, last)
}

fn pair(a: char, b: char) -> Option<char> {
    let made = PAIRS
        .iter()
        .find(|p| p.starts_with([a]) && p.chars().nth(1) == Some(b));
    made.and_then(|p| p.chars().last())
}

fn unpair(c: char) -> Option<(char, char)> {
    let mut made = PAIRS.iter().find(|p| p.ends_with(c))?.chars();
    made.next().zip(made.next())
}

/// The first consonant, the vowel and the last consonant of a syllable.
fn parts(c: char) -> Option<(char, char, Option<char>)> {
    let n = u32::from(c)
        .checked_sub(0xAC00)
        .filter(|n| *n < 19 * 21 * 28)? as usize;
    let tail = (n % 28).checked_sub(1).and_then(|t| TAIL.chars().nth(t));
    let lead = LEAD.chars().nth(n / 28 / 21)?;
    Some((lead, VOWEL.chars().nth(n / 28 % 21)?, tail))
}

fn syllable(lead: char, vowel: char, tail: Option<char>) -> Option<char> {
    let nth = |s: &str, c: char| s.chars().position(|x| x == c);
    let tail = tail.map_or(Some(0), |t| nth(TAIL, t).map(|n| n + 1))?;
    let n = (nth(LEAD, lead)? * 21 + nth(VOWEL, vowel)?) * 28 + tail;
    char::from_u32(0xAC00 + n as u32)
}

/// The conjoining (U+1100, U+1161, U+11A8) and half-width (U+FFA1) forms
/// as the compatibility jamo; anything else unchanged.
pub fn compatibility(c: char) -> char {
    let n = u32::from(c);
    let nth = |s: &str, first: u32| s.chars().nth((n - first) as usize);
    let shift = |to: u32, first: u32| char::from_u32(to + (n - first));
    match n {
        0x1100..=0x1112 => nth(LEAD, 0x1100),
        0x1161..=0x1175 => nth(VOWEL, 0x1161),
        0x11A8..=0x11C2 => nth(TAIL, 0x11A8),
        0xFFA1..=0xFFBE => shift(0x3131, 0xFFA1),
        // the half-width vowels come in four runs of six (the last of three)
        0xFFC2..=0xFFC7 => shift(0x314F, 0xFFC2),
        0xFFCA..=0xFFCF => shift(0x3155, 0xFFCA),
        0xFFD2..=0xFFD7 => shift(0x315B, 0xFFD2),
        0xFFDA..=0xFFDC => shift(0x3161, 0xFFDA),
        _ => None,
    }
    .unwrap_or(c)
}

/// The Latin letter on the key that types the jamo `c`; a capital for the
/// jamo typed with Shift. `None` for everything else: a composed syllable or
/// compound jamo is more than one key, so it is not taken apart.
pub fn latin(c: char) -> Option<char> {
    let c = compatibility(c);
    TWO_SET.iter().find(|(j, _)| *j == c).map(|(_, l)| *l)
}

/// A Hangul syllable or jamo, of any block (the fillers are not).
pub fn is_hangul(c: char) -> bool {
    matches!(
        u32::from(c),
        0x1100..=0x11FF
            | 0x3131..=0x3163
            | 0x3165..=0x318E
            | 0xA960..=0xA97C
            | 0xAC00..=0xD7A3
            | 0xD7B0..=0xD7FB
            | 0xFFA1..=0xFFDC
    )
}

/// `key` with its jamo as the Latin letter (capital when Shift is reported).
pub fn as_latin(key: &KeyEvent) -> Option<KeyEvent> {
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    let mut l = latin(c)?;
    // the keyboard protocol reports the unshifted jamo and Shift
    if key.modifiers.contains(KeyModifiers::SHIFT) {
        l = l.to_ascii_uppercase();
    }
    Some(KeyEvent {
        code: KeyCode::Char(l),
        ..*key
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jamo_join_to_a_syllable_and_come_off_again_one_key_at_a_time() {
        for word in [
            "ㅎㅏㄴ한",
            "ㅇㅗㅏ와",
            "ㅇㅏㄴㅎ않",
            "ㄱㅏㅂㅅ값",
            "ㅇㅡㅣㄴ읜",
            "ㄲㅗㅊ꽃",
        ] {
            let mut keys: Vec<char> = word.chars().collect();
            let whole = keys.pop().unwrap();
            let mut steps = vec![keys[0]];
            for &k in &keys[1..] {
                let next = join(steps[steps.len() - 1], k);
                steps.push(next.unwrap_or_else(|| panic!("{word}: {steps:?} {k}")));
            }
            assert_eq!(steps.pop(), Some(whole), "{word}");
            let mut left = whole;
            while let (Some(before), last) = split(left) {
                assert_eq!(Some(last), keys.pop(), "{word}");
                assert_eq!(Some(before), steps.pop(), "{word}");
                left = before;
            }
            assert_eq!(split(left), (None, keys[0]), "{word}");
        }
        // an input method gives ㅘ at once
        assert_eq!(join('ㅇ', 'ㅘ'), Some('와'));
        assert_eq!(join('ㅗ', 'ㅏ'), Some('ㅘ'), "without a consonant too");
        for (a, b) in [
            ('ㅋ', 'ㅋ'),
            ('ㄱ', 'ㅅ'),
            ('ㅏ', 'ㄴ'),
            ('하', 'ㄸ'),
            ('한', 'ㅏ'),
            ('한', 'ㄱ'),
            ('않', 'ㅎ'),
            ('와', 'ㅣ'),
            ('ㅎ', '하'),
            ('a', 'ㅏ'),
            ('ㅎ', 'a'),
        ] {
            assert_eq!(join(a, b), None, "{a}{b}");
        }
        assert_eq!(split('a'), (None, 'a'));
    }

    /// Latin letter, then the jamo on that key.
    const PLAIN: [(char, char); 26] = [
        ('q', 'ㅂ'),
        ('w', 'ㅈ'),
        ('e', 'ㄷ'),
        ('r', 'ㄱ'),
        ('t', 'ㅅ'),
        ('y', 'ㅛ'),
        ('u', 'ㅕ'),
        ('i', 'ㅑ'),
        ('o', 'ㅐ'),
        ('p', 'ㅔ'),
        ('a', 'ㅁ'),
        ('s', 'ㄴ'),
        ('d', 'ㅇ'),
        ('f', 'ㄹ'),
        ('g', 'ㅎ'),
        ('h', 'ㅗ'),
        ('j', 'ㅓ'),
        ('k', 'ㅏ'),
        ('l', 'ㅣ'),
        ('z', 'ㅋ'),
        ('x', 'ㅌ'),
        ('c', 'ㅊ'),
        ('v', 'ㅍ'),
        ('b', 'ㅠ'),
        ('n', 'ㅜ'),
        ('m', 'ㅡ'),
    ];
    const SHIFTED: [(char, char); 7] = [
        ('Q', 'ㅃ'),
        ('W', 'ㅉ'),
        ('E', 'ㄸ'),
        ('R', 'ㄲ'),
        ('T', 'ㅆ'),
        ('O', 'ㅒ'),
        ('P', 'ㅖ'),
    ];

    #[test]
    fn every_jamo_of_the_two_set_layout_is_its_latin_key() {
        for (l, j) in PLAIN.into_iter().chain(SHIFTED) {
            assert_eq!(latin(j), Some(l), "{j}");
        }
    }

    #[test]
    fn every_letter_has_exactly_one_compatibility_jamo() {
        let found: Vec<char> = ('\u{3131}'..='\u{3163}').filter_map(latin).collect();
        for l in ('a'..='z').chain(SHIFTED.map(|(l, _)| l)) {
            assert_eq!(found.iter().filter(|&&c| c == l).count(), 1, "{l}");
        }
        assert_eq!(found.len(), 33);
    }

    #[test]
    fn conjoining_and_half_width_jamo_count_too() {
        for (j, l) in [
            ('\u{1100}', 'r'),
            ('\u{1101}', 'R'),
            ('\u{110B}', 'd'),
            ('\u{1112}', 'g'),
            ('\u{1161}', 'k'),
            ('\u{116D}', 'y'),
            ('\u{1175}', 'l'),
            ('\u{11A8}', 'r'),
            ('\u{11BC}', 'd'),
            ('\u{11C2}', 'g'),
            ('\u{FFA1}', 'r'),
            ('\u{FFB7}', 'd'),
            ('\u{FFC2}', 'k'),
            ('\u{FFCC}', 'h'),
            ('\u{FFD2}', 'y'),
            ('\u{FFDC}', 'l'),
        ] {
            assert_eq!(latin(j), Some(l), "U+{:04X}", u32::from(j));
        }
    }

    #[test]
    fn syllables_compounds_and_other_characters_are_not_keys() {
        for c in [
            '가', '나', '요', '우', '한', 'ㄳ', 'ㄵ', 'ㅘ', 'ㅙ', 'ㅢ', '\u{116A}', '\u{11AA}',
            '\u{FFA3}', '\u{3164}', '\u{FFA0}', 'a', 'Q', '1', '\\', '₩', ' ', 'é',
        ] {
            assert_eq!(latin(c), None, "{c} U+{:04X}", u32::from(c));
        }
    }

    #[test]
    fn hangul_is_syllables_and_jamo_of_every_block() {
        for c in [
            'ㅇ', 'ㅘ', '가', '힣', '\u{1100}', '\u{11FF}', '\u{A960}', '\u{D7B0}', '\u{FFA1}',
        ] {
            assert!(is_hangul(c), "U+{:04X}", u32::from(c));
        }
        for c in [
            'a', '1', '\\', '₩', ' ', 'é', '漢', 'の', '\u{3164}', '\u{FFA0}',
        ] {
            assert!(!is_hangul(c), "U+{:04X}", u32::from(c));
        }
    }

    #[test]
    fn a_key_keeps_its_modifiers_and_shift_makes_the_capital() {
        let k = |c, m| KeyEvent::new(KeyCode::Char(c), m);
        let none = KeyModifiers::NONE;
        let shift = KeyModifiers::SHIFT;
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(as_latin(&k('ㅇ', none)), Some(k('d', none)));
        assert_eq!(as_latin(&k('ㅇ', shift)), Some(k('D', shift)));
        assert_eq!(as_latin(&k('ㅂ', shift)), Some(k('Q', shift)));
        assert_eq!(as_latin(&k('ㅃ', none)), Some(k('Q', none)));
        assert_eq!(as_latin(&k('ㅊ', ctrl)), Some(k('c', ctrl)));
        assert_eq!(as_latin(&k('가', none)), None);
        assert_eq!(as_latin(&KeyEvent::new(KeyCode::Enter, none)), None);
    }
}
