//! Hand-derived `prost` protobuf messages for YouTube SABR streaming requests and responses.
//! Zero external `protoc` dependency required.

use prost::Message;

#[derive(Clone, PartialEq, Message)]
pub struct FormatId {
    #[prost(int32, optional, tag = "1")]
    pub itag: Option<i32>,
    #[prost(uint64, optional, tag = "2")]
    pub last_modified: Option<u64>,
    #[prost(string, optional, tag = "3")]
    pub xtags: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct BufferedRange {
    #[prost(message, optional, tag = "1")]
    pub format_id: Option<FormatId>,
    #[prost(int64, optional, tag = "2")]
    pub start_time_ms: Option<i64>,
    #[prost(int64, optional, tag = "3")]
    pub duration_ms: Option<i64>,
    #[prost(int32, optional, tag = "4")]
    pub start_segment_index: Option<i32>,
    #[prost(int32, optional, tag = "5")]
    pub end_segment_index: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ClientAbrState {
    #[prost(int64, optional, tag = "16")]
    pub player_time_ms: Option<i64>,
    #[prost(int32, optional, tag = "28")]
    pub enabled_track_types_bitfield: Option<i32>,
    #[prost(int32, optional, tag = "40")]
    pub max_pacing_rate: Option<i32>,
    #[prost(float, optional, tag = "43")]
    pub playback_rate: Option<f32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct StreamerContext {
    #[prost(bytes = "vec", optional, tag = "2")]
    pub po_token: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "3")]
    pub playback_cookie: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct VideoPlaybackAbrRequest {
    #[prost(message, optional, tag = "1")]
    pub client_abr_state: Option<ClientAbrState>,
    #[prost(message, repeated, tag = "2")]
    pub selected_format_ids: Vec<FormatId>,
    #[prost(message, repeated, tag = "3")]
    pub buffered_ranges: Vec<BufferedRange>,
    #[prost(int64, optional, tag = "4")]
    pub player_time_ms: Option<i64>,
    #[prost(bytes = "vec", optional, tag = "5")]
    pub video_playback_ustreamer_config: Option<Vec<u8>>,
    #[prost(message, repeated, tag = "16")]
    pub selected_audio_format_ids: Vec<FormatId>,
    #[prost(message, repeated, tag = "17")]
    pub selected_video_format_ids: Vec<FormatId>,
    #[prost(message, optional, tag = "19")]
    pub streamer_context: Option<StreamerContext>,
}

#[derive(Clone, PartialEq, Message)]
pub struct MediaHeader {
    #[prost(uint32, optional, tag = "1")]
    pub header_id: Option<u32>,
    #[prost(string, optional, tag = "2")]
    pub video_id: Option<String>,
    #[prost(int32, optional, tag = "3")]
    pub itag: Option<i32>,
    #[prost(uint64, optional, tag = "4")]
    pub lmt: Option<u64>,
    #[prost(string, optional, tag = "5")]
    pub xtags: Option<String>,
    #[prost(int64, optional, tag = "6")]
    pub start_range: Option<i64>,
    #[prost(bool, optional, tag = "8")]
    pub is_init_seg: Option<bool>,
    #[prost(int64, optional, tag = "9")]
    pub sequence_number: Option<i64>,
    #[prost(int64, optional, tag = "11")]
    pub start_ms: Option<i64>,
    #[prost(int64, optional, tag = "12")]
    pub duration_ms: Option<i64>,
    #[prost(message, optional, tag = "13")]
    pub format_id: Option<FormatId>,
    #[prost(int64, optional, tag = "14")]
    pub content_length: Option<i64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct NextRequestPolicy {
    #[prost(int32, optional, tag = "1")]
    pub target_audio_readahead_ms: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    pub target_video_readahead_ms: Option<i32>,
    #[prost(int32, optional, tag = "4")]
    pub backoff_time_ms: Option<i32>,
    #[prost(bytes = "vec", optional, tag = "7")]
    pub playback_cookie: Option<Vec<u8>>,
    #[prost(string, optional, tag = "8")]
    pub video_id: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SabrRedirect {
    #[prost(string, optional, tag = "1")]
    pub url: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SabrError {
    #[prost(string, optional, tag = "1")]
    pub r#type: Option<String>,
    #[prost(int32, optional, tag = "2")]
    pub code: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct StreamProtectionStatus {
    #[prost(int32, optional, tag = "1")]
    pub status: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    pub max_retries: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prost_sabr_request_round_trips() {
        let req = VideoPlaybackAbrRequest {
            client_abr_state: Some(ClientAbrState {
                player_time_ms: Some(15_000),
                enabled_track_types_bitfield: Some(0),
                max_pacing_rate: None,
                playback_rate: Some(1.25),
            }),
            selected_format_ids: vec![FormatId {
                itag: Some(248),
                last_modified: Some(1_700_000_000),
                xtags: None,
            }],
            buffered_ranges: vec![],
            player_time_ms: Some(15_000),
            video_playback_ustreamer_config: Some(vec![1, 2, 3]),
            selected_audio_format_ids: vec![],
            selected_video_format_ids: vec![FormatId {
                itag: Some(248),
                last_modified: Some(1_700_000_000),
                xtags: None,
            }],
            streamer_context: Some(StreamerContext {
                po_token: Some(b"potoken-bytes".to_vec()),
                playback_cookie: None,
            }),
        };

        let encoded = req.encode_to_vec();
        let decoded = VideoPlaybackAbrRequest::decode(encoded.as_slice()).expect("decode");
        assert_eq!(decoded, req);
    }
}
