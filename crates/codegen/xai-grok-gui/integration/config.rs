//! Desktop computer-use configuration: enablement, tool allow/deny lists and
//! launch authorisation.
//!
//! The configuration is fail-closed. Unknown keys are rejected instead of
//! being ignored, an absent `enabled` flag keeps the surface off, and launch
//! authorisation never spawns a process by itself. It returns the decision
//! plus the audit record that the host must persist before spawning anything.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DesktopConfig {
    pub enabled: bool,
    pub disabled_tools: BTreeSet<String>,
    pub denied_tools: BTreeSet<String>,
    pub enterprise_denied_tools: BTreeSet<String>,
    pub allowed_apps: Option<BTreeSet<String>>,
    pub headed: HeadedConfig,
    pub approval_timeout_ms: u64,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            disabled_tools: BTreeSet::new(),
            denied_tools: BTreeSet::new(),
            enterprise_denied_tools: BTreeSet::new(),
            allowed_apps: None,
            headed: HeadedConfig::default(),
            approval_timeout_ms: 120_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HeadedConfig {
    pub enabled: bool,
    pub require_grant: bool,
    pub grant_ttl_ms: u64,
}

impl Default for HeadedConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            require_grant: true,
            grant_ttl_ms: 120_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopConfigError {
    InvalidConfig(String),
    PolicyDenied { tool: String },
    ApprovalRequired { program: String },
}

impl DesktopConfigError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidConfig(_) => "INVALID_ARGS",
            Self::PolicyDenied { .. } => "POLICY_DENIED",
            Self::ApprovalRequired { .. } => "APPROVAL_TIMEOUT",
        }
    }
}

impl std::fmt::Display for DesktopConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfig(detail) => write!(f, "invalid desktop config: {detail}"),
            Self::PolicyDenied { tool } => write!(f, "{tool} is disabled or denied by policy"),
            Self::ApprovalRequired { program } => {
                write!(f, "{program} requires an explicit per-launch approval")
            }
        }
    }
}

impl std::error::Error for DesktopConfigError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchRequest {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub user: String,
    pub session: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchAudit {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub user: String,
    pub session: String,
    pub requested_at_unix_ms: u64,
    pub approved: bool,
    pub allowed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchAuthorization {
    pub allowed: bool,
    pub audit: LaunchAudit,
}

impl DesktopConfig {
    pub fn from_toml(raw: &str) -> Result<Self, DesktopConfigError> {
        toml::from_str(raw).map_err(|error| DesktopConfigError::InvalidConfig(error.to_string()))
    }

    /// Enterprise deny wins over every lower-precedence layer.
    pub fn with_enterprise_deny<I, S>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.enterprise_denied_tools
            .extend(tools.into_iter().map(Into::into));
        self
    }

    pub fn is_denied(&self, tool: &str) -> bool {
        self.disabled_tools.contains(tool)
            || self.denied_tools.contains(tool)
            || self.enterprise_denied_tools.contains(tool)
    }

    /// Discovery must never surface a tool that policy has disabled or denied.
    pub fn discovery_allows(&self, tool: &str) -> bool {
        self.enabled && !self.is_denied(tool)
    }

    /// Direct invocation of a denied tool fails without exposing its schema.
    pub fn use_tool(&self, tool: &str) -> Result<(), DesktopConfigError> {
        if !self.enabled || self.is_denied(tool) {
            return Err(DesktopConfigError::PolicyDenied {
                tool: tool.to_owned(),
            });
        }
        Ok(())
    }

    /// Authorise one launch. `approved` is the human decision for this exact
    /// request; the allowlist is checked independently and is never bypassed
    /// by an approval.
    pub fn authorize_launch(
        &self,
        request: &LaunchRequest,
        approved: bool,
        now_unix_ms: u64,
    ) -> LaunchAuthorization {
        let allowed_by_list = self
            .allowed_apps
            .as_ref()
            .is_none_or(|apps| apps.contains(&request.program));
        let allowed = self.enabled && allowed_by_list && approved;
        LaunchAuthorization {
            allowed,
            audit: LaunchAudit {
                program: request.program.clone(),
                args: request.args.clone(),
                cwd: request.cwd.clone(),
                user: request.user.clone(),
                session: request.session.clone(),
                requested_at_unix_ms: now_unix_ms,
                approved,
                allowed,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled() -> DesktopConfig {
        DesktopConfig {
            enabled: true,
            ..DesktopConfig::default()
        }
    }

    fn request(program: &str) -> LaunchRequest {
        LaunchRequest {
            program: program.to_owned(),
            args: vec!["--new-window".to_owned()],
            cwd: "/tmp".to_owned(),
            user: "tester".to_owned(),
            session: "sess-1".to_owned(),
        }
    }

    // UT-023: search excludes disabled and denied tools forever.
    #[test]
    fn ut_023_search_excludes_disabled_and_denied_tools() {
        let mut config = enabled();
        config.disabled_tools.insert("desktop_click".to_owned());
        config.denied_tools.insert("desktop_type".to_owned());
        config
            .enterprise_denied_tools
            .insert("desktop_launch".to_owned());

        assert!(!config.discovery_allows("desktop_click"));
        assert!(!config.discovery_allows("desktop_type"));
        assert!(!config.discovery_allows("desktop_launch"));
        assert!(config.discovery_allows("desktop_snapshot"));

        let listed: Vec<_> = ["desktop_snapshot", "desktop_click", "desktop_type"]
            .into_iter()
            .filter(|tool| config.discovery_allows(tool))
            .collect();
        assert_eq!(listed, vec!["desktop_snapshot"]);
    }

    // UT-024: use_tool on a disabled tool is POLICY_DENIED and carries no
    // argument schema in the error payload.
    #[test]
    fn ut_024_use_tool_is_policy_denied_without_schema() {
        let mut config = enabled();
        config.disabled_tools.insert("desktop_click".to_owned());
        let error = config.use_tool("desktop_click").unwrap_err();
        assert_eq!(error.code(), "POLICY_DENIED");
        let rendered = format!("{error}");
        assert!(rendered.contains("desktop_click"));
        assert!(!rendered.contains("properties"));
        assert!(!rendered.contains("argsSchema"));
    }

    // CTR-071: YAML/TOML-disabled tools are not discoverable.
    #[test]
    fn ctr_071_disabled_tools_are_not_discoverable_from_toml() {
        let config = DesktopConfig::from_toml(
            r#"
            enabled = true
            disabled_tools = ["desktop_click"]
            denied_tools = ["desktop_type"]
            "#,
        )
        .expect("valid config");
        assert!(!config.discovery_allows("desktop_click"));
        assert!(!config.discovery_allows("desktop_type"));
        assert!(config.discovery_allows("desktop_snapshot"));
    }

    // IT-043: an unapproved or allowlist-external launch does not run, and the
    // audit record still contains program/args/cwd/user/session/time.
    #[test]
    fn it_043_launch_requires_approval_and_allowlist_with_full_audit() {
        let mut config = enabled();
        config
            .allowed_apps
            .get_or_insert_with(BTreeSet::new)
            .insert("TextEdit".to_owned());

        let denied = config.authorize_launch(&request("Terminal"), true, 1_700_000_000_000);
        assert!(!denied.allowed);

        let unapproved = config.authorize_launch(&request("TextEdit"), false, 1_700_000_000_001);
        assert!(!unapproved.allowed);

        let approved = config.authorize_launch(&request("TextEdit"), true, 1_700_000_000_002);
        assert!(approved.allowed);
        let audit = approved.audit;
        assert_eq!(audit.program, "TextEdit");
        assert_eq!(audit.args, vec!["--new-window".to_owned()]);
        assert_eq!(audit.cwd, "/tmp");
        assert_eq!(audit.user, "tester");
        assert_eq!(audit.session, "sess-1");
        assert!(audit.requested_at_unix_ms > 0);
        assert!(audit.approved);
        assert!(audit.allowed);
    }

    #[test]
    fn invalid_or_implicit_config_fails_closed() {
        let absent = DesktopConfig::from_toml("disabled_tools = []").expect("defaults apply");
        assert!(!absent.enabled);
        assert!(!absent.discovery_allows("desktop_snapshot"));

        let unknown = DesktopConfig::from_toml("enabled = true\napprove_all = true\n")
            .expect_err("unknown keys are rejected");
        assert_eq!(unknown.code(), "INVALID_ARGS");
    }

    #[test]
    fn enterprise_deny_wins_over_lower_layers() {
        let config = enabled().with_enterprise_deny(["desktop_launch"]);
        assert!(!config.discovery_allows("desktop_launch"));
        assert_eq!(
            config.use_tool("desktop_launch").unwrap_err().code(),
            "POLICY_DENIED"
        );
    }
}
