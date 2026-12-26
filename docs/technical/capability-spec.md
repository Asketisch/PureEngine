# Capability 全量规格

本文档逐项定义全部已注册的 Capability，含 `audio`、`script`、`collision`、`ui` 组（数量以 `pure caps` 输出为准）。字段表直接对应源码参数/结果类型。

## 0. 通用约定

| 规则 | 说明 |
|---|---|
| 未知字段 | 自定义参数结构使用 `deny_unknown_fields`；标量错误经注册表解码为 `INVALID_PARAMS` 并附路径 |
| 无参数能力 | `()` 参数，接受 `null/{}/[]` |
| 异步结果 | `execution: async` 能力同时声明 `accepted`（受理信封，含 `op_id`）与 `result`（终态结果）Schema，字段名见 ADR-0002 冻结表；RPC/MCP 默认等待终态，直连/脚本返回受理信封并在 Phase 6 接收 `operation_completed`（见第 9 节） |
| 权限 | 仅 `Origin::Script` 检查 `permission` 与 `control_plane_only`；Host/Rpc/Cli 不查。脚本准入按 [ADR-0007](../adr/0007-trust-boundaries-and-script-authorization.md) §4 分三档：A 档只读能力免标签；B 档须授权；C 档为控制面独占。无标签的写能力以 ADR-0007 矩阵中标注「免标签」的条目为限 |
| 危险等级 | 注册表默认 `Mutating`；未显式设置者均为 Mutating |
| 实体引用 | 字符串 `"4v0"`/`"4"` 或数字索引，见 [reflect-json.md](../reflect-json.md) |
| 模式门禁 | `requires` 由注册表集中拦截（`window`/`render`/`assets`/`audio`），检查发生在参数解码之前；不满足返回统一 `UNSUPPORTED` |

---

## 1. `system`（注册表自描述，均为 ReadOnly，`system.call` 为 Mutating）

| 能力 | 参数 | 结果 | 语义与备注 |
|---|---|---|---|
| `system.capabilities` | `group?: string`、`search?: string`、`preset?: core\|perception\|data_replay\|experiments\|control`、`verbose: bool=false` | `CapabilitiesResult` | 按组精确过滤 + 预设子集过滤 + 名称/摘要子串（小写）过滤；`groups` 为命中组映射；`verbose` 时附完整 Spec；未知 `preset` 报 `INVALID_PARAMS` |
| `system.describe` | `name: string`（必填，`positional: name`） | `DescribeResult { capability, errors, related[] }` | 支持裸名：无 `.` 时用 `suggest(name,1)` 二次解析；`errors` 含能力自声明错误码说明 + 固定 `INVALID_PARAMS`/`INTERNAL`；`related` 为同组其余能力 |
| `system.schema` | — | `Value`（Schema 文档） | 即 `Registry::schema_document()`：含 capabilities、groups、errors 表 |
| `system.ping` | — | `PingResult { pong:true, frame, engine, bevy, mode }` | `engine` 为 crate 版本，`bevy` 为常量 `0.20.1` |
| `system.call` | `capability: string`、`params: Value=null` | 目标能力结果或错误 | 以当前 Origin 调用（脚本来源会继承检查）；`params` 缺省 `null`，无参数目标可接受它；危险等级 Mutating |
| `system.guide` | `topic?: quickstart\|world\|perception\|2d\|3d\|data_replay\|experiments\|testing` | `{ topic, topics[], markdown }` | 主题化渐进式操作手册（默认 `quickstart`，体积门禁 `< 4 KiB`）；未知主题报 `INVALID_PARAMS` 并给候选 |

示例：

```json
{"name":"spawn"}
{"group":"asset","search":"mesh"}
{"preset":"core"}
{"topic":"perception"}
{"capability":"world.spawn","params":{"components":{"Camera2d":{}}}}
```

---

## 2. `app`（运行控制）

| 能力 | 参数 | 结果 | 语义 |
|---|---|---|---|
| `app.info` | — | `AppInfo` | `project/window/renderer` 可空（无项目/无窗口/渲染器未起时省略）；`languages` 来自已装载宿主；脚本/capability 数为快照值 |
| `app.stats` | — | `Stats` | `fps` 为墙钟 EMA（α=0.1，由 `script_update` 维护）；`delta_secs` 为上一帧游戏 delta；`entities` 为存活实体总数（含资源实体与内部实体） |
| `app.pause` | — | `Paused` | 置 `paused=true`，不改变待步数；权限 `engine.control`；下一帧起时间策略为 0 |
| `app.resume` | — | `Paused{false,0}` | 清零步数与 stepping 标记；若存在 `Pending::Step`，其下轮 advance 将直接完成（此时被调平的最终结果为正常 `time.info`） |
| `app.step` | `frames: u32=1`（钳制 1..10000）、`dt?: number`（正的非零可表示时间步，上限 10 秒并写入固定时间步） | 受理占位 `{op_id, status:"accepted", capability:"app.step", frames}`；终态为 `time.info` + `(session_id, sim_step, world_rev)` | 先检查无活跃 Pending（否则 `INVALID_STATE`）；置暂停、累加步数、登记 `Pending::Step`；在 Phase 6（脚本 `update`、受控 Rust 系统与 `TransformPropagate` 后）结算，30 秒无进展超时（见第 9 节）；权限 `engine.control` |
| `app.quit` | `code: i32=0`（入口校验 `0..=255`，越界报 `INVALID_PARAMS`） | `{quitting:true, code}` | 置 `actions.quit`，帧末由 `run_control` 发 `AppExit` 消息；`Destructive` + `engine.control`（D-05 已校验闭环） |
| `app.window` | — | `WindowInfo` | `requires: window`；无主窗口 → `UNSUPPORTED` |
| `app.set_window` | `title?、width?: u32(min 1)、height?: u32(min 1)、visible?`，均可缺省 | 更新后 `WindowInfo` | 宽高独立：只给其一时另一维保持现值，使用逻辑尺寸 `f32` 回读；`requires: window`；权限 `engine.control` |
| `app.screenshot` | `path?: string`（受控输出路径）、`ascii: bool=true`、`annotate?: string[]`（`entity_ids`/`screen_rects`/`colliders`/`ui_bounds`/`grid`） | 受理占位 `{op_id, status:"accepted", capability:<cap>, path}`；终态 `ScreenshotInfo`（含 `annotations_drawn?`、`session_id`/`world_rev`） | 权限 `fs.write`（禁写 `project.toml`/`scripts/`）；`requires: render`；见 [ADR-0005](../adr/0005-agent-verification.md) |
| `app.screenshot_diff` | `baseline`、`current`、`tolerance: u8=8`、`max_diff_ratio: f64=0.01`、`ignore_rects?: [x,y,w,h][]`、`diff_out?: string` | `ScreenshotDiffResult { matched, size_mismatch, diff_pixels, ignored_pixels, diff_ratio, mae, rmse, max_channel_diff, diff_path? }` | 三模式可用（CPU 像素比对）；读路径经 `path_guard::resolve_project_read` 校验不越出项目根；写 `diff_out` 仅限 `.pure/screenshots/` 且脚本须具 `fs.write` |

`ScreenshotParams` 细节：不给 `path` 时为 `<project>/.pure/screenshots/frame-<NNNNNN>.png`；`ascii=false` 时最终结果省略 `ascii/colors`。

---

## 3. `registry`（类型发现，全部 ReadOnly）

| 能力 | 参数 | 结果 | 语义 |
|---|---|---|---|
| `registry.components` | `search?`、`featured: bool=false`、`kind: component\|resource\|message\|everything=component`、`limit: u32=120`、`offset: u32=0` | `ComponentsResult { total, types[], hint? }` | 过滤顺序：kind → featured → 隐藏过滤 → 搜索。无搜索词时仅隐藏显式 `INTERNAL_COMPONENTS`（不再按 `pureengine::` 前缀一刀切）；有搜索词时不过滤。排序：精选在前、其余按名。`featured` 列表 30 项（见下） |
| `registry.describe` | `name: string`（positional） | 类型卡片 JSON | 合并 Codec 描述 + `kind/category/summary?/asset/hidden/contract_tier`；组件额外含 `available` 与直接必需组件 `requires[]`；错误时无建议则补列表提示 |
| `registry.resources` | — | `{ resources: TypeSummary[] }` | 等同 `kind: resource, limit: 500` |

`TypeSummary` 字段：`name`（短名）、`type_path`、`kind`、`category`（按模块前缀映射，如 `bevy_sprite*→2d`）、`summary`（精选文案或首句文档）、`featured`、`fields[]`（仅结构体顶层字段名）。

精选 30 项：Transform、GlobalTransform、Visibility、Name、ChildOf、Children、Camera、Camera2d、Camera3d、Sprite、Anchor、Mesh2d、MeshMaterial2d<ColorMaterial>、Text2d、TextFont、TextColor、TextLayout、Mesh3d、MeshMaterial3d<StandardMaterial>、PointLight、DirectionalLight、SpotLight、Msaa、Tonemapping、Exposure、AudioPlayer<AudioSource>、PlaybackSettings、Node、BackgroundColor、Text。

显式内部隐藏集（`INTERNAL_COMPONENTS`）见 [reflect-json.md](../reflect-json.md) 第 11 节；`PureCollider2d` 属于公开扩展组件，默认可见。

---

## 4. `world`（实体与资源读写）

### 4.1 通用子结构

| 结构 | 字段 |
|---|---|
| `EntityRef` | untagged：`Id(String)` 或 `Index(u32)`，经 `entity_id::resolve` |
| `EntityRow` | `entity`（必填）、`name?`、`parent?`、`children[]`（空省略）、`components[]`（可见 Rust 组件名 + 脚本组件名） |
| `Filter`（内部） | with[]/without[]，各自经 `classify_names` 校验；`matches` 为与/非的合取 |

实体界面（agent 视图）统一排除：`EngineOwned` 实体、资源实体。`world.spawn` 的新建实体本身不带 `EngineOwned`，因此被 `world.clear` 清理。

`page` 分页：先内存收集全部命中（O(实体数)），`count` 为过滤后总数，`offset` 超界自动夹至末尾，`limit=0` 直接返回空页。

### 4.2 逐项

> 目标档位 B′ 指 `world.spawn/set/remove/reparent` 免标签，但 [ADR-0007](../adr/0007-trust-boundaries-and-script-authorization.md) §4 的现行条款限定它们只能操作脚本自己创建的实体。该限制与主工作流的冲突待决策，见 ADR-0007 复议记录 R1。

#### `world.spawn`（Mutating；目标档位 B′，见 ADR-0007 §4）

参数 `SpawnParams`：

| 字段 | 必填 | 默认 | 说明 |
|---|---|---|---|
| `components` | 是 | — | `BTreeMap<String, Value>`，组件名→JSON |
| `parent` | 否 | 无 | 父实体引用 |
| `name` | 否 | 无 | 空字符串视为未设置 |

流程：解析 parent → 全量分类 → 全量 `build`（失败不建任何实体）→ spawn → `write_all`（Rust）→ `write_scripts`（脚本）→ 插入 `Name` 与 `ChildOf`。后置插入失败（理论上不可能，实体刚建）为 panic。结果为完整 `EntityRow`（Bevy 必需组件如 `Transform`/`Visibility` 会出现在 `components` 中）。

#### `world.despawn`（Destructive；目标权限 `world.admin`）

参数：`entity`（必填）、`recursive: bool=true`。递归时先深搜收集子树再逆序销毁，返回 `Despawned{despawned: 实际销毁数}`；非递归只销毁目标（其子实体由 Bevy 关系解除而成为孤儿，具体语义需在恢复期验证）。实体不存在 → 解析阶段即 `STALE_ENTITY`。

#### `world.reparent`（Mutating；目标档位 B′）

参数：`entity`、`parent?`（null/缺省 = 分离）。挂已有 `ChildOf` 或移除该组件，返回更新后的 `EntityRow`。父子环不做校验（Bevy 关系层负责）。

#### `world.clear`（Destructive）

参数：`except: EntityRef[]=[]`（先全量校验引用，无效即整体失败）。销毁 agent 视图中除例外外的全部实体（自然含层级，不单独递归），返回计数。

#### `world.entities`（ReadOnly）

参数：`name?`（名称子串，小写不敏感）、`component?`（单一组件须有）、`parent?`（直接父级）、`limit=200`、`offset=0`。先全量过滤再分页；结果为 `EntityRow[]`。

#### `world.get`（ReadOnly）

参数：`entity`、`components: string[]=[]`、`all: bool=false`。空列表时取全部可见组件名（`all=true` 时含隐藏项）；结果 `EntityData { entity, components: 规范名→值, missing[]（按请求顺序）}`。组件名校验失败整体报错。

#### `world.set`（Mutating；目标档位 B′）

参数：`entity`、`components`（必填映射）。流程：全量分类 → 全量 `prepare`（现值为底的补丁；无现值时默认值+补丁）→ 统一写入 → 脚本组件写入。结果 `Changed { entity, changed[]（规范名，保请求顺序）}`。空 `components` 合法，结果 changed 为空。

#### `world.remove`（Mutating；目标档位 B′）

参数：`entity`、`components: string[]`（可为空）。删除前先预检目标实体剩余组件集与 Bevy `required` 关系图，若违背必需依赖则整体失败（原子移除），与 `world.spawn`/`world.set` 语义一致；脚本项删后加入结果（支持 `script:<Name>` 前缀）。结果 `Removed { entity, removed[], missing[] }`，缺失不视为错误。
> 当前代码基线：现阶段 `world.remove` 按项顺序执行，属于待补全原子预检的已知差异。

#### `world.query`（ReadOnly）

参数：`with[]`、`without[]`、`components: string[]`、`name?`、`limit=100`、`offset=0`。`components` 空时回退到 `with`。流程：编译过滤器 → 校验返回字段 → 全量匹配 agent 实体 → 名称过滤 → 逐行读取 → 分页。

#### `world.count`（ReadOnly）

参数同 query 的过滤两项，返回 `{count}`。

#### `world.get_resource`（ReadOnly）

参数：`name`。先以 `resolve_kind(Resource)` 校验，再找 ComponentId 与资源实体；资源不存在 → `INVALID_STATE`。结果 `{name: 规范短名, value}`。

#### `world.set_resource`（Mutating；目标权限 `world.admin`）

参数：`name`、`value`。流程与 `world.set` 相同（现值补丁），写后从世界读回合并后全量值并返回（D-04 已闭环）。权限要求 `world.admin`。

#### `world.batch`（已实现，Mutating）

参数：`ops: BatchOp[]`（单次请求上限由会话配额限制，支持 `spawn`/`set`/`remove`/`despawn`/`reparent` 及本批前序产生实体占位引用 `$0`/`$1`）。全量校验、构建与必需关系预检通过后在同一帧事务内应用，任一项失败整体回滚并附 `details.path = "ops[i]..."`。

**事务五元组（Step5 冻结，进第三阶段前定版）**：① 原子性——全量预检通过才应用，任一项失败零副作用（`behavior.atomicity=all`）；② 错误定位——`details.path="ops[i].…"` + `details.op_index=i`，首个失败项即返回，不做部分应用；③ 幂等——不支持（`retryable=false`，重放须整批重发，靠占位引用 `$i` 保证批内因果）；④ 占槽——批为一笔写操作，占单 Pending 槽的同一帧执行点（Phase 1 派发、同步完成，不跨帧挂起）；⑤ 上限——条数与载荷共受 `[limits]` 实体配额与 16MiB 载荷上限约束，超限 `QUOTA_EXCEEDED{resource:"payload"|"entities"}`。脚本组件项按 reflect-json §13.1.1 的粒度承诺（Rust 原子、脚本尽力）随批。

#### `world.observe`（已实现，ReadOnly，[ADR-0005](../adr/0005-agent-verification.md)）

参数：`entities[]`、`keys[]`（`PureEntityKey` 逻辑键直接解析，缺失项写入 `missing_keys[]`）、`components[]`、`expected_session_id?`、`expected_world_rev?`。返回 `(session_id, sim_step, world_rev)` 与观察行（携带 `key?`）；修订或会话校验不匹配时拒绝。

#### `world.look_at`（已实现，Mutating）

参数：`entity: EntityRef`、`target: [f32; 3]`、`up: [f32; 3]=[0,1,0]`。校验目标与当前位置不重合、方向与 `up` 不平行后计算并写入 `Transform.rotation`，返回 `{ entity, rotation, session_id, sim_step, world_rev }`。

---

## 5. `time`（时间）

| 能力 | 参数 | 结果 | 处理细节 |
|---|---|---|---|
| `time.info` | — | `TimeInfo` | 字段来源：会话计数（`session_id/sim_step/world_rev/frame/last_dt/fps/paused/stepping/steps`）+ `Time`/`Time<Real>`/`Time<Virtual>`/`Time<Fixed>` 资源；缺失资源时时间类默认为 0、`time_scale` 为 1.0 |
| `time.set_scale` | `scale: f64`（必填） | `{time_scale}` | 非有限数 → 1.0；有限则钳制 0..100；写 `Virtual::set_relative_speed`；不改变暂停状态 |
| `time.set_max_delta` | `secs: f64`（必填） | `{max_delta}` | 非有限、≤0 或不足 1ns 时舍入为 0 → 0.25；上限 10 秒；写 `Virtual::set_max_delta` |
| `time.set_fixed_delta` | `secs: f64`（必填） | `{fixed_delta, note}` | 非有限、≤0 或不足 1ns 时舍入为 0 → 1/60；上限 1 秒；写 `Fixed::set_timestep`；后续单步共用该步长 |

目标权限收敛（[ADR-0006](../adr/0006-security-boundaries-and-extension-layers.md)）：`time.set_scale`、`time.set_max_delta`、`time.set_fixed_delta` 纳入 `engine.control` 权限标签（`time.info` 维持只读开放）；危险等级为 `Mutating`。

---

## 6. `log`（结构化日志）

| 能力 | 参数 | 结果 | 细节 |
|---|---|---|---|
| `log.tail` | `limit: usize=100`、`min_level?: trace\|debug\|info\|warn\|error`（默认 info）、`filter?`（大小写不敏感子串） | `{entries[], dropped}` | 条目字段见 log_buffer：`t_ms, level, target, message, origin?`；按时间升序（旧→新） |
| `log.errors` | — | 同上 | 等同 tail(limit=200, min_level=warn) |
| `log.write` | `level?`（默认 info）、`message: string`（必填） | `{ok:true}` | 直接写缓冲；origin 仅脚本来源时带 `"{language}:{script}"` |
| `log.clear` | — | `{removed}` | 清空当前缓冲条目，`dropped` 计数不重置（缓冲被淘汰计数不变） |

---

## 7. `render`（画面、感知与 GPU）

| 能力 | 参数 | 结果 | 细节 |
|---|---|---|---|
| `render.info` | — | `RenderInfo` | `msaa` 无 `RenderDefaults` 时报 `off`；`cameras` 统计含 `Camera` 组件的实体数；宽高取会话配置值而非实时窗口尺寸 |
| `render.set_clear_color` | `color: Value` | `{clear_color: [r,g,b,a]}` | 经 `color_from_json(path="color")` 解析；必要时 `init_resource::<ClearColor>` 后写入。无渲染模式仍可写资源（但不产生画面） |
| `render.set_msaa` | `msaa: off\|sample2\|sample4\|sample8` | `{msaa}` | 先更新默认资源（存在时），再遍历现有相机写入 `Msaa` 组件；无相机时静默成功，后建相机由 `apply_camera_defaults` 补齐 |
| `render.set_ambient` | `color?`、`brightness?`（0..100000 钳制，非有限忽略） | `{brightness}` | 资源缺失 → `UNSUPPORTED`（no_render/无环境光构建）。至少给一项即可 |
| `render.viewport_summary` | `camera?: EntityRef`、`entities?: EntityRef[]` | `ViewportSummary` | ReadOnly，纳入 Phase 1 控制旁路，三模式 CPU 可用；投影实体为屏幕矩形/NDC/可见性、`grid_3x3` 占用表并诊断 UI `overlap`/`out_of_bounds`/`clipped`（自动忽略父子对误报） |
| `render.project` | `position: [f32; 3]`、`camera?: EntityRef` | `ProjectResult` | ReadOnly，Phase 1 旁路；世界坐标 → 屏幕像素、NDC 与 `visibility` |
| `render.unproject` | `screen: [f32; 2]`、`camera?: EntityRef`、`z_plane?: f32` | `UnprojectResult` | ReadOnly，Phase 1 旁路；采用 `z=1.0`/`z=0.5` 反推射线（兼容正交与无限反 Z 透视），可选与 `z_plane` 求交 |

---

## 8. `asset`（资产）

### 8.1 路径校验（`check_path`，所有文件型能力共用）

按序（与 capabilities §5 门禁谓词对齐）：文件能力先经集中 `requires: assets` 门禁（`AssetServer` 不存在 → `UNSUPPORTED`，details `{missing:["assets"]}`，不再以 `renders()` 泛谓词代守）；空/纯空白 → `INVALID_PARAMS(path)`；绝对路径或含 `..` 段 → `INVALID_PARAMS(path)`；`path_guard` 域校验（project-format §4 时序）；扩展名不在所有者表 → `INVALID_PARAMS` 并列出可用扩展名。返回所有者短名。

### 8.2 逐项

| 能力 | 参数 | 结果/相位 | 细节 |
|---|---|---|---|
| `asset.files` | `extension?`（可带点）、`search?`、`limit=500`、`offset=0` | `FilesResult { root, count, files[] }` | 递归深度 16，跳过点文件，上限 20000 条（达到即停）；结果排序后过滤分页；根不存在时 `count=0`（非错误） |
| `asset.load` | `path` | 挂起占位；最终 `{path, loaded:true, asset_type}` | 先查路径与 Pending 互斥，再 `load_untyped` 登记 Pending |
| `asset.status` | `assets: string[]=[]` | `{ready, assets[]}` | 运行时键不存在 → `NOT_FOUND`（整体失败）；文件未请求过 → `not_requested`；`ready` = 全部为 loaded/failed（空列表恒 true） |
| `asset.list` | — | `{runtime[], count}` | 按键有序（BTree 来源） |
| `asset.inspect` | `ref`（`positional: ref`） | JSON | 运行时：`{ref, kind:"runtime", asset_type}`；文件：`{ref, kind:"file", exists, bytes?, asset_type}`；未知运行时键 → `NOT_FOUND` |
| `asset.create_mesh` | 见下表 | `{ref, shape, vertices, indices}` | 同步完成（无 Pending），结果可直接写入组件 |
| `asset.create_texture` | `width/height: u32`、`color=白色` | `{ref, width, height}` | 宽高钳制 1..4096；色值经颜色解析后量化到 u8；同步完成 |
| `asset.create_material_2d` | `color?`、`texture?` | `{ref, asset_type:"ColorMaterial"}` | 组装 `{color?, texture?}` 后以 `build_typed::<ColorMaterial>` 校验；key 为 `material2d` |
| `asset.create_material_3d` | 扁平字段映射 | `{ref, asset_type:"StandardMaterial"}` | 全部参数即 `StandardMaterial` 字段（参见 `registry.describe(StandardMaterial)`）；key 为 `material` |
| `asset.release` | `ref: string`（`runtime:` 键）、`force?` | `{ref, released: true, bytes}` | 注销运行时键并归还 `[limits]` 配额；已发出的句柄仍可用至其资产被丢弃，故 `force` 仅作兼容接受（见实现说明）。无权限标签（回收面由配额约束） |

`asset.create_mesh` 参数与内置映射：

| 字段 | 默认 | 校验 | 影响形状 |
|---|---|---|---|
| `shape` | 必填 | 枚举外 → `INVALID_PARAMS(shape)` + 全量提示 | cube/plane/sphere/circle/ellipse/rectangle/regular_polygon/cylinder/cone/torus/capsule |
| `size` | 1 | 正有限，上限 1e6 | cube 边长、plane 边长 |
| `radius` | 0.5 | 同上 | sphere/circle/polygon/cylinder/cone/capsule 半径 |
| `half_width`/`half_height` | 0.5 | 同上 | ellipse/rectangle 半宽/半高 |
| `height` | 1 | 同上 | cylinder/cone/capsule 高 |
| `tube_radius` | 0.25 | 同上 | torus 管半径（钳制为 ≤ radius/2） |
| `sides` | 32 | 钳制 3..256 | regular_polygon 边数 |

构造细节：cube 半长 `size/2`；plane 为默认平面缩放 `size/2`；cylinder/cone 半高 `height/2`；capsule 半高至少为 radius（`max(height/2, radius)`）。顶点数取 `count_vertices()`，索引数取 indices 长度（无索引为 0）。

---

## 9. 跨帧（Pending）能力与控制旁路汇总（[ADR-0005](../adr/0005-agent-verification.md) 修订）

| 能力 | 触发 | 受理信封（`accepted`） | 终态结果（`result`，内嵌于信封） | 超时与取消 |
|---|---|---|---|---|
| `app.step` | 步数>0 推进，在 Phase 6 稳定点结算 | `{op_id, status:"accepted", capability:"app.step", frames}` | `time.info` 全字段 + `(session_id, sim_step, world_rev)` | 30 秒无进展超时（每步刷新）；可取消，报告已完成步数 |
| `app.screenshot` | Phase 7 渲染读回绑定提交帧 `(session_id, world_rev)` | `{op_id, status:"accepted", capability:<cap>, path}` | `ScreenshotInfo`（含 `session_id`/`world_rev`） | 30 秒 `TIMEOUT`；迟到回调按 `op_id` 丢弃 |
| `asset.load` | 递归加载状态 Loaded（脚本端不抢占 RPC 槽位） | `{op_id, status:"accepted", capability:<cap>, path}` | `{op_id, path, loaded, asset_type}` | 30 秒 `TIMEOUT`；终态发 `operation_completed`/`asset_loaded` |
| `scene.spawn` | 加载后在帧安全点生成根实体 | `{op_id, status:"accepted", capability:<cap>, path}` | `{op_id, entity, path}` | 30 秒 `TIMEOUT`；终态发 `operation_completed`/`scene_spawned` |

- **双前端闭环（`op_id` 与 accepted 信封已实现，终态事件仅脚本来源）**：`op_id` 形如 `op-<session_id>-<seq>`；四处 Pending 能力返回 `{op_id, capability, status:"accepted", ...}`，终态结果顶层附 `op_id`（`result` 内嵌信封尚未实现，当前为顶层附加）；脚本来源（`Origin::Script`）在终态经引擎事件 `operation_completed` 收到 `{op_id, capability, status, result?/error?}`；RPC/MCP 只收终态响应、不额外发通知（保持 stdout 行序 1:1）；`operation.status({op_id})` 可轮询当前 Pending。`asset_loaded`/`scene_spawned` 细分事件与 `accepted` Schema 声明仍为差距；
- **控制面旁路（已实现，不入阻塞队列；仅 `operation.*` 旁路，其余方法保持严格顺序）**：
  - `operation.status`（ReadOnly）：查询指定 `op_id` 或当前活跃 Pending 状态（`accepted`/`running`/`succeeded`/`failed`/`timed_out`/`cancelled`）；
  - `operation.cancel`（Mutating，可归属 `engine.control`）：中止当前阻塞操作（或指定 `op_id`），记录已知部分副作用并立即释放队列；
  - `system.ping`、`app.info`、`app.stats`、`log.tail`、`log.errors` 目标态同走 Phase 1 控制旁路；当前仅 `operation.*` 旁路（其余方法保持严格请求顺序，见 `rpc::is_bypass_method`），属已知差距。

---

## 10. `scene`（快照与场景文件）

### 10.1 快照格式

```json
{
  "format": "pureengine.snapshot",
  "version": 1,
  "entities": [
    { "entity": "1v0", "name": "player", "parent": "0v0",
      "components": { "Transform": {"translation":[0,0,0]}, "Velocity": {"x":1} } }
  ]
}
```

生成规则（`scene.snapshot`）：

- 范围：`root` 给定时为该实体及全部后代；否则为 agent 视图全部实体；
- 字段集：`components` 参数为空时取可见组件名（含 `PureCollider2d` 等公开扩展组件）并剔除 `ChildOf/Children`；非空时同理剔除这两项；内部隐藏组件（`INTERNAL_COMPONENTS`）默认排除；
- 每行：旧实体 ID、名称、仅当父级在快照范围且不等于 root 时输出 `parent`；**作为层级结构节点（带 `ChildOf` 或 `Children`）的空实体保留导出**，不再静默丢弃；
- 结果不含资源、引擎自有实体与运行时键映射（句柄按 codec 输出路径/运行时键原样写入，并附警告若存在进程内 `runtime:` 键）。

恢复规则（`scene.restore`）：

1. `snapshot.entities` 必须存在且为数组，否则 `INVALID_PARAMS(snapshot)`；
2. 逐行校验：`entity` 为字符串（错误路径 `snapshot.entities[i].entity`）、`components` 为对象；
3. 分类并全量 `build`（错误经 `at()` 前缀化为 `snapshot.entities[i].…`），任一行失败则**不生成任何实体**；
4. 父级引用及**组件内部字段引用的 `Entity` 必须全部在快照内或经过合法校验**，否则 `INVALID_PARAMS(snapshot)`；
5. 分两遍生成：先创建实体并写入组件、名称，再根据新旧 ID 映射统一挂接父级与**重映射所有组件字段内的 `Entity` 引用**；
6. 结果 `Restored { restored, entities: 旧ID→新ID }`。

父行可以出现在子行之后，见 [D-06](implementation-plan.md#4-已知规格与代码不一致清单恢复时必改)。

### 10.2 逐项

| 能力 | 参数 | 结果 | 细节 |
|---|---|---|---|
| `scene.snapshot` | `root?`、`components: string[]=[]` | `Snapshot` | ReadOnly |
| `scene.restore` | `snapshot: Value`、`parent?` | `Restored` | Mutating；目标权限 `world.admin`（涉及跨脚本场景批量注入） |
| `scene.spawn` | `path`、`transform?`、`parent?` | 占位 `{op_id, status:"accepted", capability:<cap>, path}`；终态 `{op_id, entity, path}` | 先验路径类型须为 Gltf/WorldAsset，否则 `INVALID_PARAMS`；互斥检查后登记 Pending；生成根实体后应用 Transform 补丁与父级；`requires: assets` |
| `scene.save` | `path`、`root?` | `{path, entities}` | 先快照再格式化写盘；**路径安全目标规范**：仅允许写入项目输出域（`.pure/saves/` 输出域，见 project-format §4 固定两域），硬拒绝覆写 `project.toml`/`AGENTS.md`/`scripts/`/`assets/`，自动建父目录；权限 `fs.write` |

---

## 11. `input`（输入注入与观察；`state/key_codes` 为 ReadOnly，其余为 Mutating + 目标权限 `input.inject`）

| 能力 | 参数 | 结果 | 语义 |
|---|---|---|---|
| `input.state` | — | `InputState` | 读 `ButtonInput<KeyCode>` 压下集合、`ButtonInput<MouseButton>`、累积运动/滚动；资源缺失返回空集/零向量 |
| `input.key_codes` | — | `{count, keys[]}` | 枚举 `KeyCode` 反射变体名；未注册 → `UNSUPPORTED` |
| `input.key` | `key: string`、`down: bool=true`、`text?` | `{key, down}` | 经 codec 构建 `KeyCode` 与 `KeyboardInput{key_code, logical_key, state, repeat:false}` 后写消息，并同步 `press/release`。`logical_key`：text 给定则 `Character(text)`，未给定时由键码推导（KeyX→小写字母、DigitN→数字、Space/Enter/Tab/Minus/Equal 专用映射），其余 `Unidentified`。注：repeat 恒 false，无法模拟长按重复 |
| `input.mouse_move` | `x: f64`、`y: f64`（逻辑像素）、`delta?: [dx,dy]` | `{x, y}` | 缺省 delta 取 `[x,y]` 本身（从原点出发的约定）；写 `CursorMoved` 并累加 `AccumulatedMouseMotion`。窗口实体缺失时用 PLACEHOLDER |
| `input.mouse_button` | `button: string`、`down: bool=true` | `{button, down}` | codec 构建枚举；写 `MouseButtonInput` 并同步 press/release |
| `input.mouse_wheel` | `x=0, y=0, unit="Pixel"` | `{x, y, unit}` | 直接构造 `MouseWheel` 消息（含 unit 校验，无 scratch 实体，D-10 已关闭）并累加 `AccumulatedMouseScroll` |
| `input.release_all` | — | `{ok:true}` | 两类 ButtonInput 全部 reset |

时序（目标管线 [ADR-0005](../adr/0005-agent-verification.md)）：Phase 1 注入的输入在同帧 Phase 3 被 `EventTaps` 捕获并派发为脚本便捷事件，同时在同帧即可被 `input.state` 读到（当前代码基线仍有一帧延迟，随管线迁移对齐）。

---

## 12. `audio`

`audio.play` 接受资产 `path` 和可选 `entity`、`loop`、`volume`、`speed`、`paused`、`name`，返回实体和播放状态。`audio.stop`、`pause`、`resume`、`set_volume` 操作指定实体，`audio.list` 返回播放器列表。音量钳制 0..4，速度钳制 0.1..8。均声明 `requires: audio`（无渲染/无音频设备返回 `UNSUPPORTED`），sink 尚未创建时控制操作返回 `INVALID_STATE`。写操作（`play`/`stop`/`pause`/`resume`/`set_volume`）的目标权限为 `audio.write`，`audio.list` 为只读。

## 13. `script`（控制面与只读分离）

`script.load` 接受 `path`，或 `source` 和 `id`。路径在规范化后必须位于项目根内，项目外符号链接会返回 `INVALID_PARAMS`。`script.unload` 接受 `id`，`script.reload` 无参数并返回重载和未变更数量（同时检查 `Loaded` 与 `Error` 态文件及直接依赖模块快照）。`script.eval` 接受 `code`、可选 `language` 和 `name`。`script.list`、`script.errors`、`script.clear_errors`、`script.events` 提供状态及事件清单。

**权限与来源约束（[ADR-0006](../adr/0006-security-boundaries-and-extension-layers.md)）**：`script.load`、`script.unload`、`script.reload`、`script.eval`、`script.clear_errors` 收敛为**控制面独占能力（`ControlPlaneOnly`）**，仅允许 `Origin::Host | Rpc | Cli` 调用，脚本来源一律拒绝（不再保留不可达的 `script` 权限标签）；`script.list` 与 `script.events` 维持只读开放。

## 13.1 `collision` 与 `ui`（M6 扩展层）

`PureCollider2d` 组件有 `size: [width,height]` 和 `offset: [x,y]`，缺省为零，属于第二层公开扩展组件（默认可见、可被 `world.get`/`scene.snapshot` 读写）。查询时尺寸必须为正且所有值有限。`collision.overlap_2d` 接收 `entity`、可选 `with`、`without`、`offset`、`limit`，返回匹配总数 `count` 和按实体 ID 排序、分页的 `entities`。在 Phase 5 `TransformPropagate` 之后直接消费实体真实 `GlobalTransform`（目标管线，消除当前绕开 `GlobalTransform` 手算祖先链的权宜之计），支持无渲染模式。

`ui.label` 接收 `text`、`position`、可选 `font_size`、`color`、`camera`，返回 `entity`。`ui.button` 另接收 `size` 和可选 `background`，返回按钮 `entity` 与 `text_entity`。位置及尺寸单位是左上角原点的逻辑像素，缺省字号为 20，按钮背景为 `#375e93`。离屏模式缺省选用唯一相机，无相机或有多个相机时需先创建或显式指定相机。`ui.click` 接收按钮 `entity` 并返回 `{ok:true}`（归属 `input.inject` 权限）。用户点击或 `ui.click` 都会触发 `ui_click` 事件，其载荷为 `{entity}`，经事件通道投递。

## 13.2 `data`、`state` 与 `replay`（ADR-0009 数据管理与确定性回放）

详见 [data-and-replay.md](../data-and-replay.md) 与 [ADR-0009](../adr/0009-game-data-management-and-deterministic-replay.md)：

- **`data.*`（8 项）**：`data.get`/`data.set`/`data.delete`/`data.list` 操作引擎托管的 `GameDataStore`（受 `limits.max_data_store_bytes` 约束）；`data.save`/`data.load` 原子读写 `.pure/data/`（权限 `fs.write`/`fs.read`）；`data.rng_seed`/`data.rng_next` 管理跨平台确定性 Xoshiro256++ 随机流。
- **`state.*`（5 项）**：`state.hash`/`state.checkpoints`（ReadOnly，Phase 1 控制旁路）、`state.diff`（ReadOnly，字段路径级 Diff）、`state.checkpoint`（`ControlPlaneOnly`，写入内存 `CheckpointRing` 并可选落盘 `.pure/replays/` 或 `.pure/saves/`）、`state.restore`（`ControlPlaneOnly`，`Destructive`，两阶段零副作用预检 + 原子提交并投递 `restore`/`state_restored`）。
- **`replay.*`（8 项）**：`replay.status`（ReadOnly，Phase 1 控制旁路）；`replay.start`/`replay.stop`/`replay.load`/`replay.play`（async `Pending::Replay`）/`replay.seek`（async `Pending::Replay`）/`replay.arm_recorder`/`replay.dump_incident` 均为 `ControlPlaneOnly`，支持分层目录包与单文件 `*.purereplay.json`、周期关键帧、任意步 Seek、崩溃截断容错与首分叉帧定位。

## 13.3 无视觉感知、Playwright 交互与零 GPU 能力（ADR-0013）

- **`render` 扩展**：`render.semantic_snapshot`（`format: "json"|"yaml"|"both"`、`include_hidden`、`include_lint`、`min_contrast`、`save_baseline`，ReadOnly 旁路）、`render.text_view`（`mode: "viewport"|"top_down"|"side_xy"`、`width`、`height`，ReadOnly 旁路）、`render.semantic_diff`（`baseline?`，ReadOnly 旁路）、`render.set_viewport`（`width`、`height`，权限 `engine.control`）；`render.viewport_summary` 改用纯 CPU `taffy 0.14` 布局与真实 3D 顶点 AABB；`render.set_ambient` 移除 `requires: render`，全模式可用。
- **`interact.*`（5 项）**：`interact.locate`、`interact.hit_test`（均为 ReadOnly 旁路）；`interact.click`、`interact.hover`、`interact.drag`（权限 `input.inject`）。`interact.click` 与 `ui.click` 默认执行严格可交互性门禁（可见/视口内/未禁用/逆 Z 序中心点未遮挡），失败返回 `INVALID_STATE`（`details.reason` 与 `details.occluded_by`），`force: true` 显式绕过。
- **`input` 扩展**：`input.tap`（`key`、`hold_frames`）、`input.type_text`（`text`、`frames_per_char`）、`input.sequence`（多帧确定性宏，权限 `input.inject`）；Phase 4 脚本内注入缓冲至下一帧 Phase 1 投递，消除同帧边沿丢失。
- **`event.*`（2 项）**：`event.emit`（发射自定义玩法事件并立即可见于 `event.recent` 与 `step_until`）、`event.recent`（ReadOnly 旁路，256 条带 `sim_step`/`frame` 的事件历史）。
- **`audio` 与 `asset` / `app.screenshot` 零 GPU 化**：`audio.*` 移除 `requires: audio`，在 `no_render` 下由 `VirtualAudioState` 确定性推进并新增 `audio.history`（ReadOnly 旁路）；`asset.load` 移除 `requires: assets`，在 `no_render` 同步解码 PNG/JPG/WebP/WAV 与校验文件存在，`asset.inspect` 返回图像宽高主色与 WAV 采样率/声道/位深/时长；`app.screenshot` 移除 `requires: render` 并新增 `mode: "auto"|"gpu"|"schematic"`（`no_render` 下 `auto`/`schematic` 输出纯 Rust CPU 示意 PNG，`mode: "gpu"` 返回 `UNSUPPORTED`）。

---

## 14. 速查附录：目标权限、前提门禁与危险等级（[ADR-0006](../adr/0006-security-boundaries-and-extension-layers.md) 与 [ADR-0007](../adr/0007-trust-boundaries-and-script-authorization.md) 对齐）

> 注：权限细分与 `requires` 集中门禁已于第一阶段落地，ADR-0013 解锁了 `no_render` 下的音频、资产、环境光与示意图截屏；逐能力矩阵的唯一推导源是代码注册表（`pure caps --json`）。

| 类别 | 能力 |
|---|---|
| `ControlPlaneOnly`（禁止 `Origin::Script`） | `script.load`、`script.unload`、`script.reload`、`script.eval`、`script.clear_errors`；`state.checkpoint`、`state.restore`、`replay.start`、`replay.stop`、`replay.load`、`replay.play`、`replay.seek`、`replay.arm_recorder`、`replay.dump_incident`、`experiment.override`、`experiment.attach_feature`、`experiment.detach_feature`、`experiment.trace` |
| 权限 `engine.control` | `app.pause`、`app.resume`、`app.step`、`app.step_until`、`app.quit`、`app.set_window`、`time.set_*`、`render.set_msaa`、`render.set_clear_color`、`render.set_ambient`、`render.set_viewport`、`log.clear`、`operation.cancel`、`state.checkpoint`、`state.restore`、`replay.*`（除 `status`/`load`/`dump_incident`） |
| 权限 `world.admin` | `world.clear`、`world.despawn`、`world.set_resource`、`scene.restore` |
| 权限 `input.inject` | `input.key`、`input.mouse_*`、`input.release_all`、`input.tap`、`input.type_text`、`input.sequence`、`ui.click`、`interact.click`、`interact.hover`、`interact.drag` |
| 权限 `fs.read` | `asset.files`、`asset.inspect`、`asset.load`、`scene.spawn`、`data.load`、`replay.load`、`app.screenshot_diff` |
| 权限 `fs.write` | `app.screenshot`、`scene.save`、`data.save`、`replay.dump_incident`（均受输出域隔离保护） |
| 权限 `audio.write` | `audio.play`、`audio.stop`、`audio.pause`、`audio.resume`、`audio.set_volume` |
| B′ 免标签（目标收敛；归属限制待决策） | `world.spawn`、`world.set`、`world.remove`、`world.reparent`。现行条款见 ADR-0007 复议记录 R1 |
| `requires: window` | `app.window`、`app.set_window` |
| `requires: assets` | `scene.spawn`（`asset.load`/`asset.inspect`/`asset.status` 现已支持 `no_render` 同步解码/元数据读取） |
| `positional` | `system.describe.name`、`registry.describe.name`、`asset.inspect.ref` |
| `Destructive` | `app.quit`、`world.despawn`、`world.clear`、`state.restore` |
| `ReadOnly` | 系统/注册表查询、`world` 读类、`time.info`、`log.tail`/`errors`、`render.info`/`viewport_summary`/`semantic_snapshot`/`text_view`/`semantic_diff`/`project`/`unproject`、`asset.files`/`status`/`list`/`inspect`、`scene.snapshot`、`input.state`/`key_codes`、`interact.locate`/`hit_test`、`event.recent`、`audio.list`/`history`、`script.list`/`errors`/`events`、`collision.overlap_2d`、`spatial.*`、`operation.status`、`data.get`/`list`、`state.hash`/`checkpoints`/`diff`、`replay.status`、`verify.list`/`check` |

其余未标注者：危险等级为注册默认 `Mutating`；按 ADR-0007 §4，它们属于免标签的 B 档项或 A 档只读项。具体档位以 ADR-0007 §4 为准。

> 第一阶段代码落地（2026-12-16）与 ADR-0013 零 GPU 扩展（2026-12-26）：权限矩阵、`ControlPlaneOnly`、`path_guard`、`[limits]` 配额、`INTERNAL_COMPONENTS`、`requires` 门禁及 ADR-0013 无视觉/零 GPU 能力均已由 `cargo test --workspace` 验证（详见 [status.md](../status.md)）。
