# PureEngine 总体规划（Roadmap）

> 本文档是项目**总体规划**的单一事实源：愿景、原则、范围、里程碑、后续路线与待决事项。
> 根目录 [README.md](../README.md) 只保留项目描述与导航，不再复述规划与契约数字。
> 各节只给指针不复述细节：能力数量以 `pure caps` 生成输出为准，测试证据以 [status.md](status.md) 为准，
> 里程碑门禁以 [testing.md](testing.md) §4 为唯一门禁源，契约细节以对应规范卷为准。

规划链路（自上而下，禁止跳层引用）：

```text
项目描述        README.md（定位、特性、快速开始、导航）
  └ 总体规划    docs/roadmap.md（本文件：愿景/原则/范围/里程碑/路线/待决）
    └ 决策      docs/adr/（ADR-0001…，结论层）
      └ 取舍    docs/tradeoffs.md（T-01…T-43，事实层：理由/代价/推翻信号）
        └ 设计  docs/architecture.md + docs/technical/module-design.md
          └ 契约 docs/capabilities.md + docs/technical/capability-spec.md
                  + docs/reflect-json.md + docs/technical/protocols.md
            └ 细则 docs/scripting.md / docs/cli-and-mcp.md / docs/project-format.md
              └ 流程 docs/evolution.md（如何挑战/实验/推翻）
                └ 证据 docs/status.md（现行口径单表）
                  └ 对齐 docs/architecture-review-followup.md（代码对齐四阶段）
                    └ 归档 docs/technical/implementation-plan.md（已关闭台账附录）
```

---

## 1. 愿景与目标

今天的 AI Agent 已经能写代码、跑命令、看图片，但主流游戏引擎并不是为「用文本和 JSON 操作」设计的：
要开编辑器、点按钮、读散落文档，出错时只有一行日志。

PureEngine 的目标只有一个：**让一个 Agent（或只想用命令行的人）不打开编辑器，就能发现、操作、验证并迭代一个 2D 或 3D 游戏。**

- 能问「你能做什么」，拿到带 Schema 的能力清单；
- 能用 JSON 调用任何一项能力，并得到结构化结果或带修复建议的错误；
- 能无窗口运行 N 帧、截图、读像素预览，自己验证改动；
- 能用 Lua / JS / TS 写玩法，脚本出错不拖垮引擎，改文件即热重载；
- 人仍可把它当普通 Rust + Bevy 项目写高性能代码。

**渲染层不自研。** 引擎站在 Bevy 之上，自身工作集中在「操作界面」这一层（[ADR-0001](adr/0001-bevy-as-runtime-base.md)）。

当前证据等级说明：「Agent 无头逻辑闭环」（no_render/headless 下的发现→调用→单步→查询/截图）已有自动化证据；
窗口真实键鼠路径与 `world_rev` 绑定截图属目标态，证据分档见 [testing.md](testing.md) §2（V0/V1/V2），不得以低档证据冒充高档闭环。

## 2. 非目标与范围边界（v1 范围外）

- 自研渲染器、着色器管线或资产加载框架（需要时直接用 Bevy 材质与着色器）；
- 可视化编辑器；
- 不可信方的网络远程访问（v1 的 JSON-RPC 只走本地 stdio，信任模型见 Step1 冻结的 ADR-0007）；
- 移动端 / Web 导出（M6b 及以后再评估）；
- 把脚本组件当作高性能原生组件的替代品（性能敏感逻辑仍用 Rust/Bevy 系统）；
- 在 v1 作出「无限定词的全称 Agent 友好」承诺：窗口闭环、GPU 截图绑定均按证据分档表述。

## 3. 设计原则

| 原则 | 含义 | 落地指针 |
|---|---|---|
| 一个接口 | 不存在「只有 CLI 能做、脚本做不了」的数据面能力 | [ADR-0002](adr/0002-single-capability-registry.md)、T-03 |
| 可发现 | 不读源码即知能力与参数 | `system.capabilities/describe/schema`，capabilities.md §1 |
| 会解释的错误 | 说明哪里错、下一步做什么 | T-05、protocols.md §6（details 模式表见冻结 Step2） |
| 可验证 | 无头、确定性单步、截图+文本预览、结构化日志 | T-11、T-25、testing.md |
| 不会崩 | 坏调用/脚本异常不终止进程 | T-29、capabilities.md §2（panic 捕获） |
| 默认安全 | 脚本默认最小权限，路径域与配额约束 | [ADR-0006](adr/0006-security-boundaries-and-extension-layers.md)、[ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md) |
| 不重复造轮子 | 渲染/ECS/资产/窗口用现成 | T-01、architecture.md §10 |
| 单一事实来源 | 文档、类型声明、MCP 工具同源生成 | T-34、本规划链路 |

新旧取舍的理由、代价与推翻信号见 [tradeoffs.md](tradeoffs.md)（T-01…T-47）；如何挑战与推翻见 [evolution.md](evolution.md)。大规模 A/B 实验子系统（部分实现 [V0 非GPU]）见 [ADR-0008](adr/0008-scalable-ab-experiment-architecture.md) 与 [experiments.md](experiments.md)；统一游戏数据管理、高保真现场恢复与确定性回放子系统见 [ADR-0009](adr/0009-game-data-management-and-deterministic-replay.md) 与 [data-and-replay.md](data-and-replay.md)。

## 4. 架构总览（指针版）

三平面与两层 crate 边界（术语冻结见 §7 路线 Step1）：

- **Project Control（项目/进程控制面）**：`pure init/check/test/types/run` 及 MCP 会话启停，作用于磁盘项目与进程；
- **Engine Runtime Control（引擎运行时控制）**：`script.*` 生命周期与 `operation.*` 取消等运行时控制能力，仍经注册表暴露但仅限可信 Origin；
- **World Data Plane（世界数据面）**：运行中世界的一切操作，只能经 Capability 注册表。

```text
操作面   pure CLI · JSON-RPC(stdio) · MCP · Lua · JS/TS
            │  全部由同一份 Capability 注册表驱动
pure_spec  注册表/错误/RPC 类型（不依赖 Bevy）
pureengine 帧循环/上下文/反射 JSON/脚本宿主协议/能力实现
pureengine_lua · pureengine_js  语言宿主（不依赖具体 VM 的引擎核心）
Bevy 0.20   ECS/反射/资产/渲染/窗口/输入/UI/音频
```

详细职责、运行模式、帧管线与安全边界见 [architecture.md](architecture.md)；逐模块算法见 [technical/module-design.md](technical/module-design.md)。

## 5. 能力演进与扩展治理

- 能力分组、逐项参数与状态见 [capabilities.md](capabilities.md) §6 与 [technical/capability-spec.md](technical/capability-spec.md)（能力数以 `pure caps` 输出为准，本文不手抄）。
- M6 扩展三层宪章（核心原语 / 扩展组件+只读查询 / 预制糖衣）见 [ADR-0006](adr/0006-security-boundaries-and-extension-layers.md) §4；既有 `collision.*`、`ui.*` 与 `PureCollider2d` 的逐项准入记录在 Step5 补齐（所属层、为何不可由通用 `world.*` 替代、权限与事件桥接）。
- 新增能力须过准入清单（capabilities.md §8）；别名能力（`log.errors`、`registry.resources`）的级别在 Step5 定级（独立能力 vs 参数预设），分组增设须说明「为何不进通用层」。
- 第三方/内部插件的组件、资源、消息、系统注册面与进入确定性域的规则属扩展治理缺口，见 §8 待决。

## 6. 里程碑与验收门禁

里程碑定义以 [testing.md](testing.md) §4 为**唯一门禁源**；徽章必须带证据档位限定词（V0 非 GPU CI / V1 GPU 具名证据 / V2 Windows 实机），无限定词的 ✅ 仅当门禁全勾且证据在 CI 可复现。当前状态以 [status.md](status.md) 单表现行表为准。

| 里程碑 | 内容要点 | 状态指针 |
|---|---|---|
| M0 基座 | 工作区、Bevy 依赖、`pure_spec`、基础层 | testing §4 M0 |
| M1 可运行内核 | 帧循环、RPC、截图、全部既有能力组 | testing §4 M1（含 GPU 项回填状态） |
| M2 脚本运行时 | Lua / JS·TS 宿主 | testing §4 M2 |
| M3 CLI 与协议 | `pure` 全部子命令、JSON-RPC 会话 | testing §4 M3 |
| M4 MCP 与代码生成 | MCP 服务器、注册表代码生成 | testing §4 M4 |
| M5 示例与文档 | 六示例、三平台 CI 配置 | testing §4 M5 |
| M6a 便捷扩展（已落） | `collision.overlap_2d`、`ui.label/button/click` | status 现行表（语义随管线迁移对齐中） |
| M6b 后续扩展（未启） | 物理、WebSocket、打包导出等 | 未立项，须经扩展准入评审后启动 |
| M7 面向 Agent 友好度演进（Sprint 1–4 已落 [V0 非GPU]） | Sprint 1：主题化 `system.guide`/preset/MCP 控制面与 resources·prompts·image 块/CPU 视口投影/`world.look_at`/标注截图/`app.screenshot_diff`；Sprint 2（[ADR-0010](adr/0010-verification-invariants-and-fuzz-shrinking.md)）：`app.step_until`+不变量+`pure fuzz`/`replay shrink`；Sprint 3（[ADR-0011](adr/0011-procedural-assets-spatial-and-gameplay-primitives.md)）：程序化像素画与复古音效+`spatial.*`+`PureTween`/Flex UI；Sprint 4（[ADR-0012](adr/0012-live-attach-extensions-and-distribution.md)）：Live Attach+`PureExtension` SDK+版本字段+MCP 空闲唤醒+Web/WASM 调研 | Sprint 1–4 见 [status.md](status.md) 现行表；GPU V1 / Windows V2 / WASM 浏览器实测均未执行 |

## 7. 后续路线

### 7.1 代码对齐四阶段（既有，见 followup 全文）

| 阶段 | 内容 | 证据门槛 |
|---|---|---|
| 第零阶段 | 最小原型切片：七阶段同帧链路、脚本驱动 Agent 搭建的实体、JS 异步续体 | 三项原型各有实测记录，结论回填对应 ADR 的「复议记录」（见 followup §第零阶段） |
| 第一阶段 | 安全边界、契约门禁与数据模型硬伤（ADR-0006/0002/0003） | 反假绿验收见 followup §第一阶段 |
| 第二阶段 | 统一七阶段管线、控制旁路与异步闭环（ADR-0005） | followup §第二阶段 |
| 第三阶段 | 脚本生命周期、前端控制面与性能原语 | followup §第三阶段 |
| 第四阶段 | 依证据演进（并行加载/反射快路径仅在阈值触发后启动） | 须先冻结测量口径（见 7.2 Step6） |

### 7.2 文档冻结链（前置于代码对齐，逐 Step 验收）

| Step | 冻结主题 | 落点 |
|---|---|---|
| Step0（已完成） | roadmap 拆分 + 状态单口径纠偏 + 锚点迁移 | 本文件、README、status、testing、AGENTS |
| Step1（已完成，待代码对齐） | 信任模型：信任边界、默认拒绝、per-script 授权、`*` 快照语义、三平面术语 | [ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md)、project-format §3.3、scripting §11 |
| Step2（已完成，待代码对齐） | 线协议信封：CapabilitySpec 字段模式、`op_id`/`status` 枚举、details 模式表、schema 版本 | ADR-0002 冻结表、protocols.md、capabilities.md |
| Step3（已完成，待代码对齐） | 门禁谓词：`requires` 集合语义与谓词矩阵、`path_guard` 时序与固定两域、缓存令牌、分类回落 | capabilities §5、project-format §4、capability-spec §8、reflect-json §2.3/§8 |
| Step4（已完成，待代码对齐） | 反射与快照：MergePatch-PureEngine 代数表与删除编码、实体编码公式与准入、快照兼容矩阵、配额计数表 | reflect-json.md §3/§13、protocols §3、project-format §3.4 |
| Step5（已完成，待代码对齐） | 宿主与帧版本化：JS 事件回调模型、Lua 空表字段表、热重载事务边界、clean_on_reload 落字段、`world_rev` 判定表、单步三计数、调度探针、CLI 退出码与 MCP 迁移矩阵、batch 五元组 | scripting.md §5/§8/§10、architecture.md §5、cli-and-mcp.md §8、capability-spec §4 |
| Step6（已完成） | followup 重排（每 Phase 输入依赖/出口门禁表头）、测量口径、证据分档、同步映射两档、agents-map RACI、L 级统一回溯 | followup、testing、evolution、AGENTS §8/§9 |

> **冻结的含义**：上表的「已完成」指方向冻结——结论层不再反复讨论，代码可以据此对齐。条款细节以第零阶段原型与对齐过程的实测数据为准；出现相反证据时按 [evolution.md](evolution.md) 分级修订，不以「已冻结」为由拒绝新事实。

## 8. 待决事项

已冻结（方向冻结，仅待代码对齐；含义见 §7.2）：Bevy 0.20.1 底座（ADR-0001）、单注册表与双平面（ADR-0002）、反射 JSON 数据模型与 `ResolvedValue`（ADR-0003）、七阶段管线取代 ADR-0004（ADR-0005）、权限矩阵与三层扩展宪章（ADR-0006）、每文件独立 VM（T-26）、文档中文为主、命令行名 `pure`、许可证 MIT OR Apache-2.0。

Step1–6 各项的冻结落点见 §7.2。其中以下条款已于 **2026-12-24 决议关闭**（历史复议记录保留在对应文档）：

1. ADR-0007 §4 的 B′ 归属授权条款 —— **已决议**：保持免标签、不判归属，`ScriptOwned` 仅用于回收；见 [ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md)；
2. 确定性的操作定义 —— **已决议**：V0 比较规范 ECS 快照，V1 单独做截图容差断言；见 [ADR-0005](adr/0005-agent-verification.md)；
3. JS 跨帧异步模型 —— **已决议**：保持事件回调模型（`operation_completed` / `on_op`）；见 [scripting.md](scripting.md) §8；
4. 热重载候选暂存集的实体身份 —— **已决议**：真实世界执行，失败按 `ScriptOwned` 回收回滚；见 [scripting.md](scripting.md) §10；
5. 颜色 HDR 往返、脚本组件合并深度、Map 删键编码 —— [reflect-json.md](reflect-json.md) §15（仍待决策）。

尚无设计、待立项：

6. 空闲帧节奏：headless 与 `no_render` 下的帧驱动方式，以及暂停会话等待请求时是空转还是阻塞；
7. 项目与引擎的版本兼容：`project.toml` 是否声明所需的引擎或 Schema 版本；
8. Agent 体验度量：`system.schema` 与 `system.capabilities` 的体积、首次调用成功率、完成一次验证闭环的调用数；
9. 持久化原语：**已由 [ADR-0009](adr/0009-game-data-management-and-deterministic-replay.md) 承接**（新增 `data.save/load` 落 `.pure/data/` 与 `state.checkpoint`/`replay.*` 落 `.pure/replays/`）；
10. 裸实体索引的弃用窗口与版本（reflect-json §3）；
11. Bevy 版本锁定与升级窗口、插件扩展注册面 —— Step5/Step6 遗留。

## 9. 规划维护规则

- 改规划先改本文件与对应 ADR/台账，再改引用它的文档；禁止在下游文档复述本文件数字。
- 能力数、测试数一律引用生成命令输出或 status 现行表，禁止在规划/自述文档中手抄计数。
- 里程碑状态变化须同步 testing §4 门禁回填与 status 现行表；徽章带证据档位（§6）。
- 被取代的规划内容保留并标注取代关系（流程见 evolution.md），禁止静默改写历史。
