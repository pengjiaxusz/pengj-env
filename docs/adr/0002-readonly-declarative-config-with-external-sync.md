# 只读声明式配置与外部同步解耦

**Status**: accepted

`pengj-env` 从平台标准配置目录读取主 `config.toml` 及可选的 `config.d/*.toml` 分片，通过 `os` / `hostname` / `profile` 条件筛选本机生效任务，并监听文件变更自动热重载；所有跨机同步与版本管理完全交由外部 dotfiles 工具（如 chezmoi 或 Git），`pengj-env` 绝不反向改写用户配置文件。

## Considered Options

- **内置 Git 同步与配置模板渲染**：放弃。会与成熟 dotfiles 工具产生严重职责重叠与双向写入冲突，并显著增加运行时复杂度。

## Consequences

- 配置加载层必须具备确定性的分片合并顺序、冲突检测（如重复任务名）与校验失败回滚（保留上一份有效配置）能力。
- UI 或 CLI 未来如需支持临时开关/重启，运行时状态必须单独落在状态目录，不能回写破坏声明式配置文件。
