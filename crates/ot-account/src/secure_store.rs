//! OS-native encrypted storage for account cookies.
//!
//! - **Windows:** Win32 DPAPI (`CryptProtectData` / `CryptUnprotectData`), saved to `account-cookies.bin`.
//! - **Linux:** Secret Service (`keyring` over D-Bus).
//! - Refuses to fall back to plaintext storage if OS encryption is unavailable.

use std::path::Path;

use ot_domain::AccountCookie;

use crate::error::Result;

#[cfg(windows)]
const COOKIES_FILENAME: &str = "account-cookies.bin";

/// Saves `cookies` using OS-native encryption. Refuses plaintext writes.
pub fn save_cookies(data_dir: &Path, cookies: &[AccountCookie]) -> Result<()> {
    let payload = serde_json::to_vec(cookies)?;
    platform::save_bytes(data_dir, &payload)
}

/// Loads previously encrypted cookies, or returns `Ok(Vec::new())` if none are stored.
pub fn load_cookies(data_dir: &Path) -> Result<Vec<AccountCookie>> {
    match platform::load_bytes(data_dir)? {
        Some(bytes) => Ok(serde_json::from_slice(&bytes)?),
        None => Ok(Vec::new()),
    }
}

/// Deletes stored encrypted cookies if present.
pub fn delete_cookies(data_dir: &Path) -> Result<()> {
    platform::delete_bytes(data_dir)
}

#[cfg(windows)]
mod platform {
    use std::path::Path;
    use std::ptr;

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    use super::COOKIES_FILENAME;
    use crate::error::{AccountError, Result};

    const ENTROPY: &[u8] = b"OpenTube-Account-Cookies-v1";

    pub fn save_bytes(data_dir: &Path, plaintext: &[u8]) -> Result<()> {
        std::fs::create_dir_all(data_dir)?;
        let ciphertext = dpapi_protect(plaintext)?;
        std::fs::write(data_dir.join(COOKIES_FILENAME), ciphertext)?;
        Ok(())
    }

    pub fn load_bytes(data_dir: &Path) -> Result<Option<Vec<u8>>> {
        let path = data_dir.join(COOKIES_FILENAME);
        if !path.exists() {
            return Ok(None);
        }
        let ciphertext = std::fs::read(&path)?;
        let plaintext = dpapi_unprotect(&ciphertext)?;
        Ok(Some(plaintext))
    }

    pub fn delete_bytes(data_dir: &Path) -> Result<()> {
        let path = data_dir.join(COOKIES_FILENAME);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>> {
        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: plaintext.len() as u32,
            pbData: plaintext.as_ptr() as *mut u8,
        };
        let entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: ENTROPY.len() as u32,
            pbData: ENTROPY.as_ptr() as *mut u8,
        };
        let mut out_blob = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };

        // SAFETY: All pointers are valid for the duration of the call, and out_blob.pbData
        // is freed with LocalFree when CryptProtectData succeeds.
        let ok = unsafe {
            CryptProtectData(
                &in_blob,
                ptr::null(),
                &entropy_blob,
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };

        if ok == 0 {
            return Err(AccountError::SecureStorageUnavailable(format!(
                "Windows DPAPI CryptProtectData failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        let result = unsafe {
            let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
            let vec = slice.to_vec();
            LocalFree(out_blob.pbData as *mut _);
            vec
        };

        Ok(result)
    }

    fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>> {
        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: ciphertext.len() as u32,
            pbData: ciphertext.as_ptr() as *mut u8,
        };
        let entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: ENTROPY.len() as u32,
            pbData: ENTROPY.as_ptr() as *mut u8,
        };
        let mut out_blob = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };

        // SAFETY: All pointers are valid for the duration of the call, and out_blob.pbData
        // is freed with LocalFree when CryptUnprotectData succeeds.
        let ok = unsafe {
            CryptUnprotectData(
                &in_blob,
                ptr::null_mut(),
                &entropy_blob,
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };

        if ok == 0 {
            return Err(AccountError::Crypto(format!(
                "Windows DPAPI CryptUnprotectData failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        let result = unsafe {
            let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
            let vec = slice.to_vec();
            LocalFree(out_blob.pbData as *mut _);
            vec
        };

        Ok(result)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::Path;

    use crate::error::{AccountError, Result};

    const SERVICE_NAME: &str = "io.opentube.app";

    fn entry_for(data_dir: &Path) -> Result<keyring::Entry> {
        let key = format!("account-cookies:{}", data_dir.display());
        keyring::Entry::new(SERVICE_NAME, &key)
            .map_err(|e| AccountError::SecureStorageUnavailable(e.to_string()))
    }

    pub fn save_bytes(data_dir: &Path, plaintext: &[u8]) -> Result<()> {
        let entry = entry_for(data_dir)?;
        entry
            .set_secret(plaintext)
            .map_err(|e| AccountError::SecureStorageUnavailable(e.to_string()))
    }

    pub fn load_bytes(data_dir: &Path) -> Result<Option<Vec<u8>>> {
        let entry = entry_for(data_dir)?;
        match entry.get_secret() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(AccountError::Crypto(e.to_string())),
        }
    }

    pub fn delete_bytes(data_dir: &Path) -> Result<()> {
        let entry = entry_for(data_dir)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(AccountError::Crypto(e.to_string())),
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use std::path::Path;

    use crate::error::{AccountError, Result};

    pub fn save_bytes(_data_dir: &Path, _plaintext: &[u8]) -> Result<()> {
        Err(AccountError::SecureStorageUnavailable(
            "No OS secure storage backend configured for this platform".into(),
        ))
    }

    pub fn load_bytes(_data_dir: &Path) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    pub fn delete_bytes(_data_dir: &Path) -> Result<()> {
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trip_encrypts_cookies_on_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cookies = vec![AccountCookie {
            name: "SAPISID".into(),
            value: "secret-value-123".into(),
            domain: ".youtube.com".into(),
            path: "/".into(),
            expires: 2_147_483_647,
            http_only: true,
            secure: true,
            same_site: Some("None".into()),
        }];

        save_cookies(dir.path(), &cookies).expect("save cookies");

        // Confirm plaintext secret is NOT present in the encrypted file on disk.
        let raw_on_disk = std::fs::read(dir.path().join(COOKIES_FILENAME)).expect("read bin");
        let raw_text = String::from_utf8_lossy(&raw_on_disk);
        assert!(!raw_text.contains("secret-value-123"));

        let restored = load_cookies(dir.path()).expect("load cookies");
        assert_eq!(restored, cookies);

        delete_cookies(dir.path()).expect("delete cookies");
        assert!(load_cookies(dir.path()).expect("empty").is_empty());
    }
}
