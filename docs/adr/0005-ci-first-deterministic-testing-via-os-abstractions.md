# 面向 CI 的无真机确定性测试架构

**Status**: accepted

所有与操作系统强耦合的副作用（进程拉起与终止、系统时钟与退避计时、已运行进程探测、提权代理调用、SCM/systemd 注册以及配置文件监听）都必须收口在极薄的 trait 边界之后，使核心调度、依赖排序、熔断退避、差异收敛、提权白名单校验与 IPC 协议都能在无真机、无管理员权限、无桌面显示服务的标准 GitHub Actions Runner（Linux 与 Windows）上以确定性方式快速跑通全量测试。

## Considered Options

- **直接调用 Win32 / systemd 原生 API 并依赖真机手工或自托管 Runner 验证**：放弃。CI 无法在无 UAC 交互、无真实登录桌面的环境中覆盖核心分支，会导致回归风险持续累积。

## Consequences

- `Supervisor` 与 `ElevationBroker` 的核心状态机测试默认注入可控虚拟时钟与 Fake 进程/提权后端，毫秒级覆盖退避、熔断、超时与权限拒绝路径，禁止在测试中依赖真实 `sleep`。
- 端到端进程拉起、日志轮转与 IPC 集成测试采用临时目录、随机本机 Socket/Pipe 名称及自包含测试子进程，确保 Linux 与 Windows CI 均可并行无冲突运行。
- 涉及真实 Windows Session 0 → Session 1 免 UAC 令牌切换与 SCM 安装的薄胶水层，保持极简且与业务逻辑隔离，通过编译检查与契约测试兜底。
