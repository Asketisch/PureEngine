# 架构决策记录（ADR）

本目录记录 PureEngine 的关键架构取舍。每条 ADR 应包含背景、决策、后果与备选方案状态。

| 编号 | 标题 | 状态 |
|---|---|---|
| [0001](0001-bevy-as-runtime-base.md) | 以 Bevy 0.20.1 为运行时底座 | 提议中，待评审 |
| [0002](0002-single-capability-registry.md) | 所有前端共用同一 Capability 注册表 | 提议中，待评审 |
| [0003](0003-reflection-json-and-script-components.md) | 反射 JSON 与脚本组件作为统一数据模型 | 提议中，待评审 |
| [0004](0004-pending-and-deterministic-stepping.md) | 跨帧操作采用单 Pending 与确定性单步 | 提议中，待评审 |

## 编写规范

- 编号递增，不复用；
- 被取代的 ADR 保留原文并标记状态与替代链接；
- 影响公开契约（Capability、JSON、错误码、项目格式）的决策必须有 ADR；
- ADR 中的“后果”应写清代价，不只写收益。
