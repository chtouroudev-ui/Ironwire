//! The library inside the program, and how it is loaded from there.
//!
//! The bytes are those of the file that `build.rs` was given, unchanged. The
//! system's own loader reads them from a file that is only in memory, so
//! nothing is written to a disk, where somebody could change it, and no
//! folder is searched for a library of the same name.

use std::ffi::{CStr, c_void};
use std::fs::File;
use std::io::{Error, Write};
use std::os::fd::{AsRawFd, FromRawFd};

static BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libironwire_core.so"));

/// `MFD_EXEC` of Linux 6.3, which `libc` does not have for this system. Without
/// it, a system with `vm.memfd_noexec=1` makes files that cannot be loaded.
const MFD_EXEC: libc::c_uint = 0x10;

/// The loaded library. It is never unloaded: Rattle does not allow that.
pub struct Library(*mut c_void);

impl Library {
    pub fn load() -> Result<Self, String> {
        let mut file = memory_file().map_err(|error| format!("memfd_create: {error}"))?;
        file.write_all(BYTES).map_err(|error| format!("writing to memory: {error}"))?;
        let path = format!("/proc/self/fd/{}\0", file.as_raw_fd());
        // SAFETY: the path ends with a NUL. The library's initialisers are those that the system
        // runs for a program that is linked to it. The mapping outlives the file, which closes here.
        let handle = unsafe { libc::dlopen(path.as_ptr().cast(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() { Err(loader_error()) } else { Ok(Self(handle)) }
    }

    /// Where the symbol is. `name` ends with a NUL.
    pub fn symbol(&self, name: &str) -> Result<*mut c_void, String> {
        let name = CStr::from_bytes_with_nul(name.as_bytes()).expect("the name ends with a NUL");
        // SAFETY: the handle is of a library that is never unloaded.
        let at = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        if at.is_null() { Err(loader_error()) } else { Ok(at) }
    }
}

/// An empty file in memory, which closes when this process starts another program.
fn memory_file() -> Result<File, Error> {
    let create = |flags| {
        // SAFETY: the name ends with a NUL.
        let fd = unsafe { libc::memfd_create(c"libironwire_core.so".as_ptr(), flags) };
        if fd < 0 { Err(Error::last_os_error()) } else { Ok(fd) }
    };
    let fd = create(libc::MFD_CLOEXEC | MFD_EXEC).or_else(|error| match error.raw_os_error() {
        // Linux before 6.3 does not know the flag, and needs none.
        Some(libc::EINVAL) => create(libc::MFD_CLOEXEC),
        _ => Err(error),
    })?;
    // SAFETY: the descriptor is new, and nobody else has it.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// What the system's loader says about its last failure in this thread.
fn loader_error() -> String {
    // SAFETY: the text is valid until the next call of the loader in this thread.
    unsafe {
        let text = libc::dlerror();
        if text.is_null() { "no reason given".into() } else { CStr::from_ptr(text).to_string_lossy().into_owned() }
    }
}
