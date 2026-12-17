//! Focused InnerTube API client and YouTube Atom RSS feed fetcher for OpenTube.

pub mod client;
pub mod error;
pub mod parsers;
pub mod rss;

pub use client::{
    prepare_player_es6_nsig, AccountCredentials, InnerTubeClient, PlaylistPage, SabrMetadata,
    WatchPageBootstrap, WatchPayload,
};
pub use error::{InnerTubeError, Result};
