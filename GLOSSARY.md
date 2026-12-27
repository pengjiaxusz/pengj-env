# pengj-env

面向 Windows 与 Linux 的跨平台声明式环境编排、启动与进程守护上下文，用于在多台机器上统一管理应用、脚本与常驻进程的生命周期。

## 语言（Language）

### 任务与配置

**ManagedTask（受管任务）**：
由用户在配置中声明、交由 `pengj-env` 负责启动或守护的单个工作负载（GUI 应用、常驻守护进程或一次性脚本）。
_避免使用_：Job, entry, app-item, service-item

**RuntimeScope（运行作用域）**：
受管任务的生命周期归属，分为随机器开机生效的 `System` 与随用户登录会话生效的 `User`。
_避免使用_：Mode, level, session-type

**PrivilegeLevel（权限级别）**：
受管任务请求运行的权限边界，分为普通交互权限 `User` 与管理员/提权权限 `Elevated`。
_避免使用_：Admin, root-flag, uac-mode

**ConfigFragment（配置分片）**：
存放在 `config.d/*.toml` 中的独立声明式配置文件，与主 `config.toml` 合并生效，便于将跨机公共配置与单机私有配置解耦。
_避免使用_：Override, patch-file, snippet

**LocalProfile（本机配置画像）**：
由不参与跨机同步的 `local.toml` 或环境变量提供的本机标签集合，用于在共享配置中筛选本机生效的受管任务。
_避免使用_：Machine-config, env-tag, preset

**ReadinessProbe（就绪探测）**：
用于判定前置受管任务已具备对外服务能力的轻量检查（如 TCP 端口连通或一次性脚本正常退出），供下游依赖任务按序启动。
_避免使用_：Healthcheck, wait-hook, ping

**HealthProbe（运行期健康探针）**：
显式声明在 `[tasks.health]` 中的运行期存活检查（支持 `tcp`、`http` 与 `command` 三种模式，配套 `interval`、`timeout`、`initial_delay` 与 `failure_threshold`）；连续失败达到阈值时由 `Supervisor` 清理整棵进程树并按重启策略拉起恢复，与启动阶段的 `ReadinessProbe` 相互独立。
_避免使用_：Liveness-hook, kill-probe, ping-check

### 环境变量与启动器

**EnvSync（声明式环境变量同步）**：
将声明在 `config.toml` / `config.d/*.toml` 中 `[env]` 节的系统级与用户级环境变量及 `PATH` 列表按拓扑依赖展开、去重、清理失效目录与用户遮蔽覆盖后，安全同步至宿主系统（Windows 注册表与 `WM_SETTINGCHANGE` 广播，Linux `environment.d` 与 POSIX shell 环境文件）的显式运维流程。
_避免使用_：Env-script, reg-sync, yaml-env

**AppDiscovery（主程序启发式发现）**：
在声明的便携软件根目录中递归识别程序文件夹，结合纯 Rust PE 子系统/图标资源特征、规范化名称相似度、路径深度与体积信号，并叠加声明式 `pin`/`ignore`/`extra` 覆盖，自动定位每个应用主可执行文件并输出可解释评分的发现过程。
_避免使用_：Exe-finder, white-list-scan, exe-list

**ShimSync（增量启动器同步）**：
基于 `AppDiscovery` 结果与受管清单（Managed Manifest）执行增量 `DiffReconcile`（创建、更新、删除、保留）的启动器运维流程；在保护用户手工文件的前提下维护 `_Shims` 启动器（Windows `.lnk`/`.cmd`/`.ps1`/`.vbs`/symlink 与开始菜单/可选开机自启同步，Linux wrapper/symlink）。
_避免使用_：Lnk-generator, rmtree-shims, shortcut-script

### 运行时与守护

**Service（系统服务）**：
以 `System` 作用域常驻后台的无头核心进程，负责托管无需用户登录的后台任务，并承载 `ElevationBroker`。
_避免使用_：Master, server, core-daemon

**Agent（用户代理）**：
以普通用户权限随交互会话启动的无头常驻进程，负责托管用户级 GUI 应用与后台进程，并响应本机配置变更。
_避免使用_：Client, helper, tray-daemon

**ElevationBroker（提权代理）**：
`Service` 内置的受控代理组件，仅接受经本机 ACL 鉴权的具名提权任务请求，严禁透传任意未声明命令。
_避免使用_：Sudo-proxy, admin-runner, uac-helper

**Supervisor（进程守护器）**：
内置于 `Service` 与 `Agent` 的生命周期协调组件，负责按策略启动、监控、日志落盘与无管道上限滚动、运行期健康探针调度、退避重启、熔断冷却半开恢复、跨平台进程树清理与零中断进程摘离/认领。
_避免使用_：Runner, launcher, watchdog

**CircuitOpen（熔断状态）**：
后台常驻任务在短时间内连续异常退出或健康检查连续失败达到阈值后进入的保护态，暂停常规退避重启；若配置了 `cooldown_ms` 冷却期，到期后将自动转入半开试探恢复，否则保持熔断直至人工干预或配置变更。
_避免使用_：Dead, crashed, paused

**ZeroDowntimeHandover（零中断交接）**：
`Agent` 或 `Service` 在自更新或 OS 服务重启时，默认将仍在运行的托管守护进程摘离（`RuntimeExitMode::DetachDaemons`）并持久化进程身份清单（`daemons-<scope>.json`），仅在显式停服指令（`pengj-env shutdown`、`bootstrap stop --stop-tasks`）或操作系统关机时终止进程树的交接契约。
_避免使用_：Hot-reload-process, keep-alive-hack, soft-kill

**ProcessAdoption（进程认领）**：
新启动的 `Agent` 或 `Service` 实例在初始化阶段读取持久化守护进程清单，校验宿主机进程 PID、启动标识（`start_id`，防 PID 复用误认）与执行指纹（`exec_fingerprint`）一致后，无缝接管原运行中守护进程并标记 `adopted = true` 的过程。
_避免使用_：Reattach, hijack-pid, orphan-scan

**DiffReconcile（差异收敛）**：
配置热重载时仅对配置指纹发生变化的受管任务执行启停更新，保持未变更运行实例不受干扰的调度策略；同样适用于 `ShimSync` 与 `DotfileSync` 对受管产物的最小增量更新。
_避免使用_：Full-reload, resync, restart-all

**DotfileSync（声明式用户配置文件对账）**：
由 `pengj-env dotfiles <status|sync|collect>` 驱动的 User 作用域配置文件同步引擎（ADR-0009）。基于按用户隔离的 `dotfiles-manifest.json` 维护源/目标 SHA-256 三方哈希状态，支持 `symlink` 与 `copy` 两种模式、`when_parent_exists` 路径守卫、本地修改防覆盖保护与双向回流。
_避免使用_：Dotfiles-script, chezmoi-wrapper, blind-copy

### 分发与自更新

**InstallScript（一键安装脚本）**：
随 GitHub Release 发布的免管理员跨平台安装脚本（`tools/install.ps1` 与 `tools/install.sh`），负责拉取对应架构压缩包、校验 `SHA256SUMS.txt`、解压双二进制至用户数据目录并写入 `PATH`。
_避免使用_：Setup-wizard, msi-installer, bootstrapper

**SelfUpdate（原子自更新）**：
由 `pengj-env self update` 驱动的显式升级流程，下载目标版本便携包并强制校验 SHA-256 后，以 Windows `.old` 重命名或 Linux 原子 `rename` 同步替换同目录下的 `pengj-env` 与 `pengj-env-gui`，并调用 `UpdateFinalize` 完成零中断重启。
_避免使用_：Auto-upgrade, hot-patch, live-replace

**UpdateFinalize（统一更新收尾）**：
由 `pengj-env self finalize` 与 `pengj_env_core::update_finalize` 承载的单一更新收尾流程，供 CLI 自更新与桌面端更新器共同复用，按序执行 Windows 镜像目录同步与 `Agent` / `Service` 零中断重启；当保活通知失败时安全中止重启并保留已更新二进制，严禁降级为终止子进程的普通停机。
_避免使用_：Post-update-hook, restart-script, force-reload

**ChecksumManifest（校验清单）**：
随每个 Release 产物一并发布的 `SHA256SUMS.txt` 文件，用于在一键安装与 `SelfUpdate` 阶段验证压缩包完整性。
_避免使用_：Hash-file, sig-list, manifest-digest

### 桌面客户端

**NavigationShell（导航壳层）**：
桌面客户端承载窗口标题栏、侧边主导航与内容视图分层的顶层界面框架。
_避免使用_：Sidebar-layout, main-frame, app-chrome

**LaunchSplash（启动画面）**：
桌面客户端在完成首轮运行状态就绪前展示的过渡启动界面，用于平滑衔接应用开启与主视图呈现。
_避免使用_：Loading-screen, boot-dialog, splash-window

**OfflineFallback（离线只读降级）**：
当 `Agent` 与 `Service` 均未运行时，桌面客户端自动切换至的只读降级模式；此时仍展示已声明的配置与受管任务视图，但禁用在线控制操作并展示离线只读提示条。
_避免使用_：Disconnected-mode, degraded-view, static-mode
