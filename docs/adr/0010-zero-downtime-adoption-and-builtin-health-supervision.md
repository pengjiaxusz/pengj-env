# 零中断进程认领与内置运行期健康自愈

**Status**: accepted

我们确立「非显式停服、非操作系统关机时默认保活摘离」的零中断更新交接契约（`ZeroDowntimeHandover` + `ProcessAdoption`），并在 `Supervisor` 内置显式声明式的运行期健康探针（`HealthProbe`）、熔断冷却半开恢复、命令行精确进程匹配与启动延迟调度，使 `pengj-env` 在长期无人值守主机上能够无缝完成自更新与服务重启，并在业务进程崩溃或假死时自动清理整棵进程树并恢复健康运行。

## Considered Options

- **将既有 `ready_tcp` 隐式升级为运行期强杀探针**：放弃。违背显式优于隐式原则，现有依赖短时抖动端口的任务可能被意外反复重启；改为仅在任务显式声明 `[tasks.health]` 时启用运行期健康检查与连续失败强杀重启。
- **在自更新通知运行中 `Agent` 失败时回退为普通 `Shutdown` 或 `schtasks /End`**：放弃。该降级会直接终止全部在跑业务守护进程，与零中断更新目标正面冲突；改为严格中止重启、保留已更新二进制并输出清晰告警。
- **通过父进程管道代理守护进程日志以实现轮转**：放弃。`Agent` 或 `Service` 退出时管道断开会触发子进程 `SIGPIPE` / 写入错误并异常退出，破坏零中断更新前提；保持守护进程日志直接落盘，改由 `Supervisor` 定期执行无管道上限检查与 copytruncate 滚动（`enforce_detached_log_cap`）。
- **引入外部第三方进程守护框架或独立第三二进制承载健康探针**：放弃。增加分发与配置复杂度并破坏单二进制无头便携形态（ADR-0006 / ADR-0007）；全部能力作为 `pengj-env-core` 原生内置模块实现，不引入重型异步运行时或图形依赖。

## Consequences

- **全入口默认保活退出契约**：`RuntimeHandle::finalize_shutdown` 与 OS 服务控制入口（Windows `ServiceControl::Stop`、Linux `SIGTERM`/`SIGINT` 与 systemd `KillMode=process`）默认执行 `RuntimeExitMode::DetachDaemons`，保留托管守护进程继续运行；仅在显式 `pengj-env shutdown`（IPC `Shutdown`）、单任务停止、`pengj-env bootstrap stop --stop-tasks` 或操作系统关机信号（`ServiceControl::Shutdown`）时执行 `RuntimeExitMode::TerminateDaemons`。同时保留 `IpcRequest::ShutdownPreserve` 与保活标记文件机制兼容旧版客户端。
- **防 PID 复用误认的进程认领与安全摘离**：摘离时将运行中守护进程持久化至 `daemons-<scope>.json`（含 `pid`、`start_id` 与 `exec_fingerprint`），新实例启动时经 `adopt_persisted_daemons` 校验宿主机进程身份与执行指纹一致后接管并标记 `adopted = true`；Windows `run_as` 子进程通过 `ManagedChild::detach` 跳过 `UnloadUserProfile`，避免摘离阶段破坏仍在运行业务进程的用户配置环境。
- **跨平台进程树统一清理与无管道日志防膨胀**：无论常规拉起还是认领接管的守护进程，终止时均执行进程树级清理（Windows `taskkill /T /F`，Unix 独立进程组信号），杜绝重启时孤儿进程占端口；detached 日志通过共享读写打开模式与 `enforce_detached_log_cap` 周期性控制大小上限与备份份数。
- **显式声明式健康探针与自愈调度**：任务可选配置 `[tasks.health]`（`tcp` / `http` / `command`，配套 `interval`、`timeout`、`initial_delay`、`failure_threshold`），由非阻塞后台探针（`HostHealthChecker`）周期性探测，连续失败达到阈值后自动清理进程树并按退避策略重启；`[tasks.restart]` 新增 `cooldown_ms`（`CircuitOpen` 到期自动半开试探恢复）与 `auto_restart`（`Daemon` 默认 `true`，`GuiApp` 默认 `false`）；任务顶层新增 `match_cmdline`（Linux `/proc` 与 Windows `Win32_Process` 命令行特征匹配）消除通用解释器误判，并落实 `delay_ms` 启动延迟。
- **可观测性扩展与双平台跨进程验收**：`TaskSnapshot` 与 NDJSON IPC 协议向后兼容扩展 `adopted`、`health_status`、`consecutive_health_failures`、`last_failure_reason` 与 `cooldown_until_ms`，供 CLI `status` 与桌面客户端统一消费；在 `pengj-env-core` 集成测试分片中新增 Linux 与 Windows 双平台真实跨进程 E2E 测试，持续守卫零中断交接与崩溃/假死自愈不变量。
