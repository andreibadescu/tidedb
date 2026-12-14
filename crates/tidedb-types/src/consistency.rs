use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// How many replicas must answer before a request succeeds.
///
/// With N replicas: `one` needs 1, `quorum` needs a majority (N/2 + 1), `all` needs N.
/// When reads and writes both use `quorum`, any read group overlaps any write group in at
/// least one replica (R + W > N), so a read sees the latest acknowledged write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Consistency {
    One,
    #[default]
    Quorum,
    All,
}

impl Consistency {
    pub const ALLOWED: &'static str = "one, quorum, all";

    /// Number of replicas that must answer when a key has `n` replicas.
    pub fn required(self, n: usize) -> usize {
        match self {
            Consistency::One => 1.min(n),
            Consistency::Quorum => n / 2 + 1,
            Consistency::All => n,
        }
    }
}

impl fmt::Display for Consistency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Consistency::One => "one",
            Consistency::Quorum => "quorum",
            Consistency::All => "all",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid consistency level {0:?}; allowed values are: one, quorum, all")]
pub struct ParseConsistencyError(pub String);

impl FromStr for Consistency {
    type Err = ParseConsistencyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "one" => Ok(Consistency::One),
            "quorum" => Ok(Consistency::Quorum),
            "all" => Ok(Consistency::All),
            _ => Err(ParseConsistencyError(s.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_replicas() {
        assert_eq!(
            [Consistency::One, Consistency::Quorum, Consistency::All].map(|c| c.required(3)),
            [1, 2, 3]
        );
        assert_eq!(Consistency::Quorum.required(5), 3);
        assert_eq!(Consistency::Quorum.required(1), 1);
        assert_eq!(Consistency::Quorum.required(2), 2);
    }

    #[test]
    fn parse() {
        assert_eq!(
            "QUORUM".parse::<Consistency>().unwrap(),
            Consistency::Quorum
        );
        let err = "two".parse::<Consistency>().unwrap_err();
        assert!(err.to_string().contains("one, quorum, all"), "{err}");
    }
}
