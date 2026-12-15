//! PNG validation, hashing and byte-budget guard.

use sha2::{Digest, Sha256};
use xai_desktop_platform::traits::PlatformError;

/// Largest screenshot this host will hand back without an explicit artifact
/// path. Larger images fail closed instead of being silently truncated.
pub const MAX_INLINE_IMAGE_BYTES: usize = 8 * 1024 * 1024;

pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn check_budget(len: usize, limit: usize) -> Result<(), PlatformError> {
    if len > limit {
        return Err(PlatformError::Internal(format!(
            "RESULT_TOO_LARGE: image is {len} bytes, limit is {limit}"
        )));
    }
    Ok(())
}

#[cfg(unix)]
pub fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
pub fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes
    }

    #[test]
    fn validates_png_header_and_dimensions() {
        let bytes = png_header(1280, 800);
        assert_eq!(png_dimensions(&bytes), Some((1280, 800)));
        assert_eq!(png_dimensions(b"not a png"), None);
        assert_eq!(png_dimensions(&png_header(0, 10)), None);
        assert_eq!(sha256_hex(b"abc").len(), 64);
    }

    #[test]
    fn byte_budget_fails_closed() {
        assert!(check_budget(10, 10).is_ok());
        let error = check_budget(11, 10).unwrap_err();
        assert!(format!("{error:?}").contains("RESULT_TOO_LARGE"));
    }
}
