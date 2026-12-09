use serde::{Deserialize, Serialize};

/// Resource ceilings applied before trusting central-directory metadata.
///
/// Central-directory sizes are attacker-controlled until verified, so all
/// cumulative accounting uses checked arithmetic against these limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InspectLimits {
    pub max_entries: usize,
    pub max_total_uncompressed: u64,
    pub max_entry_uncompressed: u64,
    /// Ratio checks only apply to entries at least this large, avoiding false
    /// positives on tiny, highly repetitive JSON/XML files.
    pub ratio_min_entry_bytes: u64,
    pub max_compression_ratio: u64,
    pub reject_compression_bombs: bool,
    pub max_header_read: usize,
    pub max_macho_read: usize,
    pub max_macho_commands: u32,
    pub max_plist_bytes: u64,
    pub max_texture_bytes: u64,
}

impl Default for InspectLimits {
    fn default() -> Self {
        Self {
            max_entries: 50_000,
            max_total_uncompressed: 2 * 1024 * 1024 * 1024,
            max_entry_uncompressed: 512 * 1024 * 1024,
            ratio_min_entry_bytes: 1024 * 1024,
            max_compression_ratio: 200,
            reject_compression_bombs: true,
            max_header_read: 64 * 1024,
            max_macho_read: 4 * 1024 * 1024,
            max_macho_commands: 4_096,
            max_plist_bytes: 4 * 1024 * 1024,
            max_texture_bytes: 1024 * 1024 * 1024,
        }
    }
}

impl InspectLimits {
    pub fn validate(&self) -> crate::Result<()> {
        if self.max_entries == 0
            || self.max_total_uncompressed == 0
            || self.max_entry_uncompressed == 0
            || self.max_header_read < 256
            || self.max_macho_commands == 0
            || self.max_compression_ratio == 0
        {
            return Err(crate::IpaError::LimitExceeded {
                limit: "non-zero InspectLimits and header >= 256",
                actual: format!("{self:?}"),
                entry: "<config>".into(),
            });
        }
        Ok(())
    }
}
