# 贡献指南

## 1. 范围门槛

任何新需求先对照 [mvp.md](mvp.md) 判断是否属于 MVP：

- 属于 MVP：直接实现，并在对应文档补充细节。
- 不属于 MVP：记录到 [mvp.md](mvp.md) 的「明确不做」或开放问题，不在本次改动里顺手实现。

## 2. 工作流

1. 从 `main` 切出特性分支：`feat/<topic>`、`fix/<topic>`、`docs/<topic>`。
2. 按里程碑（M1–M4）拆小提交，每个提交可独立通过 `cargo test`。
3. 提交前自检：

   ```bash
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```

4. 涉及协议、架构、依赖的改动，同步更新 `docs/` 对应文档与 [changelog.md](changelog.md)。
5. 发起合并请求，说明动机、实现方式、验证步骤（含手动矩阵中执行了哪些行）。

## 3. 提交信息

采用 `类型: 摘要`：

- `feat:` 新功能
- `fix:` 缺陷修复
- `docs:` 文档
- `refactor:` 重构（行为不变）
- `test:` 测试
- `chore:` 构建/依赖/杂项

示例：`feat: 增加主机端 JPEG 编码与帧统计`。

## 4. 代码规范

- 遵循 `rustfmt` 默认风格，不手工调整缩进与换行。
- 公共类型与函数写文档注释（`///`）；协议字段注明单位与取值范围。
- 错误处理：库代码用 `thiserror` 定义具体错误；应用入口用 `anyhow` 附加上下文；禁止在生产路径 `unwrap()`/`expect()`。
- 线程边界上的队列必须使用有界通道，并在设计上明确「满时丢弃策略」，不允许无界队列在数据路径上累积。
- 启动时初始化 `tracing`，日志包含 `session_id` 与对端地址；不得记录配对令牌。

## 5. 评审清单

- [ ] 是否在 MVP 范围内？超出部分是否已按第 1 节处理？
- [ ] 协议/配置变更是否同步更新 `docs/protocol.md`、`docs/architecture.md`？
- [ ] 数据路径上的通道是否都有界？丢帧策略是否符合 `architecture.md` 第 5.3 节？
- [ ] 主线程（Bevy）是否仍只做轻量工作（无解码、无网络阻塞）？
- [ ] 采集/编码/管线改动是否跑过 `--headless`，并记录 fps、各阶段耗时与丢帧数（M1 门槛 ≥ 18 fps）？
- [ ] 协议/认证/重连改动是否跑过 `cargo test --offline`（含 `tests/m2_session.rs`）？
- [ ] 是否避免把配对令牌、主机身份或 pins 写进日志/错误信息？
- [ ] Bevy UI 文本是否使用系统字体链（已启用 `system_font_discovery`，中文可显示）？远程叠加层是否仍以 ASCII 为主以避免逐帧排版？
- [ ] 新增依赖是否必要？是否在 `Cargo.toml` 与 `architecture.md` 同步（并确认 MSVC 下 ring/cc 可编译）？
- [ ] 错误路径是否可恢复：客户端不 panic、主机不断服？
- [ ] 新增依赖是否必要？是否已在文档中记录用途与版本？
- [ ] 是否补了可自动化的测试（协议/映射/换算优先）？
- [ ] 手动矩阵中受影响的行是否已执行并记录结果？

## 6. 文档同步对照

| 改动 | 需同步的文档 |
| --- | --- |
| 范围、验收标准、SLO | `mvp.md` |
| 消息字段、常量、认证流程、错误码 | `protocol.md` |
| 模块划分、线程模型、依赖、目录结构 | `architecture.md` |
| 环境、命令、测试、打包、排障 | `development.md` |
| 面向用户的变更 | `changelog.md` |
