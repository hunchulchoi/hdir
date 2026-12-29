use std::io::{PipeReader, PipeWriter, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use super::proto::*;
use super::*;

/// Generous: a loaded machine must not turn a good answer into a timeout.
const LONG: Duration = Duration::from_secs(60);
/// For what is expected to time out.
const SHORT: Duration = Duration::from_millis(100);

fn no() -> AtomicBool {
    AtomicBool::new(false)
}

fn failure(code: u32, why: &str) -> SftpError {
    let why = why.into();
    SftpError::Failure { code, why }
}

fn s(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

fn n(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// A packet body (without its length): type, id, the rest.
fn body(kind: u8, id: u32, rest: &[u8]) -> Vec<u8> {
    let mut v = vec![kind];
    n(&mut v, id);
    v.extend_from_slice(rest);
    v
}

fn status(id: u32, code: u32, text: &[u8]) -> Vec<u8> {
    let mut r = Vec::new();
    n(&mut r, code);
    s(&mut r, text);
    s(&mut r, b"en");
    body(101, id, &r)
}

fn handle(id: u32, h: &[u8]) -> Vec<u8> {
    let mut r = Vec::new();
    s(&mut r, h);
    body(102, id, &r)
}

fn names(id: u32, list: &[&[u8]]) -> Vec<u8> {
    let mut r = Vec::new();
    n(&mut r, list.len() as u32);
    for name in list {
        s(&mut r, name);
        s(&mut r, b"long");
        n(&mut r, 0);
    }
    body(104, id, &r)
}

fn attrs_answer(id: u32, size: u64) -> Vec<u8> {
    let mut r = Vec::new();
    n(&mut r, 1);
    r.extend_from_slice(&size.to_be_bytes());
    body(105, id, &r)
}

fn version(extensions: &[(&str, &str)]) -> Vec<u8> {
    let mut v = vec![2];
    n(&mut v, 3);
    for (name, data) in extensions {
        s(&mut v, name.as_bytes());
        s(&mut v, data.as_bytes());
    }
    v
}

// ---- the fake server ----

/// The server's end of the two pipes.
struct Peer {
    from: PipeReader,
    to: PipeWriter,
    /// Fires when the client stops.
    stopped: mpsc::Receiver<()>,
}

/// One request as the server got it.
struct Got {
    kind: u8,
    id: u32,
    rest: Vec<u8>,
}

impl Peer {
    fn read(&mut self) -> Option<Got> {
        let mut len = [0; 4];
        self.from.read_exact(&mut len).ok()?;
        let mut p = vec![0; u32::from_be_bytes(len) as usize];
        self.from.read_exact(&mut p).ok()?;
        let id = u32::from_be_bytes(p.get(1..5)?.try_into().ok()?);
        Some(Got {
            kind: p[0],
            id,
            rest: p[5..].to_vec(),
        })
    }

    fn send(&mut self, packet: &[u8]) {
        let mut v = Vec::new();
        s(&mut v, packet);
        let _ = self.to.write_all(&v);
    }

    fn hello(&mut self, extensions: &[(&str, &str)]) {
        self.read().expect("INIT");
        self.send(&version(extensions));
    }

    /// Hold both pipes open until the client stops.
    fn hang(&self) {
        let _ = self.stopped.recv_timeout(LONG);
    }
}

fn try_fake(limit: Duration, serve: impl FnOnce(Peer) + Send + 'static) -> Result<Sftp, SftpError> {
    let (from_client, to_server) = std::io::pipe().unwrap();
    let (from_server, to_client) = std::io::pipe().unwrap();
    let (stop, stopped) = mpsc::channel();
    std::thread::spawn(move || {
        serve(Peer {
            from: from_client,
            to: to_client,
            stopped,
        })
    });
    Sftp::over(
        from_server,
        to_server,
        Box::new(move || {
            let _ = stop.send(());
        }),
        limit,
    )
}

fn fake(serve: impl FnOnce(Peer) + Send + 'static) -> Sftp {
    try_fake(LONG, serve).unwrap()
}

/// Every thread of the connection holds the token; all gone when it dies.
fn gone(token: Weak<()>) {
    let end = Instant::now() + LONG;
    while token.upgrade().is_some() {
        assert!(Instant::now() < end, "a thread stayed behind");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn disconnected<T: std::fmt::Debug>(r: Result<T, SftpError>) {
    assert!(matches!(r, Err(SftpError::Disconnected(_))), "{r:?}");
}

fn stat_req(path: &[u8]) -> Request<'_> {
    Request::Stat { path }
}

// ---- pure ----

#[test]
fn sftp_requests_are_encoded_as_version_3() {
    let p = encode(
        7,
        &Request::Open {
            path: b"/a",
            flags: OpenFlags {
                write: true,
                create: true,
                excl: true,
                ..OpenFlags::default()
            },
            mode: Some(0o600),
        },
    );
    let mut want = vec![3];
    n(&mut want, 7);
    s(&mut want, b"/a");
    n(&mut want, 0x02 | 0x08 | 0x20);
    n(&mut want, 4);
    n(&mut want, 0o600);
    assert_eq!(p[..4], (want.len() as u32).to_be_bytes());
    assert_eq!(p[4..], want);

    // OpenSSH reads the target first, then the link (the draft says otherwise)
    let p = encode(
        1,
        &Request::Symlink {
            target: b"T",
            link: b"L",
        },
    );
    let mut want = vec![20];
    n(&mut want, 1);
    s(&mut want, b"T");
    s(&mut want, b"L");
    assert_eq!(p[4..], want);

    let p = encode(
        2,
        &Request::Write {
            handle: b"h",
            offset: 1 << 40,
            data: b"xy",
        },
    );
    let mut want = vec![6];
    n(&mut want, 2);
    s(&mut want, b"h");
    want.extend_from_slice(&(1u64 << 40).to_be_bytes());
    s(&mut want, b"xy");
    assert_eq!(p[4..], want);

    let p = encode(
        3,
        &Request::PosixRename {
            from: b"a",
            to: b"b",
        },
    );
    let mut want = vec![200];
    n(&mut want, 3);
    s(&mut want, b"posix-rename@openssh.com");
    s(&mut want, b"a");
    s(&mut want, b"b");
    assert_eq!(p[4..], want);
}

#[test]
fn sftp_answers_are_decoded() {
    assert_eq!(
        decode(&status(1, 2, b"no\xff")).unwrap(),
        (
            1,
            Answer::Status {
                code: 2,
                message: b"no\xff".to_vec()
            }
        )
    );
    // an old server may leave the texts out
    assert_eq!(
        decode(&body(101, 9, &0u32.to_be_bytes())).unwrap(),
        (
            9,
            Answer::Status {
                code: 0,
                message: Vec::new()
            }
        )
    );
    assert_eq!(
        decode(&handle(2, b"\0h")).unwrap(),
        (2, Answer::Handle(b"\0h".to_vec()))
    );
    let mut r = Vec::new();
    s(&mut r, b"abc");
    assert_eq!(
        decode(&body(103, 3, &r)).unwrap(),
        (3, Answer::Data(b"abc".to_vec()))
    );
    let (_, Answer::Name(list)) = decode(&names(4, &[b"a", "한 글".as_bytes()])).unwrap() else {
        panic!()
    };
    assert_eq!(list.len(), 2);
    assert_eq!(list[1].name, "한 글".as_bytes());
    assert_eq!(
        decode(&body(201, 5, b"raw")).unwrap(),
        (5, Answer::Extended(b"raw".to_vec()))
    );
    let (v, ext) = decode_version(&version(&[("copy-data", "1")])).unwrap();
    assert_eq!(v, 3);
    assert_eq!(ext, vec![(b"copy-data".to_vec(), b"1".to_vec())]);
}

#[test]
fn sftp_attributes_skip_extended_pairs_and_keep_large_values() {
    let mut r = Vec::new();
    n(&mut r, 0x8000_000f);
    r.extend_from_slice(&u64::MAX.to_be_bytes());
    for v in [1000, 1001, 0o100644, u32::MAX, u32::MAX - 1, 2] {
        n(&mut r, v);
    }
    for t in ["a", "1", "b", "2"] {
        s(&mut r, t.as_bytes());
    }
    let (_, Answer::Attrs(a)) = decode(&body(105, 1, &r)).unwrap() else {
        panic!()
    };
    assert_eq!(
        a,
        Attrs {
            size: Some(u64::MAX),
            uid_gid: Some((1000, 1001)),
            mode: Some(0o100644),
            times: Some((u32::MAX, u32::MAX - 1)),
        }
    );
}

#[test]
fn sftp_cut_packets_are_bad_at_every_length() {
    for full in [
        status(1, 4, b"why"),
        handle(1, b"h"),
        names(1, &[b"a", b"b"]),
        attrs_answer(1, 5),
    ] {
        for cut in 0..full.len() {
            // a status may end right after its code or its message
            if full[0] == 101 && (cut == 9 || cut == full.len() - 6) {
                continue;
            }
            assert!(decode(&full[..cut]).is_err(), "{cut} of {full:?}");
        }
    }
}

#[test]
fn sftp_name_list_with_a_false_count_is_bad() {
    for count in [3, 1000, u32::MAX] {
        let mut p = names(1, &[b"a", b"b"]);
        p[5..9].copy_from_slice(&count.to_be_bytes());
        assert!(decode(&p).is_err(), "{count}");
    }
    // fewer than the bytes hold is a lie too
    let mut p = names(1, &[b"a", b"b"]);
    p[5..9].copy_from_slice(&1u32.to_be_bytes());
    assert!(decode(&p).is_err());
}

#[test]
fn sftp_lying_lengths_and_unknown_packets_are_bad() {
    assert!(decode(&body(102, 1, &u32::MAX.to_be_bytes())).is_err());
    let mut long = Vec::new();
    s(&mut long, &[b'h'; 257]);
    assert!(decode(&body(102, 1, &long)).is_err(), "a handle too long");
    assert!(decode(&body(99, 1, b"")).is_err());
    assert!(decode(&body(1, 1, b"")).is_err());
    assert!(decode(&[]).is_err());
    let mut r = Vec::new();
    n(&mut r, 0x8000_0000);
    n(&mut r, u32::MAX);
    assert!(decode(&body(105, 1, &r)).is_err(), "too many pairs");
    assert!(decode(&body(105, 1, &0x10u32.to_be_bytes())).is_err());
    assert!(decode_version(&status(1, 0, b"")).is_err());
}

#[test]
fn sftp_packet_above_the_limit_is_refused_before_it_is_read() {
    let mut wire = ((MAX_PACKET + 1) as u32).to_be_bytes().to_vec();
    wire.push(101);
    assert!(read_packet(&mut wire.as_slice()).is_err());
    assert!(read_packet(&mut [0u8, 0, 0, 0].as_slice()).is_err());
    let mut ok = Vec::new();
    s(&mut ok, b"abc");
    assert_eq!(read_packet(&mut ok.as_slice()).unwrap(), b"abc");
    assert!(read_packet(&mut &ok[..ok.len() - 1]).is_err());
}

#[test]
fn sftp_server_text_is_cleaned_and_cut() {
    let t = server_text(b"a\x1b[31m\nb\xe2\x80\xae");
    assert_eq!(t, "a?[31m?b?");
    let long = server_text("한".repeat(1000).as_bytes());
    assert_eq!(long.chars().count(), 300);
}

#[test]
fn sftp_error_messages_follow_the_language() {
    use crate::i18n::{Lang, lang, set_lang};
    let before = lang();
    set_lang(Lang::Ko);
    assert_eq!(SftpError::NoSuchFile.message(), "파일 없음");
    assert_eq!(SftpError::TimedOut.message(), "시간 초과");
    set_lang(Lang::En);
    assert_eq!(SftpError::NoSuchFile.message(), "File not found");
    assert_eq!(failure(4, "why").message(), "The server refused: why");
    // refused here: the server said nothing
    assert_eq!(failure(0, "too long").message(), "too long");
    assert!(
        SftpError::Disconnected("gone".into())
            .message()
            .contains("gone")
    );
    set_lang(before);
}

// ---- against the fake server ----

#[test]
fn sftp_start_fails_within_the_limit_when_no_version_comes() {
    let started = Instant::now();
    let r = try_fake(SHORT, |p| p.hang());
    disconnected(r.map(|_| ()));
    assert!(started.elapsed() < LONG);
}

#[test]
fn sftp_start_gives_up_on_text_that_is_not_sftp() {
    let r = try_fake(LONG, |mut p| {
        let _ = p.to.write_all(b"Welcome to the machine\r\n");
        p.hang();
    });
    disconnected(r.map(|_| ()));
}

#[test]
fn sftp_answers_out_of_order_reach_their_own_requests() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        let got: Vec<Got> = (0..3).filter_map(|_| p.read()).collect();
        for (i, g) in got.iter().enumerate().rev() {
            p.send(&attrs_answer(g.id, i as u64));
        }
        p.hang();
    });
    let sent: Vec<Pending> = [b"a", b"b", b"c"]
        .iter()
        .map(|path| sftp.send(stat_req(*path), &no()).unwrap())
        .collect();
    for (i, pending) in sent.into_iter().enumerate() {
        let Answer::Attrs(a) = pending.wait(LONG, &no()).unwrap() else {
            panic!()
        };
        assert_eq!(a.size, Some(i as u64));
    }
}

#[test]
fn sftp_end_in_the_middle_of_a_packet_disconnects_everyone() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        p.read();
        p.read();
        let _ = p.to.write_all(&[0, 0, 0, 40, 101, 0, 0]);
    });
    let a = sftp.send(stat_req(b"a"), &no()).unwrap();
    let b = sftp.send(stat_req(b"b"), &no()).unwrap();
    disconnected(a.wait(LONG, &no()));
    disconnected(b.wait(LONG, &no()));
    assert!(!sftp.is_alive());
    disconnected(sftp.stat(b"c", &no()));
}

#[test]
fn sftp_answer_for_an_unknown_id_is_ignored() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        let g = p.read().unwrap();
        p.send(&handle(g.id.wrapping_add(77), b"ghost"));
        p.send(&attrs_answer(g.id, 3));
        p.hang();
    });
    assert_eq!(sftp.stat(b"a", &no()).unwrap().size, Some(3));
    assert!(sftp.is_alive());
}

#[test]
fn sftp_bad_packet_gives_the_connection_up() {
    for bad in [
        ((MAX_PACKET + 1) as u32).to_be_bytes().to_vec(),
        vec![0, 0, 0, 5, 77, 0, 0, 255, 255],
    ] {
        let sftp = fake(move |mut p| {
            p.hello(&[]);
            p.read();
            let _ = p.to.write_all(&bad);
            p.hang();
        });
        disconnected(sftp.stat(b"a", &no()));
        assert!(!sftp.is_alive());
    }
}

#[test]
fn sftp_false_name_count_is_a_bad_answer_and_ends_the_connection() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        let a = p.read().unwrap();
        let b = p.read().unwrap();
        let mut packet = names(b.id, &[b"a"]);
        packet[5..9].copy_from_slice(&u32::MAX.to_be_bytes());
        p.send(&packet);
        let _ = a;
        p.hang();
    });
    let other = sftp.send(stat_req(b"o"), &no()).unwrap();
    assert_eq!(sftp.realpath(b".", &no()), Err(SftpError::BadAnswer));
    disconnected(other.wait(LONG, &no()));
}

#[test]
fn sftp_status_codes_become_typed_errors() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        let codes = [
            (2, "n"),
            (3, "d"),
            (FAILURE, "bad\x07"),
            (BAD_MESSAGE, "junction"),
            (8, "u"),
            (1, "eof"),
        ];
        for (code, text) in codes {
            let g = p.read().unwrap();
            p.send(&status(g.id, code, text.as_bytes()));
        }
        // an answer of the wrong kind
        let g = p.read().unwrap();
        p.send(&handle(g.id, b"h"));
        p.hang();
    });
    let want = [
        SftpError::NoSuchFile,
        SftpError::Denied,
        failure(FAILURE, "bad?"),
        // told apart: a junction answers this to READLINK, a folder the other
        failure(BAD_MESSAGE, "junction"),
        SftpError::Unsupported,
        failure(proto::EOF, "eof"),
        SftpError::BadAnswer,
    ];
    for w in want {
        assert_eq!(sftp.remove(b"x", &no()), Err(w));
    }
}

#[test]
fn sftp_slow_request_times_out_and_the_connection_goes_on() {
    let (tell, seen) = mpsc::channel();
    let sftp = fake(move |mut p| {
        p.hello(&[]);
        let slow = p.read().unwrap();
        tell.send(()).unwrap();
        let g = p.read().unwrap();
        p.send(&attrs_answer(slow.id, 1));
        p.send(&attrs_answer(g.id, 2));
        p.hang();
    });
    let slow = sftp.send(stat_req(b"slow"), &no()).unwrap();
    // (on the wire: else it would be taken back)
    seen.recv_timeout(LONG).unwrap();
    assert_eq!(slow.wait(SHORT, &no()), Err(SftpError::TimedOut));
    assert!(sftp.is_alive());
    assert_eq!(sftp.stat(b"next", &no()).unwrap().size, Some(2));
    assert_eq!(sftp.slots(), 0);
}

#[test]
fn sftp_cancel_ends_a_wait_at_once() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        p.hang();
    });
    let cancel = Arc::new(no());
    let pending = sftp.send(stat_req(b"a"), &cancel).unwrap();
    let flag = cancel.clone();
    let setter = std::thread::spawn(move || {
        std::thread::sleep(SHORT);
        flag.store(true, Ordering::SeqCst);
    });
    assert_eq!(pending.wait(LONG, &cancel), Err(SftpError::Cancelled));
    setter.join().unwrap();
    assert_eq!(sftp.slots(), 0);
}

#[test]
fn sftp_is_shared_between_threads() {
    fn shared<T: Send + Sync>() {}
    shared::<Sftp>();
}

#[test]
fn sftp_handle_nobody_waits_for_is_closed() {
    let (tell, closed) = mpsc::channel();
    let (go, gone_ahead) = mpsc::channel::<()>();
    let (answered, was_answered) = mpsc::channel();
    let (tell_read, was_read) = mpsc::channel();
    let sftp = fake(move |mut p| {
        p.hello(&[]);
        // dropped before the answer
        let g = p.read().unwrap();
        tell_read.send(()).unwrap();
        gone_ahead.recv_timeout(LONG).unwrap();
        p.send(&handle(g.id, b"late"));
        let close = p.read().unwrap();
        tell.send((close.kind, close.rest)).unwrap();
        // dropped after the answer
        let g = p.read().unwrap();
        p.send(&handle(g.id, b"early"));
        let other = p.read().unwrap();
        p.send(&attrs_answer(other.id, 0));
        answered.send(()).unwrap();
        let close = p.read().unwrap();
        tell.send((close.kind, close.rest)).unwrap();
        p.hang();
    });
    let open = || Request::Open {
        path: b"f",
        flags: OpenFlags {
            read: true,
            ..OpenFlags::default()
        },
        mode: None,
    };
    let wire = |h: &[u8]| {
        let mut v = Vec::new();
        s(&mut v, h);
        (4u8, v)
    };
    let late = sftp.send(open(), &no()).unwrap();
    was_read.recv_timeout(LONG).unwrap();
    drop(late);
    go.send(()).unwrap();
    assert_eq!(closed.recv_timeout(LONG).unwrap(), wire(b"late"));

    let early = sftp.send(open(), &no()).unwrap();
    // the second answer comes after the handle, so the handle is in by then
    sftp.stat(b"x", &no()).unwrap();
    was_answered.recv_timeout(LONG).unwrap();
    drop(early);
    assert_eq!(closed.recv_timeout(LONG).unwrap(), wire(b"early"));
    assert_eq!(sftp.slots(), 0);
}

#[test]
fn sftp_server_that_does_not_read_blocks_no_caller_for_ever() {
    let mut sftp = fake(|mut p| {
        p.hello(&[]);
        p.hang();
    });
    sftp.limit = SHORT;
    let data = vec![0; 32 * 1024];
    let mut held = Vec::new();
    let full = (0..10_000).find_map(|i| {
        let req = Request::Write {
            handle: b"h",
            offset: i * data.len() as u64,
            data: &data,
        };
        match sftp.send(req, &no()) {
            Ok(p) => {
                held.push(p);
                None
            }
            Err(e) => Some(e),
        }
    });
    assert_eq!(full, Some(SftpError::TimedOut));
    // the queue is bounded
    assert!(held.len() < 400, "{}", held.len());
    let cancel = AtomicBool::new(true);
    let req = Request::Write {
        handle: b"h",
        offset: 0,
        data: &data,
    };
    assert_eq!(
        sftp.send(req, &cancel).map(|_| ()),
        Err(SftpError::Cancelled)
    );
    let token = sftp.token();
    let started = Instant::now();
    drop(held);
    drop(sftp);
    assert!(started.elapsed() < LONG);
    gone(token);
}

#[test]
fn sftp_stop_ends_waiting_requests_and_leaves_no_thread() {
    let sftp = Arc::new(fake(|mut p| {
        p.hello(&[]);
        p.hang();
    }));
    let pending = sftp.send(stat_req(b"a"), &no()).unwrap();
    let waiter = std::thread::spawn(move || pending.wait(LONG, &no()));
    assert!(sftp.is_alive());
    sftp.stop();
    disconnected(waiter.join().unwrap());
    assert!(!sftp.is_alive());
    disconnected(sftp.stat(b"b", &no()));
    sftp.stop();
    let token = sftp.token();
    drop(sftp);
    gone(token);
}

#[test]
fn sftp_read_dir_leaves_dots_out_caps_and_closes() {
    let (tell, closed) = mpsc::channel();
    let sftp = fake(move |mut p| {
        p.hello(&[]);
        for _ in 0..2 {
            let open = p.read().unwrap();
            p.send(&handle(open.id, b"d"));
            let mut batch = 0;
            loop {
                let g = p.read().unwrap();
                if g.kind == 4 {
                    tell.send(()).unwrap();
                    p.send(&status(g.id, 0, b""));
                    break;
                }
                batch += 1;
                match batch {
                    1 => p.send(&names(g.id, &[b".", b"a", b".."])),
                    2 => p.send(&names(g.id, &[b"b", b"c"])),
                    _ => p.send(&status(g.id, 1, b"")),
                }
            }
        }
        p.hang();
    });
    let list = |cap| {
        let (v, more) = sftp.read_dir(b"/d", cap, &no()).unwrap();
        (v.into_iter().map(|e| e.name).collect::<Vec<_>>(), more)
    };
    let all = vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()];
    assert_eq!(list(3), (all.clone(), false));
    closed.recv_timeout(LONG).unwrap();
    assert_eq!(list(2), (all[..2].to_vec(), true));
    closed.recv_timeout(LONG).unwrap();
}

#[test]
fn sftp_read_dir_closes_its_handle_when_cancelled_or_refused() {
    let cancel = Arc::new(no());
    let flag = cancel.clone();
    let (tell, closed) = mpsc::channel();
    let sftp = fake(move |mut p| {
        p.hello(&[]);
        let open = p.read().unwrap();
        p.send(&handle(open.id, b"d"));
        p.read(); // READDIR: never answered
        flag.store(true, Ordering::SeqCst);
        tell.send(p.read().unwrap().kind).unwrap();
        let open = p.read().unwrap();
        p.send(&handle(open.id, b"e"));
        let g = p.read().unwrap();
        p.send(&status(g.id, 3, b""));
        tell.send(p.read().unwrap().kind).unwrap();
        p.hang();
    });
    let r = sftp.read_dir(b"/d", 10, &cancel);
    assert_eq!(r.map(|_| ()), Err(SftpError::Cancelled));
    assert_eq!(closed.recv_timeout(LONG).unwrap(), 4);
    let r = sftp.read_dir(b"/e", 10, &no());
    assert_eq!(r.map(|_| ()), Err(SftpError::Denied));
    assert_eq!(closed.recv_timeout(LONG).unwrap(), 4);
}

#[test]
fn sftp_read_dir_gives_up_on_batches_that_bring_nothing() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        let open = p.read().unwrap();
        p.send(&handle(open.id, b"d"));
        while let Some(g) = p.read() {
            p.send(&names(g.id, &[b"."]));
        }
    });
    let r = sftp.read_dir(b"/d", 10, &no());
    assert_eq!(r.map(|_| ()), Err(SftpError::BadAnswer));
}

#[test]
fn sftp_extension_that_was_not_announced_is_unsupported() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        p.hang();
    });
    assert!(!sftp.has("copy-data"));
    let h = Handle(b"h".to_vec());
    let c = no();
    let e = Err(SftpError::Unsupported);
    assert_eq!(sftp.posix_rename(b"a", b"b", &c), e.clone());
    assert_eq!(sftp.fsync(&h, &c), e.clone());
    assert_eq!(sftp.statvfs(b"/", &c).map(|_| ()), e.clone());
    assert_eq!(sftp.copy_data(&h, 0, 0, &h, 0, &c), e);
    assert_eq!(sftp.max_read(), 32 * 1024);
    assert_eq!(sftp.max_write(), 32 * 1024);
}

#[test]
fn sftp_limits_are_asked_for_and_capped() {
    let sftp = fake(|mut p| {
        p.hello(&[("limits@openssh.com", "1")]);
        let g = p.read().unwrap();
        assert_eq!(g.kind, 200);
        let mut r = Vec::new();
        for v in [u64::MAX, u64::MAX, 100_000, 10] {
            r.extend_from_slice(&v.to_be_bytes());
        }
        p.send(&body(201, g.id, &r));
        p.hang();
    });
    assert!(sftp.has("limits@openssh.com"));
    assert_eq!(sftp.max_read(), 255 * 1024);
    assert_eq!(sftp.max_write(), 100_000);
}

#[test]
fn sftp_read_that_gives_more_than_asked_is_bad() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        let g = p.read().unwrap();
        let mut r = Vec::new();
        s(&mut r, b"too much");
        p.send(&body(103, g.id, &r));
        p.hang();
    });
    let h = Handle(b"h".to_vec());
    assert_eq!(sftp.read(&h, 0, 3, &no()), Err(SftpError::BadAnswer));
}

// ---- children ----

#[cfg(unix)]
fn sh(script: &str) -> Vec<OsString> {
    ["sh", "-c", script].iter().map(OsString::from).collect()
}

#[cfg(unix)]
#[test]
fn sftp_start_reports_what_the_child_said_on_stderr() {
    let r = Sftp::start(&sh("echo 'no such subsystem' >&2; exit 1"), LONG);
    let Err(SftpError::Disconnected(why)) = r.map(|_| ()) else {
        panic!()
    };
    assert!(why.contains("no such subsystem"), "{why}");
}

#[test]
fn sftp_start_of_a_program_that_is_not_there_fails() {
    let r = Sftp::start(&[OsString::from("hdir-no-such-program")], LONG);
    disconnected(r.map(|_| ()));
}

#[cfg(unix)]
#[test]
fn sftp_stop_ends_what_the_child_started() {
    // `sleep` holds the pipes: only ending the group lets the readers finish
    let script = r"printf '\000\000\000\005\002\000\000\000\003'; sleep 600 & wait";
    let sftp = Sftp::start(&sh(script), LONG).unwrap();
    let token = sftp.token();
    drop(sftp);
    gone(token);
}

// ---- the real sftp-server, without a network ----

/// The server on a temporary folder, or `None` (said out loud) where there is
/// no `sftp-server`.
fn real() -> Option<(Sftp, tempfile::TempDir)> {
    let Some(program) = crate::testutil::sftp_server() else {
        if cfg!(target_os = "macos") {
            panic!("every Mac has one");
        }
        eprintln!("skipped: no sftp-server on this machine");
        return None;
    };
    let dir = tempfile::tempdir().unwrap();
    let sftp = Sftp::start(&[program.into_os_string()], LONG).unwrap();
    Some((sftp, dir))
}

/// A local path as the server writes it.
fn remote_path(p: &std::path::Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        p.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        format!("/{}", p.to_string_lossy().replace('\\', "/")).into_bytes()
    }
}

const NEW: OpenFlags = OpenFlags {
    read: false,
    write: true,
    create: true,
    excl: true,
    trunc: false,
};

const READ: OpenFlags = OpenFlags {
    read: true,
    write: false,
    create: false,
    excl: false,
    trunc: false,
};

#[cfg(unix)]
#[test]
fn sftp_real_server_lists_awkward_names() {
    let Some((sftp, dir)) = real() else { return };
    let mut want = vec![
        "한글 파일".to_string(),
        "a b".into(),
        "it's \"q\"".into(),
        "two\nlines".into(),
    ];
    for name in &want {
        std::fs::write(dir.path().join(name), name).unwrap();
    }
    let (list, more) = sftp.read_dir(&remote_path(dir.path()), 100, &no()).unwrap();
    assert!(!more);
    let mut got: Vec<String> = list
        .iter()
        .map(|e| String::from_utf8(e.name.clone()).unwrap())
        .collect();
    got.sort();
    want.sort();
    assert_eq!(got, want);
    for e in &list {
        assert_eq!(e.attrs.size, Some(e.name.len() as u64));
    }
    let (list, more) = sftp.read_dir(&remote_path(dir.path()), 2, &no()).unwrap();
    assert_eq!((list.len(), more), (2, true));
}

#[test]
fn sftp_real_server_moves_three_megabytes_with_many_requests_in_flight() {
    let Some((sftp, dir)) = real() else { return };
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let path = remote_path(&dir.path().join("big 파일"));
    let chunk = sftp.max_write().min(32 * 1024);
    let c = no();

    let h = sftp.open(&path, NEW, Some(0o644), &c).unwrap();
    let mut flying = std::collections::VecDeque::new();
    for (i, part) in data.chunks(chunk).enumerate() {
        flying.push_back(
            sftp.send(
                Request::Write {
                    handle: &h.0,
                    offset: (i * chunk) as u64,
                    data: part,
                },
                &c,
            )
            .unwrap(),
        );
        if flying.len() == 16 {
            flying.pop_front().unwrap().wait(LONG, &c).unwrap();
        }
    }
    for p in flying {
        p.wait(LONG, &c).unwrap();
    }
    assert_eq!(sftp.fstat(&h, &c).unwrap().size, Some(data.len() as u64));
    if sftp.has("fsync@openssh.com") {
        sftp.fsync(&h, &c).unwrap();
    }
    sftp.close(h, &c).unwrap();
    assert_eq!(std::fs::read(dir.path().join("big 파일")).unwrap(), data);

    let h = sftp.open(&path, READ, None, &c).unwrap();
    let flying: Vec<(usize, Pending)> = (0..data.len())
        .step_by(chunk)
        .map(|at| {
            let req = Request::Read {
                handle: &h.0,
                offset: at as u64,
                len: chunk as u32,
            };
            (at, sftp.send(req, &c).unwrap())
        })
        .collect();
    let mut back = Vec::new();
    for (at, pending) in flying {
        let Answer::Data(part) = pending.wait(LONG, &c).unwrap() else {
            panic!()
        };
        // a short read: the rest is asked for again
        let mut got = part;
        let want = chunk.min(data.len() - at);
        while got.len() < want {
            let more = sftp
                .read(&h, (at + got.len()) as u64, (want - got.len()) as u32, &c)
                .unwrap();
            assert!(!more.is_empty());
            got.extend(more);
        }
        back.extend(got);
    }
    assert_eq!(back, data);
    assert_eq!(sftp.read(&h, data.len() as u64, 10, &c).unwrap(), b"");
    sftp.close(h, &c).unwrap();

    // `write` cuts what is longer than one request
    let whole = remote_path(&dir.path().join("whole"));
    let h = sftp.open(&whole, NEW, None, &c).unwrap();
    sftp.write(&h, 0, &data, &c).unwrap();
    sftp.close(h, &c).unwrap();
    assert_eq!(std::fs::read(dir.path().join("whole")).unwrap(), data);
}

#[test]
fn sftp_real_server_keeps_existing_files_from_create_and_rename() {
    let Some((sftp, dir)) = real() else { return };
    let c = no();
    std::fs::write(dir.path().join("a"), "A").unwrap();
    std::fs::write(dir.path().join("b"), "B").unwrap();
    let a = remote_path(&dir.path().join("a"));
    let b = remote_path(&dir.path().join("b"));
    assert!(matches!(
        sftp.open(&a, NEW, None, &c),
        Err(SftpError::Failure { .. })
    ));
    assert!(sftp.rename(&a, &b, &c).is_err());
    assert_eq!(std::fs::read(dir.path().join("b")).unwrap(), b"B");
    if sftp.has("posix-rename@openssh.com") {
        sftp.posix_rename(&a, &b, &c).unwrap();
        assert_eq!(std::fs::read(dir.path().join("b")).unwrap(), b"A");
        assert!(!dir.path().join("a").exists());
    } else {
        eprintln!("skipped: no posix-rename");
    }
}

#[cfg(unix)]
#[test]
fn sftp_real_server_sees_a_link_as_a_link() {
    let Some((sftp, dir)) = real() else { return };
    let c = no();
    std::fs::write(dir.path().join("target"), "12345").unwrap();
    let link = dir.path().join("link");
    sftp.symlink(b"target", &remote_path(&link), &c).unwrap();
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        std::path::Path::new("target")
    );
    let l = sftp.lstat(&remote_path(&link), &c).unwrap();
    assert_eq!(l.mode.unwrap() & 0o170000, 0o120000);
    let s = sftp.stat(&remote_path(&link), &c).unwrap();
    assert_eq!(s.mode.unwrap() & 0o170000, 0o100000);
    assert_eq!(s.size, Some(5));
    assert_eq!(sftp.readlink(&remote_path(&link), &c).unwrap(), b"target");
    // realpath follows it
    let real = sftp.realpath(&remote_path(&link), &c).unwrap();
    assert!(real.ends_with(b"/target"));
}

#[test]
fn sftp_real_server_makes_changes_and_removes() {
    let Some((sftp, dir)) = real() else { return };
    let c = no();
    let folder = dir.path().join("새 폴더");
    let file = folder.join("f");
    sftp.mkdir(&remote_path(&folder), Some(0o755), &c).unwrap();
    assert!(folder.is_dir());
    let h = sftp.open(&remote_path(&file), NEW, None, &c).unwrap();
    let stamp = |t| Attrs {
        times: Some((t, t)),
        ..Attrs::default()
    };
    sftp.fsetstat(&h, &stamp(1_000_000), &c).unwrap();
    sftp.close(h, &c).unwrap();
    sftp.setstat(&remote_path(&file), &stamp(3_000_000_000), &c)
        .unwrap();
    let a = sftp.stat(&remote_path(&file), &c).unwrap();
    assert_eq!(a.times.map(|t| t.1), Some(3_000_000_000));
    assert!(sftp.rmdir(&remote_path(&folder), &c).is_err());
    sftp.remove(&remote_path(&file), &c).unwrap();
    assert_eq!(
        sftp.lstat(&remote_path(&file), &c),
        Err(SftpError::NoSuchFile)
    );
    sftp.rmdir(&remote_path(&folder), &c).unwrap();
    assert!(!folder.exists());
    if sftp.has("statvfs@openssh.com") {
        let v = sftp.statvfs(&remote_path(dir.path()), &c).unwrap();
        assert!(v.blocks >= v.bfree && v.frsize > 0, "{v:?}");
    }
    if sftp.has("copy-data") {
        std::fs::write(dir.path().join("from"), "0123456789").unwrap();
        let from = sftp
            .open(&remote_path(&dir.path().join("from")), READ, None, &c)
            .unwrap();
        let to = sftp
            .open(&remote_path(&dir.path().join("to")), NEW, None, &c)
            .unwrap();
        sftp.copy_data(&from, 2, 5, &to, 0, &c).unwrap();
        sftp.close(from, &c).unwrap();
        sftp.close(to, &c).unwrap();
        assert_eq!(std::fs::read(dir.path().join("to")).unwrap(), b"23456");
    }
}

// ---- after the review ----

/// Kind and body of the requests no other test spells out.
#[test]
fn sftp_other_requests_are_encoded_as_their_descriptions_say() {
    let long = |v: &mut Vec<u8>, x: u64| v.extend_from_slice(&x.to_be_bytes());
    let text = |t: &[u8]| {
        let mut v = Vec::new();
        s(&mut v, t);
        v
    };
    let attrs = Attrs {
        size: Some(5),
        uid_gid: Some((501, 20)),
        mode: Some(0o644),
        times: Some((1, 2)),
    };
    let mut all = Vec::new();
    n(&mut all, 1 | 2 | 4 | 8);
    long(&mut all, 5);
    for x in [501, 20, 0o644, 1, 2] {
        n(&mut all, x);
    }
    let (from, to) = (b"f".as_slice(), b"t".as_slice());
    let mut read = text(b"h");
    long(&mut read, 9);
    n(&mut read, 7);
    let mut copy = [text(b"copy-data"), text(from)].concat();
    long(&mut copy, 1);
    long(&mut copy, 2);
    s(&mut copy, to);
    long(&mut copy, 3);
    let read_req = Request::Read {
        handle: b"h",
        offset: 9,
        len: 7,
    };
    let copy_req = Request::CopyData {
        from,
        from_offset: 1,
        len: 2,
        to,
        to_offset: 3,
    };
    let no_attrs = [0; 4].to_vec();
    let table = [
        (Request::Close { handle: b"h" }, 4, text(b"h")),
        (read_req, 5, read),
        (Request::Lstat { path: b"p" }, 7, text(b"p")),
        (Request::Fstat { handle: b"h" }, 8, text(b"h")),
        (
            Request::Setstat { path: b"p", attrs },
            9,
            [text(b"p"), all.clone()].concat(),
        ),
        (
            Request::Fsetstat {
                handle: b"h",
                attrs,
            },
            10,
            [text(b"h"), all].concat(),
        ),
        (Request::Opendir { path: b"p" }, 11, text(b"p")),
        (Request::Readdir { handle: b"h" }, 12, text(b"h")),
        (Request::Remove { path: b"p" }, 13, text(b"p")),
        (
            Request::Mkdir {
                path: b"p",
                mode: None,
            },
            14,
            [text(b"p"), no_attrs].concat(),
        ),
        (Request::Rmdir { path: b"p" }, 15, text(b"p")),
        (Request::Realpath { path: b"p" }, 16, text(b"p")),
        (Request::Stat { path: b"p" }, 17, text(b"p")),
        (
            Request::Rename { from, to },
            18,
            [text(from), text(to)].concat(),
        ),
        (Request::Readlink { path: b"p" }, 19, text(b"p")),
        (Request::Limits, 200, text(b"limits@openssh.com")),
        (
            Request::Fsync { handle: b"h" },
            200,
            [text(b"fsync@openssh.com"), text(b"h")].concat(),
        ),
        (
            Request::Statvfs { path: b"p" },
            200,
            [text(b"statvfs@openssh.com"), text(b"p")].concat(),
        ),
        (copy_req, 200, copy),
    ];
    for (request, kind, rest) in table {
        assert_eq!(encode(3, &request)[4..], body(kind, 3, &rest), "{kind}");
    }
}

/// What was given up while it still stood in line must never be done.
#[test]
fn sftp_request_given_up_in_the_queue_is_never_sent() {
    let (go, wait) = mpsc::channel::<()>();
    let (tell, seen) = mpsc::channel();
    let sftp = fake(move |mut p| {
        p.hello(&[]);
        wait.recv().unwrap();
        while let Some(g) = p.read() {
            tell.send(g.kind).unwrap();
            p.send(&attrs_answer(g.id, 0));
        }
    });
    // more than the pipe takes: the writing thread is held by the first ones
    let data = vec![0; 32 * 1024];
    let req = |offset| Request::Write {
        handle: b"h",
        offset,
        data: &data,
    };
    let held: Vec<_> = (0..20).map(|i| sftp.send(req(i), &no()).unwrap()).collect();
    let remove = sftp.send(Request::Remove { path: b"/x" }, &no()).unwrap();
    let before = sftp.shared.lock().queued;
    // it never left, so it is sure that nothing was done
    assert_eq!(remove.wait(SHORT, &no()), Err(SftpError::TimedOut));
    assert!(sftp.shared.lock().queued < before);
    go.send(()).unwrap();
    for h in held {
        h.wait(LONG, &no()).unwrap();
    }
    sftp.stat(b"after", &no()).unwrap();
    let kinds: Vec<u8> = seen.try_iter().collect();
    assert_eq!((kinds.len(), kinds.last()), (21, Some(&17)));
    assert!(!kinds.contains(&13), "the REMOVE was sent: {kinds:?}");
}

/// Sent and not answered: nobody may say that it failed.
#[test]
fn sftp_change_without_an_answer_is_called_unsure() {
    let unsure = |r| assert!(matches!(r, Err(SftpError::Unsure(_))), "{r:?}");
    let (tell, seen) = mpsc::channel();
    let sftp = fake(move |mut p| {
        p.hello(&[]);
        for _ in 0..3 {
            p.read().unwrap();
            tell.send(()).unwrap();
        }
        // then the connection ends
    });
    let send = |r| {
        let pending = sftp.send(r, &no()).unwrap();
        seen.recv().unwrap();
        pending
    };
    let remove = send(Request::Remove { path: b"/x" });
    unsure(remove.wait(SHORT, &no()).map(|_| ()));
    // asking changes nothing
    let ask = send(stat_req(b"/x"));
    assert_eq!(ask.wait(SHORT, &no()), Err(SftpError::TimedOut));
    let rename = send(Request::Rename {
        from: b"a",
        to: b"b",
    });
    unsure(rename.wait(LONG, &no()).map(|_| ()));
    assert!(!sftp.is_alive());
    let why = SftpError::Unsure("gone".into()).message();
    assert!(why.contains("gone") && why.chars().count() > 10, "{why}");
}

#[test]
fn sftp_status_that_says_the_connection_is_lost_ends_it() {
    for code in [6, 7] {
        let sftp = fake(move |mut p| {
            p.hello(&[]);
            let g = p.read().unwrap();
            p.send(&status(g.id, code, b"lost"));
            p.hang();
        });
        disconnected(sftp.stat(b"a", &no()));
        disconnected(sftp.stat(b"b", &no()));
        assert!(!sftp.is_alive());
    }
}

/// `Drop` may run on the UI thread.
#[test]
fn sftp_drop_does_not_wait_for_the_end_of_the_child() {
    let (from, _keep) = std::io::pipe().unwrap();
    let (mut greet, to) = (_keep, std::io::sink());
    let mut hello = vec![0, 0, 0, 5, 2];
    n(&mut hello, 3);
    greet.write_all(&hello).unwrap();
    let (release, held) = mpsc::channel::<()>();
    let (tell, stopped) = mpsc::channel();
    let stop: Stopper = Box::new(move || {
        let released = held.recv_timeout(LONG).is_ok();
        drop(greet);
        tell.send(released).unwrap();
    });
    let sftp = Sftp::over(from, to, stop, LONG).unwrap();
    let token = sftp.token();
    drop(sftp);
    release.send(()).unwrap();
    assert!(stopped.recv().unwrap(), "drop waited for the stopper");
    gone(token);
}

#[test]
fn sftp_panic_in_the_reading_thread_ends_the_connection() {
    struct Bad(std::io::Cursor<Vec<u8>>, mpsc::Receiver<()>);
    impl Read for Bad {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.read(buf)? {
                0 => {
                    let _ = self.1.recv();
                    panic!("on purpose: a bug in the reading thread")
                }
                k => Ok(k),
            }
        }
    }
    let mut hello = vec![0, 0, 0, 5, 2];
    n(&mut hello, 3);
    let (go, wait) = mpsc::channel();
    let from = Bad(std::io::Cursor::new(hello), wait);
    let sftp = Sftp::over(from, std::io::sink(), Box::new(|| {}), LONG).unwrap();
    let pending = sftp.send(stat_req(b"a"), &no()).unwrap();
    go.send(()).unwrap();
    disconnected(pending.wait(LONG, &no()));
    assert!(!sftp.is_alive());
}

#[test]
fn sftp_read_dir_stops_at_its_bytes_too() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        let open = p.read().unwrap();
        p.send(&handle(open.id, b"d"));
        while let Some(g) = p.read() {
            // for ever
            p.send(&names(g.id, &[&[b'n'; 1000]]));
        }
    });
    let (list, more) = sftp
        .read_dir_within(b"/d", usize::MAX, 10_000, LIST_TIME, &no())
        .unwrap();
    assert_eq!((list.len(), more), (10, true));
}

/// Each answer comes in time, but there is no end to them.
#[test]
fn sftp_read_dir_stops_at_its_time_with_what_has_come() {
    let sftp = fake(|mut p| {
        p.hello(&[]);
        let open = p.read().unwrap();
        p.send(&handle(open.id, b"d"));
        while let Some(g) = p.read() {
            std::thread::sleep(Duration::from_millis(5));
            p.send(&names(g.id, &[b"n"]));
        }
    });
    let time = Duration::from_millis(60);
    let (list, more) = sftp
        .read_dir_within(b"/d", usize::MAX, LIST_BYTES, time, &no())
        .unwrap();
    assert!(more && list.len() <= 12, "{}", list.len());
    assert!(sftp.is_alive());
}
