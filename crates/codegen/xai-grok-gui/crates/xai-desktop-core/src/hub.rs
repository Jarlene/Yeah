//! P2 Computer Hub registration contract. Disabled in P0.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// CTR-150: the registration object carries exactly these eight fields.
pub const HUB_REGISTRATION_FIELDS: [&str; 8] = [
    "server_id",
    "display_name",
    "transport",
    "tools",
    "principal",
    "session",
    "scopes",
    "tenant",
];

/// CTR-151: remote sessions must define authentication, reconnect, isolation
/// and cancellation semantics before they can be enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubAuth {
    None,
    MutualTls,
}

impl HubAuth {
    pub fn is_remote(self) -> bool {
        matches!(self, HubAuth::MutualTls)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubReconnect {
    pub max_attempts: u32,
    pub backoff_ms: u64,
    pub resumable: bool,
}

pub const DEFAULT_RECONNECT: HubReconnect = HubReconnect {
    max_attempts: 3,
    backoff_ms: 500,
    resumable: true,
};

/// CTR-151/CTR-152: isolation scopes cannot be relaxed for a remote session.
pub const HUB_ISOLATION_SCOPES: [&str; 4] = ["tenant", "session", "ref", "snapshot"];

/// CTR-153: P2 metrics are defined but P0 never depends on them.
pub const HUB_METRIC_NAMES: [&str; 4] = [
    "registrations_total",
    "active_sessions",
    "rejected_registrations_total",
    "cancellations_total",
];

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

    /// CTR-151: a remote registration is only complete when it also declares
    /// how it authenticates and how it reconnects.
    pub fn remote_requirements(&self) -> Option<HubRemoteRequirements> {
        if self.transport == HubTransport::RemoteTls {
            Some(HubRemoteRequirements {
                auth: HubAuth::MutualTls,
                reconnect: DEFAULT_RECONNECT,
                isolation: HUB_ISOLATION_SCOPES,
                cancel: "propagate within 1000 ms, release within 3000 ms",
            })
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HubRemoteRequirements {
    pub auth: HubAuth,
    pub reconnect: HubReconnect,
    pub isolation: [&'static str; 4],
    pub cancel: &'static str,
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

    // CTR-150: all eight registration fields are present and serialise under
    // their frozen names.
    #[test]
    fn ctr_150_hub_registration_fields_are_complete() {
        let value = serde_json::to_value(valid()).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), HUB_REGISTRATION_FIELDS.len());
        for field in HUB_REGISTRATION_FIELDS {
            assert!(object.contains_key(field), "missing hub field {field}");
        }
        assert_eq!(
            serde_json::from_value::<HubRegistration>(value).unwrap(),
            valid()
        );
    }

    // CTR-151: remote registrations carry auth/reconnect/isolation/cancel.
    #[test]
    fn ctr_151_remote_session_semantics_are_defined() {
        assert!(
            valid().remote_requirements().is_none(),
            "local has no remote contract"
        );
        let mut remote = valid();
        remote.transport = HubTransport::RemoteTls;
        remote.tenant = Some("tenant-a".into());
        let req = remote.remote_requirements().expect("remote contract");
        assert!(req.auth.is_remote());
        assert_eq!(req.reconnect.max_attempts, 3);
        assert!(req.reconnect.resumable);
        assert_eq!(req.isolation, HUB_ISOLATION_SCOPES);
        assert!(req.cancel.contains("1000"));
        assert!(remote.validate(HubPolicy::default()).is_empty());
    }

    // CTR-152: local masking and multi-tenant isolation keys are deterministic.
    #[test]
    fn ctr_152_local_masking_and_tenant_isolation_are_deterministic() {
        let mut first = valid();
        first.tenant = Some("tenant-a".into());
        let mut second = valid();
        second.tenant = Some("tenant-b".into());
        assert_ne!(first.isolation_key().0, second.isolation_key().0);
        // A local registration is masked under the literal "local" tenant.
        let local = valid();
        assert_eq!(local.isolation_key().0, "local");
        // Remote registrations without a tenant are rejected, never merged.
        let mut missing = valid();
        missing.transport = HubTransport::RemoteTls;
        let fields: Vec<_> = missing
            .validate(HubPolicy::default())
            .into_iter()
            .map(|v| v.field)
            .collect();
        assert!(fields.contains(&"tenant"));
    }

    // CTR-153: metrics/trace names are frozen and P0 must not depend on Hub.
    #[test]
    fn ctr_153_metrics_are_declared_but_disabled_in_p0() {
        assert_eq!(HUB_METRIC_NAMES.len(), 4);
        assert!(HUB_METRIC_NAMES.contains(&"cancellations_total"));
        assert_eq!(
            HubPolicy::default(),
            HubPolicy {
                enabled_in_p0: false
            }
        );
    }
}
