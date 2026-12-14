# 变更记录

格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循语义化版本。

## [0.0.1] - 2026-12-12

> 0.0.1 是按需求命名的「GUI / ID / 音频」功能版本；此前 M1–M4 的实现记录保留在下方
> 0.1.0 段落中，里程碑编号仍以 [mvp.md](mvp.md) 为准。

### 新增（图形启动器）

- 无参数运行 `opendesk` 进入 Bevy 二合一启动器：左侧显示本机 ID、配对令牌（可复制到剪贴板）、
  共享状态与「开始/停止共享」；右侧输入远程 ID 或 `ip:port` + 令牌后连接。连接成功切到全屏
  远程画面，`F12` 返回启动器，`Esc` 退出。
- 文本输入使用 **社区 crate `bevy_text_edit` 0.10.1**（兼容 Bevy 0.20）：点击聚焦、光标与
  Home/End、正则过滤（地址/十六进制）、长度上限、占位符、`Ctrl+V` 粘贴（`arboard`），不再手写
  按键→字符映射；`Enter` 连接、`Esc` 退出由应用处理。锁定 `bevy_auto_timer = 0.5.0`（0.6 改了
  `AutoTimer` API）。
- 启用 Bevy `system_font_discovery`：系统字体优先（Microsoft YaHei → Segoe UI → Consolas →
  内嵌 FiraMono），启动器可显示中文；关闭 Bevy 的 `LogPlugin` 避免与进程日志冲突。
- 仅更新变化的文本/颜色，避免逐帧触发排版；窗口默认 1180×680 逻辑像素。
- `src/clipboard.rs`：Windows 剪贴板读写（COPY ID / 复制令牌按钮；输入框粘贴由 crate 负责）。

### 新增（按 ID 连接）

- `opendesk id-server`（`src/ids.rs`）：独立 QUIC + TLS 1.3 端点，ALPN `opendesk-id/1`，
  UDP 47821；内存表 `ID -> {ip, port, secret}`，租约 45 s、主机每 10 s 续约，
  同一 ID 由首个 secret 保护（抢注返回 `Conflict`）。
- 主机：`--id` / `--id-server` / `--no-id`，持久化 `id`（9 位数字）与 `id.secret`；
  后台上报注册状态，GUI 显示「已注册/未注册」。
- 客户端：目标为 6–12 位纯数字时向 ID 服务查询地址（`lookup_async`，可在 tokio 运行时内调用），
  再按普通地址连接；TOFU 固定键改为 `id:<ID>`，主机换 IP 后指纹仍能对上；
  ID 不存在为致命错误，查询失败按可重试错误处理。
- 协议升至 **v5**：新增 `ServerMsg::Audio`。

### 新增（音频）

- 主机：WASAPI 回环采集默认渲染设备（共享模式自动转为 48 kHz/16 bit/立体声），
  Opus 编码 20 ms/帧（960 采样/声道），通过 `Audio{seq, data}` 与画面共用同一条 QUIC 流；
  音频通道容量 8，满时丢包，不阻塞画面。
- 客户端：Opus 解码为 f32，按输出设备采样率线性重采样、按声道数映射，写入有界环形缓冲
  （约 2 秒，溢出丢最旧）后由 cpal 播放；输出设备缺失时打印警告并继续无音频串流。
- 配置 `[audio].enabled` / `[audio].bitrate_kbps`（16–256，默认 48），**默认启用**；
  命令行 `--no-audio` / `--audio` / `--audio-bitrate` 可临时覆盖；F3 叠加层显示 `audio N/s`（正常约 50）。
- **运行时开关**：启动器新增「关闭/开启主机音频」与「关闭/开启远程音频」按钮，远程画面 `F4`
  切换远程音频。主机采集线程检查共享 `AtomicBool`，静音时丢弃采集数据；客户端静音时跳过
  解码/播放，F3 显示 `(muted)`。配置默认仍启用；启动时 `enabled=false` 的进程只能静音/恢复，
  不能从关闭状态打开主机采集（不改变线路协议）。
- 旧版生成的 `config.toml` 缺少 `[audio]`/`[id]`/`[relay]` 段时，启动会自动追加默认段
  （音频默认启用、中继默认关闭），保留原文件内容，便于用户直接在配置中修改开关。
- 新增依赖 `cpal` 0.18、`audiopus` 0.2、`wasapi` 0.28；`audiopus_sys` 关闭调试信息并用
  `[lints.rust] linker_messages = "allow"` 屏蔽 MSVC `LNK4099`。
- 新增依赖 `bevy_text_edit` 0.10.1（文本输入）与 `bevy_auto_timer` 0.5.0（版本锁定）；
  `Cargo.lock` 中 `gpu-allocator` 的 `windows` 对齐到 0.62.2 以匹配 `wgpu-hal`。

### 新增（中继 Phase 1）

- **Phase 0 传输抽象**：新增 `src/session.rs` 的 `SessionIo`，主机/客户端会话处理与 `quinn`
  流解耦；直连使用 QUIC 双工流，中继使用「QUIC 流 + 嵌套 TLS」。`Hello/Welcome/Frame/Audio/Input`
  与协议 v5 不变；`transport::read_message/write_message` 改为泛型，证书/指纹逻辑复用。
- **中继服务**：新增 `opendesk relay`（`src/relay.rs`，ALPN `opendesk-relay/1`，UDP 47822）。
  主机反向隧道 `AllocateHost`、客户端 `ConnectClient`，按 `session_id` 配对两条双向流并只转发字节；
  主机等待 120 s、会话上限可配（默认 1024）。
- **端到端加密**：主机/客户端在配对流内再做一次 TLS 1.3（复用自签证书与指纹 TOFU），
  中继无法解密或冒充主机；媒体协议仍为 v5。
- **中继票据**：新增 `src/ticket.rs`，ID 服务与中继共享 `relay.secret`，用 HMAC-SHA256 签发
  短期票据（host 300 s / client 60 s，绑定角色与 session）；中继校验签名/有效期/角色/session。
- **ID 服务扩展**：新增 `SetRelaySession`、`HostTicket`、`LookupRelay` 请求与对应响应；
  注册续约保留 `relay_session`；ID 服务可 `--relay ADDR` 启用车票签发。
- **主机/客户端**：主机 `--relay ADDR`（或 `[relay].enabled`）建立反向隧道并上报会话；
  客户端 `--relay` 按 ID 查询中继票据并连接。新增 `HostConfig.relay`、`ClientConfig.relay`；
  中继路径日志 `path="relay"`。
- **配置**：新增 `[relay] enabled/server/bind/port/max_sessions`（默认关闭）；旧配置自动补段。
- **测试**：新增票据/中继控制消息单测与 `tests/relay_session.rs` 集成测试（ID + 中继 + 反向隧道
  + 嵌套 TLS + 帧串流）；Phase 2 时为 33 单元 + 9 集成测试（Phase 3 后为 36 + 10）。

### 新增（中继 Phase 2：打洞 + 自动回退）

- **ID 打洞信令**：主机用媒体端点建立持久 `Control` 连接，ID 记录其 NAT 观察地址；
  客户端 `LookupPunch` 取直连候选 + 中继票据，`Punch` 让 ID 向主机推送 `PunchNotify{client_addr}`；
  新增响应 `ControlOk/FoundPunch/PunchAccepted/PunchUnavailable/PunchNotify`。
- **打洞探测**：主机收到通知后向客户端观察地址发一次 `opendesk-punch/1` QUIC 探测（只打开 NAT），
  客户端同时向候选发正常媒体 Initial；握手/证书 TOFU/协议 v5 不变。
- **自动回退**：客户端默认直连/打洞优先，`direct_timeout_ms`（默认 1500）内失败自动走中继；
  新增 `[connection] prefer_direct/direct_timeout_ms/relay_timeout_ms`；
  CLI 新增 `--no-direct`/`--direct`，`--relay` 仍为强制中继。
- **路径显示与重连**：`ClientEvent::Connected` 携带 `path`，F3 显示 `path: direct|relay`；
  无头压测输出路径；客户端用 `AtomicU8` 记住上次路径，重连优先同路径。
- **测试**：新增 `tests/punch_session.rs`（ID 控制 + 打洞信令 + 自动直连），
  Phase 2 时为 33 单元 + 9 集成测试；`--no-direct` 实测中继 19.9 fps。

### 新增（中继 Phase 3：TCP 回退 / IPv6 / 限速 / 指标）

- **TCP/TLS 中继回退**：中继同时监听 QUIC（47822）与 TCP/TLS（`tcp_port` 默认 47823，公网可配 443）；
  QUIC 中继失败时主机/客户端自动改走 TCP，配对、嵌套 TLS、协议 v5 不变。
- **通用中继流**：`session::Duplex` 统一 QUIC/TCP 双工流，中继控制与字节转发不再依赖 `quinn` 流类型。
- **IPv6**：监听地址支持 `::`/IPv6 字面量（`config::socket_addr`），ID 候选按 `[addr]:port` 格式化。
- **限速与带宽**：ID 服务对同一 ID 的打洞请求限制为 60 s 内最多 6 次；中继支持
  `max_bandwidth_mbps` 每会话带宽上限与 `max_sessions` 并发上限。
- **指标**：`RelayHandle::metrics()` 返回 active/total/bytes；日志记录 TCP/QUIC 回退与配对。
- **测试**：新增 `tests/relay_tcp_session.rs`（QUIC 地址不可达时 TCP 回退），
  当前 37 单元 + 7 集成测试。
- **30 min 直连长稳**：`scripts/soak.ps1 -Minutes 30` 通过：1800 s / 36000 帧（20.0 fps）、
  音频 50 包/秒、0 断线；主机 RSS 前/后段中位数 29.6/29.6 MB（0.0%），
  客户端 20.5/20.5 MB（0.2%）；TCP 中继回退另做短时冒烟。

### 修复

- 数据目录不可写时不再直接失败：`Store::default_store` 在 `%APPDATA%\opendesk` 创建失败
  （如受限终端/沙箱）时回退到 exe 同目录 `.opendesk` 或当前目录 `.opendesk`，打印警告并继续运行；
  显式设置 `OPENDESK_HOME` 时保持严格失败并给出路径/权限提示。
- CLI 主机的 `HostHandle::join` 不再立即置位停止标志，`opendesk host` 可正常长期服务；
  ID 服务的 `IdServer::join` 同理，避免打印监听信息后立刻退出。
- `opendesk connect` 的位置参数地址现在优先于 `[client].last_host`：配置里已有默认地址时，
  仍可用 `connect 127.0.0.1:47820` 显式覆盖（同时使用 `--id` 与位置参数会报错）。

### 变更

- 版本号由 0.1.0 改为 **0.0.1**（按需求命名，历史记录保留）。
- 无子命令的默认行为由「M1 本机回环」改为 **GUI 启动器**；本机回环改为 `opendesk local`，
  旧的 `--test-pattern`/`--headless` 无子命令形式仍可用。
- 主机构造改为 `host::start`（返回可停止句柄）与 `HostEvent`，GUI 与 CLI 共用；
  `accept_loop` 支持 `stop` 关闭 endpoint。

### 文档

- 新增 [server/README.md](server/README.md)：服务器功能文档（ID 服务/中继/隧道统一文档）
  （后合并原 `tunnel.md` 与 protocol/architecture/development 中的重复章节）。**当时仅设计，后已实现。**

### 测试与实测

- 单元测试 20 → **29**（Opus 编码/解码往返、重采样、空包、ID 校验、ID 服务查询回环、剪贴板往返、
  旧配置自动补 `[audio]`/`[id]` 段、`[audio] enabled=false` 解析）。
- 集成测试仍为 **7** 个 QUIC 回环用例（`tests/m2_session.rs`）。
- 回环实测（合成画面 1280×720 + 系统音频）：19.9 fps、音频 **50 包/秒**（20 ms Opus 帧）；
  ID 服务注册 → 客户端按 ID 连接成功（RTT 0.2 ms）。
- GUI 冒烟：`scripts/gui-capture.ps1` 让 Bevy 自截图 `target/gui-launcher.png`（2360×1360，
  含中文，两栏布局与按钮/输入框正常）。
- **发布物**：`dist/opendesk-0.0.1-win64.zip`（24.5 MB），`opendesk.exe` SHA256
  `0b8d432387b1834d04dadcec93a152abcfc9fd72e54f7378a10e603f95d4e95f`；内含 README、
  `config.example.toml`、`docs/` 与 `SHA256SUMS.txt`。

## [Unreleased]

### 重构（CLI，2026-12-14）

- 引入 Rust 社区库 **clap 4 derive** 重构 `src/main.rs` 的 CLI：用 `Parser`/`Subcommand`/`Args`
  定义 `host`、`connect`、`relay`、`service`、`agent`、`local` 及顶层本机回环参数。
- 自动生成 `--help`/`--version`、子命令帮助、参数类型校验和错误提示；保留无参数启动 GUI
  与旧的顶层 `--test-pattern --headless` 用法。
- `--id` 使用 clap `value_parser` 校验 6–12 位数字；`--fps/--quality/--strips` 保留业务校验。
- 新增 4 个 CLI 解析测试（默认 GUI、host ID、非法 ID、顶层 local 参数）。
- 当前 37 单元 + 7 集成测试。

### 移除（2026-12-14）

- **移除本地 `opendesk id-server` 实现**：删除 `ids::start_server/run_server`、服务端状态机、
  `IdServer/IdRelay`、`opendesk id-server` 子命令与相关本地测试。
- 保留 `opendesk-id/1` 客户端协议（主机注册、客户端查询、Control、打洞/中继票据获取）；
  按 ID/中继模式需连接外部兼容 ID 服务，纯 `ip:port` 直连不受影响。
- 随本地 ID 服务移除，删除依赖它的 `punch_session`、`relay_session`、`relay_tcp_session`
  集成测试；当前 37 单元 + 7 集成测试（`m2_session` 直连 QUIC 回环）。
- 文档标记 ID 服务协议仅供外部实现参考；README/架构/开发指南不再提供 `id-server` 命令。

### 新增（服务化 Phase C，2026-12-14）

- 远程 SAS：客户端按 `Ctrl+Alt+End` 时，主机不注入本地 End，而是通过 agent 管道发送 `SAS`，
  由服务调用 `SendSAS` 触发 Ctrl+Alt+Del；仍受系统策略/安全桌面权限限制。
- IPC ACL 收紧：命名管道 SDDL 从“交互用户”改为 `SYSTEM + Administrators + 目标用户 SID`；
  SID 从 agent 令牌读取，查询失败才回退交互用户；保留 PID 会话/路径校验。
- 新增单元测试 `ctrl_alt_end_maps_to_sas`（39 单元）。
- 仍未完成：Winlogon/UAC 安全桌面完整操作、多会话、自动更新、进程签名/消息认证。

### 新增（服务化 Phase B，2026-12-14）

- 登录界面支持：无用户令牌时使用 SYSTEM 主令牌并设置 `TokenSessionId`，在活动会话拉起 agent；
  检测到用户令牌后自动切换为用户 agent。
- IPC 加固：命名管道使用 SDDL（SYSTEM/管理员/交互用户），连接后校验客户端 PID 的会话与
  可执行文件路径；不匹配直接断开。
- 优雅停止：服务发送 `STOP`，agent 停止 host 后退出；6 s 超时才强制终止，替代 Phase A 的直接
  `TerminateProcess`。
- 新增 `opendesk service sas`：服务进程本地调用 `SendSAS` 触发 Ctrl+Alt+Del（需系统策略允许；
  远程触发仍待后续协议/IPC）。
- 仍限制：Winlogon/UAC 安全桌面完整操作、远程 SAS、多会话与自动更新未完成；未执行真实
  `service install`。

### 新增（服务化 Phase A，2026-12-14）

- 新增 `opendesk service`：Windows 服务安装/卸载/启动/停止/状态；服务以 LocalSystem 运行，
  监控活动控制台会话，通过 `WTSQueryUserToken` + `CreateProcessAsUserW` 在用户会话拉起 agent。
- 新增 `opendesk agent`：在用户会话运行现有 host，使用用户 `%APPDATA%\opendesk` 数据目录，
  通过随机命名管道每 5 s 发送心跳；服务 15 s 无心跳或进程退出时重启 agent。
- 服务日志在 `%ProgramData%\opendesk\logs`；agent 日志在用户数据目录。
- 说明：Phase A 不覆盖登录界面/UAC/多会话，管道 ACL 与优雅停止留待 Phase B；
  当前环境未执行真实 `service install`（需要管理员权限）。

### 修复（2026-12-13）

- 中继 `AllocateHost` 现在强制校验 `ticket.id == id`，防止持有其他 ID host 票据的主机
  为该 ID 分配中继会话。
- ID 服务 `Control` 连接使用唯一 `epoch`：旧连接退出时只有仍是最新连接才删除通知通道，
  避免误删新连接、丢失打洞通知。
- `Register` 只在同一 secret 且租约仍有效时保留 `relay_session`/`public_addr`；
  过期条目的旧状态不再带入新注册。

### 文档（2026-12-13）

- 新增 [server/api.md](server/api.md)：**语言无关**的服务器 API 规范（帧格式、消息表、状态机、
  跨语言实现指南、线格式测试向量）；Rust 专属接口移到 [server/api-rust.md](server/api-rust.md)
  （可选参考，非规范）。
- `api.md` 补充：票据 ID 绑定、Control epoch、租约过期语义、QUIC/TLS profile、字段上限、
  畸形帧处理、中继容量/唯一性原子性、半关闭/背压、持久化/重启、全消息 payload 测试向量。
- **文档重组**：ID 服务、中继服务、NAT 打洞与隧道统一收敛到
  [server/README.md](server/README.md) 下的功能子文档（`docs/server/`）。
- `protocol.md` / `architecture.md` / `development.md` 删除重复的 ID/中继/部署章节，
  保留摘要与指向统一文档的链接；README 与文档索引同步。

### 新增（M4 发布加固，2026-12-12）

- `config.toml`（`serde` + `toml`）：首次运行生成默认配置，含 `[host]` / `[client]` / `[log]`；
  命令行参数优先，`OPENDESK_HOME` 覆盖数据目录；新增配置解析与往返单测。
- `logging`：`tracing` 每日滚动日志 + stderr，会话日志包含 `session_id`、对端地址与错误；
  启动时记录配置路径与日志目录。
- 单会话 Busy（AC-14）：认证后以 `ActiveSession` 守卫占用会话，第二个客户端收到 `Busy` 并关闭；
  集成测试覆盖。
- 无头压测：`opendesk connect ... --headless SECS`，输出帧率、RTT、输入延迟与内存漂移，
  原始采样写入 `client-rss.csv`。
- 脚本：`scripts/soak.ps1`（30 分钟压测，主机 RSS CSV 与前/后段中位数增长判定）、
  `scripts/package.ps1`（zip + SHA256SUMS）、根目录 `config.example.toml`。
- 测试：20 个单元测试 + 7 个集成测试。
- **30 分钟压测**（QUIC 回环 1280×720）：35994 帧（20.0 fps）、0 次断线、RTT 0.4 ms；
  主机 RSS 前后段中位数 24.7 → 20.3 MB（增长 -17.8%），客户端 18.9 → 15.3 MB（-19.3%），
  无持续增长；全程 min–max 为 17.4–28.4 MB / 15.0–19.7 MB（堆分配波动，非单调增长）。
- **发布物**：`dist/opendesk-0.1.0-win64.zip`（23.2 MB），`opendesk.exe` SHA256
  `92f99d8f346dcd7c7afe6d19ad3808cdade76a16e450a58a9dbeb8d125cbce5f`，内含 README、
  `config.example.toml`、`docs/` 与 `SHA256SUMS.txt`。

### 新增（QUIC/TLS 与 enigo，2026-12-12）

- 传输层升级为 **QUIC（quinn 0.11）+ TLS 1.3（rustls 0.23 / ring）**：
  - `src/transport.rs`：自签 ECDSA P-256 证书（`cert.der`/`key.der`）、SHA-256 指纹、ALPN
    `opendesk/1`、QUIC 传输参数（空闲 15 s、keep-alive 5 s）、长度前缀消息读写。
  - 客户端自定义 `ServerCertVerifier`：校验证书签名并记录叶证书指纹，连接后与 `pins` 比对
    （TOFU）；指纹变化在发送 Hello 前拒绝，`--reset-pin` 重新固定。
  - 协议升至 **v4**：`Welcome` 移除 `server_id`，身份统一为 TLS 证书指纹；主机启动时打印指纹。
  - host/client 改为 tokio 异步：主机每连接一个 task（读控制/注入 + 写帧/Stats/Pong），
    客户端 current-thread 运行时 + 读 task + `select!` 主循环；采集/编码仍为标准线程。
- 输入注入改用 **enigo 0.6**（替换手写 `SendInput`）：保留 `InputSink` 抽象，协议按键枚举映射到
  enigo Windows 键位；会话结束释放全部按键。
- 依赖：新增 `tokio`、`quinn`、`rustls`（关闭默认 aws-lc-rs，启用 ring）、`rcgen`、`sha2`、`enigo`；
  `windows-sys` 移除不再使用的输入特性。
- 构建：本机 MSVC 14.40 对 cc-rs 的 `/Z7` 报 `D8050`，通过 `[profile.dev.package.ring] debug = 0`
  与 `[profile.dev.build-override] debug = 0` 规避（Rust 代码调试信息不受影响）。
- 测试：18 个单元测试（新增证书生成、enigo 映射）+ 6 个 QUIC 回环集成测试（指纹变化、限速、输入回执）。
- 实测（回环 QUIC/TLS + 合成画面 1280×720）：20.0 fps、RTT < 1 ms；GUI 输入延迟 p50 44.8 ms /
  p95 47.1 ms。

### 新增（M3 键鼠输入，2026-12-11）

- 协议 v3：新增 `ClientMsg::Input{seq, event}` 与 `InputEvent`（鼠标移动/按键/滚轮/键盘/ReleaseAll）、
  稳定数值的 `Key` 枚举；`FrameBegin` 增加 `last_input_seq` 用于输入延迟回执。
- `src/inject.rs`：键鼠注入（M3 初期为 `SendInput`，后在 QUIC 升级中替换为 enigo），按键状态跟踪与
  会话结束时统一释放；`inject=false` 时空实现供测试使用。
- `src/client.rs`：输入上行通道；输入延迟样本（p50/p95）与样本数随 `Stats` 上报；F12/停止时先发
  `ReleaseAll`。
- `src/host.rs`：读线程应用输入并记录最新序号；会话结束释放所有按键；`HostConfig.inject` 控制注入。
- `src/app.rs`：Bevy 键鼠/滚轮/焦点采集，画面坐标映射（含黑边过滤），`KeyCode → Key` 映射，
  F3 叠加层显示 `input p50/p95`，F12 先释放再断开。
- 测试：输入事件编解码、按键数值稳定性、延迟分位数等；集成测试覆盖输入回执与 p95 < 150 ms。
- 已知缺口：真机点击精度/逐键输入/组合键（AC-4/5/6）仍需人工复核。

### 新增（M2 网络与会话，2026-12-11）

- `src/protocol.rs`：协议 v2——`u32` 长度前缀分帧、手写小端编解码、`ClientMsg`/`ServerMsg`、
  版本与错误码；带截断/超长/尾随数据校验与单元测试。
- `src/config.rs`：数据目录（`%APPDATA%\opendesk`，`OPENDESK_HOME` 可覆盖）、令牌与客户端 pins
  （TOFU）、十六进制工具、常量时间比较。
- `src/host.rs`：监听与串行会话；Hello/Welcome 握手、令牌认证与 3 次/60 s 限速、
  采集/编码/发送、Ping/Pong、每秒 Stats；`--no-auth` 仅限回环。
- `src/client.rs`：连接与握手、TOFU 校验（`--reset-pin`）、条纹接收与解码、心跳与 RTT、
  fps/带宽统计、断线自动重连（1/2/4/8/10 s，最多 5 次）；致命错误不重试。
- `src/app.rs`：拆分为本机（M1）与远程（M2）两种模式；状态栏显示连接状态、fps、Mbps、RTT、
  解码耗时；F12 断开、R 重连。
- `src/main.rs`：子命令 `host` / `connect`，保留无子命令的 M1 回环与 `--headless`。
- `tests/m2_session.rs`：集成测试覆盖串流出帧、令牌错误、指纹变化拒绝、认证限速、输入回执、
  单会话 Busy 与 pins 存储。
- 实测（回环）：20.0 fps、主机离线启动后恢复时自动重连成功。

### 变更

- 传输层由 M2 的明文 TCP 升级为 QUIC + TLS 1.3（v4），安全模型随之更新：流量加密、
  证书指纹 TOFU、认证限速。
- 输入注入由手写 `SendInput` 替换为 enigo 0.6。
- 协议版本：v2（TCP）→ v3（输入）→ v4（QUIC/TLS）。
- `.gitignore` 忽略本地数据目录与打包产物（`/.opendesk`、`/.opendesk-soak`、`/dist`）。

### 文档

- [protocol.md](protocol.md)：v4——QUIC/TLS、指纹固定、消息表、输入语义、安全模型。
- [architecture.md](architecture.md)：QUIC/tokio 线程模型、enigo、config/logging、Busy、无头压测。
- [development.md](development.md)：QUIC/UDP 排障、配置与日志、M4 验收、压测与打包脚本。
- [mvp.md](mvp.md)：M2–M4 完成状态与实测数据（含 30 min 压测、AC-12/13/14）。
- [README.md](../README.md)、[README.md](README.md)：状态、配置/日志、打包、限制与测试数量。

## M1 本机画面回环（2026-12-10）

### 新增

- `src/capture.rs`：`FrameSource` 抽象；合成图案源（`--test-pattern`）；Windows GDI 捕获主显示器，
  `StretchBlt` 直接缩放到目标宽度，声明 DPI 感知。
- `src/encode.rs`：缩放、RGBA→RGB、横向条纹（默认 4）并行 JPEG 编码，质量可配。
- `src/decode.rs`：逐条解码并按 `y` 拼合整帧 RGBA。
- `src/pipeline.rs`：采集/编码/解码三线程 + 有界通道（满时丢旧帧）、帧率节奏、`--headless` 验收。
- `src/app.rs`：Bevy 预览窗口，纹理就地更新、等比缩放留黑边、F3 统计叠加、F11 全屏。
- `src/lib.rs` + `src/main.rs`：库入口与 CLI。
- 单元测试 3 个；实测 1920×1200 下 19.8 fps、丢帧 0。

### 文档

- 建立 M1 文档：架构、开发、MVP 里程碑与协议条纹设计。

## [0.1.0] - 脚手架

### 新增

- 初始化 Rust 二进制 crate（`edition 2024`），入口 `src/main.rs` 输出 `Hello, world!`。
- 建立 `docs/` 目录与文档索引、架构、开发、贡献与变更记录文档。
- 补充 MVP 规格、线路协议、架构与开发文档（设计稿）。
