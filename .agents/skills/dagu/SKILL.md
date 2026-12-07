---
name: dagu
description: >-

  高性能本机/PC Dagu v2.27+ 远程算力调度规范：REST API /api/v1 派发、实测验证的 PowerShell 步级模板（shell: pwsh、script、UTF-8 头、working_dir、0 秒假绿哨兵）、共享 CARGO_TARGET_DIR + sccache + bque run --、就地 worktree 复用、固定 DAG 生命周期，以及 Windows + WSL2 Linux 双环境核验范式。
  Triggers: dagu, pc1, 远程算力, 本机验证, tailscale funnel, api/v1, wsl2, pwsh, cargo_target_dir, sccache, bque.

---

<!-- PENGJ_TEMPLATE_START -->

# Dagu — 高性能 PC 远程算力节点调度规范

只要当前会话或环境已配置高性能 PC Dagu 节点（例如通过 Tailscale Funnel 暴露的 PC1，凭证位于 `~/.config/dagu_url` 与 `~/.config/dagu_token`），研发验证与最终验收**默认全走 Dagu（Windows + 同机 WSL2 Linux）**，直接替代慢速云端 CI。

## 1. 官方权威文档

- Dagu 官方总览与架构：https://docs.dagu.cloud/
- Workflow DAG 规范（v2.27+）：https://docs.dagu.cloud/writing-workflows/specs
- REST API 文档（`/api/v1`）：https://docs.dagu.cloud/server-api/rest-api

## 2. 强制 REST API（`/api/v1`）与健康探测

- 所有远程调用统一走 **`/api/v1`** 并携带 `Authorization: Bearer $DAGU_TOKEN`（凭证以 `chmod 600` 存放于 `~/.config/dagu_url` 与 `~/.config/dagu_token`，严禁在日志、Commit 或回复中输出明文）。
- **禁止**经 Tailscale Funnel / 公网反代调用 `/mcp`（Host 校验会触发 HTTP `403`）。
- 派发前先执行轻量连通性探测：

```bash
DAGU_URL=$(cat ~/.config/dagu_url)
DAGU_TOKEN=$(cat ~/.config/dagu_token)
curl -fsS -m 10 "$DAGU_URL/api/v1/health" >/dev/null
curl -fsS -m 10 -H "Authorization: Bearer $DAGU_TOKEN" "$DAGU_URL/api/v1/dags?perPage=1" >/dev/null
```

- **经实测验证的 Dagu v2.27+ REST 端点模板**（统一携带 `Authorization: Bearer $DAGU_TOKEN`）：
  1. **创建 / 更新 DAG Spec**：`POST /api/v1/dags`（`{"name":"<name>","spec":"<yaml>"}`）或 `PUT /api/v1/dags/{name}/spec`（`{"spec":"<yaml>"}`）
  2. **启动 DAG 运行**：`POST /api/v1/dags/{name}/start`（返回 `dagRunId`）
  3. **查询 Run 状态**：`GET /api/v1/dag-runs/{name}/{runId}`
  4. **读取步骤日志（真实路由）**：`GET /api/v1/dag-runs/{name}/{runId}/steps/{step}/log?stream=stdout|stderr`
  5. **删除临时 DAG**：`DELETE /api/v1/dags/{name}`

## 3. 经实测验证的 Dagu v2.27+ PowerShell 步级模板

编写 Windows 验证步骤时必须严格遵守以下 4 条硬规则：
1. **强制 `shell: pwsh` + `script: |`** —— **严禁使用 `command: powershell`**（Windows PowerShell 5.1 存在编码乱码、退出码吞没与 0 秒假绿缺陷）。
2. **强制使用 `working_dir`** —— 严禁使用已废弃的 `dir` 字段。
3. **强制 UTF-8 编码头 + `$ErrorActionPreference = "Stop"`** —— 置于每段 `script: |` 首部。
4. **强制 0 秒假绿哨兵标记** —— 在严格检查 `$LASTEXITCODE -eq 0` 后，脚本末尾输出唯一哨兵标记（如 `Write-Output "DAGU_STEP_DONE_OK:<step_name>"`）；轮询终态时**必须同时核验 `status == "succeeded"` 且步骤日志包含该哨兵标记**，彻底杜绝 0 秒静默假绿。

```yaml
steps:
  - name: verify-win
    working_dir: D:\pengj
    shell: pwsh
    script: |
      [Console]::OutputEncoding = [System.Text.Encoding]::UTF8
      $OutputEncoding = [System.Text.Encoding]::UTF8
      $ErrorActionPreference = "Stop"
      $env:GIT_TERMINAL_PROMPT = "0"

      $baseRepo = "D:\pengj\<repo>"
      $wtPath   = "D:\pengj\.dagu-verify\worktrees\<repo>-pr-<num>"
      $sharedTarget = if (Get-Command pengj-templates-cli -ErrorAction SilentlyContinue) {
          $d = & pengj-templates-cli worktree target-dir --dir $baseRepo 2>$null
          if ($LASTEXITCODE -eq 0 -and $d) { $d.Trim() } else { "D:\pengj\.dagu-verify\target\<repo>" }
      } else {
          "D:\pengj\.dagu-verify\target\<repo>"
      }
      New-Item -ItemType Directory -Force -Path (Split-Path $wtPath), $sharedTarget | Out-Null
      $env:CARGO_TARGET_DIR = $sharedTarget
      if (Get-Command sccache -ErrorAction SilentlyContinue) { $env:RUSTC_WRAPPER = "sccache" }

      # 就地复用 worktree（失败保留供增量重试，通过交付后再清理）
      if (-not (Test-Path (Join-Path $wtPath ".git"))) {
          git -C $baseRepo fetch origin <branch>
          git -C $baseRepo worktree prune
          git -C $baseRepo worktree add --detach $wtPath FETCH_HEAD
      } else {
          git -C $wtPath fetch origin <branch>
          git -C $wtPath reset --hard FETCH_HEAD
          git -C $wtPath clean -fd -e target
      }

      Set-Location $wtPath
      if (Get-Command bque -ErrorAction SilentlyContinue) {
          bque run -- cargo nextest run --workspace
      } else {
          cargo nextest run --workspace
      }
      if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

      Write-Output "DAGU_STEP_DONE_OK:verify-win"
```

## 4. 共享缓存、就地 Worktree 复用与固定 DAG 生命周期

- **共享 `CARGO_TARGET_DIR` + `sccache` + `bque run --`**：
  - 优先调用 `pengj-templates-cli worktree target-dir --dir $baseRepo` 与主工作树共用热 `target/`（兜底 `<ROOT>\.dagu-verify\target\<repo>`）；严禁新建一次性 `--target-dir` 或删除共享 `target/`。
  - 若本机已安装 `sccache`，自动启用 `$env:RUSTC_WRAPPER = "sccache"`；重型构建统一通过 `bque run --` 排队调度，避免打爆物理机。
  - **满血并发红线（严禁防御性砍线程）**：**严禁**在 Dagu 脚本中硬编码 `CARGO_BUILD_JOBS=1/2/4`、`--build-jobs 1/2`、`-j 4/6` 或 `--test-threads=2/4`。默认不设并发上限，让 Cargo 与 `cargo-nextest` 吃满主机全部线程；GPU/壁钟敏感用例一律通过仓库 `.config/nextest.toml` 的 `test-groups`（`max-threads = 1`）精确串行，绝不允许全局砍线程。
  - **保护共享 `target/` 编译指纹**：共用 `CARGO_TARGET_DIR` 时严禁私自覆写 `CARGO_PROFILE_DEV_DEBUG`、`CARGO_PROFILE_TEST_DEBUG` 或强制清空 `$env:RUSTC_WRAPPER = ""`，避免反复击穿同仓所有任务的增量缓存指纹。
  - **合并 `bque run` 与规范 `exit 137` 处置**：单步内连续的 `clippy` + `nextest` 应合并进单次 `bque run`，避免拆成 3~4 次独立排队。遇到 `bque` Memory Guard `exit 137` 强杀时，**严禁**靠砍 `--build-jobs 1` 绕过，应排查主机并发 DAG 或 WSL2 内存占用并改用 `--weight heavy` 独占重试。
  - **严禁在 DAG YAML 写入明文凭证**：禁止在脚本中硬编码明文 `GH_TOKEN` 或 API Key，统一复用本机已登录的 `gh` 会话或受保护凭证文件。
- **就地 Worktree 复用（失败保留，通过再清）**：
  - 同一 PR/Issue 固定使用 `<ROOT>\.dagu-verify\worktrees\<repo>-pr-<num>`，禁止每次删除重建。
  - 验证失败时保留 worktree 以复用增量指纹；仅在全部验证通过并完成交付后执行 `git worktree remove --force` 与 `git worktree prune`。
- **固定 DAG 名复用与收尾清理**：
  - 同一 PR/Issue 固定复用单个 DAG 名称（如 `verify-<repo>-pr-<num>`），重试时直接更新并再次触发，禁止生成时间戳僵尸 DAG。
  - 交付完成后调用 `DELETE /api/v1/dags/<name>` 清理临时 DAG。

## 5. PC1 Windows + WSL2 Linux 双环境核验范式

在同一 DAG 中串联 Windows 原生与同机 WSL2 Linux 两步验证，秒级覆盖跨平台路径、Shell、链接器（`ld.lld`）与换行符差异，无需等待慢速云端 CI：

- **步骤 1（`verify-win`）**：Windows 原生 `pwsh` 步骤，走共享 `CARGO_TARGET_DIR` + `sccache` + `bque run --`。
- **步骤 2（`verify-wsl`）**：在 `shell: pwsh` 步骤外层统一使用 Windows 侧 `bque run --scope wsl:<repo> -- wsl.exe -e bash -lc '...'` 包裹（Windows 侧 `bque` 与 WSL2 侧 `bque` 状态目录彼此隔离，外层纳管可将双侧重任务并入同一主机内存/CPU 预算池，杜绝双开碰撞触发 `exit 137`）。WSL2 内部使用持久化 worktree 与共享 Linux `CARGO_TARGET_DIR`（`~/dagu-verify/target/<repo>` + `sccache`），末尾同样输出独立哨兵 `echo "DAGU_STEP_DONE_OK:verify-wsl"` 并校验。

## 6. 无 `rustfmt` 沙盒远程格式化与非交互 Windows 会话避坑

- **无 `rustfmt` 沙盒的远程格式化闭环**：若 `cargo fmt --all -- --check` 失败且云端沙盒未安装 `rustfmt`，直接在 PC1 Dagu 跑 `cargo fmt --all` 输出 unified patch（`git diff`）回合（或同步分支），**严禁人工对照 diff 逐行手改格式**。
- **非交互 Windows 服务会话跑 GPU / 无头 L3 测试**：Dagu 运行在无交互桌面的 Windows 服务会话中，执行 GPU 或无头 L3 测试时必须显式设置 `$env:UNBOUND_TEST_GPU = "cpu"`（`UNBOUND_TEST_GPU=cpu`），避免 Vulkan 初始化因缺少交互桌面以 `0xffffffff` 静默中止。

<!-- PENGJ_TEMPLATE_END -->