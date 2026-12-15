//! Polling window observer used when no AX notification stream is available.

use std::time::{Duration, Instant};

use xai_desktop_platform::traits::PlatformError;

use crate::windows::{list_windows, WindowRecord};

#[derive(Clone, Debug)]
pub struct WindowObserver {
    pub app: Option<String>,
    pub poll: Duration,
    pub timeout: Duration,
}

impl WindowObserver {
    pub fn new(app: Option<&str>) -> Self {
        Self {
            app: app.map(str::to_owned),
            poll: Duration::from_millis(200),
            timeout: Duration::from_secs(10),
        }
    }

    pub fn wait_for_window(&self) -> Result<WindowRecord, PlatformError> {
        let deadline = Instant::now() + self.timeout;
        loop {
            let mut windows = list_windows(self.app.as_deref())?;
            if let Some(window) = windows.drain(..).next() {
                return Ok(window);
            }
            if Instant::now() >= deadline {
                return Err(PlatformError::Timeout("window did not appear"));
            }
            std::thread::sleep(self.poll);
        }
    }

    pub fn wait_until_gone(&self, window_id: &str) -> Result<(), PlatformError> {
        let deadline = Instant::now() + self.timeout;
        loop {
            let windows = list_windows(self.app.as_deref())?;
            if !windows.iter().any(|window| window.window_id == window_id) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(PlatformError::Timeout("window did not disappear"));
            }
            std::thread::sleep(self.poll);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // TC-002 precheck: the observer either returns a real window or surfaces
    // the permission denial immediately; it never waits out the timeout on a
    // denied AX API and never fabricates a window.
    #[test]
    fn tc_002_precheck_observer_fails_closed_fast() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let mut observer = WindowObserver::new(Some("Finder"));
        observer.timeout = Duration::from_millis(400);
        let started = Instant::now();
        match observer.wait_for_window() {
            Ok(window) => {
                assert!(!window.app.is_empty());
                eprintln!("TC-002 precheck: window {}", window.window_id);
            }
            Err(PlatformError::PermissionDenied(reason)) => {
                eprintln!("TC-002 precheck denied: {reason}");
                assert!(started.elapsed() < Duration::from_secs(2));
            }
            Err(other) => panic!("unexpected observer error: {other:?}"),
        }
    }
}
