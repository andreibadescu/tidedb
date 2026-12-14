//! Hybrid logical clock (HLC).
//!
//! In plain words: wall-clock time plus a counter. It never goes backwards even if the
//! system clock does, and it jumps forward whenever it sees a newer timestamp from another
//! node, so a write that causally follows another always gets a higher timestamp.
//! See Kulkarni et al., "Logical Physical Clocks and Consistent Snapshots" (2014).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::Timestamp;

/// A source of wall-clock milliseconds. Tests inject a [`ManualClock`].
pub trait Clock: Send + Sync + 'static {
    fn now_ms(&self) -> u64;
}

/// The operating system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// A clock that only moves when told to. Used to simulate clock skew in tests.
#[derive(Debug, Default)]
pub struct ManualClock(AtomicU64);

impl ManualClock {
    pub fn new(ms: u64) -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(ms)))
    }
    pub fn set(&self, ms: u64) {
        self.0.store(ms, Ordering::SeqCst);
    }
    pub fn advance(&self, ms: u64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

impl<C: Clock + ?Sized> Clock for Arc<C> {
    fn now_ms(&self) -> u64 {
        (**self).now_ms()
    }
}

/// A hybrid logical clock owned by one node.
pub struct Hlc {
    node: u32,
    clock: Arc<dyn Clock>,
    max_drift_ms: u64,
    /// Last issued or observed (wall_ms, logical).
    state: Mutex<(u64, u32)>,
}

impl std::fmt::Debug for Hlc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hlc")
            .field("node", &self.node)
            .field("state", &self.state)
            .finish()
    }
}

impl Hlc {
    pub fn new(node: u32, clock: Arc<dyn Clock>, max_drift_ms: u64) -> Self {
        Self {
            node,
            clock,
            max_drift_ms,
            state: Mutex::new((0, 0)),
        }
    }

    /// The node tiebreak this clock writes into every timestamp.
    pub fn node(&self) -> u32 {
        self.node
    }

    /// Wall-clock milliseconds from the underlying clock.
    pub fn wall_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// Issues a timestamp that is higher than every timestamp issued or observed before.
    pub fn now(&self) -> Timestamp {
        let pt = self.clock.now_ms();
        let mut s = self.state.lock().unwrap();
        if pt > s.0 {
            *s = (pt, 0);
        } else if s.1 == u32::MAX {
            *s = (s.0 + 1, 0);
        } else {
            s.1 += 1;
        }
        Timestamp::new(s.0, s.1, self.node)
    }

    /// Moves the clock forward past `remote`, so the next [`Hlc::now`] is higher than it.
    ///
    /// The remote timestamp is always accepted, because replication must stay correct.
    /// Returns how far it was ahead of the local wall clock when that exceeds the allowed
    /// drift, and logs a warning: the operator's signal to fix NTP.
    pub fn observe(&self, remote: Timestamp) -> Option<u64> {
        let pt = self.clock.now_ms();
        let mut s = self.state.lock().unwrap();
        let wall = pt.max(s.0).max(remote.wall_ms);
        let logical = if wall == s.0 && wall == remote.wall_ms {
            s.1.max(remote.logical)
        } else if wall == s.0 {
            s.1
        } else if wall == remote.wall_ms {
            remote.logical
        } else {
            0
        };
        // `now()` increments the logical counter, so storing (wall, logical) is enough to
        // make the next local timestamp strictly greater than `remote`.
        if (wall, logical) > *s {
            *s = (wall, logical);
        }
        drop(s);
        let ahead = remote.wall_ms.saturating_sub(pt);
        (ahead > self.max_drift_ms).then(|| {
            tracing::warn!(
                ahead_ms = ahead,
                max_drift_ms = self.max_drift_ms,
                remote = %remote,
                "received a timestamp far ahead of the local clock; check NTP on all nodes"
            );
            ahead
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hlc(start: u64) -> (Arc<ManualClock>, Hlc) {
        let clock = ManualClock::new(start);
        let hlc = Hlc::new(7, clock.clone(), 60_000);
        (clock, hlc)
    }

    #[test]
    fn timestamps_always_increase() {
        let (clock, hlc) = hlc(1_000);
        let a = hlc.now();
        let b = hlc.now();
        clock.advance(5);
        let c = hlc.now();
        assert!(a < b && b < c);
        assert_eq!(c, Timestamp::new(1_005, 0, 7));
    }

    #[test]
    fn clock_moving_backwards_still_increases() {
        let (clock, hlc) = hlc(1_000_000);
        let first = hlc.now();
        clock.set(1_000_000 - 60_000); // the system clock is set back one minute
        let second = hlc.now();
        assert!(second > first, "{second} should be after {first}");
        assert_eq!(second.wall_ms, first.wall_ms);
    }

    #[test]
    fn observing_a_newer_remote_timestamp_moves_the_clock_forward() {
        let (_clock, hlc) = hlc(1_000);
        let remote = Timestamp::new(5_000, 4, 99);
        assert_eq!(hlc.observe(remote), None);
        let next = hlc.now();
        assert!(next > remote, "{next} should be after {remote}");
    }

    #[test]
    fn observing_an_older_timestamp_changes_nothing() {
        let (_clock, hlc) = hlc(10_000);
        let before = hlc.now();
        hlc.observe(Timestamp::new(1_000, 0, 1));
        let after = hlc.now();
        assert_eq!(after, Timestamp::new(before.wall_ms, before.logical + 1, 7));
    }

    #[test]
    fn warns_about_drift_but_still_accepts() {
        let (_clock, hlc) = hlc(1_000);
        let far_future = Timestamp::new(1_000 + 120_000, 0, 1);
        assert_eq!(hlc.observe(far_future), Some(120_000));
        assert!(hlc.now() > far_future);
        assert_eq!(hlc.observe(Timestamp::new(1_000 + 59_000, 0, 1)), None);
    }

    #[test]
    fn system_clock_is_sane() {
        assert!(SystemClock.now_ms() > 1_700_000_000_000);
    }
}
