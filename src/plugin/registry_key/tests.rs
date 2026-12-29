use super::*;

const INDEX: &[u8] = include_bytes!("../../../tests/fixtures/plugin-registry/index.json");
const SIG: &str = include_str!("../../../tests/fixtures/plugin-registry/index.json.minisig");
const PUB: &str = include_str!("../../../tests/fixtures/plugin-registry/hdir_plugins.pub");

#[test]
fn the_embedded_keys_are_the_registry_s_and_a_standby() {
    assert_eq!(KEYS.len(), 2);
    assert_eq!(PUB.lines().nth(1), Some(KEYS[0]));
    assert!(KEYS[1].starts_with("RWSLEqLVy+YPZS"));
}

// A throwaway key for these tests only: the keypair of RFC 8032's TEST 1
// (its secret is printed there), in minisign's format with the key id
// `hdirtest`. The signatures over `MINE` were made with it.
const TEST_KEY: &str = "RWRoZGlydGVzdNdamAGCsQq31Uv+08lkBzoO4XLz2qYjJa8CGmj3B1Ea";
const MINE: &[u8] = b"{\"test\": \"index\"}\n";
const COMMENT: &str = "trusted comment: hdir-plugins format=1 serial=7";

fn signature(line: &str, global: &str) -> String {
    format!("untrusted comment: test\n{line}\n{COMMENT}\n{global}\n")
}

fn prehashed() -> String {
    signature(
        "RURoZGlydGVzdF+Y+w5wCc+2dlIhYR0dJrLoRfH4y/X8LLYbKkEaV3hNwer8otG/bWBtbCfmuqxjEO1HHN9grTUJSAfsme2mEww=",
        "JosqC08wBElbdzSuKhJ7iRvoiaP1bN5+mYKXUWKchYWOLsKHXuUPRTcdPHdL0EaWd79JMBya8VIauOaBTakaCw==",
    )
}

#[test]
fn an_index_signed_by_any_key_of_the_list_is_accepted() {
    for keys in [[TEST_KEY, KEYS[0]], [KEYS[0], TEST_KEY]] {
        assert_eq!(verify_with(&keys, MINE, &prehashed()), Ok(7));
    }
}

#[test]
fn a_key_id_that_is_not_in_the_list_is_refused() {
    let why = verify(MINE, &prehashed()).unwrap_err();
    assert!(why.contains("key id"), "{why}");
}

#[test]
fn the_real_signature_is_accepted_and_gives_its_serial() {
    assert_eq!(verify(INDEX, SIG), Ok(2026122901));
}

#[test]
fn a_changed_byte_of_the_index_is_refused() {
    let mut other = INDEX.to_vec();
    let at = other.len() / 2;
    other[at] ^= 1;
    assert!(verify(&other, SIG).is_err());
    assert!(verify(&INDEX[..INDEX.len() - 1], SIG).is_err());
}

#[test]
fn a_changed_serial_in_the_signed_comment_is_refused() {
    let other = SIG.replace("serial=2026122901", "serial=2026122902");
    assert_ne!(other, SIG);
    assert!(verify(INDEX, &other).is_err());
}

/// `line` of the signature with the character at `at` another one.
fn changed(line: usize, at: usize) -> String {
    let mut lines: Vec<String> = SIG.lines().map(String::from).collect();
    let to = if lines[line].as_bytes()[at] == b'A' {
        "B"
    } else {
        "A"
    };
    lines[line].replace_range(at..=at, to);
    lines.join("\n")
}

#[test]
fn a_changed_byte_of_the_signature_or_the_comment_is_refused() {
    // the signature, the comment's text and the signature over both
    for (line, at) in [(1, 40), (2, 20), (3, 40)] {
        let other = changed(line, at);
        assert_ne!(other, SIG.trim_end());
        assert!(verify(INDEX, &other).is_err(), "{line}");
    }
}

/// Minisign's older `Ed` signs the file itself, not its BLAKE2b hash. This one
/// is a good signature of that kind.
#[test]
fn a_legacy_signature_is_refused() {
    let legacy = signature(
        "RWRoZGlydGVzdBB92PHVM8AS2SnhYzANZx6md+P5SFQbo/af0j58KLIpP5raic2iu64J2icnwbB2JGwKagsVLfqMoqIeMpilsgw=",
        "x9LFxKwzUlYfmrSKyCVzf470MBviQueYDgXbD8TGvBNoQGGc2A0sRzQ8d3spW2Sgf3gh6TuP+nY5uQDsFZaMCA==",
    );
    let why = verify_with(&[TEST_KEY], MINE, &legacy).unwrap_err();
    assert!(why.contains("prehashed"), "{why}");
}

#[test]
fn what_is_no_signature_or_another_key_is_refused() {
    for bad in ["", "x", "untrusted comment: a\nAAAA\n"] {
        assert!(verify(INDEX, bad).is_err(), "{bad:?}");
    }
    // a well formed key with the same id that did not sign this
    let other = KEYS[0].replace("WrKB", "WrKC");
    assert!(verify_with(&[&other], INDEX, SIG).is_err());
    // any of several is enough, whatever the others are
    let keys = [other.as_str(), "junk", KEYS[0]];
    assert_eq!(verify_with(&keys, INDEX, SIG), Ok(2026122901));
    assert!(verify_with(&[], INDEX, SIG).is_err());
}

#[test]
fn the_comment_is_taken_exactly() {
    assert_eq!(comment_serial("hdir-plugins format=1 serial=7"), Some(7));
    for bad in [
        "hdir-plugins format=2 serial=7",
        "hdir-plugins format=1 serial=",
        "hdir-plugins format=1 serial=+7",
        "hdir-plugins format=1 serial=7 ",
        "hdir-plugins format=1 serial=7 x",
        " hdir-plugins format=1 serial=7",
        "serial=7",
    ] {
        assert_eq!(comment_serial(bad), None, "{bad:?}");
    }
}

/// A mistyped key would be passed over without a word, and the standby key
/// signs nothing that would show it.
#[test]
fn every_embedded_key_is_a_key_with_an_id_of_its_own() {
    for key in KEYS {
        assert!(PublicKey::from_base64(key).is_ok(), "{key}");
    }
    // (characters 3 to 12 of a key are of its id alone)
    assert_ne!(KEYS[0][3..13], KEYS[1][3..13]);
}
