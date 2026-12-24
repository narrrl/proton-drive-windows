//! Changes Cloud Files does not report: an edit of a hydrated file, and a
//! new file or folder made in the sync root.
//!
//! Windows calls a provider back for what it needs (a listing, missing
//! bytes) and for a delete or rename it may refuse, but not for a write. Like
//! OneDrive, the provider watches the root with `ReadDirectoryChangesW`. A
//! write clears a placeholder's in-sync state, and a new item is no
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
//! A path is settled once it has been quiet for [`QUIET`]. A file still open
//! by its writer (a sharing violation) is tried again later, so a copy into
//! the root is committed whole, not half-written.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{debug, warn};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_NOT_A_CLOUD_FILE, ERROR_SHARING_VIOLATION, GENERIC_READ, GENERIC_WRITE,
    HANDLE,
};
use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::CancelIoEx;
use windows::core::{HRESULT, PCWSTR};

use crate::identity::{Identity, MAX_LEN};
use crate::local::{Local, LocalError, Refusal, below_root};
use crate::pinning::{Pins, state};
use crate::syncroot::{ChangeHost, wide};

/// How long a path has to stay quiet before it is settled.
pub const QUIET: Duration = Duration::from_millis(500);

/// How long a file still open by its writer waits before the next try.
const RETRY: Duration = Duration::from_secs(2);

/// How a path was settled.
enum Settled {
    Done,
    /// Still open by its writer, or busy in the services: try again later.
    Retry,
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

/// The placeholder state of the open item: `None` for an item that is no
/// placeholder. The identity is `None` for one this provider did not write.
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
    Ok(Some((in_sync, Identity::decode(bytes))))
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

/// Settle one changed path.
fn settle<L: ChangeHost>(local: &Local<L>, pins: &Pins, root: &str, path: &Path) -> Settled {
    let Some(mut names) = below_root(root, &path.to_string_lossy()) else {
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
            return Settled::Done;
        }
    };
    let found = match placeholder_state(&handle) {
        Ok(found) => found,
        Err(error) => {
            warn!(path = %path.display(), %error, "cannot read a placeholder's state");
            return Settled::Done;
        }
    };
    match found {
        Some((true, _)) => {
            // A placeholder in sync changes for its pin state, or for an
            // update of ours.
            drop(handle);
            if let Err(error) = pins.apply(path) {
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
                local.create_file(&parent, &name, path)
            };
            match made {
                Ok(id) => {
                    convert(&handle, &id, path);
                    drop(handle);
                    if metadata.is_dir() {
                        settle_contents(local, pins, root, path);
                    }
                    Settled::Done
                }
                Err(error) => refused(error, path),
            }
        }
    }
}

/// Settle what a new folder already holds, folders before their contents.
fn settle_contents<L: ChangeHost>(local: &Local<L>, pins: &Pins, root: &str, folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        // A file still being written in it gets its own event when closed.
        let _ = settle(local, pins, root, &entry.path());
    }
}

fn refused<E: std::fmt::Debug>(error: LocalError<E>, path: &Path) -> Settled {
    match error.refusal() {
        Refusal::Busy => Settled::Retry,
        _ => {
            warn!(path = %path.display(), ?error, "a change in the sync root was not taken");
            Settled::Done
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
    pub fn start<L: ChangeHost + Send + Sync + 'static>(
        path: &Path,
        root: String,
        local: Arc<Local<L>>,
        pins: Pins,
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
        let (changed, arrivals) = mpsc::channel::<PathBuf>();
        // Change records name paths below the watched folder. Joined to the
        // canonical root, they compare with it in `below_root`; joined to
        // `path`, a short name in it (`RUNNER~1`) put every one outside.
        let base = PathBuf::from(&root);
        let reader = {
            let directory = directory.clone();
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("cfapi-watch".into())
                .spawn(move || read_changes(&directory, &base, &stop, changed))
                .expect("spawn the watch thread")
        };
        let settler = std::thread::Builder::new()
            .name("cfapi-settle".into())
            .spawn(move || settle_changes(&local, &pins, &root, arrivals))
            .expect("spawn the settle thread");
        Ok(Watch {
            directory,
            stop,
            reader: Some(reader),
            settler: Some(settler),
        })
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
        // The reader dropped its sender, so the settler drains and ends.
        if let Some(settler) = self.settler.take() {
            let _ = settler.join();
        }
    }
}

/// Read the root's change records until stopped, sending each added, written
/// or renamed-to path.
fn read_changes(directory: &Owned, base: &Path, stop: &AtomicBool, changed: mpsc::Sender<PathBuf>) {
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
            // The records overflowed the buffer and are lost. What changed is
            // found again at its next write; a full rescan is for step 8.
            warn!("changes in the sync root came faster than they were read");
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
                if changed.send(path).is_err() {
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

/// Settle each path once it has been quiet, until the reader stops. What is
/// still waiting then is left: its next write brings it back.
fn settle_changes<L: ChangeHost>(
    local: &Local<L>,
    pins: &Pins,
    root: &str,
    arrivals: mpsc::Receiver<PathBuf>,
) {
    let mut due: HashMap<PathBuf, Instant> = HashMap::new();
    loop {
        let wait = due.values().min().map_or(Duration::from_secs(3600), |at| {
            at.saturating_duration_since(Instant::now())
        });
        match arrivals.recv_timeout(wait) {
            Ok(path) => {
                due.insert(path, Instant::now() + QUIET);
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let now = Instant::now();
        let mut ready: Vec<PathBuf> = due
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(path, _)| path.clone())
            .collect();
        // Parents before children: a new folder's file needs the folder made.
        ready.sort_by_key(|path| path.components().count());
        for path in ready {
            due.remove(&path);
            if let Settled::Retry = settle(local, pins, root, &path) {
                due.insert(path, Instant::now() + RETRY);
            }
        }
    }
}
