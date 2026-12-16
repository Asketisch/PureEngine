# 脚本运行时设计

## 1. 目标

脚本层让玩法逻辑可以用 Lua、JavaScript 和 TypeScript 编写，同时仍然复用与 RPC/CLI 相同的 Capability 契约。脚本不是第二套引擎 API。

核心结构：

```text
engine（宿主脚本、项目入口、热重载、错误折叠）
  │
  ├─ ScriptHost(Lua)        pureengine_lua
  ├─ ScriptHost(JavaScript / TypeScript)  pureengine_js
  │
  └─ bridge → EngineCtx → Capability Registry
```

当前宿主及已验证范围见 [status.md](status.md)。本文包含目标设计和实现级描述，尚未冻结或未验证的条目会单独标注。

## 2. ScriptHost 契约

每个语言宿主实现同一协议：

```rust
trait ScriptHost {
    fn language(&self) -> Language;
    fn load(&mut self, ctx: &mut EngineCtx, id: &str, source: &str) -> Result<ScriptInfo, EngineError>;
    fn unload(&mut self, ctx: &mut EngineCtx, id: &str) -> bool; // 目标演进：允许传递上下文或通过 unload 钩子/ScriptOwned 清理归属资源
    fn list(&self) -> Vec<ScriptInfo>;
    fn eval(&mut self, ctx: &mut EngineCtx, code: &str, name: &str) -> Result<Value, EngineError>;
    fn emit(&mut self, ctx: &mut EngineCtx, event: &str, payload: Value);
    fn emit_to(&mut self, ctx: &mut EngineCtx, id: &str, event: &str, payload: Value) -> Result<(), EngineError>;
    fn source_matches(&self, id: &str, source: &str) -> bool;
    fn watched_files(&self, id: &str) -> Vec<String>; // 目标新增：返回入口及已解析依赖模块路径
}
```

语义要求：

- `id` 是脚本标识，通常为相对项目根的路径并统一使用 `/`；
- 语言由扩展名决定：`.lua`、`.js/.mjs/.cjs`、`.ts/.mts/.cts`；
- `load` 失败不能留下半注册脚本；
- `emit` 必须隔离单个脚本的异常，不因一个脚本抛错而跳过其余脚本；
- 宿主返回的错误要转换为 `ScriptInfo.error` 或 `ScriptError`，包含事件名、消息、行列与源码行（可得时）；
- `eval` 在隔离的短生命周期上下文中求值，不应污染持久脚本状态。

## 3. ScriptHub 职责

`ScriptHub` 是引擎侧中枢：

- 持有按语言注册的宿主表，一种语言在同一 Hub 中保留一个宿主；
- 根据脚本 ID 的扩展名选择宿主；
- 维护 `ScriptsConfig`（watch、超时、内存、错误上限）；
- 管理 `initialized` 状态，保证 `init` 正常只自动投递一次；
- 记录错误并折叠重复错误；
- 轮询项目文件变化并重新加载已加载脚本；
- 清除指定脚本的加载错误。

错误折叠键为 `(script, event, message)`。相同错误重复出现时只增加 `count` 并更新最近帧号。达到 `max_errors` 时淘汰最旧条目。

## 4. 脚本隔离模型

### 4.1 每文件一个 VM

设计上每个脚本文件拥有独立 VM/全局环境：

- 全局变量互不污染；
- 模块图按脚本组织；
- 脚本间通过世界状态、Capability 与事件通信；
- 热重载只替换目标脚本的 VM 与闭包状态。

代价：大量脚本会增加 VM 数量与内存占用。v1 接受该取舍，因为隔离和故障边界比单 VM 的少量性能优势更重要/agent 可调试性更重要。

### 4.2 长期状态

热重载会丢失脚本局部变量与闭包。需要跨重载保存的数据应写入：

- Rust 组件；
- 脚本组件；
- 项目文件（需 `fs.write`）。

文档与模板必须明确这一点，避免用户把关键状态只放在 VM 闭包里。

## 5. `engine` 对象与语言层薄绑定规范（Thin Binding Spec）

脚本中可用的 `engine` 对象由 Capability 注册表生成或映射，必须遵守与注册表同源的显式绑定规范（[ADR-0002](adr/0002-single-capability-registry.md)）：

- 底层原语：`engine.call("world.spawn", params)`；
- 分组代理：`engine.world.spawn(params)`、`engine.asset.load(params)`；
- 事件订阅：`engine.on(event, handler)`（同时同步 `SubscribedEvents` 集合供 Phase 3 按需 Tap）；
- 日志：`engine.log.info(...)` 等薄封装；
- **实体便利代理（正式糖衣映射规范）**：
  - `world.spawn` 返回的实体对象绑定了规范化的便利方法，其**唯一合法语义**为透传对应能力：
    - `entity:get(compName | names[])`（Lua） / `entity.get(nameOrList)`（JS） → 调用 `world.get({ entity: id, components: ... })` 并对单组件调用解包返回该组件值；
    - `entity:set(components)` → 调用 `world.set({ entity: id, components })`；
    - `entity:remove(names)` → 调用 `world.remove({ entity: id, components })`；
    - `entity:despawn(recursive?)` → 调用 `world.despawn({ entity: id, recursive })`；
    - 保留实体 ID 字段 `entity.entity`（或 `entity.id`）；`world.query` 返回行中的 `entity` 字段与 `.d.ts` 类型声明保持一致；
  - 所有便利方法共用完全相同的 `EngineError` 抛出与权限检查路径，不得新增注册表之外的私有行为。
- **Lua 空表 `{}` 歧义消解规则（修订补充，待代码对齐）**：
  - Lua 中 `{}` 无法区分 JSON `{}` 与 `[]`。转换器依据目标 Capability 的 `params` Schema（或显式辅助标记 `engine.array({})` / `engine.object({})`）决定编码形态：当目标字段 Schema 为 `array` 时把空表编码为 `[]`，为 `object` 时编码为 `{}`；在无明确 Schema 落脚点（如任意脚本组件根值）时默认编码为 `{}`，需要空数组时使用 `engine.array({})`。

Lua 入口：

```lua
local engine = require("pureengine") -- 也可直接使用全局 engine
```

TypeScript 入口：

```ts
import { engine, type Entity } from "pureengine";
```

`pureengine` 模块必须由宿主注入或由受控加载器提供；脚本不能通过任意文件路径加载宿主外代码。

## 6. 事件模型

### 6.1 引擎与异步生命周期事件

| 事件 | 载荷要点 | 投递时机 |
|---|---|---|
| `init` | `{}`（首次）或 `{"late": true, "reload": false}` | 每脚本一次（正常路径） |
| `reload`（规划，[architecture-review-followup.md](architecture-review-followup.md)） | `{"previous_ok": bool}` | 热重载成功后替代混淆式重发 `init`，未就绪脚本可回退 `init{late:true, reload:true}` |
| `unload`（规划） | `{"reason": "reload" \| "unload"}` | 热重载切换或卸载前在旧 VM 调用（受短超时保护），允许脚本主动清理 |
| `update` | `dt`、`elapsed`、`frame` | Phase 4；暂停且非单步时不投递 |
| `screenshot` | 路径、尺寸、字节数、ASCII、主色、`(session_id, world_rev)` | 截图完成后 |
| `operation_completed`（规划，[ADR-0005](adr/0005-agent-verification.md)） | `op_id`、`capability`、`status`、`result?`、`error?` | Phase 6；所有异步能力（含 `asset.load`、`scene.spawn`、`app.screenshot`、`app.step`）终态统一投递 |
| `asset_loaded` / `asset_load_failed`（规划） | `op_id`、`path`、`asset_type`、`error?` | Phase 6；资产加载终态专用事件（替代已被移除的不可反射 `UntypedAssetLoadFailedEvent` Tap） |
| `scene_spawned`（规划） | `op_id`、`path`、`entity` | Phase 6；使脚本在 `scene.spawn` 完成后能拿到根 `entity` ID |

### 6.2 Bevy 消息事件

输入与窗口相关消息按**活跃脚本订阅集合（`SubscribedEvents`）按需 Tap** 为 JSON，并可按消息类型名订阅（仅支持可反射的 9 类消息，参见 D-07 与 `events::tapped!`）：

- `KeyboardInput`
- `KeyboardFocusLost`
- `MouseButtonInput`
- `MouseWheel`
- `MouseMotion`
- `TouchInput`
- `CursorMoved`
- `WindowEvent`
- `GamepadEvent`

> 注：原列于此处的 `AssetLoadFailed`（`UntypedAssetLoadFailedEvent`）因不可反射已从 Tap 移除（D-07）；资产加载失败统一通过 §6.1 `operation_completed` / `asset_load_failed` 异步事件向脚本报告。

### 6.3 便捷事件

| 事件 | 来源 | 载荷要点 |
|---|---|---|
| `key_down` | KeyboardInput Pressed | key、logical、text、repeat |
| `key_up` | KeyboardInput Released | key |
| `mouse_move` | CursorMoved | x、y、dx、dy |
| `mouse_down` | MouseButtonInput Pressed | button |
| `mouse_up` | MouseButtonInput Released | button |
| `wheel` | MouseWheel | x、y、unit |

`script.events`（设计中）应返回所有可订阅事件、示例载荷及是否为派生事件。Bevy 消息类型的字段说明应来自反射类型卡片，而不是手工维护另一份字段表。

## 7. Lua 宿主设计

目标实现：

- 使用 mlua + Lua 5.4 vendored 构建；
- 只加载安全标准库子集；
- 不提供 `io`、`debug`、`ffi`；`os` 只保留时间相关函数；
- `require("pureengine")` 返回引擎对象；
- 项目内模块只能通过受控加载器解析；
- 每个脚本文件一个独立 Lua 状态；
- 回调设置 hook/时间预算，超限中断并报告 `SCRIPT_ERROR`；
- 设置 VM 内存上限；
- `print` 或日志桥接应进入结构化日志，而不是污染 RPC stdout。

需验证：循环引用、长字符串拼接、递归回调和 C 栈溢出等异常不会穿透 Rust 边界导致进程崩溃。

## 8. JS/TS 宿主设计

目标实现：

- 使用 rquickjs（QuickJS）作为 JS 运行时；
- 使用模块解析器/加载器限制可加载范围；
- 不挂载 `std`、`os` 等宿主模块；
- 每个脚本拥有独立上下文或按文件隔离的模块图；
- 通过 interrupt handler 实现回调超时；
- 设置运行时内存上限；
- TS 源码先由 oxc 的 parser/transformer/codegen 转为可执行 JS，再交给 QuickJS；
- `.d.ts` 由注册表和组件类型卡片生成，但类型剥离不等于完整类型检查；类型错误应在 `pure check` 或编辑器中发现，运行时只保证语法转换后的执行。

需要明确的边界与异步结算规则：

- TS `enum`、参数属性、命名空间等需转译语法应以 oxc 能力为准，不能承诺完整 `tsc` 语义；
- **Promise / 微任务帧边界结算（目标规范）**：每次事件回调末尾在回调退出前执行一次受当前超时预算约束的微任务排空（`drain_jobs`），允许回调内部基于已解析 Promise 的链式处理；但**严禁未决 Promise / 定时器跨帧悬浮**或在桥接上下文失效后修改世界。所有跨帧发动机操作（`asset.load`、`scene.spawn`、`app.screenshot`）一律通过 `operation_completed` / 领域事件回报终态，或在 JS 宿主层以绑定到 `op_id` 事件的轻量回调语义驱动。

## 9. 超时、内存与错误

项目配置提供：

- `timeout_ms`：单次脚本回调预算；
- `memory_mb`：每个 VM 的内存预算；
- `max_errors`：错误记录上限。

超时或内存不足应被报告为 `SCRIPT_ERROR`，并带事件名与脚本 ID。宿主不得无限循环占用主线程。需要注意，VM 级中断是协作式的：原生扩展、长时间 JSON 转换或宿主侧同步工作可能超出预算而无法立刻中断，必须在集成测试中覆盖最坏路径。

错误分两类：

| 类型 | 例子 | 建议处理 |
|---|---|---|
| 致命/加载错误 | 语法错误、模块不存在、初始化抛错 | 从活动脚本中移除或标记 `Error`，要求修复后重载 |
| 运行时错误 | 回调中抛错、Capability 返回错误未处理 | 记录并折叠，不终止其他脚本；达到阈值时可暂停该脚本 |

`fatal` 字段应由宿主明确给出，不应由 Hub 根据消息字符串猜测。

## 10. 热重载（目标生命周期修订，[architecture-review-followup.md](architecture-review-followup.md)）

以下重构修复了原设计中“热重载泄露旧实体”、“`error` 态脚本修正后永不重加载”与“修改依赖子模块不触发重载”的三处断点（当前已验证代码基线见 §14 注记）：

1. **节流与覆盖范围**：在 Phase 6 脚本非活跃边界每 250ms 节流检查；检查集合覆盖状态为 **`Loaded` 与 `Error` 两类脚本**（保证代码改错进入 `Error` 态后，修改源码保存可自动重新触发加载与恢复，仅在内容哈希变化时重试，避免无变化时每帧死循环报同一错误）；
2. **依赖模块图追踪**：`ScriptHost` 每次加载/解析 `require`/`import` 时收集所有项目内模块路径并上报 `ScriptHub::watched_files(id)`，入口脚本或其任一静态依赖模块内容发生变化均触发该入口脚本重载；
3. **原子候选验证与世界归属回收（规划演进）**：
   - **安全编译切换**：候选源码先在独立临时上下文完成解析/编译/顶层定义；编译或加载失败时保持旧 VM 继续运行并记录错误，不摧毁尚能运转的旧脚本实例；
   - **归属与卸载清理**：经脚本调用创建的实体与 `runtime:` 资产可选标记 `ScriptOwned(script_id)`（或由脚本在 `unload` 钩子主动清理）；当策略为 `clean_on_reload` 时，在旧 VM 调用 `unload` 后自动回收其独占归属的实体与未共享运行时资产，再向新 VM 投递 `reload`（或带 `reload: true` 的 `init`），防止每改一次代码场景实体翻倍复制；
4. **路径安全与半写保护**：读取与重载统一经项目根路径检查（拒绝符号链接逃逸）；读文件失败或空文件写一半时跳过并保留旧实例与告警。

## 11. 权限与 Capability 调用（[ADR-0006](adr/0006-security-boundaries-and-extension-layers.md) 修订）

脚本调用 Capability 时，Origin 为 Script，引擎在调用层检查来源准入与权限标签：

- 无标签能力默认允许；
- 有标签能力（`fs.read`、`fs.write`、`engine.control`、`world.admin`、`input.inject`、`net`、`process`）必须在 `project.toml` 授权；
- **`script.*` 控制面独占**：`script.load`、`script.unload`、`script.reload`、`script.eval`、`script.clear_errors` 属于控制面操作，禁止由 `Origin::Script` 发起（已废除不可达的 `script` 权限标签）；
- 脚本身份应包含语言与脚本 ID，便于日志、归属追踪与统计定位；
- 脚本同时受 `[limits]` 会话实体/运行时资产配额与输出路径域硬保护约束，不得绕过 `memory_mb` 或覆写 `project.toml`/`scripts/`。

## 12. 脚本 API 示例（目标形态）

```lua
local engine = require("pureengine")
local player

engine.on("init", function()
  engine.world.spawn({ components = { Camera2d = {} } })
  player = engine.world.spawn({
    components = {
      Name = "player",
      Transform = { translation = { 0, 0, 0 } },
      Sprite = { color = "#ff0000", custom_size = { 64, 64 } },
      Velocity = { x = 120, y = 0 },
    },
  })
end)

engine.on("update", function(event)
  local t = player:get("Transform").translation
  local v = player:get("Velocity")
  player:set({ Transform = { translation = { t[1] + v.x * event.dt, t[2], 0 } } })
end)
```

```ts
import { engine, type Entity } from "pureengine";

let player: Entity;

engine.on("init", () => {
  engine.world.spawn({
    components: { Camera3d: {}, Transform: { translation: [0, 0, 5] } },
  });
  const cube = engine.asset.create_mesh({ shape: "cube" }); // "runtime:mesh/1"
  const blue = engine.asset.create_material_3d({ base_color: "#4488ff" });
  player = engine.world.spawn({
    components: {
      Mesh3d: cube,
      "MeshMaterial3d<StandardMaterial>": blue,
      Spin: { deg_per_sec: 45 },
    },
  });
});
```

以上为目标 API。实体便利方法、返回值的语言层类型和错误抛出方式，需要在 Lua/JS 宿主实现评审时冻结。

## 13. 验收要求

M2 完成前至少应证明：

- 同一最小游戏在 Lua、JS、TS 三种语言下均可无头运行；
- `init/update/key_down` 事件顺序正确；
- 脚本错误只影响当前脚本；
- 无权限脚本调用受限能力返回 `PERMISSION_DENIED`；
- 超时回调被中断；
- 文件修改触发正确脚本重载；
- 脚本不能通过 `require/import` 读取项目外文件；
- 脚本输出不污染 JSON-RPC stdout。
## 14. 生命周期状态机（实现级）

### 14.1 单脚本状态

```text
        load 成功                emit 抛错（非致命）
absent ──────────► loaded ───────────────────► loaded（错误计数 +1）
   ▲                │                              │
   │                │ unload                       │ init 失败/编译失败
   └────────────────┘                              ▼
   ◄──────────────────────────────────────────  error（保留在 list 中）
        load 再被调用（替换 VM）                │
                                                └── 再次 load 成功 → loaded
```

- `absent`：宿主中无此 ID；
- `loaded`：VM 存在，事件可投递；
- `error`：宿主保留诊断信息且不投递业务事件（`ScriptInfo.status = Error`，`error` 字段为首条错误消息）。**目标修订（待代码对齐）**：热重载应对 `loaded` 与 `error` 态脚本同样比对入口及其依赖模块的内容哈希，文件变化时自动尝试重加载恢复（原实现仅检测 `loaded` 态，导致语法写错后无法自动恢复）；
- 同 ID 再次 `load` = 替换：候选成功后再替换旧 VM，并按第 10 节策略执行 `unload` 与归属清理。

### 14.2 Hub 初始化

- `initialized=false` 时，`engine_stage` 每帧调用 `emit_init`，首次调用投递 `init{}` 并置真；
- 此后新 `load` 的脚本在 `load` 返回前被单独投递 `init{"late":true}`；
- `init` 回调抛错走运行时错误记录（事件名 `init`），不回滚 `initialized`。

### 14.3 投递顺序

同一事件内按宿主注册顺序、宿主内按 `list()`（ID 字典序）顺序投递。每脚本独立捕获错误，不中断其余脚本。`update` 仅在非暂停帧或单步帧投递（见架构文档帧序）。

### 14.4 eval 上下文

- 短生命周期：全新 VM 或隔离上下文，不进入 `list()`；
- 仍受同一 bridge 与权限约束（来源为 Script，脚本标签取 eval .name 推导的 ID 或 `"eval"`）；
- 结果必须转为 JSON 值；值不可序列化（函数、循环引用）时返回 `SCRIPT_ERROR` 并指出该点；
- eval 超时、内存上限与正式脚本相同。

### 14.5 宿主必须导出的额外信息

| 信息 | 用途 |
|---|---|
| `hooks` | `ScriptInfo.hooks`：订阅事件名列表（按订阅顺序，重复订阅去重） |
| `load_ms` | 编译 + 顶层执行耗时 |
| `source_matches` | 热重载比对：宿主应保存源码哈希，而不是 Hub 每次读盘再做字符串比对（现默认实现为 true，意味着**宿主未实现比对时热重载永不触发**，必须在每个宿主中实现） |

## 15. 语言绑定细则（Lua）

| 事项 | 规则 |
|---|---|
| 全局污染 | 每文件独立状态；标准库按文件复制语义由 mlua 提供 |
| `engine` 注入 | `require("pureengine")` 与全局 `engine` 指向同一对象 |
| 调用错误 | Capability 错误以 Lua error 抛出，错误对象含 code/message/hint/path，可被脚本 `pcall` 捕获 |
| 实体句柄 | `world.spawn` 返回的表是轻量句柄代理（`get/set/remove` 转发到 world 能力），失效时操作返回 `STALE_ENTITY` 风格错误 |
| 数值 | Lua number ↔ JSON number；整数/浮点由 serde 转换规则决定，不做静默取整 |
| 超时实现 | `set_hook` 行钩子检查每 N 条指令时的单调时钟；超过 `timeout_ms` 抛错中断 |
| 内存 | `set_memory_limit(memory_mb)`；分配失败按脚本错误记录，宿主不得 panic 穿透 |
| 沙箱 | 仅安全子集（string/table/math/utf8/package 受控/os 时间函数）；模块搜索路径只包含项目根与 `pureengine` 注入点 |

## 16. 语言绑定细则（JS/TS）

| 事项 | 规则 |
|---|---|
| 模块系统 | ESM 静态解析；加载器只允许项目相对路径与 `pureengine` 虚拟模块；`import` 失败为加载错误（fatal） |
| TS 处理链 | `oxc` Parser（source_type 按扩展名）→ Transformer（仅类型剥离相关变换）→ Scoping → Codegen → QuickJS 执行 |
| 类型检查 | 运行时不做完整检查；`pure check` 只做“可解析且可剥离”报告。生成的 `.d.ts` 由注册表产生，编辑器端类型错误不阻止运行 |
| 异步 | `Promise`/微任务在帧边界结算：事件回调内启动的异步工作若在帧后修改世界，视为越界（实现期以“回调期间同步执行、帧后不自动续跑”为准，并在模板中警示） |
| 中断 | `set_interrupt_handler` 按单调时钟判定超时；超限错误归为该回调的运行时错误 |
| 内存 | QuickJS runtime 级别上限（按 VM/上下文设定，评审冻结） |
| 对象桥 | JS 对象 ↔ JSON 以结构化克隆语义转换；函数、类实例、循环引用在进入引擎前必须显式转普通对象，否则 `SCRIPT_ERROR` |

## 17. 错误对象字段

宿主报告的 `ScriptFailure` 字段映射：

| 字段 | 来源 | 必填 |
|---|---|---|
| `message` | VM 错误文本（首行） | 是 |
| `line`/`column` | 宿主可得时给出 1 基行列 | 否 |
| `source_line` | 对应源码行原文 | 否 |
| `fatal` | 编译/模块/顶层错误为 true；回调错误为 false | 是 |
| `event` | 当前投递事件或 `"load"`/`"eval"` | 是 |

## 18. 游戏开发补充

JS 能力代理支持省略参数，JSON 数组以原生 JS 数组表示。`world.spawn` 返回实体便利对象，`world.get` 返回完整数据对象。`ui_click` 事件带 `entity`，实际按钮激活和 `ui.click` 使用同一事件路径。

脚本入口、手动加载和热重载使用同一项目根路径检查，符号链接指向项目外时拒绝读取。热重载遇到越界路径时保留现有脚本并记录警告。

JS 值转 JSON 时保留空数组和对象的 `length` 字段。循环引用、超过 128 层的嵌套、非有限数、函数和 BigInt 返回脚本错误。JS 数字使用双精度浮点数，超过安全整数范围的整数无法保证精确。

Lua 入口脚本的顶层执行也受超时约束。Lua 与 JS 的每个事件处理函数分别获得新的时间预算，JS 在 VM 长时间空闲后不会沿用创建时的截止时间。
