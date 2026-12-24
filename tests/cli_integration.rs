use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use tempfile::{tempdir_in, TempDir};

fn dk_bin() -> &'static str {
    env!("CARGO_BIN_EXE_dk")
}

struct RunOut {
    code: i32,
    json: Value,
    raw_stdout: String,
}

fn run_args(args: &[String]) -> RunOut {
    run_env_args(&[], args)
}

fn run_env_args(envs: &[(&str, &str)], args: &[String]) -> RunOut {
    let mut cmd = Command::new(dk_bin());
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("failed to spawn dk.exe");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let json: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not valid JSON ({e})\nargs={args:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        )
    });
    RunOut {
        code: out.status.code().unwrap_or(-999),
        json,
        raw_stdout: stdout,
    }
}

struct Env {
    _tmp: TempDir,
    db: String,
    root: PathBuf,
}

impl Env {
    fn new() -> Self {
        let work_parent = Path::new(env!("CARGO_MANIFEST_DIR")).join(".test-work");
        fs::create_dir_all(&work_parent).unwrap();
        let tmp = tempdir_in(&work_parent).expect("create temp dir inside project .test-work");
        let root = tmp.path().to_path_buf();
        let db = root.join("dk-data").join("deskkeeper.sqlite3");
        Self {
            _tmp: tmp,
            db: db.to_string_lossy().to_string(),
            root,
        }
    }

    fn run(&self, sub_args: &[&str]) -> RunOut {
        let mut args = vec!["--db".to_string(), self.db.clone(), "--json".to_string()];
        for s in sub_args {
            args.push(s.to_string());
        }
        run_args(&args)
    }

    fn run_ok(&self, sub_args: &[&str]) -> Value {
        let r = self.run(sub_args);
        assert_eq!(
            r.code, 0,
            "expected exit 0 for {sub_args:?}: {}",
            r.raw_stdout
        );
        assert_eq!(r.json["ok"], true);
        r.json["data"].clone()
    }

    fn init(&self) {
        self.run_ok(&["init", "--scope", &self.root.to_string_lossy()]);
    }

    fn add_asset(&self, name: &str, path: &Path) -> String {
        let p = path.to_string_lossy().to_string();
        let data = self.run_ok(&["add", "--name", name, "--path", &p]);
        assert_eq!(data["created"], true, "asset should be newly created");
        data["asset"]["id"].as_str().unwrap().to_string()
    }
}

fn write_fixture_tree(base: &Path, files: usize) -> String {
    fs::create_dir_all(base.join("nested/deep")).unwrap();
    fs::create_dir_all(base.join("empty-dir")).unwrap();
    let mut expected = String::new();
    for i in 0..files {
        let content = format!("fixture-file-{i}-payload-\u{4e2d}\n");
        if i % 2 == 0 {
            fs::write(base.join(format!("file{i}.txt")), &content).unwrap();
        } else {
            fs::write(base.join(format!("nested/deep/n{i}.txt")), &content).unwrap();
        }
        expected.push_str(&content);
    }
    expected
}

fn tree_hashes(root: &Path) -> std::collections::BTreeMap<String, (u64, String)> {
    let mut out = std::collections::BTreeMap::new();
    fn walk(root: &Path, cur: &Path, out: &mut std::collections::BTreeMap<String, (u64, String)>) {
        for e in fs::read_dir(cur).unwrap() {
            let p = e.unwrap().path();
            let md = fs::symlink_metadata(&p).unwrap();
            let rel = p
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if md.is_dir() {
                walk(root, &p, out);
            } else {
                let bytes = fs::read(&p).unwrap();
                out.insert(rel, (bytes.len() as u64, sha256_hex(&bytes)));
            }
        }
    }
    walk(root, root, &mut out);
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let h = sha2::Sha256::digest(bytes);
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn find_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key]
        .as_str()
        .unwrap_or_else(|| panic!("missing string key {key} in {v}"))
}

// ---------------------------------------------------------------------------
// 1. Init, persistence across processes, add/list/find/info/history, record evidence
// ---------------------------------------------------------------------------
#[test]
fn init_persistence_and_basic_commands() {
    let env = Env::new();
    // Before init -> NOT_INITIALIZED (12)
    let r = env.run(&["list"]);
    assert_eq!(
        r.code, 12,
        "list before init must return 12: {}",
        r.raw_stdout
    );
    assert_eq!(r.json["error"]["kind"], "not_initialized");

    let init1 = env.run_ok(&["init"]);
    assert_eq!(init1["created_new_db"], true);
    let init2 = env.run_ok(&["init"]);
    assert_eq!(init2["created_new_db"], false, "init must be idempotent");

    let src = env.root.join("Apps").join("DemoTool");
    write_fixture_tree(&src, 3);
    let asset_id = env.add_asset("DemoTool", &src);

    // Idempotent add by same path (case-insensitive)
    let dup_path = src.to_string_lossy().to_uppercase().to_string();
    let dup = env.run_ok(&["add", "--name", "DemoTool", "--path", &dup_path]);
    assert_eq!(dup["created"], false);
    assert_eq!(dup["deduplicated"], true);
    assert_eq!(dup["asset"]["id"], asset_id);

    // External ID add
    let ext = env.run_ok(&[
        "add",
        "--external-id",
        "ext-tool-001",
        "--name",
        "ExternalTool",
        "--type",
        "cli",
        "--status",
        "managed",
    ]);
    assert_eq!(ext["created"], true);
    let ext_id = find_str(&ext["asset"], "id").to_string();
    let ext_dup = env.run_ok(&[
        "add",
        "--external-id",
        "ext-tool-001",
        "--name",
        "ExternalTool",
    ]);
    assert_eq!(ext_dup["created"], false);
    assert_eq!(ext_dup["asset"]["id"], ext_id);

    // Every process invocation above is a separate OS process -> SQLite persistence proven.
    let list = env.run_ok(&["list"]);
    assert_eq!(list["count"], 2);
    let find = env.run_ok(&["find", "demotool"]);
    assert_eq!(find["count"], 1);
    assert_eq!(find["assets"][0]["id"], asset_id);

    // Record an external tool claim of uninstall (DK must NOT uninstall anything).
    let rec = env.run_ok(&[
        "record",
        "--asset",
        &asset_id,
        "--action",
        "uninstall",
        "--result",
        "success",
        "--evidence-level",
        "app_launch_verified",
        "--evidence-source",
        "external",
        "--status",
        "uninstalled",
        "--note",
        "External uninstaller reported success; app launch claimed by script",
    ]);
    assert_eq!(rec["executed_by_dk"], false);
    assert_eq!(rec["asset"]["id"], asset_id);
    assert_eq!(rec["asset"]["status"], "uninstalled");
    assert_eq!(rec["asset"]["evidence_level"], "app_launch_verified");
    assert_eq!(rec["asset"]["evidence_source"], "external");
    assert_eq!(
        rec["asset"]["current_path"],
        src.to_string_lossy().replace('/', "\\")
    );

    // Also test external move record keeps asset ID.
    let moved_external = env.root.join("MovedExternal").join("DemoTool");
    fs::create_dir_all(&moved_external).unwrap();
    let rec2 = env.run_ok(&[
        "record",
        "--asset",
        &asset_id,
        "--action",
        "migrate_external",
        "--result",
        "success",
        "--new-path",
        &moved_external.to_string_lossy(),
    ]);
    assert_eq!(rec2["asset"]["id"], asset_id);
    assert!(rec2["asset"]["current_path"]
        .as_str()
        .unwrap()
        .ends_with("DemoTool"));

    let info = env.run_ok(&["info", &asset_id]);
    assert_eq!(info["asset"]["id"], asset_id);
    assert!(info["locations"].as_array().unwrap().len() >= 2);
    assert!(info["operations"].as_array().unwrap().len() >= 3);

    let hist = env.run_ok(&["history", &asset_id]);
    assert!(hist["operations"].as_array().unwrap().len() >= 3);

    // Scan idempotency on a folder of synthetic apps
    let apps_root = env.root.join("PortableApps");
    fs::create_dir_all(apps_root.join("AppA")).unwrap();
    fs::write(apps_root.join("AppA/app.exe"), b"MZfake").unwrap();
    fs::create_dir_all(apps_root.join("AppB")).unwrap();
    fs::write(apps_root.join("Single.zip"), b"zipbytes").unwrap();
    let s1 = env.run_ok(&["scan", "--root", &apps_root.to_string_lossy(), "--hash"]);
    assert_eq!(s1["discovered_new"], 3);
    let s2 = env.run_ok(&["scan", "--root", &apps_root.to_string_lossy(), "--hash"]);
    assert_eq!(s2["discovered_new"], 0);
    assert_eq!(s2["already_known_updated"], 3);

    // Audit runs and returns summary
    let audit = env.run_ok(&["audit"]);
    assert!(audit["summary"]["assets_total"].as_u64().unwrap() >= 5);
}

// ---------------------------------------------------------------------------
// 2. Registry/policy read-only compatible import and protected export
// ---------------------------------------------------------------------------
#[test]
fn registry_import_idempotent_and_source_unchanged() {
    let env = Env::new();
    env.init();

    let reg_dir = env.root.join("mgmt-copy");
    fs::create_dir_all(&reg_dir).unwrap();
    let reg_path = reg_dir.join("registry.json");
    // Synthetic fixture only (never read E:\00_Management real files).
    let statuses = json!([
        "managed",
        "legacy",
        "protected",
        "pending_review",
        "migrated",
        "archived",
        "deleted",
        "recycled_observed"
    ]);
    let asset0 = json!({
        "id": "root-demo",
        "path": "E:\\10_Inbox",
        "type": "inbox",
        "status": "managed",
        "scope": "path",
        "evidence": "Synthetic root entry"
    });
    let asset1 = json!({
        "id": "mig-demo-1",
        "path": "E:\\80_Archive\\demo-tool",
        "original_path": "E:\\Legacy\\demo-tool",
        "prior_paths": ["E:\\Old1\\demo-tool", "E:\\Old2\\demo-tool"],
        "migration_id": "M99-001",
        "type": "app",
        "status": "migrated",
        "scope": "path",
        "risk": "R2",
        "evidence": "Synthetic migrated asset with history"
    });
    let asset2 = json!({
        "id": "del-demo",
        "path": "E:\\missing\\recycled",
        "type": "app",
        "status": "recycled_observed",
        "scope": "path",
        "evidence": "prior recycle observed",
        "recycle_entry": "$RXXXXXX"
    });
    let fixture = json!({
        "schema_version": "1.0",
        "volume_root": "E:\\",
        "recorded_on": "2026-12-24",
        "asset_statuses": statuses,
        "assets": [asset0, asset1, asset2]
    });
    fs::write(&reg_path, serde_json::to_string_pretty(&fixture).unwrap()).unwrap();
    let before_sha = sha256_hex(&fs::read(&reg_path).unwrap());

    let rp = reg_path.to_string_lossy().to_string();
    let r1 = env.run_ok(&["import", "--registry", &rp]);
    assert_eq!(r1["registry"]["created"], 3);
    assert_eq!(r1["registry"]["source_unchanged"], true);
    let r2 = env.run_ok(&["import", "--registry", &rp]);
    assert_eq!(r2["registry"]["created"], 0);
    assert_eq!(r2["registry"]["deduplicated"], 3);
    assert_eq!(r2["registry"]["source_sha256_before"], before_sha);

    let after_sha = sha256_hex(&fs::read(&reg_path).unwrap());
    assert_eq!(
        before_sha, after_sha,
        "source registry.json must be byte-identical"
    );

    // prior paths recorded and findable, asset_id stable.
    let find_old = env.run_ok(&["find", "Old1"]);
    assert_eq!(find_old["count"], 1);
    assert_eq!(find_old["assets"][0]["external_id"], "mig-demo-1");

    // Compatible export to new file, and refusal to overwrite original registry.json.
    let out_json = env.root.join("exported-registry.json");
    let exp = env.run_ok(&[
        "export",
        "--format",
        "registry-json",
        "--out",
        &out_json.to_string_lossy(),
    ]);
    assert!(exp["written"]["bytes"].as_u64().unwrap() > 0);
    let exported: Value = serde_json::from_str(&fs::read_to_string(&out_json).unwrap()).unwrap();
    assert_eq!(exported["schema_version"], "1.0");
    assert_eq!(exported["assets"].as_array().unwrap().len(), 3);
    assert!(exported["assets"][1]["id"].as_str().is_some());

    let overwrite_attempt = env.run(&["export", "--format", "registry-json", "--out", &rp]);
    assert_eq!(
        overwrite_attempt.code, 5,
        "must refuse overwriting source registry"
    );
    assert_eq!(sha256_hex(&fs::read(&reg_path).unwrap()), before_sha);

    // Built-in management-directory refusal is covered by the pure lexical unit test in importer.rs.
    // Never invoke a CLI export against a real management directory, even as a negative test.

    // Policy import from synthetic policy.yaml.
    let policy_yaml = reg_dir.join("policy.yaml");
    fs::write(
        &policy_yaml,
        r#"schema_version: '1.0'
policy_revision: '2.0'
protected_paths:
  - path: C:\ProtectedFixtureZone
    mode: fixed_path
    risk: R4
    recursive: true
    reason: Synthetic protected test root
system_managed_roots:
  - D:\ProtectedSysRoot
managed_roots:
  - path: E:\SyntheticProjects
    role: projects
compatibility_junctions:
  - path: C:\CompatJunctionFixture
    target: C:\ProtectedFixtureZone\Target
    reason: Synthetic junction protection
"#,
    )
    .unwrap();
    let pol_before = sha256_hex(&fs::read(&policy_yaml).unwrap());
    let p_import = env.run_ok(&["import", "--policy", &policy_yaml.to_string_lossy()]);
    assert_eq!(p_import["policy"]["rules_imported_or_updated"], 3);
    assert_eq!(sha256_hex(&fs::read(&policy_yaml).unwrap()), pol_before);

    // Large synthetic policy.yaml (12 protected + 2 system + 2 junction rules) on synthetic copy paths.
    let big_policy = reg_dir.join("big-policy.yaml");
    let mut yaml_text = String::from("schema_version: '1.0'\nprotected_paths:\n");
    for i in 0..12 {
        yaml_text.push_str(&format!(
            "  - path: C:\\SyntheticProtectedRoot-{i}\n    risk: R4\n    recursive: true\n    reason: Synthetic rule {i}\n"
        ));
    }
    yaml_text.push_str("system_managed_roots:\n  - D:\\SynthSys1\n  - D:\\SynthSys2\ncompatibility_junctions:\n  - path: C:\\SynthJunc1\n    target: C:\\SyntheticProtectedRoot-1\n");
    fs::write(&big_policy, yaml_text).unwrap();
    let big_policy_hash = sha256_hex(&fs::read(&big_policy).unwrap());
    let big_pol_res = env.run_ok(&["import", "--policy", &big_policy.to_string_lossy()]);
    assert_eq!(big_pol_res["policy"]["protected_and_system_rules"], 14);
    assert_eq!(sha256_hex(&fs::read(&big_policy).unwrap()), big_policy_hash);

    // Batch synthetic registry.json (120 entries across all statuses) import is idempotent.
    let mut bulk_assets = Vec::new();
    let statuses_arr = statuses.as_array().unwrap();
    for i in 0..120 {
        bulk_assets.push(json!({
            "id": format!("bulk-asset-{i:03}"),
            "path": format!("E:\\60_Apps\\SyntheticBulk\\Item{i}"),
            "type": "app",
            "status": statuses_arr[i % statuses_arr.len()].as_str().unwrap(),
            "scope": "path",
            "evidence": format!("Synthetic bulk evidence {i}"),
            "migration_id": if i % 3 == 0 { json!("M-SYNTH-1") } else { Value::Null },
        }));
    }
    let bulk_path = reg_dir.join("bulk-registry.json");
    let bulk_doc = json!({
        "schema_version": "1.0",
        "volume_root": "E:\\",
        "recorded_on": "2026-12-24",
        "asset_statuses": statuses,
        "assets": bulk_assets,
    });
    fs::write(&bulk_path, serde_json::to_string_pretty(&bulk_doc).unwrap()).unwrap();
    let bulk_hash_before = sha256_hex(&fs::read(&bulk_path).unwrap());
    let bp_str = bulk_path.to_string_lossy().to_string();
    let rr1 = env.run_ok(&["import", "--registry", &bp_str]);
    assert_eq!(rr1["registry"]["created"], 120);
    let rr2 = env.run_ok(&["import", "--registry", &bp_str]);
    assert_eq!(rr2["registry"]["created"], 0);
    assert_eq!(rr2["registry"]["deduplicated"], 120);
    assert_eq!(sha256_hex(&fs::read(&bulk_path).unwrap()), bulk_hash_before);
}

// ---------------------------------------------------------------------------
// 3. Migration happy path: plan-only, apply, ID stability, verify, recover
// ---------------------------------------------------------------------------
#[test]
fn move_plan_apply_verify_recover_happy_path() {
    let env = Env::new();
    env.init();
    let src = env.root.join("src").join("DemoAsset");
    write_fixture_tree(&src, 7);
    let before = tree_hashes(&src);
    let asset_id = env.add_asset("DemoAsset", &src);
    let dst = env.root.join("dst").join("DemoAsset");

    // 1. move only plans
    let plan = env.run_ok(&["move", &asset_id, "--to", &dst.to_string_lossy()]);
    let plan_id = find_str(&plan, "plan_id").to_string();
    assert_eq!(plan["status"], "planned");
    assert_eq!(plan["mode"], "plan_only_no_filesystem_change");
    assert!(!dst.exists(), "move must NOT create target on disk");
    assert_eq!(
        tree_hashes(&src),
        before,
        "move must NOT change source bytes"
    );
    assert!(Path::new(&plan["plan_file"].as_str().unwrap()).exists());

    // Missing --confirm parameter is a CLI usage error (exit 2)
    let no_confirm = env.run(&["apply", "--plan", &plan_id]);
    assert_eq!(no_confirm.code, 2);
    assert!(!dst.exists());

    // Wrong --confirm -> exit 6 approval mismatch, no changes
    let wrong = env.run(&[
        "apply",
        "--plan",
        &plan_id,
        "--confirm",
        "wrong-plan",
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(wrong.code, 6);
    assert_eq!(wrong.json["error"]["kind"], "approval_mismatch");
    assert!(!dst.exists());

    // Right --confirm -> applied, ID unchanged, reversible backup kept
    let applied = env.run_ok(&[
        "apply",
        "--plan",
        &plan_id,
        "--confirm",
        &plan_id,
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(applied["status"], "applied");
    assert_eq!(applied["asset_id"], asset_id);
    assert_eq!(applied["asset_id_preserved"], true);
    assert_eq!(applied["evidence_level"], "checksum_verified");
    assert_eq!(applied["evidence_source"], "dk");
    assert!(dst.exists());
    assert!(!src.exists(), "original path moved to reversible backup");
    let backup_path = find_str(&applied, "backup_path");
    assert!(
        Path::new(backup_path).exists(),
        "original bytes preserved in backup"
    );
    assert_eq!(tree_hashes(&dst), before, "target SHA-256 matches original");

    // Asset ID still resolves to asset with new current_path
    let info = env.run_ok(&["info", &asset_id]);
    assert_eq!(info["asset"]["id"], asset_id);
    assert_eq!(
        info["asset"]["current_path"],
        dst.to_string_lossy().replace('/', "\\")
    );
    assert_eq!(info["asset"]["evidence_level"], "checksum_verified");
    assert_eq!(info["asset"]["evidence_source"], "dk");

    // Duplicate apply rejected
    let second = env.run(&[
        "apply",
        "--plan",
        &plan_id,
        "--confirm",
        &plan_id,
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(second.code, 6);
    assert_eq!(second.json["error"]["kind"], "approval_mismatch");

    // Verify passes with checksum_verified evidence; backup retained unless --finalize + confirm
    let verified = env.run_ok(&["verify", "--plan", &plan_id]);
    assert_eq!(verified["status"], "verified");
    assert_eq!(verified["evidence_level"], "checksum_verified");
    assert_eq!(verified["backup_retained_for_rollback"], true);

    // Tampering target causes verify to fail with exit 7 while backup remains intact
    fs::write(dst.join("file0.txt"), b"TAMPERED AFTER APPLY").unwrap();
    let verify_fail = env.run(&["verify", "--plan", &plan_id]);
    assert_eq!(verify_fail.code, 7);
    assert_eq!(verify_fail.json["error"]["kind"], "verification_mismatch");
    assert!(Path::new(backup_path).exists());

    // Restore original bytes in target so recover is clean (or recover falls back to backup)
    write_fixture_tree(&dst, 0);
    // Restore exact file0 from backup to make target clean again:
    fs::copy(
        Path::new(backup_path).join("file0.txt"),
        dst.join("file0.txt"),
    )
    .unwrap();

    let recovered = env.run_ok(&[
        "recover",
        "--plan",
        &plan_id,
        "--confirm",
        &plan_id,
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(recovered["status"], "recovered");
    assert_eq!(recovered["asset_id"], asset_id);
    assert_eq!(recovered["evidence_level"], "restore_tested");
    assert_eq!(recovered["evidence_source"], "dk");
    assert!(src.exists(), "original path restored");
    assert!(!dst.exists(), "target copy removed after verified restore");
    assert_eq!(tree_hashes(&src), before);
    let info2 = env.run_ok(&["info", &asset_id]);
    assert_eq!(info2["asset"]["id"], asset_id);
    assert_eq!(
        info2["asset"]["current_path"],
        src.to_string_lossy().replace('/', "\\")
    );
}

// ---------------------------------------------------------------------------
// 4. Conflict (pre-existing and post-plan), source changed after plan
// ---------------------------------------------------------------------------
#[test]
fn conflict_and_source_changed_protection() {
    let env = Env::new();
    env.init();

    // Conflict already present at plan time -> exit 4, status blocked
    let src1 = env.root.join("c1/src/A");
    write_fixture_tree(&src1, 3);
    let target1 = env.root.join("c1/dst/A");
    fs::create_dir_all(&target1).unwrap();
    fs::write(target1.join("occupant.txt"), b"DO NOT OVERWRITE").unwrap();
    let a1 = env.add_asset("C1", &src1);
    let p1 = env.run(&["move", &a1, "--to", &target1.to_string_lossy()]);
    assert_eq!(
        p1.code, 4,
        "existing target must produce conflict exit 4: {}",
        p1.raw_stdout
    );
    assert_eq!(p1.json["error"]["kind"], "conflict");
    let blocked_plan_id = find_str(&p1.json["error"]["details"], "plan_id");
    let apply_blocked = env.run(&[
        "apply",
        "--plan",
        blocked_plan_id,
        "--confirm",
        blocked_plan_id,
        "--authorize",
        "user-test-auth",
    ]);
    assert_ne!(apply_blocked.code, 0);
    assert_eq!(
        fs::read_to_string(target1.join("occupant.txt")).unwrap(),
        "DO NOT OVERWRITE"
    );

    // Conflict introduced AFTER plan -> apply fails safely, occupant untouched
    let src2 = env.root.join("c2/src/A");
    write_fixture_tree(&src2, 4);
    let before2 = tree_hashes(&src2);
    let target2 = env.root.join("c2/dst/A");
    let a2 = env.add_asset("C2", &src2);
    let plan2 = env.run_ok(&["move", &a2, "--to", &target2.to_string_lossy()]);
    let pid2 = find_str(&plan2, "plan_id").to_string();
    fs::create_dir_all(&target2).unwrap();
    fs::write(target2.join("late.txt"), b"late occupant").unwrap();
    let apply2 = env.run(&[
        "apply",
        "--plan",
        &pid2,
        "--confirm",
        &pid2,
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(
        apply2.code, 4,
        "late conflict must return exit 4: {}",
        apply2.raw_stdout
    );
    assert_eq!(
        fs::read_to_string(target2.join("late.txt")).unwrap(),
        "late occupant"
    );
    assert_eq!(
        tree_hashes(&src2),
        before2,
        "source untouched on late conflict"
    );
    // Ensure no staging directory leaked next to target
    let dst_entries: Vec<_> = fs::read_dir(target2.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(dst_entries.iter().all(|n| !n.starts_with(".dk-stage-")));

    // Source changed after plan -> apply exit 7, modified content preserved
    let src3 = env.root.join("c3/src/A");
    write_fixture_tree(&src3, 3);
    let target3 = env.root.join("c3/dst/A");
    let a3 = env.add_asset("C3", &src3);
    let plan3 = env.run_ok(&["move", &a3, "--to", &target3.to_string_lossy()]);
    let pid3 = find_str(&plan3, "plan_id").to_string();
    fs::write(src3.join("file0.txt"), b"NEW USER WORK AFTER PLAN").unwrap();
    let apply3 = env.run(&[
        "apply",
        "--plan",
        &pid3,
        "--confirm",
        &pid3,
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(
        apply3.code, 7,
        "source changed must return 7: {}",
        apply3.raw_stdout
    );
    assert!(!target3.exists());
    assert_eq!(
        fs::read(src3.join("file0.txt")).unwrap(),
        b"NEW USER WORK AFTER PLAN"
    );
}

// ---------------------------------------------------------------------------
// 5. Partial copy failure & corrupt copy rollback: original never lost
// ---------------------------------------------------------------------------
#[test]
fn partial_copy_and_corruption_rollback() {
    let env = Env::new();
    env.init();
    let src = env.root.join("work/src/Data");
    write_fixture_tree(&src, 8);
    let baseline = tree_hashes(&src);
    let asset_id = env.add_asset("Data", &src);
    let dst_parent = env.root.join("work/dst");
    fs::create_dir_all(&dst_parent).unwrap();
    let dst = dst_parent.join("Data");

    // Injected failure after 3 copied files
    let plan = env.run_ok(&["move", &asset_id, "--to", &dst.to_string_lossy()]);
    let pid = find_str(&plan, "plan_id").to_string();
    let fail = run_env_args(
        &[("DK_TEST_FAIL_COPY_AFTER", "3")],
        &[
            "--db".into(),
            env.db.clone(),
            "--json".into(),
            "apply".into(),
            "--plan".into(),
            pid.clone(),
            "--confirm".into(),
            pid.clone(),
            "--authorize".into(),
            "user-test-auth".into(),
        ],
    );
    assert_eq!(
        fail.code, 8,
        "clean rollback must exit 8: {}",
        fail.raw_stdout
    );
    assert_eq!(fail.json["error"]["kind"], "rolled_back");
    assert_eq!(fail.json["error"]["details"]["source_intact"], true);
    assert_eq!(fail.json["error"]["details"]["staging_cleaned"], true);
    assert!(
        !dst.exists(),
        "target must not exist after failed partial copy"
    );
    assert_eq!(tree_hashes(&src), baseline, "original bytes 100% preserved");
    let leftover_stage = fs::read_dir(&dst_parent)
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| e.file_name().to_string_lossy().starts_with(".dk-stage-"));
    assert!(!leftover_stage, "no staging residue left behind");
    let info = env.run_ok(&["info", &asset_id]);
    assert_eq!(
        info["plans"][0]["status"], "rolled_back",
        "plan status must record rolled_back"
    );

    // Fresh plan with injected corruption during copy
    let dst2 = dst_parent.join("Data2");
    let plan2 = env.run_ok(&["move", &asset_id, "--to", &dst2.to_string_lossy()]);
    let pid2 = find_str(&plan2, "plan_id").to_string();
    let corrupt = run_env_args(
        &[("DK_TEST_CORRUPT_TARGET", "1")],
        &[
            "--db".into(),
            env.db.clone(),
            "--json".into(),
            "apply".into(),
            "--plan".into(),
            pid2.clone(),
            "--confirm".into(),
            pid2.clone(),
            "--authorize".into(),
            "user-test-auth".into(),
        ],
    );
    assert_eq!(
        corrupt.code, 8,
        "corruption rollback must exit 8: {}",
        corrupt.raw_stdout
    );
    assert_eq!(
        corrupt.json["error"]["details"]["cause"],
        "checksum_mismatch"
    );
    assert!(!dst2.exists());
    assert_eq!(
        tree_hashes(&src),
        baseline,
        "source still intact after corrupt copy"
    );

    // Recover conflict protection: after successful apply, occupy original source path and verify recover refuses overwrite.
    let dst3 = dst_parent.join("Data3");
    let plan3 = env.run_ok(&["move", &asset_id, "--to", &dst3.to_string_lossy()]);
    let pid3 = find_str(&plan3, "plan_id").to_string();
    env.run_ok(&[
        "apply",
        "--plan",
        &pid3,
        "--confirm",
        &pid3,
        "--authorize",
        "user-test-auth",
    ]);
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("new-file.txt"), b"new occupant").unwrap();
    let rec_fail = env.run(&[
        "recover",
        "--plan",
        &pid3,
        "--confirm",
        &pid3,
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(
        rec_fail.code, 4,
        "occupied source on recover must conflict (4)"
    );
    assert_eq!(fs::read(src.join("new-file.txt")).unwrap(), b"new occupant");
    assert!(dst3.exists(), "target left intact when recover conflicts");
}

// ---------------------------------------------------------------------------
// 6. Reparse point and out-of-scope / protected path boundaries
// ---------------------------------------------------------------------------
#[test]
fn reparse_point_and_scope_policy_boundaries() {
    let env = Env::new();
    env.init();

    let scope_root = env.root.join("scope");
    let outside_root = env.root.join("outside");
    fs::create_dir_all(&scope_root).unwrap();
    fs::create_dir_all(&outside_root).unwrap();

    // Out-of-scope source & target via CLI --scope
    let s_in = scope_root.join("InScopeAsset");
    write_fixture_tree(&s_in, 2);
    let aid = env.add_asset("InScope", &s_in);
    let out_target = outside_root.join("OutTarget");
    let scope_s = scope_root.to_string_lossy().to_string();
    let r_out = env.run(&[
        "move",
        &aid,
        "--to",
        &out_target.to_string_lossy(),
        "--scope",
        &scope_s,
    ]);
    assert_eq!(
        r_out.code, 5,
        "out-of-scope target must fail with 5: {}",
        r_out.raw_stdout
    );
    assert!(!out_target.exists());
    assert!(s_in.exists());

    // Protected path via imported policy.yaml: target inside C:\ProtectedFixtureZone (nonexistent target subtree is fine because policy blocks it)
    // Use a protected fixture path on E inside our temp root to keep it local and deterministic.
    let protected_root = env.root.join("ProtectedZone");
    fs::create_dir_all(&protected_root).unwrap();
    let py = env.root.join("policy.yaml");
    fs::write(
        &py,
        format!(
            "schema_version: '1.0'\nprotected_paths:\n  - path: {}\n    risk: R4\n    recursive: true\n    reason: test protected zone\n",
            display_win(&protected_root)
        ),
    )
    .unwrap();
    env.run_ok(&["import", "--policy", &py.to_string_lossy()]);
    let prot_target = protected_root.join("NewAsset");
    let r_prot = env.run(&["move", &aid, "--to", &prot_target.to_string_lossy()]);
    assert_eq!(r_prot.code, 5);
    assert_eq!(r_prot.json["error"]["kind"], "policy_violation");

    // Target inside source -> exit 5
    let inside_target = s_in.join("subtarget");
    let r_inside = env.run(&["move", &aid, "--to", &inside_target.to_string_lossy()]);
    assert_eq!(r_inside.code, 5);

    // Volume root as target -> exit 5
    let r_vol = env.run(&["move", &aid, "--to", r"E:\"]);
    assert_eq!(r_vol.code, 5);

    // Protected target via policy rule (synthetic ProtectedZone subpath) -> exit 5
    let r_prot_sub = env.run(&["move", &aid, "--to", &prot_target.to_string_lossy()]);
    assert_eq!(r_prot_sub.code, 5);

    // Reparse point junction inside source tree -> move rejects with exit 5.
    let real_target_dir = outside_root.join("JunctionRealTarget");
    fs::create_dir_all(&real_target_dir).unwrap();
    fs::write(real_target_dir.join("keep.txt"), b"keep me safe").unwrap();
    let link_path = s_in.join("junction-link");
    create_junction(&link_path, &real_target_dir);
    assert!(crate_is_junction(&link_path));

    let r_junc = env.run(&["move", &aid, "--to", &out_target.to_string_lossy()]);
    assert_eq!(
        r_junc.code, 5,
        "junction inside source must be rejected: {}",
        r_junc.raw_stdout
    );
    assert!(r_junc.raw_stdout.to_lowercase().contains("reparse"));

    // Source itself is a junction -> rejected.
    let top_link = outside_root.join("TopLevelJunction");
    create_junction(&top_link, &real_target_dir);
    let a_top = env.run_ok(&[
        "add",
        "--name",
        "JuncAsset",
        "--path",
        &top_link.to_string_lossy(),
    ]);
    let aid_top = find_str(&a_top["asset"], "id");
    let r_src_junc = env.run(&[
        "move",
        aid_top,
        "--to",
        &outside_root.join("NoTarget").to_string_lossy(),
    ]);
    assert_eq!(r_src_junc.code, 5);

    // Cleanup junctions WITHOUT following them into real_target_dir
    fs::remove_dir(&top_link).unwrap();
    fs::remove_dir(&link_path).unwrap();
    assert!(
        real_target_dir.join("keep.txt").exists(),
        "junction removal must not touch target"
    );
}

fn display_win(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\")
}

fn create_junction(link: &Path, target: &Path) {
    let out = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("run mklink /J");
    assert!(
        out.status.success(),
        "mklink /J failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn crate_is_junction(p: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    fs::symlink_metadata(p)
        .map(|m| (m.file_attributes() & 0x400) != 0)
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// 7. Concurrency: concurrent duplicate adds & concurrent apply of same plan
// ---------------------------------------------------------------------------
#[test]
fn concurrency_dedup_and_apply_single_winner() {
    let env = Env::new();
    env.init();
    let shared_dir = env.root.join("concurrent-asset");
    write_fixture_tree(&shared_dir, 3);

    // 6 concurrent adds of same path on the same DB
    let handles: Vec<_> = (0..6)
        .map(|i| {
            let db = env.db.clone();
            let p = shared_dir.to_string_lossy().to_string();
            thread::spawn(move || {
                run_args(&[
                    "--db".into(),
                    db,
                    "--json".into(),
                    "add".into(),
                    "--name".into(),
                    format!("Concurrent-{i}"),
                    "--path".into(),
                    p,
                ])
            })
        })
        .collect();
    let mut ids = Vec::new();
    for h in handles {
        let r = h.join().unwrap();
        assert_eq!(r.code, 0, "concurrent add failed: {}", r.raw_stdout);
        ids.push(find_str(&r.json["data"]["asset"], "id").to_string());
    }
    ids.sort();
    ids.dedup();
    assert_eq!(
        ids.len(),
        1,
        "all concurrent duplicate adds must converge to 1 asset ID"
    );

    // 2 concurrent apply of same plan
    let dst = env.root.join("concurrent-dst").join("asset");
    let plan = env.run_ok(&["move", &ids[0], "--to", &dst.to_string_lossy()]);
    let pid = find_str(&plan, "plan_id").to_string();

    let results: Arc<Mutex<Vec<RunOut>>> = Arc::new(Mutex::new(Vec::new()));
    let mut ths = Vec::new();
    for _ in 0..2 {
        let db = env.db.clone();
        let pid_c = pid.clone();
        let res = Arc::clone(&results);
        ths.push(thread::spawn(move || {
            let r = run_args(&[
                "--db".into(),
                db,
                "--json".into(),
                "apply".into(),
                "--plan".into(),
                pid_c.clone(),
                "--confirm".into(),
                pid_c.clone(),
                "--authorize".into(),
                "user-test-auth".into(),
            ]);
            res.lock().unwrap().push(r);
        }));
    }
    for t in ths {
        t.join().unwrap();
    }
    let rs = results.lock().unwrap();
    let ok_count = rs.iter().filter(|r| r.code == 0).count();
    let fail_count = rs.iter().filter(|r| r.code != 0).count();
    assert_eq!(
        ok_count,
        1,
        "exactly one concurrent apply must succeed: {:#?}",
        rs.iter().map(|r| r.code).collect::<Vec<_>>()
    );
    assert_eq!(fail_count, 1);
    assert!(dst.exists());
    assert_eq!(
        tree_hashes(&dst),
        tree_hashes(&{
            // backup holds original bytes
            PathBuf::from(find_str(
                &rs.iter().find(|r| r.code == 0).unwrap().json["data"],
                "backup_path",
            ))
        })
    );
}

// ---------------------------------------------------------------------------
// 8. Real cross-drive C <-> E test in strictly isolated synthetic fixtures
// ---------------------------------------------------------------------------
struct CrossDriveGuard {
    c_dir: PathBuf,
    e_dir: PathBuf,
    e_parent: PathBuf,
}

impl Drop for CrossDriveGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.c_dir);
        let _ = fs::remove_dir_all(&self.e_dir);
        // Remove .xdrive-test container only if empty (never touches anything else).
        let _ = fs::remove_dir(&self.e_parent);
    }
}

#[test]
fn cross_drive_c_to_e_and_e_to_c_isolated() {
    let e_parent = Path::new(env!("CARGO_MANIFEST_DIR")).join(".xdrive-test");
    fs::create_dir_all(&e_parent).unwrap();
    let unique = format!("run-{}-{}", std::process::id(), uuid_like());
    let c_temp_parent = PathBuf::from(std::env::var("USERPROFILE").unwrap())
        .join("AppData")
        .join("Local")
        .join("Temp");
    let c_base = c_temp_parent.join(format!("dk-xdrive-{unique}"));
    let e_base = e_parent.join(&unique);
    fs::create_dir_all(&c_base).unwrap();
    fs::create_dir_all(&e_base).unwrap();

    let _guard = CrossDriveGuard {
        c_dir: c_base.clone(),
        e_dir: e_base.clone(),
        e_parent: e_parent.clone(),
    };

    // Confirm C: and E: are genuinely distinct volumes.
    let c_serial = volume_serial_str(Path::new("C:\\"));
    let e_serial = volume_serial_str(Path::new("E:\\"));
    assert_ne!(c_serial, e_serial, "C: and E: must be different volumes");

    let env = Env::new();
    env.init();

    // C -> E migration + verify + recover
    let src_c = c_base.join("SrcOnC");
    write_fixture_tree(&src_c, 5);
    let hash_c = tree_hashes(&src_c);
    let aid_c = env.add_asset("OnC", &src_c);
    let dst_e = e_base.join("DstOnE");
    let c_scope = c_base.to_string_lossy().to_string();
    let e_scope = e_base.to_string_lossy().to_string();
    let plan_ce = env.run_ok(&[
        "move",
        &aid_c,
        "--to",
        &dst_e.to_string_lossy(),
        "--scope",
        &c_scope,
        "--scope",
        &e_scope,
    ]);
    assert_eq!(
        plan_ce["cross_volume"], true,
        "C -> E plan must detect cross_volume=true"
    );
    let pid_ce = find_str(&plan_ce, "plan_id").to_string();
    let ap_ce = env.run_ok(&[
        "apply",
        "--plan",
        &pid_ce,
        "--confirm",
        &pid_ce,
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(ap_ce["cross_volume"], true);
    assert!(dst_e.exists());
    assert_eq!(tree_hashes(&dst_e), hash_c);
    env.run_ok(&["verify", "--plan", &pid_ce]);
    env.run_ok(&[
        "recover",
        "--plan",
        &pid_ce,
        "--confirm",
        &pid_ce,
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(
        tree_hashes(&src_c),
        hash_c,
        "C original restored after cross-drive cycle"
    );
    assert_eq!(env.run_ok(&["info", &aid_c])["asset"]["id"], aid_c);

    // E -> C migration + verify + recover
    let src_e = e_base.join("SrcOnE");
    write_fixture_tree(&src_e, 6);
    let hash_e = tree_hashes(&src_e);
    let aid_e = env.add_asset("OnE", &src_e);
    assert_ne!(aid_c, aid_e);
    // Same path string on different volume serials must not conflate (verified via different volumes)
    let dst_c = c_base.join("DstOnC");
    let plan_ec = env.run_ok(&[
        "move",
        &aid_e,
        "--to",
        &dst_c.to_string_lossy(),
        "--scope",
        &c_scope,
        "--scope",
        &e_scope,
    ]);
    assert_eq!(plan_ec["cross_volume"], true);
    let pid_ec = find_str(&plan_ec, "plan_id").to_string();
    env.run_ok(&[
        "apply",
        "--plan",
        &pid_ec,
        "--confirm",
        &pid_ec,
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(tree_hashes(&dst_c), hash_e);
    env.run_ok(&["verify", "--plan", &pid_ec]);
    env.run_ok(&[
        "recover",
        "--plan",
        &pid_ec,
        "--confirm",
        &pid_ec,
        "--authorize",
        "user-test-auth",
    ]);
    assert_eq!(tree_hashes(&src_e), hash_e);
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{nanos:x}")
}

fn volume_serial_str(root: &Path) -> u32 {
    // Reuse std::process via PowerShell-free Win32 GetVolumeInformationW through dk? Simpler: call Win32 via FFI here.
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn GetVolumeInformationW(
            lpRootPathName: *const u16,
            lpVolumeNameBuffer: *mut u16,
            nVolumeNameSize: u32,
            lpVolumeSerialNumber: *mut u32,
            lpMaximumComponentLength: *mut u32,
            lpFileSystemFlags: *mut u32,
            lpFileSystemNameBuffer: *mut u16,
            nFileSystemNameSize: u32,
        ) -> i32;
    }
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut serial = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    assert_ne!(ok, 0);
    serial
}
