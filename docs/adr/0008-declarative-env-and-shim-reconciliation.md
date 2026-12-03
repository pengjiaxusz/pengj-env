# 统一声明式环境变量同步与 PE 感知增量 Shim 同步

**Status**: accepted

我们将环境变量同步（`EnvSync`）、主程序启发式发现（`AppDiscovery`）与启动器同步（`ShimSync`）全面收口进 `pengj-env` 既有的声明式 TOML 配置体系（`[env]` 与 `[shims]` 节，支持 `config.d/*.toml` 分片与 `os`/`hosts`/`profiles` 过滤），彻底弃用外部零散的 `environment_variables.yaml`、`exe_list.txt`、`exe_white_list.txt` 与 `exe_startup_list.txt` 中间名单文件；同时采用纯 Rust 轻量 PE 感知评分提升主程序自动命中率，并以基于受管清单（Managed Manifest）的增量 `DiffReconcile` 替代全量清空重建 `_Shims` 目录。

## Considered Options

- **原样移植旧工具的独立 YAML/TXT 机制与暴力重建流程**：放弃。维护 TOML + YAML + 多个 TXT 名单会撕裂 `pengj-env` 的声明式配置心智（违背 ADR-0002 的单源清晰原则），且 `rmtree(_Shims)` 全量重建会误删用户手工放入的启动器并在文件被占用时失败。
- **在 `Agent` 启动与配置热重载时静默自动执行注册表写回与开始菜单同步**：放弃。修改系统/用户注册表与开始菜单属于具有全局副作用的运维操作，默认应由显式 CLI 命令（`pengj-env env sync` / `pengj-env shims sync`）或桌面客户端二次确认触发，配合 `--dry-run` 差异预览确保零意外修改。
- **引入重型第三方 PE 解析库或强制依赖外部脚本解释器**：放弃。纯 Rust 轻量 PE 头解析（DOS/PE 头、`OptionalHeader.Subsystem` 与 `.rsrc` 图标目录项）仅需极少代码且零外部依赖，既保持无头二进制精简与静态构建友好，又能直接在 Linux/Windows CI 中以合成最小 PE 字节流确定性测试（ADR-0005）。

## Consequences

- 环境变量展开通过拓扑依赖求值解除“必须按字母顺序定义变量”的脆弱限制，并在检测到循环引用时明确报错；`PATH` 同步合并去重、默认清理失效路径，系统变量写入后自动清理用户级同名遮蔽变量（明确排除 `PATH`）。
- 绝大多数便携软件目录无需人工维护白名单即可通过 PE 子系统（优先 `WINDOWS_GUI`）、图标资源、规范化目录名相似度、路径深度与体积信号准确命中；极少数需纠偏的应用只需在 `[shims]` 中以 `pin` / `ignore` / `extra` 声明，并通过 `pengj-env shims scan --explain` 查看评分依据。
- `EnvStore` 与 `ShimBackend` 作为极薄的平台 trait 边界隔离 OS 副作用，Windows 完整覆盖注册表/`WM_SETTINGCHANGE` 广播、5 种启动器（`lnk`/`cmd`/`ps1`/`vbs`/`symlink`）、开始菜单去重同步与 opt-in `startup_apps`，Linux 提供语义对等的 `environment.d`/POSIX `env.sh` 与 `wrapper`/`symlink` 支持。
- `pengj-env-gui` 同步新增 `Env` 与 `Shims` 导航页，直接复用核心预览/同步引擎与二次确认机制，让用户在图形界面也能一站式预览差异并安全落盘。
