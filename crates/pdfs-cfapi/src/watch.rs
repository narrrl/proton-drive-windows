//! Changes Cloud Files does not report: an edit of a hydrated file, and a
//! new file or folder made in the sync root.
//!
//! Windows calls a provider back for what it needs (a listing, missing
//! bytes) and for a delete or rename it may refuse, but not for a write. Like
//! OneDrive, the provider watches the root with `ReadDirectoryChangesW`. A
//! write clears a placeholder's in-sync state (one that only appends does not,
//! but changes the length: [`placeholder_state`]), and a new item is no
//! placeholder at all, so each changed path is settled by what it is now:
//!
//! * a placeholder still in sync: nothing to do, which also covers the
//!   events the provider's own placeholder updates cause;
//! * a file placeholder out of sync whose bytes changed: its content is
//!   committed as the next revision ([`Local::commit`]) and the placeholder is
//!   marked in sync with its new size;
//! * a placeholder out of sync whose bytes did not change: a rename does that
//!   too, and Drive has the new name already. It is marked in sync again;
//!   committing it would download an online-only file whole, only to upload it
//!   again;
//! * not a placeholder: a new folder or file ([`Local::create_folder`],
//!   [`Local::create_file`]) that becomes a placeholder carrying its
//!   identity. A folder's own contents are settled with it, since a folder
//!   moved in arrives as one event.
//!
//! What changed while the root was not connected, or while records were lost,
//! is found by comparing the root with the tree ([`crate::scan`]).
//!
//! A path is settled once it has been quiet for [`QUIET`]. A file still open
//! by its writer (a sharing violation) is tried again later, so a copy into
//! the root is committed whole, not half-written.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use proton_drive_rs::proton_sdk::ids::NodeUid;
use tracing::{debug, info, warn};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_NOT_A_CLOUD_FILE, ERROR_SHARING_VIOLATION, GENERIC_READ, GENERIC_WRITE,
    HANDLE,
};
use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED,
    FILE_ACTION_RENAMED_NEW_NAME, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING,
    ReadDirectoryChangesW,
};
use windows::Win32::System::IO::CancelIoEx;
use windows::core::{HRESULT, PCWSTR};

use crate::identity::{Identity, MAX_LEN};
use crate::local::{Local, LocalError, OnDisk, Refusal, below_root};
use crate::pinning::{Pins, state};
use crate::provider::Shown;
use crate::remote::Change;
use crate::scan::{self, Behind, Look, Seen, State, Step};
use crate::syncroot::{ChangeHost, wide};

/// How long a path has to stay quiet before it is settled.
pub const QUIET: Duration = Duration::from_millis(500);

/// How long a file still open by its writer waits before the next try.
const RETRY: Duration = Duration::from_secs(2);

/// How long a change Drive did not take waits before the next try, at first
/// and at most.
const REFUSED: Duration = Duration::from_secs(15);
const REFUSED_MOST: Duration = Duration::from_secs(15 * 60);

/// How often a scan starts over because what it did changed what is there.
const SCAN_ROUNDS: usize = 64;

/// How a path was settled.
enum Settled {
    Done,
    /// Still open by its writer, or busy in the services: try again soon.
    Retry,
    /// Not taken, for this reason: try again later, and tell the user.
    Refused(String),
}

/// A handle closed on drop.
pub(crate) struct Owned(pub(crate) HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateFileW` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Open `path` for reading its placeholder state and updating it, with only
/// readers allowed alongside: a writer still holding it fails this with a
/// sharing violation.
pub(crate) fn open(path: &Path) -> windows::core::Result<Owned> {
    let wide_path = wide(path);
    // SAFETY: a NUL-terminated wide path; the handle is owned by `Owned`.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }?;
    Ok(Owned(handle))
}

/// Open `path` only to look at it: no other program is kept from it, and none
/// that has it open keeps us out.
pub(crate) fn peek(path: &Path) -> windows::core::Result<Owned> {
    let wide_path = wide(path);
    // SAFETY: a NUL-terminated wide path; the handle is owned by `Owned`.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }?;
    Ok(Owned(handle))
}

/// What folder is at `path`.
pub(crate) fn folder_on_disk(path: &Path) -> OnDisk {
    if !path.is_dir() {
        return OnDisk::Nothing;
    }
    match peek(path).and_then(|handle| placeholder_state(&handle)) {
        Ok(None) => OnDisk::New,
        Ok(Some((_, Some(id)))) => OnDisk::Known(id.uid),
        _ => OnDisk::Nothing,
    }
}

/// The placeholder state of the open item: `None` for an item that is no
/// placeholder. The identity is `None` for one this provider did not write.
///
/// Windows leaves the in-sync state of a file alone when a program that may
/// only append adds to it, as one that keeps a log does. The identity says how
/// long the file was when it was last in sync, so with another length it is
/// not.
pub(crate) fn placeholder_state(
    handle: &Owned,
) -> windows::core::Result<Option<(bool, Option<Identity>)>> {
    let mut buffer = vec![0u64; (size_of::<CF_PLACEHOLDER_BASIC_INFO>() + MAX_LEN) / 8 + 1];
    // SAFETY: the buffer is large enough for the info and the longest
    // identity, and aligned for the struct.
    let read = unsafe {
        CfGetPlaceholderInfo(
            handle.0,
            CF_PLACEHOLDER_INFO_BASIC,
            buffer.as_mut_ptr() as *mut c_void,
            (buffer.len() * 8) as u32,
            None,
        )
    };
    match read {
        Ok(()) => {}
        Err(error) if error.code() == HRESULT::from_win32(ERROR_NOT_A_CLOUD_FILE.0) => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    }
    // SAFETY: Windows filled the struct at the start of the buffer.
    let info = unsafe { &*(buffer.as_ptr() as *const CF_PLACEHOLDER_BASIC_INFO) };
    let in_sync = info.InSyncState == CF_IN_SYNC_STATE_IN_SYNC;
    let length = (info.FileIdentityLength as usize).min(MAX_LEN);
    // SAFETY: the identity follows the struct inside the buffer.
    let bytes = unsafe { std::slice::from_raw_parts(info.FileIdentity.as_ptr(), length) };
    let identity = Identity::decode(bytes);
    let in_sync = in_sync
        && identity
            .as_ref()
            .is_none_or(|id| file_len(handle).is_none_or(|len| len == id.size));
    Ok(Some((in_sync, identity)))
}

/// How long the open file is, `None` for a folder or when Windows cannot say.
fn file_len(handle: &Owned) -> Option<u64> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and the struct outlives the call.
    unsafe { GetFileInformationByHandle(handle.0, &mut info) }.ok()?;
    let len = u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow);
    (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0).then_some(len)
}

/// Whether the open file still holds the bytes of the revision it stands for,
/// `size` long. Windows counts what is written into a placeholder since it was
/// last in sync, for one that is not hydrated as well. When it cannot say, the
/// file counts as changed.
fn untouched(handle: &Owned, len: u64, size: u64) -> bool {
    match state(handle) {
        Ok(Some(state)) => state.modified == 0 && len == size,
        _ => false,
    }
}

/// The changes here that Drive did not take, by path. They are tried again.
#[derive(Clone, Default)]
pub struct Problems(Arc<Mutex<BTreeMap<PathBuf, String>>>);

impl Problems {
    /// Each item not on Drive as it is here, and why.
    pub fn list(&self) -> Vec<(PathBuf, String)> {
        let problems = self.0.lock();
        problems
            .iter()
            .map(|(path, why)| (path.clone(), why.clone()))
            .collect()
    }

    fn set(&self, path: &Path, why: Option<String>) {
        let mut problems = self.0.lock();
        match why {
            Some(why) => problems.insert(path.to_path_buf(), why),
            None => problems.remove(path),
        };
    }
}

/// What the settler reads of the tree to compare the disk with it.
pub(crate) struct Tree {
    pub root: NodeUid,
    pub shown: Box<dyn Fn() -> Vec<Shown> + Send>,
    /// List a folder from Drive. Returns whether that worked.
    pub list: Box<dyn Fn(&NodeUid) -> bool + Send>,
}

/// Settles what changes in one sync root.
struct Settler<L> {
    local: Arc<Local<L>>,
    pins: Pins,
    /// The canonical path of the root.
    root: String,
    problems: Problems,
    stop: Arc<AtomicBool>,
}

impl<L: ChangeHost> Settler<L> {
    /// Settle one changed path. What of it could not be settled goes to
    /// `left`.
    fn settle(&self, path: &Path, left: &mut Vec<(PathBuf, Settled)>) {
        match self.settle_one(path, left) {
            Settled::Done => self.problems.set(path, None),
            Settled::Retry => left.push((path.to_path_buf(), Settled::Retry)),
            Settled::Refused(why) => {
                self.problems.set(path, Some(why.clone()));
                left.push((path.to_path_buf(), Settled::Refused(why)));
            }
        }
    }

    fn settle_one(&self, path: &Path, left: &mut Vec<(PathBuf, Settled)>) -> Settled {
        let local = &self.local;
        let Some(mut names) = below_root(&self.root, &path.to_string_lossy()) else {
            debug!(path = %path.display(), "a change outside the sync root");
            return Settled::Done;
        };
        let Some(name) = names.pop() else {
            // The root itself.
            return Settled::Done;
        };
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            // Gone again: a temporary file, or renamed on.
            debug!(path = %path.display(), "a changed item is gone");
            return Settled::Done;
        };
        let handle = match open(path) {
            Ok(handle) => handle,
            Err(error) if error.code() == HRESULT::from_win32(ERROR_SHARING_VIOLATION.0) => {
                debug!(path = %path.display(), "a changed item is still open");
                return Settled::Retry;
            }
            Err(error) => {
                warn!(path = %path.display(), %error, "cannot open a changed item in the sync root");
                return Settled::Refused(format!("it cannot be opened: {error}"));
            }
        };
        let found = match placeholder_state(&handle) {
            Ok(found) => found,
            Err(error) => {
                warn!(path = %path.display(), %error, "cannot read a placeholder's state");
                return Settled::Refused(format!("its state cannot be read: {error}"));
            }
        };
        match found {
            Some((true, _)) => {
                // A placeholder in sync changes for its pin state, or for an
                // update of ours.
                drop(handle);
                if let Err(error) = self.pins.apply(path) {
                    warn!(path = %path.display(), %error, "applying a pin state failed");
                }
                Settled::Done
            }
            Some((false, Some(_))) if metadata.is_dir() => {
                debug!(path = %path.display(), "a renamed folder is in sync again");
                set_in_sync(&handle, path);
                Settled::Done
            }
            Some((false, Some(id))) if untouched(&handle, metadata.len(), id.size) => {
                debug!(path = %path.display(), uid = %id.uid, "a file with the same bytes is in sync again");
                set_in_sync(&handle, path);
                Settled::Done
            }
            Some((false, None)) => {
                warn!(path = %path.display(), "a placeholder without an identity of ours changed");
                Settled::Done
            }
            Some((false, Some(id))) => {
                debug!(path = %path.display(), uid = %id.uid, "a hydrated file changed");
                match local.commit(&id, path) {
                    // Deleted on Drive, or replaced by a rename the tree got
                    // wrong: what is in it is a new file's.
                    Err(LocalError::Unknown) if local.is_gone(&id.uid) => {
                        let parent = match local.folder_at(&names) {
                            Ok(parent) => parent,
                            Err(error) => return refused(error, path),
                        };
                        debug!(path = %path.display(), "Drive does not have the file any more; it is a new one");
                        let made =
                            local.take_file(&parent, &name, path, |at, uid| self.is_at(at, uid));
                        match made {
                            Ok(id) => {
                                mark_in_sync(&handle, &id, path);
                                Settled::Done
                            }
                            Err(error) => refused(error, path),
                        }
                    }
                    Ok(()) => {
                        let id = Identity {
                            size: metadata.len(),
                            ..id
                        };
                        mark_in_sync(&handle, &id, path);
                        Settled::Done
                    }
                    Err(error) => refused(error, path),
                }
            }
            None => {
                let parent = match local.folder_at(&names) {
                    Ok(parent) => parent,
                    Err(error) => return refused(error, path),
                };
                debug!(path = %path.display(), "a new item in the sync root");
                let made = if metadata.is_dir() {
                    local.create_folder(&parent, &name)
                } else {
                    local.take_file(&parent, &name, path, |at, uid| self.is_at(at, uid))
                };
                match made {
                    Ok(id) => {
                        convert(&handle, &id, path);
                        drop(handle);
                        if metadata.is_dir() {
                            self.settle_contents(path, &id, left);
                        }
                        Settled::Done
                    }
                    Err(error) => refused(error, path),
                }
            }
        }
    }

    /// Settle what the new folder at `path`, `folder` on Drive, already holds,
    /// folders before their contents.
    fn settle_contents(&self, path: &Path, folder: &Identity, left: &mut Vec<(PathBuf, Settled)>) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // A placeholder in a folder Drive did not have was moved there
            // while nobody took note.
            if let State::Held { id, .. } = self.state_at(&path)
                && !self.local.holds(&folder.uid, &id.uid)
            {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Err(error) = self.local.rename_into(&id.uid, &folder.uid, &name) {
                    let why = refused(error, &path);
                    if let Settled::Refused(why) = &why {
                        self.problems.set(&path, Some(why.clone()));
                    }
                    left.push((path, why));
                    continue;
                }
            }
            self.settle(&path, left);
        }
    }

    /// What the item at `path` is, without a claim on it and without its
    /// bytes. One that cannot be read counts as not ours.
    fn state_at(&self, path: &Path) -> State {
        match peek(path).and_then(|handle| placeholder_state(&handle)) {
            Ok(None) => State::New,
            Ok(Some((in_sync, Some(id)))) => State::Held {
                id: Identity {
                    uid: self.local.known_as(&id.uid),
                    ..id
                },
                in_sync,
            },
            Ok(Some((_, None))) => State::Foreign,
            Err(error) => {
                debug!(path = %path.display(), %error, "an item cannot be looked at");
                State::Foreign
            }
        }
    }

    /// Whether the placeholder of `uid` is at `names`.
    fn is_at(&self, names: &[String], uid: &NodeUid) -> bool {
        matches!(self.state_at(&self.at(names)), State::Held { id, .. } if id.uid == *uid)
    }

    fn at(&self, names: &[String]) -> PathBuf {
        let root = PathBuf::from(&self.root);
        names.iter().fold(root, |path, name| path.join(name))
    }

    /// Read what the folders in `shown` hold on disk. Also returns the folders
    /// that hold something though the tree never listed them.
    fn look(&self, root: &NodeUid, shown: &[Shown]) -> (Look, Vec<NodeUid>) {
        let listed: HashSet<&NodeUid> = shown.iter().map(|folder| &folder.uid).collect();
        let mut look = Look::default();
        let mut unlisted = Vec::new();
        let mut folders = VecDeque::from([(root.clone(), Vec::<String>::new())]);
        while let Some((folder, path)) = folders.pop_front() {
            let Ok(entries) = std::fs::read_dir(self.at(&path)) else {
                continue;
            };
            let known = listed.contains(&folder);
            let mut whole = known;
            for entry in entries {
                if self.stop.load(Ordering::SeqCst) {
                    return (Look::default(), Vec::new());
                }
                let Ok(entry) = entry else {
                    whole = false;
                    continue;
                };
                if !known {
                    unlisted.push(folder.clone());
                    break;
                }
                let Ok(name) = entry.file_name().into_string() else {
                    whole = false;
                    continue;
                };
                let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
                let state = self.state_at(&entry.path());
                let mut below = path.clone();
                below.push(name);
                match &state {
                    State::Held { id, .. } if is_dir => {
                        folders.push_back((id.uid.clone(), below.clone()));
                    }
                    State::New if is_dir => {
                        self.look_into(&entry.path(), &mut look.in_new_folders);
                    }
                    _ => {}
                }
                look.seen.push(Seen {
                    path: below,
                    folder: folder.clone(),
                    is_dir,
                    state,
                });
            }
            if whole {
                look.read.insert(folder, path);
            }
        }
        (look, unlisted)
    }

    /// The placeholders in the new folder at `path`.
    fn look_into(&self, path: &Path, held: &mut HashSet<NodeUid>) {
        for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
            if let State::Held { id, .. } = self.state_at(&entry.path()) {
                held.insert(id.uid);
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                self.look_into(&entry.path(), held);
            }
        }
    }

    /// Compare the disk with the tree and bring the two together. Returns the
    /// paths to settle, and whether everything else was done.
    fn scan(&self, tree: &Tree) -> (Vec<PathBuf>, bool) {
        let outcome = self.compare(tree);
        self.local.scanning(false);
        outcome
    }

    fn compare(&self, tree: &Tree) -> (Vec<PathBuf>, bool) {
        let started = Instant::now();
        let base = PathBuf::from(&self.root);
        let mut behind = scan::behind(self.local.db());
        self.local.take_back_left(
            |at, uid| {
                let path = self.at(at);
                std::fs::symlink_metadata(&path).is_ok()
                    && match self.state_at(&path) {
                        State::Held { id, .. } => id.uid == *uid,
                        // Windows holds on to the item, and says nothing of it.
                        State::Foreign => true,
                        State::New => false,
                    }
            },
            |at, uid| self.is_at(at, uid),
        );
        // Each round goes one folder deeper at the least, or ends.
        for _ in 0..SCAN_ROUNDS {
            self.local.scanning(true);
            let shown = (tree.shown)();
            let (look, unlisted) = self.look(&tree.root, &shown);
            if self.stop.load(Ordering::SeqCst) {
                return (Vec::new(), true);
            }
            if !unlisted.is_empty() {
                info!(
                    folders = unlisted.len(),
                    "folders on disk that the store does not know are listed anew"
                );
                behind = Behind::DiskUnknown;
                if unlisted.iter().filter(|folder| (tree.list)(folder)).count() == 0 {
                    return (Vec::new(), false);
                }
                continue;
            }
            let mut steps = scan::plan(&shown, &look, behind);
            let mut whole = scan::hold_renames(&mut steps, &self.local.being_renamed());
            if !whole {
                debug!("an item is being renamed; renames are compared again later");
            }
            let moved = matches!(
                steps.first(),
                Some(Step::Show(Change::Move { .. } | Change::Remove { .. }))
            );
            let mut paths = Vec::new();
            for step in steps {
                debug!(?step, "the disk and the tree differ");
                match step {
                    Step::Settle(names) => paths.push(self.at(&names)),
                    Step::Rename { id, folder, name } => {
                        if let Err(error) = self.local.rename_into(&id.uid, &folder, &name) {
                            warn!(uid = %id.uid, ?error, "a rename made here was not taken");
                            whole = false;
                        }
                    }
                    Step::Show(change) => {
                        let Some(change) = self.local.to_show(change) else {
                            continue;
                        };
                        if let Change::Create { folder, item } = &change {
                            // Deleted while no host ran, and saved before that.
                            // The tree has the size from before the save. Drive
                            // tells of the file once the save is through.
                            if self.local.parts().content_on_its_way(&item.identity.uid) {
                                continue;
                            }
                            // Trashed or moved since the tree was read.
                            if !self
                                .local
                                .folder_at(folder)
                                .is_ok_and(|f| self.local.holds(&f.uid, &item.identity.uid))
                            {
                                continue;
                            }
                        }
                        if let Err(error) = crate::follow::apply(&base, self.local.parts(), &change)
                        {
                            warn!(error, "showing what Drive has failed");
                            whole = false;
                        }
                    }
                }
            }
            if moved && whole {
                continue;
            }
            info!(
                items = look.seen.len(),
                changed = paths.len(),
                ms = started.elapsed().as_millis() as u64,
                "compared the sync root with Drive"
            );
            return (paths, whole);
        }
        (Vec::new(), false)
    }

    /// Settle each path once it has been quiet, until the reader stops. What
    /// is still waiting then is found by the scan of the next start.
    fn run(&self, tree: &Tree, scanned: &AtomicBool, arrivals: mpsc::Receiver<Arrival>) {
        let mut due: HashMap<PathBuf, Waiting> = HashMap::new();
        let mut next_scan: Option<Waiting> = None;
        loop {
            let next = due
                .values()
                .chain(&next_scan)
                .map(|waiting| waiting.at)
                .min();
            let wait = next.map_or(Duration::from_secs(3600), |at| {
                at.saturating_duration_since(Instant::now())
            });
            match arrivals.recv_timeout(wait) {
                Ok(Arrival::Path(path)) => {
                    due.insert(path, Waiting::for_quiet());
                    continue;
                }
                Ok(Arrival::Scan) => {
                    next_scan = Some(Waiting::for_quiet());
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let now = Instant::now();
            if let Some(waiting) = next_scan.take_if(|waiting| waiting.at <= now) {
                let (paths, whole) = self.scan(tree);
                due.extend(paths.into_iter().map(|path| (path, Waiting::from(now))));
                if !whole {
                    next_scan = Some(waiting.refused());
                }
                scanned.store(true, Ordering::SeqCst);
            }
            let mut ready: Vec<PathBuf> = due
                .iter()
                .filter(|(_, waiting)| waiting.at <= now)
                .map(|(path, _)| path.clone())
                .collect();
            // Parents before children: a new folder's file needs the folder
            // made.
            ready.sort_by_key(|path| path.components().count());
            for path in ready {
                if self.stop.load(Ordering::SeqCst) {
                    return;
                }
                let Some(waited) = due.remove(&path) else {
                    continue;
                };
                let mut left = Vec::new();
                self.settle(&path, &mut left);
                for (path, outcome) in left {
                    let again = match outcome {
                        Settled::Done => continue,
                        Settled::Retry => Waiting {
                            at: Instant::now() + RETRY,
                            refusals: waited.refusals,
                        },
                        Settled::Refused(_) => waited.refused(),
                    };
                    due.insert(path, again);
                }
            }
        }
    }
}

/// When something is tried, and how often Drive refused it before.
#[derive(Clone, Copy)]
struct Waiting {
    at: Instant,
    refusals: u32,
}

impl Waiting {
    fn from(at: Instant) -> Self {
        Waiting { at, refusals: 0 }
    }

    fn for_quiet() -> Self {
        Self::from(Instant::now() + QUIET)
    }

    fn refused(self) -> Self {
        let wait = REFUSED * 2u32.saturating_pow(self.refusals.min(8));
        Waiting {
            at: Instant::now() + wait.min(REFUSED_MOST),
            refusals: self.refusals + 1,
        }
    }
}

/// What the settler is told.
enum Arrival {
    Path(PathBuf),
    /// Compare the whole root with the tree.
    Scan,
}

fn refused<E: std::fmt::Debug>(error: LocalError<E>, path: &Path) -> Settled {
    match error.refusal() {
        Refusal::Busy => Settled::Retry,
        _ => {
            warn!(path = %path.display(), ?error, "a change in the sync root was not taken");
            Settled::Refused(error.reason())
        }
    }
}

/// Mark the open placeholder in sync as it is.
fn set_in_sync(handle: &Owned, path: &Path) {
    // SAFETY: the handle is open for the call.
    let set = unsafe {
        CfSetInSyncState(
            handle.0,
            CF_IN_SYNC_STATE_IN_SYNC,
            CF_SET_IN_SYNC_FLAG_NONE,
            None,
        )
    };
    if let Err(error) = set {
        warn!(path = %path.display(), %error, "cannot mark a renamed item in sync");
    }
}

fn mark_in_sync(handle: &Owned, id: &Identity, path: &Path) {
    let identity = id.encode();
    // SAFETY: the handle is open and the identity outlives the call.
    let updated = unsafe {
        CfUpdatePlaceholder(
            handle.0,
            None,
            Some(identity.as_ptr() as *const c_void),
            identity.len() as u32,
            None,
            CF_UPDATE_FLAG_MARK_IN_SYNC,
            None,
            None,
        )
    };
    if let Err(error) = updated {
        warn!(path = %path.display(), %error, "cannot mark an edited file in sync");
    }
}

fn convert(handle: &Owned, id: &Identity, path: &Path) {
    let identity = id.encode();
    // SAFETY: the handle is open and the identity outlives the call.
    let converted = unsafe {
        CfConvertToPlaceholder(
            handle.0,
            Some(identity.as_ptr() as *const c_void),
            identity.len() as u32,
            CF_CONVERT_FLAG_MARK_IN_SYNC,
            None,
            None,
        )
    };
    if let Err(error) = converted {
        warn!(path = %path.display(), %error, "cannot make a new item a placeholder");
    }
}

/// The watch on one sync root. Stops on drop.
pub struct Watch {
    directory: Arc<Owned>,
    stop: Arc<AtomicBool>,
    changed: Option<mpsc::Sender<Arrival>>,
    scanned: Arc<AtomicBool>,
    problems: Problems,
    reader: Option<JoinHandle<()>>,
    settler: Option<JoinHandle<()>>,
}

// SAFETY: the directory handle is only used to cancel the pending read, which
// is safe from any thread.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Watch {
    /// Watch the sync root at `path` (`root` is its canonical form) and settle
    /// what changes in it through `local`.
    pub(crate) fn start<L: ChangeHost + Send + Sync + 'static>(
        path: &Path,
        root: String,
        local: Arc<Local<L>>,
        pins: Pins,
        tree: Tree,
    ) -> windows::core::Result<Watch>
    where
        L::E: Send,
    {
        let wide_path = wide(path);
        // SAFETY: a NUL-terminated wide path; the handle is owned by `Owned`.
        let directory = Arc::new(Owned(unsafe {
            CreateFileW(
                PCWSTR(wide_path.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
        }?));
        let stop = Arc::new(AtomicBool::new(false));
        let (changed, arrivals) = mpsc::channel::<Arrival>();
        // Change records name paths below the watched folder. Joined to the
        // canonical root, they compare with it in `below_root`; joined to
        // `path`, a short name in it (`RUNNER~1`) put every one outside.
        let base = PathBuf::from(&root);
        let reader = {
            let directory = directory.clone();
            let stop = stop.clone();
            let changed = changed.clone();
            std::thread::Builder::new()
                .name("cfapi-watch".into())
                .spawn(move || read_changes(&directory, &base, &stop, changed))
                .expect("spawn the watch thread")
        };
        let scanned = Arc::new(AtomicBool::new(false));
        let problems = Problems::default();
        let settler = {
            let scanned = scanned.clone();
            let settler = Settler {
                local,
                pins,
                root,
                problems: problems.clone(),
                stop: stop.clone(),
            };
            std::thread::Builder::new()
                .name("cfapi-settle".into())
                .spawn(move || settler.run(&tree, &scanned, arrivals))
                .expect("spawn the settle thread")
        };
        Ok(Watch {
            directory,
            stop,
            changed: Some(changed),
            scanned,
            problems,
            reader: Some(reader),
            settler: Some(settler),
        })
    }

    /// Find what the watch was not told of: what changed before it started.
    pub(crate) fn scan(&self) {
        if let Some(changed) = &self.changed {
            let _ = changed.send(Arrival::Scan);
        }
    }

    /// Set once the first scan is through.
    pub(crate) fn scanned(&self) -> Arc<AtomicBool> {
        self.scanned.clone()
    }

    pub(crate) fn problems(&self) -> Problems {
        self.problems.clone()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // SAFETY: the handle is open until the reader and this both let go.
        let _ = unsafe { CancelIoEx(self.directory.0, None) };
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        // With both senders gone, the settler drains and ends.
        drop(self.changed.take());
        if let Some(settler) = self.settler.take() {
            let _ = settler.join();
        }
    }
}

/// Read the root's change records until stopped, sending each added, written
/// or renamed-to path.
fn read_changes(directory: &Owned, base: &Path, stop: &AtomicBool, changed: mpsc::Sender<Arrival>) {
    // DWORD-aligned, as ReadDirectoryChangesW requires.
    let mut buffer = vec![0u32; 16 * 1024];
    while !stop.load(Ordering::SeqCst) {
        let mut returned = 0u32;
        // SAFETY: the buffer outlives the synchronous call.
        let read = unsafe {
            ReadDirectoryChangesW(
                directory.0,
                buffer.as_mut_ptr() as *mut c_void,
                (buffer.len() * 4) as u32,
                true,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_ATTRIBUTES
                    | FILE_NOTIFY_CHANGE_SIZE,
                Some(&mut returned),
                None,
                None,
            )
        };
        if let Err(error) = read {
            if !stop.load(Ordering::SeqCst) {
                warn!(%error, "watching the sync root stopped");
            }
            return;
        }
        if returned == 0 {
            // The records overflowed the buffer and are lost: look for what
            // they would have told.
            warn!("changes in the sync root came faster than they were read");
            if changed.send(Arrival::Scan).is_err() {
                return;
            }
            continue;
        }
        let mut offset = 0usize;
        loop {
            // SAFETY: Windows wrote whole records into the buffer, each at
            // the offset the previous one names.
            let record = unsafe {
                &*((buffer.as_ptr() as *const u8).add(offset) as *const FILE_NOTIFY_INFORMATION)
            };
            let units = record.FileNameLength as usize / 2;
            // SAFETY: the name runs `FileNameLength` bytes from `FileName`.
            let name = unsafe { std::slice::from_raw_parts(record.FileName.as_ptr(), units) };
            let action = record.Action;
            if action == FILE_ACTION_ADDED
                || action == FILE_ACTION_MODIFIED
                || action == FILE_ACTION_RENAMED_NEW_NAME
            {
                let path = base.join(String::from_utf16_lossy(name));
                if changed.send(Arrival::Path(path)).is_err() {
                    return;
                }
            }
            if record.NextEntryOffset == 0 {
                break;
            }
            offset += record.NextEntryOffset as usize;
        }
    }
}
