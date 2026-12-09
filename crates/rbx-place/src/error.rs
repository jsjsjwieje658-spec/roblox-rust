#[derive(Debug, thiserror::Error)]
pub enum PlaceError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("place/model input is {actual} bytes, exceeding {max} bytes")]
    TooLarge { actual: usize, max: usize },

    #[error("unsupported place/model container (expected binary <roblox! magic or XML <roblox>)")]
    UnsupportedFormat,

    #[error("place limit {limit} exceeded: {actual}")]
    LimitExceeded { limit: &'static str, actual: String },

    #[error("malformed binary container: {0}")]
    Container(String),

    #[error("decode failed: {0}")]
    Decode(String),

    #[error("encode failed: {0}")]
    Encode(String),

    #[error("IPA error: {0}")]
    Ipa(#[from] rbx_ipa::IpaError),

    #[error("ZIP entry error: {0}")]
    Zip(String),
}

pub type Result<T> = std::result::Result<T, PlaceError>;
