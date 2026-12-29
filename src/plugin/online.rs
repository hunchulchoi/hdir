//! The registry read from the internet (docs/plugin-registry.md 2.3 and 8).
//! What comes is checked as a bundle is; only where the bytes come from
//! differs. Blocking: workers and the command line.

use std::ffi::OsString;
use std::fmt::Debug;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::bundle::{
    Bundle, HeadError, INDEX, MAX_SIGNATURE_BYTES, SIGNATURE, Verify, signed_index,
};
use super::registry::{self, SOURCE};
use super::{catalog, install};
use crate::i18n::t;
use crate::net_fails::Failure;
use crate::search_view::escaped;
use crate::update::{Ended, System};

/// The branch of the one registry that has the signed index.
pub const SIGNED_URL: &str = "https://raw.githubusercontent.com/hunchulchoi/hdir_plugins/signed/";
/// The longest one file may take: a little over curl's own limit.
pub const DEADLINE: Duration = Duration::from_secs(35);
/// After this no further file of a plugin is begun.
pub const ALL_FILES: Duration = Duration::from_secs(180);

/// Where the bytes of the registry come from: the real one is [`Web`].
pub trait Fetch: Debug + Send + Sync {
    /// The file at `path` of the registry, of at most `cap` bytes.
    fn get(&self, path: &str, cap: u64) -> Result<Vec<u8>, Ended>;
    /// The clock that a limit over several files is measured with.
    fn now(&self) -> Instant {
        Instant::now()
    }
    /// Kill what runs and start nothing more.
    fn stop(&self) {}
    /// Start again after a `stop`.
    fn resume(&self) {}
}

/// The request: https only (also after a redirect), bounded in time and size,
/// no user config (`-q` must come first) and nothing about this computer.
pub fn curl_argv(url: &str, cap: u64) -> Vec<OsString> {
    // (0 is no limit to curl)
    let size = cap.max(1).to_string();
    [
        "curl",
        "-q",
        "--silent",
        "--fail",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-redirs",
        "3",
        "--connect-timeout",
        "5",
        "--max-time",
        "30",
        "--max-filesize",
        &size,
        "--user-agent",
        "hdir",
        "--",
        url,
    ]
    .map(OsString::from)
    .to_vec()
}

/// Over `curl`.
pub struct Web {
    base: &'static str,
    system: Arc<dyn System>,
}

impl Web {
    pub fn new(system: Arc<dyn System>) -> Web {
        Web {
            base: SIGNED_URL,
            system,
        }
    }
}

impl Debug for Web {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.base)
    }
}

impl Fetch for Web {
    fn get(&self, path: &str, cap: u64) -> Result<Vec<u8>, Ended> {
        // (`path` is of the index's names, checked by `registry`, or one of
        // the two names of this module)
        let url = format!("{}{path}", self.base);
        let limit = usize::try_from(cap).unwrap_or(usize::MAX);
        let got = self.system.run(&curl_argv(&url, cap), limit);
        got.map_err(|ended| match ended {
            // no length was sent and the pipe was closed at the size: curl
            // says that it could not write
            Ended::Code(Some(23)) => Ended::TooLong,
            ended => ended,
        })
    }

    fn stop(&self) {
        self.system.stop();
    }

    fn resume(&self) {
        self.system.resume();
    }
}

/// Why there is no index, and what that says of the internet.
#[derive(Debug)]
pub struct OpenError {
    pub why: String,
    pub failure: Failure,
    /// Killed by quitting or by the offline mode: no look was made.
    pub stopped: bool,
}

/// What a signature or a file that does not fit may well be: the server of
/// the files keeps each one for some minutes by itself.
fn changing_hint() -> &'static str {
    t(
        "저장소가 바뀌는 중일 수 있음: 몇 분 뒤 다시",
        "the registry may be changing: try again in a few minutes",
    )
}

/// The file `name` is not what the index says.
pub(super) fn changing(name: &str) -> String {
    let (name, hint) = (escaped(name), changing_hint());
    crate::tr!(
        "{name}의 크기나 SHA-256이 목록과 다름. {hint}",
        "{name} has not the list's size or SHA-256. {hint}"
    )
}

fn not_fetched(path: &str, ended: Ended) -> String {
    let why = match ended {
        Ended::NotStarted => t("curl을 실행할 수 없음", "curl cannot be run").into(),
        Ended::Late | Ended::Code(Some(28)) => t("시간 초과", "no answer in time").into(),
        Ended::TooLong | Ended::Code(Some(63)) => {
            t("정한 크기보다 김", "longer than allowed").into()
        }
        Ended::Code(Some(22)) => t("HTTP 오류", "an HTTP error").into(),
        Ended::Code(Some(code)) => format!("curl {code}"),
        Ended::Code(None) | Ended::Stopped | Ended::Unread => t("끊김", "cut off").into(),
    };
    let path = escaped(path);
    crate::tr!(
        "{path}: 저장소에서 받지 못함 ({why})",
        "{path}: not fetched from the registry ({why})"
    )
}

/// Why a file of an entry did not come.
pub(super) fn file_not_fetched(name: &str, ended: Ended) -> String {
    match ended {
        Ended::TooLong | Ended::Code(Some(63)) => changing(name),
        // a file the index lists and the server has not: the same cache
        Ended::Code(Some(22)) => {
            format!("{}. {}", not_fetched(name, ended), changing_hint())
        }
        _ => not_fetched(name, ended),
    }
}

/// [`ALL_FILES`] was over with `came` of `all` files there.
pub(super) fn too_slow(came: usize, all: usize) -> String {
    let minutes = ALL_FILES.as_secs() / 60;
    crate::tr!(
        "너무 느림: {minutes}분 동안 파일 {came}/{all}개만 받아 그만둠, 바뀐 것은 없음",
        "too slow: {came}/{all} files came in {minutes} minutes, given up, nothing was changed"
    )
}

/// A fetched index that was taken: the bundle, and the bytes it was checked
/// from, to be kept.
#[derive(Debug)]
pub(super) struct Opened {
    pub bundle: Bundle,
    pub index: Vec<u8>,
    pub signature: Vec<u8>,
}

/// The registry's index, fetched and checked, and no older than one seen. In
/// the offline mode nothing is asked. The caller is to remember it.
pub(super) fn open(
    web: &Arc<dyn Fetch>,
    config_dir: &Path,
    offline: bool,
    verify: Verify,
) -> Result<Opened, OpenError> {
    let failed = |why, failure| OpenError {
        why,
        failure,
        stopped: false,
    };
    if offline {
        let why = t(
            "오프라인 모드: 저장소를 보지 않음 (내려받은 묶음은 --from <묶음>으로)",
            "Offline mode: the registry is not asked (give a downloaded bundle with --from <bundle>)",
        );
        return Err(failed(why.into(), Failure::Unknown));
    }
    let get = |path: &str, cap: u64| {
        web.get(path, cap).map_err(|ended| {
            let why = match ended {
                Ended::TooLong => format!("{}. {}", not_fetched(path, ended), changing_hint()),
                _ => not_fetched(path, ended),
            };
            OpenError {
                stopped: ended == Ended::Stopped,
                ..failed(why, Failure::of_curl(ended))
            }
        })
    };
    let raw = get(INDEX, registry::MAX_INDEX_BYTES)?;
    let signature = get(SIGNATURE, MAX_SIGNATURE_BYTES)?;
    let index = signed_index(&raw, &signature, verify).map_err(|e| {
        let why = match e {
            HeadError::Unsigned(why) => format!("{why}. {}", changing_hint()),
            HeadError::Unreadable(why) => why,
        };
        failed(why, Failure::Answered)
    })?;
    let seen = install::seen_serial(config_dir, SOURCE).map_err(|w| failed(w, Failure::Unknown))?;
    // (one that was kept may not have been remembered: another hdir had the lock)
    let seen = seen.max(catalog::kept_serial(config_dir, verify));
    let serial = index.serial;
    if let Some(seen) = seen.filter(|seen| serial < *seen) {
        let why = crate::tr!(
            "저장소의 목록(serial {serial})이 이미 본 것(serial {seen})보다 오래되어 쓰지 않음. 몇 분 뒤 다시",
            "the registry's list (serial {serial}) is older than one seen before (serial {seen}), not used. Try again in a few minutes"
        );
        return Err(failed(why, Failure::Answered));
    }
    Ok(Opened {
        bundle: Bundle::online(Arc::clone(web), index),
        index: raw,
        signature,
    })
}

#[cfg(test)]
mod tests;
