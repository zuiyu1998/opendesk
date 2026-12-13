# 线路协议 v5（QUIC + TLS 1.3）

> 状态：**已实现**。v4 用 QUIC + TLS 1.3 取代 M2 的明文 TCP；v5（0.0.1）在不改变
> 会话/输入语义的前提下新增 **Opus 音频帧**，并新增独立的 **ID 服务协议**
> （ALPN `opendesk-id/1`），用于把 6–12 位数字 ID 解析成主机地址。

## 1. 传输层（画面/输入会话）

| 项目 | 取值 |
| --- | --- |
| 传输 | QUIC（`quinn` 0.11，rustls 0.23 + ring） |
| 端口 | UDP 47820（`--port` 可覆盖） |
| ALPN | `opendesk/1` |
| TLS | 1.3，服务端自签证书；不启用客户端证书、不使用 0-RTT |
| 连接 | 单条客户端发起的双向流承载控制、视频与音频消息 |
| 空闲超时 | 15 s；QUIC keep-alive 5 s |
| 证书 | 主机首次运行生成 ECDSA P-256 自签证书，保存 `cert.der` / `key.der` |
| 身份 | 证书 DER 的 SHA-256 指纹（十六进制），客户端 TOFU 固定 |
| 分帧 | `u32` 小端长度 + 1 字节消息类型 + 负载（上限 1 MiB） |
| 版本 | `PROTOCOL_VERSION = 5`（v5 增加音频消息 `Audio`） |

## 2. 分帧

- 每条消息：`u32` 小端长度 + 1 字节类型 + 负载；长度上限 1 MiB，0 长度非法。
- 单条条纹负载上限 512 KiB；客户端对整帧累计数据限制 64 MiB。
- 单条 Opus 包上限 64 KiB（实际 48 kbps / 20 ms 约 120 字节）。
- 解码时校验尾部无多余字节；未知类型直接断开（可重试错误）。

## 3. 握手、认证与指纹固定

```mermaid
sequenceDiagram
    participant C as 客户端
    participant S as 主机
    C->>S: QUIC 连接（TLS 1.3，ALPN opendesk/1，SNI opendesk.local）
    S-->>C: 自签证书（客户端校验签名并记录指纹）
    Note over C: 与应用已固定的指纹比对（TOFU），不一致则断开
    C->>S: Stream 上发送 Hello{version=5, token}
    alt 令牌正确且版本一致
        S->>C: Welcome{version, session_id, fps, strips, quality}
        loop 串流
            S->>C: FrameBegin{frame_id, width, height, strips, capture_ts_ms, encode_ms, last_input_seq}
            S->>C: Strip{frame_id, index, y, height, data} × N
            S->>C: FrameEnd{frame_id}
            S->>C: Audio{seq, data}（20 ms 一包，约 50 包/秒）
            S->>C: Stats{fps, encode_ms, dropped}（每秒）
        end
        C->>S: Input{seq, event}（鼠标/键盘/滚轮/ReleaseAll）
        C->>S: Ping{seq}（每 5 s）
        S->>C: Pong{seq}
    else 令牌错误 / 版本不匹配 / 风控拒绝
        S->>C: Error{code, message}
        S--xC: 关闭 QUIC 连接
    end
```

- **证书与指纹**：主机打印 `证书指纹: <hex>`；客户端首次连接时记录到 `%APPDATA%\opendesk\pins`，
  后续连接比对不一致即拒绝（`--reset-pin` 可重新固定）。按 ID 连接时固定键为 `id:<ID>`，
  主机换 IP 后指纹仍能对上。
- **TLS 校验**：客户端使用自定义 `ServerCertVerifier`：校验证书签名（ring provider），
  不依赖公共 CA；链式信任由「指纹固定」替代。首次连接仍可能被中间人替换证书，
  这是 TOFU 的固有弱点。
- **令牌**：32 字节随机数（`BCryptGenRandom`）的十六进制，经 TLS 通道传输；
  主机常量时间比较，同一 IP 60 s 内失败 3 次后拒绝 60 s。
- **版本**：不一致时返回 `VersionMismatch` 并关闭；认证/版本错误为致命错误，客户端不重试。
- **并发**：主机同一时间只允许一个活动会话；第二个已认证连接收到 `Busy` 并关闭。

## 4. 消息定义

### 4.1 客户端 → 主机

| 类型 | 名称 | 字段 |
| --- | --- | --- |
| 1 | `Hello` | `version: u16`、`token: string`（u32 长度 + UTF-8） |
| 2 | `Ping` | `seq: u32` |
| 3 | `Bye` | `reason: string` |
| 4 | `Input` | `seq: u32`、`event: InputEvent`（见 §6） |

### 4.2 主机 → 客户端

| 类型 | 名称 | 字段 |
| --- | --- | --- |
| 1 | `Welcome` | `version: u16`、`session_id: u64`、`fps: u16`、`strips: u16`、`quality: u8` |
| 2 | `FrameBegin` | `frame_id: u32`、`width: u32`、`height: u32`、`strips: u16`、`capture_ts_ms: u64`、`encode_ms: u16`、`last_input_seq: u32` |
| 3 | `Strip` | `frame_id: u32`、`index: u16`、`y: u32`、`height: u32`、`data: bytes` |
| 4 | `FrameEnd` | `frame_id: u32` |
| 5 | `Stats` | `fps: u16`、`encode_ms: u16`、`dropped: u32` |
| 6 | `Pong` | `seq: u32` |
| 7 | `Error` | `code: u8`、`message: string` |
| 8 | `Audio` | `seq: u32`、`data: bytes`（Opus 包，见 §5） |

`string` / `bytes` 为 `u32` 小端长度 + 内容；消息类型 1 字节。

## 5. 音频（v5 新增）

- **编码**：Opus，48 kHz、立体声、20 ms/帧（960 采样/声道），默认 48 kbps（`--audio-bitrate` 可调 16–256）。
  主机在 Windows 上用 WASAPI **回环采集默认渲染设备**（系统声音），共享模式由音频引擎重采样/混音为
  48 kHz/16 bit/立体声；客户端解码为 f32，按输出设备采样率线性重采样、按声道数映射后播放。
- **消息**：`Audio{seq: u32, data: bytes}`；`seq` 每帧递增（`u32` 回绕）。主机在写循环里与画面帧
  复用同一条 QUIC 双向流；一帧画面（`FrameBegin`…`FrameEnd`）总是一次性写完，音频不会插入帧中间。
- **背压**：主机音频通道容量 8，满时丢弃该包；客户端按到达顺序解码，损坏/丢包直接跳过，
  不做 PLC（丢包隐藏）。音频只保证「尽力而为」，不重传。
- **启用方式**：主机 `[audio].enabled` / `--no-audio` 决定是否采集与发送；客户端 `[audio].enabled` /
  `--no-audio` 决定是否解码播放。任何一侧没有音频设备时打印警告并继续音视频/输入。
- **运行时开关**：主机侧静音后停止发送 `Audio`（采集线程丢弃数据）；客户端侧静音只在本地
  跳过解码/播放，仍接收 `Audio`（带宽不变）。两者都不改变线路协议，也无需重连。
- **统计**：客户端每 500 ms 上报 `audio_fps`（包/秒），F3 叠加层显示 `audio N/s`；
  正常值约为 50。

## 6. 输入语义

`InputEvent` 以 1 字节类型区分，坐标归一化到 `[0, 1]`（`(0,0)` 为画面左上角）：

| 类型 | 变体 | 字段 |
| --- | --- | --- |
| 1 | `MouseMove` | `x: f32`、`y: f32` |
| 2 | `MouseButton` | `button: u8`（1 左/2 右/3 中/4 后退/5 前进）、`pressed: bool`、`x`、`y` |
| 3 | `Wheel` | `dx: f32`、`dy: f32`（1 格 = 1.0） |
| 4 | `Key` | `key: u16`（§6.1）、`pressed: bool` |
| 5 | `ReleaseAll` | 无 |

- 主机用 `enigo` 注入：绝对坐标按主显示器像素换算，鼠标/滚轮/侧键与键盘均走 enigo。
- `MouseButton` 自带坐标，保证移动事件被合并/丢弃后点击位置仍准确。
- 客户端在失焦、F12 断开前发送 `ReleaseAll`；主机会话结束时释放所有按下的键与鼠标键。
- 只转发落在画面区域内的鼠标事件（黑边上的事件忽略）。
- **按键表**：`Key` 为物理键位枚举，数值写入协议、只追加不修改（`A=1` … `Pause=86`）。
- **已知限制**：非美式布局的字符级输入不保证正确；`Win`、`Alt+Tab` 等系统级组合由客户端系统
  截获，不保证转发；注入受 UIPI 限制，无法操作以管理员权限运行的窗口。

## 7. 帧传输与丢弃

- `frame_id` 从 0 单调递增，`u32` 回绕。
- 一帧 = `FrameBegin` + 按 `index`/`y` 升序的 `Strip` × N + `FrameEnd`；`strips` 给出条数。
- 客户端逐条解码并按 `y` 拼合整帧；条纹尺寸必须与 `FrameBegin` 一致。
- 主机侧背压：采集→编码→发送使用有界通道（容量 1–2），满时丢弃旧帧并计数，`Stats.dropped` 上报。
- 客户端侧背压：UI 事件通道容量 32，满时丢弃该帧（`try_send`），保持低延迟。
- 帧内消息顺序/帧号不一致时按可重试错误断开并进入重连。

## 8. 心跳与统计

- 客户端每 5 s 发送 `Ping{seq}`；主机回 `Pong{seq}`；客户端据此计算 RTT。
- 主机每秒发送 `Stats{fps, encode_ms, dropped}`；音频包速率由客户端自行统计。
- 客户端每 500 ms 计算并显示：接收 fps、带宽、RTT、解码耗时、音频包速率、输入延迟 p50/p95（样本数）。
- **输入延迟**：客户端为每个 `Input` 分配递增 `seq` 并记录发送时刻；主机应用后把最新序号写入
  `FrameBegin.last_input_seq`；客户端收到帧后对已回执样本求差，得到「输入发出 → 主机应用 →
  该帧到达」的近似端到端延迟（不含渲染，误差约 1 帧）。

## 9. 错误码与关闭

| 场景 | 消息 | 说明 |
| --- | --- | --- |
| 协议错误 | `Error{Protocol}` | 长度非法、无法解码、尾部多余数据 |
| 认证失败 | `Error{Unauthorized}` | 令牌错误或风控限速；主机随后关闭 |
| 版本不匹配 | `Error{VersionMismatch}` | 双方 `PROTOCOL_VERSION` 不一致 |
| 已有会话 | `Error{Busy}` | 第二个已认证连接收到 Busy 后关闭 |
| 捕获失败 | `Error{ScreenUnavailable}` | 预留；当前采集失败直接结束会话 |
| 空闲超时 | `Error{Timeout}` | 预留；当前由 QUIC idle timeout 处理 |
| 内部错误 | `Error{Internal}` | 预留 |

主机发送 `Error` 后短暂等待（200 ms）再关闭，确保客户端能读到错误信息。

## 10. 安全模型

**假设**：可信局域网，主机与客户端在同一子网；ID 服务可自建、可被客户端信任为「地址簿」。

- 所有流量由 TLS 1.3 保护（机密性、完整性、前向保密），令牌、输入事件与音频不再明文。
- 主机身份通过自签证书 SHA-256 指纹固定（TOFU）；客户端不信任公共 CA。
- 首次连接仍可能被中间人替换证书（TOFU 固有限制）；可通过带外核对指纹缓解。
- ID 服务只返回地址，不参与认证：即使 ID 服务返回错误地址，客户端仍会因证书指纹不匹配而拒绝。
  ID 服务的注册由 secret 保护（首个注册者占用该 ID，租约 45 s），但它不是认证中心。
- 令牌以明文存于数据目录，依赖用户 ACL；不写入日志。
- 认证失败按 IP 限速（60 s 内 3 次失败后拒绝 60 s）。
- 注入以主机当前用户权限执行，受 UIPI 限制。
- **待补**：证书轮换流程、客户端证书（双向认证）、0-RTT 关闭策略文档化。

## 11. ID 服务、中继与隧道

ID 服务、中继服务、NAT 打洞与隧道协议的完整内容按功能拆分在：

**[server/README.md](server/README.md)**（[ID 服务](server/id-service.md)、
[中继服务](server/relay-service.md)、[隧道与打洞](server/tunnel.md)、
[部署与验收](server/deployment.md)）

要点：

- ID 服务：QUIC + TLS 1.3，ALPN `opendesk-id/1`，UDP 47821；地址解析 + 中继票据 + 打洞信令。
- 中继：ALPN `opendesk-relay/1`，UDP 47822，TCP/TLS 47823（可配 443）；字节流配对 + 嵌套 TLS。
- 媒体会话协议仍为 v5（`opendesk/1`），以上变化只影响连接建立与寻址。

## 12. 扩展计划

- **多显示器**：`Welcome` 增加显示器列表与切换消息。
- **剪贴板**：独立 QUIC 流或新增消息类型。
- **H.264**：`Codec` 枚举扩展，客户端按 `Welcome.codec` 选择解码路径。
- **音频**：增加麦克风通道、Opus 丢包隐藏（PLC）与抖动缓冲；当前仅系统声音回环、仅 Windows 主机。
- **证书轮换**：主机重新生成证书时提供「旧指纹签名」或带外确认，避免 TOFU 强制重置。
- **ID 服务**：加入 TLS 证书固定、ID 别名与在线状态查询。
- **隧道/中继**：Phase 1/2/3 已实现中继协议、嵌套 TLS、打洞信令与 TCP/TLS 回退；
  完整设计见 [server/README.md](server/README.md)。
