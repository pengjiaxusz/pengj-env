---
name: qa-accept
description: >-
  通用 Agent 自动化验收与自愈工作流：串联 L1/L2 单元测试、L3 无头渲染回归与 L3.5 云端 Windows 2025 双屏真桌面验收（Lavapipe + VDD 1080p 副屏 + live-desktop 实时 /screenshot、/uia 控件树、/burst-shot 连拍与热工作区增量重编），按 S0–S3 分级裁决并执行防假绿铁律。
  Triggers: /qa-accept, qa-accept, 自动化验收, 桌面验收, 视觉验收, 批量自愈.
---

<!-- PENGJ_TEMPLATE_START -->
# QA Accept — 通用四级云端验收与现场自愈工作流

面向所有桌面 GUI、图形渲染、安装器与系统工具项目，在不依赖物理真机的前提下，在云端 CI 内完成从逻辑单测到真实 Windows 2025 双屏桌面的端到端验收闭环。

## 1. 四级验收金字塔

1. **L1 / L2（确定性逻辑与契约）**：按 `verify-routing` 执行单测、集成测试与静态门禁（`nextest`、`clippy`、`gate`）。
2. **L3（批处理无头渲染回归）**：运行项目既有的离屏/无头测试（如 Linux Mesa Lavapipe、`offscreen-test`、`--headless-smoke`、`parity-smoke`），低成本拦截布局、几何与状态机回归。
3. **L3.5（云端 Windows 2025 双屏真桌面验收）**：凡涉及真实 Win32 窗口协议（无边框最大化/还原/最小尺寸/DWM 边界/跨屏 1080p 移动）、焦点与浮层 Z-Order、GUI 安装器静默安装卸载、全局热键/窗口自动化，或 L3 出现难以靠静态图定位的复杂 `S0`/`S1` 缺陷，直接升级至 `live-desktop.yml`（私有仓走 `<org>/<worker>`，公开仓走本仓调用壳 → `live-desktop-reusable.yml`）。
4. **L4（物理真机不可约简硬边界）**：仅保留软光栅与虚拟化 Runner 确实无法观测的物理项——物理显卡厂商驱动特异 Bug、硬件视频解码（DXVA2/D3D11VA/NVDEC）、120Hz/VRR/HDR 手感与真实普通用户 UAC/Defender 拦截。

## 2. L3.5 云端常驻真桌面验收规程（`live-desktop`）

1. **编译一次、热机常驻**：按需触发 `live-desktop.yml`（`runner=windows-2025`、`enable_lavapipe=true`、`enable_vdd=true` 扩展 `1920x1080@60Hz` 副屏 `\\.\DISPLAY2`，默认 `transport=auto`（优先 `cloudflared` 零 GitHub API，失败回退带 ETag 的 `github-relay`），可用 `startup_cmd` 完成首次构建）。
2. **使用 `live_desktop_client.py --repo <owner/repo> --run-id <RUN_ID>` 步进验收与排障**：
   - `wait` → `status`（确认双屏就绪）→ `app start` 拉起真实 GUI 程序；
   - `window list/focus/maximize/restore/move` 实测真实 Win32 窗口协议与跨屏 1080p 布局；
   - 优先调用 `uia` 导出窗口 UI Automation 控件树（`name`、`automation_id`、`rect`、`enabled`、`focused`）获取精确控件坐标，避免盲估像素；
   - 使用 `input click/double_click/right_click/wheel/keys` 驱动真实交互；
   - 使用 `screenshot --mode display2|window` 抓单帧 PNG 视觉验收，或 `burst-shot --count 5 --interval-ms 250` 连续抓帧检测闪烁、动画卡顿与大分辨率重绘收敛；
   - **热工作区增量重编**：推送修复提交后，直接执行 `git-sync --ref <branch>` + `exec "<增量构建命令>"` 原地复验，避免反复冷启动 Runner。
3. **强制退场**：验收完毕立即调用 `shutdown` 释放 Runner 并自动销毁私有草稿 Release（`ci-live-sessions`）中的临时握手资产。

## 3. 缺陷分级（S0–S3）与防假绿铁律

- **`S0` / `S1`（崩溃、窗口/焦点异常、目标控件缺失、状态错误、严重视觉裁切/遮挡）**：必须自动修复并补充回归测试，单轮最多连续自愈 **3 波**。
- **`S2`（局部观感瑕疵）**：在验收报告中给出明确改进建议，不擅自扩大改动面。
- **`S3`（主观审美取舍）**：严禁自动改代码，产出简明选项交由人类拍板。
- **防假绿铁律**：
  1. 严禁只凭进程 `exit_code == 0` 判绿——必须结合真实像素截图（`screenshot`/`burst-shot`）与非空窗口/UIA 状态核验；
  2. 严禁静默跳过找不到的窗口或控件——预期元素缺失一律判 `S1` 阻断；
  3. 正反例双验：除验证正向交互生效外，必须验证关闭、还原、移出悬停或卸载清理后的状态回收。

## 4. PR 视觉交付规范（`gh pr comment --attach`）

- **按改动类型触发**：仅当 PR 包含 UI、布局、窗口或交互改动时，使用 `gh pr comment <PR> --attach <文件>` 附带 **1–4 个精选成品视觉文件**（改前/改后对比图、1080p 真桌面截图或 `<= 10s` H.264 MP4/GIF，单文件 `< 10 MB`），方便在手机 GitHub App 直接看图验收；纯后端/重构/文档 PR 跳过。
- **过程帧与成品分离、禁止盖楼**：高频调试帧（`burst-shot` 原始帧、日志包）继续走私有草稿 Release（`ci-artifacts` / `ci-live-sessions`）自动清理；同一 PR 多轮迭代时编辑更新同一条视觉验收评论（`--edit-last`），不重复盖楼。
- **私有仓零泄漏**：私有项目的截图与录屏只允许贴在目标私有仓 PR 下，严禁贴到公开 `ci-worker` 代理仓或公开仓库。
<!-- PENGJ_TEMPLATE_END -->
