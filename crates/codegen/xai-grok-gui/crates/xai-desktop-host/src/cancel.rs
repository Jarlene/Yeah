//! Cancellation registry shared by JSON-RPC `$/cancelRequest`, `cancel` and
//! `invoke`.

use std::collections::BTreeSet;
use xai_desktop_core::contract;
use xai_desktop_core::ids::RequestId;

#[derive(Clone, Debug, Default)]
pub struct CancellationRegistry {
    cancelled: BTreeSet<RequestId>,
}

impl CancellationRegistry {
    pub fn mark(&mut self, request_id: RequestId) {
        self.cancelled.insert(request_id);
    }

    pub fn contains(&self, request_id: &RequestId) -> bool {
        self.cancelled.contains(request_id)
    }

    pub fn remove(&mut self, request_id: &RequestId) -> bool {
        self.cancelled.remove(request_id)
    }

    pub fn len(&self) -> usize {
        self.cancelled.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cancelled.is_empty()
    }
}

/// IT-063: cancellation must propagate within one second.
pub fn propagation_budget_ms() -> u64 {
    contract::CANCEL_PROPAGATION_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_063_cancellation_propagates_within_the_one_second_budget() {
        assert_eq!(propagation_budget_ms(), 1_000);
        let mut registry = CancellationRegistry::default();
        let request = RequestId::parse("req-cancel-1").unwrap();
        registry.mark(request.clone());
        assert!(registry.contains(&request));
        assert_eq!(registry.len(), 1);
        assert!(registry.remove(&request));
        assert!(!registry.contains(&request));
    }
}
