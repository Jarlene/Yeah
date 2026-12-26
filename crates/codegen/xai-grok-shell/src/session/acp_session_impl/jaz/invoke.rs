//! Adapt a standalone invocation to Yeah's session-owned model and tool bridge.
use super::*;

pub(super) fn inputs(input: &str) -> Result<Value, xai_grok_jaz::Error> {
    use xai_grok_jaz::Error;
    let input = input.trim();
    let inputs = if input.starts_with('{') {
        serde_json::from_str(input)
            .map_err(|e| Error::Evaluation(format!("Invalid Jaz inputs: {e}")))?
    } else if input.is_empty() {
        return Err(Error::Evaluation(
            "Use /jaz invoke <task or JSON object>".into(),
        ));
    } else {
        serde_json::json!({"task": input})
    };
    Ok(inputs)
}

#[cfg(test)]
pub(super) async fn run(
    input: &str,
    host: Arc<GrokJazHost>,
    cancel: CancellationToken,
) -> Result<Value, xai_grok_jaz::Error> {
    xai_grok_jaz::invoke_with_host(inputs(input)?, host, cancel).await
}
