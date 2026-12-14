# 架构（0.0.1）

> 状态：M1–M4 已完成；**0.0.1** 在既有基础上新增图形启动器（GUI）、按 ID 连接（ID 服务）
> 与系统音频（WASAPI 回环 + Opus + cpal）。范围与验收见 [mvp.md](mvp.md)，线路细节见
> [protocol.md](protocol.md)。

## 1. 总体结构

```mermaid
flowchart LR
    subgraph H["主机 opendesk host / GUI 共享"]
        CAP["屏幕捕获<br/>GDI BitBlt/StretchBlt"] --> ENC["条纹并行 JPEG<br/>image"]
        AUD["系统音频回环<br/>WASAPI"] --> OPUS["Opus 编码<br/>48 kHz 立体声"]
        ENC --> FRM["协议分帧<br/>u32 长度 + 类型"]
        OPUS --> FRM
        INJ["输入注入<br/>enigo"]
    end
    TR["QUIC + TLS 1.3<br/>opendesk/1<br/>指纹 TOFU"]
    IDS["外部兼容 ID 服务<br/>ALPN opendesk-id/1"]
    subgraph C["客户端（GUI / connect）"]
        DE["解帧"] --> DEC["条纹解码 + 拼合"]
        DEC --> TEX["Bevy Image 纹理"]
        TEX --> REN["渲染<br/>Camera2d + Sprite"]
        DECA["Opus 解码"] --> PLAY["cpal 播放"]
        INP["输入采集<br/>Bevy Input"]
        UI["启动器 / 状态叠加层<br/>bevy_ui"]
    end
    FRM --> TR
    TR --> DE
    TR --> DECA
    INP --> TR
    TR --> INJ
    H -.注册 ID->端口.-> IDS
    C -.按 ID 查地址.-> IDS
```

- 画面、音频与输入复用同一条 QUIC 双向流；ID 服务使用独立端点与 ALPN，只做地址解析。
- 首连仍是 TOFU：ID 服务只返回地址，证书指纹不匹配时客户端仍会拒绝。

## 2. 进程形态

- **单二进制 + 子命令**：
  - `opendesk`（无参数）：图形启动器。左侧显示本机 ID/令牌并可开始/停止共享；右侧输入
    ID 或 `ip:port` + 令牌后连接，连上即切到全屏远程画面，F12 返回启动器。
  - `opendesk host [...]`：纯后台主机（无窗口）。
  - `opendesk connect <ID|HOST:PORT>`：直接进入远程画面（F12 断开、R 重连）。
  - `opendesk relay [...]`：中继服务。
  - `opendesk service [...]` / `opendesk agent [...]`：Windows 服务化。
  - `opendesk local [...]`：本机画面回环（M1 验证用；也保留 `--test-pattern --headless` 旧形式）。
  - 本地 `id-server` 已移除；按 ID/中继模式需外部兼容 ID 服务。
- **GUI 不阻塞主机/客户端网络**：主机在后台线程运行，GUI 通过 `HostHandle::stop` 停止；
  客户端会话在独立线程运行，GUI 通过事件通道更新状态。
- **客户端使用 Bevy**：窗口、渲染、输入、启动器与叠加层全部由 Bevy ECS 驱动。
- **主机不初始化 Bevy**：主机不创建窗口、不依赖 GPU；音频采集是独立标准线程。
- 不拆 workspace：共享代码多、发布简单。

## 3. 组件职责

| 组件 | 职责 | 状态 |
| --- | --- | --- |
| `capture` | Windows GDI 抓取主显示器，`StretchBlt` 直接缩放到目标宽度，BGRA→RGBA；合成画面用于测试 | 完成 |
| `encode` | 按 `max_width` 缩放，RGBA→RGB，切横向条纹并行 JPEG | 完成 |
| `decode` | 逐条解码并按 `y` 拼合整帧 RGBA | 完成 |
| `pipeline` | 本机回环三线程管线、有界通道、`--headless` 验收 | 完成 |
| `protocol` | 消息枚举、长度前缀分帧、手写小端编解码、版本与错误码（v5） | 完成 |
| `config` | TOFU 状态、令牌、ID/secret、`config.toml` 读写、随机数、十六进制、常量时间比较 | 完成 |
| `logging` | tracing 初始化：每日滚动文件 + stderr，会话级字段 | 完成 |
| `transport` | QUIC/TLS 配置、证书与指纹、ALPN、消息分帧 | 完成 |
| `host` | QUIC 监听、认证与限速、单会话 Busy、采集/编码/发送、音频、Ping/Pong、输入应用、Stats、可停止句柄与事件 | 完成 |
| `client` | QUIC 连接、TOFU、按 ID 解析目标、接收与解码、音频播放、输入上行、心跳、自动重连、无头压测 | 完成 |
| `ids` | ID 客户端协议（注册/查询/Control/票据）；本地 ID 服务端已移除 | 新增 |
| `audio` | Opus 编解码、立体声重采样、WASAPI 回环采集、cpal 播放与有界环形缓冲 | 新增 |
| `clipboard` | Windows 剪贴板读写（GUI 粘贴令牌 / 复制 ID） | 新增 |
| `app` | Bevy 窗口：二合一启动器、远程画面、输入采集、F3/F11/F12/R、状态叠加；文本输入用社区 crate `bevy_text_edit` | 完成 |
| `inject` | `enigo` 键鼠注入、按键状态跟踪与释放 | 完成 |

## 4. 依赖选型

| crate | 用途 | 状态 |
| --- | --- | --- |
| `bevy` 0.20.1 | 客户端窗口、渲染、输入、UI | 使用中（`--no-default-features` + 2d/ui/窗口/`system_font_discovery`/png；`bevy_text_edit` 另外启用 `bevy_ui_widgets`/`bevy_picking`/`ui_picking`/`bevy_state`/`bevy_gilrs`） |
| `bevy_text_edit` 0.10.1 | 社区文本输入：焦点、光标、按键/Home/End、过滤、长度限制、占位符、Ctrl+V | 新增（锁定 `bevy_auto_timer = 0.5.0`，0.6 改了 API） |
| `image` 0.25 | JPEG 编解码、缩放 | 使用中（仅 `jpeg` 特性） |
| `crossbeam-channel` 0.5 | 线程间有界通道 | 使用中 |
| `anyhow` 1 | 错误上下文 | 使用中 |
| `clap` 4（derive） | CLI 子命令、参数解析、帮助/版本与值校验 | 使用中 |
| `windows-sys` 0.61 | GDI 抓屏、DPI、随机数、剪贴板 | 使用中（仅 Windows） |
| `tokio` 1 | 异步运行时（QUIC、网络任务、定时器） | 使用中 |
| `quinn` 0.11 | QUIC 传输 | 使用中（`runtime-tokio`、`rustls`、`ring`） |
| `rustls` 0.23 | TLS 1.3 | 使用中（ring provider） |
| `rcgen` 0.14 | 自签 ECDSA P-256 证书 | 使用中 |
| `sha2` 0.10 | 证书 SHA-256 指纹 | 使用中 |
| `enigo` 0.6 | 键鼠注入 | 使用中（Windows 后端） |
| `wasapi` 0.28 | 系统声音回环采集 | 新增（仅 Windows） |
| `audiopus` 0.2 | Opus 编解码（libopus C 库） | 新增 |
| `cpal` 0.18 | 客户端音频播放 | 新增 |
| `serde` + `toml` | 配置文件读写 | 使用中 |
| `tracing` / `tracing-subscriber` / `tracing-appender` | 结构化日志与每日滚动文件 | 使用中 |

版本策略：以 `Cargo.toml` / `Cargo.lock` 为准；依赖变更需同步本节与 [development.md](development.md)。

## 5. 线程模型

### 5.1 主机（`host`）

```text
GUI 线程 / CLI 主线程
 └─ host::start：读取令牌/证书、生成或读取 ID、创建 QUIC Endpoint（端口 0 时取实际端口）
     ├─ 打印监听信息并返回 HostHandle（info + stop + join）
     ├─ ID 注册线程（可选）：每 10 s 向 ID 服务续约，失败只告警
     └─ 主机线程：tokio 运行时（2 worker）
         ├─ accept 循环（一次只服务一个客户端）；stop 置位后关闭 endpoint 退出
         ├─ ID 控制任务：媒体端点连 ID 服务，收 PunchNotify 后向客户端发打洞探测
         ├─ 中继任务（可选）：ID 取票 → 连中继 → AllocateHost → 上报 session_id →
         │  等待 Paired → 嵌套 TLS 服务端 → 进入同一会话处理
         └─ 每连接 task：serve_session（直连/中继共用）
             ├─ 握手：Hello → 校验版本/令牌（按 IP 限速）→ 单会话检查 → Welcome
             ├─ 读 task：Ping → Pong、Input → enigo 注入、Bye → 结束
             ├─ 采集线程（std::thread）：GDI/合成画面 → 有界通道(1)
             ├─ 编码线程（std::thread）：条纹并行 JPEG → tokio mpsc(2)
             ├─ 音频线程（std::thread）：WASAPI 回环 → Opus → tokio mpsc(8)，满时丢包；
             │  运行时静音时只读并丢弃数据（不编码/不发送）
             └─ 写 task：FrameBegin + Strip×N + FrameEnd、Audio、Stats、Pong
```

- 直连使用 `session::SessionIo::from_quic`；中继使用 `SessionIo::from_server_tls`，握手后的消息逻辑完全共用。
- 主机可同时监听直连与中继；两者竞争同一个 `ActiveSession`，后到者收到 `Busy`。

- 采集/编码/音频保持标准线程（GDI、JPEG、WASAPI 都是阻塞操作），通过 tokio mpsc 交给写 task。
- 写 task 用 `select!` 在帧（有界 2）、音频（有界 8）、Pong 与每秒 Stats 之间调度；
  帧总是整帧写完，音频不会插入帧中间。
- 认证失败限速：同一 IP 60 s 内失败 3 次后拒绝 60 s；单会话：第二个已认证连接收到 `Busy`。
- 事件（`HostEvent`）：客户端连接/断开、ID 注册成功/失败、音频不可用，用于 GUI 状态面板。
- 运行时音频：`HostConfig.audio_enabled: Arc<AtomicBool>` 与 GUI 共享，`HostHandle` 提供
  `audio_enabled()/set_audio_enabled()/audio_available()`；采集线程每轮检查开关。启动时
  `audio=false` 不会创建采集线程，因此运行时只能静音/恢复，不能从关闭状态打开。

### 5.2 客户端（`client`）

```text
Bevy 主线程（ECS）
 ├─ poll_client_events：取事件 → 更新纹理/状态/统计
 ├─ fit_video / update_overlay / shortcuts
 └─ handle_client_shortcuts：F12 断开并返回启动器；R 重新拉起会话线程（CLI 直连时保持画面）

客户端线程（std::thread，内部 current-thread tokio 运行时）
 ├─ 解析目标：纯数字 ID → ids::lookup_async 查地址；否则按地址解析
 ├─ 直连（默认）：LookupPunch + Punch → 候选直连/打洞；超时自动中继
 ├─ 中继（`--relay`/回退）：LookupRelay 取票据 → 连中继 → ConnectClient → Paired →
 │  在配对流上做嵌套 TLS → 证书指纹 TOFU → Hello → Welcome
 ├─ 音频：初始化 Opus 解码器与 cpal 播放器（设备不可用则仅告警）
 ├─ 读 task：FrameBegin/Strip/FrameEnd → 解码 → 事件通道（32）
 ├─ 主循环 select!：收帧、Audio → 解码播放、输入通道（256）、每 5 s Ping、每 500 ms 统计
 └─ 断开后退避重连：1/2/4/8/10 s，最多 5 次
```

- 两条路径共用 `run_session`；日志字段 `path=direct|relay`。
- 中继路径下客户端连的是中继地址，但 TLS 握手仍在主机与客户端之间完成（嵌套 TLS），
  证书指纹固定与直连一致。

- 客户端线程与 Bevy 通过 `crossbeam-channel`（事件）与 `tokio::sync::mpsc`（输入）通信；
  UI 满时丢弃帧，保证低延迟。
- 音频播放使用 `Arc<Mutex<VecDeque<f32>>>` 环形缓冲（最多约 2 秒），cpal 回调只取数据；
  重采样与声道映射在解码线程完成，溢出丢最旧数据。`ClientConfig.audio_enabled: Arc<AtomicBool>`
  供 GUI/F4 运行时静音：静音时跳过解码/播放（主机仍发送，F3 显示 `(muted)`）。
- 输入延迟：主机在读 task 中应用输入并记录 `last_input_seq`，客户端收到帧后对账，F3 显示 p50/p95。
- 认证/版本/指纹类错误为致命错误，不重试；网络错误可重试。

### 5.3 ID 服务与中继服务（概要）

ID 服务、中继服务、打洞信令、票据与部署的完整内容统一见
[server/README.md](server/README.md)。

- **ID 服务（外部实现）**：兼容 `opendesk-id/1` 的 QUIC Endpoint；本项目只保留客户端协议
  （注册、查询、Control、票据），不再内置 `opendesk id-server`。
- **中继服务**：QUIC（47822）+ TCP/TLS（47823，可配 443）双监听；按 `session_id` 配对
  主机反向隧道与客户端，只转发字节；主机/客户端在配对流内做嵌套 TLS。
- 同一 ID 租约内只接受同一 secret；续约保留 `relay_session`；中继会话超限/带宽上限可配。

### 5.4 通道与背压

| 通道 | 容量 | 满时策略 |
| --- | --- | --- |
| 捕获 → 编码（主机） | 1 | 丢弃旧帧 |
| 编码 → 发送（主机） | 2 | 丢弃旧帧并计数 |
| 音频 → 发送（主机） | 8 | 丢弃该 Opus 包 |
| 客户端事件（帧/状态） | 32 | 丢弃该帧（`try_send`） |
| 客户端输入（Bevy → 会话） | 256 | 丢弃事件（`try_send`） |
| 本机回环：解码 → Bevy | 1 | 丢弃新帧 |
| 主机事件（GUI） | 128 | 丢弃事件（`try_send`） |

## 6. Bevy 集成

### 6.1 App 与界面

- 使用 `DefaultPlugins`，关闭 Bevy 的 `LogPlugin`（进程日志已由 `logging` 初始化，避免重复设置）。
- 界面分两种屏幕（`Screen`）：`Launcher`（二合一启动器）与 `Remote`（远程画面）。
  不用 `States`：屏幕切换与连接状态都由 `Ui`/`ClientFeed` 资源驱动。
- 启动器布局用窗口宽高比例（`R_*` 常量）描述，UI 节点与鼠标命中测试共用同一组常量；
- 文本输入使用社区 crate `bevy_text_edit`：`TextEditable` 负责点击聚焦、光标/Home/End、
  正则过滤（ID/地址与十六进制令牌）、长度上限、占位符与 Ctrl+V 粘贴（`arboard`）；
  应用侧只在连接时读取文本（去掉显示光标 `|`），不再自行处理按键到字符的映射。
- 系统顺序（`.chain()`）：启动器指针/键盘 → 主机事件 → 更新启动器 UI → 本机/远程帧与事件 →
  视频缩放 → 输入上行 → 叠加层 → 快捷键 → 屏幕可见性 → 冒烟截图。
- 启动器音频按钮：「关闭/开启主机音频」切换 `HostHandle` 的运行时开关；「关闭/开启远程音频」
  切换 `ClientFeed.audio_enabled`。远程画面 `F4` 等价于后者，F3 叠加层显示 `(muted)`。
- 只更新变化的文本/颜色，避免逐帧触发文本排版。

### 6.2 渲染

- `Camera2d` + `Sprite`（画面） + `bevy_ui` 叠加层与启动器。
- 纹理：按帧尺寸创建 `Image`（`TextureFormat::Rgba8UnormSrgb`），后续帧就地覆盖 `Image.data`；
  尺寸变化时替换资源并更新 `Sprite.image`。
- 缩放：`scale = min(window_w / frame_w, window_h / frame_h)`，居中留黑边，每帧重算。
- 呈现：`PresentMode::AutoVsync`；F11 切换 `WindowMode::BorderlessFullscreen(MonitorSelection::Primary)`。
- 字体：启用 `system_font_discovery`，优先「Microsoft YaHei → Segoe UI → Consolas → 内嵌 FiraMono」，
  因此启动器可以显示中文（远程叠加层仍以 ASCII 为主，避免在高帧率下频繁排版）。
- 窗口默认 1180×680 逻辑像素（高 DPI 下由系统放大）；远程画面按 F11 全屏。

### 6.3 性能要点

- 主线程只做纹理拷贝与轻量逻辑；解码、网络、JPEG、Opus、WASAPI 都在工作线程。
- 1920×1200 RGBA 纹理约 9.2 MB，20 fps 下每秒拷贝约 184 MB/s。
- 编码瓶颈在 JPEG 的 DCT/量化，用 4 条水平带并行；`--strips` 可调。
- 音频 48 kbps / 20 ms 一包，带宽约 6 KB/s，对画面预算影响可忽略。

## 7. 目录结构

| 路径 | 内容 |
| --- | --- |
| `src/main.rs` | CLI：GUI / host / connect / relay / service / agent / local |
| `src/lib.rs` | 库入口，导出模块与配置类型 |
| `src/capture.rs` | `FrameSource`、合成画面、GDI 捕获 |
| `src/encode.rs` / `src/decode.rs` | 条纹并行 JPEG 编码 / 解码拼合 |
| `src/pipeline.rs` | 本机回环管线与 `--headless` |
| `src/protocol.rs` | 消息定义、分帧、编解码（v5，含 Audio） |
| `src/config.rs` | `config.toml`、令牌、ID/secret、pins、随机数、十六进制 |
| `src/transport.rs` | QUIC/TLS 配置、证书与指纹、ALPN 参数化 |
| `src/host.rs` | 主机监听、认证、串流、音频、输入应用、可停止句柄 |
| `src/client.rs` | 客户端连接、TOFU、按 ID 解析、接收、音频播放、输入上行、重连 |
| `src/ids.rs` | ID 客户端协议：主机注册、客户端查询、Control/打洞/票据 |
| `src/audio.rs` | Opus 编解码、重采样、WASAPI 回环、cpal 播放 |
| `src/clipboard.rs` | Windows 剪贴板读写 |
| `src/inject.rs` | `enigo` 注入与按键释放 |
| `src/app.rs` | Bevy 窗口：启动器 + 远程画面 + 输入采集 + 冒烟截图 |
| `src/logging.rs` | tracing 初始化与滚动日志 |
| `tests/m2_session.rs` | 会话层集成测试（7 个，QUIC 回环） |
| `scripts/package.ps1` / `scripts/soak.ps1` / `scripts/gui-capture.ps1` / `scripts/text-input-smoke.ps1` / `scripts/gui-connect-smoke.ps1` / `scripts/audio-toggle-smoke.ps1` | 打包 / 30 分钟压测 / GUI 截图 / 文本输入冒烟 / GUI 连接冒烟 / 音频运行时开关冒烟 |

## 8. 配置与数据文件

数据目录：`%APPDATA%\opendesk`；不可写时自动回退到 exe 同目录 `.opendesk`、再退到当前目录 `.opendesk`；`OPENDESK_HOME` 可显式覆盖（显式设置时不回退）。

| 文件 | 内容 |
| --- | --- |
| `token` | 主机配对令牌（64 位十六进制） |
| `id` | 本机 9 位连接 ID（首次运行生成） |
| `id.secret` | ID 注册 secret（64 位十六进制，防抢注） |
| `cert.der` / `key.der` | 主机自签证书与私钥（DER） |
| `pins` | 客户端固定的证书指纹，每行 `addr fingerprint`；按 ID 连接时 `addr` 为 `id:<ID>` |
| `config.toml` | 主机/客户端/ID/音频/日志配置（命令行优先） |
| `logs/opendesk.log.YYYY-MM-DD` | 每日滚动日志（session_id、peer、错误） |

运行参数（节选）：

```text
opendesk                                                        # GUI 启动器
opendesk host [--test-pattern] [--id ID] [--id-server ADDR] [--no-id] [--no-audio]
opendesk connect <ID|HOST:PORT> [--token HEX] [--id-server ADDR] [--no-audio] [--reset-pin]
opendesk connect ... --headless SECS [--audio]                  # 无头压测
opendesk relay [--bind ADDR] [--port 47822] [--tcp-port 47823]
opendesk service <install|start|stop|status|sas|run>           # Windows 服务化
# 本地 id-server 已移除；按 ID/中继模式需外部兼容 ID 服务。
```

配置文件在首次运行时自动生成；命令行参数优先，`OPENDESK_HOME` 可覆盖数据目录。

## 9. 错误处理与日志

- 协议错误用 `anyhow` 附加上下文；客户端区分致命错误（认证/版本/指纹/ID 不存在）与可重试错误（网络）。
- 主机与客户端通过 `tracing` 输出会话开始/结束、认证失败、重连与错误；日志同时写入
  `<数据目录>/logs/opendesk.log.YYYY-MM-DD`（每日滚动）和 stderr，字段含 `session_id`、`peer`。
- 音频不可用（无设备、WASAPI 初始化失败、cpal 打不开）只打印警告，不影响画面/输入。
- 客户端 `connect_once` 的错误信息直接面向用户（令牌错误、指纹不一致、ID 未注册等）。
- F3 叠加层展示连接状态与错误；进程不 panic。

## 10. 可测试性

- **29 个单元测试**：协议编解码/分帧/输入事件/按键数值、配置解析与旧配置补段、令牌/ID/指纹存储、常量时间比较、
  条纹编解码往返、enigo 按键映射、空注入器、延迟分位数、证书生成、Opus 编解码往返、
  重采样、剪贴板往返、ID 编解码与服务查询回环等。
- **7 个集成测试**（`tests/m2_session.rs`，真实 QUIC/TLS 回环）：完整串流出帧、令牌错误、
  证书指纹变化拒绝、单会话 Busy、认证失败限速、输入回执与延迟、指纹存储。
- `--headless`：本机管线（fps < 18 时退出码 2）与远程连接压测
  （`connect --headless SECS`，输出帧率/RTT/延迟/音频包速率/内存漂移）。
- `scripts/gui-capture.ps1`：用 `OPENDESK_SCREENSHOT` 让 GUI 自己截图，做启动器冒烟检查。
- `scripts/soak.ps1` 做 30 分钟压测；`scripts/package.ps1` 产出 zip + SHA256SUMS。

## 11. 已知限制

1. **首次连接 TOFU 弱点**：自签证书指纹固定只能发现后续变化，首次连接仍可能被主动 MITM 替换。
2. **ID 服务不是认证中心**：它只解析地址；务必让客户端固定主机指纹（默认行为）。
3. 单客户端：第二个连接收到 `Busy` 后关闭；不支持多客户端并发。
4. QUIC 走 UDP：企业网络/防火墙可能拦截 47820（会话）与 47821（ID 服务），需放行 UDP。
5. 仅主显示器；GDI 抓屏在 2400×1500/125% 面板上约 48 ms，接近 20 fps 预算。
6. 一帧由 4 条独立 JPEG 组成，条纹边界有轻微质量差异。
7. 输入注入受 UIPI 限制：无法操作以管理员权限运行的窗口；系统级快捷键不保证转发。
8. 非美式键盘布局的字符级输入不保证正确（enigo 按物理键位注入）。
9. **音频仅 Windows 主机**（WASAPI 回环）；只采集系统声音、不含麦克风；无 Opus PLC/抖动缓冲，
   丢包时会短暂静音。音频设备缺失时自动降级为无音频。运行时静音：主机停止发送，客户端
   本地丢弃；启动时 `[audio] enabled=false` 则本次进程无法在运行时重新开启主机采集。
10. 启动器文本输入基于 `bevy_text_edit`：不支持 IME（拼音组合输入）与选区/复制，支持 Ctrl+V 粘贴；
    剪贴板走 `arboard`，被其他程序占用时可能失败。`COPY ID/令牌` 按钮仍用原生剪贴板实现。
11. 首次使用 `--headless` 之外的真实桌面需要人工确认 AC-4/5/6（点击精度、逐键输入、组合键）。

## 12. 隧道/中继（概要）

- 客户端默认直连/打洞优先，`direct_timeout_ms` 失败后自动中继；`--relay`/`--no-direct` 可强制。
- 中继同时监听 QUIC（47822）与 TCP/TLS（47823，可配 443），按 `session_id` 配对字节流；
  主机/客户端在流内做嵌套 TLS，证书 TOFU 与媒体协议 v5 不变。
- F3 显示 `path: direct|relay`；主机日志区分 `relay`/`relay-tcp`。

完整设计、ID/中继协议表、打洞时序、票据/安全、部署与测试统一见
[server/README.md](server/README.md)。
