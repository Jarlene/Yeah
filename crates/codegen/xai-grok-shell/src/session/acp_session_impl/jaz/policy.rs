//! Configuration adjudication for Jaz (M-2 / TASK-005).
//!
//! `PolicyResolver::resolve(cli, config)` is the single place where the seven
//! security keys are merged from the two explicit sources (startup flags and
//! config file). Any disagreement fails closed: the process refuses to start a
//! Jaz worker and reports the conflicting key with its sources.
//!
//! The monitoring thresholds (`jaz.monitor.alert`) live in their own section,
//! never enter [`JazPolicy`], and are validated independently.

use std::collections::BTreeSet;
use std::fmt;

use serde_json::{Map, Value};
use xai_grok_jaz::{JazPolicy, default_allowed_attributes};

/// The seven security keys governed by the conflict matrix.
pub const SECURITY_KEYS: &[&str] = &[
    "allowed_imports",
    "allowed_read_paths",
    "allowed_write_paths",
    "allowed_attributes",
    "exec_timeout",
    "allow_timeout_pragma",
    "exec_memory_limit",
];

/// Explicit values from startup arguments. `None` means "not given".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliPolicy {
    pub allowed_imports: Option<Vec<String>>,
    pub allowed_read_paths: Option<Vec<String>>,
    pub allowed_write_paths: Option<Vec<String>>,
    pub allowed_attributes: Option<Vec<String>>,
    pub exec_timeout_ms: Option<u64>,
    pub allow_timeout_pragma: Option<bool>,
    /// `Some(None)` is an explicit `null` (memory limit disabled).
    pub exec_memory_limit: Option<Option<u64>>,
}

/// Explicit values from the config file. `None` means "key absent".
pub type ConfigPolicy = CliPolicy;

/// Which source supplied the resolved value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Cli,
    Config,
    Default,
}

impl fmt::Display for Source {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Cli => "cli",
            Self::Config => "config",
            Self::Default => "default",
        })
    }
}

/// A rejected configuration with a stable key and both conflicting values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    Conflict {
        key: String,
        cli: String,
        config: String,
    },
    Invalid {
        key: String,
        value: String,
        reason: String,
    },
}

impl ConfigError {
    pub fn key(&self) -> &str {
        match self {
            Self::Conflict { key, .. } | Self::Invalid { key, .. } => key,
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict { key, cli, config } => write!(
                formatter,
                "Jaz config conflict for `{key}`: cli={cli} config={config}"
            ),
            Self::Invalid { key, value, reason } => {
                write!(formatter, "invalid Jaz config `{key}`={value}: {reason}")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// A resolved value plus where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved<T> {
    pub value: T,
    pub source: Source,
}

/// The single adjudicator for Jaz security keys (SDD §4.3).
pub struct PolicyResolver;

impl PolicyResolver {
    pub fn resolve(cli: &CliPolicy, config: &ConfigPolicy) -> Result<JazPolicy, ConfigError> {
        let defaults = JazPolicy::default();
        let mut policy = defaults.clone();

        policy.allowed_imports = resolve_list(
            "allowed_imports",
            cli.allowed_imports.clone(),
            config.allowed_imports.clone(),
            &defaults.allowed_imports,
            false,
        )?;
        policy.allowed_read_paths = resolve_list(
            "allowed_read_paths",
            cli.allowed_read_paths.clone(),
            config.allowed_read_paths.clone(),
            &defaults.allowed_read_paths,
            false,
        )?;
        policy.allowed_write_paths = resolve_list(
            "allowed_write_paths",
            cli.allowed_write_paths.clone(),
            config.allowed_write_paths.clone(),
            &defaults.allowed_write_paths,
            false,
        )?;
        // `allowed_attributes` has a non-empty default table; an explicit `[]`
        // is semantically distinct from "absent" and conflicts across sources.
        policy.allowed_attributes = resolve_list(
            "allowed_attributes",
            cli.allowed_attributes.clone(),
            config.allowed_attributes.clone(),
            &default_allowed_attributes(),
            true,
        )?;
        policy.exec_timeout_ms = match (cli.exec_timeout_ms, config.exec_timeout_ms) {
            (Some(a), Some(b)) if a != b => {
                return Err(ConfigError::Conflict {
                    key: "exec_timeout".into(),
                    cli: a.to_string(),
                    config: b.to_string(),
                });
            }
            (Some(a), _) => positive_timeout(a)?,
            (None, Some(b)) => positive_timeout(b)?,
            (None, None) => defaults.exec_timeout_ms,
        };
        policy.allow_timeout_pragma = match (cli.allow_timeout_pragma, config.allow_timeout_pragma)
        {
            (Some(a), Some(b)) if a != b => {
                return Err(ConfigError::Conflict {
                    key: "allow_timeout_pragma".into(),
                    cli: a.to_string(),
                    config: b.to_string(),
                });
            }
            (Some(a), _) | (None, Some(a)) => a,
            (None, None) => defaults.allow_timeout_pragma,
        };
        policy.exec_memory_limit = match (cli.exec_memory_limit, config.exec_memory_limit) {
            (Some(a), Some(b)) if a != b => {
                return Err(ConfigError::Conflict {
                    key: "exec_memory_limit".into(),
                    cli: format_opt(a),
                    config: format_opt(b),
                });
            }
            (Some(a), _) => a,
            (None, Some(b)) => b,
            (None, None) => defaults.exec_memory_limit,
        };
        if let Some(limit) = policy.exec_memory_limit {
            if limit == 0 {
                return Err(ConfigError::Invalid {
                    key: "exec_memory_limit".into(),
                    value: "0".into(),
                    reason: "memory limit must be a positive byte count or null".into(),
                });
            }
        }
        policy.refresh_digest();
        Ok(policy)
    }

    /// Resolve a single key to its value and source (for diagnostics/logs).
    pub fn source_of(key: &str, cli: &CliPolicy, config: &ConfigPolicy) -> Source {
        let (has_cli, has_config) = match key {
            "allowed_imports" => (
                cli.allowed_imports.is_some(),
                config.allowed_imports.is_some(),
            ),
            "allowed_read_paths" => (
                cli.allowed_read_paths.is_some(),
                config.allowed_read_paths.is_some(),
            ),
            "allowed_write_paths" => (
                cli.allowed_write_paths.is_some(),
                config.allowed_write_paths.is_some(),
            ),
            "allowed_attributes" => (
                cli.allowed_attributes.is_some(),
                config.allowed_attributes.is_some(),
            ),
            "exec_timeout" => (
                cli.exec_timeout_ms.is_some(),
                config.exec_timeout_ms.is_some(),
            ),
            "allow_timeout_pragma" => (
                cli.allow_timeout_pragma.is_some(),
                config.allow_timeout_pragma.is_some(),
            ),
            "exec_memory_limit" => (
                cli.exec_memory_limit.is_some(),
                config.exec_memory_limit.is_some(),
            ),
            _ => return Source::Default,
        };
        if has_cli {
            Source::Cli
        } else if has_config {
            Source::Config
        } else {
            Source::Default
        }
    }
}

impl CliPolicy {
    /// Build startup overrides from CLI values where `None` means "absent".
    pub fn from_values(values: &Value) -> Result<Self, ConfigError> {
        let Some(obj) = values.as_object() else {
            return Ok(Self::default());
        };
        let mut policy = Self::default();
        if let Some(value) = obj.get("allowed_imports") {
            policy.allowed_imports = Some(parse_string_list("allowed_imports", value)?);
        }
        if let Some(value) = obj.get("allowed_read_paths") {
            policy.allowed_read_paths = Some(parse_string_list("allowed_read_paths", value)?);
        }
        if let Some(value) = obj.get("allowed_write_paths") {
            policy.allowed_write_paths = Some(parse_string_list("allowed_write_paths", value)?);
        }
        if let Some(value) = obj.get("allowed_attributes") {
            policy.allowed_attributes = Some(parse_string_list("allowed_attributes", value)?);
        }
        if let Some(value) = obj.get("exec_timeout") {
            policy.exec_timeout_ms = Some(parse_u64("exec_timeout", value)?);
        }
        if let Some(value) = obj.get("allow_timeout_pragma") {
            policy.allow_timeout_pragma =
                Some(value.as_bool().ok_or_else(|| ConfigError::Invalid {
                    key: "allow_timeout_pragma".into(),
                    value: value.to_string(),
                    reason: "expected boolean".into(),
                })?);
        }
        if let Some(value) = obj.get("exec_memory_limit") {
            policy.exec_memory_limit = Some(if value.is_null() {
                None
            } else {
                Some(parse_u64("exec_memory_limit", value)?)
            });
        }
        Ok(policy)
    }
}

fn parse_string_list(key: &str, value: &Value) -> Result<Vec<String>, ConfigError> {
    let Some(items) = value.as_array() else {
        return Err(ConfigError::Invalid {
            key: key.into(),
            value: value.to_string(),
            reason: "expected an array of strings".into(),
        });
    };
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(ToOwned::to_owned)
                .ok_or_else(|| ConfigError::Invalid {
                    key: key.into(),
                    value: item.to_string(),
                    reason: "expected a string".into(),
                })
        })
        .collect()
}

fn parse_u64(key: &str, value: &Value) -> Result<u64, ConfigError> {
    value.as_u64().ok_or_else(|| ConfigError::Invalid {
        key: key.into(),
        value: value.to_string(),
        reason: "expected a non-negative integer".into(),
    })
}

impl ConfigPolicy {
    /// Parse the `[jaz]` security table from a real `config.toml` document.
    pub fn from_toml_str(document: &str) -> Result<Self, ConfigError> {
        let root: toml::Value = toml::from_str(document).map_err(|error| ConfigError::Invalid {
            key: "config".into(),
            value: document.to_string(),
            reason: format!("invalid TOML: {error}"),
        })?;
        Self::from_toml_value(&root)
    }

    /// Parse the `[jaz]` security table from an already-loaded effective config.
    pub fn from_toml_value(root: &toml::Value) -> Result<Self, ConfigError> {
        let jaz = root.get("jaz").and_then(|value| value.as_table());
        let Some(table) = jaz else {
            return Ok(Self::default());
        };
        let mut policy = Self::default();
        for (key, field) in [
            ("allowed_imports", &mut policy.allowed_imports),
            ("allowed_read_paths", &mut policy.allowed_read_paths),
            ("allowed_write_paths", &mut policy.allowed_write_paths),
            ("allowed_attributes", &mut policy.allowed_attributes),
        ] {
            if let Some(value) = table.get(key) {
                let Some(array) = value.as_array() else {
                    return Err(ConfigError::Invalid {
                        key: key.into(),
                        value: value.to_string(),
                        reason: "expected an array of strings".into(),
                    });
                };
                let mut items = Vec::with_capacity(array.len());
                for item in array {
                    let Some(text) = item.as_str() else {
                        return Err(ConfigError::Invalid {
                            key: key.into(),
                            value: item.to_string(),
                            reason: "expected a string".into(),
                        });
                    };
                    items.push(text.to_owned());
                }
                *field = Some(items);
            }
        }
        if let Some(value) = table.get("exec_timeout") {
            policy.exec_timeout_ms = Some(
                value
                    .as_integer()
                    .and_then(|v| u64::try_from(v).ok())
                    .ok_or_else(|| ConfigError::Invalid {
                        key: "exec_timeout".into(),
                        value: value.to_string(),
                        reason: "expected a positive integer".into(),
                    })?,
            );
        }
        if let Some(value) = table.get("allow_timeout_pragma") {
            policy.allow_timeout_pragma =
                Some(value.as_bool().ok_or_else(|| ConfigError::Invalid {
                    key: "allow_timeout_pragma".into(),
                    value: value.to_string(),
                    reason: "expected boolean".into(),
                })?);
        }
        if let Some(value) = table.get("exec_memory_limit") {
            policy.exec_memory_limit = Some(if value.is_str() && value.as_str() == Some("null") {
                None
            } else {
                Some(
                    value
                        .as_integer()
                        .and_then(|v| u64::try_from(v).ok())
                        .ok_or_else(|| ConfigError::Invalid {
                            key: "exec_memory_limit".into(),
                            value: value.to_string(),
                            reason: "expected an integer byte count or null".into(),
                        })?,
                )
            });
        }
        Ok(policy)
    }
}

impl PolicyResolver {
    /// Resolve from a real TOML config document. Used at startup: an `Err`
    /// refuses to start a Jaz worker and the message names the offending key.
    pub fn resolve_from_toml(cli: &CliPolicy, document: &str) -> Result<JazPolicy, ConfigError> {
        let config = ConfigPolicy::from_toml_str(document)?;
        Self::resolve(cli, &config)
    }

    /// Resolve from a JSON object of CLI overrides and a TOML config document.
    pub fn resolve_from_sources(
        cli_values: &Value,
        document: &str,
    ) -> Result<JazPolicy, ConfigError> {
        let cli = CliPolicy::from_values(cli_values)?;
        Self::resolve_from_toml(&cli, document)
    }

    /// Resolve from a JSON object of CLI overrides and an effective config.
    pub fn resolve_from_toml_value(
        cli_values: &Value,
        root: &toml::Value,
    ) -> Result<JazPolicy, ConfigError> {
        let cli = CliPolicy::from_values(cli_values)?;
        let config = ConfigPolicy::from_toml_value(root)?;
        Self::resolve(&cli, &config)
    }
}

fn positive_timeout(value: u64) -> Result<u64, ConfigError> {
    if value == 0 {
        return Err(ConfigError::Invalid {
            key: "exec_timeout".into(),
            value: "0".into(),
            reason: "timeout must be greater than zero".into(),
        });
    }
    Ok(value)
}

fn format_opt(value: Option<u64>) -> String {
    value.map_or_else(|| "null".to_owned(), |limit| limit.to_string())
}

fn format_list(items: &[String]) -> String {
    format!("{items:?}")
}

fn set_eq(left: &[String], right: &[String]) -> bool {
    left.iter().collect::<BTreeSet<_>>() == right.iter().collect::<BTreeSet<_>>()
}

fn resolve_list(
    key: &str,
    cli: Option<Vec<String>>,
    config: Option<Vec<String>>,
    default: &[String],
    explicit_empty_is_special: bool,
) -> Result<Vec<String>, ConfigError> {
    match (cli, config) {
        (Some(a), Some(b)) => {
            if set_eq(&a, &b) {
                Ok(normalize(a))
            } else {
                Err(ConfigError::Conflict {
                    key: key.into(),
                    cli: format_list(&a),
                    config: format_list(&b),
                })
            }
        }
        (Some(a), None) => {
            if explicit_empty_is_special && a.is_empty() {
                return Err(ConfigError::Conflict {
                    key: key.into(),
                    cli: "[]".into(),
                    config: format!("<default {}>", format_list(default)),
                });
            }
            Ok(normalize(a))
        }
        (None, Some(b)) => {
            if explicit_empty_is_special && b.is_empty() {
                return Err(ConfigError::Conflict {
                    key: key.into(),
                    cli: format!("<default {}>", format_list(default)),
                    config: "[]".into(),
                });
            }
            Ok(normalize(b))
        }
        (None, None) => Ok(normalize(default.to_vec())),
    }
}

fn normalize(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Monitoring alert thresholds (`jaz.monitor.alert`), SDD §4.2.1.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertLevel {
    Off,
    Info,
    Warn,
    Error,
}

impl AlertLevel {
    pub fn parse(value: &Value) -> Result<Self, String> {
        match value.as_str() {
            Some("off") => Ok(Self::Off),
            Some("info") => Ok(Self::Info),
            Some("warn") => Ok(Self::Warn),
            Some("error") => Ok(Self::Error),
            _ => Err("expected one of off/info/warn/error".into()),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorAlertConfig {
    pub round_fail_streak: u64,
    pub success_rate_window: u64,
    pub success_rate_min: f64,
    pub latency_p95_streak: u64,
    pub worker_rss_mib: u64,
    pub zombie_count_max: u64,
    pub toolbridge_block_window: u64,
    pub policy_deny_streak: u64,
    pub probe_fail_streak: u64,
    pub level_round_fail: AlertLevel,
    pub level_latency: AlertLevel,
    pub level_resource: AlertLevel,
    pub level_security: AlertLevel,
    pub level_probe: AlertLevel,
}

impl Default for MonitorAlertConfig {
    fn default() -> Self {
        Self {
            round_fail_streak: 5,
            success_rate_window: 600,
            success_rate_min: 0.90,
            latency_p95_streak: 5,
            worker_rss_mib: 256,
            zombie_count_max: 0,
            toolbridge_block_window: 60,
            policy_deny_streak: 10,
            probe_fail_streak: 3,
            level_round_fail: AlertLevel::Error,
            level_latency: AlertLevel::Warn,
            level_resource: AlertLevel::Warn,
            level_security: AlertLevel::Error,
            level_probe: AlertLevel::Error,
        }
    }
}

fn int_in_range(
    alert: &Map<String, Value>,
    key: &str,
    min: u64,
    max: u64,
) -> Result<Option<u64>, ConfigError> {
    let Some(value) = alert.get(key) else {
        return Ok(None);
    };
    let Some(number) = value.as_u64() else {
        return Err(ConfigError::Invalid {
            key: format!("jaz.monitor.alert.{key}"),
            value: value.to_string(),
            reason: format!("expected integer in {min}..={max}"),
        });
    };
    if !(min..=max).contains(&number) {
        return Err(ConfigError::Invalid {
            key: format!("jaz.monitor.alert.{key}"),
            value: number.to_string(),
            reason: format!("out of range {min}..={max}"),
        });
    }
    Ok(Some(number))
}

fn level(alert: &Map<String, Value>, key: &str) -> Result<Option<AlertLevel>, ConfigError> {
    let Some(value) = alert.get(key) else {
        return Ok(None);
    };
    AlertLevel::parse(value)
        .map(Some)
        .map_err(|reason| ConfigError::Invalid {
            key: format!("jaz.monitor.alert.{key}"),
            value: value.to_string(),
            reason,
        })
}

impl MonitorAlertConfig {
    /// Validate the `jaz.monitor.alert` table (partial values keep defaults).
    pub fn from_table(table: &Value) -> Result<Self, ConfigError> {
        let alert = match table {
            Value::Object(map) => map,
            other => {
                return Err(ConfigError::Invalid {
                    key: "jaz.monitor.alert".into(),
                    value: other.to_string(),
                    reason: "expected a table".into(),
                });
            }
        };
        let mut config = Self::default();
        if let Some(v) = int_in_range(alert, "round_fail_streak", 1, 1000)? {
            config.round_fail_streak = v;
        }
        if let Some(v) = int_in_range(alert, "success_rate_window", 60, 86_400)? {
            config.success_rate_window = v;
        }
        if let Some(value) = alert.get("success_rate_min") {
            match value.as_f64() {
                Some(rate) if (0.0..=1.0).contains(&rate) => config.success_rate_min = rate,
                _ => {
                    return Err(ConfigError::Invalid {
                        key: "jaz.monitor.alert.success_rate_min".into(),
                        value: value.to_string(),
                        reason: "expected float in 0.0..=1.0".into(),
                    });
                }
            }
        }
        if let Some(v) = int_in_range(alert, "latency_p95_streak", 1, 1000)? {
            config.latency_p95_streak = v;
        }
        if let Some(v) = int_in_range(alert, "worker_rss_mib", 32, 4096)? {
            config.worker_rss_mib = v;
        }
        if let Some(v) = int_in_range(alert, "zombie_count_max", 0, 64)? {
            config.zombie_count_max = v;
        }
        if let Some(v) = int_in_range(alert, "toolbridge_block_window", 10, 3600)? {
            config.toolbridge_block_window = v;
        }
        if let Some(v) = int_in_range(alert, "policy_deny_streak", 1, 1000)? {
            config.policy_deny_streak = v;
        }
        if let Some(v) = int_in_range(alert, "probe_fail_streak", 1, 100)? {
            config.probe_fail_streak = v;
        }
        if let Some(v) = level(alert, "level.round_fail")? {
            config.level_round_fail = v;
        }
        if let Some(v) = level(alert, "level.latency")? {
            config.level_latency = v;
        }
        if let Some(v) = level(alert, "level.resource")? {
            config.level_resource = v;
        }
        if let Some(v) = level(alert, "level.security")? {
            config.level_security = v;
        }
        if let Some(v) = level(alert, "level.probe")? {
            config.level_probe = v;
        }
        Ok(config)
    }

    /// Parse nested `{ "level": { "round_fail": "error", ... } }` shape too.
    pub fn from_monitor_section(monitor: &Value) -> Result<Self, ConfigError> {
        let Some(obj) = monitor.as_object() else {
            return Err(ConfigError::Invalid {
                key: "jaz.monitor".into(),
                value: monitor.to_string(),
                reason: "expected a table".into(),
            });
        };
        let mut alert = obj
            .get("alert")
            .ok_or_else(|| ConfigError::Invalid {
                key: "jaz.monitor.alert".into(),
                value: "missing".into(),
                reason: "missing alert table".into(),
            })?
            .as_object()
            .cloned()
            .ok_or_else(|| ConfigError::Invalid {
                key: "jaz.monitor.alert".into(),
                value: "not a table".into(),
                reason: "expected a table".into(),
            })?;
        if let Some(levels) = alert.remove("level") {
            let Value::Object(levels) = levels else {
                return Err(ConfigError::Invalid {
                    key: "jaz.monitor.alert.level".into(),
                    value: "not a table".into(),
                    reason: "expected a table".into(),
                });
            };
            for (name, value) in levels {
                alert.insert(format!("level.{name}"), value);
            }
        }
        Self::from_table(&Value::Object(alert))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn no_cli() -> CliPolicy {
        CliPolicy::default()
    }
    fn no_config() -> ConfigPolicy {
        ConfigPolicy::default()
    }

    #[test]
    fn both_absent_uses_defaults() {
        let policy = PolicyResolver::resolve(&no_cli(), &no_config()).unwrap();
        let defaults = JazPolicy::default();
        assert_eq!(policy.allowed_attributes, defaults.allowed_attributes);
        assert!(policy.allowed_imports.is_empty());
        assert_eq!(policy.exec_timeout_ms, defaults.exec_timeout_ms);
        assert_eq!(policy.snapshot_digest, defaults.snapshot_digest);
        assert_eq!(
            PolicyResolver::source_of("exec_timeout", &no_cli(), &no_config()),
            Source::Default
        );
    }

    #[test]
    fn single_source_wins_and_records_source() {
        let cli = CliPolicy {
            exec_timeout_ms: Some(45_000),
            ..Default::default()
        };
        let policy = PolicyResolver::resolve(&cli, &no_config()).unwrap();
        assert_eq!(policy.exec_timeout_ms, 45_000);
        assert_eq!(
            PolicyResolver::source_of("exec_timeout", &cli, &no_config()),
            Source::Cli
        );
        assert_ne!(policy.snapshot_digest, JazPolicy::default().snapshot_digest);

        let config = ConfigPolicy {
            allow_timeout_pragma: Some(false),
            ..Default::default()
        };
        let policy = PolicyResolver::resolve(&no_cli(), &config).unwrap();
        assert!(!policy.allow_timeout_pragma);
        assert_eq!(
            PolicyResolver::source_of("allow_timeout_pragma", &no_cli(), &config),
            Source::Config
        );
    }

    #[test]
    fn equivalent_sources_are_order_insensitive_and_deduplicated() {
        let cli = CliPolicy {
            allowed_imports: Some(vec!["json".into(), "math".into(), "json".into()]),
            ..Default::default()
        };
        let config = ConfigPolicy {
            allowed_imports: Some(vec!["math".into(), "json".into()]),
            ..Default::default()
        };
        let policy = PolicyResolver::resolve(&cli, &config).unwrap();
        assert_eq!(
            policy.allowed_imports,
            vec!["json".to_owned(), "math".to_owned()]
        );
    }

    #[test]
    fn conflicting_values_fail_with_key_and_sources() {
        let cli = CliPolicy {
            allowed_imports: Some(vec!["json".into()]),
            ..Default::default()
        };
        let config = ConfigPolicy {
            allowed_imports: Some(vec!["os".into()]),
            ..Default::default()
        };
        let error = PolicyResolver::resolve(&cli, &config).unwrap_err();
        let ConfigError::Conflict { key, cli, config } = error else {
            panic!("expected conflict");
        };
        assert_eq!(key, "allowed_imports");
        assert!(cli.contains("json"));
        assert!(config.contains("os"));
    }

    #[test]
    fn timeout_and_bool_conflicts_are_detected() {
        let cli = CliPolicy {
            exec_timeout_ms: Some(1_000),
            allow_timeout_pragma: Some(true),
            exec_memory_limit: Some(Some(1024)),
            ..Default::default()
        };
        let config = ConfigPolicy {
            exec_timeout_ms: Some(2_000),
            allow_timeout_pragma: None,
            exec_memory_limit: None,
            ..Default::default()
        };
        assert!(matches!(
            PolicyResolver::resolve(&cli, &config),
            Err(ConfigError::Conflict { ref key, .. }) if key == "exec_timeout"
        ));
        let config = ConfigPolicy {
            exec_timeout_ms: Some(1_000),
            allow_timeout_pragma: Some(false),
            ..Default::default()
        };
        assert!(matches!(
            PolicyResolver::resolve(&cli, &config),
            Err(ConfigError::Conflict { ref key, .. }) if key == "allow_timeout_pragma"
        ));
        let config = ConfigPolicy {
            exec_timeout_ms: Some(1_000),
            allow_timeout_pragma: None,
            exec_memory_limit: Some(None),
            ..Default::default()
        };
        assert!(matches!(
            PolicyResolver::resolve(&cli, &config),
            Err(ConfigError::Conflict { ref key, .. }) if key == "exec_memory_limit"
        ));
    }

    #[test]
    fn explicit_null_memory_limit_is_allowed_and_equivalent() {
        let cli = CliPolicy {
            exec_memory_limit: Some(None),
            ..Default::default()
        };
        let config = ConfigPolicy {
            exec_memory_limit: Some(None),
            ..Default::default()
        };
        let policy = PolicyResolver::resolve(&cli, &config).unwrap();
        assert_eq!(policy.exec_memory_limit, None);
        let zero = CliPolicy {
            exec_memory_limit: Some(Some(0)),
            ..Default::default()
        };
        assert!(matches!(
            PolicyResolver::resolve(&zero, &no_config()),
            Err(ConfigError::Invalid { ref key, .. }) if key == "exec_memory_limit"
        ));
    }

    #[test]
    fn zero_timeout_is_rejected() {
        let cli = CliPolicy {
            exec_timeout_ms: Some(0),
            ..Default::default()
        };
        assert!(matches!(
            PolicyResolver::resolve(&cli, &no_config()),
            Err(ConfigError::Invalid { ref key, .. }) if key == "exec_timeout"
        ));
    }

    #[test]
    fn allowed_attributes_explicit_empty_matrix() {
        let empty = || Some(Vec::new());
        let custom = || Some(vec!["len".to_owned()]);
        let default_attrs = default_allowed_attributes();

        // cli [] + config absent → conflict
        let cli = CliPolicy {
            allowed_attributes: empty(),
            ..Default::default()
        };
        assert!(matches!(
            PolicyResolver::resolve(&cli, &no_config()),
            Err(ConfigError::Conflict { ref key, .. }) if key == "allowed_attributes"
        ));
        assert!(
            PolicyResolver::resolve(&cli, &no_config())
                .unwrap_err()
                .to_string()
                .contains("allowed_attributes")
        );

        // cli absent + config [] → conflict
        let cfg = ConfigPolicy {
            allowed_attributes: empty(),
            ..Default::default()
        };
        assert!(matches!(
            PolicyResolver::resolve(&no_cli(), &cfg),
            Err(ConfigError::Conflict { ref key, .. }) if key == "allowed_attributes"
        ));

        // cli [] + config non-empty → conflict
        let cfg = ConfigPolicy {
            allowed_attributes: custom(),
            ..Default::default()
        };
        assert!(matches!(
            PolicyResolver::resolve(&CliPolicy { allowed_attributes: empty(), ..Default::default() }, &cfg),
            Err(ConfigError::Conflict { ref key, .. }) if key == "allowed_attributes"
        ));

        // cli non-empty + config absent → cli wins
        let policy = PolicyResolver::resolve(
            &CliPolicy {
                allowed_attributes: custom(),
                ..Default::default()
            },
            &no_config(),
        )
        .unwrap();
        assert_eq!(policy.allowed_attributes, vec!["len".to_owned()]);

        // cli [] + config [] → equivalent empty set
        let policy = PolicyResolver::resolve(
            &CliPolicy {
                allowed_attributes: empty(),
                ..Default::default()
            },
            &ConfigPolicy {
                allowed_attributes: empty(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(policy.allowed_attributes.is_empty());

        // both absent → default table
        let policy = PolicyResolver::resolve(&no_cli(), &no_config()).unwrap();
        assert_eq!(policy.allowed_attributes, default_attrs);
    }

    #[test]
    fn explicit_empty_list_is_equivalent_to_absent_for_other_list_keys() {
        let cli = CliPolicy {
            allowed_imports: Some(Vec::new()),
            allowed_read_paths: Some(Vec::new()),
            allowed_write_paths: Some(Vec::new()),
            ..Default::default()
        };
        let policy = PolicyResolver::resolve(&cli, &no_config()).unwrap();
        assert!(policy.allowed_imports.is_empty());
    }

    #[test]
    fn monitor_alert_defaults_and_overrides() {
        let defaults = MonitorAlertConfig::default();
        assert_eq!(defaults.round_fail_streak, 5);
        assert_eq!(defaults.success_rate_window, 600);
        assert_eq!(defaults.success_rate_min, 0.90);
        assert_eq!(defaults.latency_p95_streak, 5);
        assert_eq!(defaults.worker_rss_mib, 256);
        assert_eq!(defaults.zombie_count_max, 0);
        assert_eq!(defaults.toolbridge_block_window, 60);
        assert_eq!(defaults.policy_deny_streak, 10);
        assert_eq!(defaults.probe_fail_streak, 3);
        assert_eq!(defaults.level_round_fail, AlertLevel::Error);
        assert_eq!(defaults.level_latency, AlertLevel::Warn);
        assert_eq!(defaults.level_resource, AlertLevel::Warn);
        assert_eq!(defaults.level_security, AlertLevel::Error);
        assert_eq!(defaults.level_probe, AlertLevel::Error);

        let config = MonitorAlertConfig::from_monitor_section(&json!({
            "alert": {
                "round_fail_streak": 7,
                "success_rate_min": 0.75,
                "probe_fail_streak": 5,
                "level": { "latency": "error", "probe": "off" }
            }
        }))
        .unwrap();
        assert_eq!(config.round_fail_streak, 7);
        assert_eq!(config.success_rate_min, 0.75);
        assert_eq!(config.probe_fail_streak, 5);
        assert_eq!(config.level_latency, AlertLevel::Error);
        assert_eq!(config.level_probe, AlertLevel::Off);
        assert_eq!(config.worker_rss_mib, 256);
    }

    #[test]
    fn monitor_alert_rejects_out_of_range_and_invalid_enums() {
        let error = MonitorAlertConfig::from_table(&json!({ "round_fail_streak": 0 })).unwrap_err();
        assert_eq!(error.key(), "jaz.monitor.alert.round_fail_streak");
        let error =
            MonitorAlertConfig::from_table(&json!({ "success_rate_min": 1.5 })).unwrap_err();
        assert_eq!(error.key(), "jaz.monitor.alert.success_rate_min");
        let error = MonitorAlertConfig::from_table(&json!({ "zombie_count_max": -1 })).unwrap_err();
        assert_eq!(error.key(), "jaz.monitor.alert.zombie_count_max");
        let error = MonitorAlertConfig::from_table(&json!({ "level.probe": "loud" })).unwrap_err();
        assert_eq!(error.key(), "jaz.monitor.alert.level.probe");
        let error =
            MonitorAlertConfig::from_table(&json!({ "probe_fail_streak": "three" })).unwrap_err();
        assert_eq!(error.key(), "jaz.monitor.alert.probe_fail_streak");
    }

    #[test]
    fn monitor_config_never_changes_policy_digest() {
        let policy = PolicyResolver::resolve(&no_cli(), &no_config()).unwrap();
        let _monitor = MonitorAlertConfig::from_monitor_section(
            &json!({ "alert": { "worker_rss_mib": 512 } }),
        )
        .unwrap();
        let again = PolicyResolver::resolve(&no_cli(), &no_config()).unwrap();
        assert_eq!(policy.snapshot_digest, again.snapshot_digest);
        assert!(!policy.snapshot_digest.contains("rss"));
    }

    #[test]
    fn toml_config_is_parsed_and_resolved_with_cli_overrides() {
        let document = r#"
[jaz]
allowed_imports = ["math", "json"]
allowed_read_paths = ["/tmp/jaz/*"]
exec_timeout = 12000
allow_timeout_pragma = false
exec_memory_limit = 268435456
"#;
        let config = ConfigPolicy::from_toml_str(document).unwrap();
        assert_eq!(
            config.allowed_imports,
            Some(vec!["math".into(), "json".into()])
        );
        assert_eq!(config.exec_timeout_ms, Some(12000));
        assert_eq!(config.exec_memory_limit, Some(Some(268435456)));

        // TOML values take effect when the CLI does not conflict with them.
        let policy = PolicyResolver::resolve_from_sources(&json!({}), document).unwrap();
        assert_eq!(policy.exec_timeout_ms, 12000);
        assert_eq!(policy.exec_memory_limit, Some(268435456));
        // A CLI override that disagrees with the config is refused at startup.
        let conflict =
            PolicyResolver::resolve_from_sources(&json!({ "exec_timeout": 15000 }), document)
                .unwrap_err();
        assert_eq!(conflict.key(), "exec_timeout");
        // Matching CLI and TOML values are accepted and produce the same policy.
        let same =
            PolicyResolver::resolve_from_sources(&json!({ "exec_timeout": 12000 }), document)
                .unwrap();
        assert_eq!(same.snapshot_digest, policy.snapshot_digest);
        assert!(!policy.allow_timeout_pragma);
        assert_eq!(
            policy.allowed_imports,
            vec!["math".to_owned(), "json".to_owned()]
        );
        assert_eq!(policy.allowed_read_paths, vec!["/tmp/jaz/*".to_owned()]);
        assert_eq!(policy.snapshot_digest, policy.compute_digest());
        assert_ne!(policy.snapshot_digest, JazPolicy::default().snapshot_digest);
    }

    #[test]
    fn startup_refuses_conflicting_cli_and_toml_before_worker() {
        let document = r#"
[jaz]
allowed_imports = ["os"]
"#;
        let error =
            PolicyResolver::resolve_from_sources(&json!({ "allowed_imports": ["json"] }), document)
                .unwrap_err();
        assert!(error.to_string().contains("allowed_imports"));
        assert!(error.to_string().contains("cli"));
        assert!(error.to_string().contains("config"));

        // Explicit `[]` for allowed_attributes against the default table is a conflict.
        let error = PolicyResolver::resolve_from_sources(&json!({ "allowed_attributes": [] }), "")
            .unwrap_err();
        assert_eq!(error.key(), "allowed_attributes");

        // Invalid values are rejected, never silently downgraded.
        let error =
            PolicyResolver::resolve_from_sources(&json!({ "exec_timeout": 0 }), "").unwrap_err();
        assert_eq!(error.key(), "exec_timeout");
        let error = ConfigPolicy::from_toml_str("[jaz]\nexec_timeout = \"soon\"").unwrap_err();
        assert_eq!(error.key(), "exec_timeout");
    }

    #[test]
    fn absent_or_empty_toml_uses_policy_defaults() {
        let policy = PolicyResolver::resolve_from_toml(&CliPolicy::default(), "").unwrap();
        assert_eq!(policy.allowed_attributes, default_allowed_attributes());
        let abs =
            PolicyResolver::resolve_from_toml(&CliPolicy::default(), "[other]\nx = 1").unwrap();
        assert_eq!(abs.snapshot_digest, policy.snapshot_digest);
    }
}
