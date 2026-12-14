//! Bloom filter: a compact bit array that answers "definitely not here" or "maybe here".
//!
//! Each SSTable carries one, so a lookup for a key the file does not hold usually skips the
//! file without reading it. About 10 bits per key with 7 hash functions gives roughly a 1%
//! false-positive rate.

use xxhash_rust::xxh3::xxh3_128;

pub const BITS_PER_KEY: usize = 10;
pub const HASHES: u8 = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bloom {
    bits: Vec<u8>,
    k: u8,
}

/// The two base hashes a key contributes; derived once per key.
pub fn key_hash(key: &[u8]) -> u128 {
    xxh3_128(key)
}

impl Bloom {
    /// An empty filter sized for `keys` entries.
    pub fn with_capacity(keys: usize) -> Self {
        let bits = (keys * BITS_PER_KEY).max(64);
        Self {
            bits: vec![0; bits.div_ceil(8)],
            k: HASHES,
        }
    }

    /// Builds a filter from precomputed [`key_hash`]es.
    pub fn from_hashes(hashes: &[u128]) -> Self {
        let mut bloom = Self::with_capacity(hashes.len());
        for h in hashes {
            bloom.insert_hash(*h);
        }
        bloom
    }

    fn positions(&self, hash: u128) -> impl Iterator<Item = usize> + '_ {
        let m = (self.bits.len() * 8) as u64;
        let h1 = hash as u64;
        let h2 = ((hash >> 64) as u64) | 1;
        (0..self.k as u64).map(move |i| (h1.wrapping_add(i.wrapping_mul(h2)) % m) as usize)
    }

    pub fn insert_hash(&mut self, hash: u128) {
        let positions: Vec<usize> = self.positions(hash).collect();
        for p in positions {
            self.bits[p / 8] |= 1 << (p % 8);
        }
    }

    pub fn insert(&mut self, key: &[u8]) {
        self.insert_hash(key_hash(key));
    }

    pub fn may_contain(&self, key: &[u8]) -> bool {
        self.positions(key_hash(key))
            .all(|p| self.bits[p / 8] & (1 << (p % 8)) != 0)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.bits.len() + 1);
        out.push(self.k);
        out.extend_from_slice(&self.bits);
        out
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        let (&k, bits) = data.split_first()?;
        (k > 0 && !bits.is_empty()).then(|| Self {
            bits: bits.to_vec(),
            k,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_false_negatives_and_about_one_percent_false_positives() {
        let n = 100_000;
        let mut bloom = Bloom::with_capacity(n);
        for i in 0..n {
            bloom.insert(format!("present-{i}").as_bytes());
        }
        assert!((0..n).all(|i| bloom.may_contain(format!("present-{i}").as_bytes())));
        let fp = (0..n)
            .filter(|i| bloom.may_contain(format!("absent-{i}").as_bytes()))
            .count();
        let rate = fp as f64 / n as f64;
        assert!((0.005..=0.02).contains(&rate), "false-positive rate {rate}");
    }

    #[test]
    fn encode_round_trip() {
        let mut bloom = Bloom::with_capacity(10);
        bloom.insert(b"a");
        let decoded = Bloom::decode(&bloom.encode()).unwrap();
        assert_eq!(decoded, bloom);
        assert!(decoded.may_contain(b"a"));
        assert!(Bloom::decode(&[]).is_none());
    }
}
