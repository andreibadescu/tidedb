//! Shared TideDB types used by the storage engine, the node and the CLI.
//!
//! * [`Timestamp`] and [`Hlc`]: the hybrid logical clock that orders every write.
//! * [`Record`]: one version of a key (a value or a tombstone) plus its timestamp.
//! * [`Consistency`]: how many replicas must answer a request.
//! * [`TokenRange`]: an arc of the 64-bit hash ring.
//! * [`api`]: JSON bodies of the public HTTP API.

pub mod api;
mod consistency;
mod hlc;
mod range;
mod record;
mod timestamp;

pub use consistency::{Consistency, ParseConsistencyError};
pub use hlc::{Clock, Hlc, ManualClock, SystemClock};
pub use range::TokenRange;
pub use record::{MAX_KEY_LEN, MAX_VALUE_LEN, Record, ValidationError, validate_key};
pub use timestamp::{ParseTimestampError, Timestamp};
