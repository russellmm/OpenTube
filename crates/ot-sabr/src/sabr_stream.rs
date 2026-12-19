//! Full SABR (Server-Adaptive Bitrate) UMP streaming client and byte-range assembler.
//!
//! Serves Shaka Player's standard DASH `<SegmentBase>` HTTP Range requests directly out of
//! YouTube's SABR UMP protocol (honoring `SabrContextUpdate`, `NextRequestPolicy` backoff &
//! `playback_cookie`, `SabrRedirect`, and `StreamProtectionStatus`).

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use prost::Message;
use tokio::sync::{Mutex, RwLock};

use ot_domain::StreamFormat;

use crate::error::{Result, SabrError};
use crate::protos::{
    BufferedRange, ClientAbrState, ClientInfo, FormatId, MediaHeader, NextRequestPolicy,
    SabrContext, SabrContextUpdate, SabrError as ProtoSabrError, SabrRedirect,
    StreamProtectionStatus, StreamerContext, VideoPlaybackAbrRequest,
};
use crate::ump::{parse_parts, read_varint, UmpPartId};

/// Per-track in-memory cache ceiling (96 MiB) so long 4K sessions stay memory-bounded.
const MAX_TRACK_CACHE_BYTES: usize = 96 * 1024 * 1024;
/// Maximum cumulative `NextRequestPolicy.backoff_time_ms` sleep during one byte-range request.
const MAX_TOTAL_BACKOFF_MS: u64 = 10_000;
/// Number of transient upstream HTTP errors retried inside a single SABR byte-range fetch.
const MAX_TRANSIENT_HTTP_RETRIES: u32 = 2;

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
    fn insert_segment(&mut self, seg: SabrMediaSegment) {
        self.insert_segment_with_cap(seg, MAX_TRACK_CACHE_BYTES);
    }

    fn insert_segment_with_cap(&mut self, seg: SabrMediaSegment, max_bytes: usize) {
        let is_init = seg.header.is_init_seg == Some(true);
        let offset = if is_init {
            0
        } else {
            seg.header.start_range.unwrap_or(0).max(0) as u64
        };
        if seg.data.is_empty() {
            return;
        }
        let added = seg.data.len();
        if let Some(prev) = self.chunks.insert(
            offset,
            CachedChunk {
                bytes: seg.data,
                start_ms: seg.header.start_ms,
                duration_ms: seg.header.duration_ms,
                sequence_number: seg.header.sequence_number,
                is_init,
            },
        ) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes.len());
        }
        self.total_bytes = self.total_bytes.saturating_add(added);

        // Evict non-init chunks farthest from `offset` when exceeding cache cap.
        while self.total_bytes > max_bytes {
            let victim = self
                .chunks
                .iter()
                .filter(|(&k, c)| !c.is_init && k != offset)
                .max_by_key(|(&k, _)| k.abs_diff(offset))
                .map(|(&k, _)| k);
            let Some(k) = victim else {
                break;
            };
            if let Some(removed) = self.chunks.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
            }
        }
    }

    /// Builds a SABR `BufferedRange` summarizing the latest contiguous span of cached media
    /// segments for this track. When `max_byte_end` is `Some(limit)`, only chunks strictly ending
    /// at or before `limit` are reported so YouTube never skips an uncached target byte range.
    fn buffered_range_for(
        &self,
        format_id: FormatId,
        max_byte_end: Option<u64>,
    ) -> Option<BufferedRange> {
        // (start_ms, end_ms, start_seq, end_seq)
        let mut best_span: Option<(i64, i64, i64, i64)> = None;
        let mut cur_span: Option<(i64, i64, i64, i64)> = None;

        for (&chunk_start, chunk) in &self.chunks {
            if chunk.is_init {
                continue;
            }
            let chunk_end = chunk_start.saturating_add(chunk.bytes.len() as u64);
            if let Some(limit) = max_byte_end {
                if chunk_end > limit {
                    break;
                }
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
                Some((span_s, span_e, span_s_seq, span_e_seq))
                    if seq == span_e_seq + 1 || (seq == span_e_seq && e_ms >= span_e) =>
                {
                    cur_span = Some((span_s, span_e.max(e_ms), span_s_seq, seq));
                }
                _ => {
                    if let Some(prev) = cur_span {
                        best_span = Some(prev);
                    }
                    cur_span = Some((s_ms, e_ms, seq, seq));
                }
            }
        }

        let (start_ms, end_ms, start_seq, end_seq) = cur_span.or(best_span)?;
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
        })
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

        // Look for the nearest non-init cached chunk immediately before or after `req_start`.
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
            // If immediately contiguous with the last cached segment, ask for its end timestamp.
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
    active_video_itag: Option<u32>,
    active_audio_itag: Option<u32>,
    request_number: u32,
    measured_bandwidth_bps: i64,
}

impl SabrNetworkState {
    fn format_id_for(fmt: &StreamFormat) -> FormatId {
        FormatId {
            itag: Some(fmt.itag as i32),
            last_modified: fmt.last_modified,
            xtags: fmt.xtags.clone(),
        }
    }

    fn companion_format(&self, fmt: &StreamFormat) -> Option<&StreamFormat> {
        if fmt.has_video && !fmt.has_audio {
            self.active_audio_itag
                .and_then(|id| self.formats.iter().find(|f| f.itag == id))
                .or_else(|| self.formats.iter().find(|f| f.has_audio && !f.has_video))
        } else {
            self.active_video_itag
                .and_then(|id| self.formats.iter().find(|f| f.itag == id))
                .or_else(|| self.formats.iter().find(|f| f.has_video && !f.has_audio))
        }
    }

    fn record_throughput(&mut self, bytes: usize, elapsed: Duration) {
        if bytes < 64 * 1024 {
            return;
        }
        let elapsed_ms = elapsed.as_millis().max(1);
        let sample_bps = ((bytes as u128) * 8 * 1000 / elapsed_ms).min(500_000_000) as i64;
        if self.measured_bandwidth_bps <= 0 {
            self.measured_bandwidth_bps = sample_bps;
        } else {
            self.measured_bandwidth_bps = (self.measured_bandwidth_bps * 3 + sample_bps) / 4;
        }
    }

    /// Builds a `VideoPlaybackAbrRequest` protobuf matching YouTube's SABR wire schema,
    /// scaling viewport/bandwidth hints for 4K+ streams and attaching `buffered_ranges`.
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

        // Leave `initialization_format_ids` empty so SABR always supplies `is_init_seg=true`
        // segments (containing both initRange and indexRange) matching YouTube's web client.
        let _ = need_init;
        let initialization_format_ids = Vec::new();

        let target_res = video_fmt.and_then(|v| v.height).unwrap_or(1080) as i32;
        let viewport_h = target_res.max(1080);
        let viewport_w = video_fmt
            .and_then(|v| v.width)
            .map(|w| w as i32)
            .unwrap_or_else(|| (viewport_h * 16) / 9)
            .max(1920);

        let video_bitrate = video_fmt
            .and_then(|v| v.bitrate)
            .map(|b| b.min(i64::MAX as u64) as i64)
            .unwrap_or(0);
        let min_bw_for_res = if target_res >= 2160 {
            60_000_000
        } else if target_res >= 1440 {
            35_000_000
        } else {
            20_000_000
        };
        let bandwidth_estimate = self
            .measured_bandwidth_bps
            .max(video_bitrate.saturating_mul(3))
            .max(min_bw_for_res)
            .clamp(10_000_000, 200_000_000);

        let sabr_contexts: Vec<SabrContext> = self
            .sabr_contexts
            .iter()
            .map(|(&t, v)| SabrContext {
                r#type: Some(t),
                value: Some(v.clone()),
            })
            .collect();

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
                enabled_track_types_bitfield: Some(0),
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
            }),
        }
    }
}

/// Thread-safe per-session SABR state shared across concurrent Range requests for one video.
///
/// Track cache reads use a fast `RwLock` so cached audio/video ranges return immediately even
/// while a large 4K segment download is in flight under the network fetch `Mutex`.
#[derive(Debug)]
pub struct SabrSessionState {
    tracks: RwLock<HashMap<u32, TrackBuffer>>,
    net: Mutex<SabrNetworkState>,
}

impl SabrSessionState {
    pub fn new(config: SabrSessionConfig) -> Self {
        let default_video = config
            .formats
            .iter()
            .filter(|f| f.has_video && !f.has_audio)
            .max_by_key(|f| (f.height.unwrap_or(0), f.bitrate.unwrap_or(0)))
            .map(|f| f.itag);
        let default_audio = config
            .formats
            .iter()
            .filter(|f| f.has_audio && !f.has_video)
            .max_by_key(|f| f.bitrate.unwrap_or(0))
            .map(|f| f.itag);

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
                active_video_itag: default_video,
                active_audio_itag: default_audio,
                request_number: 0,
                measured_bandwidth_bps: 0,
            }),
        }
    }

    async fn read_cached_range(
        &self,
        itag: u32,
        req_start: u64,
        clamped_end: u64,
    ) -> Option<Bytes> {
        let guard = self.tracks.read().await;
        guard.get(&itag)?.read_range(req_start, clamped_end)
    }

    async fn collect_buffered_ranges(
        &self,
        net: &SabrNetworkState,
        target_fmt: &StreamFormat,
        req_start: u64,
    ) -> Vec<BufferedRange> {
        let guard = self.tracks.read().await;
        let mut ranges = Vec::with_capacity(2);

        // For the track currently being fetched, only report segments strictly before `req_start`
        // so YouTube does not resend earlier chunks and never skips the requested byte range.
        if let Some(track) = guard.get(&target_fmt.itag) {
            if let Some(br) =
                track.buffered_range_for(SabrNetworkState::format_id_for(target_fmt), Some(req_start))
            {
                ranges.push(br);
            }
        }

        // For the companion track (e.g. 4K video while fetching audio), report its full contiguous
        // buffered span so YouTube skips resending already-cached multi-megabyte video segments.
        if let Some(comp) = net.companion_format(target_fmt) {
            if let Some(track) = guard.get(&comp.itag) {
                if let Some(br) =
                    track.buffered_range_for(SabrNetworkState::format_id_for(comp), None)
                {
                    ranges.push(br);
                }
            }
        }

        ranges
    }

    /// Fetches a requested HTTP byte range from the SABR endpoint (with lock-free cache hits,
    /// automatic `SabrContextUpdate`, `NextRequestPolicy` backoff/`playback_cookie`, `SabrRedirect`,
    /// `BufferedRange` deduplication, transient HTTP retries, and byte-to-time seeking refinement).
    pub async fn fetch_byte_range(
        &self,
        http: &reqwest::Client,
        fmt: &StreamFormat,
        range: Option<(u64, Option<u64>)>,
        user_agent: &str,
        cookie_header: Option<&str>,
    ) -> Result<SabrByteSlice> {
        let total_len = fmt.content_length;
        let req_start = range.map(|(s, _)| s).unwrap_or(0);
        let req_end = range
            .and_then(|(_, e)| e)
            .or_else(|| total_len.map(|len| len.saturating_sub(1)))
            .unwrap_or(req_start.saturating_add(512 * 1024 - 1));
        let clamped_end = total_len
            .map(|len| req_end.min(len.saturating_sub(1)))
            .unwrap_or(req_end);

        // Fast path: serve directly from track cache without waiting on any in-flight network POST.
        if let Some(hit) = self.read_cached_range(fmt.itag, req_start, clamped_end).await {
            return Ok(SabrByteSlice {
                bytes: hit,
                start: req_start,
                total_length: total_len,
                is_partial: range.is_some(),
            });
        }

        let mut net = self.net.lock().await;
        if fmt.has_video && !fmt.has_audio {
            net.active_video_itag = Some(fmt.itag);
        } else if fmt.has_audio && !fmt.has_video {
            net.active_audio_itag = Some(fmt.itag);
        }

        // Re-check cache after acquiring the network lock: an immediately preceding SABR response
        // for the companion track often already populated the requested segment.
        if let Some(hit) = self.read_cached_range(fmt.itag, req_start, clamped_end).await {
            return Ok(SabrByteSlice {
                bytes: hit,
                start: req_start,
                total_length: total_len,
                is_partial: range.is_some(),
            });
        }

        let index_end = fmt
            .index_range
            .map(|(_, e)| e)
            .or_else(|| fmt.init_range.map(|(_, e)| e))
            .unwrap_or(2048);
        let need_init = req_start <= index_end;

        let mut target_ms = {
            let guard = self.tracks.read().await;
            guard
                .get(&fmt.itag)
                .map(|t| t.estimate_time_ms(req_start, fmt, net.duration_seconds))
                .unwrap_or_else(|| {
                    if need_init {
                        0
                    } else if let Some(cl) = total_len.filter(|&l| l > 0) {
                        ((req_start as f64 / cl as f64) * (net.duration_seconds as f64 * 1000.0))
                            .round() as i64
                    } else {
                        0
                    }
                })
        };

        let max_ms = (net.duration_seconds.max(1) * 1000).saturating_sub(500);
        let mut total_backoff_ms = 0u64;
        let mut transient_http_retries = 0u32;

        // Up to 7 SABR round-trips (covers initial pre-roll backoff + redirect + seek refinement).
        for _attempt in 0..7 {
            let buffered_ranges = self.collect_buffered_ranges(&net, fmt, req_start).await;
            let abr_req =
                net.build_request(fmt, target_ms.clamp(0, max_ms), need_init, buffered_ranges);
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
            let body = match resp.bytes().await {
                Ok(b) => b,
                Err(err) => {
                    if transient_http_retries < MAX_TRANSIENT_HTTP_RETRIES {
                        transient_http_retries += 1;
                        tokio::time::sleep(Duration::from_millis(350)).await;
                        continue;
                    }
                    return Err(err.into());
                }
            };
            net.record_throughput(body.len(), started.elapsed());

            let batch = parse_sabr_ump_response(body)?;

            for upd in batch.sabr_context_updates {
                if let (Some(t), Some(v)) = (upd.r#type, upd.value) {
                    net.sabr_contexts.insert(t, v);
                }
            }

            let mut backoff_ms = 0i32;
            if let Some(policy) = batch.next_request_policy {
                if policy.playback_cookie.is_some() {
                    net.playback_cookie = policy.playback_cookie;
                }
                if let Some(b) = policy.backoff_time_ms {
                    backoff_ms = b;
                }
            }

            if let Some(redirect) = batch.redirect_url {
                if !redirect.is_empty() {
                    net.current_url = redirect;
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

            if let Some(sps) = &batch.protection_status {
                if sps.status == Some(3) && batch.segments.is_empty() {
                    return Err(SabrError::InvalidUmp(
                        "SABR StreamProtectionStatus=3 (PO token rejected)".into(),
                    ));
                }
            }

            // Track returned segments for the target itag to refine seek timestamp if needed.
            let mut min_seg_start: Option<(u64, i64, i64, u64)> = None;
            let mut max_seg_end: Option<(u64, i64, i64, u64)> = None;
            let got_any_segments = !batch.segments.is_empty();

            let hit = {
                let mut guard = self.tracks.write().await;
                for seg in batch.segments {
                    let itag = seg
                        .header
                        .itag
                        .or_else(|| seg.header.format_id.as_ref().and_then(|f| f.itag))
                        .unwrap_or(fmt.itag as i32) as u32;
                    if itag == fmt.itag && seg.header.is_init_seg != Some(true) {
                        let s_byte = seg.header.start_range.unwrap_or(0).max(0) as u64;
                        let len = seg.data.len() as u64;
                        let e_byte = s_byte.saturating_add(len);
                        let s_ms = seg.header.start_ms.unwrap_or(target_ms);
                        let d_ms = seg.header.duration_ms.unwrap_or(5_000).max(1);
                        if min_seg_start.is_none_or(|(b, _, _, _)| s_byte < b) {
                            min_seg_start = Some((s_byte, s_ms, d_ms, len));
                        }
                        if max_seg_end.is_none_or(|(b, _, _, _)| e_byte > b) {
                            max_seg_end = Some((e_byte, s_ms + d_ms, d_ms, len));
                        }
                    }
                    guard.entry(itag).or_default().insert_segment(seg);
                }

                guard
                    .get(&fmt.itag)
                    .and_then(|track| track.read_range(req_start, clamped_end))
            };

            if let Some(hit) = hit {
                return Ok(SabrByteSlice {
                    bytes: hit,
                    start: req_start,
                    total_length: total_len,
                    is_partial: range.is_some(),
                });
            }

            if !got_any_segments && backoff_ms > 0 {
                let remaining = MAX_TOTAL_BACKOFF_MS.saturating_sub(total_backoff_ms);
                if remaining > 0 {
                    let wait = (backoff_ms as u64).clamp(100, 4_000).min(remaining);
                    total_backoff_ms += wait;
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                }
                continue;
            }

            // Refine `target_ms` using the exact byte/time mapping of segments just returned.
            if let Some((min_b, min_ms, dur_ms, len)) = min_seg_start {
                if req_start < min_b {
                    let bpm = (len.max(1) as f64) / (dur_ms as f64);
                    let step = (((min_b - req_start) as f64) / bpm).round() as i64;
                    target_ms = (min_ms - step.max(dur_ms)).clamp(0, max_ms);
                    continue;
                }
            }
            if let Some((max_b, next_ms, dur_ms, len)) = max_seg_end {
                if req_start >= max_b {
                    let bpm = (len.max(1) as f64) / (dur_ms as f64);
                    let step = (((req_start - max_b) as f64) / bpm).round() as i64;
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
            Some(UmpPartId::SabrContextUpdate) => {
                if let Ok(upd) = SabrContextUpdate::decode(part.data.as_ref()) {
                    batch.sabr_context_updates.push(upd);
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
            backoff_time_ms: Some(4000),
            playback_cookie: Some(b"cookie-123".to_vec()),
            video_id: Some("vid12345678".into()),
        };

        let ctx_upd = SabrContextUpdate {
            r#type: Some(5),
            value: Some(b"ctx-bytes".to_vec()),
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
        }
    }

    #[test]
    fn builds_4k_scaled_viewport_and_bandwidth_hints() {
        let fmt_4k = sample_video_format(315, 3840, 2160, 25_000_000);
        let state = SabrSessionState::new(SabrSessionConfig {
            server_abr_streaming_url: "https://example.invalid/sabr".into(),
            ustreamer_config: None,
            po_token: None,
            client_version: "2.20261216.00.00".into(),
            duration_seconds: 300,
            formats: vec![fmt_4k.clone()],
        });

        let net = state.net.try_lock().expect("net lock");
        let req = net.build_request(&fmt_4k, 10_000, false, Vec::new());
        let abr = req.client_abr_state.expect("abr state");
        assert_eq!(abr.client_viewport_width, Some(3840));
        assert_eq!(abr.client_viewport_height, Some(2160));
        assert_eq!(abr.last_manual_selected_resolution, Some(2160));
        assert!(abr.bandwidth_estimate.unwrap_or(0) >= 75_000_000);
    }

    #[test]
    fn track_buffer_reports_buffered_range_and_evicts_far_chunks() {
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
                    start_ms: Some(start_ms),
                    duration_ms: Some(5_000),
                    format_id: None,
                    content_length: Some(len as i64),
                },
                data: Bytes::from(vec![0xAB; len]),
            }
        };

        tb.insert_segment_with_cap(make_seg(0, 0, 0, 100, true), 500);
        tb.insert_segment_with_cap(make_seg(100, 1, 0, 150, false), 500);
        tb.insert_segment_with_cap(make_seg(250, 2, 5_000, 150, false), 500);

        let fid = FormatId {
            itag: Some(315),
            last_modified: None,
            xtags: None,
        };
        let full = tb
            .buffered_range_for(fid.clone(), None)
            .expect("full buffered range");
        assert_eq!(full.start_time_ms, Some(0));
        assert_eq!(full.duration_ms, Some(10_000));
        assert_eq!(full.start_segment_index, Some(1));
        assert_eq!(full.end_segment_index, Some(2));

        // Capping at req_start=250 must only report segment 1, never segment 2.
        let before = tb
            .buffered_range_for(fid, Some(250))
            .expect("before range");
        assert_eq!(before.start_segment_index, Some(1));
        assert_eq!(before.end_segment_index, Some(1));

        // Inserting another 200-byte chunk exceeds 500-byte cap -> evicts farthest non-init chunk
        // (offset 100) while preserving init segment (offset 0).
        tb.insert_segment_with_cap(make_seg(400, 3, 10_000, 200, false), 500);
        assert!(tb.read_range(0, 99).is_some());
        assert!(tb.read_range(100, 149).is_none());
        assert!(tb.read_range(400, 599).is_some());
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

        state.tracks.write().await.entry(315).or_default().insert_segment(
            SabrMediaSegment {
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
                },
                data: Bytes::from_static(b"hello"),
            },
        );

        // Hold the network lock to simulate an in-flight 4K download.
        let _in_flight_guard = state.net.lock().await;
        let http = reqwest::Client::new();
        let slice = state
            .fetch_byte_range(&http, &fmt, Some((0, Some(4))), "OpenTube", None)
            .await
            .expect("cache hit must not block on network lock");
        assert_eq!(slice.bytes.as_ref(), b"hello");
    }
}
