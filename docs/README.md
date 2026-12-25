# PureEngine 设计文档

本目录是 PureEngine 的详细设计与实现状态说明。根目录 [README.md](../README.md) 只做项目描述与导航；总体规划（愿景、原则、范围、里程碑、后续路线、待决）见 [roadmap.md](roadmap.md)；本目录负责定义各子系统“应该如何工作”、当前代码到了哪一步，以及下一步的验收标准。

以上核心架构决策已于 2026-12-16 完成交叉自省并定为目标方向（冻结指方向冻结，含义见 [roadmap.md](roadmap.md) §7.2；详见 [adr/](adr/README.md)）：

1. 直接以 Bevy 0.20.1 为运行时底座，并以 `pureengine` 作为隔离层（[ADR-0001](adr/0001-bevy-as-runtime-base.md)）；
2. “能力注册表”作为 Engine Data Plane 唯一契约，Project Control Plane 显式分离，异步能力具双阶段 Schema 与集中 `requires`（[ADR-0002](adr/0002-single-capability-registry.md)）；
3. 反射 JSON + 脚本组件统一数据模型，冻结列表整体替换、`ResolvedValue`、按需注册与命名空间隔离（[ADR-0003](adr/0003-reflection-json-and-script-components.md)）；
4. 统一七阶段受控帧管线、写/步进单 Pending + 只读控制旁路 + 统一异步闭环（[ADR-0005](adr/0005-agent-verification.md) 取代 [ADR-0004](adr/0004-pending-and-deterministic-stepping.md)）；
5. `project.toml` 六标签权限、输出路径域防提权黑名单、`[limits]` 会话配额与 M6 三层扩展规范（[ADR-0006](adr/0006-security-boundaries-and-extension-layers.md)）；
6. 信任边界、默认拒绝与按脚本授权（[ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md)；其中 B′ 归属授权条款与项目授权确认待决策，见该文档的复议记录）。

另有扩展子系统方向提案（**仅设计/规划**，未编码，遵循「先文档后执行」）：

7. 超大规模 A/B 实验架构（非 AOP、覆盖 Rust ECS 系统与脚本、全链路业务解析、独立 Archive Git 仓冷归档，见 [ADR-0008](adr/0008-scalable-ab-experiment-architecture.md) 与 [experiments.md](experiments.md)）；
8. 统一游戏数据管理、高保真现场恢复与确定性回放架构（四域内存管理、双轨脚本状态、分层可读录制包、黑匣子与故障分叉定位，见 [ADR-0009](adr/0009-game-data-management-and-deterministic-replay.md) 与 [data-and-replay.md](data-and-replay.md)）。

## 文档索引

| 文档 | 内容 | 主要读者 |
|---|---|---|
| [roadmap.md](roadmap.md) | 总体规划：愿景、原则、范围、里程碑与验收指针、后续路线（冻结链 Step0–6）、待决事项 | 所有读者（入口） |
| [architecture.md](architecture.md) | 总体架构、crate 边界、运行模式、帧循环、上下文与安全边界 | 引擎开发者、评审者 |
| [capabilities.md](capabilities.md) | Capability 契约、错误模型、权限、分组清单、Pending 语义 | 引擎开发者、Agent 集成者 |
| [reflect-json.md](reflect-json.md) | 实体 ID、组件 JSON、反射编解码、脚本组件、资源与资产引用 | 引擎与脚本开发者 |
| [scripting.md](scripting.md) | ScriptHost/ScriptHub、事件、Lua、JS/TS、沙箱、热重载 | 脚本运行时开发者 |
| [cli-and-mcp.md](cli-and-mcp.md) | `pure` CLI、stdio JSON-RPC、MCP 工具与代码生成 | 工具链开发者、Agent 集成者 |
| [project-format.md](project-format.md) | `project.toml` 格式、路径规则、默认值和检查规则 | 项目作者、CLI 开发者 |
| [testing.md](testing.md) | 测试分层、当前验证结果、里程碑验收门槛 | 所有贡献者 |
| [status.md](status.md) | 当前工作区快照：已验证、已编码，未验证、缺失与阻塞项 | 所有贡献者 |
| [technical/module-design.md](technical/module-design.md) | 逐模块技术方案：算法、不变量、失败模式、测试点 | 实现者、评审者 |
| [technical/capability-spec.md](technical/capability-spec.md) | 已注册 Capability 与规划扩充能力的逐项规格（数量以 `pure caps` 输出为准） | 实现者、Agent 集成者 |
| [technical/protocols.md](technical/protocols.md) | JSON-RPC、Schema 文档、场景快照、错误与事件的线格式 | 工具链开发者 |
| [technical/implementation-plan.md](technical/implementation-plan.md) | 2026-12-15 历史恢复计划与已关闭不一致清单（D-01…D-10） | 实现者、评审者 |
| [experiments.md](experiments.md) | 大规模 A/B 实验架构：正交分层、非 AOP 显式隔离（含 Rust ECS 系统）、全链路业务解析与独立冷归档 | 引擎与玩法架构师、工具链开发者 |
| [data-and-replay.md](data-and-replay.md) | 游戏数据管理、高保真现场恢复、确定性回放、黑匣子与自动化测试定位规范（ADR-0009） | 引擎/测试/工具链开发者 |
| [tradeoffs.md](tradeoffs.md) | 47 项关键设计的取舍台账：为什么这样选、好处、弊端、备选对比、适用边界、推翻信号 | 所有贡献者、评审者 |
| [evolution.md](evolution.md) | 如何讨论、实验、修订和推翻既有设计；变更分级与复审触发器 | 所有贡献者 |
| [architecture-review-followup.md](architecture-review-followup.md) | 2026-12-16 架构自省后的代码对齐路线图（第零阶段原型加第一至第四阶段）与验收门槛 | 评审者、实现者 |
| [adr/](adr/README.md) | 关键架构决策记录（ADR-0001…0009） | 评审者、长期维护者 |

受控模拟、统一七阶段帧管线与异步闭环已定为方向（[ADR-0005](adr/0005-agent-verification.md)，条款细节待第零阶段原型确认），安全边界与 M6 扩展规范已定稿于 [ADR-0006](adr/0006-security-boundaries-and-extension-layers.md)；当前仓库代码实况与未对齐差距仍以 [status.md](status.md) 为准。

## 状态用语

为避免规划与实现混淆，本文档统一使用以下状态：

| 状态 | 含义 |
|---|---|
| **已验证** | 代码可构建，且有自动化测试在当前工作区通过（须带证据档位，见下方冻结语法） |
| **已编码，未验证** | 代码已经写出，但尚未成功编译、尚未运行或行为未经测试证明 |
| **部分实现** | 契约或骨架存在，但关键路径未完成 |
| **仅设计/规划** | 只有文档定义，没有对应实现 |
| **待决策** | 设计上存在多种可行方案，需要评审确认后再实现 |

**状态冻结语法**（除上表五级外不得自造状态词；限定词只允许下表形式并写在方括号内）：

| 限定词 | 含义 |
|---|---|
| `[V0 非GPU CI]` | 非 GPU 自动化测试通过（托管 CI 可复现） |
| `[V1 GPU本地, as-of, commit]` | GPU 具名机器证据，须注明日期与 commit 并附日志 |
| `[V2 Windows实机]` | Windows 真实 runner/实机运行证据 |
| `[目标态→followup 阶段n]` | 设计定稿但代码未对齐，不得以现在时引用 |
| `[已注册·语义待对齐]` | 能力已注册可调用，但关键语义（如管线时序）待目标态对齐 |

“已编码”不等于“可用”。例如，当前能力注册代码中列出的能力在全仓编译通过前，不能对外宣称已经可运行。

## 设计原则摘要

1. **一个接口**：CLI、JSON-RPC、MCP、Lua、JS/TS 都应调用同一套 Capability，而不是各维护一份命令表。
2. **可发现优先**：能力必须能通过 `system.capabilities`、`system.describe`、`system.schema` 被发现。
3. **错误可行动**：错误应包含稳定代码、路径、建议或下一步操作，而非裸字符串。
4. **可验证优先**：引擎必须支持无窗口、确定性单步、截图和结构化日志，使 Agent 可以闭环验证结果。
5. **复用 Bevy**：不自研渲染器、ECS、资产加载器、窗口和场景系统；自研范围集中在操作面、编解码、脚本桥接和运行控制。
6. **默认最小权限**：脚本默认不能访问文件系统、网络和子进程；逃生口能力需要 `project.toml` 显式授权。
7. **失败不扩散**：单个能力失败、脚本回调失败或单个 Pending 超时，不应无条件终止整个进程；具体语义由能力契约定义。

## 文档维护规则

- 改变公开 Capability、JSON 形态、错误码、权限标签或 `project.toml` 字段时，必须同步更新对应设计文档。
- 新增能力组时，应在 [capabilities.md](capabilities.md) 中登记名称、参数/结果要点、权限、危险等级、是否跨帧及状态。
- 新增或改变关键取舍时，必须在 [tradeoffs.md](tradeoffs.md) 中新增/修订条目；重大变更另加 ADR。
- 新增架构取舍时，应增加或更新 ADR，而不是只改代码注释。
- 每个里程碑完成时，应更新 [status.md](status.md) 与 [testing.md](testing.md) 中的验证证据。
- 文档中的示例要区分“目标示例”和“已验证示例”。未验证示例应明确标注。
- 当结论被推翻时，保留旧条目并标注被取代关系与迁移方式，禁止静默改写历史（流程见 [evolution.md](evolution.md)）。
- 计数类事实（能力数、测试数）禁止手抄多处复制：统一引用生成命令输出或 status 现行表。

## 证据与生成物

| 类别 | 权威位置 | 规则 |
|---|---|---|
| 验证日志 | `docs/evidence/logs/`（入仓，与 commit 绑定） | `.zhuye/evidence/` 等仓外本地日志不作证据，仅作工作区记录 |
| 生成物 | `api.json`/`llms.txt`/`pureengine.d.ts` 经 `pure types` 生成，不入仓 | 门禁以 `crates/pureengine_cli/tests/fixtures/` 逐字节一致为准；生成物与 fixture 的真源为注册表+生成器，禁手改 |
| 历史审计证据 | `docs/evidence/`（如 2026-12-15 审计记录） | 保留只读，不作为当前状态依据 |
