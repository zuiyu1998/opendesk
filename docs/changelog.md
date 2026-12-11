# 变更记录

格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [Unreleased]

### 新增（M3 键鼠输入，2026-12-11）

- 协议 v3：新增 `ClientMsg::Input{seq, event}` 与 `InputEvent`（鼠标移动/按键/滚轮/键盘/ReleaseAll）、
  稳定数值的 `Key` 枚举；`FrameBegin` 增加 `last_input_seq` 用于输入延迟回执。
- `src/inject.rs`：Windows `SendInput` 注入（绝对坐标鼠标、左右中/侧键、滚轮、扫描码键盘、
  扩展键），按键状态跟踪与会话结束时统一释放；`inject=false` 时空实现供测试使用。
- `src/client.rs`：输入上行通道；读侧改为带缓冲的轮询读取器（20 ms），读超时不再打断消息边界；
  输入延迟样本（p50/p95）与样本数随 `Stats` 上报；F12/停止时先发 `ReleaseAll`。
- `src/host.rs`：读线程应用输入并记录最新序号；会话结束释放所有按键；`HostConfig.inject` 控制注入。
- `src/app.rs`：Bevy 键鼠/滚轮/焦点采集，画面坐标映射（含黑边过滤），`KeyCode → Key` 映射，
  F3 叠加层显示 `input p50/p95`，F12 先释放再断开。
- 测试：单元测试增至 18 个（输入事件编解码、按键数值稳定性、扫描码表、延迟分位数、缓冲读取），
  集成测试增至 7 个（新增输入回执与 p95 < 150 ms 校验）。
- 已知缺口：真机点击精度/逐键输入/组合键（AC-4/5/6）因会话锁定尚未人工验收，代码与自动化验证已完成。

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

### 变更（M2/M3）

- 传输层由设计稿的 QUIC/TLS 改为明文 TCP + 手写协议（依赖不可得），差异与替换计划见
  [protocol.md](protocol.md#1-传输层)。
- 安全模型相应下调：令牌仅用于误连防护，身份固定无法抵御主动 MITM（见 protocol.md §9）。
- 协议版本升至 v3；M2 的 6 个集成测试扩充为 7 个。
- `.gitignore` 忽略本地运行数据目录 `/.opendesk`。

### 文档

- [protocol.md](protocol.md)：v3——输入事件、按键表、`last_input_seq` 回执与延迟测量、安全现状更新。
- [architecture.md](architecture.md)：M3 输入链路（采集 → 协议 → `SendInput`）、线程模型、目录与测试更新。
- [development.md](development.md)：M3 验收步骤（含锁屏/UIPI 说明）、测试数量、输入排障。
- [mvp.md](mvp.md)：M3 实现完成（真机键鼠验收待补）与自动化验证记录。
- [README.md](../README.md)、[README.md](README.md)：状态、快捷键、限制与测试数量更新。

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
