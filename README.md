# DeskKeeper (dk) v0.1

Windows 本地资产管理与受控迁移 CLI，面向 AI Agent 调用，也可直接由人使用。

- **可执行文件**：`target\release\dk.exe`（Windows x86_64 单文件可执行程序，约 5.2 MB）
- **数据存储**：独立 SQLite 数据库（WAL 模式，`user_version=1` schema 迁移，`busy_timeout` + 事务重试与 `BEGIN IMMEDIATE` 并发保护）
- **定位边界**：不做 GUI、MCP、服务器或后台常驻服务；不内置 AI；不自动卸载软件；不修改 PATH / 注册表 / 系统设置；不覆盖、不删除原件；不改写用户选定管理目录中的任何现有管理文件。
- **验收状态**：公开源码预览版；开发方报告 78 条安全验收命令通过。公开前在隔离合成夹具独立复跑 26/26 项 Rust 测试（含 C/E 双卷与进程强杀）、fmt/check/clippy/release build 均通过。另提供盘符登记/每日只读观测脚本，在合成卷夹具与隔离临时库上独立复跑 32 项断言通过（含盘符重用和身份缺失保护）。实际 CI、不同设备兼容性与真实软件迁移仍需独立核对。请先用隔离测试文件试用。

---

**Unravel B1 实验：** [只读导出摘要 CLI](experiments/unravel-report/) · 独立 Linux/WSL 候选，使用已有 JSON 导出，不改 `dk.exe`、数据库或资产。

---

## 1. 编译与运行环境

### 构建

```powershell
git clone https://github.com/unraveltao/DeskKeeper.git
cd DeskKeeper
rustup toolchain install stable-x86_64-pc-windows-gnu --profile minimal --component rustfmt --component clippy
rustup override set stable-x86_64-pc-windows-gnu
python scripts/build_winsqlite3_import.py
cargo fmt --check
cargo check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

### SQLite 链接说明（重要）

当前支持的 Rust 工具链为 `x86_64-pc-windows-gnu`。使用系统 SQLite 导入库，无需独立 C 编译器。为保证 `cargo build --release` 开箱可编、且 `dk.exe` 保持单文件便携：

- `dk.exe` 动态链接 **Windows 10/11 系统自带** 的 `C:\Windows\System32\winsqlite3.dll`（支持 WAL / IMMEDIATE 事务），**无需随附 sqlite3.dll**。
- 项目 `vendor\sqlite-lib\libwinsqlite3.a` 与 `libsqlite3.a` 是用 rustup 自带 `dlltool.exe` 从 `winsqlite3.dll` 导出生成的导入库（内部 DLL 描述符指向 `winsqlite3.dll`）。
- `.cargo/config.toml` 的 `[env]` 段（仅项目构建生效，不修改系统环境或 PATH）将 `SQLITE3_LIB_DIR` 指向该目录。
- 首次构建及重新生成导入库：`python scripts/build_winsqlite3_import.py`。
- 运行时依赖仅为 Windows 10/11 系统 DLL（含 `winsqlite3.dll`）。若脱离本机目录运行，将 `dk.exe` 单文件复制到任意位置即可。

---

## 2. 数据库路径与配置优先级

1. 命令行 `--db <PATH>`（SQLite 文件全路径）
2. 环境变量 `DK_DB`
3. 命令行 `--data-dir <DIR>`（使用 `<DIR>\deskkeeper.sqlite3`）
4. 环境变量 `DK_DATA_DIR`
5. 默认 `%LOCALAPPDATA%\DeskKeeper\deskkeeper.sqlite3`

除 `dk init` 外，**所有命令在数据库未初始化或 schema 缺失时返回退出码 12，绝不自动创建数据库**。

`dk init` 生成内容：
- SQLite 数据库（WAL、外键、`user_version=1`）与内置保护规则（`C:\Windows`、`C:\Program Files`、`C:\Program Files (x86)`、当前兼容内置保护路径 `E:\00_Management`）；
- 同目录 `config.toml`（TOML 配置：`version`、`allowed_roots`、`built_in_protection`；可用 `--scope` 预写入允许迁移的范围根）；
- `plans\` 目录（存放不可变计划 JSON 快照）。

建议 AI / 脚本调用始终显式传 `--db <专用库路径>` 与 `--json`，避免误用默认用户数据库。

---

## 3. 资产身份、路径与去重（幂等）

资产身份与路径分离：

- `assets.id`：内部稳定 ID（`asset-<hex16>`），迁移、`record --new-path` 外部路径变更、`recover` 恢复全程不变。
- `external_id`：外部系统 ID（例如 `registry.json` 中的 `"id"`）。
- `dedup_key`（UNIQUE）：
  - 有 `external_id`：`ext:<scope>:<external_id>:vol<volume_serial>`（registry 导入 scope 为 `registry`，不同卷序列号不混淆）。
  - 无 `external_id` 有路径：`path:vol<volume_serial>:<小写规范化绝对路径>`（Windows 路径大小写不敏感，保留词法规范化，不解析联接点）。
  - 两者皆无：新生成 UUID（每次新建）。
- 卷序列号通过 Win32 `GetVolumeInformationW` 获取。因此相同盘符与路径字符串若来自不同卷（例如换了一块挂载为 E: 的盘）不会混淆。
- `locations` 表记录全部位置历史（`current`、`moved_from`、`original`、`prior`），`is_current=1` 为当前位置；`original_path` / `prior_paths` 在导入时原样保留，且可通过 `find` 检索。

重复导入幂等：重复 `import --registry` 或重复 `add` 命中已有 `dedup_key` 时返回 `created: false` / `deduplicated: true`，不新建资产。默认不覆盖原资产可变字段；如需用最新导入内容更新，传 `--update-existing`。

---

## 4. 证据层级模型

证据分两个正交维度：**层级 `evidence_level`** 与 **来源 `evidence_source`**（`dk` = DeskKeeper 亲自实测，`external` = 外部工具报告，`ai` = AI 文字报告）。

| `evidence_level` | 含义 | 典型产生方式 |
| --- | --- | --- |
| `ai_report` | AI 报告或外部文字声明，DK 未独立核验 | `import registry.json`（原台账描述性 `evidence` 字段）、`add` 路径不存在时、`record` 默认级别 |
| `path_observed` | DK 实测路径存在 / 元数据 | `add` 路径实测存在、`scan` |
| `checksum_verified` | DK 实测全部文件 SHA-256 与基线一致 | `move` 基线、`apply` 目标验证、`verify` |
| `restore_tested` | DK 实际执行恢复/回退到原路径并复验 SHA-256 | `recover` 成功 |
| `app_launch_verified` | 应用实际启动验证 | `record --evidence-level app_launch_verified`（DK 自身从不启动应用；此时看 `evidence_source` 判断是外部声明还是实测） |

`record` 命令只在数据库记录外部操作报告，**从不执行 install/uninstall/launch/migrate 动作**。其输出包含 `executed_by_dk: false` 与独立的 `dk_independent_observation`（DK 当时实测的新旧路径是否存在）。当外部报告 `app_launch_verified` 时，`asset.evidence_level` 记录该层级，同时 `asset.evidence_source` 如实标记为 `external` 或 `ai`，不会冒充 DK 实测。

---

## 5. 现有 E 盘管理台账兼容（只读，不改写原文件）

- `dk import --registry <registry.json>`：兼容 `schema_version = "1.0"`、`assets[]`（`id, path, type, status, scope, evidence, original_path, migration_id, risk, prior_paths, recycle_entry` 等）。原始整条 JSON 存入 `extra_json.original_record`，原始状态字符串原样保留（兼容 `asset_statuses` 全部 8 个状态及其他非空字符串），历史路径写入 `locations`。导入前后对源文件计算 SHA-256 并断言相等，输出 `source_unchanged: true`。
- `dk import --policy <policy.yaml>`：导入 `protected_paths`（含 `mode/risk/reason/recursive`）、`system_managed_roots` 为受保护规则，并将 `compatibility_junctions` 的联接路径注册为受保护规则（防止被当作普通目标覆盖）。只读解析，绝不回写 YAML。
- `dk export --format registry-json`：输出与 `registry.json` schema 1.0 兼容的 JSON（含 `schema_version`、`volume_root`、`recorded_on`、`asset_statuses`、`assets[]`，每条含 `id/path/type/status/scope/evidence` 及 `dk_id/prior_paths/evidence_level/volume_serial` 等增强字段）。
- **硬保护**：`export --out` 若指向当前内置保护目录 `E:\00_Management` 内任意路径或任何已导入源 `registry.json` 路径，直接拒绝并返回退出码 5（exit 5），不会写入任何字节。

---

## 6. 迁移、授权与恢复安全模型

### 6.1 `move`（默认只生成计划）

```powershell
dk --db D:\my-dk\deskkeeper.sqlite3 --json move <asset_id> --to <精确目标路径> [--scope <允许根>] [--backup-root <备份目录>]
# 或放入目标父目录（目标完整路径 = <dir>\<源名称>，仍必须不存在）：
dk --db ... move <asset_id> --to-dir <目录>
```

- 绝不改动源与目标文件；对源树计算全量 SHA-256 基线清单（文件相对路径、大小、SHA-256、空目录集合、根摘要 `root_sha256`）。
- 预检失败（冲突、越界、受保护、重解析点等）时仍写入 `status = "blocked"` 计划供审计，并返回对应非零退出码（如 4 或 5），`apply` 对该计划也会拒绝。
- 预检通过时返回 `status = "planned"`、`plan_id`（`mig-<hex16>`）与 `apply_hint`，计划 JSON 以 `create_new` 方式写入 `<data_dir>\plans\<plan_id>.json`（不可变快照，永不覆盖）。

### 6.2 预检与 Apply 时二次复核（TOCTOU 防护）

`move` 与 `apply` 都会检查（`apply` 使用计划内保存的 `scope_roots` 与实时数据库策略重新计算）：
1. 源必须存在且不是重解析点（symlink / junction，`FILE_ATTRIBUTE_REPARSE_POINT = 0x400`）；源的所有祖先目录至卷根均不得为重解析点；源目录树内部任何位置也不得包含重解析点（绝不跟随、绝不复制链接）。
2. 目标及其现存祖先链不得有重解析点；目标卷必须存在且可用。
3. 禁止盘相对路径（如 `E:foo`）、卷根本身（`E:\`）、`$RECYCLE.BIN` / `System Volume Information`。
4. 禁止受保护路径（内置 + `policy.yaml` 导入规则）以及包含受保护子路径的源目录整体迁移。
5. 禁止目标位于源内部、目标为源祖先、源与目标相同。
6. **绝不覆盖**：目标路径在计划时已存在返回冲突（退出码 4）；若目标在 `move` 之后才出现，`apply` 同样拒绝并保证占用者内容不被改动。复制阶段所有文件均用 `OpenOptions::create_new(true)` 创建。
7. **无有效范围默认拒绝写入**：`scope_roots` 取自 `move --scope`（可重复）或 `config.toml` 的 `allowed_roots`。若为空，所有文件系统写入类迁移操作（`move` 预检、`apply`、`recover`、`verify --finalize`）一律拒绝（退出码 5，`reason: missing_effective_scope`）。非空时，源、目标、暂存目录 `staging`、备份路径 `backup_dest` 都必须是某个范围根的**严格子路径**，且不能是重解析点或位于受保护路径内；`--backup-root` 自定义路径同样受此约束，越界或经 Junction 导出到范围外直接拒绝（退出码 5）。
8. **授权与确认分离（`--confirm` 不能代替用户授权）**：
   - `apply` 必须同时提供 `--confirm <严格等于 plan_id>` **和** 非空 `--authorize <授权依据引用>`（例如用户审批消息/任务轮次引用 `user-task-...`）。缺少或空白 `--authorize` 返回退出码 6（`reason: missing_authorization_ref`，`files_touched: 0`）。
   - `--confirm` 仅作机械计划绑定，**永远不能**豁免空 scope、越界、保护路径、重解析点、源变更或哈希不符检查。
   - `recover` 与 `verify --finalize` 同样强制要求非空 `--authorize` 与匹配的 `--confirm`。

### 6.3 Apply 生命周期（`copy -> verify -> 可逆清理`）

1. 原子并发认领：`BEGIN IMMEDIATE` 事务内检查 `status='planned'` 并 `UPDATE ... WHERE status='planned'`，使并发重复 `apply` 只有一个进程能进入执行。**认领事务中预先写入 `staging_path` 和计划备份路径 `backup_path` 到数据库**，保证进程在任何后续文件步骤被强杀时，数据库重启后仍能知道精确的暂存与备份位置。
2. 重算源清单并与计划基线比对：不一致则标记 `failed`、退出码 7（`source_changed`），**不触碰源文件（保留用户计划后的修改）**。
3. 复制到目标同卷兄弟暂存目录 `<target_parent>\.dk-stage-<plan_id>-<name>`。
4. 对暂存副本重算 SHA-256 清单并逐项比对基线。
5. 原子重命名（`fs::rename`）暂存目录到目标路径（目标已存在则重命名失败，绝不覆盖）。
6. **可逆清理原件**：将原源路径 `fs::rename` 到**源所在卷**的 `<source_parent>\.dk-backup\<plan_id>\<源名称>`（或 `--backup-root` 指定处）。因为备份位于源同卷，即使跨卷 C→E 迁移，原件备份也是原子同卷改名，不经过跨卷删除！若改名失败，走“复制到备份 → SHA-256 校验一致 → 才移除原位置”的安全回退，且失败时清理不完整备份。
7. 若原件备份失败：自动撤销目标放置（把目标移回暂存并清除），保证原源仍在原处且字节未变。
8. 在同一 SQLite 事务中更新资产 `current_path` 为新目标（资产 ID 不变）、更新 `plans.status='applied'`、写入 `apply_success` 审计记录（`evidence_level=checksum_verified`, `evidence_source=dk`）。

**失败与回滚语义**：
- 复制阶段故障（含故障注入）、暂存 SHA-256 不一致、原子放置失败：清理仅属于本计划的暂存目录 → 复验源基线哈希 → `plans.status='rolled_back'` → 写 `apply_rolled_back` 审计 → **退出码 8**。原文件和占用者均不受损。
- 若清理自身失败或回滚后源哈希不再匹配：`plans.status='failed_manual_recovery'` → **退出码 9**（`manual_recovery_required`），返回现场路径，绝不继续删除文件。`dk audit` 会将 `applying`（异常中断残留）和 `failed_manual_recovery` 以 `high` 严重度列出，DK 永不自动清理这些现场。
- 成功 `apply` 后原件保留在备份目录，`verify` 默认也保留备份（**DK 从不自动 finalize / 自动删除真实备份**）。仅当显式传入 `verify --plan <id> --finalize --confirm <id> --authorize <ref>`，且计划处于 `applied`/`verified`、备份位于有效 scope 且非保护非重解析位置、备份哈希与基线一致时才移除备份；备份哈希被改动则拒绝删除并返回退出码 7。

### 6.4 `verify` 与 `recover`

- `dk verify --plan <id>`：只允许核验 `applied`/`verified`（复验目标）及已终结的 `recovered`/`rolled_back`（复验原路径，且保持其原状态名不变）。对 `planned`/`applying`/`failed`/`blocked`/`failed_manual_recovery` 状态一律返回退出码 6（`reason: plan_not_in_verifiable_state`），**绝不会把中断的 `applying` 计划误标为 `verified`**。若目标缺失或被篡改返回退出码 7 且保留备份。
- `dk verify --asset <id>`：验证资产当前路径存在并计算 SHA-256；若存在匹配的 `applied/verified` 迁移计划，额外比对基线。
- `dk recover --plan <id> --confirm <id> --authorize <ref>`（正常完成计划）：
  - 若原 `source_path` 已被其他文件占用 → 退出码 4，不覆盖任何一方。
  - 选取与基线一致的**目标**或**备份**（目标在两阶段间被篡改而备份完好时自动回退用已验证备份）作为数据源 → 复制到 `.dk-recover-<plan_id>` 暂存 → 校验 SHA-256 → 原子改名为原 `source_path` → **在原路径再次校验 SHA-256** → 成功后移除目标副本（备份副本仍保留）→ 资产当前路径改回原路径、计划 `status='recovered'`、`evidence_level='restore_tested'`。资产 ID 不变。
  - 若目标与备份**都**不匹配基线：返回退出码 7，明确 `manual_recovery_required: true`、`scene_preserved: true`，磁盘现场逐字节不动。
- **中断（`applying` 状态）计划的人工恢复**（例如子进程被强杀重启后）：
  - 先运行 `dk audit`：输出 `manual_recovery_required: true` 的 `high` 发现，包含实测的 `source_exists`/`target_exists`/`staging_exists`/`backup_exists`、各自是否匹配基线（`source_matches_baseline` 等）、`last_completed_phase`、经现场哈希复验的 `complete_copy_paths`（至少一份完整数据位置）以及 `recommended_actions`。`audit` 本身只读磁盘文件，绝不删除或覆盖现场任何文件。
  - 经人工审查确认后执行显式授权 `recover --authorize <ref>`：
    - 若原件仍在原路径且哈希匹配基线：原位核验通过，计划标记 `rolled_back`，**不删除**暂存/目标等残留（`scene_files_deleted: false`，残留路径在 `other_surviving_paths_retained` 列出供人工后续清理）。
    - 若原路径缺失且目标或备份有完整匹配副本：恢复到原路径并复验哈希（`restore_tested`）、资产 ID 不变，**不删除**目标、备份或暂存副本（`target_path_removed: false`）。
    - 若原件存在但哈希被改动、或没有任何完整副本：返回退出码 7，`manual_recovery_required: true`，完整保留现场。

### 6.5 测试专用钩子（仅测试 harness 使用，正常调用请勿设置）

- 故障注入：`DK_TEST_FAIL_COPY_AFTER=<N>`（复制第 N 个文件后注入失败）、`DK_TEST_CORRUPT_TARGET=1`（污染暂存副本触发哈希回滚）。
- 确定性暂停点（用于真实子进程强杀测试）：同时设置 `DK_TEST_PAUSE_AT=<阶段>` 与 `DK_TEST_PAUSE_DIR=<目录>`。支持阶段：`copying`（暂存复制中）、`target_placed`（目标放置后、原件备份前）、`source_backed_up`（原件移入备份后）、`before_db_commit`（最终 DB 事务提交前）。进程在到达该点时原子写入 `<stage>.ready.json`（含自身 PID）并最多等待 60 秒或 `.release` 文件出现。测试 harness 仅对自己 `spawn`/`Popen` 的对应子进程句柄调用 `kill()`（绝不按进程名杀进程）。**这是进程异常退出测试，不是物理断电实测。**

### 6.6 元数据与真实软件迁移边界（非 checksum 验收，v0.1 不自动处理）

以下对象**均不属于 `checksum_verified` 验收范围**，v0.1 的复制与校验**不包含、不自动迁移、也不自动修改**它们：
- **NTFS ACL（访问控制权限/属主）与文件时间戳、只读属性**：仅保证普通文件字节内容与相对目录布局（含空目录）一致。
- **NTFS ADS（备用数据流）**：仅复制文件主数据流，不复制备用数据流。
- **硬链接**：硬链接关系不保留，会被复制为彼此独立的普通文件。
- **注册表**（含软件卸载项、文件关联、COM 注册等）、**Windows 服务**、**计划任务**、**PATH 与环境变量**、**快捷方式（`.lnk` 指向目标与热键等）**：全部不迁移、不修改；因此软件/运行时跨路径或跨盘后，这些外部联动很可能仍指向旧路径，需用户另行核实与授权处理。
- **应用启动与运行功能**：`verify` 通过绝不等于应用可以正常启动。只有实际启动验证并注明来源（`evidence_source`）的证据才属于 `app_launch_verified` 层级。

---

## 7. 命令清单与主要参数

| 命令 | 说明 |
| --- | --- |
| `init [--scope <dir>]` | 初始化数据库、schema、TOML 配置与内置保护规则（幂等） |
| `add [--name] [--path] [--external-id] [--type] [--status] [--scope] [--risk] [--evidence-level] [--evidence-source] [--note] [--update-existing]` | 登记资产（幂等去重） |
| `list [--status] [--type] [--limit] [--offset] [--include-archived]` | 列出资产（默认不含 archived/deleted） |
| `find <query> [--status] [--type]` | 按名称、ID、外部 ID、当前或历史路径模糊查找 |
| `info [<ident>] [--plan <id>]` | 资产完整详情（位置、操作、计划、证据图例）或计划详情 |
| `history [<ident>] [--plan <id>] [--plans] [--limit]` | 审计/操作历史或最近计划列表 |
| `import [--registry <json>] [--policy <yaml>] [--update-existing]` | 只读兼容导入台账与策略（源文件 SHA-256 不变） |
| `scan --root <dir> [--depth 1] [--hash] [--type app] [--policy <yaml>]` | 目录扫描登记（跳过并记录重解析点；默认不索引 `.dk-*` 内部目录） |
| `audit [--scope <dir>] [--strict] [--policy <yaml>]` | 只读体检（路径缺失、重解析点、重复路径、仅 AI 证据、中断计划等）；`--strict` 有高/中危发现时退出码 13 |
| `record --asset <id> --action <act> [--result] [--evidence-level] [--evidence-source] [--new-path] [--status] [--note] [--external-ref]` | 登记外部操作报告（不执行动作） |
| `export [--format json\|registry-json\|csv] [--out <file>] [--status]` | 导出（`registry-json` 兼容 E 盘格式；拒绝写原台账） |
| `move <asset> [--to <p> \| --to-dir <d>] [--scope <dir>] [--backup-root <dir>]` | 仅生成迁移计划 |
| `apply --plan <id> --confirm <id> --authorize <ref> [--approval-note <t>] [--plan-file <json>]` | 执行明确授权且具非空 scope 的计划 |
| `verify [--plan <id> \| --asset <id>] [--finalize --confirm <id> --authorize <ref>]` | 校验结果完整性（从不自动 finalize） |
| `recover --plan <id> --confirm <id> --authorize <ref>` | 恢复原件到原始路径并复验（支持已执行或中断 `applying` 计划的安全人工恢复） |

---

## 8. JSON 输出与稳定退出码

传 `--json` 时，**成功和失败都向 stdout 输出单个合法 JSON 对象**：

- 成功：`{"ok": true, "command": "<name>", "exit_code": 0, "data": {...}}`
- 失败：`{"ok": false, "command": "<name>", "exit_code": <N>, "error": {"kind": "<snake_case>", "message": "...", "exit_code": <N>, "details": {...}}}`

| 退出码 | 含义 |
| ---: | --- |
| 0 | 成功 |
| 1 | 内部/一般 I/O 错误（未归类） |
| 2 | CLI 参数或用法错误（含缺少 `--confirm`、JSON 模式校验错误） |
| 3 | 未找到资产、计划或源路径（`not_found`） |
| 4 | 冲突（目标已存在、恢复时原路径被占用、外部 ID 歧义） |
| 5 | 策略/安全违规（无有效 scope 写入、越界、受保护路径、重解析点、卷根、目标在源内、写原台账、盘相对路径） |
| 6 | 授权/确认不匹配或计划状态不允许执行（如缺少/空白 `--authorize`、`--confirm` 不等于 plan_id、重复 apply、对中断计划执行 verify/finalize 或状态不允许的 recover） |
| 7 | 校验不一致（源在计划后变更 `source_changed`、SHA-256 不匹配、目标缺失、恢复现场无可信完整副本 `manual_recovery_required`） |
| 8 | `apply` 执行失败但已干净回滚，原件经哈希复验完好（`rolled_back`） |
| 9 | 需人工介入恢复（清理/回滚未完全收敛，`failed_manual_recovery`），现场位置保留并报告 |
| 10 | 格式错误（JSON/YAML/TOML 解析失败、不支持的 registry schema_version） |
| 11 | 数据库繁忙/锁或瞬时恢复冲突经重试仍未完成 |
| 12 | 数据库未初始化或 schema 版本为 0（需先运行 `dk init`） |
| 13 | `audit --strict` 检出高或中危问题（其余情况 audit 正常返回 0 并在报告中给出 findings） |

---

## 9. 测试与可复现验收

```powershell
# Rust 单元 + 进程级集成测试（含 C<->E 跨卷隔离测试、并发、回滚、重解析点、真实子进程四阶段强杀测试）
cargo test

# 常规端到端验收脚本：跑 5 个 cargo 门禁 + 57 步 release dk.exe CLI 实测（纯合成数据）
python scripts/e2e_acceptance.py

# 收尾专项安全验收脚本：5 个 cargo 门禁 + 78 步 release CLI 安全测试 + 5 组真实子进程强杀场景
python scripts/run_followup_acceptance.py
```

测试边界（收尾更新后）：
- **全部测试只使用合成 fixture 与隔离 SQLite**；不读取、不哈希、不覆盖、也不测试写入任何用户管理目录中的真实文件。原台账兼容性通过按其 schema 1.0 / `asset_statuses` 格式构造的批量合成副本测试。
- 集成测试在项目 `.test-work\` 下创建临时目录并在结束自动删除；跨盘测试仅创建独立命名的 C: 用户临时目录与项目内 `.xdrive-test\` 子目录并在结束时清理。
- 本地验收脚本生成运行证据（含本机路径，不纳入 Git）。完整跨卷实验要求项目位于 E:、用户临时目录位于 C:，且为不同实际卷；单卷主机不得声称已验证跨卷迁移。CI 显式排除两个双卷硬件依赖测试，保留其他回归。

---

## 10. 第三方项目与依赖许可证核查摘要

详见 `LICENSE-REVIEW.md` 与 `docs/cargo-dependencies-licenses.json`（`cargo metadata` 实际生成）。

- 核查的 4 个候选项目：FilePilot AI（MIT，Python/PySide6）、AppList（MIT，Python/PowerShell）、Ludusavi（MIT，Rust 游戏存档备份）、Snipe-IT（AGPL-3.0，PHP/Laravel）。**本项目未复制上述任何项目的源码**，仅借鉴了“先预览计划再执行、SHA-256 校验、明确授权边界”的设计思路，规避了 AGPL 传染性风险。
- 直接依赖 `clap`、`rusqlite`、`serde`、`serde_json`、`serde_yaml`、`toml`、`sha2`、`thiserror`、`uuid`、`chrono`、`windows-sys` 及传递依赖共 114 个包，全部为 MIT / Apache-2.0 / BSD-2-Clause / Unlicense 等宽松许可证（`MIT OR Apache-2.0 OR LGPL-2.1-or-later` 三选一场景本项目选择 MIT/Apache-2.0 许可分支），无强制开源约束的 GPL/AGPL 代码。
- SQLite 使用系统组件 `winsqlite3.dll`（不重新分发 SQLite 二进制）。

---

## 11. 盘符登记、只读卷观测与每日审计脚本（可移植部署）

`scripts\` 下提供不新增服务/GUI/计划任务的 PowerShell 5.1+ 入口，安装路径、数据库路径与盘符全部由参数传入，复用现有 `dk add/list/record/history/audit`：

```powershell
# 1) 默认只读发现本机固定卷（不登记任何资产）
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\Register-DkVolume.ps1 `
  -ExePath "<dk.exe 绝对路径>" -DbPath "<已有 deskkeeper.sqlite3>" -ListOnly

# 2) 显式选择盘符后登记/观测（示例盘符仅作参数示意，不硬编码）
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\Register-DkVolume.ps1 `
  -ExePath "<dk.exe 绝对路径>" -DbPath "<已有 deskkeeper.sqlite3>" -DriveLetters C,E

# 3) 每次生成一份新的本地只读观测 + audit JSON 报告（不覆盖旧报告）
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\Invoke-DkDailyObservation.ps1 `
  -ExePath "<dk.exe 绝对路径>" -DbPath "<已有 deskkeeper.sqlite3>"

# 4) 合成卷身份/盘符自动化测试（临时目录 + 隔离 SQLite，结束自动清理）
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\tests\Test-VolumeScripts.ps1
```

要点：
- **身份不依赖盘符**：每份库在本地生成随机 `device_id`，卷标识为加盐 SHA-256 本地键（`lvol-...`）；同一卷重复登记 0 新增，换盘符保留同一资产 ID，不同物理卷挂到同一盘符不会合并；脚本不向外输出原始卷序列号。
- **观测是历史事件**：每次追加 `volume_observed` 记录；只有容量/文件系统等元数据变化时才更新资产备注；换盘符追加 `volume_drive_letter_changed`；选中盘符离线时对已有映射追加 `volume_offline_observed`（不创建占位资产、不自动清理）。
- **只读边界**：只读取固定卷元数据（类型、文件系统、总量、剩余量、就绪、时间戳），不递归扫描目录、不对卷根计算哈希；不修改 `config.toml` / `allowed_roots`（不会把盘根自动加入可迁移范围）；不执行 `move/apply/recover/finalize`、不删除或移动文件、不改写 `registry.json` / `policy.yaml` / `migration-log.md`。
- 每日脚本只写本地新报告文件，不联网、不发消息、不创建计划任务；定时与监控由用户自行安排。
- 详细参数、隐私说明、Agent 入口边界与限制见 `references/deployment-and-volume-observation.md`。

- 隐私和身份边界：PowerShell 映射与观测摘要不输出原始卷序列号；DK 核心仍将数值型卷序列号保存在本地 SQLite，并可能出现在 CLI 资产 JSON/导出中，禁止外传这些本地数据。每日观测重新核对卷身份，不匹配或缺失序列号只报告诊断，不关联旧资产、不记录容量、不自动重新登记。显式登记同样拒绝猜测缺失的卷身份。
