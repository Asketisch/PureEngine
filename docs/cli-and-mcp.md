# CLI、JSON-RPC 与 MCP 设计

## 1. 总体原则

`pure` CLI、stdio JSON-RPC 和 MCP 不是三套命令系统，而是同一 Capability 注册表的三个前端：

```text
pure 命令行 ─────────┐
stdio JSON-RPC ─────┼→ Capability Registry → EngineCtx → Bevy World
MCP 工具 ───────────┘
脚本 engine 对象 ───┘
```

因此：

- 一个能力只要在注册表中存在，就必须能被发现；
- 前端不得私自增加注册表之外的“隐藏命令”；
- 工具参数、错误码、权限和危险等级都来自注册表元数据；
- 传输层只负责输入输出、会话生命周期和格式化，不负责重新定义业务语义。

当前状态：CLI、stdio reader 和 MCP 已实现。`pure mcp` 沿用单次调用，`pure mcp --session` 使用暂停启动的持久无渲染世界，`--session --headless` 使用离屏 GPU 世界。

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

### 2.3 顺序与 Pending

- 请求进入 FIFO 收件箱；
- Pending 完成前暂停处理后续请求，以保证响应顺序；
- Pending 有 30 秒超时设计值；
- 通知不产生响应，但可触发操作；
- 宿主内部截图等无请求小号操作只通过日志、文件或脚本事件观察结果。

评审关注点：单 Pending 串行模型简单且顺序稳定，但资产加载会阻塞后续观察请求。v1 可接受；若未来需要并行，应先设计按请求 ID 乱序完成和重复完成规则。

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
| `pure test` | 执行项目测试脚本或内置测试入口 | 运行 |
| `pure call <capability> [--params JSON]` | 一次性调用能力并打印结果 | 运行 |
| `pure eval <code> [--language lua\|js\|ts]` | 求值脚本片段 | 运行 |
| `pure types [--out FILE]` | 生成 TS 声明和 Lua 注解 | 代码生成 |
| `pure mcp` | 启动 MCP Server | stdio 服务 |

命令参数的最终形态在 CLI 实现阶段冻结。本表是设计目标，不表示当前二进制已经支持这些命令。

### 3.2 `pure run`

建议参数：

| 参数 | 说明 |
|---|---|
| `--headless` | 无窗口 GPU 运行 |
| `--windowed` | 显示窗口运行 |
| `--no-render` | 不启动渲染器与文件资产服务器 |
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

### 4.1 工具策略

为避免把 60+ Capability 全部展开为独立 MCP 工具造成上下文膨胀，建议两层工具面：

**元工具（始终提供）**

| 工具 | 映射 |
|---|---|
| `capabilities` | `system.capabilities` |
| `describe` | `system.describe` |
| `call` | `system.call` |

**常用专工具（按需提供）**

以设计评审结果为准选取，例如运行、暂停/单步、截图、查询、求值和检查。专工具的 inputSchema 应直接复用 Capability 参数 Schema，不能另行手写近似版本。

### 4.2 会话与生命周期

MCP Server 的生命周期与引擎进程绑定：

1. 客户端连接后，Server 启动或连接到 Engine；
2. 工具调用进入与 JSON-RPC 相同的 Capability 调用路径；
3. Pending、权限和 Origin 规则与 RPC 一致；
4. 客户端断开时，不应留下仍在推进帧循环的孤儿进程；
5. 多客户端并发策略在 v1 应明确为单会话排队或拒绝并发，而不是未定义地共享可变状态。

### 4.3 资源与提示

如 MCP 客户端支持 resources/prompts，可提供：

- 当前注册表 Schema 资源；
- 项目清单摘要；
- `system.guide` 内容。

这些内容必须由注册表/清单实时生成，而不是维护静态副本。

## 5. 代码生成

代码生成产物应视为可再生文件：

- `api.json`：`system.schema` 的落盘形态；
- `llms.txt`：面向文本模型的精简契约摘要；
- `pureengine.d.ts`：TS `engine` 对象、Capability 参数和结果类型；
- Lua 注解：按组生成的类/函数签名说明。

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

## 7. 待决策项

- `pure caps/describe/schema` 是否完全不启动 Bevy App，还是以 `no_render` 模式启动获取运行时注册表；
- CLI 参数采用 `--params <json>`、`--params @file` 还是 stdin 三种方式；
- MCP 是否在同一进程内直连 Engine，还是通过子进程 stdio RPC 连接；
- 专工具清单及命名；
- 代码生成产物的存放路径和是否提交到仓库。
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

`pure caps/describe/schema/guide` 在 `--json` 下直接输出注册表 JSON，不附加人读前缀。

### 8.3 `pure run` 的信号与收尾

1. 收到 SIGINT/SIGTERM（非 Windows）时置内部退出请求，走一帧收尾后退出，不强杀；
2. 禁止在窗口模式无帧上限且无 RPC 时默认无限运行？（保持与 Bevy 一致：用户显式运行才无限，文档提示 Ctrl+C 退出）；
3. 退出前等待：当前 Pending（至其超时或帧上限结算）、截图落盘、RPC 响应冲刷；
4. 帧上限に達且未结算时打印警告并以 1 退出（避免 CI 假绿）。

### 8.4 MCP 工具冻结表（建议，评审确认）

| 工具名 | 映射 | 说明 |
|---|---|---|
| `capabilities` | `system.capabilities` | 含过滤参数原样转发 |
| `describe` | `system.describe` | 含裸名解析 |
| `call` | `system.call` | 任意能力透传 |
| `run` | 进程级（`app.quit`/`app.step` 组合） | 评审定：是长驻会话工具还是 spawn 子进程 |
| `screenshot` | `app.screenshot` | 给定路径或默认路径 |
| `query` | `world.query` | 参数同构 |
| `eval` | `script.eval` | 需 `script` 权限语境 |
| `check` | 静态检查等价物 | 与 `pure check` 同输出结构 |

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

`pure mcp --session` 在同一世界中处理工具调用，初始暂停，支持 `app.step`、`app.resume`、`app.pause`。`--session --headless` 支持离屏截图。关闭 stdin 时服务器退出；调用 `app.quit` 时先发送响应，再以指定退出码结束会话。
