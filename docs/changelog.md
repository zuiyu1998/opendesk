# 变更记录

格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [Unreleased]

### 修复（2026-12-12）

- 数据目录不可写时不再直接失败：`Store::default_store` 在 `%APPDATA%\opendesk` 创建失败（如受限终端/沙箱）
  时回退到 exe 同目录 `.opendesk` 或当前目录 `.opendesk`，打印警告并继续运行；显式设置
  `OPENDESK_HOME` 时保持严格失败并给出路径/权限提示。

### 新增（M4 发布加固，2026-12-12）

- `config.toml`（`serde` + `toml`）：首次运行生成默认配置，含 `[host]` / `[client]` / `[log]`；
  命令行参数优先，`OPENDESK_HOME` 覆盖数据目录；新增配置解析与往返单测。
- `logging`：`tracing` 每日滚动日志 + stderr，会话日志包含 `session_id`、对端地址与错误；
  启动时记录配置路径与日志目录。
- 单会话 Busy（AC-14）：认证后以 `ActiveSession` 守卫占用会话，第二个客户端收到 `Busy` 并关闭；
  集成测试覆盖。
- 无头压测：`opendesk connect ... --headless SECS`，输出帧率、RTT、输入延迟与内存漂移，
  原始采样写入 `client-rss.csv`。
- 脚本：`scripts/soak.ps1`（30 分钟压测，主机 RSS CSV 与前/后段中位数增长判定）、
  `scripts/package.ps1`（zip + SHA256SUMS）、根目录 `config.example.toml`。
- 测试：20 个单元测试 + 7 个集成测试。
- **30 分钟压测**（QUIC 回环 1280×720）：35994 帧（20.0 fps）、0 次断线、RTT 0.4 ms；
  主机 RSS 前后段中位数 24.7 → 20.3 MB（增长 -17.8%），客户端 18.9 → 15.3 MB（-19.3%），
  无持续增长；全程 min–max 为 17.4–28.4 MB / 15.0–19.7 MB（堆分配波动，非单调增长）。
- **发布物**：`dist/opendesk-0.1.0-win64.zip`（23.2 MB），`opendesk.exe` SHA256
  `92f99d8f346dcd7c7afe6d19ad3808cdade76a16e450a58a9dbeb8d125cbce5f`，内含 README、
  `config.example.toml`、`docs/` 与 `SHA256SUMS.txt`。

### 新增（QUIC/TLS 与 enigo，2026-12-12）

- 传输层升级为 **QUIC（quinn 0.11）+ TLS 1.3（rustls 0.23 / ring）**：
  - `src/transport.rs`：自签 ECDSA P-256 证书（`cert.der`/`key.der`）、SHA-256 指纹、ALPN
    `opendesk/1`、QUIC 传输参数（空闲 15 s、keep-alive 5 s）、长度前缀消息读写。
  - 客户端自定义 `ServerCertVerifier`：校验证书签名并记录叶证书指纹，连接后与 `pins` 比对
    （TOFU）；指纹变化在发送 Hello 前拒绝，`--reset-pin` 重新固定。
  - 协议升至 **v4**：`Welcome` 移除 `server_id`，身份统一为 TLS 证书指纹；主机启动时打印指纹。
  - host/client 改为 tokio 异步：主机每连接一个 task（读控制/注入 + 写帧/Stats/Pong），
    客户端 current-thread 运行时 + 读 task + `select!` 主循环；采集/编码仍为标准线程。
- 输入注入改用 **enigo 0.6**（替换手写 `SendInput`）：保留 `InputSink` 抽象，协议按键枚举映射到
  enigo Windows 键位；会话结束释放全部按键。
- 依赖：新增 `tokio`、`quinn`、`rustls`（关闭默认 aws-lc-rs，启用 ring）、`rcgen`、`sha2`、`enigo`；
  `windows-sys` 移除不再使用的输入特性。
- 构建：本机 MSVC 14.40 对 cc-rs 的 `/Z7` 报 `D8050`，通过 `[profile.dev.package.ring] debug = 0`
  与 `[profile.dev.build-override] debug = 0` 规避（Rust 代码调试信息不受影响）。
- 测试：18 个单元测试（新增证书生成、enigo 映射）+ 6 个 QUIC 回环集成测试（指纹变化、限速、输入回执）。
- 实测（回环 QUIC/TLS + 合成画面 1280×720）：20.0 fps、RTT < 1 ms；GUI 输入延迟 p50 44.8 ms /
  p95 47.1 ms。

### 新增（M3 键鼠输入，2026-12-11）

- 协议 v3：新增 `ClientMsg::Input{seq, event}` 与 `InputEvent`（鼠标移动/按键/滚轮/键盘/ReleaseAll）、
  稳定数值的 `Key` 枚举；`FrameBegin` 增加 `last_input_seq` 用于输入延迟回执。
- `src/inject.rs`：键鼠注入（M3 初期为 `SendInput`，后在 QUIC 升级中替换为 enigo），按键状态跟踪与
  会话结束时统一释放；`inject=false` 时空实现供测试使用。
- `src/client.rs`：输入上行通道；输入延迟样本（p50/p95）与样本数随 `Stats` 上报；F12/停止时先发
  `ReleaseAll`。
- `src/host.rs`：读线程应用输入并记录最新序号；会话结束释放所有按键；`HostConfig.inject` 控制注入。
- `src/app.rs`：Bevy 键鼠/滚轮/焦点采集，画面坐标映射（含黑边过滤），`KeyCode → Key` 映射，
  F3 叠加层显示 `input p50/p95`，F12 先释放再断开。
- 测试：输入事件编解码、按键数值稳定性、延迟分位数等；集成测试覆盖输入回执与 p95 < 150 ms。
- 已知缺口：真机点击精度/逐键输入/组合键（AC-4/5/6）仍需人工复核。

### 新增（M2 网络与会话，2026-12-11）

- `src/protocol.rs`：协议 v2——`u32` 长度前缀分帧、手写小端编解码、`ClientMsg`/`ServerMsg`、
  版本与错误码；带截断/超长/尾随数据校验与单元测试。
- `src/config.rs`：数据目录（`%APPDATA%\opendesk`，`OPENDESK_HOME` 可覆盖）、令牌与客户端 pins
  （TOFU）、十六进制工具、常量时间比较。
- `src/host.rs`：监听与串行会话；Hello/Welcome 握手、令牌认证与 3 次/60 s 限速、
  采集/编码/发送、Ping/Pong、每秒 Stats；`--no-auth` 仅限回环。
- `src/client.rs`：连接与握手、TOFU 校验（`--reset-pin`）、条纹接收与解码、心跳与 RTT、
  fps/带宽统计、断线自动重连（1/2/4/8/10 s，最多 5 次）；致命错误不重试。
- `src/app.rs`：拆分为本机（M1）与远程（M2）两种模式；状态栏显示连接状态、fps、Mbps、RTT、
  解码耗时；F12 断开、R 重连。
- `src/main.rs`：子命令 `host` / `connect`，保留无子命令的 M1 回环与 `--headless`。
- `tests/m2_session.rs`：集成测试覆盖串流出帧、令牌错误、指纹变化拒绝、认证限速、输入回执、
  单会话 Busy 与 pins 存储。
- 实测（回环）：20.0 fps、主机离线启动后恢复时自动重连成功。

### 变更

- 传输层由 M2 的明文 TCP 升级为 QUIC + TLS 1.3（v4），安全模型随之更新：流量加密、
  证书指纹 TOFU、认证限速。
- 输入注入由手写 `SendInput` 替换为 enigo 0.6。
- 协议版本：v2（TCP）→ v3（输入）→ v4（QUIC/TLS）。
- `.gitignore` 忽略本地数据目录与打包产物（`/.opendesk`、`/.opendesk-soak`、`/dist`）。

### 文档

- [protocol.md](protocol.md)：v4——QUIC/TLS、指纹固定、消息表、输入语义、安全模型。
- [architecture.md](architecture.md)：QUIC/tokio 线程模型、enigo、config/logging、Busy、无头压测。
- [development.md](development.md)：QUIC/UDP 排障、配置与日志、M4 验收、压测与打包脚本。
- [mvp.md](mvp.md)：M2–M4 完成状态与实测数据（含 30 min 压测、AC-12/13/14）。
- [README.md](../README.md)、[README.md](README.md)：状态、配置/日志、打包、限制与测试数量。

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
