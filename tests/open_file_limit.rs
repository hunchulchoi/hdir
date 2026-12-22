//! HDIR-267: a low soft limit of open files (macOS gives 256 to a process
//! started by launchd or over ssh) must not cut a search or a copy short.
//! A process of its own: the limit is changed for the whole process.
#![cfg(unix)]

fn soft() -> u64 {
    let mut r = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) }, 0);
    #[allow(clippy::unnecessary_cast)]
    let soft = r.rlim_cur as u64;
    soft
}

#[test]
fn a_low_soft_limit_is_raised_and_a_high_one_is_left_alone() {
    let mut r = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) }, 0);
    #[allow(clippy::unnecessary_cast)]
    let hard = r.rlim_max as u64;
    if hard < 1024 {
        eprintln!("skipped: the hard limit is only {hard}");
        return;
    }
    r.rlim_cur = 64;
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &r) }, 0);
    assert_eq!(soft(), 64);
    let got = hdir::platform::raise_open_file_limit();
    assert!(soft() >= 1024, "raised: {}", soft());
    assert_eq!(got, Some(soft()));
    // already high: nothing to do, and never lowered
    let before = soft();
    hdir::platform::raise_open_file_limit();
    assert_eq!(soft(), before);
}
