use crate::db::{
    begin_immediate, find_asset_by_ref, insert_operation, list_plans, new_id,
    set_current_location_tx, upsert_asset_tx, AppConfig, NewAsset,
};
use crate::error::{exit, DkError, Result};
use crate::manifest::sha256_file;
use crate::paths::{display_path, is_reparse_point, normalize_abs, path_key_str};
use crate::types::KNOWN_STATUSES;
use crate::types::{EvidenceLevel, EvidenceSource};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[allow(clippy::too_many_arguments)]
pub fn cmd_add(
    conn: &mut Connection,
    name: Option<&str>,
    path: Option<&str>,
    external_id: Option<&str>,
    asset_type: &str,
    status: &str,
    scope: Option<&str>,
    risk: Option<&str>,
    evidence_level: Option<EvidenceLevel>,
    evidence_source: Option<EvidenceSource>,
    notes: Option<&str>,
    update_existing: bool,
) -> Result<Value> {
    if name.is_none() && path.is_none() && external_id.is_none() {
        return Err(DkError::usage(
            "`dk add` requires at least one of --name, --path, or --external-id",
            json!({}),
        ));
    }
    let mut abs_path_str = None;
    let mut path_exists = false;
    let mut is_rp = false;
    if let Some(p) = path {
        let abs = normalize_abs(Path::new(p))?;
        path_exists = abs.exists();
        is_rp = is_reparse_point(&abs)?;
        abs_path_str = Some(display_path(&abs));
    }
    // Evidence level derived honestly unless explicitly supplied.
    let (ev_level, ev_source) = match (evidence_level, evidence_source) {
        (Some(l), s) => (l, s.unwrap_or(EvidenceSource::External)),
        (None, Some(s)) => (EvidenceLevel::AiReport, s),
        (None, None) => {
            if path_exists {
                (EvidenceLevel::PathObserved, EvidenceSource::Dk)
            } else {
                (EvidenceLevel::AiReport, EvidenceSource::External)
            }
        }
    };
    let derived_name = name
        .map(str::to_string)
        .or_else(|| {
            abs_path_str.as_ref().and_then(|p| {
                Path::new(p)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
            })
        })
        .or_else(|| external_id.map(str::to_string))
        .unwrap_or_else(|| "unnamed".to_string());

    let spec = NewAsset {
        name: derived_name,
        asset_type: asset_type.to_string(),
        status: status.to_string(),
        scope: scope.map(str::to_string),
        risk: risk.map(str::to_string),
        external_id: external_id.map(str::to_string),
        path: abs_path_str,
        dedup_scope: "manual".to_string(),
        source: "manual".to_string(),
        source_ref: None,
        source_sha256: None,
        legacy_evidence: None,
        evidence_level: ev_level.as_str().to_string(),
        evidence_source: ev_source.as_str().to_string(),
        notes: notes.map(str::to_string),
        extra_json: json!({ "path_exists_at_add": path_exists, "is_reparse_point": is_rp }),
        prior_paths: vec![],
    };
    let spec_ref = &spec;
    let out = crate::db::run_write_tx(conn, move |tx| {
        let (rec, created) = upsert_asset_tx(tx, spec_ref, update_existing)?;
        insert_operation(
            tx,
            &new_id("op"),
            Some(&rec.id),
            None,
            "add",
            if created { "success" } else { "recorded" },
            Some("add"),
            Some(rec.evidence_level.as_str()),
            &rec.evidence_source,
            None,
            rec.current_path.as_deref(),
            &json!({ "created": created, "deduplicated": !created, "path_exists_at_add": path_exists }),
        )?;
        Ok((rec, created))
    })?;
    let (rec, created) = out;
    Ok(json!({
        "created": created,
        "deduplicated": !created,
        "asset": rec,
        "path_observation": {
            "path_exists": path_exists,
            "is_reparse_point": is_rp,
            "observed_by": "dk",
        },
    }))
}

pub fn cmd_scan(
    conn: &mut Connection,
    root: &Path,
    depth: usize,
    hash_files: bool,
    asset_type: &str,
) -> Result<Value> {
    let root_abs = normalize_abs(root)?;
    if !root_abs.exists() {
        return Err(DkError::not_found(
            format!("Scan root does not exist: {}", display_path(&root_abs)),
            json!({ "root": display_path(&root_abs) }),
        ));
    }
    if is_reparse_point(&root_abs)? {
        return Err(DkError::policy(
            format!(
                "Scan root is a reparse point; refusing to follow: {}",
                display_path(&root_abs)
            ),
            json!({ "root": display_path(&root_abs), "reason": "reparse_root" }),
        ));
    }
    let mut discovered = 0usize;
    let mut updated_or_seen = 0usize;
    let mut skipped_reparse = Vec::new();
    let mut entries_out = Vec::new();

    let mut stack = vec![(root_abs.clone(), 0usize)];
    while let Some((dir, cur_depth)) = stack.pop() {
        if cur_depth >= depth {
            continue;
        }
        let rd = fs::read_dir(&dir)
            .map_err(|e| DkError::internal(format!("Cannot read {}: {e}", dir.display())))?;
        let mut children = Vec::new();
        for e in rd {
            children.push(e.map_err(|err| DkError::internal(err.to_string()))?.path());
        }
        children.sort();
        for p in children {
            let md = fs::symlink_metadata(&p)
                .map_err(|e| DkError::internal(format!("lstat {} failed: {e}", p.display())))?;
            let attrs = std::os::windows::fs::MetadataExt::file_attributes(&md);
            if (attrs & 0x400) != 0 {
                skipped_reparse.push(display_path(&p));
                continue;
            }
            if p.file_name()
                .map(|n| n.to_string_lossy().starts_with(".dk-"))
                .unwrap_or(false)
            {
                // Never index DeskKeeper's own internal backup/staging folders.
                continue;
            }
            let is_dir = md.is_dir();
            let sha = if !is_dir && hash_files {
                Some(sha256_file(&p)?)
            } else {
                None
            };
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "unknown".into());
            let spec = NewAsset {
                name,
                asset_type: if is_dir {
                    asset_type.to_string()
                } else {
                    "file".to_string()
                },
                status: "pending_review".to_string(),
                scope: None,
                risk: None,
                external_id: None,
                path: Some(display_path(&p)),
                dedup_scope: "scan".to_string(),
                source: "scan".to_string(),
                source_ref: Some(format!("scan_root:{}", display_path(&root_abs))),
                source_sha256: sha,
                legacy_evidence: None,
                evidence_level: EvidenceLevel::PathObserved.as_str().to_string(),
                evidence_source: EvidenceSource::Dk.as_str().to_string(),
                notes: None,
                extra_json: json!({
                    "size_bytes": md.len(),
                    "is_dir": is_dir,
                    "scanned_root": display_path(&root_abs),
                }),
                prior_paths: vec![],
            };
            let tx = begin_immediate(conn)?;
            let (rec, created) = upsert_asset_tx(&tx, &spec, true)?;
            tx.commit()?;
            if created {
                discovered += 1;
            } else {
                updated_or_seen += 1;
            }
            entries_out.push(json!({
                "asset_id": rec.id,
                "path": rec.current_path,
                "created": created,
                "size_bytes": md.len(),
            }));
            if is_dir && cur_depth + 1 < depth {
                stack.push((p, cur_depth + 1));
            }
        }
    }
    let op_id = new_id("op");
    insert_operation(
        conn,
        &op_id,
        None,
        None,
        "scan",
        "success",
        Some("scan"),
        Some(EvidenceLevel::PathObserved.as_str()),
        "dk",
        None,
        Some(&display_path(&root_abs)),
        &json!({ "root": display_path(&root_abs), "depth": depth, "discovered": discovered, "existing_seen": updated_or_seen, "skipped_reparse": skipped_reparse.len() }),
    )?;
    Ok(json!({
        "root": display_path(&root_abs),
        "depth": depth,
        "discovered_new": discovered,
        "already_known_updated": updated_or_seen,
        "skipped_reparse_points": skipped_reparse,
        "entries": entries_out,
        "evidence_level": EvidenceLevel::PathObserved.as_str(),
        "evidence_source": EvidenceSource::Dk.as_str(),
    }))
}

pub fn cmd_audit(
    conn: &Connection,
    config: &AppConfig,
    scope_cli: &[String],
    strict: bool,
) -> Result<(Value, i32)> {
    let assets = crate::db::list_assets(conn, None, None, None, true, 100_000, 0)?;
    let rules = crate::db::list_policy_rules(conn)?;
    let mut findings: Vec<Value> = Vec::new();
    let mut checked_paths = 0usize;
    let mut by_path_key: BTreeMap<(u32, String), Vec<String>> = BTreeMap::new();

    for a in &assets {
        if matches!(
            a.status.as_str(),
            "deleted" | "archived" | "recycled_observed"
        ) {
            continue;
        }
        if a.evidence_level == EvidenceLevel::AiReport.as_str() {
            findings.push(json!({
                "severity": "info",
                "code": "ai_report_only_evidence",
                "asset_id": a.id,
                "message": "Asset has only external/AI report evidence (not independently verified by DK)",
            }));
        }
        if let Some(cur) = &a.current_path {
            checked_paths += 1;
            let p = PathBuf::from(cur);
            let exists = p.exists();
            if !exists {
                findings.push(json!({
                    "severity": "medium",
                    "code": "current_path_missing",
                    "asset_id": a.id,
                    "path": cur,
                    "message": "Registered current path does not exist on disk",
                }));
            } else if let Ok(true) = is_reparse_point(&p) {
                findings.push(json!({
                    "severity": "medium",
                    "code": "current_path_is_reparse_point",
                    "asset_id": a.id,
                    "path": cur,
                    "message": "Current path is a symlink/junction reparse point",
                }));
            }
            let vol = a.volume_serial.unwrap_or(0);
            by_path_key
                .entry((vol, path_key_str(&p)))
                .or_default()
                .push(a.id.clone());
        }
    }
    for ((_vol, pk), ids) in &by_path_key {
        if ids.len() > 1 {
            findings.push(json!({
                "severity": "medium",
                "code": "duplicate_live_path",
                "asset_ids": ids,
                "path_key": pk,
                "message": "Multiple non-deleted assets point to the same path on the same volume",
            }));
        }
    }

    for r in &rules {
        if r.rule_type != "protected" {
            continue;
        }
        let rk = path_key_str(&PathBuf::from(&r.path));
        for a in &assets {
            if matches!(
                a.status.as_str(),
                "deleted" | "archived" | "recycled_observed"
            ) {
                continue;
            }
            if let Some(cur) = &a.current_path {
                let ck = path_key_str(Path::new(cur));
                if (ck == rk || (r.recursive && crate::paths::key_is_within(&ck, &rk)))
                    && a.status != "protected"
                    && a.source != "registry"
                {
                    findings.push(json!({
                        "severity": "medium",
                        "code": "asset_inside_protected_path",
                        "asset_id": a.id,
                        "path": cur,
                        "matched_rule": r.path,
                        "message": "Asset is inside a protected policy path",
                    }));
                }
            }
        }
    }

    // Migration plan safety audit: interrupted applies & manual recovery needs.
    let active_plans = list_plans(conn, None, 1000)?;
    let mut plans_attention = 0usize;
    for p in &active_plans {
        if p.status == "applying" || p.status == "failed_manual_recovery" {
            plans_attention += 1;
            // Load baseline manifest for this plan to verify surviving copies by SHA-256.
            let manifest_json: Option<String> = conn
                .query_row(
                    "SELECT manifest_json FROM plans WHERE plan_id=?1",
                    rusqlite::params![p.plan_id],
                    |r| r.get(0),
                )
                .ok();
            let baseline = manifest_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<crate::manifest::Manifest>(s).ok());

            let stage_eff = p.staging_path.clone().unwrap_or_else(|| {
                display_path(&crate::manifest::sibling_stage_path(
                    Path::new(&p.target_path),
                    &p.plan_id,
                ))
            });
            let inspect = |path_s: &str| -> (bool, Option<bool>, Option<String>) {
                let pp = Path::new(path_s);
                let exists = fs::symlink_metadata(pp).is_ok();
                if !exists {
                    return (false, Some(false), None);
                }
                match crate::manifest::compute_manifest(pp) {
                    Ok(m) => {
                        let matched = baseline.as_ref().map(|b| b.root_sha256 == m.root_sha256);
                        (true, matched, None)
                    }
                    Err(e) => (true, None, Some(e.message)),
                }
            };
            let (src_exists, src_match, src_err) = inspect(&p.source_path);
            let (tgt_exists, tgt_match, tgt_err) = inspect(&p.target_path);
            let (stage_exists, stage_match, stage_err) = inspect(&stage_eff);
            let (bk_exists, bk_match, bk_err) = match &p.backup_path {
                Some(bp) => inspect(bp),
                None => (false, None, None),
            };

            let mut complete_copy_paths = Vec::new();
            for (path_s, mflag) in [
                (p.source_path.as_str(), src_match),
                (p.target_path.as_str(), tgt_match),
                (stage_eff.as_str(), stage_match),
                (p.backup_path.as_deref().unwrap_or(""), bk_match),
            ] {
                if !path_s.is_empty() && mflag == Some(true) {
                    let disp = display_path(Path::new(path_s));
                    if !complete_copy_paths.contains(&disp) {
                        complete_copy_paths.push(disp);
                    }
                }
            }

            let db_current_path = crate::db::get_asset_tx(conn, &p.asset_id)
                .ok()
                .and_then(|a| a.current_path);
            let last_phase: Option<String> = conn
                .query_row(
                    "SELECT action FROM operations WHERE plan_id=?1 AND kind='apply_phase' ORDER BY id DESC LIMIT 1",
                    rusqlite::params![p.plan_id],
                    |r| r.get(0),
                )
                .ok();

            let mut actions: Vec<String> = Vec::new();
            if !complete_copy_paths.is_empty() {
                actions.push(format!(
                    "Verified complete baseline copy exists at: {} (independently SHA-256 checked by audit)",
                    complete_copy_paths.join(", ")
                ));
            } else {
                actions.push("NO surviving copy matched plan baseline hash in audit; preserve all files and escalate to human manual recovery immediately".into());
            }
            if src_exists && src_match == Some(true) {
                actions.push(
                    "Original source is intact at its original path; review partial staging/duplicates with a human. Optional: dk recover --plan <id> --confirm <id> --authorize <user_ref> confirms source in place and marks plan rolled_back (deletes nothing)."
                        .into(),
                );
            } else if !src_exists && !complete_copy_paths.is_empty() {
                actions.push(
                    "Original source path is currently absent; after human review run: dk recover --plan <id> --confirm <id> --authorize <user_ref> (restores original path from verified copy, never overwrites, deletes nothing in interrupted recovery)."
                        .into(),
                );
            } else {
                actions.push(
                    "Automatic recovery is NOT safe here; labeled manual recovery. Preserve every listed path and ask the user to decide."
                        .into(),
                );
            }

            findings.push(json!({
                "severity": "high",
                "code": if p.status == "applying" { "interrupted_applying_plan" } else { "manual_recovery_required_plan" },
                "plan_id": p.plan_id,
                "asset_id": p.asset_id,
                "manual_recovery_required": true,
                "auto_cleanup_performed": false,
                "message": "Plan interrupted or requires manual recovery. DeskKeeper performed NO deletion or overwrite on disk.",
                "facts": {
                    "plan_status": p.status,
                    "db_current_path": db_current_path,
                    "source_exists": src_exists,
                    "source_matches_baseline": src_match,
                    "source_error": src_err,
                    "target_exists": tgt_exists,
                    "target_matches_baseline": tgt_match,
                    "target_error": tgt_err,
                    "staging_path": stage_eff,
                    "db_staging_path": p.staging_path,
                    "staging_exists": stage_exists,
                    "staging_matches_baseline": stage_match,
                    "staging_error": stage_err,
                    "backup_path": p.backup_path,
                    "backup_exists": if p.backup_path.is_some() { Some(bk_exists) } else { None },
                    "backup_matches_baseline": bk_match,
                    "backup_error": bk_err,
                    "last_completed_phase": last_phase,
                },
                "complete_copy_paths": complete_copy_paths,
                "recommended_actions": actions,
            }));
        }
    }

    let high_count = findings.iter().filter(|f| f["severity"] == "high").count();
    let medium_count = findings
        .iter()
        .filter(|f| f["severity"] == "medium")
        .count();
    let info_count = findings.iter().filter(|f| f["severity"] == "info").count();
    let scope_effective: Vec<String> = if !scope_cli.is_empty() {
        scope_cli.to_vec()
    } else {
        config.allowed_roots.clone()
    };

    let report = json!({
        "summary": {
            "assets_total": assets.len(),
            "paths_checked": checked_paths,
            "active_policy_rules": rules.len(),
            "plans_total": active_plans.len(),
            "plans_needing_attention": plans_attention,
            "findings_high": high_count,
            "findings_medium": medium_count,
            "findings_info": info_count,
            "strict_mode": strict,
        },
        "scope_roots": scope_effective,
        "findings": findings,
        "read_only_filesystem": true,
    });
    // Audit log is written to DK's own SQLite audit table only (never to disk files).
    // Use unchecked transaction-less insert via execute on &Connection.
    crate::db::insert_operation(
        conn,
        &new_id("op"),
        None,
        None,
        "audit",
        "success",
        Some("audit"),
        Some(EvidenceLevel::PathObserved.as_str()),
        "dk",
        None,
        None,
        &report["summary"],
    )?;
    let exit_code = if strict && (high_count > 0 || medium_count > 0) {
        exit::AUDIT_FINDINGS
    } else {
        exit::OK
    };
    Ok((report, exit_code))
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_record(
    conn: &mut Connection,
    asset_ident: &str,
    action: &str,
    result: &str,
    evidence_level: Option<EvidenceLevel>,
    evidence_source: EvidenceSource,
    new_path: Option<&str>,
    new_status: Option<&str>,
    note: Option<&str>,
    external_ref: Option<&str>,
) -> Result<Value> {
    if action.trim().is_empty() {
        return Err(DkError::usage("--action must not be empty", json!({})));
    }
    let asset = find_asset_by_ref(conn, asset_ident)?;
    let level = evidence_level.unwrap_or(EvidenceLevel::AiReport);
    let old_path = asset.current_path.clone();
    let mut new_abs_disp: Option<String> = None;
    let mut new_path_exists = false;
    if let Some(np) = new_path {
        let abs = normalize_abs(Path::new(np))?;
        new_path_exists = abs.exists();
        new_abs_disp = Some(display_path(&abs));
    }

    let tx = begin_immediate(conn)?;
    if let Some(np) = &new_abs_disp {
        // Asset ID stays unchanged even when an external tool moved it.
        set_current_location_tx(
            &tx,
            &asset.id,
            np,
            new_path_exists,
            EvidenceLevel::PathObserved.as_str(),
        )?;
    }
    let status_to_set = new_status.unwrap_or(&asset.status).to_string();
    let combined_level = if new_path_exists && level < EvidenceLevel::PathObserved {
        EvidenceLevel::PathObserved.as_str()
    } else {
        level.as_str()
    };
    tx.execute(
        "UPDATE assets SET status=?2, evidence_level=?3, evidence_source=?4, notes=COALESCE(?5, notes), updated_at=?6 WHERE id=?1",
        params![
            asset.id,
            status_to_set,
            combined_level,
            evidence_source.as_str(),
            note,
            crate::db::now_rfc3339()
        ],
    )?;
    let op_id = new_id("op");
    insert_operation(
        &tx,
        &op_id,
        Some(&asset.id),
        None,
        "record",
        if result == "success" {
            "recorded"
        } else if result == "failure" {
            "failure"
        } else {
            "recorded"
        },
        Some(action),
        Some(level.as_str()),
        evidence_source.as_str(),
        old_path.as_deref(),
        new_abs_disp.as_deref().or(old_path.as_deref()),
        &json!({
            "external_report": {
                "action": action,
                "claimed_result": result,
                "claimed_evidence_level": level.as_str(),
                "note": note,
                "external_ref": external_ref,
                "performed_by_dk": false,
            },
            "dk_independent_observation": {
                "old_path": old_path,
                "old_path_exists_now": old_path.as_ref().map(|p| Path::new(p).exists()),
                "new_path": new_abs_disp,
                "new_path_exists_now": if new_abs_disp.is_some() { Some(new_path_exists) } else { None },
            },
            "known_statuses": KNOWN_STATUSES,
        }),
    )?;
    tx.commit()?;
    let updated = crate::db::get_asset_tx(conn, &asset.id)?;
    Ok(json!({
        "recorded": true,
        "executed_by_dk": false,
        "operation_id": op_id,
        "asset": updated,
        "evidence_level": level.as_str(),
        "evidence_source": evidence_source.as_str(),
        "evidence_interpretation": evidence_interpretation(level, evidence_source),
    }))
}

fn evidence_interpretation(level: EvidenceLevel, src: EvidenceSource) -> String {
    if src != EvidenceSource::Dk {
        format!(
            "Externally reported evidence level '{}' (source={}). Recorded as report only; DK did not execute or independently verify this claim beyond filesystem path existence.",
            level.as_str(),
            src.as_str()
        )
    } else {
        "Reported with source=dk label by caller; DK record command itself performs no install/uninstall/launch action.".to_string()
    }
}
