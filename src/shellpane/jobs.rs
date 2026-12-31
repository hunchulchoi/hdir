//! What the shell has behind it (HDIR-558): what was started with `&`, and
//! what Ctrl+Z stopped. It ends with the shell, and nothing on the screen
//! tells of it.
//!
//! A shell gives each of its jobs a process group whose leader is its own
//! child (measured: zsh, bash, dash, fish). What a prompt keeps for itself,
//! such as `gitstatusd`, is in no such group, so that nobody is asked about
//! it. Missed is a pipeline whose first program is done already.

/// A program behind the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub name: String,
    /// By Ctrl+Z, say: it is there and does nothing.
    pub stopped: bool,
}

/// A child of the shell as the system tells of it.
#[cfg(any(unix, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct Child {
    pid: i32,
    group: i32,
    /// The letter that `ps` has for it.
    state: char,
    name: String,
}

/// The jobs among the children; `front`: the group in front on the terminal.
#[cfg(any(unix, test))]
fn among(children: impl IntoIterator<Item = Child>, front: Option<i32>) -> Vec<Job> {
    (children.into_iter())
        .filter(|c| c.pid == c.group && Some(c.group) != front && c.state != 'Z')
        .map(|c| Job {
            name: c.name,
            stopped: c.state == 'T',
        })
        .collect()
}

/// `/proc/<pid>/stat` of a child.
#[cfg(any(target_os = "linux", target_os = "android", test))]
fn read_stat(stat: &[u8]) -> Option<Child> {
    let stat = String::from_utf8_lossy(stat);
    // (the name may hold blanks and brackets: up to the last one)
    let (start, rest) = stat.rsplit_once(')')?;
    let (pid, name) = start.split_once(" (")?;
    let mut rest = rest.split_whitespace();
    let state = rest.next()?.chars().next()?;
    let group = rest.nth(1)?;
    Some(Child {
        pid: pid.parse().ok()?,
        group: group.parse().ok()?,
        state,
        name: name.into(),
    })
}

/// The jobs of the shell `pid`, with `front` in front on its terminal.
#[cfg(unix)]
pub fn behind(pid: u32, front: Option<i32>) -> Vec<Job> {
    among(children(pid), front)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn children(pid: u32) -> Vec<Child> {
    // (each thread of the shell has its own)
    let threads = std::fs::read_dir(format!("/proc/{pid}/task"));
    let lists = (threads.into_iter().flatten().flatten())
        .filter_map(|thread| std::fs::read_to_string(thread.path().join("children")).ok());
    let mut all = Vec::new();
    for list in lists {
        let stats = (list.split_whitespace())
            .filter_map(|child| std::fs::read(format!("/proc/{child}/stat")).ok());
        all.extend(stats.filter_map(|stat| read_stat(&stat)));
    }
    all
}

#[cfg(target_os = "macos")]
fn children(pid: u32) -> Vec<Child> {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return Vec::new();
    };
    let mut pids: Vec<libc::pid_t> = vec![0; 1024];
    let Ok(size) = libc::c_int::try_from(size_of_val(&pids[..])) else {
        return Vec::new();
    };
    // SAFETY: the kernel writes at most `size` bytes, which `pids` has
    unsafe { libc::proc_listchildpids(pid, pids.as_mut_ptr().cast(), size) };
    // (what it returned counts bytes or processes, by the version)
    let there = pids.into_iter().take_while(|&child| child > 0);
    there.filter_map(child).collect()
}

/// (The short form is told of the programs of other users too, as `sudo`.)
#[cfg(target_os = "macos")]
fn child(pid: libc::pid_t) -> Option<Child> {
    // SAFETY: plain numbers and bytes, for which zero is a value
    let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(size_of_val(&info)).ok()?;
    // SAFETY: the kernel writes at most `size` bytes, which `info` has
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDT_SHORTBSDINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    if got != size {
        return None;
    }
    let name: Vec<u8> = (info.pbsi_comm.iter())
        .map(|&c| c.cast_unsigned())
        .take_while(|&b| b != 0)
        .collect();
    Some(Child {
        pid,
        group: i32::try_from(info.pbsi_pgid).ok()?,
        // (SSTOP and SZOMB of sys/proc.h)
        state: match info.pbsi_status {
            4 => 'T',
            5 => 'Z',
            _ => 'S',
        },
        name: String::from_utf8_lossy(&name).into_owned(),
    })
}

#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "macos"))
))]
fn children(_: u32) -> Vec<Child> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(name: &str, stopped: bool) -> Job {
        Job {
            name: name.into(),
            stopped,
        }
    }

    #[test]
    fn a_job_leads_a_group_and_is_not_in_front() {
        let child = |pid, group, state, name: &str| Child {
            pid,
            group,
            state,
            name: name.into(),
        };
        let all = [
            child(20, 20, 'S', "node"),
            child(21, 21, 'T', "vim"),
            // in front
            child(22, 22, 'S', "less"),
            // of a pipeline the first one speaks for all
            child(23, 20, 'S', "tee"),
            // a helper of the prompt: its group has no leader any more
            child(24, 19, 'S', "gitstatusd"),
            // one in the shell's own group
            child(25, 10, 'S', "helper"),
            // over, and not collected yet
            child(26, 26, 'Z', "sleep"),
        ];
        let jobs = [job("node", false), job("vim", true)];
        assert_eq!(among(all.clone(), Some(22)), jobs);
        let jobs = [jobs[0].clone(), jobs[1].clone(), job("less", false)];
        assert_eq!(among(all, None), jobs);
    }

    #[test]
    fn the_line_of_the_system_is_read() {
        let read = |line: &str| read_stat(line.as_bytes());
        let of = |state, name: &str| {
            Some(Child {
                pid: 20,
                group: 21,
                state,
                name: name.into(),
            })
        };
        assert_eq!(read("20 (sleep) S 10 21 10 34816 10 0\n"), of('S', "sleep"));
        // a name may look like the end of it
        assert_eq!(read("20 (a) R (b) T 10 21 10 3\n"), of('T', "a) R (b"));
        for bad in [
            "",
            "20",
            "20 (x)",
            "20 (x) S 10",
            "x (y) S 1 2",
            "20 (x) S 1 y",
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
    }
}
