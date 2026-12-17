use anyhow::Result;
use std::path::Path;
#[cfg(unix)]
pub fn path_blob(path: &Path) -> Result<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    Ok(path.as_os_str().as_bytes().to_vec())
}

/// Encoded OS bytes are not stable across Rust versions off unix, so require UTF-8.
#[cfg(not(unix))]
pub fn path_blob(path: &Path) -> Result<Vec<u8>> {
    let text =
        path.to_str().ok_or_else(|| anyhow::anyhow!("non-Unicode path {}", path.display()))?;
    Ok(text.as_bytes().to_vec())
}

/// Inverse of [`path_blob`].
#[cfg(unix)]
pub fn blob_path(blob: Vec<u8>) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(blob).into()
}

#[cfg(not(unix))]
pub fn blob_path(blob: Vec<u8>) -> std::path::PathBuf {
    String::from_utf8_lossy(&blob).into_owned().into()
}

/// The file name of a stored path without its extension; stands in for a missing title.
pub fn file_stem(path: Vec<u8>) -> String {
    let path = blob_path(path);
    path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
}
