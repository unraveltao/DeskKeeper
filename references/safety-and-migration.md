# DeskKeeper 安全与迁移参考（v0.1 收尾安全版）

## 1. 不可逾越的安全边界

1. **绝不覆盖**：
   - 目标路径、暂存路径 `.dk-stage-<plan_id>-<目标名>`、备份目标路径在预检时均必须不存在（冲突退出码 4）。
   - 复制文件一律 `create_new(true)`；落位用 `fs::rename`（Windows 目标存在即失败）。
   - `recover` 的恢复暂存 `.dk-recover-<plan_id>` 必须不存在，原路径存在时绝不覆盖。
2. **无有效范围默认拒绝写入**：
   - 写入类路径（源、目标、暂存、备份、恢复目标）必须严格位于非空 `scope_roots`（`--scope` 或 `config.toml` `allowed_roots`）的某个根内部，且范围根本身不是重解析点。
   - `scope_roots` 为空直接拒绝（退出码 5，`missing_effective_scope`）；`--confirm` 或 `--authorize` 均不能豁免。旧版无 scope 计划即使数据库状态是 `planned` 也会被拒绝。
3. **确认 ≠ 用户授权**：`--confirm <plan_id>` 仅绑定具体计划；`apply`、`recover`、`verify --finalize` 还要求非空 `--authorize <ref>` 记录用户授权依据引用，并写入审计日志（`authorization_ref`）。两者缺失或错误都在任何文件操作前返回退出码 6（`files_touched: 0`）。
4. **原件不因失败丢失，且中断后至少一份完整副本可追溯**：
   - `apply` 在数据库认领事务里**先持久化 `staging_path` 和 `backup_path`** 再动文件。
   - 复制只写独立暂存区，暂存 SHA-256 与基线一致后才原子落位目标；随后原件移入**源同卷**备份目录（同卷原子改名，不跨卷删除原件；跨卷 C→E 时备份也在源盘本地）。
   - 进程若在任意阶段被强杀，至少保留一份完整原始数据（暂存中源始终完好；原件备份后目标与备份均完好）。
5. **重解析点防护**：检查源、源祖先、源树内所有条目、目标祖先、暂存祖先、备份祖先、scope 根是否带 `FILE_ATTRIBUTE_REPARSE_POINT`（`0x400`），发现即拒绝（5），绝不跟随。路径规范化只做词法规范化。
6. **保护策略**：内置保护 `C:\Windows`、`C:\Program Files`、`C:\Program Files (x86)`、`E:\00_Management`；所有盘的 `$RECYCLE.BIN`、`System Volume Information` 与卷根；以及 `policy.yaml` 导入的保护规则、系统管理根与兼容 Junction 规则。包含受保护子路径的源目录也禁止整体迁移。
7. **并发与崩溃后数据库安全**：SQLite WAL、`busy_timeout=10s`、`BEGIN IMMEDIATE` 写事务与 `apply` 原子状态认领。进程被 `TerminateProcess` 强杀导致未提交的最终事务回滚后，新进程重启读取 SQLite 正常（实测 `PRAGMA integrity_check` 为 `ok`），且未提交的资产路径变更不会部分生效。
8. **从不自动 finalize / 从不自动删除未知状态文件**：
   - `apply` 与 `verify` 从不自动删除备份目录。
   - 进程中断留下的暂存/目标/备份现场，DK 不在重启或 `audit` 时自动删除。人工恢复 `recover` 在中断恢复模式下也只新增/恢复已验证数据到原路径，不删除目标/备份/暂存副本。

## 2. 计划状态机与可核验操作

```
planned ──apply(--confirm匹配 + --authorize非空 + 非空scope)──> applying ──成功提交──> applied ──verify──> verified
   │                                                          │                                  │
   │ 预检失败 ──> blocked (不可 apply)                          │ 强杀/崩溃停在 applying            │ 正常 recover
   │                                                          │ audit 标 high / manual_recovery  │ recover (可自动恢复)
   │                                                          ▼                                  ▼
   │                                              recover --authorize (人工审查后) ──────> rolled_back (源仍在原位核验完好)
   │                                                          或 ─────────────────────────> recovered (源已从备份/目标恢复原位并复验)
   │ 正常完成计划 recover (applied/verified) ──────────────────────────────────────────────> recovered
```

- `apply` 失败清理回滚后状态为 `rolled_back`（退出码 8）或 `failed_manual_recovery`（退出码 9）。
- `verify --plan` 只接受 `applied`/`verified`（核验目标）和 `recovered`/`rolled_back`（核验原路径并保持原状态名），对 `applying` 等中间态一律拒绝（退出码 6），不会错误终结计划。

## 3. 中断现场审计与恢复指引

- **进程终止边界（已实测的真实子进程强杀阶段）**：`copying`（复制暂存中）、`target_placed`（目标已放置、备份未动）、`source_backed_up`（原件已入备份）、`before_db_commit`（最终 SQLite 事务提交前，被强杀导致事务回滚）。
- `audit` 对每个中断计划现场读取文件并**逐文件重算 SHA-256** 判断 `matches_baseline`（遇到重解析点或读取错误只如实记 `error`，绝不跟随重解析点），把与基线完全一致的完整副本路径放入 `complete_copy_paths`。
- 人工恢复步骤建议：
  1. 运行 `dk audit`（可多跑几次，不改动任何数据文件）。
  2. 查看 `complete_copy_paths` 与 `recommended_actions`，确认哪一份副本完整可信。
  3. 与用户确认是否执行 `dk recover --plan <id> --confirm <id> --authorize <ref>`；恢复完成后 `audit` 不再将该计划标为中断。
  4. 若处于 `manual_recovery_required` 的 7 号拒绝状态（如原件被人工编辑过、所有副本均哈希不符），**保留现场**，交由人工取舍，DK 不替人删改。

## 4. 证据层级与“非 checksum 验收”清单

| 证据层级 | 能证明什么 | 不能证明什么 |
| --- | --- | --- |
| `ai_report` | 外部来源或 AI 这么声明过 | 文件存在或内容正确 |
| `path_observed` | DK 实测路径与元数据 | 文件内容完整 |
| `checksum_verified` | DK 逐文件计算 SHA-256 与基线一致 | 见下方“非 checksum 验收”全部内容 |
| `restore_tested` | DK 实际恢复文件到原路径并在原路径复验哈希 | 外部引用、注册表或快捷方式已同步 |
| `app_launch_verified` | 有启动验证报告（须看 `evidence_source` 区分 dk / external / ai） | 若非 `dk`，则非 DK 亲自启动实测 |

**明确不属于 checksum 验收的对象（v0.1 不自动迁移、不自动修改）**：
- **ACL**：NTFS 文件/目录访问控制列表、属主、权限继承。
- **ADS**：NTFS 备用数据流（alternate data streams）。
- **硬链接**：硬链接拓扑关系（复制后变成独立普通文件）。
- **其他文件元数据**：修改时间、创建时间、只读等属性位。
- **注册表**：软件卸载登记（Uninstall 键）、文件关联、COM、环境注册项等。
- **服务与后台任务**：Windows 服务路径、计划任务。
- **PATH 与快捷方式**：系统/用户 PATH、npm/pip 等 shim、桌面或开始菜单 `.lnk` 快捷方式目标。
- **应用启动**：实际进程启动、DLL 加载、插件加载、许可证激活状态。

## 5. 其他已知限制（v0.1）

- **故障测试边界**：部分复制与哈希损坏通过确定性故障注入钩子实测；进程异常终止通过 harness 对**自己 spawn 的子进程句柄**调用 `kill()`（强杀）在四个确定性暂停点实测；**未宣称、也未进行物理断电（power loss）实测**。强杀瞬间的硬盘缓存断电落盘一致性不属于进程级测试覆盖范围。
- **文件符号链接**：目录联接点（`mklink /J`）已实测拒绝；文件符号链接走同一 `0x400` 属性检查路径。
- **大目录性能**：`move`、`verify`、`audit` 对中断计划会做全量 SHA-256 哈希，超大目录有 I/O 耗时。
- **网络与特殊存储**：UNC 共享、可移动介质热插拔、OneDrive 云占位文件未实测，建议仅用于本地 NTFS 固定卷。
