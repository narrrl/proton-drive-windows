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

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use pdfs_drive::{DriveApi, node_revision_id};
use pdfs_vfs::changes::{Changes, Fact};
use pdfs_vfs::listings::ListingsHost;
use pdfs_vfs::names::{Listing, Platform};
use pdfs_vfs::reads::ReadsHost;
use pdfs_vfs::tree::State;
use proton_drive_rs::proton_sdk::error::ProtonError;
use proton_drive_rs::proton_sdk::ids::NodeUid;
use proton_drive_rs::{DriveEvent, DriveEventScopeId};
use tokio::runtime::Handle;
use tracing::{debug, warn};

use crate::identity::Identity;
use crate::provider::{Placeholder, Provider, Shown, placeholder};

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
    /// Move the item at `from` to `to`.
    Move { from: Vec<String>, to: Vec<String> },
    /// Take the item at `path` out of the root.
    Remove { path: Vec<String> },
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
pub fn refresh_action(
    on_disk: Option<&Identity>,
    in_sync: bool,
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
        RefreshAction::UpdateAndDehydrate
    } else {
        RefreshAction::Update
    }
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
    let kids = st.children.get(&parent)?;
    let listing = Listing::new(
        Platform::Windows,
        kids.iter()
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

/// Whether the tree has listed folder `ino`, so Windows shows its children.
fn listed(st: &State, ino: u64) -> bool {
    st.children.contains_key(&ino)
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
        })
    }

    /// The provider whose root this follows.
    pub fn provider(&self) -> &Arc<Provider<H>> {
        &self.provider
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
        let events = self
            .rt
            .block_on(self.changes.poll())
            .map_err(RemoteError::Drive)?;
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

    /// Whether `uid` now has `revision` because this machine sealed it.
    fn sealed_here(&self, uid: &NodeUid, revision: &Option<String>) -> bool {
        let Some(revision) = revision else {
            return false;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        self.provider
            .parts()
            .db
            .own_sealed_rev(&uid.to_string(), now)
            .ok()
            .flatten()
            .is_some_and(|own| own == *revision)
    }

    /// `uid` is in Drive's tree, new or changed: read it again.
    fn bound(&self, uid: &NodeUid) -> Result<Vec<Change>, RemoteError> {
        let node = self
            .rt
            .block_on(self.drive.get_node(uid))
            .map_err(RemoteError::Drive)?;
        let node = match node {
            Some(node) if !node.trashed => node,
            _ => return Ok(self.unbound(uid)),
        };
        // Read before the tree takes the node: what the store says of the
        // revision does not change under the tree's lock.
        let sealed_here = self.sealed_here(uid, &node_revision_id(&node));
        let parts = self.provider.parts();
        let mut st = parts.state();
        let root = st.by_uid[self.provider.root()];
        let new_parent = node
            .parent_uid
            .as_ref()
            .and_then(|parent| st.by_uid.get(parent).copied())
            .filter(|&parent| listed(&st, parent));
        let old = st.by_uid.get(uid).copied();
        let mut changes = Vec::new();
        match (old, new_parent) {
            (None, None) => {}
            (None, Some(parent)) => {
                let ino = st.intern(parent, node.clone());
                let kids = st.children.entry(parent).or_default();
                if !kids.contains(&ino) {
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
                    changes.push(Change::Remove { path });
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
                    st.relocate(ino, old_parent, parent, &parent_uid, &node.name);
                    let kids = st.children.entry(parent).or_default();
                    if !kids.contains(&ino) {
                        kids.push(ino);
                    }
                }
                st.intern(parent, node.clone());
                let to = local_path(&st, root, ino);
                match (from, to) {
                    (Some(from), Some(to)) => {
                        if from != to {
                            changes.push(Change::Move {
                                from,
                                to: to.clone(),
                            });
                        }
                        let revision = node_revision_id(&node);
                        let foreign = !node.is_folder() && revision != old_revision && !sealed_here;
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
                    (Some(from), None) => changes.push(Change::Remove { path: from }),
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
        path.map(|path| Change::Remove { path })
            .into_iter()
            .collect()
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
            let now: HashMap<&NodeUid, &Placeholder> = population
                .items
                .iter()
                .map(|item| (&item.identity.uid, item))
                .collect();
            for (uid, before) in &shown {
                if !now.contains_key(uid) {
                    let mut gone = path.clone();
                    gone.push(before.name.clone());
                    removed.push(gone.clone());
                    changes.push(Change::Remove { path: gone });
                }
            }
            for item in &population.items {
                let mut at = path.clone();
                at.push(item.name.clone());
                match shown.get(&item.identity.uid) {
                    None => changes.push(Change::Create {
                        folder: path.clone(),
                        item: item.clone(),
                    }),
                    Some(before) if before.name != item.name => {
                        // Renamed in place while the feed was lost.
                        let mut from = path.clone();
                        from.push(before.name.clone());
                        changes.push(Change::Move {
                            from,
                            to: at.clone(),
                        });
                        changes.push(self.refreshed(before, item, at));
                    }
                    Some(before) => changes.push(self.refreshed(before, item, at)),
                }
            }
        }
        if let Some(head) = head {
            self.changes.adopt(head).map_err(RemoteError::Store)?;
        }
        Ok(changes)
    }

    /// The refresh of a placeholder that showed `before` and shows `item`
    /// now, at `path`.
    fn refreshed(&self, before: &Placeholder, item: &Placeholder, path: Vec<String>) -> Change {
        let dehydrate = !item.is_dir
            && before.identity.revision != item.identity.revision
            && !self.sealed_here(&item.identity.uid, &item.identity.revision);
        Change::Refresh {
            path,
            identity: item.identity.clone(),
            is_dir: item.is_dir,
            dehydrate,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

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
            changes.contains(&Change::Move {
                from: path(&["a.txt"]),
                to: path(&["b？.txt"]),
            }),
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
        assert_eq!(
            r.poll(),
            [Change::Remove {
                path: path(&["a.txt"])
            }]
        );
        // Into a folder never listed: it leaves what Windows shows.
        let client = r.f.client.clone();
        let big = r.f.drive.lookup("big.bin").unwrap();
        let docs = r.f.drive.lookup("docs").unwrap();
        r.f.rt
            .block_on(DriveApi::move_node(&client, &big, &docs))
            .unwrap();
        assert_eq!(
            r.poll(),
            [Change::Remove {
                path: path(&["big.bin"])
            }]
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
        assert!(
            changes.contains(&Change::Remove {
                path: path(&["a.txt"])
            }),
            "{changes:?}"
        );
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
            refresh_action(Some(&new), false, &new, false, true),
            RefreshAction::Nothing
        );
        assert_eq!(
            refresh_action(Some(&old), false, &new, false, true),
            RefreshAction::Leave
        );
        assert_eq!(
            refresh_action(Some(&old), true, &new, false, true),
            RefreshAction::UpdateAndDehydrate
        );
        assert_eq!(
            refresh_action(Some(&old), true, &new, false, false),
            RefreshAction::Update
        );
        assert_eq!(
            refresh_action(None, false, &new, true, true),
            RefreshAction::Update,
            "a folder holds no bytes"
        );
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
