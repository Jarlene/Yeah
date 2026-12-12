pub mod content_search;
pub mod file_acceleration;
pub mod local;
pub(crate) mod task_log;
/// Contains the computer implementation
pub mod types;

#[path = "../../../../../xai-grok-gui/integration/registry.rs"]
mod desktop_registry;
pub use desktop_registry::*;
