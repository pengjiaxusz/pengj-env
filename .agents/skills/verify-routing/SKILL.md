---
name: verify-routing
description: >-

  跨本机、低内存免编译虚拟机、公开仓库 GitHub Actions CI、私有仓库同组织 ci-worker 代理仓与可选本机 Dagu 节点的统一验证路由规范。在免编译环境（总内存 <= 4 GiB 或可用内存 < 3 GiB）下严禁本地跑 cargo check/clippy/test，全部改由远程 CI 验证。
  Triggers: verify, check, test, ci, ci-worker, 低内存, 免编译, 沙盒, 远程验证, dagu, github actions.

---

<!-- PENGJ_TEMPLATE_START -->

# Verify Routing — 环境分级与远程 CI 验证路由

按**执行环境资源**与**仓库可见性**统一路由构建与测试验证，杜绝轻量云端沙盒 OOM/爆盘，同时保持验证高速、可复现。

## 1. 环境探针与免编译红线

在陌生或虚拟化环境执行构建/测试前，先探测当前资源（优先 `pengj-templates-cli doctor` / `pengj-templates-cli setup --dry-run`，回退 `free -m` 与 `df -h .`）：

- **免编译环境（No-Build Environment）**（非 CI 运行器，且**总物理内存 `<= 4 GiB`** 或**可用内存 `< 3 GiB`**）：
  - **严禁本地执行任何触发 `rustc` 或原生编译的命令**：禁止 `cargo check`、`cargo clippy`、`cargo test`、`cargo nextest`、`cargo build`、`just check`、`just test`。
  - **仅允许本地执行秒级非编译门禁**：`cargo fmt --check`、`just gate-check` / `pengj-templates-cli gate check`、提交标题校验。
  - **所有编译与测试一律改走远程 CI**（见第 2 节）。
- **小磁盘临时受限环境**（内存 > 4 GiB，但磁盘可用空间 `< 20 GiB`）：
  - 通过 `pengj-templates-cli setup` 关闭增量编译（`CARGO_INCREMENTAL=0`）；大型工作区避免在本地做全量编译，优先交由远程 CI 跑重型测试。
- **标准主力机 / 高配环境**（内存 > 4 GiB 且磁盘充裕）：
  - 按项目常规流程本地运行 `just check` / `just test` / `cargo nextest run`（启用 `bque` 层时统一经 `bque run --` 排队）。

## 2. 按仓库可见性的远程 CI 路由

先判定仓库可见性（`gh repo view --json isPrivate -q .isPrivate` 或 GitHub API）：

### A. 公开仓库（Public）—— 走自身 GitHub Actions CI
- 推送工作分支（或创建 Draft PR），直接触发仓库自身的 `.github/workflows/` 在免费 GitHub runner 上完成编译与测试。
- 轮询执行状态（`gh run list --branch <branch>` / `gh pr checks <pr>`）。
- 失败时拉取日志归因（`gh run view <run_id> --log-failed`；使用 REST API 下载日志遇 `302` 重定向时**务必去掉 `Authorization` 请求头**）。

### B. 私有仓库（Private）—— 走同组织公开 `ci-worker` 代理仓
- 在**同一 GitHub 组织/账号**下按优先级自动发现公开 CI 代理仓：
  1. `<org>/ci-worker-<repo>`
  2. `<org>/ci-worker`
- 所有代理仓均为上游 `pengjiaxusz/ci-worker` 的**零差异 Fork**，完全由目标仓库内的 `.pengj-templates/ci-worker.toml`（代理作业清单）配置驱动，严禁修改 Fork 内的 workflow 代码。
- 先推送目标分支，再通过 `repository_dispatch`（`event_type: "run-ci"`，载荷 `{ sha, base_sha, ref, suite }`）或 `gh workflow run ci-run.yml --repo <org>/<worker> -f sha=<sha> -f ref=<branch> -f suite=all` 触发。
- 轮询目标仓库该 Commit 的原生 Commit Status（`GET /repos/<org>/<repo>/commits/<sha>/status`）直至全部 `ci/*` 上下文终态，失败时从对应代理仓 run 链接拉取日志。

## 3. 硬件/真机按需升级通道（可选 Dagu）

- 远程 CI（公开库自身 CI / 私有库同组织 `ci-worker`）为**通用默认路由**（7×24 在线，自动回写 Commit Status 满足分支保护）。
- 仅在以下场景才升级使用用户提供的远程 Dagu 算力节点：
  1. 验证依赖 GitHub runner 无法提供的真实硬件/系统能力（GPU/Vulkan 渲染、Win11 真机视觉 Parity、真实性能 Benchmark）；
  2. 用户明确指定在远程高配机（如 PC1）上执行编译或验证。

<!-- PENGJ_TEMPLATE_END -->