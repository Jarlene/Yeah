use super::*;

use xai_grok_tools::implementations::grok_build::task::backend::SubagentBackend;
use xai_grok_tools::implementations::grok_build::task::coordinator::{
    ChildCompletion, ChildControl, ChildRunOutput, ChildRunRequest, ChildRunner, SendBoxFuture,
    SubagentCoordinator, SubagentProgress,
};
use xai_grok_tools::implementations::grok_build::task::types::{
    AgentMessageSenderResource, SubagentDescribeOutcome, SubagentOwner, SubagentRequest,
    SubagentValidateTypeOutcome,
};
use xai_grok_tools::types::tool::ToolKind;

struct SenderProbeRunner(tokio::sync::mpsc::UnboundedSender<Option<AgentMessageSender>>);
struct SenderProbeControl;

impl ChildControl for SenderProbeControl {
    type ProgressFuture = std::future::Ready<SubagentProgress>;
    fn progress(&self) -> Self::ProgressFuture {
        std::future::ready(Default::default())
    }
    fn cancel(&self) {}
}

impl ChildRunner for SenderProbeRunner {
    type Control = SenderProbeControl;
    type RootControl =
        xai_grok_tools::implementations::grok_build::task::root_control::NoRootControl;
    type CompletionData = ();
    type RunFuture = SendBoxFuture<ChildRunOutput<()>>;
    type ValidateFuture = SendBoxFuture<SubagentValidateTypeOutcome>;
    type DescribeFuture = SendBoxFuture<SubagentDescribeOutcome>;

    fn run(&self, run: ChildRunRequest<Self::Control>) -> Self::RunFuture {
        let sender = self.0.clone();
        Box::pin(async move {
            sender.send(run.agent_message_sender).unwrap();
            std::future::pending().await
        })
    }
    fn validate_type(&self, _: String, _: String) -> Self::ValidateFuture {
        Box::pin(std::future::pending())
    }
    fn describe_type(&self, _: String, _: Option<String>, _: String) -> Self::DescribeFuture {
        Box::pin(std::future::pending())
    }
    fn supports_wake(&self) -> bool {
        true
    }
    fn supports_agent_message_sender(&self) -> bool {
        true
    }
    fn on_completed(&self, _: ChildCompletion<()>, terminal_published: Box<dyn FnOnce() + Send>) {
        terminal_published();
    }
}

async fn mint_test_sender(owner: SubagentOwner) -> Option<AgentMessageSender> {
    mint_test_sender_for(owner, uuid::Uuid::now_v7().to_string()).await
}

async fn mint_test_sender_for(owner: SubagentOwner, id: String) -> Option<AgentMessageSender> {
    let (coordinator_sender, receiver) = SubagentCoordinator::<SenderProbeRunner>::channel();
    let (sender_tx, mut sender_rx) = tokio::sync::mpsc::unbounded_channel();
    let actor = tokio::spawn(
        SubagentCoordinator::from_channel(
            receiver,
            SenderProbeRunner(sender_tx),
            Default::default(),
        )
        .run(),
    );
    let backend = xai_grok_tools::implementations::grok_build::task::backend::ChannelBackend::from_coordinator(coordinator_sender);
    let spawn = tokio::spawn(async move {
        backend
            .spawn(
                SubagentRequest {
                    id,
                    prompt: "work".to_owned(),
                    description: "child".to_owned(),
                    subagent_type: "general-purpose".to_owned(),
                    parent_session_id: "root".to_owned(),
                    parent_prompt_id: None,
                    resume_from: None,
                    cwd: None,
                    runtime_overrides: Default::default(),
                    run_in_background: true,
                    surface_completion: false,
                    await_to_completion: false,
                    fork_context: false,
                    owner,
                    cancel_token: tokio_util::sync::CancellationToken::new(),
                    spawn_root: Default::default(),
                    tool_call_id: None,
                },
                None,
            )
            .await
    });
    let sender = sender_rx.recv().await.unwrap();
    actor.abort();
    spawn.abort();
    sender
}

#[tokio::test(flavor = "current_thread")]
async fn child_rebuild_rejects_coordinator_authority() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (coordinator_sender, _receiver) =
                SubagentCoordinator::<SenderProbeRunner>::channel();
            let mut spec = test_rebuild_spec_default();
            let spec_fields = Arc::get_mut(&mut spec).unwrap();
            spec_fields.prompt_audience = PromptAudience::Subagent;
            spec_fields.subagent_coordinator_sender = Some(coordinator_sender);

            let result = spec
                .build_agent(
                    AgentDefinition::default_grok_build(),
                    xai_grok_agent::DEFAULT_SYSTEM_PROMPT_LABEL,
                )
                .await;
            assert!(matches!(result, Err(AgentBuildError::InvalidConfig(_))));
        })
        .await;
}

fn child_spec(
    sender: Option<AgentMessageSender>,
    active_agent_messages_enabled: bool,
) -> Arc<AgentRebuildSpec> {
    let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut spec = test_rebuild_spec_default();
    let fields = Arc::get_mut(&mut spec).unwrap();
    fields.prompt_audience = PromptAudience::Subagent;
    fields.subagent_depth = 1;
    fields.subagent_event_tx = Some(event_tx);
    fields.agent_message_sender = sender.map(parking_lot::Mutex::new);
    fields.active_agent_messages_enabled = active_agent_messages_enabled;
    spec
}

async fn child_agent(
    definition: AgentDefinition,
    sender: Option<AgentMessageSender>,
    active_agent_messages_enabled: bool,
) -> Agent {
    child_spec(sender, active_agent_messages_enabled)
        .build_agent(definition, xai_grok_agent::DEFAULT_SYSTEM_PROMPT_LABEL)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn resident_child_rotates_only_its_own_attempt_sender() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let id = uuid::Uuid::now_v7().to_string();
            let sender = mint_test_sender_for(SubagentOwner::Task, id.clone())
                .await
                .unwrap();
            let next = mint_test_sender_for(SubagentOwner::Task, id.clone())
                .await
                .unwrap();
            let other = mint_test_sender(SubagentOwner::Task).await.unwrap();
            let mut spec = child_spec(Some(sender.clone()), true);
            Arc::get_mut(&mut spec).unwrap().session_id_str = id.clone();
            let mut definition = AgentDefinition::default_grok_build();
            definition.capability_mode = Some(xai_tool_types::SubagentCapabilityMode::All);
            let build = || {
                spec.build_agent(
                    definition.clone(),
                    xai_grok_agent::DEFAULT_SYSTEM_PROMPT_LABEL,
                )
            };
            let agent = build().await.unwrap();
            let bridge = agent.tool_bridge();
            assert!(!spec.refresh_subagent_sender(bridge, None).await);
            assert!(!spec.refresh_subagent_sender(bridge, Some(other)).await);
            assert!(
                !spec
                    .refresh_subagent_sender(bridge, Some(sender.clone()))
                    .await
            );
            assert!(
                spec.refresh_subagent_sender(bridge, Some(next.clone()))
                    .await
            );
            let rebuilt = build().await.unwrap();
            for agent in [&agent, &rebuilt] {
                let current = agent
                    .tool_bridge()
                    .read_resource::<AgentMessageSenderResource>()
                    .await
                    .unwrap()
                    .0;
                assert!(current.is_new_attempt_for(&id, &sender));
                assert!(!current.is_new_attempt_for(&id, &next));
            }
        })
        .await;
}

async fn assert_no_child_messaging(agent: &Agent) {
    let bridge = agent.tool_bridge();
    assert!(
        bridge
            .read_resource::<AgentMessageSenderResource>()
            .await
            .is_none()
    );
    assert!(
        bridge
            .tool_for_kind(ToolKind::ActiveAgentMessage)
            .await
            .is_none()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn child_rebuild_message_authority_respects_grant_workflow_and_capability_ceiling() {
    use xai_tool_types::SubagentCapabilityMode;

    tokio::task::LocalSet::new()
        .run_until(async {
            let sender = mint_test_sender(SubagentOwner::Task)
                .await
                .expect("non-workflow child sender");
            let mut definition = AgentDefinition::default_grok_build();
            definition.capability_mode = Some(SubagentCapabilityMode::All);
            let agent = child_agent(definition.clone(), Some(sender.clone()), true).await;
            let bridge = agent.tool_bridge();
            assert!(bridge.read_resource::<AgentMessageSenderResource>().await.is_some());
            let backend = bridge
                .read_resource::<
                    xai_grok_tools::implementations::grok_build::task::backend::SubagentBackendResource,
                >()
                .await
                .unwrap();
            assert_eq!(
                backend
                    .backend()
                    .send_active_message(
                        xai_grok_tools::implementations::grok_build::task::types::ActiveAgentMessageRequest::try_new(
                            "child",
                            "follow up",
                        )
                        .unwrap(),
                    )
                    .await,
                xai_grok_tools::implementations::grok_build::task::types::ActiveAgentMessageOutcome::Unsupported,
            );
            assert!(bridge.tool_for_kind(ToolKind::ActiveAgentMessage).await.is_some());

            let ungranted = child_agent(definition.clone(), Some(sender.clone()), false).await;
            assert_no_child_messaging(&ungranted).await;
            let workflow_sender = mint_test_sender(SubagentOwner::workflow("workflow-run")).await;
            assert!(workflow_sender.is_none());
            assert_no_child_messaging(&child_agent(definition.clone(), workflow_sender, true).await)
                .await;
            // The production spawn policy filters the definition; the rebuild must not add messaging back.
            definition.capability_mode = Some(SubagentCapabilityMode::ReadOnly);
            xai_grok_subagent_resolution::apply_child_tool_policy(
                &mut definition,
                Some(SubagentCapabilityMode::ReadOnly),
                true,
            );
            assert_no_child_messaging(&child_agent(definition, Some(sender), true).await).await;
        })
        .await;
}
