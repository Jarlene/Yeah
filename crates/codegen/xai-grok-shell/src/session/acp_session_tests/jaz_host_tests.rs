//! TASK-014 host wiring: `/jaz code` on the real SessionActor path reaches
//! the isolated CPython worker and records a v2 turn.

use super::support::*;
use super::*;

async fn test_actor() -> (
    SessionActor,
    tokio::sync::mpsc::UnboundedReceiver<crate::session::replay_events::SessionEvent>,
) {
    let (gateway_tx, _gateway_rx) =
        tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
    let (persistence_tx, _persistence_rx) =
        tokio::sync::mpsc::unbounded_channel::<PersistenceMsg>();
    create_test_actor_ex(0, 256_000, 85, gateway_tx, persistence_tx).await
}

fn last_text(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::session::replay_events::SessionEvent>,
) -> String {
    let mut last = String::new();
    while let Ok(event) = rx.try_recv() {
        if let crate::session::replay_events::SessionEvent::Notification(
            crate::session::replay_events::SessionNotification::Acp(notification),
        ) = event
        {
            if let acp::SessionUpdate::AgentMessageChunk(chunk) = &notification.update {
                let value = serde_json::to_value(chunk).unwrap();
                if let Some(text) = value.pointer("/content/text").and_then(|v| v.as_str()) {
                    last.push_str(text);
                }
            }
        }
    }
    last
}

#[tokio::test]
async fn jaz_code_reaches_the_cpython_worker_through_the_host() {
    if xai_grok_jaz::python_runtime::discover(
        None,
        &xai_grok_jaz::python_runtime::automatic_candidates(),
        &xai_grok_jaz::python_runtime::ProcessProber,
    )
    .is_err()
    {
        eprintln!("no CPython >= 3.12 on host; skipping host e2e");
        return;
    }
    let local = tokio::task::LocalSet::new();
    let (actor, mut rx) = local.run_until(test_actor()).await;
    local
        .run_until(async {
            let _ = actor
                .execute_jaz_command("code print('JAZ_HOST_READY', 1 + 1)")
                .await;
        })
        .await;
    let text = last_text(&mut rx);
    assert!(
        text.contains("JAZ_HOST_READY") && text.contains("2"),
        "host /jaz code did not run Python: {text:?}"
    );
    assert!(text.contains("Jaz code result"), "{text}");
    // The worker carries live variables across host cells.
    local
        .run_until(async {
            let _ = actor
                .execute_jaz_command("code seed = 41; print(seed)")
                .await;
        })
        .await;
    let text = last_text(&mut rx);
    assert!(text.contains("41"), "{text}");
}

#[tokio::test]
async fn jaz_vars_reports_live_python_types_through_the_host() {
    if xai_grok_jaz::python_runtime::discover(
        None,
        &xai_grok_jaz::python_runtime::automatic_candidates(),
        &xai_grok_jaz::python_runtime::ProcessProber,
    )
    .is_err()
    {
        eprintln!("no CPython >= 3.12 on host; skipping host e2e");
        return;
    }
    let local = tokio::task::LocalSet::new();
    let (actor, mut rx) = local.run_until(test_actor()).await;
    local
        .run_until(async {
            let _ = actor.execute_jaz_command("code answer = 42").await;
        })
        .await;
    let _ = last_text(&mut rx);
    local
        .run_until(async {
            let _ = actor.execute_jaz_command("vars").await;
        })
        .await;
    let text = last_text(&mut rx);
    assert!(text.contains("Jaz variables"), "{text}");
    assert!(text.contains("\"answer\""), "{text}");
}
