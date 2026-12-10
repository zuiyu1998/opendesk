# 变更记录

格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [Unreleased]

### 新增（M1 本机画面回环）

- `src/capture.rs`：`FrameSource` 抽象；合成图案源（`--test-pattern`）；Windows GDI 捕获主显示器，`StretchBlt` 直接缩放到目标宽度，`SetProcessDpiAwarenessContext` 声明 DPI 感知。
- `src/encode.rs`：按 `--max-width` 缩放、RGBA→RGB、横向条纹（默认 4）并行 JPEG 编码，质量可配。
- `src/decode.rs`：逐条解码并按 `y` 拼合整帧 RGBA，校验条纹尺寸。
- `src/pipeline.rs`：采集/编码/解码三线程 + 有界通道（满时丢旧帧）、帧率节奏、定时统计、`--headless` 无头验收。
- `src/app.rs`：Bevy 预览窗口，纹理就地更新、等比缩放留黑边、F3 统计叠加层、F11 无边框全屏；系统字体不可用时叠加层使用 ASCII。
- `src/lib.rs` + `src/main.rs`：库入口与 CLI（`--fps`/`--max-width`/`--quality`/`--strips`/`--display`/`--test-pattern`/`--headless`）。
- 单元测试 3 个：合成画面、编码缩放/质量、条纹编解码往返。
- 实测：1920×1200 下 19.8 fps，采集 47.7 ms、编码 12.0 ms、解码 9.7 ms、捕获→解码 22.0 ms、JPEG 213 KB/帧、丢帧 0。

### 文档

- [architecture.md](architecture.md)：M1 实现状态、依赖选型（Bevy 0.20.1、无 `xcap`、GDI 方案）、条纹并行编码、通道容量、字体限制。
- [development.md](development.md)：工具链固定 1.97.1、离线构建、M1 命令与验收步骤、排障更新。
- [mvp.md](mvp.md)：M1 标记完成并附实测数据；快捷键说明补充 M1 范围。
- [protocol.md](protocol.md)：帧内条纹布局（`FrameBegin.strips`、`Codec::Jpeg.strips`）。
- [README.md](../README.md)、[README.md](README.md)：状态与快速开始更新。

## [0.1.0] - 脚手架

### 新增

- 初始化 Rust 二进制 crate（`edition 2024`），入口 `src/main.rs` 输出 `Hello, world!`。
- 建立 `docs/` 目录，添加文档索引、架构、开发、贡献与变更记录文档。
- 补充 MVP 规格、线路协议、架构与开发文档（设计稿）。
