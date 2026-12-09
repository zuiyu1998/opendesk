# 开发指南

## 1. 环境要求

| 项目 | 要求 |
| --- | --- |
| 操作系统 | Windows 10 1809+ / Windows 11（主机与客户端）；Linux X11 为客户端尽力支持 |
| Rust | ≥ 1.85（`edition 2024`）；**实际以 1.95.0 开发**（见下节 Bevy 版本约束） |
| 构建工具 | MSVC 工具链（Visual Studio Build Tools「使用 C++ 的桌面开发」），含 Windows SDK |
| GPU | 客户端需要支持 Vulkan/DX12 的显卡驱动（Bevy 渲染）；主机不需要 GPU |

Linux 客户端额外依赖：`libx11-dev`、`libxkbcommon-dev`、`libwayland-dev`（若启用 Wayland）。为避免 ALSA 依赖，构建时关闭 Bevy 默认音频特性。

> 不要使用 `stable-x86_64-pc-windows-gnu` 工具链：`xcap`/`windows` 相关依赖需要 MSVC 链接器。

## 2. Bevy 版本约束

- 当前工具链：`cargo 1.95.0` / `rustc 1.95.0`。
- `bevy 0.19.1` 的 MSRV 为 **1.95.0**，可以用。
- `bevy 0.20.1`（最新稳定）MSRV 为 **1.97.1**，当前工具链编不过，**MVP 锁定 0.19**。
- 如需升级到 0.20：先 `rustup update stable` 到 ≥ 1.97.1，再统一升级并回归渲染与输入相关代码。

## 3. 依赖

MVP 计划引入的依赖见 [architecture.md](architecture.md#4-依赖选型)。实现时推荐：

```bash
cargo add bevy@0.19 --no-default-features --features "2d,ui,std,multi_threaded,bevy_winit,bevy_render,default_font,png"
cargo add tokio --features "rt-multi-thread,net,macros,time,sync"
cargo add quinn --features "runtime-tokio,rustls-ring"
cargo add serde --features derive
cargo add postcard clap anyhow thiserror tracing tracing-subscriber toml
cargo add xcap image --features jpeg
cargo add enigo crossbeam-channel bytemuck rand sha2 subtle directories
```

说明：

- Bevy 的特性名以 0.19 的 `Cargo.toml` 为准，首次实现后用 `cargo tree -e features` 校验，去掉 3D/音频等未用特性以缩短编译时间。
- Bevy 首次编译通常需要 3–10 分钟，属正常现象；增量编译会快很多。
- 锁定版本后把实际版本回填到 [architecture.md](architecture.md)，保持文档与 `Cargo.lock` 一致。

## 4. 常用命令

```bash
cargo build                 # 调试构建
cargo build --release       # 发布构建（体积/性能）
cargo run -- host --bind 0.0.0.0 --port 47820 --display 0
cargo run -- connect 192.168.1.20:47820 --token <TOKEN>
cargo test                  # 单元 + 集成测试
cargo fmt                   # 格式化
cargo fmt --check           # CI 检查
cargo clippy --all-targets -- -D warnings
```

无屏幕/CI 环境可用合成画面启动主机：

```bash
cargo run -- host --test-pattern --port 47820
```

## 5. 本地联调

1. 终端 A：`cargo run -- host --bind 127.0.0.1 --port 47820 --no-auth`（`--no-auth` 仅对回环地址生效）。
2. 终端 B：`cargo run -- connect 127.0.0.1:47820`
3. 客户端 F3 观察 fps/带宽/延迟；F12 断开；主机 Ctrl+C 退出。

跨机联调时：Windows 防火墙首次会弹窗，需允许 UDP 47820（或自定义端口）；确认两端在同一子网、未被公司策略拦截 UDP。

## 6. 构建配置

Bevy 在 `opt-level=0` 下运行会明显卡顿，建议在 `Cargo.toml` 中加入：

```toml
[profile.dev]
opt-level = 1

[profile.dev.package."*"]
opt-level = 3
```

这会降低首次编译速度，但显著改善运行时表现。开发期如仍觉慢，可临时启用 Bevy 的 `dynamic_linking` 特性（仅用于本地迭代，不要进入发布构建）。

## 7. 测试策略

| 层次 | 内容 | 命令 |
| --- | --- | --- |
| 单元测试 | 协议编解码往返、分帧/重组、坐标换算、`Key` 映射、配置解析 | `cargo test --lib` |
| 集成测试（无 GUI） | `--test-pattern` 主机管线、错误码、认证失败路径 | `cargo test --test '*'` |
| 手动矩阵 | 见下表 | 人工 |

手动验证矩阵（M2–M4 每个里程碑执行一次）：

| 场景 | 组合 |
| --- | --- |
| 分辨率 | 1920×1080、2560×1440、3840×2160（缩放输出） |
| DPI | 100%、150%、200% |
| 网络 | 千兆有线、5 GHz Wi-Fi |
| 方向 | 主机→客户端、客户端→主机（同机双实例） |
| 异常 | 错误令牌、证书变化、断网 10 s、主机 Ctrl+C、客户端 F12 |
| 负载 | 静态桌面、滚动网页、视频播放、记事本长文输入 |

## 8. 打包

```bash
cargo build --release
# 产物：target/release/opendesk.exe
```

MVP 发布物为 zip：`opendesk.exe`、`README`（使用说明）、示例 `config.toml`、`SHA256SUMS.txt`。安装器/系统服务不在 MVP 范围。

## 9. 排障

| 现象 | 排查 |
| --- | --- |
| 客户端连不上 | 端口/UDP 是否放行；主机是否监听 `0.0.0.0`；`--port` 是否一致 |
| 画面全黑 | 主机 `--display` 是否指向存在的显示器；远程桌面会话下捕获可能受限 |
| 按键无反应 | 目标窗口是否以管理员运行（UIPI 限制）；是否处于 `Streaming` 状态 |
| 帧率低 | 查看 F3 的编码耗时；降低 `max_width`/`fps`；确认 GPU 驱动正常 |
| 编译报链接错误 | 确认使用 MSVC 工具链并安装 Windows SDK |
| Bevy 首次编译极慢 | 正常现象；配置第 6 节的 `opt-level` 后增量编译会改善 |

## 10. 文档约定

- 改协议/架构/范围时，同步更新 `docs/` 下对应文档与 [changelog.md](changelog.md)。
- 命令、版本号以 `cargo --version` 与 `Cargo.toml` 实际内容为准，文档中的版本仅作约束说明。
