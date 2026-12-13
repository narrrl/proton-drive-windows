//! What a placeholder carries so a later callback knows which Drive node it
//! is about.
//!
//! Cloud Files stores up to 4 KiB of provider data with each placeholder and
//! hands it back in every callback for that item. It holds the node's uid,
//! never its name, so the identity survives a rename, and the revision the
//! placeholder was made from: the `(mtime, size)` pair the read path checks its
//! caches against, and the revision id a local edit is conflict-checked
//! against.

use pdfs_drive::parse_uid;
use proton_drive_rs::proton_sdk::ids::NodeUid;

/// The version tag at the start of every encoded identity.
const TAG: &str = "pdfs2";

/// The tag of identities written before they carried a revision id.
const TAG_V1: &str = "pdfs1";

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
    /// Drive's id of the revision, when it has one: what a local edit is
    /// checked against for a conflict, since `mtime` alone drifts when Drive
    /// stamps the same revision again.
    pub revision: Option<String>,
}

impl Identity {
    /// The bytes stored with the placeholder.
    pub fn encode(&self) -> Vec<u8> {
        format!(
            "{TAG}\t{}\t{}\t{}\t{}",
            self.uid,
            self.mtime,
            self.size,
            self.revision.as_deref().unwrap_or("")
        )
        .into_bytes()
    }

    /// Read an identity back. `None` for bytes this provider did not write.
    pub fn decode(bytes: &[u8]) -> Option<Identity> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut parts = text.split('\t');
        let v1 = match parts.next()? {
            TAG => false,
            TAG_V1 => true,
            _ => return None,
        };
        let uid = parse_uid(parts.next()?)?;
        let mtime = parts.next()?.parse().ok()?;
        let size = parts.next()?.parse().ok()?;
        let revision = if v1 {
            None
        } else {
            Some(parts.next()?)
                .filter(|r| !r.is_empty())
                .map(str::to_owned)
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Identity {
            uid,
            mtime,
            size,
            revision,
        })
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
            revision: Some("rev==".into()),
        };
        let bytes = id.encode();
        assert!(bytes.len() <= MAX_LEN);
        assert_eq!(Identity::decode(&bytes), Some(id.clone()));

        let folder = Identity {
            revision: None,
            ..id
        };
        assert_eq!(Identity::decode(&folder.encode()), Some(folder));
    }

    /// A placeholder made before identities carried a revision id still
    /// names its node.
    #[test]
    fn an_identity_without_a_revision_still_reads() {
        assert_eq!(
            Identity::decode(b"pdfs1\tvol~link\t1\t2"),
            Some(Identity {
                uid: NodeUid::new(VolumeId::from("vol"), LinkId::from("link")),
                mtime: 1,
                size: 2,
                revision: None,
            })
        );
    }

    #[test]
    fn bytes_from_elsewhere_are_no_identity() {
        for bytes in [
            &b""[..],
            b"pdfs1",
            b"pdfs3\tvol~link\t1\t2",
            b"pdfs2\tvol~link\t1\t2",
            b"pdfs1\tnot-a-uid\t1\t2",
            b"pdfs1\tvol~link\t1\t2\textra",
            b"pdfs2\tvol~link\t1\t2\trev\textra",
            b"\xff\xfe",
        ] {
            assert_eq!(Identity::decode(bytes), None, "{bytes:?}");
        }
    }
}
