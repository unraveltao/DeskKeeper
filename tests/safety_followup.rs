//! Follow-up migration safety tests (100% synthetic fixtures, isolated SQLite DBs).
//! Never reads or writes E:\00_Management.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn dk_bin() -> &'static str {
    env!("CARGO_BIN_EXE_dk")
}

struct Out {
    code: i32,
    json: Value,
    raw: String,
}

fn run(db: &Path, args: &[&str]) -> Out {
    let mut cmd_args: Vec<String> = vec![
        "--db".into(),
        db.to_string_lossy().to_string(),
        "--json".into(),
    ];
    cmd_args.extend(args.iter().map(|s| s.to_string()));
    let o = Command::new(dk_bin())
        .args(&cmd_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn dk.exe");
    let raw = String::from_utf8_lossy(&o.stdout).to_string();
    let v: Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
        panic!(
            "non-JSON stdout ({e}) for {args:?}:\n{raw}\n{}",
            String::from_utf8_lossy(&o.stderr)
        )
    });
    Out {
        code: o.status.code().unwrap_or(-1),
        json: v,
        raw,
    }
}

fn run_env(db: &Path, envs: &[(&str, &str)], args: &[&str]) -> Out {
    let mut cmd_args: Vec<String> = vec![
        "--db".into(),
        db.to_string_lossy().to_string(),
        "--json".into(),
    ];
    cmd_args.extend(args.iter().map(|s| s.to_string()));
    let mut c = Command::new(dk_bin());
    c.args(&cmd_args);
    for (k, v) in envs {
        c.env(k, v);
    }
    let o = c.output().expect("spawn dk.exe");
    let raw = String::from_utf8_lossy(&o.stdout).to_string();
    let v: Value =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("non-JSON stdout ({e}):\n{raw}"));
    Out {
        code: o.status.code().unwrap_or(-1),
        json: v,
        raw,
    }
}

fn ok_data(out: &Out) -> &Value {
    assert_eq!(
        out.code, 0,
        "expected exit 0, got {}: {}",
        out.code, out.raw
    );
    &out.json["data"]
}

fn make_tree(base: &Path, count: usize) {
    fs::create_dir_all(base.join("sub")).unwrap();
    fs::create_dir_all(base.join("empty-sub")).unwrap();
    for i in 0..count {
        fs::write(
            base.join(format!("file{i}.bin")),
            format!("synthetic-payload-{i}-固定内容").as_bytes(),
        )
        .unwrap();
    }
    fs::write(base.join("sub/deep.txt"), b"deep-payload").unwrap();
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    fn walk(root: &Path, cur: &Path, map: &mut BTreeMap<String, String>) {
        for e in fs::read_dir(cur).unwrap() {
            let p = e.unwrap().path();
            let md = fs::symlink_metadata(&p).unwrap();
            let rel = p
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if md.is_dir() && (std::os::windows::fs::MetadataExt::file_attributes(&md) & 0x400) == 0
            {
                map.insert(format!("DIR:{rel}"), String::new());
                walk(root, &p, map);
            } else if md.is_dir() {
                map.insert(format!("REPARSE:{rel}"), String::new());
            } else {
                let bytes = fs::read(&p).unwrap();
                map.insert(rel, hex_sha256(&bytes));
            }
        }
    }
    walk(root, root, &mut map);
    map
}

fn hex_sha256(b: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn root_manifest_digest(root: &Path) -> String {
    // Use dk verify-like independent hash comparison via python-free manifest equality:
    // compare against expected manifest entries via snapshot_tree key hashes.
    hex_sha256(format!("{:?}", snapshot_tree(root)).as_bytes())
}

fn create_junction(link: &Path, target: &Path) {
    let out = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(out.status.success(), "mklink /J failed");
}

fn remove_junction(link: &Path) {
    let _ = Command::new("cmd").args(["/c", "rmdir"]).arg(link).status();
}

// 1. Missing effective scope must refuse write operations by default; --confirm cannot override.
#[test]
fn missing_effective_scope_refuses_apply_and_move() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let db = root.join("data/db.sqlite3");

    // Initialize WITHOUT --scope (allowed_roots = []).
    let r = run(&db, &["init"]);
    ok_data(&r);

    let src = root.join("src/Item");
    make_tree(&src, 4);
    let dst = root.join("dst/Item");
    let s_src = src.to_string_lossy().to_string();
    let s_dst = dst.to_string_lossy().to_string();
    let add = run(&db, &["add", "--name", "Item", "--path", &s_src]);
    let aid = ok_data(&add)["asset"]["id"].as_str().unwrap().to_string();

    // `move` without any effective scope should not produce an executable write plan.
    let mv = run(&db, &["move", &aid, "--to", &s_dst]);
    assert_eq!(
        mv.code, 5,
        "move without effective scope must exit 5: {}",
        mv.raw
    );
    assert!(!dst.exists());
    assert!(src.exists());

    // Simulate a legacy v0.1 'planned' plan row in DB with scope_roots_json = '[]'
    // (created before scope enforcement) and confirm `apply` itself refuses it too.
    let tmp2 = tempfile::tempdir().unwrap();
    let scope_dir = tmp2.path().join("scoped");
    fs::create_dir_all(&scope_dir).unwrap();
    let src2 = scope_dir.join("Other");
    make_tree(&src2, 3);
    let s_src2 = src2.to_string_lossy().to_string();
    let dst2 = scope_dir.join("DstOther");
    let s_dst2 = dst2.to_string_lossy().to_string();
    let scope_s = scope_dir.to_string_lossy().to_string();
    let add2 = run(&db, &["add", "--name", "Other", "--path", &s_src2]);
    let aid2 = ok_data(&add2)["asset"]["id"].as_str().unwrap().to_string();
    let mv2 = run(&db, &["move", &aid2, "--to", &s_dst2, "--scope", &scope_s]);
    assert_eq!(mv2.code, 0, "scoped move should plan ok: {}", mv2.raw);

    let old_pid = mv2.json["data"]["plan_id"].as_str().unwrap().to_string();
    let pj_old: String = {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.query_row(
            "SELECT plan_json FROM plans WHERE plan_id=?1",
            rusqlite::params![old_pid],
            |r| r.get(0),
        )
        .unwrap()
    };
    let mut pj_val: Value = serde_json::from_str(&pj_old).unwrap();
    pj_val["scope_roots"] = json!([]);
    let pj_new = serde_json::to_string(&pj_val).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO plans (plan_id, asset_id, source_path, source_path_key, target_path, target_path_key, manifest_json, scope_roots_json, preflight_json, status, plan_json, created_at, updated_at)
         SELECT 'mig-legacy-unscoped', asset_id, source_path, source_path_key, target_path, target_path_key, manifest_json, '[]', '{\"ok\":true}', 'planned', ?1, created_at, updated_at
         FROM plans WHERE plan_id = ?2",
        rusqlite::params![pj_new, old_pid],
    )
    .unwrap();
    drop(conn);
    let _ = (&dst2, &s_dst2);
    let ap = run(
        &db,
        &[
            "apply",
            "--plan",
            "mig-legacy-unscoped",
            "--confirm",
            "mig-legacy-unscoped",
            "--authorize",
            "user-approved-test",
        ],
    );
    assert_ne!(
        ap.code, 0,
        "legacy plan with empty scope must NOT apply: {}",
        ap.raw
    );
    assert_eq!(
        ap.code, 5,
        "expected policy exit 5 for missing scope: {}",
        ap.raw
    );
    assert!(
        !dst2.exists(),
        "target must not be created by unscoped plan"
    );
    assert!(src2.exists(), "source must remain untouched");
}

// 2. --confirm alone cannot substitute for user authorization reference.
#[test]
fn confirm_alone_does_not_authorize_apply_recover_or_finalize() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let scope = root.join("scope");
    let src = scope.join("Src/App");
    make_tree(&src, 4);
    let db = root.join("db.sqlite3");
    let s_scope = scope.to_string_lossy().to_string();
    ok_data(&run(&db, &["init", "--scope", &s_scope]));
    let s_src = src.to_string_lossy().to_string();
    let aid = ok_data(&run(&db, &["add", "--name", "App", "--path", &s_src]))["asset"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dst = scope.join("Dst/App");
    let s_dst = dst.to_string_lossy().to_string();
    let mv = run(&db, &["move", &aid, "--to", &s_dst]);
    assert_eq!(mv.code, 0, "{}", mv.raw);
    let pid = mv.json["data"]["plan_id"].as_str().unwrap().to_string();

    // Missing --authorize
    let a1 = run(&db, &["apply", "--plan", &pid, "--confirm", &pid]);
    assert_eq!(
        a1.code, 6,
        "missing --authorize must exit 6 even with correct --confirm: {}",
        a1.raw
    );
    assert!(!dst.exists(), "target must not be created");

    // Blank --authorize
    let a2 = run(
        &db,
        &[
            "apply",
            "--plan",
            &pid,
            "--confirm",
            &pid,
            "--authorize",
            "   ",
        ],
    );
    assert_eq!(a2.code, 6, "blank --authorize must exit 6: {}", a2.raw);
    assert!(!dst.exists());

    // Valid apply with explicit authorization reference
    let a3 = run(
        &db,
        &[
            "apply",
            "--plan",
            &pid,
            "--confirm",
            &pid,
            "--authorize",
            "user-turn-test-001",
        ],
    );
    ok_data(&a3);
    assert!(dst.exists());
    let backup_path = PathBuf::from(a3.json["data"]["backup_path"].as_str().unwrap());
    assert!(backup_path.exists());

    // verify without --finalize must NEVER remove backup
    ok_data(&run(&db, &["verify", "--plan", &pid]));
    assert!(
        backup_path.exists(),
        "verify must not auto-finalize/remove backup"
    );

    // finalize without --authorize must fail (6) and keep backup
    let f1 = run(
        &db,
        &["verify", "--plan", &pid, "--finalize", "--confirm", &pid],
    );
    assert_eq!(
        f1.code, 6,
        "finalize without --authorize must exit 6: {}",
        f1.raw
    );
    assert!(backup_path.exists());

    // recover without --authorize must fail (6) and change nothing
    let r1 = run(&db, &["recover", "--plan", &pid, "--confirm", &pid]);
    assert_eq!(
        r1.code, 6,
        "recover without --authorize must exit 6: {}",
        r1.raw
    );
    assert!(dst.exists());
    assert!(!src.exists());

    // recover WITH --authorize works
    ok_data(&run(
        &db,
        &[
            "recover",
            "--plan",
            &pid,
            "--confirm",
            &pid,
            "--authorize",
            "user-turn-test-002",
        ],
    ));
    assert!(src.exists());
}

// 3. Custom --backup-root must obey scope, protected rules and reparse point checks.
#[test]
fn custom_backup_root_cannot_escape_scope_or_use_junction() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let scope = root.join("scope");
    fs::create_dir_all(&scope).unwrap();
    let src = scope.join("App");
    make_tree(&src, 3);
    let db = root.join("db.sqlite3");
    let s_scope = scope.to_string_lossy().to_string();
    ok_data(&run(&db, &["init", "--scope", &s_scope]));
    let s_src = src.to_string_lossy().to_string();
    let aid = ok_data(&run(&db, &["add", "--name", "App", "--path", &s_src]))["asset"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // backup-root outside scope
    let outside_bk = root.join("outside-backup");
    let dst1 = scope.join("Dst1");
    let mv1 = run(
        &db,
        &[
            "move",
            &aid,
            "--to",
            &dst1.to_string_lossy(),
            "--scope",
            &s_scope,
            "--backup-root",
            &outside_bk.to_string_lossy(),
        ],
    );
    assert_eq!(
        mv1.code, 5,
        "backup_root outside scope must be rejected: {}",
        mv1.raw
    );
    assert!(
        !outside_bk.exists(),
        "must not create directories outside scope"
    );
    assert!(src.exists());

    // backup-root via junction pointing outside scope
    let real_outside = root.join("junction-real-target");
    fs::create_dir_all(&real_outside).unwrap();
    let junc = scope.join("junc-backup-dir");
    create_junction(&junc, &real_outside);
    let dst2 = scope.join("Dst2");
    let mv2 = run(
        &db,
        &[
            "move",
            &aid,
            "--to",
            &dst2.to_string_lossy(),
            "--scope",
            &s_scope,
            "--backup-root",
            &junc.to_string_lossy(),
        ],
    );
    let r = if mv2.code == 0 {
        let pid = mv2.json["data"]["plan_id"].as_str().unwrap();
        run(
            &db,
            &[
                "apply",
                "--plan",
                pid,
                "--confirm",
                pid,
                "--authorize",
                "user-test-bk-junc",
            ],
        )
    } else {
        mv2
    };
    assert_eq!(
        r.code, 5,
        "junction backup-root must be rejected: {}",
        r.raw
    );
    assert_eq!(
        fs::read_dir(&real_outside).unwrap().count(),
        0,
        "junction target must stay empty"
    );
    assert!(src.exists());
    remove_junction(&junc);
}

// 4. verify --plan must NOT promote interrupted ('applying') or failed plans to verified.
#[test]
fn verify_refuses_to_promote_interrupted_applying_plan() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let scope = root.join("scope");
    let src = scope.join("App");
    make_tree(&src, 3);
    let db = root.join("db.sqlite3");
    let s_scope = scope.to_string_lossy().to_string();
    ok_data(&run(&db, &["init", "--scope", &s_scope]));
    let s_src = src.to_string_lossy().to_string();
    let aid = ok_data(&run(&db, &["add", "--name", "App", "--path", &s_src]))["asset"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dst = scope.join("Target");
    let s_dst = dst.to_string_lossy().to_string();
    let mv = run(&db, &["move", &aid, "--to", &s_dst]);
    ok_data(&mv);
    let pid = mv.json["data"]["plan_id"].as_str().unwrap().to_string();

    // Simulate crash after target placement: target exists (copy of source), plan still 'applying'.
    copy_tree_helper(&src, &dst);
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "UPDATE plans SET status='applying' WHERE plan_id=?1",
        rusqlite::params![pid],
    )
    .unwrap();
    drop(conn);

    let v = run(&db, &["verify", "--plan", &pid]);
    assert_ne!(
        v.code, 0,
        "verify must not promote interrupted applying plan: {}",
        v.raw
    );
    let conn = rusqlite::Connection::open(&db).unwrap();
    let st: String = conn
        .query_row(
            "SELECT status FROM plans WHERE plan_id=?1",
            rusqlite::params![pid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        st, "applying",
        "interrupted plan status must not be rewritten to verified"
    );

    // finalize must also refuse non-applied/non-verified plan
    let f = run(
        &db,
        &[
            "verify",
            "--plan",
            &pid,
            "--finalize",
            "--confirm",
            &pid,
            "--authorize",
            "user-x",
        ],
    );
    assert_ne!(f.code, 0);
    assert_ne!(st, "verified");
}

// 5. audit must report truthful staging/backup state and manual_recovery_required, without deleting/overwriting files.
#[test]
fn audit_reports_interrupted_facts_truthfully_without_touching_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let scope = root.join("scope");
    let src = scope.join("App");
    make_tree(&src, 5);
    let db = root.join("db.sqlite3");
    let s_scope = scope.to_string_lossy().to_string();
    ok_data(&run(&db, &["init", "--scope", &s_scope]));
    let s_src = src.to_string_lossy().to_string();
    let aid = ok_data(&run(&db, &["add", "--name", "App", "--path", &s_src]))["asset"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dst = scope.join("Target");
    let s_dst = dst.to_string_lossy().to_string();
    let mv = run(&db, &["move", &aid, "--to", &s_dst]);
    ok_data(&mv);
    let pid = mv.json["data"]["plan_id"].as_str().unwrap().to_string();

    // Simulate interrupted partial staging on disk while DB staging_path is still NULL (legacy/bug behavior).
    let stage_dir = scope.join(format!(".dk-stage-{pid}-Target"));
    fs::create_dir_all(&stage_dir).unwrap();
    fs::write(stage_dir.join("file0.bin"), b"partial-only-copy").unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "UPDATE plans SET status='applying', staging_path=NULL WHERE plan_id=?1",
        rusqlite::params![pid],
    )
    .unwrap();
    drop(conn);

    let before = snapshot_tree(&scope);
    let a = run(&db, &["audit"]);
    ok_data(&a);
    let after = snapshot_tree(&scope);
    assert_eq!(
        before, after,
        "audit must not delete or modify any files on disk"
    );

    let findings = a.json["data"]["findings"].as_array().unwrap();
    let f = findings
        .iter()
        .find(|f| f["plan_id"].as_str() == Some(pid.as_str()))
        .expect("audit must report interrupted plan finding");
    assert_eq!(
        f["manual_recovery_required"], true,
        "must explicitly label manual recovery: {f}"
    );
    assert_eq!(
        f["facts"]["staging_exists"], true,
        "staging_exists must reflect real disk state even if DB column NULL: {f}"
    );
    assert_eq!(f["facts"]["source_exists"], true);
    assert_eq!(f["facts"]["target_exists"], false);
    assert!(
        f["complete_copy_paths"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false),
        "audit must identify verified complete copies: {f}"
    );
    // complete copy must be original source path, verified by independent tree hash
    let complete_paths: Vec<&str> = f["complete_copy_paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x.as_str())
        .collect();
    assert!(complete_paths.iter().any(|p| Path::new(p) == src.as_path()));
}

// 6. Tampered target between apply and recover falls back to verified backup; both tampered -> manual recovery, preserve scene.
#[test]
fn two_phase_changes_between_apply_verify_recover_and_finalize() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let scope = root.join("scope");
    let src = scope.join("App");
    make_tree(&src, 4);
    let src_before = snapshot_tree(&src);
    let db = root.join("db.sqlite3");
    let s_scope = scope.to_string_lossy().to_string();
    ok_data(&run(&db, &["init", "--scope", &s_scope]));
    let s_src = src.to_string_lossy().to_string();
    let aid = ok_data(&run(&db, &["add", "--name", "App", "--path", &s_src]))["asset"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dst = scope.join("Target");
    let mv = run(&db, &["move", &aid, "--to", &dst.to_string_lossy()]);
    ok_data(&mv);
    let pid = mv.json["data"]["plan_id"].as_str().unwrap().to_string();
    let ap = run(
        &db,
        &[
            "apply",
            "--plan",
            &pid,
            "--confirm",
            &pid,
            "--authorize",
            "user-auth-A",
        ],
    );
    let backup = PathBuf::from(ok_data(&ap)["backup_path"].as_str().unwrap());

    // A) Target changed between apply and verify: verify fails (7), backup retained and intact.
    fs::write(dst.join("file0.bin"), b"tampered-target-content").unwrap();
    let v = run(&db, &["verify", "--plan", &pid]);
    assert_eq!(v.code, 7, "verify must catch target change: {}", v.raw);
    assert_eq!(
        v.json["error"]["details"]["backup"]["matches_baseline"],
        true
    );
    assert_eq!(
        root_manifest_digest(&backup),
        src_before_digest_helper(&src_before),
        "digest helper check"
    );

    // B) Target tampered between apply and recover: recover uses verified backup and restores original baseline.
    let rec = run(
        &db,
        &[
            "recover",
            "--plan",
            &pid,
            "--confirm",
            &pid,
            "--authorize",
            "user-auth-B",
        ],
    );
    ok_data(&rec);
    assert_eq!(
        snapshot_tree(&src),
        src_before,
        "recover from verified backup must restore exact baseline"
    );

    // C) Re-apply from recovered state? New plan from src to dst2, then tamper BOTH target and backup:
    let dst2 = scope.join("Target2");
    let mv2 = run(&db, &["move", &aid, "--to", &dst2.to_string_lossy()]);
    ok_data(&mv2);
    let pid2 = mv2.json["data"]["plan_id"].as_str().unwrap().to_string();
    let ap2 = run(
        &db,
        &[
            "apply",
            "--plan",
            &pid2,
            "--confirm",
            &pid2,
            "--authorize",
            "user-auth-C",
        ],
    );
    let backup2 = PathBuf::from(ok_data(&ap2)["backup_path"].as_str().unwrap());
    fs::write(dst2.join("file0.bin"), b"tampered-1").unwrap();
    fs::write(backup2.join("file1.bin"), b"tampered-2").unwrap();
    let scene_before = snapshot_tree(&scope);
    let rec_bad = run(
        &db,
        &[
            "recover",
            "--plan",
            &pid2,
            "--confirm",
            &pid2,
            "--authorize",
            "user-auth-D",
        ],
    );
    assert_eq!(
        rec_bad.code, 7,
        "unrecoverable state must exit 7: {}",
        rec_bad.raw
    );
    assert_eq!(
        rec_bad.json["error"]["details"]["manual_recovery_required"], true,
        "must mark manual recovery explicitly: {}",
        rec_bad.raw
    );
    assert_eq!(
        snapshot_tree(&scope),
        scene_before,
        "scene must be preserved byte-for-byte when recovery unsafe"
    );

    // D) Finalize with tampered backup must refuse (7) and never delete backup.
    // Also use finalize on a fresh verified plan whose backup we tamper afterwards:
    let src3 = scope.join("App3");
    make_tree(&src3, 3);
    let a3 = ok_data(&run(
        &db,
        &["add", "--name", "App3", "--path", &src3.to_string_lossy()],
    ))["asset"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dst3 = scope.join("Target3");
    let mv3 = run(&db, &["move", &a3, "--to", &dst3.to_string_lossy()]);
    ok_data(&mv3);
    let pid3 = mv3.json["data"]["plan_id"].as_str().unwrap().to_string();
    let ap3 = run(
        &db,
        &[
            "apply",
            "--plan",
            &pid3,
            "--confirm",
            &pid3,
            "--authorize",
            "user-auth-E",
        ],
    );
    let bk3 = PathBuf::from(ok_data(&ap3)["backup_path"].as_str().unwrap());
    fs::write(bk3.join("file0.bin"), b"tampered-backup").unwrap();
    let fin = run(
        &db,
        &[
            "verify",
            "--plan",
            &pid3,
            "--finalize",
            "--confirm",
            &pid3,
            "--authorize",
            "user-auth-F",
        ],
    );
    assert_eq!(
        fin.code, 7,
        "finalize on tampered backup must fail 7: {}",
        fin.raw
    );
    assert_eq!(
        fs::read(bk3.join("file0.bin")).unwrap(),
        b"tampered-backup",
        "tampered backup must never be deleted"
    );
    // Target is untouched by refused finalize
    assert!(dst3.exists());
}

fn src_before_digest_helper(m: &BTreeMap<String, String>) -> String {
    hex_sha256(format!("{:?}", m).as_bytes())
}

fn copy_tree_helper(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        let target_p = dst.join(name);
        if p.is_dir() {
            copy_tree_helper(&p, &target_p);
        } else {
            fs::copy(&p, &target_p).unwrap();
        }
    }
}

// Ensure fault injection + partial rollback still preserves baseline (regression guard).
#[test]
fn injected_copy_failure_preserves_original_without_auto_finalize() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let scope = root.join("scope");
    let src = scope.join("App");
    make_tree(&src, 6);
    let before = snapshot_tree(&src);
    let db = root.join("db.sqlite3");
    let s_scope = scope.to_string_lossy().to_string();
    ok_data(&run(&db, &["init", "--scope", &s_scope]));
    let s_src = src.to_string_lossy().to_string();
    let aid = ok_data(&run(&db, &["add", "--name", "App", "--path", &s_src]))["asset"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dst = scope.join("Target");
    let mv = run(&db, &["move", &aid, "--to", &dst.to_string_lossy()]);
    ok_data(&mv);
    let pid = mv.json["data"]["plan_id"].as_str().unwrap().to_string();
    let fail = run_env(
        &db,
        &[("DK_TEST_FAIL_COPY_AFTER", "3")],
        &[
            "apply",
            "--plan",
            &pid,
            "--confirm",
            &pid,
            "--authorize",
            "user-auth-F",
        ],
    );
    assert_eq!(fail.code, 8, "{}", fail.raw);
    assert_eq!(snapshot_tree(&src), before);
    assert!(!dst.exists());
    let _ = json!({});
}
