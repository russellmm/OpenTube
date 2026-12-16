use thiserror::Error;

pub type Result<T> = std::result::Result<T, SabrError>;

#[derive(Debug, Error)]
pub enum SabrError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("Protobuf decode error: {0}")]
    Decode(#[from] prost::DecodeError),

    #[error("Invalid UMP frame: {0}")]
    InvalidUmp(String),
}
