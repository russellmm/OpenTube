//! Headless Chromium cookie extraction over `--remote-debugging-pipe`.
//!
//! Chromium reads NUL-terminated JSON-RPC commands from fd 3 and writes NUL-terminated
//! JSON-RPC replies to fd 4. No TCP port is opened at any point, preventing other local
//! processes or web pages from connecting to the DevTools session.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

use ot_domain::AccountCookie;

use crate::error::{AccountError, Result};

const CDP_TIMEOUT: Duration = Duration::from_secs(15);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Deserialize)]
struct CdpCookie {
    name: String,
    value: String,
    domain: String,
    #[serde(default = "default_path")]
    path: String,
    #[serde(default)]
    expires: f64,
    #[serde(default, rename = "httpOnly")]
    http_only: bool,
    #[serde(default)]
    secure: bool,
    #[serde(default, rename = "sameSite")]
    same_site: Option<String>,
}

fn default_path() -> String {
    "/".to_string()
}

/// Launches `browser` headless against `profile_dir` over a private `--remote-debugging-pipe`,
/// fetches all cookies via `Storage.getCookies`, and closes the browser cleanly via `Browser.close`.
///
/// The profile directory must not be locked by another running browser window.
pub fn read_profile_cookies(browser: &Path, profile_dir: &Path) -> Result<Vec<AccountCookie>> {
    let mut session = platform::spawn_cdp_pipe_browser(browser, profile_dir)?;

    let (tx, rx) = mpsc::channel::<Result<Value>>();
    let mut reader_file = session.from_browser.take().ok_or_else(|| {
        AccountError::CdpPipe("Missing CDP reader pipe".into())
    })?;

    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let mut acc = Vec::new();
        loop {
            match reader_file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    acc.extend_from_slice(&buf[..n]);
                    while let Some(pos) = acc.iter().position(|&b| b == 0) {
                        let raw: Vec<u8> = acc.drain(..pos).collect();
                        acc.drain(..1); // consume NUL delimiter
                        if raw.is_empty() {
                            continue;
                        }
                        if let Ok(val) = serde_json::from_slice::<Value>(&raw) {
                            if tx.send(Ok(val)).is_err() {
                                return;
                            }
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(AccountError::CdpPipe(format!("Pipe read failed: {e}"))));
                    break;
                }
            }
        }
    });

    let result = (|| -> Result<Vec<AccountCookie>> {
        let writer = session.to_browser.as_mut().ok_or_else(|| {
            AccountError::CdpPipe("Missing CDP writer pipe".into())
        })?;

        send_cdp_command(writer, 1, "Storage.getCookies", json!({}))?;
        let reply = wait_for_reply(&rx, 1, CDP_TIMEOUT)?;

        let raw_cookies = reply
            .get("cookies")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let parsed: Vec<CdpCookie> = serde_json::from_value(raw_cookies)?;

        let cookies = parsed
            .into_iter()
            .map(|c| AccountCookie {
                name: c.name,
                value: c.value,
                domain: c.domain,
                path: c.path,
                expires: if c.expires > 0.0 && c.expires.is_finite() {
                    c.expires.floor() as i64
                } else {
                    0
                },
                http_only: c.http_only,
                secure: c.secure,
                same_site: c.same_site,
            })
            .collect();

        Ok(cookies)
    })();

    // Always ask Chromium to shut down cleanly, even if Storage.getCookies failed.
    if let Some(writer) = session.to_browser.as_mut() {
        let _ = send_cdp_command(writer, 2, "Browser.close", json!({}));
    }
    session.to_browser.take();
    session.wait_or_kill(EXIT_TIMEOUT);

    result
}

fn send_cdp_command(writer: &mut File, id: u64, method: &str, params: Value) -> Result<()> {
    let mut payload = serde_json::to_vec(&json!({
        "id": id,
        "method": method,
        "params": params,
    }))?;
    payload.push(0);
    writer
        .write_all(&payload)
        .map_err(|e| AccountError::CdpPipe(format!("Failed to write {method}: {e}")))?;
    writer
        .flush()
        .map_err(|e| AccountError::CdpPipe(format!("Failed to flush {method}: {e}")))?;
    Ok(())
}

fn wait_for_reply(rx: &mpsc::Receiver<Result<Value>>, expected_id: u64, timeout: Duration) -> Result<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(AccountError::CdpPipe("Timed out waiting for DevTools reply".into()));
        }

        match rx.recv_timeout(remaining) {
            Ok(Ok(msg)) => {
                if msg.get("id").and_then(Value::as_u64) != Some(expected_id) {
                    continue;
                }
                if let Some(err) = msg.get("error") {
                    let message = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Unknown CDP error");
                    return Err(AccountError::CdpPipe(message.to_string()));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(AccountError::CdpPipe("Timed out waiting for DevTools reply".into()));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(AccountError::CdpPipe(
                    "The browser closed before replying over the DevTools pipe".into(),
                ));
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::path::Path;
    use std::ptr;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
        PROCESS_INFORMATION, STARTUPINFOW,
    };

    use crate::error::{AccountError, Result};

    // MSVC CRT file descriptor flags for `STARTUPINFOW.lpReserved2` inheritance.
    const FOPEN: u8 = 0x01;
    const FPIPE: u8 = 0x08;

    pub struct CdpProcess {
        process_handle: HANDLE,
        pub to_browser: Option<File>,
        pub from_browser: Option<File>,
    }

    impl CdpProcess {
        pub fn wait_or_kill(&mut self, timeout: Duration) {
            if self.process_handle.is_null() {
                return;
            }
            let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            // SAFETY: Valid process handle owned by CdpProcess.
            unsafe {
                let status = WaitForSingleObject(self.process_handle, ms);
                if status != WAIT_OBJECT_0 {
                    TerminateProcess(self.process_handle, 1);
                    WaitForSingleObject(self.process_handle, 2000);
                }
                CloseHandle(self.process_handle);
            }
            self.process_handle = ptr::null_mut();
        }
    }

    impl Drop for CdpProcess {
        fn drop(&mut self) {
            if !self.process_handle.is_null() {
                self.wait_or_kill(Duration::from_millis(500));
            }
        }
    }

    pub fn spawn_cdp_pipe_browser(browser: &Path, profile_dir: &Path) -> Result<CdpProcess> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: ptr::null_mut(),
            bInheritHandle: 1,
        };

        let mut child_read: HANDLE = ptr::null_mut();
        let mut parent_write: HANDLE = ptr::null_mut();
        let mut parent_read: HANDLE = ptr::null_mut();
        let mut child_write: HANDLE = ptr::null_mut();

        // SAFETY: Creating two anonymous pipes and clearing inheritability on the parent ends.
        unsafe {
            if CreatePipe(&mut child_read, &mut parent_write, &sa, 0) == 0 {
                return Err(AccountError::CdpPipe(format!(
                    "CreatePipe(to_browser) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
            if SetHandleInformation(parent_write, HANDLE_FLAG_INHERIT, 0) == 0 {
                CloseHandle(child_read);
                CloseHandle(parent_write);
                return Err(AccountError::CdpPipe(format!(
                    "SetHandleInformation(parent_write) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            if CreatePipe(&mut parent_read, &mut child_write, &sa, 0) == 0 {
                CloseHandle(child_read);
                CloseHandle(parent_write);
                return Err(AccountError::CdpPipe(format!(
                    "CreatePipe(from_browser) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
            if SetHandleInformation(parent_read, HANDLE_FLAG_INHERIT, 0) == 0 {
                CloseHandle(child_read);
                CloseHandle(parent_write);
                CloseHandle(parent_read);
                CloseHandle(child_write);
                return Err(AccountError::CdpPipe(format!(
                    "SetHandleInformation(parent_read) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
        }

        // Build MSVC CRT lpReserved2 block exposing child_read as fd 3 and child_write as fd 4.
        let mut reserved2 = build_crt_fd_block(child_read, child_write);

        let mut si: STARTUPINFOW = unsafe { zeroed() };
        si.cb = size_of::<STARTUPINFOW>() as u32;
        si.cbReserved2 = reserved2.len() as u16;
        si.lpReserved2 = reserved2.as_mut_ptr();

        let mut pi: PROCESS_INFORMATION = unsafe { zeroed() };

        let mut user_data_arg = String::from("--user-data-dir=");
        user_data_arg.push_str(&profile_dir.to_string_lossy());

        let args = [
            browser.to_string_lossy().into_owned(),
            user_data_arg,
            "--headless".to_string(),
            "--remote-debugging-pipe".to_string(),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
            "about:blank".to_string(),
        ];

        let cmdline = format_windows_cmdline(&args);
        let mut cmdline_w: Vec<u16> = OsStr::new(&cmdline).encode_wide().chain(Some(0)).collect();
        let app_w: Vec<u16> = browser.as_os_str().encode_wide().chain(Some(0)).collect();

        // SAFETY: Valid UTF-16 buffers, valid STARTUPINFOW with lpReserved2 alive across the call.
        let created = unsafe {
            CreateProcessW(
                app_w.as_ptr(),
                cmdline_w.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                1, // bInheritHandles = TRUE
                CREATE_NO_WINDOW,
                ptr::null(),
                ptr::null(),
                &si,
                &mut pi,
            )
        };

        // Parent no longer needs the child ends of the pipes.
        unsafe {
            CloseHandle(child_read);
            CloseHandle(child_write);
        }

        if created == 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                CloseHandle(parent_write);
                CloseHandle(parent_read);
            }
            return Err(AccountError::CdpPipe(format!(
                "CreateProcessW failed for {}: {err}",
                browser.display()
            )));
        }

        unsafe {
            CloseHandle(pi.hThread);
        }

        // SAFETY: parent_write and parent_read are valid owned OS handles.
        let to_browser = unsafe { File::from_raw_handle(parent_write as _) };
        let from_browser = unsafe { File::from_raw_handle(parent_read as _) };

        Ok(CdpProcess {
            process_handle: pi.hProcess,
            to_browser: Some(to_browser),
            from_browser: Some(from_browser),
        })
    }

    fn build_crt_fd_block(fd3_handle: HANDLE, fd4_handle: HANDLE) -> Vec<u8> {
        let count: u32 = 5; // fds 0, 1, 2, 3, 4
        let ptr_size = size_of::<isize>();
        let mut buf = Vec::with_capacity(4 + (count as usize) * (1 + ptr_size));

        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&[0u8, 0u8, 0u8, FOPEN | FPIPE, FOPEN | FPIPE]);

        let handles: [isize; 5] = [
            INVALID_HANDLE_VALUE as isize,
            INVALID_HANDLE_VALUE as isize,
            INVALID_HANDLE_VALUE as isize,
            fd3_handle as isize,
            fd4_handle as isize,
        ];
        for h in handles {
            buf.extend_from_slice(&h.to_le_bytes());
        }
        buf
    }

    fn format_windows_cmdline(args: &[String]) -> String {
        args.iter()
            .map(|a| quote_windows_arg(a))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn quote_windows_arg(arg: &str) -> String {
        if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
            return arg.to_string();
        }
        let mut out = String::from("\"");
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    for _ in 0..(backslashes * 2 + 1) {
                        out.push('\\');
                    }
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    for _ in 0..backslashes {
                        out.push('\\');
                    }
                    backslashes = 0;
                    out.push(ch);
                }
            }
        }
        for _ in 0..(backslashes * 2) {
            out.push('\\');
        }
        out.push('"');
        out
    }
}

#[cfg(unix)]
mod platform {
    use std::fs::File;
    use std::os::unix::io::{FromRawFd, RawFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use crate::error::{AccountError, Result};

    pub struct CdpProcess {
        child: Child,
        pub to_browser: Option<File>,
        pub from_browser: Option<File>,
    }

    impl CdpProcess {
        pub fn wait_or_kill(&mut self, timeout: Duration) {
            let deadline = Instant::now() + timeout;
            loop {
                match self.child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            let _ = self.child.kill();
                            let _ = self.child.wait();
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => return,
                }
            }
        }
    }

    impl Drop for CdpProcess {
        fn drop(&mut self) {
            self.wait_or_kill(Duration::from_millis(500));
        }
    }

    pub fn spawn_cdp_pipe_browser(browser: &Path, profile_dir: &Path) -> Result<CdpProcess> {
        let mut to_child = [-1 as RawFd; 2];
        let mut from_child = [-1 as RawFd; 2];

        // SAFETY: Creating two anonymous POSIX pipes.
        unsafe {
            if libc::pipe(to_child.as_mut_ptr()) != 0 {
                return Err(AccountError::CdpPipe(format!(
                    "pipe(to_child) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
            if libc::pipe(from_child.as_mut_ptr()) != 0 {
                libc::close(to_child[0]);
                libc::close(to_child[1]);
                return Err(AccountError::CdpPipe(format!(
                    "pipe(from_child) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
        }

        let child_read = to_child[0];
        let parent_write = to_child[1];
        let parent_read = from_child[0];
        let child_write = from_child[1];

        let mut user_data_arg = std::ffi::OsString::from("--user-data-dir=");
        user_data_arg.push(profile_dir.as_os_str());

        let mut cmd = Command::new(browser);
        cmd.arg(user_data_arg)
            .arg("--headless")
            .arg("--remote-debugging-pipe")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        // SAFETY: Only async-signal-safe syscalls (dup, dup2, fcntl, close) are invoked in pre_exec.
        unsafe {
            cmd.pre_exec(move || {
                libc::close(parent_write);
                libc::close(parent_read);

                // Move child_read -> fd 3 and child_write -> fd 4 without clobbering each other.
                let mut r = child_read;
                let mut w = child_write;
                if r == 4 {
                    r = libc::dup(r);
                    if r < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if w == 3 {
                    w = libc::dup(w);
                    if w < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if r != 3 {
                    if libc::dup2(r, 3) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::close(r);
                }
                if w != 4 {
                    if libc::dup2(w, 4) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::close(w);
                }
                libc::fcntl(3, libc::F_SETFD, 0);
                libc::fcntl(4, libc::F_SETFD, 0);
                Ok(())
            });
        }

        let child = cmd.spawn();

        unsafe {
            libc::close(child_read);
            libc::close(child_write);
        }

        let child = match child {
            Ok(c) => c,
            Err(e) => {
                unsafe {
                    libc::close(parent_write);
                    libc::close(parent_read);
                }
                return Err(AccountError::CdpPipe(format!(
                    "Failed to spawn {}: {e}",
                    browser.display()
                )));
            }
        };

        // SAFETY: Owned parent pipe descriptors.
        let to_browser = unsafe { File::from_raw_fd(parent_write) };
        let from_browser = unsafe { File::from_raw_fd(parent_read) };

        Ok(CdpProcess {
            child,
            to_browser: Some(to_browser),
            from_browser: Some(from_browser),
        })
    }
}
