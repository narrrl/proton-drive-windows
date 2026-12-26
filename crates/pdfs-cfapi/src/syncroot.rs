//! A Cloud Files sync root on disk, served by a [`Provider`].
//!
//! [`register`] makes a folder a sync root, [`connect`] routes the OS
//! callbacks for it to a provider until the [`Connection`] drops, and
//! [`unregister`] turns it back into a plain folder. Folders are populated on
//! first enumeration (`FETCH_PLACEHOLDERS`, full population policy) and files
//! hydrate progressively (`FETCH_DATA`), each answered with `CfExecute`.
//!
//! Windows sends no callback for I/O by the process that connected the root:
//! its own reads see placeholders as they are. Hydration is for other
//! processes, Explorer among them.
//!
//! A `CANCEL_FETCH_DATA` stops a fetch before its next transfer. A block
//! already on its way from Drive still lands in the block cache, so a retry
//! reads it from there.
//!
//! A delete or a rename of a placeholder (`NOTIFY_DELETE`, `NOTIFY_RENAME`)
//! goes to [`Local`] before it happens, and is acknowledged only once the
//! tree and the queue have it; a refusal fails the user's delete or rename.
//! A rename out of the root trashes the Drive item, as a delete does.
//!
//! Edits of hydrated files and new items, which Windows does not report,
//! are found by a watch on the root ([`crate::watch`]) that runs as long as
//! the connection.
//!
//! The root's entry in Explorer's navigation pane is [`crate::shell`]'s.

use std::collections::HashSet;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use pdfs_vfs::files::FilesHost;
use pdfs_vfs::listings::{ListError, ListingsHost};
use pdfs_vfs::namespace::NamespaceHost;
use pdfs_vfs::reads::{ReadError, ReadsHost};
use tracing::warn;
use windows::Win32::Foundation::{
    NTSTATUS, STATUS_ACCESS_DENIED, STATUS_CLOUD_FILE_IN_USE,
    STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE, STATUS_CLOUD_FILE_UNSUCCESSFUL,
    STATUS_DIRECTORY_NOT_EMPTY, STATUS_OBJECT_NAME_COLLISION, STATUS_SUCCESS,
};
use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::core::{GUID, PCWSTR};

use crate::identity::Identity;
use crate::local::{Local, LocalError, Refusal, below_root};
use crate::pinning::Pins;
use crate::provider::{Placeholder, Provider};
use crate::watch::{Problems, Tree, Watch};

/// This provider's id. Windows keys a sync root's registration by it.
pub const PROVIDER_ID: GUID = GUID::from_u128(0x6c1f5a52_9a5e_4c1b_8d7e_2f8e4b1c9a31);

/// The most bytes one `TRANSFER_DATA` carries.
const TRANSFER_CHUNK: u64 = 4 << 20;

/// Seconds from 1601-01-01, where `FILETIME` counts from, to the Unix epoch.
const EPOCH_AS_FILETIME_SECS: i64 = 11_644_473_600;

pub(crate) fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

fn filetime(unix_secs: i64) -> i64 {
    (unix_secs + EPOCH_AS_FILETIME_SECS).max(0) * 10_000_000
}

/// Make `path`, an existing empty folder, a sync root whose own identity is
/// `root`; or register again a folder that already is one.
pub fn register(
    path: &Path,
    provider_name: &str,
    provider_version: &str,
    root: &Identity,
) -> windows::core::Result<()> {
    let path = wide(path);
    let name = wide(provider_name);
    let version = wide(provider_version);
    let identity = root.encode();
    // SAFETY: plain C structs, valid when zeroed; every pointer set below
    // outlives the call.
    let mut registration: CF_SYNC_REGISTRATION = unsafe { std::mem::zeroed() };
    registration.StructSize = size_of::<CF_SYNC_REGISTRATION>() as u32;
    registration.ProviderName = PCWSTR(name.as_ptr());
    registration.ProviderVersion = PCWSTR(version.as_ptr());
    registration.SyncRootIdentity = identity.as_ptr() as *const c_void;
    registration.SyncRootIdentityLength = identity.len() as u32;
    registration.FileIdentity = identity.as_ptr() as *const c_void;
    registration.FileIdentityLength = identity.len() as u32;
    registration.ProviderId = PROVIDER_ID;
    let mut policies: CF_SYNC_POLICIES = unsafe { std::mem::zeroed() };
    policies.StructSize = size_of::<CF_SYNC_POLICIES>() as u32;
    policies.Hydration.Primary = CF_HYDRATION_POLICY_PROGRESSIVE;
    policies.Population.Primary = CF_POPULATION_POLICY_FULL;
    // SAFETY: the pointers are to live locals.
    let first = unsafe {
        CfRegisterSyncRoot(
            PCWSTR(path.as_ptr()),
            &registration,
            &policies,
            CF_REGISTER_FLAG_NONE,
        )
    };
    // A root registered at an earlier start takes the registration again,
    // keeping its placeholders.
    first.or_else(|_| unsafe {
        CfRegisterSyncRoot(
            PCWSTR(path.as_ptr()),
            &registration,
            &policies,
            CF_REGISTER_FLAG_UPDATE,
        )
    })
}

/// Turn the sync root at `path` back into a plain folder.
pub fn unregister(path: &Path) -> windows::core::Result<()> {
    let path = wide(path);
    // SAFETY: `path` is a NUL-terminated wide string.
    unsafe { CfUnregisterSyncRoot(PCWSTR(path.as_ptr())) }
}

/// How long a delete or a rename waits for the first scan. Windows itself waits
/// a minute for the answer.
const SCAN_WAIT: Duration = Duration::from_secs(15);

/// What every callback reaches through `CallbackContext`.
struct Context<H, L> {
    provider: Arc<Provider<H>>,
    local: Arc<Local<L>>,
    /// The root's full path, as `canonicalize` gives it, to place a rename
    /// target in the tree.
    root: String,
    /// Transfers Windows has cancelled, by transfer key, until their fetch
    /// sees it.
    cancelled: Mutex<HashSet<i64>>,
    /// How many cancels have come, for tests and diagnostics.
    cancels: AtomicU64,
    /// Set once the first scan is through.
    scanned: Arc<AtomicBool>,
}

impl<H, L> Context<H, L> {
    fn take_cancel(&self, transfer: i64) -> bool {
        self.cancelled.lock().remove(&transfer)
    }

    /// Wait for the first scan, for a while. Until then the tree has items
    /// where they were before this start. A file renamed over the old place of
    /// another then trashed that one, which was elsewhere on disk by now.
    fn wait_scanned(&self) {
        let started = Instant::now();
        while !self.scanned.load(Ordering::SeqCst) && started.elapsed() < SCAN_WAIT {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The OS callbacks of one sync root, routed to a provider. Disconnects on
/// drop.
pub struct Connection<H, L> {
    key: CF_CONNECTION_KEY,
    context: *mut Context<H, L>,
    _table: Box<[CF_CALLBACK_REGISTRATION; 6]>,
    scanned: Arc<AtomicBool>,
    problems: Problems,
    /// Stopped before the callbacks are disconnected.
    watch: Option<Watch>,
}

impl<H, L> Connection<H, L> {
    /// How many fetches Windows has cancelled on this root.
    pub fn cancels(&self) -> u64 {
        // SAFETY: the context lives until drop.
        unsafe { &*self.context }.cancels.load(Ordering::Relaxed)
    }

    /// Set once what changed here while the root was not connected is found.
    pub fn scanned(&self) -> Arc<AtomicBool> {
        self.scanned.clone()
    }

    /// The changes here that Drive did not take.
    pub fn problems(&self) -> Problems {
        self.problems.clone()
    }
}

// SAFETY: the context is only read, and the provider and the local side are
// `Sync`.
unsafe impl<H: Send + Sync, L: Send + Sync> Send for Connection<H, L> {}

impl<H, L> Drop for Connection<H, L> {
    fn drop(&mut self) {
        drop(self.watch.take());
        // SAFETY: the key came from `CfConnectSyncRoot`. After it returns no
        // callback runs, so the context can go.
        unsafe {
            if let Err(error) = CfDisconnectSyncRoot(self.key) {
                warn!(%error, "disconnecting the sync root failed");
            }
            drop(Box::from_raw(self.context));
        }
    }
}

/// The host bounds of a connection's local side.
pub trait ChangeHost: FilesHost<Error = Self::E> + NamespaceHost<Error = Self::E> + Clone {
    type E: std::fmt::Debug;
}

impl<T, E> ChangeHost for T
where
    T: FilesHost<Error = E> + NamespaceHost<Error = E> + Clone,
    E: std::fmt::Debug,
{
    type E = E;
}

/// `path` in full, long names and all, as Windows reports paths in the root.
fn canonical(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Serve the sync root at `path` from `provider`, with what the user changes
/// in it going to `local`, which shares the provider's tree.
pub fn connect<H: ReadsHost + ListingsHost, L: ChangeHost + Send + Sync + 'static>(
    path: &Path,
    provider: Arc<Provider<H>>,
    local: Arc<Local<L>>,
) -> windows::core::Result<Connection<H, L>>
where
    L::E: Send,
{
    // The watch names paths below the canonical root, so the pins walk up
    // to that.
    let pins = Pins::new(
        Path::new(&canonical(path)),
        crate::follow::populate(provider.clone()),
    );
    let tree = Tree {
        root: provider.root().clone(),
        shown: {
            let provider = provider.clone();
            Box::new(move || provider.shown())
        },
        list: {
            let provider = provider.clone();
            Box::new(move |folder| provider.placeholders(folder).is_ok())
        },
    };
    let watch = Watch::start(path, canonical(path), local.clone(), pins, tree)?;
    let root = canonical(path);
    let path = wide(path);
    let table = Box::new([
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_FETCH_PLACEHOLDERS,
            Callback: Some(on_fetch_placeholders::<H, L>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_FETCH_DATA,
            Callback: Some(on_fetch_data::<H, L>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_CANCEL_FETCH_DATA,
            Callback: Some(on_cancel_fetch_data::<H, L>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_NOTIFY_DELETE,
            Callback: Some(on_notify_delete::<H, L>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_NOTIFY_RENAME,
            Callback: Some(on_notify_rename::<H, L>),
        },
        CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_NONE,
            Callback: None,
        },
    ]);
    let context = Box::into_raw(Box::new(Context {
        provider,
        local,
        root,
        cancelled: Mutex::new(HashSet::new()),
        cancels: AtomicU64::new(0),
        scanned: watch.scanned(),
    }));
    // SAFETY: the table and the context live as long as the connection.
    let key = unsafe {
        CfConnectSyncRoot(
            PCWSTR(path.as_ptr()),
            table.as_ptr(),
            Some(context as *const c_void),
            CF_CONNECT_FLAG_REQUIRE_FULL_FILE_PATH,
        )
    };
    match key {
        Ok(key) => {
            watch.scan();
            Ok(Connection {
                key,
                context,
                _table: table,
                scanned: watch.scanned(),
                problems: watch.problems(),
                watch: Some(watch),
            })
        }
        Err(error) => {
            // SAFETY: never handed to Windows.
            drop(unsafe { Box::from_raw(context) });
            Err(error)
        }
    }
}

/// The identity of the item a callback is about, if it carries one of ours.
///
/// # Safety
/// `info` must be the pointer Windows passed to the callback.
unsafe fn identity_of(info: &CF_CALLBACK_INFO) -> Option<Identity> {
    if info.FileIdentity.is_null() || info.FileIdentityLength == 0 {
        return None;
    }
    // SAFETY: Windows hands the identity as a pointer and a length.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            info.FileIdentity as *const u8,
            info.FileIdentityLength as usize,
        )
    };
    Identity::decode(bytes)
}

fn list_status(error: ListError) -> NTSTATUS {
    match error {
        ListError::Offline => STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE,
        ListError::Failed => STATUS_CLOUD_FILE_UNSUCCESSFUL,
    }
}

fn read_status(error: ReadError) -> NTSTATUS {
    match error {
        ReadError::Offline => STATUS_CLOUD_FILE_NETWORK_UNAVAILABLE,
        ReadError::Failed => STATUS_CLOUD_FILE_UNSUCCESSFUL,
    }
}

/// The operation that answers the request `info` carries.
fn operation(info: &CF_CALLBACK_INFO, kind: CF_OPERATION_TYPE) -> CF_OPERATION_INFO {
    // SAFETY: a plain C struct, valid when zeroed.
    let mut op: CF_OPERATION_INFO = unsafe { std::mem::zeroed() };
    op.StructSize = size_of::<CF_OPERATION_INFO>() as u32;
    op.Type = kind;
    op.ConnectionKey = info.ConnectionKey;
    op.TransferKey = info.TransferKey;
    op.RequestKey = info.RequestKey;
    op
}

unsafe extern "system" fn on_fetch_placeholders<H: ReadsHost + ListingsHost, L>(
    info: *const CF_CALLBACK_INFO,
    _params: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: Windows passes a valid info, and the context is ours.
    let info = unsafe { &*info };
    let context = unsafe { &*(info.CallbackContext as *const Context<H, L>) };
    let folder = unsafe { identity_of(info) }
        .map(|id| id.uid)
        .unwrap_or_else(|| context.provider.root().clone());
    tracing::debug!(%folder, "FETCH_PLACEHOLDERS");
    let answer = catch_unwind(AssertUnwindSafe(|| context.provider.placeholders(&folder)));
    let (items, status) = match answer {
        Ok(Ok(population)) => (population.items, STATUS_SUCCESS),
        Ok(Err(error)) => (Vec::new(), list_status(error)),
        Err(_) => (Vec::new(), STATUS_CLOUD_FILE_UNSUCCESSFUL),
    };
    transfer_placeholders(info, &items, status);
}

/// The metadata a placeholder for `identity` shows: its times and size.
pub(crate) fn fs_metadata(identity: &Identity, is_dir: bool) -> CF_FS_METADATA {
    // SAFETY: a plain C struct, valid when zeroed.
    let mut metadata: CF_FS_METADATA = unsafe { std::mem::zeroed() };
    let time = filetime(identity.mtime);
    let basic = &mut metadata.BasicInfo;
    basic.CreationTime = time;
    basic.LastAccessTime = time;
    basic.LastWriteTime = time;
    basic.ChangeTime = time;
    basic.FileAttributes = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY.0
    } else {
        FILE_ATTRIBUTE_NORMAL.0
    };
    metadata.FileSize = identity.size as i64;
    metadata
}

/// What makes the placeholder `item`, named `name` (wide, NUL-terminated),
/// carrying `identity` (encoded). Both must outlive its use.
pub(crate) fn create_info(
    item: &Placeholder,
    name: &[u16],
    identity: &[u8],
) -> CF_PLACEHOLDER_CREATE_INFO {
    // SAFETY: a plain C struct, valid when zeroed.
    let mut create: CF_PLACEHOLDER_CREATE_INFO = unsafe { std::mem::zeroed() };
    create.RelativeFileName = PCWSTR(name.as_ptr());
    create.FsMetadata = fs_metadata(&item.identity, item.is_dir);
    create.FileIdentity = identity.as_ptr() as *const c_void;
    create.FileIdentityLength = identity.len() as u32;
    create.Flags = CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC;
    create
}

/// Answer a `FETCH_PLACEHOLDERS` with `items`, and mark the folder whole so
/// Windows does not ask again.
fn transfer_placeholders(info: &CF_CALLBACK_INFO, items: &[Placeholder], status: NTSTATUS) {
    let names: Vec<Vec<u16>> = items.iter().map(|p| wide(&p.name)).collect();
    let identities: Vec<Vec<u8>> = items.iter().map(|p| p.identity.encode()).collect();
    let mut creates: Vec<CF_PLACEHOLDER_CREATE_INFO> = items
        .iter()
        .zip(&names)
        .zip(&identities)
        .map(|((item, name), identity)| create_info(item, name, identity))
        .collect();
    let op = operation(info, CF_OPERATION_TYPE_TRANSFER_PLACEHOLDERS);
    // SAFETY: a plain C struct, valid when zeroed; writing a union field is
    // what selects it.
    let mut params: CF_OPERATION_PARAMETERS = unsafe { std::mem::zeroed() };
    // SAFETY: the union is zeroed, and this member is the one written.
    let member = unsafe { &mut params.Anonymous.TransferPlaceholders };
    member.Flags = CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_DISABLE_ON_DEMAND_POPULATION;
    member.CompletionStatus = status;
    member.PlaceholderTotalCount = creates.len() as i64;
    // Not the dangling pointer of an empty `Vec`: Windows took the answer and
    // then failed every call into the folder with `ERROR_CLOUD_FILE_INVALID_REQUEST`.
    if !creates.is_empty() {
        member.PlaceholderArray = creates.as_mut_ptr();
    }
    member.PlaceholderCount = creates.len() as u32;
    let member_size = size_of_val(unsafe { &params.Anonymous.TransferPlaceholders });
    params.ParamSize =
        (std::mem::offset_of!(CF_OPERATION_PARAMETERS, Anonymous) + member_size) as u32;
    // SAFETY: every pointer in `params` is to a live local.
    if let Err(error) = unsafe { CfExecute(&op, &mut params) } {
        warn!(%error, "answering a folder listing failed");
    }
}

unsafe extern "system" fn on_fetch_data<H: ReadsHost + ListingsHost, L>(
    info: *const CF_CALLBACK_INFO,
    params: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: Windows passes valid pointers, and the context is ours.
    let info = unsafe { &*info };
    let context = unsafe { &*(info.CallbackContext as *const Context<H, L>) };
    let fetch = unsafe { (*params).Anonymous.FetchData };
    let Some(id) = (unsafe { identity_of(info) }) else {
        let offset = fetch.RequiredFileOffset.max(0) as u64;
        let wanted = fetch.RequiredLength.max(0) as u64;
        transfer_data(info, offset, wanted, None, STATUS_CLOUD_FILE_UNSUCCESSFUL);
        return;
    };
    let plan = crate::fetch::plan(
        fetch.RequiredFileOffset,
        fetch.RequiredLength,
        fetch.OptionalFileOffset,
        fetch.OptionalLength,
        id.size,
    );
    tracing::debug!(?plan, "FETCH_DATA");
    let end = plan.end;
    let mut at = plan.start;
    while at < end {
        // Past the required range only what is on offer is left: a failure
        // there stops quietly, and Windows asks again for what it needs.
        let optional = at >= plan.required_end;
        // A chunk stays on one side of the required end.
        let stop = if optional { end } else { plan.required_end };
        let len = TRANSFER_CHUNK.min(stop - at);
        let read = catch_unwind(AssertUnwindSafe(|| context.provider.data(&id, at, len)));
        if context.take_cancel(info.TransferKey) {
            tracing::debug!(at, "a cancelled fetch stops");
            return;
        }
        match read {
            Ok(Ok(bytes)) if bytes.len() as u64 == len => {
                if !transfer_data(info, at, len, Some(&bytes), STATUS_SUCCESS) {
                    return;
                }
                at += len;
            }
            _ if optional => return,
            Ok(Ok(bytes)) => {
                warn!(got = bytes.len(), len, "a read came back short");
                transfer_data(
                    info,
                    at,
                    plan.required_end - at,
                    None,
                    STATUS_CLOUD_FILE_UNSUCCESSFUL,
                );
                return;
            }
            Ok(Err(error)) => {
                transfer_data(info, at, plan.required_end - at, None, read_status(error));
                return;
            }
            Err(_) => {
                transfer_data(
                    info,
                    at,
                    plan.required_end - at,
                    None,
                    STATUS_CLOUD_FILE_UNSUCCESSFUL,
                );
                return;
            }
        }
    }
}

unsafe extern "system" fn on_cancel_fetch_data<H: ReadsHost + ListingsHost, L>(
    info: *const CF_CALLBACK_INFO,
    _params: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: Windows passes a valid info, and the context is ours.
    let info = unsafe { &*info };
    let context = unsafe { &*(info.CallbackContext as *const Context<H, L>) };
    tracing::debug!(transfer = info.TransferKey, "CANCEL_FETCH_DATA");
    context.cancelled.lock().insert(info.TransferKey);
    context.cancels.fetch_add(1, Ordering::Relaxed);
}

/// Hand `[offset, offset + len)` to Windows, or report it failed with
/// `status`. Returns whether Windows took it.
fn transfer_data(
    info: &CF_CALLBACK_INFO,
    offset: u64,
    len: u64,
    bytes: Option<&[u8]>,
    status: NTSTATUS,
) -> bool {
    let op = operation(info, CF_OPERATION_TYPE_TRANSFER_DATA);
    // SAFETY: as in `transfer_placeholders`.
    let mut params: CF_OPERATION_PARAMETERS = unsafe { std::mem::zeroed() };
    // SAFETY: the union is zeroed, and this member is the one written.
    let member = unsafe { &mut params.Anonymous.TransferData };
    member.Flags = CF_OPERATION_TRANSFER_DATA_FLAG_NONE;
    member.CompletionStatus = status;
    member.Buffer = bytes.map_or(std::ptr::null(), |b| b.as_ptr() as *const c_void);
    member.Offset = offset as i64;
    member.Length = len as i64;
    let member_size = size_of_val(unsafe { &params.Anonymous.TransferData });
    params.ParamSize =
        (std::mem::offset_of!(CF_OPERATION_PARAMETERS, Anonymous) + member_size) as u32;
    // SAFETY: `bytes` outlives the call.
    match unsafe { CfExecute(&op, &mut params) } {
        Ok(()) => true,
        Err(error) => {
            warn!(%error, offset, len, "handing file data to Windows failed");
            false
        }
    }
}

/// The status that answers a change refused for `refusal`.
fn refusal_status(refusal: Refusal) -> NTSTATUS {
    match refusal {
        Refusal::NotEmpty => STATUS_DIRECTORY_NOT_EMPTY,
        Refusal::Denied => STATUS_ACCESS_DENIED,
        Refusal::Exists => STATUS_OBJECT_NAME_COLLISION,
        Refusal::Busy => STATUS_CLOUD_FILE_IN_USE,
        Refusal::Failed => STATUS_CLOUD_FILE_UNSUCCESSFUL,
    }
}

/// The status a local change ended with, logged when it was refused.
fn change_status<E: std::fmt::Debug>(
    what: &str,
    outcome: std::thread::Result<Result<(), LocalError<E>>>,
) -> NTSTATUS {
    match outcome {
        Ok(Ok(())) => STATUS_SUCCESS,
        Ok(Err(error)) => {
            warn!(?error, what, "a change in the sync root was refused");
            refusal_status(error.refusal())
        }
        Err(_) => {
            warn!(what, "a change in the sync root panicked");
            STATUS_CLOUD_FILE_UNSUCCESSFUL
        }
    }
}

unsafe extern "system" fn on_notify_delete<H: ReadsHost + ListingsHost, L: ChangeHost>(
    info: *const CF_CALLBACK_INFO,
    _params: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: Windows passes a valid info, and the context is ours.
    let info = unsafe { &*info };
    let context = unsafe { &*(info.CallbackContext as *const Context<H, L>) };
    let status = match unsafe { identity_of(info) } {
        Some(id) => {
            tracing::debug!(uid = %id.uid, "NOTIFY_DELETE");
            context.wait_scanned();
            change_status(
                "delete",
                catch_unwind(AssertUnwindSafe(|| context.local.delete(&id))),
            )
        }
        // Not a placeholder of ours: nothing on Drive to change.
        None => STATUS_SUCCESS,
    };
    acknowledge(info, CF_OPERATION_TYPE_ACK_DELETE, status);
}

unsafe extern "system" fn on_notify_rename<H: ReadsHost + ListingsHost, L: ChangeHost>(
    info: *const CF_CALLBACK_INFO,
    params: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: Windows passes valid pointers, and the context is ours.
    let info = unsafe { &*info };
    let context = unsafe { &*(info.CallbackContext as *const Context<H, L>) };
    let rename = unsafe { (*params).Anonymous.Rename };
    let target = unsafe { rename.TargetPath.to_string() }.unwrap_or_default();
    // SAFETY: a NUL-terminated string for the length of the call.
    let source = unsafe { info.NormalizedPath.to_string() }.ok();
    let in_scope = rename.Flags.0 & CF_CALLBACK_RENAME_FLAG_TARGET_IN_SCOPE.0 != 0;
    let status = match unsafe { identity_of(info) } {
        // Not a placeholder of ours: nothing on Drive to change.
        None => STATUS_SUCCESS,
        // Moved out of the root: it leaves Drive, as with a delete.
        Some(id) if !in_scope => {
            tracing::debug!(uid = %id.uid, target, "NOTIFY_RENAME out of the root");
            context.wait_scanned();
            change_status(
                "move out of the root",
                catch_unwind(AssertUnwindSafe(|| context.local.delete(&id))),
            )
        }
        Some(id) => {
            tracing::debug!(uid = %id.uid, target, "NOTIFY_RENAME");
            context.wait_scanned();
            change_status(
                "rename",
                catch_unwind(AssertUnwindSafe(|| {
                    let mut names =
                        below_root(&context.root, &target).ok_or(LocalError::Unknown)?;
                    let name = names.pop().ok_or(LocalError::Unknown)?;
                    // A folder made a moment ago is no placeholder yet, and
                    // the user moves things into it already.
                    let to = context.local.folder_made_at(&names, |folder| {
                        let root = std::path::PathBuf::from(&context.root);
                        crate::watch::folder_on_disk(
                            &folder.iter().fold(root, |path, name| path.join(name)),
                        )
                    })?;
                    if let Some(from) = source.and_then(|path| below_root(&context.root, &path)) {
                        context.local.announce(&id, from);
                    }
                    match context.local.rename(&id, &to, &name) {
                        // Drive has nothing to rename. If the file holds
                        // anything of its own, the watch makes it a new one.
                        Err(LocalError::Unknown) if context.local.is_gone(&id.uid) => Ok(()),
                        outcome => outcome,
                    }
                })),
            )
        }
    };
    acknowledge(info, CF_OPERATION_TYPE_ACK_RENAME, status);
}

/// Let a delete or a rename go ahead (`STATUS_SUCCESS`), or fail it with
/// `status`.
fn acknowledge(info: &CF_CALLBACK_INFO, kind: CF_OPERATION_TYPE, status: NTSTATUS) {
    let op = operation(info, kind);
    // SAFETY: as in `transfer_placeholders`.
    let mut params: CF_OPERATION_PARAMETERS = unsafe { std::mem::zeroed() };
    let member_size = if kind == CF_OPERATION_TYPE_ACK_DELETE {
        // SAFETY: the union is zeroed, and this member is the one written.
        let member = unsafe { &mut params.Anonymous.AckDelete };
        member.CompletionStatus = status;
        size_of_val(member)
    } else {
        // SAFETY: as above.
        let member = unsafe { &mut params.Anonymous.AckRename };
        member.CompletionStatus = status;
        size_of_val(member)
    };
    params.ParamSize =
        (std::mem::offset_of!(CF_OPERATION_PARAMETERS, Anonymous) + member_size) as u32;
    // SAFETY: `params` is a live local.
    if let Err(error) = unsafe { CfExecute(&op, &mut params) } {
        warn!(%error, "acknowledging a change in the sync root failed");
    }
}
