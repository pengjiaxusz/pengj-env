# .pengj-templates/just/subrepo.just — 子仓库配方（subrepo 层托管，模板更新整页覆盖）
# 登记表 `.pengj-templates/subrepo.toml` 是唯一事实源；下面两条配方都把活交给 CLI，技能、配方与体检命令因此不会对「有哪些子仓库」产生分歧。

# 把登记表渲染成人类可读的清单（名称、相对路径、依赖模式、上游跟踪分支）
subrepo-list:
    @pengj-templates-cli subrepo list --dir .

# 体检：嵌套工作区红线、子模块就绪状态、依赖模式自洽
subrepo-check:
    @pengj-templates-cli subrepo check --dir .