# 总体架构设计

## 1. 目标与非目标

### 1.1 目标

PureEngine 的目标不是再造一个通用渲染器，而是为 Agent 和命令行工具提供一个可发现、可调用、可验证的 2D/3D 游戏引擎操作面：

- 用统一 Capability 接口操作 ECS、资产、场景、时间、输入、日志和脚本；
- 在窗口、无头 GPU、`no_render` 三种模式下运行同一套能力；
- 让 Agent 不依赖图形编辑器即可启动应用、推进帧、注入输入、读取状态、截图并根据结果修正项目；
- 让 Lua、JS、TS 与 JSON-RPC 调用同一份能力契约，避免“脚本能做、CLI 不能做”的分叉；
- 保留直接使用 Bevy/Rust 系统进行高性能开发的路径。

### 1.2 v1 非目标

- 不自研渲染器、着色器管线或资产加载框架；
- 不提供可视化编辑器；
- 不在 v1 中提供不可信网络远程访问；JSON-RPC 只通过本地 stdio；
- 不把脚本组件作为高性能原生组件的替代品；性能敏感逻辑仍应使用 Rust/Bevy 系统；
- 不承诺在设计评审前冻结所有 Capability 参数形状。破坏性变化应在里程碑切换时集中处理并记录。

## 2. 系统上下文

```text
┌──────────────────────────── 操作面 ────────────────────────────┐
│ pure CLI   JSON-RPC(stdio)   MCP Server   Lua    JS / TS       │
│    │             │               │          │        │        │
│    └─────────────┴───────────────┴──────────┴────────┘        │
│                         Capability Registry                    │
└──────────────────────────────┬─────────────────────────────────┘
                               │
┌──────────────────────────────▼─────────────────────────────────┐
│ pure_spec                                                      │
│ CapabilitySpec / Registry / EngineError / RPC 消息类型          │
│ 不依赖 Bevy；供 CLI、MCP、代码生成和测试复用                     │
└──────────────────────────────┬─────────────────────────────────┘
                               │
┌──────────────────────────────▼─────────────────────────────────┐
│ pureengine                                                     │
│ Engine / EngineCtx / Session / RPC Pump / Events / Reflect     │
│ ScriptHub / Screenshot / Project / TypeIndex / Capabilities    │
└──────────────────────────────┬─────────────────────────────────┘
                               │
┌──────────────────────────────▼─────────────────────────────────┐
│ Bevy 0.20.1                                                    │
│ ECS / Reflect / Asset / Scene / 2D / 3D / UI / Audio / Input   │
└──────────────────────────────┬─────────────────────────────────┘
                               │
                         wgpu · winit
```

依赖方向必须保持单向：

- `pure_spec` 不依赖 Bevy 或引擎实现；
- `pureengine` 依赖 `pure_spec` 与 Bevy；
- `pureengine_lua`、`pureengine_js` 依赖 `pureengine`，实现 `ScriptHost`；
- `pureengine_cli` 负责组装宿主、选择运行模式，并把 CLI/MCP/stdio 映射到 Capability；
- 脚本语言运行时不能绕过 `pureengine` 直接持有另一套世界状态。

## 3. Crate 职责

| Crate | 职责 | 不应承担 |
|---|---|---|
| `pure_spec` | Capability 注册表、类型化 handler 擦除、JSON Schema、结构化错误、JSON-RPC 消息类型、示例校验工具 | Bevy `World` 访问、窗口、渲染、脚本 VM |
| `pureengine` | Bevy App 组装、帧循环、Session、RPC Pump、反射 JSON、类型索引、场景/资产/世界能力、脚本宿主协议 | 具体 Lua/QuickJS VM 实现、CLI 参数解析 |
| `pureengine_lua` | mlua 宿主、Lua `engine` 对象、沙箱、钩子/超时、事件分发适配 | 复制一套 Capability 列表 |
| `pureengine_js` | QuickJS 宿主、模块解析、TS 类型剥离、`engine` 对象、沙箱与中断 | 自研 TS 完整类型检查器 |
| `pureengine_cli` | `pure` 命令、项目初始化、检查、运行、stdio reader、MCP Server、模板和代码生成入口 | 在 CLI 中重新定义引擎语义 |

当前 `pureengine_lua` 与 `pureengine_js` 仍是占位实现，`pureengine_cli` 仍是 bootstrap 输出；本节为目标职责，不代表已经完成。

## 4. 运行模式

| 模式 | 渲染 | 窗口/事件循环 | 资产服务器 | 典型用途 | 重要限制 |
|---|---:|---:|---:|---|---|
| `windowed` | GPU | winit | 有 | 正常交互运行 | 依赖显示环境 |
| `headless` | GPU 离屏 | 无 winit | 有 | Agent 验证、CI、截图 | 需要 GPU；截图依赖渲染目标与读回路径 |
| `no_render` | 无 | 无 | 无（仅进程内程序化资产集合按代码路径初始化） | 快速逻辑测试、契约测试、无 GPU 环境 | 文件资产、截图、部分渲染类型不可用 |

三种模式必须共享 Capability 名称和参数契约。模式差异通过能力的 `requires`、处理器中的显式检查及结构化错误表达，而不是向调用者暴露另一套 API。

> 设计约束：`no_render` 不是 headless 的静默降级。它不能假装文件资产已加载，也不能返回空截图冒充成功；不支持的能力应返回 `UNSUPPORTED`。

## 5. 帧循环与调度顺序

当前草稿设计将 Agent 操作面置于 Bevy 的 `First` 调度中，并将时间推进拆成控制与脚本更新两部分。目标顺序如下：

```text
First
  EventTaps
    Bevy 输入/资产消息被复制为 JSON，进入 EventQueue
  engine_stage（独占系统）
    1. 增加帧号
    2. run_control：应用暂停/单步/固定步长/退出等动作
    3. 首次运行或迟加载时投递 init
    4. 分发已捕获消息与派生事件
    5. 轮询脚本热重载（节流）
    6. rpc::pump：推进 Pending，再按序处理请求
  Bevy TimeSystems
    按 engine_stage 设置的策略推进时间
  script_update
    记录 last_dt 与 FPS，并向脚本投递本帧 update
```

这样安排的目的：

- `app.step` 的下一步请求应作用于紧接着的 Bevy 时间更新；
- 脚本 `update` 应看到该帧实际采用的 delta，而不是上一帧残留值；
- RPC 请求顺序不会因为截图或资产加载跨帧完成而重排；
- 输入消息在同一帧内可转化为脚本事件与便捷事件。

该顺序目前只是已编码设计，尚需通过集成测试验证，尤其是：时间策略与 Bevy 内部时间系统、先行/后行系统排序、暂停时 `update` 是否完全不投递、单步帧是否投递一次 `update`。

## 6. 帧上下文：EngineCtx、Session、ScriptHub

### 6.1 EngineCtx

`EngineCtx` 是 Capability handler 的唯一上下文，由三个裸指针组成：

- `*mut World`
- `*mut Session`
- `*mut ScriptHub`

它被设计为 `Copy`，每次调用传入新副本。访问器要求 `&mut self`，使借用检查器尽量阻止“持有 World 借用期间再发起嵌套调用”的错误模式。

必须维持的不变量：

1. `EngineCtx` 只能在 `Session` 与 `ScriptHub` 已从 Bevy World 中取出、且当前独占系统存活期间使用；
2. 副本指针不得逃逸到所属帧之外；
3. 脚本回调期间只能通过 bridge 获取新的上下文副本；
4. 原始上下文的借用不得跨越脚本 VM 回调或嵌套 Capability 调用；
5. `EngineCtx` 构造后不再改写其指针字段。

`unsafe` 只允许集中在 `ctx.rs` 与 `bridge.rs`。其余模块应遵循 `#![deny(unsafe_code)]`。这一约束是设计目标，新增代码不得以局部便利为由扩散 `unsafe`。

### 6.2 Session

`Session` 保存不属于 Bevy 世界数据的引擎会话状态，包括：

- Capability 注册表；
- 当前调用来源 `Origin`；
- 脚本权限集合；
- VM 是否忙碌；
- 跨帧动作（暂停、单步、退出、重载）；
- 结构化日志缓冲；
- 调用统计与最近错误；
- 启动时间、帧号、FPS、`last_dt`；
- 模式、尺寸、帧上限、固定步长；
- 项目、资产根；
- RPC 输入/输出通道及请求收件箱；
- 当前请求 ID 与 Pending；
- 退出截图状态；
- 折叠后的脚本错误。

`Session` 本身是一个 Bevy Resource，但帧循环会在独占阶段将其临时取出。任何其他系统不得在该阶段并发访问同一会话状态。

### 6.3 ScriptHub

`ScriptHub` 是引擎侧的脚本中枢，以非发送资源形式存在。它聚合多个语言宿主，但不依赖具体 VM 实现，职责包括：

- 按语言查找宿主；
- 加载/卸载/列出脚本；
- 投递 `init` 和其他事件；
- 记录并折叠脚本错误；
- 按节流策略检查文件变化并热重载；
- 保证已初始化脚本的 `init` 只自动投递一次；迟加载脚本收到带 `late: true` 的 `init`。

`ScriptHub` 不应直接解析 Lua/JS 语法，也不应持有与语言无关的脚本内部状态。

## 7. 调用来源与权限

`Origin` 表示调用方身份：

| Origin | 信任级别 | 权限检查 |
|---|---|---|
| `Host` | 引擎内部 | 不做脚本权限检查 |
| `Rpc` | 本地可信操作者 | 不做脚本权限检查 |
| `Cli` | 本地可信操作者 | 不做脚本权限检查 |
| `Script { language, script }` | 受限脚本 | 检查 Capability 的 `permission` 标签 |

权限模型只限制脚本，不限制本地 CLI/RPC 操作者。未标注权限的能力默认允许脚本调用；带 `fs.read`、`fs.write`、`net`、`process`、`script`、`engine.control` 标签的能力必须在 `project.toml` 的 `[permissions] grants` 中显式授权。

这意味着：权限不是 Capability 是否存在的开关，也不是类 Unix 的细粒度 ACL。它是“脚本逃生口”的最小授权机制。

## 8. Bridge 与重入规则

脚本 VM 的回调由 C API 驱动，不能自然携带 Rust 上下文引用。因此帧循环通过线程局部变量发布当前 `EngineCtx`，脚本宿主在回调中通过 bridge 调用 Capability。

设计约束：

- 一个线程同一时刻只应有一个活动上下文；
- `ActiveGuard` 必须先于 `EngineCtx` 所有者失效；
- 脚本执行期间设置 `vm_busy`，禁止在脚本回调内调用 `script.*`，避免 VM 嵌套重-enter；
- bridge 调用仍必须经过统一的 `ctx.call_as(...)`，以便权限、统计和来源替换逻辑生效；
- 脚本回调不存在活动上下文时，应返回 `INVALID_STATE`，而不是 panic。

该机制需要用真实 Lua/QuickJS 回调、嵌套调用和异常路径进行集成验证；Miri 只能作为辅助手段，不能替代运行时测试。

## 9. Pending（跨帧挂起）语义

有些操作无法在同一帧内完成：

- `app.screenshot`：等待渲染与截图读回；
- `app.step`：等待指定帧真正运行；
- `asset.load`：等待资产及递归依赖加载；
- `scene.spawn`：等待场景资产加载完成后再生成实体。

这些操作被建模为 `Pending`：

1. 请求先获得响应占位，但不立即发送最终结果；
2. 后续请求进入 FIFO 收件箱；
3. 每帧先推进当前 Pending，完成后再处理下一批请求；
4. Pending 有统一超时（当前设计为 30 秒）；
5. 同一时刻只允许一个 Pending；
6. 新的跨帧操作在已有 Pending 时应返回 `INVALID_STATE`，并说明当前忙碌操作；
7. 通知（无 `id`）和宿主内部操作（退出截图）没有可回复的请求 ID，失败只记录日志，成功结果可通过事件或文件观察。

Pending 的响应顺序必须与请求顺序一致。任何新增强的异步能力都必须先定义：完成条件、失败条件、超时、是否可取消、是否阻塞后续请求。

## 10. Bevy 复用边界

直接复用：

- ECS、调度、关系组件和变更检测；
- 2D/3D 渲染、摄像机、光照、精灵、网格、材质和 UI；
- 资产服务器、图片/glTF/音频/场景加载；
- 窗口、输入消息和时间系统；
- Reflect 类型注册表及文档信息。

自研：

- Capability 注册表和 Schema 导出；
- `EngineCtx`/`Session` 帧上下文和 RPC Pump；
- 反射 JSON 编解码及 Agent 友好的类型约定；
- 类型名解析、脚本组件和运行时资产引用；
- 截图文本预览、确定性单步和无头帧循环；
- 脚本宿主协议、事件派生和错误折叠；
- 项目格式、权限模型、CLI/MCP 映射。

## 11. 架构风险与验证重点

| 风险 | 影响 | 设计要求 |
|---|---|---|
| `EngineCtx` 指针生命周期错误 | 未定义行为或崩溃 | 仅限帧内使用；bridge 不变量审计；真实 VM 回调测试 |
| Bevy 0.20 API 与草稿代码不匹配 | 编译失败、行为偏差 | 以实际编译和集成测试为准，不以草稿导入路径为准 |
| `TypeRegistryArc` 与 `TypeRegistry` 借用关系处理错误 | 编译失败或注册表快照过期 | Capability 调用应获取一致的类型快照，不长期持有跨帧注册表读锁 |
| 无头渲染依赖管线同步和 GPU 轮询 | 截图为空、帧时序与窗口模式不一致 | 分别测试窗口/headless/no_render，不用单一模式结论代替其他模式 |
| 资源/消息被误分类为组件 | `world.*` 行为错误 | 类型分类必须优先识别 Resource/Message，再识别 Component |
| 脚本组件与 Rust 类型名冲突或拼写近似 | 误建脚本组件或误报拼写错误 | 分类规则、相似度阈值和错误信息需测试覆盖 |
| RPC stdout 被日志污染 | Agent 协议解析失败 | stdout 只写协议行；日志只能走 stderr 或进程内缓冲后由协议外通道输出 |

## 12. 待评审决策

1. **单 Pending 模型**：是否接受所有跨帧操作串行化，以换取请求顺序简单可靠？v1 建议接受；未来若要并行加载，需要重新设计完成通知与顺序保证。
2. **时间控制位置**：是否接受 `engine_stage` 位于 Bevy 时间系统之前、`script_update` 位于其后，以保证单步与 `update` 的 delta 一致？
3. **Session 取出模型**：是否接受将 `Session`/`ScriptHub` 从 World 临时取出以换取独占访问？该方案简单，但要求所有直接访问点都经过帧上下文。
4. **`no_render` 能力边界**：哪些能力在无渲染模式应返回 `UNSUPPORTED`，哪些应降级为进程内等价行为？需在能力清单中逐项明确。
5. **RPC 信任边界**：v1 是否确认仅本地 stdio，不提供网络监听？这是默认建议。

## 13. 关键决策的理由、代价与推翻信号（索引）

本节不重复设计内容，只把本文件的重要取舍指向 [tradeoffs.md](tradeoffs.md) 的台账条目，后续维护者应先读台账再改本文件：

| 本文件章节 | 台账条目 | 一句话理由 |
|---|---|---|
| 3. Crate 职责 | T-02 | 契约独立于 Bevy，工具链与文档才可轻量生成 |
| 4. 运行模式 | T-06 | 三种环境（窗口/GPU验证/无GPU）都需要同一契约 |
| 5. 帧循环顺序 | T-07 | 控制先行、update 后计量，保证单步与 delta 一致 |
| 6.1 EngineCtx | T-08 | 独占帧内以副本换取零成本共享，代价是人工不变量 |
| 7. Origin 与权限 | T-36 | 粗粒度标签管逃生口，细节路径由根边界另行约束 |
| 8. Bridge | T-09 | C 回调无法传引用，用线程局部槽位复用统一调用路径 |
| 9. Pending | T-10 | 串行换取顺序与完成语义简单，代价是阻塞 |

若你认为其中任何一条的前提已经变化，请先在台账对应条目下记录新事实，再按 [evolution.md](evolution.md) 的流程发起讨论。

## 15. 单步完成与会话结束

单步 Pending 等待最后一个步进帧的时间更新和脚本 `update` 完成后才返回，后续 RPC 请求在之后处理。stdio EOF 后处理已排队请求和 Pending，再退出并冲刷输出。退出截图失败通过会话报告保留并导致非零退出码。
