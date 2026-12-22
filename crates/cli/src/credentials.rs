//! OS-backed credential storage for FlowState CLI tokens, strictly outside `.forge/`.
//! - Windows: per-user Windows Credential Manager (DPAPI-protected generic credential).
//! - Unix: `$XDG_CONFIG_HOME/flowstate/credentials.json` (or `~/.config/flowstate/credentials.json`),
//!   0700 directory, 0600 regular file, `O_NOFOLLOW` + `fstat` + owner UID checks, `flock` lockfile,
//!   and atomic temp+rename writes.
use anyhow::{bail, ensure, Context, Result};
use reqwest::Url;

const MAX_TOKEN_LEN: usize = 512;
#[cfg(not(windows))]
const MAX_STORE_BYTES: u64 = 64 * 1024;

/// Normalized origin key (`scheme://host[:non-default-port]`, no trailing slash).
pub(super) fn normalize_origin_key(origin: &Url) -> Result<String> {
    let key = origin.origin().ascii_serialization();
    ensure!(
        !key.is_empty() && key != "null",
        "server origin cannot be used as a credential key"
    );
    Ok(key)
}

/// Validates a trimmed bearer token: non-empty printable ASCII without whitespace or control chars.
pub(super) fn validate_token(raw: &str) -> Result<String> {
    let token = raw.trim();
    ensure!(!token.is_empty(), "token must not be empty");
    ensure!(
        token.len() <= MAX_TOKEN_LEN,
        "token exceeds maximum length ({MAX_TOKEN_LEN} bytes)"
    );
    ensure!(
        token.bytes().all(|b| (0x21..=0x7e).contains(&b)),
        "token must contain only printable ASCII characters without spaces or control characters"
    );
    Ok(token.to_owned())
}

/// Zeroes sensitive heap bytes on drop without pulling in an extra crate.
struct SecretBytes(Vec<u8>);
impl Drop for SecretBytes {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            unsafe {
                std::ptr::write_volatile(byte, 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;

    const CRED_TYPE_GENERIC: u32 = 1;
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    const ERROR_NOT_FOUND: u32 = 1168;
    const MAX_CRED_BLOB_BYTES: usize = 2560;
    const CRED_MAX_GENERIC_TARGET_NAME_LENGTH: usize = 32767;

    #[repr(C)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    struct CredentialW {
        flags: u32,
        cred_type: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: FileTime,
        credential_blob_size: u32,
        credential_blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn CredWriteW(credential: *const CredentialW, flags: u32) -> i32;
        fn CredReadW(
            target_name: *const u16,
            cred_type: u32,
            flags: u32,
            credential: *mut *mut CredentialW,
        ) -> i32;
        fn CredDeleteW(target_name: *const u16, cred_type: u32, flags: u32) -> i32;
        fn CredFree(buffer: *mut c_void);
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> u32;
    }

    struct CredGuard(*mut CredentialW);
    impl Drop for CredGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CredFree(self.0.cast());
                }
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn target_name(origin_key: &str) -> Result<Vec<u16>> {
        let target = format!("FlowState:{origin_key}");
        ensure!(
            target.encode_utf16().count() <= CRED_MAX_GENERIC_TARGET_NAME_LENGTH,
            "server origin is too long for Windows Credential Manager"
        );
        Ok(to_wide_null(&target))
    }

    pub(super) fn load_token(origin_key: &str) -> Result<Option<String>> {
        let target = target_name(origin_key)?;
        let mut raw_cred: *mut CredentialW = ptr::null_mut();
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw_cred) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(None);
            }
            bail!("failed to read Windows Credential Manager (Win32 error {err})");
        }
        let _guard = CredGuard(raw_cred);
        ensure!(
            !raw_cred.is_null(),
            "Windows Credential Manager returned null credential"
        );
        let cred = unsafe { &*raw_cred };
        let blob_len = cred.credential_blob_size as usize;
        ensure!(
            blob_len > 0 && !cred.credential_blob.is_null(),
            "stored credential is empty or corrupt; run `flow logout` then `flow login`"
        );
        ensure!(
            blob_len <= MAX_CRED_BLOB_BYTES,
            "stored credential exceeds expected size limit"
        );
        let bytes = SecretBytes(unsafe {
            std::slice::from_raw_parts(cred.credential_blob, blob_len).to_vec()
        });
        let text = std::str::from_utf8(&bytes.0)
            .context("stored credential is not valid UTF-8; run `flow logout` then `flow login`")?;
        let token = validate_token(text)
            .context("stored credential is invalid; run `flow logout` then `flow login`")?;
        Ok(Some(token))
    }

    pub(super) fn save_token(origin_key: &str, token: &str) -> Result<String> {
        let mut target = target_name(origin_key)?;
        let mut comment = to_wide_null("FlowState CLI token");
        let mut user_name = to_wide_null("flowstate-cli");
        let mut blob = SecretBytes(token.as_bytes().to_vec());
        let blob_len = u32::try_from(blob.0.len()).context("token too large")?;
        let cred = CredentialW {
            flags: 0,
            cred_type: CRED_TYPE_GENERIC,
            target_name: target.as_mut_ptr(),
            comment: comment.as_mut_ptr(),
            last_written: FileTime {
                dw_low_date_time: 0,
                dw_high_date_time: 0,
            },
            credential_blob_size: blob_len,
            credential_blob: blob.0.as_mut_ptr(),
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: ptr::null_mut(),
            target_alias: ptr::null_mut(),
            user_name: user_name.as_mut_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            bail!("failed to save token to Windows Credential Manager (Win32 error {err})");
        }
        Ok("Windows Credential Manager".to_owned())
    }

    pub(super) fn delete_token(origin_key: &str) -> Result<bool> {
        let target = target_name(origin_key)?;
        let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(false);
            }
            bail!("failed to remove token from Windows Credential Manager (Win32 error {err})");
        }
        Ok(true)
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    use serde::{Deserialize, Deserializer};
    use std::collections::BTreeMap;
    use std::env;
    use std::fs::{self, DirBuilder, File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    const LOCK_EX: i32 = 2;

    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    const O_NOFOLLOW_FLAG: i32 = 0o100_000;
    #[cfg(all(target_os = "linux", not(any(target_arch = "aarch64", target_arch = "arm"))))]
    const O_NOFOLLOW_FLAG: i32 = 0o400_000;
    #[cfg(target_os = "linux")]
    const O_CLOEXEC_FLAG: i32 = 0o2_000_000;

    #[cfg(target_os = "macos")]
    const O_NOFOLLOW_FLAG: i32 = 0x0000_0100;
    #[cfg(target_os = "macos")]
    const O_CLOEXEC_FLAG: i32 = 0x0100_0000;

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const O_NOFOLLOW_FLAG: i32 = 0;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const O_CLOEXEC_FLAG: i32 = 0;

    unsafe extern "C" {
        fn geteuid() -> u32;
        fn flock(fd: i32, operation: i32) -> i32;
    }

    struct UniqueCredMap(BTreeMap<String, String>);

    impl<'de> Deserialize<'de> for UniqueCredMap {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
            struct MapVisitor;
            impl<'de> serde::de::Visitor<'de> for MapVisitor {
                type Value = UniqueCredMap;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a JSON object mapping server origins to tokens")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut access: A,
                ) -> std::result::Result<Self::Value, A::Error> {
                    let mut map = BTreeMap::new();
                    while let Some((key, value)) = access.next_entry::<String, String>()? {
                        if map.insert(key, value).is_some() {
                            return Err(serde::de::Error::custom(
                                "duplicate server origin in credentials file",
                            ));
                        }
                    }
                    Ok(UniqueCredMap(map))
                }
            }
            deserializer.deserialize_map(MapVisitor)
        }
    }

    fn current_euid() -> u32 {
        unsafe { geteuid() }
    }

    fn store_path() -> Result<PathBuf> {
        let base = if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            let p = PathBuf::from(xdg);
            ensure!(p.is_absolute(), "XDG_CONFIG_HOME must be an absolute path");
            p
        } else if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            let p = PathBuf::from(home);
            ensure!(p.is_absolute(), "HOME must be an absolute path");
            p.join(".config")
        } else {
            bail!("neither XDG_CONFIG_HOME nor HOME is set; cannot locate credential store");
        };
        Ok(base.join("flowstate").join("credentials.json"))
    }

    fn verify_dir_meta(dir: &Path, meta: &fs::Metadata) -> Result<()> {
        ensure!(
            !meta.file_type().is_symlink() && meta.is_dir(),
            "credential directory must be a real directory (not a symlink): {}",
            dir.display()
        );
        ensure!(
            meta.uid() == current_euid(),
            "credential directory {} is not owned by the current user",
            dir.display()
        );
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "credential directory {} is accessible to group/others (expected 0700); run `chmod 700 {}`",
            dir.display(),
            dir.display()
        );
        Ok(())
    }

    fn ensure_secure_dir(dir: &Path) -> Result<()> {
        match fs::symlink_metadata(dir) {
            Ok(meta) => verify_dir_meta(dir, &meta)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)
                    .with_context(|| format!("failed to create {}", dir.display()))?;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
                let meta = fs::symlink_metadata(dir)?;
                verify_dir_meta(dir, &meta)?;
            }
            Err(err) => return Err(err.into()),
        }
        Ok(())
    }

    fn verify_file_meta(path: &Path, meta: &fs::Metadata) -> Result<()> {
        ensure!(
            !meta.file_type().is_symlink() && meta.is_file(),
            "credentials file must be a regular file (not a symlink): {}",
            path.display()
        );
        ensure!(
            meta.uid() == current_euid(),
            "credentials file {} is not owned by the current user",
            path.display()
        );
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "credentials file {} is accessible to group/others (expected 0600); run `chmod 600 {}`",
            path.display(),
            path.display()
        );
        Ok(())
    }

    fn acquire_lock(parent: &Path) -> Result<File> {
        ensure_secure_dir(parent)?;
        let lock_path = parent.join(".credentials.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(O_NOFOLLOW_FLAG | O_CLOEXEC_FLAG)
            .open(&lock_path)
            .with_context(|| format!("failed to open credential lock {}", lock_path.display()))?;
        let meta = file.metadata()?;
        verify_file_meta(&lock_path, &meta)?;
        let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error()).context("failed to lock credential store");
        }
        Ok(file)
    }

    fn sync_dir(dir: &Path) {
        if let Ok(d) = OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW_FLAG | O_CLOEXEC_FLAG)
            .open(dir)
        {
            let _ = d.sync_all();
        }
    }

    fn read_map(path: &Path) -> Result<Option<BTreeMap<String, String>>> {
        let parent = path.parent().context("credential path has no parent")?;
        match fs::symlink_metadata(parent) {
            Ok(meta) => verify_dir_meta(parent, &meta)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        }
        // Re-verify symlink rejection on the open itself to eliminate check/open TOCTOU.
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        if let Ok(meta) = fs::symlink_metadata(path) {
            verify_file_meta(path, &meta)?;
        }
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW_FLAG | O_CLOEXEC_FLAG)
            .open(path)
        {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "refused to open credentials file {} (must be a regular non-symlink file)",
                        path.display()
                    )
                });
            }
        };
        let meta = file.metadata()?;
        verify_file_meta(path, &meta)?;
        ensure!(
            meta.len() <= MAX_STORE_BYTES,
            "credentials file exceeds size limit ({MAX_STORE_BYTES} bytes)"
        );
        let mut raw = SecretBytes(Vec::new());
        (&mut file).take(MAX_STORE_BYTES + 1).read_to_end(&mut raw.0)?;
        ensure!(
            raw.0.len() as u64 <= MAX_STORE_BYTES,
            "credentials file exceeds size limit ({MAX_STORE_BYTES} bytes)"
        );
        // Never attach serde_json's inner error, which can quote malformed string values verbatim.
        let parsed: UniqueCredMap = serde_json::from_slice(&raw.0).map_err(|_| {
            anyhow::anyhow!(
                "invalid credentials file {}; fix or remove it",
                path.display()
            )
        })?;
        Ok(Some(parsed.0))
    }

    fn write_map(path: &Path, map: &BTreeMap<String, String>) -> Result<()> {
        let parent = path.parent().context("credential path has no parent")?;
        ensure_secure_dir(parent)?;
        if let Ok(meta) = fs::symlink_metadata(path) {
            verify_file_meta(path, &meta)?;
        }
        let encoded = SecretBytes(serde_json::to_vec_pretty(map)?);
        let mut tmp = tempfile::Builder::new()
            .prefix(".credentials.")
            .permissions(fs::Permissions::from_mode(0o600))
            .tempfile_in(parent)?;
        tmp.write_all(&encoded.0)?;
        tmp.write_all(b"\n")?;
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|e| e.error)?;
        sync_dir(parent);
        Ok(())
    }

    pub(super) fn load_token(origin_key: &str) -> Result<Option<String>> {
        let path = store_path()?;
        let Some(map) = read_map(&path)? else {
            return Ok(None);
        };
        match map.get(origin_key) {
            Some(raw) => {
                let token = validate_token(raw)
                    .context("stored credential is invalid; run `flow logout` then `flow login`")?;
                Ok(Some(token))
            }
            None => Ok(None),
        }
    }

    pub(super) fn save_token(origin_key: &str, token: &str) -> Result<String> {
        let path = store_path()?;
        let parent = path.parent().context("credential path has no parent")?;
        let _lock = acquire_lock(parent)?;
        let mut map = read_map(&path)?.unwrap_or_default();
        map.insert(origin_key.to_owned(), token.to_owned());
        write_map(&path, &map)?;
        Ok(path.display().to_string())
    }

    pub(super) fn delete_token(origin_key: &str) -> Result<bool> {
        let path = store_path()?;
        let parent = path.parent().context("credential path has no parent")?;
        match fs::symlink_metadata(parent) {
            Ok(meta) => verify_dir_meta(parent, &meta)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err.into()),
        }
        let _lock = acquire_lock(parent)?;
        let Some(mut map) = read_map(&path)? else {
            return Ok(false);
        };
        if map.remove(origin_key).is_none() {
            return Ok(false);
        }
        if map.is_empty() {
            fs::remove_file(&path)?;
            sync_dir(parent);
        } else {
            write_map(&path, &map)?;
        }
        Ok(true)
    }
}

pub(super) fn load_token(origin: &Url) -> Result<Option<String>> {
    let key = normalize_origin_key(origin)?;
    platform::load_token(&key)
}

pub(super) fn save_token(origin: &Url, raw_token: &str) -> Result<String> {
    let key = normalize_origin_key(origin)?;
    let token = validate_token(raw_token)?;
    platform::save_token(&key, &token)
}

pub(super) fn delete_token(origin: &Url) -> Result<bool> {
    let key = normalize_origin_key(origin)?;
    platform::delete_token(&key)
}
