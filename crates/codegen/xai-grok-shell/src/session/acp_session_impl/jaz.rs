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
        let manual = matches!(command, JazCommand::Code(_));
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
                        Request::Event(event) => self.render_jaz_event(event, manual).await,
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
            self.render_jaz_event(event, manual).await;
        }
        let response = result.unwrap_or_else(|error| format!("**Jaz error**\n\n{error}"));
        self.send_host_turn_slash_command_output(&format!("\n\n{response}"))
            .await;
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
        let mut preview = JazCodePreview::default();
        let response = sampling
            .client
            .conversation_collect_with_text_deltas(request, self.inference_idle_timeout, |delta| {
                let chunk = preview.push(delta);
                async move {
                    if !chunk.is_empty() {
                        self.send_host_turn_slash_command_output(&chunk).await;
                    }
                }
            })
            .await
            .map_err(|error| error.to_string())?;
        let source = response.assistant_text();
        // Some providers can return final text without streaming deltas.
        if preview.shown == 0 {
            let chunk = preview.push(&source);
            if !chunk.is_empty() {
                self.send_host_turn_slash_command_output(&chunk).await;
            }
        }
        Ok(source)
    }

    async fn render_jaz_event(&self, event: Event, manual: bool) {
        let message = match event {
            Event::ReplRestarted { depth: 0 } => {
                "\n\n_Jaz restarted the Rust REPL after an interrupted cell. The variables were cleared._\n"
                    .to_owned()
            }
            Event::ModelStarted { depth: 0 } => "\n\n**Jaz is writing Rust**\n\n".to_owned(),
            Event::ModelStarted { .. } => "\n\n**Jaz child is writing Rust**\n\n".to_owned(),
            Event::CodeStarted { .. } => "\n\n_Jaz is running Rust._\n".to_owned(),
            Event::CodeFinished {
                error: Some(error), ..
            } if !manual => {
                format!("\n\n**Jaz observation**\n\n{}\n", code_preview(&error))
            }
            Event::CodeFinished {
                depth,
                evaluation: Some(evaluation),
                finished,
                ..
            } if !manual => {
                let mut output = evaluation.output.join("\n");
                if (!finished || depth > 0) && !evaluation.value.is_null() {
                    if !output.is_empty() {
                        output.push('\n');
                    }
                    output.push_str(&evaluation.value.to_string());
                }
                if output.is_empty() {
                    return;
                }
                format!("\n\n**Jaz observation**\n\n{}\n", code_preview(&output))
            }
            _ => return,
        };
        self.send_host_turn_slash_command_output(&message).await;
    }
}

#[derive(Default)]
struct JazCodePreview {
    shown: usize,
    line_start: bool,
    truncated: bool,
}

impl JazCodePreview {
    fn push(&mut self, delta: &str) -> String {
        const LIMIT: usize = 32 * 1024;
        let mut chunk = String::new();
        for ch in delta
            .chars()
            .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        {
            if self.shown == LIMIT {
                if !self.truncated {
                    if self.line_start {
                        chunk.push_str("    ");
                    }
                    chunk.push('…');
                    self.truncated = true;
                }
                break;
            }
            if (self.shown == 0 || self.line_start) && ch != '\n' {
                chunk.push_str("    ");
            }
            chunk.push(ch);
            self.shown += 1;
            self.line_start = ch == '\n';
        }
        chunk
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
    fn streaming_rust_preserves_indentation_across_chunks() {
        let mut preview = JazCodePreview::default();
        let source = [
            "let value = ",
            "42;\n",
            "    ",
            "println!(\"{value}\");\u{1b}",
        ]
        .into_iter()
        .map(|delta| preview.push(delta))
        .collect::<String>();
        assert_eq!(
            source,
            "    let value = 42;\n        println!(\"{value}\");"
        );
    }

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
