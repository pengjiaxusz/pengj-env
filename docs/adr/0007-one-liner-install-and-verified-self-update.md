# 免管理员一键安装与强制校验的原子自更新

**Status**: accepted

为 Windows 与 Linux 提供免管理员一键安装脚本（`tools/install.ps1` 与 `tools/install.sh`）并随每次 GitHub Release 上传至 `releases/latest/download/`，同时在无头 CLI 中提供显式的 `pengj-env check-update [--json]`、`pengj-env self update [--version <tag>] [--force] [--dry-run] [--restart]` 与 `pengj-env self finalize` 子命令。所有发版压缩包均附带 `SHA256SUMS.txt`，安装与自更新均强制校验 SHA-256，并以原子方式同步替换同目录下的双二进制（`pengj-env` 与 `pengj-env-gui`），通过统一的零中断更新收尾入口完成镜像目录同步与 `Agent` / `Service` 零中断交接，默认不中断正在运行的受管守护进程。

## Considered Options

- **仅依赖手动下载压缩包或 `cargo install`**：放弃。目标用户可能未安装 Rust 工具链，且 `cargo install` 无法同时保持 `pengj-env` 与 `pengj-env-gui` 版本一致并写入标准安装目录。
- **使用 `pengj-env update` 命名并开启启动时后台自动轮询检查**：放弃。`self update` 命名与同家族 `pengj-templates` 保持一致且避免与未来配置/任务同步语义冲突；取消隐式后台网络轮询可确保无头核心零意外网络行为与零启动开销。
- **引入重型异步 HTTP/TLS 客户端库（如 `reqwest` + `tokio`）**：放弃。会显著增加编译耗时与静态 `musl` 二进制体积；改用轻量抽象（生产复用系统传输/解压或纯 Rust 极简校验，测试用本地/内存桩）即可满足确定性 CI 要求。

## Consequences

- `release.yml` 需在全部四架构构建完成后生成并上传 `SHA256SUMS.txt`，并上传 `tools/install.ps1` 与 `tools/install.sh`。
- Windows 下替换运行中的可执行文件通过重命名为 `.old` 再落位新文件完成，Linux 下通过同目录临时文件原子 `rename` 替换；默认仅提示正在运行的 `Agent`/`Service` 按需重启，传入 `--restart` 时向用户态 `Agent` 发送优雅关闭/重启信号。
- `pengj-env` 与 `pengj-env-gui` 始终保持同版本成对升级，避免控制面协议或命令行参数错配。
- 统一增量清单与 CLI 零重依赖隔离（#109）：`pengj-env-core` / `pengj-env-cli` 保持纯 `pengj-updater` 依赖，优先消费 `update-manifest-<target>.json`（支持 `.pjdelta` 二进制差分与单文件回退），当远端未发布增量清单时无缝回退至完整归档 + `SHA256SUMS.txt` 双二进制原子替换，确保 Linux `musl` 静态编译零额外依赖。
- 桌面端统一更新中心接入（#109）：`pengj-env-ui`（`pengj-env-gui`）接入 `unbound-updater`（`AppUpdaterRuntime` + `UpdateSettingsBridge`）、`unbound-settings` 的 `Network` 与 `Updates` 模块，以及主壳层 `UpdateBanner` / Settings 页脚 `UpdateStatusBadge`；`NavPage::System` 收敛为统一更新检查/设置跳转入口，并保留 `Agent` / `Service` 状态展示与优雅重载/重启联动。
- 统一零中断更新收尾与防危险降级（#238 / ADR-0010）：CLI 自更新与桌面端更新器统一复用 `pengj_env_core::update_finalize`（及 `pengj-env self finalize` 子命令）完成 Windows 系统/用户镜像目录（`C:\ProgramData\pengj-env\bin` ↔ `%LOCALAPPDATA%\pengj-env\bin`）同步与 `Agent` / `Service` 零中断重启；当向运行中 `Agent` 发送 `ShutdownPreserve` 失败时，严格中止重启并保留已更新二进制与告警，禁止静默降级为终止子进程的普通 `Shutdown` 或 `schtasks /End`。
