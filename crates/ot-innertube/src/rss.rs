//! Lightweight YouTube Atom RSS feed parser (`https://www.youtube.com/feeds/videos.xml?channel_id=...`).

use ot_domain::VideoSummary;

/// Parses a YouTube channel Atom XML feed into `VideoSummary` entries.
pub fn parse_channel_rss_xml(xml: &str) -> Vec<VideoSummary> {
    let mut videos = Vec::new();
    let feed_author = extract_tag_text(xml, "title").map(|s| xml_unescape(&s));
    let feed_channel_id = extract_tag_text(xml, "yt:channelId");

    for entry in xml.split("<entry>").skip(1) {
        let Some(end) = entry.find("</entry>") else {
            continue;
        };
        let block = &entry[..end];

        let link_href = extract_attr(block, "link", "href").unwrap_or_default();
        if link_href.contains("/shorts/") {
            continue;
        }

        let Some(video_id) = extract_tag_text(block, "yt:videoId") else {
            continue;
        };
        let title = extract_tag_text(block, "title")
            .map(|s| xml_unescape(&s))
            .unwrap_or_default();
        let author = extract_nested_author_name(block)
            .or_else(|| feed_author.clone())
            .unwrap_or_default();
        let author_id = extract_tag_text(block, "yt:channelId")
            .or_else(|| feed_channel_id.clone())
            .unwrap_or_default();
        let published_text = extract_tag_text(block, "published");
        let published = published_text
            .as_deref()
            .and_then(parse_iso8601_to_unix_millis);
        let view_count = extract_attr(block, "media:statistics", "views")
            .and_then(|v| v.parse::<u64>().ok());
        let thumbnail_url = extract_attr(block, "media:thumbnail", "url")
            .map(|s| xml_unescape(&s))
            .or_else(|| Some(format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")));

        videos.push(VideoSummary {
            video_id,
            title,
            author,
            author_id,
            length_seconds: 0, // YouTube Atom RSS feeds do not include video duration.
            view_count,
            published,
            published_text,
            thumbnail_url,
            is_live: false,
            is_upcoming: false,
        });
    }

    videos
}

fn extract_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let rest = &xml[start..];
    let end = rest.find(&close)?;
    Some(rest[..end].trim().to_string())
}

fn extract_nested_author_name(entry: &str) -> Option<String> {
    let start = entry.find("<author>")? + "<author>".len();
    let rest = &entry[start..];
    let end = rest.find("</author>")?;
    extract_tag_text(&rest[..end], "name").map(|s| xml_unescape(&s))
}

fn extract_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)? + open.len();
    let rest = &xml[start..];
    let tag_end = rest.find('>')?;
    let attrs = &rest[..tag_end];
    let needle = format!("{attr}=\"");
    let a_start = attrs.find(&needle)? + needle.len();
    let a_rest = &attrs[a_start..];
    let a_end = a_rest.find('"')?;
    Some(a_rest[..a_end].to_string())
}

fn xml_unescape(input: &str) -> String {
    input
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Parses an RFC 3339 / ISO 8601 timestamp (e.g. `2026-12-10T15:30:00+00:00` or `...Z` or `-08:00`)
/// into Unix milliseconds UTC.
fn parse_iso8601_to_unix_millis(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;

    // Howard Hinnant civil-from-days algorithm (inverse) for UTC days since 1970-01-01.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    let mut secs = days * 86_400 + hour * 3_600 + minute * 60 + second;

    // Optional timezone offset (`+HH:MM` or `-HH:MM`) after optional fractional seconds.
    let tail = &s[19..];
    if let Some(sign_pos) = tail.find(['+', '-']) {
        let sign = if &tail[sign_pos..sign_pos + 1] == "+" { 1i64 } else { -1i64 };
        let tz = &tail[sign_pos + 1..];
        let mut parts = tz.split(':');
        if let (Some(h_str), Some(m_str)) = (parts.next(), parts.next()) {
            if let (Ok(tz_h), Ok(tz_m)) = (h_str.parse::<i64>(), m_str.get(0..2).unwrap_or(m_str).parse::<i64>()) {
                secs -= sign * (tz_h * 3_600 + tz_m * 60);
            }
        }
    }

    Some(secs * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youtube_atom_feed_xml() {
        let sample = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns:media="http://search.yahoo.com/mrss/">
  <yt:channelId>UC_TEST_123</yt:channelId>
  <title>Rust &amp; Systems</title>
  <entry>
    <yt:videoId>abcDEF12345</yt:videoId>
    <yt:channelId>UC_TEST_123</yt:channelId>
    <title>Building &lt;OpenTube&gt; in Rust</title>
    <author><name>Rust &amp; Systems</name></author>
    <published>2026-12-10T15:30:00+00:00</published>
    <media:group>
      <media:thumbnail url="https://i.ytimg.com/vi/abcDEF12345/hqdefault.jpg" width="480" height="360"/>
      <media:community>
        <media:statistics views="42100"/>
      </media:community>
    </media:group>
  </entry>
</feed>"#;

        let items = parse_channel_rss_xml(sample);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].video_id, "abcDEF12345");
        assert_eq!(items[0].title, "Building <OpenTube> in Rust");
        assert_eq!(items[0].author, "Rust & Systems");
        assert_eq!(items[0].author_id, "UC_TEST_123");
        assert_eq!(items[0].view_count, Some(42_100));
        assert!(items[0].published.is_some());
        assert_eq!(
            parse_iso8601_to_unix_millis("2026-12-16T12:00:00+00:00"),
            parse_iso8601_to_unix_millis("2026-12-16T04:00:00-08:00")
        );
    }

    #[test]
    fn skips_shorts_entries_in_rss() {
        let sample = r#"<feed>
  <entry>
    <yt:videoId>short123456</yt:videoId>
    <title>A Short Clip</title>
    <link rel="alternate" href="https://www.youtube.com/shorts/short123456"/>
    <published>2026-12-16T22:00:00+00:00</published>
  </entry>
  <entry>
    <yt:videoId>video123456</yt:videoId>
    <title>A Full Video</title>
    <link rel="alternate" href="https://www.youtube.com/watch?v=video123456"/>
    <published>2026-12-15T22:00:00+00:00</published>
  </entry>
</feed>"#;
        let items = parse_channel_rss_xml(sample);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].video_id, "video123456");
    }
}
