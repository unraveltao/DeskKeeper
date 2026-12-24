use crate::db::{insert_operation, list_locations, new_id, upsert_asset_tx, NewAsset};
use crate::error::{DkError, Result};
use crate::manifest::sha256_file;
use crate::paths::{display_path, key_is_within, normalize_abs, path_key_str};
use crate::types::EvidenceLevel;
use crate::types::KNOWN_STATUSES;
use chrono::Local;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const MANAGEMENT_DIR: &str = r"E:\00_Management";

pub fn assert_not_management_write_target(
    target: &Path,
    extra_protected: &[PathBuf],
) -> Result<()> {
    let abs = normalize_abs(target)?;
    let mgmt = normalize_abs(Path::new(MANAGEMENT_DIR))?;
    let tk = path_key_str(&abs);
    let mk = path_key_str(&mgmt);
    if key_is_within(&tk, &mk) {
        return Err(DkError::policy(
            format!(
                "Refusing to write into protected management directory: {}",
                display_path(&abs)
            ),
            json!({ "target": display_path(&abs), "protected_dir": display_path(&mgmt), "reason": "protect_original_ledger" }),
        ));
    }
    for p in extra_protected {
        let pk = path_key_str(&normalize_abs(p)?);
        if tk == pk {
            return Err(DkError::policy(
                format!(
                    "Refusing to overwrite source ledger file: {}",
                    display_path(&abs)
                ),
                json!({ "target": display_path(&abs), "reason": "protect_source_file" }),
            ));
        }
    }
    Ok(())
}

pub fn import_registry(
    conn: &mut Connection,
    registry_path: &Path,
    update_existing: bool,
) -> Result<Value> {
    let abs = normalize_abs(registry_path)?;
    let meta = std::fs::metadata(&abs).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            DkError::not_found(
                format!("Registry JSON not found: {}", abs.display()),
                json!({ "path": abs.display().to_string() }),
            )
        } else {
            DkError::internal(format!("Cannot stat registry {}: {e}", abs.display()))
        }
    })?;
    if !meta.is_file() {
        return Err(DkError::format(
            format!("Registry path is not a file: {}", abs.display()),
            json!({}),
        ));
    }
    let before_sha = sha256_file(&abs)?;
    let raw = std::fs::read_to_string(&abs)
        .map_err(|e| DkError::internal(format!("Cannot read {}: {e}", abs.display())))?;
    let doc: Value = serde_json::from_str(&raw).map_err(|e| {
        DkError::format(
            format!("Invalid registry JSON: {e}"),
            json!({ "path": abs.display().to_string() }),
        )
    })?;
    let schema_version = doc
        .get("schema_version")
        .and_then(Value::as_str)
        .unwrap_or("");
    if schema_version != "1.0" {
        return Err(DkError::format(
            format!("Unsupported registry schema_version '{schema_version}' (expected '1.0')"),
            json!({ "schema_version": schema_version }),
        ));
    }
    let assets_arr = doc
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| DkError::format("Registry JSON missing 'assets' array", json!({})))?;
    let declared_statuses: Vec<String> = doc
        .get("asset_statuses")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| KNOWN_STATUSES.iter().map(|s| s.to_string()).collect());

    let mut created = 0usize;
    let mut deduplicated = 0usize;
    let mut items_out = Vec::new();
    let source_disp = display_path(&abs);
    let source_ref = format!("registry:{source_disp}");

    let tx = crate::db::begin_immediate(conn)?;
    for item in assets_arr {
        let external_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        let path_str = item
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                path_str
                    .as_ref()
                    .and_then(|p| {
                        Path::new(p)
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                    })
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| external_id.clone())
            .unwrap_or_else(|| "unnamed-registry-asset".to_string());
        let asset_type = item
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("other")
            .to_string();
        let status = item
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending_review")
            .to_string();
        let status_known =
            declared_statuses.contains(&status) || KNOWN_STATUSES.contains(&status.as_str());
        let evidence_text = item
            .get("evidence")
            .and_then(Value::as_str)
            .map(str::to_string);
        let risk = item.get("risk").and_then(Value::as_str).map(str::to_string);
        let scope = item
            .get("scope")
            .and_then(Value::as_str)
            .map(str::to_string);

        let mut prior_paths = Vec::new();
        if let Some(orig) = item.get("original_path").and_then(Value::as_str) {
            if !orig.trim().is_empty() {
                prior_paths.push((orig.to_string(), "original".to_string()));
            }
        }
        if let Some(pp) = item.get("prior_paths").and_then(Value::as_array) {
            for v in pp {
                if let Some(s) = v.as_str() {
                    prior_paths.push((s.to_string(), "prior".to_string()));
                } else if let Some(s) = v.get("path").and_then(Value::as_str) {
                    prior_paths.push((s.to_string(), "prior".to_string()));
                }
            }
        }

        let extra = json!({
            "original_record": item,
            "status_in_declared_statuses": status_known,
        });

        // Evidence level: registry claims are external declarations. If the path
        // currently exists on disk, DK records that observation separately in
        // locations.observed = 1 while keeping asset evidence_level = ai_report.
        let spec = NewAsset {
            name,
            asset_type,
            status,
            scope,
            risk,
            external_id: external_id.clone(),
            path: path_str.clone(),
            dedup_scope: "registry".to_string(),
            source: "registry".to_string(),
            source_ref: Some(source_ref.clone()),
            source_sha256: Some(before_sha.clone()),
            legacy_evidence: evidence_text,
            evidence_level: EvidenceLevel::AiReport.as_str().to_string(),
            evidence_source: "external".to_string(),
            notes: Some(
                "Imported read-only from registry.json; original file never modified".to_string(),
            ),
            extra_json: extra,
            prior_paths,
        };
        let (asset, was_created) = upsert_asset_tx(&tx, &spec, update_existing)?;
        if was_created {
            created += 1;
        } else {
            deduplicated += 1;
        }
        items_out.push(json!({
            "external_id": external_id,
            "asset_id": asset.id,
            "status": asset.status,
            "created": was_created,
            "path": asset.current_path,
        }));
    }
    let op_id = new_id("op");
    insert_operation(
        &tx,
        &op_id,
        None,
        None,
        "import_registry",
        "success",
        None,
        Some(EvidenceLevel::AiReport.as_str()),
        "external",
        None,
        None,
        &json!({
            "source_file": source_disp,
            "source_sha256_before": before_sha,
            "total_records": assets_arr.len(),
            "created": created,
            "deduplicated": deduplicated,
            "update_existing": update_existing,
            "schema_version": schema_version,
        }),
    )?;
    tx.commit()?;

    let after_sha = sha256_file(&abs)?;
    if after_sha != before_sha {
        return Err(DkError::internal(
            "Safety invariant violated: registry.json changed during read-only import",
        ));
    }
    Ok(json!({
        "source_file": source_disp,
        "schema_version": schema_version,
        "total_records": assets_arr.len(),
        "created": created,
        "deduplicated": deduplicated,
        "source_sha256_before": before_sha,
        "source_sha256_after": after_sha,
        "source_unchanged": true,
        "items": items_out,
    }))
}

pub fn find_imported_source_paths(conn: &Connection) -> Result<Vec<PathBuf>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT source_ref FROM assets WHERE source_ref IS NOT NULL AND (source='registry')",
    )?;
    let mut out = Vec::new();
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    for r in rows {
        let s = r?;
        if let Some(p) = s.strip_prefix("registry:") {
            out.push(PathBuf::from(p));
        }
    }
    Ok(out)
}

pub fn export_registry_json(conn: &Connection, status_filter: Option<&str>) -> Result<Value> {
    let assets = crate::db::list_assets(conn, status_filter, None, None, true, 100_000, 0)?;
    let mut arr = Vec::new();
    for a in assets {
        let locs = list_locations(conn, &a.id)?;
        let original_path = locs
            .iter()
            .find(|l| l.kind == "original")
            .map(|l| l.path.clone())
            .or_else(|| {
                a.extra_json
                    .get("original_record")
                    .and_then(|r| r.get("original_path"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
        let mut prior_paths: Vec<String> = locs
            .iter()
            .filter(|l| l.kind == "prior" || l.kind == "moved_from")
            .map(|l| l.path.clone())
            .collect();
        prior_paths.sort();
        prior_paths.dedup();
        let mut obj = json!({
            "id": a.external_id.clone().unwrap_or_else(|| a.id.clone()),
            "dk_id": a.id,
            "path": a.current_path.clone().unwrap_or_default(),
            "type": a.asset_type,
            "status": a.status,
            "scope": a.scope.clone().unwrap_or_else(|| "path".to_string()),
            "evidence": a.legacy_evidence.clone().unwrap_or_else(|| a.evidence_level.clone()),
        });
        if let Some(r) = a.risk {
            obj["risk"] = Value::String(r);
        }
        if let Some(op) = original_path {
            obj["original_path"] = Value::String(op);
        }
        if let Some(mid) = a
            .extra_json
            .get("original_record")
            .and_then(|r| r.get("migration_id"))
            .cloned()
        {
            obj["migration_id"] = mid;
        }
        if !prior_paths.is_empty() {
            obj["prior_paths"] = json!(prior_paths);
        }
        obj["evidence_level"] = Value::String(a.evidence_level);
        obj["evidence_source"] = Value::String(a.evidence_source);
        if let Some(vs) = a.volume_serial {
            obj["volume_serial"] = json!(vs);
        }
        arr.push(obj);
    }
    Ok(json!({
        "schema_version": "1.0",
        "volume_root": "E:\\",
        "recorded_on": Local::now().format("%Y-%m-%d").to_string(),
        "exported_by": "DeskKeeper dk export --format registry-json (read-only on source ledgers)",
        "asset_statuses": KNOWN_STATUSES,
        "assets": arr,
    }))
}

pub fn write_export_file(
    out_path: &Path,
    content: &[u8],
    extra_protected: &[PathBuf],
) -> Result<Value> {
    assert_not_management_write_target(out_path, extra_protected)?;
    let abs = normalize_abs(out_path)?;
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = abs.with_extension("dk-export.tmp");
    std::fs::write(&tmp, content)?;
    if abs.exists() {
        std::fs::remove_file(&abs)?;
    }
    std::fs::rename(&tmp, &abs)?;
    Ok(json!({
        "out": abs.display().to_string(),
        "bytes": content.len(),
        "sha256": sha256_file(&abs)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::BUILTIN_PROTECTED;

    #[test]
    fn management_dir_export_refused_lexically_and_builtin_protected() {
        // Pure lexical guard: touches NO filesystem entries on the protected management dir.
        let r = assert_not_management_write_target(
            Path::new(r"E:\00_Management\sub\nonexistent-file.json"),
            &[],
        );
        assert!(r.is_err());
        assert_eq!(r.unwrap_err().exit_code, 5);
        assert!(BUILTIN_PROTECTED
            .iter()
            .any(|(p, _, _)| *p == r"E:\00_Management"));
    }
}
