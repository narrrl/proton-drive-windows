//! Pin states applied to a sync root: "Always keep on this device" hydrates,
//! "Free up space" dehydrates ([`crate::pin`]).
//!
//! The watch sees a pin state change as an attribute change of the item and
//! hands it to [`Pins::apply`]. A folder applies its state to what it holds;
//! a pinned folder Windows has not listed yet is populated first, so every
//! file in it is kept. What the follower makes or refreshes under a pinned
//! folder is hydrated the same way.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tracing::{debug, warn};
use windows::Win32::Foundation::ERROR_NOT_A_CLOUD_FILE;
use windows::Win32::Storage::CloudFilters::*;
use windows::core::HRESULT;

use crate::follow::create;
use crate::identity::{Identity, MAX_LEN};
use crate::pin::{Pin, PinAction, effective, pin_action};
use crate::provider::Placeholder;
use crate::watch::{Owned, open};

/// What a folder holds, as a listing shows it: for a pinned folder Windows
/// has not listed.
pub type Populate = Arc<dyn Fn(&Identity) -> Option<Vec<Placeholder>> + Send + Sync>;

/// A placeholder's state on disk.
pub(crate) struct State {
    pub in_sync: bool,
    pub identity: Option<Identity>,
    pub pin: Pin,
    pub on_disk: u64,
    /// Bytes written here since the item was last in sync.
    pub modified: u64,
}

/// The state of the open item: `None` for one that is no placeholder.
pub(crate) fn state(handle: &Owned) -> windows::core::Result<Option<State>> {
    let mut buffer = vec![0u64; (size_of::<CF_PLACEHOLDER_STANDARD_INFO>() + MAX_LEN) / 8 + 1];
    // SAFETY: the buffer is large enough for the info and the longest
    // identity, and aligned for the struct.
    let read = unsafe {
        CfGetPlaceholderInfo(
            handle.0,
            CF_PLACEHOLDER_INFO_STANDARD,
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
    let info = unsafe { &*(buffer.as_ptr() as *const CF_PLACEHOLDER_STANDARD_INFO) };
    let length = (info.FileIdentityLength as usize).min(MAX_LEN);
    // SAFETY: the identity follows the struct inside the buffer.
    let bytes = unsafe { std::slice::from_raw_parts(info.FileIdentity.as_ptr(), length) };
    let pin = match info.PinState {
        CF_PIN_STATE_PINNED => Pin::Pinned,
        CF_PIN_STATE_UNPINNED => Pin::Unpinned,
        CF_PIN_STATE_EXCLUDED => Pin::Excluded,
        CF_PIN_STATE_INHERIT => Pin::Inherit,
        _ => Pin::Unspecified,
    };
    Ok(Some(State {
        in_sync: info.InSyncState == CF_IN_SYNC_STATE_IN_SYNC,
        identity: Identity::decode(bytes),
        pin,
        on_disk: info.OnDiskDataSize.max(0) as u64,
        modified: info.ModifiedDataSize.max(0) as u64,
    }))
}

fn state_of(handle: &Owned, path: &Path) -> Result<Option<State>, String> {
    state(handle).map_err(|e| format!("{}: {e}", path.display()))
}

/// The Drive node the item at `path` stands for.
pub fn identity_at(path: &Path) -> Result<Identity, String> {
    let handle = open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    state_of(&handle, path)?
        .and_then(|state| state.identity)
        .ok_or_else(|| format!("{} is not an item of Proton Drive", path.display()))
}

/// Pin states of one sync root.
#[derive(Clone)]
pub struct Pins {
    root: PathBuf,
    populate: Populate,
}

impl Pins {
    pub fn new(root: &Path, populate: Populate) -> Self {
        Pins {
            root: root.to_path_buf(),
            populate,
        }
    }

    /// The pin state that holds for `path`, from its own up the folders to
    /// the root.
    fn effective_at(&self, path: &Path) -> Pin {
        let own = open(path)
            .ok()
            .and_then(|handle| state(&handle).ok().flatten())
            .map_or(Pin::Unspecified, |state| state.pin);
        effective(own, || match path.parent() {
            Some(parent) if path != self.root && parent.starts_with(&self.root) => {
                self.effective_at(parent)
            }
            _ => Pin::Unspecified,
        })
    }

    /// Set the pin state of `path`, and of what it holds, as Explorer's menu
    /// does, then apply it. Returns the placeholder's identity.
    pub fn set(&self, path: &Path, pin: Pin) -> Result<Identity, String> {
        let state = match pin {
            Pin::Pinned => CF_PIN_STATE_PINNED,
            Pin::Unpinned => CF_PIN_STATE_UNPINNED,
            Pin::Excluded => CF_PIN_STATE_EXCLUDED,
            Pin::Inherit => CF_PIN_STATE_INHERIT,
            Pin::Unspecified => CF_PIN_STATE_UNSPECIFIED,
        };
        let identity = {
            let handle = open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let Some(identity) = state_of(&handle, path)?.and_then(|st| st.identity) else {
                return Err(format!("{} is not an item of Proton Drive", path.display()));
            };
            let flags = if path.is_dir() {
                CF_SET_PIN_FLAG_RECURSE
            } else {
                CF_SET_PIN_FLAG_NONE
            };
            // SAFETY: the handle is open for the call.
            unsafe { CfSetPinState(handle.0, state, flags, None) }
                .map_err(|e| format!("setting the pin state of {} failed: {e}", path.display()))?;
            identity
        };
        self.apply(path)?;
        Ok(identity)
    }

    /// Bring `path`, and what it holds, in line with the pin state that holds
    /// for it.
    pub fn apply(&self, path: &Path) -> Result<(), String> {
        let pin = self.effective_at(path);
        self.apply_as(path, pin)
    }

    fn apply_as(&self, path: &Path, above: Pin) -> Result<(), String> {
        let handle = match open(path) {
            Ok(handle) => handle,
            // Gone, or open for writing: its next change brings it back.
            Err(error) => {
                debug!(path = %path.display(), %error, "a pinned item cannot be opened now");
                return Ok(());
            }
        };
        let Some(st) = state(&handle).map_err(|e| format!("{}: {e}", path.display()))? else {
            return Ok(());
        };
        let pin = effective(st.pin, || above);
        if path.is_dir() {
            drop(handle);
            if pin == Pin::Pinned {
                self.populate_folder(path, st.identity.as_ref())?;
            }
            if matches!(pin, Pin::Pinned | Pin::Unpinned) {
                let entries = std::fs::read_dir(path)
                    .map_err(|e| format!("listing {} failed: {e}", path.display()))?;
                for entry in entries.flatten() {
                    self.apply_as(&entry.path(), pin)?;
                }
            }
            return Ok(());
        }
        let size = std::fs::metadata(path).map_or(0, |m| m.len());
        let action = pin_action(pin, st.in_sync, st.on_disk, size);
        debug!(path = %path.display(), ?pin, ?action, on_disk = st.on_disk, size, "pin state");
        // SAFETY: the handle is open for each call.
        let done = match action {
            PinAction::Nothing => return Ok(()),
            PinAction::Hydrate => unsafe {
                CfHydratePlaceholder(handle.0, 0, -1, CF_HYDRATE_FLAG_NONE, None)
            },
            PinAction::Dehydrate => unsafe {
                CfDehydratePlaceholder(handle.0, 0, -1, CF_DEHYDRATE_FLAG_NONE, None)
            },
        };
        done.map_err(|e| format!("{action:?} of {} failed: {e}", path.display()))
    }

    /// Make the placeholders of a folder Windows has not listed, and mark it
    /// listed, so a pin reaches what Drive has in it.
    fn populate_folder(&self, path: &Path, identity: Option<&Identity>) -> Result<(), String> {
        let Some(identity) = identity else {
            return Ok(());
        };
        let Some(items) = (self.populate)(identity) else {
            warn!(path = %path.display(), "a pinned folder could not be listed");
            return Ok(());
        };
        for item in &items {
            create(path, item)?;
        }
        let handle = open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        // SAFETY: the handle is open for the call.
        unsafe {
            CfUpdatePlaceholder(
                handle.0,
                None,
                None,
                0,
                None,
                CF_UPDATE_FLAG_DISABLE_ON_DEMAND_POPULATION,
                None,
                None,
            )
        }
        .map_err(|e| format!("marking {} listed failed: {e}", path.display()))
    }
}
