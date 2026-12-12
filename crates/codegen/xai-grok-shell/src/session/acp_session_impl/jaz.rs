//! Connect the Jaz REPL to the active Grok model and permissioned tools.

use std::cell::Cell;

use serde_json::Value;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use xai_grok_jaz::{Evaluation, Event, Host, Message, Role, Session, ToolSpec};
use xai_grok_tools::types::tool::ToolKind;

use super::*;

#[derive(Default)]
pub(crate) struct JazState {
    active: Cell<bool>,
    session: Mutex<Session>,
}

#[derive(Debug, PartialEq, Eq)]
enum JazCommand<'a> {
    Open,
    Exit,
    Variables,
    Clear,
    Help,
    Code(&'a str),
    Prompt(&'a str),
}

impl<'a> JazCommand<'a> {
    fn parse(input: &'a str) -> Self {
        match input.trim() {
            "" => Self::Open,
            "exit" => Self::Exit,
            "vars" => Self::Variables,
            "clear" => Self::Clear,
            "help" | "code" => Self::Help,
            input => match input.split_once(char::is_whitespace) {
                Some(("code", code)) => Self::Code(code.trim_start()),
                _ => Self::Prompt(input),
            },
        }
    }
}

type HostReply<T> = oneshot::Sender<Result<T, String>>;

enum Request {
    Complete(Vec<Message>, HostReply<String>),
    Tool(String, Value, HostReply<Value>),
    Event(Event),
}

struct GrokJazHost {
    requests: mpsc::UnboundedSender<Request>,
    tools: Vec<ToolSpec>,
}

impl GrokJazHost {
    async fn request<T>(&self, build: impl FnOnce(HostReply<T>) -> Request) -> Result<T, String> {
        let (reply, result) = oneshot::channel();
        self.requests
            .send(build(reply))
            .map_err(|_| "Jaz turn ended".to_owned())?;
        result.await.map_err(|_| "Jaz turn ended".to_owned())?
    }
}

#[async_trait::async_trait]
impl Host for GrokJazHost {
    async fn complete(&self, messages: &[Message]) -> Result<String, String> {
        self.request(|reply| Request::Complete(messages.to_vec(), reply))
            .await
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.tools.clone()
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, String> {
        if !self.tools.iter().any(|tool| tool.name == name) {
            return Err(format!("Tool `{name}` is unavailable in this Jaz session"));
        }
        self.request(|reply| Request::Tool(name.to_owned(), arguments, reply))
            .await
    }

    fn event(&self, event: Event) {
        let _ = self.requests.send(Request::Event(event));
    }
}

struct JazSampling {
    client: xai_grok_sampler::SamplingClient,
    model: Option<String>,
    conversation_id: String,
}

impl SessionActor {
    pub(super) fn jaz_available(&self) -> bool {
        !self.is_chat_kind && !self.startup_hints.is_subagent
    }

    pub(super) fn jaz_mode_active(&self) -> bool {
        self.jaz.active.get()
    }

    pub(super) async fn execute_jaz_command(&self, input: &str) -> PromptTurnResult {
        let reply = match JazCommand::parse(input) {
            JazCommand::Open => {
                self.jaz.active.set(true);
                "**Jaz mode active**\n\nSend a task, use `/jaz code <Rust>` to evaluate code, \
                 `/jaz vars` to inspect variables, or `/jaz exit` to return to Grok."
                    .to_owned()
            }
            JazCommand::Exit => {
                self.jaz.active.set(false);
                "**Jaz mode closed**".to_owned()
            }
            JazCommand::Variables => {
                let session = self.jaz.session.lock().await;
                let variables = serde_json::to_value(session.variables()).unwrap_or(Value::Null);
                format!("**Jaz variables**\n\n{}", render_value(&variables))
            }
            JazCommand::Clear => {
                self.jaz.session.lock().await.clear();
                "Jaz variables and history cleared.".to_owned()
            }
            JazCommand::Help => "Usage: `/jaz [task | code <Rust> | vars | clear | exit]`".into(),
            command => return self.run_jaz(command).await,
        };
        self.send_host_turn_slash_command_output(&reply).await;
        ok_end_turn(0, None)
    }

    pub(super) async fn execute_jaz_prompt(
        &self,
        blocks: &[acp::ContentBlock],
    ) -> PromptTurnResult {
        let mut lines = Vec::new();
        for block in blocks {
            match block {
                acp::ContentBlock::Text(text) => lines.push(text.text.as_str()),
                _ => {
                    self.send_host_turn_slash_command_output(
                        "Jaz accepts text input. Use `/jaz exit` to send attachments in Grok.",
                    )
                    .await;
                    return ok_end_turn(0, None);
                }
            }
        }
        let text = lines.join("\n");
        self.run_jaz(JazCommand::Prompt(&text)).await
    }

    async fn run_jaz(&self, command: JazCommand<'_>) -> PromptTurnResult {
        let intent = match command {
            JazCommand::Code(text) | JazCommand::Prompt(text) => text,
            _ => unreachable!("Jaz control commands are routed before evaluation"),
        };
        let bridge = self.tool_bridge_handle();
        let tools = bridge
            .tool_definitions_builtins_only()
            .await
            .into_iter()
            .filter_map(|definition| {
                let tool = definition.function;
                jaz_tool_allowed(bridge.tool_kind(&tool.name)).then(|| ToolSpec {
                    name: tool.name,
                    description: clean_preview(tool.description.as_deref().unwrap_or(""), 600),
                    parameters: tool.parameters,
                })
            })
            .collect();
        let (requests, mut pending) = mpsc::unbounded_channel();
        let host = Arc::new(GrokJazHost { requests, tools });
        let cancel = CancellationToken::new();
        let _turn_cancel = cancel.clone().drop_guard();
        let mut session = self.jaz.session.lock().await;
        let run = async {
            match command {
                JazCommand::Code(code) => session.eval(code, host, cancel).await.map(render_eval),
                JazCommand::Prompt(task) => session
                    .prompt(task, host, cancel)
                    .await
                    .map(|value| format!("**Jaz result**\n\n{}", render_value(&value))),
                _ => unreachable!("Jaz control commands are routed before evaluation"),
            }
        };
        tokio::pin!(run);
        let mut sampling = None;
        let result = {
            let service = async {
                while let Some(request) = pending.recv().await {
                    match request {
                        Request::Complete(messages, reply) => {
                            let result = self.complete_jaz(&mut sampling, messages).await;
                            let _ = reply.send(result);
                        }
                        Request::Tool(name, arguments, reply) => {
                            let model = sampling.as_ref().and_then(|s| s.model.clone());
                            let result =
                                self.execute_jaz_tool(&name, arguments, model, intent).await;
                            let _ = reply.send(result);
                        }
                        Request::Event(event) => self.render_jaz_event(event).await,
                    }
                }
            };
            // A timed-out Jaz cell must be able to end while the host is awaiting
            // inference or tool approval. Dropping the service cancels that wait.
            tokio::select! {
                result = &mut run => result,
                () = service => run.await,
            }
        };
        while let Ok(Request::Event(event)) = pending.try_recv() {
            self.render_jaz_event(event).await;
        }
        let response = result.unwrap_or_else(|error| format!("**Jaz error**\n\n{error}"));
        self.send_host_turn_slash_command_output(&response).await;
        ok_end_turn(0, None)
    }

    async fn complete_jaz(
        &self,
        sampling: &mut Option<JazSampling>,
        messages: Vec<Message>,
    ) -> Result<String, String> {
        if sampling.is_none() {
            let client = self
                .prepare_chat_completion(false)
                .await
                .map_err(|error| error.to_string())?;
            let model = self
                .chat_state_handle
                .get_sampling_config()
                .await
                .map(|c| c.model);
            *sampling = Some(JazSampling {
                client,
                model,
                conversation_id: format!("jaz-{}", uuid::Uuid::new_v4()),
            });
        }
        let sampling = sampling.as_ref().expect("Jaz sampling client initialized");
        let request = ConversationRequest {
            items: messages
                .into_iter()
                .map(|message| match message.role {
                    Role::System => ConversationItem::system(message.content),
                    Role::User => ConversationItem::user(message.content),
                    Role::Assistant => ConversationItem::assistant(message.content),
                })
                .collect(),
            model: sampling.model.clone(),
            max_output_tokens: Some(4096),
            x_grok_conv_id: Some(sampling.conversation_id.clone()),
            x_grok_req_id: Some(format!("xai-jaz-{}", uuid::Uuid::new_v4())),
            x_grok_session_id: Some(self.session_id_string()),
            x_grok_agent_id: Some(xai_grok_telemetry::id::agent_id()),
            ..Default::default()
        };
        let response = sampling
            .client
            .conversation_collect_with_idle_timeout(request, self.inference_idle_timeout)
            .await
            .map_err(|error| error.to_string())?;
        Ok(response.assistant_text())
    }

    async fn render_jaz_event(&self, event: Event) {
        let message = match event {
            Event::ReplRestarted { depth: 0 } => {
                "\n\n_Jaz restarted the Rust REPL after an interrupted cell. The variables were cleared._\n"
                    .to_owned()
            }
            Event::ModelStarted { depth: 0 } => "\n\n_Jaz is requesting code._\n".to_owned(),
            Event::CodeStarted { depth, source } => {
                let heading = if depth == 0 {
                    "Jaz code"
                } else {
                    "Jaz child code"
                };
                format!("\n\n**{heading}**\n\n{}\n", code_preview(&source))
            }
            Event::CodeFinished {
                error: Some(error), ..
            } => {
                format!("\n\n**Jaz observation**\n\n{}\n", code_preview(&error))
            }
            Event::CodeFinished {
                evaluation: Some(evaluation),
                ..
            } if !evaluation.output.is_empty() => {
                format!(
                    "\n\n**Jaz observation**\n\n{}\n",
                    code_preview(&evaluation.output.join("\n"))
                )
            }
            _ => return,
        };
        self.send_host_turn_slash_command_output(&message).await;
    }
}

fn jaz_tool_allowed(kind: Option<ToolKind>) -> bool {
    matches!(
        kind,
        Some(
            ToolKind::Read
                | ToolKind::Edit
                | ToolKind::Delete
                | ToolKind::ListDir
                | ToolKind::Write
                | ToolKind::Move
                | ToolKind::Search
                | ToolKind::Execute
        )
    )
}

fn render_eval(evaluation: Evaluation) -> String {
    let output = if evaluation.output.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", code_preview(&evaluation.output.join("\n")))
    };
    format!(
        "**Jaz code result**{output}\n\n{}",
        render_value(&evaluation.value)
    )
}

fn render_value(value: &Value) -> String {
    match value {
        Value::String(text) => clean_preview(text, 16_384),
        _ => code_preview(&serde_json::to_string_pretty(value).unwrap_or_default()),
    }
}

fn code_preview(text: &str) -> String {
    clean_preview(text, 4096)
        .lines()
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn clean_preview(text: &str, limit: usize) -> String {
    let mut chars = text
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'));
    let mut preview: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jaz_commands_keep_code_layout_and_distinguish_controls_from_prompts() {
        assert_eq!(JazCommand::parse(""), JazCommand::Open);
        assert_eq!(JazCommand::parse("vars"), JazCommand::Variables);
        assert_eq!(JazCommand::parse("exit"), JazCommand::Exit);
        assert_eq!(
            JazCommand::parse("code\nlet x = 1;\nx"),
            JazCommand::Code("let x = 1;\nx")
        );
        assert_eq!(JazCommand::parse("code review"), JazCommand::Code("review"));
        assert_eq!(
            JazCommand::parse("exit safely"),
            JazCommand::Prompt("exit safely")
        );
        assert_eq!(
            JazCommand::parse("review code"),
            JazCommand::Prompt("review code")
        );
    }
}
