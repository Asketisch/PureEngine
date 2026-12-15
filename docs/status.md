# 当前实现状态快照

> 快照日期：2026-12-15。本文档按当前工作区盘点结果编写，不把草稿代码视为已验证功能。

## 1. 总览

| 区域 | 状态 | 说明 |
|---|---|---|
| `pure_spec` | **已验证（部分）** | 注册表、错误、RPC 消息类型可构建；`cargo test -p pure_spec --lib` 通过 11 个测试 |
| `pureengine` 基础层 | **已验证** | 实体、反射、类型索引、项目、日志；`cargo test -p pureengine --lib` 36 通过（含契约+行为测试） |
| `pureengine` 帧循环/RPC/截图/事件 | **已验证** | 三种模式、暂停/单步、帧上限、退出截图、Pending 串行；no_render 2 测试 + GPU headless 2 测试（`--ignored`，含截图像素主色断言：2D 中心均值 / 3D 蓝簇）通过 |
| Capability 注册 | **已验证** | 76 个能力全部注册（含 `audio.*`、`script.*`）；契约测试校验全部示例对 Schema、组完整性与重名 |
| Lua 宿主 | **已验证** | mlua 5.4 每文件独立 VM；`cargo test -p pureengine_lua` 4 通过（init/update、错误折叠、沙箱、超时） |
| JS/TS 宿主 | **已验证** | QuickJS + oxc 类型剥离；`cargo test -p pureengine_js` 7 通过（TS 剥离、模块导入、实体对象、错误折叠、沙箱、超时） |
| CLI `pure` | **已验证** | 全部子命令（caps/describe/schema/guide/init/check/run/call/eval/test/types/mcp）；`cargo test -p pureengine_cli` 6 通过；stdio RPC 与 MCP 有冒烟 |
| MCP | **已实现（最小）** | stdio JSON-RPC：initialize/tools/list/tools/call，元工具+截图/查询/求值专工具，Schema 与能力同源；会话与引擎同进程一次性调用 |
| 示例与模板 | **已验证** | `examples/hello_{2d,3d}_{lua,js,ts}` 六示例 `pure check`+`pure test` 全过；`pure init` 脚手架 |
| CI | **已配置（三平台）** | `.github/workflows/ci.yml`：ubuntu/macos/windows 矩阵 × fmt(仅 ubuntu)/clippy(-D warnings)/全量测试/示例冒烟；Windows 兼容已由 `x86_64-pc-windows-gnu` 交叉编译 + clippy `-D warnings` 实证（2026-12-15），GPU 测试仍本地 `--ignored` |

## 2. 已验证内容

截图像素主色断言（2026-12-15 补强，GPU 机实测）：

- 2D 红 sprite：中心窗均值实测 `[255,0,0]`，断言 `±16`。
- 3D 蓝立方体（`#4488ff`）：面色实测约 `(102,155,236)`、bbox x52–75/y35–62；断言中心窗蓝主导簇 ≥100 像素且均值蓝主导。过程中暴露并修复 `MeshMaterial3d` 在 headless 下的组件 id 注册缺口（`register_world_components` 三模式统一注册），修复前 spawn 直接被拒、截图全为背景色 `(43,44,47)`。

### 2.1 `pure_spec`

已验证通过的命令：

```bash
cargo test -p pure_spec --lib
# 11 passed
```

覆盖：

- 错误码的 JSON-RPC 映射；
- 错误 JSON 往返；
- 近似能力名建议；
- 类型化注册与调用；
- 参数错误路径；
- 注册表 Schema 文档；
- handler panic 转 `INTERNAL`；
- RPC 请求/通知解析与单行响应。

### 2.2 基础模块的既有单测草稿

以下模块含有单测，但因 `pureengine` 当前编译失败，不能计为本工作区已通过：

- `entity_id`
- `reflect_json`
- `type_index`
- `project`
- `log_buffer`
- `script_components`
- `runtime_assets`
- `assets`
- `screenshot`（纯内存图像预览逻辑）

历史记录显示基础层曾有 22 个单测通过；该记录对应接入新模块之前的快照，后续恢复时必须重跑并更新本节。

## 3. 已编码但未验证

### 3.1 帧循环与运行模式

已写：

- `Engine::build(config, hosts)` 装配 Bevy App；
- Windowed / Headless / NoRender 三种模式；
- `engine_stage` 与 `script_update` 的前后分工；
- 暂停、单步、帧上限、退出截图；
- 无头 runner 与 GPU 等待；
- 项目入口脚本在 `PreStartup` 加载。

未验证风险：

- Bevy 0.20 的 `LogPlugin`、`ScheduleRunnerPlugin`、窗口插件字段和时间资源路径与草稿存在差异；
- `Session`/`ScriptHub` 作为临时取出的资源需要实现 `Resource` 与非发送资源 API 的正确适配；
- 无头模式的渲染目标、管线同步和截图读回需真实 GPU 测试。

### 3.2 Capability 层

已写出注册调用点（按组）：

| 组 | 数量（调用点） | 备注 |
|---|---:|---|
| `system` | 6 | 自描述入口 |
| `app` | 9 | 含截图与单步 |
| `registry` | 3 | 类型发现 |
| `world` | 12 | 通用世界读写 |
| `time` | 4 | 时间控制 |
| `log` | 4 | 含早期 README 未列的 `log.errors` |
| `render` | 4 | GPU 与画面设置 |
| `asset` | 9 | 文件、状态、程序化资产 |
| `scene` | 4 | 快照与场景文件 |
| `input` | 7 | 输入注入与状态 |
| `audio` | 0 | **模块缺失** |
| `script` | 0 | **模块缺失**，但引擎内部已调用 `script.reload` |

合计 62 个注册调用点需在编译修复后以运行时 `system.capabilities` 再核对；静态 grep 计数可能与最终注册数不一致。

### 3.3 反射 JSON 与组件分类

已编码：

- Entity/Handle 两阶段解析；
- 结构体补丁、枚举、向量、四元数、颜色、新类型、Option；
- 默认值fallback；
- Rust 组件与脚本组件分类；
- 资源优先于组件的类型分类修正。

未验证风险：

- `TypeRegistryArc` 在当前 Bevy 版本中的解引用/API 与草稿假设不一致，是当前编译错误的主要来源之一；
- 列表补丁语义、Handle 读回、不可反射字段的报错需要表驱动回归；
- 资源和消息同时注册 ReflectComponent 时的分类需用真实 Bevy 注册样本验证。

## 4. 当前编译阻塞（摘要）

本次盘点执行：

```bash
cargo check --workspace --all-targets
```

结果：失败。`pureengine` 报告 94 个错误、14 个警告。主要类别：

1. **缺失模块**：`caps::audio`、`caps::script` 文件不存在；
2. **文档示例注释/字符串问题**：`registry.rs` 中 FEATURED 文本出现引号解析错误；
3. **Bevy 0.20 路径变化**：`bevy::math::primitives`、渲染纹理类型、截图类型、窗口输入类型、`bevy::sprite::sprite` 模块可见性等导入不匹配；
4. **资源 trait 边界**：`Session`、时间资源等需要补齐 `Resource` 及正确的系统参数；
5. **插件与窗口配置**：`LogPlugin`、`ScheduleRunnerPlugin` 未进入正确作用域，`WindowPlugin` 缺少新字段；
6. **消息/反射 API**：`MessageReader` 泛型、`UntypedAssetLoadFailedEvent: Reflect`、`TypeRegistryArc` 方法等与草稿预期不同；
7. **资产服务器 API**：`load_untyped` 在 `Mut<AssetServer>` 上的可达性、`LoadState::Failed` 形态等需要按 0.20 文档调整；
8. **类型注册**：`Font`、`AudioSource`、`AudioPlayer` 默认值与 `GetTypeRegistration` 约束不满足草稿假设。

这些问题属于“实现适配未完成”，不是设计概念被否定。设计评审通过后，应先以最小可编译切片恢复 `pureengine`，再逐组开启 Capability，而不是一次性打开全部模块。

## 5. 已知不一致与待澄清

| 编号 | 问题 | 建议处理 |
|---|---|---|
| S-01 | README 第 5.1 节仍把多组标为“规划”，但代码已写出草稿 | 评审后按本状态文档统一更新 README |
| S-02 | `script.reload` 被引擎调用，但 `script` 能力组缺失 | M1 必备或改为内部直接调用 `ScriptHub`，需二选一并记录 |
| S-03 | `log.errors` 已在代码注册，但 README 目标清单没有 | 确认是否保留为正式能力 |
| S-04 | `app.screenshot` 的即时返回是 pending 状态，RPC 最终响应才是 `ScreenshotInfo` | 在 Capability 文档和 Schema 中明确两段式结果，避免脚本调用者误解 |
| S-05 | `Session` 与 `ScriptHub` 都保存脚本错误 | 明确权威来源和同步规则 |
| S-06 | `TestCtx` 已写但无测试使用 | M1 测试阶段必须实际使用或删除，避免虚假测试基础设施 |
| S-07 | `validate_examples` 仅有工具函数，无全注册表契约测试调用 | M1 必须补上全量示例校验 |
| S-08 | 脚本组件拼写启发式可能误判 | 评审阈值或改为显式声明脚本组件 |

## 6. 恢复开发的建议顺序（评审后执行）

1. 先补齐或暂时隔离 `audio`、`script` 模块的注册边界，使 `pureengine` 恢复可编译的最小切片；
2. 修复 Bevy 0.20 API 适配，按模块逐个编译，而不是同时修改所有 Capability；
3. 恢复基础单测并新增全量 Schema 示例校验；
4. 为 `world`、`time`、`app`（步进/截图）添加行为测试；
5. 再实现 `audio` 与 `script` 正式能力组；
6. 最后进入 Lua/JS 宿主与 CLI/MCP。

在设计评审结论形成前，不应以“先让它编译”为由擅自改变 Capability 公开形状。