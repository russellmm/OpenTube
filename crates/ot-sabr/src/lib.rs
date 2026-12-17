//! SABR/UMP media framing, protobuf messages, DASH MPD synthesis, and the
//! authenticated localhost media proxy for OpenTube's video player.

pub mod dash;
pub mod error;
pub mod protos;
pub mod proxy;
pub mod sabr_stream;
pub mod ump;

pub use dash::{build_dash_mpd, build_dash_mpd_with_options};
pub use error::{Result, SabrError};
pub use proxy::{BotGuardResultPayload, MediaProxyServer, RegisteredSession};
pub use sabr_stream::{decode_base64_flex, SabrSessionConfig};
pub use ump::{UmpPart, UmpPartId};
