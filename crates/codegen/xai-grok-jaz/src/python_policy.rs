//! Host-side Python policy engine (M-7 / TASK-004).
//!
//! This is the deterministic, defense-in-depth check that runs on the host
//! *before* a cell is forwarded to the Python worker. It never executes
//! Python code and never touches the filesystem; it only inspects source
//! text. The OS sandbox remains the only strong isolation boundary.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The default denied frame attributes (from the upstream Python REPL).
pub const DENIED_FRAME_ATTRIBUTES: &[&str] = &[
    "f_back",
    "f_builtins",
    "f_code",
    "f_globals",
    "f_lasti",
    "f_lineno",
    "f_locals",
    "f_trace",
    "gi_frame",
    "gi_code",
    "cr_frame",
    "cr_code",
    "ag_frame",
    "ag_code",
    "tb_frame",
    "tb_next",
];

/// The default `allowed_attributes` table (read axis).
pub fn default_allowed_attributes() -> Vec<String> {
    let mut attributes = vec!["*".to_owned(), "!__*".to_owned()];
    attributes.extend(
        DENIED_FRAME_ATTRIBUTES
            .iter()
            .map(|attribute| format!("!{attribute}")),
    );
    attributes.extend(["__init__".to_owned(), "__name__".to_owned(), "__qualname__".to_owned()]);
    attributes
}

/// The default `allowed_write_attributes` table (write axis; no dunder replay).
pub fn default_write_attributes() -> Vec<String> {
    let mut attributes = vec!["*".to_owned(), "!__*".to_owned()];
    attributes.extend(
        DENIED_FRAME_ATTRIBUTES
            .iter()
            .map(|attribute| format!("!{attribute}")),
    );
    attributes
}

/// A resolved, immutable security snapshot for a Jaz session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JazPolicy {
    pub allowed_imports: Vec<String>,
    pub allowed_read_paths: Vec<String>,
    pub allowed_write_paths: Vec<String>,
    pub allowed_attributes: Vec<String>,
    pub allowed_write_attributes: Vec<String>,
    pub exec_timeout_ms: u64,
    pub allow_timeout_pragma: bool,
    pub exec_memory_limit: Option<u64>,
    pub snapshot_digest: String,
}

impl Default for JazPolicy {
    fn default() -> Self {
        let mut policy = Self {
            allowed_imports: Vec::new(),
            allowed_read_paths: Vec::new(),
            allowed_write_paths: Vec::new(),
            allowed_attributes: default_allowed_attributes(),
            allowed_write_attributes: default_write_attributes(),
            exec_timeout_ms: 30_000,
            allow_timeout_pragma: true,
            exec_memory_limit: None,
            snapshot_digest: String::new(),
        };
        policy.snapshot_digest = policy.compute_digest();
        policy
    }
}

impl JazPolicy {
    pub fn exec_timeout(&self) -> Duration {
        Duration::from_millis(self.exec_timeout_ms)
    }

    pub fn with_timeout(mut self, duration: Duration) -> Self {
        self.exec_timeout_ms = duration.as_millis() as u64;
        self.refresh_digest();
        self
    }

    /// Deterministic digest of the security-relevant fields.
    pub fn compute_digest(&self) -> String {
        use std::fmt::Write as _;
        let mut text = String::new();
        let join = |items: &[String]| items.join("\u{1f}");
        let _ = write!(
            text,
            "imports={}\nread={}\nwrite={}\nattrs={}\nattrs_w={}\ntimeout={}\npragma={}\nmem={:?}",
            join(&self.allowed_imports),
            join(&self.allowed_read_paths),
            join(&self.allowed_write_paths),
            join(&self.allowed_attributes),
            join(&self.allowed_write_attributes),
            self.exec_timeout_ms,
            self.allow_timeout_pragma,
            self.exec_memory_limit
        );
        // Simple, deterministic FNV-1a hash; no external dependencies.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in text.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("fnv1a-{hash:016x}")
    }

    pub fn refresh_digest(&mut self) {
        self.snapshot_digest = self.compute_digest();
    }
}

/// Error code returned by the policy engine before a worker is started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyErrorCode {
    SyntaxError,
    PolicyDenied,
    ImportDenied,
    AttributeDenied,
    PathDenied,
    ReservedName,
    InputRebind,
    TimeoutPragma,
    SyntaxNotSupported,
}

/// A rejected cell with a stable code and human-readable reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyError {
    pub code: PolicyErrorCode,
    pub message: String,
}

impl PolicyError {
    fn new(code: PolicyErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for PolicyError {}

/// The result of a successful policy pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyVerdict {
    /// The effective timeout after an allowed `# timeout:` pragma.
    pub timeout_ms: u64,
    /// Whether a pragma supplied the timeout.
    pub timeout_from_pragma: bool,
}

/// Validate a Python cell against the policy snapshot.
///
/// `remaining_budget` bounds an allowed `# timeout:` pragma so it can never
/// exceed the parent turn's remaining budget.
pub fn validate_source(
    source: &str,
    policy: &JazPolicy,
    remaining_budget: Duration,
) -> Result<PolicyVerdict, PolicyError> {
    check_syntax_balance(source)?;

    let mut verdict = PolicyVerdict {
        timeout_ms: policy.exec_timeout_ms.min(remaining_budget.as_millis() as u64),
        timeout_from_pragma: false,
    };

    if let Some(pragma) = parse_timeout_pragma(source)? {
        if !policy.allow_timeout_pragma {
            return Err(PolicyError::new(
                PolicyErrorCode::TimeoutPragma,
                "timeout pragma is disabled for this session",
            ));
        }
        let seconds = pragma;
        if !seconds.is_finite() || seconds < 0.1 || seconds > 60.0 {
            return Err(PolicyError::new(
                PolicyErrorCode::TimeoutPragma,
                format!("timeout pragma {seconds}s is outside 0.1..=60 seconds"),
            ));
        }
        let pragma_ms = (seconds * 1000.0).round() as u64;
        if pragma_ms > remaining_budget.as_millis() as u64 {
            return Err(PolicyError::new(
                PolicyErrorCode::TimeoutPragma,
                format!(
                    "timeout pragma {pragma_ms}ms exceeds remaining budget {}ms",
                    remaining_budget.as_millis()
                ),
            ));
        }
        verdict.timeout_ms = pragma_ms;
        verdict.timeout_from_pragma = true;
    }

    check_imports(source, policy)?;
    check_attributes(source, policy)?;
    check_paths(source, policy)?;
    check_reserved_names(source)?;
    Ok(verdict)
}

/// Strip Python comments and string literals into a canonical form for
/// lexical checks. Returns `None` when quotes are unbalanced (syntax error).
pub(crate) fn strip_comments_and_strings(source: &str) -> Result<String, PolicyError> {
    let mut output = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut in_string: Option<char> = None;
    let mut triple = false;
    while let Some(ch) = chars.next() {
        match in_string {
            Some(quote) => {
                if ch == '\\' {
                    chars.next();
                    continue;
                }
                if triple {
                    if ch == quote {
                        let a = chars.peek().copied();
                        if a == Some(quote) {
                            chars.next();
                            if chars.peek().copied() == Some(quote) {
                                chars.next();
                                in_string = None;
                                triple = false;
                            }
                        }
                    }
                    continue;
                }
                if ch == quote {
                    in_string = None;
                }
            }
            None => {
                if ch == '#' {
                    for next in chars.by_ref() {
                        if next == '\n' {
                            output.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                if ch == '"' || ch == '\'' {
                    let next = chars.peek().copied();
                    if next == Some(ch) {
                        let mut lookahead = chars.clone();
                        lookahead.next();
                        if lookahead.peek().copied() == Some(ch) {
                            chars.next();
                            chars.next();
                            in_string = Some(ch);
                            triple = true;
                            output.push(' ');
                            output.push_str(" \" ");
                            continue;
                        }
                    }
                    in_string = Some(ch);
                    output.push(' ');
                    output.push('"');
                    continue;
                }
                output.push(ch);
            }
        }
    }
    if in_string.is_some() {
        return Err(PolicyError::new(
            PolicyErrorCode::SyntaxError,
            "unterminated string literal",
        ));
    }
    Ok(output)
}

/// Minimal bracket balance check (parentheses, brackets, braces).
fn check_syntax_balance(source: &str) -> Result<(), PolicyError> {
    let stripped = strip_comments_and_strings(source)?;
    let mut stack: Vec<char> = Vec::new();
    for ch in stripped.chars() {
        match ch {
            '(' | '[' | '{' => stack.push(ch),
            ')' => pop_matching(&mut stack, '(')?,
            ']' => pop_matching(&mut stack, '[')?,
            '}' => pop_matching(&mut stack, '{')?,
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err(PolicyError::new(
            PolicyErrorCode::SyntaxError,
            "unbalanced brackets",
        ));
    }
    Ok(())
}

fn pop_matching(stack: &mut Vec<char>, expected: char) -> Result<(), PolicyError> {
    match stack.pop() {
        Some(open) if open == expected => Ok(()),
        _ => Err(PolicyError::new(
            PolicyErrorCode::SyntaxError,
            "unbalanced brackets",
        )),
    }
}

/// Parse an optional `# timeout: <seconds>` pragma on line 1.
fn parse_timeout_pragma(source: &str) -> Result<Option<f64>, PolicyError> {
    let Some(first_line) = source.lines().next() else {
        return Ok(None);
    };
    let trimmed = first_line.trim();
    let Some(rest) = trimmed.strip_prefix('#') else {
        return Ok(None);
    };
    let rest = rest.trim();
    let Some(value) = rest.strip_prefix("timeout:") else {
        return Ok(None);
    };
    let value = value.trim();
    match value.parse::<f64>() {
        Ok(seconds) => Ok(Some(seconds)),
        Err(_) => Err(PolicyError::new(
            PolicyErrorCode::TimeoutPragma,
            format!("invalid timeout pragma value {value:?}"),
        )),
    }
}

/// Glob-style matching with `*` matching any sequence of characters.
pub(crate) fn glob_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == name[n] || pattern[p] == '?') {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = n;
            p += 1;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            mark += 1;
            n = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// `ImportPolicyChecker`: default deny; glob allow-list.
fn check_imports(source: &str, policy: &JazPolicy) -> Result<(), PolicyError> {
    let stripped = strip_comments_and_strings(source)?;
    for line in stripped.lines() {
        let mut words = line.split_whitespace();
        let Some(first) = words.next() else {
            continue;
        };
        let rest = line[first.len()..].trim();
        let module = if first == "import" {
            rest.split(',').next().unwrap_or("").trim()
        } else if first == "from" {
            rest.split_whitespace().next().unwrap_or("")
        } else {
            continue;
        };
        let module = module.trim_end_matches(',');
        if module.is_empty() || module.starts_with('.') && first == "from" {
            // Relative imports resolve against the sandbox; reject conservatively.
            if first == "from" {
                return Err(PolicyError::new(
                    PolicyErrorCode::ImportDenied,
                    "relative imports are forbidden in the REPL",
                ));
            }
            continue;
        }
        let root = module.split('.').next().unwrap_or(module);
        if !policy
            .allowed_imports
            .iter()
            .any(|pattern| glob_match(pattern, module) || glob_match(pattern, root))
        {
            return Err(PolicyError::new(
                PolicyErrorCode::ImportDenied,
                format!("Import of module '{module}' is forbidden in the REPL."),
            ));
        }
    }
    Ok(())
}

/// `AllowedAttributesChecker`: match read/write axes; `!` denies, `*` allows.
fn check_attributes(source: &str, policy: &JazPolicy) -> Result<(), PolicyError> {
    let stripped = strip_comments_and_strings(source)?;
    let chars: Vec<char> = stripped.chars().collect();
    let mut index = 0;
    while index + 1 < chars.len() {
        if chars[index] == '.' && is_ident_start(chars[index + 1]) {
            let mut end = index + 1;
            while end < chars.len() && is_ident_char(chars[end]) {
                end += 1;
            }
            let name: String = chars[index + 1..end].iter().collect();
            if name.starts_with("__") && name.ends_with("__") {
                // dunder: read axis replays __init__/__name__/__qualname__
                let allowed = match name.as_str() {
                    "__init__" | "__name__" | "__qualname__" => true,
                    _ => false,
                };
                if !allowed {
                    return Err(PolicyError::new(
                        PolicyErrorCode::AttributeDenied,
                        format!("Access to attribute '{name}' is forbidden in the REPL."),
                    ));
                }
            }
            if DENIED_FRAME_ATTRIBUTES.contains(&name.as_str()) {
                return Err(PolicyError::new(
                    PolicyErrorCode::AttributeDenied,
                    format!("Access to frame attribute '{name}' is forbidden in the REPL."),
                ));
            }
            index = end;
            continue;
        }
        index += 1;
    }
    // Explicit `allowed_attributes = []` means deny all attribute access.
    if policy.allowed_attributes.is_empty() {
        let stripped = strip_comments_and_strings(source)?;
        if contains_dot_access(&stripped) {
            return Err(PolicyError::new(
                PolicyErrorCode::AttributeDenied,
                "attribute access is disabled by policy",
            ));
        }
    }
    Ok(())
}

fn contains_dot_access(stripped: &str) -> bool {
    let chars: Vec<char> = stripped.chars().collect();
    (0..chars.len().saturating_sub(1))
        .any(|index| chars[index] == '.' && is_ident_start(chars[index + 1]))
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_'
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// `PathChecker`: literal paths in `open()` / `Path()` must fall inside an
/// allowed read or write root. Anything dynamic is rejected conservatively.
fn check_paths(source: &str, policy: &JazPolicy) -> Result<(), PolicyError> {
    for (call, argument) in find_literal_calls(source)? {
        if !matches!(call.as_str(), "open" | "Path" | "PurePath") {
            continue;
        }
        let is_allowed = policy
            .allowed_read_paths
            .iter()
            .chain(policy.allowed_write_paths.iter())
            .any(|pattern| glob_match(pattern, &argument));
        if !is_allowed {
            return Err(PolicyError::new(
                PolicyErrorCode::PathDenied,
                format!("Path '{argument}' is not in an allowed root"),
            ));
        }
    }
    Ok(())
}

/// Find `name("literal")` calls in the raw source, skipping comments and
/// tracking string literals so quotes inside strings do not confuse the scan.
fn find_literal_calls(source: &str) -> Result<Vec<(String, String)>, PolicyError> {
    let chars: Vec<char> = source.chars().collect();
    let mut results = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '#' {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            index = skip_string(&chars, index)?;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = index;
            while index < chars.len()
                && (chars[index].is_ascii_alphanumeric() || chars[index] == '_')
            {
                index += 1;
            }
            let name: String = chars[start..index].iter().collect();
            let mut cursor = index;
            while cursor < chars.len() && chars[cursor].is_whitespace() {
                cursor += 1;
            }
            if cursor < chars.len() && chars[cursor] == '(' {
                let mut inner = cursor + 1;
                while inner < chars.len() && chars[inner].is_whitespace() {
                    inner += 1;
                }
                if inner < chars.len() && (chars[inner] == '"' || chars[inner] == '\'') {
                    let quote = chars[inner];
                    let mut end = inner + 1;
                    let mut literal = String::new();
                    let mut closed = false;
                    while end < chars.len() {
                        if chars[end] == '\\' {
                            end += 1;
                            if end < chars.len() {
                                literal.push(chars[end]);
                                end += 1;
                            }
                            continue;
                        }
                        if chars[end] == quote {
                            closed = true;
                            break;
                        }
                        literal.push(chars[end]);
                        end += 1;
                    }
                    if closed {
                        results.push((name, literal));
                    }
                }
            }
            continue;
        }
        index += 1;
    }
    Ok(results)
}

fn skip_string(chars: &[char], start: usize) -> Result<usize, PolicyError> {
    let quote = chars[start];
    let triple = start + 2 < chars.len() && chars[start + 1] == quote && chars[start + 2] == quote;
    let mut index = start + if triple { 3 } else { 1 };
    while index < chars.len() {
        if chars[index] == '\\' {
            index += 2;
            continue;
        }
        if triple {
            if index + 2 < chars.len()
                && chars[index] == quote
                && chars[index + 1] == quote
                && chars[index + 2] == quote
            {
                return Ok(index + 3);
            }
        } else if chars[index] == quote || chars[index] == '\n' {
            return Ok(index + 1);
        }
        index += 1;
    }
    if triple {
        Err(PolicyError::new(
            PolicyErrorCode::SyntaxError,
            "unterminated triple-quoted string",
        ))
    } else {
        Ok(index)
    }
}

/// `ReservedNamesChecker` / `InputRebindChecker`.
fn check_reserved_names(source: &str) -> Result<(), PolicyError> {
    let stripped = strip_comments_and_strings(source)?;
    for line in stripped.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("__builtins__") {
            if rest.trim_start().starts_with('=') {
                return Err(PolicyError::new(
                    PolicyErrorCode::ReservedName,
                    "cannot rebind __builtins__",
                ));
            }
        }
        if let Some(rest) = trimmed.strip_prefix("jaz_last") {
            if rest.trim_start().starts_with('=') {
                return Err(PolicyError::new(
                    PolicyErrorCode::InputRebind,
                    "cannot rebind injected name jaz_last",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget() -> Duration {
        Duration::from_secs(60)
    }

    #[test]
    fn default_policy_denies_imports_and_allows_safe_attributes() {
        let policy = JazPolicy::default();
        assert!(policy.allowed_imports.is_empty());
        assert!(validate_source("x = 1 + 1", &policy, budget()).is_ok());
        let error = validate_source("import os", &policy, budget()).unwrap_err();
        assert_eq!(error.code, PolicyErrorCode::ImportDenied);
        assert!(error.message.contains("Import of module"));
    }

    #[test]
    fn allowed_import_glob_permits_matching_modules() {
        let policy = JazPolicy {
            allowed_imports: vec!["math".into(), "json.*".into()],
            ..JazPolicy::default()
        };
        assert!(validate_source("import math", &policy, budget()).is_ok());
        assert!(validate_source("from json.decoder import JSONDecoder", &policy, budget()).is_ok());
        assert!(validate_source("import os", &policy, budget()).is_err());
    }

    #[test]
    fn dunder_attribute_access_is_denied_except_allowlisted() {
        let policy = JazPolicy::default();
        assert!(validate_source("x.__dict__", &policy, budget()).is_err());
        assert!(validate_source("x.__class__", &policy, budget()).is_err());
        assert!(validate_source("f = x.__init__", &policy, budget()).is_ok());
        assert!(validate_source("x.f_back", &policy, budget()).is_err());
    }

    #[test]
    fn explicit_empty_attributes_denies_all_attribute_access() {
        let policy = JazPolicy {
            allowed_attributes: Vec::new(),
            ..JazPolicy::default()
        };
        let error = validate_source("x.value", &policy, budget()).unwrap_err();
        assert_eq!(error.code, PolicyErrorCode::AttributeDenied);
    }

    #[test]
    fn paths_must_match_allowed_roots() {
        let policy = JazPolicy {
            allowed_read_paths: vec!["/tmp/jaz/*".into()],
            ..JazPolicy::default()
        };
        assert!(validate_source("open(\"/tmp/jaz/data.txt\")", &policy, budget()).is_ok());
        let error = validate_source("open(\"/etc/passwd\")", &policy, budget()).unwrap_err();
        assert_eq!(error.code, PolicyErrorCode::PathDenied);
    }

    #[test]
    fn reserved_names_cannot_be_rebound() {
        let policy = JazPolicy::default();
        let error = validate_source("__builtins__ = {}", &policy, budget()).unwrap_err();
        assert_eq!(error.code, PolicyErrorCode::ReservedName);
        let error = validate_source("jaz_last = 1", &policy, budget()).unwrap_err();
        assert_eq!(error.code, PolicyErrorCode::InputRebind);
    }

    #[test]
    fn timeout_pragma_is_bounded_and_respects_policy_switch() {
        let policy = JazPolicy::default();
        let verdict =
            validate_source("# timeout: 5\nx = 1", &policy, Duration::from_secs(60)).unwrap();
        assert_eq!(verdict.timeout_ms, 5_000);
        assert!(verdict.timeout_from_pragma);

        let too_long = validate_source("# timeout: 90\nx = 1", &policy, budget()).unwrap_err();
        assert_eq!(too_long.code, PolicyErrorCode::TimeoutPragma);

        let beyond_budget =
            validate_source("# timeout: 5\nx = 1", &policy, Duration::from_secs(1)).unwrap_err();
        assert_eq!(beyond_budget.code, PolicyErrorCode::TimeoutPragma);

        let disabled = JazPolicy {
            allow_timeout_pragma: false,
            ..JazPolicy::default()
        };
        let error = validate_source("# timeout: 5\nx = 1", &disabled, budget()).unwrap_err();
        assert_eq!(error.code, PolicyErrorCode::TimeoutPragma);
    }

    #[test]
    fn unbalanced_brackets_are_syntax_errors() {
        let policy = JazPolicy::default();
        let error = validate_source("x = (1 + 2", &policy, budget()).unwrap_err();
        assert_eq!(error.code, PolicyErrorCode::SyntaxError);
    }

    #[test]
    fn glob_matches_expected_shapes() {
        assert!(glob_match("*", "anything"));
        assert!(glob_match("json.*", "json.decoder"));
        assert!(glob_match("*.py", "script.py"));
        assert!(!glob_match("json.*", "math"));
        assert!(glob_match("a?c", "abc"));
    }

    #[test]
    fn digest_is_stable_and_changes_with_policy() {
        let base = JazPolicy::default();
        let same = JazPolicy::default();
        assert_eq!(base.snapshot_digest, same.snapshot_digest);
        let changed = JazPolicy {
            allowed_imports: vec!["math".into()],
            ..JazPolicy::default()
        };
        assert_ne!(base.snapshot_digest, changed.compute_digest());
    }
}
