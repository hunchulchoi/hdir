//! HDIR-521: names asked of Everything (voidtools), which keeps an index of
//! whole drives on Windows. It is asked as its own `es.exe` asks, by messages
//! between two windows (`everything_ipc.h`: QUERY2 and LIST2), and that
//! program is not needed: the settings somebody saved for it would change
//! what it says.

use std::path::PathBuf;
use std::sync::Arc;

/// Names in one answer. (Everything copies an answer as a whole, and a
/// question for one letter may have a million.)
pub const PAGE: u32 = 10_000;

/// Names at the end of a part that are asked for again with the next one: up
/// to so many may be gone meanwhile without another being missed.
pub const AGAIN: u32 = 100;

/// A part of the answer to a question.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// Names there are.
    pub total: u32,
    /// Names in this part, also those that cannot be read.
    pub count: u32,
    pub paths: Vec<PathBuf>,
}

/// Why there is no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum No {
    /// Everything does not run.
    Away,
    /// It runs, and is not ready or does not answer.
    Silent,
    /// Nobody waits for it any more.
    Stopped,
}

/// Ask for a text: from which name on, how many, and whether to give up.
pub type Ask = Arc<dyn Fn(&str, u32, u32, &dyn Fn() -> bool) -> Result<Page, No> + Send + Sync>;

/// What Everything is asked for `globs` (with `*` as the only wildcard).
/// In quotes nothing else has a meaning (measured with 1.4.1: `!`, `|`,
/// `ext:`, `%TEMP%`, `&amp;`), and a `\` would ask for whole paths. Accents
/// count for nothing, so that the answer may have more than was asked for.
/// Empty when no name can fit: a glob of signs that no name has would
/// otherwise ask for every file.
pub fn question(globs: &[String]) -> String {
    use unicode_normalization::UnicodeNormalization;
    let mut all = Vec::new();
    for g in globs {
        // a disk may hold a name composed or in pieces
        let pieces: String = g.nfd().collect();
        all.extend((pieces != *g).then_some(pieces));
        all.push(g.clone());
    }
    let quoted = |g: &String| {
        let g = crate::name_index::with_wildcards(g, "*\"\\/", '*');
        (g != "*").then(|| format!("\"{g}\""))
    };
    all.iter().filter_map(quoted).collect::<Vec<_>>().join("|")
}

/// `EVERYTHING_IPC_QUERY2_REQUEST_FULL_PATH_AND_NAME`.
const WHOLE_PATH: u32 = 4;
/// `EVERYTHING_IPC_SORT_NAME_ASCENDING`: the one order it always has.
const BY_NAME: u32 = 1;

/// The question as Everything reads it: seven numbers and the text. The
/// answer goes to `window`, with `mark` on it.
#[cfg_attr(not(windows), allow(dead_code))]
fn request(window: u32, mark: u32, from: u32, most: u32, text: &str) -> Vec<u8> {
    // (no flag: case and accents aside, names and not paths)
    let numbers = [window, mark, 0, from, most, WHOLE_PATH, BY_NAME];
    let mut out: Vec<u8> = numbers.iter().flat_map(|n| n.to_le_bytes()).collect();
    out.extend(text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    out
}

/// The answer that Everything sent; `None` when it is not one.
#[cfg_attr(not(windows), allow(dead_code))]
fn page(bytes: &[u8]) -> Option<Page> {
    let part = |at: usize, len: usize| bytes.get(at..at.checked_add(len)?);
    let number = |at: usize| Some(u32::from_le_bytes(part(at, 4)?.try_into().ok()?));
    // the names there are, those sent, from which on, what is told, the order
    let (total, count, told) = (number(0)?, number(4)?, number(12)?);
    number(16)?;
    if told != WHOLE_PATH {
        return None;
    }
    // for each name two numbers: what it is, and where its text is
    let list = part(20, (count as usize).checked_mul(8)?)?;
    let mut paths = Vec::with_capacity(count as usize);
    for item in list.as_chunks::<4>().0.as_chunks::<2>().0 {
        let at = u32::from_le_bytes(item[1]) as usize;
        let text = part(at.checked_add(4)?, (number(at)? as usize).checked_mul(2)?)?;
        let units = text.as_chunks::<2>().0.iter();
        let wide: Vec<u16> = units.map(|c| u16::from_le_bytes(*c)).collect();
        paths.push(path(&wide));
    }
    Some(Page {
        total,
        count,
        paths,
    })
}

#[cfg(windows)]
fn path(wide: &[u16]) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    std::ffi::OsString::from_wide(wide).into()
}

#[cfg(not(windows))]
fn path(wide: &[u16]) -> PathBuf {
    String::from_utf16_lossy(wide).into()
}

#[cfg(windows)]
pub use win::ask;

#[cfg(windows)]
mod win {
    use super::*;
    use std::cell::RefCell;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// `EVERYTHING_IPC_IS_DB_LOADED`, asked with `WM_USER`.
    const IS_LOADED: usize = 401;
    /// `EVERYTHING_IPC_COPYDATA_QUERY2W`.
    const QUERY: usize = 18;
    /// For Everything to take a message.
    const TO_TAKE: u32 = 5_000;
    /// For Everything to answer (it may be updating its index).
    const TO_ANSWER: Duration = Duration::from_secs(30);
    /// A longer answer is not taken.
    const LONGEST: usize = 256 << 20;

    /// See [`Ask`]. Blocking: for a worker.
    pub fn ask(text: &str, from: u32, most: u32, stopped: &dyn Fn() -> bool) -> Result<Page, No> {
        ask_window(&CLASSES, text, from, most, stopped)
    }

    /// The window of Everything, and that of the trial versions of 1.5.
    const CLASSES: [&str; 2] = [
        "EVERYTHING_TASKBAR_NOTIFICATION",
        "EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)",
    ];

    /// What the window of this thread waits for.
    struct Waiting {
        mark: u32,
        answer: Option<Vec<u8>>,
    }

    thread_local! {
        static WAITING: RefCell<Option<Waiting>> = const { RefCell::new(None) };
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// Takes the answer that the thread waits for.
    unsafe extern "system" fn receive(w: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if m != WM_COPYDATA || lp == 0 {
            // SAFETY: as it came
            return unsafe { DefWindowProcW(w, m, wp, lp) };
        }
        // SAFETY: the system gives a copy of the struct and of its data, which
        // live until this returns
        let (mark, bytes) = unsafe {
            let data = &*(lp as *const COPYDATASTRUCT);
            let len = data.cbData as usize;
            if data.lpData.is_null() || len > LONGEST {
                return 0;
            }
            let bytes = std::slice::from_raw_parts(data.lpData as *const u8, len);
            (data.dwData, bytes)
        };
        let taken = WAITING.try_with(|w| {
            let Ok(mut w) = w.try_borrow_mut() else {
                return false;
            };
            // (an old question's, or somebody else's)
            let Some(w) = w.as_mut().filter(|w| w.mark as usize == mark) else {
                return false;
            };
            w.answer = Some(bytes.to_vec());
            true
        });
        taken.unwrap_or(false) as LRESULT
    }

    /// A window that is never seen, for one answer.
    struct Own(HWND);

    impl Own {
        fn new(mark: u32) -> Option<Own> {
            static CLASS: std::sync::Once = std::sync::Once::new();
            let name = wide("hdir-everything-answer");
            // SAFETY: the strings live through the calls; the function of the
            // class is part of the program
            unsafe {
                let program = GetModuleHandleW(null());
                CLASS.call_once(|| {
                    let class = WNDCLASSEXW {
                        cbSize: size_of::<WNDCLASSEXW>() as u32,
                        lpfnWndProc: Some(receive),
                        hInstance: program,
                        lpszClassName: name.as_ptr(),
                        ..std::mem::zeroed()
                    };
                    RegisterClassExW(&class);
                });
                // (without its class there is no window)
                let w = CreateWindowExW(
                    0,
                    name.as_ptr(),
                    null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    null_mut(),
                    program,
                    null(),
                );
                if w.is_null() {
                    return None;
                }
                // as administrator: an Everything that is not may answer
                ChangeWindowMessageFilterEx(w, WM_COPYDATA, MSGFLT_ALLOW, null_mut());
                WAITING.set(Some(Waiting { mark, answer: None }));
                Some(Own(w))
            }
        }

        fn answer(&self) -> Option<Vec<u8>> {
            WAITING.with_borrow_mut(|w| w.as_mut()?.answer.take())
        }
    }

    impl Drop for Own {
        fn drop(&mut self) {
            // SAFETY: a window of this thread
            unsafe { DestroyWindow(self.0) };
            WAITING.set(None);
        }
    }

    /// Send a message and wait for it to be handled, but not for ever.
    fn send(to: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> Option<usize> {
        let mut said = 0;
        // SAFETY: what `lp` points to lives through the call
        let done = unsafe {
            let how = SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT;
            SendMessageTimeoutW(to, message, wp, lp, how, TO_TAKE, &mut said)
        };
        (done != 0).then_some(said)
    }

    pub(super) fn ask_window(
        classes: &[&str],
        text: &str,
        from: u32,
        most: u32,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Page, No> {
        static MARK: AtomicU32 = AtomicU32::new(1);
        let mut found = classes.iter().map(|class| {
            // SAFETY: a string that ends with 0
            unsafe { FindWindowW(wide(class).as_ptr(), null()) }
        });
        let everything = found.find(|w| !w.is_null()).ok_or(No::Away)?;
        // (while it loads it knows no names; before 1.4 it says nothing)
        if !matches!(send(everything, WM_USER, IS_LOADED, 0), Some(1..)) {
            return Err(No::Silent);
        }
        let mark = MARK.fetch_add(1, Ordering::Relaxed);
        let own = Own::new(mark).ok_or(No::Silent)?;
        // (a window has a number of 32 bits, on 64 as well)
        let asked = request(own.0 as usize as u32, mark, from, most, text);
        let data = COPYDATASTRUCT {
            dwData: QUERY,
            cbData: asked.len() as u32,
            lpData: asked.as_ptr() as *mut _,
        };
        let data = &data as *const COPYDATASTRUCT as LPARAM;
        if !matches!(
            send(everything, WM_COPYDATA, own.0 as WPARAM, data),
            Some(1..)
        ) {
            return Err(No::Silent);
        }
        let until = Instant::now() + TO_ANSWER;
        loop {
            // SAFETY: the messages of this thread, which has no other window
            unsafe {
                let mut m = std::mem::zeroed();
                while PeekMessageW(&mut m, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&m);
                }
            }
            if let Some(bytes) = own.answer() {
                return page(&bytes).ok_or(No::Silent);
            }
            if stopped() {
                return Err(No::Stopped);
            }
            // SAFETY: only looks whether it is there
            if Instant::now() > until || unsafe { IsWindow(everything) } == 0 {
                return Err(No::Silent);
            }
            // SAFETY: waits for a message to this thread, or 50 ms
            unsafe {
                MsgWaitForMultipleObjectsEx(0, null(), 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::pattern::Matcher;

    fn asked(text: &str) -> String {
        question(&Matcher::new(text).globs())
    }

    #[test]
    fn a_name_is_asked_in_quotes_with_its_wildcards() {
        assert_eq!(asked("Report"), "\"*report*\"");
        assert_eq!(asked("*.toml"), "\"*.toml\"");
        assert_eq!(asked("my file?.md"), "\"my file*.md\"");
        assert_eq!(asked("a.txt; *.md"), "\"*a.txt*\"|\"*.md\"");
        // a disk may hold a name composed or in pieces
        assert_eq!(asked("가"), "\"*\u{1100}\u{1161}*\"|\"*가*\"");
    }

    /// What is typed stays a name: it ends no quotes, and nothing in quotes
    /// means anything else (measured with 1.4.1).
    #[test]
    fn a_name_cannot_leave_its_quotes() {
        for (typed, text) in [
            ("a\" | c:\\ \"b", "\"*a* | c:* *b*\""),
            ("!x <y> ext:md", "\"*!x <y> ext:md*\""),
            ("50% [a](1)&amp;", "\"*50% [a](1)&amp*\""),
            // no name has one of these: not a question for every file there is
            ("//;x", "\"*x*\""),
            ("//", ""),
            ("a\nb", "\"*a*b*\""),
            // no letter comes back from its capital
            ("ΟΔΟΣ", "\"*οδο*\""),
            ("STRAẞE", "\"*stra*e*\""),
        ] {
            assert_eq!(asked(typed), text, "{typed}");
        }
    }

    fn numbers(all: &[u32]) -> Vec<u8> {
        all.iter().flat_map(|n| n.to_le_bytes()).collect()
    }

    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn a_request_is_seven_numbers_and_the_text() {
        let mut want = numbers(&[77, 5, 0, 20, 10, 4, 1]);
        want.extend(wide("\"가\"\0"));
        assert_eq!(request(77, 5, 20, 10, "\"가\""), want);
    }

    /// An answer with `total` names, of which these are sent.
    pub(crate) fn answer(total: u32, paths: &[&str]) -> Vec<u8> {
        let count = paths.len() as u32;
        let mut out = numbers(&[total, count, 0, 4, 1]);
        let mut data = Vec::new();
        for p in paths {
            let at = 20 + 8 * count + data.len() as u32;
            out.extend(numbers(&[0, at]));
            data.extend(numbers(&[p.encode_utf16().count() as u32]));
            data.extend(wide(p));
            data.extend(wide("\0"));
        }
        out.extend(data);
        out
    }

    #[test]
    fn an_answer_is_read_and_a_broken_one_is_none() {
        let paths = [r"C:\a b\보고서.txt", r"\\server\share\📁"];
        let good = answer(9, &paths);
        let want = Page {
            total: 9,
            count: 2,
            paths: paths.map(PathBuf::from).to_vec(),
        };
        assert_eq!(page(&good), Some(want));
        let none = answer(0, &[]);
        assert_eq!(page(&none), Some(Page::default()));
        // cut off anywhere it is refused, and reads nothing outside
        for n in 0..good.len() - 2 {
            assert_eq!(page(&good[..n]), None, "{n} bytes");
        }
        for (at, n) in [(4, u32::MAX), (12, 1), (24, u32::MAX), (24, 1 << 20)] {
            let mut bad = good.clone();
            bad[at..at + 4].copy_from_slice(&n.to_le_bytes());
            assert_eq!(page(&bad), None, "{n} at {at}");
        }
        let mut long = good.clone();
        long[36..40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(page(&long), None, "a name longer than the answer");
    }

    /// A window that answers as Everything does. (No test asks the real one.)
    #[cfg(windows)]
    mod with_a_window {
        use super::super::win::ask_window;
        use super::*;
        use std::cell::RefCell;
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::{Mutex, mpsc};
        use std::time::{Duration, Instant};
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;

        #[derive(Clone, Copy, PartialEq)]
        enum How {
            Answers,
            Loading,
            Refuses,
            SaysNothing,
            Leaves,
        }

        type Seen = Arc<Mutex<Vec<(Vec<u32>, String)>>>;

        struct Server {
            class: String,
            window: usize,
            seen: Seen,
            thread: Option<std::thread::JoinHandle<()>>,
        }

        struct State {
            how: How,
            seen: Seen,
            /// The window that waits, and its mark.
            to: Option<(u32, u32)>,
        }

        thread_local! {
            static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
        }

        fn z(text: &str) -> Vec<u16> {
            text.encode_utf16().chain([0]).collect()
        }

        fn reply(to: u32, mark: u32, bytes: &[u8]) {
            let data = COPYDATASTRUCT {
                dwData: mark as usize,
                cbData: bytes.len() as u32,
                lpData: bytes.as_ptr() as *mut _,
            };
            // SAFETY: the data lives until the message is handled
            unsafe {
                SendMessageW(
                    to as usize as HWND,
                    WM_COPYDATA,
                    0,
                    &data as *const _ as LPARAM,
                );
            }
        }

        unsafe extern "system" fn serve(w: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            let how = STATE.with_borrow(|s| s.as_ref().map(|s| s.how));
            match (m, how) {
                (WM_USER, Some(how)) if wp == 401 => return (how != How::Loading) as LRESULT,
                (WM_COPYDATA, Some(how)) => {
                    if how == How::Refuses {
                        return 0;
                    }
                    // SAFETY: the system gives a copy that lives for this call
                    let bytes = unsafe {
                        let data = &*(lp as *const COPYDATASTRUCT);
                        // (a panic here would end all the tests)
                        if data.dwData != 18 || data.cbData < 30 {
                            return 0;
                        }
                        std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize)
                    };
                    let word = |c: &[u8]| u32::from_le_bytes(c.try_into().unwrap());
                    let n: Vec<u32> = bytes[..28].chunks(4).map(word).collect();
                    let text = bytes[28..].chunks(2);
                    let text: Vec<u16> = text.map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    let text = String::from_utf16(&text).unwrap();
                    STATE.with_borrow_mut(|s| {
                        let s = s.as_mut().unwrap();
                        s.to = Some((n[0], n[1]));
                        s.seen.lock().unwrap().push((n, text));
                    });
                    // SAFETY: a message to this window
                    unsafe { PostMessageW(w, WM_APP, 0, 0) };
                    return 1;
                }
                (WM_APP, Some(how)) => {
                    let to = STATE.with_borrow_mut(|s| s.as_mut().unwrap().to.take());
                    if let (Some((to, mark)), How::Answers) = (to, how) {
                        reply(to, mark.wrapping_add(1), &answer(1, &[r"C:\not asked"]));
                        reply(to, mark, &answer(3, &[r"C:\보고서.txt", r"D:\x"]));
                    } else if how == How::Leaves {
                        // SAFETY: the window of this thread
                        unsafe { DestroyWindow(w) };
                    }
                    return 0;
                }
                (WM_CLOSE, _) => {
                    // SAFETY: the window of this thread
                    unsafe { DestroyWindow(w) };
                    return 0;
                }
                (WM_DESTROY, _) => {
                    // SAFETY: ends the loop of this thread
                    unsafe { PostQuitMessage(0) };
                    return 0;
                }
                _ => {}
            }
            // SAFETY: as it came
            unsafe { DefWindowProcW(w, m, wp, lp) }
        }

        fn server(how: How) -> Server {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let class = format!("hdir-test-{}-{n}", std::process::id());
            let seen = Seen::default();
            let (tx, rx) = mpsc::channel();
            let (name, log) = (z(&class), Arc::clone(&seen));
            let thread = std::thread::spawn(move || {
                let state = State {
                    how,
                    seen: log,
                    to: None,
                };
                STATE.set(Some(state));
                // SAFETY: a hidden window of this thread, and its loop
                unsafe {
                    let own = WNDCLASSEXW {
                        cbSize: size_of::<WNDCLASSEXW>() as u32,
                        lpfnWndProc: Some(serve),
                        hInstance: GetModuleHandleW(std::ptr::null()),
                        lpszClassName: name.as_ptr(),
                        ..std::mem::zeroed()
                    };
                    assert_ne!(RegisterClassExW(&own), 0);
                    let none = std::ptr::null_mut;
                    let w = CreateWindowExW(
                        0,
                        name.as_ptr(),
                        name.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        none(),
                        none(),
                        own.hInstance,
                        std::ptr::null(),
                    );
                    assert!(!w.is_null());
                    tx.send(w as usize).unwrap();
                    let mut m = std::mem::zeroed();
                    while GetMessageW(&mut m, none(), 0, 0) > 0 {
                        DispatchMessageW(&m);
                    }
                }
            });
            Server {
                class,
                window: rx.recv_timeout(Duration::from_secs(20)).unwrap(),
                seen,
                thread: Some(thread),
            }
        }

        impl Drop for Server {
            fn drop(&mut self) {
                // SAFETY: a message, to a window that may be gone
                unsafe { PostMessageW(self.window as HWND, WM_CLOSE, 0, 0) };
                let _ = self.thread.take().unwrap().join();
            }
        }

        #[test]
        fn a_question_goes_there_and_its_own_answer_comes_back() {
            let s = server(How::Answers);
            let classes = ["hdir-test-nobody", s.class.as_str()];
            for round in 1..=2 {
                let got = ask_window(&classes, "\"*보고서*\"", 7, 50, &|| false).unwrap();
                assert_eq!((got.total, got.count), (3, 2));
                let want = [r"C:\보고서.txt", r"D:\x"].map(PathBuf::from);
                assert_eq!(got.paths, want);
                let seen = s.seen.lock().unwrap();
                assert_eq!(seen.len(), round);
                let (n, text) = &seen[round - 1];
                assert_eq!(
                    (&n[2..], text.as_str()),
                    (&[0, 7, 50, 4, 1][..], "\"*보고서*\"\0")
                );
            }
        }

        #[test]
        fn who_does_not_answer_is_not_waited_for() {
            let never = || false;
            let nobody = ask_window(&["hdir-test-nobody"], "a", 0, 1, &never);
            assert_eq!(nobody, Err(No::Away));
            let began = Instant::now();
            for how in [How::Loading, How::Refuses, How::Leaves] {
                let s = server(how);
                let got = ask_window(&[&s.class], "a", 0, 1, &never);
                assert_eq!(got, Err(No::Silent));
            }
            let s = server(How::SaysNothing);
            let asked = || !s.seen.lock().unwrap().is_empty();
            let got = ask_window(&[&s.class], "a", 0, 1, &asked);
            assert_eq!(got, Err(No::Stopped));
            assert!(began.elapsed() < Duration::from_secs(15));
        }
    }
}
