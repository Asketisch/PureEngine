# 游戏数据管理、高保真现场恢复与确定性回放规范（ADR-0009）

> 架构决策结论见 [ADR-0009](adr/0009-game-data-management-and-deterministic-replay.md)，实现验证证据以 [status.md](status.md) 单表为准。

## 1. 设计目标与边界

本子系统将 PureEngine 的**运行期内存数据治理、持久化存档存储、高保真现场快照/恢复、确定性录制/回放/Seek** 以及 **自动化测试与故障复现定位** 统一在同一套机器可读契约之下：

- 保证“任意时间点捕获的数据 → 跨进程或进程内恢复 → 继续模拟”与原执行保持 V0 规范状态一致；
- 保证内存黑匣子与持久化存储均有硬配额、内容寻址去重与崩溃截断容错；
- 保证测试失败、脚本异常或引擎 `world_tainted` 均可一键产出单文件故障现场包，并精确定位首次分叉帧与差异字段。

## 2. 内存四域治理模型

| 域 | 组成 | 进入 Checkpoint | 参与 `state_hash` | 预算字段 |
|---|---|---:|---:|---|
| **D1 权威模拟态** | 非 `EngineOwned`/非资源实体与全精度反射组件、`ScriptComponents`、`PureEntityKey`、`RuntimeAssets` 配方表与计数器、`GameDataStore`、可恢复全局资源（`ClearColor`、`GlobalAmbientLight` 等）、模拟时钟（`sim_step`/`world_rev`/`Time<Virtual>`/`Time<Fixed>`）、`ButtonInput` 保持态、`DeterministicRngRes`、A/B 实验赋值快照 | 是 | 是 | `max_entities`、`max_runtime_assets`、`max_runtime_asset_bytes`、`max_data_store_bytes` |
| **D2 脚本桥接态** | 推荐写入 `GameDataStore` + `PureEntityKey`；兼容脚本通过 `engine.on_snapshot(fn)` / `engine.on("restore", fn)` 托管的纯 JSON 闭包态 | 是 | 是 | 计入 `max_data_store_bytes` |
| **D3 派生与瞬态** | `GlobalTransform`、UI Layout、`EventQueue`、`Pending`、渲染目标 | 否 | 否 | 引擎/Bevy 内部 |
| **D4 控制与诊断态** | `EngineOwned`、`session_id`、墙钟 `fps`/`last_dt`、`LogBuffer`、`CallStats`、折叠 `ScriptError`、`CheckpointRing`、`ReplayController` | 否（故障导出为旁路 `diagnostics.json`） | 否 | `max_checkpoint_slots`、`max_checkpoint_bytes`、`max_replay_journal_events` |

### 2.1 双轨脚本状态约定

1. **首选轨（数据驱动）**：业务变量存入 `engine.data.set({ namespace, key, value })`，关键实体附带 `PureEntityKey` 组件，恢复后逻辑键恒定不变。
2. **兼容轨（闭包钩子）**：
   - 采集：`engine.on_snapshot(() => ({ score, playerKey }))` — 同步执行，受 `timeout_ms` 约束，必须返回可序列化纯 JSON（不可序列化值报 `SCRIPT_ERROR`）；
   - 恢复：`engine.on("restore", ({ state, entity_map, sim_step, reason }) => { ... })` — 现场提交完毕后按脚本 ID 字典序投递，可通过 `entity_map[oldId]` 重绑定缓存实体 ID。

## 3. 核心数据格式

### 3.1 `CheckpointV1`（`pureengine.checkpoint` v1）

- 顶级字段：`format`（`"pureengine.checkpoint"`）、`version`（`1`）、`sim_step`、`frame`、`world_rev`、`clock`、`input`、`runtime_assets`、`entities`、`resources`、`data_store`、`rng_streams`、`script_states`、`experiments`、`warnings`、`hashes`。
- 所有浮点数使用 `Codec::new_exact` 无损输出；`hashes` 包含 `combined` 及 8 个分域 SHA-256（`ecs` / `resources` / `runtime_assets` / `data_store` / `rng` / `input` / `clock` / `scripts`），便于快速定位分叉发生在哪个子域。
- 兼容矩阵：同主版本全支持；`format` 不符或更高主版本拒绝并回 `UNSUPPORTED`（details `{ reason: "checkpoint_version", found }`）。

### 3.2 `JournalFrame`（`journal.jsonl` 逐行格式）

每模拟帧/运行帧追加一行规范 JSON：
`{ frame, sim_step, dt_nanos, elapsed_nanos, paused, stepping, external_ops, window_inputs, state_hash? }`。

- `external_ops` 仅记录外部 Origin（`Rpc`/`Cli`）成功落盘的非只读确定性能力调用；脚本内部调用由脚本确定性重算产生，不重复记录。
- `window_inputs` 记录真实窗口输入；若本帧已由 `input.*` 外部能力注入对应输入，Phase 3 捕获阶段按计数抵消跳过，避免双重录制。
- 读取 `journal.jsonl` 时若最后一行因进程强杀截断不完整，自动安全丢弃末行并在加载结果置 `truncated_tail = true`。

### 3.3 分层目录包与单文件包

- **目录包**（`.pure/replays/<replay_id>/`）：
  - `manifest.json`：版本、引擎/Bevy 版本、项目脚本/资产 SHA-256 清单、初始关键帧哈希、关键帧索引表 `keyframes`、实验快照与故障标志；
  - `blobs/sha256/<ab>/<hash>.json`：内容寻址去重的 `CheckpointV1`（临时文件写后原子重命名）；
  - `journal.jsonl`：流式追加帧日志；
  - `diagnostics.json`：可选旁路诊断附录（日志、脚本错误、调用统计、`world_tainted`、失败原因）。
- **单文件包**（`*.purereplay.json`）：
  - 格式 `pureengine.replay_bundle` v1，内联 `manifest`、`blobs`、`journal`、`diagnostics` 与顶层 `integrity_sha256`（对主体规范 JSON 计算），供 CI 产物上传与跨机定位。

## 4. Capability 契约总览

### 4.1 `data.*`（World Data Plane）

| Capability | 说明 | Danger | 权限 | 执行 |
|---|---|---|---|---|
| `data.get` | 读取托管数据区键值或整命名空间 | ReadOnly | 免标签 | sync |
| `data.set` | 写入托管数据区键（受 `max_data_store_bytes` 约束） | Mutating | 免标签 | sync |
| `data.delete` | 删除托管数据区键或命名空间 | Mutating | 免标签 | sync |
| `data.list` | 列出命名空间、键及字节配额占用 | ReadOnly | 免标签 | sync |
| `data.save` | 将托管数据区原子保存至 `.pure/data/<slot>.json` | Mutating | `fs.write` | sync |
| `data.load` | 从 `.pure/data/<slot>.json` 加载托管数据区 | Mutating | `fs.read` | sync |
| `data.rng_seed` | 初始化或重置命名确定性随机流种子 | Mutating | 免标签 | sync |
| `data.rng_next` | 推进命名确定性随机流并返回 `u64` / `f64` / 范围整数 / 布尔值 | Mutating | 免标签 | sync |

### 4.2 `state.*`（权威现场检查点与差异分析）

| Capability | 说明 | Danger | 权限/平面 | 执行 |
|---|---|---|---|---|
| `state.hash` | 计算权威模拟态规范哈希（分域 + 汇总；Phase 1 控制旁路） | ReadOnly | 免标签 | sync |
| `state.checkpoints` | 列出内存检查点环槽位、配额与覆盖步进窗口（Phase 1 控制旁路） | ReadOnly | 免标签 | sync |
| `state.checkpoint` | 捕获完整 `CheckpointV1` 存入内存环，可选固定书签或落盘 `.pure/replays/` / `.pure/saves/` | Mutating | `control_plane_only` | sync |
| `state.restore` | 两阶段原子恢复现场（支持内存 `slot_id`、文件路径或内联 JSON），返回 `entity_map` 与恢复报告 | Destructive | `control_plane_only` | sync |
| `state.diff` | 对比两个检查点（或当前现场与指定检查点），输出实体/组件/字段路径及数据区差异 | ReadOnly | 免标签 | sync |

### 4.3 `replay.*`（Engine Runtime Control）

| Capability | 说明 | Danger | 权限/平面 | 执行 |
|---|---|---|---|---|
| `replay.status` | 查询录制/回放/黑匣子状态、当前步、内存占用与分叉信息（Phase 1 控制旁路） | ReadOnly | 免标签 | sync |
| `replay.start` | 开始录制，捕获首帧关键帧并按周期记录关键帧与逐帧日志 | Mutating | `control_plane_only` | sync |
| `replay.stop` | 停止录制，落盘尾帧关键帧与最终 `manifest.json` | Mutating | `control_plane_only` | sync |
| `replay.load` | 加载录制目录包或单文件 `.purereplay.json`，校验完整性与脚本/资产指纹 | Mutating | `control_plane_only` | sync |
| `replay.play` | 确定性重放至结束或指定 `until_step`，可选开启每关键帧哈希校验与分叉定格 | Mutating | `control_plane_only` | async（`Pending::Replay`） |
| `replay.seek` | 时间轴跳转到指定 `sim_step`（恢复最近关键帧 `K <= T` + 重放 `T - K` 步并暂停于稳定点） | Mutating | `control_plane_only` | async（`Pending::Replay`） |
| `replay.arm_recorder` | 启停低开销内存环形黑匣子（Flight Recorder） | Mutating | `control_plane_only` | sync |
| `replay.dump_incident` | 一键导出当前故障现场包（最近关键帧 + 窗口日志 + 崩溃现场 + 旁路诊断）为目录或单文件 `.purereplay.json` | Mutating | `control_plane_only` | sync |

## 5. CLI、自动化测试与 MCP 闭环

- `pure replay inspect <path>`：离线静态校验完整性、脚本/资产指纹漂移、关键帧表与故障诊断；
- `pure replay run <path> [--mode no_render|headless|windowed] [--until-step N] [--verify] [--screenshot-at STEP:OUT]`：确定性重放与分叉回归断言；
- `pure replay diff <path_a> <path_b> [--step N]`：离线/现场比对两个录制或检查点，输出首个分叉帧与字段级 Diff；
- `pure replay restore <path> [--step N] [--mode ...]`：恢复至目标现场并停留在稳定点；
- `pure replay pack <dir> --out <file.purereplay.json>` / `pure replay unpack <file> --out <dir>`：目录包与单文件包无损互转；
- `pure test --record-on-fail`：失败时自动保存故障现场包至 `.pure/replays/failures/` 并输出复现命令；
- `pure test --replay <path>` / `pure test --from-checkpoint <path>`：黄金回放回归测试与快照基线快速测试；
- MCP 离线工具：`replay_inspect`、`replay_diff`（其余运行期能力经既有 `pure_call` 统一调用）。
