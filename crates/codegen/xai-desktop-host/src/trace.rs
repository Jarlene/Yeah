//! Append-only trace log with monotonic sequence numbers and crash-tail recovery.
//!
//! Upstream test IDs: UT-057 (corrupt tail), UT-058 (monotonic seq after recover).

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEvent {
    pub seq: u64,
    pub ts_ms: u64,
    pub method: String,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub duration_ms: u64,
}

#[derive(Debug)]
pub struct TraceLog {
    events: Vec<TraceEvent>,
    next_seq: u64,
    capacity: usize,
}

impl TraceLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            events: Vec::new(),
            next_seq: 1,
            capacity: capacity.max(1),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append(
        &mut self,
        ts_ms: u64,
        method: impl Into<String>,
        request_id: impl Into<String>,
        tool: Option<String>,
        ok: bool,
        code: Option<String>,
        duration_ms: u64,
    ) -> &TraceEvent {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.events.push(TraceEvent {
            seq,
            ts_ms,
            method: method.into(),
            request_id: request_id.into(),
            tool,
            ok,
            code,
            duration_ms,
        });
        if self.events.len() > self.capacity {
            let overflow = self.events.len() - self.capacity;
            self.events.drain(0..overflow);
        }
        self.events.last().expect("append always leaves one event")
    }

    /// Recover from a possibly torn JSONL file. A corrupt tail line is dropped
    /// and reported; earlier records stay intact. Sequence numbers never move
    /// backwards after recovery.
    pub fn recover_jsonl(raw: &str) -> (Self, usize) {
        let mut events = Vec::new();
        let mut dropped = 0usize;
        for line in raw.lines() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<TraceEvent>(line) {
                Ok(event) => events.push(event),
                Err(_) => {
                    dropped += 1;
                    break;
                }
            }
        }
        let next_seq = events.last().map(|event| event.seq + 1).unwrap_or(1);
        let capacity = events.len().max(1024);
        (
            Self {
                events,
                next_seq,
                capacity,
            },
            dropped,
        )
    }

    pub fn events(&self) -> &[TraceEvent] {
        &self.events
    }

    pub fn last_seq(&self) -> u64 {
        self.events.last().map(|event| event.seq).unwrap_or(0)
    }

    pub fn to_jsonl(&self) -> String {
        let mut out = String::new();
        for event in &self.events {
            out.push_str(&serde_json::to_string(event).expect("trace event serializes"));
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // UT-058: trace seq stays monotonic across crash recovery.
    #[test]
    fn ut_058_trace_seq_is_monotonic_after_recovery() {
        let mut log = TraceLog::new(8);
        log.append(1, "status", "r1", None, true, None, 2);
        log.append(2, "permissions", "r2", None, true, None, 1);
        let raw = log.to_jsonl();

        let (mut recovered, dropped) = TraceLog::recover_jsonl(&raw);
        assert_eq!(dropped, 0);
        assert_eq!(recovered.last_seq(), 2);
        recovered.append(3, "health", "r3", None, true, None, 1);
        assert_eq!(recovered.last_seq(), 3);
        assert_eq!(
            recovered.events().iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    // UT-057: a torn tail line is truncated and recovery continues.
    #[test]
    fn ut_057_corrupt_tail_is_truncated() {
        let mut raw = String::new();
        raw.push_str(
            r#"{"seq":1,"ts_ms":1,"method":"status","request_id":"r1","ok":true,"duration_ms":1}"#,
        );
        raw.push('\n');
        raw.push_str(r#"{"seq":2,"ts_ms":2,"method":"permissions""#);
        let (recovered, dropped) = TraceLog::recover_jsonl(&raw);
        assert_eq!(dropped, 1);
        assert_eq!(recovered.events().len(), 1);
        assert_eq!(recovered.last_seq(), 1);
    }
}
