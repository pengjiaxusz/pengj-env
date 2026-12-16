<!-- PENGJ_TEMPLATE_START -->

# pengj-env 编码规范
- **构建与测试**：统一走 `just check` / `just test`；定向测试一律用 `cargo nextest run`（禁用 `cargo test`，`--doc` 除外）。在**免编译环境**（非 CI 虚拟机且总内存 `<= 4 GiB` 或可用 `< 3 GiB`）下**严禁**本地运行 `cargo check`/`clippy`/`test`，仅本地跑秒级非编译门禁，若已提供高性能 PC Dagu 节点则默认全走 Dagu（Windows + 同机 WSL2 Linux）直替慢速云端 CI（仅硬分支保护要求 `ci/*` 时临合并前触发一次云端 CI），未提供 Dagu 时回落云端 CI（公开库走自身 CI，私有库走同组织 `ci-worker`，详见 `verify-routing` 与 `dagu` 技能）。
- **Rust 风格与静态检查**：编写地道 Rust，默认满足 `clippy::all`（`-D warnings` 零告警）并保持 `clippy::pedantic` 意识，遵循官方 Rust API Guidelines、Microsoft Pragmatic Rust Guidelines 与 Google Rust Style Guide（禁用 glob import、库代码避免 `unwrap`/`expect`、优先 `#[expect]` 替代 `#[allow]`）；与项目自身约定（含中文编程及本块外规则）冲突时以项目约定为准。
- **增量检查与测试布局**：日常迭代优先运行 `just clippy-affected`（或 `cargo clippy --no-deps -p <crate>`）与 `cargo nextest run -p <crate>`；已有 `tests/integration/main.rs` 或分片 `tests/integration_*/main.rs` 的 crate 新增集成测试时，一律并入既有分片（`mod foo;`），禁止在 `tests/` 根目录新增散落 `.rs` 测试二进制。
- **第三方依赖特性统一（`cargo-hakari`）**：若仓库存在 `.config/hakari.toml`，仅在修改 `Cargo.toml` 依赖、增删工作区成员或升级子模块导致 `Cargo.lock` 变动时，提交前运行 `just hakari`（`cargo hakari generate && cargo hakari manage-deps -y`）；纯 `.rs` 源码改动无需运行。
- **依赖迁移静默自动升级**：只要仓库存在 `.pengj-templates/migrations.toml` 且任一已登记上游满足 `current_ref != last_migrated_ref`，无需人工提醒或二次请示，静默运行 `dependency-migrate` 消化 `(old_ref, new_ref]` 区间内的全部 `docs/migrations/*.md` 账本条目、完成适配并推进 `.pengj-templates/migrations.toml` 水位线；同时，在普通无关功能或修 bug PR 中**严禁**擅自拉取远端新版本 bump 上游依赖。
- **代码注释**：注释强制中文，专有名词保留英文。
- **代码语言守卫**：代码与字符串一律英文（中文仅限注释）；例外标 `lang-ok` / `lang-allow`，自检跑 `just gate-check`。
<!-- PENGJ_TEMPLATE_END -->


<!-- 项目专属规范写在下方（块外，模板更新时保留）。 -->

## Agent skills

### Issue tracker

Issue 与 Spec 存放在本仓库的 GitHub Issues（`pengjiaxusz/pengj-env`），常规读写使用 `gh` CLI，结构化写操作统一通过 `gh-issue-ops.mjs` 执行。详见 `docs/agents/issue-tracker.md`。

### Triage labels

沿用受管工件标签与默认例外分诊标签（`needs-triage` / `needs-info` / `ready-for-human`），工作流状态由 GitHub 原生 Issue Status 承载。详见 `docs/agents/triage-labels.md`。

### Domain docs

单上下文（single-context）：仓库根目录 `GLOSSARY.md` + `docs/adr/`（已维护 `GLOSSARY.md` 与 `ADR-0001`~`ADR-0008`）。详见 `docs/agents/domain.md`。

### 界面密度档位与设计决策指针（Balanced 工作台）

- **默认密度档位**：`pengj-env-gui` 以 **Balanced** 为主干（Tasks / Env Sync / App Shims / Config / Bootstrap 视图，`4 / 8px` 步距、`28–32px` 控件、壳层 `Mica` + 主内容区纯色）；Logs 与差异检视可局部降档 **Compact**，系统/设置卡片按需切换 **Spacious**（遵循 `win11-settings-design`）。
- **组装与控件选型真源**：`unbound-ui-design-guide` 技能（真源位于 `submodules/unbound-ui/.agents/skills/unbound-ui-design-guide/`，经 `.pengj-templates/subrepo.toml` 的 `expose_skills` 投影至根仓 `.agents/skills/`；单次任务按场景仅读 1–2 个分片）。
- **设置页与图标真源**：设置页像素级契约遵循 `win11-settings-design` 技能；图标 T0–T4 五层克制分层遵循 `submodules/unbound-ui/docs/icon-style-guide.md`。
