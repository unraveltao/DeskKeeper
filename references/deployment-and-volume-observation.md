# 盘符登记、只读卷观测与每日审计脚本

本目录提供两个可移植的 Windows PowerShell 5.1+ 脚本（不新增服务、GUI、常驻进程或计划任务），复用现有 `dk add / list / record / history / audit`：

| 脚本 | 作用 |
| --- | --- |
| `scripts\Register-DkVolume.ps1` | 默认只读发现本机固定卷；显式传入盘符后才登记/观测卷资产 |
| `scripts\Invoke-DkDailyObservation.ps1` | 每次生成一份新的本地只读观测 + `dk audit` JSON 报告 |
| `scripts\tests\Test-VolumeScripts.ps1` | 纯合成卷身份/盘符 + 隔离临时 SQLite 的自动化断言（不触碰真实库） |

## 1. 通用参数（安装路径与盘符全部参数化）

```powershell
# 只读发现（不登记任何资产；省略 -DriveLetters 时同样默认只读发现）
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\Register-DkVolume.ps1 `
  -ExePath "<dk.exe 绝对路径>" -DbPath "<已有 deskkeeper.sqlite3 绝对路径>" -ListOnly

# 显式选择盘符登记/观测（不硬编码 C/E，可选任意本机固定盘符）
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\Register-DkVolume.ps1 `
  -ExePath "<dk.exe 绝对路径>" -DbPath "<已有 deskkeeper.sqlite3 绝对路径>" `
  -DriveLetters C,E [-ReportPath "<本次摘要 JSON 路径>"] [-MapPath "<身份映射 JSON 路径>"]
```

- `-ExePath` 省略时默认取脚本上两级仓库的 `target\release\dk.exe`；部署时建议显式传入实际安装路径。
- `-DbPath` 必须指向**已存在**的数据库；脚本不会自动 `init` 或新建重复生产库。
- `-DriveLetters` 支持 `C`、`C:`、`C:\` 及逗号分隔（`C,E` 或 `-DriveLetters C -DriveLetters E`）。未选中的盘符不会被登记或修改。
- `-MapPath` 默认 `<数据库所在目录>\volume-identity-map.json`，只存本地。
- 发现的固定卷元数据来自 `Win32_LogicalDisk (DriveType=3)` 与 `System.IO.DriveInfo`：盘符、类型、文件系统、总字节、剩余字节、是否就绪、时间戳。**不递归扫描目录、不对卷根计算哈希。**

## 2. 本地身份模型与隐私

- 每份数据库首次登记时生成随机 `device_id`，保存在本地 `volume-identity-map.json`。
- 卷的本地标识 `local_volume_key = "lvol-" + sha256("<device_id>|<大写卷序列号>|dk-local-volume-v1")[0..24]`；无序列号时退化为设备/文件系统/总容量组合。
- 资产 `external_id = "deskkeeper-volume:<local_volume_key>"`，`dedup_key` 因此与盘符无关：**同一卷重复登记 0 新增，盘符改变保留同一资产 ID，不同物理卷挂到同一盘符不会合并**。
- 脚本 stdout、映射文件、资产备注、事件引用中**不输出原始卷序列号**；脚本也不写出 `device_id` 以外的机器信息。原始序列号仅参与本地哈希计算。
- 说明：`dk` 核心在 `add --path <盘符>:\` 时会按既有路径身份模型把数值型 `volume_serial` 写入本地 SQLite 的资产字段（与库内其他资产一致）；该字段保存在本机数据库，也可能出现在 DK 核心 CLI 资产 JSON/导出中；脚本映射与观测摘要不输出原始卷序列号，不会向外发送。不要外传本地数据库、完整 CLI 资产输出或导出文件。

- 缺失卷序列号视为身份未核验，不使用文件系统类型或大小猜测身份，也不自动登记。

## 3. 观测事件语义

- 新建卷资产：`dk add --type volume --status managed --path "<L>:/" --external-id "deskkeeper-volume:<key>" --note <观测串> --evidence-level path_observed --evidence-source dk`。
- 已登记卷每次观测都追加一条历史事件 `record --action volume_observed --result success --evidence-level path_observed --evidence-source dk`；**容量/文件系统等元数据有变化时才更新资产备注**，无变化不刷写资产信息。
- 盘符改变（同一 `local_volume_key` 出现在新盘符）：追加 `volume_observed` 与 `volume_drive_letter_changed --new-path "<新L>:/"`，资产 ID 不变。
- 选中的盘符当前未挂载/不可用：若本地映射中有该盘符的历史卷，追加 `volume_offline_observed --result unknown` 事件并把映射状态记为 `offline_observed`；不创建占位资产、不合并其他卷、不删除任何记录。
- 观测串格式为 `key=value;...` 纯文本（`local_volume_key;drive_letter;mount;drive_type;filesystem;total_bytes;free_bytes;is_ready;observed_at;changed_since_previous`），避免 PowerShell 5.1 传参时 JSON 引号被剥离的问题。

## 4. 每日只读观测/审计脚本

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\Invoke-DkDailyObservation.ps1 `
  -ExePath "<dk.exe 绝对路径>" -DbPath "<deskkeeper.sqlite3 绝对路径>" `
  [-OutputDir "<本地报告目录，默认 <库目录>\reports>"] [-DriveLetters C,E]
```

- 只运行 `dk audit` 与 `dk list --include-archived`，并读取固定卷元数据与 `config.toml` 的 `allowed_roots` 行；**不登记资产、不改 `config.toml`、不移动/删除文件**。
- 每次生成**新的** `daily-observation-<yyyyMMdd-HHmmss-fff>-<8hex>.json`（`CreateNew`，UTF-8 无 BOM，永不覆盖旧报告）。
- 报告字段：`observed_at`、`db_path`、`allowed_roots_line`、`asset_total_all`、`asset_by_status`、`asset_by_type`、`audit_summary`、`audit_findings`、`volume_observations`、`network_used:false`、`messages_sent:false`、`scheduled_tasks_created:false`。
- 不传 `-DriveLetters` 时使用本地映射中在线卷的盘符（跳过 `offline_observed` 的旧盘符）。
- 脚本本身不联网、不发消息、不创建计划任务；定时频率与监控由用户/管理员自行安排。
- 报告只写本地；分享或外发前请自行确认是否包含本机路径等本地信息。

- 每日容量观测从系统重新获取实际卷序列号并重新计算稳定标识，必须与登记映射匹配。若盘符被另一台卷占用或卷序列号不可用，则报告 `identity_mismatch` / `identity_unverified`，不附旧资产标识或容量，不修改登记映射，不自动登记。

## 5. 合成自动化测试

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\tests\Test-VolumeScripts.ps1 [-ExePath "<dk.exe>"]
```

仅使用 `%TEMP%` 下临时目录、合成卷 JSON 与隔离测试库（结束时删除），覆盖：只读发现 0 登记、显式 D/F 登记 2 个卷资产且未选 E 不出现、原始序列号不出现在输出/资产 JSON、`allowed_roots` 保持空、重复登记 0 新增且 ID 稳定、容量变化更新备注并追加历史、盘符改变保留 ID、不同卷不合并、离线观测、每日报告不覆盖且不登记资产/不改配置/不联网/不建计划任务。

## 6. 本机部署与 AI Agent 入口建议

- 可执行文件、SQLite 数据库、身份映射、每日报告与快照都放在本机管理目录；不要把真实数据库、报告或密钥提交到 Git。
- 面向 AI Agent（如 WorkBuddy 本地 Skill）的入口应固定本机 `dk.exe` 与唯一生产数据库路径，并明确：
  - **只允许**登记/观测（`Register-DkVolume.ps1`）与只读审计（`Invoke-DkDailyObservation.ps1` / `dk audit`）；
  - **禁止**自动执行 `move/apply/recover/verify --finalize`、删除、卸载、分区、系统/PATH/注册表修改、后台常驻服务或计划任务；
  - 下载/安装/迁移**实际完成后**按需登记真实资产；不拦截下载，不启动全盘扫描；
  - 不读取用户私人文件正文；
  - 不自动把 C/E 等盘根加入 `allowed_roots`（卷资产只是登记与观测，不代表允许在卷根执行迁移写入）。
- 本机 WorkBuddy 用户级 Skill 目录：`%USERPROFILE%\.workbuddy-ai\skills\<skill-name>\SKILL.md`（不改模型、账号、安全权限或其他 Skill）。

## 7. 明确不做的事

- 不执行真实磁盘迁移、不移动/复制/删除真实文件、不 finalize 备份、不卸载软件、不分区、不改系统设置/PATH/注册表。
- 不写 `registry.json`、`policy.yaml`、`migration-log.md` 或任何原台账文件；不删除或覆盖历史记录。
- 不创建 Windows 服务、计划任务或常驻进程；不联网、不发消息。
- 容量观测是历史事件记录，不是实时监控；断线/换盘符只记录可核对状态，不静默迁移数据、不自动清理。
