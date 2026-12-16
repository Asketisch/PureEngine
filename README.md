# PureEngine

> **Agent 友好的 2D / 3D 游戏引擎**：Rust 内核建在 Bevy 之上，Lua / JS / TS 写玩法，引擎的每一项能力都是一个可发现、可调用、带 Schema 的操作。
>
> 本文档是项目的**总体规划**：目标、原则、架构、接口、里程碑都在这里。详细设计见 [docs/](docs/README.md)，当前工作区状态以 [docs/status.md](docs/status.md) 为准。文中标注「规划」的接口尚未实现。

| 项 | 值 |
|---|---|
| 内核语言 | Rust（MSRV 1.97，edition 2024） |
| 渲染 / ECS / 资产 | [Bevy](https://bevy.org) 0.20.1（底层 wgpu · naga · winit） |
| 脚本 | Lua 5.4（mlua）· JavaScript / TypeScript（QuickJS + oxc） |
| 操作接口 | 能力注册表 → CLI `pure` · JSON-RPC(stdio) · MCP · 脚本全局 `engine` |
| 支持平台（v1） | macOS、Linux、Windows（桌面）；无 GPU 环境可用 `no_render` 模式 |
| 许可证 | MIT OR Apache-2.0（与 Bevy 一致） |

---

## 目录

1. [愿景](#1-愿景)
2. [设计原则：什么叫 Agent 友好](#2-设计原则什么叫-agent-友好)
3. [架构总览](#3-架构总览)
4. [核心概念](#4-核心概念)
5. [接口规划](#5-接口规划)
6. [渲染与依赖：复用什么、自研什么](#6-渲染与依赖复用什么自研什么)
7. [安全与性能](#7-安全与性能)
8. [测试策略](#8-测试策略)
9. [仓库结构](#9-仓库结构)
10. [里程碑与验收标准](#10-里程碑与验收标准)
11. [当前状态](#11-当前状态)
12. [v1 范围之外](#12-v1-范围之外)
13. [待确认的决策](#13-待确认的决策)
14. [参考与致谢](#14-参考与致谢)

---

## 1. 愿景

今天的 AI Agent 已经能写代码、跑命令、看图片，但主流游戏引擎并不是为「用文本和 JSON 操作」设计的：要开编辑器、点按钮、读一堆散落的文档，出错时只有一行日志。

PureEngine 的目标只有一个：**让一个 Agent（或一个只想用命令行的人）不打开编辑器，就能发现、操作、验证并迭代一个 2D 或 3D 游戏。**

- Agent 能问「你能做什么」，拿到带 Schema 的清单；
- 能用 JSON 调用任何一项能力，并得到结构化的结果或带修复建议的错误；
- 能无窗口运行 N 帧、截图、读像素预览，从而自己验证改动；
- 能用 Lua / JS / TS 写玩法，脚本出错不会拖垮引擎，改文件即热重载；
- 人仍然可以把它当普通 Rust + Bevy 项目来写高性能代码。

**渲染层不自研。** 引擎站在 Bevy 的肩上，自己的工作集中在「操作界面」这一层。

---

## 2. 设计原则：什么叫 Agent 友好

| 原则 | 含义 | 落地方式 |
|---|---|---|
| **一个接口** | 不存在「只有 CLI 能做、脚本做不了」的能力 | 所有前端都由同一份[能力注册表](#41-能力-capability)驱动 |
| **可发现** | Agent 不用读源码就知道能做什么、参数是什么 | 每个能力有名称、一句话摘要、JSON Schema、经过校验的示例 |
| **会解释的错误** | 错误说明哪里错、下一步做什么 | `{code, message, hint, details}`；带字段路径；拼写相近时给建议 |
| **可验证** | 改完能自己检查结果 | 无头模式、确定性单步、截图 + 文本预览、结构化日志 |
| **不会崩** | 一次坏调用、一个脚本异常不终止进程 | 处理函数 panic 被捕获为 `INTERNAL`；脚本有超时和内存上限 |
| **默认安全** | 脚本默认无文件 / 网络 / 进程访问 | 基于权限标签的最小授权；VM 沙箱 |
| **不重复造轮子** | 渲染、ECS、资产、窗口一律用现成的 | 直接依赖 Bevy（见[第 6 节](#6-渲染与依赖复用什么自研什么)） |
| **单一事实来源** | 文档即代码 | API 文档、类型声明、MCP 工具都从注册表生成 |

---

## 3. 架构总览

```text
┌────────────────── 前端：全部由同一份能力注册表驱动 ──────────────────────────────────────┐
│  pure CLI          JSON-RPC (stdio)      MCP Server        Lua 5.4       JS / TS         │
│  caps / describe   ↔ Agent / CI          ↔ Agent 客户端    mlua VM       QuickJS + oxc   │
└─────────┬──────────────────┬──────────────────┬──────────────┬──────────────┬────────────┘
          │                  │                  │   bridge     │              │
┌─────────▼──────────────────▼──────────────────▼──────────────▼──────────────▼────────────┐
│  pure_spec   能力注册表：名称 · JSON Schema · 示例 · 危险等级 · 权限标签 · 结构化错误 · 协议类型 │
│              （不依赖引擎，供 CLI / MCP / 代码生成单独引用）                                   │
├──────────────────────────────────────────────────────────────────────────────────────────┤
│  pureengine  引擎核心                                                                   │
│   EngineCtx + Session   每帧上下文：World / 会话 / 脚本中枢，一处构造，处处使用             │
│   engine_stage          帧循环：控制 → init → 事件 → update → 热重载 → RPC                  │
│   rpc                   请求泵：按序应答；需要多帧的操作挂起为 pending                       │
│   reflect_json          组件 ⇄ JSON 的 Agent 友好约定                                     │
│   type_index            类型名解析（短名 / 全路径 / 「你是不是想写…」）                       │
│   script hub            脚本宿主协议（加载 / 事件分发 / 错误归并 / 热重载）                   │
│   caps/*                各能力组的实现                                                     │
├──────────────────────────────────────────────────────────────────────────────────────────┤
│  pureengine_lua · pureengine_js   两种语言的脚本宿主（引擎核心不依赖具体 VM）                │
├──────────────────────────────────────────────────────────────────────────────────────────┤
│  Bevy 0.20   ECS · 反射 · 资产 · 场景 · 2D/3D 渲染 · 窗口/输入 · UI · 音频                  │
│  wgpu · naga · winit                                                                   │
└────────────────────────────────────────────────────────────────────────────────────────┘
```

**一帧发生了什么**（当前基线为控制与 `script_update` 分列在 Bevy 时间系统前后；[ADR-0005](docs/adr/0005-agent-verification.md) 已定稿七阶段受控主干管线作为代码演进目标）：

```text
EventTaps     输入 / 资产消息 → 事件队列
engine_stage  把 Session 与 ScriptHub 从 World 中取出，构造 EngineCtx
  run_control   时间策略、暂停 / 单步、帧数上限、退出
  init          向所有脚本投递一次 init
  events        事件队列 → engine.on(...) 处理函数
  reload        轮询并热重载改动过的脚本（每 250ms 节流）
  rpc           按序应答 JSON-RPC 请求，完成挂起中的请求
把 Session 与 ScriptHub 放回 World
Bevy TimeSystems 推进时间
script_update 向脚本投递本帧 update（暂停且非单步时不投递）
```

---

## 4. 核心概念

### 4.1 能力 Capability

能力是引擎的原子操作，形如 `组.名`：

```rust
// pure_spec：与引擎无关的契约
CapabilitySpec {
    name: "world.spawn",            // 唯一
    group: "world",
    summary: "…一句话…",
    description: "…完整说明…",
    params: JSON Schema,            // 参数
    result:  JSON Schema,            // 返回值
    examples: [ { title, params } ], // 示例，测试套件会用 Schema 逐一校验
    danger: ReadOnly | Mutating | Destructive | External,
    permission: Option<"fs.write" | "engine.control" | "world.admin" | …>,  // 脚本调用所需的授权（或控制面独占）
    requires: Option<"window" | "render" | "assets" | "audio">,            // 运行前提，不满足返回 UNSUPPORTED
}
```

实现侧用带类型的处理函数，注册表负责参数解码、Schema 生成和 panic 捕获：

```rust
registry
    .capability::<SpawnParams, SpawnResult>("world.spawn", "Create an entity with components")
    .example("a red square", json!({ "components": { "Sprite": { "color": "#ff0000" } } }))
    .handler(spawn);   // fn(&mut EngineCtx, SpawnParams) -> Result<SpawnResult, EngineError>
```

**约束（由测试保证）**：名称唯一；每个示例都通过其参数 Schema；每个 Schema 都能编译。

### 4.2 EngineCtx、Session 与帧循环

- **`EngineCtx`**：处理函数拿到的上下文，是三个裸指针的 `Copy` 结构，分别指向本帧独占的 Bevy `World`、引擎 `Session` 和 `ScriptHub`。每次调用都传**新的副本**，因此任何时刻不会有两个同时存活的 `&mut EngineCtx`；访问器一律 `&mut self`，借住 `World` 时不能再发起嵌套调用——由借用检查器保证。
- **`Session`**：不属于世界数据的引擎状态——当前调用来源、权限、待执行动作（暂停 / 退出 / 单步）、日志环、调用统计、RPC 通道与请求队列、挂起中的请求、运行参数。
- **`Origin`**：谁在调用。`Host` / `Rpc` / `Cli` 是可信操作者；`Script` 受权限约束。
- **bridge**：脚本 VM 回调引擎的唯一入口（线程局部的活动上下文）。`unsafe` 只出现在 `ctx.rs` 与 `bridge.rs`，各自写明不变量，其余代码 `#![deny(unsafe_code)]`。
- **挂起请求（pending）**：截图、单步这类需要渲染器或加载器跨帧完成的调用，先挂起，几帧后再应答；其间后续请求排队，**顺序始终不变**。

### 4.3 实体与组件的 JSON 约定

组件按 Rust 类型名书写（`Transform`、`Sprite`、`MeshMaterial3d<StandardMaterial>`）。读写不逐类型手写绑定，而是走 Bevy 的类型注册表与反射（`reflect_documentation` 把文档注释也一并变成 Schema）。JSON 形态刻意对人友好：

| Rust 类型 | 输入写法 | 输出形态 |
|---|---|---|
| `Entity` | `"4v0"`（索引 v 代数）或 `4`（当前占据该索引的实体） | `"4v0"` |
| `Vec2/3/4` | `[x, y, z]` 或 `{"x": .., "y": ..}`（对象形式只改写出的分量） | `[x, y, z]` |
| `Quat` | `{x,y,z,w}`、`[x,y,z,w]`、`{"euler_deg":[x,y,z]}`、`{"axis_angle":[ax,ay,az,deg]}` | `{"x":..,"y":..,"z":..,"w":..}` |
| `Color` | `"#ff0000"`、`"red"`、`[r,g,b]`、`[r,g,b,a]`（0–1 或 0–255） | `[r, g, b, a]` |
| 单字段新类型（`Text2d`、`Name`…） | 直接写内层值 | 内层值 |
| `Option<T>` | `T` 或 `null` | `T` 或 `null` |
| 枚举 | `"Variant"` 或 `{"Variant": ...}` | 同左 |
| 资产句柄 | 资产路径字符串，或 `runtime:mesh/1` 这类运行时键 | 同左 |
| 结构体 | 对象；新建以默认值为底，更新以现值为底，仅覆盖给出的字段 | 完整对象 |

实体 ID 带代数：实体被销毁后索引会被复用，旧 ID 会得到 `STALE_ENTITY` 并附上现在占据该索引的实体，而不会悄悄操作到别人。

### 4.4 脚本组件

Lua / TS 里的 `Velocity`、`Health` 背后没有 Rust 类型。约定是：**不是已注册 Rust 类型名的组件名，一律当作脚本组件**——一段 JSON，存在实体上的一个映射组件里，查询语法与内置组件完全相同。名字与内置类型高度相似（疑似拼错）时报错并给出建议，而不是悄悄创建新组件。

```json
{ "components": { "Transform": { "translation": [0, 0, 0] }, "Velocity": { "x": 1, "y": 0 } } }
```

需要原生性能的组件仍然用 Rust 定义，在 Rust 系统里做类型化查询。

### 4.5 资产引用

- 文件资产按路径引用（相对项目的 `assets/` 目录），支持 `模型.glb#Scene0` 这样的子资源标签；
- 运行时生成的资产（程序化网格、材质、纹理）登记为 `runtime:<kind>/<n>`，这类键可以原样写回组件；
- 字段类型与文件种类不符时立即报错（把 `.png` 填进网格字段 → 提示它其实是 Image）。

### 4.6 三种运行模式

| 模式 | 需要 GPU | 用途 |
|---|---|---|
| `windowed` | 是 | 正常游玩；可同时开 JSON-RPC 让 Agent 操作 |
| `headless` | 是 | 无窗口离屏渲染；跑 N 帧、截图、CI |
| `no_render` | 否 | 纯 ECS + 脚本 + 注册表；毫秒级启动，任何机器可用 |

### 4.7 错误模型

```json
{ "code": "INVALID_PARAMS",
  "message": "unknown field `transation` for `Transform`",
  "hint": "did you mean `translation`?",
  "details": { "path": "components.Transform", "fields": ["translation", "rotation", "scale"] } }
```

错误码：`INVALID_PARAMS`、`UNKNOWN_CAPABILITY`、`NOT_FOUND`、`STALE_ENTITY`、`INVALID_STATE`、`PERMISSION_DENIED`、`UNSUPPORTED`、`SCRIPT_ERROR`（带语言、文件、行列、源码行）、`TIMEOUT`、`IO`、`RENDER`、`INTERNAL`。参数错误经过 `serde_path_to_error` 带上字段路径；名称拼错用 `strsim` 给出建议。

### 4.8 权限模型与路径域（[ADR-0006](docs/adr/0006-security-boundaries-and-extension-layers.md) 修订）

脚本默认只能调用**未打标签**的常规玩法能力。涉及逃生口或全局影响的标签必须在 `project.toml` 显式授权：`fs.read`、`fs.write`（禁写 `project.toml`/`scripts/`）、`engine.control`（运行控制/窗口/时间/渲染）、`world.admin`（`world.clear`/`set_resource`/`scene.restore`）、`input.inject`（输入注入/`ui.click`）、`net`、`process`。`script.*` 生命周期变更能力属于**控制面独占**，仅限本地 `Host`/`Rpc`/`Cli` 调用。CLI 与 RPC 是可信操作者，不受脚本权限标签限制。

---

## 5. 接口规划

本节描述**目标接口**，细节在实现时可能微调；能否使用以 5.1 的状态列和第 11 节为准。

### 5.1 能力分组

状态：原有 12 组 76 个能力已验证。本轮新增 collision 和 ui 两组，当前验证结果见 [docs/status.md](docs/status.md)。逐项参数、默认值、错误和模式行为见 [docs/technical/capability-spec.md](docs/technical/capability-spec.md)。

| 组 | 能力 | 作用 | 状态 |
|---|---|---|---|
| `system` | `capabilities` `describe` `schema` `ping` `call` `guide` | 注册表自描述：清单、单个能力的契约、整份 Schema、通用调用、一页速查 | ✅ |
| `app` | `info` `stats` `pause` `resume` `step` `quit` `screenshot` `window` `set_window` | 运行控制与观察；截图返回 PNG 路径 + 亮度 ASCII 预览 + 主色 | ✅ |
| `registry` | `components` `describe` `resources` | 类型清单（`featured: true` 给出常用约 30 个）、类型卡片（字段、文档、默认值 JSON）、资源列表 | ✅ |
| `world` | `spawn` `despawn` `entities` `get` `set` `remove` `query` `count` `reparent` `clear` `get_resource` `set_resource` | 通用的世界读写，覆盖全部已注册组件 | ✅ |
| `time` | `info` `set_scale` `set_max_delta` `set_fixed_delta` | 时间观察与调整 | ✅ |
| `log` | `tail` `errors` `write` `clear` | 结构化日志环 | ✅ |
| `render` | `info` `set_clear_color` `set_msaa` `set_ambient` | GPU 信息与渲染设置 | ✅ |
| `asset` | `files` `load` `status` `list` `inspect` `create_mesh` `create_material_2d` `create_material_3d` `create_texture` | 列出可用文件、加载与状态、程序化资产 | ✅ |
| `scene` | `snapshot` `restore` `spawn` `save` | JSON 快照 / 恢复；加载 glTF 与 `.scn.ron`；保存场景 | ✅ |
| `input` | `state` `key` `key_codes` `mouse_move` `mouse_button` `mouse_wheel` `release_all` | 注入与观察输入（Agent 驱动的测试） | ✅ |
| `audio` | `play` `stop` `pause` `resume` `set_volume` `list` | 播放控制 | ✅ |
| `script` | `load` `unload` `reload` `list` `eval` `errors` `clear_errors` `events` | 脚本生命周期、求值、错误、可订阅事件清单 | ✅ |
| `collision` | `overlap_2d` | 根据组件和 Transform 查询二维矩形重叠 | 本轮新增 |
| `ui` | `label` `button` `click` | 创建文本和按钮、激活按钮 | 本轮新增 |

### 5.2 JSON-RPC 协议

每行一个 JSON-RPC 2.0 消息，走 stdin / stdout；**stdout 只走协议**，日志全部到 stderr。

- 方法 `capabilities`、`describe`、`schema`、`ping` 对应 `system.*`；
- `call`：`{"capability": "...", "params": {...}}`，通用入口；
- 任何能力都可以直接作为方法名，`params` 即其参数；
- 无 `id` 的请求视为通知，不应答。

```text
→ {"jsonrpc":"2.0","id":1,"method":"system.describe","params":{"name":"world.spawn"}}
← {"jsonrpc":"2.0","id":1,"result":{"capability":{"params":{…},"examples":[…]}, …}}
→ {"jsonrpc":"2.0","id":2,"method":"world.spawn","params":{"components":{"Sprite":{"color":"#f00"}}}}
← {"jsonrpc":"2.0","id":2,"result":{"entity":"3v0"}}
→ {"jsonrpc":"2.0","id":3,"method":"app.screenshot","params":{"path":"shot.png"}}
← {"jsonrpc":"2.0","id":3,"result":{"path":"shot.png","width":1280,"height":720",
                                    "ascii":"…","colors":[{"hex":"#000000","share":0.99},
                                                          {"hex":"#ff0000","share":0.01}]}}
```

### 5.3 脚本 API

每个脚本文件在**独立的 VM** 中运行（各自的全局变量与模块图），彼此只通过世界和事件交互。VM 里有一个从注册表生成的全局对象 `engine`：`engine.call(name, params)` 是原语，`engine.<组>.<名>(params)` 是自动生成的代理，另加少量薄封装（事件订阅、日志、实体句柄）。

**Lua**

```lua
-- scripts/main.lua
local engine = require("pureengine")        -- 也可直接用全局 engine

local player

engine.on("init", function()
  engine.world.spawn({ components = { Camera2d = {} } })
  player = engine.world.spawn({
    components = {
      Name       = "player",
      Transform  = { translation = { 0, 0, 0 } },
      Sprite     = { color = "#ff0000", custom_size = { 64, 64 } },
      Velocity   = { x = 120, y = 0 },       -- 脚本组件：不需要 Rust 类型
    },
  })
end)

engine.on("update", function(event)
  local v = player:get("Velocity")
  local t = player:get("Transform").translation
  player:set({ Transform = { translation = { t[1] + v.x * event.dt, t[2], 0 } } })
end)

engine.on("key_down", function(event)
  if event.key == "Space" then engine.log.info("jump!") end
end)
```

**TypeScript**

```ts
// scripts/main.ts
import { engine, type Entity } from "pureengine";

let player: Entity;

engine.on("init", () => {
  engine.world.spawn({ components: { Camera3d: {}, Transform: { translation: [0, 0, 5] } } });
  const cube = engine.asset.create_mesh({ shape: "cube" }); // → "runtime:mesh/1"
  const blue = engine.asset.create_material_3d({ base_color: "#4488ff" }); // → "runtime:material/1"
  player = engine.world.spawn({
    components: {
      Mesh3d: cube,                            // asset.create_mesh 的返回值
      "MeshMaterial3d<StandardMaterial>": blue, // 泛型组件名要加引号
      Spin: { deg_per_sec: 45 }, // 脚本组件
    },
  });
});

engine.on("update", ({ dt }) => { /* … */ });
```

**事件**：`init`、`update`，Bevy 消息类型（`KeyboardInput`、`CursorMoved`、`MouseWheel`、`WindowEvent`、`AssetLoadFailed`…）以及由消息派生的便捷事件 `key_down` `key_up` `mouse_move` `mouse_down` `mouse_up` `wheel`。`script.events` 返回全部可订阅事件及其载荷示例。

**运行时保障**：单次回调超过 `timeout_ms` 被中断；每个 VM 有内存上限；回调抛错只记录（相同错误归并计数），不影响其他脚本；`watch = true` 时改动文件即热重载（重载会重置该脚本的局部状态，长期状态请放进组件）。

**沙箱**：Lua 只加载安全标准库（不含 `io`、`debug`、`ffi`，`os` 只保留时间函数）；`require` 只能解析项目内模块与 `pureengine`。QuickJS 不挂载 `std` / `os` 模块。文件与网络访问只能经带权限标签的能力进行。

### 5.4 CLI：`pure`

| 命令 | 作用 |
|---|---|
| `pure caps [--group G] [--search X]` | 列出能力 |
| `pure describe <name>` | 一个能力（或一个组件类型）的契约 |
| `pure schema [--out api.json]` | 整份注册表 Schema |
| `pure guide` | 一页速查 |
| `pure init <name> --lang lua\|js\|ts --dim 2d\|3d` | 生成项目与 `AGENTS.md` |
| `pure check` | 校验清单、脚本语法、TS 类型剥离、权限标签；不启动渲染器 |
| `pure run [--headless \| --no-render] [--frames N] [--fixed-dt S] [--screenshot P] [--rpc]` | 运行；结束输出 JSON 摘要，脚本出错时退出码非 0 |
| `pure test` | 独立运行 `tests/` 中的脚本，或执行项目多帧冒烟 |
| `pure call <capability> [--params JSON] [--no-render]` | 一次性调用，打印结果 |
| `pure eval <code> [--language lua\|js\|ts]` | 求值一段脚本 |
| `pure types [--out pureengine.d.ts]` | 从注册表生成 TS 声明与 Lua 注解 |
| `pure mcp` | 启动 MCP 服务器（stdio） |

### 5.5 MCP

`pure mcp` 让 MCP 客户端直接操作引擎。规划为少量元工具（`capabilities`、`describe`、`call`）加若干常用专工具（`run`、`screenshot`、`query`、`eval`、`check`），避免上百个工具挤占上下文。工具的输入 Schema 直接取自注册表。

### 5.6 项目结构

```text
my-game/
├── project.toml          # 机器可读的清单：入口、窗口、权限、脚本、时间、渲染
├── AGENTS.md             # pure init 生成：给 Agent 的项目说明
├── assets/               # 资产根目录（路径都相对这里）
└── scripts/
    ├── main.lua          # 入口（由 project.entry 指定）
    └── lib/…
```

```toml
[project]
name = "my-game"
version = "0.1.0"
description = ""
entry = "scripts/main.lua"
dimension = "2d"            # "2d" | "3d"

[window]
title = "my-game"
width = 1280
height = 720
resizable = true
vsync = true

[permissions]
# 授予脚本的标签；未打标签的能力默认可用（script.* 生命周期变更由控制面独占）。
# 可用：fs.read, fs.write, engine.control, world.admin, input.inject, net, process
grants = []

[scripts]
entries = []                # 额外的入口脚本，各自独立 VM
timeout_ms = 1000           # 单次回调的时间上限
memory_mb = 64              # 每个 VM 的内存上限
watch = true                # 改动即热重载
max_errors = 50             # script.errors 保留多少条

[time]
max_delta = 0.25            # 单帧 dt 上限（秒）
fixed_delta = 0.016666666666666666
time_scale = 1.0

[render]
msaa = "off"                # off | sample2 | sample4 | sample8
power_preference = "high"   # low | high
```

清单拒绝未知字段，拼错立刻报错。

---

## 6. 渲染与依赖：复用什么、自研什么

**原则：Bevy 及其生态已经做好的，一律不做第二遍。** PureEngine 是 Bevy 之上的一层，而不是另一个引擎。

| 领域 | 复用 | 说明 |
|---|---|---|
| ECS | `bevy_ecs` | 多线程调度、查询、关系组件（`ChildOf` / `Children`）、变更检测、必需组件 |
| 2D / 3D 渲染 | `bevy_render`、`bevy_core_pipeline`、`bevy_sprite`、`bevy_sprite_render`、`bevy_pbr`、`bevy_light`、`bevy_mesh`、`bevy_material` | 底层是 wgpu + naga。**不写渲染器，不写着色器管线** |
| 窗口与输入 | `bevy_winit`、`bevy_window`、`bevy_input` | 无头模式去掉 winit，摄像机改为渲染到离屏图像 |
| 资产 | `bevy_asset`、`bevy_image`、`bevy_gltf`、`bevy_audio`、`bevy_text` | 资产服务器、加载器、热重载 |
| 场景 | `bevy_scene`、`bevy_world_serialization` | 原生 `.scn.ron`、glTF 场景 |
| 反射 | `bevy_reflect`（`reflect_documentation`） | 组件 JSON 桥与类型文档的根基 |
| 契约与校验 | `schemars`、`serde_path_to_error`、`strsim`、`csscolorparser` | JSON Schema、带路径的参数错误、「你是不是想写…」、CSS 颜色 |
| 脚本 | `mlua`（Lua 5.4，vendored）、`rquickjs`（QuickJS）、`oxc`（TS 转译） | 都是各自领域里成熟的实现 |

**自研的只有 Bevy 没有的那一层**：

- 能力注册表，以及由它驱动的 CLI / JSON-RPC / MCP / 脚本代理；
- 反射 JSON 桥的 Agent 友好约定（[4.3](#43-实体与组件的-json-约定)）、类型名解析与类型卡片；
- 脚本组件与运行时资产命名；
- 帧循环 `engine_stage`、确定性暂停 / 单步、挂起请求机制；
- 无头渲染封装与带文本预览的截图；
- 脚本宿主协议：隔离、超时、内存上限、热重载、事件分发；
- 项目清单与权限模型。

---

## 7. 安全与性能

**安全**

- 内核是安全 Rust；`unsafe` 只在 `ctx.rs`、`bridge.rs` 两处，各自注明不变量，其余全部 `#![deny(unsafe_code)]`。
- 脚本 VM 沙箱化，没有直接的文件 / 网络 / 进程访问；逃生口能力必须显式授权（[4.8](#48-权限模型)）。
- 所有路径都相对项目目录并做规范化，越界即拒绝。
- JSON-RPC 在 v1 中只走 stdio，是可信操作者通道；未来的网络传输必须带令牌认证，再单独设计。
- 能力带危险等级，前端可据此对 `Destructive` / `External` 操作做确认。

**性能**

- 世界读写、渲染、调度都在 Rust 里，由 Bevy 多线程执行；脚本只在每帧一次的 `engine_stage` 中运行，拿到独占的世界访问，没有锁竞争。
- 跨语言边界按「批」设计：`world.query` 一次返回多行，`world.set` 一次改多个组件，而不是逐实体逐字段往返。
- 性能敏感的逻辑用 Rust 写系统，脚本只做编排——这正是选择 Bevy 作底座的好处。
- 基准与数字放到 M5，在有测量之前不做任何性能承诺。

---

## 8. 测试策略

| 层 | 内容 | 需要 GPU |
|---|---|---|
| `pure_spec` 单测 | 注册表、错误、建议、panic 捕获、Schema 文档 | 否 |
| 引擎单测 | 实体编码、反射 JSON 桥（结构体 / 枚举 / 向量 / 四元数 / 颜色 / 默认值）、类型索引、日志环、清单 | 否 |
| 契约测试 | 所有能力的示例都通过参数 Schema；名称唯一 | 否 |
| 集成测试（`no_render`） | 生成 / 查询 / 修改实体、脚本组件、RPC 往返、错误形态 | 否 |
| 集成测试（`headless`） | 2D 与 3D 各渲染 N 帧并截图，核对尺寸与主色；暂停 + 单步的确定性 | 是 |
| 脚本测试 | 同一示例分别用 Lua / JS / TS 跑通；超时、内存上限、权限拒绝、热重载 | 视情况 |
| CLI 端到端 | `init → check → run`，`caps` / `describe` / `call` 的输出与退出码 | 视情况 |

---

## 9. 仓库结构

```text
PureEngine/
├── README.md                  # 本文档：总体规划
├── AGENTS.md                  # Agent 工作入口（必读）
├── Cargo.toml                 # workspace
├── crates/
│   ├── pure_spec/             # 能力注册表、结构化错误、JSON-RPC 类型（不依赖引擎）
│   ├── pureengine/            # 引擎核心
│   │   └── src/
│   │       ├── engine.rs      #   构建与帧循环
│   │       ├── ctx.rs         #   EngineCtx / Session
│   │       ├── bridge.rs      #   脚本回调引擎的入口
│   │       ├── rpc.rs         #   请求泵与挂起请求
│   │       ├── reflect_json.rs #  组件 ⇄ JSON
│   │       ├── type_index.rs  #   类型名解析
│   │       ├── script.rs      #   脚本宿主协议
│   │       ├── events.rs      #   消息 → 事件
│   │       ├── screenshot.rs  #   截图与文本预览
│   │       ├── project.rs     #   project.toml
│   │       ├── log_buffer.rs  #   日志环
│   │       ├── entity_id.rs   #   "4v0"
│   │       ├── runtime_assets.rs
│   │       ├── assets.rs       #   资产类型与扩展名对照
│   │       ├── script_components.rs
│   │       └── caps/          #   各能力组
│   ├── pureengine_lua/        # Lua 宿主
│   ├── pureengine_js/         # JS / TS 宿主
│   └── pureengine_cli/        # pure：CLI、RPC 传输、MCP、代码生成、模板
├── examples/                  # 2D / 3D × Lua / JS / TS 六示例（已落地）
└── docs/                      # 架构决策记录；api.json / llms.txt 由 `pure types` 生成（不入仓）
```

---

## 10. 里程碑与验收标准

| 里程碑 | 内容 | 验收标准 | 状态 |
|---|---|---|---|
| **M0 基座** | 工作区、Bevy 0.20.1 依赖、`pure_spec`、引擎基础层 | `cargo test -p pure_spec` 通过；`pureengine` 基础层测试全绿 | ✅ |
| **M1 可运行内核** | 帧循环、RPC、截图、事件分发、全部能力组；`lib.rs` 接通 | `cargo test` 全绿；无头测试渲染 2D 与 3D 并截图；`system.capabilities` 列出全部 76 个能力；所有示例通过 Schema | ✅ |
| **M2 脚本运行时** | Lua 宿主、JS / TS 宿主 | 三种语言示例各跑通（含 init/update、实体对象、错误折叠与超时中断）；TS 类型剥离与 `pureengine` 模块导入有测试 | ✅ |
| **M3 CLI 与协议** | `pure` 全部子命令；JSON-RPC 会话 | `pure init/check/run/call/eval/test` 与 stdio RPC 会话均有端到端冒烟；paused/step/screenshot 由帧循环集成测试覆盖 | ✅ |
| **M4 MCP 与代码生成** | MCP 服务器；从注册表生成 TS 声明、Lua 注解、`api.json`、`llms.txt` | `pure types` 生成四件产物；MCP `initialize/tools/list/tools/call` 有集成测试。注：`.d.ts` 已达字段级精度（命名接口/必填/枚举/结果类型），经 tsc 正反例校验；关键组件字段已类型化（见 §11 已知差距的剩余边界） | ✅ |
| **M5 示例与文档** | 每种语言的 2D / 3D 模板；README / AGENTS.md / 决策记录；CI | 六示例（2D/3D × Lua/JS/TS）`check`+`test` 全过；GitHub Actions 三平台矩阵已配置（ubuntu/macos/windows；Windows 腿未实跑，见 §11） | ✅ |
| **M6 扩展** | 二维重叠查询、UI 便捷能力、后续物理、WebSocket 与导出 | 碰撞查询与 UI 本轮新增，其他项目另行规划 | 进行中 |

> M0–M5 已落地并验证（见第 11 节实测命令）；M6 的碰撞查询和 UI 已开始，其余扩展留待规划。gpu headless 截图集成测试需在 GPU 机器上以 `--ignored` 运行。

---

## 11. 当前状态

详细状态以 [docs/status.md](docs/status.md) 为准。概要如下：

**已验证（2026-12-15，macOS arm64 实测）**

```bash
cargo fmt --check && cargo check --workspace --all-targets   # 通过
cargo clippy --workspace --all-targets                       # 0 error
cargo test -p pure_spec                                      # 11 passed
cargo test -p pureengine --lib                               # 41 passed（含契约+行为测试）
cargo test -p pureengine_lua                                 # 4 passed
cargo test -p pureengine_js                                  # 7 passed
cargo test -p pureengine_cli                                 # 8 passed（含 d.ts 字段精度 + tsc 正反校验）
cargo test -p pureengine --test frame_loop                   # 2 passed, 2 ignored
cargo test -p pureengine --test frame_loop -- --ignored      # GPU 机上 2 passed（含截图像素主色断言）
# Windows CI 腿兼容性实证（本机交叉编译，非 CI 运行）：
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
  cargo check --workspace --all-targets --target x86_64-pc-windows-gnu        # 通过
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
  cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings  # 通过
```

- **能力面**：80 个 Capability（`pure caps`），经 `system.capabilities` / JSON-RPC / MCP / 脚本 `engine` 对象四前端同源。
- **脚本**：Lua（mlua 5.4，子集库+最小 `os`）与 JS/TS（QuickJS + oxc 类型剥离）各独立 VM；超时中断、错误折叠、沙箱拒绝裸导入均有测试。
- **CLI**：`pure caps/describe/schema/guide/init/check/run/call/eval/test/types/mcp` 全部可用；`pure run --rpc` 为 stdio JSON-RPC 会话。
- **示例**：`examples/hello_{2d,3d}_{lua,js,ts}` 六个，`pure check` + `pure test` 全过（示例包含相机、程序化立方体、UI 和玩法测试）。

**本轮补强（像素主色断言，2026-12-15 实测过程）**

- 2D：红色 sprite 填满中心窗，实测中心均值精确 `[255,0,0]`，断言 `±16` 内；探针先用 `[255,40,40]±24` 失败后按实测修正，非放宽迁就。
- 3D：第一轮直接失败暴露真 bug——`MeshMaterial3d<StandardMaterial>` 的 spawn 被 `classify` 以「not available」拒绝（`register_types` 只在 NoRender 分支注册世界组件 id，headless 下靠 Bevy 懒注册、id 为空）。已抽 `register_world_components`（幂等）在三模式统一注册。修复后立方体真实出现（bbox x52–75/y35–62，面色约 (102,155,236)），故改用「中心窗蓝主导像素簇 ≥100 且均值蓝主导」断言而非中心均值（立方体仅占帧 ~5%，均值会被背景 (43,44,47) 稀释）。
- 结论：空背景帧会在此失败；2D/3D 两测试均 `ok`（`--ignored` 实测）。

**已知差距（诚实标注）**

- 截图像素断言已补：2D 中心窗均值、3D 蓝色立方体像素簇均有断言（见下「本轮补强」）；未做逐像素金图比对，容差按实测光照/覆盖标定。
- `pure types` 的 `.d.ts` 已覆盖全部注册组件（186 个具名 `Components` 成员，经 `registry.components`+`registry.describe` 同源生成，`tsc` 正反例 19 例含非 featured 组件字段校验见 `crates/pureengine_cli/tests/fixtures/`，生成产物与 fixture 逐字节一致）；脚本组件走索引签名回退，深度嵌套第 3 层字段回退 `unknown`（全文 107 处）。
- CI 三平台矩阵已配置（`.github/workflows/ci.yml`，ubuntu/macos/windows × fmt/clippy/check/test/示例冒烟）。Windows 腿证据：workspace（lib+tests+CLI）已对本机 `x86_64-pc-windows-gnu` 目标完成交叉编译与 clippy `-D warnings`（2026-12-15 实测），运行时行为由该腿自身步骤在每次 push 验证。GPU 截图测试仍需本地 `--ignored` 运行（无 GPU 的托管 runner）。
- D-01/D-04/D-05/D-06/D-08/D-09/D-10 已全部关闭（2026-12-15，含行为回归测试；见 `docs/technical/implementation-plan.md` §4）。

---

## 12. v1 范围之外

- 自研渲染器或着色器语言（需要时直接用 Bevy 的材质与着色器）；
- 可视化编辑器；
- 物理、网络、移动端 / Web 导出（放在 M6 及以后评估）；
- 面向不可信方的网络远程访问（v1 的 RPC 只走本地 stdio）。

---

## 13. 待确认的决策

以下是实现中已采用的取向，欢迎调整：

1. **直接依赖 Bevy 0.20**，而不是在 wgpu 上自建一层。好处是零重复实现；代价是跟随 Bevy 的大版本破坏性变更（用 `pureengine` 一层隔离，`pure_spec` 完全不依赖 Bevy）。
2. **实体 ID 形如 `4v0`**（Bevy 0.20 首代为 0），带代数以检测过期引用。
3. **组件缺省字段取默认值**（补丁语义），而非要求写全。
4. **脚本定义的组件以 JSON 存储**，与内置组件同一套语法；性能敏感的组件仍用 Rust 定义。
5. **每个脚本文件一个独立 VM**；热重载会重置该脚本的局部状态。
6. **文档语言**：README 与设计文档（`docs/`）及仓库内 `AGENTS.md` 均以中文为主，标识符与字符串以代码和契约风格为准。
7. **命令行名为 `pure`**，crate 前缀为 `pureengine`。
8. **许可证** MIT OR Apache-2.0。

---

## 14. 参考与致谢

PureEngine 站在下列项目的成果之上：

- [Bevy](https://bevy.org)——ECS、渲染、资产、场景、窗口与输入；其内置的远程协议（`bevy_remote`）同样以 JSON-RPC 操控运行中的应用，是本项目操作界面的直接参照。PureEngine 在此基础上改用 stdio 传输、补全 Schema 与示例、加入脚本 / 无头 / 截图 / 权限。
- [wgpu](https://wgpu.rs)、[naga](https://github.com/gfx-rs/wgpu/tree/trunk/naga)、[winit](https://github.com/rust-windowing/winit)——图形与窗口。
- [mlua](https://github.com/mlua-rs/mlua)、[QuickJS](https://bellard.org/quickjs/) 与 [rquickjs](https://github.com/DelSkayn/rquickjs)、[oxc](https://oxc.rs)——脚本运行时与 TypeScript 转译。
- [schemars](https://graham.cool/schemars/)、[serde_path_to_error](https://docs.rs/serde_path_to_error)——契约与精确的参数错误。
