use serde::{Deserialize, Serialize};

/// An arc of the 64-bit hash ring: tokens greater than `start` and up to and including `end`.
///
/// When `start >= end` the arc wraps past `u64::MAX` back to 0. When `start == end` it
/// covers the whole ring, which is what a single-node cluster owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TokenRange {
    pub start: u64,
    pub end: u64,
}

impl TokenRange {
    pub const FULL: TokenRange = TokenRange { start: 0, end: 0 };

    pub const fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }

    pub fn is_full(&self) -> bool {
        self.start == self.end
    }

    pub fn contains(&self, token: u64) -> bool {
        if self.is_full() {
            true
        } else if self.start < self.end {
            token > self.start && token <= self.end
        } else {
            token > self.start || token <= self.end
        }
    }

    /// Number of tokens in the arc (2^64 for the full ring).
    pub fn len(&self) -> u128 {
        if self.is_full() {
            1u128 << 64
        } else {
            self.end.wrapping_sub(self.start) as u128
        }
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// The arc as one or two inclusive, non-wrapping `[lo, hi]` intervals.
    pub fn linear_parts(&self) -> Vec<(u64, u64)> {
        if self.is_full() {
            vec![(0, u64::MAX)]
        } else if self.start < self.end {
            vec![(self.start + 1, self.end)]
        } else if self.start == u64::MAX {
            vec![(0, self.end)]
        } else {
            vec![(self.start + 1, u64::MAX), (0, self.end)]
        }
    }

    /// Which of `buckets` equal slices of the arc a token falls into (the token must be inside).
    pub fn bucket(&self, token: u64, buckets: u32) -> u32 {
        let offset = token.wrapping_sub(self.start).wrapping_sub(1) as u128;
        ((offset * buckets as u128) / self.len()) as u32
    }
}

impl std::fmt::Display for TokenRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "({:#018x}, {:#018x}]", self.start, self.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contains_plain_wrapping_and_full() {
        let r = TokenRange::new(10, 20);
        assert!(!r.contains(10) && r.contains(11) && r.contains(20) && !r.contains(21));
        let w = TokenRange::new(u64::MAX - 5, 5);
        assert!(w.contains(u64::MAX) && w.contains(0) && w.contains(5) && !w.contains(6));
        assert!(!w.contains(u64::MAX - 5));
        assert!(TokenRange::FULL.contains(0) && TokenRange::FULL.contains(u64::MAX));
    }

    #[test]
    fn linear_parts_cover_the_arc() {
        assert_eq!(TokenRange::new(10, 20).linear_parts(), vec![(11, 20)]);
        assert_eq!(
            TokenRange::new(u64::MAX - 5, 5).linear_parts(),
            vec![(u64::MAX - 4, u64::MAX), (0, 5)]
        );
        assert_eq!(TokenRange::new(u64::MAX, 5).linear_parts(), vec![(0, 5)]);
        assert_eq!(TokenRange::new(7, 7).linear_parts(), vec![(0, u64::MAX)]);
    }

    #[test]
    fn buckets_split_the_arc_evenly() {
        let r = TokenRange::new(0, 1024);
        assert_eq!(r.bucket(1, 1024), 0);
        assert_eq!(r.bucket(1024, 1024), 1023);
        assert_eq!(r.bucket(512, 1024), 511);
        assert_eq!(TokenRange::FULL.bucket(u64::MAX, 1024), 1023);
        let w = TokenRange::new(u64::MAX - 9, 10);
        assert_eq!(w.bucket(u64::MAX - 8, 2), 0);
        assert_eq!(w.bucket(10, 2), 1);
    }
}
