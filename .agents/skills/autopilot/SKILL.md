---
name: autopilot
description: >-
  全自动端到端工程托管编排器：只需抛出痛点、目标或 `/qa-accept` 指令，自动完成实证调研、串行分片 QA 巡检（Q 档）、对抗式双代理 Grill（Griller ↔ Commander）、不停步 Wayfinder 寻路接力（C 档）、原型/基准验证、长期最优架构拍板、统一 `to-spec`/`to-tickets` 规划、带步数压缩与三态检查点续跑协议的有界上下文子 Agent 并发实现、既有与非目标问题直接根治、独立审查、远程 CI 验收、强制直合默认分支、全账号关联仓库级联同步适配，以及 `wait-what` 风格极简交付总结。
disable-model-invocation: true
---

# Autopilot（全自动端到端工程托管编排器）

一次主动调用，只需抛出痛点、目标或 `/qa-accept` 巡检指令，即可全自动走完「实证调研 / 串行分片 QA 巡检（Q 档）→ 不停步 Wayfinder 寻路接力（C 档）→ 对抗式双代理 Grill（Griller ↔ Commander）→ 原型/基准验证 → 统一 `to-spec` / `to-tickets` 规划 → 有界上下文子 Agent 并发实现与步数压缩/三态续跑 → 既有与非目标问题直接根治 → 独立审查 → 远程 CI 验收 → 强制直合默认分支 → 合后终验与水位线推进 → 全账号关联仓库级联同步适配 → `wait-what` 风格极简总结」完整闭环，无需人工中途操心。

## 核心原则

1. **实证先行（无调研无发言权）**：任何论断、性能猜测或方案取舍都必须由一手源码、官方文档或可运行原型/基准数据支撑；严禁凭直觉拍板。
2. **长期最优架构（零妥协 / 零兼容层）**：Agent 编码时代代码量不是问题，绝不因改动量大而妥协选次优方案；新功能暴露架构缺陷时直接根治重构。除生产数据库/持久化数据迁移外，**不写兼容层、不留废弃包装壳**，直接做干净的破坏性变更并联动更新下游。
3. **联邦仓库整体观**：把当前凭证可访问的个人及组织关联仓库视为一个整体。上游不为下游背兼容债；上游绿灯合入默认分支后，自动发现并级联更新/适配所有受影响的下游仓库，同样验绿直合各自默认分支。
4. **极薄指挥官 + 有界上下文接力**：主 Agent（Commander）仅维护精简状态面板与文件/Issue 指针，严禁在主上下文里读大段源码、跑长日志、亲自写业务代码或亲自手解 PR 合并冲突。将重型阶段、代码切片、独立审查、冲突变基与下游仓委派给全新上下文子 Agent，触及阈值立即强制 `handoff` 交棒给新子 Agent。
5. **极窄熔断红线**：日常技术选型、架构重构、接口破坏性变更一律自主拍板，**绝不打断用户提问**；仅在触发硬熔断红线（生产数据库/持久化不可逆丢失、外部付费/账号凭据授权、纯主观 S3 审美拍板、用户明确叫停，或连续多轮排错死循环无法收敛）时暂停上报。
6. **全链路唯一出单铁律（禁直出零散裸 Issue）**：除极小单行 typo/笔误外，**全部需求与 QA 缺陷一律统一走 `to-spec` → `to-tickets` → `implement-spec`**。
   - **禁止零散裸 Issue**：严禁在 QA 分片巡检或零星排查中每批建零散裸 `bug` / `feat` Issue。
   - **QA 草稿 Spec 原地归集**：在 QA 分片巡检阶段，首次发现缺陷时建立**唯一 1 份 `Backlog` 草稿 `spec` Issue**，后续每批巡检结论原地追加至该草稿 `spec`；全批测完再经对抗式 Grill 定稿并执行 `to-tickets` 拆单。
   - **强制 Issue 原地规范化门禁**：动工建分支前，无论 A/B/C/Q 档，主 Issue（特别是用户传入的随手想法 Issue）必须**原地规范化**（或新建规范 Issue）——重写约定式标题（极小 A 档 `<type>(<scope>): <简明标题>`；B/C/Q 档 `spec(<scope>): <简明标题>`）、结构化正文并在文末 `## 原始想法` 原样保留原话、贴受管标签（`ticket:<type>` / `bug` / `spec`）、指派 `--assignee @me` 并切至 `In progress`，同时通过 `gh-issue-ops.mjs verify-issue --issue <N> --expect-status "In progress"` 校验（创建、认领、推进 Issue 均必须指派 `@me`）。
7. **强制直合默认分支门禁（严禁止步于未合 PR）**：创建 PR、转为 Ready for Review、甚至 CI 跑绿都**不算完工**。主仓库 PR 及所有未受硬保护阻断的下游 PR **必须实际合并进各自默认分支**，并经二次核验确认 `gh pr view <N> --json state,mergedAt -q '.state == "MERGED"'`（或 REST API `.merged == true`）、主 Issue 已 `CLOSED` 且原生状态为 `Done`、且通过 `gh-issue-ops.mjs verify-issue --issue <N> --expect-status Done`（或 `verify-spec`）；仅当遇到需要外部人工审批的 GitHub 硬分支保护或触发硬熔断时，才允许保留未合并 PR 并上报。
8. **既有问题与非目标缺陷直接根治（严禁只报不修）**：排查、测试或巡检过程中顺路发现的**任何既有缺陷、基线测试红灯、工具链/IPC 阻断或上游子仓库问题，一律直接根治并验绿合入**，绝不允许只汇报不修复：
   - **严禁借口搁置**：**严禁以“属于 `main` 既有问题 / 与本次改动无关 / 留待后续工单”为由只汇报不修复**或推给 Backlog 吃灰。
   - **简单/局部问题**：直接在当前分支顺手一并根治并验绿。
   - **复杂/跨模块或上游子仓库问题**：归集进当前主 Spec（或按 `to-spec` → `to-tickets` 在上游仓建立规范 Spec/工单，经 `verify-issue` / `verify-spec` 校验）并派发有界子 Agent 彻底根治、验绿并合并进默认分支（涉及上游子仓库时严格按单向隔离先修合子仓，再同步父仓指针）。
   - **唯一允许暂停边界**：仅当修复过程命中硬熔断红线时才允许暂停上报。非缺陷类的纯粹远期重大架构演进方向仍可记录 `spec` 提案（`Backlog`）并在阶段 4 总结中带出。
9. **步数压缩 4 条规则（高吞吐护栏）**：最大化压榨主代理单回合步数与子代理配额，使大规模多波次编排保持高吞吐：
   - **聚合脚本优先铁律（Batching-First）**：主代理批量建 Spec + N 张工单、合并整波 PR + 核验 `MERGED` + 关单，必须写成**单次聚合脚本一步完成**，严禁逐个串行调用 `gh`；派发整波子代理与 `conversations:read` 读取整波结果强制同回合并发。
   - **固定 4–5 槽位复用子代理池（Worker Pool）**：优先维护 **4–5 个固定子代理槽位**（如 `Griller/Reviewer` + `Worker-1..3/4`），每波结束后通过 `send_message` 复用已完成槽位领取下一波工单或终验，避免触及新建子代理上限并减少错峰空检损耗。轻量建单（Wayfinder 地图绘制、Spec/工单拆票）与单文件文档工单直接在主上下文执行，强关联调研拆为 2–3 个研究包，QA 分片控制在 **3–5 批**。
   - **子代理推送前强制 `rebase`**：要求实现/修复子代理在 `git push` 开 PR 前先 `git fetch && git rebase` 到目标分支最新 tip，尽量消除合并漂移冲突返工。
   - **同边界合包引用**：严格遵循 `to-tickets` 中的 `autopilot` 同边界合包粒度约束——同 crate、同巨型文件写锁（`giant_file_locks`）或同类配置文件内的小缺陷/小改动合包为 **1 张工单**。

## 全自动覆写契约（保留全部原子子技能手动能力）

所有底层原子技能（`wayfinder`、`six-thinking-hats`、`grilling`、`grill-with-docs`、`qa-accept`、`research`、`prototype`、`to-spec`、`to-tickets`、`implement-spec`、`code-review`、`template-sync`、`subrepo-sync`、`handoff`、`verify-routing`、`dagu`、`pr`、`tdd`、`wait-what`）保持独立不变，供用户随时手动调用。当 `autopilot` 调度子 Agent 执行相关阶段时：
- 完整复用对应子技能的产物格式、确定性脚本（`gh-issue-ops.mjs`、`pengj-templates-cli`）、标签/原生 Status 规范与验证路由；
- **`autopilot` 显式覆写**所有 HITL 停步、人工方案确认、“制图后停下”、“每会话仅解一单”、“止步于工单就绪”以及“止步于 PR Ready for Review”的约束（硬熔断除外）。

## 三态检查点自动续跑协议（外部看门狗契约）

为跨平台单回合步数上限实现无限续航，并杜绝中途截断、上下文压缩失忆与死循环：

1. **软预算波次边界主动交棒**：严禁等到撞死平台硬步数上限（如 120 步）被截断；每完成 **1–2 个大阶段**或感知剩余步数不足（如收到步数余量提醒 / 余量约 15–20 步）时，**停止开启新波次**，先收口当前波次并外置检查点，主动结束本回合。
2. **干净事务边界硬要求**：仅在当前波次**无活跃后台子代理**、阶段结论与合并结果均已落盘后，才允许输出续跑哨兵。
3. **外置检查点防上下文压缩失忆**：输出续跑哨兵前，必须将精确状态指针（主 Spec 编号、已合并 PR、下一波待派工单、可复用子代理槽位 ID/角色与下一步动作）写入主 Spec Issue 的检查点评论或约定状态文件；收到 `"继续"` 后**首步读取检查点恢复**，实现零失忆续跑。
4. **严格三态哨兵格式**：每次 Autopilot 回合结束时，必须将以下三态之一作为**回复的最后一行独占输出**（前后不得附加标点、列表符、引号或代码块包裹，以便外部脚本精确正则匹配）：
   - `AUTOPILOT_CONTINUE:<step_fingerprint>` — 当前波次已干净收口并外置检查点，等待自动续跑（例如 `AUTOPILOT_CONTINUE:spec=305,wave=2,done=1270+1271,next=wave3`）。
   - `AUTOPILOT_BLOCKED_HUMAN:<reason>` — 命中硬熔断红线（不可逆数据风险、外部付费/凭据、纯主观 S3 审美拍板、或连续自愈无进展）。
   - `AUTOPILOT_DONE` — 全部验绿合并、关单与终验完成。
5. **配套外部看门狗脚本约束建议**：外部自动续跑脚本应强制配置 `MAX_AUTO_CONTINUES` 上限，并在**连续两次 `<step_fingerprint>` 完全相同（无前进）**时立即强制熔断停机告警。

## 渐进式参考文档（按需读取）

- **实证先行、对抗式 Grill、原型/基准裁决、既有问题直接根治与熔断边界**：[references/decision-and-evidence.md](references/decision-and-evidence.md)
- **子 Agent 角色矩阵、固定槽位池、步数压缩、QA 分片/复用、漂移回派变基与有界上下文接力协议**：[references/subagent-relay.md](references/subagent-relay.md)
- **全账号动态仓库发现、依赖拓扑与级联直合协议**：[references/cross-repo-topology.md](references/cross-repo-topology.md)

## 自适应四档执行状态机

### 阶段 0：强制实证进场（全档位必经）
1. 拉起全新上下文的 **侦察子 Agent（Scout）** 读取目标仓库 `AGENTS.md`、`GLOSSARY.md`、相关 ADR、问题代码路径与 `verify-routing` 环境分级，将精炼事实写入临时笔记（若为 `/autopilot /qa-accept` 或 `/qa-accept --auto`，直接进入 **Q 档**）。
2. 按复杂度与不确定性自动分流至四档之一：

| 档位 | 命中条件 | 执行路径 |
| :--- | :--- | :--- |
| **A 档（极小清晰改动）** | 极小单行 typo/笔误，或单一切片可闭环、根因已实证且零方案分歧（非极小改动优先走 `to-spec` → `to-tickets`） | 原地规范化/建主 Issue（`verify-issue --expect-status "In progress"`）与分支 → 实现子 Agent（`tdd`）→ 独立 `code-review`（+ 修复）→ 远程验证（`verify-routing`）→ 强制直合默认分支并验 `verify-issue --expect-status Done` → 下游级联 |
| **B 档（明确中大型需求）** | 目标清晰但需多切片并发、架构重构或存在 ≥2 个候选方案 | 调研（遇分歧强制先跑原型/基准）→ 对抗式 Grill（`Griller ↔ Commander`）→ `to-spec` → `to-tickets`（`gh-issue-ops.mjs verify-spec`）→ 并发实现与合并 → 独立 `code-review`（+ 修复）→ 远程验证 → 强制直合默认分支 → 下游级联 |
| **C 档（迷雾/大型架构变更）** | 问题边界模糊、涉及多维架构博弈或跨仓演进 | 不停步 `wayfinder` 接力（`wayfinder:map` + 循环推进 `research` / `prototype` / `grilling` / `task` 直至迷雾清零）→ 对抗式 Grill → 无缝转入 **B 档**（`to-spec` → `to-tickets` → `implement-spec`）→ 强制直合默认分支 → 下游级联 |
| **Q 档（QA 巡检驱动档）** | 通过 `/autopilot /qa-accept` 或 `/qa-accept --auto` 触发 | 极薄总控 + 串行分片 QA 子代理（3–5 批，真机零破坏隔离）→ 唯一 `Backlog` 草稿 `spec` 原地归集 → 对抗式 Grill（`Griller ↔ Commander`）→ `to-spec` 定稿 → `to-tickets`（`verify-spec`）→ `implement-spec` 并发修复与统一合并 → 合后终验与水位线推进 → 下游级联 |

### 阶段 1：自主规划、对抗式 Grill 与实证决策

#### 1.1 Wayfinder 全自动不停步接力协议（C 档）
进入 **C 档** 时，`autopilot` 显式覆写 `wayfinder` 的全部 **4 处停步点**（“只做规划不直接施工”、“制图后停下”、“每次会话绝不解决超过一张工单”、“`grilling`/`prototype` HITL 停步”）：
1. 在主上下文绘制 `wayfinder:map` 与首批子工单后**不停步**，立即进入持续前沿循环直至 `Not yet specified` 全部毕业且所有子工单关闭：
   - **`wayfinder:research`** → 并发 **调研子 Agent（Researcher）**（按模块打包为 2–3 个研究包），将带引用结论沉淀至一次性 `research/<name>` 笔记/分支；
   - **`wayfinder:prototype`** → **原型子 Agent（Prototyper）** 构建一次性 Spike / Benchmark（重型编译与基准按 `verify-routing` 路由至 Dagu 或远程 CI）并记录量化证据；
   - **`wayfinder:grilling`** → 触发下方**对抗式双代理 Grill（`Griller Subagent ↔ Commander`）**（严禁在同一上下文内自问自答）；
   - **`wayfinder:task`** → **AFK 任务子 Agent** 独立完成前置解锁动作并记录产出事实（仅命中硬熔断时暂停上报）。
2. 每完成一张工单即发布解决评论、关闭工单、向 `Decisions so far` 追加指针、毕业新清晰的迷雾，并立刻派发下一波前沿工单。
3. 迷雾清零且全部决策工单关闭后，无缝衔接 `to-spec` → `to-tickets` → `implement-spec` 并发实现与强制直合。

#### 1.2 串行分片 QA 巡检与唯一草稿 Spec 归集（Q 档）
进入 **Q 档**（`/autopilot /qa-accept` 或 `/qa-accept --auto`）时：
1. 严格执行 `qa-accept` 的 5 段式编排骨架与真机零破坏安全红线（隔离 worktree、共享 `CARGO_TARGET_DIR` + `bque` 排队、Windows 共享 target 禁 `sccache`、真机硬件 GPU 与云端 Lavapipe 自动切换）。
2. 将验收范围切分为 **3–5 个串行批次**，逐批派发有界 **QA 分片子 Agent** 执行，主上下文保持极薄。
3. **严禁每批建零散裸 `bug` Issue**：首次发现缺陷时建立**唯一 1 份 `Backlog` 草稿 `spec` Issue**（`spec(<scope>): ...`），后续每批发现的缺陷与日志/截图证据原地追加至该草稿 `spec`。
4. 全部批次巡检完成后，对归集完成的草稿 `spec` 执行**对抗式双代理 Grill**，锁死根因聚类、无冲突文件边界与验收门禁，随后按 `to-spec` 定稿并经 `to-tickets` 拆分并发修复工单（通过 `verify-spec`）。

#### 1.3 对抗式双代理 Grill 协议（`Griller Subagent ↔ Commander`）
在 **B / C / Q 档**（以及任何存在方案歧义的决策点），用双代理对抗消除确认偏误且不中断全自动流水线：
1. 主代理（Commander）拉起全新上下文的 **Griller 子代理**（加载 `grilling` / `grill-with-docs`），传入草稿 `spec`、调研笔记、ADR 与 `GLOSSARY.md` 指针。
2. Griller 以严苛 Staff Engineer 视角按需实读源码与文档，每轮向主代理批量抛出 **3–5 个最尖锐的未决决策问题**（严禁逐题单问，每题附代码实证与明确推荐选项）。
3. 主代理基于全局上下文、已关闭的 Research/Prototype 实证与 ADR/GLOSSARY 约束逐条果断作答（严禁为回答 Grill 下场读大段源码），并通过 `send_message` 回传给**同一个 Griller**。
4. 最多 **2–3 轮**收敛至 Griller 输出哨兵标记 `GRILL_CONVERGED` 及结构化**《拷打裁决纪要》**（已决方案、淘汰方案与理由、ADR/GLOSSARY 更新项、残余约束），直接喂给 `to-spec` 定稿。
5. 仅当问题命中硬熔断红线（不可逆数据风险、外部付费/凭据、纯主观 `S3` 审美拍板）时，才暂停上报人类拍板。

#### 1.4 顾问团、原型基准与 Spec/工单发布
- **多视角顾问团（`six-thinking-hats`）**：在 **B / C 档**遇到复杂问题、产品体验痛点、跨角色权衡或迷雾需求需要跳出单一工程视角彻底梳理透彻时，主动调用 `six-thinking-hats` 技能召开真正的德博诺平行思维会议（自动在专属 GitHub Issue 中逐帽留档并在蓝帽收口后自动关闭），直接以会议结论输入 Grill / Spec / ADR 拍板。
- **量化原型**：凡存在 ≥2 个可行方案且涉及性能、内存、接口演进或边界行为差异时，必须先派 **原型子 Agent（Prototyper）** 做一次性 Spike / Benchmark（重型编译与真机性能按 `verify-routing` 路由至远程 CI 或 Dagu），以量化数据拍板。
- 概念与不可逆权衡落定时，同步更新 `GLOSSARY.md` 并起草/替代对应 ADR。
- 按 `to-spec` 规范发布定稿 Spec（`Backlog`），按 `to-tickets` 规范（含同边界合包规则）拆分为垂直曳光弹工单，并用**单次聚合脚本**完成批量建单、`gh-issue-ops.mjs` 原生父子/阻塞绑定与 `Todo` 流转，执行 `verify-spec` 确认 100% 完整。

### 阶段 2：有界上下文实现、既有问题直接根治与远程验收
- 创建集成分支（或按严格无交集文件边界并发独立 PR 分支），同回合并发派发 **固定槽位池（Worker Pool）实现子 Agent**（独立 worktree、`tdd`、真正动工时切 `In progress`），并要求每个子代理在 `git push` 开 PR 前强制执行 `git fetch && git rebase` 至目标分支最新 tip。
- 同回合并发 `conversations:read` 收齐整波结果，由**单次聚合合并核验脚本**或 **合并子 Agent（Merger）** 合并进集成分支；首次合并后立即开启 Draft PR（关联关闭父 Spec 与全部子工单），并通过 `send_message` 立刻复用空闲槽位领取新解锁的前沿工单。
- **主干漂移冲突回派纪律**：合并期间若 `main` 漂移导致 PR 冲突，主代理直接通过 `send_message` 向对应修复/实现子代理发回溯消息执行变基与复验，**严禁主代理下场手解代码冲突**。
- 强制执行**既有问题与非目标缺陷直接根治**（见 `references/decision-and-evidence.md`）：排查、实现、测试或审查过程中顺路发现的**任何既有缺陷、基线测试红灯、工具链/IPC 阻断或上游子仓库问题，一律直接根治并验绿合入**（严禁以“属于 `main` 既有问题 / 与本次改动无关 / 留待后续工单”为由只汇报不修复）。
- 任何子 Agent 命中重试次数/任务膨胀/阶段切换阈值时，强制触发 **`handoff` 接力**（见 `references/subagent-relay.md`）；若感知主代理步数余量紧张，严格在波次边界按**三态检查点自动续跑协议**收口交棒。
- 全部工单合入后将 Spec 与工单切为 `In review`，由独立 **审查子 Agent（Reviewer）** 执行 `code-review` 与架构健康度门禁，再派/复用 **修复子 Agent（Fixer）** 一次性清零所有问题。
- 严格按 `verify-routing` 完成远程验证（已配置高性能 PC Dagu 节点时，研发验证与最终验收默认全走 Dagu Windows + 同机 WSL2 Linux，直接跳过慢速云端 CI，仅当仓库存在 GitHub 硬分支保护要求 `ci/*` 时才在 Dagu 全绿后临合并前触发一次云端 CI；未配置 Dagu 时回落公开仓原生 GitHub Actions CI 或私有仓同组织 `ci-worker`）。**严禁带红灯强行合并**。

### 阶段 3：强制直合默认分支、合后终验与联邦下游级联
- **主仓库硬性合入门禁**：
  1. 将 PR 转为 Ready for Review，按目标仓库允许的线性合并方式（优先 `rebase` / `squash`，仅仓库限制时回退 `merge`）**实际执行合并进默认分支**；整波多 PR 合并与核验关单使用带 `set -e` 的单次聚合脚本完成。
  2. **合后强制核验与合并关单防呆**：**严禁将 `gh pr merge` 与 `gh issue close` / `set-status Done` 拼在同一条未设 `set -e`（或等价错误中止）的命令链中**；必须先执行合并并经 `gh pr view <N> --json state,mergedAt -q '.state == "MERGED"'`（或 REST API `.merged == true`；注意 `gh pr view --json` 不含 `merged` 字段）确认默认分支 HEAD 已推进后，才允许执行 Issue 关闭与 `set-status Done`。随后确认主 Issue 状态为 `CLOSED`（若关闭关键词未自动关闭则显式关闭）、原生 Status 已切为 `Done`，并运行 `node .agents/skills/setup-matt-pocock-skills/scripts/gh-issue-ops.mjs verify-issue --issue <N> --expect-status Done`（B/C/Q 档运行 `verify-spec`）通过。**主 PR 仍处于 OPEN 或 `verify-issue`/`verify-spec` 未通过时严禁进入阶段 4 汇报**（除非命中需要外部人工审批的硬分支保护）。
- **Q 档合后终验与水位线推进**：全部修复 PR 合并进默认分支后，执行合后终验（优先通过 `send_message` 复用已完成槽位以节约会话额度），清理临时 worktree/DAG，确认 100% 绿灯后再推进 QA 水位线。
- **联邦下游级联**：若本次合入涉及 `pengj-templates` 或任意上游库/子仓库，立即触发**联邦下游级联**（见 `references/cross-repo-topology.md`）：动态扫描可访问账号/组织下的受影响仓库，按拓扑序逐仓拉起独立子 Agent 执行同步/破坏性适配/审查/CI 验收，并**逐仓执行合并 + 核验 `state == "MERGED"`（或 REST `.merged == true`）** 进各自默认分支。

### 阶段 4：最终交付总结（`wait-what` 风格）与三态哨兵收口
严格按照 **`wait-what` 技能风格**撰写收尾总结：先给清晰上下文、使用简明受控技术语言（ASD-STE100 风格）并统一使用仓库 `GLOSSARY.md` 中的通用术语。必须满足以下 4 条硬要求：
1. **开头直明目标**：首句先说明本次任务要达成的目标是什么，防止对话过长导致用户第一眼不知道在干什么。
2. **只说重点，不写细节**：只交代核心结果（含 QA 巡检/下游级联结果）、顺路发现的**非缺陷类重大架构改进建议**（如有），以及硬熔断/硬分支保护阻塞点（如有）；**不写**实现过程、改动文件明细与排错细节。
3. **必填主 PR 与主 Issue，不列子项**：必须明确写明**合并了哪个主 PR**（进默认分支）与**关闭了哪个主 Issue**（附编号/链接）；**不要列出子 Issue 和子 PR**。
4. **末行三态哨兵**：回复最后一行必须独占输出精确三态哨兵（`AUTOPILOT_DONE` 或 `AUTOPILOT_BLOCKED_HUMAN:<reason>`；波次软预算主动交棒时输出 `AUTOPILOT_CONTINUE:<step_fingerprint>`）。