//! Deterministic low-spec runtime primitives for older iOS hardware.
//!
//! The core (with `--no-default-features`) has no C/C++ dependencies and can be
//! type-checked for `aarch64-apple-ios` without a GPU or wall-clock dependency.
//! Enabling `luau` adds a sandboxed open-source Luau VM with memory and
//! instruction ceilings plus Roblox-style math types and `task` scheduling.

#![forbid(unsafe_code)]

pub mod clock;
pub mod device;
pub mod error;
#[cfg(feature = "luau")]
pub mod luau;
pub mod memory;
pub mod quality;
pub mod runtime;
pub mod scheduler;

pub use clock::{ClockConfig, FixedStepClock, FrameStep, NANOS_PER_SEC};
pub use device::{DeviceProfile, DeviceTier};
pub use error::{Result, RuntimeError};
#[cfg(feature = "luau")]
pub use luau::{ChunkOutcome, LuauBudget, LuauRuntime, SyntaxReport, TaskStepSummary};
pub use memory::{
    GovernorDecision, MemoryBudget, MemoryGovernor, MemorySample, PoolKind, PoolUsage, Pressure,
};
pub use quality::{baseline_ceiling, QualityLevel, QualitySettings, TexturePolicyDecision};
pub use runtime::{GovernorTuning, LowSpecRuntime, QualityChange, TaskRun, TickOutcome};
pub use scheduler::{DrainReport, RunPhase, SchedulerConfig, TaskId, TaskScheduler};
