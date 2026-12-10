# 线路协议 v1（MVP）

> 状态：设计稿，尚未实现。实现时协议常量集中在 `src/protocol/mod.rs`；
> 若实现与本文档出现偏差，以本文档为准并同步修订，不允许只改代码不改文档。

## 1. 传输层

| 项目 | 取值 |
| --- | --- |
| 传输 | QUIC（`quinn`） |
| 端口 | UDP 47820（`--port` 可覆盖） |
| ALPN | `opendesk/1` |
| TLS | 1.3，自签证书；不启用 mTLS、不启用 0-RTT |
| 流 | 客户端发起 1 条双向流，承载全部消息（双向复用） |
| 空闲超时 | 15 s；客户端每 5 s 发送 `Ping` 保活 |
| 流控 | 使用 quinn 默认值；应用层再做帧级背压与丢弃 |

单一流在 MVP 中带来应用层队头阻塞：大帧会推迟后续输入消息。局域网内帧约 100–200 KB，可接受；后续版本改为每帧独立流或 QUIC datagram。

## 2. 消息分帧

- 每条消息：`u32` 小端长度前缀 + `postcard` 序列化负载。
- 长度上限 1 MiB；`0` 视为协议错误（`Protocol`）。
- `FrameData` 的分片负载上限 32 KiB，便于分包与重组。
- `postcard` 非自描述：字段/枚举变更必须提升 `PROTOCOL_VERSION`。

## 3. 版本协商

- `PROTOCOL_VERSION: u16 = 1`。
- 客户端在 `Hello` 中携带版本；主机校验主版本，不一致返回 `Error{code: VersionMismatch}` 后关闭。
- `Welcome` 回带双方生效的版本，客户端再次校验。

## 4. 握手与认证

```mermaid
sequenceDiagram
    participant C as 客户端
    participant S as 主机
    C->>S: QUIC 连接（TLS 1.3，ALPN opendesk/1）
    C->>S: Hello{version, token}
    alt 令牌正确且指纹匹配
        S->>C: Welcome{version, session_id, screen, codec}
        loop 串流
            S->>C: FrameBegin{frame_id, width, height, capture_ts_ms, last_input_seq, encode_ms}
            S->>C: FrameData{frame_id, chunk}
            S->>C: FrameEnd{frame_id}
        end
        C->>S: Input{seq, event}
        C->>S: Ping{seq}
        S->>C: Pong{seq}
    else 令牌错误
        S->>C: Error{code: Unauthorized, message}
        S--xC: 关闭连接
    end
```

- **令牌**：32 字节 CSPRNG 随机数，Base32（无填充）编码；主机首次运行生成，写入独立 `token` 文件并在控制台打印。比较必须使用常量时间实现（`subtle`）。
- **指纹**：主机自签证书 DER 的 SHA-256，展示为大写十六进制、冒号分隔。客户端首次连接记录到配置（TOFU），后续不匹配即拒绝，需 `--reset-pin`。
- **防爆破**：同一 IP 在 60 s 内 3 次认证失败后，60 s 内直接拒绝（仍返回 `Unauthorized`）。
- **握手超时**：QUIC 连接建立 5 s，`Hello`→`Welcome` 5 s，超时即关闭。
- **并发**：主机同一时间只接受一个活动会话；第二个连接返回 `Error{code: Busy}` 后关闭。

## 5. 消息定义

编码为 Rust 枚举，`serde` + `postcard`：

```rust
pub const PROTOCOL_VERSION: u16 = 1;
pub const ALPN: &[u8] = b"opendesk/1";
pub const DEFAULT_PORT: u16 = 47820;
pub const MAX_MESSAGE: usize = 1024 * 1024;
pub const MAX_CHUNK: usize = 32 * 1024;

#[derive(Serialize, Deserialize)]
pub enum ClientMsg {
    Hello { version: u16, token: String },
    Input { seq: u32, event: InputEvent },
    Ping { seq: u32, client_ts_ms: u64 },
    Bye { reason: String },
}

#[derive(Serialize, Deserialize)]
pub enum ServerMsg {
    Welcome { version: u16, session_id: u64, screen: ScreenInfo, codec: Codec },
    FrameBegin {
        frame_id: u32,
        width: u32,
        height: u32,
        capture_ts_ms: u64,
        last_input_seq: u32,
        encode_ms: u16,
        strips: u16,
    },
    FrameData { frame_id: u32, data: Vec<u8> },
    FrameEnd { frame_id: u32 },
    Stats { fps: u16, encode_ms: u16, dropped_frames: u32 },
    Pong { seq: u32 },
    Error { code: ErrorCode, message: String },
}

#[derive(Serialize, Deserialize)]
pub enum InputEvent {
    MouseMove { x: f32, y: f32 },
    MouseButton { button: MouseButton, pressed: bool, x: f32, y: f32 },
    Wheel { dx: f32, dy: f32 },
    Key { key: Key, pressed: bool },
    ReleaseAll,
}

#[derive(Serialize, Deserialize)]
pub struct ScreenInfo {
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub display_index: u32,
}

#[derive(Serialize, Deserialize)]
pub enum Codec {
    Jpeg { quality: u8, strips: u16 },
}

#[derive(Serialize, Deserialize)]
pub enum MouseButton {
    Left, Right, Middle, Back, Forward,
}

#[derive(Serialize, Deserialize)]
pub enum ErrorCode {
    Protocol,
    Unauthorized,
    VersionMismatch,
    Busy,
    ScreenUnavailable,
    Timeout,
    Internal,
}
```

### 5.1 `Key` 枚举（MVP 子集）

字母 `A`–`Z`、数字 `Digit0`–`Digit9`、`F1`–`F12`、`Escape`、`Tab`、`Backspace`、`Enter`、`Space`、`ShiftLeft`、`ShiftRight`、`ControlLeft`、`ControlRight`、`AltLeft`、`AltRight`、`MetaLeft`、`MetaRight`、方向键四向、`Home`、`End`、`PageUp`、`PageDown`、`Insert`、`Delete`、`CapsLock`、`Minus`、`Equal`、`BracketLeft`、`BracketRight`、`Backslash`、`Semicolon`、`Quote`、`Comma`、`Period`、`Slash`、`Backquote`、`PrintScreen`、`ScrollLock`、`Pause`。

主机侧通过 `enigo` 映射到平台按键；客户端侧由 Bevy `KeyCode` 映射到本枚举。**MVP 只保证物理键位一致，不保证非美式布局的字符级正确**（例如 AZERTY 会与本地布局不同），此限制写入用户文档。

## 6. 输入语义

- 坐标一律归一化到 `[0, 1]`，`(0, 0)` 为捕获画面左上角；与客户端窗口大小、HiDPI 缩放无关。
- 主机换算：`px = round(x * (width - 1))`，`py = round(y * (height - 1))`，使用绝对定位（`enigo` 绝对移动）。
- `MouseButton` 事件自带坐标，保证「移动被合并/丢弃」后点击位置仍准确。
- `Wheel` 的 `dx`/`dy` 以「1 格 = 1.0」为单位；主机需区分水平与垂直滚轮。
- 客户端在窗口失焦、离开串流、断开前发送 `ReleaseAll`，避免主机出现「按键卡住」。
- 客户端对 `MouseMove` 做 16 ms 合并（只保留最新坐标），以降低带宽；按下/释放不做合并。
- **不转发的按键**（MVP 限制）：`Win` 键等系统级组合由客户端操作系统截获，无法保证送达主机；用户文档需说明。

## 7. 帧传输与丢弃

- `frame_id` 从 0 开始单调递增，`u32` 回绕。
- 一帧 = `FrameBegin` + 若干 `FrameData` + `FrameEnd`，在同一流上顺序发送。
- **M1 起帧内使用条纹并行编码**：一帧由 `strips`（默认 4）条水平 JPEG 组成，每条覆盖 `height / strips` 行；`FrameBegin.strips` 给出条数，其后按 `y` 升序依次发送各条纹的 `FrameData`/`FrameEnd`，客户端按 `y` 偏移拼合整帧。M1 暂不传输条纹布局，M2 实现时可在 `FrameBegin` 增加每条带的 `(y, height)` 列表。
- 客户端按 `frame_id` 重组；收到更新的 `FrameBegin` 时丢弃未完成的旧帧。
- 未在 2 s 内完成的帧视为残缺并丢弃。
- 主机侧背压：捕获→编码→发送之间使用容量 1–2 的有界通道；通道满时丢弃最旧帧并累加 `dropped_frames`，通过 `Stats` 上报。
- 客户端侧背压：解码输出队列容量 1，满时丢弃新帧（保留当前画面），避免延迟越滚越大。

## 8. 心跳与统计

- 客户端每 5 s 发送 `Ping{seq}`；主机立即回 `Pong{seq}`；客户端据此计算 RTT。
- 主机每 1 s 发送 `Stats{fps, encode_ms, dropped_frames}`。
- **输入延迟（近似端到端）**：客户端为每个 `Input` 分配递增 `seq` 并记录发送时刻；当收到 `last_input_seq >= seq` 的帧时，用当前时刻减去发送时刻得到样本。该值不含解码与显示延迟，误差约 1 帧，用于验收与调优足够。
- 超过 15 s 未收到任何消息（含帧）则判定连接失效并触发重连。

## 9. 错误码与关闭

| 场景 | 消息 | QUIC 应用错误码 |
| --- | --- | --- |
| 协议错误（长度非法、无法解码） | `Error{Protocol}` | 1 |
| 认证失败 | `Error{Unauthorized}` | 2 |
| 版本不匹配 | `Error{VersionMismatch}` | 3 |
| 已有会话 | `Error{Busy}` | 4 |
| 捕获失败（显示器不存在等） | `Error{ScreenUnavailable}` | 5 |
| 空闲超时 | `Error{Timeout}` | 6 |
| 内部错误 | `Error{Internal}` | 7 |
| 正常结束 | `Bye{reason}`，随后关闭 | 0 |

服务端在发送 `Error` 后应给予短暂写超时（≤ 1 s）再关闭，避免消息被丢。

## 10. 安全模型

**假设**：局域网环境，链路与端点基本可信；MVP 不承诺抵御已被入侵的同网段主机。

- 所有流量由 TLS 1.3 保护；令牌仅在加密通道内传输。
- 自签证书 + 指纹固定（TOFU）可发现中间人，但**首次连接无法防御 MITM**——这是 TOFU 的固有弱点，需在文档中明确，可通过带外核对指纹缓解。
- 令牌以明文存于 `token` 文件，依赖文件系统权限（Windows 下由用户目录 ACL 保护）；不写日志。
- 主机默认监听 `0.0.0.0`，必须配置令牌；`--no-auth` 仅允许在绑定回环地址时使用，否则拒绝启动。
- 认证失败按 IP 限速；错误消息不区分「令牌错误」与「无令牌」，避免探测。
- 不实现会话录制、剪贴板与文件传输，因此不存在对应数据外泄面。

**已知弱点**：无前向保密之外的额外防护、无二次确认弹窗、无公网加固（如 IP 白名单、速率限制的分布式实现）。

## 11. 扩展预留

- 多显示器：`ScreenInfo.display_index` 已预留，后续可增加 `SwitchDisplay{index}`。
- 音频/剪贴板：独立流 ID（`stream_id`）承载，不复用控制流。
- H.264：`Codec` 枚举新增变体，客户端按 `Welcome.codec` 选择解码路径。
- 低延迟模式：改用 QUIC datagram + FEC，`FrameData` 语义不变。
- 优雅升级：`PROTOCOL_VERSION` 递增，主机可同时接受 N 与 N+1 两个版本一段时间。
