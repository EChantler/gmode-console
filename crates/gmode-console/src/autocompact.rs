//! When to compact an idle conversation: shortly before its prompt cache expires. Compacting then reads the history
//! from the cache and leaves a summary, so a later prompt doesn't write the whole history to the cache again.

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// The smallest context compacted when nothing says otherwise, in tokens. Compacting costs a request that writes the
/// summary, which a small conversation wouldn't earn back.
pub const DEFAULT_ABOVE: u64 = 100_000;
/// The longest before the cache expires that a compaction starts, in seconds; a fifth of a short lifetime.
const MARGIN: u64 = 5 * 60;
/// With fewer seconds than this left the request might arrive too late, and cost what it was meant to save.
const LATEST: u64 = 10;

/// The conversation's prompt cache, as far as gmode can tell. Times are seconds since 1970, by the wall clock, which
/// goes on while the computer sleeps, as the cache's lifetime does.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheClock {
    /// When the conversation's latest message used the cache.
    used: Option<u64>,
    /// How long the cache lasts after a use: what the latest message that wrote to it chose.
    ttl: Option<u64>,
    /// A compaction was started since the last prompt.
    spent: bool,
}

impl CacheClock {
    /// A message of the conversation came at `at`; `ttl` is the lifetime of what it wrote to the cache, if it did.
    pub fn used(&mut self, at: u64, ttl: Option<u64>) {
        self.used = Some(at);
        self.ttl = ttl.or(self.ttl);
    }

    /// A prompt went to claude: the conversation may be compacted again once it's idle.
    pub fn rearm(&mut self) {
        self.spent = false;
    }

    /// A compaction is starting: no other until the next prompt.
    pub fn spend(&mut self) {
        self.spent = true;
    }

    /// The seconds left in the cache when it's time, at `now`, to compact a conversation of `tokens`; None while
    /// it's too early or too late, below `above` tokens (0: never), or already done.
    pub fn due(&self, now: u64, tokens: Option<u64>, above: u64) -> Option<u64> {
        if above == 0 || self.spent || tokens? < above {
            return None;
        }
        let ttl = self.ttl?;
        let left = (self.used? + ttl).checked_sub(now)?;
        (LATEST..=MARGIN.min(ttl / 5))
            .contains(&left)
            .then_some(left)
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock(ttl: u64) -> CacheClock {
        let mut c = CacheClock::default();
        c.used(1000, Some(ttl));
        c
    }

    #[test]
    fn due_shortly_before_the_cache_expires() {
        let big = Some(200_000);
        // an hour's cache: in its last five minutes
        let hour = clock(3600);
        assert_eq!(hour.due(1000 + 3299, big, 100_000), None);
        assert_eq!(hour.due(1000 + 3300, big, 100_000), Some(300));
        assert_eq!(hour.due(1000 + 3590, big, 100_000), Some(10));
        // too late, and long expired (the computer slept)
        assert_eq!(hour.due(1000 + 3591, big, 100_000), None);
        assert_eq!(hour.due(1000 + 90_000, big, 100_000), None);
        // five minutes': in its last one
        let short = clock(300);
        assert_eq!(short.due(1000 + 239, big, 100_000), None);
        assert_eq!(short.due(1000 + 240, big, 100_000), Some(60));
    }

    #[test]
    fn not_for_small_unknown_or_already_compacted_conversations() {
        let mut c = clock(3600);
        let at = 1000 + 3400;
        assert_eq!(c.due(at, Some(99_999), 100_000), None);
        assert_eq!(c.due(at, None, 100_000), None);
        assert_eq!(c.due(at, Some(500_000), 0), None);
        c.spend();
        assert_eq!(c.due(at, Some(500_000), 100_000), None);
        c.rearm();
        assert_eq!(c.due(at, Some(500_000), 100_000), Some(200));
        // a message that only read the cache keeps its lifetime
        c.used(2000, None);
        assert_eq!(c.due(2000 + 3400, Some(500_000), 100_000), Some(200));
        // no lifetime seen yet
        let mut unknown = CacheClock::default();
        unknown.used(1000, None);
        assert_eq!(unknown.due(at, Some(500_000), 100_000), None);
    }
}
