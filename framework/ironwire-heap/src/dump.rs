//! Takes a profile from jemalloc.
//!
//! It only writes one to a file that it opens by name. Here that is a pipe, so that nothing gets on a
//! disk, and so that it ends if it is too long or takes too long.

use crate::is_on;
use ironwire_web::BoxError;
use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::CString;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::ptr::NonNull;
use std::sync::{Mutex, TryLockError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tikv_jemalloc_ctl::raw;

const LONGEST: Duration = Duration::from_secs(5);
const LARGEST: usize = 64 << 20;

/// Who asked for memory, the nearest call first, and how much of it is held now.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Stack {
    pub calls: Vec<usize>,
    pub bytes: f64,
    pub count: f64,
}

/// One at a time: a second one is told so.
pub(crate) fn stacks() -> Result<Vec<Stack>, BoxError> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = match ONE.try_lock() {
        // It guards nothing that a panic could leave half done.
        Ok(it) => it,
        Err(TryLockError::Poisoned(it)) => it.into_inner(),
        Err(TryLockError::WouldBlock) => return Err("another profile is being taken".into()),
    };
    is_on()?;
    let mut room = Room::new()?;
    let length = dump(room.bytes())?;
    parse(std::str::from_utf8(&room.bytes()[..length])?)
}

/// Where the profile is read to. It is not from jemalloc, or it would be in the profile, as one of the largest.
/// What is not written to takes no memory.
struct Room(NonNull<u8>);

impl Room {
    const LAYOUT: Layout = Layout::new::<[u8; LARGEST]>();

    fn new() -> Result<Room, BoxError> {
        // SAFETY: its length is not 0.
        let start = unsafe { System.alloc_zeroed(Room::LAYOUT) };
        Ok(Room(NonNull::new(start).ok_or("there is no memory for a profile")?))
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: they are ours alone, all 0 at the start, and live as long as `self`.
        unsafe { std::slice::from_raw_parts_mut(self.0.as_ptr(), LARGEST) }
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        // SAFETY: it came from there, with this layout, and nobody has a reference any more.
        unsafe { System.dealloc(self.0.as_ptr(), Room::LAYOUT) }
    }
}

/// Returns how long it is.
fn dump(text: &mut [u8]) -> Result<usize, BoxError> {
    let (from, to) = io::pipe()?;
    let path = CString::new(format!("/proc/self/fd/{}", to.as_raw_fd()))?;
    let has_ended = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (path, has_ended) = (&path, &has_ended);
        // A program that leaks threads may get no other one.
        let writer = std::thread::Builder::new().spawn_scoped(scope, move || {
            // SAFETY: the name ends with a 0, its value is a pointer to a text that does too, and which
            // lives until after the call.
            let result = unsafe { raw::write(b"prof.dump\0", path.as_ptr()) };
            has_ended.store(true, Ordering::Release);
            // The reader sees the end now.
            drop(to);
            result
        })?;
        let read = read(from, text, has_ended, LONGEST);
        // It closed its end, so that a writer that is not done gets an error, and ends.
        let written = writer.join().map_err(|_| "the thread that writes the profile has panicked")?;
        let length = read?;
        written.map_err(|error| format!("jemalloc cannot write a profile: {error}"))?;
        Ok(length)
    })
}

/// Asks for no memory: while jemalloc writes, that could wait for jemalloc.
fn read(from: io::PipeReader, text: &mut [u8], has_ended: &AtomicBool, longest: Duration) -> io::Result<usize> {
    let begin = Instant::now();
    let mut from = from;
    let mut length = 0;
    loop {
        let mut wait = libc::pollfd { fd: from.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: it is one, and lives until after the call.
        let ready = unsafe { libc::poll(&mut wait, 1, 50) };
        if ready > 0 {
            match from.read(&mut text[length..]) {
                Ok(0) if length < text.len() => return Ok(length),
                Ok(0) => return Err(io::Error::from(io::ErrorKind::FileTooLarge)),
                Ok(more) => length += more,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        if begin.elapsed() > longest && !has_ended.load(Ordering::Acquire) {
            return Err(io::Error::from(io::ErrorKind::TimedOut));
        }
    }
}

/// ```text
/// heap_v2/524288
///   t*: 3: 1234 [0: 0]
///   t0: ...
/// @ 0x55d0 0x55d8 ...
///   t*: 1: 800 [0: 0]
///   t3: 1: 800 [0: 0]
///
/// MAPPED_LIBRARIES:
/// ```
fn parse(text: &str) -> Result<Vec<Stack>, BoxError> {
    let wrong = || "jemalloc wrote a profile that this cannot read";
    let mut lines = text.lines();
    let interval = lines.next().and_then(|it| it.strip_prefix("heap_v2/")).ok_or_else(wrong)?;
    let interval: f64 = interval.trim().parse()?;
    let mut stacks = Vec::new();
    let mut calls: Option<Vec<usize>> = None;
    for line in lines {
        let line = line.trim();
        if line.starts_with("MAPPED_LIBRARIES") {
            break;
        }
        if let Some(addresses) = line.strip_prefix('@') {
            let addresses = addresses.split_whitespace();
            let addresses = addresses.map(|it| usize::from_str_radix(it.trim_start_matches("0x"), 16));
            calls = Some(addresses.collect::<Result<_, _>>()?);
        } else if let Some(total) = line.strip_prefix("t*:")
            && let Some(calls) = calls.take()
        {
            let mut numbers = total.split([':', ' ']).filter(|it| !it.is_empty());
            let mut next = || numbers.next().ok_or_else(wrong)?.parse::<f64>().map_err(|_| wrong());
            let (count, bytes) = (next()?, next()?);
            if count > 0.0 && bytes > 0.0 {
                // How many there are for each in the sample: the larger, the more likely it is in.
                let scale = 1.0 / (1.0 - (-bytes / count / interval).exp());
                stacks.push(Stack { calls, bytes: bytes * scale, count: count * scale });
            }
        }
    }
    Ok(stacks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_ends() {
        let has_ended = AtomicBool::new(false);
        let short = Duration::from_millis(100);
        // Nothing comes, and nobody closes it.
        let (from, _to) = io::pipe().unwrap();
        let error = read(from, &mut [0; 8], &has_ended, short).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        for (length, is_ok) in [(7, true), (8, false), (9, false)] {
            let (from, mut to) = io::pipe().unwrap();
            io::Write::write_all(&mut to, &[1; 9][..length]).unwrap();
            drop(to);
            let result = read(from, &mut [0; 8], &has_ended, short);
            assert_eq!(result.is_ok(), is_ok, "{length}: {result:?}");
        }
    }

    #[test]
    fn a_profile() {
        let text = "heap_v2/524288\n  t*: 2: 1048576 [0: 0]\n  t0: 2: 1048576 [0: 0]\n@ 0x10 0x2f\n  t*: 1: 1048576 [0: 0]\n  t0: 1: 1048576 [0: 0]\n@ 0x30\n  t*: 0: 0 [4: 9]\n\nMAPPED_LIBRARIES:\n@ 0x99\n  t*: 1: 1 [0: 0]\n";
        let stacks = parse(text).unwrap();
        assert_eq!(stacks.len(), 1);
        assert_eq!(stacks[0].calls, [0x10, 0x2f]);
        assert!((stacks[0].bytes / 1048576.0 - 1.156).abs() < 0.01, "{stacks:?}");
        for wrong in ["", "heap_v3/1\n", "heap_v2/1\n@ 0xzz\n", "heap_v2/1\n@ 0x1\n t*: 1\n"] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
    }
}
