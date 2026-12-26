# 架构决策记录（ADR）

本目录记录 PureEngine 的关键架构取舍。每条 ADR 应包含背景、决策、后果与备选方案状态。

| 编号 | 标题 | 状态 |
|---|---|---|
| [0001](0001-bevy-as-runtime-base.md) | 以 Bevy 0.20.1 为运行时底座 | 已接受（M0–M5 事实确认） |
| [0002](0002-single-capability-registry.md) | 所有前端共用同一 Capability 注册表 | 已接受（2026-12-16 修订：Control/Data 分层、异步双契约与集中 `requires`） |
| [0003](0003-reflection-json-and-script-components.md) | 反射 JSON 与脚本组件作为统一数据模型 | 已接受（2026-12-16 修订：冻结数组语义、AST 替换哨兵、命名空间隔离与快照规则） |
| [0004](0004-pending-and-deterministic-stepping.md) | 跨帧操作采用单 Pending 与确定性单步 | 已被 [ADR-0005](0005-agent-verification.md) 修订取代（保留串行基线，演进至七阶段管线与控制旁路） |
| [0005](0005-agent-verification.md) | 统一七阶段受控管线、会话修订与异步闭环 | 已接受（方向；细节待第零阶段原型确认，待代码对齐；确定性的操作定义待决策，见文末复议记录） |
| [0006](0006-security-boundaries-and-extension-layers.md) | 安全权限边界、资源配额与 M6 能力三层扩展 | 已接受（设计定稿，待代码对齐；§1 权限矩阵已由 ADR-0007 修订） |
| [0007](0007-trust-boundaries-and-script-authorization.md) | 信任边界、默认拒绝与按脚本授权 | 已接受（设计定稿 2026-12-16，L2，待代码对齐；B′ 归属授权条款与项目授权确认待决策，见文末复议记录） |
| [0008](0008-scalable-ab-experiment-architecture.md) | 超大规模 A/B 实验架构（非 AOP、全链路解析与独立冷归档） | 部分实现 [V0 非GPU]（2026-12-24，L3；Phase 1–4 核心代码与测试已落，见 [experiments.md](../experiments.md) 与 [status.md](../status.md)） |
| [0009](0009-game-data-management-and-deterministic-replay.md) | 统一游戏数据管理、高保真现场恢复与确定性回放架构 | 已接受（2026-12-25，L2/L3；设计规范见 [data-and-replay.md](../data-and-replay.md)，实现证据回填至 [status.md](../status.md)） |
| [0010](0010-verification-invariants-and-fuzz-shrinking.md) | 条件推进（`app.step_until`）、持续不变量守卫与自动最小化复现 | 已接受并实现 [V0 非GPU]（2026-12-25，L1/L2） |
| [0011](0011-procedural-assets-spatial-and-gameplay-primitives.md) | 程序化资产、空间查询与声明式玩法原语 | 已接受并实现 [V0 非GPU]（2026-12-25，L1） |
| [0012](0012-live-attach-extensions-and-distribution.md) | 实时模拟器 Attach、Rust 扩展 SDK、版本兼容性与分发调研 | 已接受并实现核心项 [V0 非GPU]（2026-12-25，L1/L2；WASM 仅调研未实测） |
| [0013](0013-visionless-playwright-headless-testing.md) | 无视觉 AI 友好与零 GPU Playwright 级无头开发测试体系 | 已接受并实现 [V0 非GPU]（2026-12-26，L1/L2；Phase 1–5 全部落地，含 CPU Taffy UI 布局、语义树/视觉 Lint/ASCII 视口、严格可操作性定位器、虚拟音频、QuickJS Spec Runner、MCP 盲测捷径与双档零 GPU 渲染） |

## 编写规范

- 编号递增，不复用；
- 被取代的 ADR 保留原文并标记状态与替代链接；
- 影响公开契约（Capability、JSON、错误码、项目格式）的决策必须有 ADR；
- ADR 中的“后果”应写清代价，不只写收益。
