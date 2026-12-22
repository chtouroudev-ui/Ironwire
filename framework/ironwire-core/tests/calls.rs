//! Every function of the library but `parse_head`: against native Rattle on
//! the whole corpus, and against answers written here by hand.

use ironwire_core::*;
use std::path::PathBuf;

/// FNV-1a, over whole numbers, as in ffi/native/src/calls.rt.
struct Sum(u64);

impl Sum {
    fn new() -> Sum {
        Sum(0xcbf2_9ce4_8422_2325)
    }

    fn add(&mut self, value: usize) {
        self.0 = (self.0 ^ value as u64).wrapping_mul(0x100_0000_01b3);
    }

    fn all(&mut self, values: [usize; 4]) {
        values.into_iter().for_each(|it| self.add(it));
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.add(bytes.len());
        bytes.iter().for_each(|&it| self.add(it as usize));
    }

    fn framing(&mut self, answer: Framing) {
        self.all(match answer {
            Framing::NoBody => [0, 0, 0, 0],
            Framing::Sized(n) => [1, n, 0, 0],
            Framing::Chunked => [2, 0, 0, 0],
            Framing::Invalid => [3, 0, 0, 0],
        });
    }

    fn persistent(&mut self, block: &[u8], count: usize) {
        self.add(persistent(Version::Http10, block, count) as usize);
        self.add(persistent(Version::Http11, block, count) as usize);
    }

    /// Where `part` is in `whole`, if there is one.
    fn part(&mut self, whole: &[u8], part: Option<&[u8]>) {
        self.all(match part {
            Some(it) => [0, offset(whole, it), it.len(), 0],
            None => [1, 0, 0, 0],
        });
    }
}

const KEYS: [&[u8]; 6] = [b"", b"q", b"page", b"lang", b"Host", b"GET /search?q"];
const CODES: [u16; 9] = [0, 99, 100, 200, 204, 404, 599, 600, 65535];
const NAMES: [&[u8]; 5] = [b"", b"X-Name", b"Bad Name", b"Bad:Name", b"Content-Type"];

fn offset(whole: &[u8], part: &[u8]) -> usize {
    part.as_ptr() as usize - whole.as_ptr() as usize
}

fn file(lines: &mut Vec<String>, name: &str, bytes: &[u8]) {
    let mut line = |function: &str, sum: Sum| lines.push(format!("{name}\t{function}\t{}", sum.0));
    let (mut paths, mut fields, mut frames, mut chunks) = (Sum::new(), Sum::new(), Sum::new(), Sum::new());
    let (mut persists, mut queries, mut checks) = (Sum::new(), Sum::new(), Sum::new());
    for k in 0..=bytes.len() {
        let buf = &bytes[..k];
        paths.add(path_len(buf));
        match parse_field(buf) {
            Field::Complete(at, end) => {
                let (name, value) = (at.name(buf), at.value(buf));
                fields.all([0, offset(buf, name), name.len(), offset(buf, value)]);
                fields.all([value.len(), end, 0, 0]);
            }
            Field::Partial => fields.add(1),
            Field::BadName => fields.add(2),
            Field::BadValue => fields.add(3),
        }
        for count in [0, 1, 3, 100] {
            frames.framing(framing(buf, count));
            persists.persistent(buf, count);
        }
        chunks.all(match chunk_size(buf) {
            ChunkSize::Complete { size, line } => [0, size, line, 0],
            ChunkSize::Partial => [1, 0, 0, 0],
            ChunkSize::Invalid => [2, 0, 0, 0],
        });
        for key in KEYS {
            queries.part(buf, query_value(buf, key));
        }
        for slash in [false, true] {
            checks.all(match check_value(buf, slash) {
                Some(n) => [0, n, 0, 0],
                None => [1, 0, 0, 0],
            });
        }
    }
    line("path_len", paths);
    line("parse_field", fields);
    line("framing", frames);
    line("chunk_size", chunks);
    line("persistent", persists);
    line("query_value", queries);
    line("check_value", checks);

    // What follows the first line, as the header block it is in corpus/heads.
    let block = bytes.iter().position(|&it| it == b'\n').map_or(bytes, |it| &bytes[it + 1..]);
    let (mut frames, mut persists, mut fields) = (Sum::new(), Sum::new(), Sum::new());
    for count in 0..=101 {
        frames.framing(framing(block, count));
        persists.persistent(block, count);
    }
    line("framing of the block", frames);
    line("persistent of the block", persists);
    let mut all = [FieldAt::default(); 101];
    let count = read_fields(block, &mut all);
    for at in &all[..count] {
        let (name, value) = (at.name(block), at.value(block));
        fields.all([offset(block, name), name.len(), offset(block, value), value.len()]);
    }
    fields.add(count);
    line("parse_fields", fields);

    let mut walk = Sum::new();
    let mut at = 0;
    while at <= bytes.len() {
        let ChunkSize::Complete { size, line } = chunk_size(&bytes[at..]) else { break };
        walk.all([0, size, line, 0]);
        if size == 0 || size > bytes.len() {
            break;
        }
        at += line + size + 2;
    }
    line("chunk_size of each chunk", walk);

    let (mut statuses, mut pushed) = (Sum::new(), Sum::new());
    let texts = bytes.split(|&it| it == b'\n').map(|it| it.strip_suffix(b"\r").unwrap_or(it));
    for text in texts.chain([bytes]) {
        // What is already in the buffer has to stay.
        let push = |sum: &mut Sum, push: &dyn Fn(&mut Vec<u8>) -> bool| {
            let mut out = b"before".to_vec();
            sum.add(push(&mut out) as usize);
            sum.bytes(out.strip_prefix(b"before").unwrap());
        };
        for code in CODES {
            push(&mut statuses, &|out| push_status(out, code, text));
        }
        for name in NAMES {
            push(&mut pushed, &|out| push_field(out, name, text));
        }
        push(&mut pushed, &|out| push_field(out, text, b"value"));
    }
    line("push_status", statuses);
    line("push_field", pushed);
}

fn routes(lines: &mut Vec<String>, table: &[u8], requests: &[u8]) {
    let mut line = |function: &str, sum: Sum| lines.push(format!("routes\t{function}\t{}", sum.0));
    let compiled = RouteTable::new(table);
    let mut index = Sum::new();
    index.add(compiled.index().len());
    compiled.index().iter().for_each(|&it| index.add(it));
    line("compile", index);

    let (mut found, mut params) = (Sum::new(), Sum::new());
    for request in requests.split(|&it| it == b'\n').filter(|it| !it.is_empty()) {
        let space = request.iter().position(|&it| it == b' ').unwrap();
        let path = &request[space + 1..];
        for method in [&request[..space], b"BREW"] {
            match compiled.dispatch(method, path) {
                Dispatch::Found { route, pattern } => {
                    found.all([0, route, offset(compiled.table(), pattern), pattern.len()]);
                    for k in 0..4 {
                        params.part(path, param(pattern, path, k));
                    }
                }
                Dispatch::MethodNotAllowed => found.all([1, 0, 0, 0]),
                Dispatch::NotFound => found.all([2, 0, 0, 0]),
            }
        }
    }
    line("dispatch", found);
    line("param", params);
}

fn numbers(lines: &mut Vec<String>) {
    let mut sum = Sum::new();
    let mut check = |n: usize| {
        let mut out = Vec::new();
        push_content_length(&mut out, n);
        assert_eq!(out, format!("Content-Length: {n}\r\n").into_bytes());
        sum.bytes(&out);
    };
    for power in 0..20 {
        let n = 10usize.pow(power);
        [n - 1, n, n + 1].into_iter().for_each(&mut check);
    }
    check(usize::MAX);
    lines.push(format!("numbers\tpush_content_length\t{}", sum.0));
}

fn lifecycles(lines: &mut Vec<String>) {
    let lists: [&[usize]; 12] = [
        &[0],
        &[1],
        &[2],
        &[3],
        &[4],
        &[5],
        &[6],
        &[7],
        &[2, 0, 6],
        &[0, 0, 0, 1, 0, 2, 4, 6, 6, 0, 2, 5, 0],
        &[0, 4, 5, 6, 3, 1, 7, 0],
        &[3, 7, 6],
    ];
    let mut sum = Sum::new();
    for list in lists {
        let mut connection = Lifecycle::new();
        for i in 0..1100 {
            let action = connection.on(match list[i % list.len()] {
                0 => Event::Complete { close: false },
                1 => Event::Complete { close: true },
                2 => Event::Partial { full: false },
                3 => Event::Partial { full: true },
                4 => Event::Invalid,
                5 => Event::Eof,
                6 => Event::Flushed,
                _ => Event::Idle,
            });
            let (what, close) = match action {
                Action::Answer { close } => (0, close as usize),
                Action::Read => (1, 0),
                Action::TooLarge => (2, 0),
                Action::BadRequest => (3, 0),
                Action::Wait => (4, 0),
                Action::Shutdown => (5, 0),
                Action::Drain => (6, 0),
                Action::Close => (7, 0),
            };
            let place = match connection.phase() {
                Phase::Open => 0,
                Phase::Closing => 1,
                Phase::Draining => 2,
                Phase::Done => 3,
            };
            sum.all([what, close, place, connection.served()]);
        }
    }
    lines.push(format!("events\tlifecycle\t{}", sum.0));
}

#[test]
fn every_function_agrees_with_native_rattle_on_the_corpus() {
    let path = PathBuf::from(env!("IRONWIRE_CORE_LIB_DIR")).join("calls.tsv");
    let native = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}; run scripts/build-core.sh", path.display()));
    let corpus = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus"));
    let read = |name: &str| std::fs::read(corpus.join(name)).unwrap();

    let mut lines = Vec::new();
    routes(&mut lines, &read("routes/table.txt"), &read("routes/requests.txt"));
    numbers(&mut lines);
    lifecycles(&mut lines);
    let mut count = 0;
    for dir in ["valid", "invalid", "heads/valid", "heads/invalid", "chunked"] {
        let mut names: Vec<String> = std::fs::read_dir(corpus.join(dir))
            .unwrap()
            .map(|it| format!("{dir}/{}", it.unwrap().file_name().into_string().unwrap()))
            .filter(|it| it.ends_with(".bin"))
            .collect();
        names.sort();
        count += names.len();
        names.iter().for_each(|it| file(&mut lines, it, &read(it)));
    }
    println!("{count} files, {} checksums", lines.len());
    assert!(count > 350, "only {count} files");
    assert_eq!(lines.len(), native.lines().count());
    for (here, there) in lines.iter().zip(native.lines()) {
        assert_eq!(here, there);
    }
}

#[test]
fn fields_of_a_block() {
    let block = b"Host: a\r\nX-Tab:\t v w \t\r\nEmpty:\r\n\r\nrest";
    let mut all = [FieldAt::default(); 8];
    assert_eq!(read_fields(block, &mut all), 3);
    let read: Vec<_> = all[..3].iter().map(|it| (it.name(block), it.value(block))).collect();
    assert_eq!(read, [(&b"Host"[..], &b"a"[..]), (b"X-Tab", b"v w"), (b"Empty", b"")]);
    // It stops when the room is full.
    assert_eq!(read_fields(block, &mut all[..2]), 2);
    assert_eq!(read_fields(block, &mut []), 0);
    assert_eq!(read_fields(b"", &mut all), 0);

    assert!(matches!(parse_field(b"A: b\r\n"), Field::Complete(_, 6)));
    assert_eq!(parse_field(b"A: b\r"), Field::Partial);
    assert_eq!(parse_field(b"A : b\r\n"), Field::BadName);
    assert_eq!(parse_field(b"A: \x01\r\n"), Field::BadValue);
}

#[test]
fn bodies_and_persistence() {
    assert_eq!(framing(b"\r\n", 0), Framing::NoBody);
    assert_eq!(framing(b"Content-Length: 12\r\n\r\n", 1), Framing::Sized(12));
    assert_eq!(framing(b"transfer-encoding: Chunked\r\n\r\n", 1), Framing::Chunked);
    let both = b"Content-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n";
    assert_eq!(framing(both, 2), Framing::Invalid);
    assert_eq!(framing(b"Content-Length: 5\r\nContent-Length: 5\r\n\r\n", 2), Framing::Invalid);
    assert_eq!(framing(b"Content-Length: +5\r\n\r\n", 1), Framing::Invalid);

    assert_eq!(chunk_size(b"1f\r\nrest"), ChunkSize::Complete { size: 31, line: 4 });
    let most = ChunkSize::Complete { size: usize::MAX, line: 18 };
    assert_eq!(chunk_size(b"ffffffffffffffff\r\n"), most);
    assert_eq!(chunk_size(b"10000000000000000\r\n"), ChunkSize::Invalid);
    assert_eq!(chunk_size(b"5;x=y\r\n"), ChunkSize::Complete { size: 5, line: 7 });
    assert_eq!(chunk_size(b"5;x\ny\r\n"), ChunkSize::Invalid);
    assert_eq!(chunk_size(b"5\r"), ChunkSize::Partial);

    assert!(persistent(Version::Http11, b"\r\n", 0));
    assert!(!persistent(Version::Http10, b"\r\n", 0));
    assert!(!persistent(Version::Http11, b"Connection: x, Close\r\n\r\n", 1));
    assert!(persistent(Version::Http10, b"Connection: keep-alive\r\n\r\n", 1));
}

#[test]
fn routes_and_values() {
    let table = RouteTable::new("GET /\nGET /users/me\nGET /users/:id\nPUT /users/:id/posts/:post");
    let path = b"/users/7/posts/a%20b";
    let Dispatch::Found { route: 3, pattern } = table.dispatch(b"PUT", path) else { panic!() };
    assert_eq!(pattern, b"/users/:id/posts/:post");
    assert_eq!(param(pattern, path, 0), Some(&b"7"[..]));
    assert_eq!(param(pattern, path, 1), Some(&b"a%20b"[..]));
    assert_eq!(param(pattern, path, 2), None);
    assert_eq!(table.dispatch(b"GET", path), Dispatch::MethodNotAllowed);
    assert_eq!(table.dispatch(b"GET", b"/users/"), Dispatch::NotFound);
    assert!(matches!(table.dispatch(b"GET", b"/users/me"), Dispatch::Found { route: 1, .. }));
    assert_eq!(RouteTable::new("").dispatch(b"GET", b"/"), Dispatch::NotFound);

    assert_eq!(path_len(b"/a?b?c"), 2);
    assert_eq!(path_len(b"/a"), 2);
    assert_eq!(query_value(b"a=1&b=2&a=3", b"a"), Some(&b"1"[..]));
    assert_eq!(query_value(b"a&b", b"b"), Some(&b""[..]));
    assert_eq!(query_value(b"a=1", b"c"), None);
    assert_eq!(check_value(b"a%20b", false), Some(3));
    assert_eq!(check_value(b"a%2Fb", false), None);
    assert_eq!(check_value(b"a%2Fb", true), Some(3));
    assert_eq!(check_value(b"%00", true), None);
    assert_eq!(check_value(b"%2", true), None);
}

#[test]
fn a_connection_ends() {
    let mut connection = Lifecycle::new();
    for _ in 0..999 {
        assert_eq!(connection.on(Event::Complete { close: false }), Action::Answer { close: false });
    }
    // The last request that it may carry.
    assert_eq!(connection.on(Event::Complete { close: false }), Action::Answer { close: true });
    assert_eq!((connection.phase(), connection.served()), (Phase::Closing, 1000));
    assert_eq!(connection.on(Event::Complete { close: false }), Action::Wait);
    assert_eq!(connection.on(Event::Flushed), Action::Shutdown);
    assert_eq!(connection.on(Event::Partial { full: false }), Action::Drain);
    assert_eq!(connection.on(Event::Eof), Action::Close);
    assert_eq!(connection.phase(), Phase::Done);

    assert_eq!(Lifecycle::new().on(Event::Partial { full: true }), Action::TooLarge);
    assert_eq!(Lifecycle::new().on(Event::Idle), Action::Close);
}

#[test]
fn response_heads() {
    let mut out = Vec::new();
    assert!(push_status(&mut out, 404, b"Not Found"));
    assert!(push_field(&mut out, b"X-A", b"b c"));
    push_content_length(&mut out, 0);
    let good = b"HTTP/1.1 404 Not Found\r\nX-A: b c\r\nContent-Length: 0\r\n";
    assert_eq!(out, good);
    // An attempt to add a field, or to end the head, is refused.
    assert!(!push_field(&mut out, b"X-B", b"c\r\nSet-Cookie: d"));
    assert!(!push_field(&mut out, b"X-B: c\r\n\r\n", b"d"));
    assert!(!push_status(&mut out, 200, b"OK\r\nX: y"));
    assert!(!push_status(&mut out, 600, b"OK"));
    assert_eq!(out, good);
}
