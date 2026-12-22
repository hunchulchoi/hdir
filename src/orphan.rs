//! Is hdir left behind in the background for good (HDIR-270)?
//!
//! When hdir's shell is gone and the terminal lives on, hdir's process group
//! can be orphaned and in the background: nothing can bring it to the
//! foreground again, and every read of the terminal gives EIO, on which
//! crossterm loops at 100% CPU.
//!
//! The rules are those of the kernel, decided by [`abandoned`] from what
//! [`Table`] says of the processes; the system calls are behind it.

use libc::pid_t;

/// What is known of one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Proc {
    pub parent: pid_t,
    pub group: pid_t,
    pub session: pid_t,
    pub zombie: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    Found(Proc),
    /// No such process (any more).
    Gone,
    /// There is one, or may be, and nothing can be learnt of it.
    Unknown,
}

pub(crate) trait Table {
    fn look(&self, pid: pid_t) -> Look;
    /// The processes of a group; `None` when they cannot be listed.
    fn members(&self, group: pid_t) -> Option<Vec<pid_t>>;
}

/// hdir's place in job control.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Job {
    pub pid: pid_t,
    pub parent: pid_t,
    pub group: pid_t,
    pub session: pid_t,
    /// The foreground group of the terminal.
    pub foreground: pid_t,
}

/// In the background, in an orphaned group, and not because of something
/// hdir itself started. What cannot be learnt says "no".
pub(crate) fn abandoned(job: Job, table: &impl Table) -> bool {
    // a session leader has no shell to lose
    job.foreground != job.group
        && job.pid != job.session
        && orphaned(job, table)
        && !own_program_in_front(job, table)
}

/// Does a parent keep its child's group from being orphaned: one in the same
/// session and another group (a shell that can bring the job forward)?
/// A parent that cannot be seen (another user's, hidden) counts too.
fn anchors(parent: pid_t, job: Job, table: &impl Table) -> bool {
    match table.look(parent) {
        Look::Found(p) => p.session == job.session && p.group != job.group,
        Look::Gone | Look::Unknown => true,
    }
}

/// The kernel's rule: no member of the group has such a parent.
fn orphaned(job: Job, table: &impl Table) -> bool {
    // the ordinary background job ends here, without a list
    if anchors(job.parent, job, table) {
        return false;
    }
    let Some(members) = table.members(job.group) else {
        return false;
    };
    members.contains(&job.pid)
        && members.into_iter().all(|pid| match table.look(pid) {
            Look::Found(p) => p.zombie || !anchors(p.parent, job, table),
            Look::Gone => true,
            Look::Unknown => false,
        })
}

/// Is a process of the foreground group a descendant of hdir (an editor, a
/// shell it started)? Then the terminal comes back when that ends.
fn own_program_in_front(job: Job, table: &impl Table) -> bool {
    /// Longer than any real chain of parents.
    const DEEPEST: usize = 64;
    let Some(front) = table.members(job.foreground) else {
        return true;
    };
    front.into_iter().any(|mut pid| {
        for _ in 0..DEEPEST {
            if pid == job.pid {
                return true;
            }
            // hdir descends from the session leader, so that one is not ours
            if pid == job.session || pid <= 1 {
                return false;
            }
            match table.look(pid) {
                Look::Found(p) if p.session == job.session => pid = p.parent,
                Look::Found(_) | Look::Gone => return false,
                Look::Unknown => return true,
            }
        }
        true
    })
}

/// Samples in a row that must say so.
pub(crate) const NEEDED: u32 = 10;

/// One sample says little (a shell may be in the middle of handing the
/// terminal over): it must hold.
#[derive(Debug, Default)]
pub(crate) struct Confirm(u32);

impl Confirm {
    pub(crate) fn sample(&mut self, yes: bool) -> bool {
        self.0 = if yes { self.0.saturating_add(1) } else { 0 };
        self.0 >= NEEDED
    }
}

/// [`abandoned`] for this process now, `tty` being its terminal. In the
/// foreground, where hdir nearly always is, this is two system calls.
pub(crate) fn abandoned_now(tty: std::os::fd::RawFd) -> bool {
    // SAFETY: only ask about this process and a descriptor
    let (foreground, group) = unsafe { (libc::tcgetpgrp(tty), libc::getpgrp()) };
    // -1: not the controlling terminal (any more)
    if foreground < 0 || foreground == group {
        return false;
    }
    // SAFETY: only ask about this process
    let job = unsafe {
        Job {
            pid: libc::getpid(),
            parent: libc::getppid(),
            group,
            session: libc::getsid(0),
            foreground,
        }
    };
    abandoned(job, &System)
}

struct System;

#[cfg(target_os = "macos")]
impl Table for System {
    fn look(&self, pid: pid_t) -> Look {
        // `<sys/proc.h>`
        const SZOMB: u32 = 5;
        let failed = || match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Look::Gone,
            _ => Look::Unknown,
        };
        // SAFETY: an out parameter of the right type and size. The short
        // form is given for other users' processes too.
        let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as libc::c_int;
        // SAFETY: as above
        let n = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDT_SHORTBSDINFO,
                0,
                (&raw mut info).cast(),
                size,
            )
        };
        if n != size {
            return failed();
        }
        // SAFETY: only asks
        let session = unsafe { libc::getsid(pid) };
        if session < 0 {
            return failed();
        }
        Look::Found(Proc {
            parent: info.pbsi_ppid as pid_t,
            group: info.pbsi_pgid as pid_t,
            session,
            zombie: info.pbsi_status == SZOMB,
        })
    }

    fn members(&self, group: pid_t) -> Option<Vec<pid_t>> {
        const MOST: usize = 1024;
        let mut pids = vec![0 as pid_t; MOST];
        let bytes = std::mem::size_of_val(pids.as_slice()) as libc::c_int;
        // SAFETY: a buffer of the size given
        let n = unsafe { libc::proc_listpgrppids(group, pids.as_mut_ptr().cast(), bytes) };
        let n = usize::try_from(n).ok().filter(|&n| n < MOST)?;
        pids.truncate(n);
        pids.retain(|&p| p > 0);
        Some(pids)
    }
}

/// `/proc/<pid>/stat` after the name, which may hold anything: state, parent,
/// group, session.
#[cfg(any(test, not(target_os = "macos")))]
fn parse_stat(stat: &[u8]) -> Option<Proc> {
    let end = stat.iter().rposition(|&b| b == b')')?;
    let mut fields = std::str::from_utf8(&stat[end + 1..])
        .ok()?
        .split_ascii_whitespace();
    let zombie = matches!(fields.next()?, "Z" | "X");
    let mut number = || fields.next()?.parse::<pid_t>().ok();
    Some(Proc {
        parent: number()?,
        group: number()?,
        session: number()?,
        zombie,
    })
}

/// Linux (and what else has a `/proc` like it: elsewhere nothing is learnt).
#[cfg(not(target_os = "macos"))]
impl Table for System {
    fn look(&self, pid: pid_t) -> Look {
        match std::fs::read(format!("/proc/{pid}/stat")) {
            Ok(stat) => parse_stat(&stat).map_or(Look::Unknown, Look::Found),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Look::Gone,
            Err(_) => Look::Unknown,
        }
    }

    fn members(&self, group: pid_t) -> Option<Vec<pid_t>> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir("/proc").ok()? {
            let name = entry.ok()?.file_name();
            let Some(pid) = name.to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            if matches!(self.look(pid), Look::Found(p) if p.group == group) {
                found.push(pid);
            }
        }
        Some(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// hdir is 100 in group 100 of session 10; the shell 10 leads it.
    struct Fake {
        procs: HashMap<pid_t, Look>,
        unlisted: bool,
    }

    fn proc(parent: pid_t, group: pid_t, session: pid_t) -> Look {
        Look::Found(Proc {
            parent,
            group,
            session,
            zombie: false,
        })
    }

    impl Fake {
        /// The shell of hdir is gone: init is its parent, another program
        /// (200) of the living session leader has the terminal.
        fn left_behind() -> Fake {
            let procs = [
                (1, proc(0, 1, 1)),
                (10, proc(5, 10, 10)),
                (100, proc(1, 100, 10)),
                (200, proc(10, 200, 10)),
            ];
            Fake {
                procs: procs.into(),
                unlisted: false,
            }
        }

        fn with(mut self, pid: pid_t, look: Look) -> Fake {
            self.procs.insert(pid, look);
            self
        }

        fn abandoned(&self) -> bool {
            self.abandoned_as(|_| {})
        }

        fn abandoned_as(&self, change: impl FnOnce(&mut Job)) -> bool {
            let parent = match self.procs[&100] {
                Look::Found(p) => p.parent,
                _ => 1,
            };
            let mut job = Job {
                pid: 100,
                parent,
                group: 100,
                session: 10,
                foreground: 200,
            };
            change(&mut job);
            abandoned(job, self)
        }
    }

    impl Table for Fake {
        fn look(&self, pid: pid_t) -> Look {
            self.procs.get(&pid).copied().unwrap_or(Look::Gone)
        }
        fn members(&self, group: pid_t) -> Option<Vec<pid_t>> {
            if self.unlisted {
                return None;
            }
            Some(
                self.procs
                    .iter()
                    .filter(|(_, l)| matches!(l, Look::Found(p) if p.group == group))
                    .map(|(&pid, _)| pid)
                    .collect(),
            )
        }
    }

    #[test]
    fn an_orphaned_group_in_the_background_is_abandoned() {
        assert!(Fake::left_behind().abandoned());
    }

    #[test]
    fn the_foreground_group_is_never_abandoned() {
        assert!(!Fake::left_behind().abandoned_as(|j| j.foreground = 100));
    }

    #[test]
    fn a_session_leader_is_never_abandoned() {
        assert!(!Fake::left_behind().abandoned_as(|j| {
            j.pid = 10;
            j.group = 10;
        }));
    }

    /// `hdir &`, or Ctrl+Z: the shell can bring it back.
    #[test]
    fn a_job_of_a_living_shell_is_not_abandoned() {
        let f = Fake::left_behind().with(100, proc(10, 100, 10));
        assert!(!f.abandoned());
    }

    /// A wrapper script between the shell and hdir, in hdir's group.
    #[test]
    fn a_parent_in_the_group_counts_with_its_own_parent() {
        let f = Fake::left_behind()
            .with(100, proc(90, 100, 10))
            .with(90, proc(10, 100, 10));
        assert!(!f.abandoned(), "the wrapper's shell lives");
        let f = f.with(90, proc(1, 100, 10));
        assert!(f.abandoned(), "the wrapper's shell is gone");
    }

    /// The other end of a pipeline keeps the group from being orphaned.
    #[test]
    fn any_member_with_a_shell_keeps_the_group() {
        let f = Fake::left_behind().with(101, proc(10, 100, 10));
        assert!(!f.abandoned());
    }

    #[test]
    fn a_zombie_keeps_no_group() {
        let zombie = Look::Found(Proc {
            parent: 10,
            group: 100,
            session: 10,
            zombie: true,
        });
        assert!(Fake::left_behind().with(101, zombie).abandoned());
    }

    #[test]
    fn what_cannot_be_learnt_is_no_reason_to_end() {
        let mut f = Fake::left_behind();
        f.unlisted = true;
        assert!(!f.abandoned(), "no list");
        let f = Fake::left_behind().with(1, Look::Unknown);
        assert!(!f.abandoned(), "a parent");
        let f = Fake::left_behind().with(200, Look::Unknown);
        assert!(f.abandoned(), "not listed as anyone's");
    }

    /// An editor or a shell started by hdir has the terminal.
    #[test]
    fn a_program_of_hdir_in_front_is_waited_for() {
        let f = Fake::left_behind().with(200, proc(100, 200, 10));
        assert!(!f.abandoned(), "a child");
        let f = f
            .with(150, proc(100, 100, 10))
            .with(200, proc(150, 200, 10));
        assert!(!f.abandoned(), "a grandchild");
    }

    #[test]
    fn a_stat_line_is_read_past_a_name_with_anything_in_it() {
        let p = parse_stat(b"42 (a) b ) \xff x) Z 7 8 9 34816 8 0").unwrap();
        assert_eq!(
            p,
            Proc {
                parent: 7,
                group: 8,
                session: 9,
                zombie: true
            }
        );
        assert_eq!(parse_stat(b"42 (x) S 7 8"), None);
    }

    /// The system calls answer for this process as std and libc do.
    #[test]
    fn the_system_knows_this_process() {
        let me = std::process::id() as pid_t;
        // SAFETY: only ask about this process
        let (parent, group, session) =
            unsafe { (libc::getppid(), libc::getpgrp(), libc::getsid(0)) };
        assert_eq!(
            System.look(me),
            Look::Found(Proc {
                parent,
                group,
                session,
                zombie: false
            })
        );
        assert!(System.members(group).unwrap().contains(&me));
    }

    #[test]
    fn it_must_hold_for_a_number_of_samples() {
        let mut c = Confirm::default();
        for i in 1..NEEDED {
            assert!(!c.sample(true), "{i}");
        }
        assert!(!c.sample(false), "a break");
        for i in 1..NEEDED {
            assert!(!c.sample(true), "{i} again");
        }
        assert!(c.sample(true));
    }
}
