//! Immutable capture storage with no named files or disk writes.
//! Linux shares sealed mappings over file descriptors. The Windows host
//! shares owned buffers across readers in a single process.

#[cfg(not(windows))]
mod linux;
#[cfg(not(windows))]
pub use linux::*;

// Exercise the Windows storage contract in host-side unit tests, too.
#[cfg(any(windows, test))]
mod owned;
#[cfg(windows)]
pub use owned::*;
