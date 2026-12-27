//! Full SABR (Server-Adaptive Bitrate) UMP streaming client and byte-range assembler.
//!
//! Serves Shaka Player's standard DASH `<SegmentBase>` HTTP Range requests directly out of
//! YouTube's SABR UMP protocol with:
//! - Exact MP4 `sidx` / WebM `Cues` byte-to-timestamp index lookup for single-RTT seeks.
//! - Non-blocking background UMP response draining so requested segments return to Shaka
//!   immediately (0 ms extra grace stall) while follow-on segments and `NextRequestPolicy`
//!   (`playback_cookie`, `SabrContextUpdate`) continue filling the track cache asynchronously.
//! - In-flight request coalescing for sequential playback and instant cancellation of stale
//!   background downloads when the user seeks or switches quality.
//! - Dual-track video+audio co-fetching on startup and seeks when companion audio is unbuffered.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use prost::Message;
use tokio::sync::{Mutex as TokioMutex, Notify, RwLock};

use ot_domain::StreamFormat;

use crate::error::{Result, SabrError};
use crate::protos::{
    BufferedRange, ClientAbrState, ClientInfo, FormatId, MediaHeader, NextRequestPolicy,
    SabrContext, SabrContextSendingPolicy, SabrContextUpdate, SabrError as ProtoSabrError,
    SabrRedirect, StreamProtectionStatus, StreamerContext, TimeRange, VideoPlaybackAbrRequest,
};
use crate::segment_index::SegmentIndex;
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
/// Idle chunk timeout inside the background UMP drain task so stalled follow-on clusters never
/// pin an active stream slot indefinitely.
const BACKGROUND_CHUNK_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum forward time window within which concurrent prefetch requests (e.g. Shaka's
/// `segmentPrefetchLimit: 2`) coalesce onto an active stream that already has live waiters
/// instead of aborting it. Requests farther ahead are treated as user seeks and preempt cleanly.
const MAX_COALESCE_AHEAD_MS: i64 = 25_000;
/// Companion audio readahead target (ms) below which video SABR requests piggyback companion
/// audio in the same round-trip so audio stays buffered with zero extra POSTs.
const COMPANION_AUDIO_BUFFER_GOAL_MS: i64 = 25_000;
/// Maximum wait on a single active stream before re-evaluating/re-requesting.
const STREAM_WAIT_TIMEOUT: Duration = Duration::from_secs(45);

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

/// Cached byte chunks and parsed segment index for one itag/xtags track.
#[derive(Debug, Default)]
struct TrackBuffer {
    chunks: BTreeMap<u64, CachedChunk>,
    total_bytes: usize,
    segment_index: Option<SegmentIndex>,
    index_parse_attempted: bool,
    last_protect: (u64, u64),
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
        if is_init {
            self.index_parse_attempted = false;
        }
    }

    /// Returns true if the track's full init + index header (`0..=index_end`) is cached.
    fn has_init_header(&self, fmt: &StreamFormat) -> bool {
        let index_end = fmt
            .index_range
            .map(|(_, e)| e)
            .or_else(|| fmt.init_range.map(|(_, e)| e))
            .unwrap_or(0);
        if index_end == 0 {
            return self.chunks.get(&0).is_some_and(|c| c.is_init);
        }
        self.first_missing_offset(0, index_end).is_none()
    }

    /// Lazily parses the exact MP4 `sidx` or WebM `Cues` byte->timestamp table from the cached
    /// init+index bytes so subsequent seeks resolve to exact milliseconds on Attempt #1.
    fn ensure_segment_index(&mut self, fmt: &StreamFormat, duration_seconds: i64) {
        if self.segment_index.is_some() || self.index_parse_attempted {
            return;
        }
        let Some((_, idx_end)) = fmt.index_range else {
            return;
        };
        let Some(header_bytes) = self.read_range(0, idx_end) else {
            return;
        };
        self.index_parse_attempted = true;
        self.segment_index = SegmentIndex::parse(
            &header_bytes,
            &fmt.mime_type,
            fmt.init_range,
            fmt.index_range,
            fmt.content_length,
            duration_seconds,
        );
    }

    /// Returns true if cached media chunks already cover `[time_ms..time_ms + min_ahead_ms]`.
    fn has_media_near_time(&self, time_ms: i64, min_ahead_ms: i64) -> bool {
        let target_end = time_ms.saturating_add(min_ahead_ms.max(1));
        let mut covered_end: Option<i64> = None;
        for chunk in self.chunks.values() {
            if chunk.is_init {
                continue;
            }
            let (Some(s_ms), Some(d_ms)) = (chunk.start_ms, chunk.duration_ms) else {
                continue;
            };
            if d_ms <= 0 {
                continue;
            }
            let e_ms = s_ms.saturating_add(d_ms);
            match covered_end {
                None => {
                    if s_ms <= time_ms.saturating_add(500) && e_ms > time_ms {
                        covered_end = Some(e_ms);
                    }
                }
                Some(cur_end) => {
                    if s_ms <= cur_end.saturating_add(500) && e_ms > cur_end {
                        covered_end = Some(e_ms);
                    }
                }
            }
            if covered_end.is_some_and(|e| e >= target_end) {
                return true;
            }
        }
        false
    }

    /// Evicts non-init chunks outside `[protect_start..=protect_end]` until `total_bytes <= max_bytes`,
    /// preferring chunks strictly behind the current playback offset before evicting ahead chunks.
    fn evict_to_cap(&mut self, max_bytes: usize, protect_start: u64, protect_end: u64) {
        self.last_protect = (protect_start, protect_end);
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

    /// Builds a contiguous `BufferedRange` ending right at `target_ms` (within 1s tolerance) for a
    /// companion audio track during a dual-track video+audio fetch.
    fn buffered_range_before_time(
        &self,
        format_id: FormatId,
        target_ms: i64,
    ) -> Option<BufferedRange> {
        if target_ms <= 0 {
            return None;
        }
        let mut cur_span: Option<(i64, i64, i64, i64)> = None;
        for chunk in self.chunks.values() {
            if chunk.is_init {
                continue;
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
            if e_ms > target_ms.saturating_add(500) {
                break;
            }
            match cur_span {
                Some((span_s, span_e, span_s_seq, span_e_seq))
                    if seq == span_e_seq + 1 || (seq == span_e_seq && e_ms >= span_e) =>
                {
                    cur_span = Some((span_s, span_e.max(e_ms), span_s_seq, seq));
                }
                _ => {
                    cur_span = Some((s_ms, e_ms, seq, seq));
                }
            }
        }
        let (start_ms, end_ms, start_seq, end_seq) = cur_span?;
        if target_ms.saturating_sub(end_ms) > 1_000 {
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

    /// Resolves `player_time_ms` for `req_start`, preferring exact MP4 `sidx` / WebM `Cues`
    /// segment index entries, then cached byte/time anchors, and finally linear scaling.
    fn estimate_time_ms(&self, req_start: u64, fmt: &StreamFormat, duration_seconds: i64) -> i64 {
        let index_end = fmt
            .index_range
            .map(|(_, e)| e)
            .or_else(|| fmt.init_range.map(|(_, e)| e))
            .unwrap_or(2048);
        if req_start <= index_end {
            return 0;
        }

        // Tier 0 (Exact): parsed `sidx` / WebM `Cues` index from the init segment.
        if let Some(ref idx) = self.segment_index {
            if let Some(seg) = idx.lookup_by_byte(req_start) {
                let max_ms = (duration_seconds.max(1) * 1000).saturating_sub(500);
                return seg.start_ms.clamp(0, max_ms);
            }
        }

        // Tier 1: cached segment byte/time anchors.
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

        // Tier 2: linear fallback over full format length.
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

/// Mutable SABR protocol state (never locked across `.await` points).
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
    /// scaling viewport/bandwidth hints (bytes/sec) for 4K+ streams, attaching valid
    /// `BufferedRange` entries with `TimeRange`, and reporting already-initialized format IDs.
    fn build_request(
        &self,
        fmt: &StreamFormat,
        player_time_ms: i64,
        include_companion_audio: bool,
        initialization_format_ids: Vec<FormatId>,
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

        let enabled_track_types_bitfield = if fmt.has_video && !fmt.has_audio {
            if include_companion_audio && audio_fmt.is_some() {
                ENABLED_TRACK_VIDEO_AND_AUDIO
            } else {
                ENABLED_TRACK_VIDEO_ONLY
            }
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

/// Live progress for one track inside an in-flight background SABR UMP stream.
#[derive(Debug, Clone, Default)]
struct TrackStreamProgress {
    /// Byte span and timestamp of the segment currently arriving (set on `MediaHeader`).
    in_flight_start_byte: Option<u64>,
    in_flight_end_byte: Option<u64>,
    in_flight_start_ms: Option<i64>,
    in_flight_duration_ms: Option<i64>,
    /// Earliest and latest completed media segments observed in this response:
    /// `(byte_offset, time_ms, duration_ms, byte_len)`.
    min_seg_start: Option<(u64, i64, i64, u64)>,
    max_seg_end: Option<(u64, i64, i64, u64)>,
    segments_ingested: usize,
}

/// Shared progress & outcome snapshot of one active background SABR UMP stream.
#[derive(Debug, Default)]
struct StreamProgress {
    tracks: HashMap<FormatTrackKey, TrackStreamProgress>,
    finished: bool,
    total_segments: usize,
    got_redirect: bool,
    got_backoff_ms: i32,
    sabr_error: Option<String>,
    protection_rejected: bool,
    stream_error: Option<String>,
}

/// RAII guard tracking live callers waiting on an [`ActiveStream`] (even across task cancellation).
struct WaiterGuard(Arc<AtomicUsize>);

impl WaiterGuard {
    fn enter(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(counter))
    }
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Handle to one currently running background UMP drain task (video/dual-track or audio-only).
#[derive(Debug)]
struct ActiveStream {
    id: u64,
    video_key: Option<FormatTrackKey>,
    audio_key: Option<FormatTrackKey>,
    includes_video: bool,
    includes_audio: bool,
    requested_time_ms: i64,
    need_video_init: bool,
    need_audio_init: bool,
    waiters: Arc<AtomicUsize>,
    progress: Arc<StdRwLock<StreamProgress>>,
    abort_handle: tokio::task::AbortHandle,
}

impl ActiveStream {
    fn covers_track(&self, key: &FormatTrackKey) -> bool {
        (self.includes_video && self.video_key.as_ref() == Some(key))
            || (self.includes_audio && self.audio_key.as_ref() == Some(key))
    }

    fn needs_init_for(&self, key: &FormatTrackKey) -> bool {
        (self.includes_video && self.video_key.as_ref() == Some(key) && self.need_video_init)
            || (self.includes_audio && self.audio_key.as_ref() == Some(key) && self.need_audio_init)
    }

    /// Returns true if an active background stream is already delivering (or sequentially draining
    /// toward) `[req_start..=clamped_end]` for `target_key` so the caller should coalesce instead
    /// of aborting it or issuing a duplicate upstream POST.
    fn can_coalesce(
        &self,
        target_key: &FormatTrackKey,
        req_start: u64,
        clamped_end: u64,
        target_ms: i64,
        want_init: bool,
    ) -> bool {
        if !self.covers_track(target_key) {
            return false;
        }
        let Ok(prog) = self.progress.read() else {
            return false;
        };
        if prog.finished {
            return false;
        }
        if want_init {
            return self.needs_init_for(target_key);
        }

        let has_live_waiters = self.waiters.load(Ordering::Acquire) > 0;

        if let Some(tp) = prog.tracks.get(target_key) {
            // Currently receiving a segment overlapping our requested range.
            if let Some(in_s) = tp.in_flight_start_byte {
                let in_e = tp.in_flight_end_byte.unwrap_or(in_s);
                if in_s <= clamped_end && in_e >= req_start {
                    return true;
                }
                // Already streaming strictly past our requested range -> will never deliver it.
                if in_s > clamped_end {
                    return false;
                }
                // Immediate next segment right after the in-flight segment.
                if tp
                    .in_flight_end_byte
                    .is_some_and(|e| req_start <= e.saturating_add(64))
                {
                    return true;
                }
                // Concurrent Shaka prefetch (`segmentPrefetchLimit: 2`): if another caller is
                // actively waiting on this in-flight segment, coalesce within the prefetch window
                // instead of aborting the live download.
                if has_live_waiters {
                    if let Some(in_ms) = tp.in_flight_start_ms {
                        return target_ms >= in_ms
                            && target_ms.saturating_sub(in_ms) <= MAX_COALESCE_AHEAD_MS;
                    }
                    let seg_len = in_e.saturating_sub(in_s);
                    if seg_len > 0 {
                        return req_start <= in_e.saturating_add(seg_len.saturating_mul(4));
                    }
                }
                return false;
            }
            if let Some((min_b, _, _, _)) = tp.min_seg_start {
                if min_b > clamped_end {
                    return false;
                }
            }
            // No segment currently in flight (between segments or stalled background drain):
            // coalesce immediately contiguous next segments, or nearby prefetch when live waiters
            // exist; non-contiguous seeks with zero live waiters preempt immediately!
            if let Some((max_b, next_ms, _, _)) = tp.max_seg_end {
                if req_start >= max_b && req_start <= max_b.saturating_add(64) {
                    return true;
                }
                return has_live_waiters
                    && req_start >= max_b
                    && target_ms.saturating_sub(next_ms) <= MAX_COALESCE_AHEAD_MS;
            }
        }

        // Stream just launched (no MediaHeader for this track yet): coalesce startup media onto
        // an in-flight init stream, or coalesce sequential/prefetch requests within the forward
        // window while allowing far seeks to preempt immediately.
        if self.needs_init_for(target_key) && target_ms <= MAX_COALESCE_AHEAD_MS {
            return true;
        }
        let max_ahead = if has_live_waiters {
            MAX_COALESCE_AHEAD_MS
        } else {
            6_000
        };
        // YouTube audio segments span ~10s while video segments span ~5-6s, so a seek to e.g.
        // 17.3s requests video at 17_300ms alongside the enclosing audio segment starting at
        // 10_001ms — allow one full audio-segment back-slack when audio coalesces onto a
        // dual-track video+audio stream.
        let is_audio_on_dual_stream =
            self.includes_video && self.includes_audio && self.audio_key.as_ref() == Some(target_key);
        let back_slack = if is_audio_on_dual_stream {
            10_500
        } else {
            2_000
        };
        target_ms >= self.requested_time_ms.saturating_sub(back_slack)
            && target_ms <= self.requested_time_ms.saturating_add(max_ahead)
    }
}

struct SabrInner {
    tracks: RwLock<HashMap<FormatTrackKey, TrackBuffer>>,
    /// Lightweight SABR protocol metadata (NEVER held across `.await`).
    net: StdMutex<SabrNetworkState>,
    /// Independent background UMP drain slots for video (or dual-track V+A) and audio-only
    /// streams so audio requests NEVER abort an in-flight video download and vice versa.
    /// (NEVER held across `.await`).
    active_video_stream: StdMutex<Option<ActiveStream>>,
    active_audio_stream: StdMutex<Option<ActiveStream>>,
    /// Serializes launching a new upstream SABR POST (not held while draining response bodies).
    fetch_gate: TokioMutex<()>,
    next_stream_id: AtomicU64,
    notify: Notify,
    on_backoff: Option<SabrBackoffCallback>,
}

impl std::fmt::Debug for SabrInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SabrInner")
            .field("tracks", &self.tracks)
            .field("net", &self.net)
            .field("has_backoff_cb", &self.on_backoff.is_some())
            .finish()
    }
}

/// Thread-safe per-session SABR state shared across concurrent Range requests for one video.
///
/// Track cache reads use a fast `RwLock` so cached audio/video ranges return immediately even
/// while a large 4K segment download is draining in the background. Dropping the session cleanly
/// aborts any active background UMP streams.
#[derive(Debug)]
pub struct SabrSessionState {
    inner: Arc<SabrInner>,
}

impl Drop for SabrSessionState {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.active_video_stream.lock() {
            if let Some(active) = guard.take() {
                active.abort_handle.abort();
            }
        }
        if let Ok(mut guard) = self.inner.active_audio_stream.lock() {
            if let Some(active) = guard.take() {
                active.abort_handle.abort();
            }
        }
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
            inner: Arc::new(SabrInner {
                tracks: RwLock::new(HashMap::new()),
                net: StdMutex::new(SabrNetworkState {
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
                active_video_stream: StdMutex::new(None),
                active_audio_stream: StdMutex::new(None),
                fetch_gate: TokioMutex::new(()),
                next_stream_id: AtomicU64::new(1),
                notify: Notify::new(),
                on_backoff,
            }),
        }
    }

    async fn read_cached_range(
        &self,
        track_key: &FormatTrackKey,
        req_start: u64,
        clamped_end: u64,
    ) -> Option<Bytes> {
        let guard = self.inner.tracks.read().await;
        guard.get(track_key)?.read_range(req_start, clamped_end)
    }

    /// Reads the requested slice from cache and evicts excess chunks outside `[req_start..=clamped_end]`.
    async fn read_and_evict(
        &self,
        track_key: &FormatTrackKey,
        req_start: u64,
        clamped_end: u64,
    ) -> Option<Bytes> {
        let mut guard = self.inner.tracks.write().await;
        let hit = guard
            .get(track_key)
            .and_then(|track| track.read_range(req_start, clamped_end));
        if let Some(track) = guard.get_mut(track_key) {
            track.evict_to_cap(MAX_TRACK_CACHE_BYTES, req_start, clamped_end);
        }
        hit
    }

    /// Ensures the track's `sidx`/`Cues` index is parsed if its init+index header is cached,
    /// then resolves the best `player_time_ms` for `missing_start`.
    async fn resolve_target_ms(
        &self,
        target_key: &FormatTrackKey,
        fmt: &StreamFormat,
        missing_start: u64,
        duration_seconds: i64,
    ) -> i64 {
        let index_end = fmt
            .index_range
            .map(|(_, e)| e)
            .or_else(|| fmt.init_range.map(|(_, e)| e))
            .unwrap_or(2048);
        if missing_start <= index_end {
            return 0;
        }
        let mut guard = self.inner.tracks.write().await;
        if let Some(track) = guard.get_mut(target_key) {
            track.ensure_segment_index(fmt, duration_seconds);
            return track.estimate_time_ms(missing_start, fmt, duration_seconds);
        }
        if let Some(cl) = fmt.content_length.filter(|&l| l > 0) {
            ((missing_start as f64 / cl as f64) * (duration_seconds.max(1) as f64 * 1000.0))
                .round() as i64
        } else {
            0
        }
    }

    /// Collects `BufferedRange`s, `initialized_format_ids`, whether companion audio should
    /// be co-fetched alongside this request, and whether companion audio still needs its init seg.
    async fn prepare_request_hints(
        &self,
        fmt: &StreamFormat,
        companion: Option<&StreamFormat>,
        missing_start: u64,
        target_ms: i64,
        need_init: bool,
        include_target_range: bool,
    ) -> (bool, bool, Vec<FormatId>, Vec<BufferedRange>) {
        let target_key = fmt.track_cache_key();
        let guard = self.inner.tracks.read().await;

        let mut init_ids = Vec::with_capacity(2);
        let mut ranges = Vec::with_capacity(2);

        if !need_init {
            if let Some(track) = guard.get(&target_key) {
                if track.has_init_header(fmt) {
                    init_ids.push(SabrNetworkState::format_id_for(fmt));
                }
            }
        }

        if include_target_range {
            if let Some(track) = guard.get(&target_key) {
                if let Some(br) =
                    track.buffered_range_before(SabrNetworkState::format_id_for(fmt), missing_start)
                {
                    ranges.push(br);
                }
            }
        }

        let mut include_companion_audio = false;
        let mut companion_audio_needs_init = false;
        if let Some(comp) = companion {
            let is_video_req = fmt.has_video && !fmt.has_audio;
            if is_video_req && comp.has_audio && !comp.has_video {
                let comp_key = comp.track_cache_key();
                let audio_track = guard.get(&comp_key);
                let audio_has_init = audio_track.is_some_and(|t| t.has_init_header(comp));
                let audio_already_buffered = audio_has_init
                    && (need_init
                        || audio_track.is_some_and(|t| {
                            t.has_media_near_time(target_ms, COMPANION_AUDIO_BUFFER_GOAL_MS)
                        }));
                if !audio_already_buffered {
                    // Co-fetch companion audio right alongside video (including startup init+index!)
                    // so concurrent audio requests coalesce onto the video stream with zero extra POSTs.
                    include_companion_audio = true;
                    companion_audio_needs_init = !audio_has_init;
                    if let Some(audio_track) = audio_track {
                        if audio_has_init {
                            init_ids.push(SabrNetworkState::format_id_for(comp));
                        }
                        if !need_init {
                            if let Some(abr) = audio_track.buffered_range_before_time(
                                SabrNetworkState::format_id_for(comp),
                                target_ms,
                            ) {
                                ranges.push(abr);
                            }
                        }
                    }
                } else {
                    ranges.push(TrackBuffer::full_discard_buffered_range(
                        SabrNetworkState::format_id_for(comp),
                    ));
                }
            } else {
                // Always mark companion video as fully buffered during an audio-only fetch so
                // YouTube never wastes bandwidth sending multi-megabyte 4K clusters for audio.
                ranges.push(TrackBuffer::full_discard_buffered_range(
                    SabrNetworkState::format_id_for(comp),
                ));
            }
        }

        (
            include_companion_audio,
            companion_audio_needs_init,
            init_ids,
            ranges,
        )
    }

    async fn wait_for_backoff_if_needed(&self, total_backoff_ms: &mut u64) {
        let deadline = {
            let mut net = self.inner.net.lock().expect("sabr net lock");
            let Some(deadline) = net.backoff_until else {
                return;
            };
            if deadline <= Instant::now() {
                net.backoff_until = None;
                return;
            }
            deadline
        };

        let now = Instant::now();
        let remaining_budget = MAX_TOTAL_BACKOFF_MS.saturating_sub(*total_backoff_ms);
        if remaining_budget == 0 {
            return;
        }
        let wait_ms = (deadline.saturating_duration_since(now).as_millis() as u64)
            .min(remaining_budget);
        if wait_ms == 0 {
            if let Ok(mut net) = self.inner.net.lock() {
                net.backoff_until = None;
            }
            return;
        }

        if let Some(cb) = &self.inner.on_backoff {
            cb(wait_ms);
        }
        *total_backoff_ms = total_backoff_ms.saturating_add(wait_ms);
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        if let Ok(mut net) = self.inner.net.lock() {
            if net.backoff_until.is_some_and(|d| Instant::now() >= d) {
                net.backoff_until = None;
            }
        }
        if let Some(cb) = &self.inner.on_backoff {
            cb(0);
        }
    }

    /// Checks whether an active background stream (video/dual-track or audio-only) can serve
    /// `[req_start..=clamped_end]`, returning `(stream_id, progress_arc, waiter_guard)` so the
    /// live waiter count is already incremented before the caller releases locks.
    fn find_coalescable_stream(
        &self,
        is_audio_only_req: bool,
        target_key: &FormatTrackKey,
        req_start: u64,
        clamped_end: u64,
        target_ms: i64,
        want_init: bool,
    ) -> Option<(u64, Arc<StdRwLock<StreamProgress>>, WaiterGuard)> {
        if is_audio_only_req {
            if let Ok(guard) = self.inner.active_audio_stream.lock() {
                if let Some(active) = guard.as_ref() {
                    if active.can_coalesce(target_key, req_start, clamped_end, target_ms, want_init)
                    {
                        return Some((
                            active.id,
                            Arc::clone(&active.progress),
                            WaiterGuard::enter(&active.waiters),
                        ));
                    }
                }
            }
        }
        if let Ok(guard) = self.inner.active_video_stream.lock() {
            if let Some(active) = guard.as_ref() {
                if active.can_coalesce(target_key, req_start, clamped_end, target_ms, want_init) {
                    return Some((
                        active.id,
                        Arc::clone(&active.progress),
                        WaiterGuard::enter(&active.waiters),
                    ));
                }
            }
        }
        None
    }

    /// Aborts the background stream in the given slot (`slot_is_video`: true for video/dual-track,
    /// false for audio-only), optionally restricted to a specific `only_id`.
    fn abort_slot_stream(&self, slot_is_video: bool, only_id: Option<u64>) {
        let slot = if slot_is_video {
            &self.inner.active_video_stream
        } else {
            &self.inner.active_audio_stream
        };
        if let Ok(mut guard) = slot.lock() {
            let should_abort = match (&*guard, only_id) {
                (Some(a), Some(id)) => a.id == id,
                (Some(_), None) => true,
                (None, _) => false,
            };
            if should_abort {
                if let Some(active) = guard.take() {
                    active.abort_handle.abort();
                    if let Ok(mut prog) = active.progress.write() {
                        prog.finished = true;
                    }
                    self.inner.notify.notify_waiters();
                }
            }
        }
    }

    /// Waits on `progress` (notified by the background drain task) until one of:
    /// - The requested `[req_start..=clamped_end]` is cached (returns `Ok(Hit)` immediately!)
    /// - The stream clearly missed/passed `[req_start..=clamped_end]` (aborts off-target stream
    ///   ONLY when `abort_if_off_target` is true, i.e. the caller owns that stream)
    /// - The stream finishes or hits a fatal SABR error.
    #[allow(clippy::too_many_arguments)]
    async fn wait_on_stream(
        &self,
        stream_id: u64,
        slot_is_video: bool,
        progress: &Arc<StdRwLock<StreamProgress>>,
        _waiter_guard: WaiterGuard,
        target_key: &FormatTrackKey,
        req_start: u64,
        clamped_end: u64,
        target_ms: i64,
        total_len: Option<u64>,
        is_partial: bool,
        want_init: bool,
        abort_if_off_target: bool,
    ) -> Result<WaitStreamOutcome> {
        let wait_started = Instant::now();
        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if let Some(hit) = self
                .read_and_evict(target_key, req_start, clamped_end)
                .await
            {
                return Ok(WaitStreamOutcome::Hit(SabrByteSlice {
                    bytes: hit,
                    start: req_start,
                    total_length: total_len,
                    is_partial,
                }));
            }

            let (finished, off_target, snapshot) = {
                let prog = progress.read().expect("stream progress lock");
                let tp = prog.tracks.get(target_key).cloned();
                let off = if !want_init {
                    if let Some(ref t) = tp {
                        // Case 1: server is already streaming strictly past our target byte range.
                        let past_by_header = t
                            .in_flight_start_byte
                            .is_some_and(|s| s > clamped_end);
                        let past_by_done = t
                            .min_seg_start
                            .is_some_and(|(min_b, _, _, _)| min_b > clamped_end);
                        // Case 2: stream is far behind our requested target (outside prefetch window).
                        let far_behind = if let Some(in_ms) = t.in_flight_start_ms {
                            let in_end_ms =
                                in_ms.saturating_add(t.in_flight_duration_ms.unwrap_or(6_000));
                            target_ms > in_end_ms.saturating_add(MAX_COALESCE_AHEAD_MS)
                        } else {
                            t.in_flight_start_byte
                                .zip(t.in_flight_end_byte)
                                .is_some_and(|(s, e)| {
                                    let len = e.saturating_sub(s);
                                    len > 0 && req_start > e.saturating_add(len.saturating_mul(6))
                                })
                        };
                        past_by_header || past_by_done || far_behind
                    } else {
                        false
                    }
                } else {
                    false
                };
                let snap = StreamOutcomeSnapshot {
                    track: tp,
                    total_segments: prog.total_segments,
                    got_redirect: prog.got_redirect,
                    got_backoff_ms: prog.got_backoff_ms,
                    sabr_error: prog.sabr_error.clone(),
                    protection_rejected: prog.protection_rejected,
                    stream_error: prog.stream_error.clone(),
                };
                (prog.finished, off, snap)
            };

            if off_target {
                if abort_if_off_target {
                    self.abort_slot_stream(slot_is_video, Some(stream_id));
                }
                return Ok(WaitStreamOutcome::Miss(snapshot));
            }

            if finished {
                // One final cache check in case the last segment was inserted just before finished=true.
                if let Some(hit) = self
                    .read_and_evict(target_key, req_start, clamped_end)
                    .await
                {
                    return Ok(WaitStreamOutcome::Hit(SabrByteSlice {
                        bytes: hit,
                        start: req_start,
                        total_length: total_len,
                        is_partial,
                    }));
                }
                return Ok(WaitStreamOutcome::Miss(snapshot));
            }

            let remaining = STREAM_WAIT_TIMEOUT.saturating_sub(wait_started.elapsed());
            if remaining.is_zero() {
                if abort_if_off_target {
                    self.abort_slot_stream(slot_is_video, Some(stream_id));
                }
                return Ok(WaitStreamOutcome::Miss(snapshot));
            }

            let _ = tokio::time::timeout(remaining, notified).await;
        }
    }

    /// Fetches a requested HTTP byte range from the SABR endpoint (with lock-free cache hits,
    /// exact MP4 `sidx` / WebM `Cues` seek indexing, asynchronous background UMP draining,
    /// in-flight coalescing, instant seek cancellation, dual-track audio co-fetching,
    /// `SabrContextUpdate`/`SabrContextSendingPolicy`, cross-request `NextRequestPolicy`
    /// backoff/`playback_cookie`, `SabrRedirect`, and transient HTTP retries).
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

        // Fast path: serve directly from track cache without waiting on any network lock.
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

        let is_audio_only_req = fmt.has_audio && !fmt.has_video;
        let slot_is_video = !is_audio_only_req;

        let duration_seconds = {
            let mut net = self.inner.net.lock().expect("sabr net lock");
            if fmt.has_video && !fmt.has_audio {
                net.active_video_key = Some(target_key.clone());
            } else if is_audio_only_req {
                net.active_audio_key = Some(target_key.clone());
            }
            net.duration_seconds
        };

        let index_end = fmt
            .index_range
            .map(|(_, e)| e)
            .or_else(|| fmt.init_range.map(|(_, e)| e))
            .unwrap_or(2048);

        let initial_missing = {
            let guard = self.inner.tracks.read().await;
            guard
                .get(&target_key)
                .and_then(|t| t.first_missing_offset(req_start, clamped_end))
                .unwrap_or(req_start)
        };
        let initial_need_init = initial_missing <= index_end;

        let mut target_ms = self
            .resolve_target_ms(&target_key, fmt, initial_missing, duration_seconds)
            .await;

        // Fast coalescing path BEFORE touching `fetch_gate`: if an active background UMP drain is
        // already delivering this exact segment (or sequentially draining toward it / co-fetching
        // companion audio), wait on it with zero duplicate HTTP requests and zero aborts!
        if let Some((sid, prog, waiter_guard)) = self.find_coalescable_stream(
            is_audio_only_req,
            &target_key,
            req_start,
            clamped_end,
            target_ms,
            initial_need_init,
        ) {
            if let WaitStreamOutcome::Hit(slice) = self
                .wait_on_stream(
                    sid,
                    slot_is_video,
                    &prog,
                    waiter_guard,
                    &target_key,
                    req_start,
                    clamped_end,
                    target_ms,
                    total_len,
                    is_partial,
                    initial_need_init,
                    false,
                )
                .await?
            {
                return Ok(slice);
            }
        }

        let max_ms = (duration_seconds.max(1) * 1000).saturating_sub(500);
        let mut total_backoff_ms = 0u64;
        let mut transient_http_retries = 0u32;
        let mut own_launches = 0usize;

        for _attempt in 0..MAX_SABR_ATTEMPTS {
            // Re-check cache before taking the fetch gate.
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

            let (stream_id, progress, waiter_guard, launched_new_stream) = {
                let _gate = self.inner.fetch_gate.lock().await;

                // Re-check cache & coalescing after acquiring `fetch_gate`: another concurrent
                // request (e.g. Video co-fetching Audio, or a sibling init/index request) may have
                // just populated or launched a matching stream.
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

                let missing_start = {
                    let guard = self.inner.tracks.read().await;
                    guard
                        .get(&target_key)
                        .and_then(|t| t.first_missing_offset(req_start, clamped_end))
                        .unwrap_or(req_start)
                };
                let need_init = missing_start <= index_end;

                if let Some((sid, prog, w)) = self.find_coalescable_stream(
                    is_audio_only_req,
                    &target_key,
                    req_start,
                    clamped_end,
                    target_ms,
                    need_init,
                ) {
                    (sid, prog, w, false)
                } else {
                    // Cancel ONLY a stale background stream in our own slot (video never aborts
                    // audio and audio never aborts video) so seeks/quality switches reclaim 100%
                    // of bandwidth without cross-track thrashing.
                    self.abort_slot_stream(slot_is_video, None);

                    self.wait_for_backoff_if_needed(&mut total_backoff_ms).await;

                    let companion = {
                        let net = self.inner.net.lock().expect("sabr net lock");
                        net.companion_format(fmt).cloned()
                    };

                    let (
                        include_companion_audio,
                        companion_audio_needs_init,
                        init_ids,
                        buffered_ranges,
                    ) = self
                        .prepare_request_hints(
                            fmt,
                            companion.as_ref(),
                            missing_start,
                            target_ms,
                            need_init,
                            own_launches == 0,
                        )
                        .await;

                    let (url, encoded, video_key, audio_key, includes_video, includes_audio) = {
                        let mut net = self.inner.net.lock().expect("sabr net lock");
                        let abr_req = net.build_request(
                            fmt,
                            target_ms.clamp(0, max_ms),
                            include_companion_audio,
                            init_ids,
                            buffered_ranges,
                        );
                        let encoded = abr_req.encode_to_vec();
                        net.request_number = net.request_number.saturating_add(1);
                        let url = if net.current_url.contains('?') {
                            format!("{}&rn={}", net.current_url, net.request_number)
                        } else {
                            format!("{}?rn={}", net.current_url, net.request_number)
                        };
                        let (v_key, a_key, inc_v, inc_a) = if fmt.has_video && !fmt.has_audio {
                            (
                                Some(target_key.clone()),
                                companion.as_ref().map(StreamFormat::track_cache_key),
                                true,
                                include_companion_audio && companion.is_some(),
                            )
                        } else if is_audio_only_req {
                            (
                                companion.as_ref().map(StreamFormat::track_cache_key),
                                Some(target_key.clone()),
                                false,
                                true,
                            )
                        } else {
                            (Some(target_key.clone()), Some(target_key.clone()), true, true)
                        };
                        (url, encoded, v_key, a_key, inc_v, inc_a)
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
                    let resp = match req_builder.send().await {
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

                    let sid = self.inner.next_stream_id.fetch_add(1, Ordering::Relaxed);
                    let progress = Arc::new(StdRwLock::new(StreamProgress::default()));
                    let waiters = Arc::new(AtomicUsize::new(0));
                    // Register this launcher as a live waiter BEFORE publishing `active` and
                    // releasing `fetch_gate` so concurrent prefetch requests immediately observe
                    // `has_live_waiters == true` with zero race window.
                    let waiter_guard = WaiterGuard::enter(&waiters);
                    let inner_bg = Arc::clone(&self.inner);
                    let progress_bg = Arc::clone(&progress);
                    let default_itag = fmt.itag;
                    let default_target_key = target_key.clone();
                    let companion_key = companion.as_ref().map(StreamFormat::track_cache_key);
                    let req_time_ms = target_ms.clamp(0, max_ms);

                    let join = tokio::spawn(async move {
                        drain_sabr_response(
                            inner_bg,
                            sid,
                            slot_is_video,
                            resp,
                            started,
                            progress_bg,
                            default_itag,
                            default_target_key,
                            companion_key,
                            req_time_ms,
                        )
                        .await;
                    });

                    let need_video_init = slot_is_video && need_init;
                    let need_audio_init = if is_audio_only_req {
                        need_init
                    } else {
                        includes_audio && companion_audio_needs_init
                    };
                    let active = ActiveStream {
                        id: sid,
                        video_key,
                        audio_key,
                        includes_video,
                        includes_audio,
                        requested_time_ms: req_time_ms,
                        need_video_init,
                        need_audio_init,
                        waiters: Arc::clone(&waiters),
                        progress: Arc::clone(&progress),
                        abort_handle: join.abort_handle(),
                    };
                    let slot = if slot_is_video {
                        &self.inner.active_video_stream
                    } else {
                        &self.inner.active_audio_stream
                    };
                    if let Ok(mut guard) = slot.lock() {
                        *guard = Some(active);
                    }
                    self.inner.notify.notify_waiters();
                    own_launches += 1;

                    (sid, progress, waiter_guard, true)
                }
            };

            let missing_start = {
                let guard = self.inner.tracks.read().await;
                guard
                    .get(&target_key)
                    .and_then(|t| t.first_missing_offset(req_start, clamped_end))
                    .unwrap_or(req_start)
            };
            let need_init = missing_start <= index_end;

            match self
                .wait_on_stream(
                    stream_id,
                    slot_is_video,
                    &progress,
                    waiter_guard,
                    &target_key,
                    req_start,
                    clamped_end,
                    target_ms,
                    total_len,
                    is_partial,
                    need_init,
                    launched_new_stream,
                )
                .await?
            {
                WaitStreamOutcome::Hit(slice) => return Ok(slice),
                WaitStreamOutcome::Miss(snap) => {
                    if let Some(err_msg) = snap.sabr_error {
                        return Err(SabrError::InvalidUmp(err_msg));
                    }
                    if snap.protection_rejected && snap.total_segments == 0 {
                        return Err(SabrError::InvalidUmp(
                            "SABR StreamProtectionStatus=3 (PO token rejected)".into(),
                        ));
                    }
                    if let Some(stream_err) = snap.stream_error {
                        if snap.total_segments == 0 {
                            if transient_http_retries < MAX_TRANSIENT_HTTP_RETRIES {
                                transient_http_retries += 1;
                                tokio::time::sleep(Duration::from_millis(350)).await;
                                continue;
                            }
                            return Err(SabrError::InvalidUmp(stream_err));
                        }
                    }
                    if snap.got_redirect && snap.total_segments == 0 {
                        continue;
                    }
                    if snap.total_segments == 0 && snap.got_backoff_ms > 0 {
                        continue;
                    }

                    // Refine `target_ms` using exact segment metadata observed in the stream.
                    let updated_missing = {
                        let guard = self.inner.tracks.read().await;
                        guard
                            .get(&target_key)
                            .and_then(|t| t.first_missing_offset(req_start, clamped_end))
                            .unwrap_or(req_start)
                    };

                    if launched_new_stream {
                        if let Some(tp) = snap.track {
                            // Prefer completed segment bounds; fall back to in-flight MediaHeader bounds
                            // when we aborted early on an off-target header.
                            let min_anchor = tp.min_seg_start.or_else(|| {
                                let s = tp.in_flight_start_byte?;
                                let e = tp.in_flight_end_byte.unwrap_or(s);
                                let ms = tp.in_flight_start_ms?;
                                let dur = tp.in_flight_duration_ms.unwrap_or(5_000).max(1);
                                Some((s, ms, dur, e.saturating_sub(s).max(1)))
                            });
                            let max_anchor = tp.max_seg_end.or_else(|| {
                                let s = tp.in_flight_start_byte?;
                                let e = tp.in_flight_end_byte?;
                                let ms = tp.in_flight_start_ms?;
                                let dur = tp.in_flight_duration_ms.unwrap_or(5_000).max(1);
                                Some((e, ms + dur, dur, e.saturating_sub(s).max(1)))
                            });

                            if let Some((min_b, min_ms, dur_ms, len)) = min_anchor {
                                if updated_missing < min_b {
                                    let bpm = (len.max(1) as f64) / (dur_ms as f64);
                                    let step =
                                        (((min_b - updated_missing) as f64) / bpm).round() as i64;
                                    target_ms = (min_ms - step.max(dur_ms)).clamp(0, max_ms);
                                    continue;
                                }
                            }
                            if let Some((max_b, next_ms, dur_ms, len)) = max_anchor {
                                if updated_missing >= max_b {
                                    let bpm = (len.max(1) as f64) / (dur_ms as f64);
                                    let step =
                                        (((updated_missing - max_b) as f64) / bpm).round() as i64;
                                    target_ms = (next_ms + step).clamp(0, max_ms);
                                    continue;
                                } else if clamped_end >= max_b {
                                    target_ms = next_ms.clamp(0, max_ms);
                                    continue;
                                }
                            }
                        }
                    }

                    // Re-resolve from index/cache in case the init segment just landed on this attempt.
                    target_ms = self
                        .resolve_target_ms(&target_key, fmt, updated_missing, duration_seconds)
                        .await;
                }
            }
        }

        Err(SabrError::InvalidUmp(format!(
            "SABR stream did not yield requested range {req_start}-{clamped_end} for itag {}",
            fmt.itag
        )))
    }
}

struct StreamOutcomeSnapshot {
    track: Option<TrackStreamProgress>,
    total_segments: usize,
    got_redirect: bool,
    got_backoff_ms: i32,
    sabr_error: Option<String>,
    protection_rejected: bool,
    stream_error: Option<String>,
}

enum WaitStreamOutcome {
    Hit(SabrByteSlice),
    Miss(StreamOutcomeSnapshot),
}

fn resolve_segment_key(
    header: &MediaHeader,
    default_itag: u32,
    default_target_key: &FormatTrackKey,
    companion_key: Option<&FormatTrackKey>,
) -> FormatTrackKey {
    let itag = header
        .itag
        .or_else(|| header.format_id.as_ref().and_then(|f| f.itag))
        .unwrap_or(default_itag as i32) as u32;
    let seg_xtags = header
        .xtags
        .as_deref()
        .or_else(|| header.format_id.as_ref().and_then(|f| f.xtags.as_deref()))
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            if itag == default_target_key.0 {
                default_target_key.1.clone()
            } else if companion_key.is_some_and(|ck| ck.0 == itag) {
                companion_key.and_then(|ck| ck.1.clone())
            } else {
                None
            }
        });
    (itag, seg_xtags)
}

/// Continuously drains one upstream SABR UMP HTTP response in the background, inserting each
/// completed segment into `inner.tracks`, applying control directives (`NextRequestPolicy`,
/// `SabrContextUpdate`, `SabrRedirect`) immediately as they arrive, and waking waiting HTTP
/// range callers via `inner.notify`.
#[allow(clippy::too_many_arguments)]
async fn drain_sabr_response(
    inner: Arc<SabrInner>,
    stream_id: u64,
    slot_is_video: bool,
    mut resp: reqwest::Response,
    started: Instant,
    progress: Arc<StdRwLock<StreamProgress>>,
    default_itag: u32,
    default_target_key: FormatTrackKey,
    companion_key: Option<FormatTrackKey>,
    fallback_target_ms: i64,
) {
    let mut parser = IncrementalUmpParser::new();
    let mut acc = SabrUmpAccumulator::default();
    let mut received_bytes = 0usize;
    let mut stream_err: Option<String> = None;
    let mut timed_out = false;

    loop {
        match tokio::time::timeout(BACKGROUND_CHUNK_TIMEOUT, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                received_bytes = received_bytes.saturating_add(chunk.len());
                match parser.push(&chunk) {
                    Ok(parts) => {
                        for part in parts {
                            if UmpPartId::from_u32(part.part_type) == Some(UmpPartId::MediaHeader) {
                                if let Ok(mh) = MediaHeader::decode(part.data.as_ref()) {
                                    if mh.is_init_seg != Some(true) {
                                        if let Some(sr) = mh.start_range.filter(|&r| r >= 0) {
                                            let seg_key = resolve_segment_key(
                                                &mh,
                                                default_itag,
                                                &default_target_key,
                                                companion_key.as_ref(),
                                            );
                                            let s_byte = sr as u64;
                                            let e_byte = mh
                                                .content_length
                                                .filter(|&n| n > 0)
                                                .map(|n| s_byte.saturating_add(n as u64));
                                            if let Ok(mut prog) = progress.write() {
                                                let tp = prog.tracks.entry(seg_key).or_default();
                                                tp.in_flight_start_byte = Some(s_byte);
                                                tp.in_flight_end_byte = e_byte;
                                                tp.in_flight_start_ms = mh.effective_start_ms();
                                                tp.in_flight_duration_ms =
                                                    mh.effective_duration_ms();
                                            }
                                            inner.notify.notify_waiters();
                                        }
                                    }
                                }
                            }
                            acc.feed_part(part);
                        }
                    }
                    Err(err) => {
                        stream_err = Some(err.to_string());
                        break;
                    }
                }

                // Apply any control directives received mid-stream right away so follow-on
                // requests always inherit updated contexts/cookies even if this task is later aborted.
                apply_control_directives(&inner, &progress, &mut acc.batch);

                if !acc.batch.segments.is_empty() {
                    let ready = std::mem::take(&mut acc.batch.segments);
                    ingest_stream_segments(
                        &inner,
                        &progress,
                        ready,
                        default_itag,
                        &default_target_key,
                        companion_key.as_ref(),
                        fallback_target_ms,
                    )
                    .await;
                    inner.notify.notify_waiters();
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(err)) => {
                stream_err = Some(err.to_string());
                break;
            }
            Err(_) => {
                timed_out = true;
                break;
            }
        }
    }

    if let Ok(mut net) = inner.net.lock() {
        net.record_throughput(received_bytes, started.elapsed());
    }

    let clean_eof = !timed_out && stream_err.is_none() && !parser.has_trailing_bytes();
    let mut batch = acc.finish(clean_eof);
    apply_control_directives(&inner, &progress, &mut batch);

    if !batch.segments.is_empty() {
        ingest_stream_segments(
            &inner,
            &progress,
            batch.segments,
            default_itag,
            &default_target_key,
            companion_key.as_ref(),
            fallback_target_ms,
        )
        .await;
    }

    // Keep track cache bounded after background drain completes, protecting the last served range.
    {
        let mut tracks = inner.tracks.write().await;
        for track in tracks.values_mut() {
            if track.total_bytes > MAX_TRACK_CACHE_BYTES {
                let (ps, pe) = track.last_protect;
                track.evict_to_cap(MAX_TRACK_CACHE_BYTES, ps, pe);
            }
        }
    }

    if let Ok(mut prog) = progress.write() {
        if let Some(err) = stream_err {
            prog.stream_error = Some(err);
        }
        prog.finished = true;
    }

    let slot = if slot_is_video {
        &inner.active_video_stream
    } else {
        &inner.active_audio_stream
    };
    if let Ok(mut active_guard) = slot.lock() {
        if active_guard.as_ref().is_some_and(|a| a.id == stream_id) {
            *active_guard = None;
        }
    }

    inner.notify.notify_waiters();
}

fn apply_control_directives(
    inner: &SabrInner,
    progress: &Arc<StdRwLock<StreamProgress>>,
    batch: &mut SabrUmpBatch,
) {
    let ctx_updates = std::mem::take(&mut batch.sabr_context_updates);
    let policies = std::mem::take(&mut batch.sabr_context_sending_policies);
    let next_policy = batch.next_request_policy.take();
    let redirect = batch.redirect_url.take();
    let sabr_err = batch.sabr_error.take();
    let protection = batch.protection_status.take();

    if !ctx_updates.is_empty()
        || !policies.is_empty()
        || next_policy.is_some()
        || redirect.is_some()
    {
        if let Ok(mut net) = inner.net.lock() {
            if !ctx_updates.is_empty() {
                net.apply_context_updates(ctx_updates);
            }
            if !policies.is_empty() {
                net.apply_sending_policies(policies);
            }
            if let Some(policy) = next_policy {
                if policy.playback_cookie.is_some() {
                    net.playback_cookie = policy.playback_cookie;
                }
                if let Some(b) = policy.backoff_time_ms {
                    net.record_backoff_ms(b);
                    if let Ok(mut prog) = progress.write() {
                        prog.got_backoff_ms = prog.got_backoff_ms.max(b);
                    }
                }
            }
            if let Some(url) = redirect {
                if !url.is_empty() {
                    net.current_url = url;
                    if let Ok(mut prog) = progress.write() {
                        prog.got_redirect = true;
                    }
                }
            }
        }
    }

    if let Some(err) = sabr_err {
        if let Ok(mut prog) = progress.write() {
            prog.sabr_error = Some(format!(
                "SABR server error {:?} (code {:?})",
                err.r#type, err.code
            ));
        }
    }

    if let Some(sps) = protection {
        if sps.status == Some(3) {
            if let Ok(mut prog) = progress.write() {
                prog.protection_rejected = true;
            }
        }
    }
}

async fn ingest_stream_segments(
    inner: &SabrInner,
    progress: &Arc<StdRwLock<StreamProgress>>,
    segments: Vec<SabrMediaSegment>,
    default_itag: u32,
    default_target_key: &FormatTrackKey,
    companion_key: Option<&FormatTrackKey>,
    fallback_target_ms: i64,
) {
    if segments.is_empty() {
        return;
    }

    let (formats_snap, duration_seconds) = {
        let net = inner.net.lock().expect("sabr net lock");
        (net.formats.clone(), net.duration_seconds)
    };

    let mut tracks_guard = inner.tracks.write().await;
    let mut prog_guard = progress.write().expect("stream progress lock");

    for seg in segments {
        let seg_key = resolve_segment_key(
            &seg.header,
            default_itag,
            default_target_key,
            companion_key,
        );
        let is_init = seg.header.is_init_seg == Some(true);
        if !is_init {
            if let Some(s_range) = seg.header.start_range.filter(|&r| r >= 0) {
                let s_byte = s_range as u64;
                let len = seg.data.len() as u64;
                let e_byte = s_byte.saturating_add(len);
                let s_ms = seg.header.effective_start_ms().unwrap_or(fallback_target_ms);
                let d_ms = seg
                    .header
                    .effective_duration_ms()
                    .unwrap_or(5_000)
                    .max(1);
                let tp = prog_guard.tracks.entry(seg_key.clone()).or_default();
                if tp.in_flight_start_byte == Some(s_byte) {
                    tp.in_flight_start_byte = None;
                    tp.in_flight_end_byte = None;
                    tp.in_flight_start_ms = None;
                    tp.in_flight_duration_ms = None;
                }
                if tp.min_seg_start.is_none_or(|(b, _, _, _)| s_byte < b) {
                    tp.min_seg_start = Some((s_byte, s_ms, d_ms, len));
                }
                if tp.max_seg_end.is_none_or(|(b, _, _, _)| e_byte > b) {
                    tp.max_seg_end = Some((e_byte, s_ms + d_ms, d_ms, len));
                }
                tp.segments_ingested += 1;
            }
        } else {
            let tp = prog_guard.tracks.entry(seg_key.clone()).or_default();
            tp.segments_ingested += 1;
        }
        prog_guard.total_segments += 1;

        let track = tracks_guard.entry(seg_key.clone()).or_default();
        track.insert_segment(seg);
        if is_init {
            if let Some(fmt) = formats_snap
                .iter()
                .find(|f| f.track_cache_key() == seg_key)
                .or_else(|| formats_snap.iter().find(|f| f.itag == seg_key.0))
            {
                track.ensure_segment_index(fmt, duration_seconds);
            }
        }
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

    #[allow(clippy::too_many_arguments)]
    fn make_ump_segment(
        hid: u32,
        itag: i32,
        start_range: i64,
        is_init: bool,
        seq: i64,
        start_ms: i64,
        dur_ms: i64,
        payload: &[u8],
    ) -> Bytes {
        let hdr = MediaHeader {
            header_id: Some(hid),
            video_id: Some("vid12345678".into()),
            itag: Some(itag),
            lmt: None,
            xtags: None,
            start_range: Some(start_range),
            is_init_seg: Some(is_init),
            sequence_number: Some(seq),
            start_ms: Some(start_ms),
            duration_ms: Some(dur_ms),
            format_id: None,
            content_length: Some(payload.len() as i64),
            time_range: None,
        };
        let mut media = BytesMut::new();
        write_varint(hid, &mut media);
        media.extend_from_slice(payload);
        let mut end = BytesMut::new();
        write_varint(hid, &mut end);
        encode_parts(&[
            UmpPart {
                part_type: UmpPartId::MediaHeader as u32,
                data: Bytes::from(hdr.encode_to_vec()),
            },
            UmpPart {
                part_type: UmpPartId::Media as u32,
                data: media.freeze(),
            },
            UmpPart {
                part_type: UmpPartId::MediaEnd as u32,
                data: end.freeze(),
            },
        ])
    }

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

    fn sample_audio_format(itag: u32, bitrate: u64) -> StreamFormat {
        StreamFormat {
            itag,
            url: String::new(),
            mime_type: "audio/webm; codecs=\"opus\"".into(),
            bitrate: Some(bitrate),
            has_video: false,
            has_audio: true,
            init_range: Some((0, 50)),
            index_range: Some((51, 100)),
            last_modified: Some(1_700_000_000),
            xtags: None,
            content_length: Some(2_000_000),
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

        let net = state.inner.net.lock().expect("net lock");
        let req = net.build_request(&fmt_4k, 10_000, false, Vec::new(), Vec::new());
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

        let mut net = state.inner.net.lock().expect("net lock");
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

        let req1 = net.build_request(&fmt, 0, false, Vec::new(), Vec::new());
        let sc1 = req1.streamer_context.expect("sc1");
        assert_eq!(sc1.sabr_contexts.len(), 1);
        assert_eq!(sc1.sabr_contexts[0].r#type, Some(1));
        assert_eq!(sc1.unsent_sabr_contexts, vec![2]);

        net.apply_sending_policies(vec![SabrContextSendingPolicy {
            start_policy: vec![2],
            stop_policy: vec![1],
            discard_policy: vec![],
        }]);
        let req2 = net.build_request(&fmt, 0, false, Vec::new(), Vec::new());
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
            .inner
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

        // Hold the fetch gate to simulate an in-flight 4K download.
        let _in_flight_guard = state.inner.fetch_gate.lock().await;
        let http = reqwest::Client::new();
        let slice = state
            .fetch_byte_range(&http, &fmt, Some((0, Some(4))), "OpenTube", None)
            .await
            .expect("cache hit must not block on network lock");
        assert_eq!(slice.bytes.as_ref(), b"hello");
    }

    #[tokio::test]
    async fn returns_immediately_and_drains_follow_on_segments_and_cookie_in_background() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let seg1 = make_ump_segment(1, 401, 201, false, 1, 0, 5_000, b"SEG1_DATA!");
        let seg2 = make_ump_segment(2, 401, 211, false, 2, 5_000, 5_000, b"SEG2_DATA!");
        let policy = NextRequestPolicy {
            target_audio_readahead_ms: Some(10_000),
            target_video_readahead_ms: Some(10_000),
            backoff_time_ms: None,
            playback_cookie: Some(b"bg-cookie-ok".to_vec()),
            video_id: Some("vid12345678".into()),
        };
        let trailer = encode_parts(&[UmpPart {
            part_type: UmpPartId::NextRequestPolicy as u32,
            data: Bytes::from(policy.encode_to_vec()),
        }]);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let requests_seen = Arc::new(AtomicUsize::new(0));
        let req_counter = Arc::clone(&requests_seen);

        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                req_counter.fetch_add(1, Ordering::SeqCst);
                let mut req_buf = [0u8; 4096];
                let _ = sock.read(&mut req_buf).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.yt-ump\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
                    seg1.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&seg1).await;
                let _ = sock.write_all(b"\r\n").await;
                let _ = sock.flush().await;

                // Delay seg2 + NextRequestPolicy to prove seg1 returns with 0ms grace stall
                // while seg2 & cookie still drain cleanly in the background.
                tokio::time::sleep(Duration::from_millis(120)).await;
                let mut rest = BytesMut::new();
                rest.extend_from_slice(&seg2);
                rest.extend_from_slice(&trailer);
                let chunk2 = format!("{:x}\r\n", rest.len());
                let _ = sock.write_all(chunk2.as_bytes()).await;
                let _ = sock.write_all(&rest).await;
                let _ = sock.write_all(b"\r\n0\r\n\r\n").await;
                let _ = sock.flush().await;
            }
        });

        let fmt = sample_video_format(401, 3840, 2160, 12_000_000);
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
        let slice1 = state
            .fetch_byte_range(&http, &fmt, Some((201, Some(210))), "OpenTube", None)
            .await
            .expect("seg1");
        assert_eq!(slice1.bytes.as_ref(), b"SEG1_DATA!");
        assert!(
            t0.elapsed() < Duration::from_millis(100),
            "seg1 must return immediately without blocking on seg2, took {:?}",
            t0.elapsed()
        );

        // Immediately request seg2: should coalesce onto the SAME background drain (1 HTTP POST total!).
        let slice2 = state
            .fetch_byte_range(&http, &fmt, Some((211, Some(220))), "OpenTube", None)
            .await
            .expect("seg2");
        assert_eq!(slice2.bytes.as_ref(), b"SEG2_DATA!");
        assert_eq!(requests_seen.load(Ordering::SeqCst), 1);

        // Wait briefly for the trailer to finish draining and verify playback_cookie was preserved.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let cookie = state
            .inner
            .net
            .lock()
            .expect("net lock")
            .playback_cookie
            .clone();
        assert_eq!(cookie.as_deref(), Some(b"bg-cookie-ok".as_slice()));
        server.abort();
    }

    #[tokio::test]
    async fn seek_preempts_stale_background_stream_and_uses_exact_sidx_timestamp() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // Build an fMP4 header with a VBR `sidx`:
        //   seg 1: 0..5s -> 1_000_000 bytes
        //   seg 2: 5..10s -> 20_000_000 bytes
        //   seg 3: 10..15s -> 2_000_000 bytes (starts at byte `idx_end + 1 + 21_000_000`)
        let mut init_hdr = vec![0u8; 100];
        let idx_start = init_hdr.len();
        let refs = [(1_000_000u32, 450_000u32), (20_000_000, 450_000), (2_000_000, 450_000)];
        let box_size = 8 + 4 + 4 + 4 + 4 + 4 + 4 + refs.len() * 12;
        init_hdr.extend_from_slice(&(box_size as u32).to_be_bytes());
        init_hdr.extend_from_slice(b"sidx");
        init_hdr.extend_from_slice(&[0, 0, 0, 0]);
        init_hdr.extend_from_slice(&1u32.to_be_bytes());
        init_hdr.extend_from_slice(&90_000u32.to_be_bytes());
        init_hdr.extend_from_slice(&0u32.to_be_bytes());
        init_hdr.extend_from_slice(&0u32.to_be_bytes());
        init_hdr.extend_from_slice(&0u16.to_be_bytes());
        init_hdr.extend_from_slice(&(refs.len() as u16).to_be_bytes());
        for (sz, dur) in refs {
            init_hdr.extend_from_slice(&sz.to_be_bytes());
            init_hdr.extend_from_slice(&dur.to_be_bytes());
            init_hdr.extend_from_slice(&0x9000_0000u32.to_be_bytes());
        }
        let idx_end = (init_hdr.len() - 1) as u64;
        let seg1_start = idx_end + 1;
        let seg3_start = seg1_start + 21_000_000;

        let seg1_ump = make_ump_segment(1, 401, seg1_start as i64, false, 1, 0, 5_000, b"FIRST_SEG!");
        let seg3_ump = make_ump_segment(2, 401, seg3_start as i64, false, 3, 10_000, 5_000, b"SEEK_HIT!!");

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let seen_seek_ms = Arc::new(StdMutex::new(None::<i64>));
        let seen_seek_ms_srv = Arc::clone(&seen_seek_ms);

        let server = tokio::spawn(async move {
            // Request 1: sends seg1 then stalls indefinitely (simulating slow follow-on download).
            if let Ok((mut sock1, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock1.read(&mut buf).await;
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.yt-ump\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
                    seg1_ump.len()
                );
                let _ = sock1.write_all(hdr.as_bytes()).await;
                let _ = sock1.write_all(&seg1_ump).await;
                let _ = sock1.write_all(b"\r\n").await;
                let _ = sock1.flush().await;
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    drop(sock1);
                });
            }

            // Request 2: seek request — verify exact `player_time_ms == 10_000` from sidx!
            if let Ok((mut sock2, _)) = listener.accept().await {
                let mut raw = vec![0u8; 8192];
                let n = sock2.read(&mut raw).await.unwrap_or(0);
                if let Some(body_pos) = raw[..n].windows(4).position(|w| w == b"\r\n\r\n") {
                    let body = &raw[body_pos + 4..n];
                    if let Ok(req) = VideoPlaybackAbrRequest::decode(body) {
                        let ms = req.client_abr_state.and_then(|s| s.player_time_ms);
                        *seen_seek_ms_srv.lock().expect("ms") = ms;
                    }
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.yt-ump\r\nContent-Length: {}\r\n\r\n",
                    seg3_ump.len()
                );
                let _ = sock2.write_all(resp.as_bytes()).await;
                let _ = sock2.write_all(&seg3_ump).await;
                let _ = sock2.flush().await;
            }
        });

        let mut fmt = sample_video_format(401, 3840, 2160, 12_000_000);
        fmt.mime_type = "video/mp4; codecs=\"av01.0.12M.08\"".into();
        fmt.init_range = Some((0, (idx_start - 1) as u64));
        fmt.index_range = Some((idx_start as u64, idx_end));
        fmt.content_length = Some(seg1_start + 23_000_000);

        let state = SabrSessionState::new(SabrSessionConfig {
            server_abr_streaming_url: format!("http://{addr}/sabr"),
            ustreamer_config: None,
            po_token: None,
            client_version: "2.20261216.00.00".into(),
            duration_seconds: 15,
            formats: vec![fmt.clone()],
        });

        // Pre-seed the cached init+sidx segment as Shaka would have fetched on startup.
        state
            .inner
            .tracks
            .write()
            .await
            .entry(fmt.track_cache_key())
            .or_default()
            .insert_segment(SabrMediaSegment {
                header: MediaHeader {
                    header_id: Some(0),
                    video_id: None,
                    itag: Some(401),
                    lmt: None,
                    xtags: None,
                    start_range: Some(0),
                    is_init_seg: Some(true),
                    sequence_number: Some(0),
                    start_ms: Some(0),
                    duration_ms: Some(0),
                    format_id: None,
                    content_length: Some(init_hdr.len() as i64),
                    time_range: None,
                },
                data: Bytes::from(init_hdr),
            });

        let http = reqwest::Client::new();
        // Start playback at seg1 (leaves stalled stream draining in background).
        let s1 = state
            .fetch_byte_range(&http, &fmt, Some((seg1_start, Some(seg1_start + 9))), "OpenTube", None)
            .await
            .expect("seg1");
        assert_eq!(s1.bytes.as_ref(), b"FIRST_SEG!");

        // Immediately seek to seg3: must preempt stalled stream AND send exact sidx time 10_000ms.
        let t_seek = Instant::now();
        let s3 = state
            .fetch_byte_range(&http, &fmt, Some((seg3_start, Some(seg3_start + 9))), "OpenTube", None)
            .await
            .expect("seg3 seek");
        assert_eq!(s3.bytes.as_ref(), b"SEEK_HIT!!");
        assert!(
            t_seek.elapsed() < Duration::from_secs(2),
            "seek must preempt stalled stream immediately, took {:?}",
            t_seek.elapsed()
        );
        assert_eq!(*seen_seek_ms.lock().expect("ms"), Some(10_000));
        server.abort();
    }

    #[tokio::test]
    async fn video_fetch_co_fetches_audio_in_single_sabr_request() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let audio_ump = make_ump_segment(1, 251, 101, false, 1, 0, 5_000, b"AUDIO_SEG!");
        let video_ump = make_ump_segment(2, 315, 201, false, 1, 0, 5_000, b"VIDEO_SEG!");

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let requests_seen = Arc::new(AtomicUsize::new(0));
        let req_counter = Arc::clone(&requests_seen);

        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                req_counter.fetch_add(1, Ordering::SeqCst);
                let mut req_buf = [0u8; 4096];
                let _ = sock.read(&mut req_buf).await;
                let mut body = BytesMut::new();
                body.extend_from_slice(&audio_ump);
                body.extend_from_slice(&video_ump);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.yt-ump\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.flush().await;
            }
        });

        let vfmt = sample_video_format(315, 3840, 2160, 25_000_000);
        let afmt = sample_audio_format(251, 160_000);
        let state = Arc::new(SabrSessionState::new(SabrSessionConfig {
            server_abr_streaming_url: format!("http://{addr}/sabr"),
            ustreamer_config: None,
            po_token: None,
            client_version: "2.20261216.00.00".into(),
            duration_seconds: 120,
            formats: vec![vfmt.clone(), afmt.clone()],
        }));

        let http = reqwest::Client::new();
        let v_slice = state
            .fetch_byte_range(&http, &vfmt, Some((201, Some(210))), "OpenTube", None)
            .await
            .expect("video");
        assert_eq!(v_slice.bytes.as_ref(), b"VIDEO_SEG!");

        // Audio must already be cached from the same SABR response -> ZERO second HTTP POST!
        let a_slice = state
            .fetch_byte_range(&http, &afmt, Some((101, Some(110))), "OpenTube", None)
            .await
            .expect("audio");
        assert_eq!(a_slice.bytes.as_ref(), b"AUDIO_SEG!");
        assert_eq!(requests_seen.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn concurrent_four_way_startup_init_index_coalesces_without_abort_livelock() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let v_init_payload = vec![0x11u8; 201]; // covers init 0..=100 and index 101..=200
        let a_init_payload = vec![0x22u8; 101]; // covers init 0..=50 and index 51..=100
        let v_init_ump = make_ump_segment(1, 315, 0, true, 0, 0, 0, &v_init_payload);
        let a_init_ump = make_ump_segment(2, 251, 0, true, 0, 0, 0, &a_init_payload);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let requests_seen = Arc::new(AtomicUsize::new(0));
        let req_counter = Arc::clone(&requests_seen);

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let rn = req_counter.fetch_add(1, Ordering::SeqCst) + 1;
                let v_ump = v_init_ump.clone();
                let a_ump = a_init_ump.clone();
                tokio::spawn(async move {
                    let mut req_buf = [0u8; 4096];
                    let _ = sock.read(&mut req_buf).await;
                    // Small realistic TTFB so all 4 concurrent callers hit the proxy together.
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    let mut body = BytesMut::new();
                    if rn == 1 {
                        // Simulate YouTube rn=1 context + short backoff handshake (like S40wi_89Zck).
                        let ctx = SabrContextUpdate {
                            r#type: Some(5),
                            scope: Some(1),
                            value: Some(b"ctx".to_vec()),
                            send_by_default: Some(true),
                            write_policy: Some(1),
                        };
                        let pol = NextRequestPolicy {
                            target_audio_readahead_ms: None,
                            target_video_readahead_ms: None,
                            backoff_time_ms: Some(120),
                            playback_cookie: Some(b"c1".to_vec()),
                            video_id: None,
                        };
                        body.extend_from_slice(&encode_parts(&[
                            UmpPart {
                                part_type: UmpPartId::SabrContextUpdate as u32,
                                data: Bytes::from(ctx.encode_to_vec()),
                            },
                            UmpPart {
                                part_type: UmpPartId::NextRequestPolicy as u32,
                                data: Bytes::from(pol.encode_to_vec()),
                            },
                        ]));
                    } else {
                        body.extend_from_slice(&v_ump);
                        body.extend_from_slice(&a_ump);
                    }
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.yt-ump\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                    let _ = sock.flush().await;
                });
            }
        });

        let vfmt = sample_video_format(315, 3840, 2160, 25_000_000);
        let afmt = sample_audio_format(251, 160_000);
        let state = Arc::new(SabrSessionState::new(SabrSessionConfig {
            server_abr_streaming_url: format!("http://{addr}/sabr"),
            ustreamer_config: None,
            po_token: None,
            client_version: "2.20261216.00.00".into(),
            duration_seconds: 120,
            formats: vec![vfmt.clone(), afmt.clone()],
        }));

        let http = reqwest::Client::new();
        let (r_vx, r_ax, r_vi, r_ai) = tokio::join!(
            state.fetch_byte_range(&http, &vfmt, Some((101, Some(200))), "OpenTube", None),
            state.fetch_byte_range(&http, &afmt, Some((51, Some(100))), "OpenTube", None),
            state.fetch_byte_range(&http, &vfmt, Some((0, Some(100))), "OpenTube", None),
            state.fetch_byte_range(&http, &afmt, Some((0, Some(50))), "OpenTube", None),
        );

        assert_eq!(r_vx.expect("vx").bytes.len(), 100);
        assert_eq!(r_ax.expect("ax").bytes.len(), 50);
        assert_eq!(r_vi.expect("vi").bytes.len(), 101);
        assert_eq!(r_ai.expect("ai").bytes.len(), 51);
        assert!(
            requests_seen.load(Ordering::SeqCst) <= 3,
            "4-way concurrent startup should coalesce cleanly, saw {} POSTs",
            requests_seen.load(Ordering::SeqCst)
        );
        server.abort();
    }

    #[tokio::test]
    async fn concurrent_prefetch_two_and_audio_never_abort_active_video_stream() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let v0 = make_ump_segment(1, 315, 201, false, 1, 0, 6_000, b"VIDEO_SEG0");
        let v1 = make_ump_segment(2, 315, 211, false, 2, 6_000, 6_000, b"VIDEO_SEG1");
        let v2 = make_ump_segment(3, 315, 221, false, 3, 12_000, 6_000, b"VIDEO_SEG2");
        let a0 = make_ump_segment(4, 251, 101, false, 1, 0, 10_000, b"AUDIO_SEG0");

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let requests_seen = Arc::new(AtomicUsize::new(0));
        let req_counter = Arc::clone(&requests_seen);

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                req_counter.fetch_add(1, Ordering::SeqCst);
                let (v0, v1, v2, a0) = (v0.clone(), v1.clone(), v2.clone(), a0.clone());
                tokio::spawn(async move {
                    let mut req_buf = [0u8; 4096];
                    let _ = sock.read(&mut req_buf).await;
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.yt-ump\r\nTransfer-Encoding: chunked\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    for chunk in [v0, a0, v1, v2] {
                        let prefix = format!("{:x}\r\n", chunk.len());
                        let _ = sock.write_all(prefix.as_bytes()).await;
                        let _ = sock.write_all(&chunk).await;
                        let _ = sock.write_all(b"\r\n").await;
                        let _ = sock.flush().await;
                        tokio::time::sleep(Duration::from_millis(35)).await;
                    }
                    let _ = sock.write_all(b"0\r\n\r\n").await;
                    let _ = sock.flush().await;
                });
            }
        });

        let mut vfmt = sample_video_format(315, 3840, 2160, 25_000_000);
        vfmt.content_length = Some(1000);
        let mut afmt = sample_audio_format(251, 160_000);
        afmt.content_length = Some(1000);

        let state = Arc::new(SabrSessionState::new(SabrSessionConfig {
            server_abr_streaming_url: format!("http://{addr}/sabr"),
            ustreamer_config: None,
            po_token: None,
            client_version: "2.20261216.00.00".into(),
            duration_seconds: 60,
            formats: vec![vfmt.clone(), afmt.clone()],
        }));

        // Pre-seed init headers so this tests pure media prefetch concurrency.
        {
            let mut tracks = state.inner.tracks.write().await;
            tracks
                .entry(vfmt.track_cache_key())
                .or_default()
                .insert_segment(SabrMediaSegment {
                    header: MediaHeader {
                        header_id: Some(0),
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
                        content_length: Some(201),
                        time_range: None,
                    },
                    data: Bytes::from(vec![0u8; 201]),
                });
            tracks
                .entry(afmt.track_cache_key())
                .or_default()
                .insert_segment(SabrMediaSegment {
                    header: MediaHeader {
                        header_id: Some(0),
                        video_id: None,
                        itag: Some(251),
                        lmt: None,
                        xtags: None,
                        start_range: Some(0),
                        is_init_seg: Some(true),
                        sequence_number: Some(0),
                        start_ms: Some(0),
                        duration_ms: Some(0),
                        format_id: None,
                        content_length: Some(101),
                        time_range: None,
                    },
                    data: Bytes::from(vec![0u8; 101]),
                });
        }

        let http = reqwest::Client::new();
        // Fire V[0], V[1], V[2] (Shaka segmentPrefetchLimit=2) + A[0] simultaneously.
        let (r0, r1, r2, ra) = tokio::join!(
            state.fetch_byte_range(&http, &vfmt, Some((201, Some(210))), "OpenTube", None),
            state.fetch_byte_range(&http, &vfmt, Some((211, Some(220))), "OpenTube", None),
            state.fetch_byte_range(&http, &vfmt, Some((221, Some(230))), "OpenTube", None),
            state.fetch_byte_range(&http, &afmt, Some((101, Some(110))), "OpenTube", None),
        );

        assert_eq!(r0.expect("v0").bytes.as_ref(), b"VIDEO_SEG0");
        assert_eq!(r1.expect("v1").bytes.as_ref(), b"VIDEO_SEG1");
        assert_eq!(r2.expect("v2").bytes.as_ref(), b"VIDEO_SEG2");
        assert_eq!(ra.expect("a0").bytes.as_ref(), b"AUDIO_SEG0");
        assert_eq!(
            requests_seen.load(Ordering::SeqCst),
            1,
            "All 4 concurrent prefetch+audio requests must coalesce into 1 SABR POST"
        );
        server.abort();
    }
}
