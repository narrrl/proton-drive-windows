//! The answers to `FETCH_PLACEHOLDERS` and `FETCH_DATA`, from the shared
//! services and with no Windows types, so they are tested on every platform.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use pdfs_drive::DriveApi;
use pdfs_store::cache::ContentCache;
use pdfs_store::db::Db;
use pdfs_vfs::listings::{ListError, Listings, ListingsHost};
use pdfs_vfs::names::{Listing, Omitted, Platform};
use pdfs_vfs::reads::{ReadError, ReadState, Reads, ReadsHost};
use pdfs_vfs::writes::WriteState;
use proton_drive_rs::proton_sdk::ids::NodeUid;
use proton_drive_rs::{Node, NodeKind};
use tracing::warn;

use crate::host::StandaloneHost;
use crate::identity::Identity;

/// How long a listing may wait on Drive for the exact sizes of its files.
/// Explorer waits on the answer, as a FUSE `readdir` does.
pub const LISTING_LIMIT: Duration = Duration::from_secs(20);

/// One item to create in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placeholder {
    /// The name on disk: Drive's name, escaped where Windows refuses it.
    pub name: String,
    pub identity: Identity,
    pub is_dir: bool,
}

/// What a folder holds, as Windows can show it.
#[derive(Clone, Debug, Default)]
pub struct Population {
    pub items: Vec<Placeholder>,
    /// Drive items no Windows name can hold, left out and reported.
    pub omitted: Vec<Omitted<NodeUid>>,
}

/// The Drive side of one sync root.
pub struct Provider<H> {
    root: NodeUid,
    listings: Listings<H>,
    reads: Reads<H>,
}

impl<H: ReadsHost + ListingsHost> Provider<H> {
    /// A root at Drive folder `root`, which must be one of the account's own.
    pub fn new(root: NodeUid, listings: Listings<H>, reads: Reads<H>) -> Self {
        Provider {
            root,
            listings,
            reads,
        }
    }

    /// The Drive folder the sync root shows.
    pub fn root(&self) -> &NodeUid {
        &self.root
    }

    /// The identity the sync root itself carries.
    pub fn root_identity(&self) -> Identity {
        Identity {
            uid: self.root.clone(),
            mtime: 0,
            size: 0,
        }
    }

    /// The children of `folder`, with exact sizes and Windows names.
    ///
    /// Blocks the calling thread on the services' runtime, so it must not run
    /// on one of that runtime's workers. Cloud Files calls back on its own
    /// thread pool.
    pub fn placeholders(&self, folder: &NodeUid) -> Result<Population, ListError> {
        let fetched = self.listings.fetch_exact(folder, true, LISTING_LIMIT)?;
        let nodes: HashMap<&NodeUid, &Node> = fetched.nodes.iter().map(|n| (&n.uid, n)).collect();
        let listing = Listing::new(
            Platform::Windows,
            fetched
                .nodes
                .iter()
                .map(|n| (n.uid.clone(), n.name.clone())),
        );
        let items = listing
            .shown()
            .filter_map(|(uid, _, local)| {
                let node = nodes.get(uid)?;
                Some(placeholder(node, local))
            })
            .collect();
        for left_out in listing.omitted() {
            warn!(uid = %left_out.uid, reason = ?left_out.reason, "a Drive item has no Windows name");
        }
        Ok(Population {
            items,
            omitted: listing.omitted().to_vec(),
        })
    }

    /// Bytes `[offset, offset + len)` of the revision `id` names. Blocks, as
    /// [`Provider::placeholders`] does.
    pub fn data(&self, id: &Identity, offset: u64, len: u64) -> Result<Vec<u8>, ReadError> {
        self.reads
            .read_range(&id.uid, id.mtime, id.size, offset, len, true)
    }
}

impl Provider<StandaloneHost> {
    /// A provider with no daemon around it ([`StandaloneHost`]). `rt` runs the
    /// Drive calls.
    pub fn standalone(
        root: NodeUid,
        drive: Arc<dyn DriveApi>,
        db: Arc<Db>,
        cache: Arc<ContentCache>,
        rt: tokio::runtime::Handle,
    ) -> Self {
        let writes = WriteState::default();
        let listings = Listings::new(
            drive.clone(),
            db,
            writes.clone(),
            rt.clone(),
            StandaloneHost,
        );
        let reads = Reads::new(
            ReadState::default(),
            drive,
            cache,
            writes,
            rt,
            StandaloneHost,
        );
        Provider::new(root, listings, reads)
    }
}

fn placeholder(node: &Node, local: &str) -> Placeholder {
    let (is_dir, size) = match &node.kind {
        NodeKind::Folder => (true, 0),
        NodeKind::File { claimed_size, .. } => {
            let size = claimed_size.unwrap_or_else(|| {
                warn!(uid = %node.uid, "a file came without its exact size");
                0
            });
            (false, size.max(0) as u64)
        }
    };
    Placeholder {
        name: local.to_string(),
        identity: Identity {
            uid: node.uid.clone(),
            mtime: node.modification_time,
            size,
        },
        is_dir,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Fixture;

    #[test]
    fn a_folder_becomes_placeholders_with_exact_sizes_and_windows_names() {
        let f = Fixture::new();
        let root = f.provider.root().clone();
        let mut items = f.provider.placeholders(&root).unwrap().items;
        items.sort_by(|a, b| a.name.cmp(&b.name));
        let shown: Vec<(&str, bool, u64)> = items
            .iter()
            .map(|p| (p.name.as_str(), p.is_dir, p.identity.size))
            .collect();
        assert_eq!(
            shown,
            vec![
                ("a.txt", false, 5),
                ("big.bin", false, f.big.len() as u64),
                ("docs", true, 0),
                ("what？.txt", false, 3),
            ]
        );
    }

    #[test]
    fn a_placeholder_is_filled_from_its_identity() {
        let f = Fixture::new();
        let root = f.provider.root().clone();
        let items = f.provider.placeholders(&root).unwrap().items;
        let big = items.iter().find(|p| p.name == "big.bin").unwrap();
        // Across the first block boundary of the fake Drive's 1 MiB blocks.
        let from = (1 << 20) - 100;
        let bytes = f.provider.data(&big.identity, from, 300).unwrap();
        assert_eq!(bytes, &f.big[from as usize..from as usize + 300]);

        let docs = items.iter().find(|p| p.name == "docs").unwrap();
        let inner = f.provider.placeholders(&docs.identity.uid).unwrap().items;
        assert_eq!(inner.len(), 1);
        assert_eq!(f.provider.data(&inner[0].identity, 0, 64).unwrap(), b"beta");
    }
}
