# 采用 NDJSON 作为本机 IPC 控制面线协议

**Status**: accepted

`Service`、`Agent`、CLI 控制端以及未来基于 `unbound-ui` 的桌面客户端之间，统一通过本机传输层（Windows Named Pipe / Linux Unix Domain Socket）上的行分隔 JSON（NDJSON）进行请求-响应与流式事件（如实时日志、状态推送）通信。

## Considered Options

- **二进制序列化协议（`postcard` / `protobuf`）**：放弃。本机控制面吞吐量极低，二进制协议会增加抓包排障成本与外部脚本对接门槛，收益极小。

## Consequences

- 协议消息具备天然可读性与字段前向兼容能力，CLI 调试与集成测试可直接基于明文 JSON 断言。
- 大体量日志流需按行切片推送并受限流保护，避免慢客户端阻塞 `Supervisor` 主循环。
