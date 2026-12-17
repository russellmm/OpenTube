//! Full SABR (Server-Adaptive Bitrate) UMP streaming client and response assembler.
//!
//! Used as OpenTube's secondary ad-free native playback engine when direct `IOS` adaptive
//! DASH URLs are unavailable and YouTube serves `serverAbrStreamingUrl` + `ustreamerConfig`.

use std::collections::{BTreeMap, HashMap};

use bytes::{Bytes, BytesMut};
use prost::Message;

use ot_domain::StreamFormat;

use crate::error::{Result, SabrError};
use crate::protos::{
    BufferedRange, ClientAbrState, FormatId, MediaHeader, NextRequestPolicy,
    SabrError as ProtoSabrError, SabrRedirect, StreamProtectionStatus, StreamerContext,
    VideoPlaybackAbrRequest,
};
use crate::ump::{parse_parts, read_varint, UmpPartId};

/// Static configuration for a SABR streaming session.
#[derive(Debug, Clone)]
pub struct SabrSessionConfig {
    pub server_abr_streaming_url: String,
    pub ustreamer_config: Option<Vec<u8>>,
    pub po_token: Option<Vec<u8>>,
}

/// A single decoded media segment (init or media chunk) extracted from a SABR UMP response.
#[derive(Debug, Clone)]
pub struct SabrMediaSegment {
    pub header: MediaHeader,
    pub data: Bytes,
}

/// Parsed parts from one SABR UMP HTTP response.
#[derive(Debug, Default)]
pub struct SabrUmpBatch {
    pub segments: Vec<SabrMediaSegment>,
    pub next_request_policy: Option<NextRequestPolicy>,
    pub redirect_url: Option<String>,
    pub sabr_error: Option<ProtoSabrError>,
    pub protection_status: Option<StreamProtectionStatus>,
}

/// Slice returned to the localhost HTTP proxy for a Range or full GET request.
#[derive(Debug, Clone)]
pub struct SabrByteSlice {
    pub bytes: Bytes,
    pub start: u64,
    pub total_length: Option<u64>,
    pub is_partial: bool,
}

/// Cached byte chunks for one itag (keyed by starting byte offset).
#[derive(Debug, Default)]
struct TrackBuffer {
    chunks: BTreeMap<u64, Bytes>,
    buffered_ranges: Vec<BufferedRange>,
    content_length: Option<u64>,
}

impl TrackBuffer {
    fn insert_segment(&mut self, seg: SabrMediaSegment) {
        if let Some(cl) = seg.header.content_length.filter(|&v| v > 0) {
            self.content_length = Some(cl as u64);
        }
        let offset = if seg.header.is_init_seg == Some(true) {
            0
        } else {
            seg.header.start_range.unwrap_or(0).max(0) as u64
        };
        if !seg.data.is_empty() {
            self.chunks.insert(offset, seg.data);
        }
        if let (Some(start_ms), Some(dur_ms)) = (seg.header.start_ms, seg.header.duration_ms) {
            if let Some(fid) = seg.header.format_id.clone().or_else(|| {
                seg.header.itag.map(|itag| FormatId {
                    itag: Some(itag),
                    last_modified: seg.header.lmt,
                    xtags: seg.header.xtags.clone(),
                })
            }) {
                self.buffered_ranges.push(BufferedRange {
                    format_id: Some(fid),
                    start_time_ms: Some(start_ms),
                    duration_ms: Some(dur_ms),
                    start_segment_index: seg.header.sequence_number.map(|n| n as i32),
                    end_segment_index: seg.header.sequence_number.map(|n| n as i32),
                });
            }
        }
    }

    /// Attempts to read `[req_start..=req_end]` cleanly from cached contiguous chunks.
    fn read_range(&self, req_start: u64, req_end: u64) -> Option<Bytes> {
        if req_end < req_start {
            return Some(Bytes::new());
        }
        let target_len = (req_end - req_start + 1) as usize;
        let mut out = BytesMut::with_capacity(target_len.min(4 * 1024 * 1024));
        let mut cursor = req_start;

        for (&chunk_start, chunk) in &self.chunks {
            let chunk_end = chunk_start.saturating_add(chunk.len() as u64);
            if chunk_end <= cursor {
                continue;
            }
            if chunk_start > cursor {
                // Gap in cached bytes before cursor.
                return None;
            }
            let local_start = (cursor - chunk_start) as usize;
            let take = ((req_end + 1 - cursor) as usize).min(chunk.len() - local_start);
            out.extend_from_slice(&chunk[local_start..local_start + take]);
            cursor += take as u64;
            if cursor > req_end {
                return Some(out.freeze());
            }
        }
        None
    }
}

/// Mutable per-session SABR state shared across Range requests for one video.
#[derive(Debug)]
pub struct SabrSessionState {
    current_url: String,
    ustreamer_config: Option<Vec<u8>>,
    po_token: Option<Vec<u8>>,
    playback_cookie: Option<Vec<u8>>,
    request_number: u32,
    tracks: HashMap<u32, TrackBuffer>,
}

impl SabrSessionState {
    pub fn new(config: SabrSessionConfig) -> Self {
        Self {
            current_url: config.server_abr_streaming_url,
            ustreamer_config: config.ustreamer_config,
            po_token: config.po_token,
            playback_cookie: None,
            request_number: 0,
            tracks: HashMap::new(),
        }
    }

    /// Builds a `VideoPlaybackAbrRequest` protobuf for `fmt`.
    pub fn build_request(&self, fmt: &StreamFormat, player_time_ms: i64) -> VideoPlaybackAbrRequest {
        let format_id = FormatId {
            itag: Some(fmt.itag as i32),
            last_modified: fmt.last_modified,
            xtags: fmt.xtags.clone(),
        };
        let buffered_ranges = self
            .tracks
            .get(&fmt.itag)
            .map(|t| t.buffered_ranges.clone())
            .unwrap_or_default();

        // Bitfield: 0 = audio+video, 1 = audio only, 2 = video only.
        let track_bitfield = if fmt.has_video && !fmt.has_audio {
            2
        } else if fmt.has_audio && !fmt.has_video {
            1
        } else {
            0
        };

        let (selected_audio, selected_video) = if fmt.has_audio && !fmt.has_video {
            (vec![format_id.clone()], Vec::new())
        } else {
            (Vec::new(), vec![format_id.clone()])
        };

        VideoPlaybackAbrRequest {
            client_abr_state: Some(ClientAbrState {
                player_time_ms: Some(player_time_ms.max(0)),
                enabled_track_types_bitfield: Some(track_bitfield),
                max_pacing_rate: None,
                playback_rate: Some(1.0),
            }),
            selected_format_ids: vec![format_id],
            buffered_ranges,
            player_time_ms: Some(player_time_ms.max(0)),
            video_playback_ustreamer_config: self.ustreamer_config.clone(),
            selected_audio_format_ids: selected_audio,
            selected_video_format_ids: selected_video,
            streamer_context: Some(StreamerContext {
                po_token: self.po_token.clone(),
                playback_cookie: self.playback_cookie.clone(),
            }),
        }
    }

    /// Fetches a requested HTTP byte range from the SABR endpoint (with in-memory caching and
    /// automatic `SabrRedirect` + `NextRequestPolicy.playback_cookie` handling).
    pub async fn fetch_byte_range(
        &mut self,
        http: &reqwest::Client,
        fmt: &StreamFormat,
        range: Option<(u64, Option<u64>)>,
        user_agent: &str,
        cookie_header: Option<&str>,
    ) -> Result<SabrByteSlice> {
        let req_start = range.map(|(s, _)| s).unwrap_or(0);
        let req_end = range
            .and_then(|(_, e)| e)
            .or_else(|| {
                self.tracks
                    .get(&fmt.itag)
                    .and_then(|t| t.content_length)
                    .or(fmt.content_length)
                    .map(|len| len.saturating_sub(1))
            })
            .unwrap_or(req_start.saturating_add(512 * 1024 - 1));

        if let Some(track) = self.tracks.get(&fmt.itag) {
            if let Some(hit) = track.read_range(req_start, req_end) {
                let total = track.content_length.or(fmt.content_length);
                return Ok(SabrByteSlice {
                    bytes: hit,
                    start: req_start,
                    total_length: total,
                    is_partial: range.is_some(),
                });
            }
        }

        // Up to 4 SABR round-trips to satisfy redirects and pull enough chunks for the byte range.
        for _attempt in 0..4 {
            let abr_req = self.build_request(fmt, 0);
            let encoded = abr_req.encode_to_vec();
            self.request_number = self.request_number.saturating_add(1);

            let url = if self.current_url.contains('?') {
                format!("{}&rn={}", self.current_url, self.request_number)
            } else {
                format!("{}?rn={}", self.current_url, self.request_number)
            };

            let mut req_builder = http
                .post(&url)
                .header(reqwest::header::USER_AGENT, user_agent)
                .header(reqwest::header::CONTENT_TYPE, "application/x-protobuf")
                .header(reqwest::header::ACCEPT, "application/vnd.yt-ump")
                .header(reqwest::header::ORIGIN, "https://www.youtube.com")
                .header(reqwest::header::REFERER, "https://www.youtube.com/")
                .body(encoded);

            if let Some(cookie) = cookie_header {
                req_builder = req_builder.header(reqwest::header::COOKIE, cookie);
            }

            let resp = req_builder.send().await?;
            if !resp.status().is_success() {
                return Err(SabrError::InvalidUmp(format!(
                    "SABR upstream returned HTTP {}",
                    resp.status()
                )));
            }
            let body = resp.bytes().await?;
            let batch = parse_sabr_ump_response(body)?;

            if let Some(policy) = batch.next_request_policy {
                if policy.playback_cookie.is_some() {
                    self.playback_cookie = policy.playback_cookie;
                }
            }
            if let Some(redirect) = batch.redirect_url {
                if !redirect.is_empty() {
                    self.current_url = redirect;
                    if batch.segments.is_empty() {
                        continue;
                    }
                }
            }
            if let Some(err) = batch.sabr_error {
                return Err(SabrError::InvalidUmp(format!(
                    "SABR server error {:?} (code {:?})",
                    err.r#type, err.code
                )));
            }

            for seg in batch.segments {
                let itag = seg
                    .header
                    .itag
                    .or_else(|| seg.header.format_id.as_ref().and_then(|f| f.itag))
                    .unwrap_or(fmt.itag as i32) as u32;
                self.tracks.entry(itag).or_default().insert_segment(seg);
            }

            if let Some(track) = self.tracks.get(&fmt.itag) {
                let clamped_end = track
                    .content_length
                    .or(fmt.content_length)
                    .map(|len| req_end.min(len.saturating_sub(1)))
                    .unwrap_or(req_end);
                if let Some(hit) = track.read_range(req_start, clamped_end) {
                    let total = track.content_length.or(fmt.content_length);
                    return Ok(SabrByteSlice {
                        bytes: hit,
                        start: req_start,
                        total_length: total,
                        is_partial: range.is_some(),
                    });
                }
            }
        }

        Err(SabrError::InvalidUmp(format!(
            "SABR stream did not yield requested range {req_start}-{req_end} for itag {}",
            fmt.itag
        )))
    }
}

/// Decodes a raw UMP binary response into assembled media segments and SABR control directives.
pub fn parse_sabr_ump_response(raw: Bytes) -> Result<SabrUmpBatch> {
    let parts = parse_parts(raw)?;
    let mut batch = SabrUmpBatch::default();

    let mut headers_by_id: HashMap<u32, MediaHeader> = HashMap::new();
    let mut buffers_by_id: HashMap<u32, BytesMut> = HashMap::new();

    for part in parts {
        match UmpPartId::from_u32(part.part_type) {
            Some(UmpPartId::MediaHeader) => {
                if let Ok(mh) = MediaHeader::decode(part.data.as_ref()) {
                    let hid = mh.header_id.unwrap_or(0);
                    headers_by_id.insert(hid, mh);
                    buffers_by_id.entry(hid).or_default();
                }
            }
            Some(UmpPartId::Media) => {
                if let Some((hid, consumed)) = read_varint(&part.data) {
                    if consumed <= part.data.len() {
                        buffers_by_id
                            .entry(hid)
                            .or_default()
                            .extend_from_slice(&part.data[consumed..]);
                    }
                }
            }
            Some(UmpPartId::MediaEnd) => {
                if let Some((hid, _)) = read_varint(&part.data) {
                    if let (Some(header), Some(buf)) =
                        (headers_by_id.remove(&hid), buffers_by_id.remove(&hid))
                    {
                        batch.segments.push(SabrMediaSegment {
                            header,
                            data: buf.freeze(),
                        });
                    }
                }
            }
            Some(UmpPartId::NextRequestPolicy) => {
                if let Ok(policy) = NextRequestPolicy::decode(part.data.as_ref()) {
                    batch.next_request_policy = Some(policy);
                }
            }
            Some(UmpPartId::SabrRedirect) => {
                if let Ok(redir) = SabrRedirect::decode(part.data.as_ref()) {
                    batch.redirect_url = redir.url;
                }
            }
            Some(UmpPartId::SabrError) => {
                if let Ok(err) = ProtoSabrError::decode(part.data.as_ref()) {
                    batch.sabr_error = Some(err);
                }
            }
            Some(UmpPartId::StreamProtectionStatus) => {
                if let Ok(status) = StreamProtectionStatus::decode(part.data.as_ref()) {
                    batch.protection_status = Some(status);
                }
            }
            _ => {}
        }
    }

    // Flush any media buffers whose MediaEnd part was omitted at EOF.
    for (hid, buf) in buffers_by_id {
        if !buf.is_empty() {
            if let Some(header) = headers_by_id.remove(&hid) {
                batch.segments.push(SabrMediaSegment {
                    header,
                    data: buf.freeze(),
                });
            }
        }
    }

    Ok(batch)
}

/// Decodes standard or URL-safe base64 (with or without padding) into raw bytes.
pub fn decode_base64_flex(input: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity((cleaned.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in cleaned {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// Parses an HTTP `Range: bytes=start-end` header value.
pub fn parse_http_range(header_val: &str) -> Option<(u64, Option<u64>)> {
    let spec = header_val.trim().strip_prefix("bytes=")?;
    let first_range = spec.split(',').next()?.trim();
    let (start_s, end_s) = first_range.split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = if end_s.trim().is_empty() {
        None
    } else {
        Some(end_s.trim().parse::<u64>().ok()?)
    };
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ump::{encode_parts, write_varint, UmpPart};

    #[test]
    fn assembles_sabr_ump_media_and_control_parts() {
        let mh = MediaHeader {
            header_id: Some(7),
            video_id: Some("vid12345678".into()),
            itag: Some(248),
            lmt: Some(1_700_000_000),
            xtags: None,
            start_range: Some(0),
            is_init_seg: Some(true),
            sequence_number: Some(0),
            start_ms: Some(0),
            duration_ms: Some(5000),
            format_id: None,
            content_length: Some(11),
        };
        let mut media_payload = BytesMut::new();
        write_varint(7, &mut media_payload);
        media_payload.extend_from_slice(b"hello world");

        let mut end_payload = BytesMut::new();
        write_varint(7, &mut end_payload);

        let policy = NextRequestPolicy {
            target_audio_readahead_ms: Some(10_000),
            target_video_readahead_ms: Some(10_000),
            backoff_time_ms: None,
            playback_cookie: Some(b"cookie-123".to_vec()),
            video_id: Some("vid12345678".into()),
        };

        let raw = encode_parts(&[
            UmpPart {
                part_type: UmpPartId::MediaHeader as u32,
                data: Bytes::from(mh.encode_to_vec()),
            },
            UmpPart {
                part_type: UmpPartId::Media as u32,
                data: media_payload.freeze(),
            },
            UmpPart {
                part_type: UmpPartId::MediaEnd as u32,
                data: end_payload.freeze(),
            },
            UmpPart {
                part_type: UmpPartId::NextRequestPolicy as u32,
                data: Bytes::from(policy.encode_to_vec()),
            },
        ]);

        let batch = parse_sabr_ump_response(raw).expect("parse batch");
        assert_eq!(batch.segments.len(), 1);
        assert_eq!(batch.segments[0].header.itag, Some(248));
        assert_eq!(batch.segments[0].data.as_ref(), b"hello world");
        assert_eq!(
            batch
                .next_request_policy
                .as_ref()
                .and_then(|p| p.playback_cookie.as_deref()),
            Some(b"cookie-123".as_slice())
        );

        let mut tb = TrackBuffer::default();
        tb.insert_segment(batch.segments[0].clone());
        assert_eq!(tb.read_range(0, 4).as_deref(), Some(b"hello".as_slice()));
        assert_eq!(tb.read_range(6, 10).as_deref(), Some(b"world".as_slice()));
        assert_eq!(tb.read_range(6, 15), None);
    }

    #[test]
    fn decodes_base64_and_parses_http_range() {
        assert_eq!(decode_base64_flex("aGVsbG8=").as_deref(), Some(b"hello".as_slice()));
        assert_eq!(decode_base64_flex("aGVsbG8").as_deref(), Some(b"hello".as_slice()));
        assert_eq!(parse_http_range("bytes=0-740"), Some((0, Some(740))));
        assert_eq!(parse_http_range("bytes=1024-"), Some((1024, None)));
    }
}
