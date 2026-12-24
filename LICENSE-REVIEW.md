# 第三方项目与许可证核查记录（DeskKeeper v0.1）

核查日期：2026-12-24。核查方式：WebFetch 访问 GitHub 仓库主页与文件列表确认语言、许可证与定位；通过 `cargo metadata --format-version 1` 导出实际依赖许可证清单（保存于 `docs/cargo-dependencies-licenses.json`）。

## 1. TASK.md 指定候选项目核查

| 项目 | 仓库 | 核查许可证 | 语言/形态 | 主要功能 | 本项目是否复用源码 |
| --- | --- | --- | --- | --- | --- |
| FilePilot AI | https://github.com/cuiheng511/filepilot-ai | MIT（根目录有 LICENSE） | Python + PySide6，桌面 GUI / CLI / MCP | 本地文件索引、Whoosh 全文检索、AI 摘要、预览/干跑计划（preview-first, dry-run）、SHA-256 校验、回收站删除 | **否**（语言与形态不同；仅参考“预览计划优先”思想，代码独立编写） |
| AppList | https://github.com/SysAdminDoc/AppList | MIT | Python 3.11+ / PowerShell | Windows 已安装应用清单扫描（注册表卸载项、Store、包管理器、服务、自启等）与快照对比、多种格式导出 | **否**（未复制任何扫描/导出代码；本 MVP 不做注册表或卸载登记扫描） |
| Ludusavi | https://github.com/mtkennerly/ludusavi | MIT（根目录有 LICENSE） | Rust，GUI + CLI | 19,000+ 游戏存档备份/恢复、跨平台、Manifest 驱动 | **否**（领域与数据模型不同；未复制源码） |
| Snipe-IT | https://github.com/grokability/snipe-it | AGPL-3.0 | PHP / Laravel Web 系统 | IT 资产与许可证管理、借出归还、审计日志、REST API | **否，明确排除代码复用**（AGPL-3.0 网络服务强传染性许可证，与本项目保持小工具/潜在开源定位不兼容，绝不复制其代码或 SQL 结构） |

结论：项目全部源码为本项目独立编写；未复制任何不明许可证或 AGPL 代码。

## 2. 实际 Cargo 依赖许可证核查

运行 `cargo metadata --format-version 1` 共解析 114 个包（含构建/平台特定传递依赖）。许可证分布：

- `MIT OR Apache-2.0`（88 个，含 Unicode 双许可证等明确按分支选择）：全部宽松许可。
- `MIT`（9）、`MIT/Apache-2.0`（4）、`Apache-2.0 OR MIT`（7）：宽松许可。
- `(MIT OR Apache-2.0) AND Unicode-3.0`（1）：Unicode-3.0 为 OSI 批准的宽松许可证。
- `Apache-2.0 OR BSL-1.0`（1）：选择 Apache-2.0。
- `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT`（2）：选择 MIT 或 Apache-2.0。
- `BSD-2-Clause OR Apache-2.0 OR MIT`（2）：选择 MIT 或 Apache-2.0。
- `MIT OR Apache-2.0 OR LGPL-2.1-or-later`（1）：多许可证选项，本项目明确选择 `MIT` 或 `Apache-2.0` 分支，不受 LGPL 约束。
- `Unlicense OR MIT`（1）：选择 MIT。

无缺失许可证元数据的 crates.io 包；无 GPL-only / AGPL 许可证依赖。

## 3. SQLite 来源说明

由于本机没有可用 C 编译器编译 `libsqlite3-sys` 的 `bundled` 源码，项目通过本地导入库链接 Windows 10/11 系统自带的 `C:\Windows\System32\winsqlite3.dll`。该 DLL 是微软随操作系统分发的系统组件（实测 SQLite 版本 3.53.4），DeskKeeper 不分发、不修改该 DLL，仅由 `dk.exe` 在运行时加载。
