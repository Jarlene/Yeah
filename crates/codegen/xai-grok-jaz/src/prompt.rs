//! Model-facing Jaz prompts.
//!
//! Wording and layout follow the Jaz prompt templates at
//! <https://github.com/jaz-lang/jaz/tree/main/src/jaz/templates>:
//! `system_prompt.jinja2`, `python_repl_description.jinja2` (v1.0), and
//! `user_prompt.jinja2`. The host adapts the templates where its runtime
//! differs: cells report their final result with `finish()`/`finish_json()`
//! instead of an upstream REPL `return` statement, and host tools are
//! unavailable.

use serde_json::{Map, Value};

use crate::ValueType;
use crate::python_policy::JazPolicy;

/// `CodeOnlyProtocol.response_format_description` from Jaz v1.0.
const RESPONSE_FORMAT_DESCRIPTION: &str = r#"- Respond with ONLY code. Your entire response will be sent verbatim to the REPL and executed as code.
  Anything in your response that is not valid code is a syntax error.
  - All natural language prose MUST be written as *comments* in your code.
  - Do NOT wrap your code in markdown fences or XML tags.
- Write a brief plan for your next step in comments on the first few lines of your response/code:

    # <brief plan for next step>
    code_for_next_step"#;

const SUBINVOKE_DESCRIPTION: &str = r#"- `invoke(task, inputs)`: launch a sub-invoke (sub-agent or LLM call).
  `task` is a string and `inputs` is a JSON object. A child shares the parent's budgets, but uses an isolated Python namespace.
  Its prompt lists the supplied data under `<inputs>`; input names listed under `<variables>` are also bound directly in Python
  (for example `key` as int). The complete object is always available as `inputs_json`, including keys without a binding."#;

/// Render the system prompt from the Jaz `system_prompt.jinja2` layout.
pub(crate) fn system_prompt(policy: &JazPolicy) -> String {
    format!(
        r#"You are in a multiturn REPL session.

<response_format>
{RESPONSE_FORMAT_DESCRIPTION}
</response_format>

<repl_spec>
{repl_spec}
</repl_spec>

To launch a sub-invoke (sub-agent or LLM call), call the `invoke` function described below,
which is already available in your REPL and the REPLs of recursive sub-invokes.
<invoke type="function">
{SUBINVOKE_DESCRIPTION}
</invoke>"#,
        repl_spec = repl_spec(policy),
    )
}

/// Render the Python REPL specification and workflow section.
fn repl_spec(policy: &JazPolicy) -> String {
    let timeout = timeout_rule(policy);
    let imports = import_rule(policy);
    let read = file_rule("read", &policy.allowed_read_paths);
    let write = file_rule("write", &policy.allowed_write_paths);
    format!(
        r#"## Python REPL specification

- Your response should contain Python code.
- After the REPL executes your code, the printed output including any errors will be shown
  to you in the next iteration. It is NOT shown to the caller.
- Printed output will be truncated if it is too large.
- The REPL state persists: if you assign a variable, it will be available in future REPL iterations.
{timeout}
- Call `finish(result)` for the final result only once no next step remains and there is nothing left for you to do; this delivers the result to your caller and ends the REPL session.
  Call `finish_json(json_text)` when the result must be a precise JSON value, especially for objects and arrays.
  Do NOT print and call `finish` in the same REPL iteration - printing is for observing intermediate output
  to decide your next step, whereas finishing is what you do only when no next step remains and nothing is left to do.
  The first user message states the expected result type; `finish()` must deliver a matching value.
- After a console prompt succeeds, its result is available as `jaz_last` and any capture name the user selected.
  Structured captures are plain Python values (None, bool, int, float, str, list, dict).
{imports}
{read}
{write}

## Determine the workflow type

The very first user message contains the prompt from your caller. Before writing the code for
your first REPL iteration, determine the most appropriate workflow for responding to it.

- If responding to the first user message can be done with just a direct answer, then hard-code your response:

    finish(<hard-coded response>)

- If responding to it can be done with direct computation, then write a program:

    <program computing the result>
    finish(<computed result>)

- If the first user message is neither directly-answerable nor a simple programming problem, then you must use
  a *multi-step agentic workflow*. You must split your work across multiple REPL iterations so that
  you can inspect intermediate output in between iterations.

  - Take *small, incremental* steps.
  - Write the code for only the immediate next step and defer later steps to future iterations.
  - Do NOT wrap your code in `try`/`except` to suppress errors. When your code raises, let the exception fail:
    its traceback is shown to you in the next iteration, which is how you learn what went wrong and correct it.
  - In particular, do NOT wrap `invoke()` calls in `try`/`except`. A failed `invoke` raises to tell you you called it incorrectly;
    you MUST allow that exception to surface, so that the error is shown to you in the next iteration and you can fix the call.
  - Do NOT call `finish` while any next step remains — instead print intermediate output to inform future steps:

    <code for the *immediate next step* (non-final)>  # do NOT wrap in `try`/`except`
    print(<intermediate output>)
    # STOP HERE: do NOT call finish — there is remaining work to do

  Call `finish` only when the step you just completed was the very last step for completing everything requested by the first user message,
  and *nothing further is left to do*:

    <code for the *last step* of the workflow>  # do NOT wrap in `try`/`except`
    finish(<final result>)  # finish only when there is *nothing left to do*: this ends the REPL session"#
    )
}

fn timeout_rule(policy: &JazPolicy) -> String {
    let seconds = format_seconds(policy.exec_timeout_ms);
    if policy.allow_timeout_pragma {
        format!(
            "- Your code is executed under a timeout of {seconds} seconds. If your code is expected to take longer, change\n  the timeout by writing a pragma comment `# timeout: T` on its own line at the top before your code,\n  where `T` is a positive number between 0.1 and 60 (e.g. `5.0`, `60`) indicating the number of seconds."
        )
    } else {
        format!("- Your code is executed under a timeout of {seconds} seconds.")
    }
}

fn format_seconds(milliseconds: u64) -> String {
    if milliseconds % 1000 == 0 {
        (milliseconds / 1000).to_string()
    } else {
        let text = format!("{:.3}", milliseconds as f64 / 1000.0);
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

fn import_rule(policy: &JazPolicy) -> String {
    match policy.allowed_imports.as_slice() {
        [] => "- You are NOT allowed to import any Python modules.".to_owned(),
        patterns if patterns.iter().any(|pattern| pattern == "*") => {
            "- You may import any Python module.".to_owned()
        }
        patterns => format!(
            "- You may ONLY import Python modules whose name matches:\n  `{}`",
            patterns.join("`, `")
        ),
    }
}

fn file_rule(verb: &str, allowlist: &[String]) -> String {
    match allowlist {
        [] => format!("- You may NOT {verb} any files."),
        patterns if patterns.iter().any(|pattern| pattern == "*") => {
            format!("- You may {verb} any file.")
        }
        patterns => format!(
            "- You may only {verb} files whose path matches: `{}`",
            patterns.join("`, `")
        ),
    }
}

/// Render the user prompt from the Jaz `user_prompt.jinja2` layout.
pub(crate) fn user_prompt(
    task: &str,
    expected: ValueType,
    variables: &Map<String, Value>,
    inputs: Option<&Map<String, Value>>,
) -> String {
    let mut blocks = vec![
        input_block("task", "str", task),
        input_block("expected_result", "str", expected.name()),
    ];
    if !variables.is_empty() {
        blocks.push(input_block(
            "variables",
            "dict",
            &render_variables(variables),
        ));
    }
    if let Some(inputs) = inputs {
        blocks.push(input_block(
            "inputs",
            "dict",
            &crate::value_bindings::python_literal(&Value::Object(inputs.clone())),
        ));
    }
    let names = if inputs.is_some() && !variables.is_empty() {
        "`task`, `expected_result`, `variables`, `inputs`"
    } else if inputs.is_some() {
        "`task`, `expected_result`, `inputs`"
    } else if !variables.is_empty() {
        "`task`, `expected_result`, `variables`"
    } else {
        "`task`, `expected_result`"
    };
    format!(
        "{}\n\nThe input variables {names} are described above. `variables` lists live REPL names and their Python types; those values are already bound in your REPL.",
        blocks.join("\n")
    )
}

fn input_block(name: &str, ty: &str, value: &str) -> String {
    format!("<{name} type=\"{ty}\">\n{value}\n</{name}>")
}

fn render_variables(variables: &Map<String, Value>) -> String {
    let entries: Vec<String> = variables
        .iter()
        .map(|(name, value)| format!("{name:?}: {}", value))
        .collect();
    format!("{{{}}}", entries.join(", "))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn system_prompt_uses_jaz_template_sections() {
        let prompt = system_prompt(&JazPolicy::default());
        for expected in [
            "You are in a multiturn REPL session.",
            "<response_format>",
            "Respond with ONLY code.",
            "Do NOT wrap your code in markdown fences or XML tags.",
            "<repl_spec>",
            "## Python REPL specification",
            "The REPL state persists",
            "Call `finish(result)` for the final result only once no next step remains",
            "Call `finish_json(json_text)`",
            "## Determine the workflow type",
            "finish(<hard-coded response>)",
            "finish(<computed result>)",
            "do NOT wrap `invoke()` calls",
            "<invoke type=\"function\">",
            "`invoke(task, inputs)`",
        ] {
            assert!(
                prompt.contains(expected),
                "missing {expected:?} in:\n{prompt}"
            );
        }
        assert!(!prompt.contains("Tool manifest"));
        assert!(!prompt.contains("call tools"));
    }

    #[test]
    fn repl_spec_renders_policy_limits() {
        let default = system_prompt(&JazPolicy::default());
        assert!(default.contains("timeout of 30 seconds"));
        assert!(default.contains("`# timeout: T`"));
        assert!(default.contains("You are NOT allowed to import any Python modules."));
        assert!(default.contains("You may NOT read any files."));
        assert!(default.contains("You may NOT write any files."));

        let policy = JazPolicy {
            allowed_imports: vec!["math".into(), "json.*".into()],
            allowed_read_paths: vec!["/tmp/jaz/*".into()],
            allowed_write_paths: vec!["/tmp/out/*".into()],
            allow_timeout_pragma: false,
            ..JazPolicy::default().with_timeout(std::time::Duration::from_millis(1500))
        };
        let prompt = system_prompt(&policy);
        assert!(prompt.contains("timeout of 1.5 seconds"));
        assert!(!prompt.contains("`# timeout: T`"));
        assert!(prompt.contains(
            "You may ONLY import Python modules whose name matches:\n  `math`, `json.*`"
        ));
        assert!(prompt.contains("You may only read files whose path matches: `/tmp/jaz/*`"));
        assert!(prompt.contains("You may only write files whose path matches: `/tmp/out/*`"));

        let open = JazPolicy {
            allowed_imports: vec!["*".into()],
            allowed_read_paths: vec!["*".into()],
            allowed_write_paths: vec!["*".into()],
            ..JazPolicy::default()
        };
        let prompt = system_prompt(&open);
        assert!(prompt.contains("You may import any Python module."));
        assert!(prompt.contains("You may read any file."));
        assert!(prompt.contains("You may write any file."));
    }

    #[test]
    fn user_prompt_uses_jaz_input_blocks() {
        let variables = json!({"base": "int", "items": "list"});
        let inputs = json!({"seed": 21});
        let prompt = user_prompt(
            "Add one",
            ValueType::Integer,
            variables.as_object().unwrap(),
            inputs.as_object(),
        );
        assert!(prompt.contains("<task type=\"str\">\nAdd one\n</task>"));
        assert!(prompt.contains("<expected_result type=\"str\">\ninteger\n</expected_result>"));
        assert!(prompt.contains(
            "<variables type=\"dict\">\n{\"base\": \"int\", \"items\": \"list\"}\n</variables>"
        ));
        assert!(prompt.contains("<inputs type=\"dict\">\n{\"seed\": 21}\n</inputs>"));
        assert!(
            prompt.contains(
                "The input variables `task`, `expected_result`, `variables`, `inputs` are described above."
            )
        );
    }

    #[test]
    fn user_prompt_omits_empty_variables_and_inputs() {
        let prompt = user_prompt("Answer", ValueType::Any, &Map::new(), None);
        assert!(!prompt.contains("<variables"));
        assert!(!prompt.contains("<inputs"));
        assert!(
            prompt.contains("The input variables `task`, `expected_result` are described above.")
        );
    }
}
