//! A panic inside the window code must not skip `startup::finish` (favourites,
//! uploads, the cwd file): it is turned into an ordinary error.

/// Run `f`; a panic becomes an `Err` carrying its message.
pub fn guarded(f: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<()> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(payload) => {
            let what = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| crate::tr!("알 수 없는 원인", "unknown cause"));
            Err(anyhow::anyhow!(crate::tr!(
                "창 코드에서 패닉이 났음: {what}",
                "the window code panicked: {what}"
            )))
        }
    }
}

/// [`guarded`], then `end`: it runs however the window ended.
pub fn guarded_then(
    f: impl FnOnce() -> anyhow::Result<()>,
    end: impl FnOnce(),
) -> anyhow::Result<()> {
    let result = guarded(f);
    end();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_an_error_with_its_message() {
        let r = guarded(|| panic!("boom {}", 42));
        let e = r.expect_err("an error, not an unwind");
        assert!(format!("{e:#}").contains("boom 42"), "{e:#}");
    }

    #[test]
    fn the_message_follows_the_language() {
        use crate::i18n::{Lang, with_lang};
        let ko = with_lang(Lang::Ko, || guarded(|| panic!("boom")).unwrap_err());
        let en = with_lang(Lang::En, || guarded(|| panic!("boom")).unwrap_err());
        assert!(format!("{ko}").contains("패닉") && format!("{ko}").contains("boom"));
        assert!(format!("{en}").contains("panicked") && format!("{en}").contains("boom"));
        let ko = with_lang(Lang::Ko, || {
            guarded(|| std::panic::panic_any(7u8)).unwrap_err()
        });
        assert!(format!("{ko}").contains("패닉"), "{ko}");
    }

    #[test]
    fn a_string_payload_and_an_odd_payload_both_work() {
        let e = guarded(|| std::panic::panic_any(String::from("owned"))).unwrap_err();
        assert!(format!("{e:#}").contains("owned"));
        let e = guarded(|| std::panic::panic_any(7u8)).unwrap_err();
        assert!(!format!("{e:#}").is_empty());
    }

    #[test]
    fn the_ending_runs_however_the_window_ended() {
        use std::cell::Cell;
        let ran = Cell::new(0);
        let end = || ran.set(ran.get() + 1);
        assert!(guarded_then(|| Ok(()), end).is_ok());
        assert_eq!(ran.get(), 1);
        assert!(guarded_then(|| Err(anyhow::anyhow!("plain")), end).is_err());
        assert_eq!(ran.get(), 2);
        let e = guarded_then(|| panic!("boom"), end).unwrap_err();
        assert!(format!("{e:#}").contains("boom"));
        assert_eq!(ran.get(), 3);
    }

    #[test]
    fn results_pass_through() {
        assert!(guarded(|| Ok(())).is_ok());
        let e = guarded(|| Err(anyhow::anyhow!("plain"))).unwrap_err();
        assert_eq!(format!("{e}"), "plain");
    }
}
