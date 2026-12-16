//! Standard YouTube OPML subscription import and export.

use ot_domain::Subscription;

use crate::schema::now_millis;

/// Exports subscriptions in standard YouTube OPML 1.1 format.
pub fn export_opml(subscriptions: &[Subscription]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <opml version=\"1.1\">\n\
         \x20\x20<head>\n\
         \x20\x20\x20\x20<title>OpenTube Subscriptions</title>\n\
         \x20\x20</head>\n\
         \x20\x20<body>\n\
         \x20\x20\x20\x20<outline text=\"YouTube Subscriptions\" title=\"YouTube Subscriptions\">\n",
    );

    for sub in subscriptions {
        let escaped_name = xml_escape(&sub.name);
        let escaped_id = xml_escape(&sub.channel_id);
        out.push_str(&format!(
            "      <outline text=\"{escaped_name}\" title=\"{escaped_name}\" type=\"rss\" xmlUrl=\"https://www.youtube.com/feeds/videos.xml?channel_id={escaped_id}\" />\n"
        ));
    }

    out.push_str("    </outline>\n  </body>\n</opml>\n");
    out
}

/// Parses YouTube channel subscriptions from an OPML XML document.
pub fn parse_opml(input: &str) -> Vec<Subscription> {
    let mut results = Vec::new();
    let now = now_millis();

    for segment in input.split("<outline") {
        let Some(tag_end) = segment.find('>') else {
            continue;
        };
        let attrs = &segment[..tag_end];
        let Some(xml_url) = extract_attr(attrs, "xmlUrl") else {
            continue;
        };
        let Some(channel_id) = extract_channel_id_from_rss(&xml_url) else {
            continue;
        };

        let name = extract_attr(attrs, "title")
            .or_else(|| extract_attr(attrs, "text"))
            .map(|s| xml_unescape(&s))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| channel_id.clone());

        results.push(Subscription {
            channel_id,
            name,
            thumbnail_url: None,
            tags: Vec::new(),
            subscribed_at: now,
        });
    }

    results
}

fn extract_channel_id_from_rss(url: &str) -> Option<String> {
    let marker = "channel_id=";
    let start = url.find(marker)? + marker.len();
    let rest = &url[start..];
    let id = rest.split('&').next()?.trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = attrs.find(&needle)? + needle.len();
    let rest = &attrs[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml_unescape(input: &str) -> String {
    input
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}
