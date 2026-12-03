//! Long-lived desktop host: state root, IPC, dispatch, lifecycle.

pub mod artifacts;
pub mod audit;
pub mod cancel;
pub mod dispatch;
pub mod gc;
pub mod handlers;
pub mod idempotency;
pub mod invoke;
pub mod ipc;
pub mod lifecycle;
pub mod methods;
pub mod observability;
pub mod rpc;
pub mod scheduler;
pub mod self_test;
pub mod session;
pub mod snapshot;
pub mod state;
pub mod trace;
pub mod version;
