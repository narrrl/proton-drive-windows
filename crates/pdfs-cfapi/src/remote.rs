//! Changes made on Drive, as what the sync root has to show for them.
//!
//! [`Remote`] reads the change facts of the root's volume
//! (`pdfs_vfs::changes`), reads each changed node again, updates the tree
//! [`Provider`] fills, and says what to do on disk as a [`Change`]: a new
//! placeholder, a placeholder that stands for another revision or identity now,
//! a move, or a removal. Like the provider it knows nothing of Windows, so its
//! tests run on every platform; `crate::follow` applies the changes to a sync
//! root.
//!
//! Only folders Windows has listed are kept up to date. A folder never opened
//! has no placeholders below it, and its first listing shows what Drive has
//! then.
//!
//! Our own changes come back through the feed too. A rename or move the user
//! made is already in the tree, so its echo changes nothing. An upload of the
//! user's edit lands a revision this machine sealed: its echo gives the
//! placeholder the new identity and keeps the local bytes. Only a revision made
//! elsewhere dehydrates the file, so its next open reads the new content.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use pdfs_drive::{DriveApi, node_revision_id};
use pdfs_vfs::changes::{Changes, Fact};
use pdfs_vfs::listings::ListingsHost;
use pdfs_vfs::names::{Listing, Platform};
use pdfs_vfs::reads::ReadsHost;
use pdfs_vfs::tree::State;
use proton_drive_rs::proton_sdk::error::ProtonError;
use proton_drive_rs::proton_sdk::ids::NodeUid;
use proton_drive_rs::{DriveEvent, DriveEventScopeId, Node};
use tokio::runtime::Handle;
use tracing::{debug, warn};

use crate::identity::Identity;
use crate::provider::{Placeholder, Provider, Shown, kids, placeholder};

/// What the sync root has to show for a change on Drive. Paths are the
/// Windows names below the root, outermost first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Make `item` in the folder at `folder`.
    Create {
        folder: Vec<String>,
        item: Placeholder,
    },
    /// The placeholder at `path` stands for `identity` now. `dehydrate` when
    /// its content was changed elsewhere, so the bytes on disk are stale. A
    /// placeholder missing there is made, so a change applied only in part
    /// the last time is finished.
    Refresh {
        path: Vec<String>,
        identity: Identity,
        is_dir: bool,
        dehydrate: bool,
    },
    /// Move the item `uid` at `from` to `to`.
    Move {
        uid: NodeUid,
        from: Vec<String>,
        to: Vec<String>,
    },
    /// Take the item `uid` at `path` out of the root. Something else the user
    /// has put there since stays.
    Remove { uid: NodeUid, path: Vec<String> },
}

/// What to do with a placeholder on disk that a [`Change::Refresh`] is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshAction {
    /// It stands for the identity already.
    Nothing,
    /// It holds a local edit not committed yet: leave it, so the edit is
    /// committed on its base and a conflict is kept as a copy, not lost.
    Leave,
    /// Give it the new identity and metadata, keeping its bytes.
    Update,
    /// Give it the new identity and metadata, and drop its stale bytes.
    UpdateAndDehydrate,
}

/// What to do with a placeholder carrying `on_disk` (`None` when it carries
/// no identity of ours), in sync or not, that has to stand for `identity`.
/// `held` is how many bytes the file has here, `None` for an online-only one.
///
/// Bytes that are kept have the length they have. With another one they are
/// not that revision's: an edit made here has just been taken for upload, and
/// the size of the revision before it would cut the file short.
pub fn refresh_action(
    on_disk: Option<&Identity>,
    in_sync: bool,
    held: Option<u64>,
    identity: &Identity,
    is_dir: bool,
    dehydrate: bool,
) -> RefreshAction {
    if on_disk == Some(identity) {
        return RefreshAction::Nothing;
    }
    if !in_sync && !is_dir {
        return RefreshAction::Leave;
    }
    if dehydrate && !is_dir {
        return RefreshAction::UpdateAndDehydrate;
    }
    if !is_dir && held.is_some_and(|len| len != identity.size) {
        return RefreshAction::Leave;
    }
    RefreshAction::Update
}

/// Why a poll stopped.
#[derive(Debug)]
pub enum RemoteError {
    /// Drive could not be read. Nothing was acknowledged past the last event
    /// applied.
    Drive(ProtonError),
    /// The store could not keep the cursor.
    Store(pdfs_core::Error),
    /// A change could not be applied on disk; its event is offered again.
    Apply(String),
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoteError::Drive(error) => write!(f, "Drive could not be read: {error}"),
            RemoteError::Store(error) => write!(f, "the store failed: {error}"),
            RemoteError::Apply(error) => write!(f, "a change could not be applied: {error}"),
        }
    }
}

impl std::error::Error for RemoteError {}

/// The Windows name of the child `uid` of folder `parent`, as a listing of
/// that folder shows it.
fn local_name(st: &State, parent: u64, uid: &NodeUid) -> Option<String> {
    let listing = Listing::new(
        Platform::Windows,
        kids(st, parent)
            .iter()
            .filter_map(|kid| st.entries.get(kid))
            .filter(|entry| !entry.unlinked)
            .map(|entry| (entry.uid.clone(), entry.node.name.clone())),
    );
    listing.local_name(uid).map(str::to_owned)
}

/// The path of `ino` below the root `root`, in Windows names. `None` when it
/// or a folder above it is not in the tree, or has no Windows name.
pub(crate) fn local_path(st: &State, root: u64, ino: u64) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut at = ino;
    while at != root {
        let entry = st.entries.get(&at)?;
        names.push(local_name(st, entry.parent, &entry.uid)?);
        at = entry.parent;
    }
    names.reverse();
    Some(names)
}

/// What a folder of `nodes` shows, by uid.
fn items(nodes: &[Node]) -> HashMap<NodeUid, Placeholder> {
    let listing = Listing::new(
        Platform::Windows,
        nodes.iter().map(|n| (n.uid.clone(), n.name.clone())),
    );
    nodes
        .iter()
        .filter_map(|n| Some((n.uid.clone(), placeholder(n, listing.local_name(&n.uid)?))))
        .collect()
}

/// The changes of the sync root of one [`Provider`].
pub struct Remote<H> {
    provider: Arc<Provider<H>>,
    drive: Arc<dyn DriveApi>,
    rt: Handle,
    changes: Changes,
    /// Drive could not say where its feed stands when this was opened: what
    /// Windows shows is compared with Drive at the first poll that gets
    /// through.
    stale: bool,
    /// What the event a poll stopped at still has to show, and the event
    /// itself unless it was a rebuild. The tree has these changes already, so
    /// reading the event again would find nothing to do.
    unfinished: Option<(Option<DriveEvent>, VecDeque<Change>)>,
    /// Files with an edit from here on its way when Drive told of them. What
    /// they stand for is settled once it is through: until then neither is it
    /// known whose the revision on Drive is, nor are the bytes here that
    /// revision's.
    held_back: HashSet<NodeUid>,
    /// The folders Windows shows the children of. The tree may have dropped
    /// the listing of one since ([`kids`]).
    listed: HashSet<NodeUid>,
}

impl<H: ReadsHost + ListingsHost> Remote<H> {
    /// Follow the volume of `provider`'s root from the cursor the store
    /// holds. With none, a first run, it starts at Drive's head: whatever
    /// Windows lists from now on is current. Without a link the head is asked
    /// for at the first poll that has one.
    pub fn open(
        provider: Arc<Provider<H>>,
        drive: Arc<dyn DriveApi>,
        rt: Handle,
    ) -> Result<Self, RemoteError> {
        let scope = DriveEventScopeId::new(provider.root().volume_id.clone());
        let db = provider.parts().db.clone();
        let mut changes = Changes::open(drive.clone(), db, scope).map_err(RemoteError::Store)?;
        let mut stale = false;
        if changes.needs_rebuild() {
            match rt.block_on(changes.head()) {
                Ok(Some(head)) => changes.adopt(head).map_err(RemoteError::Store)?,
                Ok(None) => {}
                Err(error) => {
                    warn!(%error, "where Drive's changes stand is not known yet");
                    stale = true;
                }
            }
        }
        Ok(Remote {
            provider,
            drive,
            rt,
            changes,
            stale,
            unfinished: None,
            held_back: HashSet::new(),
            listed: HashSet::new(),
        })
    }

    /// The provider whose root this follows.
    pub fn provider(&self) -> &Arc<Provider<H>> {
        &self.provider
    }

    /// Whether a file still waits for an edit from here to get through before
    /// it shows what Drive has.
    pub fn holds_back(&self) -> bool {
        !self.held_back.is_empty()
    }

    /// Read what changed on Drive since the last poll, and hand what the
    /// root has to show for each event to `apply`, in order. An event is
    /// acknowledged once all its changes are applied; the first that fails
    /// stops the poll, and the next one goes on with that change. Returns how
    /// many changes were applied.
    ///
    /// Blocks on the services' runtime, so it must not run on one of its
    /// workers.
    pub fn poll(
        &mut self,
        apply: &mut dyn FnMut(&Change) -> Result<(), String>,
    ) -> Result<usize, RemoteError> {
        let mut applied = 0;
        self.replace_unfinished();
        self.finish(apply, &mut applied)?;
        let outcome = self.apply_events(apply, &mut applied);
        // Only now that what the events changed is in the database too, and
        // with what could not be written there made up for.
        let db = self.provider.parts().db.clone();
        let saved = db
            .repair_lost_tree_writes()
            .and_then(|()| self.changes.save());
        if let Err(error) = saved {
            warn!(%error, "storing the event cursor failed; trying again after the next poll");
        }
        if outcome.is_err() {
            // The feed recorded the event it stopped at as seen, and would
            // skip it. Started again from the stored cursor, it offers it
            // again.
            let scope = DriveEventScopeId::new(self.provider.root().volume_id.clone());
            match Changes::open(self.drive.clone(), self.provider.parts().db.clone(), scope) {
                Ok(changes) => self.changes = changes,
                Err(error) => warn!(%error, "reopening the change feed failed"),
            }
        }
        outcome.map(|()| applied)
    }

    /// Give what the last poll left the places the tree has now. The items
    /// may have been renamed since, and one that shared its name with another
    /// may have it to itself: shown at the place of then, a file went back
    /// from where the user had put it.
    fn replace_unfinished(&mut self) {
        let Some((_, changes)) = &mut self.unfinished else {
            return;
        };
        let st = self.provider.parts().state();
        let root = st.by_uid[self.provider.root()];
        let place = |uid: &NodeUid| local_path(&st, root, *st.by_uid.get(uid)?);
        for change in changes {
            match change {
                Change::Create { folder, item } => {
                    if let Some(mut now) = place(&item.identity.uid)
                        && let Some(name) = now.pop()
                    {
                        (*folder, item.name) = (now, name);
                    }
                }
                Change::Refresh { path, identity, .. } => {
                    if let Some(now) = place(&identity.uid) {
                        *path = now;
                    }
                }
                Change::Move { uid, to, .. } => {
                    if let Some(now) = place(uid) {
                        *to = now;
                    }
                }
                Change::Remove { .. } => {}
            }
        }
    }

    /// Apply what is left of the event the last poll stopped at.
    fn finish(
        &mut self,
        apply: &mut dyn FnMut(&Change) -> Result<(), String>,
        applied: &mut usize,
    ) -> Result<(), RemoteError> {
        let Some((event, changes)) = &mut self.unfinished else {
            return Ok(());
        };
        while let Some(change) = changes.front() {
            debug!(?change, "a change on Drive");
            apply(change).map_err(RemoteError::Apply)?;
            changes.pop_front();
            *applied += 1;
        }
        if let Some(event) = event {
            self.changes
                .acknowledge(event, Ok(()))
                .map_err(RemoteError::Store)?;
        }
        self.unfinished = None;
        Ok(())
    }

    fn apply_events(
        &mut self,
        apply: &mut dyn FnMut(&Change) -> Result<(), String>,
        applied: &mut usize,
    ) -> Result<(), RemoteError> {
        if self.stale {
            let changes = self.rebuild()?;
            self.stale = false;
            self.unfinished = Some((None, changes.into()));
            return self.finish(apply, applied);
        }
        for changes in self.relist_dropped() {
            self.unfinished = Some((None, changes.into()));
            self.finish(apply, applied)?;
        }
        let through: Vec<NodeUid> = self
            .held_back
            .iter()
            .filter(|uid| !self.provider.parts().on_its_way(uid).edit)
            .cloned()
            .collect();
        for uid in through {
            let changes = self.bound(&uid)?;
            self.unfinished = Some((None, changes.into()));
            self.finish(apply, applied)?;
        }
        let events = self
            .rt
            .block_on(self.changes.poll())
            .map_err(RemoteError::Drive)?;
        self.note_listed();
        for event in events {
            if self.changes.is_repeat(&event) {
                continue;
            }
            self.rt
                .block_on(self.changes.converge(&event))
                .map_err(RemoteError::Drive)?;
            let fact = Fact::of(&event);
            let rebuild = matches!(fact, Some(Fact::Rebuild));
            let changes = match fact {
                None => Vec::new(),
                Some(Fact::Bound { uid, .. }) => self.bound(&uid)?,
                Some(Fact::Unbound { uid, .. }) => self.unbound(&uid),
                Some(Fact::Rebuild) => self.rebuild()?,
            };
            // A relisting adopted the head itself, and covers every event up
            // to it, which the rest of this batch is part of.
            self.unfinished = Some(((!rebuild).then_some(event), changes.into()));
            self.finish(apply, applied)?;
            if rebuild {
                return Ok(());
            }
        }
        Ok(())
    }

    /// `uid` is in Drive's tree, new or changed: read it again.
    fn bound(&mut self, uid: &NodeUid) -> Result<Vec<Change>, RemoteError> {
        let provider = self.provider.clone();
        let parts = provider.parts();
        // Asked on both sides of the read: a change that gets through
        // meanwhile may not be in what Drive answers.
        let place = placed(&parts.state(), uid);
        let before = parts.on_its_way(uid);
        let node = self
            .rt
            .block_on(self.drive.get_node(uid))
            .map_err(RemoteError::Drive)?;
        let was_held = self.held_back.remove(uid);
        let mut node = match node {
            Some(node) if !node.trashed => node,
            _ => return Ok(self.unbound(uid)),
        };
        // Read before the tree takes the node: what the store says of the
        // revision does not change under the tree's lock. The queue first: an
        // upload leaves it only once the store knows its revision.
        let ours = before.or(parts.on_its_way(uid));
        if ours.trash {
            debug!(%uid, "deleted here; Drive has yet to hear of it");
            return Ok(Vec::new());
        }
        let new = !parts.state().by_uid.contains_key(uid);
        if new && parts.may_be_made_here(&node) {
            debug!(%uid, name = node.name, "may be what a create here made; asked again later");
            self.held_back.insert(node.uid.clone());
            return Ok(Vec::new());
        }
        let queued = !node.is_folder() && ours.edit;
        let sealed_here = parts.sealed_here(&node);
        let mut st = parts.state();
        // A rename made here since the queue was asked has moved the entry
        // already. Drive's older name would move the file back under the
        // user's hands.
        if (ours.rename || placed(&st, uid) != place)
            && let Some(entry) = st.by_uid.get(uid).and_then(|ino| st.entries.get(ino))
        {
            node.name = entry.node.name.clone();
            node.parent_uid = entry.node.parent_uid.clone();
        }
        let root = st.by_uid[self.provider.root()];
        let new_parent = node
            .parent_uid
            .as_ref()
            .and_then(|parent| st.by_uid.get(parent).copied())
            .filter(|parent| {
                st.children.contains_key(parent)
                    || (st.entries.get(parent)).is_some_and(|e| self.listed.contains(&e.uid))
            });
        let old = st.by_uid.get(uid).copied();
        let mut changes = Vec::new();
        match (old, new_parent) {
            (None, None) => {}
            (None, Some(parent)) => {
                let ino = st.intern(parent, node.clone());
                if let Some(kids) = st.children.get_mut(&parent)
                    && !kids.contains(&ino)
                {
                    kids.push(ino);
                }
                if let (Some(folder), Some(name)) = (
                    local_path(&st, root, parent),
                    local_name(&st, parent, &node.uid),
                ) {
                    changes.push(Change::Create {
                        folder,
                        item: placeholder(&node, &name),
                    });
                }
            }
            (Some(ino), None) => {
                if let Some(path) = local_path(&st, root, ino) {
                    let uid = uid.clone();
                    changes.push(Change::Remove { uid, path });
                }
                st.forget_or_unlink(uid);
            }
            (Some(ino), Some(parent)) => {
                let Some(entry) = st.entries.get(&ino) else {
                    return Ok(changes);
                };
                let from = local_path(&st, root, ino);
                let old_revision = node_revision_id(&entry.node);
                let old_parent = entry.parent;
                let old_name = entry.node.name.clone();
                if old_parent != parent || old_name != node.name {
                    let parent_uid = node.parent_uid.clone().expect("a parent in the tree");
                    // Not `relocate`, which drops the listings of both
                    // folders for a listing that Windows does not ask for.
                    st.rename_in_place(ino, parent, &parent_uid, &node.name);
                }
                st.intern(parent, node.clone());
                let to = local_path(&st, root, ino);
                match (from, to) {
                    (Some(from), Some(to)) => {
                        if from != to {
                            changes.push(Change::Move {
                                uid: uid.clone(),
                                from,
                                to: to.clone(),
                            });
                        }
                        let revision = node_revision_id(&node);
                        // The tree has the revision of a file held back.
                        let changed = revision != old_revision || was_held;
                        let foreign = !node.is_folder() && changed && !sealed_here;
                        if queued {
                            debug!(%uid, "an edit made here is on its way; the file stays");
                            self.held_back.insert(node.uid.clone());
                            return Ok(changes);
                        }
                        let name = to.last().cloned().unwrap_or_default();
                        changes.push(Change::Refresh {
                            path: to,
                            identity: placeholder(&node, &name).identity,
                            is_dir: node.is_folder(),
                            dehydrate: foreign,
                        });
                    }
                    (None, Some(to)) => {
                        let name = to.last().cloned().unwrap_or_default();
                        let folder = to[..to.len() - 1].to_vec();
                        changes.push(Change::Create {
                            folder,
                            item: placeholder(&node, &name),
                        });
                    }
                    (Some(path), None) => {
                        let uid = uid.clone();
                        changes.push(Change::Remove { uid, path });
                    }
                    (None, None) => {}
                }
            }
        }
        Ok(changes)
    }

    /// `uid` left Drive's tree: take it out of the root.
    fn unbound(&self, uid: &NodeUid) -> Vec<Change> {
        let parts = self.provider.parts();
        let mut st = parts.state();
        let root = st.by_uid[self.provider.root()];
        let Some(&ino) = st.by_uid.get(uid) else {
            return Vec::new();
        };
        let path = local_path(&st, root, ino);
        st.forget_or_unlink(uid);
        let uid = uid.clone();
        path.map(|path| Change::Remove { uid, path })
            .into_iter()
            .collect()
    }

    /// Take note of the folders the tree has listed, which Windows shows.
    fn note_listed(&mut self) {
        let provider = self.provider.clone();
        let st = provider.parts().state();
        self.listed.retain(|uid| st.by_uid.contains_key(uid));
        let now = st.children.keys().filter_map(|ino| st.entries.get(ino));
        self.listed.extend(now.map(|entry| entry.uid.clone()));
    }

    /// List the folders again whose listing the tree dropped, and say what
    /// Windows has to show for each. One that cannot be listed now is tried at
    /// the next poll.
    fn relist_dropped(&mut self) -> Vec<Vec<Change>> {
        self.note_listed();
        let provider = self.provider.clone();
        let mut all = Vec::new();
        for folder in self.listed.clone() {
            let (path, shown) = {
                let st = provider.parts().state();
                let Some(&ino) = st.by_uid.get(&folder) else {
                    continue;
                };
                if st.children.contains_key(&ino) {
                    continue;
                }
                let Some(path) = local_path(&st, st.by_uid[provider.root()], ino) else {
                    continue;
                };
                let nodes: Vec<Node> = kids(&st, ino)
                    .iter()
                    .filter_map(|kid| st.entries.get(kid))
                    .map(|entry| entry.node.clone())
                    .collect();
                (path, items(&nodes))
            };
            debug!(%folder, "a folder whose listing was dropped is listed again");
            match provider.placeholders(&folder) {
                Ok(now) => {
                    let mut changes = self.compared(&path, &shown, &now.items);
                    // What the tree had is what Windows shows.
                    changes.retain(|change| match change {
                        Change::Refresh { identity, .. } => shown
                            .get(&identity.uid)
                            .is_none_or(|before| before.identity != *identity),
                        _ => true,
                    });
                    all.push(changes);
                }
                Err(error) => debug!(%folder, ?error, "a folder cannot be listed again yet"),
            }
        }
        all
    }

    /// What folder `path` has to show so that what it `shown` becomes `now`.
    fn compared(
        &mut self,
        path: &[String],
        shown: &HashMap<NodeUid, Placeholder>,
        now: &[Placeholder],
    ) -> Vec<Change> {
        let below = |name: &str| {
            let mut at = path.to_vec();
            at.push(name.to_owned());
            at
        };
        let there: HashSet<&NodeUid> = now.iter().map(|item| &item.identity.uid).collect();
        let mut changes: Vec<Change> = shown
            .iter()
            .filter(|(uid, _)| !there.contains(uid))
            .map(|(uid, before)| Change::Remove {
                uid: uid.clone(),
                path: below(&before.name),
            })
            .collect();
        for item in now {
            let at = below(&item.name);
            let Some(before) = shown.get(&item.identity.uid) else {
                changes.push(Change::Create {
                    folder: path.to_vec(),
                    item: item.clone(),
                });
                continue;
            };
            if before.name != item.name {
                // Renamed in place while the feed was lost.
                changes.push(Change::Move {
                    uid: item.identity.uid.clone(),
                    from: below(&before.name),
                    to: at.clone(),
                });
            }
            changes.extend(self.refreshed(before, item, at));
        }
        changes
    }

    /// Changes went by unseen: list every folder Windows shows again, and
    /// compare. A move between folders shows as a removal and a creation.
    fn rebuild(&mut self) -> Result<Vec<Change>, RemoteError> {
        let head = self
            .rt
            .block_on(self.changes.head())
            .map_err(RemoteError::Drive)?;
        let mut changes = Vec::new();
        let mut removed: Vec<Vec<String>> = Vec::new();
        for Shown {
            uid: folder,
            path,
            items: shown,
        } in self.provider.shown()
        {
            if removed.iter().any(|gone| path.starts_with(gone)) {
                continue;
            }
            let population = match self.provider.placeholders(&folder) {
                Ok(population) => population,
                Err(error) => {
                    warn!(%folder, ?error, "relisting a folder failed");
                    return Err(RemoteError::Apply(format!("relisting {folder} failed")));
                }
            };
            for change in self.compared(&path, &shown, &population.items) {
                if let Change::Remove { path, .. } = &change {
                    removed.push(path.clone());
                }
                changes.push(change);
            }
        }
        if let Some(head) = head {
            self.changes.adopt(head).map_err(RemoteError::Store)?;
        }
        Ok(changes)
    }

    /// The refresh of a placeholder that showed `before` and shows `item`
    /// now, at `path`. None yet for a file whose edit is on its way.
    fn refreshed(
        &mut self,
        before: &Placeholder,
        item: &Placeholder,
        path: Vec<String>,
    ) -> Option<Change> {
        let uid = &item.identity.uid;
        let parts = self.provider.parts();
        if !item.is_dir && (self.held_back.contains(uid) || parts.on_its_way(uid).edit) {
            self.held_back.insert(uid.clone());
            return None;
        }
        let dehydrate = !item.is_dir
            && before.identity.revision != item.identity.revision
            && !parts.tree_sealed_here(uid, &item.identity.revision);
        Some(Change::Refresh {
            path,
            identity: item.identity.clone(),
            is_dir: item.is_dir,
            dehydrate,
        })
    }
}

/// Where the tree has `uid`: its name and folder.
fn placed(st: &State, uid: &NodeUid) -> Option<(String, Option<NodeUid>)> {
    let entry = st.by_uid.get(uid).and_then(|ino| st.entries.get(ino))?;
    Some((entry.node.name.clone(), entry.node.parent_uid.clone()))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use proton_drive_rs::NodeKind;

    use super::*;
    use crate::Local;
    use crate::test_support::Fixture;

    struct Root {
        f: Fixture,
        remote: Remote<crate::StandaloneHost>,
    }

    /// The fixture with its root listed, as Windows lists it first, and the
    /// feed started at Drive's head.
    fn root() -> Root {
        let f = Fixture::new();
        f.provider.placeholders(f.provider.root()).unwrap();
        let remote = Remote::open(
            f.provider.clone(),
            Arc::new(f.client.clone()),
            f.rt.handle().clone(),
        )
        .unwrap();
        Root { f, remote }
    }

    impl Root {
        fn poll(&mut self) -> Vec<Change> {
            let mut seen = Vec::new();
            self.remote
                .poll(&mut |change| {
                    seen.push(change.clone());
                    Ok(())
                })
                .unwrap();
            seen
        }
    }

    fn path(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn removes(change: &Change, name: &str) -> bool {
        matches!(change, Change::Remove { path: p, .. } if *p == path(&[name]))
    }

    #[test]
    fn a_file_made_on_drive_becomes_a_placeholder_in_a_listed_folder() {
        let mut r = root();
        r.f.drive.device().write("new.txt", b"fresh");
        // `docs` was never listed: nothing is shown in it.
        r.f.drive.device().write("docs/unseen.txt", b"quiet");
        let changes = r.poll();
        assert_eq!(changes.len(), 1, "{changes:?}");
        let Change::Create { folder, item } = &changes[0] else {
            panic!("{changes:?}");
        };
        assert!(folder.is_empty());
        assert_eq!(item.name, "new.txt");
        assert_eq!(item.identity.size, 5);
        assert!(r.poll().is_empty(), "applied once");
    }

    #[test]
    fn an_edit_on_drive_dehydrates_and_a_rename_moves() {
        let mut r = root();
        r.f.drive
            .device()
            .write("a.txt", b"alpha, changed elsewhere");
        let changes = r.poll();
        assert!(
            changes.iter().any(|c| matches!(
                c,
                Change::Refresh { path: p, identity, dehydrate: true, .. }
                    if *p == path(&["a.txt"]) && identity.size == 24
            )),
            "{changes:?}"
        );

        r.f.drive.device().rename("a.txt", "b?.txt");
        let changes = r.poll();
        assert!(
            changes.iter().any(|c| matches!(c, Change::Move { from, to, .. } if *from == path(&["a.txt"]) && *to == path(&["b？.txt"]))),
            "{changes:?}"
        );
        assert!(
            !changes.iter().any(|c| matches!(
                c,
                Change::Refresh {
                    dehydrate: true,
                    ..
                }
            )),
            "a rename keeps the bytes: {changes:?}"
        );
    }

    #[test]
    fn a_name_windows_refuses_is_shown_escaped() {
        let mut r = root();
        r.f.drive.device().write("why?.txt", b"because");
        let changes = r.poll();
        assert!(
            changes.iter().any(|c| matches!(
                c,
                Change::Create { item, .. } if item.name == "why？.txt"
            )),
            "{changes:?}"
        );
    }

    #[test]
    fn a_trash_on_drive_removes_and_a_move_out_of_sight_too() {
        let mut r = root();
        r.f.drive.device().trash("a.txt");
        let changes = r.poll();
        assert!(
            matches!(&changes[..], [c] if removes(c, "a.txt")),
            "{changes:?}"
        );
        // Into a folder never listed: it leaves what Windows shows.
        let client = r.f.client.clone();
        let big = r.f.drive.lookup("big.bin").unwrap();
        let docs = r.f.drive.lookup("docs").unwrap();
        r.f.rt
            .block_on(DriveApi::move_node(&client, &big, &docs))
            .unwrap();
        let changes = r.poll();
        assert!(
            matches!(&changes[..], [c] if removes(c, "big.bin")),
            "{changes:?}"
        );
    }

    /// Drive tells of the first save while the second waits to be sent. The
    /// file on disk has the second one's bytes: it must neither lose them nor
    /// take the first one's size.
    #[test]
    fn a_file_whose_edit_is_on_its_way_is_left_alone_until_it_is_through() {
        let mut r = root();
        let host = r.f.drive_host();
        let local = Local::new(r.f.provider.parts().clone(), host.clone());
        let listed = r.f.provider.placeholders(r.f.provider.root()).unwrap();
        let a = listed.items.into_iter().find(|p| p.name == "a.txt");
        let a = a.unwrap().identity;
        let edited = r.f.dir.0.join("edited");
        let save = |content: &[u8]| {
            std::fs::write(&edited, content).unwrap();
            local.commit(&a, &edited).unwrap();
        };
        let send = || {
            let _workers = host.start_drain(1);
            assert!(host.wait_drained(Duration::from_secs(20)));
        };
        save(b"first");
        send();
        save(b"the second save");
        assert_eq!(r.poll(), []);
        assert!(r.remote.holds_back());

        send();
        let changes = r.poll();
        assert!(!changes.is_empty());
        for change in changes {
            assert!(
                matches!(
                    &change,
                    Change::Refresh { path: p, identity, dehydrate: false, .. }
                        if *p == path(&["a.txt"]) && identity.size == 15
                ),
                "{change:?}"
            );
        }
        assert!(!r.remote.holds_back());
    }

    /// Another machine's revision is still shown once an edit from here, now a
    /// conflict copy, is through.
    #[test]
    fn a_revision_from_elsewhere_is_shown_after_the_edit_it_met() {
        let mut r = root();
        let host = r.f.drive_host();
        let local = Local::new(r.f.provider.parts().clone(), host.clone());
        let listed = r.f.provider.placeholders(r.f.provider.root()).unwrap();
        let a = listed.items.into_iter().find(|p| p.name == "a.txt");
        let edited = r.f.dir.0.join("edited");
        std::fs::write(&edited, b"edited here").unwrap();
        local.commit(&a.unwrap().identity, &edited).unwrap();
        r.f.drive.device().write("a.txt", b"changed elsewhere");
        assert_eq!(r.poll(), []);
        {
            let _workers = host.start_drain(1);
            assert!(host.wait_drained(Duration::from_secs(20)));
        }
        let changes = r.poll();
        assert!(
            changes.iter().any(|c| matches!(
                c,
                Change::Refresh { path: p, identity, dehydrate: true, .. }
                    if *p == path(&["a.txt"]) && identity.size == 17
            )),
            "{changes:?}"
        );
        // The conflict copy is new to the tree, whose listing of the folder
        // went with it. Windows does not ask for another one.
        assert!(
            changes.iter().any(|c| matches!(
                c,
                Change::Create { item, .. } if item.name.contains("sync-conflict")
            )),
            "{changes:?}"
        );
        r.f.drive.device().write("big.bin", b"changed too");
        r.f.drive.device().trash("what?.txt");
        let changes = r.poll();
        assert!(
            changes.iter().any(|c| matches!(
                c,
                Change::Refresh { path: p, dehydrate: true, .. } if *p == path(&["big.bin"])
            )),
            "{changes:?}"
        );
        assert!(
            changes.iter().any(|c| removes(c, "what？.txt")),
            "{changes:?}"
        );
    }

    /// What Drive tells while the listing is dropped and cannot be had anew is
    /// about the folder Windows still shows.
    #[test]
    fn a_folder_whose_listing_was_dropped_still_follows_drive() {
        let mut r = root();
        assert_eq!(r.poll(), []);
        let parts = r.f.provider.parts().clone();
        r.f.drive.device().write("a.txt", b"changed elsewhere");
        r.f.drive.device().trash("big.bin");
        r.f.drive.device().write("new.txt", b"new");
        let top = r.f.provider.root().clone();
        let ino = parts.state().by_uid[&top];
        parts.state().invalidate_listing(ino);
        let by_name = |uid: &str| r.f.drive.lookup(uid).unwrap();
        let (a, new) = (by_name("a.txt"), by_name("new.txt"));
        let events = r.f.rt.block_on(r.remote.changes.poll()).unwrap();
        for event in &events {
            r.f.rt.block_on(r.remote.changes.converge(event)).unwrap();
        }
        let changed = r.remote.bound(&a).unwrap();
        assert!(
            matches!(
                &changed[..],
                [Change::Refresh {
                    dehydrate: true,
                    ..
                }]
            ),
            "{changed:?}"
        );
        let made = r.remote.bound(&new).unwrap();
        assert!(matches!(&made[..], [Change::Create { .. }]), "{made:?}");
        assert!(!parts.state().children.contains_key(&ino), "not made up");
        let changes = r.poll();
        assert!(changes.iter().any(|c| removes(c, "big.bin")), "{changes:?}");
        assert!(parts.state().children.contains_key(&ino));
    }

    /// Drive tells of files that were renamed and deleted here before it heard
    /// of either: the disk is right.
    #[test]
    fn what_is_renamed_or_deleted_here_is_not_put_back() {
        let mut r = root();
        let host = r.f.drive_host();
        let local = Local::new(r.f.provider.parts().clone(), host.clone());
        let top = r.f.provider.root_identity();
        let listed = r.f.provider.placeholders(r.f.provider.root()).unwrap();
        let item = |name: &str| {
            let mut items = listed.items.iter();
            items.find(|p| p.name == name).unwrap().identity.clone()
        };
        r.f.drive.device().write("a.txt", b"changed elsewhere");
        r.f.drive.device().write("big.bin", b"changed as well");
        local.rename(&item("a.txt"), &top, "mine.txt").unwrap();
        local.delete(&item("big.bin")).unwrap();
        let changes = r.poll();
        assert!(
            matches!(
                &changes[..],
                [Change::Refresh { path: p, dehydrate: true, .. }] if *p == path(&["mine.txt"])
            ),
            "{changes:?}"
        );
        let _workers = host.start_drain(1);
        assert!(host.wait_drained(Duration::from_secs(20)));
        for change in r.poll() {
            assert!(
                matches!(&change, Change::Refresh { path: p, .. } if *p == path(&["mine.txt"])),
                "{change:?}"
            );
        }
    }

    /// Drive tells of a file made here before it has answered the create. It
    /// is not a second one.
    #[test]
    fn what_a_create_here_made_is_not_shown_twice() {
        let mut r = root();
        let host = r.f.drive_host();
        let parts = r.f.provider.parts().clone();
        let local = Local::new(parts.clone(), host.clone());
        let source = r.f.dir.0.join("made");
        std::fs::write(&source, b"made here").unwrap();
        let top = r.f.provider.root_identity();
        let made = local.create_file(&top, "made.txt", &source).unwrap();
        let op = parts.db.pending_ops().unwrap().remove(0);
        let sent = op.created_at;
        parts
            .db
            .note_create_target(op.id, &top.uid.to_string(), "made.txt", sent)
            .unwrap();
        r.f.drive.device().write("made.txt", b"made here");
        // Renamed since, so the name on Drive is free here.
        local.rename(&made, &top, "renamed.txt").unwrap();
        assert_eq!(r.poll(), []);
        assert!(r.remote.holds_back());
        {
            let _workers = host.start_drain(1);
            assert!(host.wait_drained(Duration::from_secs(20)));
        }
        for change in r.poll() {
            assert!(
                matches!(&change, Change::Refresh { path: p, .. } if *p == path(&["renamed.txt"])),
                "{change:?}"
            );
        }
        let tree = r.f.drive.tree();
        assert!(tree.contains_key("renamed.txt"), "{:?}", tree.keys());
        assert!(!tree.contains_key("made.txt"), "{:?}", tree.keys());
    }

    /// A new file takes the name of one that Drive then says is gone. The
    /// placeholder still carries its stand-in.
    #[test]
    fn a_file_that_took_the_name_of_another_is_another() {
        let r = root();
        let host = r.f.drive_host();
        let parts = r.f.provider.parts();
        let local = Local::new(parts.clone(), host.clone());
        let source = r.f.dir.0.join("made");
        std::fs::write(&source, b"made here").unwrap();
        let top = r.f.provider.root_identity();
        let made = local.create_file(&top, "made.txt", &source).unwrap().uid;
        let gone = r.f.drive.lookup("a.txt").unwrap();
        assert!(parts.is_another(&made, &gone));
        {
            let _workers = host.start_drain(1);
            assert!(host.wait_drained(Duration::from_secs(20)));
        }
        let real = r.f.drive.lookup("made.txt").unwrap();
        assert_ne!(made, real);
        assert!(parts.is_another(&made, &gone));
        assert!(!parts.is_another(&made, &real));
        assert!(!parts.is_another(&real, &real));
    }

    /// The host was killed after the upload, before it knew the revision.
    #[test]
    fn a_revision_of_the_bytes_sent_from_here_is_ours() {
        let r = root();
        r.f.drive.device().write("a.txt", b"sent from here");
        let uid = r.f.drive.lookup("a.txt").unwrap();
        let get = DriveApi::get_node(&r.f.client, &uid);
        let node = r.f.rt.block_on(get).unwrap().unwrap();
        let parts = r.f.provider.parts();
        assert!(!parts.sealed_here(&node));
        let NodeKind::File {
            content_sha1: Some(sha1),
            ..
        } = &node.kind
        else {
            panic!("{node:?}");
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        parts
            .db
            .note_sent_upload(&uid.to_string(), sha1, now)
            .unwrap();
        assert!(parts.sealed_here(&node));
    }

    /// A rename on Drive leaves the other items of the folder followed.
    #[test]
    fn a_change_beside_a_renamed_file_is_shown() {
        let mut r = root();
        r.f.drive.device().rename("a.txt", "c.txt");
        r.poll();
        r.f.drive.device().write("big.bin", b"changed after");
        let changes = r.poll();
        assert!(
            changes.iter().any(|c| matches!(
                c,
                Change::Refresh { path: p, dehydrate: true, .. } if *p == path(&["big.bin"])
            )),
            "{changes:?}"
        );
    }

    #[test]
    fn our_own_upload_comes_back_without_dehydrating() {
        let mut r = root();
        let host = r.f.drive_host();
        let local = Local::new(r.f.provider.parts().clone(), host.clone());
        let a =
            r.f.provider
                .placeholders(r.f.provider.root())
                .unwrap()
                .items
                .into_iter()
                .find(|p| p.name == "a.txt")
                .unwrap()
                .identity;
        let edited = r.f.dir.0.join("edited");
        std::fs::write(&edited, b"alpha, edited here").unwrap();
        local.commit(&a, &edited).unwrap();
        {
            let _workers = host.start_drain(1);
            assert!(host.wait_drained(Duration::from_secs(20)));
        }
        let changes = r.poll();
        assert!(
            changes.iter().any(|c| matches!(
                c,
                Change::Refresh { path: p, identity, dehydrate: false, .. }
                    if *p == path(&["a.txt"]) && identity.size == 18
            )),
            "{changes:?}"
        );
        assert!(
            !changes.iter().any(|c| matches!(
                c,
                Change::Refresh {
                    dehydrate: true,
                    ..
                }
            )),
            "{changes:?}"
        );
    }

    #[test]
    fn a_new_item_made_here_gets_its_drive_identity_once_it_lands() {
        let mut r = root();
        let host = r.f.drive_host();
        let local = Local::new(r.f.provider.parts().clone(), host.clone());
        let top = r.f.provider.root_identity();
        let source = r.f.dir.0.join("source");
        std::fs::write(&source, b"made here").unwrap();
        let made = local.create_file(&top, "here.txt", &source).unwrap();
        {
            let _workers = host.start_drain(1);
            assert!(host.wait_drained(Duration::from_secs(20)));
        }
        let changes = r.poll();
        let refreshed = changes.iter().find_map(|c| match c {
            Change::Refresh {
                path: p,
                identity,
                dehydrate,
                ..
            } if *p == path(&["here.txt"]) => Some((identity.clone(), *dehydrate)),
            _ => None,
        });
        let (identity, dehydrate) = refreshed.unwrap_or_else(|| panic!("{changes:?}"));
        assert_ne!(identity.uid, made.uid, "the stand-in gives way");
        assert_eq!(Some(&identity.uid), r.f.drive.lookup("here.txt").as_ref());
        assert!(!dehydrate, "{changes:?}");
        assert!(
            !changes.iter().any(|c| matches!(c, Change::Create { .. })),
            "{changes:?}"
        );
    }

    /// The cursor is stored with [`Changes::save`], not with each event.
    #[test]
    fn a_restarted_host_goes_on_after_what_it_applied() {
        let mut r = root();
        let stored = |r: &Root| r.f.provider.parts().db.get_event_cursor().unwrap();
        let before = stored(&r);
        r.f.drive.device().write("late.txt", b"late");
        assert!(!r.poll().is_empty());
        assert_ne!(stored(&r), before, "the cursor follows what was applied");

        r.f.drive.device().write("refused.txt", b"later");
        r.f.drive.device().write("last.txt", b"last");
        let reached = stored(&r);
        r.remote
            .poll(&mut |_| Err("Windows says no".into()))
            .unwrap_err();
        assert_eq!(stored(&r), reached, "a refused change is not passed");

        r.remote = Remote::open(
            r.f.provider.clone(),
            Arc::new(r.f.client.clone()),
            r.f.rt.handle().clone(),
        )
        .unwrap();
        r.poll();
        let caught_up = stored(&r);
        assert_ne!(caught_up, reached);
        r.f.drive.device().write("one-more.txt", b"more");
        r.poll();
        assert_ne!(stored(&r), caught_up);
    }

    #[test]
    fn a_lost_cursor_relists_what_windows_shows() {
        let mut r = root();
        r.f.drive.device().write("late.txt", b"late");
        r.f.drive.device().trash("a.txt");
        r.f.provider
            .parts()
            .db
            .set_event_cursor("expired-long-ago")
            .unwrap();
        let mut remote = Remote::open(
            r.f.provider.clone(),
            Arc::new(r.f.client.clone()),
            r.f.rt.handle().clone(),
        )
        .unwrap();
        let mut changes = Vec::new();
        remote
            .poll(&mut |c| {
                changes.push(c.clone());
                Ok(())
            })
            .unwrap();
        assert!(changes.iter().any(|c| removes(c, "a.txt")), "{changes:?}");
        assert!(
            changes
                .iter()
                .any(|c| matches!(c, Change::Create { item, .. } if item.name == "late.txt")),
            "{changes:?}"
        );
        r.remote = remote;
        assert!(r.poll().is_empty(), "caught up at the head");
    }

    #[test]
    fn a_refresh_leaves_a_local_edit_and_dehydrates_only_when_asked() {
        let identity = |revision: &str| Identity {
            uid: NodeUid::new(
                proton_drive_rs::proton_sdk::ids::VolumeId::from("v"),
                proton_drive_rs::proton_sdk::ids::LinkId::from("l"),
            ),
            mtime: 1,
            size: 2,
            revision: Some(revision.into()),
        };
        let (old, new) = (identity("r1"), identity("r2"));
        assert_eq!(
            refresh_action(Some(&new), false, Some(new.size), &new, false, true),
            RefreshAction::Nothing
        );
        assert_eq!(
            refresh_action(Some(&old), false, Some(old.size), &new, false, true),
            RefreshAction::Leave
        );
        assert_eq!(
            refresh_action(Some(&old), true, Some(old.size), &new, false, true),
            RefreshAction::UpdateAndDehydrate
        );
        assert_eq!(
            refresh_action(Some(&old), true, Some(new.size), &new, false, false),
            RefreshAction::Update
        );
        assert_eq!(
            refresh_action(Some(&old), true, None, &new, false, false),
            RefreshAction::Update,
            "an online-only file has no bytes to cut"
        );
        assert_eq!(
            refresh_action(Some(&old), true, Some(new.size + 9), &new, false, false),
            RefreshAction::Leave,
            "the bytes here are newer than what Drive tells of"
        );
        assert_eq!(
            refresh_action(None, false, None, &new, true, true),
            RefreshAction::Update,
            "a folder holds no bytes"
        );
    }

    /// Windows could not move a file yet, and the user moved it meanwhile. The
    /// next try took it to the place it was meant for first.
    #[test]
    fn a_change_tried_again_goes_where_the_item_is_now() {
        let mut r = root();
        let host = r.f.drive_host();
        let local = Local::new(r.f.provider.parts().clone(), host.clone());
        let top = r.f.provider.root_identity();
        let listed = r.f.provider.placeholders(r.f.provider.root()).unwrap();
        let mut items = listed.items.iter();
        let id = items.find(|p| p.name == "a.txt").unwrap().identity.clone();
        r.f.drive.device().rename("a.txt", "theirs.txt");
        r.remote
            .poll(&mut |_| Err("the file is open".into()))
            .unwrap_err();
        local.rename(&id, &top, "mine.txt").unwrap();
        let changes = r.poll();
        assert!(!changes.is_empty());
        for change in &changes {
            let (Change::Move { to: at, .. } | Change::Refresh { path: at, .. }) = change else {
                panic!("{change:?}");
            };
            assert_eq!(*at, path(&["mine.txt"]), "{change:?}");
        }
    }

    #[test]
    fn a_failed_apply_offers_the_event_again() {
        let mut r = root();
        r.f.drive.device().write("new.txt", b"fresh");
        let failed = r.remote.poll(&mut |_| Err("disk full".into()));
        assert!(matches!(failed, Err(RemoteError::Apply(_))));
        // The tree took the node already, so what was left to show is kept.
        let changes = r.poll();
        assert!(
            changes.iter().any(|c| matches!(
                c,
                Change::Create { item, .. } if item.name == "new.txt"
            )),
            "{changes:?}"
        );
        assert!(r.poll().is_empty(), "and it is applied once");
    }
}
