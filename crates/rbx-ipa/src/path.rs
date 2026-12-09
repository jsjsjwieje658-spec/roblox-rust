use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{IpaError, Result};

pub const MAX_PATH_BYTES: usize = 1_024;
pub const MAX_COMPONENTS: usize = 64;
pub const MAX_COMPONENT_BYTES: usize = 255;

/// A validated, portable, relative archive path.
///
/// Rejects traversal (`..`), absolute paths, Windows separators/drives, NUL and
/// control characters, reserved DOS device names, and trailing dots/spaces so a
/// plan validated on Linux remains safe when later extracted on macOS/Windows.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SafeRelPath(String);

impl SafeRelPath {
    pub fn parse(raw: &str) -> Result<Self> {
        Self::parse_inner(raw, false)
    }

    /// Parse a directory entry; one trailing `/` is permitted and stripped.
    pub fn parse_dir(raw: &str) -> Result<Self> {
        Self::parse_inner(raw, true)
    }

    fn parse_inner(raw: &str, allow_trailing_slash: bool) -> Result<Self> {
        let reject = |reason: &str| IpaError::UnsafePath {
            path: raw.to_owned(),
            reason: reason.to_owned(),
        };
        if raw.is_empty() {
            return Err(reject("empty path"));
        }
        if raw.len() > MAX_PATH_BYTES {
            return Err(reject("path exceeds 1024 bytes"));
        }
        if raw.starts_with('/') {
            return Err(reject("absolute POSIX path"));
        }
        if raw.contains('\\') {
            return Err(reject("backslash separator is not portable"));
        }
        if raw.chars().any(|c| c.is_control() || c == '\u{7f}') {
            return Err(reject("control character in path"));
        }

        let trimmed = if allow_trailing_slash {
            raw.strip_suffix('/').unwrap_or(raw)
        } else {
            raw
        };
        if trimmed.is_empty() || trimmed.ends_with('/') {
            return Err(reject("empty path component"));
        }

        let parts: Vec<&str> = trimmed.split('/').collect();
        if parts.len() > MAX_COMPONENTS {
            return Err(reject("too many path components"));
        }
        for (idx, part) in parts.iter().enumerate() {
            if part.is_empty() || *part == "." || *part == ".." {
                return Err(reject("empty, '.', or '..' component"));
            }
            if part.len() > MAX_COMPONENT_BYTES {
                return Err(reject("component exceeds 255 bytes"));
            }
            if part.contains(':') {
                return Err(reject("colon / drive / alternate stream syntax"));
            }
            if part.ends_with(' ') || part.ends_with('.') {
                return Err(reject("trailing dot or space in component"));
            }
            if idx == 0 && part.starts_with('~') {
                return Err(reject("home-relative '~' prefix"));
            }
            let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
            let dos_device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || (stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && matches!(stem.as_bytes()[3], b'1'..=b'9'));
            if dos_device {
                return Err(reject("reserved DOS device name"));
            }
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }

    pub fn depth(&self) -> usize {
        self.0.split('/').count()
    }

    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    pub fn starts_with_dir(&self, prefix: &str) -> bool {
        self.0 == prefix
            || (self.0.starts_with(prefix)
                && self.0.as_bytes().get(prefix.len()).copied() == Some(b'/'))
    }

    /// Join onto a destination root without touching the filesystem.
    pub fn join_under(&self, root: &Path) -> PathBuf {
        let mut out = root.to_path_buf();
        for part in self.components() {
            out.push(part);
        }
        out
    }
}

impl TryFrom<String> for SafeRelPath {
    type Error = IpaError;

    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl From<SafeRelPath> for String {
    fn from(value: SafeRelPath) -> Self {
        value.0
    }
}

impl std::fmt::Display for SafeRelPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_ipa_paths() {
        let p = SafeRelPath::parse(
            "Payload/Roblox.app/Frameworks/RobloxLib.framework/content/fonts/A.ttf",
        )
        .unwrap();
        assert_eq!(p.depth(), 7);
        assert_eq!(p.file_name(), "A.ttf");
        assert!(p.starts_with_dir("Payload/Roblox.app"));
        assert!(!p.starts_with_dir("Payload/Roblox"));
        assert!(SafeRelPath::parse_dir("Payload/Roblox.app/").is_ok());
    }

    #[test]
    fn rejects_traversal_and_platform_tricks() {
        for bad in [
            "",
            "/abs",
            "../x",
            "a/../b",
            "a/./b",
            "a//b",
            "a/",
            "a\\..\\b",
            "C:/evil",
            "a/C:/evil",
            "a/stream:ads",
            "~/x",
            "a/NUL.txt",
            "a/con",
            "a/lpt1.dat",
            "a/COM9",
            "a/COM0",
            "a/trailing. ",
            "a/trailing.",
            "a/trailing ",
            "a/nul\0byte",
            "a/new\nline",
        ] {
            if bad == "a/COM0" {
                assert!(SafeRelPath::parse(bad).is_ok(), "COM0 is not reserved");
                continue;
            }
            assert!(
                SafeRelPath::parse(bad).is_err(),
                "expected rejection: {bad:?}"
            );
        }
    }
}
