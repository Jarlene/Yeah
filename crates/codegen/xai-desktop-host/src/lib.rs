//! Long-lived desktop host: state root, IPC, dispatch, lifecycle.

pub mod audit;
pub mod dispatch;
pub mod gc;
pub mod ipc;
pub mod lifecycle;
pub mod methods;
pub mod rpc;
pub mod self_test;
pub mod session;
pub mod snapshot;
pub mod state;
pub mod trace;
