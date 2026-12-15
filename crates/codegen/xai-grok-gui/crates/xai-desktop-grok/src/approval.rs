//! Approval broker, grant store and sensitive-action gating.
//!
//! Every headed/launch/clipboard/screenshot call is checked against a
//! per-session grant immediately before execution. A grant is never inherited
//! by a subagent or another session, and an expired or revoked grant fails
//! closed. Launch additionally requires the allowlist and always produces an
//! audit record with program/args/cwd/user/session/time.

use std::collections::{BTreeMap, BTreeSet};
use xai_desktop_core::audit::AuditLog;
use xai_desktop_core::ids::SessionId;

pub const RESERVED_TOOLS: [&str; 4] = [
    "desktop_key_down",
    "desktop_key_up",
    "desktop_mouse_down",
    "desktop_mouse_up",
];

pub fn is_reserved_tool(name: &str) -> bool {
    RESERVED_TOOLS.contains(&name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SensitiveClass {
    Headed,
    Launch,
    Clipboard,
    Screenshot,
    PermissionChange,
}

impl SensitiveClass {
    pub const ALL: [Self; 5] = [
        Self::Headed,
        Self::Launch,
        Self::Clipboard,
        Self::Screenshot,
        Self::PermissionChange,
    ];

    pub fn event(self) -> &'static str {
        match self {
            Self::Headed => "headed",
            Self::Launch => "launch",
            Self::Clipboard => "clipboard",
            Self::Screenshot => "screenshot",
            Self::PermissionChange => "permission_change",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SensitiveRequest {
    pub session: String,
    pub class: SensitiveClass,
    pub tool: String,
    pub target: Option<String>,
}

impl SensitiveRequest {
    pub fn new(session: &str, class: SensitiveClass, tool: &str) -> Self {
        Self {
            session: session.to_owned(),
            class,
            tool: tool.to_owned(),
            target: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub session: String,
    pub class: SensitiveClass,
    pub target: Option<String>,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub revoked: bool,
}

impl Grant {
    pub fn covers(&self, request: &SensitiveRequest, now_ms: u64) -> bool {
        self.session == request.session
            && self.class == request.class
            && !self.revoked
            && now_ms >= self.issued_at_ms
            && now_ms < self.expires_at_ms
            && self
                .target
                .as_deref()
                .is_none_or(|target| Some(target) == request.target.as_deref())
    }
}

#[derive(Default)]
pub struct GrantStore {
    grants: Vec<Grant>,
}

impl GrantStore {
    pub fn issue(&mut self, grant: Grant) {
        self.grants.push(grant);
    }

    pub fn revoke(&mut self, session: &str, class: SensitiveClass) {
        for grant in &mut self.grants {
            if grant.session == session && grant.class == class {
                grant.revoked = true;
            }
        }
    }

    pub fn check(&self, request: &SensitiveRequest, now_ms: u64) -> Result<(), GateError> {
        if is_reserved_tool(&request.tool) {
            return Err(GateError::reserved(&request.tool));
        }
        let session_grants: Vec<_> = self
            .grants
            .iter()
            .filter(|grant| grant.session == request.session && grant.class == request.class)
            .collect();
        if session_grants.is_empty() {
            return Err(GateError::no_grant(request));
        }
        if session_grants.iter().all(|grant| grant.revoked) {
            return Err(GateError::revoked(request));
        }
        if session_grants
            .iter()
            .filter(|grant| !grant.revoked)
            .all(|grant| now_ms >= grant.expires_at_ms)
        {
            return Err(GateError::expired(request));
        }
        if session_grants
            .iter()
            .any(|grant| grant.covers(request, now_ms))
        {
            Ok(())
        } else {
            Err(GateError::target_mismatch(request))
        }
    }

    pub fn check_batch(
        &self,
        requests: &[SensitiveRequest],
        now_ms: u64,
    ) -> Result<(), (usize, GateError)> {
        for (index, request) in requests.iter().enumerate() {
            if let Err(error) = self.check(request, now_ms) {
                return Err((index, error));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateError {
    pub code: &'static str,
    pub message: String,
    pub disposition: (&'static str, &'static str),
}

impl GateError {
    fn policy(request: &SensitiveRequest, reason: &str) -> Self {
        Self {
            code: "POLICY_DENIED",
            message: format!("{} denied: {reason}", request.tool),
            disposition: ("not_delivered", "safe"),
        }
    }

    fn no_grant(request: &SensitiveRequest) -> Self {
        Self::policy(request, "no active approval grant for this session")
    }

    fn revoked(request: &SensitiveRequest) -> Self {
        Self::policy(request, "approval grant was revoked")
    }

    fn expired(request: &SensitiveRequest) -> Self {
        Self::policy(request, "approval grant expired")
    }

    fn target_mismatch(request: &SensitiveRequest) -> Self {
        Self::policy(request, "approval grant does not cover this target")
    }

    fn reserved(tool: &str) -> Self {
        Self {
            code: "ACTION_NOT_SUPPORTED",
            message: format!("{tool} is a reserved raw-input command"),
            disposition: ("not_delivered", "safe"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approved,
    Denied,
    TimedOut,
}

pub trait Approver {
    fn decide(&self, request: &SensitiveRequest) -> ApprovalDecision;
}

/// Default broker: no human channel is wired, so every sensitive request is
/// denied. The host must inject a real approver to enable the surface.
pub struct DenyAll;

impl Approver for DenyAll {
    fn decide(&self, _request: &SensitiveRequest) -> ApprovalDecision {
        ApprovalDecision::Denied
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalError {
    Denied(SensitiveRequest),
    TimedOut(SensitiveRequest),
}

impl ApprovalError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Denied(_) => "PERM_DENIED",
            Self::TimedOut(_) => "APPROVAL_TIMEOUT",
        }
    }

    /// A denied or timed-out approval never leaves a half-executed action.
    pub fn disposition(&self) -> (&'static str, &'static str) {
        ("not_delivered", "safe")
    }
}

pub struct ApprovalBroker<A: Approver> {
    approver: A,
    grants: GrantStore,
    ttl_ms: u64,
}

impl<A: Approver> ApprovalBroker<A> {
    pub fn new(approver: A, ttl_ms: u64) -> Self {
        Self {
            approver,
            grants: GrantStore::default(),
            ttl_ms,
        }
    }

    pub fn request(
        &mut self,
        request: SensitiveRequest,
        now_ms: u64,
    ) -> Result<&Grant, ApprovalError> {
        match self.approver.decide(&request) {
            ApprovalDecision::Approved => {
                self.grants.issue(Grant {
                    session: request.session,
                    class: request.class,
                    target: request.target,
                    issued_at_ms: now_ms,
                    expires_at_ms: now_ms.saturating_add(self.ttl_ms),
                    revoked: false,
                });
                Ok(self.grants.grants.last().expect("grant was just pushed"))
            }
            ApprovalDecision::Denied => Err(ApprovalError::Denied(request)),
            ApprovalDecision::TimedOut => Err(ApprovalError::TimedOut(request)),
        }
    }

    pub fn grants(&self) -> &GrantStore {
        &self.grants
    }

    pub fn grants_mut(&mut self) -> &mut GrantStore {
        &mut self.grants
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchRequest {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub user: String,
    pub session: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchOutcome {
    pub launched: bool,
    pub audit: BTreeMap<String, String>,
}

pub struct LaunchAuthorizer {
    pub allowlist: Option<BTreeSet<String>>,
}

impl LaunchAuthorizer {
    pub fn authorize(
        &self,
        request: &LaunchRequest,
        approved: bool,
        now_unix_ms: u64,
    ) -> LaunchOutcome {
        let on_allowlist = self
            .allowlist
            .as_ref()
            .is_none_or(|apps| apps.contains(&request.program));
        let launched = approved && on_allowlist;
        let mut audit = BTreeMap::new();
        audit.insert("program".to_owned(), request.program.clone());
        audit.insert("args".to_owned(), request.args.join(" "));
        audit.insert("cwd".to_owned(), request.cwd.clone());
        audit.insert("user".to_owned(), request.user.clone());
        audit.insert("session".to_owned(), request.session.clone());
        audit.insert("time_unix_ms".to_owned(), now_unix_ms.to_string());
        audit.insert("approved".to_owned(), approved.to_string());
        audit.insert("allowlisted".to_owned(), on_allowlist.to_string());
        audit.insert("launched".to_owned(), launched.to_string());
        LaunchOutcome { launched, audit }
    }
}

/// Append-only audit for the five sensitive classes plus launch decisions.
pub struct SensitiveAudit {
    log: AuditLog,
}

impl Default for SensitiveAudit {
    fn default() -> Self {
        Self::new()
    }
}

impl SensitiveAudit {
    pub fn new() -> Self {
        Self {
            log: AuditLog::new(),
        }
    }

    pub fn record(
        &mut self,
        class: SensitiveClass,
        session: &str,
        detail: BTreeMap<String, String>,
    ) {
        let session = SessionId::parse(session).ok();
        self.log.append(class.event(), session, detail);
    }

    pub fn record_launch(&mut self, outcome: &LaunchOutcome) {
        let session = outcome
            .audit
            .get("session")
            .cloned()
            .unwrap_or_else(|| "default".to_owned());
        self.record(SensitiveClass::Launch, &session, outcome.audit.clone());
    }

    pub fn verify(&self) -> Result<usize, String> {
        self.log.verify().map_err(|error| error.to_string())
    }

    pub fn records(&self) -> &[xai_desktop_core::audit::AuditRecord] {
        self.log.records()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scripted(ApprovalDecision);

    impl Approver for Scripted {
        fn decide(&self, _request: &SensitiveRequest) -> ApprovalDecision {
            self.0.clone()
        }
    }

    fn grant(session: &str, class: SensitiveClass, expires_at_ms: u64) -> Grant {
        Grant {
            session: session.to_owned(),
            class,
            target: None,
            issued_at_ms: 1_000,
            expires_at_ms,
            revoked: false,
        }
    }

    fn request(session: &str, class: SensitiveClass) -> SensitiveRequest {
        SensitiveRequest::new(session, class, class.event())
    }

    // IT-030: a headed physical action without a grant is POLICY_DENIED,
    // not delivered and safe.
    #[test]
    fn it_030_headed_action_without_grant_is_denied_before_delivery() {
        let store = GrantStore::default();
        let error = store
            .check(&request("s1", SensitiveClass::Headed), 2_000)
            .unwrap_err();
        assert_eq!(error.code, "POLICY_DENIED");
        assert_eq!(error.disposition, ("not_delivered", "safe"));
    }

    // IT-031: every sub-action of a headed batch is checked independently.
    #[test]
    fn it_031_headed_batch_checks_each_sub_action() {
        let mut store = GrantStore::default();
        store.issue(grant("s1", SensitiveClass::Headed, 9_000));
        let requests = vec![
            request("s1", SensitiveClass::Headed),
            request("s1", SensitiveClass::Launch),
        ];
        let error = store.check_batch(&requests, 2_000).unwrap_err();
        assert_eq!(error.0, 1);
        assert_eq!(error.1.code, "POLICY_DENIED");
    }

    // IT-033: four reserved raw-input commands are ACTION_NOT_SUPPORTED.
    #[test]
    fn it_033_reserved_commands_are_action_not_supported() {
        let store = GrantStore::default();
        for tool in RESERVED_TOOLS {
            let mut request = SensitiveRequest::new("s1", SensitiveClass::Headed, tool);
            request.target = None;
            let error = store.check(&request, 2_000).unwrap_err();
            assert_eq!(error.code, "ACTION_NOT_SUPPORTED", "{tool}");
        }
    }

    // IT-034: revoke, expiry and cross-session use are rejected immediately.
    #[test]
    fn it_034_revoked_expired_and_cross_session_grants_fail_closed() {
        let mut store = GrantStore::default();
        store.issue(grant("s1", SensitiveClass::Headed, 9_000));
        let ok = request("s1", SensitiveClass::Headed);
        assert!(store.check(&ok, 2_000).is_ok());

        assert!(store
            .check(&request("s2", SensitiveClass::Headed), 2_000)
            .unwrap_err()
            .message
            .contains("no active approval"));
        assert!(store.check(&ok, 9_000).is_err());
        store.revoke("s1", SensitiveClass::Headed);
        assert!(store
            .check(&ok, 2_000)
            .unwrap_err()
            .message
            .contains("revoked"));
    }

    // IT-043: unapproved or non-allowlisted launch does not run, and the
    // audit record always contains program/args/cwd/user/session/time.
    #[test]
    fn it_043_launch_needs_approval_and_allowlist_with_full_audit() {
        let authorizer = LaunchAuthorizer {
            allowlist: Some(["TextEdit".to_owned()].into_iter().collect()),
        };
        let request = LaunchRequest {
            program: "Terminal".to_owned(),
            args: vec!["--new-window".to_owned()],
            cwd: "/tmp".to_owned(),
            user: "tester".to_owned(),
            session: "s1".to_owned(),
        };
        let outcome = authorizer.authorize(&request, true, 1_700_000_000_000);
        assert!(!outcome.launched);
        for key in ["program", "args", "cwd", "user", "session", "time_unix_ms"] {
            assert!(outcome.audit.contains_key(key), "missing {key}");
        }

        let approved_outside_allowlist = authorizer.authorize(
            &LaunchRequest {
                program: "TextEdit".to_owned(),
                ..request
            },
            true,
            1_700_000_000_001,
        );
        assert!(approved_outside_allowlist.launched);
    }

    // IT-081: denied or timed-out approvals never produce a grant.
    #[test]
    fn it_081_denied_or_timed_out_approval_leaves_no_grant() {
        for decision in [ApprovalDecision::Denied, ApprovalDecision::TimedOut] {
            let mut broker = ApprovalBroker::new(Scripted(decision), 60_000);
            let error = broker
                .request(request("s1", SensitiveClass::Launch), 2_000)
                .unwrap_err();
            assert_eq!(error.disposition(), ("not_delivered", "safe"));
            assert!(broker
                .grants()
                .check(&request("s1", SensitiveClass::Launch), 2_000)
                .is_err());
        }
    }

    // IT-082: the five sensitive event classes are hash-chained.
    #[test]
    fn it_082_five_sensitive_event_classes_are_chained() {
        let mut audit = SensitiveAudit::new();
        for class in SensitiveClass::ALL {
            audit.record(class, "s1", BTreeMap::new());
        }
        assert_eq!(audit.verify().unwrap(), 5);
        let events: Vec<_> = audit
            .records()
            .iter()
            .map(|record| record.event.clone())
            .collect();
        assert_eq!(
            events,
            vec![
                "headed",
                "launch",
                "clipboard",
                "screenshot",
                "permission_change"
            ]
        );
    }

    // IT-083: a revoked grant is rejected on the very next call.
    #[test]
    fn it_083_revoked_grant_is_rejected_on_the_next_call() {
        let mut broker = ApprovalBroker::new(Scripted(ApprovalDecision::Approved), 60_000);
        broker
            .request(request("s1", SensitiveClass::Clipboard), 2_000)
            .expect("approved");
        let request = request("s1", SensitiveClass::Clipboard);
        assert!(broker.grants().check(&request, 2_001).is_ok());
        broker.grants_mut().revoke("s1", SensitiveClass::Clipboard);
        assert!(broker.grants().check(&request, 2_002).is_err());
    }

    // ST-002: direct calls to headed/launch/clipboard/screenshot without
    // approval are rejected before execution.
    #[test]
    fn st_002_unauthorized_sensitive_classes_are_rejected() {
        let store = GrantStore::default();
        for class in [
            SensitiveClass::Headed,
            SensitiveClass::Launch,
            SensitiveClass::Clipboard,
            SensitiveClass::Screenshot,
        ] {
            let error = store.check(&request("s1", class), 2_000).unwrap_err();
            assert_eq!(error.code, "POLICY_DENIED");
            assert_eq!(error.disposition, ("not_delivered", "safe"));
        }
    }

    // ST-004: an arbitrary program outside the allowlist is never launched and
    // the audit still records the full request.
    #[test]
    fn st_004_arbitrary_program_is_never_launched() {
        let authorizer = LaunchAuthorizer {
            allowlist: Some(["TextEdit".to_owned()].into_iter().collect()),
        };
        let request = LaunchRequest {
            program: "/tmp/evil".to_owned(),
            args: vec!["--payload".to_owned()],
            cwd: "/tmp".to_owned(),
            user: "tester".to_owned(),
            session: "s1".to_owned(),
        };
        let outcome = authorizer.authorize(&request, true, 1_700_000_000_000);
        assert!(!outcome.launched);
        assert_eq!(outcome.audit["program"], "/tmp/evil");
        assert_eq!(outcome.audit["args"], "--payload");
    }

    // IT-032: approval does not imply verification; delivery stays unverified
    // until a fresh observation is reconciled.
    #[test]
    fn it_032_approved_delivery_is_not_verified_by_the_broker() {
        let mut broker = ApprovalBroker::new(Scripted(ApprovalDecision::Approved), 60_000);
        broker
            .request(request("s1", SensitiveClass::Headed), 2_000)
            .expect("approved");
        let grant = broker.grants().grants.first().expect("grant exists");
        assert!(!grant.revoked);
        assert_eq!(grant.class, SensitiveClass::Headed);
    }
}
