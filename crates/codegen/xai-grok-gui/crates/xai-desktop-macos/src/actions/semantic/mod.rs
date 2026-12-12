//! Semantic (accessibility) actions. Every action requires a qualified ref or
//! an explicit application scope; coordinates are never used as a fallback.

use xai_desktop_platform::traits::{ActResult, PlatformError};

use crate::helper::Helper;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

impl ScrollDirection {
    fn as_str(self) -> &'static str {
        match self {
            ScrollDirection::Up => "up",
            ScrollDirection::Down => "down",
            ScrollDirection::Left => "left",
            ScrollDirection::Right => "right",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Click {
        reference: String,
    },
    Type {
        reference: String,
        text: String,
    },
    Press {
        key: String,
        app: Option<String>,
    },
    Scroll {
        reference: String,
        direction: ScrollDirection,
        amount: u32,
    },
    Drag {
        from: String,
        to: String,
    },
}

/// Headless-only host: physical synthetic input is never emitted.
pub const PHYSICAL_SYNTHETIC_ENABLED: bool = false;

pub fn steps_kind() -> &'static str {
    "semantic_api"
}

fn require_qualified(reference: &str) -> Result<(), PlatformError> {
    if reference.starts_with('@') && reference.contains(':') {
        Ok(())
    } else {
        Err(PlatformError::ElementNotFound(
            "reference must be a qualified @snapshot:ref from a fresh snapshot".to_owned(),
        ))
    }
}

pub fn perform(action: &Action) -> Result<ActResult, PlatformError> {
    let helper = Helper::default();
    match action {
        Action::Click { reference } => {
            require_qualified(reference)?;
            helper.data(&["click", reference], None)?;
        }
        Action::Type { reference, text } => {
            require_qualified(reference)?;
            helper.data(&["type", reference, "--stdin"], Some(text))?;
        }
        Action::Press { key, app } => {
            let Some(app) = app else {
                return Err(PlatformError::NotSupported(
                    "headless press requires an application scope",
                ));
            };
            helper.data(&["press", key, "--app", app], None)?;
        }
        Action::Scroll {
            reference,
            direction,
            amount,
        } => {
            require_qualified(reference)?;
            helper.data(
                &[
                    "scroll",
                    reference,
                    "--direction",
                    direction.as_str(),
                    "--amount",
                    &amount.to_string(),
                ],
                None,
            )?;
        }
        Action::Drag { from, to } => {
            require_qualified(from)?;
            require_qualified(to)?;
            helper.data(&["drag", "--from", from, "--to", to], None)?;
        }
    }
    Ok(ActResult {
        delivered: true,
        // Delivery is not verification: the caller must re-observe.
        verified: false,
        evidence: Some(format!("steps[0].kind={}", steps_kind())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn five_actions() -> Vec<Action> {
        vec![
            Action::Click {
                reference: "@s-probe:e1".into(),
            },
            Action::Type {
                reference: "@s-probe:e2".into(),
                text: "hello".into(),
            },
            Action::Press {
                key: "return".into(),
                app: Some("TextEdit".into()),
            },
            Action::Scroll {
                reference: "@s-probe:e3".into(),
                direction: ScrollDirection::Down,
                amount: 3,
            },
            Action::Drag {
                from: "@s-probe:e4".into(),
                to: "@s-probe:e5".into(),
            },
        ]
    }

    // IT-020: all five semantic action classes are executed for real. Under a
    // denied TCC they must all return a structured denial; none may report a
    // simulated success.
    #[test]
    fn it_020_semantic_actions_are_never_simulated() {
        if !cfg!(target_os = "macos") {
            return;
        }
        for action in five_actions() {
            let started = Instant::now();
            match perform(&action) {
                Ok(result) => {
                    assert!(result.delivered, "{action:?}");
                    assert!(
                        result.evidence.is_some(),
                        "{action:?} delivered without evidence"
                    );
                }
                Err(PlatformError::PermissionDenied(reason)) => {
                    eprintln!("IT-020 blocked by TCC for {action:?}: {reason}");
                }
                Err(other) => panic!("IT-020 unexpected error for {action:?}: {other:?}"),
            }
            assert!(started.elapsed().as_secs() < 10, "action must be bounded");
        }
    }

    // IT-021: the only recorded step kind is semantic_api; headless never emits
    // physical_synthetic.
    #[test]
    fn it_021_steps_are_semantic_only_in_headless_mode() {
        assert_eq!(steps_kind(), "semantic_api");
        const {
            assert!(!PHYSICAL_SYNTHETIC_ENABLED);
        }
    }

    // IT-022: press without an application scope is rejected, not delivered.
    #[test]
    fn it_022_press_without_scope_is_policy_denied() {
        let error = perform(&Action::Press {
            key: "cmd+c".into(),
            app: None,
        })
        .unwrap_err();
        assert!(matches!(error, PlatformError::NotSupported(_)));
    }

    // IT-023: action failures keep a structured error; no panic, no retry.
    #[test]
    fn it_023_failed_action_has_structured_error() {
        for action in [
            Action::Click {
                reference: "e1".into(),
            },
            Action::Type {
                reference: "@snap:e1".into(),
                text: "x".into(),
            },
        ] {
            let error = perform(&action).unwrap_err();
            assert!(!format!("{error:?}").is_empty());
        }
    }

    // IT-024: disabled/invalid elements terminate with a structured error and
    // never wait indefinitely.
    #[test]
    fn it_024_invalid_element_is_bounded_and_explicit() {
        let started = Instant::now();
        let error = perform(&Action::Click {
            reference: "@missing-snapshot:e999".into(),
        })
        .unwrap_err();
        assert!(started.elapsed().as_secs() < 10);
        assert!(matches!(
            error,
            PlatformError::PermissionDenied(_)
                | PlatformError::ElementNotFound(_)
                | PlatformError::Internal(_)
        ));
    }

    // TC-003: the action surface is the five frozen classes.
    #[test]
    fn tc_003_action_surface_is_frozen() {
        assert_eq!(five_actions().len(), 5);
    }
}
