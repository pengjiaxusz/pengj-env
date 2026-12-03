# pengj-env

面向 **Windows** 与 **Linux** 的跨平台环境编排、开机自启与进程守护工具，提供零 UI 依赖的无头后台核心（`pengj-env`）与基于 `unbound-ui` 的原生跨平台桌面客户端（`pengj-env-gui`）。

## 核心特性

- **双态架构与权限隔离**：
  - **User Scope (`Agent`)**：随用户登录自动启动，负责用户态守护进程、桌面 GUI 应用与一次性任务。
  - **System Scope (`Service`)**：以系统服务运行（Windows Service / Linux `systemd` system unit），内置 `ElevationBroker` 与 `<state_dir>/service.token` 鉴权，支持按声明式白名单安全代启提权任务。
- **声明式配置与热重载**：
  - 支持 `config.toml` + `config.d/*.toml` + `local.toml` 分层合并。
  - 支持 `${VAR}` / `%VAR%` 环境变量展开（含循环检测）、按 `os` / `hosts` / `profiles` 自动过滤、以及基于 `depends_on` 的 DAG 拓扑排序。
  - 运行期轮询目录摘要热重载，仅对变更或移除的守护进程执行最小差分调和；新配置非法时自动保留旧配置继续运行。
- **进程守护与日志轮转**：
  - `Daemon` 支持指数退避重启与连续失败熔断；`GuiApp` 启动前探活防重复拉起且不自动重启。
  - 内置 `RotatingLogWriter`（自动按字节上限轮转）与本机 NDJSON IPC 控制面（Unix `0600` Socket / Loopback TCP）。
- **原生跨平台桌面客户端（`pengj-env-gui`）**：
  - 独立于无头核心二进制（ADR-0006），按需启动、关闭即退出。
  - 基于 `submodules/unbound-ui`（`unbound-platform` + `unbound-gpu` + `unbound-headless`）实现 Windows（Win32）与 Linux（Wayland / X11）原生 Vulkan 1.3 可交互窗口，内置 **Tasks / Logs / Config** 三页视图与明暗主题切换。
  - 当后台未启动时自动进入 `OfflineFallback` 离线只读降级模式，仍可浏览配置与落盘日志。

## 工作区结构

```text
pengj-env/
├── crates/
│   ├── pengj-env-core/      # 声明式配置引擎、Supervisor、IPC、ElevationBroker 与 bootstrap
│   ├── pengj-env-cli/       # 无头 CLI / Agent / Service 统一入口（pengj-env）
│   └── pengj-env-ui/        # 独立跨平台桌面客户端（pengj-env-gui，基于 unbound-ui）
├── docs/
│   └── adr/                 # 架构决策记录（ADR-0001 ~ ADR-0006）
├── submodules/
│   └── unbound-ui/          # 自研跨平台 GPU UI 框架子模块
├── GLOSSARY.md              # 领域统一语言词汇表
└── .github/workflows/       # 门禁、跨平台分区 CI 与攒批自动发布工作流
```

## 快速开始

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
active_profiles = ["desktop"]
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
depends_on = ["example-daemon"]
profiles = ["desktop"]
```

可选在同目录放置 `local.toml` 覆盖本机参数或通过 `exclude_tasks = ["example-app"]` 在单台主机排除特定任务。

## CLI 命令一览

```bash
# 校验配置与查看当前主机的拓扑执行计划
pengj-env validate
pengj-env plan

# 查看实时任务状态与日志
pengj-env status
pengj-env logs example-daemon --tail 100

# 在线控制正在运行的 Agent / Service
pengj-env restart example-daemon
pengj-env stop example-daemon
pengj-env reload
pengj-env shutdown

# 启动后台运行态（常由 systemd / Windows 计划任务或系统服务托管）
pengj-env agent
pengj-env service

# 安装或预览跨平台自启引导（默认支持 --dry-run 预览）
pengj-env bootstrap install --dry-run
pengj-env bootstrap install
pengj-env bootstrap uninstall
```

## 桌面客户端（`pengj-env-gui`）

将 `pengj-env-gui` 与 `pengj-env` 放在同一目录即可通过统一入口或直接启动：

```bash
# 启动原生可交互桌面窗口（Windows Win32 / Linux Wayland+X11 + Vulkan 1.3）
pengj-env ui
# 或直接运行：
pengj-env-gui --page tasks --theme dark

# 在无显示服务器 / 无 GPU 的 CI 环境执行三页布局几何无头校验
pengj-env ui --headless-check
```

## 开发约定与 CI 门禁

- **代码语言**：Rust 标识符与对外命令行接口使用英文；源码注释与约定式提交（Conventional Commits）主题使用中文。
- **分区 CI**（`.github/workflows/ci.yml`）：自动执行 `cargo fmt --check`、全工作区 `clippy -D warnings`、Linux `core` / `ui` 分区测试，以及 Windows 全工作区编译与测试（含 `pengj-env-gui`）。
- **攒批自动发版**（`.github/workflows/release.yml`）：通过 `release-please` 将 `main` 分支的 `feat` / `fix` 提交累积到同一个 Release PR（分支 `release-please--branches--main`）。需要正式发版时合并该 PR：
  ```bash
  gh pr merge release-please--branches--main --squash
  ```
  合并后将自动打 tag、同时构建并打包 Windows（`x86_64` / `arm64`）与 Linux（`x86_64` / `arm64`）的 `pengj-env` + `pengj-env-gui` 便携压缩包上传至 GitHub Release，并自动同步 `Cargo.lock`。

## 许可证

Dual-licensed under MIT OR Apache-2.0.
