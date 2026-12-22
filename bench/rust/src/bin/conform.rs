//! HTTP/1.1 conformance checks for the experimental server (`server/`), run
//! against a live server. Unproven test code.
//!
//!   conform ADDRESS
//!
//! Each case cites the section of RFC 9112 (or RFC 9110) it checks and the
//! level of the requirement. It sends one input on a new connection, keeps
//! the writing side open, and reads for up to 700 ms or until the server
//! closes. Then it compares the statuses of the answers, their bodies when
//! the case names one, and whether the server closed.
//!
//! Every case also checks that an answer with `Connection: close` is the
//! last one and that the server then closes (RFC 9112, section 9.6).
//!
//! A case that is not met prints "not met". The run fails (status 1) when a
//! MUST is not met, unless the case is in `KNOWN`: deviations that are
//! documented and kept for now. SHOULD and MAY cases are reported, so that
//! the deviations stay visible.

/// MUST cases not met on purpose, with the reason; see `docs/trust.md`.
const KNOWN: &[(&str, &str)] = &[];

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

struct Case {
    name: &'static str,
    section: &'static str,
    level: &'static str,
    input: &'static [u8],
    statuses: &'static [u16],
    /// The body of the first answer, if the case checks it.
    body: Option<&'static [u8]>,
    /// Whether the server must have closed, if the case checks it.
    closed: Option<bool>,
    /// The first answer is to HEAD: it has no body, whatever its length says.
    head: bool,
}

const fn case(
    name: &'static str,
    section: &'static str,
    level: &'static str,
    input: &'static [u8],
    statuses: &'static [u16],
    body: Option<&'static [u8]>,
    closed: Option<bool>,
) -> Case {
    Case { name, section, level, input, statuses, body, closed, head: false }
}

const CASES: &[Case] = &[
    case("a simple GET", "9112 3", "MUST", b"GET /health HTTP/1.1\r\nHost: a\r\n\r\n", &[200], Some(b"ok\n"), Some(false)),
    case("a target with a query", "9112 3.2.1", "MUST", b"GET /search?q=a%20b HTTP/1.1\r\nHost: a\r\n\r\n", &[200], None, Some(false)),
    case("an empty line before the request line is ignored", "9112 2.2", "SHOULD", b"\r\nGET /health HTTP/1.1\r\nHost: a\r\n\r\n", &[200], None, None),
    case("a bare CR in the request line is refused", "9112 2.2", "MUST", b"GET /health\rx HTTP/1.1\r\nHost: a\r\n\r\n", &[400], None, Some(true)),
    case("a bare LF as line end is refused (or read as CRLF)", "9112 2.2", "MAY", b"GET /health HTTP/1.1\nHost: a\n\n", &[400], None, Some(true)),
    case("two spaces in the request line are refused", "9112 3", "SHOULD", b"GET  /health HTTP/1.1\r\nHost: a\r\n\r\n", &[400], None, Some(true)),
    case("HTTP/1.2 is answered as HTTP/1.1", "9110 2.5", "SHOULD", b"GET /health HTTP/1.2\r\nHost: a\r\n\r\n", &[200], None, None),
    case("HTTP/2.0 in a request line gets 505", "9110 15.6.6", "MAY", b"GET /health HTTP/2.0\r\nHost: a\r\n\r\n", &[505], None, None),
    case("a request line over the limit gets 414", "9112 3", "MUST", LONG_TARGET, &[414], None, Some(true)),
    case("HTTP/1.1 without Host gets 400", "9112 3.2", "MUST", b"GET /health HTTP/1.1\r\n\r\n", &[400], None, None),
    case("two Host fields get 400", "9112 3.2", "MUST", b"GET /health HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n", &[400], None, None),
    case("HTTP/1.0 without Host is served", "9112 3.2", "MUST", b"GET /health HTTP/1.0\r\n\r\n", &[200], None, Some(true)),
    case("an absolute-form target is accepted", "9112 3.2.2", "MUST", b"GET http://a/health HTTP/1.1\r\nHost: a\r\n\r\n", &[200], Some(b"ok\n"), None),
    case("an absolute-form target without a path means /", "9112 3.2.2", "MUST", b"GET http://a HTTP/1.1\r\nHost: a\r\n\r\n", &[200], None, None),
    case("a space before the colon gets 400", "9112 5.1", "MUST", b"GET /health HTTP/1.1\r\nHost : a\r\n\r\n", &[400], None, Some(true)),
    case("obsolete line folding gets 400 (or is read as SP)", "9112 5.2", "MUST", b"GET /health HTTP/1.1\r\nHost: a\r\nX: b\r\n c\r\n\r\n", &[400], None, Some(true)),
    case("Content-Length and Transfer-Encoding: refused, then closed", "9112 6.1", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n", &[400], None, Some(true)),
    case("Transfer-Encoding in HTTP/1.0: refused, then closed", "9112 6.1", "MUST", b"POST /echo HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n", &[400], None, Some(true)),
    case("a coding other than chunked last gets 400, then closed", "9112 6.3", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: gzip\r\n\r\n", &[400], None, Some(true)),
    case("an invalid Content-Length gets 400, then closed", "9112 6.3", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 3a\r\n\r\nabc", &[400], None, Some(true)),
    case("two different Content-Length get 400, then closed", "9112 6.3", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\nabcd", &[400], None, Some(true)),
    case("a list of the same Content-Length is accepted", "9110 8.6", "MAY", b"POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 3, 3\r\n\r\nabc", &[200], None, None),
    case("a POST without a length has no body", "9112 6.3", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\n\r\n", &[200], Some(b""), Some(false)),
    case("a body read by Content-Length", "9112 6.2", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\nhello", &[200], Some(b"hello"), Some(false)),
    case("a chunked body", "9112 7.1", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n", &[200], Some(b"abcde"), Some(false)),
    case("chunk sizes in upper-case hex", "9112 7.1", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\nA\r\n0123456789\r\n0\r\n\r\n", &[200], Some(b"0123456789"), None),
    case("unknown chunk extensions are ignored", "9112 7.1.1", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n3;x=y\r\nabc\r\n0\r\n\r\n", &[200], Some(b"abc"), None),
    case("a bare LF in a chunk extension is refused", "9112 7.1.1", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n3;x\ny\r\nabc\r\n0\r\n\r\n", &[400], None, Some(true)),
    case("a chunk-size line over 4 KiB is refused", "9112 7.1.1", "MAY", LONG_EXTENSION, &[400], None, Some(true)),
    case("trailer fields are accepted", "9112 7.1.2", "MAY", b"POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\nX-T: 1\r\n\r\n", &[200], Some(b"abc"), None),
    case("an invalid chunk size gets 400", "9112 7.1", "MUST", b"POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\nabc\r\n0\r\n\r\n", &[400], None, Some(true)),
    case("HTTP/1.1 stays open by default", "9112 9.3", "MUST", b"GET /health HTTP/1.1\r\nHost: a\r\n\r\n", &[200], None, Some(false)),
    case("Connection: close closes after the answer", "9112 9.6", "MUST", b"GET /health HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n", &[200], None, Some(true)),
    case("HTTP/1.0 closes by default", "9112 9.3", "MUST", b"GET /health HTTP/1.0\r\n\r\n", &[200], None, Some(true)),
    case("HTTP/1.0 with keep-alive stays open", "9112 C.2.2", "MAY", b"GET /health HTTP/1.0\r\nConnection: keep-alive\r\n\r\n", &[200], None, Some(false)),
    case("pipelined requests are answered in order", "9112 9.3.2", "MUST", b"GET /users/1 HTTP/1.1\r\nHost: a\r\n\r\nGET /nothing HTTP/1.1\r\nHost: a\r\n\r\nGET /users/2 HTTP/1.1\r\nHost: a\r\n\r\n", &[200, 404, 200], None, Some(false)),
    case("nothing is answered after a close is asked", "9112 9.6", "MUST", b"GET /health HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\nGET /health HTTP/1.1\r\nHost: a\r\n\r\n", &[200], None, Some(true)),
    Case {
        name: "HEAD gets the fields of GET and no body",
        section: "9110 9.3.2",
        level: "MUST",
        input: b"HEAD /health HTTP/1.1\r\nHost: a\r\n\r\nGET /health HTTP/1.1\r\nHost: a\r\n\r\n",
        statuses: &[200, 200],
        body: Some(b""),
        closed: Some(false),
        head: true,
    },
    case("a method this path has not gets 405", "9110 15.5.6", "MUST", b"POST /health HTTP/1.1\r\nHost: a\r\nContent-Length: 0\r\n\r\n", &[405], None, Some(false)),
    case("only one empty line before a request is ignored", "9112 2.2", "MAY", b"\r\n\r\nGET /health HTTP/1.1\r\nHost: a\r\n\r\n", &[400], None, Some(true)),
    case("an empty line between pipelined requests is ignored", "9112 2.2", "SHOULD", b"GET /health HTTP/1.1\r\nHost: a\r\n\r\n\r\nGET /health HTTP/1.1\r\nHost: a\r\n\r\n", &[200, 200], None, Some(false)),
    case("an unknown method gets 501", "9110 9.1", "SHOULD", b"BREW /health HTTP/1.1\r\nHost: a\r\n\r\n", &[501], None, None),
];

/// `GET /aaa...` with a 9,000-byte target: a request line over the 8,192
/// bytes of `request_line::MAX_LINE`.
const LONG_TARGET: &[u8] = {
    const PRE: &[u8] = b"GET /";
    const POST: &[u8] = b" HTTP/1.1\r\nHost: a\r\n\r\n";
    const LEN: usize = PRE.len() + 9000 + POST.len();
    const T: [u8; LEN] = {
        let mut t = [b'a'; LEN];
        let mut i = 0;
        while i < PRE.len() {
            t[i] = PRE[i];
            i += 1;
        }
        let mut j = 0;
        while j < POST.len() {
            t[LEN - POST.len() + j] = POST[j];
            j += 1;
        }
        t
    };
    &T
};

/// A chunked body whose first size line carries a 5,000-byte extension.
const LONG_EXTENSION: &[u8] = {
    const PRE: &[u8] = b"POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n3;x=";
    const POST: &[u8] = b"\r\nabc\r\n0\r\n\r\n";
    const LEN: usize = PRE.len() + 5000 + POST.len();
    const T: [u8; LEN] = {
        let mut t = [b'a'; LEN];
        let mut i = 0;
        while i < PRE.len() {
            t[i] = PRE[i];
            i += 1;
        }
        let mut j = 0;
        while j < POST.len() {
            t[LEN - POST.len() + j] = POST[j];
            j += 1;
        }
        t
    };
    &T
};

struct Answer {
    status: u16,
    body: Vec<u8>,
    /// The answer has `Connection: close`.
    close: bool,
}

/// Reads the answers in `out`; the first is to HEAD if `head`.
fn answers(out: &[u8], head: bool) -> Result<Vec<Answer>, String> {
    let mut list = Vec::new();
    let mut pos = 0;
    while pos < out.len() {
        let rest = &out[pos..];
        let end = rest.windows(4).position(|w| w == b"\r\n\r\n").ok_or("a head without its end")?;
        let text = String::from_utf8_lossy(&rest[..end]).to_string();
        if !text.starts_with("HTTP/1.1 ") {
            return Err(format!("a bad status line: {text}"));
        }
        let status: u16 = text[9..12].parse().map_err(|_| "a bad status")?;
        let mut length = 0;
        let mut close = false;
        for line in text.split("\r\n").skip(1) {
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().map_err(|_| "a bad Content-Length")?;
                }
                if name.eq_ignore_ascii_case("connection") && value.trim().eq_ignore_ascii_case("close") {
                    close = true;
                }
            }
        }
        if head && list.is_empty() {
            length = 0;
        }
        let body_end = end + 4 + length;
        if body_end > rest.len() {
            return Err("a body shorter than its length".into());
        }
        list.push(Answer { status, body: rest[end + 4..body_end].to_vec(), close });
        pos += body_end;
    }
    Ok(list)
}

fn run(address: &str, c: &Case) -> Result<(), String> {
    let mut s = TcpStream::connect(address).map_err(|e| format!("connect: {e}"))?;
    let _ = s.write_all(c.input);
    let deadline = Instant::now() + Duration::from_millis(700);
    let mut out = Vec::new();
    let mut closed = false;
    let mut buf = [0u8; 65536];
    while Instant::now() < deadline {
        s.set_read_timeout(Some(deadline - Instant::now() + Duration::from_millis(1))).unwrap();
        match s.read(&mut buf) {
            Ok(0) => {
                closed = true;
                break;
            }
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {
                closed = true;
                break;
            }
            Err(_) => break, // catch-all: the time is up
        }
    }
    let list = answers(&out, c.head)?;
    if let Some(k) = list.iter().position(|a| a.close) {
        if k + 1 < list.len() {
            return Err("an answer after one with Connection: close".into());
        }
        if !closed {
            return Err("Connection: close, but the connection stayed open".into());
        }
    }
    let got: Vec<u16> = list.iter().map(|a| a.status).collect();
    if got != c.statuses {
        return Err(format!("statuses {got:?}, wanted {:?}", c.statuses));
    }
    if let Some(body) = c.body {
        if list[0].body != body {
            return Err(format!("body {:?}, wanted {:?}", list[0].body.escape_ascii().to_string(), body.escape_ascii().to_string()));
        }
    }
    if let Some(want) = c.closed {
        if closed != want {
            return Err(if want { "the connection stayed open".into() } else { "the connection was closed".into() });
        }
    }
    Ok(())
}

fn main() {
    let address = std::env::args().nth(1).expect("conform ADDRESS");
    let (mut met, mut must_failed) = (0, 0);
    let mut not_met = Vec::new();
    for c in CASES {
        match run(&address, c) {
            Ok(()) => {
                met += 1;
                println!("met      {:6} RFC {:12} {}", c.level, c.section, c.name);
            }
            Err(why) => {
                let known = KNOWN.iter().find(|(name, _)| *name == c.name);
                if c.level == "MUST" && known.is_none() {
                    must_failed += 1;
                }
                println!("NOT MET  {:6} RFC {:12} {}: {why}", c.level, c.section, c.name);
                if let Some((_, reason)) = known {
                    println!("         known deviation: {reason}");
                }
                not_met.push(c.level);
            }
        }
    }
    println!(
        "conformance: {met} of {} cases met; not met: {} MUST ({} of them known deviations), {} SHOULD, {} MAY",
        CASES.len(),
        not_met.iter().filter(|l| **l == "MUST").count(),
        not_met.iter().filter(|l| **l == "MUST").count() - must_failed,
        not_met.iter().filter(|l| **l == "SHOULD").count(),
        not_met.iter().filter(|l| **l == "MAY").count()
    );
    if must_failed > 0 {
        std::process::exit(1);
    }
}
