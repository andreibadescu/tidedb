use serde::{Deserialize, Serialize};

use crate::Timestamp;

/// Largest allowed key: 1 KiB.
pub const MAX_KEY_LEN: usize = 1024;
/// Largest allowed value: 1 MiB.
pub const MAX_VALUE_LEN: usize = 1024 * 1024;

/// One version of a key: a value, or a tombstone (a delete marker), and its timestamp.
///
/// Deletes are stored as tombstones instead of removing data, so that an older value
/// arriving late on some replica cannot bring a deleted key back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub key: Vec<u8>,
    pub ts: Timestamp,
    /// `None` is a tombstone.
    pub value: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error("key must not be empty")]
    EmptyKey,
    #[error("key is {0} bytes; the maximum is {MAX_KEY_LEN}")]
    KeyTooLarge(usize),
    #[error("value is {0} bytes; the maximum is {MAX_VALUE_LEN}")]
    ValueTooLarge(usize),
}

impl Record {
    pub fn put(key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>, ts: Timestamp) -> Self {
        Self {
            key: key.into(),
            ts,
            value: Some(value.into()),
        }
    }

    pub fn tombstone(key: impl Into<Vec<u8>>, ts: Timestamp) -> Self {
        Self {
            key: key.into(),
            ts,
            value: None,
        }
    }

    pub fn is_tombstone(&self) -> bool {
        self.value.is_none()
    }

    /// Checks the key and value size limits.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_key(&self.key)?;
        match &self.value {
            Some(v) if v.len() > MAX_VALUE_LEN => Err(ValidationError::ValueTooLarge(v.len())),
            _ => Ok(()),
        }
    }

    /// Approximate memory footprint, used to decide when to flush the memtable.
    pub fn approx_size(&self) -> usize {
        self.key.len() + self.value.as_ref().map_or(0, Vec::len) + 48
    }

    /// Returns whichever of the two versions has the higher timestamp.
    pub fn newest(a: Option<Record>, b: Option<Record>) -> Option<Record> {
        match (a, b) {
            (Some(a), Some(b)) => Some(if b.ts > a.ts { b } else { a }),
            (a, b) => a.or(b),
        }
    }
}

/// Checks a key on its own, before a value is involved.
pub fn validate_key(key: &[u8]) -> Result<(), ValidationError> {
    match key.len() {
        0 => Err(ValidationError::EmptyKey),
        n if n > MAX_KEY_LEN => Err(ValidationError::KeyTooLarge(n)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_limits() {
        let ts = Timestamp::new(1, 0, 0);
        assert!(
            Record::put("k", vec![0; MAX_VALUE_LEN], ts)
                .validate()
                .is_ok()
        );
        assert!(
            Record::put(vec![b'k'; MAX_KEY_LEN], "v", ts)
                .validate()
                .is_ok()
        );
        assert_eq!(
            Record::put("", "v", ts).validate(),
            Err(ValidationError::EmptyKey)
        );
        assert_eq!(
            Record::put(vec![b'k'; MAX_KEY_LEN + 1], "v", ts).validate(),
            Err(ValidationError::KeyTooLarge(MAX_KEY_LEN + 1))
        );
        assert_eq!(
            Record::put("k", vec![0; MAX_VALUE_LEN + 1], ts).validate(),
            Err(ValidationError::ValueTooLarge(MAX_VALUE_LEN + 1))
        );
        assert!(Record::tombstone("k", ts).validate().is_ok());
    }

    #[test]
    fn newest_picks_highest_timestamp() {
        let old = Record::put("k", "old", Timestamp::new(1, 0, 0));
        let new = Record::tombstone("k", Timestamp::new(2, 0, 0));
        assert_eq!(
            Record::newest(Some(old.clone()), Some(new.clone())),
            Some(new.clone())
        );
        assert_eq!(
            Record::newest(Some(new.clone()), Some(old.clone())),
            Some(new)
        );
        assert_eq!(Record::newest(None, Some(old.clone())), Some(old));
        assert_eq!(Record::newest(None, None), None);
    }
}
