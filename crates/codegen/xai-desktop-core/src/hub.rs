//! P2 Computer Hub registration contract. Disabled in P0.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubTransport {
    Local,
    RemoteTls,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubRegistration {
    pub server_id: String,
    pub display_name: String,
    pub transport: HubTransport,
    pub tools: Vec<String>,
    pub principal: String,
    pub session: String,
    pub scopes: Vec<String>,
    pub tenant: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HubPolicy {
    pub enabled_in_p0: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubViolation {
    pub field: &'static str,
    pub reason: &'static str,
}

impl std::fmt::Display for HubViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.reason)
    }
}

impl HubRegistration {
    pub fn validate(&self, policy: HubPolicy) -> Vec<HubViolation> {
        let mut out = Vec::new();
        if policy.enabled_in_p0 {
            out.push(HubViolation {
                field: "enabled_in_p0",
                reason: "must remain false in P0",
            });
        }
        for (field, value) in [
            ("server_id", &self.server_id),
            ("display_name", &self.display_name),
            ("principal", &self.principal),
            ("session", &self.session),
        ] {
            if value.trim().is_empty() {
                out.push(HubViolation {
                    field,
                    reason: "must not be empty",
                });
            }
        }
        if self.tools.is_empty() {
            out.push(HubViolation {
                field: "tools",
                reason: "must not be empty",
            });
        }
        let unique: BTreeSet<_> = self.tools.iter().collect();
        if unique.len() != self.tools.len() {
            out.push(HubViolation {
                field: "tools",
                reason: "duplicates",
            });
        }
        if self.scopes.is_empty() {
            out.push(HubViolation {
                field: "scopes",
                reason: "must not be empty",
            });
        }
        if self.transport == HubTransport::RemoteTls
            && self.tenant.as_deref().unwrap_or("").trim().is_empty()
        {
            out.push(HubViolation {
                field: "tenant",
                reason: "remote_tls requires a tenant",
            });
        }
        out
    }

    pub fn isolation_key(&self) -> (&str, &str) {
        (
            self.tenant.as_deref().unwrap_or("local"),
            self.session.as_str(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> HubRegistration {
        HubRegistration {
            server_id: "srv-1".into(),
            display_name: "Desktop".into(),
            transport: HubTransport::Local,
            tools: vec!["desktop_snapshot".into(), "desktop_click".into()],
            principal: "user-1".into(),
            session: "session-1".into(),
            scopes: vec!["observe".into(), "act".into()],
            tenant: None,
        }
    }

    #[test]
    fn valid_local_registration_passes() {
        assert!(valid().validate(HubPolicy::default()).is_empty());
    }

    #[test]
    fn p0_must_stay_disabled() {
        let violations = valid().validate(HubPolicy {
            enabled_in_p0: true,
        });
        assert_eq!(violations[0].field, "enabled_in_p0");
    }

    #[test]
    fn empty_duplicate_and_remote_rules_are_enforced() {
        let mut reg = valid();
        reg.server_id.clear();
        reg.tools = vec!["a".into(), "a".into()];
        reg.scopes.clear();
        reg.transport = HubTransport::RemoteTls;
        let fields: Vec<_> = reg
            .validate(HubPolicy::default())
            .into_iter()
            .map(|v| v.field)
            .collect();
        assert!(fields.contains(&"server_id"));
        assert!(fields.contains(&"tools"));
        assert!(fields.contains(&"scopes"));
        assert!(fields.contains(&"tenant"));
    }

    #[test]
    fn isolation_key_includes_tenant_when_present() {
        let mut reg = valid();
        reg.tenant = Some("t-1".into());
        assert_eq!(reg.isolation_key(), ("t-1", "session-1"));
        reg.tenant = None;
        assert_eq!(reg.isolation_key(), ("local", "session-1"));
    }
}
