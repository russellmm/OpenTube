use thiserror::Error;

pub type Result<T> = std::result::Result<T, AccountError>;

#[derive(Debug, Error)]
pub enum AccountError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("OS secure storage is unavailable: {0}")]
    SecureStorageUnavailable(String),

    #[error("Failed to encrypt or decrypt stored cookies: {0}")]
    Crypto(String),

    #[error("DevTools pipe error: {0}")]
    CdpPipe(String),

    #[error("Browser process error: {0}")]
    Browser(String),
}
