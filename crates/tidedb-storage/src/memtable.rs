//! The memtable: recent writes, sorted in memory by `(token, key)`.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use tidedb_types::{Record, Timestamp};

use crate::token;

type Entry = (Timestamp, Option<Vec<u8>>);

#[derive(Debug, Default)]
pub struct Memtable {
    map: RwLock<BTreeMap<(u64, Vec<u8>), Entry>>,
    size: AtomicUsize,
}

impl Memtable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores the record unless the memtable already holds a version with a higher or equal timestamp.
    pub fn insert(&self, record: Record) {
        let size = record.approx_size();
        let mut map = self.map.write().unwrap();
        let key = (token(&record.key), record.key);
        match map.get(&key) {
            Some((ts, _)) if *ts >= record.ts => {}
            _ => {
                map.insert(key, (record.ts, record.value));
                self.size.fetch_add(size, Ordering::Relaxed);
            }
        }
    }

    pub fn get(&self, token: u64, key: &[u8]) -> Option<Record> {
        let map = self.map.read().unwrap();
        map.get(&(token, key.to_vec())).map(|(ts, value)| Record {
            key: key.to_vec(),
            ts: *ts,
            value: value.clone(),
        })
    }

    pub fn contains(&self, token: u64, key: &[u8]) -> bool {
        self.map
            .read()
            .unwrap()
            .contains_key(&(token, key.to_vec()))
    }

    /// Approximate bytes held, used to decide when to flush.
    pub fn approx_size(&self) -> usize {
        self.size.load(Ordering::Relaxed)
    }

    pub fn len(&self) -> usize {
        self.map.read().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.read().unwrap().is_empty()
    }

    /// All records in `(token, key)` order.
    pub fn records(&self) -> Vec<Record> {
        self.range(0, u64::MAX)
    }

    /// Records whose token is in the inclusive interval `[lo, hi]`, in order.
    pub fn range(&self, lo: u64, hi: u64) -> Vec<Record> {
        let map = self.map.read().unwrap();
        let upper = match hi.checked_add(1) {
            Some(next) => Bound::Excluded((next, Vec::new())),
            None => Bound::Unbounded,
        };
        map.range((Bound::Included((lo, Vec::new())), upper))
            .map(|((_, key), (ts, value))| Record {
                key: key.clone(),
                ts: *ts,
                value: value.clone(),
            })
            .collect()
    }

    /// Records after the position `(lo, after)` with a token up to `hi`, in order: at most
    /// `limit` of them, stopping once their keys and values hold `max_bytes`. Also returns
    /// whether it stopped before the end of the interval.
    pub fn range_after(
        &self,
        lo: u64,
        after: &[u8],
        hi: u64,
        limit: usize,
        max_bytes: usize,
    ) -> (Vec<Record>, bool) {
        let map = self.map.read().unwrap();
        let upper = match hi.checked_add(1) {
            Some(next) => Bound::Excluded((next, Vec::new())),
            None => Bound::Unbounded,
        };
        let mut entries = map.range((Bound::Excluded((lo, after.to_vec())), upper));
        let (mut out, mut bytes) = (Vec::new(), 0usize);
        while out.len() < limit && bytes < max_bytes {
            let Some(((_, key), (ts, value))) = entries.next() else {
                return (out, false);
            };
            bytes += key.len() + value.as_ref().map_or(0, Vec::len);
            out.push(Record {
                key: key.clone(),
                ts: *ts,
                value: value.clone(),
            });
        }
        let cut = entries.next().is_some();
        (out, cut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(n: u64) -> Timestamp {
        Timestamp::new(n, 0, 0)
    }

    #[test]
    fn out_of_order_writes_keep_the_newest() {
        let m = Memtable::new();
        m.insert(Record::put("k", "new", ts(20)));
        m.insert(Record::put("k", "old", ts(10)));
        assert_eq!(m.get(token(b"k"), b"k").unwrap().value.unwrap(), b"new");
    }

    #[test]
    fn newer_write_replaces_older() {
        let m = Memtable::new();
        m.insert(Record::put("k", "old", ts(10)));
        m.insert(Record::put("k", "new", ts(20)));
        assert_eq!(m.get(token(b"k"), b"k").unwrap().value.unwrap(), b"new");
    }

    #[test]
    fn tombstones_hide_older_and_yield_to_newer() {
        let m = Memtable::new();
        m.insert(Record::put("k", "v", ts(10)));
        m.insert(Record::tombstone("k", ts(20)));
        let r = m.get(token(b"k"), b"k").unwrap();
        assert!(r.is_tombstone());
        assert_eq!(r.ts, ts(20));
        m.insert(Record::put("k", "again", ts(30)));
        assert_eq!(m.get(token(b"k"), b"k").unwrap().value.unwrap(), b"again");
    }

    #[test]
    fn records_are_sorted_by_token() {
        let m = Memtable::new();
        for i in 0..100 {
            m.insert(Record::put(format!("key{i}"), "v", ts(1)));
        }
        let tokens: Vec<u64> = m.records().iter().map(|r| token(&r.key)).collect();
        assert!(tokens.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(tokens.len(), 100);
        let mid = tokens[50];
        assert!(m.range(mid, u64::MAX).iter().all(|r| token(&r.key) >= mid));
        assert_eq!(m.range(mid, u64::MAX).len(), 50);
    }
}
