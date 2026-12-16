# ADR-0005：统一七阶段受控管线、会话修订与异步闭环

- 状态：已接受（设计定稿，取代 ADR-0004；待代码层按阶段迁移对齐）
- 日期：2026-12-16（架构自省后收敛为主干架构）
- 取代：[ADR-0004](0004-pending-and-deterministic-stepping.md)
- 关联：[ADR-0002](0002-single-capability-registry.md)、[ADR-0003](0003-reflection-json-and-script-components.md)、[ADR-0006](0006-security-boundaries-and-extension-layers.md)；T-03、T-07、T-08、T-09、T-10、T-11、T-24

## 背景

ADR-0004 确立了“单 Pending 串行 + 确定性单步”目标，但将全部操作面塞入 Bevy `First` 调度的设计在交叉审查中暴露出根本性的结构断裂：

1. **输入时序撕裂**：在 `First` 注入输入使 `input.state` 同帧可见，但消息需下一帧 `EventTaps` 才触发脚本事件，且中间被 `PreUpdate` 改写；
2. **派生状态陈旧**：在 `First` 修改 `Transform` 后，`TransformPropagate` 迟至 `PostUpdate` 才执行，迫使 `collision.overlap_2d` 绕开 `GlobalTransform` 手算祖先变换，其他系统同帧读 `GlobalTransform` 也必读陈旧值；
3. **单步结算错位**：在 `script_update` 后结算单步，本帧的受控 Rust 玩法系统、`PostUpdate` 传播与渲染尚未执行；
4. **外挂双轨风险**：若保留旧 `First` 路径另挂“受控观察接口”，会同时维护两套步进、观察与修订语义；
5. **Pending 盲等与脚本失明**：单 FIFO 队列导致 `system.ping`/`app.info`/`log.tail` 被坏资产阻塞 30 秒且无法取消；`asset.load`/`scene.spawn` 在脚本侧无完成事件与 `op_id` 可查，无法获取异步结果。

## 决策（已接受，收敛为唯一主干架构）

**不采用旧/新双轨并存**，直接将受控模拟、稳定点观察与统一异步闭环收敛为 PureEngine **唯一主干运行时架构**：

### 1. 统一七阶段受控帧管线

```text
Phase 1: Control & Ingress（控制与协议入口）
  ├─ 控制面旁路即时处理（ping / app.info / log.tail / operation.status / operation.cancel）
  ├─ FIFO 推进活跃写/步进 Pending，空闲时派发下一条 RPC 请求（含 input 注入）
  └─ run_control 决策本帧时间策略（暂停=0 / 单步=fixed_dt / 固定 / 自动）与退出动作
Phase 2: Time Advancement（Bevy TimeSystems）
  └─ 按 Phase 1 策略确定性推进 Time<Virtual> / Time<Fixed>
Phase 3: Input Sync & On-Demand EventTaps（输入与事件同帧对齐）
  ├─ 同步输入资源与 Window/Input 消息
  └─ 按活跃脚本订阅集合（SubscribedEvents）按需 Tap 为 JSON 与便捷事件，立即投递脚本回调
Phase 4: Simulation Step（仅非暂停帧或单步帧执行）
  ├─ 投递脚本 update（JS 微任务在回调结束边界同步排空，不跨帧偷跑）
  └─ 执行显式登记到受控调度的 Rust 玩法系统，递增 sim_step
Phase 5: Propagation & Deferred Flush（状态传播）
  └─ 应用延迟命令并执行 TransformPropagate / UI Layout（PostUpdate）
Phase 6: Stable-Point Settlement & Observation（稳定点结算）
  ├─ 若可观察世界发生变更，递增单调 world_rev
  ├─ 结算 Pending::Step，执行受控观察（读取一致性快照，绑定 session_id + world_rev）
  ├─ 投递统一异步终态事件（operation_completed / screenshot / asset_loaded / scene_spawned）
  └─ 在脚本非活跃边界执行 DeferredScriptActions、热重载检测与 ScriptHub 状态维护
Phase 7: Render & Verified Readback（渲染与可信读回）
  └─ GPU 渲染与截图读回显式绑定提交帧的 (session_id, world_rev)，拒绝跨修订或迟到回调错配
```

### 2. 世界身份、修订号与受控观察

- 每次新建世界分配不可复用的 `session_id`；`sim_step` 随模拟步递增，`world_rev` 随可观察世界写入递增；
- 观察能力与截图结果同时返回 `(session_id, sim_step, world_rev)`；写入能力支持携带预期 `session_id` 与可选 `expected_world_rev` 乐观并发检查，不匹配则在发生副作用前返回 `INVALID_STATE`；
- Rust 扩展玩法系统通过显式调度标签登记进入 Phase 4；未登记系统必须在 `app.info` 诊断中标注为“不受单步确定性覆盖”。

### 3. 单 Pending 演进：控制面旁路、脚本异步可观测与取消

- **写/步进型跨帧操作仍保持单 Pending 串行**：`app.step`、`app.screenshot`、`scene.spawn` 及阻塞式加载按 FIFO 顺序完成；
- **控制面旁路（立即响应，不入阻塞队列）**：`system.ping`、`app.info`、`app.stats`、`log.tail`、`log.errors`、`operation.status`、`operation.cancel` 在 Phase 1 始终立即执行，彻底避免 30 秒假死与无法中止错误操作；
- **统一异步标识与脚本闭环**：所有跨帧操作返回唯一 `op_id` 与状态机 `accepted → running → succeeded | failed | timed_out | cancelled`；无论由 RPC 还是脚本发起，终态均在 Phase 6 发射统一 `operation_completed` 事件（含 `op_id`、结果载荷或错误体），使脚本调用 `asset.load`/`scene.spawn` 能真正拿到资产状态或 `entity` ID；
- **单步超时与部分副作用报告**：`app.step` 采用 30 秒无进展超时（每完成一个模拟步刷新期限）；超时或取消时明确报告 `requested_frames`、`completed_frames` 与已知副作用，不伪称回滚；
- **脚本侧资产预加载隔离**：脚本发起的非控制面 `asset.load` 经独立追踪表异步推进并通过 `op_id` / 事件回报，不抢占 RPC 外部操作者的单 Pending 槽位。

### 4. 上下文安全拆分与 Unwind 保证

- `Session` 在概念与数据结构上拆分为不可变 `Arc<EngineEnv>`、`FrameControl`、`ProtocolState`、`Diagnostics`、`CallScope`；
- 进入脚本 VM 回调时（`vm_busy = true`），thread-local bridge 仅发布不含 `*mut ScriptHub` 的脚本视图上下文，从类型系统上杜绝脚本回调重入 `ScriptHub` 导致的 aliasing UB；
- `with_frame`、`Origin` 切换、`ActiveGuard` 与 `vm_busy` 一律使用 RAII `Drop` 守卫；handler panic 经 `catch_unwind` 捕获后标记 `world_tainted` 诊断警示，避免静默留下损坏的世界状态。

## 后果与取舍

- **收益**：
  - 消除输入与 `Transform` 一帧延迟，废除 `collision` 手工绕开 `GlobalTransform` 的补丁逻辑；
  - 单步、`update`、Rust 玩法、观察与截图形成单一严密因果链；
  - 异步操作对 RPC 和脚本拥有同等一等 Schema 与终态可见性，且诊断与取消不再被饥饿阻塞。
- **代价**：
  - Phase 3 的同帧事件采集与 Phase 6 的结算要求调整 Bevy `First`/`Update`/`PostUpdate` 之间的系统编排；
  - 渲染截图与 `world_rev` 关联需要渲染提取阶段携带请求元数据。
- **回滚与迁移路径**：
  - 代码迁移阶段通过特性分支与分阶段集成测试验证（100 次步进确定性、同帧输入→事件→Transform→截图闭环、超时取消与迟到回调隔离、panic 后 guard 恢复），完全替代原 `First` 单阶段循环。

## 演进与推翻条件

- 仅当真实遥测证明非依赖的 `asset.load` 阻塞导致交互延迟占总时延 >50% 时，才按 [evolution.md](../evolution.md) 案例 A 评估多 `op_id` 并行资产加载；`app.step` 与 `app.screenshot` 始终维持顺序一致性；
- 若出现任何 bridge 生命周期不变量漏洞或 UB 风险，优先升级为显式命令缓冲模型（参见 T-08 推翻信号）。
