# Capability 设计

## 1. 核心模型

PureEngine 的**世界数据面**可操作能力都表达为 Capability。平面术语三分（Project Control / Engine Runtime Control / World Data Plane）与信任边界见 [ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md) §2–§3；项目静态检查、初始化、代码生成及进程启停属于 Project Control，不强行塞入世界注册表（见 [ADR-0002](adr/0002-single-capability-registry.md)）。

Capability 是 `pure_spec` 中的机器可读契约，而不是某个前端私有的函数：

```text
group.name
  │
  ├─ summary          一句话摘要
  ├─ description      完整说明（Markdown）
  ├─ execution        sync | async（异步能力声明双阶段契约，取代裸 Value）
  ├─ params Schema    JSON Schema；无参数时为 None
  ├─ result Schema    同步结果 Schema（async 时为终态结果）
  ├─ accepted Schema  async 能力受理信封 Schema（{op_id, capability, status}，见 ADR-0002 冻结表）
  ├─ examples         标题 + 参数示例
  ├─ errors           除通用错误外可能返回的错误码
  ├─ danger           只读 / 可变 / 破坏性 / 外部影响
  ├─ stability        稳定 / 实验性
  ├─ contract_tier    核心稳定面 | 底座随动反射面（新增稳定性分层标识）
  ├─ permission       脚本调用所需的权限标签，或 control_plane_only 标记
  ├─ requires         运行前提，如 window、render、assets、audio
  ├─ behavior         原子性、副作用范围、可否重试与幂等性元数据（ADR-0002/0005）
  └─ positional       CLI 裸参数对应字段（可选）
```

注册时以 Rust 类型参数 `P` 与结果 `R` 建立类型化 handler。注册表负责生成 Schema、解码参数、编码结果，并捕获 handler panic，将其转换为 `INTERNAL` 错误。

核心不变量：

- 能力名称全局唯一，格式为 `<group>.<name>`；
- 每个示例必须通过对应参数 Schema；
- Schema 必须能被 JSON Schema 验证器编译；
- 同一能力只能注册一次，重复注册应视为程序错误；
- 所有前端都通过同一注册表调用，不允许 CLI、MCP 或脚本绕过注册表另设命令语义。

## 2. 调用流程

```text
调用方（CLI / RPC / MCP / 脚本）
        │
        ▼
EngineCtx::call_as(origin, name, params)
        │
        ├─ 解析 Capability
        ├─ 若 origin 为 Script，检查 permission
        ├─ requires 集中门禁（不满足返回 UNSUPPORTED）
        ├─ 替换当前 Origin 并记录统计
        ├─ Registry::call
        │     ├─ serde_path_to_error 解码参数
        │     ├─ 类型化 handler
        │     └─ catch_unwind → INTERNAL
        └─ 编码结果为 JSON Value
```

无参数能力应容忍 `null`、`{}` 和 `[]`，以便不同前端使用一致的调用形态。

## 3. 错误模型

所有跨边界错误使用同一结构：

```json
{
  "code": "INVALID_PARAMS",
  "message": "unknown field `transation` for `Transform`",
  "hint": "did you mean `translation`?",
  "details": {
    "path": "components.Transform",
    "fields": ["translation", "rotation", "scale"]
  }
}
```

### 3.1 错误码

| 代码 | 含义 | 典型处理建议 |
|---|---|---|
| `INVALID_PARAMS` | 参数与 Schema 不符，`details.path` 指向字段 | 按 `details.schema` 或 `system.describe` 修正 |
| `UNKNOWN_CAPABILITY` | 能力不存在，`details.suggestions` 给出相近名称 | 使用建议名称或先调用 `system.capabilities` |
| `NOT_FOUND` | 命名对象不存在，`details.kind` 说明对象类型 | 检查拼写、路径或先列表查询 |
| `STALE_ENTITY` | 实体引用已过期，代数不匹配 | 重新查询实体，不要复用旧 ID |
| `INVALID_STATE` | 操作本身合法，但当前状态不允许 | 等待 Pending 完成、恢复运行或改变前置状态 |
| `PERMISSION_DENIED` | 脚本缺少权限标签 | 在 `project.toml` 中授权对应标签 |
| `UNSUPPORTED` | 当前模式、构建或平台不支持 | 改用 headless/windowed 或启用相应宿主 |
| `SCRIPT_ERROR` | 脚本编译或运行错误，details 含语言、行列、源码行 | 修复脚本或查看 `script.errors` |
| `TIMEOUT` | 操作超过时间预算 | 检查资产、渲染或脚本是否卡住 |
| `QUOTA_EXCEEDED` | 超出 `[limits]` 会话配额或单次调用载荷上限，details 含 `limit/used/requested/resource` | 先释放（`asset.release` 或 despawn）再重试，或调整 `project.toml` 的 `[limits]` |
| `IO` | 文件系统错误，details 含路径 | 检查路径、权限和项目根 |
| `RENDER` | GPU/渲染失败 | 查看日志与 `render.info` |
| `INTERNAL` | 引擎缺陷，通常来自被捕获的 panic | 使用触发参数提 issue |

### 3.2 JSON-RPC 映射

`pure_spec` 将错误映射到 JSON-RPC 数字代码：

| EngineError | JSON-RPC code |
|---|---:|
| `INVALID_PARAMS` | -32602 |
| `UNKNOWN_CAPABILITY` | -32601 |
| `INTERNAL` | -32603 |
| 其他应用错误 | -32000 |

协议层还定义解析错误、无效请求等代码。Capability 错误体必须放在 JSON-RPC `error.data` 中，不能只保留一句摘要。

### 3.3 错误质量要求

新增 Capability 时应尽量做到：

- 参数路径精确到字段；
- 未知字段给出已知字段列表或相近建议；
- 名称拼写错误给出候选；
- 文件型错误给出用户输入路径和规范化后的项目相对路径；
- 状态错误说明“当前什么操作正在进行、应等待什么”；
- 不以 panic、空结果或成功状态掩盖失败。

## 4. 危险等级与前端确认

| Danger | 含义 | 前端建议 |
|---|---|---|
| `ReadOnly` | 只观察状态 | 可直接调用 |
| `Mutating` | 修改引擎或世界状态 | 正常调用，必要时提示将改变状态 |
| `Destructive` | 删除、清理、退出、覆盖等不可逆操作 | CLI/MCP 可要求确认或显式参数 |
| `External` | 访问网络、子进程或项目外文件 | 应与权限门禁叠加，默认谨慎 |

`Danger` 是给操作者与 Agent 的风险提示，不替代脚本权限检查。

## 5. `requires` 语义与集中门禁

`requires` 声明运行前提，规范枚举（集合语义，2026-12-16 Step3 冻结）：`window`、`render`、`assets`、`audio`。单值模型不足以表达组合前提（如需渲染且需资产的能力），线表示为数组，缺省空集。谓词逐值冻结为**资源存在性**（而非模式名）：

| 值 | 谓词（全部满足才放行） | windowed | headless | no_render |
|---|---|---|---|---|
| `window` | 主窗口资源存在且可查 | 通过 | 拒绝 `UNSUPPORTED` | 拒绝 |
| `render` | 渲染目标/读回路径存在（截图能力另需 GPU 读回） | 通过 | 通过 | 拒绝 |
| `assets` | `AssetServer` 资源存在（文件资产路径生效） | 通过 | 通过 | 拒绝 |
| `audio` | 音频设备与 sink 构建路径存在 | 通过 | 通过（无设备时拒绝） | 拒绝 |

- 程序化资产（`asset.create_*`、运行时键）**不**挂 `assets`：其谓词为进程内 `RuntimeAssets` 存在，三模式均可；「资产」一词在契约层只指文件资产服务器，程序化资产称「运行时资产」以消歧；
- `render.set_*` 政策统一：写资源型 setter（`set_clear_color`/`set_msaa`）三模式均成功（no_render 只写资源、不产生画面）；`set_ambient` 因依赖环境光资源构建，no_render 返回 `UNSUPPORTED` 并在能力表显式标注，不再靠 `renders()` 泛谓词猜测；
- **集中门禁（[ADR-0002](adr/0002-single-capability-registry.md)）**：注册表在权限检查之后、参数解码之前按上表统一校验（各检查层的先后以 ADR-0002 冻结表的全序为准），不满足返回 `UNSUPPORTED`（details：`{missing:[...], suggested_modes:[...]}`），handler 不再分散判断。失败优先级见 protocols §6。
- **当前代码基线提醒**：现阶段多数模式拦截仍位于各 handler（`check_path` 以 `renders()` 守文件能力即属此类，以 [status.md](status.md) 为准），后续迁移须为每个 `requires` 能力补齐三模式对比回归测试（testing §8）。

## 6. 能力分组（目标清单与当前状态）

各能力已注册，具体验证范围见 [status.md](status.md)。逐项参数、默认值、副作用与错误码见 [technical/capability-spec.md](technical/capability-spec.md)。

### 6.1 `system`

| Capability | 说明 | 状态 |
|---|---|---|
| `system.capabilities` | 按组/关键词/预设（`core`/`perception`/`data_replay`/`experiments`/`control`）列出能力，可选择返回详情 | 已注册 |
| `system.describe` | 返回单个能力契约、错误说明与同组能力 | 已注册 |
| `system.schema` | 返回整份注册表 Schema 文档 | 已注册 |
| `system.ping` | 返回存活状态、帧号、版本与模式 | 已注册 |
| `system.call` | 以 `{capability, params}` 通用调用 | 已注册 |
| `system.guide` | 返回主题化 Markdown 操作手册（可选 `topic`） | 已注册 |

### 6.2 `app`

| Capability | 说明 | 状态 |
|---|---|---|
| `app.info` | 引擎版本、模式、帧、项目、脚本、窗口、渲染器 | 已注册 |
| `app.stats` | FPS、实体数、调用统计、脚本健康、日志量 | 已注册 |
| `app.pause` | 暂停游戏时间 | 已注册 |
| `app.resume` | 恢复游戏时间 | 已注册 |
| `app.step` | 确定性推进 N 帧；跨帧 Pending | 已注册 |
| `app.quit` | 在当前帧结束时退出 | 已注册 |
| `app.window` | 读取主窗口状态 | 已注册 |
| `app.set_window` | 修改窗口标题、尺寸、可见性 | 已注册 |
| `app.screenshot` | 截图并等待完成，可含 ASCII、主色与可选 `annotate` 语义叠绘 | 已注册 |
| `app.screenshot_diff` | 对比两张 PNG（容差、忽略区域、MAE/RMSE 与可选差异热力图 `diff_out`；三模式可用） | 已注册 |

### 6.3 `registry`

| Capability | 说明 | 状态 |
|---|---|---|
| `registry.components` | 列出组件/资源/消息类型，支持搜索、精选列表、分页 | 已注册 |
| `registry.describe` | 返回单个类型的字段、文档、默认 JSON、需求组件和可用性 | 已注册 |
| `registry.resources` | 列出资源类型 | 已注册 |

### 6.4 `world`

| Capability | 说明 | 状态 |
|---|---|---|
| `world.spawn` | 用组件映射创建实体，支持父级与名称简写 | 已注册（目标档位 B′） |
| `world.get` | 读取一个或全部可见组件 | 已注册 |
| `world.set` | 以补丁语义写入组件 | 已注册（目标档位 B′） |
| `world.remove` | 删除组件；预先校验必需组件依赖，原子失败 | 已注册（目标档位 B′；原子预检仅设计/规划 [目标态→followup 第一阶段]） |
| `world.query` | 按 `with`/`without` 查询并批量返回组件 | 已注册 |
| `world.count` | 按组件过滤计数 | 已注册 |
| `world.entities` | 列出实体、名称、父子关系和组件名 | 已注册 |
| `world.despawn` | 删除实体，可递归删除后代 | 已注册（目标权限 `world.admin`） |
| `world.reparent` | 挂载或分离实体 | 已注册（目标档位 B′） |
| `world.clear` | 清理 Agent 创建的实体，可保留例外（需 `world.admin`） | 已注册 [已注册·语义待对齐] |
| `world.get_resource` | 读取全局资源 | 已注册 |
| `world.set_resource` | 补丁式修改全局资源（需 `world.admin`） | 已注册 [已注册·语义待对齐] |
| `world.batch` | 单批顺序应用 spawn/set/remove/despawn/reparent（`$i` 占位，Phase A 预检） | 已注册 |
| `world.observe` | 按实体 ID 或 `PureEntityKey`（`keys`）读取当前修订世界状态（校验 `expected_world_rev`/`expected_session_id`） | 已注册 |
| `world.look_at` | 计算并写入 `Transform.rotation` 朝向目标世界坐标（拒绝退化向量与平行 `up`） | 已注册 |

目标档位 B′ 指 `world.spawn/set/remove/reparent` 免标签，但 ADR-0007 §4 的现行条款限定它们只能操作脚本自己创建的实体。该限制与「Agent 搭建世界、脚本驱动世界」的冲突待决策，见 [ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md) 复议记录 R1；逐能力矩阵以 ADR-0007 §4 为唯一推导源。

### 6.5 `time`、`log`、`render`

| 组 | Capability | 状态 |
|---|---|---|
| `time` | `info`、`set_scale`、`set_max_delta`、`set_fixed_delta` | 已注册 |
| `log` | `tail`、`errors`、`write`、`clear` | 已注册 |
| `render` | `info`、`set_clear_color`、`set_msaa`、`set_ambient`、`viewport_summary`（Phase 1 旁路，三模式 CPU 投影+UI 重叠体检）、`project`、`unproject` | 已注册 |

`log.errors` 为正式能力（等同 `tail(limit=200, min_level=warn)` 预设，进入 Phase 1 控制旁路名单）。`log.clear` 的目标权限为 `engine.control`。**别名定级（Step5 冻结）**：`log.errors` 与 `registry.resources` 保留为正式注册项（有独立 Schema 与旁路/发现价值），不降级为参数预设；新增别名须证明有独立发现或旁路诉求，否则以参数预设实现。分组预算：单组能力数>20 或新增组须在准入清单回答「为何不进通用层」并记入 ADR-0006 三层归属（`collision` 属第二层单查询组、`ui` 属第三层预制组、`operation` 属 Engine Runtime Control 泵域组）。

### 6.6 `asset`

| Capability | 说明 | 状态 |
|---|---|---|
| `asset.files` | 列出资产根目录文件，支持扩展名/文本过滤与分页 | 已注册 |
| `asset.load` | 发起文件资产加载，等待递归依赖完成 | 已注册（目标权限 `fs.read`） |
| `asset.status` | 查询文件资产或运行时资产状态 | 已注册 |
| `asset.list` | 列出运行时资产键 | 已注册 |
| `asset.inspect` | 判断引用是文件还是运行时资产，并报告类型/存在性 | 已注册 |
| `asset.create_mesh` | 创建程序化网格，返回 `runtime:` 键 | 已注册 |
| `asset.create_texture` | 创建纯色纹理，返回 `runtime:` 键 | 已注册 |
| `asset.create_material_2d` | 创建 2D 材质 | 已注册 |
| `asset.create_material_3d` | 用 `StandardMaterial` 字段创建 3D 材质 | 已注册 |
| `asset.release` | 释放不再使用的 `runtime:` 资产并归还配额 | 已实现（无标签，配额回收；`by_id` 为 `AssetKey` 强类型键） |

路径安全规则、支持的扩展名与模式限制见 [reflect-json.md](reflect-json.md) 和 [project-format.md](project-format.md)。

### 6.7 `scene`

| Capability | 说明 | 状态 |
|---|---|---|
| `scene.snapshot` | 把实体与组件序列化为 JSON 快照 | 已注册 |
| `scene.restore` | 将快照恢复为新实体并返回 ID 映射 | 已注册 |
| `scene.spawn` | 加载 glTF 场景或 Bevy WorldAsset 场景 | 已注册（目标权限 `fs.read`） |
| `scene.save` | 把快照写入 JSON 文件 | 已注册 |

快照是 Agent 迭代用的可读格式、非长期存档。版本兼容矩阵、恢复两阶段时序、`warnings` 字段见 protocols §3（Step4 冻结）。

### 6.8 `input`

| Capability | 说明 | 状态 |
|---|---|---|
| `input.state` | 读取当前按键、鼠标按钮和累积运动 | 已注册 |
| `input.key_codes` | 列出 `KeyCode` 名称 | 已注册 |
| `input.key` | 按下或释放按键，并写入 Bevy 消息 | 已注册 |
| `input.mouse_move` | 移动光标并累积运动 | 已注册 |
| `input.mouse_button` | 按下或释放鼠标按钮 | 已注册 |
| `input.mouse_wheel` | 注入滚轮滚动 | 已注册 |
| `input.release_all` | 释放所有按键与鼠标按钮 | 已注册 |

输入注入必须与真实窗口输入走同一消息路径，避免脚本收到与运行状态不一致的合成事件。

### 6.9 `audio`、`script` 与 `operation`

- `audio`：提供播放、停止、暂停、恢复、音量和列表；写操作的目标权限为 `audio.write`，`audio.list` 为只读；
- `script`：`load`/`unload`/`reload`/`eval`/`clear_errors` 收敛为控制面独占（不开放给 `Origin::Script`），`list`/`events`/`errors` 对只读观察开放；
- `operation`（[ADR-0005](adr/0005-agent-verification.md)）：`operation.status` 与 `operation.cancel` 走控制旁路（`op_id` 为当前 Pending 的请求 id 字符串，精确匹配才可取消），不被单 Pending 阻塞队列饥饿。

详细契约见 [technical/capability-spec.md](technical/capability-spec.md)。

### 6.10 M6 扩展层：`collision` 与 `ui`（[ADR-0006](adr/0006-security-boundaries-and-extension-layers.md) 三层规范）

- **`collision`（第二层：扩展组件 + 只读空间查询）**：`PureCollider2d` 作为公开扩展组件由 `world.*` 读写（不再被 `pureengine::` 包路径规则隐藏）；`collision.overlap_2d` 在 Phase 5 `TransformPropagate` 之后直接消费真实 `GlobalTransform` 执行世界空间矩形重叠查询。
- **`ui`（第三层：预制快捷能力）**：`ui.label`、`ui.button` 属于跨多实体/事件桥接的预制快捷创建能力，产出节点完全可被 `world.get`/`scene.snapshot` 读写；`ui.click` 归属 `input.inject` 权限，激活按钮并投递 `ui_click` 事件。参见能力规格中的参数与模式说明。

### 6.11 `experiment`（[ADR-0008](adr/0008-scalable-ab-experiment-architecture.md)）

- **World Data Plane（只读）**：`experiment.param`（读取冻结快照并幂等登记曝光；实验脚本受 `FeatureAccessScope` 约束）、`experiment.assignment`、`experiment.exposures`。
- **Engine Runtime Control（`control_plane_only`）**：`experiment.override`、`experiment.attach_feature`、`experiment.detach_feature`（按 `ScopeOwned` 回收实体/资产/附属脚本）、`experiment.trace`（按需启停与导出 `CausalTraceCollector`）。契约细节见 [experiments.md](experiments.md) §7.2，数量以 `pure caps` 输出为准。

### 6.12 `data`、`state` 与 `replay`（[ADR-0009](adr/0009-game-data-management-and-deterministic-replay.md)）

- **`data`（World Data Plane：托管游戏数据区与确定性随机源）**：`data.get`、`data.set`、`data.delete`、`data.list`、`data.save`（需 `fs.write`，写 `.pure/data/`）、`data.load`（需 `fs.read`）、`data.rng_seed`、`data.rng_next`。
- **`state`（权威现场检查点与差异分析）**：`state.hash`、`state.checkpoints`（均纳入 Phase 1 控制旁路）、`state.diff` 为只读；`state.checkpoint` 与 `state.restore` 为 `control_plane_only`。
- **`replay`（Engine Runtime Control：录制、回放、Seek 与黑匣子）**：`replay.status`（Phase 1 控制旁路，只读）；`replay.start`、`replay.stop`、`replay.load`、`replay.play`（async `Pending::Replay`）、`replay.seek`（async `Pending::Replay`）、`replay.arm_recorder`、`replay.dump_incident` 均为 `control_plane_only`。契约细节见 [data-and-replay.md](data-and-replay.md) §4。

### 6.13 `verify` 与条件推进（[ADR-0010](adr/0010-verification-invariants-and-fuzz-shrinking.md)）

- **`app.step_until`**：与 `app.step` 共用单 Pending 槽，强制 `max_frames`（`1..=10000`），每帧 Phase 6 结算后求值 `event`/`data`/`entity`/`error`/`invariant_violation` 条件（`any`/`all`）。
- **`verify`**：`verify.add`、`verify.remove`、`verify.configure`、`verify.list`（Phase 1 旁路，只读）、`verify.check`（Phase 1 旁路，只读），支持违例自动调用 `replay.dump_incident`。

### 6.14 `spatial`、程序化资产与声明式玩法原语（[ADR-0011](adr/0011-procedural-assets-spatial-and-gameplay-primitives.md)）

- **`asset` 扩展**：`asset.create_pixel_art`（ASCII 调色板与 `checker`/`gradient`/`noise`/`rounded_panel` 图案，经 `AssetRecipe::PixelArt` 恢复）、`asset.create_sfx`（纯 Rust 16-bit PCM WAV 合成与 6 种预设，经 `AssetRecipe::Sfx` 恢复，输出 `runtime:sfx/<n>` 供 `audio.play` 直接消费）、`asset.create_mesh` 新增 `"custom"` 与 `"heightmap"`。
- **`spatial`（只读查询）**：`spatial.raycast_2d`、`spatial.raycast_3d`、`spatial.overlap_circle`、`spatial.overlap_sphere`、`spatial.nearest`、`spatial.find_path_2d`（确定性 A*）。
- **声明式玩法组件（`gameplay.rs`）**：`PureCollider3d`、`PureTilemap2d`、`PureBody2d`、`PureTween`、`PureTimer`、`PureSpriteAnim`，于 Phase 4 确定性推进并支持检查点无损恢复。
- **`ui` 与 `input` 扩展**：`ui.panel`、`ui.progress_bar`、`ui.set_text`（`ui.label`/`ui.button` 支持可选 `parent`）；`input.state` 新增 `just_pressed_*` / `just_released_*` 边沿状态。

### 6.15 无视觉感知、Playwright 交互与零 GPU 全能力（[ADR-0013](adr/0013-visionless-playwright-headless-testing.md)）

- **语义眼睛与 CPU 布局（`render.*` + `PureSemantic`）**：`render.semantic_snapshot`（Game ARIA 树，JSON/Playwright YAML，含 CPU Taffy 0.14 布局、遮挡判定与 WCAG/溢出/重叠/无光照/Z 冲突视觉审计）、`render.text_view`（纯 CPU ASCII 空间画布：`viewport`/`top_down`/`side_xy`）、`render.semantic_diff`（结构化动作帧差 Action Delta）、`render.set_viewport`（运行时动态视口尺寸）；`render.set_ambient` 在 `no_render` 可用；上述只读查询与 `interact.locate`/`hit_test`、`event.recent`、`audio.history` 均纳入 Phase 1 控制旁路。
- **语义定位器与严格可交互性（`interact.*` + `ui.click`）**：`interact.locate`、`interact.hit_test`（逆 Z 序 UI + 2D/3D 射线拾取）、`interact.click`、`interact.hover`、`interact.drag`；`interact.click` 与 `ui.click` 默认执行严格可交互性校验（可见、在视口内、未禁用、中心点未被遮挡），失败返回 `INVALID_STATE` + `reason`/`occluded_by`，保留 `force: true` 显式逃生口。
- **复合输入与事件总线（`input.*` + `event.*`）**：`input.tap`、`input.type_text`、`input.sequence`（确定性多帧宏，Phase 4 注入缓冲至下一帧 Phase 1 生效）；`event.emit` 与 `event.recent`（256 条环形历史）。
- **零 GPU 虚拟音频、资产与双档截图**：`audio.*` 在 `no_render` 经 `VirtualAudioState` 确定性推进并新增 `audio.history`（发射 `audio_started`/`audio_finished`）；`asset.inspect`/`asset.load`/`asset.status` 在 `no_render` 支持 PNG/JPG/WebP 宽高主色与 WAV 采样率/声道/时长解析；`app.screenshot` 新增 `mode: "auto" | "gpu" | "schematic"`，在 `no_render` 默认生成纯 Rust CPU 示意 PNG（显式 `mode: "gpu"` 仍回 `UNSUPPORTED`）。
- **验证增强**：`app.step_until` 新增 `event.payload_match`、实体点路径、`ui` 定位器与 `audio` 条件；`verify.*` 新增 `visual_lint`、`ui_no_text_overflow`、`ui_min_contrast`。

## 7. 统计与可观测性

每次 Capability 调用应更新：

- 总调用数和错误数；
- 按 Origin 统计；
- 按 Capability 统计；
- 最近一次错误（能力、错误码、消息、帧号）。

脚本错误以 `Session` 的折叠错误为运行期权威视图，`ScriptHub` 的队列仅作宿主侧暂存。

## 8. 新增 Capability 的准入清单

新增或修改 Capability 时必须回答：

1. 名称和分组是什么？是否能用一句话向 Agent 解释？
2. 参数与结果的类型、默认值和未知字段策略是什么？
3. 是否跨帧？若是，Pending 的完成、失败和超时条件是什么？
4. 是否改变状态？危险等级是什么？
5. 脚本准入属 A/B/C 哪一档（[ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md) §4）？为何不进通用层？B/C 档的标签能否由 `danger` 唯一推导？
6. 在三种运行模式下分别是什么行为？
7. 失败时返回哪种错误码，`details` 是否足够行动？
8. 是否至少有一个通过 Schema 的示例？示例参数是否能在测试模式中真实执行？
9. 是否影响截图、确定性、热重载或脚本事件顺序？
10. 是否需要同步更新 `docs/capabilities.md`、脚本类型声明和 MCP 工具映射？

## 9. 版本与兼容性

v1 阶段允许在里程碑之间调整未发布 Capability 的参数形状，但必须遵守：

- 已发布的 `system.schema` 是事实来源；
- 破坏性变更必须更新示例与契约测试；
- 错误码只能新增或明确废弃，不能默默改变含义；
- `danger`、`permission`、`requires` 的变化属于契约变化，应在变更记录中说明；
- 脚本组件名称与实体 ID 格式属于长期兼容面，变更门槛高于普通参数。
