# 测试策略与验收标准

## 1. 原则

PureEngine 的测试必须覆盖三件经常被混淆的事：

1. **契约正确**：Schema、示例和错误形态稳定；
2. **行为正确**：世界、时间、资产和脚本在真实帧循环中工作；
3. **边界安全**：越界路径、过期实体、权限不足与脚本异常不能把错误伪装成成功。

因此，编译通过不等于里程碑完成；单元测试通过也不等于对 Agent 可用。

## 2. 测试分层

| 层 | 覆盖内容 | 是否需要 GPU | 是否需要窗口 |
|---|---|---:|---:|
| `pure_spec` 单元测试 | 注册表、错误、建议、panic 捕获、Schema 文档、RPC 行协议 | 否 | 否 |
| 引擎基础单测 | 实体 ID、反射 JSON、类型索引、日志环、清单解析、脚本组件 | 否 | 否 |
| Capability 契约测试 | 所有示例通过参数 Schema；能力名唯一；Schema 可编译 | 否 | 否 |
| Capability 行为测试 | `world/time/log/render/asset/scene/input/script` 在测试上下文中的调用 | 否或视能力 | 否 |
| `no_render` 集成测试 | 帧循环、脚本事件接口、RPC Pump、确定性单步、错误形态 | 否 | 否 |
| `headless` 集成测试 | 2D/3D 渲染、截图尺寸/主色、资产加载、暂停/单步 | 是 | 否 |
| 脚本集成测试 | Lua/JS/TS 各自加载、`init/update`、错误隔离、超时、权限、热重载 | 视情况 | 否（headless/no_render） |
| CLI 端到端 | `init → check → run/call/eval`、退出码、stdout 协议纯净性 | 视命令 | 否 |
| windowed 冒烟测试 | 窗口创建、输入事件、退出 | 是 | 是 |

## 3. 当前证据（现行口径）

> 唯一现行证据表见 [status.md](status.md)「当前快照」；本节只给分档规则，不再复述计数（计数以生成命令输出为准）。

| 档位 | 环境 | 通过含义 | 里程碑徽章用法 |
|---|---|---|---|
| V0 | 无 GPU、托管 CI 可复现 | 逻辑/契约/行为证据 | M0–M5 非 GPU 项 |
| V1 | GPU 本地/自托管具名机器 | 渲染/截图读回证据（须注日期+commit，日志入 `docs/evidence/logs/`） | M1 截图项、Phase 7 读回项 |
| V2 | Windows 实机/runner | 平台运行时证据 | M5 Windows 项（里程碑级，非每 push 门禁下限） |

无限定词的 ✅ 仅当对应门禁全勾且证据为 V0；V1/V2 项须带档位后缀（如 `✅[V1 GPU本地, 2026-12-16]`）。历史上 `MeshMaterial3d` 注册缺口即在环境缺口中漏检，V1 不得以 V0 绿灯冒充。

## 4. 里程碑验收门槛

### M0：基座

- [x] `pure_spec` 注册表、错误和 RPC 类型可构建；
- [x] `cargo test -p pure_spec --lib` 通过（本次盘点为 11 个测试）；
- [x] `cargo test -p pureengine --lib` 的基础层测试恢复通过（草稿接入后曾回归，见 status.md）。

### M1：可运行内核

完成标准：

- [x] `cargo check --workspace --all-targets` 通过；
- [x] `cargo test`（工作区）通过；
- [x] `system.capabilities` 能列出全部已注册能力；
- [x] 所有能力示例通过参数 Schema；
- [x] headless 测试能渲染 2D 与 3D 场景，并验证截图尺寸与主色；`✅[V1 GPU本地, 2026-12-16]`（托管 CI 无 GPU，不计 V0）
- [x] 确定性测试：暂停后 `app.step` 推进的帧数、`update` 次数和 delta 符合预期；
- [x] `no_render` 测试能完成 spawn/query/set/remove 和错误路径；
- [x] RPC 测试能完成“暂停 → 单步 → 截图”并保持顺序。

### M2：脚本运行时

- [x] 同一最小游戏在 Lua、JS、TS 三种语言下无头运行通过；
- [x] 每个脚本独立 VM 隔离得到验证；
- [x] 超时、内存上限（Lua/JS 各正反例，变异验证：禁用 `set_memory_limit` 后新测试真实 FAIL）、权限拒绝、脚本错误折叠和热重载（`reload_changed` 未变更跳过/变更重载/新代码生效）各有测试；
- [x] 脚本不能访问项目外文件；
- [x] 脚本输出不污染 RPC stdout。

### M3：CLI 与协议

- [x] `init/check/run/test/caps/describe/schema/call/eval/mcp` 按设计实现；
- [x] 端到端完成 `init → check → run`；
- [x] CLI JSON 输出和退出码可被脚本稳定消费；
- [x] stdio RPC 会话的 EOF、错误行和 Pending 顺序有测试。

### M4：MCP 与代码生成

- [x] MCP 元工具可列出、描述和调用任意已注册能力；
- [x] 生成的 `.d.ts` 能让模板 TS 通过类型检查；
- [x] `api.json` 与 `system.schema` 内容一致；
- [x] 生成过程幂等且不依赖手工维护的第二份字段表。

### M5：示例、文档与 CI

- [x] 2D/3D × Lua/JS/TS 示例可运行；
- [x] macOS/Linux/Windows CI 执行 fmt、clippy、test（托管运行 49767038437，`82f4ed3`，2026-12-16：`ubuntu-latest`、`macos-latest`、`windows-latest` 均通过，见 status 现行表 CI 行；GPU 截图测试仍为 V1）；
- [x] 文档中的已验证示例与仓库示例一致；
- [x] `AGENTS.md` 与 `system.guide` 不互相矛盾。

## 5. 测试命名与组织建议

- 单元测试放在所属模块的 `mod tests`；
- 跨模块行为测试放入 `crates/pureengine/tests/` 或工作区 `tests/`，不要只依赖私有 `TestCtx`；
- 集成测试使用显式模式标记：`no_render`、`headless`、`windowed`；
- 需要 GPU 的测试在 CI 中单独分组，并允许无 GPU 环境跳过，但本地验收不得以跳过冒充通过；
- 截图测试不做像素级全图比较，优先检查尺寸、非空、主色与 ASCII 预览，容忍抗锯齿和驱动差异；
- 确定性测试应固定 `fixed_dt`，避免真实墙钟时间影响结果。

## 6. 回归清单

每次涉及以下区域时，必须运行对应回归：

| 改动区域 | 必跑测试 |
|---|---|
| `pure_spec` 注册表/错误 | `cargo test -p pure_spec` + 全仓 Schema 示例检查 |
| `reflect_json` | 组件编解码表驱动测试 + `world` Capability 测试 |
| `entity_id` / `TypeIndex` | 过期实体、歧义名称、资源分类测试 |
| `engine_stage`/时间 | 暂停、单步、固定 delta、退出截图集成测试 |
| `rpc` Pending | 顺序、超时、通知、错误响应测试 |
| `screenshot` | 无窗口截图、主色、尺寸、文件写入测试 |
| `script` | 隔离、超时、权限、热重载、错误折叠测试 |
| `project` | 未知字段、路径逃逸、模板往返测试 |
| CLI/MCP | 命令输出、退出码、stdio 纯净性端到端测试 |

## 7. 完成定义（Definition of Done）

一个 Capability 或模块只有同时满足以下条件才算完成：

1. 设计文档已登记契约与边界；
2. 代码可编译且无新增高优先级 clippy 警告；
3. 至少有正常路径、失败路径测试；
4. 示例通过 Schema（如有示例）；
5. 三种适用模式的行为已明确；
6. 权限与危险等级已标记；
7. 文档状态从“仅设计/未验证”更新为“已验证”，并附测试命令证据。
## 8. 逐模块测试矩阵（实现期必备）

| 模块 | 必备测试（正常 + 失败各至少一例） |
|---|---|
| `entity_id` | 编码往返、裸索引、精确代数过期、索引越界、负数/格式错误 |
| `type_index` | 短名 vs 全路径 vs 大小写不敏感、歧义候选、Resource/Message 优先分类、未知建议、缓存重建 |
| `reflect_json` | 按 [reflect-json.md](reflect-json.md) §13 矩阵：结构体补丁、未知字段（含建议）、元组/列表/数组/Map/Set、枚举三形态、Option、新类型、向量对象合并、四元数三形态、颜色四形态、句柄路径/运行时键/类型不匹配、默认值缺失、描述卡片 |
| `caps/components` | 资源冒充组件、未注册类型、拼写阈值边界、脚本组件合并/替换/删除、必需关系阻断、prepare 不修改原值 |
| `world` | spawn 原子性（中途失败不留实体）、set 补丁保留未写字段、query 过滤与分页、stale 引用、资源缺失、clear 例外 |
| `time`/`app` | 暂停后 update 不投递、单步帧 delta 与次数、resume 清步、quit 截断校验、帧上限与退出截图时序、窗口缺失 |
| `rpc` | 别名映射、通知无响应、Pending 串行与超时、错误响应结构、协议解析错误不中断会话 |
| `screenshot` | headless 尺寸/主色、windowed 主窗口截图、no_render 拒绝、路径建目录失败、ascii=false 省略字段 |
| `asset`/`scene` | 路径逃逸拒绝、未知扩展名、`runtime:` 类型错配、快照往返（含父子和乱序父行）、场景类型门槛 |
| `input` | 键码构建（含非字符键的 `logical_key` 推导）、按下/释放同步、滚轮单位、release_all |
| `script`（Hub） | 语言选择、未知扩展名、无宿主、迟到 init、错误折叠/淘汰、热重载节流与内容比对 |
| `project` | 未知字段拒绝、定位行号、模板往返、脚本条目检查、权限标签检查 |
| `path_guard`（随 followup 第一阶段） | 输出域允许/黑名单、符号链接逃逸、父目录不存在时序、覆写 `project.toml`/`scripts/` 必拒 |
| `requires` 集中拦截（随 followup 第一阶段） | 三模式 × 每 requires 能力拒绝码一致、无模式误报 |
| 异步信封/`operation.*`（随 followup 第二阶段） | accepted→终态状态机、旁路即时响应、迟到回调丢弃、自助取消与配额拒绝 |
| `world_rev` 绑定（随 followup 第二阶段，V1） | 修订号判定源、截图同修订、100 帧确定性（GPU 证据） |
| Lua/JS 宿主（M2） | VM 隔离、超时中断、内存上限、沙箱逃逸尝试（列举被拒路径）、错误行列 |
| CLI/MCP（M3/M4） | 用法错误 exit 2、JSON 单对象输出、EOF 收尾、MCP 工具 Schema 与能力参数一致 |

## 9. 测试运行命令（唯一定义点，他处只引用本节）

```bash
cargo test -p pure_spec --lib
cargo test -p pureengine --lib
cargo test --workspace
cargo test -p pureengine --test frame_loop -- --ignored   # GPU 环境（2D+3D headless，两测试在同一文件）
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

GPU/窗口相关测试以 `#[ignore]` 隔离并在 CI 中单开任务；本地 M1 验收须显式运行并保存输出到 `docs/evidence/logs/`（V1 证据）。窗口冒烟层定位为手工检查单（非门禁），负责人与清单见里程碑验收记录。

## 10. 2026-12-16 补强验证

`cargo fmt --check`、`cargo check --offline --workspace --all-targets`、`cargo clippy --offline --workspace --all-targets -- -D warnings` 和 `cargo test --offline --workspace` 通过。非 GPU 测试计数以命令输出为准（见 status 现行表）。`cargo test --offline --workspace --test frame_loop -- --ignored --test-threads=1` 的两项 GPU 测试通过 `[V1]`，日志为 `docs/evidence/logs/gpu-headless-2026-12-16.log`。六套示例与六套新建项目的 `pure check`、`pure test` 均通过，TS 示例及测试文件通过 `tsc --strict`。

窗口截图和 MCP 离屏截图已实测。真实窗口键鼠点击与 Windows 实机尚未验证（V2 未达成）。

## 11. 无视觉 / 零 GPU Playwright 式端到端测试（ADR-0013）

- **外部驱动 Spec（`tests/*.spec.{ts,js,mts,mjs}`）**：由 `pure test` 内置的 QuickJS + `oxc` 控制侧 VM 运行（零 Node 依赖），导入 `import { describe, test, expect, beforeEach, afterEach, game } from "pure:test"`（类型由 `pure types` 写入独立环境声明 `pure-test.d.ts`）。每个用例开始前自动通过置顶检查点 `state.restore` 毫秒级恢复干净基线，并清空 `EventHistory`/`VirtualAudioState`/`SemanticBaselineStore`/`scheduled_inputs`，与既有世界内 `tests/*.{ts,js,lua}` 脚本并行兼容。
- **自动等待与盲测断言**：`expect(game.locator(...))` 支持 `toBeVisible` / `toBeHidden` / `toBeActionable` / `toBeInViewport` / `toHaveText` / `toContainText` / `toHaveCount`（均带 `withinFrames` 自动推进等待）；`expect(game)` 支持 `toHaveNoIssues`（CPU 视觉可读性审计）、`toHaveEvent`、`toContainSound`、`toHaveData`。
- **Failure Trace Dossier 与 CI 报告**：任意 Spec 用例失败自动写出 `.pure/traces/<slug>.trace.json`（`pureengine.trace.v1`：失败断言、最近 30 步动作时间线与 Action Delta、`semantic_yaml`、`visual_lint`、`text_view`、`recent_events`、`audio_history`、`script_errors` 及 `--record-on-fail` 时的 `pure replay shrink` 命令）；支持 `--filter <substr>` 与 `--reporter text|json|junit`。
- **零 GPU 双档渲染验证**：Tier A 使用 `app.screenshot({ mode: "schematic" })`（`no_render` 下 `auto` 默认启用）生成纯 Rust CPU 示意 PNG；Tier B 使用 `pure run/test --headless --software` 开启 `WgpuSettings.force_fallback_adapter` 供 Lavapipe/WARP CI 运行真着色器与 `app.screenshot_diff` 回归。
