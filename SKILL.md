---
name: deskkeeper
description: Windows 本地资产管理与受控迁移 CLI（DeskKeeper / dk.exe）。用于渐进登记软件、项目、运行时、模型、配置等资产，按兼容格式导入导出管理台账，区分 AI 报告与实测证据层级，并以“默认只出计划、非空 scope 约束、显式用户授权引用 + 计划确认分离、SHA-256 校验、可逆备份与人工恢复”完成安全迁移。不内置 AI、不做 GUI/MCP/服务、不覆盖原件、不自动 finalize 备份、不改写用户的原始管理目录。
---

# DeskKeeper Skill（AI Agent 调用指南）

## 何时使用

- 登记、查询、检索本机资产（软件、CLI、运行时、模型、项目、数据、配置、备份等）并跨进程持久化。
- 按兼容格式只读导入 `registry.json`（schema 1.0）或 `policy.yaml`，或导出 `registry-json` 兼容结构。
- 判断一个资产的“已验证”程度属于哪一层证据（AI 文字报告、路径存在、SHA-256 校验、实际恢复验证、应用启动报告）。
- 规划或执行一次文件/目录迁移，要求绝不覆盖目标、失败不丢原件、同一资产迁移后 ID 不变，并能在进程异常终止后通过 `audit` 获取真实现场并做保守人工恢复。

## 入口与基本约定

- 可执行文件：`.\target\release\dk.exe`（从仓库根目录运行；也可用已验证的绝对路径）。
- **每次调用显式传 `--db <专用数据库路径>` 和 `--json`**：
  - 不传 `--db` 时默认使用 `%LOCALAPPDATA%\DeskKeeper\deskkeeper.sqlite3`（环境变量 `DK_DB` / `DK_DATA_DIR` 也会生效）。显式 `--db` 避免误改默认库。
  - `--json` 模式下 stdout 一定是单个 JSON 对象：成功 `{"ok":true,"command":"...","exit_code":0,"data":{...}}`，失败 `{"ok":false,"command":"...","exit_code":N,"error":{"kind","message","exit_code","details"}}`。**解析 JSON，不要解析人类可读文本。**
- 除 `init` 外所有命令要求数据库已初始化（否则退出码 12）。先运行 `dk --db <db> --json init --scope <允许迁移根目录>`。

## AI 调用安全准则（必读）

1. **绝不修改原始管理目录中的既有管理文件（当前兼容内置保护路径为 `E:\00_Management`）**：DK 的 `import` 是只读的；`export --out` 指向受保护管理目录或源台账会被拒绝（退出码 5）。禁止用 shell 重定向 `>` 覆盖原台账。用户未明确要求时，测试请只用合成副本 fixture。
2. **`move` 永远只生成计划，且需要有效 scope**：`--scope`（可多次指定）或 `config.toml` 的 `allowed_roots` 必须非空，否则迁移写入操作一律拒绝（退出码 5，`missing_effective_scope`）。`--scope` 范围根本身不能是重解析点。向用户汇报计划（`plan_id`、源、目标、范围），**未经用户本轮明确授权绝不执行 `apply`**。
3. **确认参数不能代替用户授权**：
   - `apply` 必须同时传 `--plan <id>`、`--confirm <同一个 id>` 和 **`--authorize "<用户明确授权依据引用>"`**（如用户审批消息 ID / 本轮任务引用，如 `"user approved the exact migration plan in their current conversation"`）。
   - 只传 `--confirm` 不传或传空白 `--authorize` 会返回退出码 6（`missing_authorization_ref`），文件 0 改动。
   - 即使用户授权参数齐全，DK 仍会独立复核非空 scope、越界、保护路径、重解析点、目标不覆盖、源 SHA-256 基线；授权参数**永远不能**豁免这些检查。
4. **失败处理看退出码，不盲目重试**：
   - `4`（冲突）：目标已存在或恢复目标位置被占用。停止报告，绝不删除占用者。
   - `5`（策略违规）：无有效 scope、越界、受保护路径、重解析点（symlink/junction）、自定义 `--backup-root` 越界或落在 Junction 上。停止报告，不要绕过。
   - `6`（授权/状态拒绝）：缺 `--authorize`、`--confirm` 不匹配、重复 apply，或对中断计划运行 `verify`（DK 不会把 `applying` 中断计划误标为 `verified`）。
   - `7`（哈希/源变更或不可安全恢复）：源计划后被修改、目标哈希被篡改、或 `recover` 找不到匹配基线的完整副本（`manual_recovery_required: true`）。现场已完整保留，不要覆盖。
   - `8`（已干净回滚）：复制/校验失败但已回滚且原件 SHA-256 复验完好。
   - `9`（人工恢复需求）：现场保留，先跑 `audit`。
5. **中断后的人工恢复（进程被强杀等）**：
   - 先用 `dk --db ... --json audit` 读取 `high` 级、`manual_recovery_required: true` 的发现：`facts` 给出真实的 `source_exists` / `target_exists` / `staging_exists` / `backup_exists` 及各位置 `matches_baseline` 结果、`last_completed_phase`，`complete_copy_paths` 列出 **audit 当场 SHA-256 复验通过的完整数据副本**，并附 `recommended_actions`。
   - `audit` 不会删除或覆盖任何现场文件。汇报用户并取得授权后执行 `recover --plan <id> --confirm <id> --authorize <ref>`：
     - 原件仍在原路径且完整 → 原位核验并标记 `rolled_back`，残留暂存/目标保留不删。
     - 原路径缺失 → 用已验证目标或备份恢复原路径并复验（`restore_tested`），目标、备份、暂存现场副本**全部保留不删**。
     - 现场不可安全恢复 → 退出码 7，`manual_recovery_required: true`，现场原样保留，交给用户人工决定。
6. **从不自动 finalize 备份**：`apply` 和 `verify` 绝不会自动删除可逆备份。只有用户明确指示清理某个已完成计划的备份时，才可显式运行 `verify --plan <id> --finalize --confirm <id> --authorize <ref>`（备份哈希不一致会拒绝删除）。清理中断现场目录应由人决定并在 DK 之外谨慎执行（DK 不自动删未知状态文件）。
7. **区分证据层级与“非 checksum 验收”边界**：
   - 外部报告“能启动”用 `record --evidence-level app_launch_verified --evidence-source external`（或 `ai`）登记；`record` **从不执行**安装/卸载/启动动作。
   - `checksum_verified` **只证明文件字节 SHA-256 一致**。以下均**不属于** checksum 验收，v0.1 也不自动迁移/修改：**NTFS ACL（权限/属主）、ADS（备用数据流）、硬链接关系（会复制成普通文件）、文件时间戳/只读属性、注册表（卸载项等）、Windows 服务、计划任务、PATH/环境变量、快捷方式、应用启动功能**。迁移软件后这些对象很可能仍指向旧位置，必须如实提醒用户。
8. **不混淆设备**：资产去重结合卷序列号（`volume_serial`）。同一盘符在不同物理卷上不会被当成同一资产。

## 核心工作流速查

```powershell
$dk = ".\target\release\dk.exe"
$db = "<独立目录>\deskkeeper.sqlite3"
$scope = "<明确允许迁移的测试/工作根目录>"

# 1. 初始化（带非空 scope）
& $dk --db $db --json init --scope $scope

# 2. 登记与查询（幂等）
& $dk --db $db --json add --name "示例工具" --type app --path "$scope\ExampleApp"
& $dk --db $db --json find "示例工具"
& $dk --db $db --json info <asset_id>

# 3. 迁移：计划 -> 用户明确授权后 apply -> verify
$plan = & $dk --db $db --json move <asset_id> --to "$scope\NewTarget" --scope $scope | ConvertFrom-Json
$planId = $plan.data.plan_id
# 仅在用户明确批准 $planId 后执行：
& $dk --db $db --json apply --plan $planId --confirm $planId --authorize "user-approval-ref-here"
& $dk --db $db --json verify --plan $planId   # 保留备份，不自动 finalize

# 回退或中断人工恢复（需用户明确授权）：
& $dk --db $db --json audit
& $dk --db $db --json recover --plan $planId --confirm $planId --authorize "user-recovery-ref-here"
```

## 盘符登记与只读卷观测（可移植部署入口）

`scripts\` 提供 PowerShell 5.1+ 脚本（不新增服务/GUI/计划任务），安装路径、数据库路径与盘符均由参数传入：

```powershell
$dk = "<本机 dk.exe 绝对路径>"
$db = "<本机唯一生产库 deskkeeper.sqlite3 绝对路径>"

# 默认只读发现固定卷（不登记任何资产）
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\Register-DkVolume.ps1 -ExePath $dk -DbPath $db -ListOnly

# 仅在用户明确选择盘符后登记/观测（示例，不硬编码盘符）
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\Register-DkVolume.ps1 -ExePath $dk -DbPath $db -DriveLetters C,E

# 每日只读观测 + audit：每次写一份新的本地 JSON 报告，不覆盖旧报告
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\Invoke-DkDailyObservation.ps1 -ExePath $dk -DbPath $db
```

- 卷资产以本地 `device_id` + 加盐卷键（`lvol-...`）为身份，**不以盘符为身份**；同一卷重复登记 0 新增、换盘符保留资产 ID、不同卷不会合并；脚本不输出原始卷序列号。
- 每次观测追加 `volume_observed` 历史事件，只有元数据变化才更新资产备注；换盘符记录 `volume_drive_letter_changed`；盘符离线记录 `volume_offline_observed`，不创建占位资产、不自动清理。
- 仅读取固定卷元数据（类型、文件系统、总量、剩余量、就绪、时间戳）；**不全盘递归扫描、不计算卷根哈希、不读取用户私人文件正文**。
- **不修改 `config.toml` / `allowed_roots`**：不会把 C/E 等盘根自动加入可迁移范围；卷根仍禁止作为迁移写入目标。
- 不执行 `move/apply/recover/verify --finalize`、不删除/移动文件、不改写原 `registry.json` / `policy.yaml` / `migration-log.md`；每日脚本不联网、不发消息、不创建计划任务。
- 下载/安装/迁移**实际完成后**再按需登记真实资产；不拦截下载，不擅自启动全盘扫描。

## 按需加载参考文档

- 完整命令参数、JSON 字段与退出码表：`references/commands.md`
- 安全模型、迁移生命周期、中断现场恢复、证据层级与已知限制：`references/safety-and-migration.md`
- 盘符登记、只读卷观测、每日审计脚本与部署/Agent 入口边界：`references/deployment-and-volume-observation.md`

- 隐私和身份边界：脚本映射/观测摘要不输出原始卷序列号，但 DK 核心本地数据库及 CLI 资产 JSON/导出可能包含数值型卷序列号；禁止外传。每日观测只对重新核验通过的卷记录容量；不匹配/缺失身份仅报告诊断，不自动重登记。
