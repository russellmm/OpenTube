//! Sandboxed JavaScript evaluator (pure-Rust Boa engine) and on-disk cache for
//! YouTube player script (`base.js`) signature and `n`-throttle parameter deciphering.

use std::path::{Path, PathBuf};

use boa_engine::{Context, Source};
use thiserror::Error;
use url::Url;

pub type Result<T> = std::result::Result<T, PlayerJsError>;

const DEFAULT_MAX_LOOP_ITERATIONS: u64 = 100_000;
const DEFAULT_MAX_RECURSION: usize = 256;

#[derive(Debug, Error)]
pub enum PlayerJsError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JS evaluation error: {0}")]
    JsEval(String),

    #[error("URL error: {0}")]
    Url(#[from] url::ParseError),

    #[error("Invalid player cache key: {0}")]
    InvalidCacheKey(String),
}

/// On-disk cache for downloaded YouTube `base.js` player scripts.
#[derive(Debug, Clone)]
pub struct PlayerScriptCache {
    dir: PathBuf,
}

impl PlayerScriptCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn key_path(&self, player_id: &str) -> Result<PathBuf> {
        if player_id.is_empty()
            || !player_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(PlayerJsError::InvalidCacheKey(player_id.to_string()));
        }
        Ok(self.dir.join(format!("{player_id}.js")))
    }

    pub fn get(&self, player_id: &str) -> Result<Option<String>> {
        let path = self.key_path(player_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(std::fs::read_to_string(path)?))
    }

    pub fn put(&self, player_id: &str, script: &str) -> Result<()> {
        let path = self.key_path(player_id)?;
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(path, script)?;
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// Extracts a player script path such as `/s/player/abcdef12/player_ias.vflset/en_US/base.js`
/// from YouTube watch page HTML or `ytcfg`.
pub fn extract_player_js_url(html: &str) -> Option<String> {
    for marker in ["\"jsUrl\":\"", "\"PLAYER_JS_URL\":\""] {
        if let Some(start) = html.find(marker) {
            let rest = &html[start + marker.len()..];
            if let Some(end) = rest.find('"') {
                let raw = rest[..end].replace("\\/", "/");
                if raw.starts_with("http://") || raw.starts_with("https://") {
                    return Some(raw);
                }
                if raw.starts_with('/') {
                    return Some(format!("https://www.youtube.com{raw}"));
                }
            }
        }
    }
    None
}

/// Extracts the player revision hash (e.g. `abcdef12`) from a player JS URL.
pub fn extract_player_id(player_url: &str) -> Option<String> {
    let marker = "/s/player/";
    let start = player_url.find(marker)? + marker.len();
    let rest = &player_url[start..];
    let id = rest.split('/').next()?;
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

/// Executes an isolated JavaScript expression/snippet inside a fresh Boa VM with strict
/// loop and recursion limits, returning its string result.
pub fn eval_sandboxed_string(code: &str) -> Result<String> {
    eval_sandboxed_string_with_limits(code, DEFAULT_MAX_LOOP_ITERATIONS, DEFAULT_MAX_RECURSION)
}

pub fn eval_sandboxed_string_with_limits(
    code: &str,
    max_loop_iterations: u64,
    max_recursion: usize,
) -> Result<String> {
    let mut context = Context::default();
    context
        .runtime_limits_mut()
        .set_loop_iteration_limit(max_loop_iterations);
    context
        .runtime_limits_mut()
        .set_recursion_limit(max_recursion);

    let val = context
        .eval(Source::from_bytes(code.as_bytes()))
        .map_err(|e| PlayerJsError::JsEval(e.to_string()))?;

    let js_str = val
        .to_string(&mut context)
        .map_err(|e| PlayerJsError::JsEval(e.to_string()))?;
    Ok(js_str.to_std_string_escaped())
}

/// Decodes a YouTube `signatureCipher` query string (`s=...&sp=sig&url=...`) into its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureCipherParts {
    pub url: String,
    pub sig_param: String,
    pub encrypted_sig: String,
}

pub fn parse_signature_cipher(cipher: &str) -> Option<SignatureCipherParts> {
    let mut url = None;
    let mut sig_param = String::from("signature");
    let mut encrypted_sig = None;

    for (k, v) in url::form_urlencoded::parse(cipher.as_bytes()) {
        match k.as_ref() {
            "url" => url = Some(v.into_owned()),
            "sp" => sig_param = v.into_owned(),
            "s" => encrypted_sig = Some(v.into_owned()),
            _ => {}
        }
    }

    Some(SignatureCipherParts {
        url: url?,
        sig_param,
        encrypted_sig: encrypted_sig?,
    })
}

/// Appends a deciphered signature parameter and optionally replaces the `n` query parameter
/// on a stream URL.
pub fn apply_deciphered_params(
    base_url: &str,
    sig_param: Option<(&str, &str)>,
    new_n: Option<&str>,
) -> Result<String> {
    let mut parsed = Url::parse(base_url)?;
    let mut pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if let Some((sp, sig)) = sig_param {
        pairs.retain(|(k, _)| k != sp);
        pairs.push((sp.to_string(), sig.to_string()));
    }

    if let Some(n_val) = new_n {
        let mut replaced = false;
        for (k, v) in &mut pairs {
            if k == "n" {
                *v = n_val.to_string();
                replaced = true;
            }
        }
        if !replaced {
            pairs.push(("n".to_string(), n_val.to_string()));
        }
    }

    parsed.query_pairs_mut().clear().extend_pairs(pairs);
    Ok(parsed.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandboxed_eval_executes_js_transforms() {
        let out = eval_sandboxed_string(
            r#"
            (function(s) {
                return s.split('').reverse().join('');
            })("ebuTnepO")
            "#,
        )
        .expect("eval js");
        assert_eq!(out, "OpenTube");
    }

    #[test]
    fn sandboxed_eval_aborts_infinite_loops() {
        let err = eval_sandboxed_string_with_limits("while (true) {}", 500, 32)
            .expect_err("infinite loop must fail");
        assert!(matches!(err, PlayerJsError::JsEval(_)));
    }

    #[test]
    fn cache_round_trip_and_key_validation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cache = PlayerScriptCache::new(tmp.path());

        assert!(cache.get("../escape").is_err());
        assert_eq!(cache.get("a1b2c3d4").unwrap(), None);

        cache.put("a1b2c3d4", "var x = 1;").unwrap();
        assert_eq!(cache.get("a1b2c3d4").unwrap().as_deref(), Some("var x = 1;"));
    }

    #[test]
    fn extracts_player_url_and_id() {
        let html = r#"{"jsUrl":"\/s\/player\/9f8e7d6c\/player_ias.vflset\/en_US\/base.js"}"#;
        let url = extract_player_js_url(html).expect("url");
        assert_eq!(
            url,
            "https://www.youtube.com/s/player/9f8e7d6c/player_ias.vflset/en_US/base.js"
        );
        assert_eq!(extract_player_id(&url).as_deref(), Some("9f8e7d6c"));
    }

    #[test]
    fn parses_signature_cipher_and_applies_params() {
        let cipher = "s=ENC_SIG&sp=sig&url=https%3A%2F%2Frr1.googlevideo.com%2Fvideoplayback%3Fid%3D1%26n%3Dold_n";
        let parts = parse_signature_cipher(cipher).expect("parts");
        assert_eq!(parts.sig_param, "sig");
        assert_eq!(parts.encrypted_sig, "ENC_SIG");

        let final_url =
            apply_deciphered_params(&parts.url, Some((&parts.sig_param, "DEC_SIG")), Some("new_n"))
                .expect("apply");
        assert!(final_url.contains("sig=DEC_SIG"));
        assert!(final_url.contains("n=new_n"));
        assert!(!final_url.contains("old_n"));
    }
}
