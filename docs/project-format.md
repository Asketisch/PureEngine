# project.toml 格式设计

## 1. 目的与边界

`project.toml` 是项目唯一的机器可读入口配置，描述：

- 项目名称、版本、入口脚本和维度；
- 窗口；
- 脚本权限、热重载策略与会话资源配额；
- 时间与渲染默认值。

它不是存档格式，也不是任意脚本配置仓库。未知字段必须拒绝，避免拼写错误被静默忽略。

## 2. 完整结构

```toml
[project]
name = "my-game"                 # 必填
entry = "scripts/main.lua"       # 必填，相对项目根
version = "0.1.0"                # 默认 "0.1.0"
description = ""                 # 默认 ""
dimension = "2d"                 # "2d" | "3d"，默认 "2d"

[window]
title = "my-game"                # 可选，默认项目名
width = 1280                     # 默认 1280
height = 720                     # 默认 720
resizable = true                 # 默认 true
vsync = true                     # 默认 true
transparent = false              # 默认 false

[permissions]
grants = []                      # 脚本权限标签；"*" 表示全部（不建议）

[scripts]
entries = []                     # 额外入口脚本
timeout_ms = 1000                # 单次脚本回调预算
memory_mb = 64                   # 每 VM 内存上限（MiB）
watch = true                     # 文件变化热重载
max_errors = 50                  # 错误记录上限

[time]
max_delta = 0.25
fixed_delta = 0.016666666666666666
time_scale = 1.0

[render]
msaa = "off"                     # off | sample2 | sample4 | sample8
power_preference = "high"        # low | high

[limits]                         # 可选，引擎侧会话配额（ADR-0006 / ADR-0009）
max_entities = 10000             # 存活实体上限
max_runtime_assets = 1024        # 运行时资产键数量上限
max_runtime_asset_bytes = 268435456 # 程序化资产字节总预算（默认 256 MiB）
max_checkpoint_slots = 16        # 内存检查点环槽位上限（ADR-0009）
max_checkpoint_bytes = 67108864  # 内存检查点池字节总预算（默认 64 MiB）
max_data_store_bytes = 16777216  # 托管 GameDataStore 字节上限（默认 16 MiB）
max_replay_journal_events = 100000 # 内存黑匣子日志帧上限（ADR-0009）
```

## 3. 字段语义

### 3.1 `[project]`

| 字段 | 必填 | 默认 | 说明 |
|---|---:|---|---|
| `name` | 是 | — | 项目名；窗口默认标题亦使用它 |
| `entry` | 是 | — | 入口脚本，必须是项目内相对路径 |
| `version` | 否 | `0.1.0` | 项目版本字符串，不参与兼容性判定 |
| `description` | 否 | 空 | 项目说明 |
| `dimension` | 否 | `2d` | `2d` 或 `3d`；仅驱动模板、检查提示和默认假设，不禁止另一维度类型 |
| `engine_version` | 否 | 空 | 可选 PureEngine 版本要求（支持 `X`、`X.Y`、`X.Y.Z`、`^`、`>=`、`=`），不匹配时 `pure check` 输出 warning |
| `schema_version` | 否 | 空 | 可选清单 Schema 版本号（当前期望 `1`），不匹配时 `pure check` 输出 warning |

### 3.2 `[window]`

| 字段 | 默认 | 说明 |
|---|---|---|
| `title` | 项目名 | 窗口标题 |
| `width` | 1280 | 逻辑宽度 |
| `height` | 720 | 逻辑高度 |
| `resizable` | true | 是否可调整 |
| `vsync` | true | 是否垂直同步；headless 下不影响窗口，但可影响呈现模式配置 |
| `transparent` | false | 窗口透明 |

本节仅在 windowed 模式真正创建窗口。headless/no_render 不应因窗口配置缺失而失败，但仍应校验数值范围。

### 3.3 `[permissions]`（[ADR-0006](adr/0006-security-boundaries-and-extension-layers.md) 修订；信任细则见 [ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md)）

`grants` 是字符串数组（默认桶）。**现行有效标签 6 个**，预留标签 2 个（v1 无实现能力）：

| 标签 | 允许的能力类别 |
|---|---|
| `fs.read` | 项目文件系统目录枚举与元数据探测、文件资产加载（`asset.files`、文件类 `asset.inspect`、`asset.load`、`scene.spawn`）；不放宽路径根边界 |
| `fs.write` | 截图、保存场景（`app.screenshot`、`scene.save`），仅限受控输出域，硬禁止覆写 `project.toml`/`scripts/`/`assets/` |
| `engine.control` | 暂停、恢复、单步、退出、改窗口、修改时间策略与渲染设置、清日志、取消他人操作（`app.*` 控制、`time.set_*`、`render.set_*`、`log.clear`、`operation.cancel` 他人档） |
| `world.admin` | 跨脚本全局破坏性清理与全局资源/场景覆盖（`world.clear`、`world.despawn`、`world.set_resource`、`scene.restore`；`world.spawn/set/remove/reparent` 操作他人归属实体亦须此标签，见 ADR-0007 §4 过渡条款） |
| `input.inject` | 合成输入伪造与程序激活 UI（`input.key/mouse_*/release_all`、`ui.click`） |
| `audio.write` | 音频播放控制（`audio.play/stop/pause/resume/set_volume`） |
| `net`（预留） | 网络访问（v1 尚无具体能力） |
| `process`（预留） | 子进程（v1 尚无具体能力） |

> 注：原 `script` 标签因与 `vm_busy` 互锁不可达已废除；`script.load/unload/reload/eval/clear_errors` 严格归属 Engine Runtime Control（仅 `Host`/`Rpc`/`Cli`），脚本一律禁止调用。准入三档（A 免标签只读 / B 标签准入 / C 控制面独占）与 `danger` 映射见 ADR-0007 §4。

按脚本分桶（已实现）：

```toml
[permissions]
grants = []                      # 默认桶（未单独列出的脚本）

[permissions.scripts."scripts/main.lua"]
grants = ["fs.write"]            # 该脚本专用桶，替换默认桶（非叠加）
```

桶键为入口脚本项目相对路径；依赖模块不单独授权。判定见 ADR-0007 §5。

`*` 为快照语义：展开为冻结的现行有效六标签 `{fs.read, fs.write, engine.control, world.admin, input.inject, audio.write}`，**不含**预留 `net`/`process`，新增标签默认不被存量 `"*"` 获得；且不得突破控制面独占、路径域黑名单与配额三限（与标签正交）。`pure check` 对 `"*"` 给出风险警告。

注意：脚本权限判断发生在 Capability 调用层。宿主沙箱本身不应成为唯一防线；即便宿主被绕过，引擎入口仍应检查权限。

### 3.4 `[limits]`（新增会话资源配额）

防止脚本通过在 Rust 侧反复调用 `world.spawn` 或 `asset.create_texture` 绕过 VM `memory_mb` 上限：

| 字段 | 默认 | 说明 |
|---|---:|---|
| `max_entities` | 10000 | 引擎世界内 agent 可创建实体总数上限 |
| `max_runtime_assets` | 1024 | 进程内未释放 `runtime:` 资产总数量上限 |
| `max_runtime_asset_bytes` | 268435456 | 程序化纹理/网格估算内存总字节上限（256 MiB） |
| `max_checkpoint_slots` | 16 | 内存检查点环槽位上限（ADR-0009） |
| `max_checkpoint_bytes` | 67108864 | 内存检查点池字节总预算（默认 64 MiB，ADR-0009） |
| `max_data_store_bytes` | 16777216 | 托管 `GameDataStore` 序列化字节上限（默认 16 MiB，ADR-0009） |
| `max_replay_journal_events` | 100000 | 内存黑匣子日志帧数上限（ADR-0009） |

所有配额字段在解析与检查期校验必须为正整数，不允许 `0` 或超界截断。

**计数对象化（Step4 冻结；ADR-0009 扩展）**：配额总表如下，超限统一回 `QUOTA_EXCEEDED`（protocols §6）并在 details 给剩余量与建议动作，禁止以 `INVALID_STATE` 混同：

| 资源 | 计数口径 | 上限字段 |
|---|---|---|
| 存活实体 | agent 视图实体数，含 `scene.spawn` 子树与脚本创建实体；资源/引擎内部实体不计 | `max_entities` |
| 运行时资产数 | 未释放 `runtime:` 键总数（全 kind） | `max_runtime_assets` |
| 运行时字节 | 保守上界估算：纹理 `w*h*4*(4/3)`（含 mipmap 1+1/3）、网格 `(顶点数*32 + 索引数*4)`、材质按纹理引用递归计一次；同一句柄多引用只计一次 | `max_runtime_asset_bytes` |
| 脚本组件字节 | 单实体 `ScriptComponents` JSON 序列化长度，spawn/set 前预检 | 计入 `max_runtime_asset_bytes` 同一预算池 |
| 托管数据区字节 | `GameDataStore` 规范 JSON 序列化总字节数，写前预检（`resource:"data_store"`） | `max_data_store_bytes` |
| 内存检查点池 | `CheckpointRing` 内容寻址去重池槽位数与字节数（超限时优先按无断链窗口淘汰滚动关键帧，单块超限回 `QUOTA_EXCEEDED{resource:"checkpoint_bytes"}`） | `max_checkpoint_slots` / `max_checkpoint_bytes` |
| 内存回放日志 | 内存环保留的 `JournalFrame` 总数（超限时随窗口起点同步裁剪） | `max_replay_journal_events` |
| 单调用载荷 | 单次 Capability 参数 JSON ≤ 16 MiB，超限 `QUOTA_EXCEEDED{resource:"payload"}` | 固定上限，非配置项 |
| 整会话 VM 内存 | 各 VM `memory_mb` 之和另受进程级天花板约束（默认 1 GiB，保护见 ADR-0007 威胁模型）；超限新建 VM 拒绝 | 固定天花板 |

`asset.release` 与配额**同批落地**：配额先行而无回收出口时，热重载反复创建运行时资产必然撞墙自伤，故 followup 第一阶段须把 release 与配额计费同提交、同验收（验收含「超限拒绝→release→重试成功」闭环）。

### 3.5 `[scripts]`

| 字段 | 默认 | 说明 |
|---|---|---|
| `entries` | `[]` | 额外入口，按声明顺序在主入口之后加载 |
| `timeout_ms` | 1000 | 单次回调预算；不是脚本总运行时间 |
| `memory_mb` | 64 | 每 VM 内存上限；具体计量由宿主实现定义 |
| `watch` | true | 是否轮询文件变化并热重载 |
| `clean_on_reload` | false | true 时热重载切换前回收旧 VM 独占归属的实体与未共享运行时资产（引用计数>1 不删；脚本在 `unload` 钩子内自理则本项可关）。已实现：`ScriptsConfig.clean_on_reload`，`ScriptHub::reload_changed` 切换前触发 `unload` 钩子并清理 `ScriptOwned` |
| `max_errors` | 50 | `script.errors` / 会话错误保留数量 |

入口脚本 ID 使用项目相对路径并统一 `/`。重复入口应被检查逻辑报告。

### 3.6 `[time]`

| 字段 | 默认 | 说明 |
|---|---:|---|
| `max_delta` | 0.25 | 单帧游戏时间增量上限，单位秒 |
| `fixed_delta` | 1/60 | 固定步长与 `app.step` 默认步长 |
| `time_scale` | 1.0 | 虚拟时间相对速度 |

字段值必须为有限数。`0`、`负数`、NaN、Infinity 的处理应在解析或检查阶段明确拒绝/修正，并用测试固定，不能依赖 Bevy 后续行为。

### 3.7 `[render]`

| 字段 | 默认 | 说明 |
|---|---|---|
| `msaa` | `off` | 全局默认多重采样；相机级 `Msaa` 组件可覆盖 |
| `power_preference` | `high` | GPU 功耗偏好：`low` 或 `high` |

## 4. 路径域规则（统一安全服务 `path_guard`）

### 4.1 路径域划分

所有路径校验收敛至同一 `path_guard` 服务，按域隔离：

- **脚本域（只读）**：相对项目根的 `scripts/` 与 `tests/`；
- **资产域（只读）**：相对 `<project.root>/assets/`；
- **输出域（`fs.write` / 控制面数据落盘唯一可写范围，固定四子域，由 Step3 确立并经 [ADR-0009](adr/0009-game-data-management-and-deterministic-replay.md) L2 正式登记扩展）**：
  - 截图：`<project.root>/.pure/screenshots/`，默认路径 `frame-<NNNNNN>.png`；
  - 场景保存：`<project.root>/.pure/saves/`；
  - 托管游戏数据：`<project.root>/.pure/data/`（`data.save` / `data.load`）；
  - 录制与故障现场包：`<project.root>/.pure/replays/`（`replay.*`、`state.checkpoint`、`pure test --record-on-fail`）；
  - 无项目根时以当前工作目录下的 `.pure/{screenshots,saves,data,replays}/` 为基准。

### 4.2 拒绝规则与防提权黑名单

允许清单模型为唯一模型（黑名单是其自然推论，不再并列两套话术）。校验时序冻结（防 TOCTOU）：① 相对路径规范化并拒绝绝对路径/`..` 段；② 对**已存在的父目录**执行 `canonicalize` 并校验前缀包含于目标域（父目录不存在时先拒绝，由调用方建目录后再重试，禁止先建后查）；③ 叶文件名单独校验（无路径分隔符、无 `..`）；④ 建目录后复查父目录前缀再写入。符号链接规则单点定义：解析后目标必须落于同一域内，跨域符号链接一律拒绝；测试目录内部符号链接仅当目标仍在项目根内且用途为测试脚本读取时允许，写操作不适用此特例。以下情况拒绝并由 `pure check` / 运行时报错：

- 绝对路径出现在本应相对的字段；
- 任何包含 `..` 或经符号链接解析后逃逸出对应路径域的路径；
- 入口脚本不存在或扩展名不受支持；
- **防提权硬黑名单**：即使授予 `fs.write` 或 `"*"`，写文件类能力（`app.screenshot`、`scene.save`、`data.save`、`state.checkpoint`、`replay.*`）**一律硬拒绝**写入或覆盖 `project.toml`、`AGENTS.md`、`scripts/`、`tests/`、`assets/`（彻底阻断借热重载执行任意代码的提权链）。

> 例外登记：CLI `--screenshot-at-exit` 为本地操作者（可信 Origin）指定路径，不受输出域限制，但仍受硬黑名单约束（不得落入上列受保护路径）；脚本/RPC 的 `app.screenshot` 无此例外。

## 5. 加载与校验流程

加载分两阶段：

1. **解析阶段**：读取 TOML、拒绝未知字段、应用默认值、报告错误行号；
2. **项目检查阶段**：结合文件系统检查入口、扩展名、权限标签等。

`Project::parse` 只做结构解析；`Project::check(root)` 做文件相关检查。CLI 的 `pure check` 可在此基础上增加语法、资产与权限一致性检查。

错误输出模型：`ProjectProblem { severity, path, message, hint? }`。`error` 级问题应导致 `pure check` 非 0 退出；`warning` 仅提示。

## 6. 运行时生效范围

| 配置 | 生效时机 |
|---|---|
| 窗口 | Engine 构建时 |
| MSAA、power preference | Engine 构建时 |
| `time.max_delta/time_scale/fixed_delta` | 构建后写入 Bevy Time 资源 |
| 脚本 entries 与 watch | 构建时建立 Hub，首次帧前加载入口 |
| `timeout_ms/memory_mb/max_errors` | 宿主创建/错误记录时 |
| permissions | 每次脚本 Capability 调用时实时判断 |
| limits | Engine 构建时读入 Session；`asset.create_*`/`world.spawn` 每次调用时校验 |

运行时能力（如 `time.set_scale`）只修改当前会话状态，不回写 `project.toml`。

## 7. 模板生成

`manifest_template(name, entry, dimension)` 生成规范清单。模板字段必须与 `Project` 的反序列化结构保持一致，并受往返测试保护（生成文本能再次解析且关键字段一致）。

## 8. 兼容性与迁移

- 新增可选字段时提供默认值；
- 删除字段属于破坏性变更，应更新模板并提供迁移说明；
- 字段重命名必须同时考虑旧项目；
- `dimension` 不得作为运行时禁用另一维度类型的理由；
- 权限标签新增时应更新 `permission::ALL`、检查逻辑、文档与测试。

## 9. 已冻结决策与历史变更边界

- **脚本多入口失败策略**：`scripts.entries` 任一入口加载失败即记录错误并使受影响脚本进入 `Error` 态（文件修正后热重载自动重试），不阻碍其余已验证入口加载；
- **模板权限**：`pure init` 默认模板 `grants = []`，禁止在默认模板生成 `"*"`；
- **数值校验时机**：`[time]` 与 `[limits]` 范围校验在解析/`check` 与引擎构建期同步报错；
- **子资源标签**：`model.glb#Scene0` 在剥离 `#Label` 前缀后对物理文件路径部分执行统一 `path_guard` 资产域校验；
- **输出路径域**：所有输出能力统一使用 `path_guard` 输出域校验与写保护黑名单。
## 10. 项目脚本检查

`pure check` 编译检查 Lua 并使用 oxc 解析 JS/TS，不执行顶层语句，同时检查测试目录脚本、重复入口及时间配置。`fixed_delta` 与 `max_delta` 必须是正的非零可表示时长，`time_scale` 必须非负且能表示为有限 f32。引擎构建时执行同样校验。

脚本入口、`script.load`、热重载及测试脚本读取会将项目根与目标规范化，拒绝绝对路径、`..` 和解析后越出项目根的符号链接。测试目录中的内部符号链接可以使用，循环目录只遍历一次。

> 第一阶段代码落地（2026-12-16）：权限矩阵、`ControlPlaneOnly`、`path_guard` 输出域与黑名单、`[limits]` 配额与 `asset.release`、`INTERNAL_COMPONENTS`、List/Set 整体替换、禁止 `$asset` 输出、`requires` 集中门禁已实现并由 `cargo test --workspace` 验证（详见 [status.md](../status.md)）。`world.spawn/set/remove/reparent` 按 ADR-0007 R3 暂免标签。
