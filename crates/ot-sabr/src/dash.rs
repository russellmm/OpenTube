//! Synthesizes a W3C DASH MPD XML manifest pointing media segments through OpenTube's
//! authenticated localhost proxy so Shaka Player can play adaptive video + audio (including
//! multi-language audio tracks and pure audio-only mode) cleanly.

use std::collections::{BTreeMap, HashMap, HashSet};

use ot_domain::StreamFormat;

/// Options controlling DASH MPD synthesis.
#[derive(Debug, Clone, Copy, Default)]
pub struct DashMpdOptions {
    /// Include formats lacking a direct `url` (served via SABR UMP through the local proxy).
    pub allow_sabr_without_url: bool,
    /// Omit video `<AdaptationSet>`s so Shaka Player mounts an audio-only DASH session.
    pub audio_only: bool,
}

/// Builds a static DASH MPD XML document for `duration_seconds` and `formats`,
/// grouping `<AdaptationSet>` entries strictly by `(contentType, mimeType, codec, audioTrack)`
/// as required by Shaka Player.
pub fn build_dash_mpd<F>(duration_seconds: i64, formats: &[StreamFormat], stream_url_for: F) -> String
where
    F: Fn(u32) -> String,
{
    build_dash_mpd_with_options(duration_seconds, formats, false, stream_url_for)
}

pub fn build_dash_mpd_with_options<F>(
    duration_seconds: i64,
    formats: &[StreamFormat],
    allow_sabr_without_url: bool,
    stream_url_for: F,
) -> String
where
    F: Fn(u32) -> String,
{
    build_dash_mpd_for_session(
        duration_seconds,
        formats,
        DashMpdOptions {
            allow_sabr_without_url,
            audio_only: false,
        },
        |_idx, fmt| stream_url_for(fmt.itag),
    )
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct AudioGroupKey {
    priority: u8,
    track_id: String,
    mime: String,
    family: String,
}

struct AudioGroupMeta {
    lang: Option<String>,
    label: Option<String>,
    is_primary: bool,
    reps: Vec<String>,
}

/// Builds a static DASH MPD XML document for a registered playback session, passing each format's
/// index (`0..formats.len()`) to `stream_url_for` so multi-language audio tracks sharing the same
/// `itag` resolve uniquely through the localhost proxy.
pub fn build_dash_mpd_for_session<F>(
    duration_seconds: i64,
    formats: &[StreamFormat],
    opts: DashMpdOptions,
    stream_url_for: F,
) -> String
where
    F: Fn(usize, &StreamFormat) -> String,
{
    let dur = duration_seconds.max(1);

    // Count how many eligible formats share each `itag` so `<Representation id>` is always unique.
    let mut itag_counts: HashMap<u32, usize> = HashMap::new();
    let mut audio_track_ids: HashSet<String> = HashSet::new();
    let mut primary_audio_track: Option<(u8, usize, String)> = None;

    for (idx, fmt) in formats.iter().enumerate() {
        if fmt.url.is_empty() && !opts.allow_sabr_without_url {
            continue;
        }
        if fmt.init_range.is_none() || fmt.index_range.is_none() {
            continue;
        }
        *itag_counts.entry(fmt.itag).or_insert(0) += 1;
        if fmt.has_audio && !fmt.has_video {
            let tid = fmt
                .audio_track_id
                .clone()
                .unwrap_or_else(|| "default".to_string());
            audio_track_ids.insert(tid.clone());
            let prio = fmt.audio_track_priority();
            if primary_audio_track
                .as_ref()
                .is_none_or(|(best_p, best_idx, _)| (prio, idx) < (*best_p, *best_idx))
            {
                primary_audio_track = Some((prio, idx, tid));
            }
        }
    }

    let primary_track_id = primary_audio_track.map(|(_, _, tid)| tid);
    let multi_audio_tracks = audio_track_ids.len() > 1;

    // Group video strictly by `(mimeType, codec_family)` so avc1 and av01 never collide.
    let mut video_groups: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    // Group audio by `(priority, track_id, mimeType, codec_family)` so the Original language
    // AdaptationSet is always emitted first with `Role=main`.
    let mut audio_groups: BTreeMap<AudioGroupKey, AudioGroupMeta> = BTreeMap::new();

    for (idx, fmt) in formats.iter().enumerate() {
        if fmt.url.is_empty() && !opts.allow_sabr_without_url {
            continue;
        }
        // Static on-demand DASH representations require initRange + indexRange for MSE seeking.
        let (Some((is, ie)), Some((xs, xe))) = (fmt.init_range, fmt.index_range) else {
            continue;
        };

        let (mime, codecs) = split_mime_and_codecs(&fmt.mime_type);
        let family = codec_family(codecs).to_string();
        let bandwidth = fmt.bitrate.unwrap_or(500_000).max(1);
        let base_url = xml_escape(&stream_url_for(idx, fmt));
        let codecs_attr = codecs
            .map(|c| format!(" codecs=\"{}\"", xml_escape(c)))
            .unwrap_or_default();
        let seg_base = format!(
            "\n        <SegmentBase indexRange=\"{xs}-{xe}\">\n          <Initialization range=\"{is}-{ie}\"/>\n        </SegmentBase>"
        );
        let rep_id = if itag_counts.get(&fmt.itag).copied().unwrap_or(0) > 1 {
            format!("{}_{idx}", fmt.itag)
        } else {
            fmt.itag.to_string()
        };

        if fmt.has_video && !fmt.has_audio {
            if opts.audio_only {
                continue;
            }
            let w = fmt.width.unwrap_or(1280);
            let h = fmt.height.unwrap_or(720);
            let fps_attr = fmt
                .fps
                .map(|f| format!(" frameRate=\"{f}\""))
                .unwrap_or_default();
            let rep = format!(
                "      <Representation id=\"{rep_id}\" mimeType=\"{}\"{codecs_attr} bandwidth=\"{bandwidth}\" width=\"{w}\" height=\"{h}\"{fps_attr}>\n        <BaseURL>{base_url}</BaseURL>{seg_base}\n      </Representation>",
                xml_escape(mime),
            );
            video_groups
                .entry((mime.to_string(), family))
                .or_default()
                .push(rep);
        } else if fmt.has_audio && !fmt.has_video {
            let track_id = fmt
                .audio_track_id
                .clone()
                .unwrap_or_else(|| "default".to_string());
            let is_primary = primary_track_id
                .as_deref()
                .is_none_or(|pid| pid == track_id.as_str());
            let group_priority = if is_primary {
                0
            } else {
                fmt.audio_track_priority().saturating_add(1)
            };
            let key = AudioGroupKey {
                priority: group_priority,
                track_id,
                mime: mime.to_string(),
                family,
            };
            let rep = format!(
                "      <Representation id=\"{rep_id}\" mimeType=\"{}\"{codecs_attr} bandwidth=\"{bandwidth}\">\n        <BaseURL>{base_url}</BaseURL>{seg_base}\n      </Representation>",
                xml_escape(mime),
            );
            let lang = fmt.audio_language_code();
            let label = if fmt.audio_track_name.is_some() || fmt.audio_track_id.is_some() {
                Some(fmt.audio_display_label())
            } else {
                None
            };
            let entry = audio_groups.entry(key).or_insert_with(|| AudioGroupMeta {
                lang,
                label,
                is_primary,
                reps: Vec::new(),
            });
            entry.reps.push(rep);
        }
    }

    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" mediaPresentationDuration=\"PT{dur}S\" minBufferTime=\"PT1.5S\" profiles=\"urn:mpeg:dash:profile:isoff-on-demand:2011\">\n\
         \x20\x20<Period>\n"
    );

    let mut set_id = 0usize;
    for ((mime, _family), reps) in video_groups {
        xml.push_str(&format!(
            "    <AdaptationSet id=\"{set_id}\" contentType=\"video\" mimeType=\"{}\" subsegmentAlignment=\"true\">\n",
            xml_escape(&mime)
        ));
        for rep in reps {
            xml.push_str(&rep);
            xml.push('\n');
        }
        xml.push_str("    </AdaptationSet>\n");
        set_id += 1;
    }

    for (key, meta) in audio_groups {
        let lang_attr = meta
            .lang
            .as_deref()
            .map(|l| format!(" lang=\"{}\"", xml_escape(l)))
            .unwrap_or_default();
        let label_attr = meta
            .label
            .as_deref()
            .map(|l| format!(" label=\"{}\"", xml_escape(l)))
            .unwrap_or_default();
        xml.push_str(&format!(
            "    <AdaptationSet id=\"{set_id}\" contentType=\"audio\" mimeType=\"{}\"{lang_attr}{label_attr} subsegmentAlignment=\"true\">\n",
            xml_escape(&key.mime)
        ));
        if multi_audio_tracks {
            let role = if meta.is_primary { "main" } else { "dub" };
            xml.push_str(&format!(
                "      <Role schemeIdUri=\"urn:mpeg:dash:role:2011\" value=\"{role}\"/>\n"
            ));
        }
        for rep in meta.reps {
            xml.push_str(&rep);
            xml.push('\n');
        }
        xml.push_str("    </AdaptationSet>\n");
        set_id += 1;
    }

    xml.push_str("  </Period>\n</MPD>\n");
    xml
}

fn codec_family(codecs: Option<&str>) -> &str {
    let Some(c) = codecs else {
        return "";
    };
    c.split('.').next().unwrap_or(c).trim()
}

fn split_mime_and_codecs(mime_type: &str) -> (&str, Option<&str>) {
    let mut parts = mime_type.split(';');
    let mime = parts.next().unwrap_or("video/mp4").trim();
    for part in parts {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("codecs=") {
            let cleaned = rest.trim().trim_matches('"');
            if !cleaned.is_empty() {
                return (mime, Some(cleaned));
            }
        }
    }
    (mime, None)
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_dash_mpd_with_video_and_audio_sets() {
        let formats = vec![
            StreamFormat {
                itag: 248,
                url: "https://example.com/v".into(),
                mime_type: "video/webm; codecs=\"vp9\"".into(),
                quality_label: Some("1080p".into()),
                width: Some(1920),
                height: Some(1080),
                fps: Some(30),
                bitrate: Some(2_500_000),
                has_video: true,
                has_audio: false,
                init_range: Some((0, 740)),
                index_range: Some((741, 1064)),
                ..Default::default()
            },
            StreamFormat {
                itag: 251,
                url: "https://example.com/a".into(),
                mime_type: "audio/webm; codecs=\"opus\"".into(),
                bitrate: Some(160_000),
                has_video: false,
                has_audio: true,
                init_range: Some((0, 260)),
                index_range: Some((261, 610)),
                ..Default::default()
            },
        ];

        let mpd = build_dash_mpd(212, &formats, |itag| {
            format!("http://127.0.0.1:9999/stream/s1/{itag}?token=abc&x=1")
        });
        assert!(mpd.contains("mediaPresentationDuration=\"PT212S\""));
        assert!(mpd.contains("contentType=\"video\" mimeType=\"video/webm\""));
        assert!(mpd.contains("contentType=\"audio\" mimeType=\"audio/webm\""));
        assert!(mpd.contains("codecs=\"vp9\""));
        assert!(mpd.contains("codecs=\"opus\""));
        assert!(mpd.contains("indexRange=\"741-1064\""));
        assert!(mpd.contains("token=abc&amp;x=1"));
    }

    #[test]
    fn separates_avc1_and_av01_into_distinct_adaptation_sets() {
        let formats = vec![
            StreamFormat {
                itag: 137,
                url: "https://example.com/avc".into(),
                mime_type: "video/mp4; codecs=\"avc1.640028\"".into(),
                quality_label: Some("1080p".into()),
                width: Some(1920),
                height: Some(1080),
                fps: Some(30),
                bitrate: Some(4_000_000),
                has_video: true,
                has_audio: false,
                init_range: Some((0, 740)),
                index_range: Some((741, 1865)),
                ..Default::default()
            },
            StreamFormat {
                itag: 399,
                url: "https://example.com/av1".into(),
                mime_type: "video/mp4; codecs=\"av01.0.08M.08\"".into(),
                quality_label: Some("1080p".into()),
                width: Some(1920),
                height: Some(1080),
                fps: Some(30),
                bitrate: Some(2_800_000),
                has_video: true,
                has_audio: false,
                init_range: Some((0, 699)),
                index_range: Some((700, 1823)),
                ..Default::default()
            },
        ];
        let mpd = build_dash_mpd(120, &formats, |itag| format!("http://127.0.0.1/s/{itag}"));
        assert_eq!(mpd.matches("<AdaptationSet ").count(), 2);
    }

    #[test]
    fn emits_original_audio_first_with_main_role_and_supports_audio_only_mpd() {
        let formats = vec![
            StreamFormat {
                itag: 248,
                mime_type: "video/webm; codecs=\"vp9\"".into(),
                width: Some(1920),
                height: Some(1080),
                bitrate: Some(2_500_000),
                has_video: true,
                has_audio: false,
                init_range: Some((0, 740)),
                index_range: Some((741, 1064)),
                ..Default::default()
            },
            StreamFormat {
                itag: 251,
                mime_type: "audio/webm; codecs=\"opus\"".into(),
                bitrate: Some(126_000),
                has_video: false,
                has_audio: true,
                init_range: Some((0, 260)),
                index_range: Some((261, 610)),
                xtags: Some("dub-en".into()),
                audio_track_id: Some("en-US.10".into()),
                audio_track_name: Some("English (US)".into()),
                audio_is_default: true,
                audio_is_original: false,
                audio_is_auto_dubbed: true,
                ..Default::default()
            },
            StreamFormat {
                itag: 251,
                mime_type: "audio/webm; codecs=\"opus\"".into(),
                bitrate: Some(150_000),
                has_video: false,
                has_audio: true,
                init_range: Some((0, 260)),
                index_range: Some((261, 610)),
                xtags: Some("orig-ja".into()),
                audio_track_id: Some("ja.4".into()),
                audio_track_name: Some("Japanese original".into()),
                audio_is_default: false,
                audio_is_original: true,
                audio_is_auto_dubbed: false,
                ..Default::default()
            },
        ];

        let full_mpd = build_dash_mpd_for_session(
            240,
            &formats,
            DashMpdOptions {
                allow_sabr_without_url: true,
                audio_only: false,
            },
            |idx, f| format!("http://127.0.0.1/stream/s/{}?idx={idx}", f.itag),
        );
        let ja_pos = full_mpd.find("lang=\"ja\"").expect("ja adaptation set");
        let en_pos = full_mpd.find("lang=\"en-US\"").expect("en-US adaptation set");
        assert!(ja_pos < en_pos, "Original Japanese track must precede auto-dubbed English");
        assert!(full_mpd.contains("value=\"main\""));
        assert!(full_mpd.contains("value=\"dub\""));
        assert!(full_mpd.contains("id=\"251_2\""));
        assert!(full_mpd.contains("id=\"251_1\""));
        assert!(full_mpd.contains("idx=2"));
        assert!(full_mpd.contains("idx=1"));

        let audio_mpd = build_dash_mpd_for_session(
            240,
            &formats,
            DashMpdOptions {
                allow_sabr_without_url: true,
                audio_only: true,
            },
            |idx, f| format!("http://127.0.0.1/stream/s/{}?idx={idx}", f.itag),
        );
        assert!(!audio_mpd.contains("contentType=\"video\""));
        assert_eq!(audio_mpd.matches("contentType=\"audio\"").count(), 2);
    }
}
