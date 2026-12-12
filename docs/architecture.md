# 架构（MVP）

> 状态：M1（本机画面回环）、M2（QUIC/TLS 会话层，v4）与 M3（键鼠输入转发）已实现；M4 发布加固待做。
> 范围与验收见 [mvp.md](mvp.md)；线路细节见 [protocol.md](protocol.md)。

## 1. 总体结构

```mermaid
flowchart LR
    subgraph H["主机 opendesk host"]
        CAP["屏幕捕获<br/>GDI BitBlt/StretchBlt"] --> ENC["条纹并行 JPEG<br/>image"]
        ENC --> FRM["协议分帧<br/>u32 长度 + 类型"]
        INJ["输入注入<br/>SendInput"]
    end
    TR["QUIC + TLS 1.3<br/>指纹 TOFU + 帧传输"]
    subgraph C["客户端 opendesk connect"]
        DE["解帧"] --> DEC["条纹解码 + 拼合"]
        DEC --> TEX["Bevy Image 纹理"]
        TEX --> REN["渲染<br/>Camera2d + Sprite"]
        INP["输入采集<br/>Bevy Input"]
        UI["状态叠加层<br/>bevy_ui"]
    end
    FRM --> TR
    TR --> DE
    INP --> TR
    TR --> INJ
```

> 传输层为 QUIC + TLS 1.3（`quinn`/`rustls`/`rcgen`），自签证书按 SHA-256 指纹 TOFU 固定；
> 消息语义与协议 v3 一致，版本升至 v4，详见 [protocol.md](protocol.md)。

## 2. 进程形态

- **单二进制 + 子命令**：`opendesk host [...]`（被控端）与 `opendesk connect <addr>`（控制端），
  共享 `protocol`、`config`、`capture`、`encode`、`decode` 模块；不带子命令时运行 M1 本机回环。
- **主机不初始化 Bevy**：主机是纯后台线程程序，不创建窗口、不依赖 GPU。
- **客户端使用 Bevy**：窗口、渲染、输入、状态叠加层全部由 Bevy 的 App/ECS 驱动。
- 不拆 workspace：共享代码多、发布简单；将来引入移动端或独立服务时再拆。

## 3. 组件职责

| 组件 | 职责 | 状态 |
| --- | --- | --- |
| `capture` | Windows GDI 抓取主显示器，`StretchBlt` 直接缩放到目标宽度，BGRA→RGBA；合成画面用于测试 | M1 完成 |
| `encode` | 按 `max_width` 缩放，RGBA→RGB，切横向条纹并行 JPEG | M1 完成 |
| `decode` | 逐条解码并按 `y` 拼合整帧 RGBA | M1 完成 |
| `pipeline` | 本机回环三线程管线、有界通道、`--headless` 验收 | M1 完成 |
| `protocol` | 消息枚举、长度前缀分帧、手写小端编解码、版本与错误码 | M2 完成 |
| `config` | 令牌生成与持久化、客户端指纹（pins）、随机数、十六进制、常量时间比较 | M2 完成 |
| `host` | QUIC 监听、认证与限速、采集/编码/发送、Ping/Pong、输入应用、Stats | M2/M3 完成 |
| `client` | QUIC 连接、证书指纹 TOFU、接收与解码、输入上行、心跳、自动重连 | M2/M3 完成 |
| `app` | 两种模式（本机/远程）的 Bevy 窗口：纹理、缩放、F3/F11/F12/R、状态栏 | M1/M2 完成 |
| `inject` | `enigo` 键鼠注入、按键状态跟踪与释放 | M3 完成（enigo 0.6） |
| `app`（输入） | Bevy 键鼠采集、坐标映射、失焦释放、F12/R | M3 完成 |

| `protocol::input` | 输入消息、`last_input_seq` 回执 | M3 待实现 |
| `config`（TOML） | 配置文件与环境变量覆盖 | M4 待实现 |

## 4. 依赖选型

| crate | 用途 | 状态 |
| --- | --- | --- |
| `bevy` 0.20.1 | 客户端窗口、渲染、输入、UI | 使用中（`--no-default-features` + 2d/ui/窗口特性） |
| `image` 0.25 | JPEG 编解码、缩放 | 使用中（仅 `jpeg` 特性） |
| `crossbeam-channel` 0.5 | 线程间有界通道 | 使用中 |
| `anyhow` 1 | 错误上下文 | 使用中 |
| `windows-sys` 0.61 | GDI 抓屏、`StretchBlt`、DPI 感知、`BCryptGenRandom` | 使用中（仅 Windows） |
| `tokio` 1 | 异步运行时（QUIC、网络任务、定时器） | 使用中（`rt-multi-thread`、`time`、`sync`） |
| `quinn` 0.11 | QUIC 传输 | 使用中（`runtime-tokio`、`rustls`、`ring`） |
| `rustls` 0.23 | TLS 1.3 | 使用中（`ring` provider，关闭默认 aws-lc-rs） |
| `rcgen` 0.14 | 生成自签 ECDSA P-256 证书 | 使用中 |
| `sha2` 0.10 | 证书 SHA-256 指纹 | 使用中 |
| `enigo` 0.6 | 键鼠注入 | 使用中（Windows 后端） |
| `serde` / `postcard` | 消息序列化 | 未引入：协议编码手写，见 `src/protocol.rs` |
| `clap` | 命令行 | 未引入：M1/M2 用 `std::env::args` 手写解析 |
| `toml` | 配置文件 | M4 引入 |
| `tracing` | 结构化日志 | M4 引入；当前用 `println!`/`eprintln!` |

版本策略：以 `Cargo.toml` / `Cargo.lock` 为准；依赖变更需同步本节与 [development.md](development.md)。

## 5. 线程模型

### 5.1 主机（M2/M3）

```text
tokio 运行时（2 个 worker）
 ├─ accept 循环（QUIC Endpoint，串行；一次只服务一个客户端）
 │   └─ 每个连接一个 task：serve_connection
 │       ├─ 握手：accept_bi → Hello → 校验版本/令牌（失败按 IP 限速）→ Welcome
 │       ├─ 读 task：Ping → Pong、Input → enigo 注入、Bye → 结束
 │       ├─ 采集线程（std::thread）：GDI/合成画面 → 有界通道(1)
 │       ├─ 编码线程（std::thread）：条纹并行 JPEG → tokio mpsc(2)
 │       └─ 写 task：FrameBegin + Strip×N + FrameEnd、Stats、Pong
 ```
 
 - 采集/编码保持标准线程（GDI 与 JPEG 是阻塞操作），通过 tokio mpsc 交给写 task。
 - 写 task 用 `select!` 同时处理帧、控制消息（Pong）与每秒 Stats；读 task 结束后通知写 task 退出。
 - 输入注入在读 task 中调用 enigo（同步、耗时极短）；会话结束时释放所有按键。
 - 认证失败限速：同一 IP 60 s 内失败 3 次后拒绝 60 s。

- 写操作由 `Arc<Mutex<TcpStream>>` 串行化：发送循环持锁写整帧，读线程短暂持锁回 Pong。
- 有界通道满时丢弃旧帧并计数；采集或发送失败会置 `stop`，各线程退出，会话结束。
- 认证失败限速：同一 IP 60 s 内失败 3 次后拒绝 60 s。

### 5.2 客户端（M2/M3）

```text
Bevy 主线程（ECS）
 ├─ poll_client_events：取事件 → 更新纹理/状态/统计
 ├─ fit_video / update_overlay / shortcuts
 └─ handle_client_shortcuts：F12 置 stop；R 重新拉起会话线程

客户端线程（std::thread，内部 current-thread tokio 运行时）
 ├─ QUIC 连接（5 s 超时）→ 证书指纹 TOFU 校验 → Hello → Welcome
 ├─ 读 task：FrameBegin/Strip/FrameEnd → 解码 → 事件通道（容量 32）
 ├─ 主循环 select!：收帧、输入通道（容量 256）、每 5 s Ping、每 500 ms 统计
 ├─ 输入上行：写入 Input{seq, event}，与帧回执对账计算 p50/p95
 └─ 断开后退避重连：1/2/4/8/10 s，最多 5 次
```

- 客户端线程与 Bevy 通过 `crossbeam-channel`（事件）与 `tokio::sync::mpsc`（输入）通信；
  UI 满时丢弃帧，保证低延迟。
- 输入延迟：主机在读 task 中应用输入并记录 `last_input_seq`，客户端收到帧后对账，F3 显示 p50/p95。
- 认证/版本/指纹类错误为致命错误，不重试；网络错误可重试。
- 停止标志用 `AtomicBool`，F12 可在退避睡眠中及时打断，并在断开前发送 `ReleaseAll`。

### 5.3 通道与背压

| 通道 | 容量 | 满时策略 |
| --- | --- | --- |
| 捕获 → 编码（主机） | 1 | 丢弃旧帧 |
| 编码 → 发送（主机） | 2 | 丢弃旧帧并计数 |
| 客户端事件（帧/状态） | 32 | 丢弃该帧（`try_send`） |
| 客户端输入（Bevy → 会话） | 256 | 丢弃事件（`try_send`） |
| 本机回环：解码 → Bevy | 1 | 丢弃新帧 |

## 6. Bevy 集成

### 6.1 App 与模式

- 使用 `DefaultPlugins`（`WindowPlugin` 设置标题、初始尺寸）。
- 两种模式由 `ViewState.mode` 区分：`Local`（M1 回环）与 `Client`（M2 远程）。
  未使用 `States`：M2 的会话状态由客户端线程事件驱动，UI 只显示状态字符串。
- 系统集合：`poll_local_frames` 或 `poll_client_events`，加 `fit_video`、`update_overlay`、
  `handle_common_shortcuts`（F3/F11）、`handle_client_shortcuts`（F12/R）。

### 6.2 渲染

- `Camera2d` + `Sprite`（画面） + `bevy_ui` 叠加层。
- 纹理：按帧尺寸创建 `Image`（`TextureFormat::Rgba8UnormSrgb`），后续帧就地覆盖 `Image.data`
  （0.20 中该字段为 `Option<Vec<u8>>`）；尺寸变化时替换资源并更新 `Sprite.image`。
- 缩放：`scale = min(window_w / frame_w, window_h / frame_h)`，居中留黑边，每帧重算。
- 呈现：`PresentMode::AutoVsync`；F11 切换 `WindowMode::BorderlessFullscreen(MonitorSelection::Primary)`。
- 字体：默认字体不含 CJK，UI 文本保持 ASCII；窗口标题由系统绘制，保留中文。

### 6.3 性能要点

- 主线程只做纹理拷贝与轻量逻辑；解码、网络、JPEG 编码都在工作线程。
- 1920×1200 RGBA 纹理约 9.2 MB，20 fps 下每秒拷贝约 184 MB/s。
- 编码瓶颈在 JPEG 的 DCT/量化（与质量参数关系不大），用 4 条水平带并行；`--strips` 可调。

## 7. 目录结构

| 路径 | 内容 | 状态 |
| --- | --- | --- |
| `src/main.rs` | CLI：子命令 host/connect 与本机回环 | M1/M2 |
| `src/lib.rs` | 库入口，导出模块与配置类型 | M1/M2 |
| `src/capture.rs` | `FrameSource`、合成画面、GDI 捕获 | M1 |
| `src/encode.rs` | 条纹并行 JPEG 编码 | M1 |
| `src/decode.rs` | 条纹解码拼合 | M1 |
| `src/pipeline.rs` | 本机回环管线与 `--headless` | M1 |
| `src/protocol.rs` | 消息定义、分帧、编解码 | M2 |
| `src/config.rs` | 令牌/身份/pins、随机数、十六进制 | M2 |
| `src/host.rs` | 主机监听、认证、串流、输入应用 | M2/M3 |
| `src/client.rs` | 客户端连接、TOFU、接收、输入上行、重连 | M2/M3 |
| `src/inject.rs` | `enigo` 注入与按键释放 | M3 |
| `src/app.rs` | Bevy 窗口（本机 + 远程两种模式、输入采集） | M1–M3 |
| `tests/m2_session.rs` | 会话层集成测试（6 个，QUIC 回环） | M2/M3 |
| `src/transport.rs` | QUIC/TLS 配置、证书与指纹、消息分帧 | M2/M3 |
| `src/inject.rs` | 主机输入注入 | M3 待实现 |

## 8. 配置与数据文件

数据目录：`%APPDATA%\opendesk`；可用环境变量 `OPENDESK_HOME` 覆盖（测试、便携运行）。

| 文件 | 内容 |
| --- | --- |
| `token` | 主机配对令牌（64 位十六进制） |
| `cert.der` / `key.der` | 主机自签证书与私钥（DER） |
| `pins` | 客户端按地址固定的证书指纹，每行 `addr fingerprint` |

M1/M2 的运行参数全部走命令行：

```text
opendesk host --bind 0.0.0.0 --port 47820 [--test-pattern] [--display 0]
              [--fps 20] [--max-width 1920] [--quality 70] [--strips 4]
              [--token HEX] [--no-auth]
opendesk connect <HOST:PORT> [--token HEX] [--reset-pin]
```

TOML 配置文件、环境变量覆盖与日志文件在 M4 引入。

## 9. 错误处理与日志

- 协议错误用 `anyhow` 附加上下文；客户端区分致命错误（认证/版本/身份）与可重试错误（网络）。
- 主机打印会话开始/结束与帧统计；客户端把状态与错误显示在 F3 叠加层，不 panic。
- 客户端 `connect_once` 的错误信息直接面向用户（令牌错误、身份不一致、连接失败等）。
- M4 引入 `tracing` 与 `session_id` 级日志字段。

## 10. 可测试性

- 18 个单元测试：协议编解码/分帧/输入事件/按键数值、令牌与指纹存储、常量时间比较、条纹编解码往返、
  enigo 按键映射、空注入器、延迟分位数、证书生成等。
- 6 个集成测试（`tests/m2_session.rs`，真实 QUIC/TLS 回环）：完整串流出帧、令牌错误、证书指纹变化拒绝、
  认证失败限速、输入回执与延迟、指纹存储。集成测试用 `inject=false`，不会影响真实桌面。
- `--headless` 是本机管线的无 GUI 验收入口（fps < 18 时退出码 2）。
- GUI、真机键鼠精度与重连以手动验证为准（见 [development.md](development.md)）。

## 11. 已知限制

1. **首次连接 TOFU 弱点**：自签证书指纹固定只能发现后续变化，首次连接仍可能被主动 MITM 替换。
2. 单客户端串行服务：第二个连接会排队等待，而非返回 `Busy`。
3. QUIC 走 UDP：企业网络/防火墙可能拦截 47820 端口，需要放行 UDP 或用 `--port` 调整。
4. 仅主显示器；GDI 抓屏在 2400×1500/125% 面板上约 48 ms，接近 20 fps 预算。
5. 一帧由 4 条独立 JPEG 组成，条纹边界有轻微质量差异。
6. 输入注入受 UIPI 限制：无法操作以管理员权限运行的窗口；系统级快捷键（`Win`、`Alt+Tab`）不保证转发。
7. 非美式键盘布局的字符级输入不保证正确（enigo 按物理键位注入）。
8. Bevy UI 文本仅支持 ASCII（默认字体无 CJK）。
