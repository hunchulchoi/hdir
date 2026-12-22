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
    /// The name of the program a process runs; `None` when it cannot be read.
    fn name(&self, pid: pid_t) -> Option<Vec<u8>>;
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

/// What one look at job control says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// hdir is where it can be reached, or nothing is known.
    Kept,
    /// Orphaned in the background, while a program hdir started has, or may
    /// have, the terminal.
    Lent,
    /// Orphaned in the background for good.
    Abandoned,
}

/// In the background, in an orphaned group, and not because of something
/// hdir itself started. What cannot be learnt never says "abandoned".
pub(crate) fn judge(job: Job, table: &impl Table) -> Verdict {
    // a session leader has no shell to lose
    if job.foreground == job.group || job.pid == job.session || !orphaned(job, table) {
        Verdict::Kept
    } else if own_program_may_be_in_front(job, table) {
        Verdict::Lent
    } else {
        Verdict::Abandoned
    }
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

/// Is, or may be, a process of the foreground group a descendant of hdir (an
/// editor, a shell it started)? Then the terminal comes back when that ends.
///
/// hdir descends from the session leader, so only a chain of parents that
/// gets there without passing hdir is someone else's. A chain that breaks off
/// (a launcher that has exited) may have started at hdir.
fn own_program_may_be_in_front(job: Job, table: &impl Table) -> bool {
    /// Longer than any real chain of parents.
    const DEEPEST: usize = 64;
    // the shell that was there before hdir, whatever else is in its group
    if shell_in_front(job.session, job.foreground, table) {
        return false;
    }
    let Some(front) = table.members(job.foreground) else {
        return true;
    };
    front.into_iter().any(|mut pid| {
        for _ in 0..DEEPEST {
            if pid == job.session {
                return false;
            }
            if pid == job.pid || pid <= 1 {
                return true;
            }
            match table.look(pid) {
                Look::Found(p) if p.session == job.session => pid = p.parent,
                Look::Found(_) | Look::Gone | Look::Unknown => return true,
            }
        }
        true
    })
}

/// Samples in a row that must say so.
pub(crate) const NEEDED: u32 = 10;
/// While the terminal is lent the processes are listed only every this many
/// ticks: it can last as long as an editor does.
const LENT_EVERY: u32 = 5;

/// One look says little (a shell may be in the middle of handing the
/// terminal over): it must hold.
#[derive(Debug, Default)]
pub(crate) struct Watch {
    in_a_row: u32,
    skip: u32,
}

impl Watch {
    /// Is a look wanted at this tick?
    pub(crate) fn due(&mut self) -> bool {
        let due = self.skip == 0;
        self.skip = self.skip.saturating_sub(1);
        due
    }

    /// Take in a look; `true` once hdir is to end.
    pub(crate) fn saw(&mut self, verdict: Verdict) -> bool {
        self.in_a_row = match verdict {
            Verdict::Abandoned => self.in_a_row.saturating_add(1),
            _ => 0,
        };
        if verdict == Verdict::Lent {
            self.skip = LENT_EVERY - 1;
        }
        self.in_a_row >= NEEDED
    }
}

/// Is it the shell that had the terminal before that is in front? Either it
/// leads the session, or `login` does (iTerm, Terminal.app) and the group in
/// front is led by a child of `login`: the shell, not a job the shell started.
/// What cannot be read says "no".
pub(crate) fn shell_in_front(session: pid_t, foreground: pid_t, table: &impl Table) -> bool {
    foreground == session
        || (table.name(session).as_deref() == Some(b"login")
            && matches!(
                table.look(foreground),
                Look::Found(p) if !p.zombie
                    && p.group == foreground
                    && p.parent == session
                    && p.session == session
            ))
}

/// [`shell_in_front`] for this process now, `tty` being its terminal.
pub(crate) fn shell_in_front_now(tty: std::os::fd::RawFd) -> bool {
    // SAFETY: only ask about this process and a descriptor
    let (session, foreground) = unsafe { (libc::getsid(0), libc::tcgetpgrp(tty)) };
    foreground > 0 && shell_in_front(session, foreground, &System)
}

/// One write of `bytes` to the terminal at `path`, from the background too,
/// that cannot stop or hold up hdir: what does not fit now is dropped.
pub(crate) fn write_once(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<usize> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    // a file description of its own: `O_NONBLOCK` on a shared one would be
    // the shell's too
    let mut tty = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    // blocked, SIGTTOU neither stops the writer nor (with `tostop`) fails the
    // write
    // SAFETY: sets this thread's signal mask and puts it back
    unsafe {
        let mut ttou: libc::sigset_t = std::mem::zeroed();
        let mut before: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut ttou);
        libc::sigaddset(&mut ttou, libc::SIGTTOU);
        libc::pthread_sigmask(libc::SIG_BLOCK, &ttou, &mut before);
        let written = tty.write(bytes);
        libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
        written
    }
}

/// [`judge`] for this process now, `tty` being its terminal. In the
/// foreground, where hdir nearly always is, this is two system calls.
pub(crate) fn judge_now(tty: std::os::fd::RawFd) -> Verdict {
    // SAFETY: only ask about this process and a descriptor
    let (foreground, group) = unsafe { (libc::tcgetpgrp(tty), libc::getpgrp()) };
    // -1: not the controlling terminal (any more)
    if foreground < 0 || foreground == group {
        return Verdict::Kept;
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
    judge(job, &System)
}

struct System;

#[cfg(target_os = "macos")]
impl Table for System {
    fn look(&self, pid: pid_t) -> Look {
        // 0 would be taken for this process by `getsid`
        if pid <= 0 {
            return Look::Unknown;
        }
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

    /// From the path: `proc_name` is refused for another user's process, as
    /// `login` (root) is, and this is not.
    fn name(&self, pid: pid_t) -> Option<Vec<u8>> {
        if pid <= 0 {
            return None;
        }
        let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: a buffer of the size given
        let n = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
        let path = path.get(..usize::try_from(n).ok().filter(|&n| n > 0)?)?;
        path.rsplit(|&b| b == b'/').next().map(<[u8]>::to_vec)
    }

    fn members(&self, group: pid_t) -> Option<Vec<pid_t>> {
        const MOST: usize = 1024;
        let mut pids = vec![0 as pid_t; MOST];
        let bytes = std::mem::size_of_val(pids.as_slice()) as libc::c_int;
        // SAFETY: a buffer of the size given
        let count = unsafe { libc::proc_listpgrppids(group, pids.as_mut_ptr().cast(), bytes) };
        // the size goes in in bytes, the answer is a count of processes (not
        // of bytes): a full buffer may have left some out
        let count = usize::try_from(count).ok().filter(|&n| n < MOST)?;
        pids.truncate(count);
        pids.retain(|&p| p > 0);
        Some(pids)
    }
}

/// The name in `/proc/<pid>/stat`: between the first `(` and the last `)`.
#[cfg(any(test, not(target_os = "macos")))]
fn stat_name(stat: &[u8]) -> Option<&[u8]> {
    let start = stat.iter().position(|&b| b == b'(')? + 1;
    let end = stat.iter().rposition(|&b| b == b')')?;
    stat.get(start..end)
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

/// With `hidepid`, `/proc` leaves other users' processes out, and so may a
/// list of a group: then init cannot be read either, and no list is trusted.
#[cfg(any(test, not(target_os = "macos")))]
fn sees_every_process(init: Look) -> bool {
    matches!(init, Look::Found(_))
}

/// Linux (and what else has a `/proc` like it: elsewhere nothing is learnt).
#[cfg(not(target_os = "macos"))]
impl Table for System {
    fn look(&self, pid: pid_t) -> Look {
        if pid <= 0 {
            return Look::Unknown;
        }
        match std::fs::read(format!("/proc/{pid}/stat")) {
            Ok(stat) => parse_stat(&stat).map_or(Look::Unknown, Look::Found),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Look::Gone,
            Err(_) => Look::Unknown,
        }
    }

    fn name(&self, pid: pid_t) -> Option<Vec<u8>> {
        if pid <= 0 {
            return None;
        }
        let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
        stat_name(&stat).map(<[u8]>::to_vec)
    }

    fn members(&self, group: pid_t) -> Option<Vec<pid_t>> {
        if !sees_every_process(self.look(1)) {
            return None;
        }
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
        names: HashMap<pid_t, &'static str>,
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
                names: HashMap::new(),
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
            self.judge_as(change) == Verdict::Abandoned
        }

        fn judge_as(&self, change: impl FnOnce(&mut Job)) -> Verdict {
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
            judge(job, self)
        }
    }

    impl Table for Fake {
        fn look(&self, pid: pid_t) -> Look {
            self.procs.get(&pid).copied().unwrap_or(Look::Gone)
        }
        fn name(&self, pid: pid_t) -> Option<Vec<u8>> {
            self.names.get(&pid).map(|n| n.as_bytes().to_vec())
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

    /// An editor whose launcher has exited is still an editor hdir started:
    /// only a chain up to the session leader says otherwise.
    #[test]
    fn a_broken_chain_in_front_may_be_ours() {
        let f = Fake::left_behind().with(200, proc(1, 200, 10));
        assert!(!f.abandoned(), "init has it");
        let f = Fake::left_behind().with(200, proc(150, 200, 10));
        assert!(!f.abandoned(), "its parent is gone");
        let f = Fake::left_behind()
            .with(200, proc(150, 200, 10))
            .with(150, proc(10, 150, 150));
        assert!(!f.abandoned(), "its parent left the session");
        let f = Fake::left_behind()
            .with(200, proc(150, 200, 10))
            .with(150, proc(10, 150, 10));
        assert!(f.abandoned(), "a chain up to the session leader");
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

    #[test]
    fn a_stat_line_gives_the_name() {
        assert_eq!(stat_name(b"42 (login) S 1"), Some(&b"login"[..]));
        assert_eq!(stat_name(b"42 (a) b) S 1"), Some(&b"a) b"[..]));
        assert_eq!(stat_name(b"42 login S 1"), None);
    }

    #[test]
    fn the_system_names_the_program_of_this_process() {
        let exe = std::env::current_exe().unwrap();
        let exe = exe.file_name().unwrap().as_encoded_bytes();
        let name = System.name(std::process::id() as pid_t).unwrap();
        // Linux cuts it to 15 bytes
        assert!(!name.is_empty() && exe.starts_with(&name), "{name:?}");
        assert_eq!(System.name(0), None);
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
    fn it_must_hold_for_a_number_of_looks() {
        let mut w = Watch::default();
        for i in 1..NEEDED {
            assert!(w.due() && !w.saw(Verdict::Abandoned), "{i}");
        }
        assert!(!w.saw(Verdict::Kept), "a break");
        for i in 1..NEEDED {
            assert!(w.due() && !w.saw(Verdict::Abandoned), "{i} again");
        }
        assert!(w.saw(Verdict::Abandoned));
    }

    /// A tick is 200 ms: once a second while a program of its own is in front.
    #[test]
    fn a_lent_terminal_is_looked_at_every_fifth_tick() {
        let mut w = Watch::default();
        let mut looked = Vec::new();
        for tick in 0..16 {
            if w.due() {
                looked.push(tick);
                assert!(!w.saw(Verdict::Lent));
            }
        }
        assert_eq!(looked, [0, 5, 10, 15]);
    }

    /// A helper in the shell's own group whose parent has exited (a prompt
    /// plugin) says nothing about hdir: the shell itself is in front.
    #[test]
    fn a_stray_helper_of_the_shell_in_front_is_not_ours() {
        let f = Fake::left_behind().with(11, proc(1, 10, 10));
        assert!(f.abandoned_as(|j| j.foreground = 10), "it leads");
        let mut f = Fake::left_behind().with(201, proc(1, 200, 10));
        assert!(!f.abandoned(), "a job");
        f.names.insert(10, "login");
        assert!(f.abandoned(), "under login");
    }

    #[test]
    fn a_program_of_hdir_in_front_is_a_lent_terminal() {
        let f = Fake::left_behind().with(200, proc(100, 200, 10));
        assert_eq!(f.judge_as(|_| {}), Verdict::Lent);
    }

    /// The session leader 10 is `name`; its own child 200 leads the group in
    /// front, its grandchild 300 a job of that one.
    fn tab(name: Option<&'static str>) -> Fake {
        let mut f = Fake::left_behind().with(300, proc(200, 300, 10));
        if let Some(n) = name {
            f.names.insert(10, n);
        }
        f
    }

    /// iTerm and Terminal.app: `login` leads the session, the shell is its
    /// child in a group of its own.
    #[test]
    fn the_shell_under_login_is_the_shell_that_was_there() {
        assert!(shell_in_front(10, 200, &tab(Some("login"))));
        assert!(shell_in_front(10, 10, &tab(Some("zsh"))), "leads itself");
        assert!(shell_in_front(10, 10, &tab(None)), "no name needed");
    }

    #[test]
    fn a_job_of_the_shell_under_login_is_not_the_shell() {
        assert!(!shell_in_front(10, 300, &tab(Some("login"))));
    }

    #[test]
    fn a_child_of_another_leader_is_not_the_shell() {
        for name in ["zsh", "logind", "Login", "login2", ""] {
            assert!(!shell_in_front(10, 200, &tab(Some(name))), "{name}");
        }
    }

    #[test]
    fn what_cannot_be_read_gets_nothing_written() {
        assert!(!shell_in_front(10, 200, &tab(None)), "the leader's name");
        let f = tab(Some("login")).with(200, Look::Unknown);
        assert!(!shell_in_front(10, 200, &f), "the group's leader");
        let f = tab(Some("login")).with(200, Look::Gone);
        assert!(!shell_in_front(10, 200, &f), "gone");
    }

    /// The child is the group's leader, alive, and of this session.
    #[test]
    fn only_a_leader_of_the_group_in_front_counts() {
        let f = tab(Some("login")).with(200, proc(10, 201, 10));
        assert!(!shell_in_front(10, 200, &f), "in another group");
        let f = tab(Some("login")).with(200, proc(10, 200, 11));
        assert!(!shell_in_front(10, 200, &f), "another session");
        let dead = Look::Found(Proc {
            parent: 10,
            group: 200,
            session: 10,
            zombie: true,
        });
        let f = tab(Some("login")).with(200, dead);
        assert!(!shell_in_front(10, 200, &f), "a zombie");
    }

    #[test]
    fn no_list_is_trusted_when_init_cannot_be_seen() {
        assert!(sees_every_process(proc(0, 1, 1)));
        assert!(!sees_every_process(Look::Gone), "hidepid=2");
        assert!(!sees_every_process(Look::Unknown), "hidepid=1");
    }

    #[test]
    fn no_process_is_no_question_about_this_one() {
        assert_eq!(System.look(0), Look::Unknown);
        assert_eq!(System.look(-1), Look::Unknown);
    }

    /// What `members` relies on: all of a group, however the system counts.
    #[test]
    fn every_member_of_a_group_is_listed() {
        use std::os::unix::process::CommandExt as _;
        let spawn = |group| {
            std::process::Command::new("sleep")
                .arg("30")
                .process_group(group)
                .spawn()
                .unwrap()
        };
        let mut all = vec![spawn(0)];
        let group = all[0].id() as pid_t;
        all.extend((0..4).map(|_| spawn(group)));
        let listed = System.members(group);
        for c in &mut all {
            let _ = c.kill();
            let _ = c.wait();
        }
        let mut listed = listed.unwrap();
        listed.sort_unstable();
        let mut pids: Vec<pid_t> = all.iter().map(|c| c.id() as pid_t).collect();
        pids.sort_unstable();
        assert_eq!(listed, pids);
    }

    /// A terminal nobody reads (or one stopped with Ctrl+S) takes no more: the
    /// write gives up. A full FIFO behaves so.
    #[test]
    fn a_write_that_does_not_fit_is_not_waited_for() {
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("full");
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL terminated path
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let _reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .unwrap();
        while write_once(&path, &[0; 512]).is_ok() {}
        let err = write_once(&path, &[0; 512]).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
    }
}
