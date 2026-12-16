//! Import and export for YouTube/FreeTube subscription CSV files and YouTube/Takeout JSON files.

use serde_json::Value;

use ot_domain::Subscription;

use crate::schema::now_millis;

/// Parses a YouTube / Google Takeout / FreeTube CSV subscription export.
///
/// Expected columns (with or without header row):
/// `Channel ID,Channel URL,Channel title`
pub fn parse_subscriptions_csv(input: &str) -> Vec<Subscription> {
    let text = input.strip_prefix('\u{feff}').unwrap_or(input);
    let now = now_millis();
    let mut subs = Vec::new();

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let cols = parse_csv_row(line);
        if cols.is_empty() {
            continue;
        }

        // Skip standard header row (`Channel ID,Channel URL,Channel title` etc.).
        if line_idx == 0 && cols[0].trim().eq_ignore_ascii_case("channel id") {
            continue;
        }

        let raw_id = cols.first().map(|s| s.trim()).unwrap_or_default();
        let raw_url = cols.get(1).map(|s| s.trim()).unwrap_or_default();
        let raw_title = cols.get(2).map(|s| s.trim()).unwrap_or_default();

        let channel_id = if !raw_id.is_empty() && !raw_id.contains('/') {
            raw_id.to_string()
        } else if let Some(extracted) = extract_channel_id_from_url(raw_url)
            .or_else(|| extract_channel_id_from_url(raw_id))
        {
            extracted
        } else {
            continue;
        };

        let name = if !raw_title.is_empty() {
            raw_title.to_string()
        } else if cols.len() == 2 && !raw_url.starts_with("http") && !raw_url.is_empty() {
            raw_url.to_string()
        } else {
            channel_id.clone()
        };

        subs.push(Subscription {
            channel_id,
            name,
            thumbnail_url: None,
            tags: Vec::new(),
            subscribed_at: now,
        });
    }

    subs
}

/// Exports subscriptions in standard YouTube CSV format (`Channel ID,Channel URL,Channel title`).
pub fn export_subscriptions_csv(subscriptions: &[Subscription]) -> String {
    let mut out = String::from("Channel ID,Channel URL,Channel title\n");
    for sub in subscriptions {
        let id = csv_escape(&sub.channel_id);
        let url = format!("https://www.youtube.com/channel/{}", sub.channel_id);
        let title = csv_escape(&sub.name);
        out.push_str(&format!("{id},{url},\"{title}\"\n"));
    }
    out
}

/// Parses YouTube Takeout JSON (`[{"kind":"youtube#subscription","snippet":{...}}]`),
/// NewPipe JSON (`{"subscriptions":[{"url":"...","name":"..."}]}`), or a flat JSON array
/// of `{ channelId, name }` objects.
pub fn parse_subscriptions_json(input: &str) -> Vec<Subscription> {
    let Ok(root) = serde_json::from_str::<Value>(input.strip_prefix('\u{feff}').unwrap_or(input))
    else {
        return Vec::new();
    };

    let now = now_millis();
    let mut subs = Vec::new();

    // Case 1: Array at root (Google Takeout `youtube#subscription` or flat array)
    if let Some(arr) = root.as_array() {
        for item in arr {
            if let Some(sub) = parse_json_subscription_item(item, now) {
                subs.push(sub);
            }
        }
        return subs;
    }

    // Case 2: Object with `subscriptions` array (NewPipe / FreeTube JSON)
    if let Some(arr) = root.get("subscriptions").and_then(Value::as_array) {
        for item in arr {
            if let Some(sub) = parse_json_subscription_item(item, now) {
                subs.push(sub);
            }
        }
    }

    subs
}

fn parse_json_subscription_item(item: &Value, now: i64) -> Option<Subscription> {
    // Google Takeout YouTube API shape: `{ snippet: { resourceId: { channelId }, title, thumbnails } }`
    if let Some(snippet) = item.get("snippet") {
        let channel_id = snippet
            .pointer("/resourceId/channelId")
            .or_else(|| snippet.get("channelId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let name = snippet
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(channel_id);
        let thumbnail_url = snippet
            .pointer("/thumbnails/high/url")
            .or_else(|| snippet.pointer("/thumbnails/medium/url"))
            .or_else(|| snippet.pointer("/thumbnails/default/url"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        return Some(Subscription {
            channel_id: channel_id.to_string(),
            name: name.to_string(),
            thumbnail_url,
            tags: Vec::new(),
            subscribed_at: now,
        });
    }

    // Flat / NewPipe shape: `{ channelId | id | url, name | title, thumbnail | thumbnailUrl }`
    let channel_id = item
        .get("channelId")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/'))
        .map(ToString::to_string)
        .or_else(|| {
            item.get("url")
                .and_then(Value::as_str)
                .and_then(extract_channel_id_from_url)
        })?;

    let name = item
        .get("name")
        .or_else(|| item.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&channel_id)
        .to_string();

    let thumbnail_url = item
        .get("thumbnailUrl")
        .or_else(|| item.get("thumbnail"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    Some(Subscription {
        channel_id,
        name,
        thumbnail_url,
        tags: Vec::new(),
        subscribed_at: now,
    })
}

fn extract_channel_id_from_url(url: &str) -> Option<String> {
    if let Some(idx) = url.find("/channel/") {
        let rest = &url[idx + "/channel/".len()..];
        let id = rest.split(['/', '?', '#']).next()?.trim();
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    if let Some(idx) = url.find("channel_id=") {
        let rest = &url[idx + "channel_id=".len()..];
        let id = rest.split('&').next()?.trim();
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    None
}

/// RFC-4180 single-line CSV splitter supporting quoted fields and `""` escapes.
fn parse_csv_row(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else {
            match ch {
                '"' if current.is_empty() => in_quotes = true,
                ',' => {
                    fields.push(std::mem::take(&mut current));
                }
                _ => current.push(ch),
            }
        }
    }
    fields.push(current);
    fields
}

fn csv_escape(input: &str) -> String {
    input.replace('"', "\"\"")
}
