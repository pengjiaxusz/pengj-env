---
name: ship
description: >-
  端到端交付一条龙：先交互完成 grill-with-docs 对齐共识，确认后全自动贯通 to-spec → to-tickets → implement-spec，直到 PR Ready for Review。
disable-model-invocation: true
---

# 一条龙交付（Ship）

一次调用跑通从想法打磨到 PR Ready for Review 的完整链路：

`grill-with-docs（人在回路）` → **共识闸门** → `to-spec` → `to-tickets` → `implement-spec`（全自动无人值守）。

issue tracker 配置应当已经提供给你；如果没有，请提示用户先运行 `/setup-matt-pocock-skills`。

## 阶段 1：交互式追问与领域建模（HITL）

1. 先后调用两次 Skill 工具：一次 `"grilling"`，一次 `"domain-modeling"`。
2. 按轮次推进设计树直到前沿为空；概念落定时就地更新 `GLOSSARY.md` 并在满足条件时提议 ADR。
3. **把测试接缝确认前移到追问尾声**：在结束阶段 1 前顺手提出高层测试接缝（优先复用现有接缝、数量越少越好），避免阶段 2 中途停下来再问一次。
4. **绝不**替用户自问自答。必须等用户明确确认“达成共识 / 开始执行”后，才进入全自动后半段。

## 阶段 2：发布 Spec（全自动）

用户确认共识后，直接按 `/to-spec` 规范执行，**不再停下来追问或二次确认**：

1. **原地升级**：如果本次对话源自一个已有的想法 issue，直接**原地更新**该 issue（将标题规范化为 `spec(<scope>): <简明标题>`，在 `## 补充说明` 中保留原想法要点，正文替换为标准 spec 模板）；否则新建 spec issue。
2. 贴上 `spec` 标签（**不要**贴 `ready-for-agent`，也不要贴 `enhancement` 等 GitHub 默认噪音标签）。
3. 通过 `node .agents/skills/setup-matt-pocock-skills/scripts/gh-issue-ops.mjs set-status` 确保 spec 原生状态为 `Backlog`。

## 阶段 3：拆分并发布工单（全自动）

紧接着按 `/to-tickets` 规范执行，**跳过切片方案人工确认直接发布**：

1. 将 spec 拆分为垂直曳光弹工单（大范围重构采用扩展—收缩序列）。
2. 每张工单统一命名：`<type>(<scope>): [i/N] <端到端行为标题>`（`<type>` 取 `feat|fix|refactor|test|docs|chore`）；**严禁**把 `Q1, Q2` 等内部追问编号写进标题。
3. 按依赖顺序（阻塞者在前）逐一创建工单，每张贴上对应的 `ticket:<type>` 标签（不贴 `ready-for-agent`）。
4. 对每张工单必须调用 `gh-issue-ops.mjs` 完成确定性绑定与校验：
   - `link-sub-issue --parent <spec> --child <ticket>`（带读回校验；禁止静默降级为正文 `Part of #N`）
   - `link-blocked-by --child <ticket> --blocker <blockers>`（带读回校验；禁止静默退化为纯文本 `Blocked by`）
5. 全部工单创建并绑定校验通过后，调用 `gh-issue-ops.mjs set-status --status "Todo"` 将 **spec 与所有子工单** 统一转为 `Todo`（**严禁**提前批量设为 `In progress`）。
6. 开工前执行 `gh-issue-ops.mjs verify-spec --spec <spec>` 确认父子关系、阻塞边、标签与状态 100% 完整。

## 阶段 4：并发实现与提交 PR（全自动）

紧接着按 `/implement-spec` 执行：

1. 读取已校验的任务图，创建集成分支。
2. 为前沿（`blocked_by == 0`）工单拉起独立 worktree、全新上下文窗口的实现者 subagent。
3. **严格 WIP 状态**：只有当某张工单的实现者 subagent **真正动工时**，才调用 `gh-issue-ops.mjs set-status --status "In progress"` 将该工单（及首张开工时的父 spec）切为 `In progress`。
4. 通过合并者 subagent 将完成的工单合入集成分支，首次合并后立即开启草稿 PR（标注关闭父 spec 与全部子工单），并立刻拉起新解锁的前沿工单。
5. 全部工单合入集成分支后，调用 `gh-issue-ops.mjs set-status --status "In review"` 将 **父 spec 与所有已完成工单** 转为 `In review`，在集成分支上执行 `code-review`，并用全新实现者 subagent 集中修复全部评审意见。
6. 将草稿 PR 标记为 **Ready for Review**，清理所有实现者 worktree，向用户汇报最终 PR 链接、spec/工单状态汇总与验证结果。