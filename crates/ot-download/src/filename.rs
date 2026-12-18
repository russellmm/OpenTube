//! Cross-platform filename sanitization and Downloads folder resolution.

use std::path::{Path, PathBuf};

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Resolves the OS default Downloads directory (falling back to home or `.`).
pub fn default_downloads_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let p = PathBuf::from(profile).join("Downloads");
            if p.exists() {
                return p;
            }
            return p;
        }
    }
    #[cfg(unix)]
    {
        if let Ok(xdg) = std::env::var("XDG_DOWNLOAD_DIR") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join("Downloads");
        }
    }
    PathBuf::from("Downloads")
}

/// Sanitizes a video title into a clean, cross-platform filename stem (safe on Windows & Linux).
pub fn sanitize_filename_stem(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(160));
    let mut prev_space = false;

    for ch in raw.chars() {
        let forbidden = matches!(
            ch,
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
        ) || ch.is_control();
        let mapped = if forbidden { ' ' } else { ch };

        if mapped.is_whitespace() {
            if !prev_space && !cleaned.is_empty() {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(mapped);
            prev_space = false;
        }

        if cleaned.chars().count() >= 140 {
            break;
        }
    }

    let trimmed = cleaned.trim_matches(|c: char| c.is_whitespace() || c == '.');
    let mut stem = if trimmed.is_empty() {
        "OpenTube_Video".to_string()
    } else {
        trimmed.to_string()
    };

    let upper = stem.to_ascii_uppercase();
    if WINDOWS_RESERVED.contains(&upper.as_str()) {
        stem.push('_');
    }
    stem
}

/// Builds a suggested filename like `My Video Title [1080p].mp4` or `My Song.mp3`.
pub fn suggested_filename(title: &str, suffix: Option<&str>, ext: &str) -> String {
    let stem = sanitize_filename_stem(title);
    let clean_ext = ext.trim_start_matches('.').to_ascii_lowercase();
    match suffix.filter(|s| !s.trim().is_empty()) {
        Some(tag) => format!("{stem} [{tag}].{clean_ext}"),
        None => format!("{stem}.{clean_ext}"),
    }
}

/// Returns a non-colliding file path in `dir` by appending ` (2)`, ` (3)`, etc. if needed.
pub fn resolve_unique_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("OpenTube_Video");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");

    for idx in 2..10_000 {
        let next_name = if ext.is_empty() {
            format!("{stem} ({idx})")
        } else {
            format!("{stem} ({idx}).{ext}")
        };
        let next = dir.join(next_name);
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}_{}.{ext}", uuid::Uuid::new_v4()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_windows_forbidden_chars_and_reserved_names() {
        assert_eq!(
            sanitize_filename_stem("Rust: Fast/Safe? <2026> *Demo*..."),
            "Rust Fast Safe 2026 Demo"
        );
        assert_eq!(sanitize_filename_stem("CON"), "CON_");
        assert_eq!(sanitize_filename_stem("   ...  "), "OpenTube_Video");
    }

    #[test]
    fn resolves_unique_filenames_without_clobbering() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("clip.mp4"), b"1").expect("write");
        let next = resolve_unique_path(dir.path(), "clip.mp4");
        assert_eq!(next.file_name().and_then(|n| n.to_str()), Some("clip (2).mp4"));
    }
}
