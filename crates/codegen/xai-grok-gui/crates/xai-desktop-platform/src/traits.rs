//! Platform backend trait and capability model.

use serde::{Deserialize, Serialize};
use xai_desktop_core::registry::Platform;
use xai_desktop_core::session::RefEntry;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Observe,
    Act,
    Headed,
    Launch,
    Screenshot,
    Clipboard,
    Session,
    Sandbox,
    Notifications,
    SystemSurface,
    Batch,
    Accessibility,
    ScreenCapture,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlatformError {
    NotSupported(&'static str),
    PermissionDenied(&'static str),
    AppNotFound(String),
    WindowNotFound(String),
    ElementNotFound(String),
    Unresponsive(String),
    Timeout(&'static str),
    Internal(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub name: String,
    pub bundle_id: Option<String>,
    pub pid: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub window_id: String,
    pub app: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub snapshot_id: String,
    pub refs: Vec<(String, RefEntry)>,
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Screenshot {
    pub width: u32,
    pub height: u32,
    pub png_sha256: String,
    pub artifact_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticAction {
    Click {
        app: String,
        window_id: String,
    },
    FocusElement {
        app: Option<String>,
        reference: String,
    },
    Type {
        app: String,
        text: String,
    },
    SetValue {
        app: String,
        window_id: String,
        value: String,
    },
    Press {
        key: String,
    },
    Select {
        reference: String,
        value: String,
    },
    Toggle {
        reference: String,
    },
    Scroll {
        app: Option<String>,
        window_id: Option<String>,
        reference: Option<String>,
        direction: String,
        amount: u32,
    },
    ScrollTo {
        reference: String,
    },
    FocusWindow {
        window_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActResult {
    pub delivered: bool,
    pub verified: bool,
    pub evidence: Option<String>,
}

pub trait PlatformBackend: Send + Sync {
    fn platform(&self) -> Platform;
    fn variant(&self) -> &'static str;
    fn observe(
        &self,
        app: Option<&str>,
        window_id: Option<&str>,
    ) -> Result<Observation, PlatformError>;
    fn act(&self, action: &SemanticAction) -> Result<ActResult, PlatformError>;
    fn screenshot(&self, artifact_path: Option<&str>) -> Result<Screenshot, PlatformError>;
    fn launch(&self, app: &str) -> Result<AppInfo, PlatformError>;
    fn list_windows(&self) -> Result<Vec<WindowInfo>, PlatformError>;
    fn clipboard_get(&self) -> Result<String, PlatformError>;
    fn clipboard_set(&self, value: &str) -> Result<(), PlatformError>;
}
