//! A WebSocket client (RFC 6455): the opening handshake, and frames out (masked, as a client's
//! must be) and in, over plain TCP or, for `wss://` (built with the `tls` feature), TLS on it
//! ([`super::tls`]).  Built without TLS, a `wss://` concentrator is reached through a local TLS
//! tunnel (socat, stunnel) that this client dials as `ws://`.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use solstice_host::simd::xor_mask;

pub const BINARY: u8 = 0x2;
pub const CLOSE: u8 = 0x8;
pub const PING: u8 = 0x9;
pub const PONG: u8 = 0xA;
const CONTINUATION: u8 = 0x0;

/// The largest message taken: the concentrator's own limit is 64 KiB.
const LARGEST: usize = 1 << 20;
/// How long a write waits for the server to take it before the connection is given up.
const WRITE_WAIT: Duration = Duration::from_secs(5);
/// How long a dial waits for the server's address to answer (each of its addresses): a host
/// that drops the connection's first packet would otherwise hold it for the system's own limit,
/// a minute or two, and a Meridian being stopped with it.
const CONNECT_WAIT: Duration = Duration::from_secs(5);
/// How long the upgrade's answer is waited for, and how often the wait looks for a stop.
const UPGRADE_WAIT: Duration = Duration::from_secs(10);
const STOP_POLL: Duration = Duration::from_millis(200);

/// SHA-1 (FIPS 180-4), for the handshake's accept key only.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in m.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[4 * i],
                block[4 * i + 1],
                block[4 * i + 2],
                block[4 * i + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

pub fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// Random enough for a handshake key and the frames' masks (not for secrets).
pub struct Noise(u64);

impl Noise {
    pub fn new() -> Noise {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        Noise(t ^ (u64::from(std::process::id()) << 32) | 1)
    }

    pub fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }

    pub fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0u8; N];
        for c in out.chunks_mut(8) {
            let v = self.next().to_le_bytes();
            c.copy_from_slice(&v[..c.len()]);
        }
        out
    }
}

/// Where and how to dial.
pub struct Dial<'a> {
    /// `HOST:PORT` to connect to.
    pub address: &'a str,
    /// The request's path, `/router/v1/ws`.
    pub path: &'a str,
    /// The `Host` header (the concentrator's name when dialled through a tunnel).
    pub host: &'a str,
    pub protocol: &'a str,
    /// Further headers, `Name: value`.
    pub headers: &'a [String],
    /// TLS to the server of this name (its certificate's), or plain TCP.
    pub tls: Option<&'a str>,
}

/// What a socket runs on: a TCP connection, or TLS on one.  Its waits are the TCP
/// connection's.
pub trait Stream: Read + Write + Send {
    fn set_read_timeout(&self, wait: Option<Duration>) -> std::io::Result<()>;
    fn set_write_timeout(&self, wait: Option<Duration>) -> std::io::Result<()>;
    /// The stream's own end said to the far end, before the connection is dropped (TLS's
    /// close_notify); nothing on a bare TCP stream.
    fn end(&mut self) {}
}

impl Stream for TcpStream {
    fn set_read_timeout(&self, wait: Option<Duration>) -> std::io::Result<()> {
        TcpStream::set_read_timeout(self, wait)
    }
    fn set_write_timeout(&self, wait: Option<Duration>) -> std::io::Result<()> {
        TcpStream::set_write_timeout(self, wait)
    }
}

/// An open WebSocket.
pub struct Socket {
    stream: Box<dyn Stream>,
    buf: Vec<u8>,
    /// A fragmented message being put together: its opcode and what has come.
    partial: Option<(u8, Vec<u8>)>,
    noise: Noise,
    /// The subprotocol the server chose.
    pub protocol: String,
}

/// Why the handshake failed, or the connection.
pub type Error = String;

/// A TCP connection to `address` (`HOST:PORT`), each of its addresses given [`CONNECT_WAIT`].
///
/// The name is resolved first, through the host's resolver, and that has no bound here: a
/// resolver that does not answer holds the dial (and a stop waiting on it) for as long as the
/// host lets it, commonly 5 to 30 s.
fn dial(address: &str) -> Result<TcpStream, Error> {
    let mut last = format!("{address}: no address");
    for a in address
        .to_socket_addrs()
        .map_err(|e| format!("{address}: {e}"))?
    {
        match solstice_host::net::connect(&a, CONNECT_WAIT) {
            Ok(tcp) => return Ok(tcp),
            Err(e) => last = format!("{address} ({a}): {e}"),
        }
    }
    Err(last)
}

impl Socket {
    pub fn connect(d: &Dial) -> Result<Socket, Error> {
        let tcp = dial(d.address)?;
        tcp.set_nodelay(true).ok();
        let mut stream: Box<dyn Stream> = match d.tls {
            None => Box::new(tcp),
            Some(name) => super::tls::over(tcp, name)?,
        };
        // the TLS handshake is made with the request's write: it has the whole upgrade wait
        stream
            .set_read_timeout(Some(UPGRADE_WAIT))
            .map_err(|e| e.to_string())?;
        stream
            .set_write_timeout(Some(WRITE_WAIT))
            .map_err(|e| e.to_string())?;
        let mut noise = Noise::new();
        let key = base64(&noise.bytes::<16>());
        let mut req = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {}\r\n",
            d.path, d.host, d.protocol
        );
        for h in d.headers {
            req += h;
            req += "\r\n";
        }
        req += "\r\n";
        stream
            .write_all(req.as_bytes())
            .map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(STOP_POLL))
            .map_err(|e| e.to_string())?;
        // the response's head, to its blank line; what follows it is the first frames.  The
        // wait is bounded, and looks for a stop as it goes
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        let deadline = Instant::now() + UPGRADE_WAIT;
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 16384 {
                return Err("the server's answer has no end to its head".into());
            }
            match stream.read(&mut byte) {
                Ok(0) => {
                    return Err(format!(
                        "the server closed: {}",
                        String::from_utf8_lossy(&head).trim()
                    ))
                }
                Ok(_) => head.push(byte[0]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if crate::ctx::stopped() {
                        return Err("stopped".into());
                    }
                    if Instant::now() > deadline {
                        return Err("the server did not answer the upgrade".into());
                    }
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let mut lines = head.split("\r\n");
        let status = lines.next().unwrap_or("");
        if status.split_whitespace().nth(1) != Some("101") {
            return Err(format!("the server refused: {status}"));
        }
        let header = |name: &str| {
            head.split("\r\n").skip(1).find_map(|l| {
                let (n, v) = l.split_once(':')?;
                n.trim()
                    .eq_ignore_ascii_case(name)
                    .then(|| v.trim().to_string())
            })
        };
        let expect = base64(&sha1(
            format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
        ));
        if header("Sec-WebSocket-Accept").as_deref() != Some(expect.as_str()) {
            return Err("the server's accept key is wrong".into());
        }
        Ok(Socket {
            stream,
            buf: Vec::new(),
            partial: None,
            noise,
            protocol: header("Sec-WebSocket-Protocol").unwrap_or_default(),
        })
    }

    /// How long a read waits for something to come.
    pub fn set_wait(&self, wait: Duration) {
        let _ = self.stream.set_read_timeout(Some(wait));
    }

    /// How long a write waits for the server to take it ([`WRITE_WAIT`] otherwise).
    #[cfg(test)]
    fn set_write_wait(&self, wait: Duration) {
        let _ = self.stream.set_write_timeout(Some(wait));
    }

    /// A message sent; a server that takes nothing for the write wait ends the connection (a
    /// frame may be cut short).
    pub fn send(&mut self, opcode: u8, payload: &[u8]) -> Result<(), Error> {
        let frame = frame(opcode, payload, self.noise.bytes::<4>());
        self.stream.write_all(&frame).map_err(|e| match e.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                "the server takes nothing: a write waited too long".to_string()
            }
            _ => e.to_string(),
        })
    }

    /// The connection ended from this side: a close frame with `code` (RFC 6455 section 7.4)
    /// and the stream's own end.  The server's answering close is not waited for: what is going
    /// is told it is going, and the socket is dropped.
    pub fn close(&mut self, code: u16) {
        if self.send(CLOSE, &code.to_be_bytes()).is_ok() {
            self.stream.end();
        }
    }

    /// The next whole message (opcode and payload) that has come, waiting at most the wait set;
    /// `Ok(None)` when nothing has.  Pings are answered here and given too.
    pub fn recv(&mut self) -> Result<Option<(u8, Vec<u8>)>, Error> {
        loop {
            if let Some((fin, opcode, payload, used)) = parse(&self.buf)? {
                self.buf.drain(..used);
                if opcode >= CLOSE {
                    if opcode == PING {
                        self.send(PONG, &payload)?;
                    }
                    return Ok(Some((opcode, payload)));
                }
                let (op, mut data) = match (opcode, self.partial.take()) {
                    (CONTINUATION, Some((op, data))) => (op, data),
                    (CONTINUATION, None) => return Err("a continuation without a start".into()),
                    (op, None) => (op, Vec::new()),
                    // RFC 6455 section 5.4: a fragmented message's frames are not interleaved
                    (_, Some(_)) => {
                        return Err("a new message in the middle of a fragmented one".into())
                    }
                };
                data.extend_from_slice(&payload);
                if data.len() > LARGEST {
                    return Err("a message too large".into());
                }
                if fin {
                    return Ok(Some((op, data)));
                }
                self.partial = Some((op, data));
                continue;
            }
            let mut chunk = [0u8; 16384];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err("the server closed the connection".into()),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None)
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    }
}

/// One frame, masked with `mask`.
pub fn frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut f = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => f.push(0x80 | n as u8),
        n if n <= 0xFFFF => {
            f.push(0x80 | 126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            f.push(0x80 | 127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    f.extend_from_slice(&mask);
    let start = f.len();
    f.extend_from_slice(payload);
    xor_mask(&mut f[start..], mask);
    f
}

/// A whole frame at the start of `b`: its FIN bit, opcode, payload and length; `None` while
/// it has not all come.
#[allow(clippy::type_complexity)]
pub fn parse(b: &[u8]) -> Result<Option<(bool, u8, Vec<u8>, usize)>, Error> {
    if b.len() < 2 {
        return Ok(None);
    }
    let (fin, opcode, masked) = (b[0] & 0x80 != 0, b[0] & 0x0F, b[1] & 0x80 != 0);
    let (n, mut at) = match b[1] & 0x7F {
        126 if b.len() >= 4 => (usize::from(u16::from_be_bytes([b[2], b[3]])), 4),
        127 if b.len() >= 10 => {
            let n = u64::from_be_bytes(b[2..10].try_into().unwrap());
            (
                usize::try_from(n)
                    .ok()
                    .filter(|&n| n <= LARGEST)
                    .ok_or("a frame too large")?,
                10,
            )
        }
        126 | 127 => return Ok(None),
        n => (usize::from(n), 2),
    };
    let mask = if masked {
        if b.len() < at + 4 {
            return Ok(None);
        }
        at += 4;
        Some([b[at - 4], b[at - 3], b[at - 2], b[at - 1]])
    } else {
        None
    };
    if b.len() < at + n {
        return Ok(None);
    }
    let mut payload = b[at..at + n].to_vec();
    if let Some(m) = mask {
        xor_mask(&mut payload, m);
    }
    Ok(Some((fin, opcode, payload, at + n)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_and_base64_give_rfc_6455s_example_accept_key() {
        // RFC 6455 section 1.3
        let key = "dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
        assert_eq!(
            base64(&sha1(key.as_bytes())),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"a"), "YQ==");
    }

    #[test]
    fn a_frame_reads_back_unmasked_and_waits_for_its_end() {
        for n in [0usize, 5, 125, 126, 300, 70000] {
            let payload: Vec<u8> = (0..n).map(|i| i as u8).collect();
            let f = frame(BINARY, &payload, [1, 2, 3, 4]);
            assert_eq!(parse(&f[..f.len() - 1]).unwrap(), None);
            let (fin, op, p, used) = parse(&f).unwrap().unwrap();
            assert!(fin);
            assert_eq!((op, used), (BINARY, f.len()));
            assert_eq!(p, payload);
        }
        // RFC 6455 section 5.7: an unmasked "Hello" from a server
        let hello = [0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f];
        assert_eq!(parse(&hello).unwrap().unwrap().2, b"Hello");
    }

    /// A socket on a loopback connection, and the server's end of it.
    fn pair() -> (Socket, TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let socket = Socket {
            stream: Box::new(stream),
            buf: Vec::new(),
            partial: None,
            noise: Noise::new(),
            protocol: String::new(),
        };
        (socket, server)
    }

    #[test]
    fn a_server_that_takes_nothing_ends_the_connection_within_the_write_wait() {
        let (mut socket, _server) = pair();
        socket.set_write_wait(Duration::from_millis(100));
        let start = std::time::Instant::now();
        let big = vec![0u8; 60000];
        let why = loop {
            if let Err(e) = socket.send(BINARY, &big) {
                break e;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "never blocked");
        };
        assert!(why.contains("takes nothing"), "{why}");
    }

    #[test]
    fn a_new_message_inside_a_fragmented_one_ends_the_connection() {
        let (mut socket, mut server) = pair();
        let unmasked = |fin: bool, op: u8, p: &[u8]| {
            [&[u8::from(fin) << 7 | op, p.len() as u8][..], p].concat()
        };
        // a fragmented message whole, then one with another message inside it
        server.write_all(&unmasked(false, BINARY, b"ab")).unwrap();
        server
            .write_all(&unmasked(true, CONTINUATION, b"cd"))
            .unwrap();
        assert_eq!(socket.recv().unwrap(), Some((BINARY, b"abcd".to_vec())));
        server.write_all(&unmasked(false, BINARY, b"ab")).unwrap();
        // a ping may come in between; a data frame may not
        server.write_all(&unmasked(true, PING, b"")).unwrap();
        server.write_all(&unmasked(true, BINARY, b"x")).unwrap();
        assert_eq!(socket.recv().unwrap(), Some((PING, Vec::new())));
        assert!(socket.recv().is_err());
    }
}
