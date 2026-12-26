//! Read-only view of the active agent for one Jaz invocation tree.

use xai_chat_state::compaction_utils::{fit_conversation_to_budget, wrap_user_query};
use xai_chat_state::{estimate_conversation_tokens, estimate_item_tokens};
use xai_grok_jaz::{Message, Role};

use super::super::{ConversationItem, SessionActor, construct_user_message_minimal};

pub(super) struct JazContext {
    root_prefix: Vec<ConversationItem>,
    root_task: Option<ConversationItem>,
    budget: u64,
}

impl SessionActor {
    pub(super) async fn jaz_context(
        &self,
        task: Option<&str>,
        pending_skill_information: Option<String>,
    ) -> JazContext {
        let config = self
            .chat_state_handle
            .get_sampling_config()
            .await
            .unwrap_or_default();
        let threshold = u64::from(self.compaction.threshold_percent.get().min(100));
        let budget = config.context_window.get().saturating_mul(threshold) / 100;
        let mut root_prefix = Vec::new();
        // Manual JS can request a child but never needs a model-facing root.
        if let Some(task) = task {
            // Rebuild from agent inputs. Copying the first user message could expose
            // a real chat turn on resume or after compaction.
            let cwd = self
                .display_cwd
                .get()
                .map(|s| s.as_str())
                .unwrap_or(&self.session_info.cwd);
            root_prefix.push(ConversationItem::user(construct_user_message_minimal(
                std::path::Path::new(cwd),
                None,
            )));
            if let Some(rules) = self
                .agent
                .borrow()
                .prompt_context()
                .format_agents_md_section()
            {
                root_prefix.push(ConversationItem::project_instructions(rules));
            }
            if !self.is_chat_kind
                && let Some(listing) = self.tool_bridge_handle().skill_listing_snapshot().await
            {
                root_prefix.push(ConversationItem::system_reminder(listing.text));
            }
            // Only the original user task may select a skill. Never scan JS,
            // observations, child prompts, or arbitrary SDK input fields.
            let skill = match pending_skill_information {
                Some(info) => Some(info),
                None => self.interjection_skill_information(task).await,
            };
            if let Some(info) = skill {
                root_prefix.push(ConversationItem::system_reminder(info));
            }
        }
        JazContext {
            root_prefix,
            root_task: task
                .filter(|s| !s.is_empty())
                .map(|s| ConversationItem::user(wrap_user_query(s))),
            budget,
        }
    }
}

impl JazContext {
    pub(super) fn items(
        &self,
        messages: Vec<Message>,
        root: bool,
    ) -> Result<Vec<ConversationItem>, String> {
        let mut messages = messages.into_iter();
        let Some(Message {
            role: Role::System,
            mut content,
        }) = messages.next()
        else {
            return Err("Missing Jaz execution instructions.".into());
        };
        content.push_str(
            "\nApply workspace and skill instructions using only the JavaScript bindings above. \
             Never emit native tool calls or Markdown. Output only a complete JavaScript script.",
        );
        let mut items = vec![ConversationItem::system(content)];
        if root {
            items.extend_from_slice(&self.root_prefix);
        }
        // Keep the protocol and selected instructions intact. Fit only the
        // private Jaz transcript, leaving the chat actor and JS heap untouched.
        let mut available = self
            .budget
            .saturating_sub(estimate_conversation_tokens(&items));
        let mut history = Vec::with_capacity(messages.len());
        for message in messages {
            history.push(match message.role {
                Role::User => ConversationItem::user(message.content),
                Role::Assistant => ConversationItem::assistant(message.content),
                Role::System => return Err("Unexpected system message in Jaz history.".into()),
            });
        }
        // A REPL observation also has the user role. Re-anchor a trimmed
        // transcript from the original request, never from observation text.
        if root
            && let Some(task) = &self.root_task
            && estimate_conversation_tokens(&history) > available
        {
            available = available.saturating_sub(estimate_item_tokens(task));
            items.push(task.clone());
        }
        if available == 0 || history.is_empty() {
            return Err("No room for the Jaz task in the active model's context window.".into());
        }
        items.extend(fit_conversation_to_budget(history, available));
        if estimate_conversation_tokens(&items) > self.budget {
            return Err(
                "Jaz instructions and task exceed the active model's context window.".into(),
            );
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: Role, content: &str) -> Message {
        Message {
            role,
            content: content.into(),
        }
    }

    #[test]
    fn budget_keeps_js_contract_and_recent_feedback() {
        let context = JazContext {
            root_prefix: vec![ConversationItem::project_instructions("project-only")],
            root_task: Some(ConversationItem::user("root-only")),
            budget: 120,
        };
        let messages = vec![
            message(Role::System, "JS bindings"),
            message(Role::User, &"old".repeat(400)),
            message(Role::Assistant, "print(21)"),
            message(Role::User, "Named inputs:\n21"),
        ];
        let items = context.items(messages.clone(), true).unwrap();
        assert!(estimate_conversation_tokens(&items) <= context.budget);
        assert!(
            items
                .first()
                .unwrap()
                .text_content()
                .ends_with("JavaScript script.")
        );
        assert_eq!(items.len(), 5);
        assert!(items.iter().any(|i| i.text_content() == "root-only"));
        assert_eq!(items.last().unwrap().text_content(), "Named inputs:\n21");
        let child = context.items(messages.clone(), false).unwrap();
        assert_eq!(child.len(), 3);
        assert!(!child.iter().any(|i| i.text_content().contains("-only")));
        let too_small = JazContext {
            budget: 1,
            ..context
        };
        assert!(too_small.items(messages, true).is_err());
    }

    #[tokio::test]
    async fn resolves_real_skill_only_for_explicit_root_task() {
        use super::super::super::support::build_actor;
        use xai_grok_tools::implementations::skills::types::SkillInfo;

        tokio::task::LocalSet::new()
            .run_until(async {
                let (actor, _rx) = build_actor().await;
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("SKILL.md");
                std::fs::write(&path, "Selected body for $ARGUMENTS").unwrap();
                let skill = SkillInfo {
                    name: "jaz-test".into(),
                    description: "Test description".into(),
                    path: path.to_string_lossy().into_owned(),
                    ..Default::default()
                };
                let disabled = SkillInfo {
                    name: "jaz-disabled".into(),
                    enabled: false,
                    path: dir
                        .path()
                        .join("disabled.md")
                        .to_string_lossy()
                        .into_owned(),
                    body: Some("Disabled body".into()),
                    ..Default::default()
                };
                let bridge = actor.tool_bridge_handle();
                bridge
                    .seed_skill_discovery(
                        Some(dir.path().to_owned()),
                        None,
                        vec![skill, disabled],
                        None,
                        Some(256_000),
                        None,
                        Default::default(),
                    )
                    .await;
                let announced = bridge.get_announced_skill_names().await;
                actor
                    .chat_state_handle
                    .push_user_message(ConversationItem::user("private-chat"));
                let before = actor.chat_state_handle.get_conversation().await;
                let context = actor.jaz_context(Some("/jaz-test foo"), None).await;
                assert_eq!(context.budget, 217_600);
                let render = |context: &JazContext, root| {
                    context
                        .items(
                            vec![
                                message(Role::System, "JS"),
                                message(Role::User, "task input"),
                            ],
                            root,
                        )
                        .unwrap()
                        .iter()
                        .map(ConversationItem::text_content)
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let root = render(&context, true);
                assert!(root.contains("<user_info>"));
                assert!(root.contains("<skill_information>"));
                assert!(root.contains("Selected body for foo"));
                assert!(!root.contains("private-chat"));
                let child = render(&context, false);
                assert!(!child.contains("<user_info>"));
                assert!(!child.contains("jaz-test"));
                assert!(!child.contains("Selected body"));
                let mention = actor.jaz_context(Some("describe /jaz-test"), None).await;
                let root = render(&mention, true);
                assert!(root.contains("jaz-test"));
                assert!(!root.contains("Selected body"));
                let disabled = actor.jaz_context(Some("/jaz-disabled"), None).await;
                let root = render(&disabled, true);
                assert!(!root.contains("Disabled body"));
                assert!(!root.contains("<skill_information>"));
                let pending = actor
                    .jaz_context(Some("/jaz-test foo"), Some("already loaded".into()))
                    .await;
                let root = render(&pending, true);
                assert!(root.contains("already loaded"));
                assert!(!root.contains("Selected body"));
                assert_eq!(bridge.get_announced_skill_names().await, announced);
                assert_eq!(
                    actor.chat_state_handle.get_conversation().await.len(),
                    before.len()
                );
            })
            .await;
    }
}
