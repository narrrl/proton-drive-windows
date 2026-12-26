//! Changes made on Drive, applied to a sync root on disk.
//!
//! [`Follow`] polls a [`Remote`] and applies each [`Change`] to the root: a
//! new placeholder (`CfCreatePlaceholders`), a placeholder that stands for a
//! new identity (`CfUpdatePlaceholder`, dehydrating stale bytes), a move or a
//! removal. Windows sends no callback for I/O by the process that connected
//! the root, so none of these comes back as a local change; the watch sees
//! them as placeholders in sync and leaves them.
//!
//! What the user has not committed yet is never overwritten or removed: a
//! file out of sync, or an item that is no placeholder of ours, stays as it
//! is, and its commit decides what Drive keeps. A file another process holds
//! open for writing is left as well, and its next commit is checked against
//! the revision it was made from.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use pdfs_vfs::listings::ListingsHost;
use pdfs_vfs::reads::ReadsHost;
use proton_drive_rs::proton_sdk::ids::NodeUid;
use tracing::{debug, warn};
use windows::Win32::Foundation::{ERROR_SHARING_VIOLATION, HANDLE};
use windows::Win32::Storage::CloudFilters::*;
use windows::core::{HRESULT, PCWSTR};

use crate::identity::Identity;
use crate::pinning::{Pins, Populate, state};
use crate::provider::{Parts, Placeholder};
use crate::remote::{Change, RefreshAction, Remote, refresh_action};
use crate::scan::{self, Behind};
use crate::syncroot::{create_info, fs_metadata, wide};
use crate::watch::{Owned, open, peek, placeholder_state};

/// What the follower waits for.
#[derive(Clone)]
pub struct Gate {
    /// Set once what changed here while the host was not running is known
    /// ([`crate::syncroot::Connection::scanned`]). Before that, a change from
    /// Drive would be shown over it.
    pub ready: Arc<AtomicBool>,
    /// Set while the user paused: Drive's changes wait.
    pub held: Arc<AtomicBool>,
}

impl Gate {
    pub fn open() -> Gate {
        Gate {
            ready: Arc::new(AtomicBool::new(true)),
            held: Arc::default(),
        }
    }
}

/// The changes of a sync root, applied as they come. Stops on drop.
pub struct Follow {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Follow {
    /// Poll `remote` every `every` and apply what it reports to the sync root
    /// at `root`.
    pub fn start<H: ReadsHost + ListingsHost + Send + Sync + 'static>(
        root: &Path,
        remote: Remote<H>,
        every: Duration,
    ) -> Follow {
        Self::start_behind(root, remote, every, Gate::open())
    }

    /// [`Follow::start`], but only while `gate` lets it.
    pub fn start_behind<H: ReadsHost + ListingsHost + Send + Sync + 'static>(
        root: &Path,
        mut remote: Remote<H>,
        every: Duration,
        gate: Gate,
    ) -> Follow {
        let stop = Arc::new(AtomicBool::new(false));
        let pins = Pins::new(root, populate(remote.provider().clone()));
        let root = root.to_path_buf();
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("cfapi-follow".into())
                .spawn(move || {
                    while !gate.ready.load(Ordering::SeqCst) && !stop.load(Ordering::SeqCst) {
                        std::thread::park_timeout(Duration::from_millis(100));
                    }
                    let parts = remote.provider().parts().clone();
                    let db = parts.db.clone();
                    let mut showing = scan::behind(&db) != Behind::Nothing;
                    while !stop.load(Ordering::SeqCst) {
                        if gate.held.load(Ordering::SeqCst) {
                            std::thread::park_timeout(every);
                            continue;
                        }
                        let applied = remote.poll(&mut |change| {
                            if !showing {
                                scan::set_showing(&db, true).map_err(|e| e.to_string())?;
                                showing = true;
                            }
                            apply(&root, &parts, change)?;
                            keep_pinned(&root, &pins, change);
                            Ok(())
                        });
                        // A file held back is behind too, should the host end
                        // before its edit is through.
                        let behind = remote.holds_back() || (applied.is_err() && showing);
                        if behind != showing {
                            match scan::set_showing(&db, behind) {
                                Ok(()) => showing = behind,
                                Err(error) => warn!(%error, "the store took no note"),
                            }
                        }
                        match applied {
                            Ok(0) => {}
                            Ok(applied) => debug!(applied, "applied changes from Drive"),
                            Err(error) => warn!(?error, "following Drive's changes stopped short"),
                        }
                        std::thread::park_timeout(every);
                    }
                })
                .expect("spawn the follow thread")
        };
        Follow {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// What a folder holds, read through `provider`, for a pinned folder
/// Windows has not listed.
pub fn populate<H: ReadsHost + ListingsHost + Send + Sync + 'static>(
    provider: Arc<crate::Provider<H>>,
) -> Populate {
    Arc::new(move |folder: &Identity| {
        provider
            .placeholders(&folder.uid)
            .ok()
            .map(|population| population.items)
    })
}

/// Hydrate what a change made or refreshed under a pinned folder.
fn keep_pinned(root: &Path, pins: &Pins, change: &Change) {
    let path = match change {
        Change::Create { folder, item } => at(root, folder).join(&item.name),
        Change::Refresh { path, .. } | Change::Move { to: path, .. } => at(root, path),
        Change::Remove { .. } => return,
    };
    if let Err(error) = pins.apply(&path) {
        warn!(path = %path.display(), %error, "keeping a pinned item failed");
    }
}

fn at(root: &Path, names: &[String]) -> PathBuf {
    names
        .iter()
        .fold(root.to_path_buf(), |path, name| path.join(name))
}

/// Apply one change to the sync root at `root`.
pub fn apply(root: &Path, parts: &Parts, change: &Change) -> Result<(), String> {
    // The change names a place, and the user may have put something else there
    // since: that is not what Drive moved, changed or deleted.
    let meant = match change {
        Change::Create { .. } => None,
        Change::Refresh { path, identity, .. } => Some((path, &identity.uid)),
        Change::Move { uid, from, .. } => Some((from, uid)),
        Change::Remove { uid, path } => Some((path, uid)),
    };
    if let Some((path, uid)) = meant
        && let Some(on_disk) = identity_of(&at(root, path))
        && parts.is_another(&on_disk.uid, uid)
    {
        debug!(?path, %uid, on_disk = %on_disk.uid, "another item is there now");
        return Ok(());
    }
    match change {
        Change::Create { item, .. } if gone(parts, &item.identity.uid) => Ok(()),
        Change::Create { folder, item } => create(&at(root, folder), item),
        Change::Refresh {
            path,
            identity,
            is_dir,
            dehydrate,
        } => {
            let target = at(root, path);
            if std::fs::symlink_metadata(&target).is_err() {
                // Windows announced a rename and has yet to do it, or the item
                // was deleted here just now.
                if parts.on_its_way(&identity.uid).rename || gone(parts, &identity.uid) {
                    return Ok(());
                }
                // Drive refused the name it has here, and it landed under
                // another.
                if let Some(here) = beside(&target, parts, &identity.uid) {
                    rename(&here, &target)?;
                    return refresh(&target, identity, *is_dir, *dehydrate);
                }
                // Made in the tree but not on disk: the last try stopped
                // between the two.
                let Some((name, folder)) = path.split_last() else {
                    return Ok(());
                };
                return create(
                    &at(root, folder),
                    &Placeholder {
                        name: name.clone(),
                        identity: identity.clone(),
                        is_dir: *is_dir,
                    },
                );
            }
            refresh(&target, identity, *is_dir, *dehydrate)
        }
        Change::Move { from, to, .. } => {
            let (from, to) = (at(root, from), at(root, to));
            if std::fs::symlink_metadata(&from).is_err() {
                return Ok(());
            }
            if clear_the_way(&from, &to)? {
                return Ok(());
            }
            rename(&from, &to)
        }
        Change::Remove { path, .. } => remove(&at(root, path)),
    }
}

/// Whether the item `uid` was deleted here, or has left the tree. Made again
/// from what Drive said of it before, it was a file nothing knows: what was
/// written to it was not taken, and it could not be renamed.
fn gone(parts: &Parts, uid: &NodeUid) -> bool {
    parts.on_its_way(uid).trash || !parts.state().by_uid.contains_key(uid)
}

/// Make sure that moving `from` to `to` replaces nothing Drive does not have.
/// Returns whether the item is at `to` already.
fn clear_the_way(from: &Path, to: &Path) -> Result<bool, String> {
    let same_name = from.to_string_lossy().to_lowercase() == to.to_string_lossy().to_lowercase();
    if same_name || std::fs::symlink_metadata(to).is_err() {
        return Ok(false);
    }
    if let (Some(old), Some(new)) = (identity_of(from), identity_of(to))
        && old.uid == new.uid
    {
        remove(from)?;
        return Ok(true);
    }
    if all_in_sync(to) {
        return Ok(false);
    }
    Err(format!(
        "{} is in the way and is not on Drive yet",
        to.display()
    ))
}

/// Move the item at `from` to `to`, which is free.
fn rename(from: &Path, to: &Path) -> Result<(), String> {
    // A rename takes a placeholder out of sync, even ours: put back what it
    // was, or the watch would take it for a local edit.
    let was_in_sync = matches!(
        open(from).map(|handle| placeholder_state(&handle)),
        Ok(Ok(Some((true, _))))
    );
    std::fs::rename(from, to)
        .map_err(|error| format!("moving {} failed: {error}", from.display()))?;
    if was_in_sync {
        mark_in_sync(to)
            .map_err(|error| format!("marking {} in sync failed: {error}", to.display()))?;
    }
    Ok(())
}

/// The placeholder of `uid` in the folder of `target`, under another name.
fn beside(target: &Path, parts: &Parts, uid: &NodeUid) -> Option<PathBuf> {
    let entries = std::fs::read_dir(target.parent()?).ok()?;
    entries
        .flatten()
        .map(|entry| entry.path())
        .find(|path| identity_of(path).is_some_and(|on_disk| parts.is_same(&on_disk.uid, uid)))
}

/// What the placeholder at `path` stands for.
fn identity_of(path: &Path) -> Option<Identity> {
    let state = peek(path).and_then(|handle| placeholder_state(&handle));
    state.ok().flatten().and_then(|(_, identity)| identity)
}

/// Make the placeholder `item` in `folder`, unless it is there already. A
/// folder not on disk is left: Windows lists it when it is opened.
pub(crate) fn create(folder: &Path, item: &Placeholder) -> Result<(), String> {
    if !folder.is_dir() || std::fs::symlink_metadata(folder.join(&item.name)).is_ok() {
        return Ok(());
    }
    let name = wide(&item.name);
    let identity = item.identity.encode();
    let mut infos = [create_info(item, &name, &identity)];
    // A folder made here is populated on its first listing, as any.
    let base = wide(folder);
    // SAFETY: every pointer in the info is to a live local.
    unsafe { CfCreatePlaceholders(PCWSTR(base.as_ptr()), &mut infos, CF_CREATE_FLAG_NONE, None) }
        .map_err(|error| format!("making {} failed: {error}", item.name))
}

/// Make the placeholder at `path` stand for `identity`.
fn refresh(path: &Path, identity: &Identity, is_dir: bool, dehydrate: bool) -> Result<(), String> {
    let handle = match open(path) {
        Ok(handle) => handle,
        Err(error) if error.code() == HRESULT::from_win32(ERROR_SHARING_VIOLATION.0) => {
            warn!(path = %path.display(), "a file open for writing keeps its placeholder as it is");
            return Ok(());
        }
        Err(error) => return Err(format!("opening {} failed: {error}", path.display())),
    };
    let (in_sync, on_disk) = match placeholder_state(&handle) {
        Ok(Some(state)) => state,
        // Not a placeholder: an item the user made, not settled yet.
        Ok(None) => {
            warn!(path = %path.display(), "an item made here keeps its place over Drive's");
            return Ok(());
        }
        Err(error) => return Err(format!("reading {} failed: {error}", path.display())),
    };
    let action = refresh_action(
        on_disk.as_ref(),
        in_sync,
        held(&handle, path),
        identity,
        is_dir,
        dehydrate,
    );
    debug!(path = %path.display(), ?action, "refreshing a placeholder");
    let flags = match action {
        RefreshAction::Nothing => return Ok(()),
        RefreshAction::Leave => {
            warn!(path = %path.display(), "a local edit keeps the file as it is");
            return Ok(());
        }
        RefreshAction::Update => CF_UPDATE_FLAG_MARK_IN_SYNC,
        RefreshAction::UpdateAndDehydrate => CF_UPDATE_FLAG_MARK_IN_SYNC | CF_UPDATE_FLAG_DEHYDRATE,
    };
    update(handle.0, identity, is_dir, flags)
        .map_err(|error| format!("updating {} failed: {error}", path.display()))
}

/// How many bytes the open file has here, `None` for an online-only one.
fn held(handle: &Owned, path: &Path) -> Option<u64> {
    let len = std::fs::symlink_metadata(path).ok()?.len();
    let online_only = matches!(state(handle), Ok(Some(state)) if state.on_disk == 0);
    (len == 0 || !online_only).then_some(len)
}

fn update(
    handle: HANDLE,
    identity: &Identity,
    is_dir: bool,
    flags: CF_UPDATE_FLAGS,
) -> windows::core::Result<()> {
    let metadata = fs_metadata(identity, is_dir);
    let bytes = identity.encode();
    // SAFETY: the metadata and identity outlive the synchronous call.
    unsafe {
        CfUpdatePlaceholder(
            handle,
            Some(&metadata),
            Some(bytes.as_ptr() as *const std::ffi::c_void),
            bytes.len() as u32,
            None,
            flags,
            None,
            None,
        )
    }
}

fn mark_in_sync(path: &Path) -> windows::core::Result<()> {
    let handle = open(path)?;
    // SAFETY: the handle is open for the call.
    unsafe {
        CfSetInSyncState(
            handle.0,
            CF_IN_SYNC_STATE_IN_SYNC,
            CF_SET_IN_SYNC_FLAG_NONE,
            None,
        )
    }
}

/// Take `path` out of the root, unless it, or something in it, holds what
/// the user has not committed.
fn remove(path: &Path) -> Result<(), String> {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if !all_in_sync(path) {
        warn!(path = %path.display(), "an item gone from Drive keeps local changes; left in place");
        return Ok(());
    }
    let removed = if metadata.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    removed.map_err(|error| format!("removing {} failed: {error}", path.display()))
}

/// Whether `path` and everything below it are placeholders of ours in sync.
fn all_in_sync(path: &Path) -> bool {
    let in_sync = match open(path).map(|handle| placeholder_state(&handle)) {
        Ok(Ok(Some((in_sync, Some(_))))) => in_sync,
        _ => false,
    };
    if !in_sync {
        return false;
    }
    match std::fs::read_dir(path) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .all(|entry| all_in_sync(&entry.path())),
        // A file.
        Err(_) => true,
    }
}
