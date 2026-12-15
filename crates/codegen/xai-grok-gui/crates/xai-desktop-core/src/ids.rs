//! Validated identifier newtypes.
//!
//! Every ID rejects empty strings, control characters, path separators and
//! `.`/`..` segments. IDs persisted below the state root are validated again
//! before path construction.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidId {
    pub kind: &'static str,
    pub reason: &'static str,
}

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {}", self.kind, self.reason)
    }
}

impl std::error::Error for InvalidId {}

fn validate(raw: &str, kind: &'static str, max: usize, charset: Charset) -> Result<(), InvalidId> {
    if raw.is_empty() {
        return Err(InvalidId {
            kind,
            reason: "empty",
        });
    }
    if raw.len() > max {
        return Err(InvalidId {
            kind,
            reason: "too long",
        });
    }
    if raw == "." || raw == ".." {
        return Err(InvalidId {
            kind,
            reason: "dot segment",
        });
    }
    for ch in raw.chars() {
        if ch.is_control() {
            return Err(InvalidId {
                kind,
                reason: "control character",
            });
        }
        if matches!(ch, '/' | '\\' | ':' | '\0') {
            return Err(InvalidId {
                kind,
                reason: "path separator",
            });
        }
        let allowed = match charset {
            Charset::Id => ch.is_ascii_alphanumeric() || ch == '_' || ch == '-',
            Charset::Tool => ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_',
        };
        if !allowed {
            return Err(InvalidId {
                kind,
                reason: "illegal character",
            });
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Charset {
    Id,
    Tool,
}

macro_rules! id_type {
    ($name:ident, $kind:literal, $max:expr, $charset:expr) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn parse(raw: &str) -> Result<Self, InvalidId> {
                validate(raw, $kind, $max, $charset)?;
                Ok(Self(raw.to_owned()))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

id_type!(SessionId, "session id", 64, Charset::Id);
id_type!(AgentId, "agent id", 64, Charset::Id);
id_type!(SnapshotId, "snapshot id", 64, Charset::Id);
id_type!(RequestId, "request id", 128, Charset::Id);
id_type!(GrantId, "grant id", 128, Charset::Id);
id_type!(RefId, "ref id", 512, Charset::Id);

/// Tool names additionally require the `desktop_` prefix.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ToolName(String);

impl ToolName {
    pub fn parse(raw: &str) -> Result<Self, InvalidId> {
        validate(raw, "tool name", 128, Charset::Tool)?;
        if !raw.starts_with("desktop_") {
            return Err(InvalidId {
                kind: "tool name",
                reason: "missing desktop_ prefix",
            });
        }
        if raw == "desktop_" {
            return Err(InvalidId {
                kind: "tool name",
                reason: "missing tool suffix",
            });
        }
        Ok(Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_ids() {
        assert_eq!(SessionId::parse("task-A_1").unwrap().as_str(), "task-A_1");
        assert_eq!(SnapshotId::parse("snap_01").unwrap().as_str(), "snap_01");
        assert!(ToolName::parse("desktop_session_start").is_ok());
    }

    #[test]
    fn rejects_empty_control_and_separators() {
        for raw in ["", "a/b", "a\\b", "a\0b", "\n"] {
            assert!(SessionId::parse(raw).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn rejects_dot_segments_and_illegal_chars() {
        for raw in [".", "..", "a.b", "a b", "é"] {
            assert!(SessionId::parse(raw).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn rejects_overlong_ids() {
        assert!(SessionId::parse(&"a".repeat(65)).is_err());
        assert!(SessionId::parse(&"a".repeat(64)).is_ok());
    }

    #[test]
    fn tool_name_requires_lowercase_prefix() {
        assert!(ToolName::parse("desktop_click").is_ok());
        assert!(ToolName::parse("desktop_Click").is_err());
        assert!(ToolName::parse("click").is_err());
    }
}
