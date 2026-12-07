//! Hybrid logical clocks.
//!
//! Offline-first editing needs timestamps that (a) order edits made on one
//! device, (b) order edits made on different devices, and (c) never let a
//! device with a wrong wall clock produce an order that breaks the merge.
//!
//! A Hybrid Logical Clock gives exactly that: a wall-clock reading with a
//! counter that is bumped on every local event, plus the actor id, so two
//! events that share a wall-clock millisecond still have a stable order.

use serde::{Deserialize, Serialize};

/// The length of an actor id in bytes.
pub const ACTOR_LEN: usize = 16;

/// A hybrid logical timestamp.
///
/// Ordering is lexicographic over `(wall_time, counter, actor)`, which makes
/// the comparison total: two distinct events never compare equal, so a merge
/// always picks the same winner on every replica.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Hlc {
    /// Milliseconds since the Unix epoch, from the local wall clock.
    pub wall_time: u64,
    /// Counter bumped for every event within the same millisecond.
    pub counter: u16,
    /// Stable id of the device that produced the event.
    pub actor: [u8; ACTOR_LEN],
}

impl Hlc {
    /// The smallest possible timestamp, used as a merge baseline.
    pub const ZERO: Hlc = Hlc {
        wall_time: 0,
        counter: 0,
        actor: [0; ACTOR_LEN],
    };

    /// Build a timestamp from its parts.
    pub const fn new(wall_time: u64, counter: u16, actor: [u8; ACTOR_LEN]) -> Self {
        Self {
            wall_time,
            counter,
            actor,
        }
    }

    /// A timestamp for an event happening now on this device.
    pub fn now(actor: [u8; ACTOR_LEN]) -> Self {
        Self {
            wall_time: now_millis(),
            counter: 0,
            actor,
        }
    }

    /// The next local event, strictly after `self`.
    pub fn tick(&self) -> Self {
        if self.wall_time >= now_millis() {
            Self {
                wall_time: self.wall_time,
                counter: self.counter.saturating_add(1),
                actor: self.actor,
            }
        } else {
            Self {
                wall_time: now_millis(),
                counter: 0,
                actor: self.actor,
            }
        }
    }

    /// Absorb a timestamp received from another device.
    ///
    /// The local clock is pulled forward so that the next local event is
    /// strictly newer than `remote`. This is the "receive" half of a hybrid
    /// logical clock and is what keeps causality intact across a sync.
    pub fn update(&mut self, remote: &Hlc) {
        let wall = now_millis();
        let next = std::cmp::max(std::cmp::max(wall, self.wall_time), remote.wall_time);
        let counter = if next == self.wall_time && next == remote.wall_time {
            std::cmp::max(self.counter, remote.counter).saturating_add(1)
        } else if next == self.wall_time {
            self.counter.saturating_add(1)
        } else if next == remote.wall_time {
            remote.counter.saturating_add(1)
        } else {
            0
        };
        self.wall_time = next;
        self.counter = counter;
    }
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: [u8; ACTOR_LEN] = [1; ACTOR_LEN];
    const B: [u8; ACTOR_LEN] = [2; ACTOR_LEN];

    #[test]
    fn local_events_are_strictly_increasing() {
        let mut ts = Hlc::now(A);
        for _ in 0..100 {
            let next = ts.tick();
            assert!(next > ts);
            ts = next;
        }
    }

    #[test]
    fn receiving_a_future_timestamp_pulls_the_clock_forward() {
        let mut local = Hlc::new(1_000, 0, A);
        let remote = Hlc::new(9_000_000_000, 0, B);
        local.update(&remote);
        assert!(local.wall_time >= remote.wall_time);
        assert!(local.tick() > remote);
    }

    #[test]
    fn ordering_is_total_across_actors() {
        let a = Hlc::new(100, 0, A);
        let b = Hlc::new(100, 0, B);
        assert!(a < b);
        assert!(b > a);
        assert_ne!(a, b);
    }
}
