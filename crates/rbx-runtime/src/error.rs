#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RuntimeError {
    #[error("invalid device profile: {0}")]
    InvalidDevice(String),

    #[error("invalid quality settings: {0}")]
    InvalidQuality(String),

    #[error("invalid memory budget: {0}")]
    InvalidBudget(String),

    #[error("invalid clock config: {0}")]
    InvalidClock(String),

    #[error("scheduler task limit reached ({0})")]
    TaskLimit(usize),

    #[error("invalid scheduler configuration: {0}")]
    InvalidScheduler(String),

    #[cfg(feature = "luau")]
    #[error("Luau budget exceeded: {0}")]
    LuauBudget(String),

    #[cfg(feature = "luau")]
    #[error("Luau error: {0}")]
    Luau(String),
}

pub type Result<T> = std::result::Result<T, RuntimeError>;
