# 反射 JSON 与组件数据模型设计

## 1. 目的

Agent 与脚本不应为每个 Bevy 组件手写绑定。PureEngine 通过 Bevy `TypeRegistry` 与 Reflect 元数据，把组件读写统一映射为 JSON，并提供比 Rust 内存布局更适合文本操作的约定。

本设计只适用于已注册且可反射的类型。未注册类型、不可反射字段或无法建立默认值的类型，应返回结构化错误，而不是静默跳过或生成不完整对象。

## 2. 类型发现与 TypeIndex

`TypeIndex` 从 `AppTypeRegistry` 构建缓存，维护：

- `TypeId -> TypeEntry`；
- 完整类型路径索引；
- 短名索引；
- 大小写不敏感短名索引。

`TypeEntry` 包含：

- `type_id`
- `type_path`
- 人类可读短名，如 `Transform`、`MeshMaterial3d<StandardMaterial>`
- 类型分类：`Component`、`Resource`、`Message`、`Type`
- 文档注释（来自 `reflect_documentation`）

### 2.1 类型分类规则

一个类型可能同时拥有 `ReflectComponent`、`ReflectResource` 或 `ReflectMessage` 数据。分类必须按以下优先级判定：

1. 有 `ReflectResource` → `Resource`
2. 否则有 `ReflectMessage` → `Message`
3. 否则有 `ReflectComponent` → `Component`
4. 否则 → `Type`

理由：Bevy 中资源与消息以实体形式存储，注册资源/消息时也会带来组件反射能力。若先判定 Component，会把资源和消息误列为普通组件，导致 `world.spawn`、`registry.components` 与资源接口语义混乱。

### 2.2 名称解析

调用方可以使用：

- 短名：`Transform`
- 完整路径：`bevy_transform::components::transform::Transform`
- 大小写不敏感短名：`transform`

若短名对应多个类型，返回 `NOT_FOUND`，并在 `details.suggestions`（键名统一见 protocols §6） 中列出完整路径，要求调用方使用完整路径。

短名生成规则：去除模块路径，保留必要的泛型参数并缩短泛型参数路径。例如：

```text
bevy_pbr::mesh_material::MeshMaterial3d<bevy_pbr::pbr_material::StandardMaterial>
→ MeshMaterial3d<StandardMaterial>
```

### 2.3 缓存失效

`TypeIndexRes` 缓存索引与注册表版本令牌：任意类型注册/按需注册 `ComponentId`/显式失效操作递增令牌，令牌变化时重建索引。条目总数失效键废弃（「数量不变、内容替换」不可检，且按需注册改变注册表时总数口径自相矛盾）。令牌为会话内单调递增整数，不持久化。

## 3. 实体引用

实体在 JSON 中表示为：

```text
"<index>v<generation>"
```

例如 Bevy 0.20 首代实体可能是 `4v0`。索引复用后代数变化，旧引用应返回 `STALE_ENTITY`，并在可用时通过 `details.current` 给出当前占据该索引的新引用。

**编码公式（Step4 冻结，与代码一致）**：`"<index_u32>v<generation_u32>"`，其中 generation 为 `EntityGeneration::to_bits()` 的无符号整数直写（不做位宽变换），解析以 `from_bits` 往返。Bevy 0.20 首代 generation 的 `to_bits()` 为 0，故新实体呈 `Nv0`——此为上游实现事实而非本项目承诺，升级时须以探针复核。解析严格度：仅接受十进制无符号整数、前导零拒绝（`"04v0"` 非法）、溢出 u32 拒绝、负号/空格/`+` 前缀拒绝。

可接受输入：

| 输入 | 语义 | 标记 |
|---|---|---|
| `"4v0"` | 精确匹配索引与代数 | 规范形态，输出恒用此式 |
| `"4"` | 当前占据索引 4 的实体 | **弃用中**：丧失 ABA 保护，Schema 标 `deprecated: true`，新代码禁用 |
| `4` | 当前占据索引 4 的实体 | 同上弃用 |

裸索引保留仅为存量兼容（只读便利面），写路径在弃用窗口结束后收紧为拒绝（窗口与版本见 roadmap 待决）；在那之前文档「提示优先精确 ID」不再作为唯一防线，Schema 弃用标记为可执行约束。

设计约束：

- 不接受负数、浮点尾随字符或多余 `v`、前导零与溢出（见上）；
- 代数不匹配不能自动重定向到新实体；
- 资源实体和引擎内部实体：枚举（`world.entities/query`）过滤只是界面层，**准入层同样拒绝**——`world.get/set/remove/despawn` 对资源实体与 `EngineOwned` 等内部实体一律拒绝并回 `INVALID_PARAMS`（details `{reason:"internal_entity"}`），猜测 ID 直查不可达；父子环校验为规范语句：`reparent` 挂父前拒绝成环（`INVALID_PARAMS`，details `{reason:"parent_cycle"}`）；非递归 `despawn` 孤儿语义冻结为「子实体解除 `ChildOf` 后存活为根节点」，不再写「待验证」。

## 4. JSON 值约定

| Rust/Bevy 类型 | 接受输入 | 输出 | 备注 |
|---|---|---|---|
| 结构体 | 对象；缺失字段取默认值 | 完整对象 | 写入即补丁 |
| 枚举 | `"Variant"` 或 `{"Variant": payload}` | 同上任一规范形态 | 单元变体优先输出字符串 |
| `Option<T>` | `T` 或 `null` | `T` 或 `null` | `null` 写入时需区分“设为 None”与“字段缺失” |
| Vec/数组 | JSON 数组；部分向量也接受对象 | 数组 | 长度必须符合目标类型 |
| `Vec2/3/4` 等向量 | `[x, y, z]` 或 `{"x": ..., "y": ...}` | 数组 | 对象形态只覆盖写出的分量 |
| `Quat` | `{x,y,z,w}`、`[x,y,z,w]`、`{"euler_deg": [x,y,z]}`、`{"axis_angle": [ax,ay,az,deg]}` | `{x,y,z,w}` | 角度输入需明确为度 |
| `Color` | `"#rrggbb[aa]"`、CSS 颜色名、`[r,g,b]`、`[r,g,b,a]` | `[r,g,b,a]`，0..1 | 数组元素大于 1 时按 0..255 解释 |
| 单字段元组结构体 | 内层值 | 内层值 | 如 `Text2d("hello")` 写成 `"hello"` |
| `Entity` | `"4v0"`、`"4"`、`4` | `"4v0"` | 见第 3 节 |
| Handle | 路径字符串或 `runtime:<kind>/<n>` | 路径或运行时键 | 见第 7 节 |
| 基本类型 | JSON 标量 | JSON 标量 | 通过反射叶子类型处理 |

必须注意：JSON 数字在 Rust 目标类型为浮点或整数时可能发生精度与范围转换。编解码器应拒绝明显越界或不可表示的值，而不是截断后假装成功。当前实现细节仍需通过类型表驱动测试补齐。

## 5. 两阶段读写（[ADR-0003](adr/0003-reflection-json-and-script-components.md) 修订）

反射写入分两阶段，避免在持有可变组件借用时访问 World：

### 阶段 A：`resolve_refs`

- 输入：`&World`、目标 `TypeInfo`、原始 JSON、字段路径；
- 校验 Entity 是否存活；
- 加载或查找 Handle，并检查资产类型是否匹配；
- 输出**类型化中间结构 `ResolvedValue` AST**（禁止再向普通 `serde_json::Value` 写入 `"$entity"`/`"$handle"` 哨兵键，彻底消除用户输入撞键与标记泄漏风险）；
- 收集已加载的 `UntypedHandle`。

### 阶段 B：`apply`

- 输入：目标反射值、阶段 A 输出的 `ResolvedValue`、句柄列表；
- 不访问 World；
- 按补丁语义填充字段（结构体/Map 递归补丁，List/Set 整体替换）；
- 未知字段、类型错误和枚举变体错误应包含字段路径与建议。

读取通过 `to_json` 生成规范输出。句柄输出仅允许使用 `runtime:` 键或资产路径；无法命名的句柄不得输出不可回写的 `{"$asset": "..."}` 占位对象，而应按第 14 节规则返回结构化错误。

## 6. 默认值策略

新建组件时，写入不是“完整对象替换”，而是“默认值 + 补丁”：

1. 若类型注册了 `ReflectDefault`，使用它；
2. 否则按结构体/元组结构体/枚举结构递归组装字段默认；
3. 若字段类型不可反射或缺少必要默认信息，返回参数错误并提示需要显式提供该字段；
4. 若类型存在 `ReflectFromReflect`，用它把动态结构转换成具体 Rust 值。

现有值更新（`world.set`、资源补丁）则先复制当前值，再应用 JSON 补丁，防止未写字段被重置为默认值。

需要注意的风险：

- 某些 Bevy 类型的默认语义不等于“spawn 时最合理”，例如相机和光照类型应由 `registry.describe` 暴露默认值，Agent 可据此显式设置；
- Permission/required components 会在插入组件时由 Bevy 自动补齐，调用方应以 `world.get` 的结果为准；
- 枚举默认变体的选择不能成为隐式陷阱，应通过类型卡片对外展示。

## 7. 资产引用与运行时键

### 7.1 文件资产

文件资产按相对 `assets/` 根目录的路径引用。Handle 字段可接受路径字符串。编解码器会依据目标 Handle 的资产类型检查扩展名所有者，不匹配时直接报错，例如把 `.png` 放入网格字段。

### 7.2 扩展名所有者表

当前设计维护以下映射：

| 资产类型 | 扩展名 |
|---|---|
| `Image` | png, jpg, jpeg, webp, gif, bmp, tga, tif, tiff, exr, hdr, dds, ktx2, qoi, pnm, ico |
| `Gltf` | glb, gltf |
| `WorldAsset` | scn, ron |
| `AudioSource` | ogg, wav, flac, mp3, aac, mp4 |
| `Font` | ttf, otf, woff, woff2 |
| `TextureAtlasLayout` | atlas |

该表仅用于类型检查、错误提示和 `asset.load` 的类型预检，不替代 Bevy 对具体格式的加载支持。

### 7.3 运行时键

程序化创建的资产没有文件路径，使用：

```text
runtime:<kind>/<n>
```

例如 `runtime:mesh/1`、`runtime:material/3`、`runtime:texture/2`。

规则：

- 序号按 kind 独立递增，运行内不复用；
- 运行时键只在本次运行有效，重启后失效；
- 写入 Handle 字段时必须校验目标资产类型，不同类型复用同一键应报错；
- `to_json` 输出 Handle 时，若已登记运行时键，优先输出键；
- **回收与配额（[ADR-0006](adr/0006-security-boundaries-and-extension-layers.md) 目标设计）**：规划 `asset.release` 显式回收不再使用的 `runtime:` 键（若仍被存活实体 Handle 引用或引用计数未清零则拒绝或标记待清理），并受 `[limits]` 会话资产数量与字节总配额约束；`by_id` 索引应使用 Bevy 强类型 `UntypedAssetId` 值键而非 `Debug` 字符串拼接。

### 7.4 路径边界

所有路径校验统一收敛到核心路径安全服务（[ADR-0006](adr/0006-security-boundaries-and-extension-layers.md)）：

- 拒绝绝对路径、`..` 路径段及 `canonicalize` 后逃逸目标域的符号链接；
- 读取资产以 `<project.root>/assets` 为边界；脚本以 `<project.root>/scripts` 与 `tests` 为边界；
- 场景保存、截图等输出路径锁定在受控输出域（`<project.root>/.pure/` 等），硬禁止覆盖 `project.toml`、`AGENTS.md`、`scripts/`、`tests/`、`assets/`（详见 [project-format.md](project-format.md)）。

## 8. 组件分类：Rust 组件与脚本组件（[ADR-0003](adr/0003-reflection-json-and-script-components.md) 修订）

`world.spawn`、`world.set`、`world.get`、`world.query` 等能力统一接收组件名映射：

```json
{
  "components": {
    "Transform": { "translation": [0, 0, 0] },
    "Velocity": { "x": 120, "y": 0 },
    "script:State": { "phase": "idle" }
  }
}
```

名称解析规则：

1. **显式脚本命名空间（可选，目标设计）**：若名称以 `script:<Name>` 开头且 `<Name>` 为合法标识符，直接进入脚本组件通道，绕过拼写相似度启发式并彻底隔离上游 Rust 类型重名风险；
2. 若名称在 `TypeIndex` 解析为已注册的 Rust 组件：
   - **隐藏命中回落**：若命中类型属显式隐藏集 `INTERNAL_COMPONENTS`（见 §11），该名称**不**按 Rust 组件处理，回落为脚本组件通道（等价于显式 `script:` 前缀），使「显式隐藏集」在分类全程生效——此前仅第 4 步收窄比对集、第 2 步仍先拦截同名脚本组件的半截收窄废弃；
   - 若因运行模式黑名单（如 `no_render` 下的渲染/音频组件）禁止，返回 `UNSUPPORTED`；
   - **按需注册 `ComponentId`**：若类型具备 `ReflectComponent` 且不在模式禁止清单内，但当前 World 尚未分配 `ComponentId`（Bevy 懒注册所致），分类阶段按需注册，不再依赖易漏的手工白名单；
3. 若解析为资源、消息或普通类型，拒绝作为实体组件写入，并提示正确接口；
4. 若名称未注册：
   - 必须是合法标识符；
   - **公开集拼写保护**：仅与**非隐藏（non-`HIDDEN`）公开组件**比对 Jaro-Winkler 相似度，若 `>= 0.85` 视为疑似拼写错误并拒绝，同时给出建议；内部隐藏类型不参与拦截；
   - 否则创建脚本组件。

后续还将提供可选的脚本组件 Schema 声明文件支持（见 [architecture-review-followup.md](architecture-review-followup.md)）；当原生升级引入与未加前缀的既有脚本组件同名的新 Rust 组件时，必须报告明确冲突并提供迁移指引，而非静默改变读取行为。

## 9. 脚本组件

脚本组件存储在单个 `ScriptComponents` 组件的 `BTreeMap<String, Value>` 中：

- 对象值按顶层字段合并；
- 非对象值整体替换；
- 组件名必须是标识符；
- 与 Rust 组件共享 `get/set/remove/query` 语义；
- 不进入 Rust 类型系统，不支持 Bevy 原生变更检测；
- 需要高频、强类型或系统间协作的组件，应定义为 Rust 组件。

脚本组件是 JSON 数据容器，而不是任意脚本对象序列化器。脚本运行时不得把宿主对象、函数或 Cyclic 引用直接塞入其中；进入引擎边界前必须先转换为普通 JSON 值。

## 10. 资源读写

资源以类型名寻址：

```json
{ "name": "ClearColor" }
{ "name": "ClearColor", "value": "#001133" }
```

实现路径：

1. 在 TypeIndex 中按 `Resource` 分类解析；
2. 从 `World.components()` 获取 ComponentId；
3. 通过 `World.resource_entities()` 找到资源实体；
4. 用反射读取当前值；
5. 写入时复制当前值、应用补丁，再写回资源实体。

资源未初始化时应返回 `INVALID_STATE` 并提示先通过 `registry.resources` 查看可用资源；不能把资源不存在伪装为默认值。

## 11. 类型卡片与组件可见性（`registry.describe`）

单个类型的卡片应包含：

- 规范名称与完整类型路径；
- 分类、领域类别与**契约稳定等级**（核心稳定组件 vs 随 Bevy 底座演进类型）；
- 文档摘要；
- 字段列表与可接受形态；
- 默认值的 JSON 形态；
- 是否为资产相关类型；
- 对组件而言，其直接必需组件与当前模式下是否可用；
- 是否为内部实现细节类型。

**可见性规则（[ADR-0006](adr/0006-security-boundaries-and-extension-layers.md) 修订）**：废除以 `pureengine::` 包路径一刀切隐藏组件的规则，改为维护显式内部组件白名单 `INTERNAL_COMPONENTS`（`EngineOwned`、`ScriptComponents`、`ScriptOwned` 等纯基础设施）。`PureCollider2d` 等引擎扩展玩法组件默认可见，参与 `world.get`/`registry.components`/`scene.snapshot`。内部实现细节类型默认从列表中隐藏，仅排障搜索可见。

## 12. 数据模型待落地工程项（[ADR-0003](adr/0003-reflection-json-and-script-components.md) 冻结决议）

以下原“已知风险”已在架构层面冻结决议，待代码实现逐项对齐（现状差异见 [status.md](status.md)）：

1. **反射写入原子性**：`world.spawn`/`world.set`/`scene.restore` 保持全量构建失败回滚；`world.remove` 补齐移除前必需组件依赖图预检，实现一致的原子性。
2. **列表整体替换（自定义 MergePatch-PureEngine，Step4 冻结改名）**：冻结 `List`/`Set` 写入采用**整体替换**语义，取代原容易引发跨索引字段混并的“索引补丁+截尾”。本模型俗称 RFC 7396 但不等于标准：`null` 在 Option 字段为置 None（非删键）、Map 靠显式删除编码删键、数组分 List（替换）与定长 Array（逐索引）两义。完整代数见 §13.1 补丁代数表，不再以标准名代替定义。
3. **禁止 `$asset` 占位泄漏**：全面落实第 14 节规范，不可命名句柄直接报结构化错误而非输出 `{"$asset": ...}`。
4. **快照组件内实体重映射与空实体保留**：`scene.snapshot` 保留参与 `ChildOf`/`Children` 层级的空实体；`scene.restore` 经反射重写所有组件字段内的 `Entity` 引用，无法映射的外部实体明确报错。
5. **默认值构造性能基准**：在 M5+ 基准测量前不做无据优化，热点类型必要时按 [evolution.md](evolution.md) 案例 B 引入“反射兜底 + 热点手写”混合层。
6. **不可反射字段**：类型卡片显式标出受 `#[reflect(ignore)]` 限制的字段，写入未知字段绝不静默忽略。

## 13. Codec 逐类型行为矩阵（目标规范）

### 13.1 写入方向（JSON → Reflect）

| 目标形态 | 接受 | 长度/形状错误 | 补丁语义 |
|---|---|---|---|
| Struct | 对象 | 非对象且不是单字段新类型时为参数错误 | 只覆盖出现的字段；未知字段错误带 `details.fields` |
| TupleStruct（单字段） | 内层值或单元素封装均落到内层 | — | 内层按其自身规则 |
| TupleStruct（多字段）/Tuple | 数组 | 长度不等于字段数 → 错误 | 逐项补丁 |
| List | 数组 | 非数组 → 错误 | **整体替换（MergePatch-PureEngine，L2 修订目标；当前代码仍为索引补丁+截尾，见 §12）**：列表整体替换为输入数组各项（每项按默认+补丁构造），彻底消除元素删改错位混并 |
| Array | 数组（可短于目标长度） | 超长 → 错误 | 逐索引补丁，尾项保持原值 |
| Map | 对象 | key/value 类型未知时错误 | 按 key 合并：已有 key 补丁、新 key 新建；**删键**用显式编码 `{"$delete": ["key", ...]}`（值为待删键数组，与普通字段互斥）；普通合并入参永远不删键（先读全量再整表重写亦可） |
| Set | 数组 | 元素类型未知时错误 | 整体替换集合内容 |
| Enum | 字符串或单键对象 | 变体缺失/载荷形状错误时指出所需形态 | 整体切换到目标变体 |
| Option | `null` 或内层值 | — | `null` 写 None；缺失字段不触碰（由上层保证） |
| 叶子（数值/布尔/字符串/字符） | JSON 标量 | 类型不符 → 错误（含期望类型名） | 整数接受 `1.0`、拒绝 `1.5`（`normalize_number`） |
| Opaque（无专用处理） | 任意 JSON 经 `ReflectDeserialize` | 反序列化失败 → 参数错误（错误文本放入 hint） | 整体替换 |

### 13.1.1 补丁代数总表（Step4 冻结，MergePatch-PureEngine）

| 形态 | 基底 | 缺失字段 | `null` | 删除路径 | 长度不匹配 | 失败原子性 |
|---|---|---|---|---|---|---|
| Struct | 新建=默认、更新=现值 | 保持基底值 | Option 字段置 None；非 Option 字段 `null` → 参数错误 | 无直接删除；写回默认值即重置 | — | 单组件全有全无 |
| Map | 现值（更新）/空（新建） | 新 key 新建、旧 key 保持 | value 为 `null` → 参数错误（须用 `$delete`） | `{"$delete":[...]}` | — | 单组件全有全无 |
| List / Set | 输入数组整体 | — | 元素 `null` 按元素类型规则 | 整体替换即删除 | 非数组 → 错误 | 单组件全有全无 |
| 定长 Array | 现值逐索引 | 超出输入长度的尾项保持 | 元素 `null` 按元素规则 | 无（尾项保留） | 超长 → 错误；短于目标合法 | 单组件全有全无 |
| Tuple/多字段 TupleStruct | 现值逐项/默认 | 长度必须精确，缺项 → 错误 | 逐项按各自规则 | 无 | 不等长 → 错误 | 单组件全有全无 |
| Enum | 目标变体整体切换 | 变体载荷按该变体规则 | — | — | 变体缺失 → 错误并提示形态 | 单组件全有全无 |
| 脚本组件 | 现值（顶层合并） | 新键加入、旧键保持 | 任意 JSON 值（含 `null`）为普通值 | `world.remove` 或整键替换 | — | 顶层合并；嵌套对象整体替换（与 Rust 深合并不同，接口层以组件名是否带 `script:` 区分不可达——统一深度见待决，当前保留双语义并在 `describe` 结构化声明） |

新建 vs 更新同载荷异结果（默认底 vs 现值底）与 `world.set` 对缺失组件以默认值新建均为**既定契约**，`registry.describe` 须以结构化 `patch_base: "default"|"current"` 字段声明，禁止只写散文。混合载荷（Rust+脚本）原子性：Rust 部分全量构建后落盘、脚本部分随后写入且无失败路径——承诺粒度为「Rust 部分原子、脚本部分尽力」，规格不再声称整批回滚。

### 13.2 读取方向（Reflect → JSON）

| 来源 | 输出 |
|---|---|
| Struct | 完整字段对象（字段顺序为声明顺序） |
| 单字段 TupleStruct | 内层输出 |
| 多字段 TupleStruct/Tuple/List/Array/Set | 数组 |
| Map | 对象（key 按其 JSON 形态） |
| Enum | 单元变体输出字符串；结构体/元组变体输出单键对象 |
| Vec/Quat/Color | 见第 4 节；数值写出前经 `trim` 去除 f32→f64 噪声（保留 6 位小数） |
| Handle | 优先运行时键；其次资产路径；两者皆无时按第 14 节报错（**禁止**输出 `{"$asset": "<Debug>"}` 占位） |
| Opaque 叶子 | 对应标量；无法表达的值走 `ReflectSerialize` 回退 |

### 13.3 特殊形态的细节规则

- **向量对象形态**：`{"x": 1}` 只改 x，其余分量取目标当前值（新建时取默认向量对应分量）。
- **旋转**：四元数输出恒为 `{x,y,z,w}`；输入支持角度制 `euler_deg`（按 XYZ 欧拉角，单位度）与 `axis_angle`（单位度，轴不能为零向量，错误路径指向该字段）。
- **颜色**：输入 `csscolorparser` 接受的名称与 `#rgb/#rrggbb/#rrggbbaa`；数值数组元素解释冻结：全部分量 ∈ [0,1] 按 0..1；任一分量 >1 且 ≤255 按 0..255 整组缩放；分量 >255 → 参数错误（拒绝静默改义，HDR 合法值 `[2,0,0]` 在 0..1 解释下本即合法值、不触发缩放，仅当整组被判为 0..255 口径时才改义——判别以「是否存在 >1 分量」为唯一规则并写入类型卡片）；输出恒为 0..1 数组（sRGB 分量，alpha 缺省为 1）。
- **数值往返（Step4 冻结）**：读出 `trim` 保留 6 位小数仅为展示层格式化，**快照与 `scene.save` 写出全精度**（f64 直写），禁止以展示精度落盘导致小步长往返漂移；`world.get` 返回展示精度但写入接受全精度输入。
- **Opaque 回退明示**：无专用处理的叶子类型经 `ReflectDeserialize`，其接受形态为该类型 `FromStr` 文本当量（实现经 `to_string + from_str`）而非结构化 JSON——此事实须写入 `registry.describe` 的字段 `accepts`（标 `opaque_from_str: true`），Agent 据此知道该填文本。`#[reflect(ignore)]` 字段：读出**省略**、写入按未知字段拒绝且**不列入** `details.fields` 可写候选（另以 `details.ignored_fields` 列出），类型卡片标 `writable:false`。
- **Entity**：写入先经阶段 A 解析；裸索引输入在写入后输出精确形态，调用方能据此发现规范名变化。
- **Handle 阶段 A**：字符串才可进入句柄解析；先查运行时键并校验目标资产 TypeId，不匹配给出“所需类型”；文件路径按扩展名所有者先行校验，再交给 `LoadFromPath`；资产服务器缺失（no_render 且非运行时键）→ `INVALID_STATE`。

### 13.4 类型描述输出结构（`codec.describe`）

```json
{
  "name": "Transform",
  "type_path": "bevy_transform::components::transform::Transform",
  "description": "…",
  "accepts": "…",
  "default": { "present": true, "value": { "translation":[0,0,0], "…": "…" } },
  "fields": [ { "name": "translation", "description": "…", "accepts": "…" } ],
  "variants": [ … ],
  "variant_details": [ … ]
}
```

字段 `accepts` 由 `accepts(info)` 生成：实体、向量、四元数、颜色、集合与枚举分别给出可写形态说明；枚举会列出全部变体名。

### 13.5 组件写入的原子性细则

- `world.spawn`：分类 → 逐个 `build`（默认+补丁，含引用解析）→ 全部成功后才 `spawn`，随后 `write_all`；任一 build 失败不留实体。
- `world.set`：先分类，再逐个 `prepare`（现值补丁），全部成功后统一写回；脚本组件在 Rust 组件落盘后写入（脚本值本身无校验失败路径）。
- `scene.restore`：全部行 build 完成且父引用、组件内 `Entity` 引用重映射校验通过后才开始 spawn，第二遍统一挂接父子关系并重写组件内部实体引用。
- `world.remove`：**目标规范为全原子移除**（执行移除前先检查移除集合后是否破坏 Bevy `required` 依赖关系，若会破坏则整体拒绝；当前代码基线为非原子逐项移除，列为待对齐工作项）。

## 14. 句柄读回的规范（已冻结，待代码对齐）

1. 运行时已登记句柄 → 输出其运行时键；
2. 有路径的句柄 → 输出路径字符串（带子资源标签时保留 `#Label`）；
3. 两者皆无 → 禁止输出 `$asset` 调试占位对象，返回 `INTERNAL`（或明确的不可序列化资产错误）并说明“句柄无可命名引用”，避免生成不可回写的伪值（当前代码若仍存在 `$asset` 占位输出，按 [architecture-review-followup.md](architecture-review-followup.md) 列入替换清单）。

## 15. 复议记录（2026-12-16 第二轮架构自省）

> 以下三项按 [evolution.md](evolution.md) §4 模板登记，状态为**待决策**；上文规则未改动。

### R1 颜色的 HDR 往返

- **指向决策**：§4 与 §13.3 的颜色规则；T-15。
- **新事实**：输出恒为 0..1 的 sRGB 数组，而 Bevy 的线性颜色可以大于 1（例如自发光）。按现行规则，`[2, 0, 0]` 含有大于 1 的分量，会被判为 0..255 口径并缩放成约 `(0.008, 0, 0)`；读回一个 HDR 颜色再原样写回，颜色会改变。§13.3 对「分量大于 255 则报错」与「HDR 合法值 `[2,0,0]` 不触发缩放」的表述互相矛盾。
- **被证伪的假设**：「颜色都可以表示为 0..1 的 sRGB 数组」。
- **备选对比**：维持现状（HDR 颜色无法往返）；输出时对超出 0..1 的值改用带标记的对象形态（如 `{"linear": [r, g, b, a]}`），输入端照单接受（建议）；一律输出线性值（会改变所有存量的读回结果，属 L2）。
- **最小实验**：对 `StandardMaterial` 的自发光字段做一次读回再写入的往返测试，比较前后值。
- **影响面**：Codec 的颜色分支、类型卡片的 `accepts` 说明、`world.get` 与 `scene.snapshot` 的输出。
- **回滚**：只涉及 Codec 分支与文档。

### R2 脚本组件与 Rust 组件的合并深度

- **指向决策**：§9 与 §13.1.1 中脚本组件「顶层合并、嵌套对象整体替换」的规则。
- **新事实**：同一个 `world.set` 调用里，Rust 组件按字段递归补丁，脚本组件只在顶层合并；两者的区别只在组件名是否带 `script:` 前缀，调用方很容易按同一种语义理解。
- **待决策的问题**：统一为递归补丁，还是统一为顶层合并。§13.1.1 已把这一项列为待决，此处只登记，不预设结论。
- **最小实验**：统计六示例中有多少脚本组件写入依赖顶层合并语义，作为选择依据。
- **影响面**：`ScriptComponents::set`、快照往返、模板示例。

### R3 Map 删键的哨兵编码

- **指向决策**：§13.1.1 中 `{"$delete": [...]}` 的删键编码。
- **新事实**：ADR-0003 已禁止在 JSON 中使用 `$entity`/`$handle` 哨兵键，理由是用户输入可能撞键、标记可能泄漏。`$delete` 是同一类哨兵：键为字符串的 Map 无法包含名为 `$delete` 的键。
- **备选对比**：维持 `$delete`（只有键恰为 `$delete` 的 Map 受影响）；删键一律走「读全量、删键、整表重写」，不提供哨兵（建议；§13.1.1 已允许这种方式）；改用包装对象区分数据与操作（契约面变大）。
- **影响面**：Map 类型的写入分支、类型卡片的 `accepts` 说明。
- **回滚**：只涉及 Codec 分支与文档。
