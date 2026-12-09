# 变更记录

格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [Unreleased]

### 文档

- 新增 [mvp.md](mvp.md)：MVP 范围、SLO、用户流程、验收标准（AC-1 ~ AC-13）、里程碑 M0–M4、风险与开放问题。
- 新增 [protocol.md](protocol.md)：QUIC 传输、TLS 与 TOFU、令牌认证、消息定义、输入语义、错误码、安全模型。
- 重写 [architecture.md](architecture.md)：主机/客户端组件划分、依赖选型（Bevy 锁定 0.19）、线程模型、Bevy 集成方式、目标目录结构。
- 重写 [development.md](development.md)：Bevy MSRV 约束、依赖添加方式、本地联调、测试策略、打包与排障。
- 更新 [README.md](README.md) 与 [contributing.md](contributing.md)，补充文档索引、范围门槛与评审清单。
- 新增根目录 [README](../README.md) 作为项目入口。

### 说明

- 以上均为设计文档，代码尚未实现；仓库仍为脚手架（`src/main.rs`）。

## [0.1.0] - 脚手架

### 新增

- 初始化 Rust 二进制 crate（`edition 2024`），入口 `src/main.rs` 输出 `Hello, world!`。
- 建立 `docs/` 目录，添加文档索引、架构、开发、贡献与变更记录文档。
