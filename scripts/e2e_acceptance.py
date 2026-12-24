"""Reproducible end-to-end acceptance runner for DeskKeeper release binary.

Usage (from project root):
    python scripts/e2e_acceptance.py

Boundary note (follow-up): uses ONLY synthetic fixtures inside isolated test directories.
It never reads, hashes, or writes any real file under E:\\00_Management.

Runs:
  1. Required cargo quality gates.
  2. Full CLI workflows against target/release/dk.exe in isolated synthetic dirs.
  3. Records every command, exit code, and result to artifacts/acceptance-run.json and
     generates docs/E2E_RESULTS.md.
"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DK = ROOT / "target" / "release" / "dk.exe"
ART_DIR = ROOT / "artifacts"
DOCS_DIR = ROOT / "docs"


def sha256_file(p: Path) -> str:
    return hashlib.sha256(p.read_bytes()).hexdigest()


class Runner:
    def __init__(self) -> None:
        self.records: list[dict] = []
        self.failures: list[str] = []

    def run_cmd(
        self,
        label: str,
        argv: list[str],
        env_extra: dict[str, str] | None = None,
        expect_exit: int | None = 0,
        cwd: Path | None = None,
    ) -> tuple[subprocess.CompletedProcess, dict | None]:
        env = os.environ.copy()
        if env_extra:
            env.update(env_extra)
        t0 = time.time()
        proc = subprocess.run(
            argv,
            cwd=str(cwd or ROOT),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        dur_ms = round((time.time() - t0) * 1000, 1)
        data = None
        if "--json" in argv:
            try:
                data = json.loads(proc.stdout)
            except Exception:
                data = None
        passed = True
        if expect_exit is not None and proc.returncode != expect_exit:
            passed = False
            self.failures.append(f"{label}: expected exit {expect_exit}, got {proc.returncode}")
        if "--json" in argv and data is None:
            passed = False
            self.failures.append(f"{label}: stdout is not valid JSON")
        snippet = ""
        if data is not None:
            snippet = json.dumps(data, ensure_ascii=False)[:600]
        else:
            snippet = (proc.stdout[:400] + ("\n" + proc.stderr[:300] if proc.stderr else "")).strip()
        self.records.append(
            {
                "label": label,
                "command": argv,
                "env_extra": env_extra or {},
                "exit_code": proc.returncode,
                "expected_exit": expect_exit,
                "passed": passed,
                "duration_ms": dur_ms,
                "stdout_excerpt": snippet,
                "stderr_excerpt": proc.stderr[:300],
            }
        )
        return proc, data


def main() -> int:
    ART_DIR.mkdir(exist_ok=True)
    DOCS_DIR.mkdir(exist_ok=True)
    r = Runner()

    print("== 1. Cargo quality gates ==")
    cargo_gates = [
        ("cargo fmt --check", ["cargo", "fmt", "--check"]),
        ("cargo check", ["cargo", "check"]),
        ("cargo clippy", ["cargo", "clippy", "--all-targets", "--", "-D", "warnings"]),
        ("cargo test", ["cargo", "test"]),
        ("cargo build --release", ["cargo", "build", "--release"]),
    ]
    gate_results = []
    for label, argv in cargo_gates:
        t0 = time.time()
        p = subprocess.run(argv, cwd=str(ROOT), capture_output=True, text=True, encoding="utf-8", errors="replace")
        dur_s = round(time.time() - t0, 2)
        ok = p.returncode == 0
        r.records.append(
            {
                "label": label,
                "command": argv,
                "env_extra": {},
                "exit_code": p.returncode,
                "expected_exit": 0,
                "passed": ok,
                "duration_ms": round(dur_s * 1000, 1),
                "stdout_excerpt": p.stdout[-800:],
                "stderr_excerpt": p.stderr[-1200:],
            }
        )
        gate_results.append({"gate": label, "exit_code": p.returncode, "passed": ok, "duration_s": dur_s})
        print(f"  {label}: exit={p.returncode} ({dur_s}s)")
        if not ok:
            print(p.stderr[-3000:])
            r.failures.append(f"Gate failed: {label}")
    if not DK.exists():
        print("Release binary missing after build")
        return 1

    work_root = ROOT / ".test-work" / f"e2e-{int(time.time())}"
    work_root.mkdir(parents=True)
    user_temp = Path(os.environ["USERPROFILE"]) / "AppData" / "Local" / "Temp"
    c_xdrive = user_temp / f"dk-e2e-xdrive-{int(time.time())}"
    c_xdrive.mkdir(parents=True)

    try:
        print("== 2. Release binary CLI workflows (synthetic fixtures only) ==")
        r.run_cmd("dk --version", [str(DK), "--version"])
        r.run_cmd("dk --help", [str(DK), "--help"])

        db = str(work_root / "data" / "deskkeeper.sqlite3")
        scope = str(work_root / "scope")
        scope_p = Path(scope)
        scope_p.mkdir(parents=True)
        base_dk = [str(DK), "--db", db, "--json"]

        def dk(label: str, args: list[str], expect: int = 0, env_extra=None):
            return r.run_cmd(label, base_dk + args, env_extra=env_extra, expect_exit=expect)

        dk("list before init returns NOT_INITIALIZED (12)", ["list"], expect=12)
        dk("init creates DB and schema", ["init", "--scope", scope])
        dk("init idempotent on second run", ["init", "--scope", scope])

        app_dir = scope_p / "FixtureApp"
        (app_dir / "bin").mkdir(parents=True)
        (app_dir / "bin" / "tool.exe").write_bytes(b"FAKE-MZ-SYNTHETIC-BINARY-1234")
        (app_dir / "config.ini").write_text("key=value\n", encoding="utf-8")
        _, add_data = dk("add synthetic app", ["add", "--name", "FixtureApp", "--type", "app", "--path", str(app_dir)])
        asset_id = add_data["data"]["asset"]["id"]
        dk("duplicate add same path is idempotent", ["add", "--name", "FixtureApp", "--path", str(app_dir)])
        _, lst = dk("list JSON", ["list"])
        assert lst["data"]["count"] == 1
        _, fnd = dk("find by name", ["find", "fixtureapp"])
        assert fnd["data"]["count"] == 1
        dk("info shows locations and evidence legend", ["info", asset_id])
        dk("verify --asset computes SHA-256", ["verify", "--asset", asset_id])

        dk("record AI report claim", ["record", "--asset", asset_id, "--action", "diagnose", "--result", "unknown", "--evidence-level", "ai_report", "--evidence-source", "ai", "--note", "AI guessed healthy"])
        _, rec_launch = dk("record external app launch claim", ["record", "--asset", asset_id, "--action", "launch", "--result", "success", "--evidence-level", "app_launch_verified", "--evidence-source", "external", "--note", "External script launched app"])
        assert rec_launch["data"]["asset"]["evidence_source"] == "external"
        dk("history lists chronological records", ["history", asset_id])

        scan_root = scope_p / "PortableScan"
        (scan_root / "ToolX").mkdir(parents=True)
        (scan_root / "ToolX" / "run.exe").write_bytes(b"MZ")
        dk("scan depth 1 with hash", ["scan", "--root", str(scan_root), "--hash"])
        dk("scan idempotent second run", ["scan", "--root", str(scan_root), "--hash"])
        dk("audit read-only report", ["audit"])
        dk("export json file", ["export", "--format", "json", "--out", str(work_root / "export.json")])
        dk("export registry-json compatible file", ["export", "--format", "registry-json", "--out", str(work_root / "reg-out.json")])
        dk("export csv file", ["export", "--format", "csv", "--out", str(work_root / "out.csv")])

        # Synthetic registry.json (schema 1.0 with 8 statuses and 120 items) + synthetic policy.yaml.
        statuses = ["managed", "legacy", "protected", "pending_review", "migrated", "archived", "deleted", "recycled_observed"]
        syn_assets = [
            {
                "id": f"syn-{i:03d}",
                "path": f"E:\\SyntheticManaged\\Item{i}",
                "type": "app",
                "status": statuses[i % len(statuses)],
                "scope": "path",
                "evidence": f"Synthetic evidence {i}",
                "original_path": f"E:\\SyntheticOld\\Item{i}" if i % 4 == 0 else None,
            }
            for i in range(120)
        ]
        for a in syn_assets:
            if a["original_path"] is None:
                del a["original_path"]
        syn_reg = work_root / "synthetic-registry.json"
        syn_reg.write_text(json.dumps({
            "schema_version": "1.0", "volume_root": "E:\\", "recorded_on": "2026-12-24",
            "asset_statuses": statuses, "assets": syn_assets,
        }, ensure_ascii=False, indent=2), encoding="utf-8")
        reg_sha = sha256_file(syn_reg)
        _, imp1 = dk("import synthetic registry.json schema 1.0 (120 items)", ["import", "--registry", str(syn_reg)])
        _, imp2 = dk("re-import synthetic registry.json idempotent", ["import", "--registry", str(syn_reg)])
        assert imp1["data"]["registry"]["created"] == 120
        assert imp1["data"]["registry"]["source_unchanged"] is True
        assert imp2["data"]["registry"]["created"] == 0 and imp2["data"]["registry"]["deduplicated"] == 120
        assert sha256_file(syn_reg) == reg_sha
        syn_pol = work_root / "synthetic-policy.yaml"
        syn_pol.write_text("protected_paths:\n" + "".join(
            f"  - path: C:\\SynthProtected-{i}\n    risk: R3\n    recursive: true\n    reason: synthetic {i}\n" for i in range(14)
        ) + "system_managed_roots:\n  - D:\\SynthSysRoot\n", encoding="utf-8")
        pol_sha = sha256_file(syn_pol)
        dk("import synthetic policy.yaml protected rules", ["import", "--policy", str(syn_pol)])
        assert sha256_file(syn_pol) == pol_sha
        _, exp_reg = dk("export --format registry-json to stdout (--json envelope)", ["export", "--format", "registry-json"])
        assert exp_reg["data"]["schema_version"] == "1.0"
        dk("refuse export --out overwriting source registry.json", ["export", "--format", "registry-json", "--out", str(syn_reg)], expect=5)
        assert sha256_file(syn_reg) == reg_sha

        # Plan-only and apply/verify/recover lifecycle
        m_src = scope_p / "MigrateSrc"
        m_src.mkdir()
        for i in range(5):
            (m_src / f"f{i}.txt").write_text(f"payload-{i}", encoding="utf-8")
        _, m_add = dk("add asset for migration", ["add", "--name", "MigApp", "--path", str(m_src)])
        mig_id = m_add["data"]["asset"]["id"]
        m_dst = scope_p / "MigrateDst"
        _, mv = dk("move generates plan only (no disk change)", ["move", mig_id, "--to", str(m_dst), "--scope", scope])
        plan_id = mv["data"]["plan_id"]
        assert not m_dst.exists() and m_src.exists()
        dk("apply without --confirm fails usage (2)", ["apply", "--plan", plan_id], expect=2)
        dk("apply wrong --confirm fails approval (6)", ["apply", "--plan", plan_id, "--confirm", "bad-confirm", "--authorize", "user-e2e"], expect=6)
        dk("apply without --authorize fails approval (6) despite --confirm", ["apply", "--plan", plan_id, "--confirm", plan_id], expect=6)
        dk("apply with confirm and explicit --authorize", ["apply", "--plan", plan_id, "--confirm", plan_id, "--authorize", "user-e2e-approval-1", "--approval-note", "e2e authorized"])
        assert m_dst.exists()
        dk("second apply on same plan rejected (6)", ["apply", "--plan", plan_id, "--confirm", plan_id, "--authorize", "user-e2e-approval-1"], expect=6)
        _, v_plan = dk("verify plan SHA-256 checksums (never auto-finalizes)", ["verify", "--plan", plan_id])
        assert v_plan["data"]["evidence_level"] == "checksum_verified" and v_plan["data"]["backup_retained_for_rollback"]
        dk("recover without --authorize refused (6)", ["recover", "--plan", plan_id, "--confirm", plan_id], expect=6)
        _, rec_ok = dk("recover restores original path and verifies hashes", ["recover", "--plan", plan_id, "--confirm", plan_id, "--authorize", "user-e2e-recover"])
        assert rec_ok["data"]["evidence_level"] == "restore_tested"
        assert m_src.exists()

        cf_dst = scope_p / "ConflictDst"
        _, c_plan = dk("plan move for late conflict test", ["move", mig_id, "--to", str(cf_dst), "--scope", scope])
        cpid = c_plan["data"]["plan_id"]
        cf_dst.mkdir()
        (cf_dst / "occupant.txt").write_text("keep occupant", encoding="utf-8")
        dk("apply blocked on late target conflict (4), occupant kept", ["apply", "--plan", cpid, "--confirm", cpid, "--authorize", "user-e2e"], expect=4)
        shutil.rmtree(cf_dst)
        _, ch_plan = dk("plan move before source edit", ["move", mig_id, "--to", str(scope_p / "ChangedDst"), "--scope", scope])
        chpid = ch_plan["data"]["plan_id"]
        (m_src / "f1.txt").write_text("EDIT AFTER PLAN", encoding="utf-8")
        dk("apply rejects changed source (7) preserving edits", ["apply", "--plan", chpid, "--confirm", chpid, "--authorize", "user-e2e"], expect=7)
        (m_src / "f1.txt").write_text("payload-1", encoding="utf-8")

        for mode_label, env_kv in [
            ("injected partial copy after 2 files rolls back cleanly", {"DK_TEST_FAIL_COPY_AFTER": "2"}),
            ("injected checksum corruption rolls back cleanly", {"DK_TEST_CORRUPT_TARGET": "1"}),
        ]:
            tgt = scope_p / f"FailDst-{abs(hash(mode_label)) % 10000}"
            _, fp = dk(f"plan for {mode_label}", ["move", mig_id, "--to", str(tgt), "--scope", scope])
            fpid = fp["data"]["plan_id"]
            dk(mode_label, ["apply", "--plan", fpid, "--confirm", fpid, "--authorize", "user-e2e"], expect=8, env_extra=env_kv)
            assert not tgt.exists(), f"{mode_label}: target must be cleaned up"
            assert m_src.exists(), f"{mode_label}: source must remain intact"

        dk("out-of-scope target rejected (5)", ["move", mig_id, "--to", str(work_root / "outside-scope"), "--scope", scope], expect=5)
        protected_fixture = scope_p / "ProtectedZone"
        protected_fixture.mkdir()
        pol_prot = work_root / "protected-zone.yaml"
        pol_prot.write_text(f"protected_paths:\n  - path: {protected_fixture}\n    recursive: true\n", encoding="utf-8")
        dk("import synthetic protected zone rule", ["import", "--policy", str(pol_prot)])
        dk("protected path target rejected (5)", ["move", mig_id, "--to", str(protected_fixture / "Sub")], expect=5)

        real_target = scope_p / "junction-target"
        real_target.mkdir()
        (real_target / "keep.txt").write_text("safe", encoding="utf-8")
        junc = m_src / "junction-inside"
        mk = subprocess.run(["cmd", "/c", "mklink", "/J", str(junc), str(real_target)], capture_output=True)
        assert mk.returncode == 0, "mklink /J should succeed"
        try:
            dk("junction/reparse point inside source rejected (5)", ["move", mig_id, "--to", str(scope_p / "JuncDst"), "--scope", scope], expect=5)
        finally:
            subprocess.run(["cmd", "/c", "rmdir", str(junc)], check=True)
        assert (real_target / "keep.txt").exists()

        # Cross-drive C <-> E isolated fixtures on release binary (scoped to both C and E test dirs)
        src_c = c_xdrive / "XDriveSrcC"
        src_c.mkdir()
        for i in range(4):
            (src_c / f"c{i}.bin").write_bytes(os.urandom(256))
        _, cx_add = dk("add C: cross-drive fixture", ["add", "--name", "CrossC", "--path", str(src_c)])
        cx_id = cx_add["data"]["asset"]["id"]
        dst_e = work_root / "xdrive-dst" / "OnE"
        _, cx_plan = dk("cross-volume C->E plan", ["move", cx_id, "--to", str(dst_e), "--scope", str(c_xdrive), "--scope", str(work_root)])
        assert cx_plan["data"]["cross_volume"] is True
        cx_pid = cx_plan["data"]["plan_id"]
        dk("cross-volume C->E apply", ["apply", "--plan", cx_pid, "--confirm", cx_pid, "--authorize", "user-e2e-cross"])
        dk("cross-volume C->E verify", ["verify", "--plan", cx_pid])
        dk("cross-volume C->E recover back to C:", ["recover", "--plan", cx_pid, "--confirm", cx_pid, "--authorize", "user-e2e-cross"])
        assert src_c.exists() and (src_c / "c0.bin").exists()
    finally:
        shutil.rmtree(work_root, ignore_errors=True)
        shutil.rmtree(c_xdrive, ignore_errors=True)

    summary = {
        "total_steps": len(r.records),
        "passed_steps": sum(1 for x in r.records if x["passed"]),
        "failed_steps": sum(1 for x in r.failures) + sum(1 for x in r.records if not x["passed"]),
        "cargo_gates": gate_results,
        "management_files_accessed": "NONE (synthetic fixtures only; zero reads/writes/hashes on E:\\00_Management)",
        "failures": r.failures,
        "release_binary": str(DK),
        "release_binary_sha256": sha256_file(DK),
        "release_binary_bytes": DK.stat().st_size,
    }
    out_doc = {
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "summary": summary,
        "steps": r.records,
    }
    (ART_DIR / "acceptance-run.json").write_text(
        json.dumps(out_doc, ensure_ascii=False, indent=2), encoding="utf-8"
    )

    lines = [
        "# E2E Automated Execution Results (generated by scripts/e2e_acceptance.py)",
        "",
        f"- Release binary: `{DK}` ({summary['release_binary_bytes']} bytes, SHA-256 `{summary['release_binary_sha256']}`)",
        f"- Steps: {summary['passed_steps']}/{summary['total_steps']} matched expected exit codes.",
        "- Management files policy: no real `E:\\00_Management` file was read, hashed, or written by tests.",
        "",
        "| Step | Command | Exit code | Expected | Status |",
        "| --- | --- | ---: | ---: | --- |",
    ]
    for rec in r.records:
        cmd_str = "`" + " ".join(rec["command"])[:160].replace("|", "\\|") + "`"
        status = "PASS" if rec["passed"] else "FAIL"
        lines.append(f"| {rec['label']} | {cmd_str} | {rec['exit_code']} | {rec['expected_exit']} | {status} |")

    (DOCS_DIR / "E2E_RESULTS.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(json.dumps(summary["cargo_gates"], indent=2))
    print(f"E2E steps passed: {summary['passed_steps']}/{summary['total_steps']}; failures: {r.failures}")
    return 0 if not r.failures and summary["passed_steps"] == summary["total_steps"] else 1


if __name__ == "__main__":
    sys.exit(main())
