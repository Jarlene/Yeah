//! Native macOS helper: applications, windows, observation, capture,
//! lifecycle, semantic actions, TCC and system surfaces.
//!
//! Every operating-system call is real. When macOS denies a TCC permission the
//! module returns a structured [`PlatformError`] and the caller fails closed;
//! there is no simulated success path.

pub mod actions;
pub mod apps;
pub mod capture;
pub mod helper;
pub mod image;
pub mod input;
pub mod lifecycle;
pub mod notifications;
pub mod observer;
pub mod pasteboard;
pub mod permissions;
pub mod system_surface;
pub mod tcc;
pub mod window_observer;
pub mod windows;

pub use helper::{default_helper, Helper};
