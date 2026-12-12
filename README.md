# opendesk

用 Rust + Bevy 实现的远程桌面操作工具：主机捕获桌面并通过 QUIC/TLS 1.3 流式传输，客户端在 Bevy 窗口中显示画面，用 enigo 转发键鼠操作，面向局域网办公与开发场景。

> **当前状态：M0–M4 已完成。** 支持 QUIC/TLS 会话、令牌认证、证书指纹 TOFU、条纹 JPEG 串流、
> enigo 键鼠注入、输入延迟统计、自动重连、单会话 Busy 拒绝、TOML 配置与每日滚动日志，
> 并产出可分发 zip（含 SHA256SUMS）。
>
> 首次连接依赖 TOFU：自签证书指纹只能发现后续变化，无法阻止首次连接的主动中间人。

## 快速开始

```bash
# 主机（被控端）：打印配对令牌、证书指纹与监听地址
cargo run --release -- host --bind 0.0.0.0 --port 47820

# 客户端（控制端）：显示远程画面并转发键鼠
cargo run --release -- connect 192.168.1.20:47820 --token <TOKEN>

# 无 GUI 压测：连接后运行 N 秒，输出帧率/RTT/输入延迟/内存漂移
cargo run --release -- connect 127.0.0.1:47820 --token <TOKEN> --headless 60
```

本机回环与无头验收：

```bash
cargo run --release -- --test-pattern                # 合成画面
cargo run --release -- --test-pattern --headless 10  # < 18 fps 时退出码 2
```

窗口快捷键：`F3` 统计叠加（fps/带宽/RTT/输入延迟）、`F11` 全屏、`F12` 断开、`R` 重连。

## 配置与日志

- 配置：`%APPDATA%\opendesk\config.toml`（首次运行自动生成；可用 `OPENDESK_HOME` 覆盖目录），
  示例见 [config.example.toml](config.example.toml)。命令行参数优先于配置文件。
- 日志：`%APPDATA%\opendesk\logs\opendesk.log.YYYY-MM-DD`（按天滚动），包含 `session_id`、
  对端地址与错误信息；同时输出到 stderr。
- 数据文件：`token`（配对令牌）、`cert.der`/`key.der`（自签证书）、`pins`（客户端固定指纹）。
- 若 `%APPDATA%` 不可写（受限终端/沙箱），程序会回退到 exe 同目录的 `.opendesk` 或当前目录 `.opendesk` 并打印警告；可用 `OPENDESK_HOME` 显式指定。

## 打包

```powershell
powershell -ExecutionPolicy Bypass -File scripts/package.ps1
# 产物: dist/opendesk-<version>-win64.zip + SHA256SUMS.txt
```

30 分钟压测：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/soak.ps1 -Minutes 30
```

## 环境

| 项目 | 值 |
| --- | --- |
| Rust | 1.97.1（`rust-toolchain.toml` 固定） |
| Bevy | 0.20.1（`--no-default-features`，仅 2D/UI/窗口） |
| 传输 | QUIC（quinn 0.11）+ TLS 1.3（rustls 0.23/ring），UDP 47820 |
| 注入 | enigo 0.6 |
| 平台 | Windows 10/11；捕获用 GDI |

## 已知限制

- 首次连接 TOFU 弱点（自签证书）；如需更强身份保证需带外核对指纹。
- UDP 47820 可能被企业网络/防火墙拦截，需要放行 UDP 或换 `--port`。
- 单客户端、仅主显示器；第二个连接会收到 `Busy` 并关闭。
- 输入注入受 UIPI 限制（无法操作管理员窗口）；系统级快捷键不保证转发；非美式布局按物理键位注入。
- Bevy 默认字体不含中文，窗口内叠加层使用 ASCII。
- 一帧由 4 条并行 JPEG 条纹组成，条纹边界有轻微质量差异。

更多见 [docs/architecture.md](docs/architecture.md#11-已知限制)。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/README.md](docs/README.md) | 文档总览与维护约定 |
| [docs/mvp.md](docs/mvp.md) | MVP 范围、SLO、验收标准、里程碑 |
| [docs/protocol.md](docs/protocol.md) | 线路协议 v4：QUIC/TLS、认证与指纹、消息、帧与输入语义、安全模型 |
| [docs/architecture.md](docs/architecture.md) | 组件、依赖、线程模型、Bevy 集成、目录结构 |
| [docs/development.md](docs/development.md) | 环境、命令、验收、测试、打包与排障 |
| [docs/contributing.md](docs/contributing.md) | 分支、提交、评审与文档同步约定 |
| [docs/changelog.md](docs/changelog.md) | 变更记录 |

## 检查

```bash
cargo test              # 20 单元 + 7 集成（QUIC 回环）
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```
