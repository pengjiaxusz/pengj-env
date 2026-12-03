# 双作用域无头运行时与 UI 解耦架构

**Status**: accepted

我们采用“统一无头 Supervisor 内核 + 按作用域分离的常驻进程（Windows 为 Session 0 `Service` 与 Session 1 `Agent`，Linux 为 System/User 常驻进程）+ 独立 C/S 架构的 CLI/UI 客户端”，并仅将开机拉起 `pengj-env` 自身交给系统原生管理器（Windows SCM / Linux systemd）。这样可以同时满足 Windows 下普通 GUI 防 UIPI 拖放隔离、免 UAC 提权启动、未登录后台服务在线，以及 Windows/Linux 一致的运维语义与后台零 GPU 占用。

## Considered Options

- **Linux 仅做 systemd unit 生成器**：放弃。会导致 Windows 与 Linux 在状态查询、日志管理、退避熔断和热重载语义上彻底割裂，维护两套心智模型。
- **将 `unbound-ui` 嵌入常驻 `Agent` 进程**：放弃。常驻渲染上下文会持续占用显存/GPU，且图形界面崩溃会连带拖垮后台守护进程，也无法适配无桌面环境的 Linux 与 WSL2。

## Consequences

- `Service` 与 `Agent` 必须通过本机 IPC 协议（Windows Named Pipe / Linux Unix Domain Socket）向 CLI 与 `pengj-env-ui` 暴露状态与控制能力。
- 桌面 UI 仅作为按需启动的 IPC 客户端存在，不持有任何进程生命周期的权威状态。
