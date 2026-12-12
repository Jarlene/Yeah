//! Notification Center access through the vendored helper.

use serde_json::Value;
use xai_desktop_platform::traits::PlatformError;

use crate::helper::Helper;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub app: String,
    pub title: String,
    pub body: String,
}

pub fn list() -> Result<Vec<Notification>, PlatformError> {
    let data = Helper::default().data(&["list-notifications"], None)?;
    Ok(parse(&data))
}

fn parse(data: &Value) -> Vec<Notification> {
    let array = data
        .as_array()
        .cloned()
        .or_else(|| data.get("notifications").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    array
        .iter()
        .map(|item| Notification {
            app: item
                .get("app")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            title: item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            body: item
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_notification_list() {
        let data =
            serde_json::json!({"notifications": [{"app": "Mail", "title": "Hi", "body": "x"}]});
        assert_eq!(parse(&data)[0].app, "Mail");
    }

    // IT-132: notification access is matrix-driven: either real notifications
    // or a structured unsupported/permission error, never a panic.
    #[test]
    fn it_132_notifications_are_structured() {
        if !cfg!(target_os = "macos") {
            return;
        }
        match list() {
            Ok(items) => eprintln!("IT-132 notification count={}", items.len()),
            Err(PlatformError::PermissionDenied(reason)) => {
                eprintln!("IT-132 notifications denied: {reason}")
            }
            Err(PlatformError::NotSupported(reason)) => {
                eprintln!("IT-132 notifications unsupported: {reason}")
            }
            Err(other) => panic!("notifications must fail structurally: {other:?}"),
        }
    }
}
