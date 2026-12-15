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

若短名对应多个类型，返回 `NOT_FOUND`，并在 `details.candidates` 中列出完整路径，要求调用方使用完整路径。

短名生成规则：去除模块路径，保留必要的泛型参数并缩短泛型参数路径。例如：

```text
bevy_pbr::mesh_material::MeshMaterial3d<bevy_pbr::pbr_material::StandardMaterial>
→ MeshMaterial3d<StandardMaterial>
```

### 2.3 缓存失效

`TypeIndexRes` 缓存索引与注册表类型数量。当数量变化时重建索引。该策略简单，但不能检测“数量不变、内容替换”的极端情况。v1 接受这一限制；若未来插件支持热替换类型注册，需要改用版本令牌或显式失效。

## 3. 实体引用

实体在 JSON 中表示为：

```text
"<index>v<generation>"
```

例如 Bevy 0.20 首代实体可能是 `4v0`。索引复用后代数变化，旧引用应返回 `STALE_ENTITY`，并在可用时通过 `details.current` 给出当前占据该索引的新引用。

可接受输入：

| 输入 | 语义 |
|---|---|
| `"4v0"` | 精确匹配索引与代数 |
| `"4"` | 当前占据索引 4 的实体 |
| `4` | 当前占据索引 4 的实体 |

输出始终使用精确形态 `"4v0"`。

设计约束：

- 不接受负数、浮点尾随字符或多余 `v`；
- 代数不匹配不能自动重定向到新实体；
- 裸索引是便利语法，不提供过期保护，文档和 Schema 应提示优先使用精确 ID；
- 资源实体和引擎内部实体不能被通用 Agent 列表伪装成普通游戏实体，枚举时应过滤并单独处理。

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

## 5. 两阶段读写

反射写入分两阶段，避免在持有可变组件借用时访问 World：

### 阶段 A：`resolve_refs`

- 输入：`&World`、目标 `TypeInfo`、原始 JSON、字段路径；
- 校验 Entity 是否存活；
- 加载或查找 Handle，并检查资产类型是否匹配；
- 输出带内部标记的 JSON，例如 `{"$entity": <bits>}`、`{"$handle": <索引>}`；
- 收集已加载的 `UntypedHandle`。

### 阶段 B：`apply`

- 输入：目标反射值、阶段 A 输出、句柄列表；
- 不访问 World；
- 按补丁语义填充字段；
- 未知字段、类型错误和枚举变体错误应包含字段路径与建议。

读取通过 `to_json` 生成规范输出。句柄输出优先使用 `runtime:` 键或资产路径，无法命名的句柄输出 `{"$asset": "..."}` 作为调试信息，但该形态不作为可写输入承诺。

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
- 清理接口尚未设计；大批量程序化资产在长运行中的回收策略待后续 ADR。

### 7.4 路径边界

读取和加载资产时：

- 拒绝绝对路径；
- 拒绝 `..` 路径段；
- 以项目 `assets` 根为边界；
- 文件不存在应在加载前或状态查询时明确报告；
- 场景保存、截图等输出路径的边界规则不同，详见项目格式文档，应逐项评审。

## 8. 组件分类：Rust 组件与脚本组件

`world.spawn`、`world.set`、`world.get`、`world.query` 等能力统一接收组件名映射：

```json
{
  "components": {
    "Transform": { "translation": [0, 0, 0] },
    "Velocity": { "x": 120, "y": 0 }
  }
}
```

名称解析规则：

1. 若名称解析为已注册且当前世界可用的 Rust 组件，使用反射编解码；
2. 若解析为资源、消息或普通类型，拒绝作为实体组件写入，并提示正确接口；
3. 若名称未注册：
   - 必须是合法标识符；
   - 若与已知类型高度相似，视为可能的拼写错误并拒绝，同时给出建议；
   - 否则创建脚本组件。

高相似度阈值当前设计为 Jaro-Winkler 相似度 `>= 0.85`。这是启发式规则，可能误判新脚本组件名。评审时应确认：阈值是否可由项目配置调整，或者是否应改为“仅当用户显式声明脚本组件时才创建”。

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

## 11. 类型卡片（registry.describe）

单个类型的卡片应包含：

- 规范名称与完整类型路径；
- 分类与领域类别；
- 文档摘要；
- 字段列表；
- 字段可接受形态；
- 默认值的 JSON 形态；
- 是否为资产相关类型；
- 对组件而言，其直接必需组件与当前模式下是否可用；
- 是否为实现细节类型。

实现细节类型默认从列表中隐藏，但可通过搜索找到；其存在目的仅为排障，不应鼓励 Agent 依赖它们。

## 12. 已知风险与待验证点

1. **反射写入的原子性**：批量写入应先完整解析所有组件，再写世界；任一组件失败时不应留下半创建实体。相关逻辑已有草稿，但需要测试覆盖。
2. **数组补丁语义**：列表写入是替换还是逐项补丁必须明确并测试。当前草稿对已有列表按索引补丁并截断尾部，这可能不符合直觉，评审需确认。
3. **Handle 读回**：通过路径加载的 Handle、通过 `runtime:` 创建的 Handle、未加载句柄的输出形态需要统一规则。
4. **默认值构造性能**：大型组件或频繁 spawn 时递归构造默认值的成本需要基准数据支持，不应在无测量时承诺。
5. **不可反射字段**：某些 Bevy 类型含跳过反射的字段，JSON 无法表达。类型卡片应尽可能提示限制；写入时不能静默忽略用户提供的未知字段。
6. **拼写判定**：脚本组件与拼写错误之间没有客观边界。建议在测试中固定一组名称样例，并考虑增加显式创建脚本组件的 API 以降低歧义。

## 13. Codec 逐类型行为矩阵（实现级）

### 13.1 写入方向（JSON → Reflect）

| 目标形态 | 接受 | 长度/形状错误 | 补丁语义 |
|---|---|---|---|
| Struct | 对象 | 非对象且不是单字段新类型时为参数错误 | 只覆盖出现的字段；未知字段错误带 `details.fields` |
| TupleStruct（单字段） | 内层值或单元素封装均落到内层 | — | 内层按其自身规则 |
| TupleStruct（多字段）/Tuple | 数组 | 长度不等于字段数 → 错误 | 逐项补丁 |
| List | 数组 | — | **索引补丁 + 截尾**：现有元素按索引补丁，超出部分用默认+补丁新建；目标更短时截尾（评审后如需改为整体替换，此项是唯一改动点） |
| Array | 数组（可短于目标长度） | 超长 → 错误 | 逐索引补丁，尾项保持原值 |
| Map | 对象 | key/value 类型未知时错误 | 按 key 合并：已有 key 补丁、新 key 新建 |
| Set | 数组 | 元素类型未知时错误 | 逐元素补丁后整体替换集合内容 |
| Enum | 字符串或单键对象 | 变体缺失/载荷形状错误时指出所需形态 | 整体切换到目标变体 |
| Option | `null` 或内层值 | — | `null` 写 None；缺失字段不触碰（由上层保证） |
| 叶子（数值/布尔/字符串/字符） | JSON 标量 | 类型不符 → 错误（含期望类型名） | 整数接受 `1.0`、拒绝 `1.5`（`normalize_number`） |
| Opaque（无专用处理） | 任意 JSON 经 `ReflectDeserialize` | 反序列化失败 → 参数错误（错误文本放入 hint） | 整体替换 |

### 13.2 读取方向（Reflect → JSON）

| 来源 | 输出 |
|---|---|
| Struct | 完整字段对象（字段顺序为声明顺序） |
| 单字段 TupleStruct | 内层输出 |
| 多字段 TupleStruct/Tuple/List/Array/Set | 数组 |
| Map | 对象（key 按其 JSON 形态） |
| Enum | 单元变体输出字符串；结构体/元组变体输出单键对象 |
| Vec/Quat/Color | 见第 4 节；数值写出前经 `trim` 去除 f32→f64 噪声（保留 6 位小数） |
| Handle | 优先运行时键；其次资产路径；两者皆无时输出 `{"$asset": "<Debug>"}`（不可回写，见风险 3） |
| Opaque 叶子 | 对应标量；无法表达的值走 `ReflectSerialize` 回退 |

### 13.3 特殊形态的细节规则

- **向量对象形态**：`{"x": 1}` 只改 x，其余分量取目标当前值（新建时取默认向量对应分量）。
- **旋转**：四元数输出恒为 `{x,y,z,w}`；输入支持角度制 `euler_deg`（按 XYZ 欧拉角，单位度）与 `axis_angle`（单位度，轴不能为零向量，错误路径指向该字段）。
- **颜色**：输入 `csscolorparser` 接受的名称与 `#rgb/#rrggbb/#rrggbbaa`；数值数组任意元素 >1 时整组按 0..255 缩放；输出恒为 0..1 数组（sRGB 分量，alpha 缺省为 1）。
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
- `scene.restore`：全部行 build 完成且父引用校验通过后才开始 spawn（父行须在前，见快照格式）。
- `world.remove`：逐项执行，非原子；先删项的成功不回滚，后续必需关系错误会使整次调用返回错误但部分已删——此为已知语义限制，规格与 API 文档必须注明。

## 14. 句柄读回的规范（评审冻结项）

1. 运行时已登记句柄 → 输出其运行时键；
2. 有路径的句柄 → 输出路径字符串（带子资源标签时保留 `#Label`）；
3. 两者皆无 → 不输出 `$asset` 调试对象，而应返回 `INTERNAL` 并在消息中说明“句柄无可命名引用”，避免生成不可回写的伪值（**待修正**：codec 现输出 `$asset` 占位，恢复期应改为报错或在类型卡片中标注该类型不可读回）。

该决策影响 `world.get` 对未托管句柄字段的输出，冻结前任何依赖 `$asset` 的脚本都是不受支持的。
