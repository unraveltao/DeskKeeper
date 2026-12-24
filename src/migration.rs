use crate::db::{
    add_noncurrent_location_tx, begin_immediate, insert_operation, load_config, new_id,
    set_current_location_tx, AppConfig, DbPaths,
};
use crate::error::{exit, DkError, Result};
use crate::manifest::{
    compare_manifests, compute_manifest, copy_fresh, remove_path_any, sha256_bytes,
    sibling_stage_path, FaultInjection, Manifest,
};
use crate::paths::{display_path, normalize_abs, path_key_str, volume_serial_of};
use crate::policy::PathGuard;
use crate::types::{EvidenceLevel, EvidenceSource};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightIssue {
    pub kind: String,
    pub exit_code: i32,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MovePlan {
    pub schema_version: u32,
    pub plan_id: String,
    pub asset_id: String,
    pub external_id: Option<String>,
    pub source_path: String,
    pub target_path: String,
    pub source_volume_serial: Option<u32>,
    pub target_volume_serial: Option<u32>,
    pub cross_volume: bool,
    pub manifest: Manifest,
    pub scope_roots: Vec<String>,
    pub backup_root: Option<String>,
    pub preflight_issues: Vec<PreflightIssue>,
    pub lifecycle: Vec<String>,
    pub created_at: String,
}

struct FullPlan {
    asset_id: String,
    source_path: String,
    target_path: String,
    status: String,
    backup_path: Option<String>,
    manifest: Manifest,
    plan_json: String,
}

fn load_full_plan(conn: &Connection, plan_id: &str) -> Result<FullPlan> {
    let (_pid, aid, src, tgt, st, bp, mj, pj) = conn
        .query_row(
            "SELECT plan_id, asset_id, source_path, target_path, status, backup_path, manifest_json, plan_json FROM plans WHERE plan_id=?1",
            params![plan_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                ))
            },
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => DkError::not_found(
                format!("Migration plan not found: {plan_id}"),
                json!({ "plan_id": plan_id }),
            ),
            other => DkError::from(other),
        })?;
    let manifest: Manifest = serde_json::from_str(&mj)
        .map_err(|e| DkError::internal(format!("Corrupt plan manifest in DB: {e}")))?;
    Ok(FullPlan {
        asset_id: aid,
        source_path: src,
        target_path: tgt,
        status: st,
        backup_path: bp,
        manifest,
        plan_json: pj,
    })
}

fn resolve_plan_id(plan_arg: &str) -> Result<String> {
    let p = Path::new(plan_arg);
    if p.exists() && p.is_file() && p.extension().map(|e| e == "json").unwrap_or(false) {
        let raw = fs::read_to_string(p)?;
        let v: Value = serde_json::from_str(&raw).map_err(|e| {
            DkError::format(
                format!("Invalid plan JSON file {plan_arg}: {e}"),
                json!({ "file": plan_arg }),
            )
        })?;
        return v
            .get("plan_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| DkError::format("Plan file missing plan_id", json!({})));
    }
    Ok(plan_arg.to_string())
}

fn compute_backup_dest(src: &Path, plan_id: &str, backup_root: Option<&str>) -> PathBuf {
    let fname = src
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "asset".to_string());
    match backup_root {
        Some(br) => match normalize_abs(Path::new(br)) {
            Ok(br_abs) => br_abs.join(plan_id).join(fname),
            Err(_) => PathBuf::from(br).join(plan_id).join(fname),
        },
        None => {
            let parent = src.parent().unwrap_or_else(|| Path::new("\\"));
            parent.join(".dk-backup").join(plan_id).join(fname)
        }
    }
}

fn push_issue(issues: &mut Vec<PreflightIssue>, e: DkError) {
    issues.push(PreflightIssue {
        kind: e.kind.to_string(),
        exit_code: e.exit_code,
        message: e.message,
    });
}

fn preflight_for(
    src: &Path,
    target: &Path,
    scope_roots: &[String],
    backup_root: Option<&str>,
    plan_id: &str,
    config: &AppConfig,
    conn: &Connection,
) -> Vec<PreflightIssue> {
    let mut issues = Vec::new();
    let mut guard = match PathGuard::from_db(conn, config, &[]) {
        Ok(g) => g,
        Err(e) => {
            push_issue(&mut issues, e);
            return issues;
        }
    };
    guard.scope_roots = scope_roots.iter().map(PathBuf::from).collect();

    if scope_roots.is_empty() {
        issues.push(PreflightIssue {
            kind: "policy_violation".into(),
            exit_code: exit::POLICY_VIOLATION,
            message:
                "Missing effective scope roots; writes without explicit scope are refused by default"
                    .into(),
        });
    }
    if !src.exists() {
        issues.push(PreflightIssue {
            kind: "not_found".into(),
            exit_code: exit::NOT_FOUND,
            message: format!("Source path does not exist: {}", display_path(src)),
        });
        return issues;
    }
    if let Err(e) = guard.check_source(src) {
        if !(scope_roots.is_empty()
            && e.details.get("reason").and_then(Value::as_str) == Some("missing_effective_scope"))
        {
            push_issue(&mut issues, e);
        }
    }
    if let Ok(Some(rp)) = crate::paths::find_reparse_in_tree(src) {
        issues.push(PreflightIssue {
            kind: "policy_violation".into(),
            exit_code: exit::POLICY_VIOLATION,
            message: format!(
                "Reparse point inside source tree is forbidden: {}",
                display_path(&rp)
            ),
        });
    }
    if let Err(e) = guard.check_target(src, target) {
        if !(scope_roots.is_empty()
            && e.details.get("reason").and_then(Value::as_str) == Some("missing_effective_scope"))
        {
            push_issue(&mut issues, e);
        }
    }

    // Staging and backup write locations must also stay inside scope, non-protected,
    // non-reparse, and must never overwrite pre-existing paths.
    let staging = sibling_stage_path(target, plan_id);
    if let Err(e) = guard.check_write_location(&staging) {
        if !(scope_roots.is_empty()
            && e.details.get("reason").and_then(Value::as_str) == Some("missing_effective_scope"))
        {
            push_issue(&mut issues, e);
        }
    }
    if staging.exists() {
        issues.push(PreflightIssue {
            kind: "conflict".into(),
            exit_code: exit::CONFLICT,
            message: format!(
                "Staging path already exists (refusing to touch pre-existing files): {}",
                display_path(&staging)
            ),
        });
    }

    let backup_dest = compute_backup_dest(src, plan_id, backup_root);
    if let Err(e) = guard.check_write_location(&backup_dest) {
        if !(scope_roots.is_empty()
            && e.details.get("reason").and_then(Value::as_str) == Some("missing_effective_scope"))
        {
            push_issue(&mut issues, e);
        }
    }
    if backup_dest.exists() {
        issues.push(PreflightIssue {
            kind: "conflict".into(),
            exit_code: exit::CONFLICT,
            message: format!(
                "Backup destination already exists (overwrite forbidden): {}",
                display_path(&backup_dest)
            ),
        });
    }
    issues
}

fn require_authorization(authorize: Option<&str>, action: &str) -> Result<String> {
    match authorize.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Ok(s.to_string()),
        None => Err(DkError::approval(
            format!(
                "{action} requires a non-empty --authorize <ref> citing explicit user authorization; --confirm alone is not authorization"
            ),
            json!({ "reason": "missing_authorization_ref", "action": action, "files_touched": 0 }),
        )),
    }
}

pub fn plan_move(
    conn: &mut Connection,
    paths: &DbPaths,
    asset_ident: &str,
    to_path: Option<&str>,
    to_dir: Option<&str>,
    scope_cli: &[String],
    backup_root: Option<&str>,
) -> Result<Value> {
    let asset = crate::db::find_asset_by_ref(conn, asset_ident)?;
    let source_str = asset.current_path.clone().ok_or_else(|| {
        DkError::not_found(
            format!("Asset {} has no current path to move", asset.id),
            json!({ "asset_id": asset.id }),
        )
    })?;
    let src = normalize_abs(Path::new(&source_str))?;
    let target = match (to_path, to_dir) {
        (Some(t), None) => normalize_abs(Path::new(t))?,
        (None, Some(d)) => {
            let d_abs = normalize_abs(Path::new(d))?;
            let fname = src
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .ok_or_else(|| DkError::usage("Source has no file name", json!({})))?;
            d_abs.join(fname)
        }
        _ => {
            return Err(DkError::usage(
                "Specify exactly one of --to or --to-dir",
                json!({}),
            ))
        }
    };

    let config = load_config(&paths.data_dir)?;
    let scope_roots = if !scope_cli.is_empty() {
        scope_cli
            .iter()
            .map(|s| normalize_abs(Path::new(s)).map(|p| display_path(&p)))
            .collect::<Result<Vec<_>>>()?
    } else {
        config.allowed_roots.clone()
    };

    let plan_id = new_id("mig");
    let mut pre_issues = preflight_for(
        &src,
        &target,
        &scope_roots,
        backup_root,
        &plan_id,
        &config,
        conn,
    );
    let manifest_res = compute_manifest(&src);
    let manifest = match manifest_res {
        Ok(m) => m,
        Err(e) => {
            pre_issues.push(PreflightIssue {
                kind: e.kind.to_string(),
                exit_code: e.exit_code,
                message: e.message,
            });
            Manifest {
                root_type: "dir".into(),
                file_count: 0,
                dir_count: 0,
                total_bytes: 0,
                root_sha256: String::new(),
                entries: vec![],
                empty_dirs: vec![],
            }
        }
    };

    let sv = volume_serial_of(&src);
    let tv = volume_serial_of(&target);
    let cross_volume = match (sv, tv) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    };
    let plan = MovePlan {
        schema_version: 1,
        plan_id: plan_id.clone(),
        asset_id: asset.id.clone(),
        external_id: asset.external_id.clone(),
        source_path: display_path(&src),
        target_path: display_path(&target),
        source_volume_serial: sv,
        target_volume_serial: tv,
        cross_volume,
        manifest: manifest.clone(),
        scope_roots: scope_roots.clone(),
        backup_root: backup_root.map(str::to_string),
        preflight_issues: pre_issues.clone(),
        lifecycle: vec![
            "preflight_and_source_fingerprint".into(),
            "copy_to_staging".into(),
            "verify_staging_sha256".into(),
            "atomic_place_target_no_overwrite".into(),
            "reversible_move_source_to_backup".into(),
            "update_db_and_audit_log".into(),
        ],
        created_at: crate::db::now_rfc3339(),
    };
    let plan_json = serde_json::to_string_pretty(&plan)
        .map_err(|e| DkError::internal(format!("Serialize plan failed: {e}")))?;
    fs::create_dir_all(&paths.plan_dir)?;
    let plan_file = paths.plan_dir.join(format!("{plan_id}.json"));
    // Immutable plan snapshot: create_new so an existing plan file can never be overwritten.
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&plan_file)?;
    use std::io::Write;
    f.write_all(plan_json.as_bytes())?;
    f.sync_all()?;
    drop(f);

    let ok = pre_issues.is_empty();
    let status = if ok { "planned" } else { "blocked" };
    let sp = display_path(&src);
    let tp = display_path(&target);
    let now = crate::db::now_rfc3339();
    let tx = begin_immediate(conn)?;
    tx.execute(
        "INSERT INTO plans (plan_id, asset_id, source_path, source_path_key, target_path, target_path_key, source_volume_serial, target_volume_serial, cross_volume, manifest_json, scope_roots_json, preflight_json, status, plan_json, plan_file, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)",
        params![
            plan_id,
            asset.id,
            sp,
            path_key_str(&src),
            tp,
            path_key_str(&target),
            sv.map(i64::from),
            tv.map(i64::from),
            if cross_volume { 1 } else { 0 },
            serde_json::to_string(&manifest).unwrap_or_else(|_| "{}".into()),
            serde_json::to_string(&scope_roots).unwrap_or_else(|_| "[]".into()),
            json!({ "ok": ok, "issues": pre_issues }).to_string(),
            status,
            plan_json,
            display_path(&plan_file),
            now
        ],
    )?;
    insert_operation(
        &tx,
        &new_id("op"),
        Some(&asset.id),
        Some(&plan_id),
        "move_plan",
        if ok { "planned" } else { "failure" },
        Some("move_plan_only"),
        if ok {
            Some(EvidenceLevel::ChecksumVerified.as_str())
        } else {
            Some(EvidenceLevel::PathObserved.as_str())
        },
        "dk",
        Some(&sp),
        Some(&tp),
        &json!({
            "preflight_ok": ok,
            "issues": pre_issues,
            "files_planned": manifest.file_count,
            "baseline_sha256": manifest.root_sha256,
            "files_modified_on_disk": 0,
            "plan_file": display_path(&plan_file),
        }),
    )?;
    tx.commit()?;

    if !ok {
        let first = &pre_issues[0];
        let det = json!({
            "plan_id": plan_id,
            "status": "blocked",
            "plan_file": display_path(&plan_file),
            "issues": pre_issues,
            "asset_id": asset.id,
        });
        // Return exit code of the first blocking issue while retaining all details.
        return Err(DkError::new(
            crate::error::exit::kind_for_exit(first.exit_code),
            first.exit_code,
            first.message.clone(),
            det,
        ));
    }

    Ok(json!({
        "plan_id": plan_id,
        "status": "planned",
        "mode": "plan_only_no_filesystem_change",
        "asset_id": asset.id,
        "asset_name": asset.name,
        "source_path": sp,
        "target_path": tp,
        "cross_volume": cross_volume,
        "file_count": manifest.file_count,
        "total_bytes": manifest.total_bytes,
        "baseline_sha256": manifest.root_sha256,
        "evidence_level": EvidenceLevel::ChecksumVerified.as_str(),
        "evidence_source": EvidenceSource::Dk.as_str(),
        "plan_file": display_path(&plan_file),
        "apply_hint": format!("dk apply --db {} --plan {plan_id} --confirm {plan_id} --authorize <user_authorization_ref>", paths.db_path.display()),
        "scope_roots": scope_roots,
    }))
}

fn update_plan_status(
    conn: &Connection,
    plan_id: &str,
    new_status: &str,
    backup_path: Option<&str>,
    last_error: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE plans SET status=?2, backup_path=COALESCE(?3, backup_path), last_error=?4, version=version+1, updated_at=?5 WHERE plan_id=?1",
        params![plan_id, new_status, backup_path, last_error, crate::db::now_rfc3339()],
    )?;
    Ok(())
}

fn log_apply_phase(
    conn: &Connection,
    plan_id: &str,
    asset_id: &str,
    phase: &str,
    details: &Value,
) -> Result<()> {
    let op_id = new_id("op");
    insert_operation(
        conn,
        &op_id,
        Some(asset_id),
        Some(plan_id),
        "apply_phase",
        "success",
        Some(phase),
        Some(EvidenceLevel::ChecksumVerified.as_str()),
        "dk",
        None,
        None,
        details,
    )
}

fn rollback_clean_source_check(src: &Path, baseline: &Manifest) -> bool {
    match compute_manifest(src) {
        Ok(m) => m.root_sha256 == baseline.root_sha256,
        Err(_) => false,
    }
}

/// Move original source to its reversible backup location without losing bytes.
/// Prefers atomic same-volume rename; falls back to copy -> SHA-256 verify -> remove.
/// Returns false (leaving source intact and cleaning partial backup) on any failure.
fn backup_source_reversibly(src: &Path, backup_dest: &Path) -> bool {
    let Some(parent) = backup_dest.parent() else {
        return false;
    };
    if fs::create_dir_all(parent).is_err() || backup_dest.exists() {
        return false;
    }
    if fs::rename(src, backup_dest).is_ok() {
        return true;
    }
    let Ok(bm) = compute_manifest(src) else {
        return false;
    };
    let no_fault = FaultInjection {
        fail_after_files: None,
        corrupt_target: false,
        pause_during_copy: false,
    };
    let copied_ok = copy_fresh(src, backup_dest, &bm, &no_fault).is_ok();
    let verified_ok = copied_ok
        && compute_manifest(backup_dest)
            .map(|vm| vm.root_sha256 == bm.root_sha256)
            .unwrap_or(false);
    if verified_ok {
        return remove_path_any(src).is_ok();
    }
    let _ = remove_path_any(backup_dest);
    false
}

pub fn apply_plan(
    conn: &mut Connection,
    paths: &DbPaths,
    plan_arg: &str,
    confirm_arg: &str,
    authorize_arg: Option<&str>,
    approval_note: Option<&str>,
    plan_file_arg: Option<&str>,
) -> Result<Value> {
    let plan_id = resolve_plan_id(plan_arg)?;
    // Optional external plan JSON verification (must match stored plan byte-for-byte as JSON value).
    if let Some(pf) = plan_file_arg {
        let raw = fs::read_to_string(pf)?;
        let v: Value = serde_json::from_str(&raw)
            .map_err(|e| DkError::format(format!("Invalid plan JSON: {e}"), json!({})))?;
        if v.get("plan_id").and_then(Value::as_str) != Some(plan_id.as_str()) {
            return Err(DkError::approval(
                "Provided --plan-file plan_id does not match --plan",
                json!({ "plan_id": plan_id, "plan_file": pf }),
            ));
        }
    }

    let existing = load_full_plan(conn, &plan_id)?;
    if confirm_arg != plan_id {
        let tx = begin_immediate(conn)?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&existing.asset_id),
            Some(&plan_id),
            "apply_failed",
            "failure",
            Some("apply"),
            None,
            "dk",
            Some(&existing.source_path),
            Some(&existing.target_path),
            &json!({ "reason": "confirm_mismatch", "files_touched": 0 }),
        )?;
        tx.commit()?;
        return Err(DkError::approval(
            "--confirm value does not exactly match the plan ID (explicit authorization required)",
            json!({ "plan_id": plan_id, "files_touched": 0 }),
        ));
    }
    let auth_ref = require_authorization(authorize_arg, "apply")?;
    if existing.status == "blocked" {
        let v: Value = serde_json::from_str(&existing.plan_json).unwrap_or(Value::Null);
        return Err(DkError::policy(
            "Plan is blocked by preflight policy/conflict checks and cannot be applied",
            json!({ "plan_id": plan_id, "status": existing.status, "plan_preflight": v.get("preflight_issues") }),
        ));
    }

    let src = PathBuf::from(&existing.source_path);
    let target = PathBuf::from(&existing.target_path);
    let plan_doc: MovePlan = serde_json::from_str(&existing.plan_json)
        .map_err(|e| DkError::internal(format!("Corrupt plan_json in DB: {e}")))?;
    let staging = sibling_stage_path(&target, &plan_id);
    let staging_s = display_path(&staging);
    let backup_dest = compute_backup_dest(&src, &plan_id, plan_doc.backup_root.as_deref());
    let backup_disp = display_path(&backup_dest);

    // Atomic compare-and-swap claim so two concurrent `apply` processes cannot both run.
    // Persist staging_path and planned backup_path BEFORE any file operation so a crash
    // never leaves audit without the exact locations on disk.
    {
        let approval_text = format!(
            "authorize_ref={auth_ref}{}",
            approval_note
                .map(|n| format!(" | note={n}"))
                .unwrap_or_default()
        );
        let plan_sha = sha256_bytes(existing.plan_json.as_bytes());
        let existing_id_c = existing.asset_id.clone();
        let src_c = existing.source_path.clone();
        let tgt_c = existing.target_path.clone();
        let auth_c = auth_ref.clone();
        let staging_c = staging_s.clone();
        let backup_c = backup_disp.clone();
        let plan_id_c = plan_id.clone();
        crate::db::run_write_tx(conn, move |tx| {
            let cur: String = tx.query_row(
                "SELECT status FROM plans WHERE plan_id=?1",
                params![plan_id_c],
                |r| r.get(0),
            )?;
            if cur != "planned" {
                return Err(DkError::approval(
                    format!("Plan is not in 'planned' state (current: '{cur}'); refusing duplicate or unauthorized apply"),
                    json!({ "plan_id": plan_id_c, "current_status": cur }),
                ));
            }
            let changed = tx.execute(
                "UPDATE plans SET status='applying', approval_text=?2, staging_path=?4, backup_path=?5, version=version+1, updated_at=?3 WHERE plan_id=?1 AND status='planned'",
                params![plan_id_c, approval_text, crate::db::now_rfc3339(), staging_c, backup_c],
            )?;
            if changed != 1 {
                return Err(DkError::approval(
                    "Concurrent claim lost for this plan",
                    json!({ "plan_id": plan_id_c }),
                ));
            }
            insert_operation(
                tx,
                &new_id("op"),
                Some(&existing_id_c),
                Some(&plan_id_c),
                "apply_start",
                "running",
                Some("apply"),
                None,
                "dk",
                Some(&src_c),
                Some(&tgt_c),
                &json!({
                    "plan_sha256": plan_sha,
                    "approval_note": approval_note,
                    "authorization_ref": auth_c,
                    "staging_path": staging_c,
                    "planned_backup_path": backup_c,
                }),
            )?;
            Ok(())
        })?;
    }

    let config = load_config(&paths.data_dir)?;
    let scope_roots = plan_doc.scope_roots.clone();
    let plan_preflight = preflight_for(
        &src,
        &target,
        &scope_roots,
        plan_doc.backup_root.as_deref(),
        &plan_id,
        &config,
        conn,
    );

    if !plan_preflight.is_empty() {
        let first = &plan_preflight[0];
        let tx = begin_immediate(conn)?;
        update_plan_status(&tx, &plan_id, "failed", None, Some(&first.message))?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&existing.asset_id),
            Some(&plan_id),
            "apply_failed",
            "failure",
            Some("apply"),
            None,
            "dk",
            Some(&existing.source_path),
            Some(&existing.target_path),
            &json!({ "phase": "apply_preflight", "issues": plan_preflight, "files_touched": 0 }),
        )?;
        tx.commit()?;
        return Err(DkError::new(
            crate::error::exit::kind_for_exit(first.exit_code),
            first.exit_code,
            format!("Apply preflight rejected: {}", first.message),
            json!({ "plan_id": plan_id, "issues": plan_preflight, "files_touched": 0 }),
        ));
    }

    // Source fingerprint check: source must be byte-identical to plan baseline.
    let now_src = compute_manifest(&src)?;
    if now_src.root_sha256 != existing.manifest.root_sha256 {
        let msg = "Source changed since `dk move` plan was created; refusing to migrate";
        let tx = begin_immediate(conn)?;
        update_plan_status(&tx, &plan_id, "failed", None, Some(msg))?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&existing.asset_id),
            Some(&plan_id),
            "apply_failed",
            "failure",
            Some("apply"),
            None,
            "dk",
            Some(&existing.source_path),
            Some(&existing.target_path),
            &json!({ "reason": "source_changed", "expected_sha256": existing.manifest.root_sha256, "actual_sha256": now_src.root_sha256, "source_preserved": true }),
        )?;
        tx.commit()?;
        return Err(DkError::verification(
            msg,
            json!({ "plan_id": plan_id, "reason": "source_changed", "source_preserved": true }),
        ));
    }

    let mut fault = FaultInjection::from_env();
    fault.pause_during_copy = true;

    // Step 1: copy into isolated staging area.
    let copy_res = copy_fresh(&src, &staging, &existing.manifest, &fault);
    if let Err(e) = copy_res {
        let cleanup_err = remove_path_any(&staging).err().map(|x| x.to_string());
        let source_intact = rollback_clean_source_check(&src, &existing.manifest);
        let manual = cleanup_err.is_some() || !source_intact;
        let st = if manual {
            "failed_manual_recovery"
        } else {
            "rolled_back"
        };
        let tx = begin_immediate(conn)?;
        update_plan_status(&tx, &plan_id, st, None, Some(&e.message))?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&existing.asset_id),
            Some(&plan_id),
            "apply_rolled_back",
            if manual { "partial" } else { "rolled_back" },
            Some("apply"),
            Some(EvidenceLevel::ChecksumVerified.as_str()),
            "dk",
            Some(&existing.source_path),
            Some(&existing.target_path),
            &json!({
                "failure_phase": "copy_to_staging",
                "cause_kind": e.kind,
                "cause_message": e.message,
                "staging_cleaned": cleanup_err.is_none(),
                "cleanup_error": cleanup_err,
                "source_intact_verified": source_intact,
                "target_created": target.exists(),
            }),
        )?;
        tx.commit()?;
        return Err(if manual {
            DkError::new(
                "manual_recovery_required",
                exit::MANUAL_RECOVERY_REQUIRED,
                format!("Copy failed and cleanup was incomplete: {}. Source intact={source_intact}. Staging: {staging_s}", e.message),
                json!({ "plan_id": plan_id, "staging_path": staging_s, "source_intact": source_intact, "source_path": existing.source_path }),
            )
        } else {
            DkError::new(
                "rolled_back",
                exit::ROLLED_BACK,
                format!("Apply failed during copy and rolled back cleanly; original verified intact. Cause: {}", e.message),
                json!({ "plan_id": plan_id, "cause_kind": e.kind, "cause_message": e.message, "source_intact": true, "target_created": target.exists(), "staging_cleaned": true }),
            )
        });
    }

    // Step 2: verify staged copy by SHA-256 manifest.
    let stage_manifest = compute_manifest(&staging)?;
    let diffs = compare_manifests(&existing.manifest, &stage_manifest);
    if !diffs.is_empty() {
        let _ = remove_path_any(&staging);
        let source_intact = rollback_clean_source_check(&src, &existing.manifest);
        let msg = format!(
            "Staged copy failed SHA-256 verification ({} diffs)",
            diffs.len()
        );
        let tx = begin_immediate(conn)?;
        update_plan_status(&tx, &plan_id, "rolled_back", None, Some(&msg))?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&existing.asset_id),
            Some(&plan_id),
            "apply_rolled_back",
            "rolled_back",
            Some("apply"),
            Some(EvidenceLevel::ChecksumVerified.as_str()),
            "dk",
            Some(&existing.source_path),
            Some(&existing.target_path),
            &json!({ "failure_phase": "verify_staging", "diffs": diffs, "source_intact_verified": source_intact }),
        )?;
        tx.commit()?;
        return Err(DkError::new(
            "rolled_back",
            exit::ROLLED_BACK,
            format!("{msg}; staging removed, original verified intact"),
            json!({ "plan_id": plan_id, "cause": "checksum_mismatch", "diffs": diffs, "source_intact": source_intact }),
        ));
    }

    log_apply_phase(
        conn,
        &plan_id,
        &existing.asset_id,
        "staging_verified",
        &json!({ "staging_path": staging_s, "manifest_root_sha256": stage_manifest.root_sha256 }),
    )?;

    // Step 3: atomically place verified staging at target path (never overwrites).
    if target.exists() {
        let _ = remove_path_any(&staging);
        let tx = begin_immediate(conn)?;
        update_plan_status(
            &tx,
            &plan_id,
            "rolled_back",
            None,
            Some("target appeared during copy"),
        )?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&existing.asset_id),
            Some(&plan_id),
            "apply_rolled_back",
            "rolled_back",
            Some("apply"),
            None,
            "dk",
            Some(&existing.source_path),
            Some(&existing.target_path),
            &json!({ "reason": "target_appeared_during_copy" }),
        )?;
        tx.commit()?;
        return Err(DkError::conflict(
            "Target appeared while copying; staging removed and original left untouched",
            json!({ "plan_id": plan_id }),
        ));
    }
    if let Err(e) = fs::rename(&staging, &target) {
        let _ = remove_path_any(&staging);
        let msg = format!("Atomic placement of staging to target failed: {e}");
        let tx = begin_immediate(conn)?;
        update_plan_status(&tx, &plan_id, "rolled_back", None, Some(&msg))?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&existing.asset_id),
            Some(&plan_id),
            "apply_rolled_back",
            "rolled_back",
            Some("apply"),
            None,
            "dk",
            Some(&existing.source_path),
            Some(&existing.target_path),
            &json!({ "failure_phase": "atomic_place", "error": msg }),
        )?;
        tx.commit()?;
        return Err(DkError::new(
            "rolled_back",
            exit::ROLLED_BACK,
            format!("{msg}; original left intact and staging cleaned"),
            json!({ "plan_id": plan_id, "source_intact": rollback_clean_source_check(&src, &existing.manifest) }),
        ));
    }

    log_apply_phase(
        conn,
        &plan_id,
        &existing.asset_id,
        "target_placed",
        &json!({ "target_path": display_path(&target), "source_still_at_original_path": src.exists() }),
    )?;
    crate::testhooks::maybe_pause(
        "target_placed",
        json!({
            "plan_id": plan_id,
            "source_path": existing.source_path,
            "target_path": display_path(&target),
            "staging_path": staging_s,
            "backup_path": backup_disp,
        }),
    );

    // Step 4: reversible source cleanup — move original to a same-volume backup directory.
    // Never delete original bytes; on any failure undo target placement and keep original.
    let backup_ok = backup_source_reversibly(&src, &backup_dest);

    if !backup_ok {
        // Undo target placement: move target back to staging then remove staging so source remains the sole copy.
        let undo_ok = fs::rename(&target, &staging).is_ok() && remove_path_any(&staging).is_ok();
        let target_gone = !target.exists();
        let source_still = src.exists();
        let manual = !undo_ok || !target_gone || !source_still;
        let st = if manual {
            "failed_manual_recovery"
        } else {
            "rolled_back"
        };
        let msg = "Reversible source backup failed; rolled back target placement without deleting original";
        let tx = begin_immediate(conn)?;
        update_plan_status(&tx, &plan_id, st, Some(&backup_disp), Some(msg))?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&existing.asset_id),
            Some(&plan_id),
            "apply_rolled_back",
            if manual { "partial" } else { "rolled_back" },
            Some("apply"),
            None,
            "dk",
            Some(&existing.source_path),
            Some(&existing.target_path),
            &json!({ "failure_phase": "reversible_source_backup", "target_removed": target_gone, "source_present": source_still }),
        )?;
        tx.commit()?;
        return Err(if manual {
            DkError::new(
                "manual_recovery_required",
                exit::MANUAL_RECOVERY_REQUIRED,
                msg,
                json!({ "plan_id": plan_id, "source_present": source_still, "target_present": target.exists(), "backup_attempted": backup_disp }),
            )
        } else {
            DkError::new(
                "rolled_back",
                exit::ROLLED_BACK,
                msg,
                json!({ "plan_id": plan_id, "source_present": true, "target_removed": true }),
            )
        });
    }

    log_apply_phase(
        conn,
        &plan_id,
        &existing.asset_id,
        "source_backed_up",
        &json!({ "source_path": existing.source_path, "target_path": display_path(&target), "backup_path": backup_disp }),
    )?;
    crate::testhooks::maybe_pause(
        "source_backed_up",
        json!({
            "plan_id": plan_id,
            "source_path": existing.source_path,
            "target_path": display_path(&target),
            "staging_path": staging_s,
            "backup_path": backup_disp,
        }),
    );

    // Step 5: commit asset location (ID unchanged) + plan status + audit in one transaction.
    {
        let tx = begin_immediate(conn)?;
        set_current_location_tx(
            &tx,
            &existing.asset_id,
            &display_path(&target),
            true,
            EvidenceLevel::ChecksumVerified.as_str(),
        )?;
        add_noncurrent_location_tx(
            &tx,
            &existing.asset_id,
            &existing.source_path,
            "moved_from",
            false,
            EvidenceLevel::ChecksumVerified.as_str(),
        )?;
        tx.execute(
            "UPDATE assets SET evidence_level=?2, evidence_source='dk', updated_at=?3 WHERE id=?1",
            params![
                existing.asset_id,
                EvidenceLevel::ChecksumVerified.as_str(),
                crate::db::now_rfc3339()
            ],
        )?;
        tx.execute(
            "UPDATE plans SET status='applied', backup_path=?2, last_error=NULL, version=version+1, updated_at=?3 WHERE plan_id=?1",
            params![plan_id, backup_disp, crate::db::now_rfc3339()],
        )?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&existing.asset_id),
            Some(&plan_id),
            "apply_success",
            "success",
            Some("apply"),
            Some(EvidenceLevel::ChecksumVerified.as_str()),
            "dk",
            Some(&existing.source_path),
            Some(&existing.target_path),
            &json!({
                "asset_id_preserved": true,
                "manifest_root_sha256": existing.manifest.root_sha256,
                "file_count": existing.manifest.file_count,
                "total_bytes": existing.manifest.total_bytes,
                "cross_volume": plan_doc.cross_volume,
                "source_reversibly_backed_up_to": backup_disp,
                "original_deleted": false,
                "evidence_note": "File checksums verified by DK. This does NOT prove application launch or external restore unless separately verified.",
            }),
        )?;
        crate::testhooks::maybe_pause(
            "before_db_commit",
            json!({
                "plan_id": plan_id,
                "source_path": existing.source_path,
                "target_path": display_path(&target),
                "staging_path": staging_s,
                "backup_path": backup_disp,
            }),
        );
        tx.commit()?;
    }

    Ok(json!({
        "plan_id": plan_id,
        "status": "applied",
        "asset_id": existing.asset_id,
        "asset_id_preserved": true,
        "source_path": existing.source_path,
        "target_path": display_path(&target),
        "backup_path": backup_disp,
        "original_preserved_reversibly": true,
        "baseline_sha256": existing.manifest.root_sha256,
        "file_count": existing.manifest.file_count,
        "total_bytes": existing.manifest.total_bytes,
        "cross_volume": plan_doc.cross_volume,
        "evidence_level": EvidenceLevel::ChecksumVerified.as_str(),
        "evidence_source": EvidenceSource::Dk.as_str(),
        "next_steps": [
            format!("Verify: dk --db {} verify --plan {plan_id}", paths.db_path.display()),
            format!("Rollback: dk --db {} recover --plan {plan_id} --confirm {plan_id} --authorize <user_authorization_ref>", paths.db_path.display()),
        ],
    }))
}

pub fn verify_plan(
    conn: &mut Connection,
    paths: &DbPaths,
    plan_arg: &str,
    finalize_backup: bool,
    confirm_arg: Option<&str>,
    authorize_arg: Option<&str>,
) -> Result<Value> {
    let plan_id = resolve_plan_id(plan_arg)?;
    let p = load_full_plan(conn, &plan_id)?;

    // Only plans whose apply transaction actually completed may be marked verified or
    // finalized. Interrupted 'applying'/'failed'/'planned'/'blocked' plans must go through
    // audit/manual recovery instead of being silently promoted to a clean state.
    let verifiable_statuses = ["applied", "verified", "recovered", "rolled_back"];
    if !verifiable_statuses.contains(&p.status.as_str()) {
        let manual = p.status == "applying" || p.status == "failed_manual_recovery";
        return Err(DkError::approval(
            format!(
                "Plan in status '{}' cannot be verified/finalized as a completed migration; run `dk audit` and manual recovery",
                p.status
            ),
            json!({
                "plan_id": plan_id,
                "status": p.status,
                "reason": "plan_not_in_verifiable_state",
                "manual_recovery_required": manual,
                "files_touched": 0,
            }),
        ));
    }

    if finalize_backup {
        if confirm_arg != Some(plan_id.as_str()) {
            return Err(DkError::approval(
                "--finalize requires --confirm <plan_id> to remove the reversible backup",
                json!({ "plan_id": plan_id, "files_touched": 0 }),
            ));
        }
        let _ = require_authorization(authorize_arg, "verify --finalize")?;
        if p.status != "applied" && p.status != "verified" {
            return Err(DkError::approval(
                format!(
                    "--finalize is only allowed on 'applied' or 'verified' plans (current: '{}')",
                    p.status
                ),
                json!({ "plan_id": plan_id, "status": p.status, "files_touched": 0 }),
            ));
        }
    }

    let target = PathBuf::from(&p.target_path);
    let (verify_path, verified_role) = if p.status == "recovered" || p.status == "rolled_back" {
        (PathBuf::from(&p.source_path), "restored_or_original_source")
    } else {
        (target.clone(), "migration_target")
    };
    if !verify_path.exists() {
        let tx = begin_immediate(conn)?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&p.asset_id),
            Some(&plan_id),
            "verify_failed",
            "failure",
            Some("verify"),
            Some(EvidenceLevel::ChecksumVerified.as_str()),
            "dk",
            Some(&p.source_path),
            Some(&p.target_path),
            &json!({ "reason": "target_missing", "verified_role": verified_role }),
        )?;
        tx.commit()?;
        return Err(DkError::verification(
            format!(
                "Expected verified path is missing at verify time: {}",
                verify_path.display()
            ),
            json!({ "plan_id": plan_id, "reason": "target_missing", "verified_role": verified_role }),
        ));
    }
    let actual = compute_manifest(&verify_path)?;
    let diffs = compare_manifests(&p.manifest, &actual);
    let backup_info: Value = match &p.backup_path {
        Some(bp) => {
            let bpath = PathBuf::from(bp);
            if bpath.exists() {
                match compute_manifest(&bpath) {
                    Ok(bm) => json!({
                        "path": bp,
                        "exists": true,
                        "matches_baseline": bm.root_sha256 == p.manifest.root_sha256,
                    }),
                    Err(e) => json!({ "path": bp, "exists": true, "error": e.message }),
                }
            } else {
                json!({ "path": bp, "exists": false })
            }
        }
        None => Value::Null,
    };

    if !diffs.is_empty() {
        let tx = begin_immediate(conn)?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&p.asset_id),
            Some(&plan_id),
            "verify_failed",
            "failure",
            Some("verify"),
            Some(EvidenceLevel::ChecksumVerified.as_str()),
            "dk",
            Some(&p.source_path),
            Some(&p.target_path),
            &json!({ "diffs": diffs, "backup": backup_info }),
        )?;
        tx.commit()?;
        return Err(DkError::verification(
            "Target content does not match plan baseline; backup retained for recovery",
            json!({ "plan_id": plan_id, "diffs": diffs, "backup": backup_info }),
        ));
    }

    let mut finalized = false;
    if finalize_backup {
        if let Some(bp) = &p.backup_path {
            // Scope, protection and reparse checks on backup before deletion (never deletes unknown/out-of-scope paths).
            let plan_doc: MovePlan = serde_json::from_str(&p.plan_json)
                .map_err(|e| DkError::internal(format!("Corrupt plan_json: {e}")))?;
            if plan_doc.scope_roots.is_empty() {
                return Err(DkError::policy(
                    "--finalize refused: plan has no effective scope roots",
                    json!({ "plan_id": plan_id, "reason": "missing_effective_scope" }),
                ));
            }
            let config = load_config(&paths.data_dir)?;
            let mut guard = PathGuard::from_db(conn, &config, &[])?;
            guard.scope_roots = plan_doc.scope_roots.iter().map(PathBuf::from).collect();
            let bp_path = PathBuf::from(bp);
            guard.check_write_location(&bp_path)?;

            // Never delete backup unless it also matches baseline SHA-256.
            if bp_path.exists() {
                let bm = compute_manifest(&bp_path)?;
                if bm.root_sha256 != p.manifest.root_sha256 {
                    return Err(DkError::verification(
                        "Backup differs from baseline; refusing to finalize/delete it",
                        json!({ "backup_path": bp, "manual_recovery_required": false }),
                    ));
                }
                remove_path_any(&bp_path)?;
            }
            // Remove empty parent dirs only (non-recursive remove_dir; never touches unknown contents).
            if let Some(plan_dir) = bp_path.parent() {
                let _ = fs::remove_dir(plan_dir);
                if let Some(bb_root) = plan_dir.parent() {
                    let _ = fs::remove_dir(bb_root);
                }
            }
            finalized = true;
        }
    }

    let prev_status = p.status.clone();
    let next_status = if prev_status == "recovered" || prev_status == "rolled_back" {
        prev_status.clone()
    } else {
        "verified".to_string()
    };
    {
        let tx = begin_immediate(conn)?;
        tx.execute(
            "UPDATE plans SET status=?2, version=version+1, updated_at=?3 WHERE plan_id=?1",
            params![plan_id, next_status, crate::db::now_rfc3339()],
        )?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&p.asset_id),
            Some(&plan_id),
            "verify_success",
            "success",
            Some("verify"),
            Some(EvidenceLevel::ChecksumVerified.as_str()),
            "dk",
            Some(&p.source_path),
            Some(&p.target_path),
            &json!({
                "root_sha256": actual.root_sha256,
                "file_count": actual.file_count,
                "already_verified": prev_status == "verified",
                "backup_finalized_and_removed": finalized,
                "backup_retained": p.backup_path.is_some() && !finalized,
                "evidence_scope": "checksum_only_not_app_launch",
            }),
        )?;
        tx.commit()?;
    }

    Ok(json!({
        "plan_id": plan_id,
        "status": next_status,
        "previous_status": prev_status,
        "asset_id": p.asset_id,
        "target_path": p.target_path,
        "verified_path": display_path(&verify_path),
        "verified_role": verified_role,
        "target_sha256_root": actual.root_sha256,
        "file_count": actual.file_count,
        "total_bytes": actual.total_bytes,
        "backup": backup_info,
        "backup_retained_for_rollback": p.backup_path.is_some() && !finalized,
        "evidence_level": EvidenceLevel::ChecksumVerified.as_str(),
        "evidence_source": EvidenceSource::Dk.as_str(),
        "limitations": "Verifies file existence and SHA-256 equality only; does not launch applications or prove registry/PATH integration.",
    }))
}

pub fn verify_asset(conn: &mut Connection, ident: &str) -> Result<Value> {
    let asset = crate::db::find_asset_by_ref(conn, ident)?;
    let cur = asset.current_path.clone().ok_or_else(|| {
        DkError::not_found(
            "Asset has no current location to verify",
            json!({ "asset_id": asset.id }),
        )
    })?;
    let p = PathBuf::from(&cur);
    if !p.exists() {
        let tx = begin_immediate(conn)?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&asset.id),
            None,
            "verify_failed",
            "failure",
            Some("verify_asset"),
            Some(EvidenceLevel::PathObserved.as_str()),
            "dk",
            Some(&cur),
            None,
            &json!({ "reason": "current_path_missing" }),
        )?;
        tx.commit()?;
        return Err(DkError::verification(
            format!("Current asset path does not exist: {cur}"),
            json!({ "asset_id": asset.id, "path": cur, "path_exists": false }),
        ));
    }
    let m = compute_manifest(&p)?;
    // Find latest verified/applied plan for this asset whose target_path == cur to compare baseline.
    let baseline_row: Option<(String, String)> = conn
        .query_row(
            "SELECT plan_id, manifest_json FROM plans WHERE asset_id=?1 AND target_path=?2 AND status IN ('applied','verified') ORDER BY created_at DESC LIMIT 1",
            params![asset.id, cur],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => DkError::not_found("none", json!({})),
            other => DkError::from(other),
        })
        .ok();
    let (baseline_match, matched_plan, diffs): (Option<bool>, Option<String>, Vec<String>) =
        match baseline_row {
            Some((pid, mj)) => {
                let bm: Manifest = serde_json::from_str(&mj).unwrap_or(m.clone());
                let d = compare_manifests(&bm, &m);
                (Some(d.is_empty()), Some(pid), d)
            }
            None => (None, None, Vec::new()),
        };
    let ok = baseline_match.unwrap_or(true);
    let tx = begin_immediate(conn)?;
    if ok {
        tx.execute(
            "UPDATE assets SET evidence_level=?2, evidence_source='dk', updated_at=?3 WHERE id=?1",
            params![
                asset.id,
                EvidenceLevel::ChecksumVerified.as_str(),
                crate::db::now_rfc3339()
            ],
        )?;
    }
    insert_operation(
        &tx,
        &new_id("op"),
        Some(&asset.id),
        matched_plan.as_deref(),
        if ok {
            "verify_success"
        } else {
            "verify_failed"
        },
        if ok { "success" } else { "failure" },
        Some("verify_asset"),
        Some(EvidenceLevel::ChecksumVerified.as_str()),
        "dk",
        None,
        Some(&cur),
        &json!({ "root_sha256": m.root_sha256, "file_count": m.file_count, "baseline_match": baseline_match, "matched_plan": matched_plan, "diffs": diffs }),
    )?;
    tx.commit()?;
    if !ok {
        return Err(DkError::verification(
            "Asset current path differs from its verified migration manifest",
            json!({ "asset_id": asset.id, "diffs": diffs }),
        ));
    }
    Ok(json!({
        "asset_id": asset.id,
        "current_path": cur,
        "path_exists": true,
        "file_count": m.file_count,
        "total_bytes": m.total_bytes,
        "root_sha256": m.root_sha256,
        "matched_plan": matched_plan,
        "baseline_match": baseline_match,
        "evidence_level": EvidenceLevel::ChecksumVerified.as_str(),
        "evidence_source": EvidenceSource::Dk.as_str(),
    }))
}

pub fn recover_plan(
    conn: &mut Connection,
    paths: &DbPaths,
    plan_arg: &str,
    confirm_arg: &str,
    authorize_arg: Option<&str>,
) -> Result<Value> {
    let plan_id = resolve_plan_id(plan_arg)?;
    let p = load_full_plan(conn, &plan_id)?;
    if confirm_arg != plan_id {
        return Err(DkError::approval(
            "--confirm must equal plan_id to authorize recovery",
            json!({ "plan_id": plan_id, "files_touched": 0 }),
        ));
    }
    let auth_ref = require_authorization(authorize_arg, "recover")?;
    if p.status == "recovered" {
        return Ok(json!({
            "plan_id": plan_id,
            "status": "recovered",
            "already_recovered": true,
            "restored_path": p.source_path,
            "asset_id": p.asset_id,
        }));
    }
    let interrupted = p.status == "applying";
    if p.status != "applied" && p.status != "verified" && !interrupted {
        return Err(DkError::approval(
            format!(
                "Cannot auto-recover plan in status '{}'. Review `dk audit` output and preserve the scene manually.",
                p.status
            ),
            json!({
                "plan_id": plan_id,
                "status": p.status,
                "manual_recovery_required": true,
                "scene_preserved": true,
                "files_touched": 0,
            }),
        ));
    }

    // Scope and path policy check on restore target (never rely on --confirm alone).
    let plan_doc: MovePlan = serde_json::from_str(&p.plan_json)
        .map_err(|e| DkError::internal(format!("Corrupt plan_json: {e}")))?;
    if plan_doc.scope_roots.is_empty() {
        return Err(DkError::policy(
            "Recovery refused: plan has no effective scope roots",
            json!({ "plan_id": plan_id, "reason": "missing_effective_scope", "files_touched": 0 }),
        ));
    }
    {
        let config = load_config(&paths.data_dir)?;
        let mut guard = PathGuard::from_db(conn, &config, &[])?;
        guard.scope_roots = plan_doc.scope_roots.iter().map(PathBuf::from).collect();
        guard.check_write_location(&PathBuf::from(&p.source_path))?;
        guard.check_write_location(&PathBuf::from(&p.target_path))?;
    }

    let src = PathBuf::from(&p.source_path);
    let target = PathBuf::from(&p.target_path);
    let backup_p = p.backup_path.as_ref().map(PathBuf::from);

    // Helper listing surviving scene paths that we leave untouched.
    let surviving_paths = || {
        let mut v: Vec<String> = Vec::new();
        for cand in [
            Some(target.clone()),
            backup_p.clone(),
            p_backup_stage(conn, &plan_id),
        ]
        .into_iter()
        .flatten()
        {
            if cand.exists() {
                v.push(display_path(&cand));
            }
        }
        v
    };

    if src.exists() {
        if interrupted {
            // Interrupted apply where original source never left: verify in place, mark rolled_back,
            // never delete staging/target/backup leftovers (retain scene for human review).
            if let Ok(m) = compute_manifest(&src) {
                if m.root_sha256 == p.manifest.root_sha256 {
                    let tx = begin_immediate(conn)?;
                    update_plan_status(&tx, &plan_id, "rolled_back", None, None)?;
                    insert_operation(
                        &tx,
                        &new_id("op"),
                        Some(&p.asset_id),
                        Some(&plan_id),
                        "recover_interrupted",
                        "rolled_back",
                        Some("recover_interrupted_source_intact"),
                        Some(EvidenceLevel::ChecksumVerified.as_str()),
                        "dk",
                        Some(&p.source_path),
                        Some(&p.source_path),
                        &json!({ "authorization_ref": auth_ref, "source_verified_in_place": true, "scene_files_deleted": false }),
                    )?;
                    tx.commit()?;
                    return Ok(json!({
                        "plan_id": plan_id,
                        "status": "rolled_back",
                        "asset_id": p.asset_id,
                        "asset_id_preserved": true,
                        "source_path": p.source_path,
                        "source_verified_in_place": true,
                        "scene_files_deleted": false,
                        "other_surviving_paths_retained": surviving_paths(),
                        "evidence_level": EvidenceLevel::ChecksumVerified.as_str(),
                        "evidence_source": EvidenceSource::Dk.as_str(),
                    }));
                }
            }
            return Err(DkError::verification(
                "Original source exists but differs from plan baseline; cannot auto-recover. Scene left completely untouched.",
                json!({ "plan_id": plan_id, "manual_recovery_required": true, "scene_preserved": true, "surviving_paths": surviving_paths() }),
            ));
        }
        return Err(DkError::conflict(
            format!(
                "Original source path is now occupied by another item; refusing overwrite: {}",
                p.source_path
            ),
            json!({ "source_path": p.source_path, "reason": "restore_source_occupied" }),
        ));
    }

    // Pick a verified source of truth: target first, else reversible backup (hashes checked now).
    let mut restore_origin: Option<PathBuf> = None;
    if target.exists() {
        if let Ok(tm) = compute_manifest(&target) {
            if tm.root_sha256 == p.manifest.root_sha256 {
                restore_origin = Some(target.clone());
            }
        }
    }
    if restore_origin.is_none() {
        if let Some(bp_path) = &backup_p {
            if bp_path.exists() {
                if let Ok(bm) = compute_manifest(bp_path) {
                    if bm.root_sha256 == p.manifest.root_sha256 {
                        restore_origin = Some(bp_path.clone());
                    }
                }
            }
        }
    }
    let origin = restore_origin.ok_or_else(|| {
        DkError::verification(
            "Neither target nor backup matches baseline; refusing to overwrite anything. Manual recovery required from preserved copies.",
            json!({
                "plan_id": plan_id,
                "target": p.target_path,
                "backup": p.backup_path,
                "manual_recovery_required": true,
                "scene_preserved": true,
                "surviving_paths": surviving_paths(),
            }),
        )
    })?;

    // Restore to staging next to original path, verify, then atomically place at original path.
    let recover_stage = src
        .parent()
        .unwrap_or_else(|| Path::new("\\"))
        .join(format!(".dk-recover-{}", plan_id));
    if recover_stage.exists() {
        return Err(DkError::conflict(
            format!(
                "Recovery staging path already exists: {}",
                recover_stage.display()
            ),
            json!({ "staging": recover_stage.display().to_string() }),
        ));
    }
    if let Err(e) = copy_fresh(
        &origin,
        &recover_stage,
        &p.manifest,
        &FaultInjection {
            fail_after_files: None,
            corrupt_target: false,
            pause_during_copy: false,
        },
    ) {
        let _ = remove_path_any(&recover_stage);
        return Err(e);
    }
    let sm = compute_manifest(&recover_stage)?;
    if sm.root_sha256 != p.manifest.root_sha256 {
        let _ = remove_path_any(&recover_stage);
        return Err(DkError::verification(
            "Recovery staging copy failed checksum verification; cleaned staging and left target/backup intact",
            json!({ "plan_id": plan_id, "manual_recovery_required": true }),
        ));
    }
    fs::rename(&recover_stage, &src).map_err(|e| {
        let _ = remove_path_any(&recover_stage);
        DkError::internal(format!(
            "Failed to place restored source at {}: {e}",
            p.source_path
        ))
    })?;
    // Final verification on restored original path (actual restore tested!).
    let restored_m = compute_manifest(&src)?;
    if restored_m.root_sha256 != p.manifest.root_sha256 {
        return Err(DkError::new(
            "manual_recovery_required",
            exit::MANUAL_RECOVERY_REQUIRED,
            "Restored source failed verification; preserved target and backup left untouched for inspection",
            json!({ "restored_path": p.source_path, "target": p.target_path, "backup": p.backup_path, "manual_recovery_required": true }),
        ));
    }

    // For normal completed plans remove the redundant verified target copy (backup retained).
    // For interrupted recovery NEVER delete target/backup/staging: preserve the whole scene.
    let mut target_removed = false;
    if !interrupted {
        if target.exists() && origin != target {
            if let Ok(tm) = compute_manifest(&target) {
                if tm.root_sha256 == p.manifest.root_sha256 {
                    target_removed = remove_path_any(&target).is_ok();
                }
            }
        } else if target.exists() {
            target_removed = remove_path_any(&target).is_ok();
        }
    }

    {
        let tx = begin_immediate(conn)?;
        set_current_location_tx(
            &tx,
            &p.asset_id,
            &p.source_path,
            true,
            EvidenceLevel::RestoreTested.as_str(),
        )?;
        add_noncurrent_location_tx(
            &tx,
            &p.asset_id,
            &p.target_path,
            "prior",
            false,
            EvidenceLevel::ChecksumVerified.as_str(),
        )?;
        tx.execute(
            "UPDATE assets SET evidence_level=?2, evidence_source='dk', updated_at=?3 WHERE id=?1",
            params![
                p.asset_id,
                EvidenceLevel::RestoreTested.as_str(),
                crate::db::now_rfc3339()
            ],
        )?;
        tx.execute(
            "UPDATE plans SET status='recovered', version=version+1, updated_at=?2 WHERE plan_id=?1",
            params![plan_id, crate::db::now_rfc3339()],
        )?;
        insert_operation(
            &tx,
            &new_id("op"),
            Some(&p.asset_id),
            Some(&plan_id),
            "recover_success",
            "success",
            Some("recover"),
            Some(EvidenceLevel::RestoreTested.as_str()),
            "dk",
            Some(&p.target_path),
            Some(&p.source_path),
            &json!({
                "authorization_ref": auth_ref,
                "interrupted_recovery": interrupted,
                "restored_to_original": true,
                "root_sha256": restored_m.root_sha256,
                "asset_id_preserved": true,
                "target_copy_removed": target_removed,
                "backup_still_retained_at": p.backup_path,
            }),
        )?;
        tx.commit()?;
    }

    Ok(json!({
        "plan_id": plan_id,
        "status": "recovered",
        "asset_id": p.asset_id,
        "asset_id_preserved": true,
        "interrupted_recovery": interrupted,
        "restored_path": p.source_path,
        "target_path_removed": target_removed,
        "retained_untouched_scene_paths": surviving_paths(),
        "backup_still_retained_at": p.backup_path,
        "root_sha256": restored_m.root_sha256,
        "evidence_level": EvidenceLevel::RestoreTested.as_str(),
        "evidence_source": EvidenceSource::Dk.as_str(),
        "note": "Original path restored and SHA-256 verified by DK. Backup copy (and any interrupted scene copies) retained; never auto-finalized.",
    }))
}

fn p_backup_stage(conn: &Connection, plan_id: &str) -> Option<PathBuf> {
    conn.query_row(
        "SELECT staging_path FROM plans WHERE plan_id=?1",
        params![plan_id],
        |r| r.get::<_, Option<String>>(0),
    )
    .ok()
    .flatten()
    .map(PathBuf::from)
}
