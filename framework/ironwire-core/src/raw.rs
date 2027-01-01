//! The C interface of `ffi/src/lib.rt`, which says what each function does.
//! Change both together.
//!
//! A slice is a pointer and a length here, as Rattle passes its `&[T]`.
//!
//! The library is inside the program, byte for byte the file that `build.rs`
//! was given, and `embedded.rs` loads it at the first call. With
//! `IRONWIRE_CORE_LINK=dynamic` at build time, the program is linked to the
//! file instead, and has to find it when it starts.

use crate::FieldAt;

#[repr(C)]
pub struct RawHead {
    pub status: u32,
    pub error: u32,
    pub method_len: usize,
    pub target_len: usize,
    pub version: usize,
    pub field_count: usize,
    pub end: usize,
}

#[repr(C)]
#[derive(Debug)]
pub struct RawAnswer {
    pub status: usize,
    pub a: usize,
    pub b: usize,
    pub c: usize,
}

type Bytes = *const u8;

/// Declares each function once for both ways to reach the library.
macro_rules! interface {
    ($($(#[$doc:meta])* fn $name:ident($($argument:ident: $type:ty),* $(,)?) -> $answer:ty;)*) => {
        #[cfg(ironwire_core_dynamic)]
        unsafe extern "C" {
            $($(#[$doc])* pub fn $name($($argument: $type),*) -> $answer;)*
        }

        /// Where each function is, once the library is loaded.
        #[cfg(not(ironwire_core_dynamic))]
        struct Functions {
            $($name: unsafe extern "C" fn($($type),*) -> $answer,)*
        }

        #[cfg(not(ironwire_core_dynamic))]
        impl Functions {
            fn load() -> Result<Self, String> {
                let library = crate::embedded::Library::load()?;
                Ok(Self {
                    $($name: {
                        let at = library.symbol(concat!(stringify!($name), "\0"))?;
                        // SAFETY: the library has a function of this name, of the type that
                        // is declared here, and is never unloaded. `check_library` compares
                        // the interfaces before any other function is called.
                        unsafe {
                            std::mem::transmute::<*mut std::ffi::c_void, unsafe extern "C" fn($($type),*) -> $answer>(at)
                        }
                    },)*
                })
            }
        }

        $(
            $(#[$doc])*
            #[cfg(not(ironwire_core_dynamic))]
            #[inline]
            #[allow(clippy::too_many_arguments)] // the interface has a length after each pointer
            pub unsafe fn $name($($argument: $type),*) -> $answer {
                // SAFETY: what the function asks for is up to the caller.
                unsafe { (functions().$name)($($argument),*) }
            }
        )*
    };
}

/// Loads the library the first time.
///
/// # Panics
///
/// If the system does not let the program load it.
#[cfg(not(ironwire_core_dynamic))]
#[inline]
fn functions() -> &'static Functions {
    static FUNCTIONS: std::sync::OnceLock<Functions> = std::sync::OnceLock::new();
    FUNCTIONS.get_or_init(|| {
        Functions::load().unwrap_or_else(|error| {
            panic!(
                "cannot load the proven core, which is inside this program: {error}. It needs memfd_create and \
                 /proc. Where they are not allowed, build the program with IRONWIRE_CORE_LINK=dynamic, and copy \
                 libironwire_core.so to a folder that is in its rpath or in LD_LIBRARY_PATH"
            )
        })
    })
}

// They may be called on any thread, but not from a signal handler. Each only
// touches the slices that it gets, and only during the call.
interface! {
    /// Writes the text of `ffi/src/lib.rt` to `out` if it has room for all of
    /// it, and returns its length.
    fn ironwire_interface(out: *mut u8, room: usize) -> usize;
    fn ironwire_parse_head(buf: Bytes, len: usize) -> RawHead;
    fn ironwire_path_len(target: Bytes, len: usize) -> usize;
    fn ironwire_parse_field(buf: Bytes, len: usize, out: *mut FieldAt) -> RawAnswer;
    fn ironwire_parse_fields(block: Bytes, len: usize, out: *mut FieldAt, room: usize) -> usize;
    fn ironwire_framing(block: Bytes, len: usize, count: usize) -> RawAnswer;
    fn ironwire_chunk_size(buf: Bytes, len: usize) -> RawAnswer;
    fn ironwire_persistent(version: usize, block: Bytes, len: usize, count: usize) -> bool;
    fn ironwire_compile(table: Bytes, len: usize, out: *mut usize, room: usize) -> usize;
    /// `index` has to be what `ironwire_compile` gave for this table: the
    /// proof of `dispatch_indexed` requires it.
    fn ironwire_dispatch(
        table: Bytes,
        table_len: usize,
        index: *const usize,
        index_len: usize,
        method: Bytes,
        method_len: usize,
        path: Bytes,
        path_len: usize,
    ) -> RawAnswer;
    fn ironwire_param(pattern: Bytes, pattern_len: usize, path: Bytes, path_len: usize, k: usize) -> RawAnswer;
    fn ironwire_query_value(query: Bytes, query_len: usize, key: Bytes, key_len: usize) -> RawAnswer;
    fn ironwire_check_value(buf: Bytes, len: usize, slash: bool) -> RawAnswer;
    fn ironwire_lifecycle(phase: usize, count: usize, event: usize, flag: bool) -> RawAnswer;
    fn ironwire_push_status(out: *mut u8, room: usize, code: u16, reason: Bytes, len: usize) -> RawAnswer;
    fn ironwire_push_field(
        out: *mut u8,
        room: usize,
        name: Bytes,
        name_len: usize,
        value: Bytes,
        value_len: usize,
    ) -> RawAnswer;
    fn ironwire_push_content_length(out: *mut u8, room: usize, n: usize) -> RawAnswer;
}
