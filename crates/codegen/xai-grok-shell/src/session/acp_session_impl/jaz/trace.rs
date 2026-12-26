use serde::{Deserialize, Serialize};
use serde_json::Value;
use xai_grok_jaz::Event;

use super::code_preview;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Trace {
    last: Option<TraceTurn>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct TraceTurn {
    input: String,
    manual: bool,
    steps: Vec<Step>,
    result: Option<Result<String, String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Step {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cell_id: Option<usize>,
    depth: usize,
    source: String,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    tools: std::collections::BTreeMap<usize, String>,
    outcome: Option<Outcome>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Completed { value: Value, output: Vec<String> },
    Failed { error: String },
}

impl Trace {
    pub(super) fn begin(&mut self, input: &str, manual: bool) {
        self.last = Some(TraceTurn {
            input: input.to_owned(),
            manual,
            steps: Vec::new(),
            result: None,
        });
    }

    pub(super) fn observe(&mut self, event: &Event) {
        let Some(turn) = &mut self.last else {
            return;
        };
        match event {
            Event::CodeStarted {
                cell_id,
                depth,
                source,
            } => turn.steps.push(Step {
                cell_id: Some(*cell_id),
                depth: *depth,
                source: source.clone(),
                tools: Default::default(),
                outcome: None,
            }),
            Event::ToolCall {
                cell_id,
                call_id,
                name,
                succeeded,
                ..
            } => {
                if let Some(step) = turn.steps.iter_mut().find(|s| s.cell_id == Some(*cell_id)) {
                    let status = match succeeded {
                        None => "outcome unknown",
                        Some(true) => "completed",
                        Some(false) => "failed or denied",
                    };
                    step.tools.insert(*call_id, format!("{name} ({status})"));
                }
            }
            Event::CodeFinished {
                cell_id,
                evaluation,
                error,
                ..
            } => {
                let Some(step) = turn
                    .steps
                    .iter_mut()
                    .rev()
                    .find(|step| step.cell_id == Some(*cell_id) && step.outcome.is_none())
                else {
                    return;
                };
                step.outcome = match (evaluation, error) {
                    (_, Some(error)) => Some(Outcome::Failed {
                        error: error.clone(),
                    }),
                    (Some(evaluation), None) => Some(Outcome::Completed {
                        value: evaluation.value.clone(),
                        output: evaluation.output.clone(),
                    }),
                    (None, None) => None,
                };
            }
            _ => {}
        }
    }

    pub(super) fn finish(&mut self, result: Result<&str, &str>) {
        if let Some(turn) = &mut self.last {
            turn.result = Some(result.map(str::to_owned).map_err(str::to_owned));
        }
    }

    pub(super) fn last(&self) -> Option<&TraceTurn> {
        self.last.as_ref()
    }

    pub(super) fn last_steps(&self) -> String {
        self.last().map_or_else(
            || "Run a Jaz task or JavaScript cell to see its steps.".to_owned(),
            TraceTurn::steps_markdown,
        )
    }

    pub(super) fn reset(&mut self) {
        self.last = None;
    }
}

impl TraceTurn {
    pub(super) fn binding_preview(&self, text_limit: usize, step_limit: usize) -> Self {
        let preview = |text: &str| truncate(text, text_limit);
        Self {
            input: preview(&self.input),
            manual: self.manual,
            steps: self
                .steps
                .iter()
                .skip(self.steps.len().saturating_sub(step_limit))
                .map(|step| Step {
                    cell_id: step.cell_id,
                    depth: step.depth,
                    tools: step.tools.clone(),
                    source: preview(&step.source),
                    outcome: step.outcome.as_ref().map(|outcome| match outcome {
                        Outcome::Failed { error } => Outcome::Failed {
                            error: preview(error),
                        },
                        Outcome::Completed { value, output } => {
                            let text = value.to_string();
                            let value = if text.len() > text_limit {
                                Value::String(preview(&text))
                            } else {
                                value.clone()
                            };
                            let output = output.iter().take(4).map(|line| preview(line)).collect();
                            Outcome::Completed { value, output }
                        }
                    }),
                })
                .collect(),
            result: self.result.as_ref().map(|result| {
                result
                    .as_ref()
                    .map(|text| preview(text))
                    .map_err(|error| preview(error))
            }),
        }
    }

    pub(super) fn steps_markdown(&self) -> String {
        if self.steps.is_empty() {
            return "The last Jaz turn ran no JavaScript cells.".to_owned();
        }
        let mut markdown = "**Jaz steps**".to_owned();
        for (index, step) in self.steps.iter().enumerate() {
            use std::fmt::Write as _;

            let number = step.cell_id.unwrap_or(index).saturating_add(1);
            let _ = write!(markdown, "\n\n**In [{number}]**");
            if step.depth > 0 {
                let _ = write!(markdown, " · child depth {}", step.depth);
            }
            markdown.push_str("\n\n");
            markdown.push_str(&code_preview(&step.source));
            for (id, description) in &step.tools {
                let _ = write!(markdown, "\n\nTool #{id} · {description}");
            }
            let _ = write!(markdown, "\n\n**Out [{number}]**\n\n");
            match &step.outcome {
                Some(Outcome::Completed { value, output }) => {
                    let mut text = output.join("\n");
                    if !value.is_null() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&value.to_string());
                    }
                    if text.is_empty() {
                        markdown.push_str("_No output._");
                    } else {
                        markdown.push_str(&code_preview(&text));
                    }
                }
                Some(Outcome::Failed { error }) => markdown.push_str(&code_preview(error)),
                None => markdown.push_str("_Cell did not complete._"),
            }
        }
        markdown
    }
}

fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(limit);
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use xai_grok_jaz::Evaluation;

    use super::*;

    fn start(trace: &mut Trace, depth: usize, source: &str) {
        trace.observe(&Event::CodeStarted {
            cell_id: trace.last().unwrap().steps.len(),
            depth,
            source: source.to_owned(),
        });
    }

    #[test]
    fn captures_nested_cells_and_pairs_each_result_with_its_source() {
        let mut trace = Trace::default();
        trace.begin("delegate", false);
        start(&mut trace, 0, "parent()");
        start(&mut trace, 1, "child()");
        trace.observe(&Event::CodeFinished {
            cell_id: 1,
            depth: 1,
            evaluation: None,
            error: Some("[broken](https://example.com)".to_owned()),
            finished: false,
        });
        trace.observe(&Event::CodeFinished {
            cell_id: 0,
            depth: 0,
            evaluation: Some(Evaluation {
                value: json!(42),
                output: vec!["parent output".to_owned()],
            }),
            error: None,
            finished: true,
        });
        trace.finish(Ok("42"));

        let saved = serde_json::to_string(&trace).unwrap();
        let restored: Trace = serde_json::from_str(&saved).unwrap();
        let steps = restored.last_steps();
        assert!(
            steps
                .contains("**In [1]**\n\n    parent()\n\n**Out [1]**\n\n    parent output\n    42")
        );
        assert!(steps.contains("**In [2]** · child depth 1\n\n    child()"));
        assert!(steps.contains("**Out [2]**\n\n    [broken](https://example.com)"));
    }

    #[test]
    fn siblings_at_the_same_depth_can_finish_in_any_order() {
        let mut trace = Trace::default();
        trace.begin("parallel", false);
        start(&mut trace, 1, "first()");
        start(&mut trace, 1, "second()");
        for cell_id in 0..2 {
            trace.observe(&Event::CodeFinished {
                cell_id,
                depth: 1,
                evaluation: Some(Evaluation {
                    value: json!(cell_id + 10),
                    output: Vec::new(),
                }),
                error: None,
                finished: true,
            });
        }
        let steps = trace.last_steps();
        assert!(steps.contains("first()\n\n**Out [1]**\n\n    10"));
        assert!(steps.contains("second()\n\n**Out [2]**\n\n    11"));
    }

    #[test]
    fn keeps_an_interrupted_cell_readable_until_reset_or_next_turn() {
        let mut trace = Trace::default();
        assert!(trace.last().is_none());
        trace.begin("return after a long task", false);
        start(&mut trace, 0, "pending()");
        assert!(trace.last_steps().contains("Cell did not complete."));
        trace.begin("manual JavaScript", true);
        assert!(!trace.last_steps().contains("pending()"));
        trace.reset();
        assert!(trace.last().is_none());
    }
}
