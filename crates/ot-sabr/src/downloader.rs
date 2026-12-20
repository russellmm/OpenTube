//! Sequential disk-backed SABR UMP track downloader (full video or time-bounded clip).
//!
//! Streams selected video and/or audio formats directly to temporary `.part` files on disk
//! using YouTube's SABR UMP protocol (honoring `SabrContextUpdate`, `NextRequestPolicy`,
//! `playback_cookie`, `SabrRedirect`, and `StreamProtectionStatus`) with bounded RAM usage,
//! real-time progress callbacks, and cooperative cancellation.

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use prost::Message;

use ot_domain::StreamFormat;

use crate::error::{Result, SabrError};
use crate::protos::{
    BufferedRange, ClientAbrState, ClientInfo, FormatId, SabrContext, StreamerContext, TimeRange,
    VideoPlaybackAbrRequest,
};
use crate::sabr_stream::{parse_sabr_ump_response, SabrMediaSegment, SabrSessionConfig};

/// Progress update emitted during a SABR or direct HTTP track download.
#[derive(Debug, Clone, Copy)]
pub struct DownloadProgressTick {
    pub bytes_downloaded: u64,
    pub total_bytes: Option<u64>,
}

/// Optional target tracks to download in a single SABR session.
#[derive(Debug, Clone)]
pub struct SabrDownloadSpec<'a> {
    pub video: Option<(&'a StreamFormat, &'a Path)>,
    pub audio: (&'a StreamFormat, &'a Path),
    /// Optional `(start_ms, end_ms)` clip window. When set, SABR fetches only the init
    /// segment and media segments overlapping `[start_ms - pre_roll, end_ms + post_roll]`.
    pub clip_ms: Option<(i64, i64)>,
    pub user_agent: &'a str,
    pub cookie_header: Option<&'a str>,
}

#[derive(Debug, Clone, Copy)]
struct SegmentAnchor {
    end_byte: u64,
    start_ms: i64,
    duration_ms: i64,
    seq: i32,
}

struct DiskTrackWriter {
    fmt: StreamFormat,
    file: File,
    has_init: bool,
    init_end: u64,
    /// Sorted, merged half-open byte intervals `[start, end)` written to disk.
    ranges: Vec<(u64, u64)>,
    /// Media (non-init) segment anchors keyed by starting byte offset.
    segments: BTreeMap<u64, SegmentAnchor>,
}

impl DiskTrackWriter {
    fn create(fmt: StreamFormat, path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .read(true)
            .truncate(true)
            .open(path)?;
        Ok(Self {
            fmt,
            file,
            has_init: false,
            init_end: 0,
            ranges: Vec::new(),
            segments: BTreeMap::new(),
        })
    }

    fn record_range(&mut self, start: u64, end: u64) -> u64 {
        if end <= start {
            return 0;
        }
        let before = self.bytes_written();
        self.ranges.push((start, end));
        self.ranges.sort_unstable_by_key(|&(s, _)| s);
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.ranges.len());
        for (s, e) in self.ranges.drain(..) {
            if let Some(last) = merged.last_mut() {
                if s <= last.1 {
                    if e > last.1 {
                        last.1 = e;
                    }
                    continue;
                }
            }
            merged.push((s, e));
        }
        self.ranges = merged;
        self.bytes_written().saturating_sub(before)
    }

    fn write_segment(&mut self, seg: &SabrMediaSegment, fallback_time_ms: i64) -> Result<u64> {
        if seg.data.is_empty() {
            return Ok(0);
        }
        let is_init = seg.header.is_init_seg == Some(true);
        let offset = if is_init {
            0
        } else {
            seg.header.start_range.unwrap_or(0).max(0) as u64
        };
        let end = offset.saturating_add(seg.data.len() as u64);

        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(&seg.data)?;

        let added = self.record_range(offset, end);
        if is_init {
            self.has_init = true;
            if end > self.init_end {
                self.init_end = end;
            }
        } else {
            let start_ms = seg
                .header
                .effective_start_ms()
                .unwrap_or(fallback_time_ms)
                .max(0);
            let duration_ms = seg.header.effective_duration_ms().unwrap_or(5_000).max(1);
            let seq = seg.header.sequence_number.unwrap_or(1).max(1) as i32;
            self.segments.insert(
                offset,
                SegmentAnchor {
                    end_byte: end,
                    start_ms,
                    duration_ms,
                    seq,
                },
            );
        }
        Ok(added)
    }

    fn bytes_written(&self) -> u64 {
        self.ranges.iter().map(|&(s, e)| e.saturating_sub(s)).sum()
    }

    fn contiguous_prefix_end(&self) -> u64 {
        match self.ranges.first() {
            Some(&(0, end)) => end,
            _ => 0,
        }
    }

    fn is_complete(&self) -> bool {
        if !self.has_init {
            return false;
        }
        match self.fmt.content_length {
            Some(total) if total > 0 => self.contiguous_prefix_end() >= total,
            _ => false,
        }
    }

    fn is_nearly_complete(&self) -> bool {
        if !self.has_init {
            return false;
        }
        match self.fmt.content_length {
            Some(total) if total > 0 => {
                let prefix = self.contiguous_prefix_end();
                prefix.saturating_add(4096) >= total || (prefix as f64 / total as f64) >= 0.9975
            }
            _ => self.bytes_written() > self.init_end,
        }
    }

    /// Computes `(next_time_ms, buffered_range)` covering the contiguous prefix from byte 0.
    fn contiguous_progress(&self) -> (i64, Option<BufferedRange>) {
        if !self.has_init {
            return (0, None);
        }
        let prefix_end = self.contiguous_prefix_end();
        let mut covered_ms = 0i64;
        let mut covered_seq = 0i32;

        for (&start_byte, anchor) in &self.segments {
            if start_byte < prefix_end && anchor.end_byte <= prefix_end {
                let end_ms = anchor.start_ms.saturating_add(anchor.duration_ms);
                if end_ms > covered_ms {
                    covered_ms = end_ms;
                }
                if anchor.seq > covered_seq {
                    covered_seq = anchor.seq;
                }
            } else if start_byte >= prefix_end {
                break;
            }
        }

        if covered_ms > 0 && covered_seq > 0 {
            let br = BufferedRange {
                format_id: Some(format_id_for(&self.fmt)),
                start_time_ms: Some(0),
                duration_ms: Some(covered_ms),
                start_segment_index: Some(1),
                end_segment_index: Some(covered_seq),
                time_range: Some(TimeRange {
                    start_ticks: Some(0),
                    duration_ticks: Some(covered_ms),
                    timescale: Some(1000),
                }),
            };
            (covered_ms, Some(br))
        } else {
            (0, None)
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.file.flush()?;
        Ok(())
    }
}

/// Strips top-level ISOBMFF `sidx` boxes from an fMP4 init segment so FFmpeg reads
/// partial clipped `moof+mdat` streams linearly without stale full-file byte offsets.
/// Non-MP4 headers (e.g. WebM/EBML) are returned unmodified.
pub fn strip_mp4_sidx_boxes(init_bytes: &[u8]) -> Vec<u8> {
    if init_bytes.len() < 8 {
        return init_bytes.to_vec();
    }
    // Check if data begins with an ISO BMFF box (`ftyp`, `styp`, `moov`, `sidx`, `free`).
    let first_fourcc = &init_bytes[4..8];
    let looks_isobmff = matches!(
        first_fourcc,
        b"ftyp" | b"styp" | b"moov" | b"sidx" | b"free"
    );
    if !looks_isobmff {
        return init_bytes.to_vec();
    }

    let mut out = Vec::with_capacity(init_bytes.len());
    let mut pos = 0usize;
    while pos + 8 <= init_bytes.len() {
        let size32 = u32::from_be_bytes([
            init_bytes[pos],
            init_bytes[pos + 1],
            init_bytes[pos + 2],
            init_bytes[pos + 3],
        ]) as usize;
        let fourcc = &init_bytes[pos + 4..pos + 8];
        let box_size = if size32 == 1 && pos + 16 <= init_bytes.len() {
            u64::from_be_bytes([
                init_bytes[pos + 8],
                init_bytes[pos + 9],
                init_bytes[pos + 10],
                init_bytes[pos + 11],
                init_bytes[pos + 12],
                init_bytes[pos + 13],
                init_bytes[pos + 14],
                init_bytes[pos + 15],
            ]) as usize
        } else if size32 == 0 {
            init_bytes.len() - pos
        } else {
            size32
        };

        if box_size < 8 || pos.saturating_add(box_size) > init_bytes.len() {
            // Unexpected trailing bytes; preserve as-is so we never corrupt the header.
            out.extend_from_slice(&init_bytes[pos..]);
            break;
        }
        if fourcc != b"sidx" {
            out.extend_from_slice(&init_bytes[pos..pos + box_size]);
        }
        pos += box_size;
    }

    if out.is_empty() {
        init_bytes.to_vec()
    } else {
        out
    }
}

#[derive(Debug, Clone, Copy)]
struct SpoolSegRef {
    spool_offset: u64,
    len: usize,
    duration_ms: i64,
    seq: i32,
}

/// Disk-spooled track collector for time-bounded SABR clip downloads.
/// Writes media segments sequentially to a temporary spool file and reassembles them
/// in ascending `start_ms` order right after the stripped init segment.
struct ClipTrackSpooler {
    fmt: StreamFormat,
    dest_path: PathBuf,
    spool_path: PathBuf,
    spool_file: File,
    spool_cursor: u64,
    init_bytes: Option<Vec<u8>>,
    /// Media segments keyed by `start_ms`.
    segments: BTreeMap<i64, SpoolSegRef>,
    bytes_collected: u64,
    clip_start_ms: i64,
    win_start_ms: i64,
    win_end_ms: i64,
    duration_ms: i64,
}

impl ClipTrackSpooler {
    fn create(
        fmt: StreamFormat,
        dest_path: &Path,
        clip_start_ms: i64,
        clip_end_ms: i64,
        duration_ms: i64,
    ) -> Result<Self> {
        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let spool_path = dest_path.with_extension("spool");
        let spool_file = OpenOptions::new()
            .create(true)
            .write(true)
            .read(true)
            .truncate(true)
            .open(&spool_path)?;

        let win_start_ms = clip_start_ms.saturating_sub(10_000).max(0);
        let win_end_ms = clip_end_ms.saturating_add(3_000).min(duration_ms.max(1));

        Ok(Self {
            fmt,
            dest_path: dest_path.to_path_buf(),
            spool_path,
            spool_file,
            spool_cursor: 0,
            init_bytes: None,
            segments: BTreeMap::new(),
            bytes_collected: 0,
            clip_start_ms,
            win_start_ms,
            win_end_ms,
            duration_ms: duration_ms.max(1),
        })
    }

    fn has_init(&self) -> bool {
        self.init_bytes.is_some()
    }

    fn write_segment(&mut self, seg: &SabrMediaSegment, fallback_time_ms: i64) -> Result<u64> {
        if seg.data.is_empty() {
            return Ok(0);
        }
        if seg.header.is_init_seg == Some(true) {
            if self.init_bytes.is_none() {
                let len = seg.data.len() as u64;
                self.init_bytes = Some(seg.data.to_vec());
                self.bytes_collected = self.bytes_collected.saturating_add(len);
                return Ok(len);
            }
            return Ok(0);
        }

        let start_ms = seg.header.start_ms.unwrap_or(fallback_time_ms).max(0);
        let duration_ms = seg.header.duration_ms.unwrap_or(5_000).max(1);
        let seq = seg.header.sequence_number.unwrap_or(1).max(1) as i32;

        // Ignore already-stored timestamps (duplicate delivery).
        if self.segments.contains_key(&start_ms) {
            return Ok(0);
        }
        // Ignore segments completely outside our generous clip envelope.
        let seg_end_ms = start_ms.saturating_add(duration_ms);
        if seg_end_ms < self.win_start_ms.saturating_sub(10_000)
            || start_ms > self.win_end_ms.saturating_add(10_000)
        {
            return Ok(0);
        }

        let offset = self.spool_cursor;
        self.spool_file.seek(SeekFrom::Start(offset))?;
        self.spool_file.write_all(&seg.data)?;
        let len = seg.data.len();
        self.spool_cursor = self.spool_cursor.saturating_add(len as u64);
        self.segments.insert(
            start_ms,
            SpoolSegRef {
                spool_offset: offset,
                len,
                duration_ms,
                seq,
            },
        );
        self.bytes_collected = self.bytes_collected.saturating_add(len as u64);
        Ok(len as u64)
    }

    /// Returns `(anchor_start_ms, covered_end_ms, anchor_seq, covered_seq)` for the contiguous
    /// run of segments starting at or immediately before `clip_start_ms`.
    fn contiguous_clip_span(&self) -> Option<(i64, i64, i32, i32)> {
        // Find the latest segment whose `start_ms <= clip_start_ms` (covers Mark In keyframe).
        // Only allow a small positive slack when Mark In is right at the start of the video.
        let anchor_limit = if self.clip_start_ms <= 500 {
            self.clip_start_ms.saturating_add(500)
        } else {
            self.clip_start_ms
        };
        let anchor_key = self
            .segments
            .range(..=anchor_limit)
            .next_back()
            .map(|(&k, _)| k)?;

        let mut iter = self.segments.range(anchor_key..);
        let (&first_ms, first_ref) = iter.next()?;
        let mut covered_end = first_ms.saturating_add(first_ref.duration_ms);
        let mut end_seq = first_ref.seq;

        for (&seg_ms, seg_ref) in iter {
            // Allow <=1.5s rounding jitter between adjacent YouTube segment timestamps.
            if seg_ms <= covered_end.saturating_add(1_500) {
                let candidate_end = seg_ms.saturating_add(seg_ref.duration_ms);
                if candidate_end > covered_end {
                    covered_end = candidate_end;
                }
                if seg_ref.seq > end_seq {
                    end_seq = seg_ref.seq;
                }
            } else {
                break;
            }
        }

        Some((first_ms, covered_end, first_ref.seq, end_seq))
    }

    fn is_complete(&self) -> bool {
        if !self.has_init() {
            return false;
        }
        let Some((_, covered_end, _, _)) = self.contiguous_clip_span() else {
            return false;
        };
        covered_end >= self.win_end_ms || covered_end >= self.duration_ms.saturating_sub(1_500)
    }

    fn is_nearly_complete(&self) -> bool {
        if !self.has_init() {
            return false;
        }
        let Some((_, covered_end, _, _)) = self.contiguous_clip_span() else {
            return false;
        };
        // At least reached clip_end_ms (minus tiny end-of-video tolerance).
        let min_needed = self.win_end_ms.saturating_sub(3_500);
        covered_end >= min_needed
    }

    fn next_request(&self) -> (i64, Option<BufferedRange>) {
        if !self.has_init() || self.segments.is_empty() {
            return (self.win_start_ms, None);
        }

        if let Some((anchor_ms, covered_end, anchor_seq, end_seq)) = self.contiguous_clip_span() {
            let dur_ms = covered_end.saturating_sub(anchor_ms).max(1);
            let br = BufferedRange {
                format_id: Some(format_id_for(&self.fmt)),
                start_time_ms: Some(anchor_ms),
                duration_ms: Some(dur_ms),
                start_segment_index: Some(anchor_seq),
                end_segment_index: Some(end_seq),
                time_range: Some(TimeRange {
                    start_ticks: Some(anchor_ms),
                    duration_ticks: Some(dur_ms),
                    timescale: Some(1000),
                }),
            };
            (covered_end, Some(br))
        } else {
            // We got segments after `clip_start_ms` but not at/before it yet — step back.
            let earliest = self
                .segments
                .keys()
                .next()
                .copied()
                .unwrap_or(self.clip_start_ms);
            let step_back = earliest.saturating_sub(5_000).max(0);
            (step_back, None)
        }
    }

    fn finalize(&mut self) -> Result<()> {
        self.spool_file.flush()?;
        let init = self
            .init_bytes
            .as_deref()
            .ok_or_else(|| SabrError::InvalidUmp("Clip download missing init segment".into()))?;
        let cleaned_init = strip_mp4_sidx_boxes(init);

        let mut out = File::create(&self.dest_path)?;
        out.write_all(&cleaned_init)?;

        // Write only the contiguous chain containing the clip anchor (preventing orphan pre/post-gap
        // segments from creating timeline discontinuities inside the temp muxed window).
        let mut selected: Vec<SpoolSegRef> = Vec::new();
        if let Some((anchor_ms, _, _, _)) = self.contiguous_clip_span() {
            // Walk backward from anchor while segments connect contiguously (keeps extra pre-roll).
            let mut chain_start = anchor_ms;
            let mut prev_entries: Vec<(i64, SpoolSegRef)> =
                self.segments.range(..anchor_ms).map(|(&k, &v)| (k, v)).collect();
            prev_entries.reverse();
            for (seg_ms, seg_ref) in prev_entries {
                let seg_end = seg_ms.saturating_add(seg_ref.duration_ms);
                if chain_start <= seg_end.saturating_add(1_500) {
                    chain_start = seg_ms;
                } else {
                    break;
                }
            }
            // Walk forward from chain_start while contiguous.
            let mut iter = self.segments.range(chain_start..);
            if let Some((&first_ms, &first_ref)) = iter.next() {
                let mut covered_end = first_ms.saturating_add(first_ref.duration_ms);
                selected.push(first_ref);
                for (&seg_ms, &seg_ref) in iter {
                    if seg_ms <= covered_end.saturating_add(1_500) {
                        let candidate_end = seg_ms.saturating_add(seg_ref.duration_ms);
                        if candidate_end > covered_end {
                            covered_end = candidate_end;
                        }
                        selected.push(seg_ref);
                    } else {
                        break;
                    }
                }
            }
        }
        if selected.is_empty() {
            selected.extend(self.segments.values().copied());
        }

        let mut buf = Vec::new();
        for seg_ref in selected {
            buf.resize(seg_ref.len, 0);
            self.spool_file.seek(SeekFrom::Start(seg_ref.spool_offset))?;
            self.spool_file.read_exact(&mut buf)?;
            out.write_all(&buf)?;
        }
        out.flush()?;
        Ok(())
    }
}

impl Drop for ClipTrackSpooler {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.spool_path);
    }
}

fn format_id_for(fmt: &StreamFormat) -> FormatId {
    FormatId {
        itag: Some(fmt.itag as i32),
        last_modified: fmt.last_modified,
        xtags: fmt.xtags.clone(),
    }
}

async fn cancellable_sleep(ms: u64, cancel: &AtomicBool) -> Result<()> {
    let mut remaining = ms;
    while remaining > 0 {
        if cancel.load(Ordering::Relaxed) {
            return Err(SabrError::InvalidUmp("Download cancelled".into()));
        }
        let step = remaining.min(100);
        tokio::time::sleep(Duration::from_millis(step)).await;
        remaining -= step;
    }
    Ok(())
}

/// Downloads the requested video (optional) and audio tracks sequentially to disk via SABR UMP.
/// When `spec.clip_ms` is `Some((start_ms, end_ms))`, only segments covering the clip window
/// are fetched and reassembled cleanly after a `sidx`-stripped init segment.
pub async fn download_sabr_tracks<F>(
    http: &reqwest::Client,
    config: &SabrSessionConfig,
    spec: SabrDownloadSpec<'_>,
    cancel: &AtomicBool,
    on_progress: F,
) -> Result<()>
where
    F: FnMut(DownloadProgressTick),
{
    if let Some((clip_start_ms, clip_end_ms)) = spec.clip_ms {
        return download_sabr_clip_tracks(
            http,
            config,
            spec,
            clip_start_ms,
            clip_end_ms,
            cancel,
            on_progress,
        )
        .await;
    }

    download_sabr_full_tracks(http, config, spec, cancel, on_progress).await
}

async fn download_sabr_full_tracks<F>(
    http: &reqwest::Client,
    config: &SabrSessionConfig,
    spec: SabrDownloadSpec<'_>,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(DownloadProgressTick),
{
    let mut video_writer = match spec.video {
        Some((vfmt, vpath)) => Some(DiskTrackWriter::create(vfmt.clone(), vpath)?),
        None => None,
    };
    let mut audio_writer = DiskTrackWriter::create(spec.audio.0.clone(), spec.audio.1)?;

    let total_bytes: Option<u64> = match (&video_writer, audio_writer.fmt.content_length) {
        (Some(vw), Some(al)) => vw.fmt.content_length.map(|vl| vl.saturating_add(al)),
        (None, Some(al)) => Some(al),
        _ => None,
    };

    let mut current_url = config.server_abr_streaming_url.clone();
    let client_version = if config.client_version.is_empty() {
        "2.20261216.00.00".to_string()
    } else {
        config.client_version.clone()
    };
    let duration_ms = config.duration_seconds.max(1).saturating_mul(1000);
    let mut playback_cookie: Option<Vec<u8>> = None;
    let mut sabr_contexts: HashMap<i32, Vec<u8>> = HashMap::new();
    let mut request_number: u32 = 0;

    let mut empty_rounds: u32 = 0;
    let mut stall_nudge_ms: i64 = 0;
    let mut transient_errors: u32 = 0;

    on_progress(DownloadProgressTick {
        bytes_downloaded: 0,
        total_bytes,
    });

    for _iter in 0..10_000 {
        if cancel.load(Ordering::Relaxed) {
            return Err(SabrError::InvalidUmp("Download cancelled".into()));
        }

        let video_done = video_writer
            .as_ref()
            .map(|w| w.is_complete())
            .unwrap_or(true);
        let audio_done = audio_writer.is_complete();
        if video_done && audio_done {
            break;
        }

        let (v_ms, v_br) = video_writer
            .as_ref()
            .map(|w| w.contiguous_progress())
            .unwrap_or((duration_ms, None));
        let (a_ms, a_br) = audio_writer.contiguous_progress();

        let base_time_ms = match (video_done, audio_done) {
            (false, false) => v_ms.min(a_ms),
            (false, true) => v_ms,
            (true, false) => a_ms,
            (true, true) => break,
        };
        let player_time_ms = base_time_ms
            .saturating_add(stall_nudge_ms)
            .clamp(0, duration_ms.saturating_sub(250));

        let track_bitfield = match (video_writer.is_some(), video_done, audio_done) {
            (false, _, _) => 1,
            (true, false, true) => 2,
            (true, true, false) => 1,
            (true, false, false) => 0,
            (true, true, true) => break,
        };

        let mut init_ids = Vec::new();
        if audio_writer.has_init {
            init_ids.push(format_id_for(&audio_writer.fmt));
        }
        if let Some(vw) = &video_writer {
            if vw.has_init {
                init_ids.push(format_id_for(&vw.fmt));
            }
        }

        let mut buffered_ranges = Vec::new();
        if stall_nudge_ms == 0 {
            if let Some(br) = a_br {
                buffered_ranges.push(br);
            }
            if let Some(br) = v_br {
                buffered_ranges.push(br);
            }
        }

        let selected_audio_format_ids = vec![format_id_for(&audio_writer.fmt)];
        let selected_video_format_ids = video_writer
            .as_ref()
            .map(|vw| vec![format_id_for(&vw.fmt)])
            .unwrap_or_default();

        let target_res = video_writer
            .as_ref()
            .and_then(|vw| vw.fmt.height)
            .unwrap_or(1080) as i32;

        let contexts: Vec<SabrContext> = sabr_contexts
            .iter()
            .map(|(&t, v)| SabrContext {
                r#type: Some(t),
                value: Some(v.clone()),
            })
            .collect();

        let abr_req = VideoPlaybackAbrRequest {
            client_abr_state: Some(ClientAbrState {
                time_since_last_manual_format_selection_ms: Some(0),
                last_manual_selected_resolution: Some(target_res),
                client_viewport_width: Some(3840),
                client_viewport_height: Some(2160),
                sticky_resolution: Some(target_res),
                bandwidth_estimate: Some(50_000_000),
                player_time_ms: Some(player_time_ms),
                playback_rate: Some(1.0),
                enabled_track_types_bitfield: Some(track_bitfield),
            }),
            initialization_format_ids: init_ids,
            buffered_ranges,
            video_playback_ustreamer_config: config.ustreamer_config.clone(),
            selected_audio_format_ids,
            selected_video_format_ids,
            streamer_context: Some(StreamerContext {
                client_info: Some(ClientInfo {
                    client_name: Some(1),
                    client_version: Some(client_version.clone()),
                }),
                po_token: config.po_token.clone(),
                playback_cookie: playback_cookie.clone(),
                sabr_contexts: contexts,
                unsent_sabr_contexts: Vec::new(),
            }),
        };

        let encoded = abr_req.encode_to_vec();
        request_number = request_number.saturating_add(1);

        let url = if current_url.contains('?') {
            format!("{current_url}&rn={request_number}")
        } else {
            format!("{current_url}?rn={request_number}")
        };

        let mut req_builder = http
            .post(&url)
            .header(reqwest::header::USER_AGENT, spec.user_agent)
            .header(reqwest::header::CONTENT_TYPE, "application/x-protobuf")
            .header(reqwest::header::ACCEPT, "application/vnd.yt-ump")
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
            .header(reqwest::header::ORIGIN, "https://www.youtube.com")
            .header(reqwest::header::REFERER, "https://www.youtube.com/")
            .body(encoded);

        if let Some(cookie) = spec.cookie_header {
            req_builder = req_builder.header(reqwest::header::COOKIE, cookie);
        }

        let resp = match req_builder.send().await {
            Ok(r) => r,
            Err(_) if transient_errors < 4 => {
                transient_errors += 1;
                cancellable_sleep(600 * transient_errors as u64, cancel).await?;
                continue;
            }
            Err(e) => return Err(e.into()),
        };

        if !resp.status().is_success() {
            if (resp.status().is_server_error() || resp.status().as_u16() == 429)
                && transient_errors < 4
            {
                transient_errors += 1;
                cancellable_sleep(1000 * transient_errors as u64, cancel).await?;
                continue;
            }
            return Err(SabrError::InvalidUmp(format!(
                "SABR upstream returned HTTP {}",
                resp.status()
            )));
        }

        let body = resp.bytes().await?;
        transient_errors = 0;
        let batch = parse_sabr_ump_response(body)?;

        for upd in batch.sabr_context_updates {
            if let (Some(t), Some(v)) = (upd.r#type, upd.value) {
                sabr_contexts.insert(t, v);
            }
        }

        let mut backoff_ms = 0i32;
        if let Some(policy) = batch.next_request_policy {
            if policy.playback_cookie.is_some() {
                playback_cookie = policy.playback_cookie;
            }
            if let Some(b) = policy.backoff_time_ms {
                backoff_ms = b;
            }
        }

        let mut redirected = false;
        if let Some(redirect) = batch.redirect_url {
            if !redirect.is_empty() {
                current_url = redirect;
                redirected = true;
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

        let mut bytes_added_this_round = 0u64;
        for seg in &batch.segments {
            let itag = seg
                .header
                .itag
                .or_else(|| seg.header.format_id.as_ref().and_then(|f| f.itag))
                .unwrap_or(-1) as u32;

            if itag == audio_writer.fmt.itag {
                bytes_added_this_round += audio_writer.write_segment(seg, player_time_ms)?;
            } else if let Some(vw) = &mut video_writer {
                if itag == vw.fmt.itag {
                    bytes_added_this_round += vw.write_segment(seg, player_time_ms)?;
                }
            }
        }

        let total_written = audio_writer.bytes_written()
            + video_writer.as_ref().map(|w| w.bytes_written()).unwrap_or(0);

        if bytes_added_this_round > 0 {
            empty_rounds = 0;
            stall_nudge_ms = 0;
            on_progress(DownloadProgressTick {
                bytes_downloaded: total_written,
                total_bytes,
            });
            continue;
        }

        if redirected && batch.segments.is_empty() {
            continue;
        }

        if backoff_ms > 0 {
            let wait = (backoff_ms as u64).clamp(100, 6_500);
            cancellable_sleep(wait, cancel).await?;
            continue;
        }

        let v_near = video_writer
            .as_ref()
            .map(|w| w.is_nearly_complete())
            .unwrap_or(true);
        let a_near = audio_writer.is_nearly_complete();
        if v_near && a_near && empty_rounds >= 2 {
            break;
        }

        empty_rounds += 1;
        if empty_rounds >= 6 {
            if v_near && a_near {
                break;
            }
            return Err(SabrError::InvalidUmp(
                "SABR download stalled before reaching end of stream".into(),
            ));
        }

        stall_nudge_ms = (empty_rounds as i64) * 2_000;
        cancellable_sleep(250, cancel).await?;
    }

    audio_writer.flush()?;
    if let Some(vw) = &mut video_writer {
        vw.flush()?;
    }

    let final_bytes = audio_writer.bytes_written()
        + video_writer.as_ref().map(|w| w.bytes_written()).unwrap_or(0);
    on_progress(DownloadProgressTick {
        bytes_downloaded: final_bytes,
        total_bytes: total_bytes.or(Some(final_bytes)),
    });

    Ok(())
}

async fn download_sabr_clip_tracks<F>(
    http: &reqwest::Client,
    config: &SabrSessionConfig,
    spec: SabrDownloadSpec<'_>,
    clip_start_ms: i64,
    clip_end_ms: i64,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(DownloadProgressTick),
{
    let duration_ms = config.duration_seconds.max(1).saturating_mul(1000);
    let mut video_spool = match spec.video {
        Some((vfmt, vpath)) => Some(ClipTrackSpooler::create(
            vfmt.clone(),
            vpath,
            clip_start_ms,
            clip_end_ms,
            duration_ms,
        )?),
        None => None,
    };
    let mut audio_spool = ClipTrackSpooler::create(
        spec.audio.0.clone(),
        spec.audio.1,
        clip_start_ms,
        clip_end_ms,
        duration_ms,
    )?;

    // Estimate clip byte size proportionally from full format sizes.
    let full_total: Option<u64> = match (&video_spool, audio_spool.fmt.content_length) {
        (Some(vs), Some(al)) => vs.fmt.content_length.map(|vl| vl.saturating_add(al)),
        (None, Some(al)) => Some(al),
        _ => None,
    };
    let clip_span_ms = (clip_end_ms.saturating_sub(clip_start_ms) + 9_000).clamp(1_000, duration_ms);
    let est_clip_bytes = full_total.map(|tot| {
        ((tot as f64) * (clip_span_ms as f64 / duration_ms as f64)).round().max(1.0) as u64
    });

    let mut current_url = config.server_abr_streaming_url.clone();
    let client_version = if config.client_version.is_empty() {
        "2.20261216.00.00".to_string()
    } else {
        config.client_version.clone()
    };
    let mut playback_cookie: Option<Vec<u8>> = None;
    let mut sabr_contexts: HashMap<i32, Vec<u8>> = HashMap::new();
    let mut request_number: u32 = 0;

    let mut empty_rounds: u32 = 0;
    let mut stall_nudge_ms: i64 = 0;
    let mut transient_errors: u32 = 0;

    on_progress(DownloadProgressTick {
        bytes_downloaded: 0,
        total_bytes: est_clip_bytes,
    });

    for _iter in 0..4_000 {
        if cancel.load(Ordering::Relaxed) {
            return Err(SabrError::InvalidUmp("Download cancelled".into()));
        }

        let video_done = video_spool
            .as_ref()
            .map(|w| w.is_complete())
            .unwrap_or(true);
        let audio_done = audio_spool.is_complete();
        if video_done && audio_done {
            break;
        }

        let (v_ms, v_br) = video_spool
            .as_ref()
            .map(|w| w.next_request())
            .unwrap_or((duration_ms, None));
        let (a_ms, a_br) = audio_spool.next_request();

        let base_time_ms = match (video_done, audio_done) {
            (false, false) => v_ms.min(a_ms),
            (false, true) => v_ms,
            (true, false) => a_ms,
            (true, true) => break,
        };
        let player_time_ms = base_time_ms
            .saturating_add(stall_nudge_ms)
            .clamp(0, duration_ms.saturating_sub(250));

        let track_bitfield = match (video_spool.is_some(), video_done, audio_done) {
            (false, _, _) => 1,
            (true, false, true) => 2,
            (true, true, false) => 1,
            (true, false, false) => 0,
            (true, true, true) => break,
        };

        let mut init_ids = Vec::new();
        if audio_spool.has_init() {
            init_ids.push(format_id_for(&audio_spool.fmt));
        }
        if let Some(vs) = &video_spool {
            if vs.has_init() {
                init_ids.push(format_id_for(&vs.fmt));
            }
        }

        let mut buffered_ranges = Vec::new();
        if stall_nudge_ms == 0 {
            if let Some(br) = a_br {
                buffered_ranges.push(br);
            }
            if let Some(br) = v_br {
                buffered_ranges.push(br);
            }
        }

        let selected_audio_format_ids = vec![format_id_for(&audio_spool.fmt)];
        let selected_video_format_ids = video_spool
            .as_ref()
            .map(|vs| vec![format_id_for(&vs.fmt)])
            .unwrap_or_default();

        let target_res = video_spool
            .as_ref()
            .and_then(|vs| vs.fmt.height)
            .unwrap_or(1080) as i32;

        let contexts: Vec<SabrContext> = sabr_contexts
            .iter()
            .map(|(&t, v)| SabrContext {
                r#type: Some(t),
                value: Some(v.clone()),
            })
            .collect();

        let abr_req = VideoPlaybackAbrRequest {
            client_abr_state: Some(ClientAbrState {
                time_since_last_manual_format_selection_ms: Some(0),
                last_manual_selected_resolution: Some(target_res),
                client_viewport_width: Some(3840),
                client_viewport_height: Some(2160),
                sticky_resolution: Some(target_res),
                bandwidth_estimate: Some(50_000_000),
                player_time_ms: Some(player_time_ms),
                playback_rate: Some(1.0),
                enabled_track_types_bitfield: Some(track_bitfield),
            }),
            initialization_format_ids: init_ids,
            buffered_ranges,
            video_playback_ustreamer_config: config.ustreamer_config.clone(),
            selected_audio_format_ids,
            selected_video_format_ids,
            streamer_context: Some(StreamerContext {
                client_info: Some(ClientInfo {
                    client_name: Some(1),
                    client_version: Some(client_version.clone()),
                }),
                po_token: config.po_token.clone(),
                playback_cookie: playback_cookie.clone(),
                sabr_contexts: contexts,
                unsent_sabr_contexts: Vec::new(),
            }),
        };

        let encoded = abr_req.encode_to_vec();
        request_number = request_number.saturating_add(1);

        let url = if current_url.contains('?') {
            format!("{current_url}&rn={request_number}")
        } else {
            format!("{current_url}?rn={request_number}")
        };

        let mut req_builder = http
            .post(&url)
            .header(reqwest::header::USER_AGENT, spec.user_agent)
            .header(reqwest::header::CONTENT_TYPE, "application/x-protobuf")
            .header(reqwest::header::ACCEPT, "application/vnd.yt-ump")
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
            .header(reqwest::header::ORIGIN, "https://www.youtube.com")
            .header(reqwest::header::REFERER, "https://www.youtube.com/")
            .body(encoded);

        if let Some(cookie) = spec.cookie_header {
            req_builder = req_builder.header(reqwest::header::COOKIE, cookie);
        }

        let resp = match req_builder.send().await {
            Ok(r) => r,
            Err(_) if transient_errors < 4 => {
                transient_errors += 1;
                cancellable_sleep(600 * transient_errors as u64, cancel).await?;
                continue;
            }
            Err(e) => return Err(e.into()),
        };

        if !resp.status().is_success() {
            if (resp.status().is_server_error() || resp.status().as_u16() == 429)
                && transient_errors < 4
            {
                transient_errors += 1;
                cancellable_sleep(1000 * transient_errors as u64, cancel).await?;
                continue;
            }
            return Err(SabrError::InvalidUmp(format!(
                "SABR upstream returned HTTP {}",
                resp.status()
            )));
        }

        let body = resp.bytes().await?;
        transient_errors = 0;
        let batch = parse_sabr_ump_response(body)?;

        for upd in batch.sabr_context_updates {
            if let (Some(t), Some(v)) = (upd.r#type, upd.value) {
                sabr_contexts.insert(t, v);
            }
        }

        let mut backoff_ms = 0i32;
        if let Some(policy) = batch.next_request_policy {
            if policy.playback_cookie.is_some() {
                playback_cookie = policy.playback_cookie;
            }
            if let Some(b) = policy.backoff_time_ms {
                backoff_ms = b;
            }
        }

        let mut redirected = false;
        if let Some(redirect) = batch.redirect_url {
            if !redirect.is_empty() {
                current_url = redirect;
                redirected = true;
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

        let mut bytes_added = 0u64;
        for seg in &batch.segments {
            let itag = seg
                .header
                .itag
                .or_else(|| seg.header.format_id.as_ref().and_then(|f| f.itag))
                .unwrap_or(-1) as u32;

            if itag == audio_spool.fmt.itag {
                bytes_added += audio_spool.write_segment(seg, player_time_ms)?;
            } else if let Some(vs) = &mut video_spool {
                if itag == vs.fmt.itag {
                    bytes_added += vs.write_segment(seg, player_time_ms)?;
                }
            }
        }

        let total_collected = audio_spool.bytes_collected
            + video_spool.as_ref().map(|w| w.bytes_collected).unwrap_or(0);

        if bytes_added > 0 {
            empty_rounds = 0;
            stall_nudge_ms = 0;
            on_progress(DownloadProgressTick {
                bytes_downloaded: total_collected,
                total_bytes: est_clip_bytes.map(|e| e.max(total_collected)),
            });
            continue;
        }

        if redirected && batch.segments.is_empty() {
            continue;
        }

        if backoff_ms > 0 {
            let wait = (backoff_ms as u64).clamp(100, 6_500);
            cancellable_sleep(wait, cancel).await?;
            continue;
        }

        let v_near = video_spool
            .as_ref()
            .map(|w| w.is_nearly_complete())
            .unwrap_or(true);
        let a_near = audio_spool.is_nearly_complete();
        if v_near && a_near && empty_rounds >= 2 {
            break;
        }

        empty_rounds += 1;
        if empty_rounds >= 6 {
            if v_near && a_near {
                break;
            }
            return Err(SabrError::InvalidUmp(
                "SABR clip download stalled before covering the selected range".into(),
            ));
        }

        stall_nudge_ms = (empty_rounds as i64) * 2_000;
        cancellable_sleep(250, cancel).await?;
    }

    audio_spool.finalize()?;
    if let Some(vs) = &mut video_spool {
        vs.finalize()?;
    }

    let final_bytes = audio_spool.bytes_collected
        + video_spool.as_ref().map(|w| w.bytes_collected).unwrap_or(0);
    on_progress(DownloadProgressTick {
        bytes_downloaded: final_bytes,
        total_bytes: Some(final_bytes),
    });

    Ok(())
}

/// Fallback direct HTTP download for non-SABR formats with an explicit URL.
pub async fn download_direct_url_to_file<F>(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    user_agent: &str,
    cookie_header: Option<&str>,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<u64>
where
    F: FnMut(u64, Option<u64>),
{
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut req = http
        .get(url)
        .header(reqwest::header::USER_AGENT, user_agent)
        .header(reqwest::header::ORIGIN, "https://www.youtube.com")
        .header(reqwest::header::REFERER, "https://www.youtube.com/");
    if let Some(c) = cookie_header {
        req = req.header(reqwest::header::COOKIE, c);
    }

    let mut resp = req.send().await?;
    if !resp.status().is_success() {
        return Err(SabrError::InvalidUmp(format!(
            "Direct stream download returned HTTP {}",
            resp.status()
        )));
    }
    let total = resp.content_length();
    let mut file = File::create(dest)?;
    let mut written = 0u64;

    while let Some(chunk) = resp.chunk().await? {
        if cancel.load(Ordering::Relaxed) {
            return Err(SabrError::InvalidUmp("Download cancelled".into()));
        }
        file.write_all(&chunk)?;
        written = written.saturating_add(chunk.len() as u64);
        on_progress(written, total);
    }
    file.flush()?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protos::MediaHeader;
    use bytes::Bytes;

    #[test]
    fn disk_writer_merges_ranges_and_tracks_contiguous_completion() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("track.part");
        let fmt = StreamFormat {
            itag: 140,
            url: String::new(),
            mime_type: "audio/mp4; codecs=\"mp4a.40.2\"".into(),
            quality_label: None,
            width: None,
            height: None,
            fps: None,
            bitrate: Some(128_000),
            has_video: false,
            has_audio: true,
            init_range: Some((0, 9)),
            index_range: None,
            last_modified: Some(1),
            xtags: None,
            content_length: Some(30),
            ..Default::default()
        };
        let mut writer = DiskTrackWriter::create(fmt, &path).expect("writer");

        let init_seg = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(140),
                is_init_seg: Some(true),
                ..Default::default()
            },
            data: Bytes::from_static(b"0123456789"),
        };
        assert_eq!(writer.write_segment(&init_seg, 0).expect("init"), 10);
        assert!(!writer.is_complete());

        let seg2 = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(140),
                start_range: Some(20),
                start_ms: Some(5_000),
                duration_ms: Some(5_000),
                sequence_number: Some(2),
                ..Default::default()
            },
            data: Bytes::from_static(b"klmnopqrst"),
        };
        assert_eq!(writer.write_segment(&seg2, 5_000).expect("seg2"), 10);
        assert_eq!(writer.contiguous_prefix_end(), 10);
        assert!(!writer.is_complete());
        assert_eq!(writer.contiguous_progress().0, 0);

        let seg1 = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(140),
                start_range: Some(10),
                start_ms: Some(0),
                duration_ms: Some(5_000),
                sequence_number: Some(1),
                ..Default::default()
            },
            data: Bytes::from_static(b"abcdefghij"),
        };
        assert_eq!(writer.write_segment(&seg1, 0).expect("seg1"), 10);
        assert!(writer.is_complete());
        assert_eq!(writer.contiguous_progress().0, 10_000);
        writer.flush().expect("flush");

        let final_bytes = std::fs::read(&path).expect("read");
        assert_eq!(&final_bytes, b"0123456789abcdefghijklmnopqrst");
    }

    #[test]
    fn strip_mp4_sidx_removes_only_sidx_box() {
        let mut raw = Vec::new();
        // ftyp (12 bytes)
        raw.extend_from_slice(&12u32.to_be_bytes());
        raw.extend_from_slice(b"ftyp");
        raw.extend_from_slice(b"iso5");
        // moov (12 bytes)
        raw.extend_from_slice(&12u32.to_be_bytes());
        raw.extend_from_slice(b"moov");
        raw.extend_from_slice(b"1234");
        // sidx (16 bytes) - should be removed
        raw.extend_from_slice(&16u32.to_be_bytes());
        raw.extend_from_slice(b"sidx");
        raw.extend_from_slice(b"abcdefgh");

        let stripped = strip_mp4_sidx_boxes(&raw);
        assert_eq!(stripped.len(), 24);
        assert_eq!(&stripped[4..8], b"ftyp");
        assert_eq!(&stripped[16..20], b"moov");

        // Non-MP4 (WebM) passes through untouched
        let webm = b"\x1a\x45\xdf\xa3hello-webm";
        assert_eq!(strip_mp4_sidx_boxes(webm), webm);
    }

    #[test]
    fn clip_spooler_orders_segments_by_timestamp_and_strips_sidx() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("clip.part");
        let fmt = StreamFormat {
            itag: 137,
            url: String::new(),
            mime_type: "video/mp4; codecs=\"avc1.640028\"".into(),
            quality_label: Some("1080p".into()),
            width: Some(1920),
            height: Some(1080),
            fps: Some(30),
            bitrate: Some(2_000_000),
            has_video: true,
            has_audio: false,
            init_range: None,
            index_range: None,
            last_modified: Some(1),
            xtags: None,
            content_length: Some(500_000),
            ..Default::default()
        };
        let mut spool = ClipTrackSpooler::create(fmt, &dest, 20_000, 30_000, 120_000).expect("spool");

        let init = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(137),
                is_init_seg: Some(true),
                ..Default::default()
            },
            data: Bytes::from_static(b"INIT"),
        };
        spool.write_segment(&init, 0).expect("init");

        // Write segments out of order: [25s..30s], [30s..35s], then [19s..25s]
        let s2 = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(137),
                start_ms: Some(25_000),
                duration_ms: Some(5_000),
                sequence_number: Some(6),
                ..Default::default()
            },
            data: Bytes::from_static(b"[SEG2]"),
        };
        let s3 = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(137),
                start_ms: Some(30_000),
                duration_ms: Some(5_000),
                sequence_number: Some(7),
                ..Default::default()
            },
            data: Bytes::from_static(b"[SEG3]"),
        };
        let s1 = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(137),
                start_ms: Some(19_000),
                duration_ms: Some(6_000),
                sequence_number: Some(5),
                ..Default::default()
            },
            data: Bytes::from_static(b"[SEG1]"),
        };

        spool.write_segment(&s2, 25_000).expect("s2");
        assert!(!spool.is_complete());
        spool.write_segment(&s3, 30_000).expect("s3");
        assert!(!spool.is_complete());
        spool.write_segment(&s1, 19_000).expect("s1");
        assert!(spool.is_complete());

        spool.finalize().expect("finalize");
        let assembled = std::fs::read(&dest).expect("read");
        assert_eq!(&assembled, b"INIT[SEG1][SEG2][SEG3]");
    }

    #[test]
    fn clip_spooler_excludes_orphan_segments_and_requires_anchor_at_or_before_mark_in() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("clip_strict.part");
        let fmt = StreamFormat {
            itag: 137,
            url: String::new(),
            mime_type: "video/mp4; codecs=\"avc1.640028\"".into(),
            quality_label: Some("1080p".into()),
            width: Some(1920),
            height: Some(1080),
            fps: Some(30),
            bitrate: Some(2_000_000),
            has_video: true,
            has_audio: false,
            init_range: None,
            index_range: None,
            last_modified: Some(1),
            xtags: None,
            content_length: Some(500_000),
            ..Default::default()
        };
        let mut spool =
            ClipTrackSpooler::create(fmt, &dest, 138_000, 155_000, 300_000).expect("spool");

        let init = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(137),
                is_init_seg: Some(true),
                ..Default::default()
            },
            data: Bytes::from_static(b"INIT"),
        };
        spool.write_segment(&init, 0).expect("init");

        // Segment starting slightly AFTER clip_start_ms (138_200) must NOT satisfy anchor.
        let s_after = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(137),
                start_ms: Some(138_200),
                duration_ms: Some(20_000),
                sequence_number: Some(29),
                ..Default::default()
            },
            data: Bytes::from_static(b"[AFTER]"),
        };
        spool.write_segment(&s_after, 138_200).expect("s_after");
        assert!(spool.contiguous_clip_span().is_none());
        assert!(!spool.is_complete());

        // Add an orphan segment separated by a gap before the contiguous clip chain.
        let s_orphan = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(137),
                start_ms: Some(120_000),
                duration_ms: Some(5_000),
                sequence_number: Some(25),
                ..Default::default()
            },
            data: Bytes::from_static(b"[ORPHAN]"),
        };
        spool.write_segment(&s_orphan, 120_000).expect("s_orphan");

        // Now add the anchor covering Mark In (133_000..138_200).
        let s_anchor = SabrMediaSegment {
            header: MediaHeader {
                itag: Some(137),
                start_ms: Some(133_000),
                duration_ms: Some(5_200),
                sequence_number: Some(28),
                ..Default::default()
            },
            data: Bytes::from_static(b"[ANCHOR]"),
        };
        spool.write_segment(&s_anchor, 133_000).expect("s_anchor");
        assert!(spool.is_complete());

        spool.finalize().expect("finalize");
        let assembled = std::fs::read(&dest).expect("read");
        assert_eq!(&assembled, b"INIT[ANCHOR][AFTER]");
    }
}
