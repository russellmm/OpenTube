//! SABR/UMP media framing, protobuf messages, DASH MPD synthesis, and the
//! authenticated localhost media proxy for OpenTube's video player.

pub mod dash;
pub mod error;
pub mod protos;
pub mod proxy;
pub mod ump;

pub use dash::build_dash_mpd;
pub use error::{Result, SabrError};
pub use proxy::{MediaProxyServer, RegisteredSession};
pub use ump::{UmpPart, UmpPartId};
