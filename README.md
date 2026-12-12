# opendesk

用 Rust + Bevy 实现的远程桌面操作工具：主机捕获桌面并通过 QUIC/TLS 1.3 流式传输，客户端在 Bevy 窗口中显示画面，用 enigo 转发键鼠操作，面向局域网办公与开发场景。

> **当前状态：M2/M3 已完成（QUIC/TLS v4 + 键鼠转发）。** 支持主机/客户端连接、令牌认证、自签证书
> SHA-256 指纹固定（TOFU）、条纹 JPEG 串流、enigo 键鼠/滚轮/侧键注入、输入延迟统计、断线自动重连；
> M4（配置/日志/打包/压测）待做。
>
> 首次连接依赖 TOFU：自签证书指纹只能发现后续变化，无法阻止首次连接的主动中间人。

## 快速开始

```bash
# 主机（被控端）：打印配对令牌、证书指纹与监听地址
cargo run --release -- host --bind 0.0.0.0 --port 47820

# 客户端（控制端）：显示远程画面并转发键鼠
cargo run --release -- connect 192.168.1.20:47820 --token <TOKEN>
```

本机回环（M1）与无头验收：

```bash
cargo run --release --                        # 抓主显示器并预览
cargo run --release -- --test-pattern         # 合成画面
cargo run --release -- --test-pattern --headless 10   # < 18 fps 时退出码 2
```

窗口快捷键：`F3` 统计叠加（fps/带宽/RTT/输入延迟）、`F11` 全屏、`F12` 断开、`R` 重连。

实测（Ryzen 7 8845H + RTX 4060）：

| 场景 | 结果 |
| --- | --- |
| M1 本机 1920×1200 | 19.8 fps、采集 47.7 ms、编码 12.0 ms、解码 9.7 ms、丢帧 0 |
| M2 回环 QUIC/TLS 1280×720 | 20.0 fps、RTT < 1 ms；断线后 5 次重试内自动恢复 |
| M3 输入延迟（回环） | GUI p50 44.8 ms / p95 47.1 ms，低于 150 ms 目标 |

## 环境

| 项目 | 值 |
| --- | --- |
| Rust | 1.97.1（`rust-toolchain.toml` 固定） |
| Bevy | 0.20.1（`--no-default-features`，仅 2D/UI/窗口） |
| 传输 | QUIC（quinn 0.11）+ TLS 1.3（rustls 0.23/ring），UDP 47820 |
| 注入 | enigo 0.6 |
| 平台 | Windows 10/11；捕获用 GDI |
| 数据目录 | `%APPDATA%\opendesk`（`token`、`cert.der`、`key.der`、`pins`；可用 `OPENDESK_HOME` 覆盖） |

## 已知限制

- 首次连接 TOFU 弱点（自签证书）；如需更强身份保证需带外核对指纹。
- UDP 47820 可能被企业网络/防火墙拦截，需要放行 UDP 或换 `--port`。
- 单客户端、仅主显示器；第二个客户端会排队等待。
- 输入注入受 UIPI 限制（无法操作管理员窗口）；系统级快捷键不保证转发；非美式布局按物理键位注入。
- Bevy 默认字体不含中文，窗口内叠加层使用 ASCII。
- 一帧由 4 条并行 JPEG 条纹组成，条纹边界有轻微质量差异。

更多见 [docs/architecture.md](docs/architecture.md#11-已知限制)。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/README.md](docs/README.md) | 文档总览与维护约定 |
| [docs/mvp.md](docs/mvp.md) | MVP 范围、SLO（含 M1–M3 实测）、验收标准、里程碑 |
| [docs/protocol.md](docs/protocol.md) | 线路协议 v4：QUIC/TLS、认证与指纹、消息、帧与输入语义、安全模型 |
| [docs/architecture.md](docs/architecture.md) | 组件、依赖、线程模型、Bevy 集成、目录结构 |
| [docs/development.md](docs/development.md) | 环境、命令、M1–M3 验收、测试、排障 |
| [docs/contributing.md](docs/contributing.md) | 分支、提交、评审与文档同步约定 |
| [docs/changelog.md](docs/changelog.md) | 变更记录 |

## 检查

```bash
cargo test              # 18 单元 + 6 集成（QUIC 回环）
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```
