# ADR-0009：统一游戏数据管理、高保真现场恢复与确定性回放架构

- 状态：已接受（2026-12-25，L2/L3 增量架构扩充；Phase 1–3 按序落地，实现证据回填至 [status.md](../status.md)）
- 日期：2026-12-25
- 关联：[ADR-0002](0002-single-capability-registry.md)（三平面分离）、[ADR-0003](0003-reflection-json-and-script-components.md)（反射 JSON 与快照）、[ADR-0005](0005-agent-verification.md)（七阶段受控帧管线与 V0 确定性口径）、[ADR-0006](0006-security-boundaries-and-extension-layers.md)（路径域、配额与三层扩展）、[ADR-0007](0007-trust-boundaries-and-script-authorization.md)（信任边界与按脚本授权）；T-44…T-47
- 分级：L2/L3（增量新增跨 crate 数据管理与回放子系统，不破坏既定 `world.*`/`scene.*` 契约；经 L2 正式登记扩展 `.pure/` 受控输出域至 `.pure/data/` 与 `.pure/replays/`，并向后兼容扩展 `[limits]` 内存配额）
- 取代/修订：无破坏性取代；显式履行 [reflect-json.md](../reflect-json.md) §13.3 冻结的快照全精度规范，并关闭 [roadmap.md](../roadmap.md) §8 第 9 项「通用持久化原语」的架构空白

## 背景

PureEngine 已具备七阶段受控帧管线（ADR-0005）与面向 Agent 迭代的轻量快照（`scene.snapshot` / `scene.restore`），但在面向**游戏回放、根据数据完整恢复游戏现场、自动化测试闭环与故障定位复现**时，现有模型暴露出 6 类结构性缺口：

1. **脚本 VM 闭包状态游离于数据层**：Lua/JS 脚本常在顶层闭包中保存玩法状态（如 `let score = 0`）和缓存实体 ID；仅恢复 ECS 会导致脚本闭包与世界脱节或持有过期 ID。
2. **快照浮点精度被展示层截断**：`reflect_json::trim` 将全部 `f32`/`f64` 四舍五入至 6 位小数，连快照导出亦受影响，多次往返会产生累积漂移。
3. **程序化 `runtime:` 资产不可跨进程恢复**：`RuntimeAssets` 仅存进程内 `UntypedHandle` 与字节估算，未保存构造配方（`CreateMeshParams`/`CreateTextureParams`/`CreateMaterial*Params`），导致快照中的 `runtime:mesh/1` 跨进程恢复直接 `NOT_FOUND`。
4. **全局运行态与随机源缺失**：`scene.snapshot` 未涵盖关键全局资源（如 `ClearColor`、`GlobalAmbientLight`）、精确模拟时钟（`sim_step`/`elapsed`/`fixed_delta`/`time_scale`）、输入按住态（`ButtonInput`）、确定性伪随机源与 A/B 实验赋值状态。
5. **非反射行为挂件在恢复后失灵**：`ui.button` 为每个按钮实体挂载独立的 Rust 闭包 Observer（`On<Activate>`），从快照重建 `Button` 组件时 Observer 丢失导致 `ui.click` 失效。
6. **缺少受内存预算约束的黑匣子与抗崩溃录制存储**：缺乏有界的内存检查点环与追加式输入日志格式，自动化测试失败或脚本崩溃后难以一键还原故障现场并定位首次状态分叉帧。

## 决策

### 1. 四层内存态数据治理模型

将引擎运行期内存中的全部状态严格划分为 4 个不相交的域，明确归属、哈希边界、内存预算与恢复语义（细则见 [data-and-replay.md](../data-and-replay.md)）：

- **D1 权威模拟态（Authoritative Simulation State）**：全部非 `EngineOwned`/非资源实体及其全精度可反射组件、`ScriptComponents`、公开逻辑锚点组件 `PureEntityKey`、`RuntimeAssets` 配方表与计数器、托管结构化数据区 `GameDataStore`、可恢复全局资源白名单、精确模拟时钟、`ButtonInput` 保持态、引擎托管确定性伪随机源 `DeterministicRngRes`、A/B 实验冻结赋值快照。全部进入全精度 `CheckpointV1` 与规范 SHA-256 `StateHashBreakdown`。
- **D2 脚本桥接态（Script Bridged State，双轨严谨模型）**：
  - 首选轨：脚本将业务数据存入 `engine.data.*` 或 ECS 组件，使用 `PureEntityKey` 或 `Name` 稳定寻址；
  - 兼容轨：脚本可注册可选的 `engine.on_snapshot(fn)`（同步返回纯 JSON，受回调超时保护）与 `engine.on("restore", fn)`（恢复后按脚本 ID 字典序投递 `{ state, entity_map, sim_step, reason }`）；严格校验模式报告未接入钩子的已加载脚本告警。
- **D3 派生与瞬态缓存（Derived / Transient）**：`GlobalTransform`、UI Layout、`EventQueue`、`Pending`、GPU 渲染目标；不落盘，恢复后通过受控传播重算。
- **D4 控制与诊断态（Control & Diagnostics）**：`EngineOwned` 实体（如模拟器 HUD）、`session_id`、墙钟 `fps`/`last_dt`、`LogBuffer`、`CallStats`、折叠 `ScriptError`、内存检查点环 `CheckpointRing` 与 `ReplayController`；严禁污染权威态哈希，仅在导出故障现场包时作为旁路 `diagnostics.json` 附带保存。

### 2. 运行态高保真恢复根治措施

1. **展示精度与快照全精度分离**：`reflect_json::Codec` 支持 `PrecisionMode::Display`（保留 6 位用于人眼读取）与 `PrecisionMode::Exact`（无损保留 `f32`/`f64`，供 `CheckpointV1`/`state.hash`/`scene.snapshot` 使用）。
2. **`RuntimeAssets` 确定性配方重建**：记录每个 `runtime:<kind>/<n>` 资产的 `AssetRecipe` 与类别计数器；恢复时按拓扑顺序（先 `texture`/`mesh`，后 `material2d`/`material3d`）以原键精确重建并恢复计数器。
3. **`ui.button` 迁移为引擎级全局 Observer**：移除逐实体闭包 `entity.observe(...)`，改为在引擎初始化时注册全局 `On<Activate>` 观察者（过滤 `With<Button>`），任何从快照恢复的 `Button` 实体自动具备点击响应。
4. **两阶段原子现场恢复**：阶段 1 对版本、完整性、资产配方、组件反射构造、父子无环、实体引用重映射与配额执行全量零副作用预检；全部通过后进入阶段 2 原子提交，清理旧实体/旧运行时资产、两遍重建并刷新 `GlobalTransform`、触发脚本 `restore` 钩子。
5. **引擎托管确定性伪随机源**：在 `pure_spec` 实现零外部依赖、跨平台逐位一致的 SplitMix64 + Xoshiro256++ 多命名流随机源（`data.rng_seed`/`data.rng_next`），其完整内部状态进入 `CheckpointV1` 与 `state_hash`。

### 3. 内存检查点环（`CheckpointRing`）与无断链淘汰

- 内存检查点以规范 JSON 的 SHA-256 作为内容寻址键（`Arc<CheckpointBlob>`）共享去重；
- 受 `[limits]` 两个硬上限共同约束：`max_checkpoint_slots`（默认 16）与 `max_checkpoint_bytes`（默认 64 MiB），同时托管数据区受 `max_data_store_bytes`（默认 16 MiB）、内存日志环受 `max_replay_journal_events`（默认 100,000）约束；
- 区分滚动关键帧（Rolling）与固定书签（Pinned）；滚动淘汰最旧关键帧时同步裁剪早于新窗口起点的内存 `JournalFrame`，确保留存窗口始终保持“基准关键帧 + 连续后续输入流”的完整可回放不变量。

### 4. 分层可读存储格式与受控路径域（L2 扩展）

- 正式在 `path_guard` 的 `.pure/` 根下扩展两个受控输出子域：`.pure/data/`（托管游戏数据槽位）与 `.pure/replays/`（录制与故障现场包）。防提权硬黑名单保持不变，严禁写入 `project.toml`、`AGENTS.md`、`scripts/`、`tests/`、`assets/`。
- 运行中目录包（`.pure/replays/<id>/`）：`manifest.json` + 内容寻址 `blobs/sha256/<ab>/<hash>.json`（临时文件 + 原子重命名）+ 流式追加 `journal.jsonl`（读取时对进程强杀产生的截断残行安全容错并记录告警）+ 可选 `diagnostics.json`。
- 单文件自包含故障现场包（`*.purereplay.json`）：零新增第三方压缩/归档依赖，内联清单、去重快照池、输入日志、诊断附录与顶层 `integrity_sha256`，支持 `pack`/`unpack` 无损互转，便于 CI artifact 归档、跨机复现与 Agent 直接 diff。

### 5. 七阶段管线录制/回放挂钩与分叉定位

- **外部输入边界去重**：仅录制外部驱动源（① 真实窗口原生输入；② `Rpc`/`Cli` 等外部 Origin 发起的状态变更 Capability），不重复录制脚本内部调用；通过本帧 `input.*` 注入计数抵消机制彻底防止 `input.*` 既录为外部指令又被 `EventTaps` 当作窗口输入重复录制。
- **任意帧 Seek**：在关键帧索引中二分查找最大 `K <= target_step`，原子恢复 `K` 并按录制时的精确 `dt_nanos`、外部指令与窗口输入确定性重放 `K+1..=target_step`，停在 `target_step` 的 Phase 6 稳定点。
- **首次分叉检测与字段级 Diff**：在带 `state_hash` 的帧比对分域哈希；一旦失配即刻报告 `first_divergence_step`、分叉子域与实体/组件/数据区字段路径 Diff，并支持 `pause_on_divergence` 定格现场。
- **自动化测试适配**：`pure test --record-on-fail` 在测试失败时自动落盘故障现场包并输出一键复现命令；`pure test --replay` 支持黄金回放回归；`pure test --from-checkpoint` 支持从指定前置现场快照启动测试；MCP 新增离线只读工具 `replay_inspect` 与 `replay_diff`。

### 6. 三平面与权限归属（ADR-0002 / ADR-0006 / ADR-0007 对齐）

- **Project Control Plane**：`pure replay {inspect, run, diff, restore, pack, unpack}`、`pure test` 扩展开关及 MCP 离线工具 `replay_inspect`/`replay_diff`。
- **World Data Plane**：`data.get/set/delete/list/save/load/rng_seed/rng_next`（持久化 `save`/`load` 分别挂 `fs.write`/`fs.read` 权限）、`state.hash/diff/checkpoints`（只读免标签）。
- **Engine Runtime Control（`control_plane_only`）**：`state.checkpoint`、`state.restore`、`replay.start/stop/load/play/seek/arm_recorder/dump_incident`（`replay.status`、`state.hash`、`state.checkpoints` 纳入 Phase 1 控制旁路，不随单 Pending 饥饿）。

## 后果与取舍

### 收益

- 将游戏内存态、持久化存档、关键帧快照、回放日志与故障现场收敛到同一套数据模型与契约中；
- 根除浮点截断、程序化资产丢失、UI 按钮观察者失灵、脚本闭包脱节等现场还原硬伤；
- 内存环与磁盘均受显式配额和内容寻址去重管控，抗崩溃且对 Agent/人类均具备文本可读性与字段级 Diff 定位能力；
- 自动化测试失败即自动产出可跨机 100% 复现的故障现场包，缩短回归定位链路。

### 代价

- `pure_spec` 与 `pureengine` 新增三个能力分组及对应生成物（`api.json` / `.d.ts` / `.lua` / `llms.txt`）体积增长；
- 开启高频关键帧录制会带来周期性全精度反射序列化 CPU 与内存开销（由 `keyframe_interval` 与 `[limits]` 双硬顶调优）；
- 确定性仍限定于“同二进制 + 同平台 + 受控随机源与时间”（延续 ADR-0005 R1 边界），脚本直接调用 `Date.now()`/`Math.random()` 会触发可检测的分叉告警而非被静默拦截。

## 演进与推翻信号

- 若大型场景下 JSON 全精度序列化成为帧率瓶颈（实测单次 Checkpoint 耗时持续 > 20ms 且成为录制主开销），在不改 `CheckpointV1` 逻辑契约的前提下，为高频热点组件增加二进制编码/增量块（Delta Checkpoint）或压缩传输层；
- 若单文件 `.purereplay.json` 体积在真实项目中持续超过 50 MiB 影响 CI 传输，新增可选 zstd/gzip 压缩外壳，保持内部规范结构不变；
- 若未来需要强制拦截脚本原生 `Math.random`/`Date.now`，通过独立的沙箱严格确定性开关另行立项评审。
