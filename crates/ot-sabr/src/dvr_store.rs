//! Ephemeral per-session disk-backed DVR media container (`<temp_dir>/opentube-dvr/`).
//!
//! Stores spilled SABR video/audio segments sequentially in a temporary local container file
//! while keeping RAM usage bounded (~96 MiB hot cache per track). This lets OpenTube buffer
//! multi-gigabyte 4K60 streams (e.g. 2+ GB) like a local DVR so forward playback and scrubbing
//! back/forward into previously buffered portions serve at gigabytes/sec with zero re-downloads.
//!
//! Files are deleted automatically when the playback session drops, and any orphaned files from
//! prior crashed runs are swept on proxy startup.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use uuid::Uuid;

/// Default maximum disk budget per active playback session (3 GiB — enough to hold an entire
/// 2.2+ GB 4K60 video locally in the DVR container).
pub const DEFAULT_MAX_DVR_DISK_BYTES: u64 = 3 * 1024 * 1024 * 1024;

const DVR_SUBDIR_NAME: &str = "opentube-dvr";
const DVR_FILE_PREFIX: &str = "sabr-";
const DVR_FILE_SUFFIX: &str = ".dvr";

struct DvrWriter {
    file: File,
    write_pos: u64,
}

/// Thread-safe append-only temporary DVR container file with independent read and write handles.
///
/// Uses standard `Seek` + `Read`/`Write` on separate `File` handles so concurrent readers and
/// background spill writers never share an OS file cursor on Windows or Unix.
#[derive(Debug)]
pub struct DvrStore {
    path: PathBuf,
    writer: Mutex<Option<DvrWriter>>,
    reader: Mutex<Option<File>>,
    bytes_written: AtomicU64,
    max_bytes: u64,
}

impl std::fmt::Debug for DvrWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DvrWriter")
            .field("write_pos", &self.write_pos)
            .finish()
    }
}

impl DvrStore {
    /// Returns the shared temporary directory used for ephemeral OpenTube DVR containers.
    pub fn dvr_dir() -> PathBuf {
        std::env::temp_dir().join(DVR_SUBDIR_NAME)
    }

    /// Removes orphaned `sabr-*.dvr` files left behind by previous crashed OpenTube processes.
    /// Live files belonging to the current process (or another running instance) are preserved.
    pub fn cleanup_stale_files() {
        let dir = Self::dvr_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        let my_pid = std::process::id();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(rest) = name
                .strip_prefix(DVR_FILE_PREFIX)
                .and_then(|s| s.strip_suffix(DVR_FILE_SUFFIX))
            else {
                continue;
            };
            let owner_pid = rest
                .split('-')
                .next()
                .and_then(|p| p.parse::<u32>().ok());
            if owner_pid == Some(my_pid) {
                continue;
            }
            #[cfg(unix)]
            if let Some(pid) = owner_pid {
                if Path::new(&format!("/proc/{pid}")).exists() {
                    continue;
                }
            }
            // On Windows, `remove_file` safely returns a sharing violation if another live
            // OpenTube instance holds the file open, and deletes orphaned files cleanly.
            let _ = fs::remove_file(&path);
        }
    }

    /// Creates a new ephemeral DVR container file in `<temp_dir>/opentube-dvr/`.
    pub fn create(max_bytes: u64) -> io::Result<Self> {
        let dir = Self::dvr_dir();
        Self::create_in(&dir, max_bytes)
    }

    /// Creates a new ephemeral DVR container file inside `dir`.
    pub fn create_in(dir: &Path, max_bytes: u64) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let pid = std::process::id();
        let filename = format!("{DVR_FILE_PREFIX}{pid}-{}{DVR_FILE_SUFFIX}", Uuid::new_v4());
        let path = dir.join(filename);

        let write_file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .read(true)
            .open(&path)?;
        let read_file = OpenOptions::new().read(true).open(&path)?;

        Ok(Self {
            path,
            writer: Mutex::new(Some(DvrWriter {
                file: write_file,
                write_pos: 0,
            })),
            reader: Mutex::new(Some(read_file)),
            bytes_written: AtomicU64::new(0),
            max_bytes,
        })
    }

    /// Current total bytes persisted into this session's DVR container file.
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written.load(Ordering::Acquire)
    }

    /// Configured maximum disk budget for this DVR container.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Remaining byte headroom before reaching `max_bytes`.
    pub fn remaining_bytes(&self) -> u64 {
        self.max_bytes.saturating_sub(self.bytes_written())
    }

    /// Returns true if `len` bytes fit within the container's disk budget.
    pub fn can_fit(&self, len: usize) -> bool {
        self.bytes_written().saturating_add(len as u64) <= self.max_bytes
    }

    /// Path of the underlying ephemeral container file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends `data` to the DVR container file and returns its starting file offset.
    /// Returns `Ok(None)` if writing `data` would exceed `max_bytes`.
    pub fn append(&self, data: &[u8]) -> io::Result<Option<u64>> {
        if data.is_empty() {
            return Ok(Some(self.bytes_written()));
        }
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| io::Error::other("dvr writer lock poisoned"))?;
        let Some(writer) = guard.as_mut() else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "dvr store closed"));
        };
        let next_end = writer.write_pos.saturating_add(data.len() as u64);
        if next_end > self.max_bytes {
            return Ok(None);
        }
        let offset = writer.write_pos;
        writer.file.seek(SeekFrom::Start(offset))?;
        writer.file.write_all(data)?;
        writer.write_pos = next_end;
        self.bytes_written.store(next_end, Ordering::Release);
        Ok(Some(offset))
    }

    /// Reads exactly `len` bytes starting at `file_offset` from the DVR container file.
    pub fn read_exact_at(&self, file_offset: u64, len: usize) -> io::Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut guard = self
            .reader
            .lock()
            .map_err(|_| io::Error::other("dvr reader lock poisoned"))?;
        let Some(reader) = guard.as_mut() else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "dvr store closed"));
        };
        let mut buf = vec![0u8; len];
        reader.seek(SeekFrom::Start(file_offset))?;
        reader.read_exact(&mut buf)?;
        Ok(buf)
    }
}

impl Drop for DvrStore {
    fn drop(&mut self) {
        // Close both file handles BEFORE removing the file so Windows permits immediate unlink.
        if let Ok(mut w) = self.writer.lock() {
            *w = None;
        }
        if let Ok(mut r) = self.reader.lock() {
            *r = None;
        }
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_read_budget_and_drop_cleanup_work() {
        let dir = std::env::temp_dir().join(format!("ot-dvr-test-{}", Uuid::new_v4()));
        let store = DvrStore::create_in(&dir, 1024).expect("create dvr store");
        let path = store.path().to_path_buf();
        assert!(path.exists());

        let off1 = store.append(b"hello world").unwrap().expect("fit 1");
        assert_eq!(off1, 0);
        let off2 = store.append(&vec![0xAB; 500]).unwrap().expect("fit 2");
        assert_eq!(off2, 11);
        assert_eq!(store.bytes_written(), 511);

        // Exceeds budget (511 + 600 > 1024) -> Ok(None)
        assert!(store.append(&vec![0xCD; 600]).unwrap().is_none());

        assert_eq!(store.read_exact_at(off1, 11).unwrap(), b"hello world");
        assert_eq!(store.read_exact_at(off2 + 10, 4).unwrap(), vec![0xAB; 4]);

        drop(store);
        assert!(!path.exists(), "dvr container file must be deleted on drop");
        let _ = fs::remove_dir_all(&dir);
    }
}
