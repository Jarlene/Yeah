//! Structured observability for the desktop host (TASK-047).
//!
//! Upstream IDs: IT-121 (metric aggregation), IT-123 (trace/doctor
//! correlation), TC-013 (logs + metrics + audit + doctor). Metrics are keyed
//! by `session × tool × code` so an operator can answer "which session failed
//! which tool with which error" without scanning free-text logs.

use crate::trace::TraceEvent;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MetricBucket {
    pub count: u64,
    pub failures: u64,
    pub total_ms: u64,
    pub max_ms: u64,
}

impl MetricBucket {
    pub fn mean_ms(&self) -> u64 {
        if self.count == 0 {
            0
        } else {
            self.total_ms / self.count
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metrics {
    buckets: BTreeMap<(String, String, Option<String>), MetricBucket>,
}

impl Metrics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one invocation. `code` is `None` on success and the frozen error
    /// code on failure, so the same tool can be split by outcome.
    pub fn record(&mut self, session: &str, tool: &str, code: Option<&str>, duration_ms: u64) {
        let key = (session.to_owned(), tool.to_owned(), code.map(str::to_owned));
        let bucket = self.buckets.entry(key).or_default();
        bucket.count += 1;
        if code.is_some() {
            bucket.failures += 1;
        }
        bucket.total_ms += duration_ms;
        bucket.max_ms = bucket.max_ms.max(duration_ms);
    }

    pub fn bucket(&self, session: &str, tool: &str, code: Option<&str>) -> Option<&MetricBucket> {
        self.buckets
            .get(&(session.to_owned(), tool.to_owned(), code.map(str::to_owned)))
    }

    pub fn count(&self, session: &str, tool: &str, code: Option<&str>) -> u64 {
        self.bucket(session, tool, code)
            .map(|bucket| bucket.count)
            .unwrap_or(0)
    }

    pub fn session_total(&self, session: &str) -> u64 {
        self.buckets
            .iter()
            .filter(|((key, _, _), _)| key == session)
            .map(|(_, bucket)| bucket.count)
            .sum()
    }

    pub fn tool_total(&self, tool: &str) -> u64 {
        self.buckets
            .iter()
            .filter(|((_, key, _), _)| key == tool)
            .map(|(_, bucket)| bucket.count)
            .sum()
    }

    pub fn code_total(&self, code: &str) -> u64 {
        self.buckets
            .iter()
            .filter(|((_, _, key), _)| key.as_deref() == Some(code))
            .map(|(_, bucket)| bucket.count)
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    pub fn to_json(&self) -> Value {
        let mut sessions: BTreeMap<&str, u64> = BTreeMap::new();
        let mut tools: BTreeMap<&str, u64> = BTreeMap::new();
        let mut codes: BTreeMap<&str, u64> = BTreeMap::new();
        let mut series = Vec::new();
        for ((session, tool, code), bucket) in &self.buckets {
            *sessions.entry(session).or_default() += bucket.count;
            *tools.entry(tool).or_default() += bucket.count;
            if let Some(code) = code {
                *codes.entry(code).or_default() += bucket.count;
            }
            series.push(json!({
                "session": session,
                "tool": tool,
                "code": code,
                "count": bucket.count,
                "failures": bucket.failures,
                "mean_ms": bucket.mean_ms(),
                "max_ms": bucket.max_ms,
            }));
        }
        json!({
            "sessions": sessions,
            "tools": tools,
            "codes": codes,
            "series": series,
        })
    }
}

/// One request reconstructed from its trace events. Progress and terminal rows
/// share a `request_id`; the correlation keeps the session/agent context so a
/// failure can be attributed without a second lookup (IT-123).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CorrelatedCall {
    pub request_id: String,
    pub session: Option<String>,
    pub agent: Option<String>,
    pub tool: Option<String>,
    pub method: String,
    pub ok: bool,
    pub code: Option<String>,
    pub duration_ms: u64,
}

pub fn correlate(events: &[TraceEvent]) -> Vec<CorrelatedCall> {
    let mut calls = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    // Later terminal rows win: they carry the final ok/code/duration.
    for event in events.iter().rev() {
        if !seen.insert(event.request_id.clone()) {
            continue;
        }
        calls.push(CorrelatedCall {
            request_id: event.request_id.clone(),
            session: event.session.clone(),
            agent: event.agent.clone(),
            tool: event.tool.clone(),
            method: event.method.clone(),
            ok: event.ok,
            code: event.code.clone(),
            duration_ms: event.duration_ms,
        });
    }
    calls.sort_by(|left, right| left.request_id.cmp(&right.request_id));
    calls
}

/// Map the most common host failures to an operator action. This is the
/// "doctor" half of IT-123: a structured code plus an actionable next step.
pub fn diagnose_code(code: &str) -> (&'static str, &'static str) {
    match code {
        "PERM_DENIED" => (
            "permissions",
            "grant Accessibility/Screen Recording or use observe-only",
        ),
        "HELPER_UNAVAILABLE" | "HOST_UNAVAILABLE" => (
            "helper",
            "rebuild or reinstall the desktop helper, then rerun doctor",
        ),
        "VERSION_MISMATCH" => ("versions", "align host/helper/contract versions"),
        "SNAPSHOT_NOT_FOUND" | "STALE_REF" => (
            "snapshot",
            "take a fresh snapshot and retry with the new ref",
        ),
        "CONCURRENCY_LIMIT" => ("load", "reduce concurrency to the frozen limit"),
        _ => ("runtime", "inspect trace for the request and retry"),
    }
}

pub fn diagnose_trace(events: &[TraceEvent]) -> Vec<Value> {
    correlate(events)
        .into_iter()
        .filter(|call| !call.ok)
        .map(|call| {
            let code = call.code.as_deref().unwrap_or("UNKNOWN");
            let (area, action) = diagnose_code(code);
            json!({
                "request_id": call.request_id,
                "session": call.session,
                "tool": call.tool,
                "code": code,
                "area": area,
                "action": action,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(
        seq: u64,
        request_id: &str,
        session: &str,
        tool: &str,
        ok: bool,
        code: Option<&str>,
    ) -> TraceEvent {
        TraceEvent {
            seq,
            ts_ms: seq,
            session: Some(session.to_owned()),
            agent: Some("agent-1".to_owned()),
            method: "invoke".to_owned(),
            request_id: request_id.to_owned(),
            tool: Some(tool.to_owned()),
            command: None,
            ok,
            code: code.map(str::to_owned),
            disposition: None,
            duration_ms: seq * 2,
        }
    }

    // IT-121: metrics aggregate by session, tool and code.
    #[test]
    fn it_121_metrics_aggregate_by_session_tool_and_code() {
        let mut metrics = Metrics::new();
        metrics.record("sess-a", "desktop_click", None, 10);
        metrics.record("sess-a", "desktop_click", Some("PERM_DENIED"), 30);
        metrics.record("sess-a", "desktop_type", None, 20);
        metrics.record("sess-b", "desktop_click", None, 5);

        assert_eq!(metrics.session_total("sess-a"), 3);
        assert_eq!(metrics.session_total("sess-b"), 1);
        assert_eq!(metrics.tool_total("desktop_click"), 3);
        assert_eq!(metrics.code_total("PERM_DENIED"), 1);
        let click = metrics
            .bucket("sess-a", "desktop_click", None)
            .expect("success bucket");
        assert_eq!(click.count, 1);
        assert_eq!(click.mean_ms(), 10);
        let denied = metrics
            .bucket("sess-a", "desktop_click", Some("PERM_DENIED"))
            .expect("failure bucket");
        assert_eq!(denied.failures, 1);
        assert_eq!(denied.max_ms, 30);

        let json = metrics.to_json();
        assert_eq!(json["sessions"]["sess-a"], 3);
        assert_eq!(json["codes"]["PERM_DENIED"], 1);
    }

    // IT-123: trace rows correlate by request id and the doctor names the area.
    #[test]
    fn it_123_trace_correlation_and_doctor_diagnosis() {
        let events = vec![
            event(
                1,
                "req-1",
                "sess-a",
                "desktop_click",
                false,
                Some("PERM_DENIED"),
            ),
            event(
                2,
                "req-1",
                "sess-a",
                "desktop_click",
                false,
                Some("PERM_DENIED"),
            ),
            event(3, "req-2", "sess-b", "desktop_snapshot", true, None),
        ];
        let calls = correlate(&events);
        assert_eq!(calls.len(), 2);
        let failed = calls
            .iter()
            .find(|call| call.request_id == "req-1")
            .unwrap();
        assert_eq!(failed.session.as_deref(), Some("sess-a"));
        assert_eq!(failed.agent.as_deref(), Some("agent-1"));
        assert!(!failed.ok);

        let diagnosis = diagnose_trace(&events);
        assert_eq!(diagnosis.len(), 1);
        assert_eq!(diagnosis[0]["area"], "permissions");
        assert_eq!(diagnosis[0]["code"], "PERM_DENIED");
    }

    // TC-013: logs, metrics, audit and doctor agree on one failed invocation.
    #[test]
    fn tc_013_logs_metrics_audit_and_doctor_agree() {
        let mut metrics = Metrics::new();
        metrics.record("sess-tc013", "desktop_type", Some("PERM_DENIED"), 42);
        let mut audit = crate::audit::AuditSink::new();
        audit.record(
            "permission.change",
            None,
            std::collections::BTreeMap::from([("code".to_owned(), "PERM_DENIED".to_owned())]),
        );
        let events = vec![event(
            1,
            "req-tc013",
            "sess-tc013",
            "desktop_type",
            false,
            Some("PERM_DENIED"),
        )];
        let calls = correlate(&events);
        let diagnosis = diagnose_trace(&events);
        let status = json!({
            "platform": "macos",
            "permissions": {"accessibility": "denied"},
            "metrics": metrics.to_json(),
            "audit_records": audit.len(),
            "trace_calls": calls.len(),
            "diagnosis": diagnosis,
        });

        assert_eq!(status["metrics"]["codes"]["PERM_DENIED"], 1);
        assert_eq!(status["audit_records"], 1);
        assert_eq!(status["trace_calls"], 1);
        assert_eq!(status["diagnosis"][0]["area"], "permissions");
        assert_eq!(audit.verify().unwrap(), 1);
    }
}
