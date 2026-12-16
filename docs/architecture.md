# 总体架构设计

## 1. 目标与非目标

### 1.1 目标

PureEngine 的目标不是再造一个通用渲染器，而是为 Agent 和命令行工具提供一个可发现、可调用、可验证的 2D/3D 游戏引擎操作面：

- 用统一 Capability 接口（**Engine Data Plane**）操作 ECS、资产、场景、时间、输入、日志、空间查询与操作生命周期；
- 在系统架构上明确区分 **Project Control Plane**（`init`/`check`/`test`/`types`/`run` 及 MCP 会话控制）与 **Engine Data Plane**（运行中世界的 Capability 注册表），见 [ADR-0002](adr/0002-single-capability-registry.md)；
- 在窗口、无头 GPU、`no_render` 三种模式下运行同一套能力；
- 让 Agent 不依赖图形编辑器即可启动应用、推进模拟步、注入输入、读取稳定点世界状态、截图并验证世界修订号因果关系；
- 让 Lua、JS、TS 与 JSON-RPC 调用同一份能力契约，避免“脚本能做、CLI 不能做”的分叉；
- 保留直接使用 Bevy/Rust 系统（及登记进受控模拟阶段）进行高性能开发的路径。

### 1.2 v1 非目标

- 不自研渲染器、着色器管线或资产加载框架；
- 不提供可视化编辑器；
- 不在 v1 中提供不可信网络远程访问；JSON-RPC 只通过本地 stdio；
- 不把脚本组件作为高性能原生组件的替代品；性能敏感逻辑仍应使用 Rust/Bevy 系统；
- 不承诺在设计评审前冻结所有 Capability 参数形状。破坏性变化应在里程碑切换时集中处理并记录。

## 2. 系统上下文

```text
┌──────────────────────────── 操作面 ────────────────────────────┐
│ pure CLI   JSON-RPC(stdio)   MCP Server   Lua    JS / TS       │
│    │             │               │          │        │        │
│    └─────────────┴───────────────┴──────────┴────────┘        │
│                         Capability Registry                    │
└──────────────────────────────┬─────────────────────────────────┘
                               │
┌──────────────────────────────▼─────────────────────────────────┐
│ pure_spec                                                      │
│ CapabilitySpec / Registry / EngineError / RPC 消息类型          │
│ 不依赖 Bevy；供 CLI、MCP、代码生成和测试复用                     │
└──────────────────────────────┬─────────────────────────────────┘
                               │
┌──────────────────────────────▼─────────────────────────────────┐
│ pureengine                                                     │
│ Engine / EngineCtx / Session / RPC Pump / Events / Reflect     │
│ ScriptHub / Screenshot / Project / TypeIndex / Capabilities    │
└──────────────────────────────┬─────────────────────────────────┘
                               │
┌──────────────────────────────▼─────────────────────────────────┐
│ Bevy 0.20.1                                                    │
│ ECS / Reflect / Asset / Scene / 2D / 3D / UI / Audio / Input   │
└──────────────────────────────┬─────────────────────────────────┘
                               │
                         wgpu · winit
```

依赖方向必须保持单向：

- `pure_spec` 不依赖 Bevy 或引擎实现；
- `pureengine` 依赖 `pure_spec` 与 Bevy；
- `pureengine_lua`、`pureengine_js` 依赖 `pureengine`，实现 `ScriptHost`；
- `pureengine_cli` 负责组装宿主、选择运行模式，并把 CLI/MCP/stdio 映射到 Capability；
- 脚本语言运行时不能绕过 `pureengine` 直接持有另一套世界状态。

## 3. Crate 职责

| Crate | 职责 | 不应承担 |
|---|---|---|
| `pure_spec` | Capability 注册表、类型化 handler 擦除、JSON Schema、结构化错误、JSON-RPC 消息类型、示例校验工具 | Bevy `World` 访问、窗口、渲染、脚本 VM |
| `pureengine` | Bevy App 组装、帧循环、Session、RPC Pump、反射 JSON、类型索引、场景/资产/世界能力、脚本宿主协议 | 具体 Lua/QuickJS VM 实现、CLI 参数解析 |
| `pureengine_lua` | mlua 宿主、Lua `engine` 对象、沙箱、钩子/超时、事件分发适配 | 复制一套 Capability 列表 |
| `pureengine_js` | QuickJS 宿主、模块解析、TS 类型剥离、`engine` 对象、沙箱与中断 | 自研 TS 完整类型检查器 |
| `pureengine_cli` | `pure` 命令、项目初始化、检查、运行、stdio reader、MCP Server、模板和代码生成入口 | 在 CLI 中重新定义引擎语义 |

各 crate 的当前实现和验证范围见 [status.md](status.md)；本节描述职责边界。

## 4. 运行模式

| 模式 | 渲染 | 窗口/事件循环 | 资产服务器 | 典型用途 | 重要限制 |
|---|---:|---:|---:|---|---|
| `windowed` | GPU | winit | 有 | 正常交互运行 | 依赖显示环境 |
| `headless` | GPU 离屏 | 无 winit | 有 | Agent 验证、CI、截图 | 需要 GPU；截图依赖渲染目标与读回路径 |
| `no_render` | 无 | 无 | 无（仅进程内程序化资产集合按代码路径初始化） | 快速逻辑测试、契约测试、无 GPU 环境 | 文件资产、截图、部分渲染类型不可用 |

三种模式必须共享 Capability 名称和参数契约。模式差异通过能力的 `requires`、处理器中的显式检查及结构化错误表达，而不是向调用者暴露另一套 API。

> 设计约束：`no_render` 不是 headless 的静默降级。它不能假装文件资产已加载，也不能返回空截图冒充成功；不支持的能力应返回 `UNSUPPORTED`。

## 5. 帧循环与调度顺序（统一七阶段主干管线）

> **方向冻结（[ADR-0005](adr/0005-agent-verification.md)，取代 ADR-0004；条款细节待第零阶段原型确认，代码待对齐）**：原 M1–M5 实现将控制、事件、RPC 与 `script_update` 全部置于 Bevy `First` 调度（[status.md](status.md) 记录其已验证基线）。为消除输入/Transform 滞后一帧、单步与 Rust 玩法/渲染错位以及双轨复杂度，目标主干架构收敛为单一**七阶段受控帧管线**：

```text
Phase 1: Control & Ingress（控制与协议入口，First 前半段）
  ├─ 控制面旁路：即时响应 system.ping / app.info / app.stats / log.tail / log.errors / operation.status / operation.cancel
  ├─ rpc::pump：先推进活跃写/步进 Pending；空闲时按 FIFO 派发请求（含 input 注入），
  │            同帧可连续派发同步请求，直至出现跨帧 Pending
  └─ run_control：递增运行帧号，决策本帧时间策略（暂停=0 / 单步=fixed_dt / 固定 / 自动）与退出动作
Phase 2: Time Advancement（Bevy TimeSystems）
  └─ 按 Phase 1 策略推进 Time<Virtual> / Time<Fixed>
Phase 3: Input Sync & On-Demand EventTaps（输入与事件同帧对齐，PreUpdate）
  ├─ 同步输入资源与 Window/Input 消息（同帧注入的输入在本帧生效）
  └─ 按 ScriptHub 汇总的活跃订阅集合（SubscribedEvents）按需 Tap 消息并派发脚本事件
Phase 4: Simulation Step（模拟步，仅非暂停帧或单步帧执行，Update / FixedUpdate）
  ├─ script_update：计量 last_dt 与 FPS，投递脚本 update（JS 微任务回调边界同步排空）
  └─ 执行显式登记到受控调度的 Rust 玩法系统；递增 sim_step
Phase 5: Propagation & Deferred Flush（状态传播，PostUpdate）
  └─ 应用延迟命令并执行 TransformPropagate / UI Layout（保证 GlobalTransform 实时准确）
Phase 6: Stable-Point Settlement & Observation（稳定点结算，PostUpdate 末段）
  ├─ 若可观察世界发生写入，递增单调 world_rev
  ├─ 结算 Pending::Step 与受控观察（world.observe），绑定 (session_id, sim_step, world_rev)
  ├─ 投递统一异步终态事件（operation_completed / screenshot / asset_loaded / scene_spawned）
  └─ 在非 VM 活跃边界执行热重载检测、DeferredScriptActions 与 ScriptHub 维护
Phase 7: Render & Verified Readback（渲染与可信读回，Render）
  └─ GPU 渲染与截图读回显式携带提交帧的 (session_id, world_rev)，拒绝跨修订或迟到回调错配
```

这样安排的目的：

- `input.*` 注入与真实窗口输入在同帧 Phase 3 对齐，不再让 `input.state` 与 `key_down` 差一帧；
- `TransformPropagate` 在 Phase 5 完成，脚本或观察读取 `GlobalTransform`、AABB 空间查询与截图看到的场景处于完全一致的稳定点；
- `app.step` 与受控观察在 Phase 6 结算，确保脚本 `update`、受控 Rust 系统与物理/层级传播均已落盘；
- 控制面诊断与取消旁路在 Phase 1 永不被 30s Pending 阻塞。

**`world_rev` 递增谓词（Step5 冻结）**：逐帧判定（Phase 6 入口一次），非逐写。触发源枚举：`world.spawn/set/despawn/reparent/clear/set_resource`、脚本 `update` 内的世界写、受控 Rust 系统的世界写、`scene.spawn/restore` 落地、输入注入的状态同步。判定源为 Phase 6 的显式写标记点集合（各写入口在副作用前落标记）加 Bevy 变更检测兜底；暂停帧无写入不递增。同帧多次变更只 +1，故 `expected_world_rev` 只校验「自上次观察以来世界是否变过」，不区分帧内中途改写——乐观并发的细粒度诉求须以 `world.observe` 的稳定点采集满足，不承诺帧内版本。`sim_step` 仅在 Phase 4 实际执行模拟步时 +1；FixedUpdate 一帧多次/零次时按实际步数累计（`sim_step` 为模拟步计数而非帧计数），`app.step(N)` 的完成条件是累计完成 N 步而非 N 帧，三计数状态机见 §9。

**单步三计数（冻结）**：`requested_frames`（逻辑帧亦步）、`completed_frames`（Phase 6 已结算）、`inflight_step`（当前正在执行的单个模拟步，0/1）。30s 无进展超时按壁钟计、每完成一个模拟步刷新；暂停不冻结壁钟（暂停中的截图/加载仍会超时，调用方应续推帧而非依赖暂停冻结）；取消时报告三计数与已知副作用，不伪称回滚。迁移期基线以本节为准，旧「步数清零即完成」仅为迁移前基线行为（见 followup）。

**调度不变量与探针（Step5 冻结）**：七阶段对 Bevy 的依赖点须有探针测试守卫，每次 Bevy 大版本升级必跑五级断言链：同帧 `input.key` → Phase 3 `key_down` 与 `input.state` 同帧可见 → Phase 4 `update` → Phase 5 `GlobalTransform` 新鲜 → Phase 6 `world_rev` 递增且截图同修订。未登记系统必须在 `app.info` 诊断标注「不受单步确定性覆盖」；确定性适用域 = 手动时间 + 受控系统 + 无墙钟随机源（脚本沙箱保留的 `os` 时间函数不得进入确定性断言路径，`time.info` 的墙钟字段 `fps/last_dt` 划为诊断子集，不参与确定性比对，截图同修订比对只用 `(session_id, sim_step, world_rev)`）。
**执行点分类**：只读查询按「Phase 1 即时读上个稳定点」与「Phase 6 稳定点读（`world.observe`）」两档在能力表标注；`expected_world_rev` 检查必须与副作用在同一执行点完成（Phase 1 派发时校验、Phase 6 结算前复核），禁止受理时校验执行时漂移。写能力携带 `expected_session_id`/`expected_world_rev` 的参数落点尚未写入能力规格，规格化之前不对外承诺（见 [ADR-0005](adr/0005-agent-verification.md) §2）。`world.observe` 定位冻结为独立只读能力（稳定点采集 + 可选同修订截图），非管线内观察的重命名。

时间与单步的当前实现验证基线见 [status.md](status.md)；代码按上述七阶段迁移的验证门槛见 [architecture-review-followup.md](architecture-review-followup.md)。

## 6. 帧上下文：EngineEnv、Session、EngineCtx、ScriptHub

### 6.1 EngineCtx 与上下文隔离

`EngineCtx` 是 Capability handler 的唯一上下文，由裸指针与帧内生命周期守卫构成（仅帧内独占阶段有效，设计目标是逐步隔离可变环境与脚本中枢）。

必须维持的不变量：

1. `EngineCtx` 只能在 `Session` 与 `ScriptHub` 已从 Bevy World 中取出、且当前独占系统存活期间使用；
2. 副本指针不得逃逸到所属帧之外；
3. **脚本回调隔离（修订新增，待代码对齐）**：进入脚本 VM 回调（`vm_busy = true`）期间，thread-local bridge 仅发布不含 `*mut ScriptHub` 的脚本视图上下文，从类型边界而非仅靠运行时布尔值阻止回调重入 `ScriptHub` 造成的 aliasing UB；
4. 原始上下文的借用不得跨越脚本 VM 回调或嵌套 Capability 调用；
5. **Unwind Safety（修订新增）**：`with_frame` 资源取出/放回、`Origin` 临时切换、`ActiveGuard` 与 `vm_busy` 一律使用 RAII `Drop` 守卫，确保 panic 时不丢失资源或锁死 `vm_busy`；handler panic 被 `catch_unwind` 捕获后在诊断中标记 `world_tainted` 警示。

`unsafe` 只允许集中在 `ctx.rs` 与 `bridge.rs`。其余模块应遵循 `#![deny(unsafe_code)]`。

### 6.2 Session 职责拆分

原 `Session` 承担了过多正交状态。在设计层面将其划分为五个清晰子模块（实现可按步重构，不改变外部契约）：

| 子模块 | 包含状态 | 可变性/特征 |
|---|---|---|
| `EngineEnv` | Capability 注册表、只读项目配置、运行模式、脚本权限集、会话配额 | 启动时 `Arc` 冻结，跨帧只读共享 |
| `CallScope` | 当前 `Origin`、`vm_busy`、当前关联请求/操作 ID | 每次 `call_as` 栈式切换（RAII） |
| `FrameControl` | `session_id`、`sim_step`、`world_rev`、暂停/单步/固定步长/退出动作、FPS、`last_dt` | 仅 Phase 1/2/4/6 推进 |
| `ProtocolState` | RPC 输入/输出通道、FIFO 请求收件箱、当前写/步进 Pending、独立脚本预加载跟踪表 | 仅 Phase 1/6 调度 |
| `Diagnostics` | 结构化日志缓冲、`CallStats`、最近错误、折叠脚本错误、退出截图报告、`world_tainted` 标志 | 全阶段只增或诊断查询读取 |

`Session`（及拆分后的运行时资源）在帧调度独占阶段临时从 World 取出，由 RAII 守卫保证归还。

### 6.3 ScriptHub

`ScriptHub` 是引擎侧的脚本中枢，以非发送资源形式存在。它聚合多个语言宿主，但不依赖具体 VM 实现，职责包括：

- 按语言查找宿主，收集各宿主汇总的 `SubscribedEvents` 供 Phase 3 按需 Tap；
- 加载/卸载/列出脚本，维护脚本与依赖模块文件（`require`/`import`）的映射关系；
- 投递 `init`、`update`、输入消息及统一异步终态事件（`operation_completed`）；
- 记录并折叠脚本错误（与 `Diagnostics` 保持单一权威视图）；
- 按节流策略检查入口脚本与依赖模块文件变化并热重载（含 `Error` 态文件修复后的自动重试恢复）；
- 保证已初始化脚本的 `init` 只自动投递一次；区分首次 `init` 与 `reload`；支持实体/资产归属标记（`ScriptOwned`）防止重载泄漏。

`ScriptHub` 不应直接解析 Lua/JS 语法，也不应持有与语言无关的脚本内部状态。

## 7. 调用来源与权限（[ADR-0006](adr/0006-security-boundaries-and-extension-layers.md) 修订）

`Origin` 表示调用方身份：

| Origin | 信任级别 | 权限检查 |
|---|---|---|
| `Host` | 引擎内部 | 不做脚本权限检查 |
| `Rpc` | 本地可信操作者 | 不做脚本权限检查 |
| `Cli` | 本地可信操作者 | 不做脚本权限检查 |
| `Script { language, script }` | 受限脚本 | 检查 Capability 的调用来源准入与 `permission` 标签 |

**控制面 vs 脚本权限边界（修订后，消除死权限与逃生漏洞）**：

- `script.load/unload/reload/eval/clear_errors` 属于**控制面独占能力**，仅允许 `Host`/`Rpc`/`Cli` 调用，`Origin::Script` 一律拒绝（移除原不可达的 `script` 权限标签）；
- 脚本准入三档与逐能力矩阵见 [ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md) §4（A 免标签只读 / B 标签准入 / C 控制面独占；由 `danger`+`permission` 唯一推导）；现行有效标签六个：`fs.read`（含 `asset.load`/`scene.spawn`）、`fs.write`（输出域隔离）、`engine.control`（含 `log.clear`、取消他人操作）、`world.admin`（含 `world.despawn`）、`input.inject`、`audio.write`；`net`/`process` 预留。授权按脚本分桶判定；`"*"` 为冻结快照，不自动扩张；逐能力矩阵的唯一推导源是 ADR-0007 §4，其中 `world.spawn/set/remove/reparent` 的归属授权条款（B′）与项目授权确认待决策，见 ADR-0007 复议记录；
- **v1 威胁模型**：脚本为半可信代码，安全保证只来自准入+路径域+配额三道引擎侧门禁（ADR-0007 §1）；Rpc/Cli/Host 可信边界为本机同用户进程，MCP `eval` 暴露面须明示。
- **引擎侧会话配额**：同时受 `[limits]`（实体上限、运行时资产数量与像素/网格字节预算）约束，防止脚本通过引擎侧原生分配绕过 `memory_mb` 上限。

## 8. Bridge 与重入规则

脚本 VM 的回调由 C API 驱动，不能自然携带 Rust 上下文引用。因此帧循环通过线程局部变量发布当前活动上下文，脚本宿主在回调中通过 bridge 调用 Capability。

设计约束：

- 一个线程同一时刻只应有一个活动上下文；
- `ActiveGuard` 必须借助 RAII 保证先于 `EngineCtx` 所有者失效（哪怕发生 unwind）；
- 脚本执行期间（`vm_busy = true`）bridge 只暴露不含 `ScriptHub` 可变指针的脚本安全视图，从类型层禁止 VM 嵌套重入 `script.*`；
- bridge 调用仍必须经过统一的 `ctx.call_as(...)`，以便权限、统计和来源替换逻辑生效；
- 脚本回调不存在活动上下文时，应返回 `INVALID_STATE`，而不是 panic。

该机制需要用真实 Lua/QuickJS 回调、嵌套调用和异常/unwind 路径进行集成验证；Miri 只能作为辅助手段，不能替代运行时测试。

## 9. Pending（跨帧挂起）与控制旁路语义

无法在单帧内完成的操作（`app.screenshot`、`app.step`、`asset.load`、`scene.spawn`）被建模为一等异步能力（`execution: async`）：

1. **双阶段契约**：注册表同时声明 `accepted` Schema（受理信封）与 `result` Schema（终态结果），字段名见 ADR-0002 冻结表；
2. **写/步进单 Pending 串行 + 旁路**：
   - 状态变更与步进类跨帧操作仍维持**同一时刻最多一个活跃写 Pending**，RPC 后续请求按 FIFO 排队，确保顺序确定性；
   - **只读诊断与取消旁路**：`system.ping`、`app.info`、`app.stats`、`log.tail`、`log.errors`、`operation.status`、`operation.cancel` 在 Phase 1 立即响应，不被阻塞队列饿死；
3. **统一异步闭环（解决脚本失明）**：无论来自 RPC 还是脚本直连，操作均获得 `op_id`，状态依次为 `accepted → running → succeeded | failed | timed_out | cancelled`；终态在 Phase 6 发射统一 `operation_completed` 事件（并保留 `screenshot`/`asset_loaded`/`scene_spawned` 等领域事件），脚本可用 `op_id` 订阅或查询最终结果（如 `scene.spawn` 生成的 `entity` ID）；
4. **脚本加载隔离**：脚本发起的非控制面 `asset.load` 进入独立资产跟踪表并行/异步推进，不抢占 RPC 操作者的主控 Pending 槽位；
5. **超时与部分副作用**：截图、资产与场景加载默认 30 秒超时；`app.step` 采用 30 秒无进展超时（每完成一个模拟步刷新期限）。超时或 `operation.cancel` 中止时不伪称回滚，明确报告已完成步数与已知副作用；迟到回调按 `op_id`/`world_rev` 丢弃，不得误完成后续操作；
6. **通知与内部操作**：无 `id` 通知与退出截图的错误记入诊断日志与运行报告，成功结果可通过文件或事件观察。

**单步三计数状态机**（`app.step` 的 `Step` Pending）：受理时 `requested_frames = N`、`completed_frames = 0`、`inflight_step = 0`。每个步进帧进入 Phase 4 时置 `inflight_step = 1`，Phase 6 结算时置回 0 并使 `completed_frames` 加 1；`completed_frames == requested_frames` 时 Pending 完成。任一计数在 30 秒内没有变化即超时；取消或超时按当时的三计数报告，不回滚。

任何新增异步能力都必须显式声明：`accepted`、`result`、完成条件、失败条件、超时、取消行为与副作用原子性。

## 10. Bevy 复用边界

直接复用：

- ECS、调度、关系组件和变更检测；
- 2D/3D 渲染、摄像机、光照、精灵、网格、材质和 UI；
- 资产服务器、图片/glTF/音频/场景加载；
- 窗口、输入消息和时间系统；
- Reflect 类型注册表及文档信息。

自研：

- Capability 注册表和 Schema 导出；
- `EngineCtx`/`Session` 帧上下文和 RPC Pump；
- 反射 JSON 编解码及 Agent 友好的类型约定；
- 类型名解析、脚本组件和运行时资产引用；
- 截图文本预览、确定性单步和无头帧循环；
- 脚本宿主协议、事件派生和错误折叠；
- 项目格式、权限模型、CLI/MCP 映射。

## 11. 架构风险与验证重点

| 风险 | 影响 | 设计要求 |
|---|---|---|
| `EngineCtx` 指针生命周期错误 | 未定义行为或崩溃 | 仅限帧内使用；bridge 不变量审计；真实 VM 回调测试 |
| Bevy 0.20 API 与草稿代码不匹配 | 编译失败、行为偏差 | 以实际编译和集成测试为准，不以草稿导入路径为准 |
| `TypeRegistryArc` 与 `TypeRegistry` 借用关系处理错误 | 编译失败或注册表快照过期 | Capability 调用应获取一致的类型快照，不长期持有跨帧注册表读锁 |
| 无头渲染依赖管线同步和 GPU 轮询 | 截图为空、帧时序与窗口模式不一致 | 分别测试窗口/headless/no_render，不用单一模式结论代替其他模式 |
| 资源/消息被误分类为组件 | `world.*` 行为错误 | 类型分类必须优先识别 Resource/Message，再识别 Component |
| 脚本组件与 Rust 类型名冲突或拼写近似 | 误建脚本组件或误报拼写错误 | 分类规则、相似度阈值和错误信息需测试覆盖 |
| RPC stdout 被日志污染 | Agent 协议解析失败 | stdout 只写协议行；日志只能走 stderr 或进程内缓冲后由协议外通道输出 |

## 12. 架构决策定稿状态（2026-12-16 评审后）

以下原“待评审决策”已由 [ADR-0001](adr/0001-bevy-as-runtime-base.md)–[ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md) 定为目标架构方向（冻结指方向冻结，含义见 [roadmap.md](roadmap.md) §7.2；代码中与新版设计存在差距的部分按 [architecture-review-followup.md](architecture-review-followup.md) 分阶段对齐）：

1. **单 Pending 与旁路模型**：保持写/步进跨帧操作单 Pending 串行；增设只读诊断与 `operation.cancel` 控制旁路，并隔离脚本侧非控制加载；
2. **七阶段主干管线**：以 [ADR-0005](adr/0005-agent-verification.md) 七阶段调度取代原 `First` 单阶段挤包模型，收敛为唯一主干，不做双轨；
3. **上下文拆分与 Unwind 保证**：逻辑拆分 `Session` 为五个正交子模块，bridge 在 VM 回调期剥离 `ScriptHub` 访问，所有资源取出/守卫强绑定 RAII；
4. **集中式 `requires` 门禁与显式隐藏集**：由注册表统一拦截 `window`/`render`/`assets`/`audio` 前提；以显式 `INTERNAL_COMPONENTS` 替代 `pureengine::` 前缀隐藏；
5. **RPC 信任边界**：v1 仅本地 stdio（可信操作者），脚本侧执行严格的六标签权限矩阵、路径域隔离（禁止覆写 `project.toml`、`AGENTS.md`、`scripts/`、`tests/`、`assets/`）与会话配额。
6. **默认拒绝与按脚本授权**（[ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md)）：脚本能力准入分 A/B/C 三档，未授权的写能力默认拒绝。B′ 归属授权条款与项目授权确认待决策，见 ADR-0007 复议记录。

## 13. 关键决策的理由、代价与推翻信号（索引）

本节不重复设计内容，只把本文件的重要取舍指向 [tradeoffs.md](tradeoffs.md) 的台账条目，后续维护者应先读台账再改本文件：

| 本文件章节 | 台账条目 | 一句话理由 |
|---|---|---|
| 3. Crate 职责 | T-02 | 契约独立于 Bevy，工具链与文档才可轻量生成 |
| 4. 运行模式 | T-06 | 三种环境（窗口/GPU验证/无GPU）都需要同一契约 |
| 5. 七阶段管线 | T-07 / T-11 / T-24 | 控制/时间/输入事件/模拟/传播/稳定点/读回形成单向闭环 |
| 6. 上下文与拆分 | T-08 / T-09 | 类型级隔离 `ScriptHub` 重入，RAII 保证异常安全 |
| 7. Origin 与权限 | T-36 / T-37；ADR-0007 复议记录 | 控制面独占脚本管理，六标签 + 路径域隔离 + 会话配额防提权 |
| 9. Pending 与旁路 | T-10 | 写操作保持确定性串行，诊断/取消走控制旁路且统一异步事件 |

若你认为其中任何一条的前提已经变化，请先在台账对应条目下记录新事实，再按 [evolution.md](evolution.md) 的流程发起讨论。

## 14. 单步完成与会话结束

单步 Pending 在最后一个步进帧完成脚本 `update`、受控 Rust 玩法系统与 `TransformPropagate` 后的 **Phase 6 稳定点**结算，并返回 `(session_id, sim_step, world_rev)` 与 `time.info`，后续排队的 RPC 请求随后处理。stdio EOF 后处理已排队请求和 Pending，再退出并冲刷输出。退出截图失败通过会话报告保留并导致非零退出码。
