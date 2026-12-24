//! A profile as `go tool pprof` and others read it: `profile.proto` of github.com/google/pprof.
//!
//! The names of the functions are in it, so that whoever reads it needs no copy of the program.

use std::collections::HashMap;

/// A message of Protobuf, being written.
#[derive(Default)]
struct Message(Vec<u8>);

impl Message {
    fn number(&mut self, mut it: u64) {
        while it >= 0x80 {
            self.0.push(it as u8 | 0x80);
            it >>= 7;
        }
        self.0.push(it as u8);
    }

    fn varint(&mut self, field: u64, value: u64) {
        self.number(field << 3);
        self.number(value);
    }

    fn bytes(&mut self, field: u64, value: &[u8]) {
        self.number(field << 3 | 2);
        self.number(value.len() as u64);
        self.0.extend(value);
    }

    fn packed(&mut self, field: u64, values: impl Iterator<Item = u64>) {
        let mut inner = Message::default();
        values.for_each(|it| inner.number(it));
        self.bytes(field, &inner.0);
    }
}

/// The names in a profile, each with its number.
struct Table {
    numbers: HashMap<String, u64>,
    names: Vec<String>,
}

impl Table {
    fn number(&mut self, name: &str) -> u64 {
        if let Some(it) = self.numbers.get(name) {
            return *it;
        }
        let number = self.names.len() as u64;
        self.names.push(name.to_string());
        self.numbers.insert(name.to_string(), number);
        number
    }
}

/// For each stack its calls, the nearest first, how many pieces, and how many bytes.
pub(crate) fn encode<'a>(
    stacks: impl Iterator<Item = (&'a [usize], f64, f64)>,
    mut names: impl FnMut(usize) -> Vec<String>,
) -> Vec<u8> {
    let mut out = Message::default();
    // The first has to be the empty one.
    let mut table = Table { numbers: HashMap::new(), names: Vec::new() };
    table.number("");
    for (name, unit) in [("inuse_objects", "count"), ("inuse_space", "bytes")] {
        let mut kind = Message::default();
        kind.varint(1, table.number(name));
        kind.varint(2, table.number(unit));
        out.bytes(1, &kind.0);
    }
    let mut places: HashMap<usize, u64> = HashMap::new();
    // By the number of the name. A function has the same one.
    let mut functions: Vec<u64> = Vec::new();
    for (calls, count, bytes) in stacks {
        let mut sample = Message::default();
        let numbers: Vec<u64> = calls
            .iter()
            .map(|call| {
                let next = places.len() as u64 + 1;
                *places.entry(*call).or_insert_with(|| {
                    let mut place = Message::default();
                    place.varint(1, next);
                    place.varint(3, *call as u64);
                    for name in names(*call) {
                        let function = table.number(&name);
                        functions.push(function);
                        let mut line = Message::default();
                        line.varint(1, function);
                        place.bytes(4, &line.0);
                    }
                    out.bytes(4, &place.0);
                    next
                })
            })
            .collect();
        sample.packed(1, numbers.into_iter());
        sample.packed(2, [count as u64, bytes as u64].into_iter());
        out.bytes(2, &sample.0);
    }
    functions.sort_unstable();
    functions.dedup();
    for it in functions {
        let mut function = Message::default();
        function.varint(1, it);
        function.varint(2, it);
        out.bytes(5, &function.0);
    }
    for name in &table.names {
        out.bytes(6, name.as_bytes());
    }
    // What to show at first.
    out.varint(14, table.numbers["inuse_space"]);
    out.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_the_format_says() {
        let stacks: [(&[usize], f64, f64); 1] = [(&[0x10, 0x20], 2.4, 300.0)];
        let bytes = encode(stacks.into_iter(), |it| vec![if it == 0x10 { "a" } else { "b" }.into()]);
        let mut expected: Vec<u8> = Vec::new();
        expected.extend([0x0a, 4, 0x08, 1, 0x10, 2]); // objects
        expected.extend([0x0a, 4, 0x08, 3, 0x10, 4]); // space
        expected.extend([0x22, 8, 0x08, 1, 0x18, 0x10, 0x22, 2, 0x08, 5]); // at 0x10, in a
        expected.extend([0x22, 8, 0x08, 2, 0x18, 0x20, 0x22, 2, 0x08, 6]); // at 0x20, in b
        expected.extend([0x12, 9, 0x0a, 2, 1, 2, 0x12, 3, 2, 0xac, 2]); // the sample
        expected.extend([0x2a, 4, 0x08, 5, 0x10, 5, 0x2a, 4, 0x08, 6, 0x10, 6]); // the functions
        expected.extend([0x32, 0]);
        for name in ["inuse_objects", "count", "inuse_space", "bytes", "a", "b"] {
            expected.extend([0x32, name.len() as u8]);
            expected.extend(name.bytes());
        }
        expected.extend([0x70, 3]);
        assert_eq!(bytes, expected);
    }
}
