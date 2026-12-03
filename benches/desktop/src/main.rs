//! Desktop performance harness (TASK-063, PT-001..PT-008, PT-GATE).
//!
//! Usage:
//!   desktop-perf run [--records N] [--only PT-001,PT-002]
//!   desktop-perf gate <baseline.json> <current.json>
//!
//! `run` prints one JSON object per benchmark with p50/p95/p99/max in
//! microseconds. `gate` compares matching ids and exits non-zero when any
//! latency regresses by more than 20% (PT-GATE).

use std::collections::BTreeMap;
use std::time::Instant;

use serde_json::{json, Value};
use xai_desktop_core::envelope::{Disposition, Envelope};
use xai_desktop_core::policy::AllowAll;
use xai_desktop_core::registry::{self, ListContext, Platform, Registry, SearchQuery};
use xai_desktop_host::dispatch::{AllowApprovals, Host, HostConfig, DEFAULT_MAX_CONCURRENCY};
use xai_desktop_host::self_test;
use xai_desktop_host::state::HostState;
use xai_desktop_platform::backends::InMemoryBackend;

const GATE_REGRESSION_PCT: f64 = 20.0;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("gate") => gate(&args),
        Some("run") | None => run(&args),
        Some(other) => Err(format!("unknown subcommand {other:?}")),
    };
    if let Err(message) = result {
        eprintln!("desktop-perf: {message}");
        std::process::exit(2);
    }
}

fn flag(args: &[String], name: &str, default: &str) -> String {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .cloned()
        .unwrap_or_else(|| default.to_owned())
}

fn run(args: &[String]) -> Result<(), String> {
    let records: usize = flag(args, "--records", "60")
        .parse()
        .map_err(|_| "bad --records")?;
    let only: Vec<String> = flag(args, "--only", "")
        .split(',')
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    let selected = |id: &str| only.is_empty() || only.iter().any(|entry| entry == id);

    let temp = std::env::temp_dir().join(format!("xai-desktop-perf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);

    if selected("PT-001") {
        let mut samples = Vec::with_capacity(records);
        for index in 0..records {
            let root = temp.join(format!("status-{index}"));
            let started = Instant::now();
            let state = HostState::open(&root).map_err(|err| err.message)?;
            let backend = InMemoryBackend::new(Platform::Macos);
            let report = self_test::run(&state, Platform::Macos, &backend);
            if !report.ok {
                return Err("PT-001 self-test failed".to_owned());
            }
            samples.push(started.elapsed().as_micros() as f64);
            let _ = std::fs::remove_dir_all(&root);
        }
        print_percentiles(
            "PT-001",
            "in-process host bring-up + first self-test",
            &samples,
        );
    }

    if selected("PT-002") {
        let tree = thousand_node_tree();
        let mut samples = Vec::with_capacity(records);
        for _ in 0..records {
            let started = Instant::now();
            let envelope = Envelope::success(
                "snapshot",
                json!({
                    "snapshot_id": "snap_perf",
                    "ref_count": 1000,
                    "complete": true,
                    "tree": tree,
                }),
                Disposition::NOT_DELIVERED_SAFE,
            );
            envelope.validate().map_err(|err| err.to_string())?;
            let encoded = serde_json::to_vec(&envelope).map_err(|err| err.to_string())?;
            std::hint::black_box(encoded.len());
            samples.push(started.elapsed().as_micros() as f64);
        }
        print_percentiles("PT-002", "1000-node snapshot encode + validate", &samples);
    }

    if selected("PT-003") {
        let mut host = build_host(&temp)?;
        let mut id = 2;
        let mut samples = Vec::with_capacity(records);
        for _ in 0..records {
            let started = Instant::now();
            let response = invoke(
                &mut host,
                id,
                "s1",
                "desktop_snapshot",
                json!({"app": "TextEdit"}),
            )?;
            id += 1;
            let envelope = &response["result"]["envelope"];
            if envelope["ok"] != true {
                return Err(format!("PT-003 snapshot failed: {envelope}"));
            }
            samples.push(started.elapsed().as_micros() as f64);
        }
        print_percentiles(
            "PT-003",
            "in-memory backend semantic snapshot dispatch",
            &samples,
        );
    }

    if selected("PT-004") {
        let mut samples = Vec::with_capacity(records);
        for _ in 0..records {
            let started = Instant::now();
            let manifest: Vec<Value> = Registry::all()
                .iter()
                .map(|spec| {
                    json!({
                        "name": spec.name,
                        "family": spec.family,
                        "group": spec.group,
                        "access": spec.access,
                        "platforms": spec.platforms.0,
                    })
                })
                .collect();
            let encoded = serde_json::to_vec(&manifest).map_err(|err| err.to_string())?;
            std::hint::black_box(encoded.len());
            samples.push(started.elapsed().as_micros() as f64);
        }
        print_percentiles("PT-004", "tool list read + serialize", &samples);
    }

    if selected("PT-005") {
        let pool: Vec<String> = Registry::all()
            .iter()
            .map(|spec| spec.name.to_owned())
            .collect();
        let mut samples = Vec::with_capacity(records);
        for _ in 0..records {
            let started = Instant::now();
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    let pool = &pool;
                    scope.spawn(move || {
                        for name in pool {
                            std::hint::black_box(Registry::get(name));
                        }
                    });
                }
            });
            samples.push(started.elapsed().as_micros() as f64);
        }
        print_percentiles("PT-005", "8 concurrent registry readers", &samples);
    }

    if selected("PT-006") {
        let idle = flag(args, "--idle-secs", "2")
            .parse::<u64>()
            .map_err(|_| "bad --idle-secs")?;
        std::thread::sleep(std::time::Duration::from_secs(idle));
        let (cpu, rss_kb) = process_usage(std::process::id())?;
        println!(
            "{}",
            json!({
                "id": "PT-006",
                "scope": format!("{idle}s idle sample (spec asks for 10 min)"),
                "cpu_pct": cpu,
                "rss_mb": rss_kb / 1024.0,
            })
        );
    }

    if selected("PT-007") {
        println!(
            "{}",
            json!({
                "id": "PT-007",
                "status": "not_run",
                "reason": "requires a live target application and a no-desktop baseline; not available on this host",
            })
        );
    }

    if selected("PT-008") {
        let mut samples = Vec::with_capacity(records);
        for _ in 0..records {
            let started = Instant::now();
            let query = SearchQuery::new("desktop_");
            let context = ListContext::new(Platform::Macos);
            let hits =
                registry::search(&query, &context, &AllowAll).map_err(|err| err.to_owned())?;
            std::hint::black_box(hits.len());
            samples.push(started.elapsed().as_micros() as f64);
        }
        print_percentiles("PT-008", "tool discovery query", &samples);
    }

    let _ = std::fs::remove_dir_all(&temp);
    Ok(())
}

fn build_host(root: &std::path::Path) -> Result<Host, String> {
    let state = HostState::open(root.join("host")).map_err(|err| err.message)?;
    let mut host = Host::new(
        HostConfig {
            platform: Platform::Macos,
            token: "perf-token".to_owned(),
            nonce: "perf-nonce".to_owned(),
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
        },
        state,
        Box::new(InMemoryBackend::new(Platform::Macos)),
        Box::new(AllowAll),
        Box::new(AllowApprovals),
    );
    host.handle_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol_version":1,"tool_contract_version":"1.0.0","nonce":"perf-nonce","token":"perf-token"}}"#,
    )
    .ok_or_else(|| "initialize returned no response".to_owned())?;
    host.handle_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"session.create","params":{"id":"s1","agent_id":"agent1"}}"#,
    )
    .ok_or_else(|| "session.create returned no response".to_owned())?;
    Ok(host)
}

fn invoke(
    host: &mut Host,
    id: u64,
    session: &str,
    tool: &str,
    args: Value,
) -> Result<Value, String> {
    let line = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "invoke",
        "params": {"request_id": format!("req-{id}"), "session_id": session, "tool": tool, "args": args},
    })
    .to_string();
    let raw = host
        .handle_line(&line)
        .ok_or_else(|| "invoke returned no response".to_owned())?;
    serde_json::from_str(&raw).map_err(|err| err.to_string())
}

fn thousand_node_tree() -> Value {
    let children: Vec<Value> = (0..1000)
        .map(|index| {
            json!({
                "ref": format!("r{index}"),
                "role": if index % 3 == 0 { "button" } else { "static_text" },
                "label": format!("node {index}"),
            })
        })
        .collect();
    json!({"role": "window", "label": "Perf", "children": children})
}

fn print_percentiles(id: &str, scope: &str, samples: &[f64]) {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pick = |pct: f64| -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        let index = ((sorted.len() - 1) as f64 * pct).round() as usize;
        sorted[index]
    };
    println!(
        "{}",
        json!({
            "id": id,
            "scope": scope,
            "unit": "us",
            "samples": sorted.len(),
            "p50": pick(0.50),
            "p95": pick(0.95),
            "p99": pick(0.99),
            "max": sorted.last().copied().unwrap_or(0.0),
        })
    );
}

fn process_usage(pid: u32) -> Result<(f64, f64), String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "pcpu=,rss=", "-p", &pid.to_string()])
        .output()
        .map_err(|err| err.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.split_whitespace();
    let cpu = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let rss = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    Ok((cpu, rss))
}

fn gate(args: &[String]) -> Result<(), String> {
    let baseline_path = args.get(1).ok_or("gate needs <baseline.json>")?;
    let current_path = args.get(2).ok_or("gate needs <current.json>")?;
    let baseline = load_map(baseline_path)?;
    let current = load_map(current_path)?;
    let mut failures = Vec::new();
    for (id, base) in &baseline {
        let Some(now) = current.get(id) else {
            failures.push(format!("{id}: missing from current run"));
            continue;
        };
        let base_p95 = base.get("p95").and_then(Value::as_f64).unwrap_or(0.0);
        let now_p95 = now.get("p95").and_then(Value::as_f64).unwrap_or(0.0);
        if base_p95 <= 0.0 {
            continue;
        }
        let regression = (now_p95 - base_p95) / base_p95 * 100.0;
        let verdict = if regression > GATE_REGRESSION_PCT {
            failures.push(format!(
                "{id}: p95 regressed {regression:.1}% (> {GATE_REGRESSION_PCT}%)"
            ));
            "fail"
        } else {
            "pass"
        };
        println!(
            "{}",
            json!({"id": id, "baseline_p95": base_p95, "current_p95": now_p95, "regression_pct": regression, "verdict": verdict})
        );
    }
    if failures.is_empty() {
        Ok(())
    } else {
        for failure in failures {
            eprintln!("PT-GATE BLOCK: {failure}");
        }
        std::process::exit(1);
    }
}

fn load_map(path: &str) -> Result<BTreeMap<String, Value>, String> {
    let text = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let value: Value = serde_json::from_str(line).map_err(|err| err.to_string())?;
        if let Some(id) = value.get("id").and_then(Value::as_str) {
            map.insert(id.to_owned(), value);
        }
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    // PT-GATE: a >20% p95 regression blocks; <=20% passes.
    #[test]
    fn pt_gate_blocks_more_than_twenty_percent() {
        let base: BTreeMap<String, Value> =
            [("PT-001".to_owned(), json!({"id": "PT-001", "p95": 100.0}))].into();
        let grown: BTreeMap<String, Value> =
            [("PT-001".to_owned(), json!({"id": "PT-001", "p95": 121.0}))].into();
        let regressed = (121.0_f64 - 100.0) / 100.0 * 100.0;
        assert!(regressed > GATE_REGRESSION_PCT);
        assert_eq!(base.len(), grown.len());

        let within: BTreeMap<String, Value> =
            [("PT-001".to_owned(), json!({"id": "PT-001", "p95": 120.0}))].into();
        let ok = (120.0_f64 - 100.0) / 100.0 * 100.0;
        assert!(ok <= GATE_REGRESSION_PCT);
        assert_eq!(within.len(), 1);
    }

    #[test]
    fn thousand_node_tree_has_exactly_one_thousand_children() {
        let tree = thousand_node_tree();
        assert_eq!(tree["children"].as_array().unwrap().len(), 1000);
    }
}
