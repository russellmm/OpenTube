//! Synthesizes a W3C DASH MPD XML manifest pointing media segments through OpenTube's
//! authenticated localhost proxy so Shaka Player can play adaptive video + audio cleanly.

use std::collections::BTreeMap;

use ot_domain::StreamFormat;

/// Builds a static DASH MPD XML document for `duration_seconds` and `formats`,
/// grouping `<AdaptationSet>` entries strictly by `(contentType, mimeType)` as required by Shaka Player.
///
/// When `allow_sabr_without_url` is `true`, formats lacking a direct `url` (served via SABR UMP)
/// are still included as DASH representations routed through the local proxy.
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
    let dur = duration_seconds.max(1);
    // Group strictly by (mimeType, codec_family) so e.g. avc1 and av01 (both video/mp4)
    // never collide in the same AdaptationSet.
    let mut video_groups: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let mut audio_groups: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();

    for fmt in formats {
        if fmt.url.is_empty() && !allow_sabr_without_url {
            continue;
        }
        // Static on-demand DASH representations require initRange + indexRange for MSE seeking.
        let (Some((is, ie)), Some((xs, xe))) = (fmt.init_range, fmt.index_range) else {
            continue;
        };

        let (mime, codecs) = split_mime_and_codecs(&fmt.mime_type);
        let family = codec_family(codecs).to_string();
        let bandwidth = fmt.bitrate.unwrap_or(500_000).max(1);
        let base_url = xml_escape(&stream_url_for(fmt.itag));
        let codecs_attr = codecs
            .map(|c| format!(" codecs=\"{}\"", xml_escape(c)))
            .unwrap_or_default();
        let seg_base = format!(
            "\n        <SegmentBase indexRange=\"{xs}-{xe}\">\n          <Initialization range=\"{is}-{ie}\"/>\n        </SegmentBase>"
        );

        if fmt.has_video && !fmt.has_audio {
            let w = fmt.width.unwrap_or(1280);
            let h = fmt.height.unwrap_or(720);
            let fps_attr = fmt
                .fps
                .map(|f| format!(" frameRate=\"{f}\""))
                .unwrap_or_default();
            let rep = format!(
                "      <Representation id=\"{}\" mimeType=\"{}\"{codecs_attr} bandwidth=\"{bandwidth}\" width=\"{w}\" height=\"{h}\"{fps_attr}>\n        <BaseURL>{base_url}</BaseURL>{seg_base}\n      </Representation>",
                fmt.itag,
                xml_escape(mime),
            );
            video_groups
                .entry((mime.to_string(), family))
                .or_default()
                .push(rep);
        } else if fmt.has_audio && !fmt.has_video {
            let rep = format!(
                "      <Representation id=\"{}\" mimeType=\"{}\"{codecs_attr} bandwidth=\"{bandwidth}\">\n        <BaseURL>{base_url}</BaseURL>{seg_base}\n      </Representation>",
                fmt.itag,
                xml_escape(mime),
            );
            audio_groups
                .entry((mime.to_string(), family))
                .or_default()
                .push(rep);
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

    for ((mime, _family), reps) in audio_groups {
        xml.push_str(&format!(
            "    <AdaptationSet id=\"{set_id}\" contentType=\"audio\" mimeType=\"{}\" subsegmentAlignment=\"true\">\n",
            xml_escape(&mime)
        ));
        for rep in reps {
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
                last_modified: None,
                xtags: None,
                content_length: None,
            },
            StreamFormat {
                itag: 251,
                url: "https://example.com/a".into(),
                mime_type: "audio/webm; codecs=\"opus\"".into(),
                quality_label: None,
                width: None,
                height: None,
                fps: None,
                bitrate: Some(160_000),
                has_video: false,
                has_audio: true,
                init_range: Some((0, 260)),
                index_range: Some((261, 610)),
                last_modified: None,
                xtags: None,
                content_length: None,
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
                last_modified: None,
                xtags: None,
                content_length: None,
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
                last_modified: None,
                xtags: None,
                content_length: None,
            },
        ];
        let mpd = build_dash_mpd(120, &formats, |itag| format!("http://127.0.0.1/s/{itag}"));
        assert_eq!(mpd.matches("<AdaptationSet ").count(), 2);
    }
}
