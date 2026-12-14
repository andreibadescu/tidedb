use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// A hybrid logical clock timestamp.
///
/// Timestamps compare field by field: wall-clock milliseconds first, then the logical
/// counter, then the node tiebreak. Two different writes therefore never compare equal,
/// and every node orders them the same way. Its text form is `wall_ms.logical.node`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Timestamp {
    /// Milliseconds since the Unix epoch, as seen by the clock that issued the timestamp.
    pub wall_ms: u64,
    /// Counter that orders events within the same millisecond.
    pub logical: u32,
    /// Derived from the issuing node's ID so that ties between nodes are broken consistently.
    pub node: u32,
}

impl Timestamp {
    pub const ZERO: Timestamp = Timestamp {
        wall_ms: 0,
        logical: 0,
        node: 0,
    };

    pub const fn new(wall_ms: u64, logical: u32, node: u32) -> Self {
        Self {
            wall_ms,
            logical,
            node,
        }
    }

    /// The 16-byte big-endian encoding, used for digests.
    pub fn to_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&self.wall_ms.to_be_bytes());
        out[8..12].copy_from_slice(&self.logical.to_be_bytes());
        out[12..].copy_from_slice(&self.node.to_be_bytes());
        out
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.wall_ms, self.logical, self.node)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid timestamp {0:?}: expected wall_ms.logical.node")]
pub struct ParseTimestampError(pub String);

impl FromStr for Timestamp {
    type Err = ParseTimestampError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseTimestampError(s.to_string());
        let mut parts = s.split('.');
        let (Some(w), Some(l), Some(n), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(err());
        };
        Ok(Timestamp {
            wall_ms: w.parse().map_err(|_| err())?,
            logical: l.parse().map_err(|_| err())?,
            node: n.parse().map_err(|_| err())?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_by_wall_then_logical_then_node() {
        let a = Timestamp::new(100, 5, 9);
        assert!(Timestamp::new(101, 0, 0) > a);
        assert!(Timestamp::new(100, 6, 0) > a);
        assert!(Timestamp::new(100, 5, 10) > a);
        assert!(Timestamp::new(99, 99, 99) < a);
        assert_eq!(Timestamp::new(100, 5, 9), a);
    }

    #[test]
    fn text_round_trip() {
        let t = Timestamp::new(1_765_720_000_000, 3, 88_123);
        assert_eq!(t.to_string(), "1765720000000.3.88123");
        assert_eq!("1765720000000.3.88123".parse::<Timestamp>().unwrap(), t);
    }

    #[test]
    fn rejects_malformed_text() {
        for bad in ["", "1.2", "1.2.3.4", "a.b.c", "1..3", "-1.0.0"] {
            assert!(
                bad.parse::<Timestamp>().is_err(),
                "{bad:?} should not parse"
            );
        }
    }

    #[test]
    fn byte_encoding_preserves_order() {
        let a = Timestamp::new(100, 5, 9);
        let b = Timestamp::new(100, 6, 0);
        assert!(a.to_bytes() < b.to_bytes());
    }
}
