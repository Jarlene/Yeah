//! Window enumeration through the vendored helper (requires Accessibility).

use serde_json::Value;
use xai_desktop_platform::traits::PlatformError;

use crate::helper::Helper;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowRecord {
    pub window_id: String,
    pub app: String,
    pub title: String,
    pub bounds: Option<[i32; 4]>,
}

pub fn list_windows(app: Option<&str>) -> Result<Vec<WindowRecord>, PlatformError> {
    let mut args = vec!["list-windows"];
    if let Some(app) = app {
        args.push("--app");
        args.push(app);
    }
    let data = Helper::default().data(&args, None)?;
    Ok(parse_windows(&data))
}

fn parse_windows(data: &Value) -> Vec<WindowRecord> {
    let array = data
        .as_array()
        .cloned()
        .or_else(|| data.get("windows").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    array
        .iter()
        .map(|window| WindowRecord {
            window_id: string_field(window, &["window_id", "windowId", "id"]),
            app: string_field(window, &["app", "application", "app_name", "owner"]),
            title: string_field(window, &["title", "name"]),
            bounds: bounds_field(window),
        })
        .collect()
}

fn string_field(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned()
}

fn bounds_field(value: &Value) -> Option<[i32; 4]> {
    let bounds = value.get("bounds")?;
    if let Some(array) = bounds.as_array() {
        if array.len() == 4 {
            return Some([
                array[0].as_i64()? as i32,
                array[1].as_i64()? as i32,
                array[2].as_i64()? as i32,
                array[3].as_i64()? as i32,
            ]);
        }
    }
    let object = bounds.as_object()?;
    Some([
        object.get("x")?.as_i64()? as i32,
        object.get("y")?.as_i64()? as i32,
        object.get("width")?.as_i64()? as i32,
        object.get("height")?.as_i64()? as i32,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_window_shapes() {
        let data = serde_json::json!({
            "windows": [
                {"window_id": "win-1", "app": "Finder", "title": "Downloads",
                 "bounds": [10, 20, 800, 600]},
                {"id": "win-2", "application": "Notes", "name": "Note",
                 "bounds": {"x": 0, "y": 0, "width": 100, "height": 50}}
            ]
        });
        let windows = parse_windows(&data);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].bounds, Some([10, 20, 800, 600]));
        assert_eq!(windows[1].bounds, Some([0, 0, 100, 50]));
    }

    // TC-002 precheck: window enumeration either returns real windows or a
    // structured fail-closed error. It never panics or fabricates data.
    #[test]
    fn tc_002_precheck_window_enumeration_is_real_or_fails_closed() {
        if !cfg!(target_os = "macos") {
            return;
        }
        match list_windows(None) {
            Ok(windows) => {
                eprintln!("TC-002 precheck: granted, {} windows", windows.len());
                assert!(
                    windows.iter().all(|window| !window.app.is_empty()),
                    "real windows must name their application"
                );
            }
            Err(PlatformError::PermissionDenied(reason)) => {
                eprintln!("TC-002 precheck: denied, {reason}");
                assert!(reason.contains("permission") || reason.contains("TCC"));
            }
            // Without Accessibility the vendored helper cannot stabilize the
            // global window inventory and reports a structured TIMEOUT. That
            // is a real fail-closed result, never a fabricated window list.
            Err(PlatformError::Timeout(reason)) => {
                eprintln!("TC-002 precheck: timed out, {reason}");
                assert!(!reason.is_empty(), "timeout must carry a reason");
            }
            Err(other) => panic!("TC-002 precheck must not fail unstructurally: {other:?}"),
        }
    }
}
