# opendesk

用 Rust + Bevy 实现的远程桌面操作工具：主机捕获桌面并流式传输，客户端在 Bevy 窗口中显示画面并转发键鼠操作，面向局域网办公与开发场景。

> **当前状态：设计阶段。** 仓库代码仍是脚手架（`src/main.rs` 打印 `Hello, world!`），尚未实现任何功能；`docs/` 中是 MVP 的设计与验收依据，命令示例属于规划中的接口。

## 快速了解

- MVP 范围与验收标准：[docs/mvp.md](docs/mvp.md)
- 线路协议（QUIC/认证/消息）：[docs/protocol.md](docs/protocol.md)
- 架构与依赖选型：[docs/architecture.md](docs/architecture.md)
- 环境与开发流程：[docs/development.md](docs/development.md)

## 规划中的用法

```bash
# 被控端（主机，无窗口）
opendesk host --bind 0.0.0.0 --port 47820 --display 0

# 控制端（客户端，Bevy 窗口）
opendesk connect 192.168.1.20:47820 --token <TOKEN>
```

快捷键：`F11` 全屏、`F3` 状态叠加、`F12` 断开。

## 当前环境

| 项目 | 值 |
| --- | --- |
| Rust / Cargo | 1.95.0（`edition 2024`） |
| Bevy | 计划锁定 0.19（0.19.1 的 MSRV 为 1.95.0；0.20.1 需 Rust ≥ 1.97.1） |
| 目标平台 | Windows 10/11 主机与客户端；Linux X11 客户端尽力支持 |

## 文档索引

| 文档 | 内容 |
| --- | --- |
| [docs/README.md](docs/README.md) | 文档总览与维护约定 |
| [docs/mvp.md](docs/mvp.md) | MVP 范围、SLO、验收标准、里程碑、风险 |
| [docs/protocol.md](docs/protocol.md) | 线路协议 v1：传输、认证、消息、输入语义、错误码 |
| [docs/architecture.md](docs/architecture.md) | 组件、依赖、线程模型、Bevy 集成、目录结构 |
| [docs/development.md](docs/development.md) | 环境准备、构建运行、测试、打包、排障 |
| [docs/contributing.md](docs/contributing.md) | 分支、提交、评审与文档同步约定 |
| [docs/changelog.md](docs/changelog.md) | 变更记录 |

## 构建

```bash
cargo build          # 当前可编译脚手架
cargo test
cargo fmt --check
```
