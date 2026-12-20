//! Format ranking and container pairing for lossless stream-copy video downloads
//! (`.mp4` or `.mkv`, never re-encoding video) and best-source audio selection for MP3.

use std::collections::BTreeMap;

use ot_domain::{DownloadAudioOption, DownloadVideoOption, StreamFormat};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VideoCodec {
    H264,
    Av1,
    Vp9,
    Other,
}

impl VideoCodec {
    fn from_mime(mime: &str) -> Self {
        let lower = mime.to_ascii_lowercase();
        if lower.contains("avc1") {
            Self::H264
        } else if lower.contains("av01") {
            Self::Av1
        } else if lower.contains("vp09") || lower.contains("vp9") {
            Self::Vp9
        } else {
            Self::Other
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Av1 => "AV1",
            Self::Vp9 => "VP9",
            Self::Other => "Video",
        }
    }

    fn mp4_compatible(self) -> bool {
        matches!(self, Self::H264 | Self::Av1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioCodec {
    Aac,
    Opus,
    Other,
}

impl AudioCodec {
    fn from_mime(mime: &str) -> Self {
        let lower = mime.to_ascii_lowercase();
        if lower.contains("mp4a") {
            Self::Aac
        } else if lower.contains("opus") {
            Self::Opus
        } else {
            Self::Other
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::Aac => "AAC",
            Self::Opus => "Opus",
            Self::Other => "Audio",
        }
    }
}

fn estimate_format_bytes(fmt: &StreamFormat, duration_seconds: i64) -> Option<u64> {
    if let Some(len) = fmt.content_length.filter(|&l| l > 0) {
        return Some(len);
    }
    if duration_seconds > 0 {
        if let Some(bps) = fmt.bitrate.filter(|&b| b > 0) {
            return Some((bps / 8).saturating_mul(duration_seconds as u64));
        }
    }
    None
}

fn resolution_label(height: u32, fps: Option<u32>) -> String {
    let fps_suffix = match fps {
        Some(f) if f > 30 => format!("{f}"),
        _ => String::new(),
    };
    let tier = match height {
        h if h >= 2160 => " (4K)",
        h if h >= 1440 => " (2K)",
        _ => "",
    };
    format!("{height}p{fps_suffix}{tier}")
}

/// Selects clean resolution options (strictly `.mp4` or `.mkv` stream-copy compatible,
/// preferring `.mp4` with H.264+AAC / AV1+AAC where available and `.mkv` for VP9+Opus)
/// plus the best audio source track for MP3 conversion.
pub fn build_download_options(
    formats: &[StreamFormat],
    duration_seconds: i64,
) -> (Vec<DownloadVideoOption>, Option<DownloadAudioOption>) {
    let all_audio_tracks: Vec<&StreamFormat> = formats
        .iter()
        .filter(|f| f.has_audio && !f.has_video)
        .collect();
    // Prefer the highest-priority audio language tier (Original language over AI auto-dubs).
    let best_audio_prio = all_audio_tracks
        .iter()
        .map(|f| f.audio_track_priority())
        .min();
    let audio_tracks: Vec<&StreamFormat> = match best_audio_prio {
        Some(p) => all_audio_tracks
            .into_iter()
            .filter(|f| f.audio_track_priority() == p)
            .collect(),
        None => Vec::new(),
    };

    let best_aac = audio_tracks
        .iter()
        .copied()
        .filter(|f| AudioCodec::from_mime(&f.mime_type) == AudioCodec::Aac)
        .max_by_key(|f| f.bitrate.unwrap_or(0));

    let best_opus = audio_tracks
        .iter()
        .copied()
        .filter(|f| AudioCodec::from_mime(&f.mime_type) == AudioCodec::Opus)
        .max_by_key(|f| f.bitrate.unwrap_or(0));

    // Best overall audio source for MP3 transcoding and MKV muxing: prefer Opus >= 110kbps else highest bitrate.
    let best_any_audio = match (best_opus, best_aac) {
        (Some(op), Some(aac)) => {
            if op.bitrate.unwrap_or(0) >= aac.bitrate.unwrap_or(0) {
                Some(op)
            } else {
                Some(aac)
            }
        }
        (Some(op), None) => Some(op),
        (None, Some(aac)) => Some(aac),
        (None, None) => audio_tracks
            .iter()
            .copied()
            .max_by_key(|f| f.bitrate.unwrap_or(0)),
    };

    let best_audio = best_any_audio.map(|a| {
        let codec = AudioCodec::from_mime(&a.mime_type);
        DownloadAudioOption {
            audio_itag: a.itag,
            audio_codec: codec.display_name().to_string(),
            bitrate_kbps: (a.bitrate.unwrap_or(128_000) / 1000).max(1) as u32,
            estimated_bytes: estimate_format_bytes(a, duration_seconds),
        }
    });

    // Deduplicate adaptive video streams by `(height, high_fps_bucket)`.
    let mut grouped: BTreeMap<(u32, u32), Vec<&StreamFormat>> = BTreeMap::new();
    for f in formats.iter().filter(|f| f.has_video && !f.has_audio) {
        let Some(h) = f.height.filter(|&h| h >= 144) else {
            continue;
        };
        let fps_bucket = match f.fps {
            Some(fps) if fps > 30 => fps,
            _ => 30,
        };
        grouped.entry((h, fps_bucket)).or_default().push(f);
    }

    let mut video_options = Vec::new();
    for ((height, fps_bucket), candidates) in grouped.into_iter().rev() {
        // Choose best codec for lossless container muxing:
        // - <=1080p: prefer H.264 (universal MP4), then AV1 (MP4/MKV), then VP9 (MKV)
        // - >1080p (1440p/4K): prefer AV1 (MP4 if AAC available), then VP9 (MKV), then H.264
        let chosen_video = candidates
            .into_iter()
            .max_by_key(|f| {
                let codec = VideoCodec::from_mime(&f.mime_type);
                let codec_rank = if height <= 1080 {
                    match codec {
                        VideoCodec::H264 => 3,
                        VideoCodec::Av1 => 2,
                        VideoCodec::Vp9 => 1,
                        VideoCodec::Other => 0,
                    }
                } else {
                    match codec {
                        VideoCodec::Av1 => 3,
                        VideoCodec::Vp9 => 2,
                        VideoCodec::H264 => 1,
                        VideoCodec::Other => 0,
                    }
                };
                (codec_rank, f.bitrate.unwrap_or(0))
            });

        let Some(vfmt) = chosen_video else {
            continue;
        };

        let vcodec = VideoCodec::from_mime(&vfmt.mime_type);
        let (afmt, container) = if vcodec.mp4_compatible() {
            if let Some(aac) = best_aac {
                (Some(aac), "mp4")
            } else {
                (best_any_audio, "mkv")
            }
        } else {
            (best_any_audio, "mkv")
        };

        let Some(afmt) = afmt else {
            continue;
        };
        let acodec = AudioCodec::from_mime(&afmt.mime_type);

        let est_v = estimate_format_bytes(vfmt, duration_seconds);
        let est_a = estimate_format_bytes(afmt, duration_seconds);
        let estimated_bytes = match (est_v, est_a) {
            (Some(v), Some(a)) => Some(v.saturating_add(a)),
            (Some(v), None) => Some(v),
            _ => None,
        };

        let display_fps = if fps_bucket > 30 {
            Some(fps_bucket)
        } else {
            None
        };

        video_options.push(DownloadVideoOption {
            video_itag: vfmt.itag,
            audio_itag: afmt.itag,
            label: resolution_label(height, display_fps),
            height,
            fps: display_fps,
            video_codec: vcodec.display_name().to_string(),
            audio_codec: acodec.display_name().to_string(),
            container: container.to_string(),
            estimated_bytes,
        });
    }

    // Fallback: if only muxed formats exist (rare), expose them directly as mp4.
    if video_options.is_empty() {
        for f in formats.iter().filter(|f| f.has_video && f.has_audio) {
            let h = f.height.unwrap_or(360);
            video_options.push(DownloadVideoOption {
                video_itag: f.itag,
                audio_itag: f.itag,
                label: resolution_label(h, f.fps.filter(|&x| x > 30)),
                height: h,
                fps: f.fps.filter(|&x| x > 30),
                video_codec: VideoCodec::from_mime(&f.mime_type).display_name().to_string(),
                audio_codec: "AAC".to_string(),
                container: "mp4".to_string(),
                estimated_bytes: estimate_format_bytes(f, duration_seconds),
            });
        }
    }

    (video_options, best_audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_fmt(itag: u32, mime: &str, h: Option<u32>, fps: Option<u32>, br: u64, cl: u64) -> StreamFormat {
        StreamFormat {
            itag,
            url: String::new(),
            mime_type: mime.into(),
            quality_label: h.map(|v| format!("{v}p")),
            width: h.map(|v| v * 16 / 9),
            height: h,
            fps,
            bitrate: Some(br),
            has_video: h.is_some(),
            has_audio: h.is_none(),
            init_range: None,
            index_range: None,
            last_modified: None,
            xtags: None,
            content_length: Some(cl),
            ..Default::default()
        }
    }

    #[test]
    fn pairs_h264_with_mp4_and_vp9_with_mkv_losslessly() {
        let formats = vec![
            mk_fmt(137, "video/mp4; codecs=\"avc1.640028\"", Some(1080), Some(30), 2_500_000, 30_000_000),
            mk_fmt(248, "video/webm; codecs=\"vp09.00.40.08\"", Some(1080), Some(30), 2_000_000, 24_000_000),
            mk_fmt(313, "video/webm; codecs=\"vp09.00.51.08\"", Some(2160), Some(30), 12_000_000, 140_000_000),
            mk_fmt(140, "audio/mp4; codecs=\"mp4a.40.2\"", None, None, 128_000, 1_500_000),
            mk_fmt(251, "audio/webm; codecs=\"opus\"", None, None, 160_000, 1_900_000),
        ];

        let (videos, audio) = build_download_options(&formats, 100);
        assert_eq!(videos.len(), 2);

        // 4K VP9 -> MKV + Opus (never re-encoded!)
        assert_eq!(videos[0].height, 2160);
        assert_eq!(videos[0].container, "mkv");
        assert_eq!(videos[0].video_itag, 313);
        assert_eq!(videos[0].audio_itag, 251);
        assert_eq!(videos[0].estimated_bytes, Some(141_900_000));

        // 1080p H.264 -> MP4 + AAC
        assert_eq!(videos[1].height, 1080);
        assert_eq!(videos[1].container, "mp4");
        assert_eq!(videos[1].video_itag, 137);
        assert_eq!(videos[1].audio_itag, 140);

        // Best audio for MP3 -> Opus 251
        let best_a = audio.expect("best audio");
        assert_eq!(best_a.audio_itag, 251);
        assert_eq!(best_a.audio_codec, "Opus");
    }
}
