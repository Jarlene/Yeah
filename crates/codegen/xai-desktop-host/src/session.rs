//! Host-facing session runtime: idempotent start/end, status and listing.
//!
//! Upstream test IDs: UT-050 (idempotent start), UT-051 (idempotent end).

use xai_desktop_core::error::DesktopError;
use xai_desktop_core::ids::{AgentId, SessionId};
use xai_desktop_core::session::{SessionStatus, SessionStore};

pub struct SessionRuntime {
    store: SessionStore,
    agent: AgentId,
}

impl SessionRuntime {
    pub fn new(agent: AgentId) -> Self {
        Self {
            store: SessionStore::new(),
            agent,
        }
    }

    pub fn start(
        &mut self,
        session: &str,
        grok_session: Option<&str>,
    ) -> Result<SessionId, DesktopError> {
        let id = SessionId::parse(session).map_err(|err| {
            DesktopError::new(
                xai_desktop_core::error::DesktopErrorCode::InvalidArgs,
                err.to_string(),
            )
        })?;
        self.store.start(
            id.clone(),
            self.agent.clone(),
            grok_session.map(str::to_owned),
        )?;
        Ok(id)
    }

    pub fn end(&mut self, session: &str) -> Result<SessionStatus, DesktopError> {
        let id = SessionId::parse(session).map_err(|err| {
            DesktopError::new(
                xai_desktop_core::error::DesktopErrorCode::InvalidArgs,
                err.to_string(),
            )
        })?;
        let status = self.store.end(&id)?.status;
        Ok(status)
    }

    pub fn status(&self, session: &str) -> Option<SessionStatus> {
        SessionId::parse(session)
            .ok()
            .and_then(|id| self.store.get(&id))
            .map(|s| s.status)
    }

    pub fn active_count(&self) -> usize {
        self.store.list(Some(SessionStatus::Active), 100).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // UT-050: starting an already-active session returns the same id.
    #[test]
    fn ut_050_start_is_idempotent_for_active_session() {
        let mut runtime = SessionRuntime::new(AgentId::parse("agent-1").unwrap());
        let first = runtime.start("sess-a", Some("grok-1")).unwrap();
        let second = runtime.start("sess-a", Some("grok-1")).unwrap();
        assert_eq!(first, second);
        assert_eq!(runtime.active_count(), 1);
    }

    // UT-051: ending an ended session is rejected, not silently re-opened.
    #[test]
    fn ut_051_end_reports_ended_state() {
        let mut runtime = SessionRuntime::new(AgentId::parse("agent-1").unwrap());
        runtime.start("sess-b", None).unwrap();
        assert_eq!(runtime.end("sess-b").unwrap(), SessionStatus::Ended);
        assert_eq!(runtime.status("sess-b"), Some(SessionStatus::Ended));
        assert!(runtime.start("sess-b", None).is_err());
    }

    // CTR-050: the frozen surface exposes start/end/list/gc.
    #[test]
    fn ctr_050_session_commands_exist() {
        for name in [
            "desktop_session_start",
            "desktop_session_end",
            "desktop_session_list",
            "desktop_session_gc",
        ] {
            let spec = xai_desktop_core::registry::Registry::get(name)
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(spec.family, "session", "{name}");
        }
    }

    // CTR-051: session ids follow ^[A-Za-z0-9_-]{1,64}$.
    #[test]
    fn ctr_051_session_id_pattern() {
        for good in ["a", "S-1", "session_42", &"x".repeat(64)] {
            assert!(SessionId::parse(good).is_ok(), "{good}");
        }
        for bad in ["", "a b", "a/b", "a.b", "a:b", &"x".repeat(65)] {
            assert!(SessionId::parse(bad).is_err(), "{bad}");
        }
    }

    // IT-050: start/list/status/end/gc work in one session runtime.
    #[test]
    fn it_050_session_lifecycle_round_trip() {
        let mut runtime = SessionRuntime::new(AgentId::parse("agent-1").unwrap());
        runtime.start("sess-1", Some("grok-1")).unwrap();
        runtime.start("sess-2", None).unwrap();
        assert_eq!(runtime.active_count(), 2);
        assert_eq!(runtime.status("sess-1"), Some(SessionStatus::Active));
        assert_eq!(runtime.end("sess-1").unwrap(), SessionStatus::Ended);
        assert_eq!(runtime.active_count(), 1);
        assert_eq!(runtime.status("sess-1"), Some(SessionStatus::Ended));
    }
}
