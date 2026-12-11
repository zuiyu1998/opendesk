# opendesk

用 Rust + Bevy 实现的远程桌面操作工具：主机捕获桌面并流式传输，客户端在 Bevy 窗口中显示画面，面向局域网办公与开发场景。

> **当前状态：M2 已完成（TCP 会话层）。** 支持主机/客户端两端连接、令牌认证、主机身份固定（TOFU）、
> 条纹 JPEG 串流、自动重连与 F3 统计；键鼠转发（M3）尚未实现。
>
> ⚠️ M2 为**明文 TCP**（QUIC/TLS 依赖在当前环境不可用），仅适用于可信局域网。详见 [docs/protocol.md](docs/protocol.md#9-安全模型m2-现状)。

## 快速开始

```bash
# 主机（被控端）：打印配对令牌与监听地址
cargo run --release -- host --bind 0.0.0.0 --port 47820

# 客户端（控制端）：显示远程画面
cargo run --release -- connect 192.168.1.20:47820 --token <TOKEN>
```

本机回环（M1）与无头验收：

```bash
cargo run --release --                        # 抓主显示器并预览
cargo run --release -- --test-pattern         # 合成画面
cargo run --release -- --test-pattern --headless 10   # < 18 fps 时退出码 2
```

窗口快捷键：`F3` 统计叠加、`F11` 全屏、`F12` 断开、`R` 重连。

实测（Ryzen 7 8845H + RTX 4060）：

| 场景 | 结果 |
| --- | --- |
| M1 本机 1920×1200 | 19.8 fps、采集 47.7 ms、编码 12.0 ms、解码 9.7 ms、丢帧 0 |
| M2 回环 1280×720 合成画面 | 20.0 fps、7.5 Mbps、RTT < 1 ms；断线后 5 次重试内自动恢复 |

## 环境

| 项目 | 值 |
| --- | --- |
| Rust | 1.97.1（`rust-toolchain.toml` 固定） |
| Bevy | 0.20.1（`--no-default-features`，仅 2D/UI/窗口） |
| 平台 | Windows 10/11；屏幕捕获依赖 GDI |
| 数据目录 | `%APPDATA%\opendesk`（可用 `OPENDESK_HOME` 覆盖） |

依赖来自本地 cargo 缓存时使用 `--offline`，例如 `cargo test --offline`。

## 已知限制

- 明文 TCP、无 TLS；身份固定只能发现变化，不能阻止主动 MITM。
- 单客户端、仅主显示器；第二个客户端会排队等待。
- Bevy 默认字体不含中文，窗口内叠加层使用 ASCII。
- 一帧由 4 条并行 JPEG 条纹组成，条纹边界有轻微质量差异。

更多见 [docs/architecture.md](docs/architecture.md#11-已知限制)。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/README.md](docs/README.md) | 文档总览与维护约定 |
| [docs/mvp.md](docs/mvp.md) | MVP 范围、SLO（含 M1/M2 实测）、验收标准、里程碑 |
| [docs/protocol.md](docs/protocol.md) | 线路协议 v2：TCP 分帧、认证、消息、帧传输、安全模型 |
| [docs/architecture.md](docs/architecture.md) | 组件、依赖、线程模型、Bevy 集成、目录结构 |
| [docs/development.md](docs/development.md) | 环境、命令、M1/M2 验收、测试、排障 |
| [docs/contributing.md](docs/contributing.md) | 分支、提交、评审与文档同步约定 |
| [docs/changelog.md](docs/changelog.md) | 变更记录 |

## 检查

```bash
cargo test --offline        # 12 单元 + 6 集成测试
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```
