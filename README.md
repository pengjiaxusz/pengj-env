# pengj-env

面向 Windows 与 Linux 的跨平台环境编排、启动与进程守护工具（当前处于多平台项目骨架阶段）。

## 目标定位

- **跨平台共存**：同一套声明式模型与统一二进制入口，分别适配 Windows（系统服务 + 用户态代理）与 Linux（systemd system/user 会话）。
- **权限与形态共存**：支持普通用户权限与提权运行，支持桌面 GUI 启动、无窗后台 CLI 守护以及一次性脚本执行。
- **桌面界面**：预留 `pengj-env-ui` 界面层，基于子模块 `submodules/unbound-ui` 构建。

## 工作区结构

```text
pengj-env/
├── crates/
│   ├── pengj-env-core/      # 跨平台核心领域模型与平台后端抽象
│   ├── pengj-env-ui/        # 桌面 UI 壳子层（对接 submodules/unbound-ui）
│   └── pengj-env-cli/       # 统一入口二进制（pengj-env）
├── submodules/
│   └── unbound-ui/          # UI 框架子模块（独立工作区，已在根 Cargo.toml 排除）
└── .github/workflows/       # 门禁、Linux/Windows 跨平台 CI 与自动发布工作流
```

## 快速开始

```bash
# 克隆仓库并拉取子模块
git clone --recurse-submodules https://github.com/pengjiaxusz/pengj-env.git
cd pengj-env

# 本地环境自检与钩子激活（需已安装 pengj-templates-cli）
pengj-templates-cli doctor --fix

# 编译与测试
cargo test --workspace
cargo run -p pengj-env-cli -- status
```

## 开发约定

- **代码语言**：Rust 标识符与对外命令行接口使用英文。
- **代码注释**：源码注释使用中文。
- **提交信息**：遵循约定式提交（Conventional Commits），提交主题使用中文（如 `feat: 增加状态查询子命令`）。

## CI 与自动发布

- **提交与质量门禁**（`gate.yml`、`ci.yml`）：自动执行约定式提交校验、代码格式检查、Linux 全量 Clippy 与分区测试，以及 Windows 全量编译检查。
- **攒批自动发版**（`release.yml`）：基于 `release-please` 持续把主干上的 `feat` / `fix` 提交攒在同一个 Release PR（分支 `release-please--branches--main`）中，不会每次提交都发版。需要正式发版时，手动在网页端合并或执行：
  ```bash
  gh pr merge release-please--branches--main --squash
  ```
  合并后即自动打 tag、构建 Windows（`x86_64` / `arm64`）与 Linux（`x86_64` / `arm64`）压缩包上传至 GitHub Release，并同步更新 `Cargo.lock`。

## 许可证

Dual-licensed under MIT OR Apache-2.0.
