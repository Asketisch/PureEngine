# 线协议与数据格式

## 1. JSON-RPC（stdio，每行一个对象）

### 1.1 请求

```json
{"jsonrpc":"2.0","id":1,"method":"world.spawn","params":{"components":{"Camera2d":{}}}}
```

| 字段 | 必填 | 类型 | 规则 |
|---|---|---|---|
| `jsonrpc` | 否（缺省按 2.0） | string | 忽略版本值，不校验 |
| `id` | 否 | number(int64) 或 string | 缺失 = 通知；只能是整数或字符串，其他类型解析失败 |
| `method` | 是 | string | 见映射表 |
| `params` | 否 | 任意 JSON | 缺失视为 `null` |

### 1.2 方法映射

| method | 目标能力 | params 形态 |
|---|---|---|
| `capabilities` | `system.capabilities` | 同目标参数 |
| `describe` | `system.describe` | 同上 |
| `schema` | `system.schema` | 同上 |
| `ping` | `system.ping` | 同上 |
| `call` | `params.capability` 指定 | `params.params` 原样转发，缺失为 null |
| 其他 | 方法名本身即能力名 | 整个 `params` 即参数 |

未知能力名返回 `UNKNOWN_CAPABILITY` 且附建议列表。

### 1.3 响应

成功：`{"jsonrpc":"2.0","id":<原样>,"result":<值>}`，无 error 字段。
失败：`{"jsonrpc":"2.0","id":<原样>,"error":{"code":<int>,"message":"<code_label>: <消息>","data":<EngineError JSON>}}`。

通知不产生响应（见 capability-spec 第 9 节的边界说明）。协议解析错误 `id` 为 null，与请求一同排队，以保持先前 Pending 的响应顺序。

### 1.4 时序、异步双契约与控制旁路

```text
client                    engine(frame)
  |  req A (step)            |
  |------------------------->| serve → Pending(Step, op_id=op-<sid>-1)
  |  req B (system.ping)     |   控制旁路：Phase 1 立即响应（不排队）
  |<-------------------------| reply B
  |  req C (world.query)     |   常规业务：queued in FIFO inbox
  |------------------------->|
  |                          | Phase 6 结算 → reply A(time.info + session_id/world_rev) → serve C → reply C
  |<-------------------------|
```

双阶段契约规范（[ADR-0002](../adr/0002-single-capability-registry.md)、[ADR-0005](../adr/0005-agent-verification.md)）：

- 异步能力在契约中声明 `accepted` Schema（受理信封）与 `result` Schema（终态结果），字段名以 [ADR-0002 冻结表](../adr/0002-single-capability-registry.md#线协议冻结表2026-12-16-增补step2) 为准，不再退化为裸 `Value`；
- 统一信封 `{op_id, capability, status}`，`status ∈ accepted|running|succeeded|failed|timed_out|cancelled`；`op_id` 格式 `op-<session_id>-<seq>`。受理占位 `status:"pending"` 已废弃。终态结果内嵌信封 `result` 并回带同一 `op_id`；
- RPC/MCP 通道对写/步进 Pending 等待终态响应；脚本与直连调用获得受理信封，并在 Phase 6 接收统一 `operation_completed`（及领域专用事件）或通过控制旁路 `operation.status`/`operation.cancel` 观测与中止（可见范围见 ADR-0007 §4）；通知调用 async 能力只登记 `op_id` 并投递终态事件，不回协议行；
- `system.ping`、`app.info`、`app.stats`、`log.tail`/`log.errors`、`operation.status`、`operation.cancel` 在 Phase 1 走控制面旁路立即处理，不等待阻塞队列。

## 2. Schema 文档（`system.schema` 输出）

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "schema_version": 1,
  "title": "PureEngine capability registry",
  "capabilities": [ CapabilitySpec… ],
  "groups": { "world": ["world.clear", "world.count", …] },
  "errors": [ {"code":"INVALID_PARAMS","json_rpc":-32602,"doc":"…"}, … ]
}
```

`CapabilitySpec` 包含 `execution`（`sync` | `async`）、`params` Schema（`()` 能力省略）、`accepted` Schema（仅 `async` 能力）、`result` Schema（终态结果）、`contract_tier`（核心稳定面 vs 底座随动面）以及 `behavior` 元数据（原子性、副作用、重试性）。

## 3. 场景快照格式（`pureengine.snapshot` v1）

见 [capability-spec.md](capability-spec.md) 第 10 节。补充约束（含 [ADR-0003](../adr/0003-reflection-json-and-script-components.md) 修订目标）：

- `format` 写出 `pureengine.snapshot`，`version` 写出 1。**兼容矩阵（Step4 冻结）**：同主版本（v1 快照由 v1 引擎恢复）全支持；`format` 不符或主版本更高 → `UNSUPPORTED`（details `{reason:"snapshot_version", found:<n>}`）；主版本更低（未来 v2 出现时）须经显式迁移器，无迁移器即 `UNSUPPORTED`。v1 阶段不承诺跨大版本兼容，但矩阵本身是规范，禁止以「不承诺」代替判定表；
- `entities` 按生成顺序排列，恢复分两遍处理，因此父行可以出现在子行之后；**参与层级关系的空实体必须保留导出**；
- 实体 ID 是快照内临时键，不具跨恢复稳定性。**恢复时序消解**（与 codec 阶段 A 的衔接）：第一遍只建实体骨架并登记旧→新映射，组件内 `Entity` 字段在第一遍**不按活世界校验**（快照内键以占位符进入 `ResolvedValue`）；第二遍按映射回填并重写所有组件字段内的 `Entity` 引用，无法映射的外部引用在此步明确报错（`INVALID_PARAMS`，details.path 指向该字段）。外部活世界实体引用仅允许经显式参数白名单传入，禁止靠「同号活实体偶然命中」；
- 句柄值沿用 codec 输出（路径或 `runtime:` 键，禁止 `$asset` 占位）。运行时键跨进程恢复必然失效：快照顶层增 `warnings: string[]` 字段（无警告时省略），导出含运行时键时写入如 `"runtime handle runtime:mesh/1 is process-local and will not survive restore"`；恢复遇运行时键且资产缺失 → 整批失败并回 `NOT_FOUND`（details.path 指向该行字段），禁止静默以空句柄代替；
- 资源不入快照为格式局限，须在结果中以 `warnings` 明示（如 `"resources are not included in snapshot"`），恢复后依赖资源的场景（如 `ClearColor`）由调用方另行写入，禁止静默失真；
- 文件落盘为格式化 JSON（2 空格缩进），结尾不强制换行，写盘路径受输出域 `path_guard` 约束。

## 4. `project.toml` 线格式

权威定义见 [project-format.md](../project-format.md)。此处补充校验矩阵：

| 检查 | 时机 | 失败表现 |
|---|---|---|
| TOML 语法错误 | 解析 | `ProjectProblem{severity:error, path:"project.toml"}` + 行号提示 |
| 未知字段（各节 deny_unknown_fields） | 解析 | 同上 |
| 必填 `project.name/entry` 缺失 | 解析 | 同上 |
| 入口文件不存在/扩展名不支持/绝对路径 | `check` | error（附相对路径要求） |
| 权限标签未知 | `check` | warning（合法标签列表） |
| 时间数值范围 | `check` | 正有限的 `fixed_delta`/`max_delta` 和非负有限的 `time_scale` |

## 5. 脚本事件线格式

事件载荷均为 JSON 对象，由 Hub 在 Phase 3（输入/消息按订阅过滤）或 Phase 6（异步终态/卸载）投递给语言宿主：

| 事件 | 载荷字段 |
|---|---|
| `init` | `{}`（首次）或 `{"late": true, "reload": false}` |
| `reload`（规划） | `{"previous_ok": bool}` |
| `unload`（规划） | `{"reason": "reload" \| "unload"}` |
| `update` | `{"dt": f64, "elapsed": f64, "frame": u64}` |
| `screenshot` | 与 `ScreenshotInfo` 相同结构（含 `session_id`/`world_rev`） |
| `operation_completed`（规划） | `{"op_id": string, "capability": string, "status": string, "result"?: Value, "error"?: EngineError}` |
| `asset_loaded` / `asset_load_failed` | `{"op_id": string, "path": string, "asset_type": string, "error"?: EngineError}` |
| `scene_spawned` | `{"op_id": string, "path": string, "entity": string}` |
| `restore` | `{"state": Value, "entity_map": Record<string,string>, "sim_step": u64, "reason": string}`（按脚本 ID 字典序投递给订阅了 `restore` 的脚本） |
| `state_restored` | `{"sim_step": u64, "reason": string, "restored_entities": usize, "entity_map": Record<string,string>}` |
| `ui_click` | `{ "entity": "1v0" }` |
| `key_down` | `{"key": "KeyW", "logical": <值或展开后的字符>, "text"?: string, "repeat": bool}`；`logical` 对 Character 变体展开为字符串，其余变体保留反射 JSON |
| `key_up` | `{"key": "KeyW"}`（不带 text） |
| `mouse_move` | `{"x","y","dx","dy"}`，delta 缺失时为 0 |
| `mouse_down/up` | `{"button": <反射 JSON>}` |
| `wheel` | `{"x","y","unit"}` |
| `audio_started` / `audio_finished` | `{"entity","path","name"?}`（`no_render` 虚拟音频与常规模式一致，见 [ADR-0013](../adr/0013-visionless-playwright-headless-testing.md)） |
| 自定义玩法事件（`event.emit`） | 任意合法 JSON 载荷，同时写入 256 条 `EventHistory`（`event.recent` 可查，并可触发 `app.step_until`） |
| 原始消息名 | 按 `SubscribedEvents` 按需通过 `codec.to_json` 转换（如 `KeyboardInput` 全字段；录制/黑匣子激活期强制捕获四类输入消息） |

## 6. 错误线格式

```json
{
  "code": "INVALID_PARAMS",
  "message": "unknown field `transation` for `Transform`",
  "hint": "did you mean `translation`?",
  "details": { "path": "components.Transform", "fields": ["translation","rotation","scale"] }
}
```

`details.path` 的拼写规则：用 `.` 连接字段名，数组下标用 `[i]`；含泛型/前缀的组件名整段放入单引号段。例如 `snapshot.entities[2].components.Transform.translation`、`components.'MeshMaterial3d<StandardMaterial>'.color`、`components.'script:State'.phase`。

新增错误码（[ADR-0002 冻结表](../adr/0002-single-capability-registry.md#线协议冻结表2026-12-16-增补step2)）：`QUOTA_EXCEEDED`（details `{limit, used, requested, resource}`，`resource ∈ entities|runtime_assets|runtime_bytes|payload|data_store_bytes|checkpoint_slots|checkpoint_bytes`）。句柄不可命名统一回 `INVALID_STATE` + `details.reason="unnameable_handle"`。

失败优先级（全序，第一个命中的层决定错误码）：协议解码 → 权限（ADR-0007）→ `requires` 门禁 → 参数路径 → 实体存活 → 配额 → handler 内部。协议错误不带 `error.data`，能力错误必带完整错误体，以此区分同码层次（-32601/-32602）。

常见 details 键：

| 键 | 出现于 |
|---|---|
| `path` | 参数错误、反射错误、场景恢复逐行错误 |
| `schema` | 注册表参数解码失败 |
| `fields` | 未知结构体字段 |
| `suggestions` | 未知能力/类型名、歧义短名（唯一键名；废弃 `candidates` 别名，见 ADR-0002 冻结表） |
| `kind` / `value` | `not_found` 类错误 |
| `permission` | 权限拒绝 |
| `current` | `STALE_ENTITY` 且索引已被复用 |
| `language/event/fatal/line/column/source_line` | `SCRIPT_ERROR` |
| `os_error` | `IO` 错误 |
| `limit/used/requested/resource` | `QUOTA_EXCEEDED` |
| `reason` / `occluded_by` | 细分原因（`unnameable_handle`、`checkpoint_version`、`parent_cycle`、`hidden`/`offscreen`/`disabled`/`occluded` 等） |

## 7. 检查点、回放包与 Failure Trace Dossier 线格式（ADR-0009 / ADR-0013）

完整结构定义在 `crates/pure_spec/src/replay.rs`，规范见 [data-and-replay.md](../data-and-replay.md) §3：

- `CheckpointV1`（`pureengine.checkpoint` v1）：无损反射实体与组件（含 `PureSemantic`）、运行时资产配方与计数器、时钟、按键保持态、`GameDataStore`、确定性 RNG 流、脚本快照态、实验赋值与 8 分域+组合 SHA-256（实体 ID 与匿名实体均按规范序哈希，抗世代与分配序变化，`E-09`/`E-10`/`E-11` 已修复）；
- `JournalFrame`（`journal.jsonl`）：`{ frame, sim_step, dt_nanos, elapsed_nanos, paused, stepping, external_ops, window_inputs, state_hash? }`，支持截断末行容错；
- `ReplayBundleV1`（`pureengine.replay_bundle` v1，`*.purereplay.json`）：内联 `manifest`/`blobs`/`journal`/`diagnostics` 与顶层 `integrity_sha256`；
- `pureengine.trace.v1`（`.pure/traces/<slug>.trace.json`）：`pure test` Playwright Spec 用例失败时自动落盘的结构化 Failure Trace Dossier，含失败断言、最近 30 步动作时间线与 `delta_summary`、`semantic_yaml`、`visual_lint`、`text_view`、`recent_events`、`audio_history`、`script_errors` 及可选 `replay_path` / `shrink_command`；
- Phase 1 只读控制旁路扩展：`ping`、`system.ping`、`app.info`、`app.stats`、`log.tail`、`log.errors`、`operation.status`、`operation.cancel`、`state.hash`、`state.checkpoints`、`replay.status`、`render.viewport_summary`、`render.project`、`render.unproject`、`render.semantic_snapshot`、`render.text_view`、`render.semantic_diff`、`interact.locate`、`interact.hit_test`、`event.recent`、`audio.history`、`verify.list`、`verify.check` 均在 `Pending` 期间即时响应。
