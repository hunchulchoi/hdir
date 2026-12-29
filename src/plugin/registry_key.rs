//! The keys the registry's `index.json` is signed with (minisign: Ed25519,
//! prehashed), and the check of a signature against them. The SHA-256 values
//! in the index are no signature: this is.

use minisign_verify::{Error, PublicKey, Signature};

use crate::i18n::t;

/// Any one of them, found by its key id (docs/plugin-registry.md 3): the main
/// key, which the registry's CI signs with, and a standby key whose secret the
/// owner keeps offline and CI does not have. It is for when the main one is
/// lost.
pub const KEYS: &[&str] = &[
    "RWRI5EsPnRz3BG7wWrKBQ5RRZrEmVWIk4G9F8WaWxHce1gyOtEzsPiR0",
    "RWSLEqLVy+YPZSRBImJTwk4r1HioGr+f+AbSJOUVGd6yaxSEffQ/2hff",
];

/// The serial the signed comment names, when `signature` is one of the keys'
/// over exactly the bytes of `index`. To be asked before they are parsed.
pub fn verify(index: &[u8], signature: &str) -> Result<u64, String> {
    verify_with(KEYS, index, signature)
}

fn verify_with(keys: &[&str], index: &[u8], signature: &str) -> Result<u64, String> {
    let signature = Signature::decode(signature)
        .map_err(|_| t("서명 파일이 아님", "not a signature file").to_string())?;
    let mut known = false;
    for key in keys {
        // (the crate looks at the key id before anything else)
        let Ok(key) = PublicKey::from_base64(key) else {
            continue;
        };
        match key.verify(index, &signature, false) {
            Ok(()) => {
                return comment_serial(signature.trusted_comment()).ok_or_else(|| {
                    t(
                        "서명의 주석이 다름",
                        "the signed comment is not that of an index",
                    )
                    .into()
                });
            }
            Err(Error::UnexpectedKeyId) => {}
            Err(Error::UnexpectedAlgorithm) => {
                return Err(t(
                    "옛 방식의 서명은 받지 않음 (prehashed가 필요함)",
                    "a legacy signature is not taken (a prehashed one is needed)",
                )
                .into());
            }
            Err(_) => known = true,
        }
    }
    Err(match known {
        true => t("서명이 맞지 않음", "the signature does not match"),
        false => t(
            "hdir가 모르는 키의 서명 (key id)",
            "signed with a key hdir does not know (key id)",
        ),
    }
    .into())
}

/// `hdir-plugins format=1 serial=<N>`, and nothing else.
fn comment_serial(comment: &str) -> Option<u64> {
    let n = comment.strip_prefix("hdir-plugins format=1 serial=")?;
    let digits = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| n.parse().ok()).flatten()
}

#[cfg(test)]
mod tests;
