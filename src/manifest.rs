use crate::error::{DkError, Result};
use crate::paths::FILE_ATTRIBUTE_REPARSE_POINT;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const ROOT_FILE_REL: &str = "<root-file>";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestEntry {
    pub rel_path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub root_type: String, // "file" or "dir"
    pub file_count: usize,
    pub dir_count: usize,
    pub total_bytes: u64,
    pub root_sha256: String,
    pub entries: Vec<ManifestEntry>,
    pub empty_dirs: Vec<String>,
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path).map_err(|e| {
        DkError::internal(format!("Cannot open {} for hashing: {e}", path.display()))
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 1024 * 64];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| DkError::internal(format!("Read failed on {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex_lower(&h.finalize())
}

pub fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn rel_string(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

pub fn compute_manifest(root: &Path) -> Result<Manifest> {
    let md = fs::symlink_metadata(root).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            DkError::not_found(
                format!("Source path does not exist: {}", root.display()),
                json!({ "path": root.display().to_string() }),
            )
        } else {
            DkError::internal(format!("Cannot stat {}: {e}", root.display()))
        }
    })?;
    if (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(DkError::policy(
            format!(
                "Path is a reparse point (symlink/junction): {}",
                root.display()
            ),
            json!({ "path": root.display().to_string(), "reason": "reparse_point" }),
        ));
    }
    let mut entries = Vec::new();
    let mut empty_dirs = Vec::new();
    let mut dir_count = 0usize;

    if md.is_dir() {
        collect_dir(root, root, &mut entries, &mut empty_dirs, &mut dir_count)?;
    } else if md.is_file() {
        let h = sha256_file(root)?;
        entries.push(ManifestEntry {
            rel_path: ROOT_FILE_REL.to_string(),
            size: md.len(),
            sha256: h,
        });
    } else {
        return Err(DkError::policy(
            format!("Unsupported special file type: {}", root.display()),
            json!({ "path": root.display().to_string() }),
        ));
    }

    entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    empty_dirs.sort();
    let root_sha256 = compute_root_digest(md.is_dir(), &entries, &empty_dirs);
    Ok(Manifest {
        root_type: if md.is_dir() { "dir" } else { "file" }.to_string(),
        file_count: entries.len(),
        dir_count,
        total_bytes: entries.iter().map(|e| e.size).sum(),
        root_sha256,
        entries,
        empty_dirs,
    })
}

fn collect_dir(
    root: &Path,
    dir: &Path,
    entries: &mut Vec<ManifestEntry>,
    empty_dirs: &mut Vec<String>,
    dir_count: &mut usize,
) -> Result<()> {
    let rd = fs::read_dir(dir)
        .map_err(|e| DkError::internal(format!("Cannot read dir {}: {e}", dir.display())))?;
    let mut children = Vec::new();
    for e in rd {
        let e = e.map_err(|err| DkError::internal(err.to_string()))?;
        children.push(e.path());
    }
    children.sort();
    let mut subdirs = Vec::new();
    for p in children {
        let md = fs::symlink_metadata(&p)
            .map_err(|e| DkError::internal(format!("Cannot lstat {}: {e}", p.display())))?;
        if (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(DkError::policy(
                format!(
                    "Reparse point inside asset tree is forbidden (never followed): {}",
                    p.display()
                ),
                json!({ "path": p.display().to_string(), "reason": "reparse_point_in_tree" }),
            ));
        }
        if md.is_dir() {
            *dir_count += 1;
            subdirs.push(p);
        } else if md.is_file() {
            let h = sha256_file(&p)?;
            entries.push(ManifestEntry {
                rel_path: rel_string(root, &p),
                size: md.len(),
                sha256: h,
            });
        } else {
            return Err(DkError::policy(
                format!(
                    "Unsupported special entry inside asset tree: {}",
                    p.display()
                ),
                json!({ "path": p.display().to_string() }),
            ));
        }
    }
    // Record leaf-empty directories (or all dirs with no files/dirs at all).
    for sub in subdirs {
        let is_empty = fs::read_dir(&sub)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if is_empty {
            empty_dirs.push(rel_string(root, &sub));
        }
        collect_dir(root, &sub, entries, empty_dirs, dir_count)?;
    }
    Ok(())
}

fn compute_root_digest(is_dir: bool, entries: &[ManifestEntry], empty_dirs: &[String]) -> String {
    let mut buf = String::new();
    buf.push_str(if is_dir { "dir\n" } else { "file\n" });
    for e in entries {
        use std::fmt::Write as _;
        let _ = writeln!(buf, "{}\t{}\t{}", e.sha256, e.size, e.rel_path);
    }
    for d in empty_dirs {
        use std::fmt::Write as _;
        let _ = writeln!(buf, "EMPTY\t{d}");
    }
    sha256_bytes(buf.as_bytes())
}

/// Compare an observed manifest against the expected baseline. Returns human-readable diffs.
pub fn compare_manifests(expected: &Manifest, actual: &Manifest) -> Vec<String> {
    let mut diffs = Vec::new();
    if expected.root_type != actual.root_type {
        diffs.push(format!(
            "root_type differs: expected {} got {}",
            expected.root_type, actual.root_type
        ));
        return diffs;
    }
    if expected.root_sha256 == actual.root_sha256 && expected.empty_dirs == actual.empty_dirs {
        return diffs;
    }
    let mut exp_map: std::collections::BTreeMap<&str, &ManifestEntry> = expected
        .entries
        .iter()
        .map(|e| (e.rel_path.as_str(), e))
        .collect();
    let mut act_map: std::collections::BTreeMap<&str, &ManifestEntry> = actual
        .entries
        .iter()
        .map(|e| (e.rel_path.as_str(), e))
        .collect();
    for (k, ev) in &exp_map {
        match act_map.remove(k) {
            None => diffs.push(format!("missing file: {k}")),
            Some(av) => {
                if av.size != ev.size || av.sha256 != ev.sha256 {
                    diffs.push(format!(
                        "content/size mismatch: {k} (expected size {} sha256 {}, got size {} sha256 {})",
                        ev.size, ev.sha256, av.size, av.sha256
                    ));
                }
            }
        }
    }
    for k in act_map.keys() {
        diffs.push(format!("unexpected extra file: {k}"));
    }
    exp_map.clear();
    if expected.empty_dirs != actual.empty_dirs {
        diffs.push(format!(
            "empty directory set differs: expected {:?} got {:?}",
            expected.empty_dirs, actual.empty_dirs
        ));
    }
    diffs
}

pub struct FaultInjection {
    pub fail_after_files: Option<usize>,
    pub corrupt_target: bool,
    pub pause_during_copy: bool,
}

impl FaultInjection {
    pub fn from_env() -> Self {
        Self {
            fail_after_files: std::env::var("DK_TEST_FAIL_COPY_AFTER")
                .ok()
                .and_then(|v| v.parse::<usize>().ok()),
            corrupt_target: std::env::var("DK_TEST_CORRUPT_TARGET")
                .ok()
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            pause_during_copy: false,
        }
    }
}

/// Copy file or directory tree into a brand-new destination. Every file is created
/// with create_new(true) so nothing is ever overwritten.
pub fn copy_fresh(
    src: &Path,
    dst: &Path,
    expected: &Manifest,
    fault: &FaultInjection,
) -> Result<usize> {
    if expected.root_type == "file" {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        copy_one_file(src, dst)?;
        if let Some(n) = fault.fail_after_files {
            if n == 0 {
                return Err(DkError::new(
                    "injected_failure",
                    crate::error::exit::ROLLED_BACK,
                    "Injected copy failure after 0 files",
                    json!({ "injected": true }),
                ));
            }
        }
        if fault.corrupt_target {
            corrupt_file(dst)?;
        }
        if fault.pause_during_copy {
            crate::testhooks::maybe_pause(
                "copying",
                json!({ "staging_path": dst.display().to_string(), "copied_files": 1 }),
            );
        }
        return Ok(1);
    }

    fs::create_dir_all(dst)?;
    let mut copied = 0usize;
    for e in &expected.entries {
        if e.rel_path == ROOT_FILE_REL {
            continue;
        }
        let src_file = src.join(e.rel_path.replace('/', "\\"));
        let dst_file = dst.join(e.rel_path.replace('/', "\\"));
        if let Some(parent) = dst_file.parent() {
            fs::create_dir_all(parent)?;
        }
        copy_one_file(&src_file, &dst_file)?;
        copied += 1;
        if let Some(limit) = fault.fail_after_files {
            if copied >= limit {
                return Err(DkError::new(
                    "injected_failure",
                    crate::error::exit::ROLLED_BACK,
                    format!("Injected copy failure after {copied} files"),
                    json!({ "injected": true, "copied_files": copied }),
                ));
            }
        }
        if fault.pause_during_copy && copied == 1 {
            crate::testhooks::maybe_pause(
                "copying",
                json!({ "staging_path": dst.display().to_string(), "copied_files": copied }),
            );
        }
    }
    for d in &expected.empty_dirs {
        fs::create_dir_all(dst.join(d.replace('/', "\\")))?;
    }
    if fault.corrupt_target {
        if let Some(first) = expected.entries.first() {
            if first.rel_path != ROOT_FILE_REL {
                let target_file = dst.join(first.rel_path.replace('/', "\\"));
                corrupt_file(&target_file)?;
            } else {
                corrupt_file(dst)?;
            }
        }
    }
    Ok(copied)
}

fn copy_one_file(src: &Path, dst: &Path) -> Result<()> {
    let mut reader = fs::File::open(src)
        .map_err(|e| DkError::internal(format!("Open source {} failed: {e}", src.display())))?;
    let mut writer = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| {
            DkError::conflict(
                format!("Cannot create fresh copy file {}: {e}", dst.display()),
                json!({ "path": dst.display().to_string(), "io": e.to_string() }),
            )
        })?;
    let mut buf = [0u8; 1024 * 64];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| DkError::internal(format!("Read source {} failed: {e}", src.display())))?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n]).map_err(|e| {
            DkError::internal(format!("Write target {} failed: {e}", dst.display()))
        })?;
    }
    writer
        .sync_all()
        .map_err(|e| DkError::internal(format!("Flush target {} failed: {e}", dst.display())))?;
    Ok(())
}

fn corrupt_file(path: &Path) -> Result<()> {
    let mut opts = fs::OpenOptions::new();
    let mut f = opts.append(true).open(path).map_err(|e| {
        DkError::internal(format!(
            "Cannot open {} for corruption test: {e}",
            path.display()
        ))
    })?;
    f.write_all(b"DK_CORRUPTION_MARKER")
        .map_err(|e| DkError::internal(format!("Corruption write failed: {e}")))?;
    f.sync_all()
        .map_err(|e| DkError::internal(format!("Corruption sync failed: {e}")))?;
    Ok(())
}

pub fn remove_path_any(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(md) => {
            if md.is_dir() && (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn sibling_stage_path(target: &Path, plan_id: &str) -> PathBuf {
    let parent = target.parent().unwrap_or_else(|| Path::new("\\"));
    let fname = target
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "asset".to_string());
    parent.join(format!(".dk-stage-{plan_id}-{fname}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn manifest_detects_modification_and_extra_files() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("asset");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.txt"), b"hello").unwrap();
        fs::write(root.join("sub/b.txt"), b"world").unwrap();
        let m1 = compute_manifest(&root).unwrap();
        assert_eq!(m1.file_count, 2);
        let m_same = compute_manifest(&root).unwrap();
        assert!(compare_manifests(&m1, &m_same).is_empty());

        fs::write(root.join("a.txt"), b"hello2").unwrap();
        let m2 = compute_manifest(&root).unwrap();
        assert!(!compare_manifests(&m1, &m2).is_empty());

        fs::write(root.join("a.txt"), b"hello").unwrap();
        fs::write(root.join("extra.txt"), b"x").unwrap();
        let m3 = compute_manifest(&root).unwrap();
        let diffs = compare_manifests(&m1, &m3);
        assert!(diffs.iter().any(|d| d.contains("unexpected extra file")));
    }
}
