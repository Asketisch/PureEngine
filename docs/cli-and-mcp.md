# CLI、JSON-RPC 与 MCP 设计

## 1. 总体原则（Control Plane vs Data Plane）

`pure` CLI、stdio JSON-RPC 和 MCP 共享同一架构边界（[ADR-0002](adr/0002-single-capability-registry.md)）：

```text
Project Control Plane: pure init / check / test / types / run / MCP 会话控制
                             │
Engine Data Plane:   pure call / stdio JSON-RPC / MCP 数据工具 / 脚本 engine 对象
                             ▼
                     Capability Registry → EngineCtx → Bevy World
```

因此：

- **Engine Data Plane** 中任何世界、资产、场景、时间、输入、查询能力，只要在注册表中存在就必须能被发现；前端不得私增注册表之外的隐藏引擎操作；
- **Project Control Plane** 作用于磁盘项目与进程生命周期（`init`、`check`、`test`、`run`、MCP 会话启停与重置），由 CLI 与 MCP 控制面显式建模，不再伪装成世界能力；
- 工具参数、错误码、权限和危险等级来自注册表元数据；传输层只负责输入输出、会话生命周期和格式化。

当前实现状态：`pure mcp` 默认持久暂停会话，`--oneshot` 为显式无状态单次，`--session` 兼容接受（已实现并由 CLI 测试验证）。

## 2. stdio JSON-RPC 传输

### 2.1 格式

- 一行一个 JSON-RPC 2.0 对象；
- 输入来自 stdin，输出写入 stdout；
- stdout 只允许协议消息，日志必须进入 stderr 或结构化日志缓冲；
- 空行被忽略；
- `id` 缺失表示通知，不发送响应；
- `id` 保留调用方原始类型（数字或字符串）。

### 2.2 方法映射

| JSON-RPC method | 映射 |
|---|---|
| `capabilities` | `system.capabilities` |
| `describe` | `system.describe` |
| `schema` | `system.schema` |
| `ping` | `system.ping` |
| `call` | 读取 `params.capability` 与 `params.params` 后通用调用 |
| 任意其他字符串 | 直接作为 Capability 名称 |

示例：

```json
{"jsonrpc":"2.0","id":1,"method":"system.describe","params":{"name":"world.spawn"}}
{"jsonrpc":"2.0","id":2,"method":"world.spawn","params":{"components":{"Sprite":{"color":"#ff0000"}}}}
{"jsonrpc":"2.0","id":3,"method":"call","params":{"capability":"system.ping","params":{}}}
```

### 2.3 顺序、Pending 与控制旁路

- 写/步进型跨帧请求仍进入 FIFO 收件箱并保持单 Pending 串行顺序；
- **控制面旁路**：`system.ping`、`app.info`、`app.stats`、`log.tail`、`log.errors`、`operation.status`、`operation.cancel` 在 Phase 1 立即响应，不被阻塞队列饿死 30 秒；
- 截图及加载类 Pending 超时为 30 秒，`app.step` 采用 30 秒无进展超时（每完成一个模拟步刷新期限）；
- 通知不产生响应，但可触发操作；
- 宿主内部截图等无请求 ID 操作只通过日志、文件或脚本事件观察结果。

> 架构说明：通过引入只读诊断与 `operation.cancel` 旁路、以及将脚本侧 `asset.load` 从 RPC 控制队列隔离，保留了单 Pending 的严格顺序性，同时消除了盲等假死痛点。

### 2.4 解析错误

- 非法 JSON 返回协议解析错误；
- 缺失 `method` 等不可解析为 Request 的输入返回协议错误；
- 协议错误与 Capability 错误使用不同层次：前者是传输/消息结构问题，后者放在 `error.data` 中保留完整 `EngineError`。

## 3. `pure` CLI 命令设计

### 3.1 命令总览

| 命令 | 作用 | 模式 |
|---|---|---|
| `pure caps [--group G] [--search X]` | 列出能力 | 不启动引擎或以 no_render 自省，评审确认 |
| `pure describe <name>` | 查看能力或组件类型契约 | 自省 |
| `pure schema [--out FILE]` | 输出注册表 Schema / API 文档 | 自省 |
| `pure guide` | 输出操作指南 | 自省 |
| `pure init <name> --lang lua\|js\|ts --dim 2d\|3d` | 初始化项目、清单、入口脚本和 `AGENTS.md` | 文件生成 |
| `pure check` | 校验清单、脚本文件、权限、TS 剥离、资产路径等 | 静态检查 |
| `pure run` | 以 windowed/headless/no_render 运行项目 | 运行 |
| `pure sim [DIR]` / `pure-simulator [DIR]` | Cocos 式本地自编译模拟器（热重载脚本/资产，`project.toml` 自动 Relaunch） | 控制面预览 |
| `pure test [--headless] [--software] [--filter STR] [--reporter text\|json\|junit] [--record-on-fail] [--replay PATH] [--from-checkpoint PATH]` | 执行 Playwright 式外部驱动 `tests/*.spec.{ts,js}`（`pure:test`、checkpoint 隔离、失败写 `.pure/traces/*.trace.json` Failure Trace Dossier）与向后兼容的世界内 `tests/*.{ts,js,lua}` 或黄金回放回归（[ADR-0009](adr/0009-game-data-management-and-deterministic-replay.md)、[ADR-0013](adr/0013-visionless-playwright-headless-testing.md)） | 运行 |
| `pure call <capability> [--params JSON]` | 一次性调用能力并打印结果 | 运行 |
| `pure eval <code> [--language lua\|js\|ts]` | 求值脚本片段 | 运行 |
| `pure types [--out FILE]` | 生成 `api.json`、`llms.txt`、`pureengine.d.ts`、`pureengine.lua` 与 `pure-test.d.ts`（`pure:test` 声明；含实验目录时另生成 `experiments.d.ts`） | 代码生成 |
| `pure exp <new\|check\|flow\|verify\|promote\|archive\|revive>` | 大规模 A/B 实验脚手架、静态/AST 校验、全链路解析（含离线 HTML）、Pairwise 校验与独立仓冷归档（[ADR-0008](adr/0008-scalable-ab-experiment-architecture.md)） | 项目控制面 |
| `pure replay <inspect\|run\|diff\|restore\|pack\|unpack>` | 确定性回放包静态检验、重放校验、字段级差异定位、现场恢复与目录/单文件包互转（[ADR-0009](adr/0009-game-data-management-and-deterministic-replay.md)） | 项目控制面 |
| `pure mcp` | 启动 MCP Server（含无视觉盲测捷径 `snapshot`/`act`/`assert`、只读 `exp_flow_*` 与离线 `replay_inspect`/`replay_diff`） | stdio 服务 |

各命令均已注册，验证范围见 [status.md](status.md) 现行表；参数来源与输出模式的明细见第 8 节。

### 3.1.1 Cocos 式本地模拟器（`pure-simulator` / `pure sim`）

两者共享同一份 `sim_runner` 实现，严格属于 **Project Control Plane**（不新增任何 Data Plane Capability，不修改 `pure_spec` 与 `tests/fixtures/api.json`）：

1. **按平台一次性自编译**：执行 `scripts/build-simulator.sh`（macOS 可加 `--bundle-app` 产出 `PureSimulator.app`）或 Windows 下 `scripts/build-simulator.ps1`，产物落在 `dist/simulator/<target>/` 并附带 `fingerprint.txt`（覆盖 `Cargo.toml`、`Cargo.lock`、`crates/*/Cargo.toml`、`crates/*/src/**` 的 SHA256；引擎未改动时自动跳过编译）。
2. **三层免编译刷新**：
   - 脚本：默认在内存中覆盖 `clean_on_reload = true`（不改写磁盘 `project.toml`，可用 `--no-clean` 退出），复用递归依赖监听与 A4 失败回滚；
   - 资产：模拟器模式显式设置 `AssetPlugin::watch_for_changes_override = Some(true)`，release 预编译模拟器同样实时刷新 `assets/`；
   - 清单：`project.toml` 变化或按 `Shift+F5` 触发 Relaunch（窗口模式下 `exec`/重拉起自身二进制以规避 `winit` 单进程单 `EventLoop` 限制，无渲染/无头模式在进程内重建）。
3. **叠加层与快捷键**（全部标记 `EngineOwned`，不污染 `world.query` / `scene.snapshot` / `world.clear`）：`F3` 切换 HUD、`F5` 热重载、`Shift+F5` Relaunch、`F6` 暂停/恢复、`F7` 单步、`F8` 循环预览分辨率（项目原尺寸 / `1280x720` / `800x600` / `390x844`）、`F9` 展开/收起错误面板、`F10` 保存固定检查点书签、`F11` 导出黑匣子事故包、`F12` 截图至 `.pure/screenshots/sim-<frame>.png`。
4. **参数**：`[PROJECT_DIR]`、`--headless`、`--no-render`、`--frames N`、`--fixed-dt S`、`--no-hud`、`--no-clean`、`--no-watch`、`--no-auto-relaunch`、`--size WxH`、`--log-level LEVEL`、`--control-socket SOCKET_PATH`（Unix 下绑定 `0600` 权限套接字与 `.token` 文件，供 `pure call --attach` 与 `pure mcp --attach` 实时附着；非 Unix 返回显式不支持提示；详见 [ADR-0012](adr/0012-live-attach-extensions-and-distribution.md)）。

### 3.2 `pure run`

建议参数：

| 参数 | 说明 |
|---|---|
| `--headless` | 无窗口 GPU 运行 |
| `--windowed` | 显示窗口运行 |
| `--no-render` | 不启动渲染器与文件资产服务器 |
| `--software` | 在 `--headless` 下强制 `wgpu::WgpuSettings { force_fallback_adapter: true }`（Lavapipe/WARP 软件光栅 CI，[ADR-0013](adr/0013-visionless-playwright-headless-testing.md) Tier B） |
| `--frames N` | 运行 N 帧后，在无 outstanding 请求时退出 |
| `--fixed-dt SECONDS` | 全程固定 delta |
| `--screenshot-at-exit PATH` | 退出前截图 |
| `--rpc` | 启用 stdio 协议 |
| `--log-level LEVEL` | 终端日志级别 |

退出语义：

- 正常帧数完成且无 Pending/未处理请求：退出码 0；
- 脚本存在未解决致命错误：退出码非 0；
- 用户通过 `app.quit` 指定代码时，透传该代码，但只允许约定的 0..255 范围；
- 渲染或资产等不可恢复错误应输出结构化摘要，并以非 0 退出。

`Engine.output` 已有进程内响应收集路径，适合一次性 CLI；真正的 stdio reader 由 CLI 层负责把 stdin 行送入通道，并保证 EOF 时有序关闭。

### 3.3 `pure check`

`check` 不是“运行一下看看”。它应分层报告：

1. `project.toml` 可解析且无未知字段；
2. 入口与附加脚本存在、路径为相对路径、扩展名受支持；
3. 权限标签合法；
4. TS 可被 oxc 解析并剥离类型；
5. Lua/JS 语法可解析（未必执行顶层逻辑）；
6. 引用的静态资源路径在允许目录内；
7. Capability 示例满足 Schema（可生成报告，但不应在每次 check 中重复启动 GPU）。

问题格式应与 `ProjectProblem` 对齐：`severity`、`path`、`message`、`hint`。

### 3.4 `pure init`

生成内容至少包括：

```text
<name>/
├── project.toml
├── AGENTS.md
├── assets/
└── scripts/
    └── main.<ext>
```

模板必须按语言和维度组合生成。入口脚本只应在模板中演示已实现契约；未实现的 `script.events`、`entity:get` 等能力不得在默认模板中作为无注释警告的示例。

## 4. MCP 设计

### 4.1 工具策略与控制面工具

为避免把全部 Capability 展开为独立 MCP 工具造成上下文膨胀（数量以 `pure caps` 输出为准），采用两层工具面加上清晰标注的**项目控制面工具**：

**元工具（Data Plane，始终提供）**

| 工具 | 映射 |
|---|---|
| `capabilities` | `system.capabilities` |
| `describe` | `system.describe` |
| `call` | `system.call` |

**常用专工具、盲测组合工具与控制面工具**

- Data Plane 专工具：`screenshot`（支持 `mode: "auto"|"gpu"|"schematic"` 与 `inline_image: true` 原生 PNG base64 内容块）、`query`、`eval`，其 `inputSchema` 复用对应 Capability Schema；
- 无视觉盲测组合工具（[ADR-0013](adr/0013-visionless-playwright-headless-testing.md)，内部严格编排单一注册表能力，不私增隐藏引擎语义）：`snapshot`（编排 `render.semantic_snapshot` + 可选 `render.text_view`）、`act`（基线快照 → `interact.{click,hover,drag}` / `input.{tap,type_text,sequence}` → 步进 → `render.semantic_diff` 返回 Action Delta）、`assert`（带 `within_frames` 自动等待的 `visible`/`hidden`/`actionable`/`text`/`no_issues`/`event`/`sound`/`data` 断言）；
- Project Control Plane 工具：`check`、`run`（`[MCP run ≠ CLI run]`）、`reset`（冷重建会话或指定 `checkpoint` 恢复）。未知 JSON-RPC 方法返回标准 `-32601` 错误，不再静默回 `null`。

### 4.2 会话与生命周期

**迁移矩阵（Step5 冻结，属 L2）**：

| 旧调用 | 新默认行为 | 迁移路径 |
|---|---|---|
| `pure mcp`（旧：无状态单次，需 `--session` 才持久） | 持久暂停会话 | 旧脚本默认在新默认下等价于旧 `--session`；过渡期首连打印一行 stderr 提示并在 `initialize` 结果中回 `session_mode:"persistent"` |
| `pure mcp --session` | 持久暂停会话（同默认） | 兼容接受，弃用警告，下一里程碑移除 |
| `pure mcp --oneshot`（新增） | 无状态单次（旧默认） | 显式旗标，不打印过渡提示 |

弃用窗口：`--session` 保留两个里程碑后移除；无状态会话不得静默丢世界——客户端未声明模式时一律按持久处理，需要单次必须显式 `--oneshot`。`run` 工具参数：`{frames?: u32, dt?: number, screenshot_path?: string, annotate?: string[], inline_image?: boolean}`，语义为「在当前持久会话推进 N 帧（默认 1）并可选截图」，不再另起进程；与 `pure run` 进程模型同名异义在此显式区分，文档标注 `[MCP run ≠ CLI run]`。

目标默认行为（已切换为默认）：

1. 客户端连接后，`pure mcp` 默认启动**持久且初始暂停**的受控世界会话（支持 `--headless` 离屏 GPU 或 `--no-render` 纯逻辑模式；一次性无状态调用通过 `--oneshot` 显式开启）；
2. 工具调用进入与 JSON-RPC 相同的 Capability 调用路径，每次观察与截图返回 `(session_id, sim_step, world_rev)`（见 [ADR-0005](adr/0005-agent-verification.md)）；
3. Pending、控制旁路、权限和 Origin 规则与 RPC 一致；
4. 客户端断开（EOF）时等待当前收尾与输出冲刷后优雅退出，不留孤儿进程；
5. 单会话顺序处理，禁止多客户端并发未定义地共享可变世界。

### 4.3 资源与提示（已实现）

`initialize` 声明 `capabilities: { tools: {}, resources: {}, prompts: {} }`：

- **`resources/list` + `resources/read`**：实时派生 `pure://guide`、`pure://capabilities/summary`（分层 `llms.txt`）、`pure://project`、`pure://world/summary`（`app.stats` + `render.viewport_summary`）、`pure://errors/recent`；
- **`prompts/list` + `prompts/get`**：内置 `create_game_loop`、`diagnose_replay_incident`、`add_regression_test` 三套高频工作流模板。

这些内容均由注册表、清单与活体会话实时生成，而不是维护静态副本。

## 5. 代码生成

代码生成产物应视为可再生文件：

- `api.json`：`system.schema` 的落盘形态；
- `llms.txt`：面向文本模型的精简契约摘要（< 18 KB 预算门禁）；
- `pureengine.d.ts`：TS `engine` 对象、Capability 参数和结果类型；
- `pure-test.d.ts`：Playwright 式外部测试驱动 `declare module "pure:test"` 环境声明（独立环境声明文件，避免与 `pureengine.d.ts` 模块导出冲突）；
- `pureengine.lua`：按组生成的 LuaLS 类/函数签名注解。

生成规则：

- 输入只来自注册表和 TypeIndex；
- 同一输入重复生成应幂等；
- 生成失败应指出缺失元数据的 Capability 或类型；
- 生成产物进入仓库前需由 `pure check` 或测试验证。

## 6. 进程与输出纪律

1. stdout 只输出协议和明确的命令结果；
2. 人读说明、进度和日志输出到 stderr；
3. JSON 模式下，命令结果必须是单个 JSON 对象；
4. Bevy tracing 默认输出不得混入 stdio RPC 通道；
5. 子进程退出要等待 RPC 响应落盘和截图完成；
6. Windows/macOS/Linux 的换行与信号处理应一致。

## 7. 架构决策落地注记（2026-12-16 评审后）

- **自省命令边界**：`pure caps/describe/schema/guide` 只需 `pure_spec` 与 `no_render` 类型注册表，不启动图形渲染器；
- **Control Plane vs Data Plane**：`run` 与 `check` 在 MCP 专工具中归属 Project Control Plane；Data Plane 专工具仅作注册表透传；
- **默认持久会话**：目标规范下 `pure mcp` 默认持久会话（与现有 `--session` 对齐迁移时需提供短暂过渡提示），`--oneshot` 显式单次调用。
## 8. 命令线协议明细（实现冻结项）

### 8.1 参数来源优先级

| 输入方式 | 适用命令 | 规则 |
|---|---|---|
| 具名 flag | `pure run/call/eval/types` 等 | `--name value` 与 `--name=value` 等价；布尔 flag 不取参数 |
| 位置参数 | `describe <name>`、`call <capability>`、`init <name>` | 对应各 Capability 的 `positional` 字段或命令自有位置量 |
| `--params <json>` | `pure call` | 值必须为完整 JSON；解析失败报用法错误（exit 2） |
| `--params @path` | `pure call` | 从文件读入 JSON（评审冻结：支持 `@-` 表示 stdin） |
| stdin | 纯 `--rpc`/MCP | 每行一条协议消息；EOF 视为会话正常结束 |

布尔与数值 flag 解析失败、未知 flag、缺参均属用法错误：输出用法摘要到 stderr，退出码 **2**。

### 8.2 输出模式

| 模式 | stdout | stderr | 退出码 |
|---|---|---|---|
| 默认（人读） | 结果的人读摘要 | 日志 | 0 成功；非 0 能力/运行错误；2 用法错误 |
| `--json` | 单个 JSON 对象（能力结果或 `{ok, ...}` 包装以命令为准） | 仅错误摘要 | 同上 |
| `--rpc`/MCP | 纯协议行 | 诊断 | 进程退出码取 `app.quit` 或内部错误码映射 |

`pure caps/describe/schema/guide` 在 `--json` 下直接输出注册表 JSON，不附加人读前缀。`pure caps` 不启动引擎渲染，仅以 `no_render` 类型注册表自省（Step5 定版，消解悬置二选一）。

**退出码映射表（Step5 冻结）**：

| 退出码 | 含义 | 触发 |
|---|---|---|
| 0 | 成功 | 能力/运行正常完成 |
| 2 | 用法错误 | flag 解析失败、未知 flag、缺参、位置参数与 `--params` 冲突（见下） |
| 1 | 通用运行失败 | 脚本未解决致命错误、帧上限未结算退出、渲染/资产不可恢复错误 |
| `app.quit` 码 | 会话主动退出 | `pure run --rpc` 与 MCP 会话以 `app.quit(code)` 的 code（0..=255）作进程退出码，先发响应再退出 |

错误码→退出码：`INVALID_PARAMS/UNKNOWN_CAPABILITY/NOT_FOUND/STALE_ENTITY/PERMISSION_DENIED/UNSUPPORTED/QUOTA_EXCEEDED` 在一次性 `call` 下映射 1 并输出完整错误 JSON；`INTERNAL/RENDER/IO/TIMEOUT` 映射 1 并在 stderr 给诊断摘要。`--json` 包装逐命令冻结：`call/run/eval/test` 输出 `{ok: bool, result?, error?}`（无结果成功省略 `result`），自省四命令直出注册表 JSON 不包装。

**`pure describe <name>` 解析优先级（冻结）**：name 含 `.` → `system.describe`（能力）；不含 `.` → 先按能力裸名解析（`suggest` 唯一命中时），无命中或多义时回落 `registry.describe`（类型名）；皆失败回 `UNKNOWN_CAPABILITY` 并附两类候选。positional 与 `--params` 同给时以 `--params` 为准并警告（不静默覆盖）。

### 8.3 `pure run` 的信号与收尾

1. 收到 SIGINT/SIGTERM（非 Windows）时置内部退出请求，走一帧收尾后退出，不强杀；
2. 窗口模式下没有帧上限也没有 RPC 时默认无限运行（与 Bevy 一致：用户显式启动才运行，文档提示用 Ctrl+C 退出）；
3. 退出前等待：当前 Pending（至其超时或帧上限结算）、截图落盘、RPC 响应冲刷；
4. 帧上限已到且未结算时打印警告并以 1 退出（避免 CI 假绿）。

### 8.4 MCP 工具冻结表（建议，评审确认）

| 工具名 | 映射 | 说明 |
|---|---|---|
| `capabilities` | `system.capabilities` | 含过滤参数原样转发 |
| `describe` | `system.describe` | 含裸名解析 |
| `call` | `system.call` | 任意能力透传 |
| `run` | Project Control Plane（会话执行/批运行控制） | 明确标注为控制面工具（非世界 Capability） |
| `screenshot` | `app.screenshot` | 给定路径（输出域）或默认路径，返回含 `world_rev` |
| `query` | `world.query` | 参数同构 |
| `eval` | `script.eval` | 控制面通道（`Origin::Rpc/Cli`，不受脚本限制） |
| `check` | Project Control Plane（静态检查等价物） | 与 `pure check` 同输出结构 |

专工具的 `inputSchema` 必须与对应 Capability 参数 Schema **字节级一致**（同一生成函数产物），禁止手写副本。

## 9. stdio reader 线程规格

1. 独立线程逐行读取 stdin；空行丢弃；
2. 每行先 `parse_request`：结构错误作为协议错误项（id=null）进入同一队列，不影响会话；
3. 合法行和协议错误经通道入队，按到达顺序处理；
4. stdin EOF 后不再注入新请求；处理完队列和 Pending 后有序退出；
5. 写入端加锁串行，每行一次 `write_all + flush`；
6. 读线程不记录业务日志到 stdout（仅 stderr 诊断）。

## 10. 项目检查与测试

`pure check` 检查清单、路径、入口和 `tests/` 中的脚本语法，不执行脚本顶层代码。Lua 通过 mlua 编译，JS/TS 经 oxc 解析和转译，完整 TypeScript 类型检查仍由 `tsc` 完成。

`pure test --frames N` 默认运行 30 次固定时间步更新，允许 1..10000。自动发现 `tests/` 中的 Lua、JS、TS 文件，每个文件在独立无渲染项目中加载并运行。未发现文件时运行项目冒烟。错误或未完成响应产生非零退出码，JSON 输出保留 `ok`、`script_errors`、`output` 并附 `cases`。每个用例报告实际更新次数和请求次数，脚本提前中止步进时测试失败。

`pure mcp` 默认持久暂停会话（`--session` 兼容、`--oneshot` 显式单次），支持 `app.step`、`app.resume`、`app.pause` 及只读控制旁路；`initialize` 回 `session_mode`。`--headless` 支持离屏截图。关闭 stdin 时服务器在完成收尾后退出；调用 `app.quit` 时先发送响应，再以指定退出码结束会话。
