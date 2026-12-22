//! Full SABR (Server-Adaptive Bitrate) UMP streaming client and byte-range assembler.
//!
//! Serves Shaka Player's standard DASH `<SegmentBase>` HTTP Range requests directly out of
//! YouTube's SABR UMP protocol (honoring `SabrContextUpdate`, `SabrContextSendingPolicy`,
//! `NextRequestPolicy` backoff & `playback_cookie`, `SabrRedirect`, and `StreamProtectionStatus`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use prost::Message;
use tokio::sync::{Mutex, RwLock};

use ot_domain::StreamFormat;

use crate::error::{Result, SabrError};
use crate::protos::{
    BufferedRange, ClientAbrState, ClientInfo, FormatId, MediaHeader, NextRequestPolicy,
    SabrContext, SabrContextSendingPolicy, SabrContextUpdate, SabrError as ProtoSabrError,
    SabrRedirect, StreamProtectionStatus, StreamerContext, TimeRange, VideoPlaybackAbrRequest,
};
use crate::ump::{parse_parts, read_varint, IncrementalUmpParser, UmpPart, UmpPartId};

/// Per-track in-memory cache ceiling (192 MiB) so high-bitrate 4K60 streams (~90+ Mbps) can hold
/// multiple 30–55 MB clusters without evicting in-flight ranges.
const MAX_TRACK_CACHE_BYTES: usize = 192 * 1024 * 1024;
/// Maximum single `NextRequestPolicy.backoff_time_ms` wait honored by the client.
const MAX_SINGLE_BACKOFF_MS: u64 = 15_000;
/// Maximum cumulative backoff sleep within a single byte-range fetch.
const MAX_TOTAL_BACKOFF_MS: u64 = 15_000;
/// Number of transient upstream HTTP errors retried inside a single SABR byte-range fetch.
const MAX_TRANSIENT_HTTP_RETRIES: u32 = 2;
/// Maximum SABR protocol round-trips per byte-range request (redirect + context + seek refine).
const MAX_SABR_ATTEMPTS: usize = 10;
/// Once the requested byte range is already satisfied by completed segments in an in-flight SABR
/// UMP response, keep draining speculative follow-on segments for at most this grace window so
/// fast connections still batch-cache multiple segments while slower connections return promptly.
const EARLY_RETURN_DRAIN_GRACE: Duration = Duration::from_millis(1500);
/// Maximum total elapsed time for a single SABR response once the requested byte range is already
/// complete; beyond this point return immediately instead of waiting on extra speculative segments.
const EARLY_RETURN_MAX_TOTAL_WAIT: Duration = Duration::from_secs(6);

const ENABLED_TRACK_VIDEO_AND_AUDIO: i32 = 0;
const ENABLED_TRACK_AUDIO_ONLY: i32 = 1;
const ENABLED_TRACK_VIDEO_ONLY: i32 = 2;

const WRITE_POLICY_KEEP_EXISTING: i32 = 2;

/// Callback invoked whenever a SABR session waits on a server-requested backoff delay
/// (`remaining_ms > 0` when starting/updating a wait, `0` once cleared).
pub type SabrBackoffCallback = Arc<dyn Fn(u64) + Send + Sync>;

/// Static configuration for a SABR streaming session.
#[derive(Debug, Clone)]
pub struct SabrSessionConfig {
    pub server_abr_streaming_url: String,
    pub ustreamer_config: Option<Vec<u8>>,
    pub po_token: Option<Vec<u8>>,
    pub client_version: String,
    pub duration_seconds: i64,
    pub formats: Vec<StreamFormat>,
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
    pub sabr_context_updates: Vec<SabrContextUpdate>,
    pub sabr_context_sending_policies: Vec<SabrContextSendingPolicy>,
}

/// Slice returned to the localhost HTTP proxy for a Range or full GET request.
#[derive(Debug, Clone)]
pub struct SabrByteSlice {
    pub bytes: Bytes,
    pub start: u64,
    pub total_length: Option<u64>,
    pub is_partial: bool,
}

#[derive(Debug, Clone)]
struct CachedChunk {
    bytes: Bytes,
    start_ms: Option<i64>,
    duration_ms: Option<i64>,
    sequence_number: Option<i64>,
    is_init: bool,
}

/// Cached byte chunks for one itag (keyed by starting byte offset).
#[derive(Debug, Default)]
struct TrackBuffer {
    chunks: BTreeMap<u64, CachedChunk>,
    total_bytes: usize,
}

impl TrackBuffer {
    /// Inserts a complete decoded segment into the track cache without evicting existing entries.
    /// Call [`Self::evict_to_cap`] after reading the requested slice so high-bitrate 4K batches
    /// never evict the requested range before it can be served.
    fn insert_segment(&mut self, seg: SabrMediaSegment) {
        if seg.data.is_empty() {
            return;
        }
        // Reject truncated segments so we never serve partial/corrupt media ranges.
        if let Some(expected) = seg.header.content_length.filter(|&n| n > 0) {
            if (seg.data.len() as i64) < expected {
                return;
            }
        }

        let is_init = seg.header.is_init_seg == Some(true);
        let offset = if is_init {
            0
        } else {
            let Some(start_range) = seg.header.start_range.filter(|&r| r >= 0) else {
                // Never overwrite offset 0 (init segment) when a media chunk lacks start_range.
                return;
            };
            start_range as u64
        };

        let start_ms = seg.header.effective_start_ms();
        let duration_ms = seg.header.effective_duration_ms();
        let added = seg.data.len();

        if let Some(prev) = self.chunks.insert(
            offset,
            CachedChunk {
                bytes: seg.data,
                start_ms,
                duration_ms,
                sequence_number: seg.header.sequence_number,
                is_init,
            },
        ) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes.len());
        }
        self.total_bytes = self.total_bytes.saturating_add(added);
    }

    /// Evicts non-init chunks outside `[protect_start..=protect_end]` until `total_bytes <= max_bytes`,
    /// preferring chunks strictly behind the current playback offset before evicting ahead chunks.
    fn evict_to_cap(&mut self, max_bytes: usize, protect_start: u64, protect_end: u64) {
        while self.total_bytes > max_bytes {
            let victim = self
                .chunks
                .iter()
                .filter(|(&k, c)| {
                    if c.is_init {
                        return false;
                    }
                    let end = k.saturating_add(c.bytes.len() as u64);
                    // Protect any chunk overlapping the active requested range.
                    let overlaps = k <= protect_end && end > protect_start;
                    !overlaps
                })
                .max_by_key(|(&k, c)| {
                    let end = k.saturating_add(c.bytes.len() as u64);
                    // Tier 1: already-played chunks strictly behind `protect_start` (farthest first).
                    // Tier 0: future chunks ahead of `protect_end` (farthest first).
                    let behind_tier = u8::from(end <= protect_start);
                    (behind_tier, k.abs_diff(protect_start))
                })
                .map(|(&k, _)| k);
            let Some(k) = victim else {
                break;
            };
            if let Some(removed) = self.chunks.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
            }
        }
    }

    /// Returns the first byte offset inside `[req_start..=req_end]` missing from the cache,
    /// or `None` if the full range is already cached.
    fn first_missing_offset(&self, req_start: u64, req_end: u64) -> Option<u64> {
        if req_end < req_start {
            return None;
        }
        let mut cursor = req_start;
        for (&chunk_start, chunk) in &self.chunks {
            let chunk_end = chunk_start.saturating_add(chunk.bytes.len() as u64);
            if chunk_end <= cursor {
                continue;
            }
            if chunk_start > cursor {
                return Some(cursor);
            }
            cursor = chunk_end;
            if cursor > req_end {
                return None;
            }
        }
        Some(cursor)
    }

    /// Builds a SABR `BufferedRange` (including required `TimeRange`) for the contiguous span of
    /// cached media segments ending right before `req_start`. Returns `None` if the cache does not
    /// immediately precede `req_start` (e.g., on seeks), so YouTube cleanly honors `player_time_ms`.
    fn buffered_range_before(
        &self,
        format_id: FormatId,
        req_start: u64,
    ) -> Option<BufferedRange> {
        // (start_ms, end_ms, start_seq, end_seq, byte_end)
        let mut cur_span: Option<(i64, i64, i64, i64, u64)> = None;

        for (&chunk_start, chunk) in &self.chunks {
            if chunk.is_init {
                continue;
            }
            let chunk_end = chunk_start.saturating_add(chunk.bytes.len() as u64);
            if chunk_end > req_start {
                break;
            }
            let (Some(s_ms), Some(d_ms), Some(seq)) =
                (chunk.start_ms, chunk.duration_ms, chunk.sequence_number)
            else {
                continue;
            };
            if d_ms <= 0 || seq <= 0 {
                continue;
            }
            let e_ms = s_ms.saturating_add(d_ms);

            match cur_span {
                Some((span_s, span_e, span_s_seq, span_e_seq, _))
                    if seq == span_e_seq + 1 || (seq == span_e_seq && e_ms >= span_e) =>
                {
                    cur_span = Some((span_s, span_e.max(e_ms), span_s_seq, seq, chunk_end));
                }
                _ => {
                    cur_span = Some((s_ms, e_ms, seq, seq, chunk_end));
                }
            }
        }

        let (start_ms, end_ms, start_seq, end_seq, byte_end) = cur_span?;
        // Only attach a target-track BufferedRange when requesting immediately past our cached edge.
        if req_start > byte_end.saturating_add(64) {
            return None;
        }
        let duration_ms = end_ms.saturating_sub(start_ms);
        if duration_ms <= 0 {
            return None;
        }
        Some(BufferedRange {
            format_id: Some(format_id),
            start_time_ms: Some(start_ms),
            duration_ms: Some(duration_ms),
            start_segment_index: Some(start_seq as i32),
            end_segment_index: Some(end_seq as i32),
            time_range: Some(TimeRange {
                start_ticks: Some(start_ms),
                duration_ticks: Some(duration_ms),
                timescale: Some(1000),
            }),
        })
    }

    /// Sentinel `BufferedRange` telling YouTube's SABR server not to send segments for the
    /// companion track during a single-track Shaka byte-range fetch.
    fn full_discard_buffered_range(format_id: FormatId) -> BufferedRange {
        let max_i32 = i32::MAX;
        BufferedRange {
            format_id: Some(format_id),
            start_time_ms: Some(0),
            duration_ms: Some(i64::from(max_i32)),
            start_segment_index: Some(max_i32),
            end_segment_index: Some(max_i32),
            time_range: Some(TimeRange {
                start_ticks: Some(0),
                duration_ticks: Some(i64::from(max_i32)),
                timescale: Some(1000),
            }),
        }
    }

    /// Estimates `player_time_ms` for `req_start` using known cached segment byte/time anchors,
    /// falling back to linear scaling over the full format length.
    fn estimate_time_ms(&self, req_start: u64, fmt: &StreamFormat, duration_seconds: i64) -> i64 {
        let index_end = fmt
            .index_range
            .map(|(_, e)| e)
            .or_else(|| fmt.init_range.map(|(_, e)| e))
            .unwrap_or(2048);
        if req_start <= index_end {
            return 0;
        }

        let mut prev_anchor: Option<(u64, u64, i64, i64)> = None;
        let mut next_anchor: Option<(u64, i64)> = None;
        for (&start_byte, chunk) in &self.chunks {
            if chunk.is_init {
                continue;
            }
            let Some(s_ms) = chunk.start_ms else {
                continue;
            };
            let end_byte = start_byte.saturating_add(chunk.bytes.len() as u64);
            let dur_ms = chunk.duration_ms.unwrap_or(5_000).max(1);
            if start_byte <= req_start {
                prev_anchor = Some((start_byte, end_byte, s_ms, dur_ms));
            } else {
                next_anchor = Some((start_byte, s_ms));
                break;
            }
        }

        if let (Some((ps, _pe, p_ms, _)), Some((ns, n_ms))) = (prev_anchor, next_anchor) {
            if ns > ps && n_ms > p_ms {
                let frac = (req_start - ps) as f64 / (ns - ps) as f64;
                return (p_ms as f64 + frac * (n_ms - p_ms) as f64).round() as i64;
            }
        }

        if let Some((ps, pe, p_ms, dur_ms)) = prev_anchor {
            if req_start <= pe.saturating_add(64) {
                return p_ms + dur_ms;
            }
            let chunk_bytes = pe.saturating_sub(ps).max(1) as f64;
            let bytes_per_ms = chunk_bytes / (dur_ms as f64);
            if bytes_per_ms > 1.0 {
                let delta_ms = ((req_start - ps) as f64 / bytes_per_ms).round() as i64;
                let max_ms = (duration_seconds.max(1) * 1000).saturating_sub(1000);
                return (p_ms + delta_ms).clamp(0, max_ms);
            }
        }

        if let Some(total_len) = fmt.content_length.filter(|&l| l > 0) {
            let total_ms = duration_seconds.max(1) as f64 * 1000.0;
            let est = ((req_start as f64 / total_len as f64) * total_ms).round() as i64;
            return est.clamp(0, (duration_seconds.max(1) * 1000).saturating_sub(1000));
        }

        0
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
            let chunk_end = chunk_start.saturating_add(chunk.bytes.len() as u64);
            if chunk_end <= cursor {
                continue;
            }
            if chunk_start > cursor {
                return None;
            }
            let local_start = (cursor - chunk_start) as usize;
            let take = ((req_end + 1 - cursor) as usize).min(chunk.bytes.len() - local_start);
            out.extend_from_slice(&chunk.bytes[local_start..local_start + take]);
            cursor += take as u64;
            if cursor > req_end {
                return Some(out.freeze());
            }
        }
        None
    }
}

/// Maximum byte span returned for an open-ended HTTP Range request (`Range: bytes=start-`)
/// when served through SABR so native `<video>` / `<audio>` tags stream incrementally instead of
/// attempting to buffer the entire file in one round-trip.
const OPEN_ENDED_RANGE_WINDOW_BYTES: u64 = 512 * 1024;

type FormatTrackKey = (u32, Option<String>);

/// Mutable network/protocol state serialized across upstream SABR POSTs.
#[derive(Debug)]
struct SabrNetworkState {
    current_url: String,
    ustreamer_config: Option<Vec<u8>>,
    po_token: Option<Vec<u8>>,
    client_version: String,
    duration_seconds: i64,
    formats: Vec<StreamFormat>,
    playback_cookie: Option<Vec<u8>>,
    sabr_contexts: HashMap<i32, Vec<u8>>,
    active_sabr_context_types: HashSet<i32>,
    active_video_key: Option<FormatTrackKey>,
    active_audio_key: Option<FormatTrackKey>,
    request_number: u32,
    /// Exponentially smoothed download rate in **bytes/sec** (matching `ClientAbrState` tag 23).
    measured_bandwidth_bytes_per_sec: i64,
    /// Deadline imposed by the server's latest `NextRequestPolicy.backoff_time_ms`.
    backoff_until: Option<Instant>,
}

impl SabrNetworkState {
    fn format_id_for(fmt: &StreamFormat) -> FormatId {
        FormatId {
            itag: Some(fmt.itag as i32),
            last_modified: fmt.last_modified,
            xtags: fmt.xtags.clone(),
        }
    }

    fn find_by_key(&self, key: &FormatTrackKey) -> Option<&StreamFormat> {
        self.formats
            .iter()
            .find(|f| f.track_cache_key() == *key)
            .or_else(|| self.formats.iter().find(|f| f.itag == key.0))
    }

    fn companion_format(&self, fmt: &StreamFormat) -> Option<&StreamFormat> {
        if fmt.has_video && !fmt.has_audio {
            self.active_audio_key
                .as_ref()
                .and_then(|k| self.find_by_key(k))
                .or_else(|| self.formats.iter().find(|f| f.has_audio && !f.has_video))
        } else {
            self.active_video_key
                .as_ref()
                .and_then(|k| self.find_by_key(k))
                .or_else(|| self.formats.iter().find(|f| f.has_video && !f.has_audio))
        }
    }

    fn record_throughput(&mut self, bytes: usize, elapsed: Duration) {
        if bytes < 64 * 1024 {
            return;
        }
        let elapsed_ms = elapsed.as_millis().max(1);
        let sample_bytes_per_sec =
            ((bytes as u128) * 1000 / elapsed_ms).min(50_000_000) as i64;
        if self.measured_bandwidth_bytes_per_sec <= 0 {
            self.measured_bandwidth_bytes_per_sec = sample_bytes_per_sec;
        } else {
            self.measured_bandwidth_bytes_per_sec =
                (self.measured_bandwidth_bytes_per_sec * 3 + sample_bytes_per_sec) / 4;
        }
    }

    fn apply_context_updates(&mut self, updates: Vec<SabrContextUpdate>) {
        for upd in updates {
            let (Some(t), Some(v)) = (upd.r#type, upd.value) else {
                continue;
            };
            if v.is_empty() {
                continue;
            }
            let keep_existing = upd.write_policy == Some(WRITE_POLICY_KEEP_EXISTING);
            if !(keep_existing && self.sabr_contexts.contains_key(&t)) {
                self.sabr_contexts.insert(t, v);
            }
            if upd.send_by_default == Some(true) {
                self.active_sabr_context_types.insert(t);
            }
        }
    }

    fn apply_sending_policies(&mut self, policies: Vec<SabrContextSendingPolicy>) {
        for pol in policies {
            for t in pol.start_policy {
                self.active_sabr_context_types.insert(t);
            }
            for t in pol.stop_policy {
                self.active_sabr_context_types.remove(&t);
            }
            for t in pol.discard_policy {
                self.active_sabr_context_types.remove(&t);
                self.sabr_contexts.remove(&t);
            }
        }
    }

    fn record_backoff_ms(&mut self, backoff_ms: i32) {
        if backoff_ms <= 0 {
            return;
        }
        let clamped = (backoff_ms as u64).clamp(100, MAX_SINGLE_BACKOFF_MS);
        let deadline = Instant::now() + Duration::from_millis(clamped);
        if self.backoff_until.is_none_or(|prev| deadline > prev) {
            self.backoff_until = Some(deadline);
        }
    }

    /// Builds a `VideoPlaybackAbrRequest` protobuf matching YouTube's SABR wire schema,
    /// targeting only the requested track type, scaling viewport/bandwidth hints (bytes/sec)
    /// for 4K+ streams, and attaching valid `BufferedRange` entries with `TimeRange`.
    fn build_request(
        &self,
        fmt: &StreamFormat,
        player_time_ms: i64,
        need_init: bool,
        buffered_ranges: Vec<BufferedRange>,
    ) -> VideoPlaybackAbrRequest {
        let (audio_fmt, video_fmt) = if fmt.has_audio && !fmt.has_video {
            (Some(fmt), self.companion_format(fmt))
        } else {
            (self.companion_format(fmt), Some(fmt))
        };

        let selected_audio_format_ids: Vec<FormatId> =
            audio_fmt.map(Self::format_id_for).into_iter().collect();
        let selected_video_format_ids: Vec<FormatId> =
            video_fmt.map(Self::format_id_for).into_iter().collect();

        // Leave `initialization_format_ids` empty so SABR supplies `is_init_seg=true`
        // segments (containing initRange + indexRange) when requested.
        let _ = need_init;
        let initialization_format_ids = Vec::new();

        let enabled_track_types_bitfield = if fmt.has_video && !fmt.has_audio {
            ENABLED_TRACK_VIDEO_ONLY
        } else if fmt.has_audio && !fmt.has_video {
            ENABLED_TRACK_AUDIO_ONLY
        } else {
            ENABLED_TRACK_VIDEO_AND_AUDIO
        };

        let target_res = video_fmt.and_then(|v| v.height).unwrap_or(1080) as i32;
        let viewport_h = target_res.max(1080);
        let viewport_w = video_fmt
            .and_then(|v| v.width)
            .map(|w| w as i32)
            .unwrap_or_else(|| (viewport_h * 16) / 9)
            .max(1920);

        // `ClientAbrState.bandwidth_estimate` (tag 23) is expressed in bytes/sec.
        let video_bytes_per_sec = video_fmt
            .and_then(|v| v.bitrate)
            .map(|bits| (bits / 8).min(i64::MAX as u64) as i64)
            .unwrap_or(0);
        let min_bw_for_res = if target_res >= 2000 {
            12_000_000
        } else if target_res >= 1300 {
            6_000_000
        } else {
            3_000_000
        };
        let bandwidth_estimate = self
            .measured_bandwidth_bytes_per_sec
            .max(video_bytes_per_sec.saturating_mul(3) / 2)
            .max(min_bw_for_res)
            .clamp(2_000_000, 35_000_000);

        let mut sabr_contexts = Vec::new();
        let mut unsent_sabr_contexts = Vec::new();
        for (&t, v) in &self.sabr_contexts {
            if self.active_sabr_context_types.contains(&t) {
                sabr_contexts.push(SabrContext {
                    r#type: Some(t),
                    value: Some(v.clone()),
                });
            } else {
                unsent_sabr_contexts.push(t);
            }
        }

        VideoPlaybackAbrRequest {
            client_abr_state: Some(ClientAbrState {
                time_since_last_manual_format_selection_ms: Some(0),
                last_manual_selected_resolution: Some(target_res),
                client_viewport_width: Some(viewport_w),
                client_viewport_height: Some(viewport_h),
                sticky_resolution: Some(target_res),
                bandwidth_estimate: Some(bandwidth_estimate),
                player_time_ms: Some(player_time_ms.max(0)),
                playback_rate: Some(1.0),
                enabled_track_types_bitfield: Some(enabled_track_types_bitfield),
            }),
            initialization_format_ids,
            buffered_ranges,
            video_playback_ustreamer_config: self.ustreamer_config.clone(),
            selected_audio_format_ids,
            selected_video_format_ids,
            streamer_context: Some(StreamerContext {
                client_info: Some(ClientInfo {
                    client_name: Some(1),
                    client_version: Some(self.client_version.clone()),
                }),
                po_token: self.po_token.clone(),
                playback_cookie: self.playback_cookie.clone(),
                sabr_contexts,
                unsent_sabr_contexts,
            }),
        }
    }
}

/// Thread-safe per-session SABR state shared across concurrent Range requests for one video.
///
/// Track cache reads use a fast `RwLock` so cached audio/video ranges return immediately even
/// while a large 4K segment download is in flight under the network fetch `Mutex`.
pub struct SabrSessionState {
    tracks: RwLock<HashMap<FormatTrackKey, TrackBuffer>>,
    net: Mutex<SabrNetworkState>,
    on_backoff: Option<SabrBackoffCallback>,
}

impl std::fmt::Debug for SabrSessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SabrSessionState")
            .field("tracks", &self.tracks)
            .field("net", &self.net)
            .field("has_backoff_cb", &self.on_backoff.is_some())
            .finish()
    }
}

impl SabrSessionState {
    pub fn new(config: SabrSessionConfig) -> Self {
        Self::with_backoff_callback(config, None)
    }

    pub fn with_backoff_callback(
        config: SabrSessionConfig,
        on_backoff: Option<SabrBackoffCallback>,
    ) -> Self {
        let default_video = config
            .formats
            .iter()
            .filter(|f| f.has_video && !f.has_audio)
            .max_by_key(|f| (f.height.unwrap_or(0), f.bitrate.unwrap_or(0)))
            .map(StreamFormat::track_cache_key);
        let default_audio = config
            .formats
            .iter()
            .filter(|f| f.has_audio && !f.has_video)
            .min_by_key(|f| (f.audio_track_priority(), std::cmp::Reverse(f.bitrate.unwrap_or(0))))
            .map(StreamFormat::track_cache_key);

        Self {
            tracks: RwLock::new(HashMap::new()),
            net: Mutex::new(SabrNetworkState {
                current_url: config.server_abr_streaming_url,
                ustreamer_config: config.ustreamer_config,
                po_token: config.po_token,
                client_version: if config.client_version.is_empty() {
                    "2.20261216.00.00".to_string()
                } else {
                    config.client_version
                },
                duration_seconds: config.duration_seconds.max(1),
                formats: config.formats,
                playback_cookie: None,
                sabr_contexts: HashMap::new(),
                active_sabr_context_types: HashSet::new(),
                active_video_key: default_video,
                active_audio_key: default_audio,
                request_number: 0,
                measured_bandwidth_bytes_per_sec: 0,
                backoff_until: None,
            }),
            on_backoff,
        }
    }

    async fn read_cached_range(
        &self,
        track_key: &FormatTrackKey,
        req_start: u64,
        clamped_end: u64,
    ) -> Option<Bytes> {
        let guard = self.tracks.read().await;
        guard.get(track_key)?.read_range(req_start, clamped_end)
    }

    async fn ingest_segments(
        &self,
        segments: Vec<SabrMediaSegment>,
        fmt_itag: u32,
        target_key: &FormatTrackKey,
        target_ms: i64,
        min_seg_start: &mut Option<(u64, i64, i64, u64)>,
        max_seg_end: &mut Option<(u64, i64, i64, u64)>,
    ) -> usize {
        if segments.is_empty() {
            return 0;
        }
        let count = segments.len();
        let mut guard = self.tracks.write().await;
        for seg in segments {
            let itag = seg
                .header
                .itag
                .or_else(|| seg.header.format_id.as_ref().and_then(|f| f.itag))
                .unwrap_or(fmt_itag as i32) as u32;
            let seg_xtags = seg
                .header
                .xtags
                .as_deref()
                .or_else(|| seg.header.format_id.as_ref().and_then(|f| f.xtags.as_deref()))
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    if itag == fmt_itag {
                        target_key.1.clone()
                    } else {
                        None
                    }
                });
            let seg_key = (itag, seg_xtags);
            if seg_key == *target_key && seg.header.is_init_seg != Some(true) {
                if let Some(s_range) = seg.header.start_range.filter(|&r| r >= 0) {
                    let s_byte = s_range as u64;
                    let len = seg.data.len() as u64;
                    let e_byte = s_byte.saturating_add(len);
                    let s_ms = seg.header.effective_start_ms().unwrap_or(target_ms);
                    let d_ms = seg
                        .header
                        .effective_duration_ms()
                        .unwrap_or(5_000)
                        .max(1);
                    if min_seg_start.is_none_or(|(b, _, _, _)| s_byte < b) {
                        *min_seg_start = Some((s_byte, s_ms, d_ms, len));
                    }
                    if max_seg_end.is_none_or(|(b, _, _, _)| e_byte > b) {
                        *max_seg_end = Some((e_byte, s_ms + d_ms, d_ms, len));
                    }
                }
            }
            guard.entry(seg_key).or_default().insert_segment(seg);
        }
        count
    }

    async fn collect_buffered_ranges(
        &self,
        net: &SabrNetworkState,
        target_fmt: &StreamFormat,
        missing_start: u64,
        include_target_range: bool,
    ) -> Vec<BufferedRange> {
        let mut ranges = Vec::with_capacity(2);

        // On the initial attempt for a sequential fetch, inform YouTube of the contiguous cached
        // span ending right at `missing_start` so it streams the next segment immediately.
        // On seeks or retry refinements (`include_target_range == false`), omit the target range
        // so YouTube cleanly honors `player_time_ms`.
        if include_target_range {
            let target_key = target_fmt.track_cache_key();
            let guard = self.tracks.read().await;
            if let Some(track) = guard.get(&target_key) {
                if let Some(br) = track.buffered_range_before(
                    SabrNetworkState::format_id_for(target_fmt),
                    missing_start,
                ) {
                    ranges.push(br);
                }
            }
        }

        // Always mark the companion track as fully buffered so YouTube never wastes bandwidth
        // sending multi-megabyte 4K video clusters during an audio fetch (or vice versa).
        if let Some(comp) = net.companion_format(target_fmt) {
            ranges.push(TrackBuffer::full_discard_buffered_range(
                SabrNetworkState::format_id_for(comp),
            ));
        }

        ranges
    }

    async fn wait_for_backoff_if_needed(
        &self,
        net: &mut SabrNetworkState,
        total_backoff_ms: &mut u64,
    ) {
        let Some(deadline) = net.backoff_until else {
            return;
        };
        let now = Instant::now();
        if deadline <= now {
            net.backoff_until = None;
            return;
        }
        let remaining_budget = MAX_TOTAL_BACKOFF_MS.saturating_sub(*total_backoff_ms);
        if remaining_budget == 0 {
            return;
        }
        let wait_ms = (deadline.saturating_duration_since(now).as_millis() as u64)
            .min(remaining_budget);
        if wait_ms == 0 {
            net.backoff_until = None;
            return;
        }

        if let Some(cb) = &self.on_backoff {
            cb(wait_ms);
        }
        *total_backoff_ms = total_backoff_ms.saturating_add(wait_ms);
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        if Instant::now() >= deadline {
            net.backoff_until = None;
        }
        if let Some(cb) = &self.on_backoff {
            cb(0);
        }
    }

    /// Fetches a requested HTTP byte range from the SABR endpoint (with lock-free cache hits,
    /// incremental UMP streaming, `SabrContextUpdate`/`SabrContextSendingPolicy`, cross-request
    /// `NextRequestPolicy` backoff/`playback_cookie`, `SabrRedirect`, valid `BufferedRange` +
    /// `TimeRange`, transient HTTP retries, and byte-to-time seeking refinement).
    pub async fn fetch_byte_range(
        &self,
        http: &reqwest::Client,
        fmt: &StreamFormat,
        range: Option<(u64, Option<u64>)>,
        user_agent: &str,
        cookie_header: Option<&str>,
    ) -> Result<SabrByteSlice> {
        let target_key = fmt.track_cache_key();
        let total_len = fmt.content_length;
        let req_start = range.map(|(s, _)| s).unwrap_or(0);
        // For open-ended requests (`Range: bytes=start-` or no Range header), return a bounded
        // 512 KiB partial window instead of attempting to fetch the entire file in one call.
        let req_end = range
            .and_then(|(_, e)| e)
            .unwrap_or_else(|| req_start.saturating_add(OPEN_ENDED_RANGE_WINDOW_BYTES - 1));
        let clamped_end = total_len
            .map(|len| req_end.min(len.saturating_sub(1)))
            .unwrap_or(req_end);
        let is_partial = range.is_some()
            || total_len.is_some_and(|len| clamped_end.saturating_add(1) < len);

        // Fast path: serve directly from track cache without waiting on any in-flight network POST.
        if let Some(hit) = self
            .read_cached_range(&target_key, req_start, clamped_end)
            .await
        {
            return Ok(SabrByteSlice {
                bytes: hit,
                start: req_start,
                total_length: total_len,
                is_partial,
            });
        }

        let mut net = self.net.lock().await;
        if fmt.has_video && !fmt.has_audio {
            net.active_video_key = Some(target_key.clone());
        } else if fmt.has_audio && !fmt.has_video {
            net.active_audio_key = Some(target_key.clone());
        }

        // Re-check cache after acquiring the network lock: an immediately preceding SABR response
        // often already populated the requested segment.
        if let Some(hit) = self
            .read_cached_range(&target_key, req_start, clamped_end)
            .await
        {
            return Ok(SabrByteSlice {
                bytes: hit,
                start: req_start,
                total_length: total_len,
                is_partial,
            });
        }

        let index_end = fmt
            .index_range
            .map(|(_, e)| e)
            .or_else(|| fmt.init_range.map(|(_, e)| e))
            .unwrap_or(2048);

        let initial_missing = {
            let guard = self.tracks.read().await;
            guard
                .get(&target_key)
                .and_then(|t| t.first_missing_offset(req_start, clamped_end))
                .unwrap_or(req_start)
        };
        let need_init = initial_missing <= index_end;

        let mut target_ms = {
            let guard = self.tracks.read().await;
            guard
                .get(&target_key)
                .map(|t| t.estimate_time_ms(initial_missing, fmt, net.duration_seconds))
                .unwrap_or_else(|| {
                    if need_init {
                        0
                    } else if let Some(cl) = total_len.filter(|&l| l > 0) {
                        ((initial_missing as f64 / cl as f64)
                            * (net.duration_seconds as f64 * 1000.0))
                            .round() as i64
                    } else {
                        0
                    }
                })
        };

        let max_ms = (net.duration_seconds.max(1) * 1000).saturating_sub(500);
        let mut total_backoff_ms = 0u64;
        let mut transient_http_retries = 0u32;

        for attempt in 0..MAX_SABR_ATTEMPTS {
            self.wait_for_backoff_if_needed(&mut net, &mut total_backoff_ms)
                .await;

            let missing_start = {
                let guard = self.tracks.read().await;
                guard
                    .get(&target_key)
                    .and_then(|t| t.first_missing_offset(req_start, clamped_end))
                    .unwrap_or(req_start)
            };

            let buffered_ranges = self
                .collect_buffered_ranges(&net, fmt, missing_start, attempt == 0)
                .await;
            let abr_req = net.build_request(
                fmt,
                target_ms.clamp(0, max_ms),
                missing_start <= index_end,
                buffered_ranges,
            );
            let encoded = abr_req.encode_to_vec();
            net.request_number = net.request_number.saturating_add(1);

            let url = if net.current_url.contains('?') {
                format!("{}&rn={}", net.current_url, net.request_number)
            } else {
                format!("{}?rn={}", net.current_url, net.request_number)
            };

            let mut req_builder = http
                .post(&url)
                .header(reqwest::header::USER_AGENT, user_agent)
                .header(reqwest::header::CONTENT_TYPE, "application/x-protobuf")
                .header(reqwest::header::ACCEPT, "application/vnd.yt-ump")
                .header(reqwest::header::ACCEPT_ENCODING, "identity")
                .header(reqwest::header::ORIGIN, "https://www.youtube.com")
                .header(reqwest::header::REFERER, "https://www.youtube.com/")
                .body(encoded);

            if let Some(cookie) = cookie_header {
                req_builder = req_builder.header(reqwest::header::COOKIE, cookie);
            }

            let started = Instant::now();
            let mut resp = match req_builder.send().await {
                Ok(r) => r,
                Err(err) => {
                    if transient_http_retries < MAX_TRANSIENT_HTTP_RETRIES {
                        transient_http_retries += 1;
                        tokio::time::sleep(Duration::from_millis(350)).await;
                        continue;
                    }
                    return Err(err.into());
                }
            };
            if !resp.status().is_success() {
                if resp.status().is_server_error()
                    && transient_http_retries < MAX_TRANSIENT_HTTP_RETRIES
                {
                    transient_http_retries += 1;
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    continue;
                }
                return Err(SabrError::InvalidUmp(format!(
                    "SABR upstream returned HTTP {}",
                    resp.status()
                )));
            }

            // Stream the UMP response incrementally so completed segments are cached as soon as
            // each `MediaEnd` arrives, and return promptly once `[req_start..=clamped_end]` is
            // satisfied so slower connections never time out waiting for speculative future clusters.
            let mut parser = IncrementalUmpParser::new();
            let mut acc = SabrUmpAccumulator::default();
            let mut received_bytes = 0usize;
            let mut stream_err: Option<reqwest::Error> = None;
            let mut ended_early = false;
            let mut satisfied_at: Option<Instant> = None;
            let mut got_any_segments = false;
            // Track returned segments for the target itag to refine seek timestamp if needed.
            let mut min_seg_start: Option<(u64, i64, i64, u64)> = None;
            let mut max_seg_end: Option<(u64, i64, i64, u64)> = None;

            loop {
                let next_chunk = if let Some(sat) = satisfied_at {
                    let grace_rem = EARLY_RETURN_DRAIN_GRACE.saturating_sub(sat.elapsed());
                    let total_rem = EARLY_RETURN_MAX_TOTAL_WAIT.saturating_sub(started.elapsed());
                    let wait_budget = grace_rem.min(total_rem);
                    if wait_budget.is_zero() {
                        ended_early = true;
                        break;
                    }
                    match tokio::time::timeout(wait_budget, resp.chunk()).await {
                        Ok(res) => res,
                        Err(_) => {
                            ended_early = true;
                            break;
                        }
                    }
                } else {
                    resp.chunk().await
                };

                match next_chunk {
                    Ok(Some(chunk)) => {
                        received_bytes = received_bytes.saturating_add(chunk.len());
                        match parser.push(&chunk) {
                            Ok(parts) => {
                                for part in parts {
                                    acc.feed_part(part);
                                }
                            }
                            Err(err) => {
                                if !got_any_segments && acc.batch.segments.is_empty() {
                                    return Err(err);
                                }
                                break;
                            }
                        }
                        if !acc.batch.segments.is_empty() {
                            let ready = std::mem::take(&mut acc.batch.segments);
                            let ingested = self
                                .ingest_segments(
                                    ready,
                                    fmt.itag,
                                    &target_key,
                                    target_ms,
                                    &mut min_seg_start,
                                    &mut max_seg_end,
                                )
                                .await;
                            if ingested > 0 {
                                got_any_segments = true;
                                if satisfied_at.is_none()
                                    && self
                                        .read_cached_range(&target_key, req_start, clamped_end)
                                        .await
                                        .is_some()
                                {
                                    satisfied_at = Some(Instant::now());
                                    if started.elapsed() >= EARLY_RETURN_MAX_TOTAL_WAIT {
                                        ended_early = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        stream_err = Some(err);
                        break;
                    }
                }
            }

            net.record_throughput(received_bytes, started.elapsed());
            let batch =
                acc.finish(!ended_early && stream_err.is_none() && !parser.has_trailing_bytes());
            if !batch.segments.is_empty() {
                let ingested = self
                    .ingest_segments(
                        batch.segments,
                        fmt.itag,
                        &target_key,
                        target_ms,
                        &mut min_seg_start,
                        &mut max_seg_end,
                    )
                    .await;
                if ingested > 0 {
                    got_any_segments = true;
                }
            }

            if let Some(err) = stream_err {
                if !got_any_segments {
                    if transient_http_retries < MAX_TRANSIENT_HTTP_RETRIES {
                        transient_http_retries += 1;
                        tokio::time::sleep(Duration::from_millis(350)).await;
                        continue;
                    }
                    return Err(err.into());
                }
            }

            net.apply_context_updates(batch.sabr_context_updates);
            net.apply_sending_policies(batch.sabr_context_sending_policies);

            let mut backoff_ms = 0i32;
            if let Some(policy) = batch.next_request_policy {
                if policy.playback_cookie.is_some() {
                    net.playback_cookie = policy.playback_cookie;
                }
                if let Some(b) = policy.backoff_time_ms {
                    backoff_ms = b;
                    net.record_backoff_ms(b);
                }
            }

            if let Some(redirect) = batch.redirect_url {
                if !redirect.is_empty() {
                    net.current_url = redirect;
                    if !got_any_segments {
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

            if let Some(sps) = &batch.protection_status {
                if sps.status == Some(3) && !got_any_segments {
                    return Err(SabrError::InvalidUmp(
                        "SABR StreamProtectionStatus=3 (PO token rejected)".into(),
                    ));
                }
            }

            let hit = {
                let mut guard = self.tracks.write().await;
                // Read requested slice FIRST, then evict excess chunks outside `[req_start..=clamped_end]`.
                let read_hit = guard
                    .get(&target_key)
                    .and_then(|track| track.read_range(req_start, clamped_end));
                if let Some(track) = guard.get_mut(&target_key) {
                    track.evict_to_cap(MAX_TRACK_CACHE_BYTES, req_start, clamped_end);
                }
                read_hit
            };

            if let Some(hit) = hit {
                return Ok(SabrByteSlice {
                    bytes: hit,
                    start: req_start,
                    total_length: total_len,
                    is_partial,
                });
            }

            if !got_any_segments && backoff_ms > 0 {
                // `wait_for_backoff_if_needed` at the top of the next iteration honors the deadline.
                continue;
            }

            // Refine `target_ms` using the exact byte/time mapping of segments just returned.
            if let Some((min_b, min_ms, dur_ms, len)) = min_seg_start {
                if missing_start < min_b {
                    let bpm = (len.max(1) as f64) / (dur_ms as f64);
                    let step = (((min_b - missing_start) as f64) / bpm).round() as i64;
                    target_ms = (min_ms - step.max(dur_ms)).clamp(0, max_ms);
                    continue;
                }
            }
            if let Some((max_b, next_ms, dur_ms, len)) = max_seg_end {
                if missing_start >= max_b {
                    let bpm = (len.max(1) as f64) / (dur_ms as f64);
                    let step = (((missing_start - max_b) as f64) / bpm).round() as i64;
                    target_ms = (next_ms + step).clamp(0, max_ms);
                    continue;
                } else if clamped_end >= max_b {
                    target_ms = next_ms.clamp(0, max_ms);
                    continue;
                }
            }
        }

        Err(SabrError::InvalidUmp(format!(
            "SABR stream did not yield requested range {req_start}-{clamped_end} for itag {}",
            fmt.itag
        )))
    }
}

/// Incrementally assembles media segments and SABR control directives from decoded [`UmpPart`]s.
#[derive(Debug, Default)]
struct SabrUmpAccumulator {
    batch: SabrUmpBatch,
    headers_by_id: HashMap<u32, MediaHeader>,
    buffers_by_id: HashMap<u32, BytesMut>,
}

impl SabrUmpAccumulator {
    fn feed_part(&mut self, part: UmpPart) {
        match UmpPartId::from_u32(part.part_type) {
            Some(UmpPartId::MediaHeader) => {
                if let Ok(mh) = MediaHeader::decode(part.data.as_ref()) {
                    let hid = mh.header_id.unwrap_or(0);
                    self.headers_by_id.insert(hid, mh);
                    self.buffers_by_id.entry(hid).or_default();
                }
            }
            Some(UmpPartId::Media) => {
                if let Some((hid, consumed)) = read_varint(&part.data) {
                    if consumed <= part.data.len() {
                        self.buffers_by_id
                            .entry(hid)
                            .or_default()
                            .extend_from_slice(&part.data[consumed..]);
                    }
                }
            }
            Some(UmpPartId::MediaEnd) => {
                if let Some((hid, _)) = read_varint(&part.data) {
                    if let (Some(header), Some(buf)) = (
                        self.headers_by_id.remove(&hid),
                        self.buffers_by_id.remove(&hid),
                    ) {
                        self.batch.segments.push(SabrMediaSegment {
                            header,
                            data: buf.freeze(),
                        });
                    }
                }
            }
            Some(UmpPartId::NextRequestPolicy) => {
                if let Ok(policy) = NextRequestPolicy::decode(part.data.as_ref()) {
                    self.batch.next_request_policy = Some(policy);
                }
            }
            Some(UmpPartId::SabrRedirect) => {
                if let Ok(redir) = SabrRedirect::decode(part.data.as_ref()) {
                    self.batch.redirect_url = redir.url;
                }
            }
            Some(UmpPartId::SabrError) => {
                if let Ok(err) = ProtoSabrError::decode(part.data.as_ref()) {
                    self.batch.sabr_error = Some(err);
                }
            }
            Some(UmpPartId::SabrContextUpdate) => {
                if let Ok(upd) = SabrContextUpdate::decode(part.data.as_ref()) {
                    self.batch.sabr_context_updates.push(upd);
                }
            }
            Some(UmpPartId::SabrContextSendingPolicy) => {
                if let Ok(pol) = SabrContextSendingPolicy::decode(part.data.as_ref()) {
                    self.batch.sabr_context_sending_policies.push(pol);
                }
            }
            Some(UmpPartId::StreamProtectionStatus) => {
                if let Ok(status) = StreamProtectionStatus::decode(part.data.as_ref()) {
                    self.batch.protection_status = Some(status);
                }
            }
            _ => {}
        }
    }

    /// Finalizes the batch. Only flushes unterminated media buffers when the HTTP response ended
    /// cleanly (`flush_eof == true`), preventing truncated mid-stream segments from being emitted.
    fn finish(mut self, flush_eof: bool) -> SabrUmpBatch {
        if flush_eof {
            for (hid, buf) in self.buffers_by_id {
                if !buf.is_empty() {
                    if let Some(header) = self.headers_by_id.remove(&hid) {
                        self.batch.segments.push(SabrMediaSegment {
                            header,
                            data: buf.freeze(),
                        });
                    }
                }
            }
        }
        self.batch
    }
}

/// Decodes a complete raw UMP binary response into assembled media segments and SABR directives.
pub fn parse_sabr_ump_response(raw: Bytes) -> Result<SabrUmpBatch> {
    let parts = parse_parts(raw)?;
    let mut acc = SabrUmpAccumulator::default();
    for part in parts {
        acc.feed_part(part);
    }
    Ok(acc.finish(true))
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
            time_range: None,
        };
        let mut media_payload = BytesMut::new();
        write_varint(7, &mut media_payload);
        media_payload.extend_from_slice(b"hello world");

        let mut end_payload = BytesMut::new();
        write_varint(7, &mut end_payload);

        let policy = NextRequestPolicy {
            target_audio_readahead_ms: Some(10_000),
            target_video_readahead_ms: Some(10_000),
            backoff_time_ms: Some(4000),
            playback_cookie: Some(b"cookie-123".to_vec()),
            video_id: Some("vid12345678".into()),
        };

        let ctx_upd = SabrContextUpdate {
            r#type: Some(5),
            scope: Some(1),
            value: Some(b"ctx-bytes".to_vec()),
            send_by_default: Some(true),
            write_policy: Some(1),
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
            UmpPart {
                part_type: UmpPartId::SabrContextUpdate as u32,
                data: Bytes::from(ctx_upd.encode_to_vec()),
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
        assert_eq!(batch.sabr_context_updates.len(), 1);
        assert_eq!(batch.sabr_context_updates[0].r#type, Some(5));

        let mut tb = TrackBuffer::default();
        tb.insert_segment(batch.segments[0].clone());
        assert_eq!(tb.read_range(0, 4).as_deref(), Some(b"hello".as_slice()));
        assert_eq!(tb.read_range(6, 10).as_deref(), Some(b"world".as_slice()));
        assert_eq!(tb.read_range(6, 15), None);
    }

    #[test]
    fn decodes_base64_and_parses_http_range() {
        assert_eq!(
            decode_base64_flex("aGVsbG8=").as_deref(),
            Some(b"hello".as_slice())
        );
        assert_eq!(
            decode_base64_flex("aGVsbG8").as_deref(),
            Some(b"hello".as_slice())
        );
        assert_eq!(parse_http_range("bytes=0-740"), Some((0, Some(740))));
        assert_eq!(parse_http_range("bytes=1024-"), Some((1024, None)));
    }

    fn sample_video_format(itag: u32, width: u32, height: u32, bitrate: u64) -> StreamFormat {
        StreamFormat {
            itag,
            url: String::new(),
            mime_type: "video/webm; codecs=\"vp9\"".into(),
            quality_label: Some(format!("{height}p")),
            width: Some(width),
            height: Some(height),
            fps: Some(60),
            bitrate: Some(bitrate),
            has_video: true,
            has_audio: false,
            init_range: Some((0, 100)),
            index_range: Some((101, 200)),
            last_modified: Some(1_700_000_000),
            xtags: None,
            content_length: Some(50_000_000),
            ..Default::default()
        }
    }

    #[test]
    fn builds_4k_scaled_viewport_and_bytes_per_sec_bandwidth_hints() {
        let fmt_4k = sample_video_format(315, 3840, 2160, 92_756_719);
        let state = SabrSessionState::new(SabrSessionConfig {
            server_abr_streaming_url: "https://example.invalid/sabr".into(),
            ustreamer_config: None,
            po_token: None,
            client_version: "2.20261216.00.00".into(),
            duration_seconds: 220,
            formats: vec![fmt_4k.clone()],
        });

        let net = state.net.try_lock().expect("net lock");
        let req = net.build_request(&fmt_4k, 10_000, false, Vec::new());
        let abr = req.client_abr_state.expect("abr state");
        assert_eq!(abr.client_viewport_width, Some(3840));
        assert_eq!(abr.client_viewport_height, Some(2160));
        assert_eq!(abr.last_manual_selected_resolution, Some(2160));
        assert_eq!(abr.enabled_track_types_bitfield, Some(ENABLED_TRACK_VIDEO_ONLY));
        // 92.75 Mbps ~= 11.6 MB/s -> 1.5x ~= 17.4 MB/s (well within 12..35 MB/s).
        let bw = abr.bandwidth_estimate.unwrap_or(0);
        assert!((12_000_000..=35_000_000).contains(&bw));
    }

    #[test]
    fn track_buffer_reports_time_range_and_protects_active_range_from_eviction() {
        let mut tb = TrackBuffer::default();
        let make_seg = |offset: i64, seq: i64, start_ms: i64, len: usize, is_init: bool| {
            SabrMediaSegment {
                header: MediaHeader {
                    header_id: Some(1),
                    video_id: None,
                    itag: Some(315),
                    lmt: None,
                    xtags: None,
                    start_range: Some(offset),
                    is_init_seg: Some(is_init),
                    sequence_number: Some(seq),
                    start_ms: None,
                    duration_ms: None,
                    format_id: None,
                    content_length: Some(len as i64),
                    time_range: Some(TimeRange {
                        start_ticks: Some(start_ms),
                        duration_ticks: Some(5_000),
                        timescale: Some(1000),
                    }),
                },
                data: Bytes::from(vec![0xAB; len]),
            }
        };

        tb.insert_segment(make_seg(0, 0, 0, 100, true));
        tb.insert_segment(make_seg(100, 1, 0, 200, false));
        tb.insert_segment(make_seg(300, 2, 5_000, 200, false));
        tb.insert_segment(make_seg(500, 3, 10_000, 200, false));

        // Even though total_bytes (700) > cap (500), reading active range [100..=299] succeeds
        // and eviction protects [100..=299] + init [0..=99] while evicting farthest chunk (500).
        assert!(tb.read_range(100, 299).is_some());
        tb.evict_to_cap(500, 100, 299);
        assert!(tb.read_range(0, 99).is_some());
        assert!(tb.read_range(100, 299).is_some());
        assert!(tb.read_range(500, 699).is_none());

        let fid = FormatId {
            itag: Some(315),
            last_modified: None,
            xtags: None,
        };
        let br = tb
            .buffered_range_before(fid.clone(), 500)
            .expect("contiguous buffered range");
        assert_eq!(br.start_time_ms, Some(0));
        assert_eq!(br.duration_ms, Some(10_000));
        assert_eq!(br.start_segment_index, Some(1));
        assert_eq!(br.end_segment_index, Some(2));
        let tr = br.time_range.expect("buffered range must include time_range");
        assert_eq!(tr.start_ticks, Some(0));
        assert_eq!(tr.duration_ticks, Some(10_000));
        assert_eq!(tr.timescale, Some(1000));

        // Non-contiguous seek far ahead returns None so server honors player_time_ms.
        assert!(tb.buffered_range_before(fid, 10_000).is_none());
    }

    #[test]
    fn honors_sabr_context_sending_policy_and_unsent_contexts() {
        let fmt = sample_video_format(315, 3840, 2160, 25_000_000);
        let state = SabrSessionState::new(SabrSessionConfig {
            server_abr_streaming_url: "https://example.invalid/sabr".into(),
            ustreamer_config: None,
            po_token: None,
            client_version: "2.20261216.00.00".into(),
            duration_seconds: 220,
            formats: vec![fmt.clone()],
        });

        let mut net = state.net.try_lock().expect("net lock");
        net.apply_context_updates(vec![
            SabrContextUpdate {
                r#type: Some(1),
                scope: Some(1),
                value: Some(b"active-ctx".to_vec()),
                send_by_default: Some(true),
                write_policy: Some(1),
            },
            SabrContextUpdate {
                r#type: Some(2),
                scope: Some(1),
                value: Some(b"inactive-ctx".to_vec()),
                send_by_default: Some(false),
                write_policy: Some(1),
            },
        ]);

        let req1 = net.build_request(&fmt, 0, true, Vec::new());
        let sc1 = req1.streamer_context.expect("sc1");
        assert_eq!(sc1.sabr_contexts.len(), 1);
        assert_eq!(sc1.sabr_contexts[0].r#type, Some(1));
        assert_eq!(sc1.unsent_sabr_contexts, vec![2]);

        net.apply_sending_policies(vec![SabrContextSendingPolicy {
            start_policy: vec![2],
            stop_policy: vec![1],
            discard_policy: vec![],
        }]);
        let req2 = net.build_request(&fmt, 0, true, Vec::new());
        let sc2 = req2.streamer_context.expect("sc2");
        assert_eq!(sc2.sabr_contexts.len(), 1);
        assert_eq!(sc2.sabr_contexts[0].r#type, Some(2));
        assert_eq!(sc2.unsent_sabr_contexts, vec![1]);
    }

    #[tokio::test]
    async fn cached_range_returns_without_waiting_on_network_lock() {
        let fmt = sample_video_format(315, 3840, 2160, 25_000_000);
        let state = SabrSessionState::new(SabrSessionConfig {
            server_abr_streaming_url: "https://example.invalid/sabr".into(),
            ustreamer_config: None,
            po_token: None,
            client_version: "2.20261216.00.00".into(),
            duration_seconds: 300,
            formats: vec![fmt.clone()],
        });

        state
            .tracks
            .write()
            .await
            .entry(fmt.track_cache_key())
            .or_default()
            .insert_segment(SabrMediaSegment {
                header: MediaHeader {
                    header_id: Some(1),
                    video_id: None,
                    itag: Some(315),
                    lmt: None,
                    xtags: None,
                    start_range: Some(0),
                    is_init_seg: Some(true),
                    sequence_number: Some(0),
                    start_ms: Some(0),
                    duration_ms: Some(0),
                    format_id: None,
                    content_length: Some(5),
                    time_range: None,
                },
                data: Bytes::from_static(b"hello"),
            });

        // Hold the network lock to simulate an in-flight 4K download.
        let _in_flight_guard = state.net.lock().await;
        let http = reqwest::Client::new();
        let slice = state
            .fetch_byte_range(&http, &fmt, Some((0, Some(4))), "OpenTube", None)
            .await
            .expect("cache hit must not block on network lock");
        assert_eq!(slice.bytes.as_ref(), b"hello");
    }

    #[tokio::test]
    async fn returns_promptly_once_requested_range_is_satisfied_on_slow_stream() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let init_hdr = MediaHeader {
            header_id: Some(1),
            video_id: Some("vid12345678".into()),
            itag: Some(401),
            lmt: None,
            xtags: None,
            start_range: Some(0),
            is_init_seg: Some(true),
            sequence_number: Some(0),
            start_ms: Some(0),
            duration_ms: Some(0),
            format_id: None,
            content_length: Some(10),
            time_range: None,
        };
        let mut init_media = BytesMut::new();
        write_varint(1, &mut init_media);
        init_media.extend_from_slice(b"0123456789");
        let mut init_end = BytesMut::new();
        write_varint(1, &mut init_end);

        let first_chunk = encode_parts(&[
            UmpPart {
                part_type: UmpPartId::MediaHeader as u32,
                data: Bytes::from(init_hdr.encode_to_vec()),
            },
            UmpPart {
                part_type: UmpPartId::Media as u32,
                data: init_media.freeze(),
            },
            UmpPart {
                part_type: UmpPartId::MediaEnd as u32,
                data: init_end.freeze(),
            },
        ]);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = [0u8; 4096];
                let _ = sock.read(&mut req_buf).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.yt-ump\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
                    first_chunk.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&first_chunk).await;
                let _ = sock.write_all(b"\r\n").await;
                let _ = sock.flush().await;
                // Simulate a slow/stalled follow-on cluster that would otherwise time out Shaka.
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });

        let fmt = sample_video_format(401, 3840, 2158, 12_000_000);
        let state = SabrSessionState::new(SabrSessionConfig {
            server_abr_streaming_url: format!("http://{addr}/sabr"),
            ustreamer_config: None,
            po_token: None,
            client_version: "2.20261216.00.00".into(),
            duration_seconds: 93,
            formats: vec![fmt.clone()],
        });

        let http = reqwest::Client::new();
        let t0 = Instant::now();
        let slice = state
            .fetch_byte_range(&http, &fmt, Some((0, Some(9))), "OpenTube", None)
            .await
            .expect("should return early once init range is satisfied");
        let elapsed = t0.elapsed();
        assert_eq!(slice.bytes.as_ref(), b"0123456789");
        assert!(
            elapsed < Duration::from_secs(4),
            "expected early return within grace window, took {elapsed:?}"
        );
        server.abort();
    }
}
