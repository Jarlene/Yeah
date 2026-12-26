//! Opt-in local shell. Only the owner of a job holds its process group. Neither
//! a PID from the guest nor a handle from an earlier kernel can signal a process.
use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use xai_tty_utils::ProcessScope;

const OUTPUT_BYTES: usize = 128 * 1024;
const FRAME_BYTES: usize = 16 * 1024 - 512; // Leave room for the done envelope.
const MAX_RUNNING: usize = 16;
const MAX_COMPLETED: usize = 64;

#[derive(Default)]
pub struct Bash {
    scope: ProcessScope,
    jobs: Arc<Mutex<VecDeque<Arc<Job>>>>,
}

#[derive(Clone, Copy)]
struct Exit {
    code: i32,
    duration: Duration,
    timed_out: bool,
}

struct Job {
    id: String,
    command: String,
    pid: u32,
    started: Instant,
    output: Mutex<VecDeque<u8>>,
    cancel: CancellationToken,
    exit: watch::Receiver<Option<Exit>>,
}

impl Job {
    fn text(&self) -> String {
        String::from_utf8_lossy(self.output.lock().unwrap().make_contiguous()).into_owned()
    }

    fn row(&self) -> Value {
        let exit = *self.exit.borrow();
        json!({
            "id": self.id, "command": self.command, "pid": self.pid,
            "durationMs": exit.map_or_else(|| self.started.elapsed(), |e| e.duration).as_millis(),
            "status": if exit.is_some() { "finished" } else { "running" },
            "exitCode": exit.map(|e| e.code), "persistent": false,
        })
    }

    async fn wait(&self) -> Result<(), String> {
        self.exit
            .clone()
            .wait_for(Option::is_some)
            .await
            .map(|_| ())
            .map_err(|_| "bash watcher stopped".to_owned())
    }

    fn result(&self) -> Value {
        let exit = *self.exit.borrow();
        json!({
            "running": exit.is_none(), "exit_code": exit.map(|e| e.code),
            "duration": exit.map_or_else(|| self.started.elapsed(), |e| e.duration).as_secs_f64(),
            "output": self.text(), "timed_out": exit.is_some_and(|e| e.timed_out),
        })
    }
}

fn limit(req: &Value) -> Result<Option<Duration>, String> {
    req.get("timeout_ms")
        .map(|v| {
            v.as_u64()
                .filter(|ms| (1..=86_400_000).contains(ms))
                .map(Duration::from_millis)
                .ok_or_else(|| "timeout_ms must be an integer between 1 and 86400000".to_owned())
        })
        .transpose()
}

impl Bash {
    fn start(&self, req: &Value) -> Result<Value, String> {
        let command = req["command"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("expected a shell command")?;
        let deadline = limit(req)?;
        let mut jobs = self.jobs.lock().unwrap();
        if self.scope.is_closed()
            || jobs.iter().filter(|j| j.exit.borrow().is_none()).count() >= MAX_RUNNING
        {
            return Err("bash closed or too many running commands".into());
        }
        let mut cmd = Command::new("bash");
        cmd.args(["-c", &format!("exec 2>&1\n{command}")])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let (mut child, group) = self.scope.spawn(cmd).map_err(|e| e.to_string())?;
        let mut pipe = child.stdout.take().expect("piped stdout");
        let (finished, exit) = watch::channel(None);
        let job = Arc::new(Job {
            id: Uuid::new_v4().to_string(),
            pid: child.id().expect("newly spawned child"),
            command: command.chars().take(512).collect(),
            started: Instant::now(),
            output: Mutex::default(),
            cancel: CancellationToken::new(),
            exit,
        });
        let response = json!({"id":job.id, "pid":job.pid});
        jobs.push_front(job.clone());
        let registry = self.jobs.clone();
        tokio::spawn(async move {
            let drain = async {
                let mut chunk = [0; 8192];
                while let Ok(n) = pipe.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    let mut bytes = job.output.lock().unwrap();
                    let excess = (bytes.len() + n).saturating_sub(OUTPUT_BYTES);
                    bytes.drain(..excess);
                    bytes.extend(&chunk[..n]);
                }
            };
            tokio::pin!(drain);
            let mut drained = false;
            let timer = async {
                match deadline {
                    Some(d) => tokio::time::sleep(d).await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(timer);
            let mut timed_out = false;
            let mut stopped = false;
            let status = loop {
                tokio::select! {
                    status = child.wait() => break status,
                    () = &mut drain, if !drained => { drained = true; continue; }
                    () = job.cancel.cancelled(), if !stopped => {}
                    () = &mut timer, if !stopped => timed_out = true,
                }
                stopped = true;
                let _ = group.kill();
                let _ = child.start_kill();
            };
            // The foreground shell may have left a background descendant holding the pipe.
            let _ = group.kill();
            drop(group);
            if !drained {
                let _ = timeout(Duration::from_secs(1), &mut drain).await;
            }
            let mut jobs = registry.lock().unwrap();
            let _ = finished.send(Some(Exit {
                code: status.ok().and_then(|s| s.code()).unwrap_or(-1),
                duration: job.started.elapsed(),
                timed_out,
            }));
            // Shutdown may already have drained the registry.
            if jobs.is_empty() {
                return;
            }
            // Running jobs first, then newest completions. Never evict a live handle.
            jobs.retain(|j| j.id != job.id);
            let index = jobs
                .iter()
                .position(|j| j.exit.borrow().is_some())
                .unwrap_or(jobs.len());
            jobs.insert(index, job.clone());
            jobs.truncate(index + MAX_COMPLETED);
        });
        Ok(response)
    }

    fn lookup(&self, req: &Value) -> Result<Arc<Job>, String> {
        self.jobs
            .lock()
            .unwrap()
            .iter()
            .find(|j| req["activityId"] == j.id)
            .cloned()
            .ok_or_else(|| "unknown kernel bash activity".into())
    }

    pub async fn request(&self, data: &Value) -> Result<Value, String> {
        match data["action"].as_str() {
            Some("start") => self.start(data),
            Some("output") => Ok(Value::String(self.lookup(data)?.text())),
            Some("poll") => {
                let job = self.lookup(data)?;
                Ok(if job.exit.borrow().is_none() {
                    Value::Null
                } else {
                    job.result()
                })
            }
            Some("wait") => {
                let job = self.lookup(data)?;
                let deadline = limit(data)?;
                // Dropping the callback on a cell interrupt stops its foreground
                // command. A normal timed wait returns a live snapshot instead.
                let interrupted = job.cancel.clone().drop_guard();
                if let Some(d) = deadline {
                    if let Ok(result) = timeout(d, job.wait()).await {
                        result?;
                    }
                } else {
                    job.wait().await?;
                }
                interrupted.disarm();
                Ok(job.result())
            }
            _ => self.activity(data).await,
        }
    }

    pub async fn activity(&self, req: &Value) -> Result<Value, String> {
        match req["action"].as_str() {
            Some("list") => {
                let mut rows: Vec<_> = self.jobs.lock().unwrap().iter().map(|j| j.row()).collect();
                let mut size = 32;
                rows.retain_mut(|row| {
                    if row["status"] == "running"
                        && row.to_string().len() > FRAME_BYTES / MAX_RUNNING - 4
                    {
                        row["command"] = Value::String(
                            row["command"].as_str().unwrap().chars().take(100).collect(),
                        );
                    }
                    size += row.to_string().len() + 1;
                    size <= FRAME_BYTES
                });
                Ok(json!({"activities": rows}))
            }
            Some("tail") => {
                let job = self.lookup(req)?;
                let lines = req
                    .get("lines")
                    .map_or(Some(50), Value::as_u64)
                    .filter(|n| (1..=200).contains(n))
                    .ok_or("lines must be an integer between 1 and 200")?;
                let output = job.text();
                let mut last: Vec<_> = output.lines().rev().take(lines as usize).collect();
                last.reverse();
                let text = last.join("\n");
                let mut tail =
                    &text[text.ceil_char_boundary(text.len().saturating_sub(FRAME_BYTES))..];
                while serde_json::to_string(tail).unwrap().len() + 80 > FRAME_BYTES {
                    tail = &tail[tail.ceil_char_boundary(tail.len() / 4)..];
                }
                Ok(json!({"activityId": job.id, "tail": tail}))
            }
            Some("kill") => {
                let job = self.lookup(req)?;
                let killed = job.exit.borrow().is_none() && !job.cancel.is_cancelled();
                if killed {
                    job.cancel.cancel();
                }
                Ok(json!({"activityId": job.id, "killed": killed}))
            }
            _ => Err("unknown kernel bash action".into()),
        }
    }

    pub async fn shutdown(&self) {
        self.scope.kill_all();
        let jobs = std::mem::take(&mut *self.jobs.lock().unwrap());
        for job in jobs {
            let _ = job.wait().await;
        }
    }
}

impl Drop for Bash {
    fn drop(&mut self) {
        self.scope.kill_all();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shell_handles_and_activity_share_one_bounded_buffer() {
        let bash = Bash::default();
        let handle = bash
            .request(&json!({
                "action":"start", "command": "printf '%0200000d' 1; echo; echo error >&2; exit 7"
            }))
            .await
            .unwrap();
        let id = &handle["id"];
        let result = bash
            .request(&json!({"action":"wait","activityId":id}))
            .await
            .unwrap();
        assert_eq!(result["exit_code"], 7);
        assert_eq!(result["output"].as_str().unwrap().len(), OUTPUT_BYTES);
        let tail = bash
            .activity(&json!({"action":"tail","activityId":id,"lines":1}))
            .await
            .unwrap();
        assert_eq!(tail["tail"], "error");
        assert_eq!(
            bash.activity(&json!({"action":"list"})).await.unwrap()["activities"][0]["status"],
            "finished"
        );
        assert!(
            bash.activity(&json!({"action":"kill","activityId":handle["pid"]}))
                .await
                .is_err()
        );
        assert!(
            bash.activity(&json!({"action":"tail","activityId":id,"lines":201}))
                .await
                .is_err()
        );
        assert_eq!(
            bash.request(&json!({"action":"kill","activityId":id}))
                .await
                .unwrap()["killed"],
            false
        );
    }

    #[tokio::test]
    async fn wait_timeout_keeps_the_handle_but_deadline_and_shutdown_stop_jobs() {
        let bash = Bash::default();
        let start = json!({"action":"start","command":"sleep 15"});
        let handle = bash.request(&start).await.unwrap();
        let id = &handle["id"];
        let snapshot = bash
            .request(&json!({"action":"wait","activityId":id,"timeout_ms":1}))
            .await
            .unwrap();
        assert_eq!(snapshot["running"], true);
        assert_eq!(
            bash.activity(&json!({"action":"kill","activityId":id}))
                .await
                .unwrap()["killed"],
            true
        );
        let result = bash
            .request(&json!({"action":"wait","activityId":id,"timeout_ms":2000}))
            .await
            .unwrap();
        assert_eq!(result["running"], false);
        let timed = bash
            .request(&json!({"action":"start","command":"sleep 15","timeout_ms":10}))
            .await
            .unwrap();
        let result = bash
            .request(&json!({"action":"wait","activityId":timed["id"],"timeout_ms":2000}))
            .await
            .unwrap();
        assert_eq!(result["timed_out"], true);
        let interrupted = bash.request(&start).await.unwrap();
        let wait = json!({"action":"wait","activityId":interrupted["id"]});
        assert!(
            timeout(Duration::from_millis(1), bash.request(&wait))
                .await
                .is_err()
        );
        let result = timeout(Duration::from_secs(2), bash.request(&wait))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result["running"], false);
        bash.request(&start).await.unwrap();
        timeout(Duration::from_secs(2), bash.shutdown())
            .await
            .unwrap();
        assert_eq!(bash.scope.live_count(), 0);
        assert!(bash.request(&start).await.is_err());
    }
}
