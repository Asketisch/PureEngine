# PureEngine — Agent 工作入口

> **本文件常驻。** 工作前先按第 2–3 节读指定文档，再读相关代码，不要全仓漫游。 当前处于 **M0–M5 已落地并通过三平台 CI（run 49767038437，`82f4ed3`）；ADR-0008/0009、M7 Sprint 1–4（ADR-0010/0011/0012）与 ADR-0013（无视觉 AI 友好与零 GPU Playwright 级无头开发测试体系：CPU Taffy 布局/语义树/视觉审计/ASCII 视口、严格可交互定位器、虚拟音频、`pure:test` Spec Runner、MCP 盲测捷径、双档零 GPU 渲染）已落地 [V0 非GPU]；M6a 已落，M6b 未启**阶段；规划见 `docs/roadmap.md`，当前证据见 `docs/status.md`（能力数量以 `pure caps` 输出为准）；规范在 `docs/`，代码在 `crates/`。
> 把草稿行为写成“已完成”是错误的（反之亦然：勿把已验证代码仍写成未恢复草稿）。


## 1. 项目概览

PureEngine 是建在 Bevy 之上的 Agent 友好游戏引擎
（Rust 内核 + Lua / JS / TS 脚本，2D + 3D）。
所有操作面都应是可发现、可调用、带 Schema 的 **Capability**，
CLI、JSON-RPC、MCP 与脚本共用同一份注册表。

当前真实状态（详见 [docs/status.md](docs/status.md)）：

- `pure_spec`：注册表/错误/RPC 类型与 `execution`/`accepted`/`behavior` 元数据，已验证（测试数以 `cargo test -p pure_spec` 的输出为准）；
- `pureengine`：M0–M5 已落地并通过三平台 CI（run 49767038437）；ADR-0009 数据管理与回放、M7 Sprint 1–4（ADR-0010/0011/0012）与 ADR-0013 无视觉/零 GPU Playwright 级无头测试体系已在 V0 非 GPU 自动化测试全绿（待最新推送触发托管 CI 与 GPU V1 重跑；WASM 仅调研未实测）；
  以 `docs/status.md` 与实测命令为准，不要把已知差距写成已完成。

示例的操作入口分别为 [2D Lua](examples/hello_2d_lua/AGENTS.md)、[2D JS](examples/hello_2d_js/AGENTS.md)、[2D TS](examples/hello_2d_ts/AGENTS.md)、[3D Lua](examples/hello_3d_lua/AGENTS.md)、[3D JS](examples/hello_3d_js/AGENTS.md)、[3D TS](examples/hello_3d_ts/AGENTS.md) 和 [AB 实验示例](examples/ab_lab_2d_mixed/AGENTS.md)。


## 2. 必读顺序（渐进披露，禁止一次全载）

### 2.1 每次任务开始时（必读，最小集）

按顺序读：

1. [README.md](README.md) — 项目描述与导航；总体规划（愿景、原则、范围、里程碑、后续路线）在 [docs/roadmap.md](docs/roadmap.md)；
2. [docs/status.md](docs/status.md) — 当前真实状态、阻塞项（唯一现行口径单表，其余任何文档的状态表述均须与之对齐）；
3. [docs/README.md](docs/README.md) — 文档体系与状态用语，并在开发前阅读 [LESSONS.md](LESSONS.md)；
4. 与任务域匹配的下列**一份**详细文档（见第 3 节路由表）。

### 2.2 涉及改动时再展开

| 任务类型 | 先读 |
|---|---|
| 改总体规划（愿景/里程碑/路线/待决） | [docs/roadmap.md](docs/roadmap.md) |
| 改帧循环 / 上下文 / RPC / Pending / 时间 | [docs/architecture.md](docs/architecture.md) 第 5–9 节 |
| 新增或修改 Capability | [docs/capabilities.md](docs/capabilities.md) + [docs/technical/capability-spec.md](docs/technical/capability-spec.md) 对应条目 |
| 改组件 JSON / 反射 / 类型名 / 资产引用 | [docs/reflect-json.md](docs/reflect-json.md) |
| 改脚本宿主 / 事件 / 热重载 | [docs/scripting.md](docs/scripting.md) |
| 改 CLI / JSON-RPC / MCP / 代码生成 | [docs/cli-and-mcp.md](docs/cli-and-mcp.md) |
| 改 `project.toml` / 权限 / 路径 | [docs/project-format.md](docs/project-format.md) |
| 写测试 / 验收里程碑 | [docs/testing.md](docs/testing.md) |
| 质疑或推翻某项设计 | [docs/tradeoffs.md](docs/tradeoffs.md) 对应 T-xx + [docs/evolution.md](docs/evolution.md) + 该决策所在文档的「复议记录」小节（如有） |
| 改模块内部算法 | [docs/technical/module-design.md](docs/technical/module-design.md) 对应小节 |

### 2.3 只在需要深度细节时读

- [docs/technical/protocols.md](docs/technical/protocols.md)：线协议、快照格式、错误 `details` 键表；
- [docs/technical/implementation-plan.md](docs/technical/implementation-plan.md)：2026-12-15 恢复顺序与不一致清单（D-01…D-10）；
- [docs/architecture-review-followup.md](docs/architecture-review-followup.md)：2026-12-16 架构自省后的代码对齐路线图（第零阶段原型加第一至第四阶段）与验收门槛；
- [docs/adr/](docs/adr/README.md)：核心取舍的正式决策记录（ADR-0001…0013）；
- 具体代码文件（按第 3 节定位到 crate 后再读单个文件）。

> 原则：先设计文档、再代码、再测试。 代码中已有注释与规格冲突时，**以规格为准并记录差异**，不得反推“代码即规格”。


## 3. 任务路由：改什么 → 先读什么 → 改哪里

| 任务特征 | 先读文档 | 主要代码落点 |
|---|---|---|
| Capability 契约、错误、权限 | `docs/capabilities.md`、`docs/technical/capability-spec.md` | `crates/pure_spec/src/`、`crates/pureengine/src/caps/` |
| 帧循环、时间、单步、截图、RPC 顺序 | `docs/architecture.md` §5–§9、`docs/technical/module-design.md` §3–§6 | `engine.rs`、`ctx.rs`、`rpc.rs`、`screenshot.rs`、`events.rs` |
| 组件读写、类型名、脚本组件 | `docs/reflect-json.md` | `reflect_json.rs`、`type_index.rs`、`caps/components.rs`、`entity_id.rs` |
| 脚本宿主、事件派发、热重载 | `docs/scripting.md` | `script.rs`、`bridge.rs`、`events.rs`、宿主 crate |
| 资产、场景、运行时键 | `docs/reflect-json.md` §7、`docs/technical/capability-spec.md` §8/§10 | `caps/asset.rs`、`caps/scene.rs`、`runtime_assets.rs`、`assets.rs` |
| CLI / MCP / 代码生成 | `docs/cli-and-mcp.md`、`docs/technical/protocols.md` | `crates/pureengine_cli/`（`pure` CLI：caps/describe/schema/init/check/run/sim/call/eval/test/types/mcp；独立模拟器 `pure-simulator`） |
| `project.toml` 与权限 | `docs/project-format.md` | `project.rs`、`path_guard.rs`、路径安全与权限（`engine.control` / `world.admin` / `input.inject` / `fs.*` / `[limits]`） |
| 输入注入 | `docs/technical/capability-spec.md` §11 | `caps/input.rs`、`events.rs` |
| Pending 旁路 / `operation.*` | `docs/architecture.md` §9、`docs/technical/capability-spec.md` | `caps/operation.rs`、`rpc.rs`、`ctx.rs` |
| 数据管理、检查点、现场恢复与回放 | `docs/data-and-replay.md`、`docs/adr/0009-game-data-management-and-deterministic-replay.md` | `crates/pure_spec/src/replay.rs`、`data_store.rs`、`state_manager.rs`、`replay.rs`、`caps/{data,state,replay}.rs`、`crates/pureengine_cli/src/replay_cmd.rs` |
| 无视觉感知、CPU UI 布局、Playwright 测试与虚拟音频 | `docs/adr/0013-visionless-playwright-headless-testing.md`、`docs/testing.md` §11 | `crates/pureengine/src/headless/`、`caps/{interact,event,render,audio}.rs`、`crates/pureengine_js/src/spec_driver.rs`、`crates/pureengine_cli/src/spec_runner.rs` |

定位到 crate 后优先查其 `src/lib.rs` 注释与模块设计对应小节，不要散读多 crate。


## 4. 架构不变量（触碰即需同步文档）

以下断言来自设计规格，修改任何一条都必须同步
[tradeoffs.md](docs/tradeoffs.md) 对应 T-xx 条目，并按
[evolution.md](docs/evolution.md) 的变更分级处理：

1. **单一契约与控制/数据分层**：CLI / RPC / MCP / 脚本的数据面操作只能经 Capability 注册表调用引擎，不得私增隐藏语义；项目静态检查与启停归属 Control Plane（T-03 / ADR-0002）。
2. **Bevy 底座隔离**：`pure_spec` 零 Bevy 依赖；Bevy 类型停留在 `pureengine` 层，不进入契约类型（T-01/T-02）。
3. **帧内独占与类型隔离**：`EngineCtx` 只在帧内以副本形式存在，`unsafe` 只集中于 `ctx.rs` / `bridge.rs`（其余 `#![deny(unsafe_code)]`）；VM 回调期 bridge 剥离 `ScriptHub` 访问，资源取出与切换强绑定 RAII `Drop` 守卫（T-08/T-09）。
4. **单 Pending 串行与控制旁路**：写/步进型跨帧操作串行完成、响应顺序等于请求顺序，同时提供 Phase 1 只读诊断与取消旁路（`operation.status`/`operation.cancel`），以及统一的异步 `op_id`/`accepted` 信封（T-10 / ADR-0005）。`[旁路与 accepted/op_id 已落地；七阶段管线替换与双前端完整契约仍为目标态→见 docs/status.md]`
5. **补丁与整体替换语义**：结构体/Map 新建以默认值为底、更新以现值为底，只写出现字段；`List`/`Set` 冻结为整体替换（MergePatch-PureEngine，T-14 / ADR-0003）。`[已落地；细则见 docs/reflect-json.md]`
6. **实体引用带代数**:
   `<index>v<generation>`，过期即 `STALE_ENTITY`，禁止静默重定向（T-16）。
7. **类型分类与扩展组件可见性**：Resource > Message > Component 判定，资源/消息不得冒充组件；使用显式 `INTERNAL_COMPONENTS` 代替包前缀隐藏，使 `PureCollider2d` 等公开扩展组件可见（T-17 / ADR-0006）。
8. **脚本沙箱与最小权限**：`script.*` 生命周期变更能力由控制面独占；脚本 Origin 受六标签权限、`path_guard` 输出路径域防提权黑名单（禁写 `project.toml`、`AGENTS.md`、`scripts/`、`tests/`、`assets/`）与 `[limits]` 会话配额约束；`vm_busy` 时禁止重入 `ScriptHub`（T-29 / ADR-0006）。`[权限矩阵/path_guard/[limits]/ControlPlaneOnly 已落地；ADR-0007 B′ 归属授权仍按 R3 过渡暂免→见 docs/status.md]`
9. **错误可行动**：参数错误带字段路径，未知字段/名称带候选；禁止输出 `$asset` 占位或把失败伪装成成功（T-05 / ADR-0003）。
10. **线协议纯净**：stdio 只写协议行；日志不得污染 stdout（见 cli-and-mcp §6）。


## 5. 开发模块前：最优解检查关口（模块级，非每次任务）

**触发时机**：开始开发某个**模块或子系统**前（例如首次实现
`caps/script`、`reflect_json`、RPC Pump、某语言宿主），做一次检查。
同一模块的后续小改、补测试、修类型错误**不重复触发**。

### 5.1 检查什么

只回答四件事，各一两句话即可，不写长文：

1. **假设是否仍成立**：文档前提（规模、平台、上游 API、威胁模型）是否已变？
2. **有无更简单/更稳的路**：是否可用更少概念、更成熟的库、或删一层抽象达到同目标？
3. **证据**：现方案的已知弊端在本次模块里是否会放大（查对应 T-xx 条目的推翻信号）？
4. **结论**：`沿用` / `小改（L0/L1）` / `提案（L2/L3/L4，先讨论）` 三选一，并给最关键的一条理由。
   （分级以 [evolution.md](docs/evolution.md) §3 的 L0–L4 为准；本文件其余处提 L2/L3 时默认含 L4。）

### 5.2 结论处理

- **沿用**：直接开工；在任务回报里用一句话留痕，无需提案。
- **小改（L0/L1，不改公开契约）**：说明改什么、为什么值得，随本轮实现；
- **提案（L2 破坏契约 / L3 换模型或 L4 整体推翻）**：先按 [docs/evolution.md](docs/evolution.md) 第 4 节模板
  给用户简短提案并等待确认，确认前不改契约、不切换模型。

> 提醒：无新证据时不要为了“提更优解”而提。 凭感觉的替代方案是噪声；“已检查，无更优解”也是合格结论。


## 6. 开发流程检查表

改任何代码前逐项完成：

1. **读图**：按第 2–3 节只读命中的文档与对应代码文件，不要全仓漫游。
2. **模块级最优解检查**（见第 5 节）：仅当本次是该模块的首次开发/实质改造时执行；
   同一模块的后续小改跳过。
3. **定级**：本次改动属 L0–L4（见 evolution §3 判定表）；
   L2+ 先提案，过渡窗口与回滚义务按 evolution §3/§7。
4. **实现**：改动落在路由表的主代码落点；
   禁止在邻近模块顺手“优化”无关逻辑。
5. **同步文档**：契约/行为变化时，同步更新对应规格
   及 [tradeoffs.md](docs/tradeoffs.md) 条目（见第 8 节映射表）；
   纯内部重构不改变行为时不机械改文。
6. **验证**：按下方验证矩阵选跑命令；
   保留真实失败输出，不以“另一个包也挂”跳过所属包测试。
7. **反假绿**（两型）：回归型变更须在改动前代码上真实 FAIL（编译失败不算）；
   新增契约型以 `UNSUPPORTED` 桩或契约测试红灯为前态，并明示例外理由。改后全绿。
8. **记录**：回报中写清实际跑完的命令与结果，
   未跑项显式声明；发现的新教训按技能流程沉淀（见第 9 节）。

## 7. 验证矩阵（按改动范围选跑）

```bash
cargo fmt --check && cargo check --workspace --all-targets && cargo clippy --workspace --all-targets
cargo test -p pure_spec                         # 契约改动时
cargo test -p pureengine --lib
cargo test -p pureengine --test frame_loop -- --ignored --test-threads=1  # GPU 环境时
```

文档-only 改动：校验链接与围栏即可，命令必须真实可跑。

## 8. 改动 → 同步更新映射

分两档：**必刷**（契约面，漏刷即视为未完成）与**条件刷**（计数/证据类，仅在事实变化时刷新，禁止手抄复制）。

| 代码改动 | 同步更新（必刷） | 条件刷（事实变化时） |
|---|---|
| `crates/pure_spec/` 契约、错误码、RPC 类型 | `docs/capabilities.md`、`docs/technical/capability-spec.md`、`docs/technical/protocols.md` | `docs/status.md` 现行表（只引生成输出，禁手抄计数） |
| `crates/pureengine/src/engine.rs` / `ctx.rs` / `rpc.rs` | `docs/architecture.md`、`docs/technical/module-design.md` §3–§4，关键取舍记入 `docs/tradeoffs.md` | — |
| `reflect_json.rs` / `caps/components.rs` / `type_index.rs` | `docs/reflect-json.md`、台账 T-12/T-13/T-17 | — |
| `caps/world.rs` 等能力组 | `docs/technical/capability-spec.md` 对应条目 + `docs/capabilities.md` 状态 | 生成物 fixture（`pure types` 产物逐字节一致门禁） |
| `script.rs` / `bridge.rs` / `events.rs` | `docs/scripting.md`、`docs/technical/module-design.md` §5 | examples 模板（行为变化时） |
| `project.rs`（清单/权限） | `docs/project-format.md` | `pure init` 模板往返测试 |
| 宿主 crate（Lua/JS） | `docs/scripting.md` 对应语言章节 | 六示例 `check/test` |
| CLI crate | `docs/cli-and-mcp.md`、`docs/technical/protocols.md` | CI 工作流冻结命令同步（命令只在一处定义） |
| 任何推翻既有设计的改动 | 新 ADR 或修订 ADR + `docs/tradeoffs.md` 条目状态 + `docs/evolution.md` 流程 | 本文件路由表（落点变化时） |

## 9. 本仓库的自维持协议（agents-map）

本仓库由 **agents-map** 技能维护约束体系。
进入实质开发时，Harness 会通过确定性探针
`bash .agents/skills/agents-map/scripts/agents_map_tools.sh pulse`
自动感知阶段并给出动作：

- `SILENT`：无动作，立即静默结束，不汇报检测；
- `AUTO`：只读探针指定的 `read_ref` 并最小执行，
  收尾用 1–2 行附报，不喧宾夺主；
- `PROPOSE`：带证据的提案交给用户确认，
  严禁擅自移动代码、改 CI 或扩策略。

关键规则：反假绿（新守卫对违规样本须真实 FAIL）、修一处查兄弟
（`git grep` 同类）、证据绑定 commit/现象不编造；返工/纠错按技能流程
沉淀到 `LESSONS.md`，同类 ≥3 日期再晋升规范。无该类文件时不要提前铺设。

职责边界（RACI 微表）：

| 事项 | 人工（Agent/维护者） | agents-map 探针 | 用户 |
|---|---|---|---|
| §5 关口、§6 流程、§8 同步 | 负责执行并留痕 | 只读检查与告警 | — |
| 代码/契约/CI 改动 | 执行（经定级关口） | 禁止自动改 | L2+ 须确认 |
| LESSONS 草稿追加 | 可追加 | 可追加草稿 | 晋升规范须确认 |
| 探针 SILENT | 回报中留一行结论 | 静默无动作 | — |

探针脚本缺失或不可用时，按 §2–§8 人工流程回退，不得跳过同步与验证。

## 10. 约定速记

- **语言**：注释与文档以中文为主，标识符与字符串以代码和既有风格为准；
- **不变量优先**：先用类型/边界表达约束，再用测试守卫，最后才是注释；
- **错误即契约**：新增分支失败时优先归类到既有错误码并给出行动提示；
- **提交说明**：写清实际跑完的命令、结果与未跑项（当前非 git 仓库亦适用为任务记录）；
- **禁止事项**：绕过 Capability 私加前端命令、在 `pure_spec` 引入 Bevy 依赖、
  把 Pending 并行化或改变补丁语义而不走 L2+ 评审、
  把草稿行为写成“已验证”。
