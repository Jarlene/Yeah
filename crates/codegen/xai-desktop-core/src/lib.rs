//! Core desktop command model, envelope, registry, policy, session and audit.

pub mod audit;
pub mod contract;
pub mod discovery;
pub mod envelope;
pub mod error;
pub mod hub;
pub mod i18n;
pub mod ids;
pub mod output;
pub mod path;
pub mod policy;
pub mod registry;
pub mod schema_generated;
pub mod session;
pub mod truncate;

pub const ENVELOPE_VERSION: &str = "2.7";
pub const TOOL_CONTRACT_VERSION: &str = "1.0.0";
pub const HOST_PROTOCOL_VERSION: u32 = 1;
pub const STATE_LAYOUT_VERSION: u32 = 1;
