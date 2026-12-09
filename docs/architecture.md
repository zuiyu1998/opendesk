# 架构（MVP）

> 状态：目标架构，尚未实现。当前仓库只有 `src/main.rs` 脚手架，本文档描述 M1–M4 要实现的结构。
> 范围与验收见 [mvp.md](mvp.md)；线路细节见 [protocol.md](protocol.md)。

## 1. 总体结构

```mermaid
flowchart LR
    subgraph H["主机 opendesk host"]
        CAP["屏幕捕获<br/>xcap"] --> ENC["JPEG 编码<br/>image"]
        ENC --> FRM["协议分帧<br/>postcard + 长度前缀"]
        INJ["输入注入<br/>enigo"]
    end
    TR["QUIC + TLS 1.3<br/>quinn"]
    subgraph C["客户端 opendesk connect"]
        DE["解帧"] --> DEC["JPEG 解码线程"]
        DEC --> TEX["Bevy Image 纹理"]
        TEX --> REN["渲染<br/>Camera2d + Sprite"]
        INP["输入采集<br/>Bevy Input"]
        UI["UI 菜单与叠加层<br/>bevy_ui"]
    end
    FRM --> TR
    TR --> DE
    INP --> TR
    TR --> INJ
```

## 2. 进程形态

- **单二进制 + 子命令**：`opendesk host [...]` 与 `opendesk connect <addr> [...]`，共享 `protocol`、`config`、`net` 模块。
- **主机不初始化 Bevy**：主机是纯后台进程（tokio 运行时），不创建窗口、不依赖 GPU，可在无桌面会话的机器上运行，也避免把 `bevy` 的编译与启动开销带到被控端。
- **客户端使用 Bevy**：窗口、渲染、输入、UI 全部由 Bevy 的 App/ECS 驱动。
- 不拆 workspace：MVP 只有两个目标、共享代码少，单 crate 构建与发布更简单；将来引入第二个二进制或平台专用代码时再拆。

## 3. 组件职责

| 组件 | 职责 | 关键约束 |
| --- | --- | --- |
| `host::capture` | 通过 `xcap` 抓取指定显示器为 RGBA 帧 | 单帧 ≤ 10 ms；指定 `display_index` |
| `host::encode` | 缩放到最长边 ≤ 1920，RGBA→RGB，JPEG 编码 | 质量 50–90 可配；单帧 ≤ 25 ms |
| `host::inject` | 用 `enigo` 把协议输入事件落到操作系统 | 绝对坐标；失焦时释放全部按键 |
| `net::transport` | quinn Endpoint、连接建立、超时与保活、流读写 | ALPN `opendesk/1`；15 s 空闲超时 |
| `net::tls` | 自签证书生成/加载、DER 指纹计算与校验 | 指纹 SHA-256；TOFU 存储于配置 |
| `protocol` | 消息定义、长度前缀分帧、编解码、按键/坐标映射 | 版本 v1；长度上限 1 MiB |
| `client::session` | 会话状态机、自动重连、错误呈现 | 重连上限 5 次，退避 1/2/4/8/10 s |
| `client::video` | 帧重组、异步解码、纹理更新 | 解码不得阻塞主线程 |
| `client::input` | Bevy 输入→协议事件，坐标变换，光标绘制 | 失焦/退出时发送 `ReleaseAll` |
| `client::ui` | 菜单、连接提示、F3 叠加层 | 只读展示，不依赖文本输入控件 |
| `config` | 读写 TOML、环境变量覆盖、默认值 | 见第 8 节 |

## 4. 依赖选型

| crate | 用途 | 备注 |
| --- | --- | --- |
| `bevy` | 客户端窗口、渲染、输入、UI | **锁定 0.19**：0.19.1 的 MSRV 为 1.95.0，与当前工具链一致；0.20.1 需要 Rust ≥ 1.97.1 |
| `tokio` | 异步运行时、网络任务、阻塞任务池 | 主机与客户端网络线程各建一个 runtime |
| `quinn` | QUIC 传输 | 依赖 rustls；启用 ALPN |
| `rustls` | TLS 1.3 | 由 quinn 使用，客户端需自定义证书校验（指纹固定） |
| `rcgen` | 首次运行生成自签证书 | 生成后用配置文件持久化，避免每次重签 |
| `serde` / `postcard` | 消息序列化 | 非自描述，版本变更需升协议版本 |
| `xcap` | 跨平台屏幕捕获 | MVP 只用 Windows 路径，`display_index` 选取显示器 |
| `image` | JPEG 编解码 | 只启用 jpeg 特性以减小体积 |
| `enigo` | 键鼠注入 | Windows 下基于 SendInput，受 UIPI 限制 |
| `clap` | 命令行 | 子命令 `host` / `connect` |
| `anyhow` / `thiserror` | 错误处理 | 协议错误用 `thiserror`，应用边界用 `anyhow` |
| `tracing` / `tracing-subscriber` / `tracing-appender` | 结构化日志与滚动文件 | 含 `session_id`、对端地址 |
| `crossbeam-channel` | 线程/任务之间传递帧与输入 | 有界通道实现背压 |
| `bytemuck` | RGBA 字节与数组互转 | 纹理上传路径 |
| `toml` + `serde` | 配置文件 | Windows `%APPDATA%\opendesk\config.toml` |
| `rand` | 生成配对令牌 | 32 字节 CSPRNG |
| `sha2` + `subtle` | 证书指纹、常量时间比较 | 指纹十六进制格式化 |
| `directories` | 跨平台配置/数据目录 | 避免手写路径 |

版本策略：除 Bevy 外不在文档中写死版本号，实现时用 `cargo add` 锁定并把最终版本回填到本节（`Cargo.lock` 为准），避免文档与代码漂移。

## 5. 线程模型

### 5.1 主机

```text
主线程：tokio 运行时
 ├─ accept 循环（UDP Endpoint）
 ├─ 连接任务：读控制消息 → InputEvent → 注入队列
 ├─ 捕获线程（std::thread）：xcap 抓帧 → 有界通道(1)
 ├─ 编码任务：JPEG 编码 → 有界通道(2)
 └─ 写任务：FrameBegin/FrameData/FrameEnd 分片写出 + Stats + Pong
```

- 捕获与编码不占用 tokio worker；`xcap` 与 JPEG 编码放在专用线程/`spawn_blocking`。
- 有界通道满时丢弃旧帧并计数（`dropped_frames`），保证延迟不累积。
- 注入使用独立队列，输入优先级高于画面。

### 5.2 客户端

```text
Bevy 主线程（ECS）
 ├─ net_poll 系统：try_recv 网络事件 → 触发解码 / 更新状态
 ├─ apply_frame 系统：取最新解码结果 → 更新 Image 纹理
 ├─ input 系统：Bevy 输入 → 协议事件 → 有界通道
 └─ overlay 系统：更新 F3 文本

网络线程（独立 tokio runtime）
 ├─ 连接/握手/重连状态机
 ├─ 读循环：解帧、重组、Pong、Stats
 └─ 写循环：Input、Ping、Bye

解码线程（独立 std::thread）
 └─ JPEG 解码 → RGBA → 有界通道(2) 回收给主线程
```

- 网络线程与解码线程通过 `crossbeam-channel` 与 Bevy 主线程通信；主线程只做 `try_recv`，每帧最多处理一条新画面。
- 解码结果带 `frame_id`，主线程丢弃比当前已显示更旧的帧。
- 网络线程崩溃/断开时通过事件通知主线程切换状态，主线程不直接持有 socket。

### 5.3 通道与背压

| 通道 | 容量 | 满时策略 |
| --- | --- | --- |
| 捕获 → 编码（主机） | 1 | 丢弃旧帧 |
| 编码 → 发送（主机） | 2 | 丢弃旧帧并计数 |
| 输入（客户端 → 网络线程） | 256 | 合并/丢弃 `MouseMove`，优先保留按下与按键 |
| 解码结果（解码 → Bevy） | 2 | 丢弃旧帧 |
| 网络事件（网络线程 → Bevy） | 64 | 断开并报错，避免静默丢控制消息 |

## 6. Bevy 集成

### 6.1 App 与状态

- 使用 `DefaultPlugins`（`WindowPlugin` 设置标题、初始尺寸、是否可缩放）。
- 状态机（`States`）：`Menu` → `Connecting` → `Streaming` → `Disconnected`。
  - `OnEnter(Streaming)`：创建画面实体与叠加层。
  - `OnExit(Streaming)`：发送 `ReleaseAll`，清理实体，恢复本地光标。
  - 状态相关系统用 `run_if(in_state(...))` 限定作用域。

### 6.2 渲染

- `Camera2d` + `Sprite`（画面） + `bevy_ui` 叠加层（F3 文本、连接提示）。
- 纹理：按 `Welcome.screen` 尺寸创建 `Image`（`TextureFormat::Rgba8UnormSrgb`），后续帧就地 `copy_from_slice` 到 `Image.data`；尺寸变化时替换资源。
- 缩放：`scale = min(window_w / frame_w, window_h / frame_h)`，居中，留黑边；窗口 resize 时重算。
- 呈现：`PresentMode::AutoVsync`，渲染目标 60 fps；F11 切换 `WindowMode::BorderlessFullscreen`。

### 6.3 输入

- 鼠标：`CursorMoved` + 当前缩放/偏移 → 归一化坐标；超出画面区域的事件丢弃；本地隐藏光标并在画面内绘制位置点。
- 键盘：Bevy `KeyCode` → 协议 `Key` 映射（`protocol::key`）；只处理 `Streaming` 状态。
- 滚轮：`MouseWheel` 事件 → `Wheel{dx, dy}`。
- 失焦：`WindowFocused(false)` 或状态切换时发送 `ReleaseAll`。
- 不转发系统级快捷键（见 [mvp.md](mvp.md) 限制）。

### 6.4 性能要点

- 主线程单帧工作（纹理拷贝 + 系统逻辑）控制在 8 ms 内；解码、网络、JPEG 编码全部离开主线程。
- 1920×1080 RGBA 纹理约 8.3 MB，20 fps 下每秒内存拷贝约 166 MB/s，属可接受范围，不要在主线程做额外的格式转换。
- 叠加层文本每秒最多更新 2 次，避免频繁重建 UI 文本。

## 7. 目标目录结构

| 路径 | 内容 | 现状 |
| --- | --- | --- |
| `src/main.rs` | 入口：解析 CLI，分派 host/client | 仅 `Hello, world!` |
| `src/cli.rs` | clap 定义与参数校验 | 待实现 |
| `src/config.rs` | 配置读写与默认值 | 待实现 |
| `src/protocol/mod.rs` | 消息枚举、常量、错误码 | 待实现 |
| `src/protocol/codec.rs` | 长度前缀分帧、postcard 编解码 | 待实现 |
| `src/protocol/key.rs` | `Key` 枚举与 Bevy/平台映射 | 待实现 |
| `src/net/transport.rs` | quinn 端点、连接、读写、保活 | 待实现 |
| `src/net/tls.rs` | 证书生成、指纹、TOFU 校验 | 待实现 |
| `src/host/capture.rs` | `xcap` 捕获与缩放 | 待实现 |
| `src/host/encode.rs` | JPEG 编码 | 待实现 |
| `src/host/inject.rs` | `enigo` 注入 | 待实现 |
| `src/host/session.rs` | 主机会话循环、单客户端限制 | 待实现 |
| `src/client/mod.rs` | Bevy App 组装 | 待实现 |
| `src/client/session.rs` | 连接/重连状态机 | 待实现 |
| `src/client/video.rs` | 解帧、解码线程、纹理更新 | 待实现 |
| `src/client/input.rs` | 输入采集与坐标变换 | 待实现 |
| `src/client/ui.rs` | 菜单与 F3 叠加层 | 待实现 |
| `src/lib.rs` | 暴露库接口，支撑集成测试 | 待实现 |

> `src/lib.rs` 的作用是把可测试逻辑（协议、编解码、坐标/按键映射）从二进制入口中分离；`main.rs` 只做参数解析与调用。

## 8. 配置

位置：Windows `%APPDATA%\opendesk\config.toml`；Linux `~/.config/opendesk/config.toml`。令牌单独存放在同目录 `token` 文件。

```toml
[host]
bind = "0.0.0.0"
port = 47820
display = 0
max_width = 1920
fps = 20
jpeg_quality = 70

[client]
last_host = "192.168.1.20:47820"
# 首次成功连接后写入，格式为冒号分隔的大写十六进制
cert_fingerprint = ""

[log]
level = "info"
```

- 命令行参数优先级高于配置文件；环境变量 `OPENDESK_*` 作为兜底（如 `OPENDESK_PORT`），实现时统一在 `config` 模块解析。
- `--no-auth` 仅在绑定地址为回环时允许，否则启动失败。

## 9. 错误处理与日志

- 协议层错误用 `thiserror` 定义 `ProtocolError`；网络/IO 用 `anyhow::Context` 补充上下文。
- 会话级字段：`session_id`、`peer_addr`、`frames_sent`/`frames_dropped`、`rtt_ms`。
- 日志级别：`error` 连接失败与注入失败；`warn` 丢弃帧、重连、证书变化；`info` 会话开始/结束/配置加载；`debug` 每帧耗时。
- 客户端错误不 panic：显示在菜单页并允许重试。

## 10. 可测试性

- `trait FrameSource { fn next_frame(&mut self) -> anyhow::Result<Frame>; }`：生产实现为 `xcap`，测试实现为合成图案（`--test-pattern`），使主机管线可在无屏幕/CI 环境运行。
- 协议编解码、分帧、坐标换算、按键映射均为纯函数，直接单元测试。
- 端到端 GUI 仍以手动矩阵为准（见 [development.md](development.md)）；不引入需要 GPU 的自动化 E2E。

## 11. 已知限制

1. 单条 QUIC 流承载全部消息，大帧会推迟输入消息（应用层队头阻塞）。
2. JPEG 帧内编码，带宽随画面变化波动，静态画面也按节奏发送。
3. 仅 Windows 主机；Linux 客户端为尽力支持（X11）。
4. 非美式键盘布局的字符级输入不保证正确。
5. 系统级快捷键（`Win`、`Alt+Tab` 等）由客户端系统截获，不保证转发。
6. 单显示器、单客户端；无音频、剪贴板、文件传输。
7. 首次连接依赖 TOFU，无法防御首次 MITM。
