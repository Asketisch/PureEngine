# ADR-0002：所有前端共用同一 Capability 注册表

- 状态：已接受（2026-12-16 修订：明确 Control/Data 分层、异步双阶段契约与集中 `requires` 门禁）
- 日期：2026-12-15（2026-12-16 修订）
- 关联：[ADR-0005](0005-agent-verification.md)、[ADR-0006](0006-security-boundaries-and-extension-layers.md)

## 背景

若 CLI、RPC、MCP 与脚本各自维护命令表，能力会出现漂移：某个前端缺少参数、错误格式不一致，甚至同一操作语义不同。对 Agent 而言，这会破坏可发现性与可预测性。

但在 M0–M5 落地及 2026-12-16 架构自省中暴露出三处契约分裂：
1. **Control Plane 与 Data Plane 混杂**：`pure init/check/test/run` 等项目与进程生命周期操作本不属于“运行中世界”，导致 MCP 暴露 `run`/`check` 时与“不得存在注册表外命令”产生表面冲突；
2. **跨帧能力契约退化**：`app.screenshot` 等异步能力在 RPC 返回终态结果，在脚本/直连返回 `{status: "pending"}` 占位，迫使结果 Schema 退化为无约束 `Value`（D-03）；
3. **`requires` 仅作元数据展示**：未在注册表层集中校验 `window`/`render`/`assets`/`audio` 前提，各 handler 容易出现三模式错误不一致。

## 决策（已接受并修订）

建立单一 Capability 注册表（`pure_spec::Registry<EngineCtx>`）作为**引擎数据面（Engine Data Plane）**的唯一契约来源，同时在系统架构上显式划出**项目控制面（Project Control Plane）**：

1. **Control Plane vs Data Plane 分层**：
   - **Project Control Plane**：`pure init`、`pure check`、`pure test`、`pure types`、`pure run` 及 MCP 会话启动/重启控制，作用于磁盘项目与引擎进程本身，允许由 CLI/MCP 控制面独立建模；
   - **Engine Data Plane**：运行中世界的一切操作必须且只能经 `Registry` 暴露，CLI `call`/JSON-RPC/MCP 数据工具/脚本 `engine` 共享同一契约。
2. **异步能力一等契约（修订新增，待代码对齐）**：
   - `CapabilitySpec` 显式声明 `execution: sync | async`；
   - 异步能力在契约中同时声明 `accepted_result` Schema（含 `op_id`）与 `final_result` Schema，不再退化为裸 `Value`；
   - `CapabilitySpec` 增量声明行为元数据：完成条件、副作用范围、原子性、可否重试与幂等性。
3. **集中式 `requires` 门禁（修订新增，待代码对齐）**：
   - 注册表在解码参数后、执行 handler 前统一校验 `requires`（`window` / `render` / `assets` / `audio`）与运行时环境能力；不满足时直接返回统一结构的 `UNSUPPORTED`，不依赖每个 handler 手工复查。
4. **语言层薄绑定约束**：
   - 脚本语言层（Lua/JS/TS）提供的实体便利对象（如 `entity:get/set/remove`）必须定义为注册表能力的规范化语法糖，与 `.d.ts`/Lua 注解生成器同源，不得产生独立错误模型或绕过参数/权限校验。

## 后果

- 优点：Schema、错误、权限和统计统一；新能力天然对所有前端可见；`system.schema` 可作为代码生成与文档生成的来源。
- 代价：注册表元数据设计必须足够通用；某些前端特有体验（如交互确认）需要额外适配层。
- 风险控制：契约测试校验示例；危险等级与权限标签属于注册元数据；重复注册直接 panic 并在测试中暴露。

## 备选方案

1. 各前端独立定义命令——初期灵活，长期必然漂移。
2. 以 MCP 工具为唯一契约——RPC 与脚本仍需映射，且 MCP 并非所有场景的低层运输。
3. 以脚本 API 为唯一契约——CLI 的批处理与 CI 场景会被迫依赖脚本运行时。

## 已决策问题归档

- **MCP 工具策略**：采用“元工具（`capabilities`/`describe`/`call`）+ 精选高频专工具”两层，专工具 `inputSchema` 字节级复用注册表；默认启动持久会话（见 [cli-and-mcp.md](../cli-and-mcp.md)）。
- **`requires` 拦截权**：由注册表统一前置拦截，handler 不再分散重复判断。
- **异步与批量边界**：跨帧能力拆分 `accepted_result`/`final_result` Schema；另规划 `world.batch` 原语，保持“单注册表”下跨边界的批量写性能（见 T-22）。

## 演进与推翻条件

- 例外通道是危险信号：任何“绕过注册表”实现都应被视为债，并在台账 T-03 中登记原因与偿还计划；
- 若元数据模型被证明无法表达某类能力，优先扩展元数据字段并走兼容性变更（L2），而不是撤销单注册表模型（L3 需按 [evolution.md](../evolution.md) 第 7 节处理）。

