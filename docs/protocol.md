# 线路协议 v3（M3 实现版）

> 状态：**已实现**（M2/M3）。原设计稿（v1）规划 QUIC + TLS + postcard；当前构建环境无法获取
> `quinn`、`rustls`、`postcard` 等依赖，先用 **TCP + 手写二进制编码** 落地，差异与替换点见 §1 与 §10。
> v3 增加输入事件与输入延迟回执。

## 1. 传输层

| 项目 | 取值 |
| --- | --- |
| 传输 | TCP（`std::net`） |
| 端口 | 47820（`--port` 可覆盖） |
| 分帧 | `u32` 小端长度 + 1 字节消息类型 + 负载 |
| 连接 | 单条 TCP 连接双向复用；主机同一时间只服务一个客户端 |
| 超时 | 握手读/写 5 s；串流期读超时 500 ms（用于心跳与停止检查），写超时 5 s |
| 编码 | 手写小端编码（`src/protocol.rs`），无 serde |
| 版本 | `PROTOCOL_VERSION = 3` |

**与 v1 设计的偏差**：

1. **无 TLS**：令牌、画面、主机身份都以明文传输，仅适用于可信局域网。
2. **无 QUIC**：没有流复用与拥塞控制定制，依赖 TCP 自身行为。
3. **无 postcard**：消息编码手写，字段顺序即协议；变更必须升版本号。

替换点已隔离在 `protocol::write_message` / `protocol::read_message` 与主机/客户端的握手函数中；
引入 QUIC 时只需替换这两处并保留消息语义。

## 2. 分帧

- 每条消息：`u32` 小端长度 + 1 字节类型 + 负载；长度上限 1 MiB，0 长度非法。
- 单条条纹负载上限 512 KiB；客户端对整帧累计数据限制 64 MiB。
- 消息类型见 §4；解码时校验尾部无多余字节。

## 3. 握手与认证

```mermaid
sequenceDiagram
    participant C as 客户端
    participant S as 主机
    C->>S: TCP 连接
    C->>S: Hello{version=3, token}
    alt 令牌正确且版本一致
        S->>C: Welcome{version, session_id, server_id, fps, strips, quality}
        loop 串流
            S->>C: FrameBegin{frame_id, width, height, strips, capture_ts_ms, encode_ms, last_input_seq}
            S->>C: Strip{frame_id, index, y, height, data} × N
            S->>C: FrameEnd{frame_id}
            S->>C: Stats{fps, encode_ms, dropped}（每秒）
        end
        C->>S: Input{seq, event}（鼠标/键盘/滚轮/ReleaseAll）
        C->>S: Ping{seq}（每 5 s）
        S->>C: Pong{seq}
    else 令牌错误 / 版本不匹配
        S->>C: Error{code, message}
        S--xC: 关闭连接
    end
```

- **令牌**：32 字节随机数（Windows 用 `BCryptGenRandom`），十六进制 64 字符；主机首次运行生成，
  存于 `%APPDATA%\opendesk\token`，启动时打印。比较使用常量时间实现。
- **主机身份**：32 字节随机数，存于 `%APPDATA%\opendesk\server_id`，启动时打印；客户端首次连接后
  按地址固定（TOFU），存于 `%APPDATA%\opendesk\pins`。身份不一致时拒绝连接，需 `--reset-pin`。
- **认证开关**：`--no-auth` 只允许主机绑定回环地址（`127.0.0.1`/`::1`/`localhost`）。
- **版本**：客户端与主机版本必须一致，否则返回 `VersionMismatch` 并关闭。
- **并发**：主机串行 accept；上一会话结束后才接受新连接（M2 不实现 Busy 错误，客户端会重连）。

> 注意：身份固定只是「发现变化」，没有密码学绑定——明文传输下主动 MITM 可以伪造身份与令牌。
> 这是 M2 的已知安全缺口，见 §9。

## 4. 消息定义

### 4.1 客户端 → 主机

| 类型 | 名称 | 字段 |
| --- | --- | --- |
| 1 | `Hello` | `version: u16`、`token: string`（u32 长度 + UTF-8） |
| 2 | `Ping` | `seq: u32` |
| 3 | `Bye` | `reason: string` |
| 4 | `Input` | `seq: u32`、`event: InputEvent`（见 §5） |

### 4.2 主机 → 客户端

| 类型 | 名称 | 字段 |
| --- | --- | --- |
| 1 | `Welcome` | `version: u16`、`session_id: u64`、`server_id: [u8;32]`、`fps: u16`、`strips: u16`、`quality: u8` |
| 2 | `FrameBegin` | `frame_id: u32`、`width: u32`、`height: u32`、`strips: u16`、`capture_ts_ms: u64`、`encode_ms: u16`、`last_input_seq: u32` |
| 3 | `Strip` | `frame_id: u32`、`index: u16`、`y: u32`、`height: u32`、`data: bytes` |
| 4 | `FrameEnd` | `frame_id: u32` |
| 5 | `Stats` | `fps: u16`、`encode_ms: u16`、`dropped: u32` |
| 6 | `Pong` | `seq: u32` |
| 7 | `Error` | `code: u8`、`message: string` |

`string` 与 `bytes` 均为 `u32` 小端长度 + 内容；`[u8;32]` 以 `bytes` 形式编码（长度必须为 32）。

## 5. 输入语义（M3 已实现）

`InputEvent` 以 1 字节类型区分，坐标一律归一化到 `[0, 1]`（`(0,0)` 为画面左上角）：

| 类型 | 变体 | 字段 |
| --- | --- | --- |
| 1 | `MouseMove` | `x: f32`、`y: f32` |
| 2 | `MouseButton` | `button: u8`（1 左/2 右/3 中/4 后退/5 前进）、`pressed: bool`、`x`、`y` |
| 3 | `Wheel` | `dx: f32`、`dy: f32`（1 格 = 1.0） |
| 4 | `Key` | `key: u16`（§5.1）、`pressed: bool` |
| 5 | `ReleaseAll` | 无 |

- 主机把归一化坐标换算为绝对屏幕坐标：`SendInput` 的 `MOUSEEVENTF_ABSOLUTE` 使用 0–65535，
  即 `dx = round(x * 65535)`。
- `MouseButton` 自带坐标，保证移动事件被合并/丢弃后点击位置仍准确。
- 客户端在窗口失焦、F12 断开前发送 `ReleaseAll`；主机在会话结束时也会释放所有按下的键与鼠标键。
- 客户端只转发落在画面区域内的鼠标事件（黑边上的事件忽略）。
- **按键表**：`Key` 为物理键位枚举，数值写入协议、只追加不修改（`A=1` … `Pause=86`），
  覆盖字母、数字、`F1–F12`、方向键、修饰键（左右 Shift/Ctrl/Alt/Meta）、编辑键与常见符号键。
  主机通过 Windows Set 1 扫描码注入（扩展键带 `KEYEVENTF_EXTENDEDKEY`），映射见 `src/inject.rs`。
- **已知限制**：非美式布局的字符级输入不保证正确；`Win`、`Alt+Tab` 等系统级组合由客户端系统
  截获，不保证转发；注入受 UIPI 限制，无法操作以管理员权限运行的窗口。

## 6. 帧传输与丢弃

- `frame_id` 从 0 单调递增，`u32` 回绕。
- 一帧 = `FrameBegin` + 按 `index`/`y` 升序的 `Strip` × N + `FrameEnd`；`FrameBegin.strips` 给出条数。
- 客户端逐条解码并按 `y` 拼合整帧；条纹尺寸必须与 `FrameBegin.width/height` 一致。
- 主机侧背压：采集→编码→发送使用容量 1–2 的有界通道，满时丢弃旧帧并计数，`Stats.dropped` 上报。
- 客户端侧背压：UI 事件通道容量 32，满时丢弃该帧（`try_send`），保持低延迟。
- 帧内读超时（500 ms）或帧号/条纹数不一致时，客户端按可重试错误断开并进入重连。

## 7. 心跳与统计

- 客户端每 5 s 发送 `Ping{seq}`；主机回 `Pong{seq}`；客户端据此计算 RTT。
- 主机每秒发送 `Stats{fps, encode_ms, dropped}`。
- 客户端每 500 ms 计算并显示：接收 fps、带宽（按收到的消息字节数估算）、RTT、解码耗时、
  输入延迟 p50/p95（样本数）。
- **输入延迟（M3）**：客户端为每个 `Input` 分配递增 `seq` 并记录发送时刻；主机在读线程中应用
  输入后把最新序号写入 `FrameBegin.last_input_seq`；客户端收到帧后对已回执的样本求差，
  得到「输入发出 → 主机应用 → 该帧到达」的近似端到端延迟（不含渲染，误差约 1 帧）。

## 8. 错误码与关闭

| 场景 | 消息 | 说明 |
| --- | --- | --- |
| 协议错误 | `Error{Protocol}` | 长度非法、无法解码、尾部多余数据 |
| 认证失败 | `Error{Unauthorized}` | 令牌错误；主机随后关闭 |
| 版本不匹配 | `Error{VersionMismatch}` | 双方 `PROTOCOL_VERSION` 不一致 |
| 已有会话 | `Error{Busy}` | 预留给 M4 的并发控制，M2/M3 未使用 |
| 捕获失败 | `Error{ScreenUnavailable}` | 预留，M2 在采集失败时直接结束会话 |
| 空闲超时 | `Error{Timeout}` | 预留，M2 依靠 TCP 超时与读超时 |
| 内部错误 | `Error{Internal}` | 预留 |

主机在发送 `Error` 后关闭连接；客户端收到 `Error` 视为致命错误，不重试（`Unauthorized`、
`VersionMismatch` 等重试无意义）。

## 9. 安全模型（M2/M3 现状）

**假设**：可信局域网，主机与客户端在同一子网；不承诺抵御同网段的主动攻击者。

- 令牌只保护「误连」，不提供机密性：明文 TCP 下任何能抓包的人都可读到令牌、画面与输入事件。
- 主机身份固定（TOFU）能发现主机重装/换机，但不能阻止 MITM 伪造身份（无签名/证书）。
- 令牌、身份文件依赖 `%APPDATA%` 的用户 ACL；不写入日志。
- `--no-auth` 仅限回环地址，启动时强制校验。
- 认证失败按 IP 限速（60 s 内 3 次失败后拒绝 60 s）。
- 输入注入以主机当前用户权限执行，无法操作更高权限窗口（UIPI）。

**待补**：TLS 1.3（rustls/quinn 可用时）、证书指纹、前向保密。

## 10. 扩展与替换计划

- **QUIC/TLS**：保留消息语义，替换 `write_message`/`read_message` 与握手；`Welcome.server_id`
  可改为证书指纹（SHA-256），客户端 TOFU 逻辑不变。
- **输入通道**：M3 已实现 `Input` 与 `last_input_seq` 回执（v3）；后续增加输入合并/相对鼠标模式时升版本。
- **音频/剪贴板**：独立连接或复用连接内的类型前缀，避免与视频帧争用。
- **多显示器**：`Welcome` 增加显示器列表，客户端切换时重建纹理。
