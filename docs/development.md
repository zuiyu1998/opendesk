# 开发指南

## 1. 环境要求

| 项目 | 要求 |
| --- | --- |
| 操作系统 | Windows 10 1809+ / Windows 11；主机与客户端均需 Windows（GDI 捕获与 Bevy 渲染） |
| Rust | 1.97.1（仓库 `rust-toolchain.toml` 固定；Bevy 0.20.1 的 MSRV 为 1.97.1） |
| 构建工具 | MSVC 工具链（Visual Studio Build Tools「使用 C++ 的桌面开发」），含 Windows SDK |
| GPU | 客户端预览窗口需要 Vulkan/DX12 驱动；主机与 `--headless` 不需要 |
| 端口 | 默认 TCP 47820（`--port` 可改）；跨机联调需放行防火墙 |

> 不要使用 `stable-x86_64-pc-windows-gnu`：`windows-sys`、`wgpu` 相关依赖需要 MSVC 链接器。

## 2. 工具链与 Bevy 版本

- `rust-toolchain.toml` 固定 `1.97.1`；本机没有时执行 `rustup toolchain install 1.97.1`。
- Bevy **0.20.1** 的 MSRV 是 **1.97.1**，不要用 1.95 stable 覆盖。
- 升级 Bevy 时同步修改 `Cargo.toml`、`rust-toolchain.toml` 与 [architecture.md](architecture.md#4-依赖选型)。

## 3. 依赖

| crate | 用途 |
| --- | --- |
| `bevy` 0.20.1 | 窗口、渲染、输入、UI（`--no-default-features` + 2d/ui/窗口特性） |
| `image` 0.25 | JPEG 编解码与缩放（仅 `jpeg` 特性） |
| `crossbeam-channel` 0.5 | 线程间有界通道 |
| `anyhow` 1 | 错误上下文 |
| `windows-sys` 0.61 | GDI 抓屏、`StretchBlt`、DPI 感知、`BCryptGenRandom`（仅 Windows） |

| `tokio` 1 | QUIC/网络异步运行时 | 使用中（`rt-multi-thread`、`time`、`sync`） |
| `quinn` 0.11 | QUIC 传输 | 使用中（`runtime-tokio`、`rustls`、`ring`） |
| `rustls` 0.23 | TLS 1.3（ring provider） | 使用中 |
| `rcgen` 0.14 | 生成自签证书 | 使用中 |
| `sha2` 0.10 | 证书指纹 | 使用中 |
| `enigo` 0.6 | 键鼠注入 | 使用中 |

协议编码手写在 `src/protocol.rs`，传输与证书在 `src/transport.rs`，详见 [protocol.md](protocol.md)。

**MSVC 构建注意**：本机 MSVC 14.40 在 cc-rs 传入 `/Z7` 时会报
`D8050: cannot execute c1.dll: failed to get command line into debug records`。`Cargo.toml` 中
`[profile.dev.package.ring] debug = 0` 与 `[profile.dev.build-override] debug = 0` 用于规避；
若更换编译器或 MSVC 版本可尝试移除并验证。

**离线构建**：网络可用时可直接 `cargo build`；受限环境可用 `cargo build --offline`（需本地缓存）。

## 4. 常用命令

```bash
cargo build --release                 # 发布构建（性能验证请用 release）
cargo test --offline                  # 单元 + 集成测试
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

运行方式：

```bash
# M1：本机画面回环（抓主显示器）
cargo run --release --

# M1：合成画面 / 无窗口验收
cargo run --release -- --test-pattern
cargo run --release -- --test-pattern --headless 10

# M2：主机（被控端）
cargo run --release -- host --bind 0.0.0.0 --port 47820
cargo run --release -- host --test-pattern --no-auth --bind 127.0.0.1

# M2：客户端（控制端）
cargo run --release -- connect 192.168.1.20:47820 --token <TOKEN>
```

| 参数（host） | 说明 | 默认 |
| --- | --- | --- |
| `--bind` / `--port` | 监听地址与端口 | `0.0.0.0` / 47820 |
| `--test-pattern` | 使用合成画面 | 关闭 |
| `--display N` | 显示器序号（仅 0） | 0 |
| `--fps` / `--max-width` / `--quality` / `--strips` | 帧率/宽度/JPEG 质量/条纹数 | 20 / 1920 / 70 / 4 |
| `--token HEX` | 指定令牌（默认读取或生成 `%APPDATA%\opendesk\token`） | 自动 |
| `--no-auth` | 关闭认证（仅限回环地址） | 关闭 |

| 参数（connect） | 说明 |
| --- | --- |
| `--token HEX` | 配对令牌（主机启动时打印） |
| `--reset-pin` | 主机证书指纹变化后重新固定（TOFU） |
| `--headless SECS` | 无 GUI 压测：连接后运行指定秒数，输出帧率/RTT/输入延迟/内存漂移 |

快捷键：`F3` 统计叠加、`F11` 全屏、`F12` 断开、`R` 重连。

数据目录：`%APPDATA%\opendesk`（`config.toml`、`token`、`cert.der`/`key.der`、`pins`、`logs/`）；
可用 `OPENDESK_HOME` 覆盖，便携运行或沙箱环境建议指到项目内目录。

## 5. M1 验收

```bash
cargo run --release -- --headless 10
```

参考输出（RTX 4060 + Ryzen 7 8845H，2400×1500 屏幕按 1920 宽输出）：

```text
帧数 119 / 6.0s => 19.8 fps；尺寸 Some((1920, 1200))；平均采集 47.7 ms、编码 12.0 ms、解码 9.7 ms、捕获→解码 22.0 ms；平均 JPEG 213 KB；丢弃 0
```

- 判定：平均 ≥ 18 fps、丢帧 0、捕获→解码 ≤ 50 ms。
- GUI：`--test-pattern` 打开窗口，F3 显示 `20.0 fps | capture 3.0 ms | encode 5.0 ms | decode 2.8 ms`。
- 编码细分：`OPENDESK_TRACE=1` 打印前 8 帧的 `resize/convert/jpeg/slowest_strip` 耗时。

## 6. M2/M3 验收（回环）

两个终端：

```bash
# 终端 A（主机）
cargo run --release -- host --bind 127.0.0.1 --port 47820 --test-pattern \
  --token 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef

# 终端 B（客户端）
cargo run --release -- connect 127.0.0.1:47820 \
  --token 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
```

预期：客户端窗口显示合成画面，F3 叠加层显示
`opendesk M2 remote | 20.0 fps | 1280x720 | 7.5 Mbps | rtt < 1 ms | connected`，
以及 `input p50/p95 ... (N samples)`。

| 检查项 | 步骤 | 预期 |
| --- | --- | --- |
| AC-7 令牌错误 | 客户端 `--token` 改成错误值 | 窗口显示 `disconnected: ... 配对令牌错误`，主机日志记录认证失败 |
| AC-7 限速 | 连续 3 次错误令牌后再用正确令牌 | 主机拒绝并提示 60 秒后再试 |
| AC-8 身份变化 | 删除/替换 `server_id` 后重连 | 客户端拒绝，提示身份不一致；`--reset-pin` 后恢复 |
| AC-9 自动重连 | 主机离线时启动客户端，3 s 后恢复主机 | 客户端在 5 次重试内自动连上并继续出画面 |
| 手动重连 | F12 断开后按 R | 重新连接 |
| 统计 | 观察 F3 | fps、带宽、RTT、输入延迟持续更新 |
| AC-4 鼠标精度 | 在主机记事本/画图上点击四角与中心 | 落点误差 ≤ 2 px（相对画面宽度） |
| AC-5 逐键输入 | 在主机记事本逐键输入字母/数字/回车/Tab/方向键/F1–F12/左右修饰键 | 全部正确 |
| AC-6 组合键 | Ctrl+C、Shift+方向键选择 | 与本地一致（系统级快捷键除外） |
| 失焦释放 | 串流中切换窗口后回到客户端 | 主机不出现按键卡住 |

> 输入注入需要主机桌面处于**解锁**状态；锁屏/远程会话下 `SendInput` 可能被系统拒绝。
> 目标窗口若以管理员权限运行，注入会被 UIPI 拦截（见排障）。

跨机联调：Windows 防火墙首次弹窗需允许 **UDP 47820**（QUIC），确认两端同网段；
企业网络可能拦截 UDP，必要时用 `--port` 换端口。传输已由 TLS 1.3 保护，但仍建议只在可信局域网测试。
## 6.1 M4 验收（配置 / 日志 / Busy / 压测 / 打包）

| 检查项 | 步骤 | 预期 |
| --- | --- | --- |
| AC-13 配置 | 首次运行任意子命令 | 数据目录生成 `config.toml`；修改 `[host].fps` 后未传 `--fps` 时生效 |
| AC-13 日志 | 启动主机并连接一次 | `logs/opendesk.log.YYYY-MM-DD` 含连接、认证、会话结束记录（带 `session_id`/`peer`） |
| AC-14 Busy | 一个客户端串流时再启动第二个 | 第二个收到 `Busy` 并关闭，第一个不受影响 |
| AC-12 压测 | `powershell -ExecutionPolicy Bypass -File scripts/soak.ps1 -Minutes 30` | 主机/客户端 RSS 前段与后段中位数增长 < 10%，输出帧率与延迟摘要，无异常断线 |
| 打包 | `powershell -ExecutionPolicy Bypass -File scripts/package.ps1` | `dist/opendesk-<version>-win64.zip` + `SHA256SUMS.txt` |

日志默认级别 `info`，可在 `config.toml` 的 `[log].level` 调整为 `debug`/`warn`。

## 7. 构建配置

`Cargo.toml` 已包含：

```toml
[profile.dev]
opt-level = 1

[profile.dev.package."*"]
opt-level = 3
```

Bevy 在 `opt-level=0` 下明显卡顿；性能结论以 `--release` 为准。开发期可临时启用 Bevy 的
`dynamic_linking` 特性（不要进入发布构建）。

## 8. 测试策略

| 层次 | 内容 | 命令 |
| --- | --- | --- |
| 单元测试（20 个） | 协议编解码/分帧/输入事件/按键数值、配置解析、令牌与指纹存储、常量时间比较、条纹编解码往返、enigo 按键映射、延迟分位数、证书生成 | `cargo test` |
| 集成测试（7 个） | 真实 QUIC/TLS 回环串流、令牌错误、证书指纹变化、认证限速、输入回执与延迟、单会话 Busy、pins 存储 | `cargo test` |
| 无头验收 | `--headless` 管线 fps/耗时/丢帧 | 见第 5 节 |
| GUI/重连/键鼠 | 手动矩阵 | 见第 6 节 |

M3 手动矩阵：鼠标四角/中心点击精度、逐键输入、组合键、失焦释放、锁屏与管理员窗口行为。

## 9. 打包

```bash
cargo build --release
# 产物：target/release/opendesk.exe
```

M2 产物为单 exe；安装器、系统服务、签名不在 M2 范围。

## 10. 排障

| 现象 | 排查 |
| --- | --- |
| `cargo build` 报 MSRV 错误 | 确认走 `rust-toolchain.toml` 的 1.97.1 |
| 依赖下载失败 | 使用 `--offline`；本机 crates.io 访问受限 |
| 无法创建数据目录 / 拒绝访问 | 设置 `OPENDESK_HOME` 到可写目录；从受限终端（如只允许工作区写入的沙箱）运行时，程序会自动回退到 exe 同目录/当前目录的 `.opendesk` 并打印警告 |
| 主机启动报端口占用 | 换 `--port`，或结束占用进程（`netstat -ano | findstr 47820`） |
| 客户端一直 reconnecting | 主机是否监听、防火墙是否放行 TCP、地址/端口是否正确 |
| 提示配对令牌错误 | 使用主机启动时打印的令牌，或 `%APPDATA%\opendesk\token` 内容 |
| 提示证书指纹不一致 | 主机重装/重置或证书轮换；确认后 `--reset-pin` |
| 键鼠在主机无反应 | 主机桌面是否解锁；目标窗口是否以管理员运行（UIPI）；F3 看 input 样本数是否增长 |
| 输入延迟偏高 | 看 F3 的 p95；确认客户端未最小化（后台时事件减少）、网络 RTT 正常 |
| 预览窗口黑屏、无统计文字 | 叠加层必须 ASCII（默认字体无 CJK）；抓屏问题先用 `--test-pattern` 区分 |
| 帧率低 | 看 F3 的采集/编码耗时；`OPENDESK_TRACE=1` 定位；降低 `--max-width`/`--fps` |

## 11. 文档约定

- 改协议/架构/范围时，同步更新 `docs/` 对应文档与 [changelog.md](changelog.md)。
- 命令、版本号以 `cargo --version` 与 `Cargo.toml` 实际内容为准。
