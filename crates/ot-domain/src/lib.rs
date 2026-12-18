//! Core domain models for OpenTube.
//!
//! All types here are UI-agnostic and serializable so they can be shared across
//! storage, networking, the Tauri host, and the WASM frontend.

pub mod account;
pub mod download;
pub mod library;
pub mod media;
pub mod settings;

pub use account::*;
pub use download::*;
pub use library::*;
pub use media::*;
pub use settings::*;
