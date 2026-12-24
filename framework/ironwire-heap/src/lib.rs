//! Which part of an application holds its memory.
//!
//! UNPROVEN: this crate is Rust around jemalloc, which is C. See `docs/trust.md`.
//!
//! In `main.rs`, and only there, since a program has one allocator:
//!
//! ```no_run
//! ironwire_heap::use_it!();
//!
//! # use ironwire_manage::{Manage, ManageConfig};
//! # async fn start() -> std::io::Result<()> {
//! let manage = Manage::new("shop", "1").heap(ironwire_heap::profile).start(ManageConfig::from_env()?).await?;
//! # manage.stop().await;
//! # Ok(())
//! # }
//! # fn main() {}
//! ```
//!
//! `GET /heap` of the management address then says which calls have asked for the memory that is
//! held now, and what has changed since the last time it was asked. `docs/memory.md` says how to find
//! a leak with it.
//!
//! - **It takes a sample**, one allocation for each 512 KiB or so. A small number is chance: look at what
//!   is large, or grows.
//! - **It only sees what Rust code asks for.** The proven core, OpenSSL's kin and other C libraries, and the
//!   stacks of threads have memory of their own: compare `process.memory.usage` with `ironwire.allocator.allocated`.
//! - **A profile says something about the program**: the names of its functions, and how much each holds. No
//!   values. So `Manage` gives it only to those with the token.
//! - **Names of functions need symbols.** With `strip = true` in the profile of Cargo there are only addresses.

#[cfg(target_os = "linux")]
mod dump;
#[cfg(target_os = "linux")]
mod numbers;
#[cfg(target_os = "linux")]
mod pprof;
#[cfg(target_os = "linux")]
mod report;

#[doc(hidden)]
pub use tikv_jemallocator::Jemalloc;

use ironwire_web::BoxError;

/// Takes jemalloc as the allocator of the program, and has it keep a sample of who asked for memory.
///
/// Only once, in the `main.rs` of a program.
#[macro_export]
macro_rules! use_it {
    () => {
        #[global_allocator]
        static ALLOCATOR: $crate::Jemalloc = $crate::Jemalloc;

        // jemalloc reads it at its first call, before `main`.
        #[allow(non_upper_case_globals)]
        #[unsafe(export_name = "_rjem_malloc_conf")]
        pub static malloc_conf: &[u8; 68] =
            b"prof:true,prof_active:true,lg_prof_sample:19,background_thread:true\0";
    };
}

/// For `ironwire_manage::Manage::heap`: the text for people, or for `go tool pprof` and its kin if
/// `for_pprof`.
///
/// It takes a moment, and all threads wait for a part of it. An error if the program does not
/// have `use_it!`, or if it takes more than 5 seconds or 64 MiB.
#[cfg(target_os = "linux")]
pub fn profile(for_pprof: bool) -> Result<Vec<u8>, BoxError> {
    let stacks = dump::stacks()?;
    if for_pprof { Ok(report::pprof(stacks)) } else { Ok(report::text(stacks).into_bytes()) }
}

/// Only on Linux.
#[cfg(not(target_os = "linux"))]
pub fn profile(_: bool) -> Result<Vec<u8>, BoxError> {
    Err("a profile of the memory needs Linux".into())
}

/// Shows what the allocator holds in the metrics of `ironwire-telemetry`, and lets it warn of what
/// grows there. Once, at the start.
///
/// An error if the program does not have `use_it!`.
#[cfg(target_os = "linux")]
pub fn measure() -> Result<(), BoxError> {
    numbers::measure()
}

/// Only on Linux.
#[cfg(not(target_os = "linux"))]
pub fn measure() -> Result<(), BoxError> {
    Err("it needs Linux".into())
}

/// Whether jemalloc is the allocator of this program, and not only there.
#[cfg(target_os = "linux")]
fn is_on() -> Result<(), BoxError> {
    // SAFETY: the name ends with a 0, and is a `bool`.
    let is_on = unsafe { tikv_jemalloc_ctl::raw::read::<bool>(b"opt.prof\0") };
    if is_on == Ok(true) { Ok(()) } else { Err("main.rs has no `ironwire_heap::use_it!();`".into()) }
}
