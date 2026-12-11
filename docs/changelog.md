# 变更记录

格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [Unreleased]

### 新增（M2 网络与会话，2026-12-11）

- `src/protocol.rs`：协议 v2——`u32` 长度前缀分帧、手写小端编解码、`ClientMsg`/`ServerMsg`、
  版本与错误码；带截断/超长/尾随数据校验与单元测试。
- `src/config.rs`：数据目录（`%APPDATA%\opendesk`，`OPENDESK_HOME` 可覆盖）、令牌与主机身份
  （`BCryptGenRandom` 生成）、客户端 pins（TOFU）、十六进制工具、常量时间比较。
- `src/host.rs`：TCP 监听与串行会话；Hello/Welcome 握手、令牌认证与 3 次/60 s 限速、
  采集/编码/发送三线程、Ping/Pong、每秒 Stats；`--no-auth` 仅限回环。
- `src/client.rs`：连接与握手、TOFU 校验（`--reset-pin`）、条纹接收与解码、心跳与 RTT、
  fps/带宽统计、断线自动重连（1/2/4/8/10 s，最多 5 次）；致命错误不重试。
- `src/app.rs`：拆分为本机（M1）与远程（M2）两种模式，共用纹理更新/缩放/叠加层；
  M2 状态栏显示连接状态、fps、Mbps、RTT、解码耗时；F12 断开、R 重连。
- `src/main.rs`：子命令 `host` / `connect`，保留无子命令的 M1 回环与 `--headless`。
- `tests/m2_session.rs`：6 个集成测试（真实 TCP 回环）：完整串流出帧、令牌错误、身份变化拒绝、
  版本不匹配、认证失败限速、pins 存储。
- 实测（回环 + 合成画面 1280×720）：20.0 fps、7.5 Mbps、RTT < 1 ms；主机离线启动客户端后
  恢复主机，客户端自动重连成功。

### 变更

- 传输层由设计稿的 QUIC/TLS 改为明文 TCP + 手写协议（依赖不可得），差异与替换计划见
  [protocol.md](protocol.md#1-传输层)。
- 安全模型相应下调：令牌仅用于误连防护，身份固定无法抵御主动 MITM（见 protocol.md §9）。
- `.gitignore` 忽略本地运行数据目录 `/.opendesk`。

### 文档

- [protocol.md](protocol.md)：重写为 v2 实现版（TCP、消息表、认证与限速、帧传输、安全现状、QUIC 替换点）。
- [architecture.md](architecture.md)：M1/M2 实现状态、线程模型、实际目录结构、数据文件与限制。
- [development.md](development.md)：M2 命令与验收步骤、数据目录覆盖、测试清单、排障。
- [mvp.md](mvp.md)：M2 标记完成并附实测；用户流程、AC-8 措辞与传输偏差说明更新。
- [README.md](../README.md)、[README.md](README.md)：状态、快速开始与限制更新。

## M1 本机画面回环（2026-12-10）

### 新增

- `src/capture.rs`：`FrameSource` 抽象；合成图案源（`--test-pattern`）；Windows GDI 捕获主显示器，
  `StretchBlt` 直接缩放到目标宽度，声明 DPI 感知。
- `src/encode.rs`：缩放、RGBA→RGB、横向条纹（默认 4）并行 JPEG 编码，质量可配。
- `src/decode.rs`：逐条解码并按 `y` 拼合整帧 RGBA。
- `src/pipeline.rs`：采集/编码/解码三线程 + 有界通道（满时丢旧帧）、帧率节奏、`--headless` 验收。
- `src/app.rs`：Bevy 预览窗口，纹理就地更新、等比缩放留黑边、F3 统计叠加、F11 全屏。
- `src/lib.rs` + `src/main.rs`：库入口与 CLI。
- 单元测试 3 个；实测 1920×1200 下 19.8 fps、丢帧 0。

### 文档

- 建立 M1 文档：架构、开发、MVP 里程碑与协议条纹设计。

## [0.1.0] - 脚手架

### 新增

- 初始化 Rust 二进制 crate（`edition 2024`），入口 `src/main.rs` 输出 `Hello, world!`。
- 建立 `docs/` 目录与文档索引、架构、开发、贡献与变更记录文档。
- 补充 MVP 规格、线路协议、架构与开发文档（设计稿）。
