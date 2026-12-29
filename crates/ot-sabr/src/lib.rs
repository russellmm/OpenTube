//! SABR/UMP media framing, protobuf messages, DASH MPD synthesis, and the
//! authenticated localhost media proxy for OpenTube's video player.

pub mod dash;
pub mod downloader;
pub mod dvr_store;
pub mod error;
pub mod protos;
pub mod proxy;
pub mod sabr_stream;
pub mod segment_index;
pub mod ump;

pub use dash::{
    build_dash_mpd, build_dash_mpd_for_session, build_dash_mpd_with_options, DashMpdOptions,
};
pub use downloader::{
    download_direct_url_to_file, download_sabr_tracks, DownloadProgressTick, SabrDownloadSpec,
};
pub use dvr_store::{DvrStore, DEFAULT_MAX_DVR_DISK_BYTES};
pub use error::{Result, SabrError};
pub use proxy::{MediaProxyServer, ProxyBackoffCallback, RegisteredSession};
pub use sabr_stream::{
    decode_base64_flex, DvrStatusSnapshot, SabrBackoffCallback, SabrDvrOptions, SabrSessionConfig,
};
pub use ump::{UmpPart, UmpPartId};
