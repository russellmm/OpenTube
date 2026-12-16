//! Privacy-preserving SponsorBlock client using 4-hex-char SHA-256 video ID prefixes.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use ot_domain::{SponsorCategory, SponsorSegment};

pub const DEFAULT_SPONSORBLOCK_URL: &str = "https://sponsor.ajay.app";

pub type Result<T> = std::result::Result<T, SponsorBlockError>;

#[derive(Debug, Error)]
pub enum SponsorBlockError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("SponsorBlock server returned HTTP {status}: {body}")]
    ServerStatus { status: u16, body: String },

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Deserialize)]
struct ApiVideoEntry {
    #[serde(rename = "videoID")]
    video_id: String,
    #[serde(default)]
    segments: Vec<ApiSegment>,
}

#[derive(Debug, Deserialize)]
struct ApiSegment {
    #[serde(rename = "UUID")]
    uuid: String,
    #[serde(rename = "actionType")]
    action_type: String,
    category: SponsorCategory,
    segment: [f64; 2],
    #[serde(default, rename = "videoDuration")]
    video_duration: f64,
}

/// Computes the 4-hex-character SHA-256 prefix sent to SponsorBlock's hash-prefix endpoint.
pub fn video_id_hash_prefix(video_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(video_id.as_bytes());
    let digest = hasher.finalize();
    format!("{:02x}{:02x}", digest[0], digest[1])
}

/// Async client for fetching SponsorBlock skip segments.
#[derive(Clone)]
pub struct SponsorBlockClient {
    http: reqwest::Client,
    base_url: String,
}

impl SponsorBlockClient {
    pub fn new(base_url: impl Into<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent("OpenTube/0.1")
            .build()?;
        let base = base_url.into().trim_end_matches('/').to_string();
        Ok(Self {
            http,
            base_url: if base.is_empty() {
                DEFAULT_SPONSORBLOCK_URL.to_string()
            } else {
                base
            },
        })
    }

    pub fn default_client() -> Result<Self> {
        Self::new(DEFAULT_SPONSORBLOCK_URL)
    }

    /// Fetches SponsorBlock segments for `video_id` matching `categories`.
    /// Returns an empty list on HTTP 404 (no segments submitted for this video).
    pub async fn fetch_segments(
        &self,
        video_id: &str,
        categories: &[SponsorCategory],
    ) -> Result<Vec<SponsorSegment>> {
        if categories.is_empty() {
            return Ok(Vec::new());
        }

        let prefix = video_id_hash_prefix(video_id);
        let category_names: Vec<&str> = categories.iter().map(|c| c.api_name()).collect();
        let categories_json = serde_json::to_string(&category_names)?;
        let url = format!("{}/api/skipSegments/{prefix}", self.base_url);

        let resp = self
            .http
            .get(&url)
            .query(&[("categories", categories_json)])
            .send()
            .await?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }

        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(SponsorBlockError::ServerStatus {
                status: status.as_u16(),
                body: text,
            });
        }

        parse_skip_segments_response(video_id, &text)
    }
}

/// Parses a SponsorBlock `/api/skipSegments/{prefix}` JSON array, returning only
/// segments belonging to `video_id`.
pub fn parse_skip_segments_response(video_id: &str, json_text: &str) -> Result<Vec<SponsorSegment>> {
    let entries: Vec<ApiVideoEntry> = serde_json::from_str(json_text)?;
    let mut out = Vec::new();
    for entry in entries {
        if entry.video_id != video_id {
            continue;
        }
        for seg in entry.segments {
            out.push(SponsorSegment {
                uuid: seg.uuid,
                category: seg.category,
                action_type: seg.action_type,
                start_seconds: seg.segment[0],
                end_seconds: seg.segment[1],
                video_duration: seg.video_duration,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_prefix_is_four_lowercase_hex_chars() {
        let prefix = video_id_hash_prefix("dQw4w9WgXcQ");
        assert_eq!(prefix.len(), 4);
        assert!(prefix.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(prefix, "5f6b");
    }

    #[test]
    fn filters_prefix_bucket_to_exact_video_id() {
        let sample = r#"[
            {
                "videoID": "otherVideo1",
                "segments": [
                    {"UUID": "u0", "actionType": "skip", "category": "sponsor", "segment": [0.0, 5.0], "videoDuration": 100.0}
                ]
            },
            {
                "videoID": "targetVid11",
                "segments": [
                    {"UUID": "u1", "actionType": "skip", "category": "sponsor", "segment": [12.5, 45.0], "videoDuration": 300.0},
                    {"UUID": "u2", "actionType": "skip", "category": "intro", "segment": [0.0, 8.0], "videoDuration": 300.0}
                ]
            }
        ]"#;
        let segs = parse_skip_segments_response("targetVid11", sample).expect("parse");
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].uuid, "u1");
        assert_eq!(segs[0].category, SponsorCategory::Sponsor);
        assert_eq!(segs[0].start_seconds, 12.5);
        assert_eq!(segs[1].category, SponsorCategory::Intro);
    }
}
