# 架构（MVP）

> 状态：M1（本机画面回环）已实现并验收；M2 起的目标结构见文中标注。
> 范围与验收见 [mvp.md](mvp.md)；线路细节见 [protocol.md](protocol.md)。

## 1. 总体结构

```mermaid
flowchart LR
    subgraph H["主机 opendesk host"]
        CAP["屏幕捕获<br/>GDI BitBlt/StretchBlt"] --> ENC["条纹并行 JPEG<br/>image"]
        ENC --> FRM["协议分帧<br/>postcard + 长度前缀"]
        INJ["输入注入<br/>enigo"]
    end
    TR["QUIC + TLS 1.3<br/>quinn"]
    subgraph C["客户端 opendesk connect"]
        DE["解帧"] --> DEC["条纹解码 + 拼合"]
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
| `capture`（M1 已实现） | Windows GDI 抓取主显示器，`StretchBlt` 直接缩放到目标宽度，BGRA→RGBA | 单帧采集目标 ≤ 50 ms；M1 仅主显示器 |
| `encode`（M1 已实现） | 按 `max_width` 缩放，RGBA→RGB，切横向条纹并行 JPEG 编码 | 质量 1–100 可配；1920×1200 单帧 ≤ 15 ms |
| `decode`（M1 已实现） | 逐条解码并为整帧 RGBA，供纹理上传 | 单帧解码 ≤ 12 ms |
| `pipeline`（M1 已实现） | 采集/编码/解码三线程 + 有界通道，满时丢旧帧 | 帧率节奏由目标 fps 控制 |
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
| `bevy` | 客户端窗口、渲染、输入、UI | **锁定 0.20.1**，要求 Rust ≥ 1.97.1（仓库 `rust-toolchain.toml` 固定 1.97.1）；只启用 2d/ui/窗口相关特性 |
| `tokio` | 异步运行时、网络任务、阻塞任务池 | M2 引入 |
| `quinn` | QUIC 传输 | M2 引入；依赖 rustls，启用 ALPN |
| `rustls` | TLS 1.3 | M2 引入；客户端需自定义证书校验（指纹固定） |
| `rcgen` | 首次运行生成自签证书 | M2 引入 |
| `serde` / `postcard` | 消息序列化 | M2 引入；非自描述，版本变更需升协议版本 |
| `windows-sys` | GDI 抓屏、`StretchBlt` 缩放、DPI 感知 | **M1 已用**，仅 Windows 目标；未引入 `xcap`（见下） |
| `image` | JPEG 编解码、缩放 | **M1 已用**，仅启用 `jpeg` 特性 |
| `enigo` | 键鼠注入 | M3 引入；Windows 下基于 SendInput，受 UIPI 限制 |
| `clap` | 命令行 | M2 引入；M1 用 `std::env::args` 手写解析 |
| `anyhow` / `thiserror` | 错误处理 | **M1 已用** `anyhow`；协议错误后续用 `thiserror` |
| `tracing` / `tracing-subscriber` / `tracing-appender` | 结构化日志与滚动文件 | M2 引入 |
| `crossbeam-channel` | 线程之间传递帧 | **M1 已用**，有界通道实现背压 |
| `bytemuck` | RGBA 字节与数组互转 | M2 视需要引入；M1 直接拷贝 `Vec<u8>` |
| `toml` + `serde` | 配置文件 | M2 引入 |
| `rand` | 生成配对令牌 | M2 引入 |
| `sha2` + `subtle` | 证书指纹、常量时间比较 | M2 引入 |
| `directories` | 跨平台配置/数据目录 | M2 引入 |

版本策略：除 Bevy 外不在文档中写死版本号，实现时用 `cargo add` 锁定并把最终版本回填到本节（`Cargo.lock` 为准），避免文档与代码漂移。

> 关于 `xcap`：初版规划用它做跨平台捕获，但当前构建环境的 crates.io 访问受限，依赖缓存中只有 `windows-sys` 可用；M1 因此直接用 GDI 实现捕获（约 120 行 unsafe 封装）。后续若网络可用，可在 `FrameSource` 后追加 `xcap` 实现并保留 GDI 作为回退。

## 5. 线程模型

### 5.1 主机

```text
主线程：tokio 运行时（M2+）
 ├─ accept 循环（UDP Endpoint）
 ├─ 连接任务：读控制消息 → InputEvent → 注入队列
 ├─ 捕获线程（std::thread）：GDI 抓屏 + StretchBlt 缩放 → 有界通道(1)
 ├─ 编码任务：切条纹并行 JPEG → 有界通道(2)
 └─ 写任务：FrameBegin/FrameData/FrameEnd 分片写出 + Stats + Pong
```

- M1 已实现其中的“捕获线程 → 编码 → 解码 → 展示”链路，网络与注入留待 M2/M3。
- 捕获与编码不占用 tokio worker；GDI 与 JPEG 编码放在专用线程/`spawn_blocking`。
- 编码阶段内部用 4 条水平带并行（`std::thread::scope`），单条带一个独立 JPEG；接口仍以“整帧”为单位，解码端按 `y` 拼回。
- 有界通道满时丢弃旧帧并计数（`dropped_frames`），保证延迟不累积。
- 注入使用独立队列，输入优先级高于画面。

### 5.2 客户端

```text
Bevy 主线程（ECS）
 ├─ net_poll 系统：try_recv 网络事件 → 触发解码 / 更新状态
 ├─ apply_frame 系统：取最新解码结果 → 更新 Image 纹理
 ├─ input 系统：Bevy 输入 → 协议事件 → 有界通道
 └─ overlay 系统：更新 F3 文本

网络线程（独立 tokio runtime，M2+）
 ├─ 连接/握手/重连状态机
 ├─ 读循环：解帧、重组、Pong、Stats
 └─ 写循环：Input、Ping、Bye

解码线程（独立 std::thread）
 └─ 逐条 JPEG 解码 → 拼合整帧 RGBA → 有界通道(1) 交给主线程
```

- M1 没有网络线程，解码线程直接接收编码线程的输出，验证的是同一条解码/展示路径。
- 网络线程与解码线程通过 `crossbeam-channel` 与 Bevy 主线程通信；主线程只做 `try_recv`，每帧最多处理一条新画面。
- 解码结果带 `frame_id`，主线程丢弃比当前已显示更旧的帧。
- 网络线程崩溃/断开时通过事件通知主线程切换状态，主线程不直接持有 socket。

### 5.3 通道与背压

| 通道 | 容量 | 满时策略 |
| --- | --- | --- |
| 捕获 → 编码（主机） | 1 | 丢弃旧帧 |
| 编码 → 发送/解码（主机） | 2 | 丢弃旧帧并计数 |
| 输入（客户端 → 网络线程） | 256 | 合并/丢弃 `MouseMove`，优先保留按下与按键 |
| 解码结果（解码 → Bevy） | 1 | 丢弃新帧（保证主线程拿到的总是最新一帧） |
| 网络事件（网络线程 → Bevy） | 64 | 断开并报错，避免静默丢控制消息 |

## 6. Bevy 集成

### 6.1 App 与状态

- 使用 `DefaultPlugins`（`WindowPlugin` 设置标题、初始尺寸、是否可缩放）。
- M1 没有会话状态机：窗口启动即进入本机回环预览。状态机（`States`：`Menu` → `Connecting` → `Streaming` → `Disconnected`）随 M2 的会话层引入：
  - `OnEnter(Streaming)`：创建画面实体与叠加层。
  - `OnExit(Streaming)`：发送 `ReleaseAll`，清理实体，恢复本地光标。
  - 状态相关系统用 `run_if(in_state(...))` 限定作用域。

### 6.2 渲染

- `Camera2d` + `Sprite`（画面） + `bevy_ui` 叠加层（F3 文本、连接提示）。
- 纹理：按帧尺寸创建 `Image`（`TextureFormat::Rgba8UnormSrgb`），后续帧就地覆盖 `Image.data`（0.20 中该字段为 `Option<Vec<u8>>`）；尺寸变化时替换资源并更新 `Sprite.image`。
- 缩放：`scale = min(window_w / frame_w, window_h / frame_h)`，居中，留黑边；窗口 resize 时每帧重算。
- 呈现：`PresentMode::AutoVsync`，渲染目标 60 fps；F11 切换 `WindowMode::BorderlessFullscreen(MonitorSelection::Primary)`。
- 字体：默认字体 `FiraMono-subset` 不含 CJK 字形，`bevy_ui` 文本必须用 ASCII（中文会显示为方块或直接不渲染）；窗口标题由系统绘制，可以保留中文。M1 的叠加层因此使用英文。

### 6.3 输入

- 鼠标：`CursorMoved` + 当前缩放/偏移 → 归一化坐标；超出画面区域的事件丢弃；本地隐藏光标并在画面内绘制位置点。
- 键盘：Bevy `KeyCode` → 协议 `Key` 映射（`protocol::key`）；只处理 `Streaming` 状态。
- 滚轮：`MouseWheel` 事件 → `Wheel{dx, dy}`。
- 失焦：`WindowFocused(false)` 或状态切换时发送 `ReleaseAll`。
- 不转发系统级快捷键（见 [mvp.md](mvp.md) 限制）。

### 6.4 性能要点

- 主线程单帧工作（纹理拷贝 + 系统逻辑）控制在 8 ms 内；解码、网络、JPEG 编码全部离开主线程。
- 1920×1200 RGBA 纹理约 9.2 MB，20 fps 下每秒内存拷贝约 184 MB/s，属可接受范围，不要在主线程做额外的格式转换。
- 编码瓶颈在 JPEG 的 DCT/量化（与质量参数关系不大，实测 q30 与 q95 耗时相同），因此用 4 条水平带并行；`--strips` 可调，超过物理核数收益递减。
- 叠加层文本每秒最多更新 2 次，避免频繁重建 UI 文本。

## 7. 目录结构

| 路径 | 内容 | 现状 |
| --- | --- | --- |
| `src/main.rs` | 入口：解析 CLI，无头验证或启动预览窗口 | 已实现（M1） |
| `src/lib.rs` | 库入口，导出 capture/encode/decode/pipeline/app | 已实现（M1） |
| `src/capture.rs` | `FrameSource`、合成图案、GDI 屏幕捕获（`StretchBlt` 缩放） | 已实现（M1） |
| `src/encode.rs` | 缩放 + 横向条纹并行 JPEG 编码 | 已实现（M1） |
| `src/decode.rs` | 条纹解码并拼合整帧 RGBA | 已实现（M1） |
| `src/pipeline.rs` | 三线程管线、有界通道、无头验证与统计 | 已实现（M1） |
| `src/app.rs` | Bevy App：纹理显示、等比缩放、F3/F11、叠加层 | 已实现（M1） |
| `src/cli.rs` | clap 定义与参数校验 | 待实现；M1 用 `std::env::args` |
| `src/config.rs` | 配置读写与默认值 | 待实现 |
| `src/protocol/mod.rs` | 消息枚举、常量、错误码 | 待实现（M2） |
| `src/protocol/codec.rs` | 长度前缀分帧、postcard 编解码 | 待实现（M2） |
| `src/protocol/key.rs` | `Key` 枚举与 Bevy/平台映射 | 待实现（M3） |
| `src/net/transport.rs` | quinn 端点、连接、读写、保活 | 待实现（M2） |
| `src/net/tls.rs` | 证书生成、指纹、TOFU 校验 | 待实现（M2） |
| `src/host/inject.rs` | `enigo` 注入 | 待实现（M3） |
| `src/host/session.rs` | 主机会话循环、单客户端限制 | 待实现（M2） |
| `src/client/session.rs` | 连接/重连状态机 | 待实现（M2） |
| `src/client/input.rs` | 输入采集与坐标变换 | 待实现（M3） |
| `src/client/ui.rs` | 菜单与连接提示 | 待实现（M2） |

> `src/lib.rs` 把可测试逻辑（采集、编解码、管线、渲染）从二进制入口中分离；`main.rs` 只做参数解析与调用。

## 8. 配置

M1 参数通过命令行传入（`--fps`、`--max-width`、`--quality`、`--strips`、`--display`、`--test-pattern`、`--headless`），配置文件从 M2 引入。

位置（M2+）：Windows `%APPDATA%\opendesk\config.toml`；Linux `~/.config/opendesk/config.toml`。令牌单独存放在同目录 `token` 文件。

```toml
[host]
bind = "0.0.0.0"
port = 47820
display = 0
max_width = 1920
fps = 20
jpeg_quality = 70
strips = 4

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

- `trait FrameSource { fn next_frame(&mut self) -> anyhow::Result<Frame>; }`：生产实现为 GDI 捕获，测试/CI 实现为 `--test-pattern` 合成画面，主机管线无需屏幕即可运行。
- 已实现的单元测试：合成画面尺寸/帧号、编码缩放与质量、条纹编解码往返（含尾部条纹拼合检查）。
- `--headless SECS` 是无 GUI 的验收入口：输出 fps、采集/编码/解码耗时、捕获→解码延迟、JPEG 大小和丢帧数，平均帧率 < 18 fps 时退出码为 2。
- 端到端 GUI 以手动矩阵为准（见 [development.md](development.md)）；不引入需要 GPU 的自动化 E2E。
- `OPENDESK_TRACE=1` 会打印前 8 帧的编码细分耗时（缩放/转换/JPEG/最慢条纹），用于定位瓶颈。

## 11. 已知限制

1. M1 只捕获主显示器（`--display 0`）；多显示器切换在 M2+。
2. GDI 抓屏在 2400×1500、125% 缩放的面板上耗时约 48 ms（`StretchBlt` + `GetDIBits` + BGRA→RGBA），已接近 20 fps 的 50 ms 预算；再提升需要改为 Windows Graphics Capture 或异步回读。
3. 一帧由 4 条独立 JPEG 组成，条纹边界有轻微质量差异，且总大小略大于单张整帧 JPEG（约 +2%~5%）。
4. 单条 QUIC 流承载全部消息，大帧会推迟输入消息（应用层队头阻塞，M2 需评估多流）。
5. JPEG 帧内编码，带宽随画面变化波动，静态画面也按节奏发送。
6. 仅 Windows 主机；Linux 客户端为尽力支持（X11）。
7. 非美式键盘布局的字符级输入不保证正确。
8. 系统级快捷键（`Win`、`Alt+Tab` 等）由客户端系统截获，不保证转发。
9. 单显示器、单客户端；无音频、剪贴板、文件传输。
10. 首次连接依赖 TOFU，无法防御首次 MITM。
11. Bevy UI 文本仅支持 ASCII（默认字体无 CJK），需要中文界面时须引入自定义字体资源。
