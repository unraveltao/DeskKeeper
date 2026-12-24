use crate::error::{DkError, Result};
use serde_json::json;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Lexical absolute normalization that does NOT resolve symlinks/junctions and
/// never adds a `\\?\` verbatim prefix. Rejects drive-relative `E:foo` paths.
pub fn normalize_abs(input: &Path) -> Result<PathBuf> {
    let raw = input.to_string_lossy().replace('/', "\\");
    if raw.trim().is_empty() {
        return Err(DkError::usage("Path must not be empty", json!({})));
    }
    // Strip Windows verbatim prefixes if a caller passed them.
    let cleaned = if let Some(rest) = raw.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{rest}")
    } else if let Some(rest) = raw.strip_prefix("\\\\?\\") {
        rest.to_string()
    } else {
        raw.clone()
    };
    let bytes = cleaned.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && (bytes.len() == 2 || bytes[2] != b'\\') {
        return Err(DkError::policy(
            format!("Drive-relative path is not allowed: {input:?}"),
            json!({ "path": input.to_string_lossy(), "reason": "drive_relative_path" }),
        ));
    }

    let combined = if Path::new(&cleaned).is_absolute() {
        PathBuf::from(&cleaned)
    } else {
        let cwd = std::env::current_dir().map_err(|e| DkError::internal(e.to_string()))?;
        cwd.join(&cleaned)
    };
    let s = combined.to_string_lossy().replace('/', "\\");
    Ok(PathBuf::from(lexical_clean(&s)))
}

fn lexical_clean(s: &str) -> String {
    if let Some(rest) = s.strip_prefix("\\\\") {
        // UNC: \\server\share\rest
        let parts: Vec<&str> = rest.split('\\').filter(|p| !p.is_empty()).collect();
        if parts.len() < 2 {
            return format!("\\\\{}", parts.join("\\"));
        }
        let prefix = format!("\\\\{}\\{}", parts[0], parts[1]);
        let tail = fold_segments(&parts[2..]);
        if tail.is_empty() {
            prefix
        } else {
            format!("{prefix}\\{tail}")
        }
    } else if s.len() >= 2 && s.as_bytes()[1] == b':' {
        let drive = s[..2].to_uppercase();
        let tail = s[3..]
            .split('\\')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>();
        let folded = fold_segments(&tail);
        if folded.is_empty() {
            format!("{drive}\\")
        } else {
            format!("{drive}\\{folded}")
        }
    } else {
        s.to_string()
    }
}

fn fold_segments(parts: &[&str]) -> String {
    let mut out: Vec<String> = Vec::new();
    for p in parts {
        match *p {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            seg => out.push(seg.to_string()),
        }
    }
    out.join("\\")
}

pub fn display_path(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\")
}

/// Case-insensitive comparison key for Windows paths.
pub fn path_key_str(p: &Path) -> String {
    let disp = display_path(p);
    let trimmed = disp.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        return format!("{trimmed}\\").to_lowercase();
    }
    if trimmed.starts_with("\\\\") && trimmed.matches('\\').count() <= 3 {
        return format!("{trimmed}\\").to_lowercase();
    }
    trimmed.to_lowercase()
}

pub fn volume_root_of(p: &Path) -> Option<PathBuf> {
    let s = display_path(p);
    if s.starts_with("\\\\") {
        let parts: Vec<&str> = s.split('\\').filter(|x| !x.is_empty()).collect();
        if parts.len() >= 2 {
            return Some(PathBuf::from(format!("\\\\{}\\{}\\", parts[0], parts[1])));
        }
        None
    } else if s.len() >= 2 && s.as_bytes()[1] == b':' {
        Some(PathBuf::from(format!("{}\\", s[..2].to_uppercase())))
    } else {
        None
    }
}

pub fn volume_root_str(p: &Path) -> Option<String> {
    volume_root_of(p).map(|pb| display_path(&pb))
}

pub fn volume_serial_for_root(vol_root: &Path) -> Option<u32> {
    use std::ptr;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let root_str = format!("{}\\", display_path(vol_root).trim_end_matches('\\'));
    let wide: Vec<u16> = std::ffi::OsStr::new(&root_str)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut serial: u32 = 0;
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            ptr::null_mut(),
            0,
            &mut serial,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )
    };
    if ok != 0 {
        Some(serial)
    } else {
        None
    }
}

pub fn volume_serial_of(p: &Path) -> Option<u32> {
    volume_root_of(p).and_then(|root| volume_serial_for_root(&root))
}

/// Component-wise descendant check on normalized lowercase keys.
pub fn key_is_within(child_key: &str, root_key: &str) -> bool {
    if child_key == root_key {
        return true;
    }
    if root_key.ends_with('\\') {
        child_key.starts_with(root_key)
    } else {
        child_key.starts_with(&format!("{root_key}\\"))
    }
}

pub fn is_reparse_point(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(md) => Ok((md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(DkError::internal(format!(
            "Failed to stat {}: {e}",
            path.display()
        ))),
    }
}

/// Walk all ancestors (inclusive) up to volume root and return the first reparse point.
pub fn find_reparse_ancestor(path: &Path) -> Result<Option<PathBuf>> {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if is_reparse_point(p)? {
            return Ok(Some(p.to_path_buf()));
        }
        cur = p.parent();
    }
    Ok(None)
}

/// Recursively find a reparse point inside a directory without ever following it.
pub fn find_reparse_in_tree(root: &Path) -> Result<Option<PathBuf>> {
    let md = fs::symlink_metadata(root)?;
    if (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Ok(Some(root.to_path_buf()));
    }
    if !md.is_dir() {
        return Ok(None);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = fs::read_dir(&dir).map_err(|e| {
            DkError::internal(format!("Cannot read directory {}: {e}", dir.display()))
        })?;
        for entry in rd {
            let entry = entry.map_err(|e| DkError::internal(e.to_string()))?;
            let p = entry.path();
            let md = fs::symlink_metadata(&p)
                .map_err(|e| DkError::internal(format!("Cannot lstat {}: {e}", p.display())))?;
            if (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                return Ok(Some(p));
            }
            if md.is_dir() {
                stack.push(p);
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rejects_drive_relative_and_strips_verbatim() {
        assert!(normalize_abs(Path::new(r"E:foo")).is_err());
        let p = normalize_abs(Path::new(r"\\?\E:\Foo\..\Bar\")).unwrap();
        assert_eq!(display_path(&p), r"E:\Bar");
        assert_eq!(path_key_str(&p), r"e:\bar");
    }

    #[test]
    fn containment_is_component_aware() {
        assert!(key_is_within(r"e:\foo\sub", r"e:\foo"));
        assert!(!key_is_within(r"e:\foobar", r"e:\foo"));
        assert!(key_is_within(r"e:\foo", r"e:\foo"));
    }

    #[test]
    fn distinct_volumes_reported_for_c_and_e() {
        let c = volume_serial_of(Path::new(r"C:\"));
        let e = volume_serial_of(Path::new(r"E:\"));
        assert!(c.is_some() && e.is_some());
        assert_ne!(c, e);
    }
}
