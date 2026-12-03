# 基于本机 ACL 与具名白名单的提权代理安全模型

**Status**: accepted

`Service` 中的 `ElevationBroker` 默认采用“本机 IPC ACL 严格限定当前用户 SID/UID + 仅允许启动配置清单中已具名声明的 `Elevated` 任务（禁止任意命令透传）”的信任模型，同时提供可选的 `strict_elevated_acl` 开关供高安全环境收紧至仅管理员可写目录。

## Considered Options

- **强制仅管理员可写目录 + 人工哈希授权（`trust`）**：放弃作为默认模式。在个人多机通过外部 dotfiles 工具自动同步配置的场景下，每次更新提权任务都要求手工提权确认会显著破坏自动生效体验。

## Consequences

- `ElevationBroker` 的 IPC 请求体只能携带任务名（`task_name`），严禁接受客户端传入的 `command` / `args` / `env` 覆盖。
- 开启 `strict_elevated_acl` 时，`Service` 仅加载系统只读/管理员可写目录中的提权任务声明。
