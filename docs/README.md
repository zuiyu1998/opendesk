# 文档

本目录存放 opendesk 的设计、开发与使用文档。

## 项目概览

- 定位：Rust + Bevy 实现的局域网远程桌面操作工具。
- 语言 / 工具链：Rust 1.97.1（`rust-toolchain.toml` 固定），`edition 2024`。
- 客户端 UI/渲染：Bevy 0.20.1（最小特性集），见 [architecture.md](architecture.md#4-依赖选型)。
- 传输：QUIC（quinn）+ TLS 1.3（rustls/ring），自签证书 + SHA-256 指纹 TOFU。
- ID 服务：外部兼容 `opendesk-id/1` 的 QUIC 服务；本项目保留客户端协议，不内置 id-server。
- 音频：WASAPI 回环采集 → Opus 48 kHz 立体声 → cpal 播放。
- 当前状态：**0.0.1 已完成**——在 M0–M4（画面、输入、QUIC 会话、TOML 配置、滚动日志、
  单会话 Busy、无头压测、打包）之上，新增图形启动器、按 ID 连接与系统音频。

## 文档索引

| 文档 | 内容 |
| --- | --- |
| [mvp.md](mvp.md) | MVP 范围、SLO、用户流程、验收标准（含实测记录）、里程碑、风险与开放问题 |
| [protocol.md](protocol.md) | 会话协议 v5：QUIC/TLS、认证与指纹固定、消息定义、音频、安全模型（ID/中继见统一文档） |
| [server/README.md](server/README.md) | **服务器功能总览**：角色、架构、连接路径、阶段状态与验收摘要 |
| [server/id-service.md](server/id-service.md) | ID 服务协议（外部实现参考）：地址解析、租约/secret、中继票据、Control/Punch 信令 |
| [server/relay-service.md](server/relay-service.md) | 中继服务：QUIC/TCP、会话配对、嵌套 TLS、限速/指标 |
| [server/tunnel.md](server/tunnel.md) | 隧道与打洞：候选、打洞流程、直连优先、自动中继回退 |
| [server/deployment.md](server/deployment.md) | 部署与验收：配置、CLI、端口、relay.secret、安全、测试/长稳 |
| [server/service.md](server/service.md) | 服务化与会话（Phase A/B/C）：Windows 服务 + 用户/SYSTEM agent + IPC 校验/远程 SAS/优雅停止 |
| [server/api.md](server/api.md) | **语言无关 API**：线格式、消息表、状态机、跨语言实现指南、测试向量 |
| [server/api-rust.md](server/api-rust.md) | Rust 参考实现映射（非规范，仅对照当前代码） |
| [architecture.md](architecture.md) | 组件职责、依赖选型、线程/任务模型、Bevy 集成、目录结构、配置与日志 |
| [development.md](development.md) | 环境要求、命令、验收步骤、测试策略、压测、打包与排障 |
| [contributing.md](contributing.md) | 分支与提交规范、评审清单、文档同步规则 |
| [changelog.md](changelog.md) | 版本变更记录 |

## 阅读顺序建议

1. 先读 [mvp.md](mvp.md)，明确做什么、不做什么、怎么算完成。
2. 再看 [protocol.md](protocol.md) 与 [architecture.md](architecture.md)，理解两端如何协作。
3. 动手前读 [development.md](development.md) 与 [contributing.md](contributing.md)。

## 维护约定

- **范围单一来源**：MVP 范围只在 `mvp.md` 定义；其他文档不重复扩写范围，只引用。
- **改代码必改文档**：协议常量、消息字段、目录结构、依赖版本变化时，同步更新对应文档与 [changelog.md](changelog.md)。
- **不虚构实现状态**：未实现的模块必须标注「待实现」，不得把规划描述写成既成事实。
- **版本信息以实际为准**：命令、版本号以 `cargo --version`、`Cargo.toml`、`Cargo.lock` 为准。
- 文档使用 Markdown，文件名小写短横线风格，统一放在本目录下；内部链接使用相对路径。
