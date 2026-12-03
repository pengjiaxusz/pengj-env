# 独立 GUI 二进制与无头核心构建隔离

**Status**: accepted

桌面图形界面作为独立二进制 `pengj-env-gui`（位于 `pengj-env-ui` crate）提供，与无头核心二进制 `pengj-env`（负责 `service`、`agent` 与 CLI 控制面）解耦；用户在命令行执行 `pengj-env ui` 时，由无头二进制按需拉起同目录下的 `pengj-env-gui` 进程，窗口关闭即退出。

## Considered Options

- **将 `unbound-ui` 直接编译进单一 `pengj-env` 二进制**：放弃。`unbound-ui` 引入 Vulkan、字体排版与原生窗口系统依赖，会显著膨胀无头服务与 CLI 体积，破坏 Linux musl 静态构建，且在无桌面环境的 Linux/WSL2 上引入无意义的图形依赖。

## Consequences

- `pengj-env` 无头二进制与后台常驻进程继续保持零 GPU、零图形库依赖，后台常驻零显存占用。
- CI 与自动发版流水线需将无头核心与 GUI 客户端隔离调度（无头核心继续走 musl 静态与快速分区，GUI 走独立的无头布局测试与平台构建）。
