//! Sequential disk-backed SABR UMP track downloader.
//!
//! Streams selected video and/or audio formats directly to temporary `.part` files on disk
//! using YouTube's SABR UMP protocol (honoring `SabrContextUpdate`, `NextRequestPolicy`,
//! `playback_cookie`, `SabrRedirect`, and `StreamProtectionStatus`) with bounded RAM usage,
//! real-time progress callbacks, and cooperative cancellation.

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use prost::Message;

use ot_domain::StreamFormat;

use crate::error::{Result, SabrError};
use crate::protos::{
    BufferedRange, ClientAbrState, ClientInfo, FormatId, SabrContext, StreamerContext,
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
            let start_ms = seg.header.start_ms.unwrap_or(fallback_time_ms).max(0);
            let duration_ms = seg.header.duration_ms.unwrap_or(5_000).max(1);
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
                // Allow tiny trailing box difference (<0.25% or <=4 KiB) if server signals EOF.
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
pub async fn download_sabr_tracks<F>(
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

    // Hard safety cap (~10,000 requests covers multi-hour 4K videos without infinite looping).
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

        // Request whichever incomplete track is furthest behind.
        let base_time_ms = match (video_done, audio_done) {
            (false, false) => v_ms.min(a_ms),
            (false, true) => v_ms,
            (true, false) => a_ms,
            (true, true) => break,
        };
        let player_time_ms = base_time_ms
            .saturating_add(stall_nudge_ms)
            .clamp(0, duration_ms.saturating_sub(250));

        // enabled_track_types_bitfield: 0 = video+audio, 1 = audio-only, 2 = video-only.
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
            Err(e) if transient_errors < 4 => {
                transient_errors += 1;
                cancellable_sleep(600 * transient_errors as u64, cancel).await?;
                let _ = e;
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

        // Check if we're effectively at EOF when content_length is slightly fuzzy or omitted.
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

        // Nudge timestamp forward by 2s per empty round to step past any duplicate boundary.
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
    use bytes::Bytes;
    use crate::protos::MediaHeader;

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
        };
        let mut writer = DiskTrackWriter::create(fmt, &path).expect("writer");

        // Init segment [0..10)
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

        // Out-of-order segment 2 [20..30)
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
        // Contiguous progress should still ask for t=0 to fill gap [10..20)
        assert_eq!(writer.contiguous_progress().0, 0);

        // Fill gap segment 1 [10..20)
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
}
