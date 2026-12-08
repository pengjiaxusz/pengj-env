---
name: verify-routing
description: >-

  跨本机、低内存免编译虚拟机、高性能 PC Dagu 节点（已配置时默认首选，直替慢速云端 CI 跑 Windows + WSL2 Linux 双环境）、公开仓库 GitHub Actions CI、私有仓库同组织 ci-worker 代理仓及轻量 Ad-hoc / Prototype 临时运行的统一验证路由规范。在免编译环境（总内存 <= 4 GiB 或可用内存 < 3 GiB）下严禁本地跑 cargo check/clippy/test。
  Triggers: verify, check, test, ci, ci-worker, adhoc, prototype, 低内存, 免编译, 沙盒, 远程验证, dagu, pc1, github actions.

---

<!-- PENGJ_TEMPLATE_START -->

# Verify Routing — 环境分级、Dagu 优先与云端 CI 回落路由

按**执行环境资源**、**是否具备高性能 PC Dagu 节点**与**仓库可见性**统一路由构建与测试验证，杜绝轻量云端沙盒 OOM/爆盘，同时用本地高配算力直替慢速云端 CI。

## 1. 环境探针与免编译红线

在陌生或虚拟化环境执行构建/测试前，先探测当前资源（优先 `pengj-templates-cli doctor` / `pengj-templates-cli setup --dry-run`，回退 `free -m` 与 `df -h .`）：

- **免编译环境（No-Build Environment）**（非 CI 运行器，且**总物理内存 `<= 4 GiB`** 或**可用内存 `< 3 GiB`**）：
  - **严禁本地执行任何触发 `rustc` 或原生编译的命令**：禁止 `cargo check`、`cargo clippy`、`cargo test`、`cargo nextest`、`cargo build`、`just check`、`just test`。
  - **仅允许本地执行秒级非编译门禁**：`cargo fmt --check`、`just gate-check` / `pengj-templates-cli gate check`、`pengj-templates-cli gate check-adr`、提交标题校验。
  - **所有编译与测试一律走远程路由**（按第 2 节优先、第 3 节回落）。
- **小磁盘临时受限环境**（内存 > 4 GiB，但磁盘可用空间 `< 20 GiB`）：
  - 通过 `pengj-templates-cli setup` 关闭增量编译（`CARGO_INCREMENTAL=0`）；大型工作区避免在本地做全量编译，优先交由 Dagu 或远程 CI 跑重型测试。
- **标准主力机 / 高配环境**（内存 > 4 GiB 且磁盘充裕）：
  - 按项目常规流程本地运行 `just check` / `just test` / `cargo nextest run`（启用 `bque` 层时统一经 `bque run --` 排队）。

## 2. 首选远程路由：高性能 PC Dagu（已配置时默认直替云端 CI）

- **只要会话或环境已提供高性能 PC Dagu 节点**（如 PC1，凭证位于 `~/.config/dagu_url` 与 `~/.config/dagu_token`），**研发验证与最终验收默认全走 Dagu（Windows + 同机 WSL2 Linux 双环境），直接跳过慢速云端 CI**。
- 严格遵守 `dagu` 技能规范：REST API `/api/v1`、`shell: pwsh` + `script: |` + UTF-8 头 + `working_dir` + 0 秒假绿哨兵、共享 `CARGO_TARGET_DIR` + `sccache` + `bque run --`（满血并发，严禁硬编码 `-j 1/2` 或 `--test-threads=2/4`、严禁篡改共享 `target/` 的 debug/wrapper 指纹、`verify-wsl` 外层走 Windows 侧 `bque`、严禁写入明文 `GH_TOKEN`）、就地 worktree 复用（失败保留，通过再清）与固定 DAG 名复用及收尾清理。
- **硬分支保护例外**：仅当目标仓库存在 GitHub 硬分支保护要求 `ci/*` 状态检查时，才在 **Dagu 全绿之后临合并前** 触发一次云端 CI 拿通行证。

## 3. 回落路由：按仓库可见性的云端 CI（未提供 Dagu 节点时使用）

当未提供 Dagu 节点（或 Dagu 已绿但需满足硬分支保护 `ci/*` 通行证）时，先判定仓库可见性（`gh repo view --json isPrivate -q .isPrivate` 或 GitHub API）：

### A. 公开仓库（Public）—— 走自身 GitHub Actions CI
- 推送工作分支（或创建 Draft PR），直接触发仓库自身的 `.github/workflows/` 在免费 GitHub runner 上完成编译与测试。
- 轮询执行状态（`gh run list --branch <branch>` / `gh pr checks <pr>`）。
- 失败时拉取日志归因（`gh run view <run_id> --log-failed`；使用 REST API 下载日志遇 `302` 重定向时**务必去掉 `Authorization` 请求头**）。

### B. 私有仓库（Private）—— 走同组织公开 `ci-worker` 代理仓
- 在**同一 GitHub 组织/账号**下按优先级自动发现公开 CI 代理仓：
  1. `<org>/ci-worker-<repo>`
  2. `<org>/ci-worker`
- 所有代理仓均为上游 `pengjiaxusz/ci-worker` 的**零差异 Fork**，完全由目标仓库内的 `.pengj-templates/ci-worker.toml`（代理作业清单）配置驱动，严禁修改 Fork 内的 workflow 代码。
- 先推送目标分支，再按阶段选用**两档云端 CI 路由**：
  - **排错 / 迭代档**：单点修错时优先用 `gh workflow run ci-run.yml --repo <org>/<worker> -f sha=<sha> -f ref=<branch> -f jobs=<job_id>`（如受影响分区）和/或 `-f test_filter='<nextest_expr>'` 触发轻量化定向验证（自动跳过 gate 且不回写 Commit Status、独立并发组不互相取消），避免每轮修改都等待全量 `suite=all`。
  - **合并前全量档**：所有定向排错通过后，在临合并前通过 `repository_dispatch`（`event_type: "run-ci"`，载荷 `{ sha, base_sha, ref, suite }`）或 `gh workflow run ci-run.yml --repo <org>/<worker> -f sha=<sha> -f ref=<branch> -f suite=all` 跑一次完整全量验证，获取全套 `ci/*` Commit Status 通行证。
- 轮询目标仓库该 Commit 的原生 Commit Status（`GET /repos/<org>/<repo>/commits/<sha>/status`）直至全部 `ci/*` 上下文终态，失败时从对应代理仓 run 链接拉取日志。

### C. 轻量 Ad-hoc / Prototype 临时运行
- 实验性原型代码建议放在 `prototypes/` 目录下，常规 `ci.yml`（`paths-ignore`）与 `gate.yml`（`code_changed`）会自动豁免，避免无意义地触发全量工作区编译与门禁检查。
- **公开仓库**：通过 `gh workflow run adhoc.yml --ref <branch> -f cmd='<命令>'` 触发（可选 `-f runner=ubuntu-24.04`、`-f setup_rust=auto`、`-f extra_apt_packages='...'`、`-f upload_paths='...'`）。它调用上游 `adhoc-run-reusable.yml`，强制 `persist-credentials: false`、只读复用主干 `rust-cache`（`save-if: false`）、独立并发组 `adhoc-${{ github.run_id }}` 不打断常规 PR CI，并支持白名单路径校验后的 1 天产物回传。
- **私有仓库**：通过同组织代理仓触发 `gh workflow run adhoc-run.yml --repo <org>/<worker> -f sha=<sha> -f ref=<branch> -f cmd='<命令>'`，并可传入 `-f env_preset=<job.id>` 直接复用目标仓库 `.pengj-templates/ci-worker.toml` 中对应 `[[job]]` 的 Runner、apt 依赖、setup 命令、环境变量与只读缓存，无需改动正式 CI 矩阵，也不回写 Commit Status。


### D. 云端常驻 Windows 交互桌面调试（Live-Desktop 双屏会话）
- 仅用于探索性 GUI、窗口协议、焦点、多屏/高分屏布局排障等需要“一步步操作 + 实时看图 + 热工作区增量重编”的场景（常规回归继续走批处理 CI / `qa-accept`，避免重复冷启动编译）。
- **私有仓库**：通过同组织代理仓按需触发 `live-desktop.yml`（`workflow_dispatch` 或 `repository_dispatch` `run-live-desktop`；支持继承 `env_preset` 缓存、`enable_lavapipe=true`、`enable_vdd=true` 扩展 `1920x1080@60Hz` 副屏 `\\.\DISPLAY2`、`startup_cmd`、`idle_timeout_minutes=10`、`max_duration_minutes=45`，默认零外部依赖的 `transport=github-relay`）。
- **公开仓库**：通过手动触发的薄调用壳引用 `pengjiaxusz/pengj-templates/.github/workflows/live-desktop-reusable.yml@main`。
- **Agent 操控客户端**：使用 `live_desktop_client.py --repo <owner/repo> --run-id <id> <wait|status|screenshot|window|input|app|exec|git-sync|shutdown>` 步进操控；所有会话握手与截图仅走目标仓库私有草稿 Release（`ci-live-sessions`），调试完毕务必立即调用 `shutdown` 释放 Runner。
<!-- PENGJ_TEMPLATE_END -->