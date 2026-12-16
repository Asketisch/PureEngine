# 模块级技术方案

本文档逐模块说明职责、关键类型、算法、不变量、失败模式、扩展点与测试点。除特别注明外，描述均为**目标行为**；与当前草稿不一致处标注“待修正”。

---

## 1. `pure_spec`

### 1.1 `registry.rs` — Capability 注册表

**职责**：类型无关的能力契约存储、类型化 handler 擦除、Schema 生成、参数解码、panic 捕获、名称建议、Schema 文档生成。

| 类型/函数 | 说明 |
|---|---|
| `Danger` | `Mutating`（注册默认，线语义唯一）/ `ReadOnly` / `Destructive` / `External`，`snake_case` 序列化 |
| `Stability` | `Stable`（默认）/ `Experimental` |
| `Example { title, params, description? }` | 文档示例；`description` 为空时不序列化 |
| `CapabilitySpec` | 完整契约：name、group、summary、description、execution（sync/async）、params?、accepted?、result、examples、errors、danger、stability、contract_tier（core/reflect）、permission?（含 control_plane_only）、requires?（集合，见下）、behavior?（闭合值域见冻结表）、positional?。字段命名/缺省/信封唯一定义见 [ADR-0002 冻结表](../adr/0002-single-capability-registry.md#线协议冻结表2026-12-16-增补step2) |
| `Registry<C>` | `BTreeMap<String, Entry<C>>`，迭代顺序按能力名排序 |
| `Handler<C>` | `Arc<dyn Fn(&mut C, Value) -> Result<Value, EngineError> + Send + Sync>` |
| `TypedHandler<C,P,R>` | `fn(&mut C, P) -> Result<R, EngineError>`，函数指针（无捕获） |
| `schema_of::<T>()` | `()` → `Value::Null`（表示无参数），其余 → schemars 文档转 JSON |
| `CapabilityBuilder` | 链式设置 description/doc/example/errors/danger/experimental/permission/control_plane_only/requires/accepted_schema/behavior/positional，`handler()` 终结注册 |
| `Resolved` | 已解析能力（spec + 调用）；调用前统一检查 `requires` 与权限；`call` 用 `catch_unwind` 捕获 panic → `INTERNAL` 并置位 `world_tainted` |

**算法要点**

- `capability(name, summary)`：按首个 `.` 切分 group/short，空段 panic（开发期错误）；预计算 params Schema 并存入 spec（`null` 转 `None`）。
- `handler()` 擦除逻辑：调用时先 `decode_params`，再执行类型化 handler，最后 `encode_result`。
- `decode_params`：无参数能力容忍 `null`、`{}`、`[]`；其余用 `serde_path_to_error` 解码，失败生成带 `details.path` 与 `details.schema` 的 `INVALID_PARAMS`。
- `resolve` 失败 → `UNKNOWN_CAPABILITY` + `suggest(name, 3)`（Jaro-Winkler，同时对短名计分 ×0.95，阈值 ≥0.6）。
- `schema_document()`：输出 `{$schema 2020-12, title, capabilities[], groups{}, errors[{code, json_rpc, doc}]}`。
- `check::validate_examples`（`schema-check` feature）：逐示例用 `jsonschema::validator_for` 校验；无参数能力若有示例且示例非 null 也报错。

**不变量**：能力名唯一（重复注册 panic）；Schema 必须能编译；示例必须通过校验（由测试保证）。

**测试点**：参数错误路径、短名建议、panic 转错误、Schema 文档结构、示例全量校验。

### 1.2 `error.rs` — 结构化错误

| 成员 | 说明 |
|---|---|
| `ErrorCode`（12） | `INVALID_PARAMS / UNKNOWN_CAPABILITY / NOT_FOUND / STALE_ENTITY / INVALID_STATE / PERMISSION_DENIED / UNSUPPORTED / SCRIPT_ERROR / TIMEOUT / IO / RENDER / INTERNAL`，`SCREAMING_SNAKE_CASE` 序列化 |
| `EngineError { code, message, hint?, details }` | `hint` 为空与 `details` 为 null 时不输出 |
| 构造器 | `new`、`invalid_params`、`param_error(path,msg,hint)`、`not_found(kind,value)`、`unknown_capability(name,suggestions[])`、`invalid_state`、`unsupported`、`permission_denied(tag,msg)`、`timeout`、`io(path,err)`、`internal`，均支持 `.with_hint()` / `.with_details()` |
| `to_value()` | 整形失败（极少）时降级为 `{"code":"INTERNAL","message":…}` |
| `json_rpc()` | INVALID_PARAMS→-32602、UNKNOWN_CAPABILITY→-32601、INTERNAL→-32603、其余→-32000 |

设计要求见 [capabilities.md](../capabilities.md) 的错误模型一节。

### 1.3 `rpc.rs` — 线协议类型

| 类型 | 说明 |
|---|---|
| `codes` | PARSE_ERROR=-32700、INVALID_REQUEST=-32600、METHOD_NOT_FOUND=-32601、INVALID_PARAMS=-32602、INTERNAL=-32603 |
| `RequestId` | untagged：`Number(i64)` 或 `String`，实现 Display |
| `Request { jsonrpc(默认"2.0"), id?, method, params? }` | `is_notification()` 以 `id` 为 None 判定；`params_or_null()` |
| `Response { jsonrpc, id, result?, error? }` | `to_line()` 输出单行 JSON + `\n` |
| `parse_request(line)` | 空行 → `Ok(None)`；非法 JSON → `Err(protocol_error(PARSE_ERROR))` |
| `Notification` | 服务端通知（无 id 字段） |

---

## 2. `pureengine` 基础设施模块

### 2.1 `entity_id.rs`

**职责**：实体线表示 `<index>v<generation>` 的编解码与存活校验。

| API | 语义 |
|---|---|
| `encode(entity)` | `"${index}v${generation.to_bits()}"`，如 `4v0` |
| `is_canonical(text)` | 仅检查形状 |
| `parse(&Value)` | 字符串 `IvG` → `Exact`；字符串数字或数字 → `Current{index}`；其余 → `INVALID_PARAMS(entity)` |
| `resolve(&World, &Value)` | Exact：代数必须命中存活实体，否则 `STALE_ENTITY`；Current：索引必须在用，否则 `STALE_ENTITY` |
| `resolve_opt` | None/null → `None` |

**细节**：`STALE_ENTITY` 的 `details.current` 在索引已被复用时给出新 ID。Bevy 0.20 首代 generation 为 0，因此新实体呈 `Nv0`。

**测试点**：编码往返、裸索引、过期引用、越界索引、格式错误。

### 2.2 `type_index.rs`

**职责**：在 `TypeRegistry` 之上提供短名/全路径/大小写不敏感解析与类型分类，并用 `TypeIndexRes` 缓存（注册表版本令牌变化时重建，见 [reflect-json.md](../reflect-json.md) §2.3；代码基线按条目总数重建）。

关键算法：

- `short_name()`：取最后一段标识符；泛型参数逐段递归缩短（长于 24 字符且非泛型时取标识符）；
- 分类优先级：Resource > Message > Component > Type（见 ADR-0003 与 reflect-json 文档第 2.1 节）；
- `resolve`：先精确路径，再精确短名，再大小写不敏感短名；多候选 → `NOT_FOUND` + `details.suggestions`（完整路径列表；键名统一见 protocols §6）；
- `suggest`：Jaro-Winkler，含子串 +0.05，上限 1.0，阈值 0.6；
- `similarity`：与全部短名的最大相似度（用于区分拼写错误与脚本组件）。

**已知限制**：代码基线以条目总数为失效键，类型热替换且总数不变时可能陈旧；改用版本令牌属于第一阶段对齐项。

### 2.3 `reflect_json.rs`（Codec）

**职责**：任意已注册类型 ⇄ JSON 的编解码，是 `world.*`、`scene.*`、`asset.*`、`input.*`、`events` 的共同基础。约 1470 行，是全仓最核心的自研模块。

**两阶段写入**（避免借用冲突，[ADR-0003](../adr/0003-reflection-json-and-script-components.md) 修订）：

| 阶段 | 方法 | 需要 | 做什么 |
|---|---|---|---|
| A | `resolve_refs(world, info, json, path, &mut handles)` | `&World` | 校验 Entity、加载/查找 Handle，生成**类型化 `ResolvedValue` AST**（禁止向 `serde_json::Value` 写入 `"$entity"`/`"$handle"` 字符串哨兵） |
| B | `apply(target, resolved, path, handles)` | 无世界 | 按补丁语义填充目标值；补充 `remap_entities(target, &id_map)` 供 `scene.restore` 重写组件内实体引用 |

**默认值解析**（`default_value`）：`ReflectDefault` 数据 → 结构化装配（`DynamicStruct`/`DynamicTupleStruct`/枚举默认变体 + `ReflectFromReflect`）→ 失败返回 `INVALID_STATE`。

**特殊类型处理**（`apply_special`）：

| 类型 | 输入接受形态 | 读取输出 |
|---|---|---|
| Vec2/3/4、IVec*、UVec*、DVec* | 数组或对象（对象只改写出的分量，与现值合并） | 数组 |
| Quat | `{x,y,z,w}`、数组、`{"euler_deg":[x,y,z]}`、`{"axis_angle":[ax,ay,az,deg]}` | `{x,y,z,w}` |
| Color / LinearRgba | `"#hex"`、CSS 名、3/4 元数组（>1 时按 0–255）、`{r,g,b,a}`/`{red,...}` 对象 | `[r,g,b,a]`（0–1） |
| Entity | `"4v0"`/`"4"`/数字 | `"4v0"` |
| Handle<T> | 路径字符串或 `runtime:` 键 | 路径或运行时键 |
| Name | 字符串 | 字符串 |
| Option<T> | 内层值或 `null` | 同左 |

**通用应用**（`apply`）：

- 结构体：对象逐字段；未知字段错误带候选字段列表与相近拼写建议（`best_match`）；
- 单字段元组结构体：直接落到内层；
- 多字段元组结构体/元组：数组，长度必须精确；
- **列表（List，MergePatch-PureEngine 整体替换，修订目标）**：将目标列表整体替换为输入数组各项（逐项按默认+补丁新建），**不再执行跨索引部分合并与截尾**；
- 数组（定长 Array）：长度不得超过目标，逐索引补丁；
- Map/Set：Map 逐项合并，Set 整体替换内容；
- 枚举：`"Variant"` 或单键对象 `{"Variant": payload}`，单元/结构体/元组变体分别处理；
- 叶子类型：数值/布尔/字符串走专用实现，其余类型经 `ReflectDeserialize`（内部 `to_string` + `from_str`，因为 `from_value` 不可用）。

**读取**（`to_json`）：Handle 输出经 `RuntimeAssets` 映射优先，其次资产路径；不可命名句柄按 §14 规范报结构化错误（**禁止**输出 `{"$asset": ...}` 调试占位）；结构体输出完整对象；数字经 `trim`（6 位小数舍入）避免浮点噪声。

**描述**（`describe`）：输出 `name、type_path、description、accepts、default({present, value?})、fields[]（含 accepts 说明）、variants、variant_details`，供 `registry.describe` 与事件目录使用。

**错误规范**：所有参数错误带 `details.path`（点分路径，如 `components.Transform.translation`，数组用 `[i]`）；未知字段在 `details.fields` 列出全部字段名。

### 2.4 `caps/components.rs` — 组件分类与读写门面

| API | 语义 |
|---|---|
| `classify(types, world, name)` | 见下节分类规则，返回 `Class::Rust(&TypeEntry)` 或 `Class::Script` |
| `classify_names / classify_map` | 批量解析（先全量解析再写入，保证原子性） |
| `build(world, types, entry, json)` | 新建值 = 默认 + 补丁（含实体/句柄解析） |
| `prepare(world, types, entity, entry, json)` | 现有值深拷贝后打补丁；无现有值时等同 `build` |
| `current / read / has` | 反射读取（含 `clone_value` 取得可写副本） |
| `write_all / set_one` | 通过 `ReflectComponent::insert` 写回，多组件共享一个 `EntityWorldMut` |
| `remove` | 目标设计：预先计算移除集合与必需依赖关系图，违背时整体原子失败 |
| `read_script / write_scripts / remove_scripts` | `ScriptComponents` 映射读写（对象合并、其他替换；支持 `script:<Name>` 隔离空间） |
| `read_named` | 按名列表读取，返回（命中映射，缺失列表），key 用规范名 |
| `names_of` | 列出可见 Rust 组件（仅过滤显式 `INTERNAL_COMPONENTS`，不再过滤全部 `pureengine::` 类型）+ 脚本组件名 |
| `build_typed::<T>` | 为消息/资产类型构建具体值 |

**分类规则**（`classify`，[ADR-0003](../adr/0003-reflection-json-and-script-components.md) 修订）：

1. 若以 `script:<Name>` 显式前缀开头且 `<Name>` 合法 → 直接判定为 `Script`，跳过拼写保护与 Rust 同名冲突；
2. `types.index.resolve(name)` 成功：
   - Resource → `INVALID_PARAMS` 并提示用 `world.get_resource`；
   - 非 Component（Message/Type）→ `INVALID_PARAMS`；
   - Component 若属当前模式禁止清单（如 `no_render` 下的渲染/音频组件）→ `UNSUPPORTED`；
   - Component 若在当前 World 尚未分配 `ComponentId`（Bevy 懒注册所致）→ 目标设计按需注册 `ComponentId`（不再依赖脆弱手工白名单）；
   - Component 可用 → `Rust`。
3. 解析失败：
   - 非合法标识符（`valid_name`：字母/下划线开头，字母数字/下划线，≤64 字符）→ `INVALID_PARAMS`；
   - **仅与非隐藏（non-`HIDDEN`）公开组件**比对相似度 ≥0.85 且有建议 → `NOT_FOUND` + 建议；
   - 其余 → `Script`。

**目标改进**：确保组件编解码从 `TypeRegistryArc::read()` 获取一致只读快照，同时按需补注册未接触的 `ReflectComponent` 类型 ID。

### 2.5 `script_components.rs`

`ScriptComponents(pub BTreeMap<String, Value>)` 组件。

- `set`：双方均为对象时顶层合并，否则替换；
- `remove`：返回被删值；
- `names()`：键迭代；
- `valid_name` / `looks_like_typo(>=0.85)` 供分类使用；
- 不是 Reflect 类型，不出现在 `world.get` 的 Rust 组件列表中，其键以脚本组件形式合并输出。

### 2.6 `runtime_assets.rs`

| API | 语义 |
|---|---|
| `insert(kind, type_name, byte_size, handle)` | 生成 `runtime:<kind>/<n>`（每 kind 独立递增，n 从 1 开始），登记 handle/id/类型与配额字节估算 |
| `release(key, force)` | 目标新增：回收不再被引用的运行时资产并归还 `[limits]` 配额 |
| `get(key)` | 返回 `(UntypedHandle, TypeId)` |
| `type_name(key)` / `key_of(id)` | 双向查找（目标采用强类型 `UntypedAssetId` 键取代 `Debug` 字符串键） |
| `looks_like_key(text)` | 是否以 `runtime:` 开头 |
| `list()` | （键，类型短名）列表，按键排序 |
| `to_value()` | `{count, total_bytes, by_type}` 汇总 |

**目标配额约束**：受 `[limits].max_runtime_assets` 与 `max_runtime_asset_bytes` 限制，防止脚本在 Rust 侧无限分配穿透 `memory_mb`。

### 2.7 `assets.rs`

扩展名 → 资产类型所有者表（Image/Gltf/WorldAsset/AudioSource/Font/TextureAtlasLayout）。用途：

- `load_handle` 阶段提前发现类型不匹配（如 `.png` 填进网格字段）；
- `asset.load`/`inspect` 预检与错误提示；
- 编译期断言各列出类型实现 `Asset`。

### 2.8 `log_buffer.rs`

**职责**：结构化日志环形缓冲（容量默认 2000），供 `log.*` 能力与结束报告读取。

| 成员 | 说明 |
|---|---|
| `LogEntry { t_ms, level, target, message, origin? }` | `t_ms` 为相对缓冲创建时刻的毫秒偏移；`origin` 形如 `lua:scripts/main.lua`（脚本写入时） |
| `push(level, target, message, origin)` | 满时淘汰最旧，`dropped` 计数 |
| `log(level, origin, message)` | 以 target=`script` 写入（脚本日志桥） |
| `info_from(origin, message)` | INFO 级脚本消息简写 |
| `tail(limit, min_level, filter)` | 按级别与子串过滤后取最新 `limit` 条（顺序：旧→新），返回（条目，被淘汰数） |
| `errors()` | 仅 WARN/ERROR |
| `len/clear` | 长度与清空 |
| `BufferLayer` | tracing Layer，将框架日志写入同一缓冲（需与 `LogBufferRes` 资源共享同一实例） |
| `parse_level` | 字符串 → `LogLevel`，非法 → `INVALID_PARAMS` |

**不变式**：`LogBufferRes`（资源）与 `Session.log` 必须指向同一缓冲实例，否则 tracing 层与 `log.tail` 会看到两个不同的环。构建时以克隆 `Arc` 共享（已编码，需回归测试）。

### 2.9 `project.rs`

**职责**：`project.toml` 的类型、解析（拒绝未知字段）、默认值、模板生成与静态检查。

结构（详见 [project-format.md](../project-format.md)）：

- `Project { project, window, permissions, scripts, time, render, limits }`，各节均可缺省；
- `ProjectInfo { name, entry, version="0.1.0", description="", dimension=D2 }`；
- `WindowConfig { title?, width=1280, height=720, resizable=true, vsync=true, transparent=false }`，`title` 为 `Option`（缺省时用项目名）；
- `permission` 常量与 `Permissions { grants }`：`grants(tag)` 支持 `"*"`；
- `ScriptsConfig { entries=[], timeout_ms=1000, memory_mb=64, watch=true, max_errors=50 }`；
- `TimeConfig { max_delta=0.25, fixed_delta=1/60, time_scale=1.0 }`；
- `RenderConfig { msaa=Off, power_preference="high" }`（已移除从未实现的 `max_fps`）；
- `LimitsConfig { max_entities=10000, max_runtime_assets=1024, max_runtime_asset_bytes=268435456 }`（新增会话配额）；
- `ProjectProblem { severity, path, message, hint? }`。

`check(root)`：未知权限标签警告；入口不存在/扩展名不支持/非相对路径报错。解析错误用 TOML span 估算行号加入 hint。

### 2.10 `type_index.rs` 之外的类型注册（engine.rs）

- `register_types`：为 `no_render` 模式显式注册常用类型（含 Handle 类型的 `ReflectHandle` 数据）并初始化 `Assets<Image/Mesh/StandardMaterial/ColorMaterial>`，使程序化资产在无渲染时仍可用；
- `register_defaults`：为 implements Default 但未声明 `#[reflect(Default)]` 的内置类型补 `ReflectDefault` 数据（供默认+补丁构造）。

**待修正**：部分类型（如 `Font`、`AudioSource`）在无渲染模式下的注册约束需按 Bevy 0.20 实际 trait 边界调整（非 Reflect 资产不能走 `register_type` 泛型路径）。

---

## 3. 帧循环与运行控制（`engine.rs`、`ctx.rs`、`bridge.rs`）

### 3.1 构建（`Engine::build`）

输入 `EngineConfig` + `Hosts { scripts, rpc_in, rpc_out }`，输出 `Engine { app, registry, config, output, report }`。

按模式组装插件：

| 模式 | 插件策略 |
|---|---|
| `windowed` | `DefaultPlugins` + 自定义 `LogPlugin`（共享日志层）、`AssetPlugin{file_path=asset_root}`、`ImagePlugin::default_nearest()`、带主窗口的 `WindowPlugin`；另有 RPC 时由 CLI 注入通道 |
| `headless` | `DefaultPlugins` 去掉 `WinitPlugin` 与 `PipelinedRenderingPlugin`，`WindowPlugin{primary_window: None, DontExit}`，`RenderPlugin{synchronous_pipeline_compilation: true, Automatic(WgpuSettings{power, backends: all})}`，自定义 runner |
| `no_render` | `MinimalPlugins`（关闭 `ScheduleRunnerPlugin`）+ Transform/Input/WindowPlugin（无主窗口）+ `register_types` |

构建顺序：日志缓冲（Arc 克隆共享）→ 插件 → `Session`（权限、模式、尺寸、帧上限、固定步长、退出截图、RPC 通道、来源默认）→ `ScriptHub`（装入宿主、错误上限）→ 资源初始化（RuntimeAssets、TypeIndexRes、PendingCaptures、EventQueue）→ 系统注册 → 渲染模式下创建离屏目标图像并插入 `HeadlessTarget`/`RenderDefaults` → 时间默认值 → headless/no_render 的 runner 与报告回收。

### 3.2 系统排序（目标七阶段主干管线，[ADR-0005](../adr/0005-agent-verification.md)）

> 注：当前代码基线为 `First` 单阶段双段布局（详见 [status.md](../status.md)）；目标演进将其迁移至下列横跨 `First`→`PreUpdate`→`Update`→`PostUpdate`→`Render` 的七阶段管线，消除输入/Transform 滞后与双轨复杂度：

```text
Phase 1 (First 前半): Control & Ingress（控制旁路响应 + rpc::pump + run_control）
Phase 2 (First 后半): TimeSystems（按 Phase 1 策略推进时间）
Phase 3 (PreUpdate):   Input Sync + On-Demand EventTaps（按 SubscribedEvents 过滤并同帧派发）
Phase 4 (Update/Fixed): Simulation Step（非暂停/步进帧：script_update + 受控 Rust 系统，sim_step++）
Phase 5 (PostUpdate):  TransformPropagate / UI Layout / Deferred Flush
Phase 6 (PostUpdate末): 稳定点结算（world_rev++、Pending::Step 结算、world.observe、异步事件、热重载）
Phase 7 (Render):      GPU 渲染与读回（绑定 session_id + world_rev）
PreStartup:            load_project_scripts（含依赖模块路径登记）
```

### 3.3 上下文生命周期（with_frame 与 Unwind 守卫）

`with_frame(world, f)` 与 `Origin`、`vm_busy`、`ActiveGuard` 全部采用 RAII `Drop` 守卫，保证即使 handler panic 经 `catch_unwind` 捕获（并置位 `world_tainted`）也能无条件归还 `Session`/`ScriptHub` 与清除忙态。VM 回调期间 bridge 仅暴露不含 `*mut ScriptHub` 的脚本安全上下文视图，从类型边界阻止重入。

### 3.4 时间与单步状态机

每帧 `run_control`：

| 条件 | 策略 | `update` 投递 |
|---|---|---|
| 暂停且无待步 | `ManualDuration(0)` | 否 |
| 暂停且有待步 | `ManualDuration(fixed_timestep)`，步数减 1 | 是 |
| 未暂停且配置固定 dt | `ManualDuration(fixed_dt)` | 是 |
| 其余 | `Automatic` | 是 |

步数来源：`app.step` 增加 `actions.steps`。`app.resume` 清零步数，Pending 的 Step 在下一轮 advance 时因步数清零而完成。`session.stepping` 记录“本帧是否步进帧”，供 `script_update` 与 `time.info` 读取。

帧上限逻辑（`limit_reached`）：帧号达到 `limit-2` 时若不忙且未完成则请求退出截图；达到 `limit` 且不忙且截图已结算则置退出码 0。退出经 `AppExit` 消息（windowed 交由 winit runner，headless 由自定义 runner 轮询 `should_exit`）。

退出码映射：`app.quit` 入口校验 `0..=255`（D-05 已闭环）；`code == 0 → Success`，其余取非零退出码。

### 3.5 Origin、权限与异常安全（ctx.rs）

`call_as` 流程：解析规格 → 检查 `control_plane_only` 与脚本权限标签 → `requires` 前提集中校验 → 参数解码 → RAII 守卫替换 `session.origin` → 以副本调用 handler → 自动恢复 origin → 记录统计。各检查层的先后以 [ADR-0002](../adr/0002-single-capability-registry.md) 冻结表的全序为准。

`with_vm`/`in_vm`：RAII 守卫置位 `vm_busy`，并使 bridge 在回调期发布不含 `*mut ScriptHub` 的脚本视图，从类型层杜绝 `script.*` 嵌套重入与别名冲突。

统计：`CallStats { calls, errors, by_origin, by_capability, last_error? }`，权限拒绝也计入。

### 3.6 bridge.rs

线程局部 `Cell<*mut EngineCtx>` + RAII `ActiveGuard`。`with_active` 无活动上下文时返回 `INVALID_STATE`。不变量见架构文档第 8 节。

---

## 4. RPC Pump 与 Pending（`rpc.rs`）

### 4.1 Pending 变体与控制旁路

| 变体 | 完成条件 | 失败/取消 | 最终结果（RPC & 终态事件） |
|---|---|---|---|
| `Screenshot { op_id, id, path, ascii, started, session_id, world_rev, for_exit }` | `PendingCaptures` 命中同 `op_id` 且 `(session_id, world_rev)` 匹配 | 30s → `TIMEOUT`；可取消（迟到回调丢弃） | `ScreenshotInfo` JSON（含 `session_id`/`world_rev`） |
| `Step { op_id, id, requested, completed }` | 在最后一个步进帧 Phase 6 稳定点完成，或已恢复运行 | 30s 无进展 → `TIMEOUT`；可取消并报告已完成步数 | `time.info` 结果 + `(session_id, sim_step, world_rev)` |
| `Load { op_id, id, path, asset_type, handle, started }` | 递归依赖状态 Loaded（脚本侧预加载进独立跟踪表） | Failed → `NOT_FOUND`；30s → `TIMEOUT`；可取消 | `{op_id, path, loaded:true, asset_type}` |
| `Scene { op_id, id, path, handle, transform, parent, started }` | 递归依赖 Loaded 后在帧安全点生成 `WorldAssetRoot` 实体 | Failed → `NOT_FOUND`；30s → `TIMEOUT`；可取消 | `{op_id, entity, path}` |

无论由 RPC 还是脚本发起，所有 Pending 终态均向脚本投递统一 `operation_completed`（及 `screenshot`/`asset_loaded`/`asset_load_failed`/`scene_spawned`）。

### 4.2 pump 算法（含 Phase 1 控制面旁路）

```text
1. drain 通道新请求，对控制面旁路请求（ping / app.info / app.stats / log.tail / log.errors / operation.status / operation.cancel）立即执行并回复
2. 其余请求按到达顺序入业务 inbox
3. 若有活跃写/步进 Pending：advance
   - Waiting → 本帧不再派发新的阻塞型业务请求
   - Done/Failed/Cancelled/TimedOut → 清 Pending、发终态响应并投递事件，再继续第 4 步
4. 循环：无 Pending 且 inbox 非空时 serve 下一条
```

### 4.3 响应规则

- `reply(id=None)`：不写协议行；失败只记日志；
- 错误响应：JSON-RPC code 取 `EngineError::json_rpc()`，message 为 `<lowercase_code>: <message>`，data 为完整错误 JSON；
- 写失败记 `bevy::log::error`，不中断循环。

## 5. 事件系统（`events.rs`，按需订阅过滤）

| 部分 | 说明 |
|---|---|
| Tap 列表（9） | KeyboardInput、KeyboardFocusLost、MouseButtonInput、MouseWheel、MouseMotion、TouchInput、CursorMoved、WindowEvent、GamepadEvent（已移除不可反射的 `UntypedAssetLoadFailedEvent`，D-07 已关闭；资产加载失败改走异步 `operation_completed`/`asset_load_failed`） |
| 按需 Tap 过滤 | 依据 `ScriptHub` 汇总的 `SubscribedEvents` 仅在存在活跃订阅时执行 `Local<World>` + `codec.to_json` 序列化，避免未订阅时对高频消息做无用开销 |
| 派生规则 | Keyboard→key_down/up；MouseButton→mouse_down/up（button）；CursorMoved→mouse_move（x/y/dx/dy，delta 为 Option 时取 0）；MouseWheel→wheel（x/y/unit） |
| 逻辑键提取 | `{"Character":"w"}` 展开为 `"w"` 的逻辑载荷字段 |
| 帧与异步事件 | `init`、`reload`、`unload`、`update`、`screenshot`、`operation_completed`、`asset_loaded`/`asset_load_failed`、`scene_spawned`、`ui_click` + 6 个便捷事件 |
| `catalog()` | 帧/异步/便捷事件 + 9 类消息的 `codec.describe` 卡片 |

**顺序保证（目标七阶段）**：Phase 1 注入的输入在同帧 Phase 3 同步资源并按订阅 Tap 分发；Phase 6 投递稳定点异步终态事件。

---

## 6. 截图（`screenshot.rs`）

| 部分 | 说明 |
|---|---|
| `request()` | 检查 Pending 互斥；选择目标（headless→`Screenshot::image(headless_handle)`，windowed→`primary_window()`，no_render→`UNSUPPORTED`）；经 `path_guard` 校验输出域；生成 `ScreenshotCaptured` 观察者实体；记录 `(op_id, session_id, world_rev)` 并置 Pending |
| `complete()` | 校验回读绑定 `(op_id, session_id, world_rev)` 与提交帧一致（拒绝过期/迟到读回）；建父目录；`try_into_dynamic` 转换；PNG 写盘（image crate png）；取字节数；可选生成预览 |
| ASCII 预览 | 宽 64 字符，纵横采样 1:2（字符宽高比），亮度公式 0.2126R+0.7152G+0.0722B，字符表 ` .:-=+*#%@` |
| 主色 | 通道右移 4 位分桶（4096 桶），取前 5，share 保留 3 位小数，hex 由桶中心×17 还原 |
| `make_target()` | RGBA8UnormSrgb 目标纹理 + `COPY_SRC \| RENDER_ATTACHMENT` |
| 默认路径 | `<project>/.pure/screenshots/frame-<NNNNNN>.png`（无项目时用 CWD 受控子目录） |

**待修正**：`On` 类型导入在当前 Bevy 版本中需显式路径；`Screenshot` 类型路径需按 0.20 实际模块调整。

---

## 7. 能力组的技术分工

能力实现细节见 [capability-spec.md](capability-spec.md)；此处仅记录跨组共性：

| 组 | 关键技术 |
|---|---|
| `system` | 从注册表生成清单/契约；裸名经 `suggest` 解析；`call` 透传当前 Origin |
| `app` | 会话状态读写；窗口经 `PrimaryWindow` 查询；渲染器信息经 `RenderAdapterInfo` |
| `registry` | TypeIndex 分页与过滤；描述卡片合成 Codec 输出 + 分类型额外字段 |
| `world` | `agent_entities` 排除引擎自有与资源实体；查询为全量过滤（见规格的性能说明） |
| `time` | `Time`/`Time<Real>`/`Time<Virtual>`/`Time<Fixed>` 资源读写；设置类能力目标归属 `engine.control` |
| `log` | 直接写缓冲（避开 tracing 级别过滤）；脚本来源标注 |
| `render` | `ClearColor` 资源、`RenderDefaults` + 相机 `Msaa` 组件、`GlobalAmbientLight` 资源 |
| `asset` | 统一 `path_guard` 资产域校验、扩展名所有者、Pending 加载、程序化资产注册与配额/回收 |
| `scene` | 两遍恢复（校验/构建 → 生成/挂接 + 组件内实体重映射）；Pending 场景生成；保存走输出域 `path_guard` |
| `input` | 消息写入 + `ButtonInput` 资源同步；光标/滚轮累积资源同步；目标归属 `input.inject` |
| `audio` | `AudioPlayer` + `PlaybackSettings` 生成与 sink 控制；`requires: audio` |
| `script` | 经 `ScriptHub` 转发；变更能力收敛为 `ControlPlaneOnly`（废除 `script` 权限标签） |
| `operation`（规划） | 控制面旁路查询与取消挂起中的 `op_id` |
| `collision` / `ui` | 扩展组件 `PureCollider2d`（Phase 5 后复用 `GlobalTransform`）与预制节点/按钮工厂 |

---

## 8. 文档与代码的同步规则

- 新增模块 → 在本文件加一节；
- 新增 Capability → 在 [capability-spec.md](capability-spec.md) 加条目并登记参数/结果表；
- 改变默认值、钳制范围、错误码 → 同步更新规格与测试清单；
- 改变帧顺序、Pending 语义、权限标签 → 同步更新架构文档与 ADR（如有取舍变化）。

---

## 9. 模块决策追溯表

| 模块/机制 | 台账编号 | 讨论入口 |
|---|---|---|
| `pure_spec` 独立契约 | T-02 | 先讨论契约边界，再讨论字段细节 |
| 注册表类型擦除与 Schema 生成 | T-03 / T-04 | 任何“绕过注册表”的例外先登记 |
| 结构化错误 | T-05 | 以错误样本调整 hint/details，而不是加日志 |
| 三种模式构建 | T-06 | 模式行为差异应收敛到 `requires` 与显式检查 |
| 帧管线（代码基线为两段式，目标为七阶段） | T-07 | 顺序变化必须有确定性回归用例 |
| EngineCtx/bridge | T-08 / T-09 | 出现内存安全信号立即复审，不带病扩功能 |
| RPC Pending | T-10 | 先量等待时长，再谈并行 |
| 确定性单步 | T-11 | 阈值与步数语义见 capability-spec |
| Reflect Codec / TypeIndex | T-12 / T-13 / T-17 | 热点混合层与缓存失效的演进路径见 evolution 案例 B |
| 脚本组件与拼写保护 | T-18 / T-19 | 先收集误判样本，再改阈值或改为显式声明 |
| 运行时资产键与扩展名表 | T-20 / T-21 | 持久化需求出现时另立存档设计 |
| 通用 world 查询 | T-22 | 先加索引/缓存，保留通用 API |
| JSON 快照 | T-23 | 不是长期存档标准 |
| 输入注入 | T-24 | 与真实窗口同路是不可让步的等价性要求 |
| 截图文本预览 | T-25 | 纯文本 Agent 是首要受众假设 |
| 脚本隔离/宿主抽象 | T-26 / T-27 | 规模或语言数变化时复审 |
| 事件双层模型 | T-28 | 派生规则变更必须更新事件目录测试 |
| 超时/内存与热重载 | T-29 / T-30 | 信任模型变化时优先升级隔离等级 |

## 10. 本轮补强与后续管线迁移注记

- 当前已验证基线：`PureCollider2d` 与 `collision.overlap_2d` 已落地（当前在 `First` 阶段为保证立即可用采用了沿祖先链计算世界空间 AABB 的临时方案）；UI 能力基于 Bevy 节点和按钮，激活事件进入事件队列；单步在最后一个步进帧的脚本更新完成后结算 Pending。
- 后续管线对齐目标：迁移至 [ADR-0005](../adr/0005-agent-verification.md) 七阶段管线后，Phase 5 `TransformPropagate` 在查询前就绪，`collision.overlap_2d` 直接复用 `GlobalTransform`，`PureCollider2d` 从隐藏过滤放开为公开扩展组件。
