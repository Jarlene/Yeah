//! Clipboard through the native `pbcopy`/`pbpaste` tools.

use std::io::Write;
use std::process::{Command, Stdio};

use xai_desktop_platform::traits::PlatformError;

pub fn get() -> Result<String, PlatformError> {
    let output = Command::new("pbpaste")
        .output()
        .map_err(|error| PlatformError::Internal(format!("run pbpaste: {error}")))?;
    if !output.status.success() {
        return Err(PlatformError::Internal(format!(
            "pbpaste failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[allow(clippy::disallowed_methods)] // pbcopy is waited to completion before returning
pub fn set(value: &str) -> Result<(), PlatformError> {
    let mut child = Command::new("pbcopy")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| PlatformError::Internal(format!("run pbcopy: {error}")))?;
    child
        .stdin
        .take()
        .ok_or_else(|| PlatformError::Internal("pbcopy stdin unavailable".to_owned()))?
        .write_all(value.as_bytes())
        .map_err(|error| PlatformError::Internal(format!("write pbcopy: {error}")))?;
    let status = child
        .wait()
        .map_err(|error| PlatformError::Internal(format!("wait pbcopy: {error}")))?;
    if !status.success() {
        return Err(PlatformError::Internal("pbcopy failed".to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // IT-111/IT-132: clipboard read/write is real and round-trips.
    #[test]
    fn it_111_clipboard_round_trip() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let previous = get().expect("read clipboard");
        let probe = format!("cos1967-clipboard-{}", std::process::id());
        set(&probe).expect("write clipboard");
        assert_eq!(get().expect("read clipboard"), probe);
        set(&previous).expect("restore clipboard");
    }
}
