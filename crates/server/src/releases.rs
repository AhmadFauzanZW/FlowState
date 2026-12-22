use crate::{ApiError, App, BAD, MISSING, Result, busy, session_actor};
use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path as FsPath, PathBuf},
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, ReadBuf},
    sync::OwnedSemaphorePermit,
};

const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_ASSET_BYTES: u64 = 256 * 1024 * 1024;
const CHUNK_SIZE: usize = 64 * 1024;

#[cfg(target_os = "linux")]
const O_NOFOLLOW_FLAG: i32 = 0o400_000;
#[cfg(target_os = "macos")]
const O_NOFOLLOW_FLAG: i32 = 0x0100;
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
const O_NOFOLLOW_FLAG: i32 = 0;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseAsset {
    pub name: String,
    pub os: String,
    pub arch: String,
    pub component: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    pub version: String,
    pub published_at: String,
    pub assets: Vec<ReleaseAsset>,
}

struct FileChunkStream {
    file: tokio::fs::File,
    remaining: u64,
    buf: Vec<u8>,
    /// Held for the full duration of the HTTP stream (EOF, error, or client disconnect).
    _permit: OwnedSemaphorePermit,
}

impl Stream for FileChunkStream {
    type Item = std::io::Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Poll::Ready(None);
        }
        let max_read = (this.remaining.min(this.buf.len() as u64)) as usize;
        let mut read_buf = ReadBuf::new(&mut this.buf[..max_read]);
        match Pin::new(&mut this.file).poll_read(cx, &mut read_buf) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(err)) => Poll::Ready(Some(Err(err))),
            Poll::Ready(Ok(())) => {
                let n = read_buf.filled().len();
                if n == 0 {
                    this.remaining = 0;
                    return Poll::Ready(None);
                }
                this.remaining -= n as u64;
                Poll::Ready(Some(Ok(Bytes::copy_from_slice(read_buf.filled()))))
            }
        }
    }
}

pub fn parse_releases_dir(
    value: std::result::Result<String, std::env::VarError>,
) -> std::result::Result<Option<PathBuf>, &'static str> {
    match value {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(PathBuf::from(trimmed)))
            }
        }
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err("invalid FORGE_RELEASES_DIR configuration"),
    }
}

fn valid_safe_segment(s: &str, max_len: usize) -> bool {
    !s.is_empty()
        && s.len() <= max_len
        && !s.starts_with('.')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

fn valid_version(v: &str) -> bool {
    v == "latest" || (v.starts_with('v') && v.len() >= 2 && valid_safe_segment(v, 32))
}

fn valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn check_non_symlink_dir(path: &FsPath) -> Result<PathBuf> {
    let meta = fs::symlink_metadata(path).map_err(|_| MISSING)?;
    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
        return Err(MISSING);
    }
    fs::canonicalize(path).map_err(|_| MISSING)
}

fn open_regular_nofollow(path: &FsPath) -> Result<(fs::File, fs::Metadata)> {
    let pre_meta = fs::symlink_metadata(path).map_err(|_| MISSING)?;
    if is_reparse_or_symlink(&pre_meta) || !pre_meta.is_file() {
        return Err(MISSING);
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if O_NOFOLLOW_FLAG != 0 {
            opts.custom_flags(O_NOFOLLOW_FLAG);
        }
    }
    let file = opts.open(path).map_err(|_| MISSING)?;
    let fd_meta = file.metadata().map_err(|_| MISSING)?;
    if is_reparse_or_symlink(&fd_meta) || !fd_meta.is_file() {
        return Err(MISSING);
    }
    Ok((file, fd_meta))
}

fn read_manifest(root: &FsPath, version: &str) -> Result<(PathBuf, ReleaseManifest)> {
    if !valid_version(version) {
        return Err(BAD);
    }
    let canon_root = check_non_symlink_dir(root)?;
    let version_dir = root.join(version);
    let canon_version = check_non_symlink_dir(&version_dir)?;
    if !canon_version.starts_with(&canon_root) {
        return Err(MISSING);
    }
    let manifest_path = canon_version.join("manifest.json");
    let canon_manifest = fs::canonicalize(&manifest_path).map_err(|_| MISSING)?;
    if !canon_manifest.starts_with(&canon_version) {
        return Err(MISSING);
    }
    let (file, fd_meta) = open_regular_nofollow(&manifest_path)?;
    if fd_meta.len() > MAX_MANIFEST_BYTES {
        return Err(MISSING);
    }
    let mut bytes = Vec::with_capacity(fd_meta.len().min(MAX_MANIFEST_BYTES) as usize);
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| MISSING)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(MISSING);
    }
    let manifest: ReleaseManifest = serde_json::from_slice(&bytes).map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid_manifest",
            "release manifest is invalid",
        )
    })?;
    if !valid_safe_segment(&manifest.version, 32)
        || (version != "latest" && manifest.version != version)
        || manifest.published_at.trim().is_empty()
        || manifest.published_at.len() > 64
    {
        return Err(MISSING);
    }
    let mut seen_names = HashSet::new();
    for asset in &manifest.assets {
        if !valid_safe_segment(&asset.name, 80)
            || !seen_names.insert(asset.name.as_str())
            || !valid_sha256(&asset.sha256)
            || asset.size == 0
            || asset.size > MAX_ASSET_BYTES
            || !matches!(asset.os.as_str(), "windows" | "linux" | "macos")
            || !matches!(asset.arch.as_str(), "x86_64" | "aarch64")
            || !matches!(asset.component.as_str(), "cli" | "desktop")
        {
            return Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                "invalid_manifest",
                "release manifest contains invalid asset entry",
            ));
        }
    }
    Ok((canon_version, manifest))
}

pub async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// Lists the latest release manifest for authenticated web sessions only (PATs rejected).
pub async fn list_latest(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    let _actor = session_actor(&app, &headers).await?;
    let Some(root) = app.releases_dir.clone() else {
        return Ok(Json(json!({ "configured": false, "latest": null })).into_response());
    };
    let _permit = app
        .release_downloads
        .clone()
        .try_acquire_owned()
        .map_err(|_| busy())?;
    let result = tokio::task::spawn_blocking(move || read_manifest(&root, "latest"))
        .await
        .map_err(|_| MISSING)?;
    match result {
        Ok((_, manifest)) => Ok(Json(json!({ "configured": true, "latest": manifest })).into_response()),
        Err(err) if err.0 == StatusCode::NOT_FOUND => {
            Ok(Json(json!({ "configured": true, "latest": null })).into_response())
        }
        Err(err) => Err(err),
    }
}

/// Streams a manifest-listed binary asset to authenticated web sessions only (PATs rejected).
pub async fn download_asset(
    State(app): State<App>,
    headers: HeaderMap,
    Path((version, asset_name)): Path<(String, String)>,
) -> Result<Response> {
    let actor = session_actor(&app, &headers).await?;
    if !valid_version(&version) || !valid_safe_segment(&asset_name, 80) {
        return Err(BAD);
    }
    let Some(root) = app.releases_dir.clone() else {
        return Err(MISSING);
    };
    let permit = app
        .release_downloads
        .clone()
        .try_acquire_owned()
        .map_err(|_| busy())?;

    let v_copy = version.clone();
    let a_copy = asset_name.clone();
    let (std_file, asset_meta) =
        tokio::task::spawn_blocking(move || -> Result<(fs::File, ReleaseAsset)> {
            let (canon_version, manifest) = read_manifest(&root, &v_copy)?;
            let entry = manifest
                .assets
                .into_iter()
                .find(|a| a.name == a_copy)
                .ok_or(MISSING)?;
            let path = canon_version.join(&entry.name);
            let canon_asset = fs::canonicalize(&path).map_err(|_| MISSING)?;
            if !canon_asset.starts_with(&canon_version) {
                return Err(MISSING);
            }
            let (file, fd_meta) = open_regular_nofollow(&path)?;
            if fd_meta.len() != entry.size || fd_meta.len() > MAX_ASSET_BYTES {
                return Err(MISSING);
            }
            Ok((file, entry))
        })
        .await
        .map_err(|_| MISSING)??;

    let file = tokio::fs::File::from_std(std_file);
    eprintln!(
        "{}",
        json!({
            "event": "release_download_started",
            "actor": actor,
            "version": version,
            "asset": asset_meta.name,
            "size": asset_meta.size,
        })
    );

    let stream = FileChunkStream {
        file,
        remaining: asset_meta.size,
        buf: vec![0u8; CHUNK_SIZE],
        _permit: permit,
    };
    let mut resp = Response::new(Body::from_stream(stream));
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(len) = HeaderValue::from_str(&asset_meta.size.to_string()) {
        h.insert(header::CONTENT_LENGTH, len);
    }
    let disposition = format!("attachment; filename=\"{}\"", asset_meta.name);
    if let Ok(val) = HeaderValue::from_str(&disposition) {
        h.insert(header::CONTENT_DISPOSITION, val);
    }
    if let Ok(sha) = HeaderValue::from_str(&asset_meta.sha256) {
        h.insert("x-flowstate-sha256", sha);
    }
    Ok(resp)
}

const INSTALL_PS1: &str = include_str!("../../../scripts/install.ps1");
const INSTALL_SH: &str = include_str!("../../../scripts/install.sh");

/// Serves the canonical installer script to authenticated web sessions only (PATs rejected).
pub async fn download_installer(
    State(app): State<App>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Response> {
    let actor = session_actor(&app, &headers).await?;
    let (body, filename) = match name.as_str() {
        "install.ps1" => (INSTALL_PS1, "install.ps1"),
        "install.sh" => (INSTALL_SH, "install.sh"),
        _ => return Err(MISSING),
    };
    eprintln!(
        "{}",
        json!({
            "event": "release_installer_fetched",
            "actor": actor,
            "script": filename,
        })
    );
    let mut resp = Response::new(Body::from(body));
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    let disposition = format!("attachment; filename=\"{filename}\"");
    if let Ok(val) = HeaderValue::from_str(&disposition) {
        h.insert(header::CONTENT_DISPOSITION, val);
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_traversal_and_bad_names() {
        assert!(valid_version("latest"));
        assert!(valid_version("v0.2.0"));
        assert!(!valid_version("../latest"));
        assert!(!valid_version(".hidden"));
        assert!(!valid_version("0.2.0"));
        assert!(valid_safe_segment("flow-windows-x86_64.exe", 80));
        assert!(!valid_safe_segment("flow/../secret", 80));
        assert!(!valid_safe_segment("FLOW.EXE", 80));
        assert!(!valid_safe_segment(".env", 80));
        assert!(valid_sha256(&"a".repeat(64)));
        assert!(!valid_sha256(&"A".repeat(64)));
        assert!(!valid_sha256("abc"));
    }
}
