//! In-process invocation scheduling.
//!
//! The host accepts at most `MAX_CONCURRENCY` calls at a time and rejects the
//! next call immediately instead of queueing it (AC-007-4 / IT-061).

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scheduler {
    inflight: usize,
    limit: usize,
}

impl Scheduler {
    pub fn new(limit: usize) -> Self {
        Self {
            inflight: 0,
            limit: limit.max(1),
        }
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    pub fn inflight(&self) -> usize {
        self.inflight
    }

    pub fn has_capacity(&self) -> bool {
        self.inflight < self.limit
    }

    /// Returns `true` when the caller acquired a slot. A saturated scheduler
    /// never queues: it returns `false` immediately so the caller can emit
    /// `CONCURRENCY_LIMIT` within the contract budget.
    pub fn try_enter(&mut self) -> bool {
        if !self.has_capacity() {
            return false;
        }
        self.inflight += 1;
        true
    }

    pub fn leave(&mut self) {
        self.inflight = self.inflight.saturating_sub(1);
    }

    /// Test seam used by the dispatcher integration tests.
    pub fn set_inflight_for_test(&mut self, inflight: usize) {
        self.inflight = inflight;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use xai_desktop_core::contract;

    // IT-061: the ninth concurrent call is rejected immediately; no queueing.
    #[test]
    fn it_061_scheduler_rejects_the_ninth_call_without_queueing() {
        let mut scheduler = Scheduler::new(contract::MAX_CONCURRENCY);
        for _ in 0..contract::MAX_CONCURRENCY {
            assert!(scheduler.try_enter());
        }
        let started = Instant::now();
        assert!(!scheduler.try_enter());
        assert!(
            started.elapsed().as_millis() < contract::CONCURRENCY_REJECT_MS as u128,
            "rejection took {:?}",
            started.elapsed()
        );
        scheduler.leave();
        assert!(scheduler.try_enter());
    }
}
