//! The Cloud Files adapter: a Windows sync root whose placeholders and bytes
//! come from the shared `pdfs-vfs` services.
//!
//! Windows asks a sync provider two things before anything else works: what
//! is in a folder (`FETCH_PLACEHOLDERS`) and the bytes of a file the OS has not
//! hydrated yet (`FETCH_DATA`). [`Provider`] answers both from
//! `pdfs_vfs::listings::Listings` and `pdfs_vfs::reads::Reads`, with names made
//! safe for Windows by `pdfs_vfs::names`, and knows nothing of Windows itself,
//! so its tests run on any platform. [`syncroot`] registers the root and routes
//! the OS callbacks to it; it builds only on Windows.
//!
//! This is step 6 of the plan in proton-drive-linux's `docs/WINDOWS.md`: a
//! prototype that lists and hydrates from a fake Drive. Deletes, renames,
//! local edits and the daemon host come in steps 7 and 8.

pub mod host;
pub mod identity;
pub mod provider;
#[cfg(windows)]
pub mod syncroot;

pub use host::StandaloneHost;
pub use identity::Identity;
pub use provider::{Placeholder, Population, Provider};

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
