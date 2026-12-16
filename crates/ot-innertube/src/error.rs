use thiserror::Error;

pub type Result<T> = std::result::Result<T, InnerTubeError>;

#[derive(Debug, Error)]
pub enum InnerTubeError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("YouTube returned HTTP {status}")]
    HttpStatus { status: u16, body: String },

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("URL parse error: {0}")]
    Url(#[from] url::ParseError),

    #[error("Video is not playable ({status}): {reason}")]
    Unplayable { status: String, reason: String },

    #[error("This operation requires a signed-in and enabled YouTube account")]
    AccountRequired,

    #[error("Could not parse response: {0}")]
    Parse(String),
}

impl InnerTubeError {
    /// Returns `true` for HTTP 403/429 errors where the YouTube Player Fallback should activate.
    pub fn should_offer_fallback(&self) -> bool {
        matches!(self, Self::HttpStatus { status: 403 | 429, .. })
    }
}
