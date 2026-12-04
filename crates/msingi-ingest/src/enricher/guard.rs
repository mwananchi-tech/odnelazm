//! When to stop an LLM batch loop early.
//!
//! The summary targets fetch a batch of pending rows, summarise them, and
//! repeat until nothing is pending. A failed call leaves its row pending, so
//! when the provider keeps failing (a daily quota, a rate limit) the next
//! batch is the same rows and the loop never ends. It then hammers the
//! provider, burns the fallback provider's quota, and holds the nightly job
//! until its timeout. The guard stops the loop after a few batches that wrote
//! nothing, or once the target has used its time budget.

use std::time::{Duration, Instant};

/// Batches in a row with nothing written before the loop stops.
pub const MAX_EMPTY_BATCHES: u32 = 3;

/// Why a loop stopped early.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// Several batches in a row wrote nothing: the provider is failing.
    ProviderFailing { batches: u32 },
    /// The target used its time budget; the rest waits for the next run.
    BudgetUsed { minutes: u64 },
}

impl std::fmt::Display for StopReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProviderFailing { batches } => write!(
                f,
                "{batches} batches in a row wrote nothing, so the provider is failing"
            ),
            Self::BudgetUsed { minutes } => {
                write!(
                    f,
                    "used its {minutes} minute budget; the rest stays pending"
                )
            }
        }
    }
}

/// Tracks one target's loop.
#[derive(Debug)]
pub struct BatchGuard {
    started: Instant,
    budget: Option<Duration>,
    empty_batches: u32,
}

impl BatchGuard {
    /// A guard with an optional time budget for the whole target.
    pub fn new(budget: Option<Duration>) -> Self {
        Self::started_at(Instant::now(), budget)
    }

    fn started_at(started: Instant, budget: Option<Duration>) -> Self {
        Self {
            started,
            budget,
            empty_batches: 0,
        }
    }

    /// Record a finished batch and how many summaries it wrote. Returns why
    /// the loop should stop, if it should.
    pub fn after_batch(&mut self, written: u64) -> Option<StopReason> {
        self.after_batch_at(written, Instant::now())
    }

    fn after_batch_at(&mut self, written: u64, now: Instant) -> Option<StopReason> {
        if written == 0 {
            self.empty_batches += 1;
        } else {
            self.empty_batches = 0;
        }
        if self.empty_batches >= MAX_EMPTY_BATCHES {
            return Some(StopReason::ProviderFailing {
                batches: self.empty_batches,
            });
        }
        if let Some(budget) = self.budget
            && now.duration_since(self.started) >= budget
        {
            return Some(StopReason::BudgetUsed {
                minutes: budget.as_secs() / 60,
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_after_consecutive_empty_batches() {
        let start = Instant::now();
        let mut guard = BatchGuard::started_at(start, None);
        assert_eq!(guard.after_batch_at(0, start), None);
        assert_eq!(guard.after_batch_at(0, start), None);
        assert_eq!(
            guard.after_batch_at(0, start),
            Some(StopReason::ProviderFailing { batches: 3 })
        );
    }

    #[test]
    fn a_batch_that_writes_resets_the_count() {
        let start = Instant::now();
        let mut guard = BatchGuard::started_at(start, None);
        guard.after_batch_at(0, start);
        guard.after_batch_at(0, start);
        assert_eq!(guard.after_batch_at(4, start), None);
        assert_eq!(guard.after_batch_at(0, start), None);
        assert_eq!(guard.after_batch_at(0, start), None);
    }

    #[test]
    fn stops_once_the_budget_is_used() {
        let start = Instant::now();
        let mut guard = BatchGuard::started_at(start, Some(Duration::from_secs(40 * 60)));
        assert_eq!(
            guard.after_batch_at(10, start + Duration::from_secs(39 * 60)),
            None
        );
        assert_eq!(
            guard.after_batch_at(10, start + Duration::from_secs(40 * 60)),
            Some(StopReason::BudgetUsed { minutes: 40 })
        );
    }
}
