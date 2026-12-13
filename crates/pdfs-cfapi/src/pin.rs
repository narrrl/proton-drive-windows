//! What Explorer's "Always keep on this device" and "Free up space" ask of a
//! file, with no Windows types, so the rule is tested on every platform.
//!
//! Explorer records the choice as the placeholder's pin state and leaves the
//! rest to the provider: a pinned file is hydrated whole and kept, an unpinned
//! one has its bytes dropped. An item that does not say inherits its folder's
//! choice, up to the sync root. `crate::pinning` reads the states on Windows
//! and applies [`pin_action`].

/// A placeholder's own pin state, as Cloud Files keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pin {
    /// No choice made, here or above.
    Unspecified,
    /// "Always keep on this device".
    Pinned,
    /// "Free up space".
    Unpinned,
    /// Kept out of the provider's hands.
    Excluded,
    /// Whatever the folder above says.
    Inherit,
}

impl Pin {
    /// Whether this state takes the folder's.
    pub fn inherits(self) -> bool {
        matches!(self, Pin::Inherit | Pin::Unspecified)
    }
}

/// The pin state that holds for an item whose own state is `own`, under a
/// folder for which `above` holds.
pub fn effective(own: Pin, above: impl FnOnce() -> Pin) -> Pin {
    if own.inherits() { above() } else { own }
}

/// What a pin state asks of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinAction {
    Nothing,
    /// Fetch every byte the file does not have on disk.
    Hydrate,
    /// Drop the bytes on disk; the next open fetches them again.
    Dehydrate,
}

/// What `pin`, the state that holds for a file of `size` bytes with
/// `on_disk` of them on disk, asks. A file out of sync holds an edit not
/// committed yet, and is only ever hydrated: its bytes are the only copy.
pub fn pin_action(pin: Pin, in_sync: bool, on_disk: u64, size: u64) -> PinAction {
    match pin {
        Pin::Pinned if on_disk < size => PinAction::Hydrate,
        Pin::Unpinned if in_sync && on_disk > 0 => PinAction::Dehydrate,
        _ => PinAction::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_that_does_not_say_takes_its_folders_choice() {
        assert_eq!(effective(Pin::Inherit, || Pin::Pinned), Pin::Pinned);
        assert_eq!(effective(Pin::Unspecified, || Pin::Unpinned), Pin::Unpinned);
        assert_eq!(effective(Pin::Unpinned, || Pin::Pinned), Pin::Unpinned);
        assert_eq!(effective(Pin::Pinned, || unreachable!()), Pin::Pinned);
    }

    #[test]
    fn pinned_hydrates_what_is_missing_and_unpinned_frees_what_is_there() {
        assert_eq!(pin_action(Pin::Pinned, true, 0, 10), PinAction::Hydrate);
        assert_eq!(pin_action(Pin::Pinned, true, 4, 10), PinAction::Hydrate);
        assert_eq!(pin_action(Pin::Pinned, true, 10, 10), PinAction::Nothing);
        assert_eq!(
            pin_action(Pin::Unpinned, true, 10, 10),
            PinAction::Dehydrate
        );
        assert_eq!(pin_action(Pin::Unpinned, true, 0, 10), PinAction::Nothing);
        assert_eq!(
            pin_action(Pin::Unspecified, true, 10, 10),
            PinAction::Nothing
        );
        assert_eq!(pin_action(Pin::Excluded, true, 0, 10), PinAction::Nothing);
    }

    #[test]
    fn a_local_edit_is_never_freed() {
        assert_eq!(pin_action(Pin::Unpinned, false, 10, 10), PinAction::Nothing);
        assert_eq!(pin_action(Pin::Pinned, false, 4, 10), PinAction::Hydrate);
    }
}
