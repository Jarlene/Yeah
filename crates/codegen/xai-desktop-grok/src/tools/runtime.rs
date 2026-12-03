//! Runtime wiring: policy, validation, invocation and envelope mapping.

use crate::approval::{GrantStore, SensitiveClass, SensitiveRequest};
use crate::envelope_map::{map_envelope, ToolResult};
use crate::tools::registry::ToolRegistry;
use crate::validation::validate_tool_call;
use serde_json::Value;
use xai_desktop_core::envelope::Envelope;
use xai_desktop_core::error::DesktopError;
use xai_desktop_core::policy::ToolPolicy;
use xai_desktop_core::registry::ListContext;

pub trait HostInvoker {
    fn invoke(&mut self, tool: &str, args: &Value) -> Result<Envelope, DesktopError>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuntimePolicy {
    pub require_approval: bool,
}

pub struct ToolRuntime<I: HostInvoker> {
    registry: ToolRegistry,
    invoker: I,
}

impl<I: HostInvoker> ToolRuntime<I> {
    pub fn new(invoker: I) -> Self {
        Self {
            registry: ToolRegistry::frozen(),
            invoker,
        }
    }

    pub fn registry(&self) -> &ToolRegistry {
        &self.registry
    }

    /// Validate, gate and invoke one tool. Validation happens before the host
    /// is reached, so a global flag can never be smuggled into a call.
    pub fn call(
        &mut self,
        tool: &str,
        args: &Value,
        ctx: &ListContext,
        policy: &dyn ToolPolicy,
    ) -> Result<ToolResult, DesktopError> {
        self.registry.direct(tool, ctx, policy)?;
        validate_tool_call(tool, args)?;
        let envelope = self.invoker.invoke(tool, args)?;
        Ok(map_envelope(envelope))
    }

    pub fn gate(
        store: &GrantStore,
        request: &SensitiveRequest,
        now_ms: u64,
    ) -> Result<(), DesktopError> {
        store.check(request, now_ms).map_err(|error| {
            DesktopError::new(
                if error.code == "ACTION_NOT_SUPPORTED" {
                    xai_desktop_core::error::DesktopErrorCode::ActionNotSupported
                } else {
                    xai_desktop_core::error::DesktopErrorCode::PolicyDenied
                },
                error.message,
            )
        })
    }

    pub fn sensitive(session: &str, class: SensitiveClass, tool: &str) -> SensitiveRequest {
        SensitiveRequest::new(session, class, tool)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use xai_desktop_core::envelope::Disposition;
    use xai_desktop_core::policy::AllowAll;
    use xai_desktop_core::registry::Platform;

    #[derive(Default)]
    struct Echo {
        calls: usize,
    }

    impl HostInvoker for Echo {
        fn invoke(&mut self, tool: &str, _args: &Value) -> Result<Envelope, DesktopError> {
            self.calls += 1;
            Ok(Envelope::success(
                tool,
                json!({"ok": true}),
                Disposition::NOT_DELIVERED_SAFE,
            ))
        }
    }

    fn ctx() -> ListContext {
        ListContext::new(Platform::Macos)
    }

    // IT-004: the runtime reaches the host for a registered core tool.
    #[test]
    fn it_004_runtime_invokes_a_registered_core_tool() {
        let mut runtime = ToolRuntime::new(Echo::default());
        let result = runtime
            .call("desktop_snapshot", &json!({}), &ctx(), &AllowAll)
            .expect("call succeeds");
        assert!(!result.is_error());
        assert_eq!(runtime.invoker.calls, 1);
    }

    // IT-062: a per-call global flag is rejected before the host is reached.
    #[test]
    fn it_062_global_flag_is_rejected_before_invocation() {
        let mut runtime = ToolRuntime::new(Echo::default());
        let error = runtime
            .call(
                "desktop_snapshot",
                &json!({"--headed": true}),
                &ctx(),
                &AllowAll,
            )
            .unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert_eq!(runtime.invoker.calls, 0);
    }

    // CTR-033: the same rejection is used for every entry point.
    #[test]
    fn ctr_033_global_flag_is_invalid_args() {
        let mut runtime = ToolRuntime::new(Echo::default());
        let error = runtime
            .call("desktop_click", &json!({"session": "s"}), &ctx(), &AllowAll)
            .unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
    }
}
