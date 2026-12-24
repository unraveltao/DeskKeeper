//! Real subprocess abnormal-exit / hard-kill tests for DeskKeeper apply.
//!
//! Safety invariants enforced by this harness:
//! - Only synthetic fixtures inside fresh temp directories and isolated SQLite DBs.
//! - Only pauses processes spawned by THIS test function via test-only env hooks.
//! - Termination ONLY via child.kill() on the exact Child handle (never by process name).
//! - Never simulates physical power loss; tests process termination semantics.

use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn dk_bin() -> &'static str {
    env!("CARGO_BIN_EXE_dk")
}

fn run_dk(db: &Path, args: &[&str]) -> (i32, Value) {
    let mut argv = vec![
        "--db".to_string(),
        db.to_string_lossy().to_string(),
        "--json".into(),
    ];
    argv.extend(args.iter().map(|s| s.to_string()));
    let out = Command::new(dk_bin())
        .args(&argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn dk CLI");
    let raw = String::from_utf8_lossy(&out.stdout).to_string();
    let v: Value = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("non-JSON stdout ({e}) for {args:?}: {raw}"));
    (out.status.code().unwrap_or(-1), v)
}

fn make_fixture(base: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::create_dir_all(base.join("sub/nested")).unwrap();
    fs::create_dir_all(base.join("empty-dir")).unwrap();
    for i in 0..6 {
        fs::write(
            base.join(format!("payload{i}.bin")),
            format!("DK-KILL-TEST-CONTENT-{i}-{}-bytes", "x".repeat(i * 17)).into_bytes(),
        )
        .unwrap();
    }
    fs::write(
        base.join("sub/nested/note.txt"),
        b"nested-content-integrity",
    )
    .unwrap();
    snapshot_files(base)
}

/// Snapshot regular files (relative path -> exact bytes). Does not follow directories as links.
fn snapshot_files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    fn walk(root: &Path, cur: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(cur).unwrap() {
            let p = e.unwrap().path();
            let md = fs::symlink_metadata(&p).unwrap();
            if (std::os::windows::fs::MetadataExt::file_attributes(&md) & 0x400) != 0 {
                continue;
            }
            if md.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    walk(root, root, &mut out);
    out
}

struct KillScenarioResult {
    _tmp: tempfile::TempDir,
    stage: String,
    child_pid: u32,
    child_exit_code: Option<i32>,
    plan_id: String,
    asset_id: String,
    source_path: PathBuf,
    target_path: PathBuf,
    scope_dir: PathBuf,
    db: PathBuf,
    baseline_files: BTreeMap<String, Vec<u8>>,
}

fn run_kill_at_stage(stage: &str) -> KillScenarioResult {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    run_kill_at_stage_inner(tmp, &root, stage)
}

fn run_kill_at_stage_inner(tmp: tempfile::TempDir, root: &Path, stage: &str) -> KillScenarioResult {
    let scope = root.join("scope");
    fs::create_dir_all(&scope).unwrap();
    let db = root.join("data/deskkeeper.sqlite3");
    let s_scope = scope.to_string_lossy().to_string();
    let (c0, v0) = run_dk(&db, &["init", "--scope", &s_scope]);
    assert_eq!(c0, 0, "init failed: {v0}");

    let src = scope.join("AppData");
    let baseline_files = make_fixture(&src);
    let s_src = src.to_string_lossy().to_string();
    let (c1, v1) = run_dk(&db, &["add", "--name", "KillApp", "--path", &s_src]);
    assert_eq!(c1, 0);
    let asset_id = v1["data"]["asset"]["id"].as_str().unwrap().to_string();

    let dst = scope.join("TargetDst");
    let s_dst = dst.to_string_lossy().to_string();
    let (c2, v2) = run_dk(&db, &["move", &asset_id, "--to", &s_dst]);
    assert_eq!(c2, 0, "move failed: {v2}");
    let plan_id = v2["data"]["plan_id"].as_str().unwrap().to_string();

    // Spawn a REAL independent dk child process, paused deterministically at `stage`.
    let pause_dir = root.join("pause");
    fs::create_dir_all(&pause_dir).unwrap();
    let child = Command::new(dk_bin())
        .args([
            "--db",
            &db.to_string_lossy(),
            "--json",
            "apply",
            "--plan",
            &plan_id,
            "--confirm",
            &plan_id,
            "--authorize",
            "user-authorized-kill-test",
        ])
        .env("DK_TEST_PAUSE_AT", stage)
        .env("DK_TEST_PAUSE_DIR", &pause_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn apply child");
    let mut child = child;
    let child_pid = child.id();

    // Wait deterministically for the exact ready marker of this child PID.
    let ready_file = pause_dir.join(format!("{stage}.ready.json"));
    let deadline = Instant::now() + Duration::from_secs(30);
    let ready_json: Value = loop {
        if ready_file.exists() {
            if let Ok(bytes) = fs::read(&ready_file) {
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    if v.get("pid").is_some() {
                        break v;
                    }
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {stage} ready marker"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        ready_json["pid"].as_u64(),
        Some(child_pid as u64),
        "pause marker must belong to our exact spawned child PID"
    );
    assert_eq!(ready_json["stage"], stage);
    // Confirm child is still alive and paused (not naturally exited).
    assert!(
        child.try_wait().unwrap().is_none(),
        "child already exited before we killed it; stage {stage} never paused"
    );

    // Terminate ONLY this exact child process handle.
    child.kill().expect("kill our test child PID");
    let killed_out = child.wait_with_output().expect("wait for killed child");
    assert!(
        !killed_out.status.success(),
        "child must not report success after hard kill"
    );

    KillScenarioResult {
        _tmp: tmp,
        stage: stage.to_string(),
        child_pid,
        child_exit_code: killed_out.status.code(),
        plan_id,
        asset_id,
        source_path: src,
        target_path: dst,
        scope_dir: scope,
        db,
        baseline_files,
    }
}

fn sibling_stage_path_helper(target: &Path, plan_id: &str) -> PathBuf {
    let parent = target.parent().unwrap();
    let fname = target.file_name().unwrap().to_string_lossy();
    parent.join(format!(".dk-stage-{plan_id}-{fname}"))
}

fn audit_and_verify_scene(res: &KillScenarioResult) -> (Value, PathBuf) {
    assert_ne!(
        res.child_pid,
        std::process::id(),
        "terminated child PID must differ from harness PID"
    );
    assert!(
        res.child_exit_code.unwrap_or(0) != 0,
        "hard-killed child must terminate with non-zero code"
    );
    // 1. Reopen SQLite from brand-new dk processes after hard kill.
    let (lc, lv) = run_dk(&res.db, &["list", "--include-archived"]);
    assert_eq!(lc, 0, "list on reopened DB failed: {lv}");

    // Snapshot ALL data scope files BEFORE audit; audit must never modify or delete them.
    let files_before_audit = snapshot_files(&res.scope_dir);

    // 2. Run audit twice; verify truthful facts and complete zero-write on filesystem.
    for pass in 0..2 {
        let (ac, av) = run_dk(&res.db, &["audit"]);
        assert_eq!(ac, 0, "audit failed after kill: {av}");
        let findings = av["data"]["findings"].as_array().unwrap();
        let f = findings
            .iter()
            .find(|x| x["plan_id"].as_str() == Some(res.plan_id.as_str()))
            .unwrap_or_else(|| {
                panic!(
                    "missing interrupted plan in audit for stage {}: {av}",
                    res.stage
                )
            });
        assert_eq!(f["manual_recovery_required"], true, "finding: {f}");
        assert_eq!(f["auto_cleanup_performed"], false, "finding: {f}");
        assert_eq!(f["severity"], "high");

        let facts = &f["facts"];
        // Independent filesystem reality check by harness.
        assert_eq!(
            facts["source_exists"].as_bool(),
            Some(res.source_path.exists()),
            "source_exists mismatch: {facts}"
        );
        assert_eq!(
            facts["target_exists"].as_bool(),
            Some(res.target_path.exists()),
            "target_exists mismatch: {facts}"
        );
        let stage_actual = sibling_stage_path_helper(&res.target_path, &res.plan_id);
        assert_eq!(
            facts["staging_exists"].as_bool(),
            Some(stage_actual.exists()),
            "staging_exists mismatch: {facts} (stage {})",
            res.stage
        );
        assert_eq!(
            facts["staging_path"].as_str(),
            Some(stage_actual.to_string_lossy().replace('/', "\\").as_str()),
            "audit must report actual staging_path: {facts}"
        );

        // backup_path must be non-null (persisted before file operations).
        assert!(
            facts["backup_path"].as_str().is_some(),
            "backup_path must be known to audit: {facts}"
        );
        let bk = PathBuf::from(facts["backup_path"].as_str().unwrap());
        assert_eq!(
            facts["backup_exists"].as_bool(),
            Some(bk.exists()),
            "backup_exists mismatch: {facts}"
        );

        // At least one surviving complete copy must match baseline hash AND asset ID unchanged.
        let complete = f["complete_copy_paths"].as_array().unwrap();
        assert!(
            !complete.is_empty(),
            "audit must find at least one complete baseline copy: {f}"
        );
        let mut verified_by_harness = false;
        for cp in complete {
            let p = PathBuf::from(cp.as_str().unwrap());
            if p.exists() && snapshot_files(&p) == res.baseline_files {
                verified_by_harness = true;
            }
        }
        assert!(
            verified_by_harness,
            "harness independent hash check failed for complete_copy_paths: {complete:?}"
        );

        let files_after_audit = snapshot_files(&res.scope_dir);
        assert_eq!(
            files_before_audit, files_after_audit,
            "audit pass {pass} must not create/delete/modify any data files"
        );
        let _ = lc;
    }

    // Asset ID unchanged and still in DB.
    let (ic, iv) = run_dk(&res.db, &["info", &res.asset_id]);
    assert_eq!(ic, 0);
    assert_eq!(iv["data"]["asset"]["id"], res.asset_id);

    let backup_path = {
        let (_, pv) = run_dk(&res.db, &["info", "--plan", &res.plan_id]);
        assert_eq!(pv["data"]["plan"]["status"], "applying");
        PathBuf::from(pv["data"]["plan"]["backup_path"].as_str().unwrap())
    };
    (Value::Null, backup_path)
}

#[test]
fn subprocess_hard_kill_at_copying_stage() {
    let res = run_kill_at_stage("copying");
    let _ = audit_and_verify_scene(&res);

    // At 'copying', original source must still exist intact at original path; staging partial.
    assert!(
        res.source_path.exists(),
        "original source must remain intact during copy kill"
    );
    assert_eq!(snapshot_files(&res.source_path), res.baseline_files);
    assert!(
        !res.target_path.exists(),
        "target not yet placed during copying stage"
    );

    // Explicit human-authorized manual recovery: confirms source in place, marks rolled_back, deletes nothing.
    let scene_before = snapshot_files(&res.scope_dir);
    let (rc, rv) = run_dk(
        &res.db,
        &[
            "recover",
            "--plan",
            &res.plan_id,
            "--confirm",
            &res.plan_id,
            "--authorize",
            "user-recovery-after-kill",
        ],
    );
    assert_eq!(rc, 0, "interrupted recover failed: {rv}");
    assert_eq!(rv["data"]["source_verified_in_place"], true);
    assert_eq!(rv["data"]["scene_files_deleted"], false);
    assert_eq!(
        snapshot_files(&res.scope_dir),
        scene_before,
        "interrupted recover must NOT delete partial staging or any scene files"
    );
    assert_eq!(snapshot_files(&res.source_path), res.baseline_files);

    // Asset ID unchanged, current path still original source.
    let (_, info) = run_dk(&res.db, &["info", &res.asset_id]);
    assert_eq!(info["data"]["asset"]["id"], res.asset_id);
    assert_eq!(
        info["data"]["asset"]["current_path"],
        res.source_path.to_string_lossy().replace('/', "\\")
    );
}

#[test]
fn subprocess_hard_kill_at_target_placed_stage() {
    let res = run_kill_at_stage("target_placed");
    let (_, _backup) = audit_and_verify_scene(&res);

    // Source still at original path AND complete target both exist and match baseline.
    assert!(res.source_path.exists());
    assert!(res.target_path.exists());
    assert_eq!(snapshot_files(&res.source_path), res.baseline_files);
    assert_eq!(snapshot_files(&res.target_path), res.baseline_files);

    // verify --plan must NOT mark interrupted plan verified even though target matches.
    let (vc, _) = run_dk(&res.db, &["verify", "--plan", &res.plan_id]);
    assert_ne!(vc, 0, "verify must not close an interrupted applying plan");

    let scene_before = snapshot_files(&res.scope_dir);
    let (rc, rv) = run_dk(
        &res.db,
        &[
            "recover",
            "--plan",
            &res.plan_id,
            "--confirm",
            &res.plan_id,
            "--authorize",
            "user-recovery-after-kill",
        ],
    );
    assert_eq!(rc, 0, "{rv}");
    assert_eq!(rv["data"]["status"], "rolled_back");
    assert_eq!(
        snapshot_files(&res.scope_dir),
        scene_before,
        "target/staging scene must remain untouched by manual recovery"
    );
}

#[test]
fn subprocess_hard_kill_at_source_backed_up_stage() {
    let res = run_kill_at_stage("source_backed_up");
    let (_, backup_path) = audit_and_verify_scene(&res);

    // Original moved to backup; target complete; DB still has plan 'applying' and old asset current_path.
    assert!(
        !res.source_path.exists(),
        "source moved to backup before this kill point"
    );
    assert!(res.target_path.exists());
    assert!(backup_path.exists(), "backup must exist and be reported");
    assert_eq!(snapshot_files(&res.target_path), res.baseline_files);
    assert_eq!(snapshot_files(&backup_path), res.baseline_files);

    let scene_before = snapshot_files(&res.scope_dir);
    let (rc, rv) = run_dk(
        &res.db,
        &[
            "recover",
            "--plan",
            &res.plan_id,
            "--confirm",
            &res.plan_id,
            "--authorize",
            "user-recovery-after-kill",
        ],
    );
    assert_eq!(rc, 0, "manual recovery from backup/target failed: {rv}");
    assert_eq!(rv["data"]["status"], "recovered");
    assert_eq!(rv["data"]["evidence_level"], "restore_tested");
    assert_eq!(rv["data"]["interrupted_recovery"], true);
    assert_eq!(rv["data"]["target_path_removed"], false);

    // Original path restored and hash verified; asset ID identical; other scene copies retained untouched.
    assert!(res.source_path.exists());
    assert_eq!(snapshot_files(&res.source_path), res.baseline_files);
    assert_eq!(
        snapshot_files(&res.target_path),
        res.baseline_files,
        "interrupted recover must NOT delete target copy"
    );
    assert_eq!(
        snapshot_files(&backup_path),
        res.baseline_files,
        "interrupted recover must NOT delete backup copy"
    );
    assert!(scene_before.len() <= snapshot_files(&res.scope_dir).len());

    let (_, info) = run_dk(&res.db, &["info", &res.asset_id]);
    assert_eq!(info["data"]["asset"]["id"], res.asset_id);
    assert_eq!(
        info["data"]["asset"]["current_path"],
        res.source_path.to_string_lossy().replace('/', "\\")
    );

    // Audit after successful recovery must no longer report this plan as interrupted.
    let (ac, av) = run_dk(&res.db, &["audit"]);
    assert_eq!(ac, 0);
    let still_flagged = av["data"]["findings"].as_array().unwrap().iter().any(|f| {
        f["plan_id"].as_str() == Some(res.plan_id.as_str()) && f["manual_recovery_required"] == true
    });
    assert!(
        !still_flagged,
        "recovered plan must not stay flagged interrupted: {av}"
    );
}

#[test]
fn subprocess_hard_kill_at_before_db_commit_stage() {
    let res = run_kill_at_stage("before_db_commit");
    let (_, backup_path) = audit_and_verify_scene(&res);

    // Filesystem: target placed and source in backup. DB commit rolled back: plan 'applying'.
    assert!(!res.source_path.exists());
    assert!(res.target_path.exists());
    assert!(backup_path.exists());
    assert_eq!(snapshot_files(&res.target_path), res.baseline_files);
    assert_eq!(snapshot_files(&backup_path), res.baseline_files);

    // Direct SQLite integrity check on reopened database file (proving WAL survived hard kill).
    {
        let conn = rusqlite::Connection::open(&res.db).unwrap();
        let ic: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            ic, "ok",
            "SQLite integrity_check must pass after child kill"
        );
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert!(v >= 1);
    }

    let (rc, rv) = run_dk(
        &res.db,
        &[
            "recover",
            "--plan",
            &res.plan_id,
            "--confirm",
            &res.plan_id,
            "--authorize",
            "user-recovery-after-kill",
        ],
    );
    assert_eq!(rc, 0, "recover after before_db_commit kill failed: {rv}");
    assert_eq!(snapshot_files(&res.source_path), res.baseline_files);
    assert_eq!(snapshot_files(&res.target_path), res.baseline_files);
    assert_eq!(snapshot_files(&backup_path), res.baseline_files);
}

#[test]
fn subprocess_hard_kill_unrecoverable_scene_marked_manual_and_untouched() {
    let res = run_kill_at_stage("target_placed");
    let _ = audit_and_verify_scene(&res);

    // Harness modifies BOTH source and target in its own synthetic scene so neither matches baseline.
    fs::write(
        res.source_path.join("payload0.bin"),
        b"human-edited-source-content",
    )
    .unwrap();
    fs::write(
        res.target_path.join("payload1.bin"),
        b"external-changed-target-content",
    )
    .unwrap();

    let before = snapshot_files(&res.scope_dir);
    let (rc, rv) = run_dk(
        &res.db,
        &[
            "recover",
            "--plan",
            &res.plan_id,
            "--confirm",
            &res.plan_id,
            "--authorize",
            "user-recovery-after-kill",
        ],
    );
    assert_eq!(
        rc, 7,
        "cannot safely auto-recover must return verification error 7: {rv}"
    );
    assert_eq!(rv["error"]["details"]["manual_recovery_required"], true);
    assert_eq!(rv["error"]["details"]["scene_preserved"], true);
    assert_eq!(
        snapshot_files(&res.scope_dir),
        before,
        "unrecoverable scene must be left byte-for-byte untouched"
    );
}
