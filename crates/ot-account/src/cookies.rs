//! Cookie filtering, Netscape `cookies.txt` parsing, Cookie header formatting,
//! and YouTube `SAPISIDHASH` authorization header computation.

use std::collections::BTreeMap;

use sha1::{Digest, Sha1};

use ot_domain::AccountCookie;

pub const YOUTUBE_ORIGIN: &str = "https://www.youtube.com";

/// Returns `true` for `youtube.com` and any subdomain (`.youtube.com`).
pub fn is_youtube_domain(domain: &str) -> bool {
    let normalized = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    normalized == "youtube.com" || normalized.ends_with(".youtube.com")
}

/// Returns cookies that are not expired at `now_unix_secs` (`expires <= 0` means session cookie).
pub fn active_cookies(cookies: &[AccountCookie], now_unix_secs: i64) -> Vec<AccountCookie> {
    cookies
        .iter()
        .filter(|c| c.expires <= 0 || c.expires > now_unix_secs)
        .cloned()
        .collect()
}

/// Returns `true` when either `SAPISID` or `__Secure-3PAPISID` is present.
pub fn has_sapisid(cookies: &[AccountCookie]) -> bool {
    cookies
        .iter()
        .any(|c| (c.name == "SAPISID" || c.name == "__Secure-3PAPISID") && !c.value.is_empty())
}

/// Parses a Netscape `cookies.txt` file, keeping only `youtube.com` cookies.
pub fn parse_cookies_txt(text: &str) -> Vec<AccountCookie> {
    let mut cookies = Vec::new();

    for raw_line in text.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        let mut http_only = false;
        if let Some(stripped) = line.strip_prefix("#HttpOnly_") {
            line = stripped;
            http_only = true;
        } else if line.starts_with('#') {
            continue;
        }

        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 7 {
            continue;
        }

        let domain = parts[0];
        if !is_youtube_domain(domain) {
            continue;
        }

        let path = if parts[2].is_empty() { "/" } else { parts[2] };
        let secure = parts[3].eq_ignore_ascii_case("TRUE");
        let expires = parts[4].parse::<i64>().unwrap_or(0);
        let name = parts[5];
        let value = parts[6..].join("\t");

        if name.is_empty() {
            continue;
        }

        cookies.push(AccountCookie {
            name: name.to_string(),
            value,
            domain: domain.to_string(),
            path: path.to_string(),
            expires,
            http_only,
            secure,
            same_site: None,
        });
    }

    cookies
}

/// Builds a `Cookie` HTTP header value for `youtube.com`, mirroring `__Secure-3PAPISID`
/// as `SAPISID` if only the secure variant is present.
pub fn build_cookie_header(cookies: &[AccountCookie], now_unix_secs: i64) -> Option<String> {
    let active = active_cookies(cookies, now_unix_secs);
    if !has_sapisid(&active) {
        return None;
    }

    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for cookie in active {
        map.insert(cookie.name, cookie.value);
    }

    if !map.contains_key("SAPISID") {
        if let Some(secure_3p) = map.get("__Secure-3PAPISID").cloned() {
            map.insert("SAPISID".to_string(), secure_3p);
        }
    }

    let header = map
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");

    Some(header)
}

/// Computes a single YouTube `SAPISIDHASH` token:
/// `SAPISIDHASH {timestamp_secs}_{sha1_hex("{timestamp_secs} {sapisid} {origin}")}`.
pub fn compute_sapisidhash(sapisid: &str, origin: &str, timestamp_secs: u64) -> String {
    let hash = sha1_hex(&format!("{timestamp_secs} {sapisid} {origin}"));
    format!("SAPISIDHASH {timestamp_secs}_{hash}")
}

/// Builds the full InnerTube `Authorization` header (`SAPISIDHASH`, plus `SAPISID1PHASH` and
/// `SAPISID3PHASH` when their cookies are present) from a cookie slice.
pub fn sapisidhash_header_for_cookies(
    cookies: &[AccountCookie],
    origin: &str,
    now_unix_secs: i64,
) -> Option<String> {
    let active = active_cookies(cookies, now_unix_secs);
    let ts = now_unix_secs.max(0) as u64;

    let sapisid = active
        .iter()
        .find(|c| c.name == "SAPISID")
        .or_else(|| active.iter().find(|c| c.name == "__Secure-3PAPISID"))
        .map(|c| c.value.as_str())
        .filter(|v| !v.is_empty())?;

    let mut parts = vec![compute_sapisidhash(sapisid, origin, ts)];

    if let Some(v1p) = active
        .iter()
        .find(|c| c.name == "__Secure-1PAPISID" && !c.value.is_empty())
        .map(|c| c.value.as_str())
    {
        let h = sha1_hex(&format!("{ts} {v1p} {origin}"));
        parts.push(format!("SAPISID1PHASH {ts}_{h}"));
    }

    if let Some(v3p) = active
        .iter()
        .find(|c| c.name == "__Secure-3PAPISID" && !c.value.is_empty())
        .map(|c| c.value.as_str())
    {
        let h = sha1_hex(&format!("{ts} {v3p} {origin}"));
        parts.push(format!("SAPISID3PHASH {ts}_{h}"));
    }

    Some(parts.join(" "))
}

fn sha1_hex(input: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_youtube_domains_strictly() {
        assert!(is_youtube_domain(".youtube.com"));
        assert!(is_youtube_domain("youtube.com"));
        assert!(is_youtube_domain("www.youtube.com"));
        assert!(is_youtube_domain("MUSIC.YOUTUBE.COM"));
        assert!(!is_youtube_domain("notyoutube.com"));
        assert!(!is_youtube_domain(".google.com"));
    }

    #[test]
    fn parses_netscape_cookies_txt_and_mirrors_sapisid() {
        let sample = "\
# Netscape HTTP Cookie File
.google.com\tTRUE\t/\tTRUE\t2147483647\tSID\tgoogle_sid
#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t2147483647\t__Secure-3PAPISID\tabc123/xyz
.youtube.com\tTRUE\t/\tTRUE\t100\tEXPIRED_COOKIE\told
.youtube.com\tTRUE\t/\tFALSE\t0\tVISITOR_INFO1_LIVE\tvis999
";
        let cookies = parse_cookies_txt(sample);
        assert_eq!(cookies.len(), 3);
        assert!(cookies[0].http_only);
        assert!(has_sapisid(&cookies));

        let header = build_cookie_header(&cookies, 1_700_000_000).expect("header built");
        assert!(header.contains("SAPISID=abc123/xyz"));
        assert!(header.contains("__Secure-3PAPISID=abc123/xyz"));
        assert!(header.contains("VISITOR_INFO1_LIVE=vis999"));
        assert!(!header.contains("EXPIRED_COOKIE"));
        assert!(!header.contains("google_sid"));
    }

    #[test]
    fn computes_deterministic_sapisidhash() {
        let token = compute_sapisidhash("test_sapisid", YOUTUBE_ORIGIN, 1_700_000_000);
        // SHA1("1700000000 test_sapisid https://www.youtube.com")
        assert!(token.starts_with("SAPISIDHASH 1700000000_"));
        assert_eq!(token.len(), "SAPISIDHASH 1700000000_".len() + 40);
    }
}
