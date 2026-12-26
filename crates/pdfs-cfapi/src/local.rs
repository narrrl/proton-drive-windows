//! What the user changes in the sync root: deletes, renames, new files and
//! folders, and edits to hydrated files, mapped onto the shared services.
//!
//! Cloud Files reports a delete or a rename of a placeholder before it
//! happens (`NOTIFY_DELETE`, `NOTIFY_RENAME`) and lets the provider refuse
//! it. An edit arrives as a whole file that changed on disk, and a new file is
//! an ordinary file the provider turns into a placeholder. [`Local`] takes
//! each of these by the placeholder's [`Identity`] and a Windows name, finds
//! the node in the tree [`crate::Provider`] fills, and asks
//! `pdfs_vfs::namespace::Namespace` or `pdfs_vfs::files::Files`, the services
//! the FUSE adapter uses. Like [`crate::Provider`], it knows nothing of
//! Windows, so its tests run on every platform.
//!
//! The host behind both services queues and uploads the change. The tests
//! serve them with `pdfs_vfs::standalone::DriveHost`, which queues each change
//! in the store and drains the queue to the fake Drive.
//!
//! A new item's placeholder carries the stand-in uid its create was queued
//! under. Once the create lands, the tree knows the node by the uid Drive gave
//! it, and [`Local`] finds it through the store's row for the stand-in.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pdfs_drive::{node_revision_id, node_size, parse_uid};
use pdfs_vfs::files::{FileError, Files, FilesHost, LocalBase};
use pdfs_vfs::names::Platform;
use pdfs_vfs::namespace::{Namespace, NamespaceError, NamespaceHost, RenameFlags};
use proton_drive_rs::Node;
use proton_drive_rs::proton_sdk::ids::NodeUid;
use tracing::{debug, warn};

use crate::identity::Identity;
use crate::provider::{Parts, kids};
use crate::remote::Change;

/// How long the disk may take to show a rename after Windows announced it.
/// Shorter than a scan waits before it starts over, so a rename that never
/// came is found then.
const RENAMING: Duration = Duration::from_secs(10);

/// How long the place an item was renamed from is remembered, for a rename
/// that was announced and failed.
const FAILED: Duration = Duration::from_secs(3600);

/// Renames Windows announced and may not have done yet. The tree has the new
/// name already, so a scan that meets the old one on disk must not take it for
/// a rename back.
#[derive(Default)]
struct Announced {
    at: HashMap<NodeUid, Instant>,
    /// When the running scan started to compare. What was announced shortly
    /// before that still counts, however long the scan takes.
    since: Option<Instant>,
    /// Where on disk each item was when its rename was announced.
    from: HashMap<NodeUid, (Instant, Vec<String>)>,
    /// The same of an earlier run, until the first scan has looked at them.
    left: Vec<(String, Vec<String>)>,
}

/// The `sync_state` key of the renames announced last, and where the items
/// were: a rename the host was killed in never comes, and Windows does not ask
/// the next one about it.
const ANNOUNCED_KEY: &str = "cfapi_announced";

impl Announced {
    fn forget_old(&mut self) {
        self.from.retain(|_, (at, _)| at.elapsed() < FAILED);
        let since = self.since.unwrap_or_else(Instant::now);
        self.at
            .retain(|_, at| since.saturating_duration_since(*at) < RENAMING);
    }
}

/// What the disk has where the tree has no folder.
#[derive(Clone, Debug)]
pub enum OnDisk {
    /// Nothing, or no folder.
    Nothing,
    /// A folder that is no placeholder: made here a moment ago.
    New,
    /// The placeholder of this folder.
    Known(NodeUid),
}

/// Why a change from the sync root was refused or failed.
#[derive(Debug)]
pub enum LocalError<E> {
    /// No placeholder the tree knows carries this identity: a folder that was
    /// never listed, or an item already gone.
    Unknown,
    /// The namespace service refused or failed the change.
    Namespace(NamespaceError<E>),
    /// The open-file service refused or failed the edit.
    File(FileError<E>),
}

impl<E> From<NamespaceError<E>> for LocalError<E> {
    fn from(error: NamespaceError<E>) -> Self {
        LocalError::Namespace(error)
    }
}

impl<E> From<FileError<E>> for LocalError<E> {
    fn from(error: FileError<E>) -> Self {
        LocalError::File(error)
    }
}

/// How a refused change is reported to the OS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A folder that still has children.
    NotEmpty,
    /// The item may not be changed: read-only, or shared without edit rights.
    /// The namespace service reports that through the host's own error, so
    /// only an edit says it here.
    Denied,
    /// The new name is taken and may not be replaced.
    Exists,
    /// In use by a handle that has to close first.
    Busy,
    /// Anything else, an unknown item included: the change is refused, so the
    /// sync root never shows something Drive does not have.
    Failed,
}

impl<E: std::fmt::Debug> LocalError<E> {
    /// Why, for the user.
    pub fn reason(&self) -> String {
        match self.refusal() {
            Refusal::NotEmpty => "the folder is not empty on Drive".into(),
            Refusal::Denied => "you may not change this item".into(),
            Refusal::Exists => "Drive has an item of that name already".into(),
            Refusal::Busy => "the item is in use".into(),
            Refusal::Failed => match self {
                LocalError::Unknown => "Drive does not know the item or its folder".into(),
                other => format!("{other:?}"),
            },
        }
    }
}

impl<E> LocalError<E> {
    pub fn refusal(&self) -> Refusal {
        match self {
            LocalError::Namespace(NamespaceError::NotEmpty) => Refusal::NotEmpty,
            LocalError::File(FileError::Denied) => Refusal::Denied,
            LocalError::Namespace(NamespaceError::Exists) => Refusal::Exists,
            LocalError::Namespace(NamespaceError::Busy) | LocalError::File(FileError::Busy) => {
                Refusal::Busy
            }
            _ => Refusal::Failed,
        }
    }
}

/// The names of `path` below the sync root at `root`, or `None` for a path
/// outside it. Both are Windows paths, compared without regard to case as
/// NTFS compares them. `root` may be a full path (`C:\...`, or `\\?\C:\...`
/// as `canonicalize` gives it) and `path` relative to the volume
/// (`\Users\...`), as Cloud Files reports a rename target.
pub fn below_root(root: &str, path: &str) -> Option<Vec<String>> {
    fn volume_relative(path: &str) -> String {
        let path = path.replace('/', "\\");
        let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
        let bytes = path.as_bytes();
        let path = if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
            &path[2..]
        } else {
            path
        };
        path.trim_end_matches('\\').to_string()
    }
    let root = volume_relative(root);
    let path = volume_relative(path);
    let root_lower = root.to_lowercase();
    let path_lower = path.to_lowercase();
    let rest = path_lower.strip_prefix(&root_lower)?;
    if !(rest.is_empty() || rest.starts_with('\\')) {
        return None;
    }
    // The same cut in the original spelling: lowercasing kept the length of
    // every character the two share, or the prefix test above failed.
    let rest = path.get(root.len()..)?;
    Some(
        rest.split('\\')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

/// A node as the tree holds it: where it is and what Drive calls it.
struct Found {
    ino: u64,
    parent: u64,
    /// Drive's name, which the services take; not the escaped Windows one.
    name: String,
    is_dir: bool,
}

/// The local side of one sync root.
pub struct Local<H> {
    parts: Parts,
    files: Files<H>,
    namespace: Namespace<H>,
    announced: Mutex<Announced>,
    /// Held from the look at a name to the change of it. The Linux kernel lets
    /// one change at a time into a folder, and the namespace service counts on
    /// that; Windows asks about a rename while the watch takes a new file. With
    /// both let in, the tree had two files of one name, and one of them got a
    /// conflict name on Drive.
    names: Mutex<()>,
}

impl<H, E> Local<H>
where
    H: FilesHost<Error = E> + NamespaceHost<Error = E> + Clone,
    E: std::fmt::Debug,
{
    /// The local side over `parts`, the tree and store a [`crate::Provider`]
    /// fills, with `host` behind both services.
    pub fn new(parts: Parts, host: H) -> Self {
        let left = match parts.db.state_str(ANNOUNCED_KEY) {
            Ok(Some(json)) => serde_json::from_str(&json).unwrap_or_default(),
            Ok(None) => Vec::new(),
            Err(error) => {
                warn!(%error, "the renames an earlier run was asked about cannot be read");
                Vec::new()
            }
        };
        Local {
            files: Files::new(
                parts.tree.clone(),
                parts.db.clone(),
                parts.cache.clone(),
                parts.writes.clone(),
                host.clone(),
            ),
            namespace: Namespace::new(
                parts.tree.clone(),
                parts.db.clone(),
                parts.cache.clone(),
                host,
            ),
            parts,
            announced: Mutex::new(Announced {
                left,
                ..Announced::default()
            }),
            names: Mutex::default(),
        }
    }

    fn find(&self, uid: &NodeUid) -> Result<Found, LocalError<E>> {
        let known = self.parts.state().by_uid.get(uid).copied();
        // Asked apart from the tree: the store is not read under its lock.
        let landed = match known {
            Some(_) => None,
            None => self.parts.landed(uid),
        };
        let st = self.parts.state();
        let ino = match (known, landed) {
            (Some(ino), _) => ino,
            (None, Some(real)) => *st.by_uid.get(&real).ok_or(LocalError::Unknown)?,
            (None, None) => return Err(LocalError::Unknown),
        };
        let entry = st.entries.get(&ino).ok_or(LocalError::Unknown)?;
        Ok(Found {
            ino,
            parent: entry.parent,
            name: entry.node.name.clone(),
            is_dir: entry.node.is_folder(),
        })
    }

    /// The uid the tree knows the item of a placeholder by: the one Drive gave
    /// it, where the placeholder still carries its stand-in.
    pub fn known_as(&self, uid: &NodeUid) -> NodeUid {
        if self.parts.state().by_uid.contains_key(uid) {
            return uid.clone();
        }
        self.parts.landed(uid).unwrap_or_else(|| uid.clone())
    }

    /// Whether the tree has `uid` in `folder`, not on its way to the trash.
    pub fn holds(&self, folder: &NodeUid, uid: &NodeUid) -> bool {
        let st = self.parts.state();
        let (Some(folder), Some(ino)) = (st.by_uid.get(folder), st.by_uid.get(uid)) else {
            return false;
        };
        st.entries
            .get(ino)
            .is_some_and(|e| e.parent == *folder && !e.unlinked)
    }

    /// `change` as it is to be shown now, for one planned from the tree
    /// alone. A file whose edit is on its way to Drive is left as it is, and
    /// one whose revision was made here keeps its bytes.
    pub fn to_show(&self, change: Change) -> Option<Change> {
        match change {
            Change::Refresh {
                path,
                identity,
                is_dir: false,
                dehydrate: true,
            } => {
                if self.parts.on_its_way(&identity.uid).edit {
                    return None;
                }
                let dehydrate = !self
                    .parts
                    .tree_sealed_here(&identity.uid, &identity.revision);
                Some(Change::Refresh {
                    path,
                    identity,
                    is_dir: false,
                    dehydrate,
                })
            }
            change => Some(change),
        }
    }

    /// The tree and store behind the services.
    pub fn parts(&self) -> &Parts {
        &self.parts
    }

    /// The store behind the tree.
    pub fn db(&self) -> &pdfs_store::db::Db {
        &self.parts.db
    }

    /// The identity a placeholder for the tree's node `ino` carries.
    fn identity(&self, ino: u64) -> Result<Identity, LocalError<E>> {
        let st = self.parts.state();
        let node = &st.entries.get(&ino).ok_or(LocalError::Unknown)?.node;
        Ok(identity_of(node))
    }

    /// The folder at `names` below the sync root, each name as it is on
    /// disk. Matched without regard to case, as NTFS matches.
    pub fn folder_at(&self, names: &[String]) -> Result<Identity, LocalError<E>> {
        let st = self.parts.state();
        let mut ino = *st.roots.iter().next().ok_or(LocalError::Unknown)?;
        for name in names {
            let wanted = name.to_lowercase();
            ino = kids(&st, ino)
                .into_iter()
                .find(|kid| {
                    st.entries.get(kid).is_some_and(|e| {
                        !e.unlinked
                            && e.node.is_folder()
                            && Platform::Windows
                                .encode(&e.node.name)
                                .is_ok_and(|local| local.to_lowercase() == wanted)
                    })
                })
                .ok_or(LocalError::Unknown)?;
        }
        let node = &st.entries.get(&ino).ok_or(LocalError::Unknown)?.node;
        Ok(identity_of(node))
    }

    /// [`Local::folder_at`], for a folder Drive may not have been told of yet.
    /// `on_disk` says what the disk has under the names of a folder.
    ///
    /// One made here a moment ago is told to Drive now. One renamed while no
    /// host ran is still under its old name in the tree until the scan comes to
    /// it, and is known by its placeholder.
    pub fn folder_made_at(
        &self,
        names: &[String],
        on_disk: impl Fn(&[String]) -> OnDisk,
    ) -> Result<Identity, LocalError<E>> {
        let mut folder = self.folder_at(&[])?;
        for depth in 1..=names.len() {
            let path = &names[..depth];
            folder = match self.folder_at(path) {
                Err(LocalError::Unknown) => match on_disk(path) {
                    OnDisk::New => match self.create_folder(&folder, &names[depth - 1]) {
                        // The watch came to it at the same time.
                        Err(_) => self.folder_at(path)?,
                        made => made?,
                    },
                    OnDisk::Known(uid) => self.identity(self.find(&uid)?.ino)?,
                    OnDisk::Nothing => return Err(LocalError::Unknown),
                },
                known => known?,
            };
        }
        Ok(folder)
    }

    /// The placeholder `id` is being deleted: trash its node. A folder must
    /// be empty, as Cloud Files deletes a folder's contents first.
    pub fn delete(&self, id: &Identity) -> Result<(), LocalError<E>> {
        let _names = self.names.lock();
        let found = self.find(&id.uid)?;
        debug!(uid = %id.uid, name = found.name, "delete from the sync root");
        if found.is_dir {
            self.namespace.rmdir(found.parent, &found.name)?;
        } else {
            self.namespace.unlink(found.parent, &found.name)?;
        }
        Ok(())
    }

    /// The placeholder `id` is being renamed to `local_name` in the folder
    /// `to`. `local_name` is the name on disk, escaped where Windows refuses
    /// Drive's: it is decoded back to the Drive name. A file already there
    /// under that name is replaced, as `MoveFileEx` with
    /// `MOVEFILE_REPLACE_EXISTING` replaces it.
    pub fn rename(
        &self,
        id: &Identity,
        to: &Identity,
        local_name: &str,
    ) -> Result<(), LocalError<E>> {
        // Before the tree changes: whoever reads the new name there finds this.
        {
            let mut announced = self.announced.lock();
            announced.forget_old();
            announced.at.insert(id.uid.clone(), Instant::now());
        }
        self.rename_into(&id.uid, &to.uid, local_name)
    }

    /// A scan starts to compare the disk with the tree, or is through.
    pub fn scanning(&self, scanning: bool) {
        let mut announced = self.announced.lock();
        announced.since = scanning.then(Instant::now);
        announced.forget_old();
    }

    /// The items whose rename Windows announced shortly before the running scan
    /// started or since, by the uid the tree knows them by.
    pub fn being_renamed(&self) -> HashSet<NodeUid> {
        let uids: Vec<NodeUid> = self.announced.lock().at.keys().cloned().collect();
        uids.iter().map(|uid| self.known_as(uid)).collect()
    }

    /// [`Local::rename`] by uids alone.
    pub fn rename_into(
        &self,
        uid: &NodeUid,
        to: &NodeUid,
        local_name: &str,
    ) -> Result<(), LocalError<E>> {
        let _names = self.names.lock();
        self.rename_locked(uid, to, local_name)
    }

    /// [`Local::rename_into`], for a caller that holds `names`.
    fn rename_locked(
        &self,
        uid: &NodeUid,
        to: &NodeUid,
        local_name: &str,
    ) -> Result<(), LocalError<E>> {
        let found = self.find(uid)?;
        let new_parent = self.find(to)?.ino;
        let new_name = Platform::Windows.decode(local_name);
        debug!(%uid, from = found.name, to = new_name, "rename in the sync root");
        self.namespace.rename(
            found.parent,
            &found.name,
            new_parent,
            &new_name,
            RenameFlags::default(),
        )?;
        Ok(())
    }

    /// The hydrated file of placeholder `id` changed on disk: queue `source`,
    /// its closed content, as the next revision. The revision `id` names is
    /// the base, so a file changed on Drive since it was hydrated becomes a
    /// conflict copy rather than being overwritten.
    pub fn commit(&self, id: &Identity, source: &Path) -> Result<(), LocalError<E>> {
        let found = self.find(&id.uid)?;
        let base = LocalBase {
            mtime: id.mtime,
            size: id.size,
            revision_id: id.revision.clone(),
        };
        self.files.commit_whole_file(found.ino, source, base)?;
        Ok(())
    }

    /// What the folder `parent` holds under `local_name`, a name on disk, if
    /// it is a folder or not as `is_dir` says. Matched without regard to case,
    /// as NTFS matches.
    fn named(&self, parent: u64, local_name: &str, is_dir: bool) -> Option<u64> {
        let wanted = local_name.to_lowercase();
        let st = self.parts.state();
        kids(&st, parent).into_iter().find(|kid| {
            st.entries.get(kid).is_some_and(|e| {
                !e.unlinked
                    && e.node.is_folder() == is_dir
                    && Platform::Windows
                        .encode(&e.node.name)
                        .is_ok_and(|local| local.to_lowercase() == wanted)
            })
        })
    }

    /// A folder `local_name` that is no placeholder appeared in the folder
    /// `parent`: a new one, or one that took the place of a folder Drive has,
    /// which it then stands for. Returns the identity its placeholder carries.
    pub fn create_folder(
        &self,
        parent: &Identity,
        local_name: &str,
    ) -> Result<Identity, LocalError<E>> {
        let _names = self.names.lock();
        let parent = self.find(&parent.uid)?.ino;
        if let Some(known) = self.named(parent, local_name, true) {
            return self.identity(known);
        }
        let made = self
            .namespace
            .mkdir(parent, &Platform::Windows.decode(local_name))?;
        self.identity(made.ino)
    }

    /// A file `local_name` that is no placeholder appeared in the folder
    /// `parent`, with the content of `source`. Returns the identity its
    /// placeholder carries.
    ///
    /// Most programs save a file by writing all of it anew, and Windows drops
    /// the placeholder of a file overwritten like that. So under a name the
    /// folder has already, it is the next revision of that file, not a second
    /// file beside it.
    pub fn create_file(
        &self,
        parent: &Identity,
        local_name: &str,
        source: &Path,
    ) -> Result<Identity, LocalError<E>> {
        self.take_file(parent, local_name, source, |_, _| false)
    }

    /// Note that Windows is about to rename `id`, which is at `from` on disk.
    pub fn announce(&self, id: &Identity, from: Vec<String>) {
        let mut announced = self.announced.lock();
        announced.forget_old();
        announced
            .from
            .insert(id.uid.clone(), (Instant::now(), from));
        self.store_announced(&announced);
    }

    fn store_announced(&self, announced: &Announced) {
        let now = announced.from.iter();
        let mut all: Vec<_> = now
            .map(|(uid, (_, from))| (uid.to_string(), from.clone()))
            .collect();
        all.extend(announced.left.iter().cloned());
        let json = serde_json::to_string(&all).expect("names are JSON");
        if let Err(error) = self.parts.db.set_state_str(ANNOUNCED_KEY, &json) {
            warn!(%error, "the store took no note of a rename");
        }
    }

    /// Take back the renames an earlier run was asked about and that never
    /// reached the disk: it was killed before it could answer. `may_be_at`
    /// says whether the item can be at a path, `is_at` that it is.
    ///
    /// Left in the tree, such a rename was done on Drive. The file it was to
    /// replace, still on disk, landed beside it as a conflict copy.
    pub fn take_back_left(
        &self,
        may_be_at: impl Fn(&[String], &NodeUid) -> bool,
        is_at: impl Fn(&[String], &NodeUid) -> bool,
    ) {
        let left = self.announced.lock().left.clone();
        if left.is_empty() {
            return;
        }
        let Ok(root) = self.folder_at(&[]).and_then(|root| self.find(&root.uid)) else {
            return;
        };
        for (uid, from) in left {
            let Some(uid) = parse_uid(&uid).map(|uid| self.known_as(&uid)) else {
                continue;
            };
            let to = {
                let st = self.parts.state();
                (st.by_uid.get(&uid)).and_then(|ino| crate::remote::local_path(&st, root.ino, *ino))
            };
            let hangs =
                to.is_some_and(|to| to != from && !is_at(&to, &uid) && may_be_at(&from, &uid));
            if hangs && let Some((name, folder)) = from.split_last() {
                debug!(%uid, ?from, "a rename the last run was asked about never came");
                let taken = self
                    .folder_at(folder)
                    .and_then(|folder| self.rename_into(&uid, &folder.uid, name));
                if let Err(error) = taken {
                    warn!(%uid, ?error, "a rename that never came could not be taken back");
                }
            }
        }
        let mut announced = self.announced.lock();
        announced.left.clear();
        self.store_announced(&announced);
    }

    /// Whether Drive's item `uid` is gone, as far as the store knows.
    pub fn is_gone(&self, uid: &NodeUid) -> bool {
        let uid = self.known_as(uid);
        !self.parts.state().by_uid.contains_key(&uid)
            && match self.parts.db.node_by_uid(&uid.to_string()) {
                Ok(node) => node.is_none_or(|node| node.trashed),
                Err(_) => false,
            }
    }

    /// Whether the rename that gave the item `uid` its place in the tree has
    /// not reached the disk: `is_at` says that the item is at a path. One that
    /// never came is taken back. The caller holds `names`.
    fn is_ahead(&self, uid: &NodeUid, is_at: impl Fn(&[String], &NodeUid) -> bool) -> bool {
        let from: Vec<(NodeUid, Vec<String>)> = {
            let announced = self.announced.lock();
            let from = announced.from.iter();
            from.map(|(uid, (_, path))| (uid.clone(), path.clone()))
                .collect()
        };
        let Some((_, path)) = from.into_iter().find(|(id, _)| self.known_as(id) == *uid) else {
            return false;
        };
        if !is_at(&path, uid) {
            return false;
        }
        if !self.being_renamed().contains(uid)
            && let Some((name, folder)) = path.split_last()
            && let Ok(folder) = self.folder_at(folder)
            && let Err(error) = self.rename_locked(uid, &folder.uid, name)
        {
            debug!(%uid, ?error, "a rename that never came could not be taken back");
        }
        true
    }

    /// [`Local::create_file`], for a file seen on disk. `is_at` says whether
    /// the placeholder of an item is at a path.
    ///
    /// Between the moment Windows announces a rename over this file and the
    /// moment it does it, the tree has the other item under the name and the
    /// disk still has this file. Taken for that item's new content, its bytes
    /// replaced the renamed file's on Drive.
    pub fn take_file(
        &self,
        parent: &Identity,
        local_name: &str,
        source: &Path,
        is_at: impl Fn(&[String], &NodeUid) -> bool,
    ) -> Result<Identity, LocalError<E>> {
        let names = self.names.lock();
        let parent = self.find(&parent.uid)?.ino;
        if let Some(known) = self.named(parent, local_name, false) {
            let base = self.identity(known)?;
            if self.is_ahead(&base.uid, is_at) {
                debug!(uid = %base.uid, name = local_name, "a rename over the file is under way");
                return Err(LocalError::Namespace(NamespaceError::Busy));
            }
            drop(names);
            debug!(uid = %base.uid, name = local_name, "a file was replaced on disk");
            self.commit(&base, source)?;
            return self.identity(known);
        }
        let made = self
            .namespace
            .create(parent, &Platform::Windows.decode(local_name))?;
        drop(names);
        // The create opens the new file for writing, as `open(O_CREAT)` does.
        // Closed with nothing written, it commits nothing.
        self.files.release(made.ino, made.fh)?;
        let empty = identity_of(&made.node);
        let taken = self.files.commit_whole_file(
            made.ino,
            source,
            LocalBase {
                mtime: empty.mtime,
                size: empty.size,
                revision_id: empty.revision,
            },
        );
        // A rename over the file, or its delete, came in between. What is on
        // disk after that is looked at again.
        let entry = self
            .parts
            .state()
            .entries
            .get(&made.ino)
            .map(|e| e.unlinked);
        if entry.unwrap_or(true) {
            debug!(name = local_name, "a new file was replaced as it was taken");
            return Err(LocalError::Namespace(NamespaceError::Busy));
        }
        taken?;
        self.identity(made.ino)
    }
}

fn identity_of(node: &Node) -> Identity {
    Identity {
        uid: node.uid.clone(),
        mtime: node.modification_time,
        size: if node.is_folder() { 0 } else { node_size(node) },
        revision: node_revision_id(node),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Placeholder;
    use crate::test_support::Fixture;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    use pdfs_drive::sim::fake_drive::Entry;
    use pdfs_vfs::headless::HostError;
    use pdfs_vfs::standalone::DriveHost;

    struct Root {
        f: Fixture,
        local: Local<DriveHost>,
        host: DriveHost,
    }

    fn root() -> Root {
        let f = Fixture::new();
        let host = f.drive_host();
        let local = Local::new(f.provider.parts().clone(), host.clone());
        Root { f, local, host }
    }

    fn file_with(content: &[u8]) -> Option<Entry> {
        Some(Entry::File(Arc::new(content.to_vec())))
    }

    impl Root {
        /// Drain the queue to the fake Drive, and what Drive holds then.
        fn drained(&self) -> BTreeMap<String, Entry> {
            let _workers = self.host.start_drain(2);
            assert!(
                self.host.wait_drained(Duration::from_secs(20)),
                "the queue drains"
            );
            self.f.drive.tree()
        }

        fn listed(&self, folder: &Identity) -> Vec<Placeholder> {
            let mut items = self.f.provider.placeholders(&folder.uid).unwrap().items;
            items.sort_by(|a, b| a.name.cmp(&b.name));
            items
        }

        fn item(&self, folder: &Identity, name: &str) -> Identity {
            self.listed(folder)
                .into_iter()
                .find(|p| p.name == name)
                .unwrap_or_else(|| panic!("{name} is not listed"))
                .identity
        }

        /// The Drive names the tree holds under `folder`, sorted.
        fn tree_names(&self, folder: &Identity) -> Vec<String> {
            let st = self.f.provider.parts().state();
            let ino = st.by_uid[&folder.uid];
            let mut names: Vec<String> = st
                .children
                .get(&ino)
                .into_iter()
                .flatten()
                .filter_map(|kid| st.entries.get(kid))
                .filter(|e| !e.unlinked)
                .map(|e| e.node.name.clone())
                .collect();
            names.sort();
            names
        }
    }

    #[test]
    fn a_file_replaced_on_disk_is_the_next_revision_of_the_same_file() {
        let r = root();
        let top = r.f.provider.root_identity();
        let before = r.item(&top, "a.txt");
        let saved = r.f.dir.0.join("saved");
        std::fs::write(&saved, b"omega").unwrap();
        // NTFS matches names without regard to case.
        let id = r.local.create_file(&top, "A.TXT", &saved).unwrap();
        assert_eq!((id.uid, id.size), (before.uid, 5));
        let tree = r.drained();
        assert_eq!(tree.get("a.txt").cloned(), file_with(b"omega"));
        let names: Vec<&String> = tree.keys().collect();
        assert_eq!(
            names,
            ["a.txt", "big.bin", "docs", "docs/b.txt", "what?.txt"]
        );
    }

    #[test]
    fn a_folder_put_back_on_disk_stands_for_the_one_on_drive() {
        let r = root();
        let top = r.f.provider.root_identity();
        let docs = r.item(&top, "docs");
        assert_eq!(r.local.create_folder(&top, "docs").unwrap().uid, docs.uid);
        assert_eq!(
            r.tree_names(&top),
            ["a.txt", "big.bin", "docs", "what?.txt"]
        );
    }

    /// A trash waits in the queue until the drain sends it, so a listing
    /// before then would bring the item back from the fake Drive: every
    /// identity is taken before the first change.
    #[test]
    fn a_listed_file_and_an_emptied_folder_are_deleted() {
        let r = root();
        let top = r.f.provider.root_identity();
        let a = r.item(&top, "a.txt");
        let docs = r.item(&top, "docs");
        let b = r.item(&docs, "b.txt");
        r.local.delete(&a).unwrap();
        assert!(!r.tree_names(&top).contains(&"a.txt".to_string()));
        assert!(matches!(
            r.local.delete(&docs),
            Err(LocalError::Namespace(NamespaceError::NotEmpty))
        ));
        r.local.delete(&b).unwrap();
        r.local.delete(&docs).unwrap();
        assert_eq!(r.tree_names(&top), ["big.bin", "what?.txt"]);
        let drive = r.drained();
        assert_eq!(drive.keys().collect::<Vec<_>>(), ["big.bin", "what?.txt"]);
    }

    /// Windows announces renames and deletes on its own threads, while the
    /// watch queues new files, Drive's changes are polled and the queue
    /// drains. None of them may wait for another for good.
    #[test]
    fn changes_from_every_side_at_once_do_not_block_each_other() {
        const NAMES: [&str; 4] = ["a.txt", "b.txt", "c.bin", "d"];
        let r = root();
        let top = r.f.provider.root_identity();
        r.listed(&top);
        let until = Instant::now() + Duration::from_secs(4);
        let steps = std::sync::atomic::AtomicU64::new(0);
        let (done, ended) = std::sync::mpsc::channel::<()>();
        let _workers = r.host.start_drain(3);
        std::thread::scope(|scope| {
            for seed in 0..4_u64 {
                let (r, top, steps, done) = (&r, &top, &steps, done.clone());
                scope.spawn(move || {
                    let mut rng = pdfs_drive::sim::rng::Rng::new(seed);
                    let source = r.f.dir.0.join(format!("source-{seed}"));
                    let mut made: Vec<Identity> = Vec::new();
                    while Instant::now() < until {
                        let name = *rng.pick(&NAMES).unwrap();
                        let known = rng.pick(&made).cloned();
                        match (rng.below(10), known) {
                            (0..4, Some(id)) => drop(r.local.rename(&id, top, name)),
                            (4..5, Some(id)) => drop(r.local.delete(&id)),
                            (5..7, Some(id)) => drop(r.local.commit(&id, &source)),
                            _ => {
                                let len = rng.between(1, 50) as usize;
                                std::fs::write(&source, vec![b'x'; len]).unwrap();
                                made.extend(r.local.create_file(top, name, &source));
                            }
                        }
                        steps.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    drop(done);
                });
            }
            drop(done);
            let limit = Duration::from_secs(30);
            if ended.recv_timeout(limit) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                eprintln!("blocked for good after {steps:?} steps");
                std::process::abort();
            }
        });
        let drained = r.host.wait_drained(Duration::from_secs(30));
        let left = r.f.provider.parts().db.pending_ops().unwrap();
        assert!(drained, "after {steps:?} steps the queue holds {left:#?}");
    }

    /// However long a scan takes, it still knows of a rename announced just
    /// before it started; without a scan, an old one is forgotten.
    #[test]
    fn an_announced_rename_counts_for_the_whole_scan() {
        let r = root();
        let a = r.item(&r.f.provider.root_identity(), "a.txt");
        let ago = |seconds| Instant::now().checked_sub(Duration::from_secs(seconds));
        let (Some(announced), Some(started)) = (ago(60), ago(55)) else {
            return; // The computer started less than a minute ago.
        };
        *r.local.announced.lock() = Announced {
            at: HashMap::from([(a.uid.clone(), announced)]),
            since: Some(started),
            ..Announced::default()
        };
        assert_eq!(r.local.being_renamed(), HashSet::from([a.uid]));
        r.local.scanning(false);
        assert!(r.local.being_renamed().is_empty());
    }

    /// The host was killed as Windows asked it about a rename. That one never
    /// comes, and the next host has to put the tree right.
    #[test]
    fn a_rename_the_last_run_did_not_answer_is_taken_back() {
        let r = root();
        let top = r.f.provider.root_identity();
        let (hangs, done) = (r.item(&top, "a.txt"), r.item(&top, "big.bin"));
        for (id, from, to) in [
            (&hangs, "a.txt", "new.txt"),
            (&done, "big.bin", "moved.bin"),
        ] {
            r.local.announce(id, vec![from.to_string()]);
            r.local.rename(id, &top, to).unwrap();
        }
        let next = Local::new(r.f.provider.parts().clone(), r.host.clone());
        let disk = [("a.txt", &hangs.uid), ("moved.bin", &done.uid)];
        let is_at = |at: &[String], uid: &NodeUid| {
            disk.iter()
                .any(|(name, there)| at == [name.to_string()] && *there == uid)
        };
        next.take_back_left(is_at, is_at);
        let name = |id: &Identity| next.find(&id.uid).unwrap().name;
        assert_eq!(name(&hangs), "a.txt");
        assert_eq!(name(&done), "moved.bin");
        let after = Local::new(r.f.provider.parts().clone(), r.host.clone());
        assert!(after.announced.lock().left.is_empty(), "looked at once");
    }

    /// Windows asks about a rename over a file while the watch takes that file
    /// as a new one. Whoever is first, one file has the name afterwards.
    #[test]
    fn a_rename_and_a_new_file_of_one_name_leave_one_file() {
        let r = root();
        let top = r.f.provider.root_identity();
        r.listed(&top);
        let source = r.f.dir.0.join("source");
        std::fs::write(&source, b"new here").unwrap();
        for round in 0..300 {
            let name = format!("{round}.txt");
            let moved = r
                .local
                .create_file(&top, &format!("{round}.old"), &source)
                .unwrap();
            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    r.local.rename(&moved, &top, &name).unwrap();
                });
                start.wait();
                // Busy, if the rename replaced it at once.
                let _ = r.local.create_file(&top, &name, &source);
            });
            let mut names = r.tree_names(&top);
            names.retain(|n| n.starts_with(&format!("{round}.")));
            assert_eq!(names, [name], "round {round}");
        }
    }

    /// Windows asks before it renames a file over another, and the watch can
    /// come to the old one in between.
    #[test]
    fn a_file_about_to_be_replaced_is_not_the_new_ones_content() {
        let r = root();
        let top = r.f.provider.root_identity();
        let a = r.item(&top, "a.txt");
        let old = r.f.dir.0.join("old");
        std::fs::write(&old, b"what is replaced").unwrap();
        r.local.announce(&a, vec!["a.txt".into()]);
        r.local.rename(&a, &top, "big.bin").unwrap();
        let before = |at: &[String], uid: &NodeUid| at == ["a.txt"] && *uid == a.uid;
        let taken = r.local.take_file(&top, "big.bin", &old, before);
        assert!(matches!(
            taken,
            Err(LocalError::Namespace(NamespaceError::Busy))
        ));
        assert_eq!(
            r.drained()["big.bin"],
            Entry::File(Arc::new(b"alpha".to_vec()))
        );

        // A rename that never came: the file under the name is another one.
        r.local.announced.lock().at.clear();
        assert!(r.local.take_file(&top, "big.bin", &old, before).is_err());
        assert!(r.tree_names(&top).contains(&"a.txt".to_string()));
        r.local.take_file(&top, "big.bin", &old, before).unwrap();
        let drive = r.drained();
        assert_eq!(drive["a.txt"], Entry::File(Arc::new(b"alpha".to_vec())));
        assert_eq!(
            drive["big.bin"],
            Entry::File(Arc::new(b"what is replaced".to_vec()))
        );
    }

    #[test]
    fn a_rename_takes_the_drive_name_behind_a_windows_escape() {
        let r = root();
        let top = r.f.provider.root_identity();
        let docs = r.item(&top, "docs");
        r.listed(&docs);
        // The escaped name a placeholder shows renames to the name Drive
        // allows, and the node keeps its uid.
        let a = r.item(&top, "a.txt");
        r.local.rename(&a, &docs, "really？.txt").unwrap();
        assert_eq!(r.tree_names(&docs), ["b.txt", "really?.txt"]);
        {
            let st = r.f.provider.parts().state();
            assert_eq!(st.entries[&st.by_uid[&a.uid]].node.name, "really?.txt");
        }
        assert_eq!(
            r.drained().get("docs/really?.txt").cloned(),
            file_with(b"alpha")
        );
    }

    /// Someone makes a folder and moves a file into it at once, before the
    /// watch has told Drive of the folder.
    #[test]
    fn a_file_moves_into_a_folder_made_a_moment_ago() {
        let r = root();
        let top = r.f.provider.root_identity();
        let a = r.item(&top, "a.txt");
        let names = ["new".to_string(), "inner".to_string()];
        assert!(matches!(
            r.local.folder_made_at(&names, |_| OnDisk::Nothing),
            Err(LocalError::Unknown)
        ));
        let inner = r.local.folder_made_at(&names, |_| OnDisk::New).unwrap();
        r.local.rename(&a, &inner, "a.txt").unwrap();
        // The watch comes to the folders later, and makes no second ones.
        let new = r.local.create_folder(&top, "new").unwrap();
        assert_eq!(r.local.create_folder(&new, "inner").unwrap().uid, inner.uid);
        assert_eq!(
            r.drained().get("new/inner/a.txt").cloned(),
            file_with(b"alpha")
        );
    }

    /// Renamed while no host ran, a folder is under its old name in the tree
    /// until the scan comes to it. Its placeholder says which one it is.
    #[test]
    fn a_folder_renamed_without_a_host_is_known_by_its_placeholder() {
        let r = root();
        let docs = r.item(&r.f.provider.root_identity(), "docs");
        let names = ["papers".to_string()];
        let found = r
            .local
            .folder_made_at(&names, |_| OnDisk::Known(docs.uid.clone()))
            .unwrap();
        assert_eq!(found.uid, docs.uid);
        assert!(
            !r.tree_names(&r.f.provider.root_identity())
                .contains(&"papers".to_string())
        );
    }

    #[test]
    fn a_rename_over_an_existing_file_replaces_it() {
        let r = root();
        let top = r.f.provider.root_identity();
        let a = r.item(&top, "a.txt");
        r.local.rename(&a, &top, "big.bin").unwrap();
        assert_eq!(r.tree_names(&top), ["big.bin", "docs", "what?.txt"]);
        let st = r.f.provider.parts().state();
        let shown = st.by_uid.get(&a.uid).copied();
        assert_eq!(
            shown
                .map(|ino| st.entries[&ino].node.name.clone())
                .as_deref(),
            Some("big.bin")
        );
    }

    #[test]
    fn an_edited_file_commits_its_content_on_the_revision_it_was_hydrated_from() {
        let r = root();
        let top = r.f.provider.root_identity();
        let a = r.item(&top, "a.txt");
        assert!(
            a.revision.is_some(),
            "a listed file carries its revision id"
        );
        let edited = r.f.dir.0.join("edited");
        std::fs::write(&edited, b"alpha, edited").unwrap();
        r.local.commit(&a, &edited).unwrap();
        {
            let st = r.f.provider.parts().state();
            assert_eq!(node_size(&st.entries[&st.by_uid[&a.uid]].node), 13);
        }
        assert_eq!(
            r.drained().get("a.txt").cloned(),
            file_with(b"alpha, edited")
        );
    }

    #[test]
    fn new_files_and_folders_get_placeholder_identities() {
        let r = root();
        let top = r.f.provider.root_identity();
        // Windows lists a folder before anything can be made in it.
        r.listed(&top);
        let made = r.local.create_folder(&top, "new？").unwrap();
        assert_eq!(made.size, 0);
        let source = r.f.dir.0.join("source");
        std::fs::write(&source, b"fresh").unwrap();
        let file = r.local.create_file(&made, "n.txt", &source).unwrap();
        assert_eq!(file.size, 5);
        assert!(r.tree_names(&top).contains(&"new?".to_string()));
        assert_eq!(r.tree_names(&made), ["n.txt"]);
        assert_eq!(r.drained().get("new?/n.txt").cloned(), file_with(b"fresh"));
        // The placeholder's stand-in identity still finds the node once its
        // create has landed, as the next callback would.
        r.local
            .rename(&file, &made, "m.txt")
            .expect("the landed file is found by its stand-in");
        assert_eq!(r.drained().get("new?/m.txt").cloned(), file_with(b"fresh"));
        r.local.delete(&file).unwrap();
        assert!(!r.drained().contains_key("new?/m.txt"));
    }

    /// A new file deleted before its create was sent never reaches Drive.
    #[test]
    fn a_new_file_deleted_while_queued_never_lands() {
        let r = root();
        let top = r.f.provider.root_identity();
        r.listed(&top);
        let source = r.f.dir.0.join("source");
        std::fs::write(&source, b"brief").unwrap();
        let file = r.local.create_file(&top, "brief.txt", &source).unwrap();
        r.local.delete(&file).unwrap();
        assert!(!r.drained().contains_key("brief.txt"));
    }

    #[test]
    fn an_identity_the_tree_never_listed_is_unknown() {
        let r = root();
        let top = r.f.provider.root_identity();
        let docs = r.item(&top, "docs");
        // `docs` was never listed, so the tree has nothing under it.
        let stranger = Identity {
            uid: NodeUid::new(
                proton_drive_rs::proton_sdk::ids::VolumeId::from("vol"),
                proton_drive_rs::proton_sdk::ids::LinkId::from("nope"),
            ),
            ..docs
        };
        assert!(matches!(
            r.local.delete(&stranger),
            Err(LocalError::<HostError>::Unknown)
        ));
    }

    #[test]
    fn a_path_below_the_root_gives_its_names() {
        let root = r"\\?\C:\Users\Runner\Proton Drive";
        assert_eq!(
            below_root(root, r"\Users\runner\proton drive\Docs\new？.txt"),
            Some(vec!["Docs".to_string(), "new？.txt".to_string()])
        );
        assert_eq!(
            below_root(
                r"C:\Users\Runner\Proton Drive\",
                r"C:\Users\Runner\Proton Drive"
            ),
            Some(vec![])
        );
        assert_eq!(below_root(root, r"\Users\Runner\Proton Drive2\x"), None);
        assert_eq!(below_root(root, r"\Users\Runner\Desktop\x"), None);
    }

    #[test]
    fn a_folder_is_found_by_its_windows_name_in_any_case() {
        let r = root();
        let top = r.f.provider.root_identity();
        r.listed(&top);
        let docs = r.item(&top, "docs");
        assert_eq!(r.local.folder_at(&[]).unwrap().uid, top.uid);
        assert_eq!(r.local.folder_at(&["DOCS".into()]).unwrap().uid, docs.uid);
        assert!(matches!(
            r.local.folder_at(&["a.txt".into()]),
            Err(LocalError::Unknown)
        ));
        assert!(matches!(
            r.local.folder_at(&["nope".into()]),
            Err(LocalError::Unknown)
        ));
    }

    #[test]
    fn refusals_say_why() {
        let r = root();
        let top = r.f.provider.root_identity();
        let docs = r.item(&top, "docs");
        r.listed(&docs);
        assert_eq!(
            r.local.delete(&docs).unwrap_err().refusal(),
            Refusal::NotEmpty
        );
        let gone = Identity {
            uid: NodeUid::new(
                proton_drive_rs::proton_sdk::ids::VolumeId::from("vol"),
                proton_drive_rs::proton_sdk::ids::LinkId::from("gone"),
            ),
            ..docs
        };
        assert_eq!(
            r.local.delete(&gone).unwrap_err().refusal(),
            Refusal::Failed
        );
    }
}
