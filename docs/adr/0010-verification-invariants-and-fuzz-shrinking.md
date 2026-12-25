# ADR-0010：条件推进（`app.step_until`）、持续不变量守卫与自动最小化复现

- 状态：已接受并实现 [V0 非GPU]（2026-12-25，L1/L2）
- 日期：2026-12-25
- 关联：[ADR-0005](0005-agent-verification.md)、[ADR-0009](0009-game-data-management-and-deterministic-replay.md)

## 背景

在 ADR-0009 落地无损检查点、Flight Recorder 与确定性回放后，自动化验证与排障仍面临三类摩擦：
1. Agent 只能靠猜帧数调用 `app.step({ frames: N })`，难以表达“推进到某个事件/数据阈值/错误发生为止”；
2. 缺乏每帧自动巡检的健康不变量（如 NaN Transform、脚本报错、实体爆炸、UI 重叠、越界、数据规则）与违例即自动落盘事故包；
3. 当随机探索发现数百帧后触发的边界 Bug 时，人工剥离无关输入极其耗时。

## 决策

1. **条件推进 `app.step_until`（复用单 Pending 槽）**：
   - 严格保持 ADR-0005 单 Pending 串行语义（与 `app.step` 共用 `Pending::Step`）；
   - 强制要求 `max_frames`（`1..=10000`）防止死循环；
   - 在 Phase 6（`TransformSystems::Propagate` 与 `verify::phase6_check` 之后）评估 `event`、`data`、`entity`、`error`、`invariant_violation` 条件（`any`/`all`），命中即清零剩余步数并回传 `stopped_reason`、`frames_run`、`matched` 与 `time.info`。
2. **持续不变量守卫 `verify.*`**：
   - 新增 `verify.add/remove/list/check/configure`（`list`/`check` 纳入 Phase 1 控制旁路）；
   - 内置 `no_nan_transform`、`no_script_errors`、`entity_count_max`、`ui_no_overlap`、`in_bounds`、`data_rule`；
   - 开启 `auto_dump_incident` 时，首次违例在当帧自动调用 `replay.dump_incident` 写入 `.pure/replays/incidents/`。
3. **确定性探索玩测与回放裁剪**：
   - `pure fuzz`：基于 `pure_spec::replay::DeterministicRngStream` 在 `--no-render` 下确定性注入按键/鼠标/发现的 `ui.button` 点击，检测不变量违例与连续 `state.hash` 停滞死锁并导出事故包；
   - `pure replay shrink <bundle> --out <path>`：先执行基线复现防假绿检查，再通过 Delta Debugging 分块删除无关 `external_ops`/`window_inputs`，最后二分裁剪尾部冗余帧，输出最小可复现 `ReplayBundleV1`。

## 后果

- **收益**：形成“探索发现 → 黑匣子落盘 → 自动最小化复现 → `replay_inspect`/`replay_diff` 定位”的完整闭环；所有条件/守卫/随机源均零 Bevy 依赖泄露且 100% 确定性。
- **代价**：`shrink` 会针对候选输入反复重建隔离 `no_render` 引擎（每次约数十毫秒）；超长回放在极端多输入耦合场景下可能耗时较长。
