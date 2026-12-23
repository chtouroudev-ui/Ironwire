//! Finding the route of a request, and reading its parameters.

use crate::{impossible, part, raw};

/// A table of routes and its index.
pub struct RouteTable {
    table: Box<[u8]>,
    /// What `compile` gave for `table`. `dispatch` relies on that, so neither
    /// field can change.
    index: Box<[usize]>,
}

/// Which route a request goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatch<'a> {
    Found {
        /// The number of the route's line in the table, from 0.
        route: usize,
        /// Its pattern, for `param`.
        pattern: &'a [u8],
    },
    /// Some route has this path, but none with this method.
    MethodNotAllowed,
    NotFound,
}

impl RouteTable {
    /// The table is text, one route per line: the method, one space, and the
    /// pattern, such as `GET /users/:id`. The first route that matches wins.
    pub fn new(table: impl Into<Vec<u8>>) -> RouteTable {
        let table = table.into().into_boxed_slice();
        let compile = |out: &mut [usize]| {
            crate::checked();
            // SAFETY: both are live slices, and `out` is only written to.
            unsafe { raw::ironwire_compile(table.as_ptr(), table.len(), out.as_mut_ptr(), out.len()) }
        };
        let mut index = vec![0; compile(&mut [])].into_boxed_slice();
        assert_eq!(compile(&mut index), index.len(), "the same table has the same index");
        RouteTable { table, index }
    }

    /// The table, as it was given.
    pub fn table(&self) -> &[u8] {
        &self.table
    }

    /// A few numbers for each line of the table (eight today); see `router::compile`.
    pub fn index(&self) -> &[usize] {
        &self.index
    }

    pub fn dispatch(&self, method: &[u8], path: &[u8]) -> Dispatch<'_> {
        crate::checked();
        // SAFETY: all are live slices that are only read, and `index` is what
        // `compile` gave for `table`.
        let answer = unsafe {
            raw::ironwire_dispatch(
                self.table.as_ptr(),
                self.table.len(),
                self.index.as_ptr(),
                self.index.len(),
                method.as_ptr(),
                method.len(),
                path.as_ptr(),
                path.len(),
            )
        };
        match answer.status {
            0 => Dispatch::Found { route: answer.a, pattern: part(&self.table, answer.b, answer.c) },
            1 => Dispatch::MethodNotAllowed,
            2 => Dispatch::NotFound,
            _ => impossible("dispatch", &answer),
        }
    }
}

/// Parameter number `k`, from 0, of a path that matched `pattern`. It is still
/// percent-encoded, and never empty.
pub fn param<'a>(pattern: &[u8], path: &'a [u8], k: usize) -> Option<&'a [u8]> {
    crate::checked();
    // SAFETY: both are live slices that are only read.
    let answer = unsafe { raw::ironwire_param(pattern.as_ptr(), pattern.len(), path.as_ptr(), path.len(), k) };
    match answer.status {
        0 => Some(part(path, answer.a, answer.b)),
        1 => None,
        _ => impossible("param", &answer),
    }
}

/// The value of the first pair with this key in a query, such as `a=1&b=2`.
/// The key is compared, and the value returned, still percent-encoded.
pub fn query_value<'a>(query: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    crate::checked();
    // SAFETY: both are live slices that are only read.
    let answer = unsafe { raw::ironwire_query_value(query.as_ptr(), query.len(), key.as_ptr(), key.len()) };
    match answer.status {
        0 => Some(part(query, answer.a, answer.b)),
        1 => None,
        _ => impossible("query_value", &answer),
    }
}

/// How many bytes `value` has once percent-decoded, or `None` if it has a bad
/// escape, a NUL, or, unless `slash`, a `/`. Refuse a slash in a path's
/// parameter, where `%2F` would hide one.
pub fn check_value(value: &[u8], slash: bool) -> Option<usize> {
    crate::checked();
    // SAFETY: a live slice that is only read.
    let answer = unsafe { raw::ironwire_check_value(value.as_ptr(), value.len(), slash) };
    match answer.status {
        0 => Some(answer.a),
        1 => None,
        _ => impossible("check_value", &answer),
    }
}
