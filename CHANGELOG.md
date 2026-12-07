# Changelog

## [0.9.0](https://github.com/pengjiaxusz/pengj-env/compare/v0.8.1...v0.9.0) (2026-12-07)


### Features

* **bootstrap,service,ui:** 支持双模式开机引导（仅安装不自启）、Windows SCM 服务并更新 unbound-ui ([#67](https://github.com/pengjiaxusz/pengj-env/issues/67)) ([be32aae](https://github.com/pengjiaxusz/pengj-env/commit/be32aae45f17e31a61337e00d2b0d402fc150c47))

## [0.8.1](https://github.com/pengjiaxusz/pengj-env/compare/v0.8.0...v0.8.1) (2026-12-05)


### Bug Fixes

* **windows:** 消除后台 Agent、计划任务与桌面客户端的控制台弹窗 ([#64](https://github.com/pengjiaxusz/pengj-env/issues/64)) ([ed5850d](https://github.com/pengjiaxusz/pengj-env/commit/ed5850d708fe646194a262f0142b3d955761440b))

## [0.8.0](https://github.com/pengjiaxusz/pengj-env/compare/v0.7.0...v0.8.0) (2026-12-05)


### Features

* **supervisor:** 支持开机自动安装重试、永不熔断守护与外部实例接管 ([#60](https://github.com/pengjiaxusz/pengj-env/issues/60)) ([7c5f2b8](https://github.com/pengjiaxusz/pengj-env/commit/7c5f2b8469e22a34ab32c5d445ba7f398cc6d9e6))

## [0.7.0](https://github.com/pengjiaxusz/pengj-env/compare/v0.6.0...v0.7.0) (2026-12-04)


### Features

* **env-shims:** 集成声明式环境变量同步、PE 感知主程序发现与增量 Shim 同步 ([#48](https://github.com/pengjiaxusz/pengj-env/issues/48)) ([3f5880e](https://github.com/pengjiaxusz/pengj-env/commit/3f5880eacd746f3e032b3faa325cc8cf57c3c10c))


### Bug Fixes

* **shims:** 复用 [env] 声明变量展开并对非本机架构 PE 降权 ([#51](https://github.com/pengjiaxusz/pengj-env/issues/51)) ([3120bfb](https://github.com/pengjiaxusz/pengj-env/commit/3120bfb9e246979e0bcf7ac0f4db2f0e78025b87))

## [0.6.0](https://github.com/pengjiaxusz/pengj-env/compare/v0.5.1...v0.6.0) (2026-12-03)


### Features

* **ui:** 修复侧栏折叠动效并实现桌面客户端对全部 CLI 功能的完整覆盖 ([#39](https://github.com/pengjiaxusz/pengj-env/issues/39)) ([8676f54](https://github.com/pengjiaxusz/pengj-env/commit/8676f54ceca05ac5e2a69aea6f015574341da709))

## [0.5.1](https://github.com/pengjiaxusz/pengj-env/compare/v0.5.0...v0.5.1) (2026-12-03)


### Bug Fixes

* **ui:** 修复 NavigationShell 侧栏裁剪消失、页头重叠并同源化无头布局校验 ([#36](https://github.com/pengjiaxusz/pengj-env/issues/36)) ([4402a67](https://github.com/pengjiaxusz/pengj-env/commit/4402a675c9d5cc8b483ef135136e2db0fabd94b5))

## [0.5.0](https://github.com/pengjiaxusz/pengj-env/compare/v0.4.0...v0.5.0) (2026-12-03)


### Features

* **ui:** 升级桌面客户端至 NavigationShell、云母分层、专属图标与启动画面 ([#33](https://github.com/pengjiaxusz/pengj-env/issues/33)) ([0ab2268](https://github.com/pengjiaxusz/pengj-env/commit/0ab2268275357bb100c524adfc1d990b2c6ac4b5))

## [0.4.0](https://github.com/pengjiaxusz/pengj-env/compare/v0.3.0...v0.4.0) (2026-12-03)


### Features

* **ui:** 接入 unbound-ui 高层入口修复卡死、启用文本渲染与自绘标题栏 ([#27](https://github.com/pengjiaxusz/pengj-env/issues/27)) ([9bc6a0e](https://github.com/pengjiaxusz/pengj-env/commit/9bc6a0e26515225129e0d0003d28efadfed6d6c0))

## [0.3.0](https://github.com/pengjiaxusz/pengj-env/compare/v0.2.0...v0.3.0) (2026-12-03)


### Features

* **dist:** 实现免管理员一键安装脚本与强制校验原子自更新（ADR-0007） ([#25](https://github.com/pengjiaxusz/pengj-env/issues/25)) ([3aa00f4](https://github.com/pengjiaxusz/pengj-env/commit/3aa00f4f214e854a885712fc0ec984577c24c975))

## [0.2.0](https://github.com/pengjiaxusz/pengj-env/compare/v0.1.0...v0.2.0) (2026-12-03)


### Features

* **core:** 实现 v0.1 跨平台运行时核心与确定性测试闭环 ([#3](https://github.com/pengjiaxusz/pengj-env/issues/3)) ([71b54df](https://github.com/pengjiaxusz/pengj-env/commit/71b54dfedbe0349d9be8cfe9c058f5220ab2f6ea))
* **runtime:** 实现 v0.1 端到端常驻运行时、IPC 控制面与原生引导 ([#9](https://github.com/pengjiaxusz/pengj-env/issues/9)) ([5f6d9f2](https://github.com/pengjiaxusz/pengj-env/commit/5f6d9f2fd79cce84e4281c77b5e6fc1c62aa4db1))
* **ui:** 基于 unbound-ui 实现独立跨平台桌面客户端（ADR-0006） ([#15](https://github.com/pengjiaxusz/pengj-env/issues/15)) ([9145a09](https://github.com/pengjiaxusz/pengj-env/commit/9145a09aebd77dd12b2332663cd972c2e6f09107))
* **ui:** 接入 unbound-platform 与 unbound-gpu 实现原生可交互窗口及发版收尾 ([#20](https://github.com/pengjiaxusz/pengj-env/issues/20)) ([d25e0b6](https://github.com/pengjiaxusz/pengj-env/commit/d25e0b64fbeefd83315c24bfdf976babb0627d0a))
* 初始化跨平台项目骨架与自动发布工作流 ([2198035](https://github.com/pengjiaxusz/pengj-env/commit/2198035354e6e61237ada9fb16063f6df5742d3d))
