# opendesk

用 Rust + Bevy 实现的远程桌面操作工具：主机捕获桌面并流式传输，客户端在 Bevy 窗口中显示画面并转发键鼠操作，面向局域网办公与开发场景。

> **当前状态：M1 已完成（本机画面回环）。** 屏幕捕获（GDI）→ 条纹并行 JPEG 编码 → 解码 → Bevy 纹理显示的链路可用，带 F3 统计叠加层与 F11 全屏；网络传输与输入注入尚未实现（M2/M3）。

## 快速开始

```bash
# 抓取主显示器并打开 Bevy 预览窗口
cargo run --release --

# 无屏幕环境：合成画面
cargo run --release -- --test-pattern

# 无窗口跑 10 秒，输出 fps 与各阶段耗时（< 18 fps 时退出码 2）
cargo run --release -- --headless 10
```

窗口快捷键：`F3` 显示/隐藏统计，`F11` 切换全屏。

M1 实测（Ryzen 7 8845H + RTX 4060，2400×1500 屏幕按 1920 宽输出）：19.8 fps、采集 47.7 ms、编码 12.0 ms、解码 9.7 ms、捕获→解码 22.0 ms、丢帧 0。

## 环境

| 项目 | 值 |
| --- | --- |
| Rust | 1.97.1（`rust-toolchain.toml` 固定） |
| Bevy | 0.20.1（`--no-default-features`，仅 2D/UI/窗口） |
| 平台 | Windows 10/11；屏幕捕获依赖 GDI |
| GPU | 预览窗口需要 Vulkan/DX12 驱动；`--headless` 不需要 |

依赖来自本地 cargo 缓存时使用 `--offline`，例如 `cargo test --offline`。

## 已知限制（M1）

- 仅主显示器；仅 Windows 捕获。
- Bevy 默认字体不含中文，窗口内叠加层使用 ASCII（窗口标题为系统绘制，保留中文）。
- 一帧由 4 条并行 JPEG 条纹组成，条纹边界有轻微质量差异。

更多限制见 [docs/architecture.md](docs/architecture.md#11-已知限制)。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/README.md](docs/README.md) | 文档总览与维护约定 |
| [docs/mvp.md](docs/mvp.md) | MVP 范围、SLO、验收标准、里程碑（M1 已完成） |
| [docs/protocol.md](docs/protocol.md) | 线路协议 v1：传输、认证、消息、输入语义、错误码 |
| [docs/architecture.md](docs/architecture.md) | 组件、依赖、线程模型、Bevy 集成、目录结构 |
| [docs/development.md](docs/development.md) | 环境、命令、M1 验收、测试、排障 |
| [docs/contributing.md](docs/contributing.md) | 分支、提交、评审与文档同步约定 |
| [docs/changelog.md](docs/changelog.md) | 变更记录 |

## 检查

```bash
cargo test --offline
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```
