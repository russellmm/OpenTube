//! Pure-Rust formatting, escaping, URL extraction, and theme color mapping helpers.

use ot_domain::{AppSettings, SponsorAction, SponsorCategory, SponsorCategorySetting};

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn format_duration(secs: i64) -> String {
    if secs <= 0 {
        return String::new();
    }
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Formats playback seconds as a clock label (`0:00`, `4:12`, `1:05:09`), always returning at least `0:00`.
pub fn format_time_clock(secs: f64) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs.floor() as i64
    } else {
        0
    };
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_views(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3 + 6);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out.push_str(" views");
    out
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_speed(bps: u64) -> String {
    if bps == 0 {
        return String::new();
    }
    format!("{}/s", format_bytes(bps))
}

pub fn now_millis() -> i64 {
    js_sys::Date::now() as i64
}

pub fn format_relative_time(timestamp_ms: i64) -> String {
    if timestamp_ms <= 0 {
        return String::new();
    }
    let diff_sec = (now_millis() - timestamp_ms) / 1000;
    if diff_sec < -60 {
        return "Upcoming".to_string();
    }
    if diff_sec < 60 {
        return "just now".to_string();
    }
    let mins = diff_sec / 60;
    if mins < 60 {
        return if mins == 1 {
            "1 minute ago".to_string()
        } else {
            format!("{mins} minutes ago")
        };
    }
    let hours = mins / 60;
    if hours < 24 {
        return if hours == 1 {
            "1 hour ago".to_string()
        } else {
            format!("{hours} hours ago")
        };
    }
    let days = hours / 24;
    if days < 7 {
        return if days == 1 {
            "1 day ago".to_string()
        } else {
            format!("{days} days ago")
        };
    }
    if days < 30 {
        let weeks = days / 7;
        return if weeks == 1 {
            "1 week ago".to_string()
        } else {
            format!("{weeks} weeks ago")
        };
    }
    let months = days / 30;
    if months < 12 {
        return if months == 1 {
            "1 month ago".to_string()
        } else {
            format!("{months} months ago")
        };
    }
    let years = days / 365;
    if years == 1 {
        "1 year ago".to_string()
    } else {
        format!("{years} years ago")
    }
}

pub fn format_exact_date(timestamp_ms: i64) -> String {
    if timestamp_ms <= 0 {
        return String::new();
    }
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(timestamp_ms as f64));
    d.to_locale_string("en-US", &wasm_bindgen::JsValue::UNDEFINED)
        .as_string()
        .unwrap_or_default()
}

/// Extracts an 11-character YouTube video ID from a pasted URL (`youtube.com/watch?v=...`,
/// `youtu.be/...`, `youtube.com/shorts/...`).
pub fn extract_video_id_from_input(text: &str) -> Option<String> {
    let trimmed = text.trim();
    for marker in ["?v=", "&v=", "youtu.be/", "/shorts/", "/embed/"] {
        if let Some(pos) = trimmed.find(marker) {
            let rest = &trimmed[pos + marker.len()..];
            let candidate: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if candidate.len() == 11 {
                return Some(candidate);
            }
        }
    }
    None
}

/// Extracts a YouTube playlist ID from a pasted `list=PL...` URL.
pub fn extract_playlist_id_from_input(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.contains("watch?v=") {
        return None;
    }
    for marker in ["?list=", "&list="] {
        if let Some(pos) = trimmed.find(marker) {
            let rest = &trimmed[pos + marker.len()..];
            let id: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if id.len() >= 10 {
                return Some(id);
            }
        }
    }
    None
}

/// Formats a video description as HTML with clickable `[data-ts="MM:SS"]` timestamp links.
pub fn render_description_with_timestamps(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 64);
    let bytes = raw.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let prev_is_alnum = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b':');
        if !prev_is_alnum && bytes[i].is_ascii_digit() {
            if let Some((len, ts)) = parse_timestamp_token(&raw[i..]) {
                let after = i + len;
                let next_is_alnum = after < bytes.len()
                    && (bytes[after].is_ascii_alphanumeric() || bytes[after] == b':');
                if !next_is_alnum {
                    let esc = escape_html(ts);
                    out.push_str(&format!(
                        "<button type=\"button\" class=\"timestamp-link\" data-ts=\"{esc}\">{esc}</button>"
                    ));
                    i += len;
                    continue;
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
        i += ch.len_utf8();
    }

    out
}

fn parse_timestamp_token(s: &str) -> Option<(usize, &str)> {
    let mut end = 0;
    for (idx, ch) in s.char_indices() {
        if ch.is_ascii_digit() || ch == ':' {
            end = idx + 1;
        } else {
            break;
        }
    }
    let token = &s[..end];
    let parts: Vec<&str> = token.split(':').collect();
    match parts.as_slice() {
        [m, sec] if (1..=2).contains(&m.len()) && sec.len() == 2 => {
            let s_val = sec.parse::<u32>().ok()?;
            if s_val < 60 {
                Some((end, token))
            } else {
                None
            }
        }
        [h, m, sec] if (1..=2).contains(&h.len()) && m.len() == 2 && sec.len() == 2 => {
            let m_val = m.parse::<u32>().ok()?;
            let s_val = sec.parse::<u32>().ok()?;
            if m_val < 60 && s_val < 60 {
                Some((end, token))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn parse_timestamp_seconds(ts: &str) -> Option<f64> {
    let parts: Vec<f64> = ts.split(':').filter_map(|p| p.parse::<f64>().ok()).collect();
    match parts.as_slice() {
        [m, s] => Some(m * 60.0 + s),
        [h, m, s] => Some(h * 3600.0 + m * 60.0 + s),
        _ => None,
    }
}

/// Extracts `(start_seconds, chapter_title)` pairs from YouTube video description lines
/// such as `"0:14 Gymnastics Foot Movements"` or `"00:14 - Intro"`.
pub fn parse_description_chapters(desc: &str) -> Vec<(f64, String)> {
    let mut chapters = Vec::new();
    for line in desc.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Strip optional leading bullet/bracket characters around the timestamp.
        let cleaned = trimmed.trim_start_matches(['-', '•', '*', '(', '[']).trim_start();
        if let Some((len, ts)) = parse_timestamp_token(cleaned) {
            if let Some(secs) = parse_timestamp_seconds(ts) {
                let rest = cleaned[len..]
                    .trim_start_matches([')', ']', '-', '–', '—', ':', '|', ' '])
                    .trim();
                if !rest.is_empty() {
                    let short: String = rest.chars().take(60).collect();
                    chapters.push((secs, short));
                }
            }
        }
    }
    if chapters.len() < 2 {
        return Vec::new();
    }
    chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
    chapters
}

/// Returns the active chapter title at `secs`, if chapters are available.
pub fn chapter_for_time(chapters: &[(f64, String)], secs: f64) -> Option<&str> {
    let mut current = None;
    for (start, title) in chapters {
        if *start <= secs + 0.5 {
            current = Some(title.as_str());
        } else {
            break;
        }
    }
    current
}

pub fn accent_color_hex(name: &str) -> (&'static str, &'static str) {
    match name {
        "Red" => ("#ef4444", "#dc2626"),
        "Pink" => ("#ec4899", "#db2777"),
        "Purple" => ("#a855f7", "#9333ea"),
        "Indigo" => ("#6366f1", "#4f46e5"),
        "Blue" => ("#3b82f6", "#2563eb"),
        "Cyan" => ("#06b6d4", "#0891b2"),
        "Teal" => ("#14b8a6", "#0d9488"),
        "Green" => ("#22c55e", "#16a34a"),
        "Amber" => ("#f59e0b", "#d97706"),
        "Orange" => ("#f97316", "#ea580c"),
        _ => ("#ef4444", "#dc2626"),
    }
}

pub fn sponsor_color_hex(name: &str) -> &'static str {
    match name {
        "Green" => "#22c55e",
        "Yellow" => "#eab308",
        "Pink" => "#ec4899",
        "Cyan" => "#06b6d4",
        "Blue" => "#3b82f6",
        "Indigo" => "#6366f1",
        "Orange" => "#f97316",
        "Purple" => "#a855f7",
        "Red" => "#ef4444",
        "White" => "#f8fafc",
        _ => "#22c55e",
    }
}

pub fn sponsor_category_setting(
    settings: &AppSettings,
    cat: SponsorCategory,
) -> &SponsorCategorySetting {
    match cat {
        SponsorCategory::Sponsor => &settings.sponsor_block_sponsor,
        SponsorCategory::Selfpromo => &settings.sponsor_block_self_promo,
        SponsorCategory::Interaction => &settings.sponsor_block_interaction,
        SponsorCategory::Intro => &settings.sponsor_block_intro,
        SponsorCategory::Outro => &settings.sponsor_block_outro,
        SponsorCategory::Preview => &settings.sponsor_block_recap,
        SponsorCategory::MusicOfftopic => &settings.sponsor_block_music_off_topic,
        SponsorCategory::Filler => &settings.sponsor_block_filler,
    }
}

pub fn sponsor_action_str(a: SponsorAction) -> &'static str {
    match a {
        SponsorAction::DoNothing => "do_nothing",
        SponsorAction::ShowInSeekBar => "show_in_seek_bar",
        SponsorAction::AutoSkip => "auto_skip",
    }
}

pub fn parse_sponsor_action(s: &str) -> SponsorAction {
    match s {
        "auto_skip" => SponsorAction::AutoSkip,
        "show_in_seek_bar" => SponsorAction::ShowInSeekBar,
        _ => SponsorAction::DoNothing,
    }
}

pub fn thumbnail_url_for(video_id: &str, existing: Option<&str>, pref: &str) -> String {
    let variant = match pref {
        "start" => Some("1.jpg"),
        "middle" => Some("2.jpg"),
        "end" => Some("3.jpg"),
        _ => None,
    };
    if let Some(file) = variant {
        return format!("https://i.ytimg.com/vi/{video_id}/{file}");
    }
    if let Some(url) = existing {
        if !url.is_empty() {
            return url.to_string();
        }
    }
    format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")
}

pub fn format_screenshot_filename(pattern: &str, video_id: &str, video_time_secs: f64) -> String {
    let d = js_sys::Date::new_0();
    let y = format!("{:04}", d.get_full_year());
    let mo = format!("{:02}", d.get_month() + 1);
    let day = format!("{:02}", d.get_date());
    let h = format!("{:02}", d.get_hours());
    let min = format!("{:02}", d.get_minutes());
    let sec = format!("{:02}", d.get_seconds());
    let ts = format!("{}s", video_time_secs.max(0.0).floor() as u64);

    let pat = if pattern.trim().is_empty() {
        "opentube-%I-%Y%M%D-%H%N%S"
    } else {
        pattern.trim()
    };

    pat.replace("%Y", &y)
        .replace("%M", &mo)
        .replace("%D", &day)
        .replace("%H", &h)
        .replace("%N", &min)
        .replace("%S", &sec)
        .replace("%I", video_id)
        .replace("%T", &ts)
}
