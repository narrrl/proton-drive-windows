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
//! What the user changes in the root (deletes, renames, new files and edits)
//! goes to [`Local`], which maps it onto the namespace and open-file services
//! over the tree the provider fills. What changes on Drive comes from
//! [`remote::Remote`] as placeholder changes, which `follow` applies to the
//! root.
//!
//! [`pin`] decides what Explorer's pin states ask of a file, and `pinning`
//! applies them. `pdfs-host` puts all of it together. `docs/ARCHITECTURE.md`
//! has the whole picture.

pub mod fetch;
#[cfg(windows)]
pub mod follow;
pub mod host;
pub mod identity;
pub mod local;
pub mod pin;
#[cfg(windows)]
pub mod pinning;
pub mod provider;
pub mod remote;
pub mod scan;
#[cfg(windows)]
pub mod shell;
#[cfg(windows)]
pub mod syncroot;
#[cfg(windows)]
pub mod watch;

pub use host::StandaloneHost;
pub use identity::Identity;
pub use local::{Local, LocalError, Refusal, below_root};
pub use provider::{Parts, Placeholder, Population, Provider, Shown};
pub use remote::{Change, Remote};

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
