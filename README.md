# opendesk

用 Rust + Bevy 实现的远程桌面操作工具：主机捕获桌面与系统声音，通过 QUIC/TLS 1.3 流式传输，
客户端在 Bevy 窗口中显示画面、播放声音，并用 enigo 转发键鼠操作，面向局域网办公与开发场景。

> **当前状态：0.0.1。** 在 M0–M4（QUIC/TLS 会话、令牌认证、证书指纹 TOFU、条纹 JPEG 串流、
> 键鼠注入、输入延迟统计、自动重连、单会话 Busy、TOML 配置与滚动日志）之上新增：
>
> - **图形启动器（GUI）**：无参数启动即为二合一界面——本机作为主机（ID / 令牌 / 共享开关 /
>   复制）与连接远程（输入 ID 或 `ip:port` + 令牌），连上后全屏串流，F12 返回。
> - **按 ID 连接**：`opendesk id-server` + 主机的 9 位数字 ID，客户端只需输入 ID；
>   证书指纹仍按 `id:<ID>` 固定（TOFU），ID 服务只做地址解析。
> - **系统音频**：主机 WASAPI 回环采集系统声音 → Opus 48 kHz 立体声 → 客户端 cpal 播放。
> - **中继/隧道（Phase 2/3）**：`opendesk relay` + 主机反向隧道；客户端默认先打洞/直连，
>   `direct_timeout_ms` 后自动切中继（F3 显示 `path: direct|relay`）。中继只转发密文，
>   主机/客户端在配对流内再做 TLS 1.3，协议与证书 TOFU 不变。UDP 被封时自动回退 TCP/TLS
>   （默认 47823，可配 443）；支持 IPv6、每会话带宽上限与打洞限速。
>
> 首次连接依赖 TOFU：自签证书指纹只能发现后续变化，无法阻止首次连接的主动中间人。

## 快速开始

```bash
# 图形启动器（推荐）：左侧开始共享，右侧输入对方 ID 或地址连接
cargo run --release

# 可选：ID 服务（局域网内一台机器跑一次即可）
cargo run --release -- id-server --bind 0.0.0.0 --port 47821

# 可选：中继服务（跨 NAT/无公网入站时；需与 ID 服务共享 relay.secret）
# QUIC 47822 + TCP/TLS 47823；公网可把 tcp_port 配成 443
cargo run --release -- relay --bind 0.0.0.0 --port 47822 --tcp-port 47823
cargo run --release -- id-server --bind 0.0.0.0 --port 47821 --relay 127.0.0.1:47822

# 主机（被控端）：打印配对令牌、ID、证书指纹与监听地址
cargo run --release -- host --bind 0.0.0.0 --port 47820 \
  --id 123456789 --id-server 192.168.1.10:47821 \
  --relay 192.168.1.10:47822

# 客户端（控制端）：默认直连/打洞优先，失败自动中继；--relay 强制中继
cargo run --release -- connect 123456789 --token <TOKEN> --id-server 192.168.1.10:47821
cargo run --release -- connect 123456789 --token <TOKEN> --id-server 192.168.1.10:47821 --relay
cargo run --release -- connect 192.168.1.20:47820 --token <TOKEN>

# Windows 服务化（Phase A，需要管理员）：开机自启 + 用户会话 agent
opendesk service install
opendesk service start
opendesk service status

# 无 GUI 压测：连接后运行 N 秒，输出帧率/RTT/输入延迟/音频包速率/内存漂移
cargo run --release -- connect 127.0.0.1:47820 --token <TOKEN> --headless 60
```

本机回环与无头验收：

```bash
cargo run --release -- local --test-pattern                # 合成画面
cargo run --release -- local --test-pattern --headless 10  # < 18 fps 时退出码 2
```

窗口快捷键：`F3` 统计叠加（fps/带宽/RTT/输入延迟/音频包速率）、`F4` 远程音频静音/恢复、
`F11` 全屏、`F12` 返回启动器（CLI 直连时断开）、`R` 重连；服务模式下 `Ctrl+Alt+End`
触发远程 Ctrl+Alt+Del（SendSAS）；
启动器内 `Enter` 连接、点击输入框输入、`Ctrl+V` 粘贴令牌、`Esc` 退出。

## 功能

| 能力 | 说明 |
| --- | --- |
| 画面 | MJPEG 条纹并行编码，缩放到最长边 ≤ 1920，默认 20 fps |
| 输入 | 鼠标移动/按键/滚轮/侧键、键盘按下释放、组合键；失焦自动释放 |
| 音频 | 系统声音（WASAPI 回环）→ Opus 48 kbps（可调 16–256）→ cpal 播放；无声卡时自动降级；GUI 按钮/F4 可运行时开关 |
| 中继/隧道 | Phase 2/3：`opendesk relay` + 主机反向隧道 + 打洞/直连优先 + 自动中继回退；UDP 失败回退 TCP/TLS；嵌套 TLS 端到端；F3 显示路径 |
| 连接 | 令牌认证、证书指纹 TOFU、按 ID 连接、断线自动重连（1/2/4/8/10 s，最多 5 次） |
| 会话 | 单客户端（第二个连接收到 `Busy`）、输入延迟回执、每秒 Stats |
| 界面 | 二合一 GUI 启动器（中文，文本输入用社区 crate `bevy_text_edit`：光标/过滤/占位符/Ctrl+V）、远程画面 F3 叠加、F11 全屏 |
| 运维 | `config.toml`、每日滚动日志、`--headless` 压测、打包脚本 |

## 配置与日志

- 配置：`%APPDATA%\opendesk\config.toml`（首次运行自动生成；可用 `OPENDESK_HOME` 覆盖目录），
  示例见 [config.example.toml](config.example.toml)。命令行参数优先于配置文件。
- 音频在配置中默认启用：`[audio] enabled = true`、`bitrate_kbps = 48`（16–256）。改成
  `enabled = false` 可关闭主机采集/客户端播放；旧版生成的 config.toml 启动时会自动补上
  `[audio]` / `[id]` 段（保留原内容）。
- 中继默认关闭：`[relay] enabled = false`。启用后主机按 `[relay].server` 连中继；ID 服务需用
  `--relay <地址>` 启动并签发中继票据；客户端默认直连/打洞优先、失败自动中继。
  `[relay].tcp_port`（默认 47823，公网可设 443）提供 UDP 被封时的 TCP/TLS 回退；
  `[connection]` 可调 `prefer_direct/direct_timeout_ms/relay_timeout_ms`。
  ID 服务与中继必须共享数据目录下的 `relay.secret`。
- 日志：`%APPDATA%\opendesk\logs\opendesk.log.YYYY-MM-DD`（按天滚动），包含 `session_id`、
  对端地址与错误信息；同时输出到 stderr。
- 数据文件：`token`（配对令牌）、`id` / `id.secret`（本机连接 ID 与注册 secret）、
  `cert.der`/`key.der`（自签证书）、`id-server/`（ID 服务证书）、`pins`（客户端固定指纹，
  按 ID 连接时键为 `id:<ID>`）。
- 若 `%APPDATA%` 不可写（受限终端/沙箱），程序会回退到 exe 同目录的 `.opendesk` 或当前目录
  `.opendesk` 并打印警告；可用 `OPENDESK_HOME` 显式指定。

## 打包

```powershell
powershell -ExecutionPolicy Bypass -File scripts/package.ps1
# 产物: dist/opendesk-0.0.1-win64.zip + SHA256SUMS.txt
```

30 分钟压测与 GUI 冒烟：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/soak.ps1 -Minutes 30
powershell -ExecutionPolicy Bypass -File scripts/gui-capture.ps1   # target/gui-launcher.png
powershell -ExecutionPolicy Bypass -File scripts/text-input-smoke.ps1  # target/gui-typed.png
powershell -ExecutionPolicy Bypass -File scripts/gui-connect-smoke.ps1 # target/gui-connected.png
```

自动化测试（39 单元 + 10 集成，含打洞、QUIC 中继与 TCP 回退）：

```powershell
cargo test --all-targets
cargo test --test punch_session -- --nocapture       # ID 控制 + 打洞信令 + 自动直连
cargo test --test relay_session -- --nocapture       # ID + QUIC 中继 + 反向隧道 + 客户端中继
cargo test --test relay_tcp_session -- --nocapture   # QUIC 不可达时的 TCP/TLS 回退
```

## 环境

| 项目 | 值 |
| --- | --- |
| Rust | 1.97.1（`rust-toolchain.toml` 固定） |
| Bevy | 0.20.1（`--no-default-features`，2D/UI/窗口/系统字体） |
| 文本输入 | 社区 crate `bevy_text_edit` 0.10.1（依赖锁定 `bevy_auto_timer` 0.5.0） |
| 传输 | QUIC（quinn 0.11）+ TLS 1.3（rustls 0.23/ring），UDP 47820 |
| ID 服务 | QUIC + TLS 1.3，ALPN `opendesk-id/1`，UDP 47821；可选签发中继票据 |
| 中继 | QUIC + TLS 1.3，ALPN `opendesk-relay/1`，UDP 47822；TCP/TLS 47823（可配 443）回退；字节流配对 + 嵌套 TLS |
| 音频 | WASAPI 0.28 回环采集、audiopus 0.2（Opus）、cpal 0.18 播放 |
| 注入 | enigo 0.6 |
| 平台 | Windows 10/11；捕获用 GDI，音频用 WASAPI |

## 已知限制

- 首次连接 TOFU 弱点（自签证书）；如需更强身份保证需带外核对指纹。
- ID 服务只解析地址，不参与认证；请保持客户端指纹固定（默认行为）。
- UDP 47820/47821 可能被企业网络/防火墙拦截，需要放行 UDP 或换 `--port`。
- 跨 NAT/公网：默认打洞/直连优先，失败自动中继；UDP 被封时中继自动回退 TCP/TLS
  （默认 47823，公网可配 443）。真实对称 NAT 成功率取决于 NAT 类型；多中继/就近选择未实现。
  见 [docs/server/README.md](docs/server/README.md)。
- 单客户端、仅主显示器；第二个连接会收到 `Busy` 并关闭。
- 输入注入受 UIPI 限制（无法操作管理员窗口）；系统级快捷键不保证转发；非美式布局按物理键位注入。
- 音频仅 Windows 主机、仅系统声音（不含麦克风）；无 Opus PLC/抖动缓冲，丢包时短暂静音。
- 启动器文本输入基于 `bevy_text_edit`：不支持 IME 组合输入与选区复制，支持 Ctrl+V 粘贴。
- 一帧由 4 条并行 JPEG 条纹组成，条纹边界有轻微质量差异。

更多见 [docs/architecture.md](docs/architecture.md#11-已知限制)。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/README.md](docs/README.md) | 文档总览与维护约定 |
| [docs/mvp.md](docs/mvp.md) | MVP 范围、SLO、验收标准、里程碑 |
| [docs/protocol.md](docs/protocol.md) | 会话协议 v5：QUIC/TLS、认证与指纹、消息、音频、安全模型（ID/中继见统一文档） |
| [docs/server/README.md](docs/server/README.md) | **服务器功能**：ID 服务、中继、隧道、部署；[语言无关 API](docs/server/api.md) + [Rust 映射](docs/server/api-rust.md) |
| [docs/architecture.md](docs/architecture.md) | 组件、依赖、线程模型、Bevy 集成、目录结构 |
| [docs/development.md](docs/development.md) | 环境、命令、验收、测试、打包与排障 |
| [docs/contributing.md](docs/contributing.md) | 分支、提交、评审与文档同步约定 |
| [docs/changelog.md](docs/changelog.md) | 变更记录 |

## 检查

```bash
cargo test              # 39 单元 + 10 集成（QUIC 回环 / 打洞 / QUIC/TCP 中继）
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```
