# 实施计划与验收清单（归档附录，非现行规划）

> 本文件已完成使命（D-01…D-10 全部关闭），降为历史归档。现行规划见 [roadmap.md](../roadmap.md)，当前状态见 [status.md](../status.md)，代码对齐见 [architecture-review-followup.md](../architecture-review-followup.md)。下文 §1 基线表已过期，仅作历史保留。

## 1. 当前基线（2026-12-15 盘点）

| 项 | 状态 |
|---|---|
| `pure_spec` | 11 个单测通过 |
| `pureengine` | 94 个编译错误、14 个警告；缺失 `audio`/`script` 模块文件 |
| Lua / JS 宿主 | 占位 |
| CLI | bootstrap 输出 |

## 2. 恢复顺序（每一步以编译/测试为门槛，不跳步）

### 阶段 A：恢复可编译的最小切片

1. 补齐 `caps/audio.rs`、`caps/script.rs` 的**设计契约最小实现**（哪怕 handler 暂时返回结构化 `UNSUPPORTED`，但必须注册、权限与危险等级按规格表）；
2. 修复已知 API 类问题：`TypeRegistryArc` 借用、模块私有性（`sprite`/`components`）、泛型与生命周期、`LoadState::Failed` 形态、`AssetServer` 可变借用、`Time<T>` 资源形态、窗口字段、移除不可反射的 `UntypedAssetLoadFailedEvent` tap；
3. 修复 `registry.rs` 中 FEATURED 文案的引号转义；
4. 门槛：`cargo check -p pureengine --lib` 通过。

### 阶段 B：基础层回归

1. 跑 `cargo test -p pureengine --lib`，恢复 entity_id / reflect_json / type_index / project / log_buffer / script_components / runtime_assets / assets / screenshot 的已有单测；
2. 新增全量契约测试：遍历注册表，校验所有示例通过参数 Schema（`pure_spec::check::validate_examples`），输出失败能力名清单；
3. 门槛：基础单测全绿，契约测试全绿。

### 阶段 C：Capability 行为测试（按组）

按依赖顺序补测试（`TestCtx` 需真正被使用；若 TestCtx 设计不足，先改测试基础设施再写用例）：

1. `world`：spawn/get/set/remove/query/count/entities/despawn/reparent/clear/资源读写、脚本组件合并与删除、必需组件保护、过期实体；
2. `app` + `time`：暂停/恢复、步进帧计数与 `update` 投递、退出码钳制；
3. `asset`/`scene`：路径边界、扩展名所有者、快照恢复（含父级乱序的当前限制）、运行时键；
4. `input`：消息写入与 ButtonInput 同步（注意 `logical_key` 构造缺陷需先修：其余键码当前写成 `{"Character": null}`，应按推导结果或 Unidentified 构造）；
5. `render`/`log`/`system`/`registry`：字段与模式差异。

### 阶段 D：真实运行验证

1. `no_render` 集成：帧循环、`init`/`update`（无宿主时为空操作验证）、RPC 顺序；
2. `headless` 集成：2D/3D 各渲染 N 帧，截图断言尺寸与主色；暂停→单步确定性；
3. 窗口冒烟（有显示环境时）；
4. 宿主接入点：空宿主下 `script.list` 行为明确（空列表而非错误）。

### 阶段 E：脚本运行时（M2）与前端（M3/M4）

按 [scripting.md](../scripting.md) 与 [cli-and-mcp.md](../cli-and-mcp.md) 实现 Lua、JS/TS 宿主，补 `script.*` 真实 handler（替换阶段 A 的最小实现），再做 CLI/MCP 与代码生成。

## 3. 每项任务的完成定义

- 代码编译通过且无新增 clippy 警告（或警告已登记）；
- 至少包含正常路径与一条失败路径测试；
- 能力与规格表一致（参数、默认值、钳制、错误码、模式行为）；
- 示例通过 Schema 校验；
- 本计划与 status.md 同步更新。

## 4. 已知“规格与代码不一致”清单（恢复时必改）

| 编号 | 位置 | 现状 | 目标 |
|---|---|---|---|
| D-01 | `system.guide`、`entity_id` 错误文案、`accepts` 说明 | 示例已统一 `4v0`（首代 0）；guide 帧序描述与实现一致（`update` 在时间推进后投递） | ✅ 已关闭（2026-12-15） |
| D-02 | `input.key` | 非字符键的 `logical_key` 被写成 `{"Character": null}`，且单独构建的 `logical` 变量未被使用 | 已按推导结果构造 `logical_key`（字符键走 `Character(text)`，其余走 `Key:[REDACTED] | ✅ 已关闭（复核 2026-12-15） |
| D-03 | `app.screenshot` 结果类型 | 声明 `ScreenshotInfo`，即时返回为 pending 占位 | 结果类型已改 `Value`，能力描述声明两段式结果（即时 `{status:pending, path}`，RPC 最终响应为 `ScreenshotInfo`） | ✅ 已关闭（复核 2026-12-15） |
| D-04 | `world.set_resource` | 已改为写入后读回全量值（与 `get_resource` 一致），行为测试锁定 | ✅ 已关闭（2026-12-15） |
| D-05 | `app.quit` | 入口校验 `0..=255`，越界报 `INVALID_PARAMS`（含 hint），不再截断 | ✅ 已关闭（2026-12-15） |
| D-06 | `scene.restore` | 已改两遍生成（全spawn+写 → 统一挂父），子行先于父行亦可；行为测试锁定 | ✅ 已关闭（2026-12-15） |
| D-07 | `events` tap | `UntypedAssetLoadFailedEvent` 不可反射仍在列表 | 已移除：`events::tapped!` 仅含 9 类可反射输入/窗口消息，`script.events` 目录由同一宏生成，不再列出该不可反射类型 | ✅ 已关闭（复核 2026-12-15） |
| D-08 | `session` 与 `hub` 双份脚本错误 | 定性完成：`Session` 为唯一权威（`script.errors` 读取），`ScriptHub` deque 降为宿主侧暂存（注释+测试专用），运行时不再写入 | ✅ 已关闭（2026-12-15） |
| D-09 | `asset.create_material_3d` 参数 | 契约已在代码文档与能力描述中声明（扁平参数、未知字段经 codec 拒绝并给建议）；行为测试锁定（含示例字段名勘误 `roughness`→`perceptual_roughness`） | ✅ 已关闭（2026-12-15） |
| D-10 | `input.mouse_wheel` | 已改为直接构造 `MouseWheel`（含 unit 校验），无 scratch 实体（行为测试断言实体计数不变） | ✅ 已关闭（2026-12-15） |
