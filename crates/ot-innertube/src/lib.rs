//! Focused InnerTube API client and YouTube Atom RSS feed fetcher for OpenTube.

pub mod client;
pub mod error;
pub mod parsers;
pub mod rss;

pub use client::{
    AccountCredentials, InnerTubeClient, PlaylistPage, SabrMetadata, WatchPayload, WebPoChallenge,
};
pub use error::{InnerTubeError, Result};
