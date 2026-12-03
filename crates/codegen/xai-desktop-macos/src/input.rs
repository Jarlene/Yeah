//! Headed physical-input gating.
//!
//! Headed input is opt-in per session and per action. A `--headed` flag on a
//! single call is a global-flag injection attempt and is rejected. The gate is
//! deliberately independent of the execution layer so a revoked, expired or
//! cross-session grant can never reach the emitter.

use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PhysicalAction {
    Click,
    Drag,
    Scroll,
    Key,
    Pointer,
}

impl PhysicalAction {
    pub fn command(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Drag => "drag",
            Self::Scroll => "scroll",
            Self::Key => "press",
            Self::Pointer => "mouse-move",
        }
    }
}

/// The four reserved raw-input commands are never exposed, even in headed
/// mode (IT-033).
pub const RESERVED_TOOLS: [&str; 4] = [
    "desktop_key_down",
    "desktop_key_up",
    "desktop_mouse_down",
    "desktop_mouse_up",
];

pub fn is_reserved_tool(name: &str) -> bool {
    RESERVED_TOOLS.contains(&name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadedRequest {
    pub session: String,
    pub action: PhysicalAction,
    pub tool: Option<String>,
    pub target: Option<String>,
    pub per_call_flag: bool,
}

impl HeadedRequest {
    pub fn new(session: &str, action: PhysicalAction) -> Self {
        Self {
            session: session.to_owned(),
            action,
            tool: None,
            target: None,
            per_call_flag: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadedGrant {
    pub session: String,
    pub actions: BTreeSet<PhysicalAction>,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub revoked: bool,
}

impl HeadedGrant {
    pub fn covers(&self, action: PhysicalAction, now_ms: u64) -> bool {
        !self.revoked
            && now_ms >= self.issued_at_ms
            && now_ms < self.expires_at_ms
            && self.actions.contains(&action)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateRejection {
    NotRequested,
    GlobalFlagOnCall,
    ReservedTool(String),
    NoGrant,
    EmissionFailed,
    GrantRevoked,
    GrantExpired,
    SessionMismatch,
    ActionNotGranted,
}

impl GateRejection {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ReservedTool(_) => "ACTION_NOT_SUPPORTED",
            Self::EmissionFailed => "ACTION_FAILED",
            Self::NoGrant
            | Self::GrantRevoked
            | Self::GrantExpired
            | Self::SessionMismatch
            | Self::ActionNotGranted
            | Self::GlobalFlagOnCall => "POLICY_DENIED",
            Self::NotRequested => "POLICY_DENIED",
        }
    }

    /// Every rejection is pre-delivery; physical input is never partially
    /// applied.
    pub fn disposition(&self) -> (&'static str, &'static str) {
        ("not_delivered", "safe")
    }
}

#[derive(Clone, Debug, Default)]
pub struct InputGate {
    grants: Vec<HeadedGrant>,
}

impl InputGate {
    pub fn issue(&mut self, grant: HeadedGrant) -> usize {
        self.grants.push(grant);
        self.grants.len() - 1
    }

    pub fn revoke(&mut self, session: &str) {
        for grant in &mut self.grants {
            if grant.session == session {
                grant.revoked = true;
            }
        }
    }

    pub fn authorize(
        &self,
        request: &HeadedRequest,
        now_ms: u64,
    ) -> Result<&HeadedGrant, GateRejection> {
        if request.per_call_flag {
            return Err(GateRejection::GlobalFlagOnCall);
        }
        if let Some(tool) = request
            .tool
            .as_deref()
            .filter(|tool| is_reserved_tool(tool))
        {
            return Err(GateRejection::ReservedTool(tool.to_owned()));
        }
        let candidates: Vec<_> = self
            .grants
            .iter()
            .filter(|grant| grant.session == request.session)
            .collect();
        if candidates.is_empty() {
            return Err(GateRejection::NoGrant);
        }
        if candidates.iter().all(|grant| grant.revoked) {
            return Err(GateRejection::GrantRevoked);
        }
        if candidates
            .iter()
            .filter(|grant| !grant.revoked)
            .all(|grant| now_ms >= grant.expires_at_ms)
        {
            return Err(GateRejection::GrantExpired);
        }
        candidates
            .into_iter()
            .find(|grant| grant.covers(request.action, now_ms))
            .ok_or(GateRejection::ActionNotGranted)
    }

    /// A batch is all-or-nothing: one unapproved step rejects the whole batch
    /// before any physical event is emitted (IT-031).
    pub fn authorize_batch(
        &self,
        requests: &[HeadedRequest],
        now_ms: u64,
    ) -> Result<(), (usize, GateRejection)> {
        for (index, request) in requests.iter().enumerate() {
            if let Err(rejection) = self.authorize(request, now_ms) {
                return Err((index, rejection));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(session: &str, actions: &[PhysicalAction], expires_at_ms: u64) -> HeadedGrant {
        HeadedGrant {
            session: session.to_owned(),
            actions: actions.iter().copied().collect(),
            issued_at_ms: 1_000,
            expires_at_ms,
            revoked: false,
        }
    }

    // IT-030: a physical action without a headed grant is POLICY_DENIED,
    // not delivered and safe to retry.
    #[test]
    fn it_030_physical_action_without_headed_grant_is_policy_denied() {
        let gate = InputGate::default();
        let rejection = gate
            .authorize(&HeadedRequest::new("s1", PhysicalAction::Click), 2_000)
            .unwrap_err();
        assert_eq!(rejection.code(), "POLICY_DENIED");
        assert_eq!(rejection.disposition(), ("not_delivered", "safe"));
    }

    // IT-031: every step of a headed batch is checked; one missing grant
    // rejects the batch before anything is emitted.
    #[test]
    fn it_031_batch_checks_every_step_before_emitting() {
        let mut gate = InputGate::default();
        gate.issue(grant("s1", &[PhysicalAction::Click], 9_000));
        let requests = vec![
            HeadedRequest::new("s1", PhysicalAction::Click),
            HeadedRequest::new("s1", PhysicalAction::Drag),
            HeadedRequest::new("s1", PhysicalAction::Click),
        ];
        let error = gate.authorize_batch(&requests, 2_000).unwrap_err();
        assert_eq!(error.0, 1);
        assert_eq!(error.1, GateRejection::ActionNotGranted);
    }

    // IT-033: the four raw-input commands stay ACTION_NOT_SUPPORTED.
    #[test]
    fn it_033_reserved_commands_are_action_not_supported() {
        for name in RESERVED_TOOLS {
            assert!(is_reserved_tool(name));
        }
        assert!(!is_reserved_tool("desktop_click"));
        let gate = InputGate::default();
        let mut request = HeadedRequest::new("s1", PhysicalAction::Key);
        request.tool = Some("desktop_key_down".to_owned());
        assert_eq!(
            gate.authorize(&request, 2_000).unwrap_err().code(),
            "ACTION_NOT_SUPPORTED"
        );
    }

    // IT-034: revoked, expired and cross-session grants are rejected at once.
    #[test]
    fn it_034_revoked_expired_and_cross_session_grants_fail_closed() {
        let mut gate = InputGate::default();
        gate.issue(grant("s1", &[PhysicalAction::Click], 9_000));
        let click = HeadedRequest::new("s1", PhysicalAction::Click);
        assert!(gate.authorize(&click, 2_000).is_ok());

        let other_session = HeadedRequest::new("s2", PhysicalAction::Click);
        assert_eq!(
            gate.authorize(&other_session, 2_000).unwrap_err(),
            GateRejection::NoGrant
        );

        assert_eq!(
            gate.authorize(&click, 9_000).unwrap_err(),
            GateRejection::GrantExpired
        );

        gate.revoke("s1");
        assert_eq!(
            gate.authorize(&click, 2_000).unwrap_err(),
            GateRejection::GrantRevoked
        );
    }

    #[test]
    fn per_call_headed_flag_cannot_bypass_the_grant() {
        let mut gate = InputGate::default();
        gate.issue(grant("s1", &[PhysicalAction::Click], 9_000));
        let mut request = HeadedRequest::new("s1", PhysicalAction::Click);
        request.per_call_flag = true;
        assert_eq!(
            gate.authorize(&request, 2_000).unwrap_err(),
            GateRejection::GlobalFlagOnCall
        );
    }
}
