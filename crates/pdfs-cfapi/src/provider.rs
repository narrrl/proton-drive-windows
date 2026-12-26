//! The answers to `FETCH_PLACEHOLDERS` and `FETCH_DATA`, from the shared
//! services and with no Windows types, so they are tested on every platform.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use pdfs_core::lockrank::{Rank, Ranked};
use pdfs_drive::{DriveApi, node_revision_id, parse_uid};
use pdfs_store::cache::ContentCache;
use pdfs_store::db::{Db, OP_CREATE, OP_RENAME, OP_REVISION, OP_TRASH, local_lid};
use pdfs_vfs::ids::is_local_uid;
use pdfs_vfs::listings::{ListError, Listings, ListingsHost};
use pdfs_vfs::names::{Listing, Omitted, Platform};
use pdfs_vfs::reads::{ReadError, ReadState, Reads, ReadsHost};
use pdfs_vfs::tree::{State, StateGuard};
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

/// A folder Windows shows, as the tree has it now.
#[derive(Clone, Debug)]
pub struct Shown {
    pub uid: NodeUid,
    /// The Windows names from the root down; empty for the root itself.
    pub path: Vec<String>,
    /// What the folder shows, by uid.
    pub items: HashMap<NodeUid, Placeholder>,
}

/// The store and the tree a sync root's services share: the placeholders
/// listed so far, by uid and by folder, as `pdfs-vfs` keeps them for FUSE.
/// [`crate::local::Local`] changes them through the same tree.
#[derive(Clone)]
pub struct Parts {
    pub tree: Arc<Ranked<State>>,
    pub db: Arc<Db>,
    pub cache: Arc<ContentCache>,
    pub writes: WriteState,
}

impl Parts {
    /// The tree, writing what it changes through to the database when the
    /// guard drops.
    pub fn state(&self) -> StateGuard<'_> {
        StateGuard::new(self.tree.lock(), &self.db)
    }

    /// What of `uid` changed here and is not through to Drive yet.
    pub fn on_its_way(&self, uid: &NodeUid) -> OnItsWay {
        let key = uid.to_string();
        // The store also knows what an earlier run queued. If it cannot say,
        // the item is left alone for now.
        let queued = |kind| self.db.has_pending_op(&key, kind).unwrap_or(true);
        OnItsWay {
            edit: self.writes.is_queued(uid) || queued(OP_REVISION),
            rename: queued(OP_RENAME),
            trash: self.writes.hidden().contains(uid) || queued(OP_TRASH),
        }
    }

    /// Whether `uid` has content that is not through to Drive yet: an edit, or
    /// all of a new file.
    pub fn content_on_its_way(&self, uid: &NodeUid) -> bool {
        self.on_its_way(uid).edit
            || self
                .db
                .has_pending_op(&uid.to_string(), OP_CREATE)
                .unwrap_or(true)
    }

    /// Whether the revision `node` has was made here.
    pub fn sealed_here(&self, node: &Node) -> bool {
        let NodeKind::File { content_sha1, .. } = &node.kind else {
            return false;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let uid = node.uid.to_string();
        let revision = node_revision_id(node);
        let known = self.db.own_sealed_rev(&uid, now).ok().flatten();
        revision.is_some() && revision == known
            // A host killed right after an upload never learned the revision
            // it made. The bytes it sent say the same.
            || content_sha1
                .as_ref()
                .is_some_and(|sha1| self.db.sent_upload(&uid, sha1, now).unwrap_or(false))
    }

    /// [`Parts::sealed_here`] for the revision the tree has for `uid`, which
    /// must be `revision`.
    pub fn tree_sealed_here(&self, uid: &NodeUid, revision: &Option<String>) -> bool {
        let node = {
            let st = self.state();
            let entry = st.by_uid.get(uid).and_then(|ino| st.entries.get(ino));
            entry.map(|entry| entry.node.clone())
        };
        node.is_some_and(|node| node_revision_id(&node) == *revision && self.sealed_here(&node))
    }

    /// The uid Drive gave the node queued under the stand-in `uid`, once its
    /// create has landed.
    pub fn landed(&self, uid: &NodeUid) -> Option<NodeUid> {
        let lid = local_lid(&uid.to_string())?;
        self.db
            .uid_of_lid(lid)
            .ok()
            .flatten()
            .and_then(|real| parse_uid(&real))
            .filter(|real| real != uid)
    }

    /// Whether Drive's `node`, which the tree does not have, may be one that a
    /// create made here was sent for and has not been answered yet. The tree
    /// has it under its stand-in then.
    pub fn may_be_made_here(&self, node: &Node) -> bool {
        let Some(parent) = node.parent_uid.as_ref().map(NodeUid::to_string) else {
            return false;
        };
        // The queue first: a create leaves it when its row takes the uid.
        let sent = self.db.has_create_sent_as(&parent, &node.name, 0);
        let withdrawn = self.db.queued_trashes_in(&parent);
        if sent.unwrap_or(true) || withdrawn.is_ok_and(|(names, _)| names.contains(&node.name)) {
            return true;
        }
        let stand_ins: Vec<NodeUid> = {
            let st = self.state();
            st.by_uid
                .keys()
                .filter(|uid| is_local_uid(uid))
                .cloned()
                .collect()
        };
        stand_ins
            .iter()
            .any(|uid| self.landed(uid).as_ref() == Some(&node.uid))
    }

    /// Whether the placeholder that carries `on_disk` is `meant`.
    pub fn is_same(&self, on_disk: &NodeUid, meant: &NodeUid) -> bool {
        on_disk == meant || self.landed(on_disk).as_ref() == Some(meant)
    }

    /// Whether the placeholder that carries `on_disk` is another item than
    /// `meant`: one the tree has too. A stand-in the store no longer knows is
    /// that of an item gone from Drive, so it can be the one meant.
    pub fn is_another(&self, on_disk: &NodeUid, meant: &NodeUid) -> bool {
        let known = |uid: &NodeUid| self.state().by_uid.contains_key(uid);
        if on_disk == meant {
            return false;
        }
        if known(on_disk) {
            return true;
        }
        self.landed(on_disk)
            .is_some_and(|real| real != *meant && known(&real))
    }
}

/// What changed here and is not through to Drive yet. Until it is, what Drive
/// says of the item is older than what the disk shows.
#[derive(Clone, Copy, Debug, Default)]
pub struct OnItsWay {
    pub edit: bool,
    pub rename: bool,
    pub trash: bool,
}

impl OnItsWay {
    /// What is on its way in either of two looks. What Drive said between
    /// them may be from before.
    pub fn or(self, other: OnItsWay) -> OnItsWay {
        OnItsWay {
            edit: self.edit || other.edit,
            rename: self.rename || other.rename,
            trash: self.trash || other.trash,
        }
    }
}

/// The Drive side of one sync root.
pub struct Provider<H> {
    root: NodeUid,
    parts: Parts,
    listings: Listings<H>,
    reads: Reads<H>,
}

impl<H: ReadsHost + ListingsHost> Provider<H> {
    /// A root at Drive folder `root`, which must be one of the account's own.
    /// The tree starts with the root alone; each listing adds what it shows.
    pub fn new(root: Node, parts: Parts, listings: Listings<H>, reads: Reads<H>) -> Self {
        let uid = root.uid.clone();
        parts.state().install_root(root);
        Provider {
            root: uid,
            parts,
            listings,
            reads,
        }
    }

    /// The tree and store this root's services share.
    pub fn parts(&self) -> &Parts {
        &self.parts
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
            revision: None,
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
        self.remember(folder, &listing, &nodes);
        for left_out in listing.omitted() {
            warn!(uid = %left_out.uid, reason = ?left_out.reason, "a Drive item has no Windows name");
        }
        Ok(Population {
            items,
            omitted: listing.omitted().to_vec(),
        })
    }

    /// Put what a folder shows into the tree under it, so a later delete,
    /// rename or edit of a placeholder finds its node, parent and Drive name.
    /// A folder the tree does not have yet (its own parent never listed)
    /// keeps nothing.
    fn remember(
        &self,
        folder: &NodeUid,
        listing: &Listing<NodeUid>,
        nodes: &HashMap<&NodeUid, &Node>,
    ) {
        let mut st = self.parts.state();
        let Some(&parent) = st.by_uid.get(folder) else {
            warn!(%folder, "listed a folder the tree does not have");
            return;
        };
        // The listing is the folder's whole content, with what the queue has
        // not sent laid over, so it replaces what the tree had under it, as
        // the FUSE adapter's listing does.
        let inos: Vec<u64> = listing
            .shown()
            .filter_map(|(uid, _, _)| nodes.get(uid))
            .map(|node| st.intern(parent, (*node).clone()))
            .collect();
        st.children.insert(parent, inos.into());
        // Recorded in the store, so a later start knows Windows has listed
        // this folder and does not ask again ([`Provider::restore`]).
        st.record_listed(folder.clone());
    }

    /// Put back into the tree what Windows has listed before, from the store,
    /// before the root is connected again. With full population Windows does
    /// not list a folder twice, so without this every placeholder made at an
    /// earlier start would be unknown: its changes refused, and Drive's
    /// changes under it left out. Reads only the store, so it works offline.
    /// Returns how many folders it put back.
    pub fn restore(&self) -> usize {
        let mut folders = vec![self.root.clone()];
        let mut restored = 0;
        while let Some(folder) = folders.pop() {
            let nodes: Vec<Node> = match self.parts.db.children_if_listed(&folder) {
                // The store keeps a file deleted here until its trash is
                // through. Put back, it was in the way of the file that took
                // its name.
                Ok(Some(nodes)) => nodes
                    .into_iter()
                    .filter(|node| !self.parts.on_its_way(&node.uid).trash)
                    .collect(),
                Ok(None) => continue,
                Err(error) => {
                    warn!(%folder, %error, "a listed folder could not be read from the store");
                    continue;
                }
            };
            let listing = Listing::new(
                Platform::Windows,
                nodes.iter().map(|n| (n.uid.clone(), n.name.clone())),
            );
            let by_uid: HashMap<&NodeUid, &Node> = nodes.iter().map(|n| (&n.uid, n)).collect();
            self.remember(&folder, &listing, &by_uid);
            restored += 1;
            folders.extend(
                listing
                    .shown()
                    .filter_map(|(uid, _, _)| by_uid.get(uid))
                    .filter(|node| matches!(node.kind, NodeKind::Folder))
                    .map(|node| node.uid.clone()),
            );
        }
        restored
    }

    /// Every folder Windows has listed, outermost first, with what it shows.
    pub fn shown(&self) -> Vec<Shown> {
        let st = self.parts.state();
        let Some(&root) = st.by_uid.get(&self.root) else {
            return Vec::new();
        };
        let mut shown = Vec::new();
        let mut folders = VecDeque::from([(root, self.root.clone(), Vec::new())]);
        while let Some((ino, uid, path)) = folders.pop_front() {
            let Some(kids) = st.children.get(&ino) else {
                continue;
            };
            let kids: Vec<_> = kids
                .iter()
                .filter_map(|kid| Some((*kid, st.entries.get(kid)?)))
                .filter(|(_, entry)| !entry.unlinked)
                .collect();
            let listing = Listing::new(
                Platform::Windows,
                kids.iter()
                    .map(|(_, entry)| (entry.uid.clone(), entry.node.name.clone())),
            );
            let mut items = HashMap::new();
            for (kid, entry) in kids {
                let Some(name) = listing.local_name(&entry.uid) else {
                    continue;
                };
                if entry.node.is_folder() {
                    let mut below = path.clone();
                    below.push(name.to_owned());
                    folders.push_back((kid, entry.uid.clone(), below));
                }
                items.insert(entry.uid.clone(), placeholder(&entry.node, name));
            }
            shown.push(Shown { uid, path, items });
        }
        shown
    }

    /// Bytes `[offset, offset + len)` of the revision `id` names. Blocks, as
    /// [`Provider::placeholders`] does.
    pub fn data(&self, id: &Identity, offset: u64, len: u64) -> Result<Vec<u8>, ReadError> {
        self.reads
            .read_range(&id.uid, id.mtime, id.size, offset, len, true)
    }
}

impl Provider<StandaloneHost> {
    /// A provider with no daemon around it ([`StandaloneHost`]), online. `rt`
    /// runs the Drive calls.
    pub fn standalone(
        root: Node,
        drive: Arc<dyn DriveApi>,
        db: Arc<Db>,
        cache: Arc<ContentCache>,
        rt: tokio::runtime::Handle,
    ) -> Self {
        Self::standalone_on(root, drive, db, cache, rt, StandaloneHost::default())
    }

    /// [`Provider::standalone`] over `host`, whose link the caller sets.
    pub fn standalone_on(
        root: Node,
        drive: Arc<dyn DriveApi>,
        db: Arc<Db>,
        cache: Arc<ContentCache>,
        rt: tokio::runtime::Handle,
        host: StandaloneHost,
    ) -> Self {
        let writes = WriteState::default();
        // What an earlier run deleted and Drive still has. Without it a new
        // file of the same name took that node for its own, and the trash took
        // the new content along.
        match db.pending_ops() {
            Ok(ops) => ops
                .iter()
                .filter(|op| op.kind == OP_TRASH)
                .filter_map(|op| parse_uid(&op.uid))
                .for_each(|uid| writes.hide(&uid)),
            Err(error) => warn!(%error, "reading what is still to be deleted failed"),
        }
        let parts = Parts {
            tree: Arc::new(Ranked::new(
                Rank::State,
                State::new(db.clone(), HashMap::new()),
            )),
            db: db.clone(),
            cache: cache.clone(),
            writes: writes.clone(),
        };
        let listings = Listings::new(drive.clone(), db, writes.clone(), rt.clone(), host.clone());
        let reads = Reads::new(ReadState::default(), drive, cache, writes, rt, host);
        Provider::new(root, parts, listings, reads)
    }
}

/// The items of `folder`, also while the tree has no listing of it.
///
/// The shared services drop a folder's listing when Drive has something in it
/// that they do not know, such as a conflict copy, and count on the next look
/// into the folder to list it again. Windows lists a folder once and never
/// asks again, so what is on disk is still what the tree knew.
/// [`crate::Remote`] lists it at the next poll.
pub(crate) fn kids(st: &State, folder: u64) -> Vec<u64> {
    if let Some(kids) = st.children.get(&folder) {
        return kids.to_vec();
    }
    st.entries
        .iter()
        .filter(|(kid, entry)| {
            entry.parent == folder && **kid != folder && !entry.unlinked && !entry.node.trashed
        })
        .map(|(kid, _)| *kid)
        .collect()
}

pub(crate) fn placeholder(node: &Node, local: &str) -> Placeholder {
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
            revision: node_revision_id(node),
        },
        is_dir,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pdfs_drive::DriveApi;
    use proton_drive_rs::proton_sdk::ids::NodeUid;

    use super::Provider;
    use crate::host::StandaloneHost;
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
    fn a_new_start_knows_the_folders_windows_listed_before() {
        let f = Fixture::new();
        let root = f.provider.root().clone();
        let items = f.provider.placeholders(&root).unwrap().items;
        let docs = items.iter().find(|p| p.name == "docs").unwrap();
        let docs = docs.identity.uid.clone();
        let again = || {
            let node =
                f.rt.block_on(DriveApi::get_node(&f.client, &root))
                    .unwrap()
                    .unwrap();
            let parts = f.provider.parts();
            Provider::standalone(
                node,
                Arc::new(f.client.clone()),
                parts.db.clone(),
                parts.cache.clone(),
                f.rt.handle().clone(),
            )
        };
        let known = |p: &Provider<StandaloneHost>, uid: &NodeUid| {
            let st = p.parts().state();
            st.by_uid.get(uid).map(|ino| st.children.contains_key(ino))
        };

        // Only the root was listed: its items are known, docs is not listed.
        let second = again();
        assert_eq!(second.restore(), 1);
        assert_eq!(known(&second, &root), Some(true));
        assert_eq!(known(&second, &docs), Some(false));

        // Once docs is listed too, the next start knows what it holds.
        second.placeholders(&docs).unwrap();
        let third = again();
        assert_eq!(third.restore(), 2);
        assert_eq!(known(&third, &docs), Some(true));
        let b = f.drive.lookup("docs/b.txt").unwrap();
        assert!(third.parts().state().by_uid.contains_key(&b));
    }

    /// A host killed right after a file was deleted or made finds the one gone
    /// and the other there.
    #[test]
    fn a_new_start_knows_what_was_changed_last() {
        let f = Fixture::new();
        let root = f.provider.root().clone();
        let items = f.provider.placeholders(&root).unwrap().items;
        let a = items.iter().find(|p| p.name == "a.txt").unwrap();
        let parts = f.provider.parts();
        let host = f.drive_host();
        parts
            .db
            .replace_ops_with_trash(&a.identity.uid.to_string(), "a.txt", 1)
            .unwrap();
        host.drain()
            .queue_local_node_authorized(&root, "made.txt", false, false)
            .unwrap();

        let node =
            f.rt.block_on(DriveApi::get_node(&f.client, &root))
                .unwrap()
                .unwrap();
        let next = Provider::standalone(
            node,
            Arc::new(f.client.clone()),
            parts.db.clone(),
            parts.cache.clone(),
            f.rt.handle().clone(),
        );
        // The queue passes over the node of a file deleted here when a new one
        // takes its name.
        assert!(next.parts().writes.is_hidden(&a.identity.uid));
        next.restore();
        let shown = next.shown().remove(0).items;
        let mut names: Vec<&str> = shown.values().map(|item| item.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["big.bin", "docs", "made.txt", "what？.txt"]);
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
