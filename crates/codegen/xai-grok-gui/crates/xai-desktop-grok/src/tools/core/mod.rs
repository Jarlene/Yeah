//! The 15 resident desktop tools, grouped by capability.

pub mod interact;
pub mod observe;
pub mod registry;

pub use crate::core_tools::{core_names, core_tools, CoreTool};
pub use registry::CoreRegistry;
