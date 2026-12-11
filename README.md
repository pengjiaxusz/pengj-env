# pengj-env

面向 **Windows** 与 **Linux** 的跨平台环境编排、开机自启与进程守护工具，提供零 UI 依赖的无头后台核心（`pengj-env`）与基于 `unbound-ui` 的原生跨平台桌面客户端（`pengj-env-gui`）。

## 核心特性

- **双态架构与权限隔离**：
  - **User Scope (`Agent`)**：随用户登录自动启动，负责用户态守护进程、桌面 GUI 应用与一次性任务。
  - **System Scope (`Service`)**：以系统服务运行（Windows Service / Linux `systemd` system unit），内置 `ElevationBroker` 与 `<state_dir>/service.token` 鉴权，支持按声明式白名单安全代启提权任务。
- **声明式配置与热重载**：
  - 支持 `config.toml` + `config.d/*.toml` + `local.toml` 分层合并。
  - 支持 `${VAR}` / `%VAR%` 环境变量展开（含循环检测）、按 `os` / `hosts` / `profiles` 自动过滤、以及基于 `after` 的 DAG 拓扑排序。
  - 运行期轮询目录摘要热重载，仅对变更或移除的守护进程执行最小差分调和；新配置非法时自动保留旧配置继续运行。
- **进程守护与日志轮转**：
  - `Daemon` 支持指数退避重启与连续失败熔断；`GuiApp` 启动前探活防重复拉起且不自动重启。
  - 内置 `RotatingLogWriter`（自动按字节上限轮转）与本机 NDJSON IPC 控制面（Unix `0600` Socket / Loopback TCP）。
- **原生跨平台桌面客户端（`pengj-env-gui`）**：
  - 独立于无头核心二进制（ADR-0006），按需启动、关闭即退出。
  - 基于 `submodules/unbound-ui`（`unbound-platform` + `unbound-gpu` + `unbound-headless`）实现 Windows（Win32）与 Linux（Wayland / X11）原生 Vulkan 1.3 可交互窗口，内置 **Tasks / Logs / Env Sync / App Shims / Config / Bootstrap / System / Settings** 页面与明暗主题切换，支持在界面中直接预览环境变量差异、查看 PE 启发式主程序评分、查看并同步 GitHub 配置仓库，以及带二次确认的一键执行。
  - 当后台未启动时自动进入 `OfflineFallback` 离线只读降级模式，仍可浏览配置与落盘日志。
- **声明式环境变量同步与 PE 感知增量启动器同步（ADR-0008）**：
  - `[env.system]` / `[env.user]` 统一收口环境变量与 `PATH` 声明，支持任意顺序拓扑依赖展开（含循环检测）、`PATH` 合并去重与失效目录清理、以及系统级变量写入后自动清理用户级同名遮蔽（排除 `PATH`）；Windows 写注册表并发送 `WM_SETTINGCHANGE` 广播，Linux 生成 `environment.d/60-pengj-env.conf` 与可 `source` 的 POSIX `env.sh`；另提供 `pengj-env env import <yaml>` 一键转换旧 `environment_variables.yaml`。
  - `[shims]` 淘汰零散 `exe_list.txt` / `exe_white_list.txt` 中间名单，内置纯 Rust 轻量 PE 感知评分（优先 `WINDOWS_GUI` 子系统与图标资源、规范化目录名相似度、路径深度与体积信号），绝大多数应用零配置命中，极少数场景通过 1 行 `pin`/`ignore`/`extra` 纠偏；基于受管清单执行增量 `DiffReconcile`，绝不误删 `_Shims` 中用户手工文件。
- **GitHub 配置仓库原生同步**：
  - 内置 `pengj-env repo status / bind / pull / push`，支持 `owner/repo` 短写与 HTTPS / SSH 绑定（拒绝 URL 明文内嵌凭据）。
  - `pull` 前先在隔离暂存目录结合本机 `local.toml` 完成完整配置解析与 `${VAR}` 校验，通过后才执行 `--ff-only` 落地并自动通知后台热重载；`push` 强制拦截 `local.toml`，避免本机差异被误提交。
- **免管理员一键安装与强制校验原子自更新（ADR-0007）**：
  - 提供 Windows（`install.ps1`）与 Linux（`install.sh`）一键安装脚本，以及内置 `pengj-env check-update` / `pengj-env self update` 命令，均强制校验 `SHA256SUMS.txt` 并成对原子替换双二进制。

## 工作区结构

```text
pengj-env/
├── crates/
│   ├── pengj-env-core/      # 声明式配置引擎、Supervisor、IPC、ElevationBroker、bootstrap 与自更新引擎
│   ├── pengj-env-cli/       # 无头 CLI / Agent / Service 统一入口（pengj-env）
│   └── pengj-env-ui/        # 独立跨平台桌面客户端（pengj-env-gui，基于 unbound-ui）
├── tools/
│   ├── install.ps1          # Windows 免管理员一键安装脚本
│   └── install.sh           # Linux 免管理员一键安装脚本
├── docs/
│   └── adr/                 # 架构决策记录（ADR-0001 ~ ADR-0007）
├── submodules/
│   └── unbound-ui/          # 自研跨平台 GPU UI 框架子模块
├── GLOSSARY.md              # 领域统一语言词汇表
└── .github/workflows/       # 门禁、跨平台分区 CI 与攒批自动发布工作流
```

## 快速开始

### 一键安装（推荐）

免管理员权限，自动下载对应架构压缩包、强制校验 `SHA256SUMS.txt`，并将 `pengj-env` 与 `pengj-env-gui` 成对安装至用户数据目录（支持 `PENGJ_ENV_INSTALL_DIR` 与 `PENGJ_ENV_VERSION` 覆盖）：

```powershell
# Windows (PowerShell，默认安装至 %LOCALAPPDATA%\pengj-env\bin 并自动写入用户 PATH)
irm https://github.com/pengjiaxusz/pengj-env/releases/latest/download/install.ps1 | iex
```

```sh
# Linux (x86_64 / arm64，默认安装至 ${XDG_DATA_HOME:-~/.local/share}/pengj-env/bin)
curl -fsSL https://github.com/pengjiaxusz/pengj-env/releases/latest/download/install.sh | sh
```

### 检查与自我更新

已安装后无需再次运行安装脚本，直接使用内置显式命令升级（同步原子替换同目录下的 `pengj-env` 与 `pengj-env-gui`，默认不打断运行中的 `Agent`/`Service`）：

```bash
pengj-env check-update                            # 检查是否存在新版本
pengj-env check-update --json                     # 输出 JSON（适合脚本消费）
pengj-env self update                             # 下载最新 Release、校验 SHA-256 并原子替换双二进制
pengj-env self update --dry-run                   # 预览目标版本与替换目录，不修改磁盘
pengj-env self update --version v0.2.0 --force    # 指定版本安装或回滚
pengj-env self update --restart                   # 更新完成后向在线的用户态 Agent 发送优雅重启信号
```

### 从源码构建

```bash
# 克隆仓库并拉取子模块
git clone --recurse-submodules https://github.com/pengjiaxusz/pengj-env.git
cd pengj-env

# 构建全部二进制（pengj-env 与 pengj-env-gui）
cargo build --release --bins

# 运行全工作区测试
cargo test --workspace
```

### 最小配置示例

在默认配置目录（Linux `~/.config/pengj-env/`，Windows `%APPDATA%\pengj-env\`）创建 `config.toml`：

```toml
[runtime]
strict_elevated_acl = false

[[tasks]]
name = "example-daemon"
command = "example-daemon"
args = ["--serve"]
kind = "daemon"
scope = "user"
privilege = "user"
os = ["linux", "windows"]

[[tasks]]
name = "example-app"
command = "example-app"
kind = "gui_app"
scope = "user"
after = ["example-daemon"]
profiles = ["desktop"]
```

可选在同目录放置 `local.toml` 激活本机 profile（如 `profiles = ["desktop"]`）、覆盖变量或通过 `exclude_tasks = ["example-app"]` 在单台主机排除特定任务。

可在 `config.toml` 或 `config.d/*.toml` 中声明 `[env]` 与 `[shims]`（均支持 `os` / `hosts` / `profiles` 条件过滤）：

```toml
[env]
os = ["windows"]
prune_missing_path = true
clean_user_shadows = true

[env.system.vars]
CLI = 'Z:\_'
GUI = 'Z:\-'
NVM_HOME = '%CLI%\Node.js\nvm'

[env.user]
path = ['%GUI%\_Shims', '%NVM_HOME%']

[shims]
os = ["windows"]
roots = ['%GUI%']
launcher_type = "lnk"
sync_start_menu = true
# 仅在极少数软件自动识别需微调时填写：
# ignore = ["OldBackup"]
# [shims.pin]
# MyComplexApp = "bin/main-gui.exe"
```

## CLI 命令一览

```bash
# 校验配置与查看当前主机的拓扑执行计划
pengj-env validate
pengj-env plan

# 查看实时任务状态与日志
pengj-env status
pengj-env logs example-daemon --lines 100

# 在线控制正在运行的 Agent / Service
pengj-env restart example-daemon
pengj-env stop example-daemon
pengj-env reload
pengj-env shutdown

# 启动后台运行态（常由 systemd / Windows 计划任务或系统服务托管）
pengj-env agent
pengj-env service

# 安装或预览跨平台自启引导（默认支持 --dry-run 预览）
pengj-env install --dry-run
pengj-env install
pengj-env uninstall

# 声明式环境变量预览、同步与旧 YAML 迁移
pengj-env env plan [--scope user|system|all] [--json]
pengj-env env sync [--scope user|system|all] [--dry-run] [--json]
pengj-env env import environment_variables.yaml

# PE 感知便携应用发现与 Manifest 增量启动器同步
pengj-env shims scan [--explain] [--json]
pengj-env shims sync [--dry-run] [--json]

# GitHub 配置仓库绑定、状态检查、拉取与推送（自动保留未跟踪的 local.toml）
pengj-env repo status [--json]
pengj-env repo bind <owner/repo|url> [--branch main] [--dry-run]
pengj-env repo pull [--dry-run] [--no-reload]
pengj-env repo push [-m "update config"] [--dry-run]

# 检查更新与原子自更新
pengj-env check-update [--json]
pengj-env self update [--version <tag>] [--force] [--dry-run] [--restart]
```

## 桌面客户端（`pengj-env-gui`）

将 `pengj-env-gui` 与 `pengj-env` 放在同一目录即可通过统一入口或直接启动：

```bash
# 启动原生可交互桌面窗口（Windows Win32 / Linux Wayland+X11 + Vulkan 1.3）
pengj-env ui
# 或直接运行：
pengj-env-gui --page tasks --theme dark

# 在无显示服务器 / 无 GPU 的 CI 环境执行全页面布局几何无头校验
pengj-env ui --headless-check
```

## 开发约定与 CI 门禁

- **代码语言**：Rust 标识符与对外命令行接口使用英文；源码注释与约定式提交（Conventional Commits）主题使用中文。
- **分区 CI**（`.github/workflows/ci.yml`）：自动执行 `cargo fmt --check`、全工作区 `clippy -D warnings`、Linux `core` / `ui` 分区测试，以及 Windows 全工作区编译与测试（含 `pengj-env-gui`）。
- **攒批自动发版**（`.github/workflows/release.yml`）：通过 `release-please` 将 `main` 分支的 `feat` / `fix` 提交累积到同一个 Release PR（分支 `release-please--branches--main`）。需要正式发版时合并该 PR：
  ```bash
  gh pr merge release-please--branches--main --squash
  ```
  合并后将自动打 tag、同时构建并打包 Windows（`x86_64` / `arm64`）与 Linux（`x86_64` / `arm64`）的 `pengj-env` + `pengj-env-gui` 便携压缩包，生成 `SHA256SUMS.txt` 并连同 `install.ps1` / `install.sh` 一并上传至 GitHub Release，最后自动同步 `Cargo.lock`。

## 许可证

Dual-licensed under MIT OR Apache-2.0.
