//! What a placeholder carries so a later callback knows which Drive node it
//! is about.
//!
//! Cloud Files stores up to 4 KiB of provider data with each placeholder and
//! hands it back in every callback for that item. It holds the node's uid,
//! never its name, so the identity survives a rename, and the `(mtime, size)`
//! the placeholder was made from, which is the pair the read path checks its
//! caches against.

use pdfs_drive::parse_uid;
use proton_drive_rs::proton_sdk::ids::NodeUid;

/// The version tag at the start of every encoded identity.
const TAG: &str = "pdfs1";

/// Cloud Files keeps at most this many bytes of identity per placeholder.
pub const MAX_LEN: usize = 4096;

/// A placeholder's Drive node, and the revision it was made from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub uid: NodeUid,
    /// Modification time of the revision, in seconds since the epoch.
    pub mtime: i64,
    /// Plaintext size of the revision. Zero for a folder.
    pub size: u64,
}

impl Identity {
    /// The bytes stored with the placeholder.
    pub fn encode(&self) -> Vec<u8> {
        format!("{TAG}\t{}\t{}\t{}", self.uid, self.mtime, self.size).into_bytes()
    }

    /// Read an identity back. `None` for bytes this provider did not write.
    pub fn decode(bytes: &[u8]) -> Option<Identity> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut parts = text.split('\t');
        if parts.next()? != TAG {
            return None;
        }
        let uid = parse_uid(parts.next()?)?;
        let mtime = parts.next()?.parse().ok()?;
        let size = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Identity { uid, mtime, size })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proton_drive_rs::proton_sdk::ids::{LinkId, VolumeId};

    #[test]
    fn an_identity_reads_back_as_written() {
        let id = Identity {
            uid: NodeUid::new(VolumeId::from("vol"), LinkId::from("link")),
            mtime: 1_700_000_000,
            size: 5,
        };
        let bytes = id.encode();
        assert!(bytes.len() <= MAX_LEN);
        assert_eq!(Identity::decode(&bytes), Some(id));
    }

    #[test]
    fn bytes_from_elsewhere_are_no_identity() {
        for bytes in [
            &b""[..],
            b"pdfs1",
            b"pdfs2\tvol~link\t1\t2",
            b"pdfs1\tnot-a-uid\t1\t2",
            b"pdfs1\tvol~link\t1\t2\textra",
            b"\xff\xfe",
        ] {
            assert_eq!(Identity::decode(bytes), None, "{bytes:?}");
        }
    }
}
