# 文档

本目录存放 opendesk 的设计、开发与使用文档。

## 项目概览

- 定位：Rust + Bevy 实现的局域网远程桌面操作工具。
- 语言 / 工具链：Rust 1.97.1（`rust-toolchain.toml` 固定），`edition 2024`。
- 客户端 UI/渲染：Bevy 0.20.1（最小特性集），见 [architecture.md](architecture.md#4-依赖选型)。
- 传输：QUIC（quinn）+ TLS 1.3（rustls/ring），自签证书 + SHA-256 指纹 TOFU。
- 当前状态：**M0–M4 已完成**——画面、输入、QUIC 会话、配置（TOML）、日志（每日滚动）、
  单会话 Busy、无头压测与打包（zip + SHA256SUMS）均已落地。

## 文档索引

| 文档 | 内容 |
| --- | --- |
| [mvp.md](mvp.md) | MVP 范围、SLO、用户流程、验收标准（含实测记录）、里程碑、风险与开放问题 |
| [protocol.md](protocol.md) | 线路协议 v4：QUIC/TLS、认证与指纹固定、消息定义、条纹帧、输入事件与延迟回执、安全模型 |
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
