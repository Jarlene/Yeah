use crate::app::actions::Action;
use crate::app::agent_view::PromptInputMode;
use crate::app::app_view::InputOutcome;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::*;

fn jaz_mode_update(session_id: &str, active: bool, is_replay: bool) -> AcpClientMessage {
    let update = acp::SessionUpdate::AgentMessageChunk(
        acp::ContentChunk::new(acp_fixtures::text_block("Jaz mode update")).meta(
            serde_json::json!({ "hostTurn": true, "grokJazActive": active })
                .as_object()
                .cloned(),
        ),
    );
    let request = acp_fixtures::session_notification(session_id, update).meta(
        serde_json::json!({ "isReplay": is_replay })
            .as_object()
            .cloned(),
    );
    let (response_tx, _rx) = tokio::sync::oneshot::channel();
    AcpClientMessage::SessionNotification(xai_acp_lib::AcpArgs {
        request,
        response_tx,
    })
}

#[test]
fn live_jaz_mode_changes_bang_input_only_for_the_addressed_session() {
    let mut app = make_app_two_agents();
    handle(jaz_mode_update("sess-owner", true, false), &mut app);
    assert!(!test_agent(&app, AgentId(1)).jaz_active);
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    assert!(agent.jaz_active);
    let key = KeyEvent::new(KeyCode::Char('1'), KeyModifiers::SHIFT);
    agent.handle_prompt_key_for_test(&key);
    assert_eq!(agent.prompt.text(), "!");
    assert!(matches!(
        agent.handle_prompt_key_for_test(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        InputOutcome::Action(Action::SendPrompt(text)) if text == "!"
    ));
    agent.prompt.set_text("");

    handle(jaz_mode_update("sess-owner", false, false), &mut app);
    let agent = app.agents.get_mut(&AgentId(0)).unwrap();
    assert!(!agent.jaz_active);
    agent.handle_prompt_key_for_test(&key);
    assert_eq!(agent.prompt.text(), "");
    assert_eq!(agent.prompt_input_mode, PromptInputMode::Bash);
}

#[test]
fn historical_mode_chunks_do_not_enable_jaz_input() {
    let mut app = make_app_with_agent("sess-test");
    app.agents
        .get_mut(&AgentId(0))
        .unwrap()
        .session
        .loading_replay = true;
    handle(jaz_mode_update("sess-test", true, true), &mut app);
    assert!(!test_agent(&app, AgentId(0)).jaz_active);
}
