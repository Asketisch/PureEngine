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

当前状态：`ScriptHub` 与宿主协议已编码；`pureengine_lua`、`pureengine_js` 仍是占位 crate。本文件描述目标运行时，详细实现必须在 Lua/JS 宿主完成后重新验证。

## 2. ScriptHost 契约

每个语言宿主实现同一协议：

```rust
trait ScriptHost {
    fn language(&self) -> Language;
    fn load(&mut self, ctx: &mut EngineCtx, id: &str, source: &str) -> Result<ScriptInfo, EngineError>;
    fn unload(&mut self, id: &str) -> bool;
    fn list(&self) -> Vec<ScriptInfo>;
    fn eval(&mut self, ctx: &mut EngineCtx, code: &str, name: &str) -> Result<Value, EngineError>;
    fn emit(&mut self, ctx: &mut EngineCtx, event: &str, payload: Value);
    fn emit_to(&mut self, ctx: &mut EngineCtx, id: &str, event: &str, payload: Value) -> Result<(), EngineError>;
    fn source_matches(&self, id: &str, source: &str) -> bool;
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

## 5. engine 对象

脚本中可用的 `engine` 对象由 Capability 注册表生成或映射：

- 底层原语：`engine.call("world.spawn", params)`；
- 分组代理：`engine.world.spawn(params)`、`engine.asset.load(params)`；
- 事件订阅：`engine.on(event, handler)`；
- 日志：`engine.log.info(...)` 等薄封装；
- 实体便利封装（设计中）：`entity:get(...)`、`entity:set(...)` 等，最终应映射到同一组 Capability，而不是宿主私有逻辑。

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

### 6.1 引擎事件

| 事件 | 载荷要点 | 投递时机 |
|---|---|---|
| `init` | 入口脚本加载后；迟加载带 `late: true` | 每脚本一次（正常路径） |
| `update` | `dt`、`elapsed`、`frame` | 每帧；暂停且非单步时不投递 |
| `screenshot` | 路径、尺寸、字节数、ASCII、主色 | 截图完成后 |

### 6.2 Bevy 消息事件

输入与资产相关消息会被 Tap 为 JSON，并可按消息类型名订阅，例如：

- `KeyboardInput`
- `KeyboardFocusLost`
- `MouseButtonInput`
- `MouseWheel`
- `MouseMotion`
- `TouchInput`
- `CursorMoved`
- `WindowEvent`
- `GamepadEvent`
- `AssetLoadFailed`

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

需要明确的边界：

- TS `enum`、参数属性、命名空间等需转译语法应以 oxc 能力为准，不能承诺完整 `tsc` 语义；
- 动态 `import()`、顶层 await、生成器和 Promise 的事件循环模型需要单独定义；
- 脚本中的异步回调不得在引擎帧边界之外无序修改世界，所有世界修改都应回到帧内执行路径。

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

## 10. 热重载

设计流程：

1. 每帧最多按 250ms 节流检查；
2. 只检查状态为 `Loaded` 的脚本；
3. 读取项目根下对应文件；
4. 由宿主比较源码是否变化；
5. 变化时重新 `load`，并按已初始化语义向新实例投递迟到 `init`；
6. 失败时保留错误记录，并发出警告日志。

待验证语义：

- 文件被删除时是否卸载脚本；
- 保存瞬间读到半写入文件时是否回滚；
- 入口脚本重载顺序与依赖脚本重载顺序；
- 多文件同时变化时的错误隔离；
- 入口变化导致模块图变化时，是否需要重启 VM 而不是原地替换。

## 11. 权限与 Capability 调用

脚本调用 Capability 时，Origin 为 Script，引擎检查权限标签：

- 无标签能力默认允许；
- 有标签能力必须在 `project.toml` 授权；
- `script.*` 能力属于高权限逃生口，默认不应允许脚本套娃加载或执行任意新代码；
- 脚本身份应包含语言与脚本 ID，便于日志和统计定位。

脚本不得直接访问宿主文件系统、网络或子进程。所有外部影响应通过带权限标签的 Capability 完成。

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
- `error`：宿主保留诊断信息但不可投递事件（`ScriptInfo.status = Error`，`error` 字段为首条错误消息）。热重载只对 `loaded` 脚本比对源码（现实现如此），**error 脚本的自动恢复策略待评审**：选项为“下次文件变化仍尝试重载”或“必须显式 load”；
- 同 ID 再次 `load` = 替换：旧 VM 与闭包整体丢弃，不做合并。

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
