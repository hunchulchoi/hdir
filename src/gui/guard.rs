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
                .unwrap_or_else(|| "the window code panicked".to_string());
            Err(anyhow::anyhow!("the window panicked: {what}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_an_error_with_its_message() {
        let r = guarded(|| panic!("boom {}", 42));
        let e = r.expect_err("an error, not an unwind");
        assert!(format!("{e:#}").contains("boom 42"), "{e:#}");
        assert!(format!("{e:#}").contains("window"), "{e:#}");
    }

    #[test]
    fn a_string_payload_and_an_odd_payload_both_work() {
        let e = guarded(|| std::panic::panic_any(String::from("owned"))).unwrap_err();
        assert!(format!("{e:#}").contains("owned"));
        let e = guarded(|| std::panic::panic_any(7u8)).unwrap_err();
        assert!(format!("{e:#}").contains("panicked"));
    }

    #[test]
    fn results_pass_through() {
        assert!(guarded(|| Ok(())).is_ok());
        let e = guarded(|| Err(anyhow::anyhow!("plain"))).unwrap_err();
        assert_eq!(format!("{e}"), "plain");
    }
}
