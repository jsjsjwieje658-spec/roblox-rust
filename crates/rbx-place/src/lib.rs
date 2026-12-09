//! Bounded Roblox place/model loading over preserved game-data folders.
//!
//! Guarantees:
//! - Never executes scripts while parsing or auditing.
//! - Enforces byte, instance, class, depth, chunk, and source-size caps.
//! - Recovers `Source` from raw `PROP`/`SSTR` chunks that reflection-based DOM
//!   decoders omit as `DoesNotSerialize`.
//! - Separates locally resolvable `rbxasset://` content from network/service URIs.

#![forbid(unsafe_code)]

pub mod asset;
pub mod bundle;
pub mod complexity;
pub mod container;
pub mod error;
pub mod limits;
pub mod place;
pub mod raw_prop;
pub mod script;
pub mod texture_plan;

pub use asset::{ContentIndex, ContentUri, ResolutionStatus, ResolvedContent};
pub use bundle::{BundleCatalog, BundleFile, GameDataBundle};
pub use complexity::{
    evaluate_low_spec_fit, FitVerdict, LowSpecFitReport, MetricCheck, MetricStatus, SceneComplexity,
};
pub use container::{
    decompress_chunk, detect_format, scan_binary_container, BinaryContainerInfo, ChunkSummary,
    ContainerLimits, PlaceFormat, SstrSummary,
};
pub use error::{PlaceError, Result};
pub use limits::PlaceLimits;
pub use place::{
    load_place_bytes, load_place_path, ContentRefEntry, ContentRefReport, LoadedPlace,
    PlaceLoadOptions, PlaceStats, PlaceSummary, RoundtripReport,
};
pub use raw_prop::{scan_binary_strings, RawScanReport, RawStringEncoding, RawStringProp};
pub use script::{
    classify_script_bytes, scripts_from_raw_scan, BytecodePolicy, ScriptClass, ScriptInventory,
    ScriptPayloadKind, ScriptSummary, ScriptUnit,
};
pub use texture_plan::{plan_texture_upload, GpuRoute, TextureUploadPlan};
