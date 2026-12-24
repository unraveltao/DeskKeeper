"""DeskKeeper follow-up safety acceptance runner against release dk.exe.

Usage (project root):
    python scripts/run_followup_acceptance.py

Guarantees:
- Never reads, hashes, or writes any real file under E:\\00_Management.
- Uses only unique synthetic fixtures in project .test-work and isolated C: temp dirs.
- Subprocess kill tests spawn real independent dk child processes, synchronize via
  deterministic test-only pause markers, and call Popen.kill() ONLY on that Child
  handle (never by process name). This is process-termination testing, NOT physical
  power-loss testing.
"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DK = ROOT / "target" / "release" / "dk.exe"
ART = ROOT / "artifacts"
DOCS = ROOT / "docs"

records: list[dict] = []
failures: list[str] = []


def sha256_bytes(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def sha256_file(p: Path) -> str:
    return sha256_bytes(p.read_bytes())


def snapshot(root: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for p in sorted(root.rglob("*")):
        # Do not follow junctions/reparse points
        st = p.lstat()
        attrs = getattr(st, "st_file_attributes", 0)
        if attrs & 0x400:
            out[f"REPARSE:{p.relative_to(root).as_posix()}"] = "junction"
        elif p.is_dir():
            out[f"DIR:{p.relative_to(root).as_posix()}"] = ""
        else:
            out[p.relative_to(root).as_posix()] = sha256_file(p)
    return out


def run_cli(label: str, argv: list[str], expect: int | None = 0, env_extra: dict | None = None) -> tuple[subprocess.CompletedProcess, dict | None]:
    env = os.environ.copy()
    if env_extra:
        env.update(env_extra)
    t0 = time.time()
    p = subprocess.run(argv, capture_output=True, text=True, encoding="utf-8", errors="replace", env=env)
    dur_ms = round((time.time() - t0) * 1000, 1)
    data = None
    if "--json" in argv:
        try:
            data = json.loads(p.stdout)
        except Exception:
            data = None
    ok = True
    if expect is not None and p.returncode != expect:
        ok = False
        failures.append(f"{label}: expected exit {expect}, got {p.returncode}")
    if "--json" in argv and data is None:
        ok = False
        failures.append(f"{label}: stdout not valid JSON")
    rec = {
        "label": label,
        "command": argv,
        "env_extra": env_extra or {},
        "exit_code": p.returncode,
        "expected_exit": expect,
        "passed": ok,
        "duration_ms": dur_ms,
        "stdout_excerpt": (json.dumps(data, ensure_ascii=False)[:700] if data is not None else p.stdout[:500]),
        "stderr_excerpt": p.stderr[:300],
    }
    records.append(rec)
    return p, data


def main() -> int:
    ART.mkdir(exist_ok=True)
    DOCS.mkdir(exist_ok=True)
    gates = []

    print("== Cargo gates ==")
    gate_cmds = [
        ("cargo fmt --check", ["cargo", "fmt", "--check"]),
        ("cargo check", ["cargo", "check"]),
        ("cargo clippy --all-targets -- -D warnings", ["cargo", "clippy", "--all-targets", "--", "-D", "warnings"]),
        ("cargo test", ["cargo", "test"]),
        ("cargo build --release", ["cargo", "build", "--release"]),
    ]
    for label, cmd in gate_cmds:
        t0 = time.time()
        p = subprocess.run(cmd, cwd=str(ROOT), capture_output=True, text=True, encoding="utf-8", errors="replace")
        dur = round(time.time() - t0, 2)
        ok = p.returncode == 0
        gates.append({
            "command": cmd, "exit_code": p.returncode, "passed": ok, "duration_s": dur,
            "stdout_tail": p.stdout[-1500:], "stderr_tail": p.stderr[-2000:],
        })
        records.append({
            "label": label, "command": cmd, "env_extra": {}, "exit_code": p.returncode,
            "expected_exit": 0, "passed": ok, "duration_ms": round(dur * 1000, 1),
            "stdout_excerpt": p.stdout[-500:], "stderr_excerpt": p.stderr[-800:],
        })
        print(f"  {label}: exit={p.returncode} ({dur}s)")
        if not ok:
            failures.append(f"Cargo gate failed: {label}")
            print(p.stderr[-3000:])

    if not DK.exists():
        print("dk.exe missing after build")
        return 1

    rel_sha_before = sha256_file(DK)
    work = ROOT / ".test-work" / f"followup-{int(time.time())}"
    work.mkdir(parents=True)
    user_temp = Path(os.environ["USERPROFILE"]) / "AppData" / "Local" / "Temp"
    c_xd = user_temp / f"dk-followup-xd-{int(time.time())}"
    c_xd.mkdir(parents=True)
    kill_reports = []

    try:
        print("== Release CLI safety scenarios ==")
        base = [str(DK), "--json"]

        def dk(db: Path, label: str, args: list[str], expect: int | None = 0, env_extra=None):
            return run_cli(label, base + ["--db", str(db)] + args, expect=expect, env_extra=env_extra)

        # A. No-scope default refusal
        ns_dir = work / "no-scope"
        ns_db = ns_dir / "db.sqlite3"
        dk(ns_db, "no-scope init", ["init"])
        src_ns = ns_dir / "src"
        src_ns.mkdir(parents=True)
        (src_ns / "a.txt").write_text("alpha", encoding="utf-8")
        _, a_ns = dk(ns_db, "no-scope add", ["add", "--name", "NS", "--path", str(src_ns)])
        aid_ns = a_ns["data"]["asset"]["id"]
        dk(ns_db, "no-scope move refuses (5)", ["move", aid_ns, "--to", str(ns_dir / "dst")], expect=5)

        # B. Scope + authorization happy path & boundaries
        scope = work / "scope"
        src = scope / "App"
        (src / "sub").mkdir(parents=True)
        (src / "empty").mkdir()
        for i in range(6):
            (src / f"f{i}.txt").write_text(f"baseline-payload-{i}", encoding="utf-8")
        (src / "sub/n.txt").write_text("nested", encoding="utf-8")
        base_files = snapshot(src)
        base_db = scope.parent / "data" / "deskkeeper.sqlite3"
        dk(base_db, "scoped init", ["init", "--scope", str(scope)])
        _, ad = dk(base_db, "add App", ["add", "--name", "App", "--path", str(src)])
        aid = ad["data"]["asset"]["id"]
        dst = scope / "Dst"
        _, mv = dk(base_db, "move plan only", ["move", aid, "--to", str(dst), "--scope", str(scope)])
        pid = mv["data"]["plan_id"]
        dk(base_db, "apply wrong --confirm (6)", ["apply", "--plan", pid, "--confirm", "wrong", "--authorize", "user-1"], expect=6)
        dk(base_db, "apply no --authorize (6)", ["apply", "--plan", pid, "--confirm", pid], expect=6)
        dk(base_db, "apply blank --authorize (6)", ["apply", "--plan", pid, "--confirm", pid, "--authorize", "  "], expect=6)
        assert not dst.exists()

        # Custom backup_root outside scope rejected
        dk(base_db, "backup-root outside scope rejected (5)", [
            "move", aid, "--to", str(scope / "DstBk"), "--scope", str(scope),
            "--backup-root", str(work / "outside-backup"),
        ], expect=5)
        assert not (work / "outside-backup").exists()

        # Legit apply
        _, ap = dk(base_db, "authorized apply", ["apply", "--plan", pid, "--confirm", pid, "--authorize", "user-task-followup-A"])
        bk = Path(ap["data"]["backup_path"])
        dk(base_db, "verify plan (no auto finalize)", ["verify", "--plan", pid])
        assert bk.exists(), "backup must survive verify without --finalize"
        dk(base_db, "finalize without --authorize refused (6)", ["verify", "--plan", pid, "--finalize", "--confirm", pid], expect=6)
        assert bk.exists()

        # Target changed between apply and verify -> 7; recover without --authorize -> 6
        (dst / "f0.txt").write_text("tampered-target-between-phases", encoding="utf-8")
        dk(base_db, "verify detects target change (7)", ["verify", "--plan", pid], expect=7)
        dk(base_db, "recover without --authorize refused (6)", ["recover", "--plan", pid, "--confirm", pid], expect=6)
        assert (dst / "f0.txt").exists()

        # Target tampered but backup intact -> recover restores baseline from verified backup
        _, rec = dk(base_db, "recover falls back to verified backup", [
            "recover", "--plan", pid, "--confirm", pid, "--authorize", "user-task-followup-B",
        ])
        assert rec["data"]["evidence_level"] == "restore_tested"
        assert snapshot(src) == base_files, "recover must restore exact baseline bytes"

        # Second plan: both target & backup tampered -> manual recovery exit 7, scene untouched
        dst2 = scope / "Dst2"
        _, mv2 = dk(base_db, "plan second move", ["move", aid, "--to", str(dst2)])
        pid2 = mv2["data"]["plan_id"]
        _, ap2 = dk(base_db, "apply second move", ["apply", "--plan", pid2, "--confirm", pid2, "--authorize", "user-task-followup-C"])
        bk2 = Path(ap2["data"]["backup_path"])
        (dst2 / "f1.txt").write_text("tamper-target-2", encoding="utf-8")
        (bk2 / "f2.txt").write_text("tamper-backup-2", encoding="utf-8")
        scene_before = snapshot(scope)
        _, rb = dk(base_db, "unrecoverable both-tampered recover (7) manual recovery", [
            "recover", "--plan", pid2, "--confirm", pid2, "--authorize", "user-task-followup-D",
        ], expect=7)
        assert rb["error"]["details"]["manual_recovery_required"] is True
        assert snapshot(scope) == scene_before, "scene must remain byte-identical on unsafe recovery"

        # Fault injection rollback on release binary (fresh source for clarity)
        fi_src = scope / "FiApp"
        fi_src.mkdir()
        for i in range(6):
            (fi_src / f"x{i}.txt").write_text(f"fi-{i}", encoding="utf-8")
        fi_before = snapshot(fi_src)
        _, fia = dk(base_db, "add FiApp", ["add", "--name", "FiApp", "--path", str(fi_src)])
        fiaid = fia["data"]["asset"]["id"]
        for label, env_kv in [
            ("partial copy failure rollback (exit 8)", {"DK_TEST_FAIL_COPY_AFTER": "2"}),
            ("corrupt target checksum rollback (exit 8)", {"DK_TEST_CORRUPT_TARGET": "1"}),
        ]:
            t = scope / f"FiDst-{int(time.time()*1000)%100000}"
            _, fpm = dk(base_db, f"plan {label}", ["move", fiaid, "--to", str(t)])
            fpid = fpm["data"]["plan_id"]
            _, ferr = dk(base_db, label, ["apply", "--plan", fpid, "--confirm", fpid, "--authorize", "user-fi"], expect=8, env_extra=env_kv)
            assert ferr["error"]["details"]["source_intact"] is True
            assert not t.exists()
            assert snapshot(fi_src) == fi_before

        # Cross-volume C <-> E isolated synthetic fixtures on release binary
        src_c = c_xd / "SrcC"
        src_c.mkdir()
        (src_c / "data.bin").write_bytes(os.urandom(1024))
        _, ca = dk(base_db, "add C cross-volume asset", ["add", "--name", "CrossC", "--path", str(src_c)])
        caid = ca["data"]["asset"]["id"]
        src_c_hash_before = sha256_file(src_c / "data.bin")
        dst_e = scope / "CrossDstE"
        _, cpm = dk(base_db, "C->E cross-volume plan", ["move", caid, "--to", str(dst_e), "--scope", str(c_xd), "--scope", str(scope)])
        cpid = cpm["data"]["plan_id"]
        assert cpm["data"]["cross_volume"] is True
        dk(base_db, "C->E cross-volume apply", ["apply", "--plan", cpid, "--confirm", cpid, "--authorize", "user-cross"])
        assert sha256_file(dst_e / "data.bin") == src_c_hash_before
        dk(base_db, "C->E cross-volume verify", ["verify", "--plan", cpid])
        _, cxr = dk(base_db, "C->E cross-volume recover", ["recover", "--plan", cpid, "--confirm", cpid, "--authorize", "user-cross"])
        assert (src_c / "data.bin").exists() and sha256_file(src_c / "data.bin") == src_c_hash_before
        assert cxr["data"]["asset_id"] == caid

        # C. Real subprocess hard-kill tests at 4 stages on RELEASE binary
        print("== Release binary subprocess hard-kill scenarios ==")
        stages = ["copying", "target_placed", "source_backed_up", "before_db_commit"]
        for stage in stages:
            sdir = work / f"kill-{stage}"
            sscope = sdir / "scope"
            ssrc = sscope / "KillAsset"
            (ssrc / "nested").mkdir(parents=True)
            (ssrc / "empty-dir").mkdir()
            for i in range(6):
                (ssrc / f"file{i}.dat").write_bytes(f"kill-scenario-{stage}-payload-{i}".encode("utf-8"))
            (ssrc / "nested/deep.txt").write_text("deep-payload", encoding="utf-8")
            k_base = snapshot(ssrc)
            k_db = sdir / "db" / "deskkeeper.sqlite3"
            dk(k_db, f"[{stage}] init", ["init", "--scope", str(sscope)])
            _, ka = dk(k_db, f"[{stage}] add asset", ["add", "--name", "KillAsset", "--path", str(ssrc)])
            kid = ka["data"]["asset"]["id"]
            kdst = sscope / "KTarget"
            _, kmv = dk(k_db, f"[{stage}] move plan", ["move", kid, "--to", str(kdst)])
            kpid = kmv["data"]["plan_id"]

            pause_dir = sdir / "pause"
            pause_dir.mkdir()
            env = os.environ.copy()
            env["DK_TEST_PAUSE_AT"] = stage
            env["DK_TEST_PAUSE_DIR"] = str(pause_dir)
            argv_child = [
                str(DK), "--db", str(k_db), "--json", "apply",
                "--plan", kpid, "--confirm", kpid, "--authorize", "user-kill-test-authorization",
            ]
            proc = subprocess.Popen(argv_child, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
            ready_file = pause_dir / f"{stage}.ready.json"
            deadline = time.time() + 30
            ready = None
            while time.time() < deadline:
                if ready_file.exists():
                    try:
                        v = json.loads(ready_file.read_text(encoding="utf-8"))
                        if v.get("pid") == proc.pid:
                            ready = v
                            break
                    except Exception:
                        pass
                assert proc.poll() is None, f"child exited before pause at stage {stage}: {proc.communicate()}"
                time.sleep(0.02)
            assert ready is not None, f"never reached pause point {stage} (last stderr/stdout: {proc.communicate() if proc.poll() is not None else 'still running'})"
            # Kill ONLY this exact Popen child handle
            proc.kill()
            out, err = proc.communicate(timeout=15)
            ret = proc.returncode
            assert ret is not None and ret != 0, f"killed child should have non-zero exit code, got {ret}"

            # Reopen from separate dk processes
            dk(k_db, f"[{stage}] reopen list after kill", ["list", "--include-archived"])
            _, pinfo = dk(k_db, f"[{stage}] reopen info --plan after kill", ["info", "--plan", kpid])
            assert pinfo["data"]["plan"]["status"] == "applying"
            scene_before_audit = snapshot(sscope)
            _, aud = dk(k_db, f"[{stage}] audit after restart", ["audit"])
            assert snapshot(sscope) == scene_before_audit, "audit after kill must not alter any scene files"
            dk(k_db, f"[{stage}] audit second time (idempotent read)", ["audit"])
            assert snapshot(sscope) == scene_before_audit, "second audit must also not alter scene files"

            f_match = [f for f in aud["data"]["findings"] if f.get("plan_id") == kpid]
            assert len(f_match) == 1, f"expected 1 interrupted finding for {kpid}, got {len(f_match)}"
            fnd = f_match[0]
            facts = fnd["facts"]
            # Verify audit facts against Python independent ground truth
            assert facts["source_exists"] == ssrc.exists()
            assert facts["target_exists"] == kdst.exists()
            stage_dir = sscope / f".dk-stage-{kpid}-KTarget"
            assert facts["staging_exists"] == stage_dir.exists()
            assert facts["staging_path"] == str(stage_dir)
            bk_p = Path(facts["backup_path"])
            assert facts["backup_exists"] == bk_p.exists()
            assert fnd["manual_recovery_required"] is True and fnd["auto_cleanup_performed"] is False

            # Independent hash verification of at least one complete surviving copy
            verified_paths = [cp for cp in fnd["complete_copy_paths"] if Path(cp).exists() and snapshot(Path(cp)) == k_base]
            assert len(verified_paths) >= 1, f"no independently verified complete copy for stage {stage}"

            # Explicit human-authorized manual recovery via CLI
            _, rrv = dk(k_db, f"[{stage}] explicit authorized manual recover", [
                "recover", "--plan", kpid, "--confirm", kpid, "--authorize", "user-manual-recovery-after-kill",
            ])
            assert snapshot(ssrc) == k_base, f"original path content after recover != baseline for {stage}"
            _, after_info = dk(k_db, f"[{stage}] info asset after recover", ["info", kid])
            assert after_info["data"]["asset"]["id"] == kid
            assert after_info["data"]["asset"]["current_path"] == str(ssrc)

            # Scene files other than restored source are NOT deleted by interrupted recovery
            if stage in ("copying", "target_placed"):
                assert rrv["data"]["scene_files_deleted"] is False
            else:
                assert rrv["data"]["target_path_removed"] is False
                assert kdst.exists() and bk_p.exists(), "interrupted recovery must retain target and backup copies"

            _, post_audit = dk(k_db, f"[{stage}] post-recovery audit", ["audit"])
            still_flagged = any(f.get("plan_id") == kpid and f.get("manual_recovery_required") for f in post_audit["data"]["findings"])
            assert not still_flagged, f"recovered plan {kpid} still flagged after manual recovery"

            kill_reports.append({
                "stage": stage,
                "child_pid": ready["pid"],
                "child_exit_code": ret,
                "pause_marker_info": ready.get("info"),
                "plan_id": kpid,
                "asset_id": kid,
                "asset_id_after_recovery": after_info["data"]["asset"]["id"],
                "asset_id_preserved": after_info["data"]["asset"]["id"] == kid,
                "baseline_files_count": len([k for k in k_base if not k.startswith("DIR:")]),
                "baseline_digest": sha256_bytes(json.dumps(k_base, sort_keys=True).encode()),
                "audit_plan_status": pinfo["data"]["plan"]["status"],
                "audit_facts": facts,
                "complete_copy_paths": fnd["complete_copy_paths"],
                "independently_verified_complete_paths": verified_paths,
                "last_completed_phase": facts.get("last_completed_phase"),
                "recommended_actions": fnd.get("recommended_actions"),
                "audit_scene_unchanged": True,
                "manual_recover_exit": 0,
                "manual_recover_data": rrv["data"],
                "final_source_matches_baseline": snapshot(ssrc) == k_base,
            })

        # Unrecoverable scene on release binary (kill at target_placed, tamper both source and target)
        udir = work / "kill-unrecoverable"
        uscope = udir / "scope"
        usrc = uscope / "UAsset"
        usrc.mkdir(parents=True)
        (usrc / "keep.txt").write_text("original-baseline-content", encoding="utf-8")
        u_db = udir / "db.sqlite3"
        dk(u_db, "[unrecoverable] init", ["init", "--scope", str(uscope)])
        _, ua = dk(u_db, "[unrecoverable] add", ["add", "--name", "UAsset", "--path", str(usrc)])
        uaid = ua["data"]["asset"]["id"]
        udst = uscope / "UTarget"
        _, umv = dk(u_db, "[unrecoverable] move", ["move", uaid, "--to", str(udst)])
        upid = umv["data"]["plan_id"]
        uenv = os.environ.copy()
        uenv["DK_TEST_PAUSE_AT"] = "target_placed"
        uenv["DK_TEST_PAUSE_DIR"] = str(udir / "pause")
        uproc = subprocess.Popen(
            [str(DK), "--db", str(u_db), "--json", "apply", "--plan", upid, "--confirm", upid, "--authorize", "user-u-test"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=uenv,
        )
        uready = udir / "pause" / "target_placed.ready.json"
        t0 = time.time()
        while time.time() < t0 + 30 and not uready.exists():
            assert uproc.poll() is None
            time.sleep(0.02)
        uproc.kill()
        uproc.communicate(timeout=15)
        # Human edits source and target diverge from baseline
        (usrc / "keep.txt").write_text("user-edited-source-after-crash", encoding="utf-8")
        (udst / "keep.txt").write_text("external-changed-target", encoding="utf-8")
        u_scene_before = snapshot(uscope)
        _, ur = dk(u_db, "[unrecoverable] recover refuses unsafe recovery and preserves scene", [
            "recover", "--plan", upid, "--confirm", upid, "--authorize", "user-u-recover",
        ], expect=7)
        assert ur["error"]["details"]["manual_recovery_required"] is True
        assert snapshot(uscope) == u_scene_before
        kill_reports.append({
            "stage": "unrecoverable_both_modified_after_kill",
            "child_pid": uproc.pid,
            "child_exit_code": uproc.returncode,
            "plan_id": upid,
            "asset_id": uaid,
            "manual_recovery_required": True,
            "recover_exit_code": 7,
            "scene_preserved_byte_identical": snapshot(uscope) == u_scene_before,
        })
    finally:
        shutil.rmtree(work, ignore_errors=True)
        shutil.rmtree(c_xd, ignore_errors=True)

    passed = sum(1 for r in records if r["passed"])
    summary = {
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "total_commands": len(records),
        "passed_commands": passed,
        "failed_commands": len(records) - passed,
        "failures": failures,
        "cargo_gates": gates,
        "release_binary": str(DK),
        "release_binary_sha256": sha256_file(DK),
        "release_binary_bytes": DK.stat().st_size,
        "e_management_files_touched": "NONE (zero reads, hashes, or writes on E:\\00_Management)",
        "hard_kill_evidence": kill_reports,
    }
    (ART / "followup-acceptance.json").write_text(
        json.dumps({"summary": summary, "steps": records}, ensure_ascii=False, indent=2), encoding="utf-8"
    )

    lines = [
        "# Follow-up Release CLI Safety Execution Results",
        "",
        "Generated by `scripts/run_followup_acceptance.py` against `target/release/dk.exe`.",
        "",
        f"- Release binary SHA-256: `{summary['release_binary_sha256']}` ({summary['release_binary_bytes']} bytes)",
        f"- Recorded commands matching expected exit codes: **{passed}/{len(records)}**",
        "- Real management files: zero reads / hashes / writes (`E:\\00_Management` never touched by tests).",
        "",
        "## 1. Cargo quality gates",
        "",
        "| Gate command | Exit code | Status | Duration (s) |",
        "| --- | ---: | --- | ---: |",
    ]
    for g in gates:
        cmd_s = " ".join(g["command"])
        lines.append(f"| `{cmd_s}` | {g['exit_code']} | {'PASS' if g['passed'] else 'FAIL'} | {g['duration_s']} |")

    lines += [
        "",
        "## 2. Subprocess hard-kill scenarios (process termination via harness Popen.kill() on exact child handle, NOT power loss)",
        "",
        "| Stage | Child PID | Kill exit | Last completed phase | Audit plan status | Source exists | Target exists | Staging exists | Backup exists | Complete copies | Asset ID preserved | Scene preserved by audit | Final source matches baseline |",
        "| --- | ---: | ---: | --- | --- | --- | --- | --- | --- | ---: | --- | --- | --- |",
    ]
    for kr in kill_reports:
        if "audit_facts" in kr:
            f = kr["audit_facts"]
            lines.append(
                f"| `{kr['stage']}` | {kr['child_pid']} | {kr['child_exit_code']} | `{kr.get('last_completed_phase')}` | `{kr['audit_plan_status']}` | {f['source_exists']} | {f['target_exists']} | {f['staging_exists']} | {f['backup_exists']} | {len(kr['complete_copy_paths'])} | {kr['asset_id_preserved']} | {kr['audit_scene_unchanged']} | {kr['final_source_matches_baseline']} |"
            )
        else:
            lines.append(
                f"| `{kr['stage']}` | {kr['child_pid']} | {kr['child_exit_code']} | - | `applying` -> exit 7 manual_recovery_required | - | - | - | - | - | yes | scene byte-identical: {kr['scene_preserved_byte_identical']} | n/a (scene intentionally modified to be unrecoverable) |"
            )

    lines += [
        "",
        "## 3. Per-command exit code log (full command lines)",
        "",
        "| # | Step | Exit code | Expected | Status | Full command |",
        "| ---: | --- | ---: | ---: | --- | --- |",
    ]
    for idx, r in enumerate(records, 1):
        cmd_s = "`" + " ".join(r["command"]).replace("|", "\\|") + "`"
        env_s = ""
        if r["env_extra"]:
            env_s = " (env " + ", ".join(f"{k}={v}" for k, v in r["env_extra"].items()) + ")"
        lines.append(f"| {idx} | {r['label']}{env_s} | {r['exit_code']} | {r['expected_exit']} | {'PASS' if r['passed'] else 'FAIL'} | {cmd_s} |")

    (DOCS / "FOLLOWUP_CLI_RESULTS.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"Commands passed: {passed}/{len(records)}, failures: {failures}")
    return 0 if not failures and passed == len(records) else 1


if __name__ == "__main__":
    sys.exit(main())
