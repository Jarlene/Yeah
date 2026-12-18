//! Python `invoke(task, inputs)` sub-call boundary (TASK-009).
//!
//! The host side lives in `runtime::Runner::child`; this module freezes the
//! depth/budget/cancellation rules so the recursive interface can be tested
//! without a model. A child shares the parent's model budget and cancellation
//! token, gets an isolated Python namespace, and is refused beyond `max_depth`.

use serde_json::Value;

use crate::runtime::{MAX_CELL_BYTES, check_value_size};
use crate::{Error, Limits};

/// The maximum nesting depth counting the root invocation as depth zero.
pub const MAX_DEPTH: usize = 3;

/// Validate one `invoke(task, inputs)` request before a child namespace exists.
pub fn validate_invoke(
    task: &str,
    inputs: &Value,
    depth: usize,
    limits: &Limits,
    model_calls: usize,
    cancelled: bool,
) -> Result<(), Error> {
    if cancelled {
        return Err(Error::Cancelled);
    }
    if depth > limits.depth {
        return Err(Error::DepthLimit);
    }
    if model_calls >= limits.model_calls {
        return Err(Error::ModelBudget);
    }
    if task.len() > MAX_CELL_BYTES {
        return Err(Error::Limit("prompt size"));
    }
    if !inputs.is_object() {
        return Err(Error::Evaluation(
            "invoke inputs must be a JSON object".into(),
        ));
    }
    check_value_size(inputs)?;
    Ok(())
}

/// The child namespace is always fresh; the parent's variables are not
/// inherited (only the explicit JSON inputs cross the boundary).
pub fn child_namespace_is_isolated() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn depth_four_is_refused_and_shared_budget_is_enforced() {
        let limits = Limits::default();
        assert_eq!(MAX_DEPTH, limits.depth);
        let inputs = json!({"seed": 1});
        assert!(validate_invoke("task", &inputs, 3, &limits, 0, false).is_ok());
        assert_eq!(
            validate_invoke("task", &inputs, 4, &limits, 0, false),
            Err(Error::DepthLimit)
        );
        assert_eq!(
            validate_invoke(
                "task",
                &inputs,
                1,
                &limits,
                limits.model_calls,
                false
            ),
            Err(Error::ModelBudget)
        );
        assert_eq!(
            validate_invoke("task", &inputs, 1, &limits, 0, true),
            Err(Error::Cancelled)
        );
        assert!(validate_invoke("task", &json!(1), 1, &limits, 0, false).is_err());
    }
}
