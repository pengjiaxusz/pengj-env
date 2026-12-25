# 声明式用户级 Dotfiles 三方对账引擎

**Status**: accepted

我们将核心用户配置文件的跨机与多账号同步（`DotfileSync`）收口进 `pengj-env` 既有的声明式 TOML 配置体系（`config.d/*.toml` 与 `hosts/<hostname>/config.d/*.toml` 中的 `[[dotfiles]]`，支持 `os` / `hosts` / `users` / `profiles` 四维过滤与按 `id` 分层覆盖），取代独立的 `chezmoi` 仓库与双套同步工具链；同时严格限定在 User 作用域运行，采用基于 SHA-256 三方哈希清单（`<user_state_dir>/dotfiles-manifest.json`）的增量对账，确保永不静默覆盖宿主机上的本地改动。

## Considered Options

- **在 `pengj-env-config` 中编写独立的幂等 PowerShell 脚本（不改 `pengj-env` 核心代码）**：放弃。脚本层无法复用 `pengj-env` 既有的主机/用户/画像过滤、变量展开与跨平台抽象，且缺乏三方哈希状态保护，长期演进仍会退化为脆弱的二次工具链。
- **在 `pengj-env` 中引入重型模板引擎（如 Tera/Handlebars）渲染 `.tmpl` 文件**：放弃。将真实配置文件改为 `.tmpl` 会破坏编辑器高亮、LSP 校验与原地 `symlink` 编辑体验；跨机差异优先由工具原生能力解决（如 Git 的 `[include]` 与 `PATH` 解析），保持配置仓中 100% 为合法可读的原始配置文件。
- **全部文件强制使用 `symlink` 或全部使用朴素单向 `copy`**：放弃。对会被应用原子重写的文件（如 Windows Terminal `settings.json`、Clash 订阅清单）强制软链易被原子替换冲断或因 `ProgramData` 权限受阻；而朴素单向 `copy` 会在同步时静默覆盖用户刚在本机界面修改的配置。

## Consequences

- `LoadContext` 新增内置展开变量 `${HOSTNAME}`、`${USERNAME}` 与 `${DOCUMENTS}`（Windows 通过 Win32 `SHGetKnownFolderPath(FOLDERID_Documents)` 解析，原生兼容 OneDrive 与盘符重定向）。
- `[[dotfiles]]` 支持 `symlink`（默认，适合静态手工维护文件，原地编辑后直接 `pengj-env repo push`，免去 `re-add`）与 `copy`（适合会被应用重写或处于重定向目录下的文件）两种模式，以及 `when_parent_exists` 条件守卫（适配不同机器上应用安装路径的差异）。
- 受管清单严格按当前系统用户隔离于用户 `state_dir`（Windows 为 `%LOCALAPPDATA%\pengj-env\dotfiles-manifest.json`，Linux 为 `$XDG_STATE_HOME/pengj-env/dotfiles-manifest.json`），即使配置仓位于系统目录（`C:\ProgramData\pengj-env`，通过 `--system` 读取）也绝不跨用户互相污染。
- 同步采用三方哈希判定（上次落盘时的 `source_hash`、`target_hash` 与当前磁盘状态）：源变目标未变时安全快进；目标被本地修改时保护为 `LocalModified` / `Conflict`，绝不静默覆盖，并配套 `pengj-env dotfiles collect` 将本机改动一键回流至配置仓。
- `DotfileStore` 作为薄 OS trait 边界隔离文件系统副作用（ADR-0005），所有规划、对账与回流报告均以可序列化结构输出，为后续 `pengj-env-gui` 扩展 `Dotfiles` 页面预留一致接口。
