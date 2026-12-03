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
内置于 `Service` 与 `Agent` 的生命周期协调组件，负责按策略启动、监控、日志落盘、退避重启与熔断受管进程。
_避免使用_：Runner, launcher, watchdog

**CircuitOpen（熔断状态）**：
后台常驻任务在短时间内连续异常退出达到阈值后进入的保护态，暂停自动重启直至人工干预或配置变更。
_避免使用_：Dead, crashed, paused

**DiffReconcile（差异收敛）**：
配置热重载时仅对配置指纹发生变化的受管任务执行启停更新，保持未变更运行实例不受干扰的调度策略。
_避免使用_：Full-reload, resync, restart-all

### 分发与自更新

**InstallScript（一键安装脚本）**：
随 GitHub Release 发布的免管理员跨平台安装脚本（`tools/install.ps1` 与 `tools/install.sh`），负责拉取对应架构压缩包、校验 `SHA256SUMS.txt`、解压双二进制至用户数据目录并写入 `PATH`。
_避免使用_：Setup-wizard, msi-installer, bootstrapper

**SelfUpdate（原子自更新）**：
由 `pengj-env self update` 驱动的显式升级流程，下载目标版本便携包并强制校验 SHA-256 后，以 Windows `.old` 重命名或 Linux 原子 `rename` 同步替换同目录下的 `pengj-env` 与 `pengj-env-gui`。
_避免使用_：Auto-upgrade, hot-patch, live-replace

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
