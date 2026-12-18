use thiserror::Error;

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("Download cancelled")]
    Cancelled,
    #[error("FFmpeg is not installed or could not be found")]
    FfmpegMissing,
    #[error("FFmpeg failed: {0}")]
    FfmpegFailed(String),
    #[error("No matching stream format found: {0}")]
    FormatNotFound(String),
    #[error("SABR stream error: {0}")]
    Sabr(#[from] ot_sabr::SabrError),
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, DownloadError>;
