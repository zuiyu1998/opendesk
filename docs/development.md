# 开发指南

## 1. 环境要求

| 项目 | 要求 |
| --- | --- |
| 操作系统 | Windows 10 1809+ / Windows 11；主机与客户端均需 Windows（GDI 捕获、WASAPI 回环与 Bevy 渲染） |
| Rust | 1.97.1（仓库 `rust-toolchain.toml` 固定；Bevy 0.20.1 的 MSRV 为 1.97.1） |
| 构建工具 | MSVC 工具链（Visual Studio Build Tools「使用 C++ 的桌面开发」），含 Windows SDK（`audiopus` 需要 C 编译器） |
| GPU | 客户端预览/启动器窗口需要 Vulkan/DX12 驱动；主机、`id-server` 与 `--headless` 不需要 |
| 端口 | 会话 UDP 47820，ID 服务 UDP 47821（均可用 `--port` 改）；跨机联调需放行防火墙 |
| 音频 | 主机需有默认播放设备（WASAPI 回环采集系统声音）；客户端需有默认输出设备 |

> 不要使用 `stable-x86_64-pc-windows-gnu`：`windows-sys`、`wgpu` 相关依赖需要 MSVC 链接器。

## 2. 工具链与 Bevy 版本

- `rust-toolchain.toml` 固定 `1.97.1`；本机没有时执行 `rustup toolchain install 1.97.1`。
- Bevy **0.20.1** 的 MSRV 是 **1.97.1**，不要用 1.95 stable 覆盖。
- 升级 Bevy 时同步修改 `Cargo.toml`、`rust-toolchain.toml` 与 [architecture.md](architecture.md#4-依赖选型)。

## 3. 依赖

| crate | 用途 |
| --- | --- |
| `bevy` 0.20.1 | 窗口、渲染、输入、启动器 UI（`--no-default-features` + 2d/ui/窗口/`system_font_discovery`/png） |
| `bevy_text_edit` 0.10.1 | 社区文本输入：焦点/光标/过滤/占位符/Ctrl+V；需要 `bevy_ui_widgets`/picking（由该 crate 的 Bevy 特性启用） |
| `bevy_auto_timer` =0.5.0 | 仅用于锁定 `bevy_text_edit` 兼容版本（0.6 改了 `AutoTimer` API） |
| `image` 0.25 | JPEG 编解码与缩放（仅 `jpeg` 特性） |
| `crossbeam-channel` 0.5 | 线程间有界通道 |
| `anyhow` 1 | 错误上下文 |
| `windows-sys` 0.61 | GDI 抓屏、`StretchBlt`、DPI 感知、`BCryptGenRandom`、剪贴板（仅 Windows） |
| `tokio` 1 | QUIC/网络异步运行时（`rt-multi-thread`、`time`、`sync`） |
| `quinn` 0.11 | QUIC 传输（`runtime-tokio`、`rustls`、`ring`） |
| `rustls` 0.23 | TLS 1.3（ring provider） |
| `rcgen` 0.14 | 生成自签证书 |
| `sha2` 0.10 | 证书指纹 |
| `enigo` 0.6 | 键鼠注入 |
| `wasapi` 0.28 | 系统声音回环采集（仅 Windows） |
| `audiopus` 0.2 | Opus 编解码 |
| `cpal` 0.18 | 客户端音频播放 |
| `serde` + `toml` | `config.toml` |
| `tracing` 系 | 每日滚动日志 |

协议编码手写在 `src/protocol.rs`，传输与证书在 `src/transport.rs`，ID 服务在 `src/ids.rs`，
音频在 `src/audio.rs`，详见 [protocol.md](protocol.md) 与 [architecture.md](architecture.md)。

**MSVC 构建注意**：本机 MSVC 14.40 在 cc-rs 传入 `/Z7` 时会报
`D8050: cannot execute c1.dll: failed to get command line into debug records`。`Cargo.toml` 中
`[profile.dev.package.ring] debug = 0`、`[profile.dev.package.audiopus_sys] debug = 0` 与
`[profile.dev.build-override] debug = 0` 用于规避；`audiopus_sys` 的 C 静态库仍会引用 PDB，
因此 `[lints.rust] linker_messages = "allow"` 屏蔽 MSVC `LNK4099` 噪声。

**离线构建**：网络可用时可直接 `cargo build`；受限环境可用 `cargo build --offline`（需本地缓存）。

**依赖锁定注意**：

- `bevy_text_edit 0.10.1` 的依赖声明是 `bevy_auto_timer >=0.5`，但 0.6 改了 `AutoTimer` 接口会编译失败；
  `Cargo.toml` 用 `bevy_auto_timer = "=0.5.0"` 锁定。
- `Cargo.lock` 中 `gpu-allocator 0.28` 的 `windows` 手动对齐为 `0.62.2`（与 `wgpu-hal` 一致）。
  `gpu-allocator` 允许 `windows 0.53–0.62`，重新生成 lock 后若得到 0.61.x，会出现
  `ID3D12Device` 类型不匹配（`wgpu-hal` 固定 windows 0.62）；把该依赖指回 0.62.2 即可，
  并用 `cargo check --locked` 复核。

## 4. 常用命令

```bash
cargo build --release                 # 发布构建（性能验证请用 release）
cargo test                            # 39 单元 + 10 集成测试（含打洞/TCP 中继）
cargo test --test punch_session -- --nocapture
cargo test --test relay_session -- --nocapture
cargo test --test relay_tcp_session -- --nocapture
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

运行方式：

```bash
# GUI：二合一启动器（主机共享 + 连接远程）
cargo run --release

# ID 服务（可选；按 ID 连接时需要）
cargo run --release -- id-server --bind 0.0.0.0 --port 47821

# 中继服务（跨 NAT/无公网入站；与 ID 服务共享 relay.secret）
# 默认 QUIC 47822 + TCP/TLS 47823；公网可把 tcp_port 配成 443
cargo run --release -- relay --bind 0.0.0.0 --port 47822 --tcp-port 47823
cargo run --release -- id-server --bind 0.0.0.0 --port 47821 --relay 127.0.0.1:47822

# 主机：注册 ID，采集系统声音；--relay 建立反向隧道
cargo run --release -- host --bind 0.0.0.0 --port 47820 --id 123456789 \
  --id-server 127.0.0.1:47821 --relay 127.0.0.1:47822

# 客户端：默认直连/打洞优先，失败自动中继；--relay 强制中继，--no-direct 跳过直连
cargo run --release -- connect 123456789 --token <TOKEN> --id-server 127.0.0.1:47821

# 无 GUI 压测（音频包速率也会统计；--audio 打开客户端播放）
cargo run --release -- connect 127.0.0.1:47820 --token <TOKEN> --headless 60

# 本机回环（M1）
cargo run --release -- local --test-pattern --headless 10
```

| 参数（host） | 说明 | 默认 |
| --- | --- | --- |
| `--bind` / `--port` | 监听地址与端口 | `0.0.0.0` / 47820 |
| `--test-pattern` | 使用合成画面 | 关闭 |
| `--display N` | 显示器序号（仅 0） | 0 |
| `--fps` / `--max-width` / `--quality` / `--strips` | 帧率/宽度/JPEG 质量/条纹数 | 20 / 1920 / 70 / 4 |
| `--token HEX` | 指定令牌（默认读取或生成 `%APPDATA%\opendesk\token`） | 自动 |
| `--id ID` | 6–12 位数字 ID（默认用数据目录 `id` 文件） | 自动 |
| `--id-server ADDR` | ID 服务地址 | `[id].server` |
| `--no-id` | 不注册 ID | 关闭 |
| `--no-audio` / `--audio-bitrate N` | 关闭音频 / Opus 码率 kbps（16–256） | 开启 / 48 |
| `--no-auth` | 关闭认证（仅限回环地址） | 关闭 |

| 参数（connect） | 说明 |
| --- | --- |
| 位置参数或 `--id ID` | 6–12 位数字按 ID 解析，否则按 `ip:port` 解析 |
| `--id-server ADDR` | 按 ID 连接时使用的 ID 服务地址 |
| `--token HEX` | 配对令牌（主机启动时打印） |
| `--reset-pin` | 主机证书指纹变化后重新固定（TOFU） |
| `--no-audio` / `--audio` | 关闭音频 / 强制开启（含 `--headless`） |
| `--headless SECS` | 无 GUI 压测：连接后运行指定秒数，输出帧率/RTT/输入延迟/音频包速率/内存漂移 |

| 参数（id-server） | 说明 | 默认 |
| --- | --- | --- |
| `--bind` / `--port` | 监听地址与端口（UDP/QUIC） | 0.0.0.0 / 47821 |

快捷键：`F3` 统计叠加、`F11` 全屏、`F12` 返回启动器（CLI 直连时断开）、`R` 重连；
启动器内 `Enter` 连接、点击输入框输入、`Ctrl+V` 粘贴、`Esc` 退出；远程画面 `F4` 切换远程音频。

数据目录：`%APPDATA%\opendesk`（`config.toml`、`token`、`id`、`id.secret`、`cert.der`/`key.der`、
`id-server/`、`pins`、`logs/`）；可用 `OPENDESK_HOME` 覆盖，便携运行或沙箱环境建议指到项目内目录。

## 5. M1 验收（本机管线）

```bash
cargo run --release -- local --headless 10
```

参考输出（RTX 4060 + Ryzen 7 8845H，2400×1500 屏幕按 1920 宽输出）：

```text
帧数 119 / 6.0s => 19.8 fps；尺寸 Some((1920, 1200))；平均采集 47.7 ms、编码 12.0 ms、解码 9.7 ms、捕获→解码 22.0 ms；平均 JPEG 213 KB；丢弃 0
```

- 判定：平均 ≥ 18 fps、丢帧 0、捕获→解码 ≤ 50 ms。
- GUI：`local --test-pattern` 打开窗口，F3 显示 `20.0 fps | capture 3.0 ms | encode 5.0 ms | decode 2.8 ms`。
- 编码细分：`OPENDESK_TRACE=1` 打印前 8 帧的 `resize/convert/jpeg/slowest_strip` 耗时。

## 6. 会话/输入验收（回环）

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
`opendesk 0.0.1 remote | 20.0 fps | 1280x720 | ... Mbps | rtt < 1 ms | audio 50/s`，
以及 `input p50/p95 ... (N samples)`。

| 检查项 | 步骤 | 预期 |
| --- | --- | --- |
| AC-7 令牌错误 | 客户端 `--token` 改成错误值 | 窗口显示「已断开：... 配对令牌错误」，主机日志记录认证失败 |
| AC-7 限速 | 连续 3 次错误令牌后再用正确令牌 | 主机拒绝并提示 60 秒后再试 |
| AC-8 指纹变化 | 替换主机证书后重连 | 客户端拒绝并提示指纹不一致；`--reset-pin` 后恢复 |
| AC-9 自动重连 | 主机离线时启动客户端，3 s 后恢复主机 | 客户端在 5 次重试内自动连上并继续出画面 |
| AC-14 Busy | 一个客户端串流时再启动第二个 | 第二个收到 `Busy` 并关闭，第一个不受影响 |
| 手动重连 | F12 断开后按 R（CLI 直连） | 重新连接 |
| AC-4 鼠标精度 | 在主机记事本/画图上点击四角与中心 | 落点误差 ≤ 2 px（相对画面宽度） |
| AC-5 逐键输入 | 在主机记事本逐键输入字母/数字/回车/Tab/方向键/F1–F12/左右修饰键 | 全部正确 |
| AC-6 组合键 | Ctrl+C、Shift+方向键选择 | 与本地一致（系统级快捷键除外） |
| 失焦释放 | 串流中切换窗口后回到客户端 | 主机不出现按键卡住 |

> 输入注入需要主机桌面处于**解锁**状态；锁屏/远程会话下 `SendInput` 可能被系统拒绝。
> 目标窗口若以管理员权限运行，注入会被 UIPI 拦截（见排障）。

## 7. 0.0.1 验收（GUI / ID / 音频）

| 检查项 | 步骤 | 预期 |
| --- | --- | --- |
| AC-15 启动器 | 无参数运行 `opendesk` | 窗口出现两栏：本机 ID/令牌/状态 + 远程连接输入框；`复制 ID`/`复制令牌` 可用；`Esc` 退出 |
| AC-15 共享开关 | 点「开始共享」/「停止共享」 | 状态变为共享中（端口 47820）/ 未共享；主机日志同步 |
| AC-15 连接 | 右侧输入 `ID` 或 `ip:port` + 可选令牌，按 Enter/点「连接」 | 进入远程画面；F12 返回启动器 |
| AC-16 ID 注册 | 启动 `id-server` 与 `host --id 123456789 --id-server ...` | 主机日志 `已注册 123456789 -> :47820`；GUI 状态显示「已注册」 |
| AC-16 按 ID 连接 | `connect 123456789 --id-server ...` | 通过 ID 解析并串流；`pins` 中键为 `id:123456789` |
| AC-16 未知 ID | `connect 999999`（未注册） | 致命错误「ID 未注册或主机不在线」，不反复重试 |
| AC-16 抢注 | 两个不同 `OPENDESK_HOME` 主机注册同一 ID | 第二个注册返回 `Conflict`，主机日志提示 |
| AC-17 音频 | 主机默认开音频，客户端 `connect ... --headless 6` | 输出「音频 50 包/秒」；正常客户端可听到主机系统声音 |
| AC-17 配置关闭 | `config.toml` 设 `[audio] enabled = false` 后重启主机/客户端 | 主机打印「音频: 已关闭」，客户端 `audio 0/s`；画面/输入正常 |
| AC-17 运行时开关 | GUI 点「关闭/开启主机音频」；远程画面按 `F4` | 主机静音后客户端 `audio 0/s`，恢复后回到约 50/s；客户端 F4 后 F3 显示 `(muted)`，画面不中断 |
| AC-17 旧配置补段 | 用只含 `[host]/[client]/[log]` 的旧 config.toml 启动 | 启动后文件自动追加 `[audio]`（默认 enabled=true）、`[id]` 与 `[relay]`（默认 enabled=false），原内容不变 |
| AC-17 关闭音频 | 主机 `--no-audio` 或客户端 `--no-audio` | 无音频包/无声音，画面与输入正常 |
| AC-17 无音频设备 | 在无声卡/禁用播放设备的机器上启动主机 | 打印音频告警，会话继续出画面 |
| AC-19 打洞直连 | 启动 ID 服务 + 主机（`--id`，不启用中继），客户端默认连接 | 客户端日志 `path="direct"`，F3 显示 `path: direct`；打洞信令集成测试 `punch_session` 覆盖 |
| AC-20 自动回退 | 主机启用 `--relay`，客户端默认连接（或 `--no-direct`） | 直连失败/跳过时自动走中继，日志 `path="relay"`，画面/输入正常 |
| AC-25 中继路径 | `relay` + `id-server --relay` + `host --relay` + `connect <ID> --relay --headless 8` | 客户端出画面/输入正常、0 断线；主机日志 `path="relay"`；中继日志 `已配对` |
| AC-26 中继票据 | 伪造/过期票据、角色或 session 不匹配、未启用中继 | 中继拒绝；直连路径不受影响 |
| AC-24 长稳 | 30 min 直连压测（中继/TCP 回退另做短时冒烟） | 无内存持续增长、无会话泄漏；2026-12-13 实测 1800 s/36000 帧、0 断线，RSS 漂移 0.0%/0.2% |
| AC-27 TCP 回退 | 中继 QUIC 地址不可达、TCP 地址可用 | 主机/客户端自动回退 TCP/TLS，日志 `path="relay-tcp"`；集成测试 `relay_tcp_session` 覆盖 |
| AC-28 IPv6 | 主机 `--bind ::`，客户端使用 IPv6 候选 | 监听/候选格式为 `[addr]:port`，直连或中继正常 |
| AC-18 输入 | 启动器点击地址/令牌输入框并键入；Backspace 删除；`Ctrl+V` 粘贴 | 只接受过滤后的字符（地址/十六进制），长度受限，占位符/光标正常 |
| AC-18 GUI 连接 | 预置 `[client].last_host/token` 后点「连接」 | 进入远程画面，F3 显示 fps/RTT/输入延迟；F12 返回启动器 |

GUI 冒烟（无需人工看窗口）：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/gui-capture.ps1
# 产物：target/gui-launcher.png（由 Bevy 自己截图，含中文与布局）

powershell -ExecutionPolicy Bypass -File scripts/text-input-smoke.ps1
# 点击两个输入框、键入、Backspace、Ctrl+V 粘贴；产物 target/gui-typed.png

powershell -ExecutionPolicy Bypass -File scripts/gui-connect-smoke.ps1
# 启动本机测试主机 + GUI，点「连接」后由 Bevy 截图；产物 target/gui-connected.png

powershell -ExecutionPolicy Bypass -File scripts/audio-toggle-smoke.ps1
# GUI 主机静音（客户端音频 0/s）+ GUI 客户端 F4（截图 target/gui-audio-muted.png）
```

跨机联调：Windows 防火墙首次弹窗需允许 **UDP 47820**（会话）与 **UDP 47821**（ID 服务）；
企业网络可能拦截 UDP，必要时用 `--port` 换端口。传输已由 TLS 1.3 保护，但仍建议只在可信局域网测试。

## 7.1 中继部署与验收

中继用于主机/客户端无法直连（NAT、无公网入站）的场景。部署命令、端口、`relay.secret`、
TCP/TLS 443 回退、IPv6、限速与验收标准统一收录在：

**[server/deployment.md](server/deployment.md)**

自动化测试：`tests/relay_session.rs`（QUIC 中继）、`tests/relay_tcp_session.rs`
（TCP/TLS 回退）、`tests/punch_session.rs`（打洞信令 + 自动直连）。

## 8. M4 配置 / 日志 / 压测 / 打包

| 检查项 | 步骤 | 预期 |
| --- | --- | --- |
| AC-13 配置 | 首次运行任意子命令 | 数据目录生成 `config.toml`；修改 `[host].fps` 后未传 `--fps` 时生效 |
| AC-13 日志 | 启动主机并连接一次 | `logs/opendesk.log.YYYY-MM-DD` 含连接、认证、会话结束记录（带 `session_id`/`peer`） |
| AC-12 压测 | `powershell -ExecutionPolicy Bypass -File scripts/soak.ps1 -Minutes 30` | 主机/客户端 RSS 前段与后段中位数增长 < 10%，输出帧率与延迟摘要，无异常断线 |
| 打包 | `powershell -ExecutionPolicy Bypass -File scripts/package.ps1` | `dist/opendesk-0.0.1-win64.zip` + `SHA256SUMS.txt` |

日志默认级别 `info`，可在 `config.toml` 的 `[log].level` 调整为 `debug`/`warn`。

## 9. 构建配置

`Cargo.toml` 已包含：

```toml
[profile.dev]
opt-level = 1

[profile.dev.package."*"]
opt-level = 3
```

Bevy 在 `opt-level=0` 下明显卡顿；性能结论以 `--release` 为准。开发期可临时启用 Bevy 的
`dynamic_linking` 特性（不要进入发布构建）。

## 10. 测试策略

| 层次 | 内容 | 命令 |
| --- | --- | --- |
| 单元测试（36 个） | 协议编解码/分帧/输入事件/按键数值、配置解析与旧配置补段、令牌/ID/指纹存储、常量时间比较、条纹编解码往返、enigo 按键映射、延迟分位数、证书生成、Opus 往返、重采样、剪贴板、ID 查询回环、中继票据/控制消息、IPv6 地址格式、打洞限速 | `cargo test` |
| 集成测试（10 个） | 真实 QUIC/TLS 回环串流、令牌错误、证书指纹变化、认证限速、输入回执与延迟、单会话 Busy、pins 存储、ID+中继+反向隧道+嵌套 TLS、ID 控制+打洞信令+自动直连、TCP/TLS 中继回退 | `cargo test` |
| 无头验收 | `--headless` 管线 fps/耗时/丢帧；远程压测（含音频包速率） | 见第 5、7 节 |
| GUI 冒烟 | `scripts/gui-capture.ps1`（Bevy 自截图） | 见第 7 节 |
| 文本输入冒烟 | `scripts/text-input-smoke.ps1`：点击两个输入框、键入、Backspace、Ctrl+V，截图 `target/gui-typed.png` | 见第 7 节 |
| GUI 连接冒烟 | `scripts/gui-connect-smoke.ps1`：预置地址/令牌，点击「连接」连上本机测试主机并截图 `target/gui-connected.png` | 见第 7 节 |
| 音频开关冒烟 | `scripts/audio-toggle-smoke.ps1`：GUI 主机点「关闭主机音频」（无头客户端应 0 包/秒）；GUI 客户端按 F4（截图 `target/gui-audio-muted.png` 显示 `(muted)`） | 见第 7 节 |
| GUI/重连/键鼠 | 手动矩阵 | 见第 6、7 节 |

M3 手动矩阵：鼠标四角/中心点击精度、逐键输入、组合键、失焦释放、锁屏与管理员窗口行为。

## 11. 打包

```bash
cargo build --release
# 产物：target/release/opendesk.exe
powershell -ExecutionPolicy Bypass -File scripts/package.ps1
# 产物：dist/opendesk-0.0.1-win64.zip + SHA256SUMS.txt
```

产物为单 exe；安装器、系统服务、签名不在当前范围。

## 12. 排障

| 现象 | 排查 |
| --- | --- |
| `cargo build` 报 MSRV 错误 | 确认走 `rust-toolchain.toml` 的 1.97.1 |
| 依赖下载失败 | 使用 `--offline`；本机 crates.io 访问受限 |
| 无法创建数据目录 / 拒绝访问 | 设置 `OPENDESK_HOME` 到可写目录；从受限终端（如只允许工作区写入的沙箱）运行时，程序会自动回退到 exe 同目录/当前目录的 `.opendesk` 并打印警告 |
| 主机启动报端口占用 | 换 `--port`，或结束占用进程（`netstat -ano | findstr 47820`） |
| 客户端一直重连 | 主机是否监听、防火墙是否放行 UDP、地址/端口是否正确 |
| 按 ID 连不上 | ID 服务是否运行、`[id].server`/`--id-server` 是否正确、主机是否注册成功（看主机日志/GUI 状态） |
| ID 注册失败「已被占用」 | 同一 ID 已被其他 secret 注册；换 ID 或清理对端 `id.secret` |
| 提示配对令牌错误 | 使用主机启动时打印的令牌，或 `%APPDATA%\opendesk\token` 内容 |
| 提示证书指纹不一致 | 主机重装/重置或证书轮换；确认后 `--reset-pin` |
| 没有声音 | 主机是否 `--no-audio`；主机默认播放设备是否可用（WASAPI 回环）；客户端默认输出设备/音量；F3 看 `audio N/s` 是否为 50 |
| 启动器中文显示为方块 | 需要 Windows 中文系统字体（Microsoft YaHei）；已启用 Bevy `system_font_discovery` |
| 启动时出现 `ICU4X data error: No segmentation model ...` | 渲染中文时 parley/icu4x 缺少 CJK 分词模型的一次性提示；文本用 `NoWrap`，不影响显示，可忽略 |
| 键鼠在主机无反应 | 主机桌面是否解锁；目标窗口是否以管理员运行（UIPI）；F3 看 input 样本数是否增长 |
| 输入延迟偏高 | 看 F3 的 p95；确认客户端未最小化（后台时事件减少）、网络 RTT 正常 |
| 帧率低 | 看 F3 的采集/编码耗时；`OPENDESK_TRACE=1` 定位；降低 `--max-width`/`--fps` |

## 13. 文档约定

- 改协议/架构/范围时，同步更新 `docs/` 对应文档与 [changelog.md](changelog.md)。
- 命令、版本号以 `cargo --version` 与 `Cargo.toml` 实际内容为准。
