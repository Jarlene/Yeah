//! Fixtures, mock platform, fault injection and host test harness.

pub mod fixtures;
pub mod mock;

#[cfg(test)]
#[path = "../golden/mod.rs"]
mod golden_guard;
