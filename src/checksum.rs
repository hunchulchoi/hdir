//! Streaming SHA-256 (FIPS 180-4) and MD5 (RFC 1321) file checksums.
//!
//! Pure safe Rust with no extra crate dependencies. Computes both digests in a
//! single streaming pass with cooperative cancellation.

use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const CHUNK_SIZE: usize = 64 * 1024;

/// Lowercase hex digests for a single file or stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digests {
    pub sha256: String,
    pub md5: String,
}

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Streaming SHA-256 hasher (FIPS 180-4).
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, slot) in w.iter_mut().enumerate().take(16) {
            let j = i * 4;
            *slot = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for (i, &wi) in w.iter().enumerate() {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&data[..need]);
            Self::compress(&mut self.state, &self.buf);
            self.buf_len = 0;
            data = &data[need..];
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.state, block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            Self::compress(&mut self.state, &self.buf);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        Self::compress(&mut self.state, &self.buf);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn finalize_hex(self) -> String {
        to_hex(&self.finalize())
    }
}

/// Streaming MD5 hasher (RFC 1321).
#[derive(Clone)]
pub struct Md5 {
    state: [u32; 4],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Md5 {
    fn default() -> Self {
        Self::new()
    }
}

impl Md5 {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];

    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    pub fn new() -> Self {
        Self {
            state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 4], block: &[u8; 64]) {
        let mut m = [0u32; 16];
        for (i, slot) in m.iter_mut().enumerate() {
            let j = i * 4;
            *slot = u32::from_le_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        let [mut a, mut b, mut c, mut d] = *state;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let x = a
                .wrapping_add(f)
                .wrapping_add(Self::K[i])
                .wrapping_add(m[g]);
            b = b.wrapping_add(x.rotate_left(Self::S[i]));
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&data[..need]);
            Self::compress(&mut self.state, &self.buf);
            self.buf_len = 0;
            data = &data[need..];
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.state, block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 16] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            Self::compress(&mut self.state, &self.buf);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_le_bytes());
        Self::compress(&mut self.state, &self.buf);

        let mut out = [0u8; 16];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    pub fn finalize_hex(self) -> String {
        to_hex(&self.finalize())
    }
}

/// Compute SHA-256 and MD5 in a single streaming pass over `reader`.
/// Returns `Ok(None)` if `cancel` is set before completion.
pub fn hash_reader<R: Read>(
    mut reader: R,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> io::Result<Option<Digests>> {
    let mut sha = Sha256::new();
    let mut md5 = Md5::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut read_total = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
        md5.update(&buf[..n]);
        read_total += n as u64;
        on_progress(read_total);
    }
    Ok(Some(Digests {
        sha256: sha.finalize_hex(),
        md5: md5.finalize_hex(),
    }))
}

/// Compute SHA-256 and MD5 of a local regular file with cooperative cancellation.
pub fn hash_file(
    path: &Path,
    cancel: &AtomicBool,
    on_progress: impl FnMut(u64),
) -> io::Result<Option<Digests>> {
    hash_reader(open_regular(path)?, cancel, on_progress)
}

/// Digests of a local regular file of at most `limit` bytes; `Ok(None)`
/// when it is larger. The limit is on what is read, so a file that grows
/// after it was looked at is not read on and on.
pub fn hash_small_file(path: &Path, limit: u64) -> io::Result<Option<Digests>> {
    let file = open_regular(path)?;
    if file.metadata()?.len() > limit {
        return Ok(None);
    }
    hash_up_to(file, limit)
}

/// Digests of all of `reader`, or `Ok(None)` once it gives more than
/// `limit` bytes (one more than that is read at most).
fn hash_up_to(reader: impl Read, limit: u64) -> io::Result<Option<Digests>> {
    let mut read = 0;
    let digests = hash_reader(
        reader.take(limit.saturating_add(1)),
        &AtomicBool::new(false),
        |n| read = n,
    )?;
    Ok(digests.filter(|_| read <= limit))
}

/// Opens with `platform::open_source` (`O_NOFOLLOW | O_NONBLOCK` on Unix) and verifies
/// `is_file()` on the opened handle so FIFOs, sockets, device nodes, and symlinks never hang.
fn open_regular(path: &Path) -> io::Result<std::fs::File> {
    let Some(file) = crate::platform::open_source(path)? else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::t(
                "심볼릭 링크나 일반 파일이 아닌 항목은 해시를 계산할 수 없음",
                "Cannot hash a symlink or non-regular file",
            ),
        ));
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::t(
                "일반 파일이 아님 (FIFO·소켓·장치 등)",
                "Not a regular file (FIFO, socket, device, etc.)",
            ),
        ));
    }
    Ok(file)
}

/// Lines for a single-file checksum dialog.
pub fn single_lines(name: &str, d: &Digests) -> Vec<String> {
    vec![
        format!("{} {name}", crate::i18n::t("파일:", "File:")),
        format!("SHA-256: {}", d.sha256),
        format!("MD5:     {}", d.md5),
    ]
}

/// Whether the two files match (both SHA-256 and MD5) and the lines to show.
pub fn compare_lines(
    left_name: &str,
    left: &Digests,
    right_name: &str,
    right: &Digests,
) -> (bool, Vec<String>) {
    let same = left.sha256 == right.sha256 && left.md5 == right.md5;
    let verdict = if same {
        crate::i18n::t("결과: 일치", "Result: Match")
    } else {
        crate::i18n::t("결과: 불일치", "Result: Mismatch")
    };
    let lines = vec![
        verdict.to_string(),
        format!("[L] {left_name}"),
        format!("  SHA-256: {}", left.sha256),
        format!("  MD5:     {}", left.md5),
        format!("[R] {right_name}"),
        format!("  SHA-256: {}", right.sha256),
        format!("  MD5:     {}", right.md5),
    ];
    (same, lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha256(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        h.finalize_hex()
    }

    fn md5(data: &[u8]) -> String {
        let mut h = Md5::new();
        h.update(data);
        h.finalize_hex()
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Streaming update across block boundaries (1,000,000 'a's)
        let mut h = Sha256::new();
        let chunk = [b'a'; 1000];
        for _ in 0..1000 {
            h.update(&chunk);
        }
        assert_eq!(
            h.finalize_hex(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(
            md5(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        assert_eq!(
            md5(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
            "d174ab98d277d9f5a5611c2c9f419d9f"
        );
        assert_eq!(
            md5(
                b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"
            ),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn hash_reader_streams_progress_and_supports_cancel() {
        let data = vec![b'z'; CHUNK_SIZE * 3 + 17];
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let d = hash_reader(data.as_slice(), &cancel, |n| seen.push(n))
            .unwrap()
            .expect("not cancelled");
        assert_eq!(d.sha256, sha256(&data));
        assert_eq!(d.md5, md5(&data));
        assert_eq!(*seen.last().unwrap(), data.len() as u64);
        assert!(seen.len() >= 4);

        // Cancel after the first chunk
        let cancel2 = AtomicBool::new(false);
        let got = hash_reader(data.as_slice(), &cancel2, |_| {
            cancel2.store(true, Ordering::Relaxed);
        })
        .unwrap();
        assert_eq!(got, None);
    }

    /// Gives one byte at a time, each after an `Interrupted`.
    struct Dribble<'a> {
        data: &'a [u8],
        interrupted: bool,
    }

    impl Read for Dribble<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.interrupted = !self.interrupted;
            if self.interrupted {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = self.data.len().min(1);
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    #[test]
    fn hash_reader_takes_short_reads_and_interruptions() {
        let d = hash_reader(
            Dribble {
                data: b"abc",
                interrupted: false,
            },
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            d.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(d.md5, "900150983cd24fb0d6963f7d28e17f72");
    }

    /// The published digests of a million `a`: many chunks through the
    /// reader, not only the hashers.
    #[test]
    fn hash_reader_matches_the_published_vector_over_many_chunks() {
        let d = hash_reader(
            io::repeat(b'a').take(1_000_000),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            d.sha256,
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        assert_eq!(d.md5, "7707d6ae4e027c70eea2a935c2296f21");
    }

    #[test]
    fn hash_reader_reports_a_read_error() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("bad sector"))
            }
        }
        assert!(hash_reader(Broken, &AtomicBool::new(false), |_| {}).is_err());
    }

    #[test]
    fn a_limit_holds_for_what_is_read_not_for_a_size_seen_before() {
        // a source without end stands for a file that keeps growing
        assert_eq!(hash_up_to(io::repeat(b'a'), 100_000).unwrap(), None);
        let at = hash_up_to(io::repeat(b'a').take(1000), 1000).unwrap();
        assert_eq!(at.unwrap().sha256, sha256(&[b'a'; 1000]));
        assert_eq!(hash_up_to(io::repeat(b'a').take(1001), 1000).unwrap(), None);

        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f");
        std::fs::write(&p, b"abc").unwrap();
        assert!(hash_small_file(&p, 3).unwrap().is_some());
        assert_eq!(hash_small_file(&p, 2).unwrap(), None);
    }

    /// Device names have no `O_NONBLOCK` here: they must be refused, not
    /// read (`CON` would wait for a key).
    #[cfg(windows)]
    #[test]
    fn hash_file_refuses_devices_without_blocking() {
        for name in ["NUL", "CON", r"\\.\NUL", r"\\.\CON", r"\\.\CONIN$"] {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let r = hash_file(Path::new(name), &AtomicBool::new(false), |_| {});
                let _ = tx.send(r.is_err());
            });
            assert_eq!(
                rx.recv_timeout(std::time::Duration::from_secs(20)),
                Ok(true),
                "{name}"
            );
        }
    }

    #[test]
    fn hash_file_and_compare_lines() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("sample.bin");
        std::fs::write(&p, b"abc").unwrap();
        let cancel = AtomicBool::new(false);
        let d = hash_file(&p, &cancel, |_| {}).unwrap().unwrap();
        assert_eq!(
            d.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(d.md5, "900150983cd24fb0d6963f7d28e17f72");

        let (same, lines) = compare_lines("a.bin", &d, "b.bin", &d);
        assert!(same);
        assert!(lines[0].contains("일치"));

        let other = Digests {
            sha256: "0".repeat(64),
            md5: "0".repeat(32),
        };
        let (same, lines) = compare_lines("a.bin", &d, "b.bin", &other);
        assert!(!same);
        assert!(lines[0].contains("불일치"));
    }

    #[test]
    fn padding_boundaries_and_chunk_sizes_match() {
        // NIST 896-bit vector
        let msg896 = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";
        assert_eq!(
            sha256(msg896),
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
        );

        for len in [55usize, 56, 63, 64, 65, 119, 120, 128] {
            let data: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
            let want_sha = sha256(&data);
            let want_md5 = md5(&data);
            for chunk_size in [1usize, 63] {
                let mut hs = Sha256::new();
                let mut hm = Md5::new();
                for c in data.chunks(chunk_size) {
                    hs.update(c);
                    hm.update(c);
                }
                assert_eq!(
                    hs.finalize_hex(),
                    want_sha,
                    "sha256 len={len} chunk={chunk_size}"
                );
                assert_eq!(
                    hm.finalize_hex(),
                    want_md5,
                    "md5 len={len} chunk={chunk_size}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn hash_file_refuses_fifo_and_symlink_without_blocking() {
        use std::ffi::CString;
        let t = tempfile::tempdir().unwrap();
        let fifo = t.path().join("pipe");
        let c = CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let cancel = AtomicBool::new(false);
        assert!(hash_file(&fifo, &cancel, |_| {}).is_err());

        let link = t.path().join("link-to-pipe");
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        assert!(hash_file(&link, &cancel, |_| {}).is_err());
    }
}
