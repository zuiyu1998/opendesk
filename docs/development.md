# 开发指南

## 1. 环境要求

| 项目 | 要求 |
| --- | --- |
| 操作系统 | Windows 10 1809+ / Windows 11；Linux X11 仅支持无头管线的部分测试，GUI 未验证 |
| Rust | 1.97.1（仓库 `rust-toolchain.toml` 固定；Bevy 0.20.1 的 MSRV 为 1.97.1） |
| 构建工具 | MSVC 工具链（Visual Studio Build Tools「使用 C++ 的桌面开发」），含 Windows SDK |
| GPU | 预览窗口需要支持 Vulkan/DX12 的驱动（已验证 RTX 4060 / Vulkan）；无头模式不需要 GPU |

> 不要使用 `stable-x86_64-pc-windows-gnu`：`windows-sys`、`wgpu` 相关依赖需要 MSVC 链接器。

## 2. 工具链与 Bevy 版本

- 仓库内 `rust-toolchain.toml` 固定 `1.97.1`，直接 `cargo build` 即使用该版本；若本机没有，`rustup toolchain install 1.97.1` 安装。
- Bevy **0.20.1** 的 MSRV 是 **1.97.1**；更老的 1.95 stable 无法编译，因此不要用 `cargo +stable` 覆盖。
- 升级 Bevy 时同步修改 `Cargo.toml`、`rust-toolchain.toml`（若 MSRV 变化）以及 [architecture.md](architecture.md) 的依赖表。

## 3. 依赖

实际依赖（见 `Cargo.toml`）：

| crate | 用途 |
| --- | --- |
| `bevy` 0.20.1 | 窗口、渲染、输入、UI（`--no-default-features` + `2d,ui,std,multi_threaded,bevy_winit,bevy_render,default_font`） |
| `image` 0.25 | JPEG 编解码与缩放（仅 `jpeg` 特性） |
| `crossbeam-channel` 0.5 | 采集/编码/解码线程之间的有界通道 |
| `anyhow` 1 | 错误上下文 |
| `windows-sys` 0.61 | GDI 抓屏、`StretchBlt`、DPI 感知（仅 Windows 目标） |

M2/M3 计划引入 `tokio`、`quinn`、`rustls`、`rcgen`、`serde`/`postcard`、`enigo`、`clap` 等，见 [architecture.md](architecture.md#4-依赖选型)。

**离线构建**：本机网络访问 crates.io 受限时，依赖来自本地 cargo 缓存，使用 `cargo build --offline` / `cargo test --offline`。新增依赖前先确认缓存中已有对应 crate（`%USERPROFILE%\.cargo\registry`）。

## 4. 常用命令

```bash
cargo build --release                 # 发布构建（性能验证请用 release）
cargo test --offline                  # 单元测试
cargo fmt --check                     # 格式检查
cargo clippy --all-targets -- -D warnings
```

M1 运行方式：

```bash
# 抓取主显示器并打开 Bevy 预览窗口
cargo run --release --

# 合成画面（无屏幕 / 远程环境）
cargo run --release -- --test-pattern

# 无窗口跑 N 秒并输出统计，帧率 < 18 fps 时退出码 2
cargo run --release -- --headless 10
cargo run --release -- --test-pattern --headless 10
```

| 参数 | 说明 | 默认 |
| --- | --- | --- |
| `--test-pattern` | 使用合成画面而非屏幕 | 关闭 |
| `--display N` | 显示器序号（M1 仅 0） | 0 |
| `--fps N` | 目标帧率 | 20 |
| `--max-width N` | 输出最大宽度（GDI 抓屏时直接缩放） | 1920 |
| `--quality N` | JPEG 质量 1–100 | 70 |
| `--strips N` | 横向条纹并行编码数 1–16 | 4 |
| `--headless SECS` | 无窗口运行指定秒数并输出统计 | 关闭 |

窗口快捷键：`F3` 显示/隐藏统计叠加层，`F11` 切换无边框全屏。

## 5. M1 验收

在有桌面会话的 Windows 机器上：

```bash
cargo run --release -- --headless 10
```

参考输出（RTX 4060 + Ryzen 7 8845H，2400×1500 屏幕按 1920 宽输出）：

```text
帧数 119 / 6.0s => 19.8 fps；尺寸 Some((1920, 1200))；平均采集 47.7 ms、编码 12.0 ms、解码 9.7 ms、捕获→解码 22.0 ms；平均 JPEG 213 KB；丢弃 0
```

- 判定：平均 ≥ 18 fps（`mvp.md` AC-2）、丢帧为 0、捕获→解码延迟 ≤ 50 ms。
- GUI 验收：`--test-pattern` 打开窗口，F3 叠加层显示 `20.0 fps | capture 3.0 ms | encode 5.0 ms | decode 2.8 ms`，F11 全屏切换正常。
- 编码细分耗时：设置 `OPENDESK_TRACE=1` 后运行，会打印前 8 帧的 `resize/convert/jpeg/slowest_strip` 耗时。

**注意**：调试构建（`cargo run --`）会因优化等级不同而偏慢，性能结论以 `--release` 为准。

## 6. 构建配置

`Cargo.toml` 已包含：

```toml
[profile.dev]
opt-level = 1

[profile.dev.package."*"]
opt-level = 3
```

Bevy 在 `opt-level=0` 下明显卡顿，依赖统一用 `opt-level=3` 可显著改善运行时表现。开发期如仍觉慢，可临时启用 Bevy 的 `dynamic_linking` 特性（仅本地迭代，不要进入发布构建）。

## 7. 测试策略

| 层次 | 内容 | 命令 |
| --- | --- | --- |
| 单元测试 | 合成画面尺寸/帧号、编码缩放与质量、条纹编解码往返与拼合 | `cargo test --offline` |
| 无头验收 | `--headless` 管线 fps/耗时/丢帧 | 见第 5 节 |
| GUI 手动矩阵 | 预览窗口、F3/F11、真实屏幕回环 | 人工 |

M1 手动矩阵：

| 场景 | 组合 |
| --- | --- |
| 帧源 | `--test-pattern`、真实屏幕 |
| 分辨率 | 当前 1920×1200（笔记本 2400×1500 缩放输出）；如有外接屏追加 1920×1080、3840×2160 |
| 参数 | 默认；`--max-width 1280`；`--quality 30/95`；`--strips 1/2/8` |
| 交互 | F3 叠加层显隐、F11 全屏来回切换、窗口拖动与缩放 |
| 稳定性 | 10 分钟连续运行，观察 fps 与丢帧是否漂移 |

## 8. 打包

```bash
cargo build --release
# 产物：target/release/opendesk.exe
```

M1 产物为 `opendesk.exe` 加使用说明；安装器、系统服务与签名不在 M1 范围。

## 9. 排障

| 现象 | 排查 |
| --- | --- |
| `cargo build` 报 MSRV 错误 | 确认走 `rust-toolchain.toml` 的 1.97.1，而不是 1.95 stable |
| 依赖下载失败 | 使用 `--offline`；本机 crates.io 访问受限 |
| 预览窗口是黑屏、无统计文字 | 叠加层文本必须为 ASCII（默认字体无 CJK）；窗口内部中文会渲染为方块 |
| 抓屏全黑 | 远程桌面/锁屏会话下 GDI 捕获可能为空；用 `--test-pattern` 区分是采集问题还是渲染问题 |
| 帧率低 | 看 F3 的采集/编码耗时；用 `OPENDESK_TRACE=1` 定位；降低 `--max-width` 或 `--fps` |
| 编译报链接错误 | 确认 MSVC 工具链与 Windows SDK |
| Bevy 首次编译极慢 | 正常现象（本机约 5 分钟）；增量编译会快很多 |

## 10. 文档约定

- 改协议/架构/范围时，同步更新 `docs/` 下对应文档与 [changelog.md](changelog.md)。
- 命令、版本号以 `cargo --version` 与 `Cargo.toml` 实际内容为准，文档中的版本仅作约束说明。
