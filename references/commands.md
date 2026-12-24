# DeskKeeper 命令参考（v0.1 收尾安全版）

全局参数（位置任意）：
- `--db <PATH>`：SQLite 文件路径（优先级最高）。
- `--data-dir <DIR>`：数据目录（使用 `<DIR>\deskkeeper.sqlite3`）。
- `--json`：stdout 输出结构化 JSON 包络（成功和失败均为单个合法 JSON 对象）。

数据库查找优先级：`--db` > 环境变量 `DK_DB` > `--data-dir` > `DK_DATA_DIR` > `%LOCALAPPDATA%\DeskKeeper\deskkeeper.sqlite3`。除 `init` 外未初始化均返回退出码 12。

## JSON 包络结构

成功：`{ "ok": true, "command": "add", "exit_code": 0, "data": { } }`

失败：
```json
{
  "ok": false,
  "command": "apply",
  "exit_code": 6,
  "error": { "kind": "approval_mismatch", "message": "...", "exit_code": 6, "details": { "reason": "missing_authorization_ref", "files_touched": 0 } }
}
```

## 命令明细

### 1. `init`
`dk --db <p> --json init [--scope <允许根目录>]`
- 幂等创建数据库、表结构（`user_version=1`）、`config.toml`、`plans/` 目录和内置保护规则。
- 强烈建议传入 `--scope`（可重复）写入 `config.toml` 的 `allowed_roots`；若留空，后续文件系统迁移写入将因缺少有效 scope 被拒绝（退出码 5）。

### 2. `add`
`dk --db <p> --json add [--name <n>] [--path <p>] [--external-id <id>] [--type <t>] [--status <s>] [--scope <s>] [--risk <r>] [--evidence-level <l>] [--evidence-source <src>] [--note <t>] [--update-existing]`
- `--name`、`--path`、`--external-id` 至少提供一个。幂等命中返回 `created:false`、`deduplicated:true`，`asset.id` 不变。
- 不传 `--evidence-level` 时：路径实测存在 → `path_observed`（source=`dk`）；否则 `ai_report`（source=`external`）。

### 3. `list` / 4. `find` / 5. `info` / 6. `history`
- `list [--status <s>] [--type <t>] [--limit 500] [--offset 0] [--include-archived]`：默认排除 `archived`/`deleted`。
- `find <query> [--status <s>] [--type <t>]`：大小写不敏感匹配名称、内部 ID、`external_id`、当前或历史位置路径。
- `info [<asset_id>] [--plan <plan_id>]`：资产完整详情（含 `locations`、`operations`、`plans`、`evidence_legend`）或计划详情。
- `history [<asset_id>] [--plan <plan_id>] [--plans] [--limit 200]`：审计时间线或计划列表（`history --plans`）。

### 7. `import`
`dk --db <p> --json import [--registry <registry.json>] [--policy <policy.yaml>] [--update-existing]`
- 只读导入。`--registry` 要求 `schema_version: "1.0"`（否则退出码 10）。
- 返回源文件导入前后 SHA-256（`source_sha256_before`/`source_sha256_after`）与 `source_unchanged: true`、`created`/`deduplicated` 计数。

### 8. `scan`
`dk --db <p> --json scan --root <dir> [--depth 1] [--hash] [--type app] [--policy <policy.yaml>]`
- 扫描目录（默认深度 1），跳过并在 `skipped_reparse_points` 列出重解析点，跳过 `.dk-*` 内部目录。重复扫描按路径+卷序列号幂等。

### 9. `audit`
`dk --db <p> --json audit [--scope <dir>] [--strict] [--policy <policy.yaml>]`
- 只读检查文件系统，绝不删除或覆盖磁盘数据文件（仅向 DK 自身数据库 `operations` 写一条审计记录）。
- 对 `applying` / `failed_manual_recovery` 计划输出 `severity: "high"`、`manual_recovery_required: true`、`auto_cleanup_performed: false` 及完整事实：
  - `facts`：`source_exists`/`source_matches_baseline`、`target_exists`/`target_matches_baseline`、`staging_path`（实时有效暂存路径）/`db_staging_path`/`staging_exists`/`staging_matches_baseline`、`backup_path`/`backup_exists`/`backup_matches_baseline`、`last_completed_phase`、`db_current_path`。
  - `complete_copy_paths`：audit 当场逐文件 SHA-256 核验与计划基线一致的完整副本路径列表。
  - `recommended_actions`：按现场情况给出的人类/AI 操作建议。
- 默认退出码 0；加 `--strict` 且有 high 或 medium 发现时退出码 13。

### 10. `record`
`dk --db <p> --json record --asset <id> --action <act> [--result success|failure|partial|unknown] [--evidence-level <l>] [--evidence-source external|ai|dk] [--new-path <p>] [--status <s>] [--note <t>] [--external-ref <ref>]`
- 只记录外部操作报告（`executed_by_dk: false`），从不执行动作。提供 `--new-path` 时保留资产 ID，并记录 DK 实测的新旧路径存在性。

### 11. `export`
`dk --db <p> --json export [--format json|registry-json|csv] [--out <file>] [--status <s>]`
- 指定 `--out` 时写入文件；拒绝写入受保护管理目录或源台账文件（退出码 5，写入前纯词法检查）。
- 不指定 `--out`：`--json` 下 `data` 为导出 JSON（CSV 为 `{"csv":...}`）；不加 `--json` 时 stdout 直接输出原始 JSON/CSV。

### 12. `move`（默认仅计划）
`dk --db <p> --json move <asset_id_or_external_id> [--to <精确目标路径> | --to-dir <目标父目录>] [--scope <允许根>]... [--backup-root <备份根>]`
- 只生成计划不改数据文件。`--scope` 或配置 `allowed_roots` 必须非空，且源、目标、暂存路径、备份路径均在有效 scope 内且非保护、非重解析点、目标与备份位置不冲突；否则计划标记 `blocked` 并返回非零退出码（如 5 或 4）。
- 计划快照写入 `<data_dir>\plans\<plan_id>.json`（不可覆盖）。

### 13. `apply`
`dk --db <p> --json apply --plan <plan_id 或 JSON 文件> --confirm <plan_id> --authorize <授权依据引用> [--approval-note <说明>] [--plan-file <JSON>]`
- 同时校验 `--confirm == plan_id` 与非空 `--authorize`。缺/空 `--authorize` 退出码 6（`missing_authorization_ref`），`--confirm` 不符退出码 6（`confirm_mismatch`），均不触碰文件。
- 仅在 `status='planned'` 时可原子认领执行。认领时即把 `staging_path` 与计划 `backup_path` 写入数据库。
- 执行 staging 复制 → SHA-256 校验 → 原子落位（不覆盖）→ 原件同卷可逆移入备份（失败则撤销目标，保原件）→ 单事务更新资产当前位置（ID 不变）与 `applied` 状态。
- 失败干净回滚返回退出码 8（`rolled_back`）；回滚清理异常返回 9（`failed_manual_recovery`）。从不自动删除备份。

### 14. `verify`
- `dk --db <p> --json verify --plan <plan_id>`：
  - 仅接受 `applied`/`verified`（核验目标）或 `recovered`/`rolled_back`（核验原路径并保持其原状态名）。对 `planned`/`applying`/`failed`/`blocked`/`failed_manual_recovery` 返回退出码 6（`plan_not_in_verifiable_state`），绝不把中断计划误标 `verified`。
  - 目标哈希不符返回 7。从不自动 finalize 备份。
- `dk --db <p> --json verify --asset <id>`：验证资产当前路径并计算哈希，若有匹配的已完成迁移计划则比对基线。
- 显式清理备份（从不自动执行）：`verify --plan <id> --finalize --confirm <id> --authorize <ref>` —— 额外要求计划为 `applied`/`verified`、备份位于非空有效 scope 且非保护非重解析位置、备份 SHA-256 与基线一致；任一不满足拒绝删除。

### 15. `recover`
`dk --db <p> --json recover --plan <plan_id> --confirm <plan_id> --authorize <ref>`
- 要求 `--confirm == plan_id` 且非空 `--authorize`；要求计划有非空有效 `scope_roots` 且恢复源/目标路径通过 scope/保护/重解析检查。
- 对 `applied`/`verified` 计划：从通过哈希验证的目标或备份恢复原 `source_path` 并复验（`restore_tested`），成功后移除目标副本、保留备份；若原路径被占用返回 4；若目标与备份均不匹配基线返回 7（`manual_recovery_required: true`）并保留全部现场。
- 对中断的 `applying` 计划（人工恢复）：
  - 原路径存在且哈希匹配基线 → 原位核验通过、标记 `rolled_back`、**不删除任何现场文件**（`scene_files_deleted: false`）。
  - 原路径不存在且目标或备份有基线副本 → 恢复原路径并复验、资产 ID 不变、标记 `recovered`（`interrupted_recovery: true`），**目标/备份/暂存现场副本均保留不删**。
  - 原路径存在但哈希不符、或无完整副本 → 返回退出码 7（`manual_recovery_required: true`、`scene_preserved: true`），磁盘文件 0 改动。
- 对已 `recovered` 计划幂等返回 `already_recovered: true`。其余状态拒绝（退出码 6，`manual_recovery_required: true`）。

## 退出码表

| 码 | 含义 |
| ---: | --- |
| 0 | 成功 |
| 1 | 未归类内部/I/O 错误 |
| 2 | CLI 用法/参数错误（如缺少必填 `--confirm`） |
| 3 | 找不到资产、计划或源路径 |
| 4 | 冲突（目标已存在、暂存/备份位置已占用、恢复位置被占用等） |
| 5 | 安全/策略违规（**缺少有效 scope**、越界、保护路径、重解析点、卷根、写原台账等） |
| 6 | 授权/确认问题或状态拒绝（缺/空 `--authorize`、`--confirm` 不符、重复 apply、中断计划执行 verify/finalize） |
| 7 | 校验失败或不可安全自动恢复（源变更、SHA-256 不一致、现场无基线副本 `manual_recovery_required`） |
| 8 | apply 失败且已干净回滚（源已哈希复验完好） |
| 9 | 需人工恢复（自动回滚/清理未完全收敛） |
| 10 | 数据格式错误 |
| 11 | 数据库锁/繁忙/瞬时恢复竞争重试后仍失败 |
| 12 | 数据库未初始化 |
| 13 | `audit --strict` 检出高/中危问题 |
