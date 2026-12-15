# Capability 全量规格

本文档逐项定义当前已编码的 62 个 Capability，以及缺失的 `audio`、`script` 两组目标契约。字段表直接对应源码参数/结果类型；“实现修正”是评审后必须改代码与文档对齐之处。

## 0. 通用约定

| 规则 | 说明 |
|---|---|
| 未知字段 | 自定义参数结构使用 `deny_unknown_fields`；标量错误经注册表解码为 `INVALID_PARAMS` 并附路径 |
| 无参数能力 | `()` 参数，接受 `null/{}/[]` |
| 瞬时结果 | 标 `pending` 的能力在处理器内只返回占位结构，最终 RPC 结果在 Pending 完成后送达（见第 9 节） |
| 权限 | 仅脚本来源检查 `permission`；Host/Rpc/Cli 不查。无标签 = 脚本默认可用 |
| 危险等级 | 注册表默认 `Mutating`；未显式设置者均为 Mutating |
| 实体引用 | 字符串 `"4v0"`/`"4"` 或数字索引，见 [reflect-json.md](../reflect-json.md) |
| 模式 | `renders()` 为 windowed/headless；no_render 下文件资产、截图、环境光等返回 `UNSUPPORTED` |

---

## 1. `system`（注册表自描述，均为 ReadOnly，`system.call` 为 Mutating）

| 能力 | 参数 | 结果 | 语义与备注 |
|---|---|---|---|
| `system.capabilities` | `group?: string`、`search?: string`、`verbose: bool=false` | `CapabilitiesResult` | 按组精确过滤 + 名称/摘要子串（小写）过滤；`groups` 为命中组映射；`verbose` 时附完整 Spec；`next_steps` 为 4 条静态引导文案 |
| `system.describe` | `name: string`（必填，`positional: name`） | `DescribeResult { capability, errors, related[] }` | 支持裸名：无 `.` 时用 `suggest(name,1)` 二次解析；`errors` 含能力自声明错误码说明 + 固定 `INVALID_PARAMS`/`INTERNAL`；`related` 为同组其余能力 |
| `system.schema` | — | `Value`（Schema 文档） | 即 `Registry::schema_document()`：含 capabilities、groups、errors 表 |
| `system.ping` | — | `PingResult { pong:true, frame, engine, bevy, mode }` | `engine` 为 crate 版本，`bevy` 为常量 `0.20.1` |
| `system.call` | `capability: string`、`params: Value=null` | 目标能力结果或错误 | 以当前 Origin 调用（脚本来源会继承检查）；`params` 缺省 `null`，无参数目标可接受它；危险等级 Mutating |
| `system.guide` | — | `{ markdown: string }` | 静态操作手册（英文），含环路步骤与 9 条注意事项 |

示例：

```json
{"name":"spawn"}
{"group":"asset","search":"mesh"}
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
| `app.step` | `frames: u32=1`（钳制 1..10000）、`dt?: number`（钳制 0..10 秒并写入固定时间步） | 挂起期间占位 `{status:"pending", frames}`；最终结果为 `time.info` | 先检查无 Pending（否则 `INVALID_STATE` 并说明忙碌类型）；置暂停、累加步数、登记 `Pending::Step`；权限 `engine.control` |
| `app.quit` | `code: i32=0` | `{quitting:true, code}`（原样回显） | 置 `actions.quit`，帧末由 `run_control` 发 `AppExit` 消息；`Destructive` + `engine.control`。**实现修正**：退出码应在入口校验 0..=255，非该区间现状会被 `as u8` 截断 |
| `app.window` | — | `WindowInfo` | `requires: window`；无主窗口 → `UNSUPPORTED` |
| `app.set_window` | `title?、width?: u32(min 1)、height?: u32(min 1)、visible?`，均可缺省 | 更新后 `WindowInfo` | 宽高独立：只给其一时另一维保持现值，使用逻辑尺寸 `f32` 回读；`requires: window` |
| `app.screenshot` | `path?: string`、`ascii: bool=true`，见第 9 节 | 挂起占位 `{status:"pending", path}`；最终 `ScreenshotInfo` | 权限 `fs.write`。注意：结果 Schema 声明为 `ScreenshotInfo`，但处理器即时返回占位对象——直连调用（非 RPC）会看到占位。**实现修正**：应改结果类型为 `Value` 或在 schema description 注明两段式，见模块设计 |

`ScreenshotParams` 细节：不给 `path` 时为 `<project>/.pure/screenshots/frame-<NNNNNN>.png`；`ascii=false` 时最终结果省略 `ascii/colors`。

---

## 3. `registry`（类型发现，全部 ReadOnly）

| 能力 | 参数 | 结果 | 语义 |
|---|---|---|---|
| `registry.components` | `search?`、`featured: bool=false`、`kind: component\|resource\|message\|everything=component`、`limit: u32=120`、`offset: u32=0` | `ComponentsResult { total, types[], hint? }` | 过滤顺序：kind → featured → 隐藏过滤 → 搜索。无搜索词时隐藏 HIDDEN 与 `pureengine::` 类型；有搜索词时不过滤。排序：精选在前、其余按名。`featured` 列表 30 项（见下） |
| `registry.describe` | `name: string`（positional） | 类型卡片 JSON | 合并 Codec 描述 + `kind/category/summary?/asset/hidden`；组件额外含 `available` 与直接必需组件 `requires[]`；错误时无建议则补列表提示 |
| `registry.resources` | — | `{ resources: TypeSummary[] }` | 等同 `kind: resource, limit: 500` |

`TypeSummary` 字段：`name`（短名）、`type_path`、`kind`、`category`（按模块前缀映射，如 `bevy_sprite*→2d`）、`summary`（精选文案或首句文档）、`featured`、`fields[]`（仅结构体顶层字段名）。

精选 30 项：Transform、GlobalTransform、Visibility、Name、ChildOf、Children、Camera、Camera2d、Camera3d、Sprite、Anchor、Mesh2d、MeshMaterial2d<ColorMaterial>、Text2d、TextFont、TextColor、TextLayout、Mesh3d、MeshMaterial3d<StandardMaterial>、PointLight、DirectionalLight、SpotLight、Msaa、Tonemapping、Exposure、AudioPlayer<AudioSource>、PlaybackSettings、Node、BackgroundColor、Text。

HIDDEN 默认隐藏名单见 [reflect-json.md](../reflect-json.md) 第 11 节。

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

#### `world.spawn`（Mutating；默认权限无）

参数 `SpawnParams`：

| 字段 | 必填 | 默认 | 说明 |
|---|---|---|---|
| `components` | 是 | — | `BTreeMap<String, Value>`，组件名→JSON |
| `parent` | 否 | 无 | 父实体引用 |
| `name` | 否 | 无 | 空字符串视为未设置 |

流程：解析 parent → 全量分类 → 全量 `build`（失败不建任何实体）→ spawn → `write_all`（Rust）→ `write_scripts`（脚本）→ 插入 `Name` 与 `ChildOf`。后置插入失败（理论上不可能，实体刚建）为 panic。结果为完整 `EntityRow`（Bevy 必需组件如 `Transform`/`Visibility` 会出现在 `components` 中）。

#### `world.despawn`（Destructive）

参数：`entity`（必填）、`recursive: bool=true`。递归时先深搜收集子树再逆序销毁，返回 `Despawned{despawned: 实际销毁数}`；非递归只销毁目标（其子实体由 Bevy 关系解除而成为孤儿，具体语义需在恢复期验证）。实体不存在 → 解析阶段即 `STALE_ENTITY`。

#### `world.reparent`（Mutating）

参数：`entity`、`parent?`（null/缺省 = 分离）。挂已有 `ChildOf` 或移除该组件，返回更新后的 `EntityRow`。父子环不做校验（Bevy 关系层负责）。

#### `world.clear`（Destructive）

参数：`except: EntityRef[]=[]`（先全量校验引用，无效即整体失败）。销毁 agent 视图中除例外外的全部实体（自然含层级，不单独递归），返回计数。

#### `world.entities`（ReadOnly）

参数：`name?`（名称子串，小写不敏感）、`component?`（单一组件须有）、`parent?`（直接父级）、`limit=200`、`offset=0`。先全量过滤再分页；结果为 `EntityRow[]`。

#### `world.get`（ReadOnly）

参数：`entity`、`components: string[]=[]`、`all: bool=false`。空列表时取全部可见组件名（`all=true` 时含隐藏项）；结果 `EntityData { entity, components: 规范名→值, missing[]（按请求顺序）}`。组件名校验失败整体报错。

#### `world.set`（Mutating）

参数：`entity`、`components`（必填映射）。流程：全量分类 → 全量 `prepare`（现值为底的补丁；无现值时默认值+补丁）→ 统一写入 → 脚本组件写入。结果 `Changed { entity, changed[]（规范名，保请求顺序）}`。空 `components` 合法，结果 changed 为空。

#### `world.remove`（Mutating）

参数：`entity`、`components: string[]`（可为空）。逐项分类：Rust 项调用 `remove`（必需关系的检查在单项内进行，可能在已删先行项后才失败——**非原子**，见模块设计说明）；脚本项删后重新加入结果。结果 `Removed { entity, removed[], missing[] }`，缺失不视为错误。

#### `world.query`（ReadOnly）

参数：`with[]`、`without[]`、`components: string[]`、`name?`、`limit=100`、`offset=0`。`components` 空时回退到 `with`。流程：编译过滤器 → 校验返回字段 → 全量匹配 agent 实体 → 名称过滤 → 逐行读取 → 分页。

#### `world.count`（ReadOnly）

参数同 query 的过滤两项，返回 `{count}`。

#### `world.get_resource`（ReadOnly）

参数：`name`。先以 `resolve_kind(Resource)` 校验，再找 ComponentId 与资源实体；资源不存在 → `INVALID_STATE`。结果 `{name: 规范短名, value}`。

#### `world.set_resource`（Mutating）

参数：`name`、`value`。流程与 `world.set` 相同（现值补丁），写后回显的 `value` 是**原始输入补丁**而非合并后全量值。**实现修正**：应返回写入后的全量读回结果，避免文档与行为不一致。

---

## 5. `time`（时间）

| 能力 | 参数 | 结果 | 处理细节 |
|---|---|---|---|
| `time.info` | — | `TimeInfo` | 字段来源：会话计数（frame/last_dt/fps/paused/stepping/steps）+ `Time`/`Time<Real>`/`Time<Virtual>`/`Time<Fixed>` 资源；缺失资源时时间类默认为 0、`time_scale` 为 1.0。**待修正**：资源获取必须用 `Time<T>` 泛型形式 |
| `time.set_scale` | `scale: f64`（必填） | `{time_scale}` | 非有限数 → 1.0；有限则钳制 0..100；写 `Virtual::set_relative_speed`；不改变暂停状态 |
| `time.set_max_delta` | `secs: f64`（必填） | `{max_delta}` | 非有限或 ≤0 → 0.25；上限 10 秒；写 `Virtual::set_max_delta` |
| `time.set_fixed_delta` | `secs: f64`（必填） | `{fixed_delta, note}` | 非有限或 ≤0 → 1/60；上限 1 秒；写 `Fixed::set_timestep`；后续单步共用该步长 |

注意：本组无权限标签（脚本默认可用），危险等级为 Mutating（变更时间资源）。

---

## 6. `log`（结构化日志）

| 能力 | 参数 | 结果 | 细节 |
|---|---|---|---|
| `log.tail` | `limit: usize=100`、`min_level?: trace\|debug\|info\|warn\|error`（默认 info）、`filter?`（大小写不敏感子串） | `{entries[], dropped}` | 条目字段见 log_buffer：`t_ms, level, target, message, origin?`；按时间升序（旧→新） |
| `log.errors` | — | 同上 | 等同 tail(limit=200, min_level=warn) |
| `log.write` | `level?`（默认 info）、`message: string`（必填） | `{ok:true}` | 直接写缓冲；origin 仅脚本来源时带 `"{language}:{script}"` |
| `log.clear` | — | `{removed}` | 清空当前缓冲条目，`dropped` 计数不重置（缓冲被淘汰计数不变） |

---

## 7. `render`（画面与 GPU）

| 能力 | 参数 | 结果 | 细节 |
|---|---|---|---|
| `render.info` | — | `RenderInfo` | `msaa` 无 `RenderDefaults` 时报 `off`；`cameras` 统计含 `Camera` 组件的实体数；宽高取会话配置值而非实时窗口尺寸 |
| `render.set_clear_color` | `color: Value` | `{clear_color: [r,g,b,a]}` | 经 `color_from_json(path="color")` 解析；必要时 `init_resource::<ClearColor>` 后写入。无渲染模式仍可写资源（但不产生画面） |
| `render.set_msaa` | `msaa: off\|sample2\|sample4\|sample8` | `{msaa}` | 先更新默认资源（存在时），再遍历现有相机写入 `Msaa` 组件；无相机时静默成功，后建相机由 `apply_camera_defaults` 补齐 |
| `render.set_ambient` | `color?`、`brightness?`（0..100000 钳制，非有限忽略） | `{brightness}` | 资源缺失 → `UNSUPPORTED`（no_render/无环境光构建）。至少给一项即可 |

---

## 8. `asset`（资产）

### 8.1 路径校验（`check_path`，所有文件型能力共用）

按序：`renders()==false` → `UNSUPPORTED`；空/纯空白 → `INVALID_PARAMS(path)`；绝对路径或含 `..` 段 → `INVALID_PARAMS(path)`；扩展名不在所有者表 → `INVALID_PARAMS` 并列出可用扩展名。返回所有者短名。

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

## 9. 跨帧（Pending）能力汇总

| 能力 | 触发 | 占位（同步返回） | 最终结果 | 超时 |
|---|---|---|---|---|
| `app.step` | 步数>0 的帧推进 | `{status:"pending", frames}` | `time.info` 全字段 | 无（步进完成或 resume） |
| `app.screenshot` | 观察者履约 | `{status:"pending", path}` | `ScreenshotInfo` | 30 秒 `TIMEOUT` |
| `asset.load` | 递归加载状态 Loaded | `{status:"pending", path}` | `{path, loaded, asset_type}` | 30 秒 `TIMEOUT` |
| `scene.spawn` | 同上 | `{status:"pending", path}` | `{entity, path}` | 30 秒 `TIMEOUT` |

直连调用（非 RPC）时，占位结果即为返回值，不等待。脚本封装需区分该两段式（见 scripting 文档）。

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
- 字段集：`components` 参数为空时取可见组件名并剔除 `ChildOf/Children`；非空时同理剔除这两项；实现细节默认排除；
- 每行：旧实体 ID、名称、仅当父级在快照范围且不等于 root 时输出 `parent`；无组件的行被跳过（可能丢失“空实体”）；
- 结果不含资源、引擎自有实体与运行时键映射（句柄按 codec 输出路径/运行时键原样写入）。

恢复规则（`scene.restore`）：

1. `snapshot.entities` 必须存在且为数组，否则 `INVALID_PARAMS(snapshot)`；
2. 逐行校验：`entity` 为字符串（错误路径 `snapshot.entities[i].entity`）、`components` 为对象；
3. 分类并全量 `build`（错误经 `at()` 前缀化为 `snapshot.entities[i].…`），任一行失败则**不生成任何实体**；
4. 父级引用必须在快照内，否则 `INVALID_PARAMS(snapshot)`；
5. 顺序生成：spawn → Rust 组件 → 脚本组件 → Name → 父级（映射查新 ID，否则用参数 `parent` 兜底）；
6. 结果 `Restored { restored, entities: 旧ID→新ID }`。

**限制**：父行必须出现在子行之前（按数组顺序生成，先行父级依赖此序）；需要排序或两阶段预生成，评审时确认是否强化为乱序友好。

### 10.2 逐项

| 能力 | 参数 | 结果 | 细节 |
|---|---|---|---|
| `scene.snapshot` | `root?`、`components: string[]=[]` | `Snapshot` | ReadOnly |
| `scene.restore` | `snapshot: Value`、`parent?` | `Restored` | Mutating |
| `scene.spawn` | `path`、`transform?`、`parent?` | 挂起；最终 `{entity, path}` | 先验路径类型须为 Gltf/WorldAsset，否则 `INVALID_PARAMS`；互斥检查后登记 Pending；生成根实体后应用 Transform 补丁与父级 |
| `scene.save` | `path`、`root?` | `{path, entities}` | 先快照再格式化写盘；相对路径以项目根为基准（无项目 CWD），自动建父目录；权限 `fs.write`。**实现修正**：需与路径边界规则对齐（见 project-format 文档） |

---

## 11. `input`（输入注入与观察；除 state/key_codes 外均为 Mutating，无权限标签）

| 能力 | 参数 | 结果 | 语义 |
|---|---|---|---|
| `input.state` | — | `InputState` | 读 `ButtonInput<KeyCode>` 压下集合、`ButtonInput<MouseButton>`、累积运动/滚动；资源缺失返回空集/零向量 |
| `input.key_codes` | — | `{count, keys[]}` | 枚举 `KeyCode` 反射变体名；未注册 → `UNSUPPORTED` |
| `input.key` | `key: string`、`down: bool=true`、`text?` | `{key, down}` | 经 codec 构建 `KeyCode` 与 `KeyboardInput{key_code, logical_key, state, repeat:false}` 后写消息，并同步 `press/release`。`logical_key`：text 给定则 `Character(text)`，未给定时由键码推导（KeyX→小写字母、DigitN→数字、Space/Enter/Tab/Minus/Equal 专用映射），其余 `Unidentified`。注：repeat 恒 false，无法模拟长按重复 |
| `input.mouse_move` | `x: f64`、`y: f64`（逻辑像素）、`delta?: [dx,dy]` | `{x, y}` | 缺省 delta 取 `[x,y]` 本身（从原点出发的约定）；写 `CursorMoved` 并累加 `AccumulatedMouseMotion`。窗口实体缺失时用 PLACEHOLDER |
| `input.mouse_button` | `button: string`、`down: bool=true` | `{button, down}` | codec 构建枚举；写 `MouseButtonInput` 并同步 press/release |
| `input.mouse_wheel` | `x=0, y=0, unit="Pixel"` | `{x, y, unit}` | 为通过 codec 的实体校验先建 scratch 实体再替换为真实主窗口（**实现成本与洁癖待优化**：应直接构造消息）；累加 `AccumulatedMouseScroll`。非法 unit 在构建阶段报错 |
| `input.release_all` | — | `{ok:true}` | 两类 ButtonInput 全部 reset |

时序：注入发生在能力调用帧，消息由下一轮 EventTaps 捕获并派发为脚本便捷事件；`input.state` 在调用当帧可立即读到同步后的资源状态。

---

## 12. `audio`（目标契约，设计中）

现状：模块与文件缺失，构建阻塞。建议契约（评审时冻结，本节为设计目标而非代码行为）：

| 能力 | 参数（建议） | 结果（建议） | 语义与门槛 |
|---|---|---|---|
| `audio.play` | `entity`, `source`（路径/运行时键）, `volume?: number=1`, `loop?: bool=false`, `speed?: number=1`, `paused?: bool=false` | `{entity, source, playing:true}` | 在实体挂 `AudioPlayer<AudioSource>` + `PlaybackSettings`；已有播放器时替换来源并重置设置（还是报错，评审定）；无音频后端 → `UNSUPPORTED` |
| `audio.stop` | `entity` | `{entity, playing:false}` | 移除播放器或停止 sink（二选一并文档化） |
| `audio.pause` / `audio.resume` | `entity` | `{entity, paused}` | 作用于当前 sink；保留还是重置播放位置须定义 |
| `audio.set_volume` | `entity?`（缺省全局）、`volume: number`（线性 0..N，钳制规则待定） | `{volume}` | 明确单实体与全局优先级 |
| `audio.list` | — | `{playing: [{entity, source, state}]}` | 枚举带 AudioPlayer 的实体及状态 |

模式门槛：headless 无窗口下音频输出设备可能不存在，应降级为“可登记/可查询，实际无声”或 `UNSUPPORTED`，评审二选一并统一。

---

## 13. `script`（目标契约，设计中）

现状：模块与文件缺失；引擎核心内部已按 `script.reload` 发起调用，但当前必然落空。建议契约：

| 能力 | 参数（建议） | 结果（建议） | 权限 | 细节 |
|---|---|---|---|---|
| `script.load` | `id`（相对路径）、`source?`（缺省读盘） | `ScriptInfo` | `script` | 经 Hub 按扩展名选宿主；已初始化时自动迟到 `init` |
| `script.unload` | `id` | 被卸载的 `ScriptInfo` | `script` | 不存在 → `NOT_FOUND(script)` |
| `script.reload` | `id?`（缺省全部） | `{reloaded: [id...], failed: [{id,error}]}` | `script`（Host 内部直调不受限） | 读盘重载；局部状态重置须在描述中明示 |
| `script.list` | — | `ScriptInfo[]` | 无 | 按 id 排序 |
| `script.eval` | `language: lua\|js\|ts`、`code: string`、`name?: string` | 任意 JSON 值 | `script` | 隔离短生命周期上下文；结果须可序列化 |
| `script.errors` | — | `ScriptError[]` | 无 | 会话折叠视图（权威来源见架构文档） |
| `script.clear_errors` | — | `{removed}` | 无（或 `script`，评审定） | 清空会话错误表 |
| `script.events` | — | 事件目录 JSON | 无 | = `events::catalog`（帧事件 + 便捷事件 + 消息卡片） |

调用约束：脚本回调内（`vm_busy`）调用任一 `script.*` 返回 `INVALID_STATE`；该规则位于上下文层，前端不得绕过。

---

## 14. 速查附录：已编码能力的权限与危险等级

| 类别 | 能力 |
|---|---|
| 权限 `engine.control` | `app.pause`、`app.resume`、`app.step`、`app.quit` |
| 权限 `fs.write` | `app.screenshot`、`scene.save` |
| `requires: window` | `app.window`、`app.set_window` |
| `positional` | `system.describe.name`、`registry.describe.name`、`asset.inspect.ref` |
| `Destructive` | `app.quit`、`world.despawn`、`world.clear` |
| `ReadOnly` | 三组系统/注册表查询、world 读类、time.info、log 读类、render.info、asset 读类、scene.snapshot、input.state/key_codes |

其余未标注者：危险等级为注册默认 `Mutating`，无权限标签（脚本默认可用）。
