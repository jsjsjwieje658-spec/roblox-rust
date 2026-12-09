//! Static IPA inspection and data-only export planning.
//!
//! Safety contract:
//! - Nothing from an archive is ever executed, loaded, or decrypted.
//! - Archive paths are validated for cross-platform traversal before use.
//! - Central-directory sizes/ratios are capped before decompression windows.
//! - Native Mach-O code and Apple signature records are excluded from data export.
//! - External text inside an IPA (Markdown, plist strings, JSON) is untrusted data.

#![forbid(unsafe_code)]

pub mod classify;
pub mod error;
pub mod export;
pub mod inspect;
pub mod limits;
pub mod macho;
pub mod path;
pub mod plist_info;
pub mod texture;

pub use classify::{AssetKind, Classification, ReuseTier, RBXM_BINARY_MAGIC};
pub use error::{IpaError, Result};
pub use export::{
    build_export_plan, execute_export_plan, DataExportPlan, ExportItem, ExportOutcome,
    ExportPolicy, KindCount,
};
pub use inspect::{
    group_for, inspect_path, inspect_reader, EntryReport, InspectOptions, IpaReport,
    MachoFileReport, Observation, Rollup, TextureTotals,
};
pub use limits::InspectLimits;
pub use macho::{EncryptionStatus, MachoInfo, MachoSlice};
pub use path::SafeRelPath;
pub use plist_info::AppInfo;
pub use texture::{parse_texture_header, PixelFormat, TextureContainer, TextureInfo};
