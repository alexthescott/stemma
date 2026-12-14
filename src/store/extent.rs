//! Extent pointers: a chunk held as a range of a file object. The record is fixed-size binary,
//! a file-format commitment (docs/spec.md §5).

use crate::model::Hash;

/// Beside `objects/` in the data directory.
pub const FILES_DIR: &str = "files";
pub const EXTENTS_DIR: &str = "extents";

const MAGIC: &[u8; 16] = b"stemma-extent-1\n";
/// Magic, the file object's hash, then offset and length as little-endian u64.
pub const RECORD_LEN: usize = 16 + 32 + 8 + 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    /// The file object (`files/…`) holding the bytes; its id is the whole file's hash.
    pub file: Hash,
    pub offset: u64,
    pub len: u64,
}

impl Extent {
    pub fn encode(&self) -> [u8; RECORD_LEN] {
        let mut out = [0u8; RECORD_LEN];
        out[..16].copy_from_slice(MAGIC);
        out[16..48].copy_from_slice(self.file.as_bytes());
        out[48..56].copy_from_slice(&self.offset.to_le_bytes());
        out[56..].copy_from_slice(&self.len.to_le_bytes());
        out
    }

    /// `None` for anything that is not exactly one well-formed record.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != RECORD_LEN || &bytes[..16] != MAGIC {
            return None;
        }
        let file = Hash::from_bytes(bytes[16..48].try_into().ok()?);
        let offset = u64::from_le_bytes(bytes[48..56].try_into().ok()?);
        let len = u64::from_le_bytes(bytes[56..].try_into().ok()?);
        offset.checked_add(len)?;
        Some(Self { file, offset, len })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_round_trips_and_its_bytes_are_pinned() {
        let x = Extent {
            file: Hash::of(b"whole file"),
            offset: 1 << 20,
            len: 4096,
        };
        let bytes = x.encode();
        assert_eq!(Extent::decode(&bytes), Some(x));
        assert_eq!(&bytes[..16], b"stemma-extent-1\n");
        assert_eq!(&bytes[48..56], &[0, 0, 16, 0, 0, 0, 0, 0]);
        assert_eq!(&bytes[56..], &[0, 16, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn anything_else_is_refused() {
        let good = Extent {
            file: Hash::of(b"f"),
            offset: 0,
            len: 1,
        }
        .encode();
        assert_eq!(Extent::decode(&good[..RECORD_LEN - 1]), None);
        let mut bad = good;
        bad[0] = b'X';
        assert_eq!(Extent::decode(&bad), None);
        let mut overflow = good;
        overflow[48..56].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(Extent::decode(&overflow), None);
    }
}
