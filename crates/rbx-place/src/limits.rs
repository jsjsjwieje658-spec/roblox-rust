use serde::{Deserialize, Serialize};

use crate::container::ContainerLimits;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaceLimits {
    pub max_file_bytes: usize,
    pub max_instances: usize,
    pub max_classes: usize,
    pub max_depth: usize,
    pub max_source_bytes: usize,
    pub max_total_source_bytes: usize,
    pub max_asset_refs: usize,
    pub max_prop_chunks: usize,
    pub max_raw_scan_uncompressed: usize,
    pub container: ContainerLimits,
}

impl Default for PlaceLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 64 * 1024 * 1024,
            max_instances: 200_000,
            max_classes: 2_048,
            max_depth: 96,
            max_source_bytes: 2 * 1024 * 1024,
            max_total_source_bytes: 64 * 1024 * 1024,
            max_asset_refs: 100_000,
            max_prop_chunks: 250_000,
            max_raw_scan_uncompressed: 256 * 1024 * 1024,
            container: ContainerLimits::default(),
        }
    }
}
