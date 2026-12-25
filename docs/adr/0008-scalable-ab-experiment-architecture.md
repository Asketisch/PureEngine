# ADR-0008：超大规模 A/B 实验架构（非 AOP、全链路解析与独立冷归档）

- 状态：已接受（Phase 1–4 核心子系统**部分实现/已验证 [V0 非GPU]**，2026-12-24；细节见 [experiments.md](../experiments.md) 与 [status.md](../status.md) 已知边界）
- 日期：2026-12-24
- 关联：[ADR-0002](0002-single-capability-registry.md)（三平面分离）、[ADR-0003](0003-reflection-json-and-script-components.md)（反射/组件模型）、[ADR-0005](0005-agent-verification.md)（七阶段受控帧管线）、[ADR-0006](0006-security-boundaries-and-extension-layers.md)（安全权限与三层扩展）、[ADR-0007](0007-trust-boundaries-and-script-authorization.md)（信任边界与按脚本授权）；T-39…T-43
- 分级：L3（新增跨 crate 子系统与构建/治理协议；不破坏 M1–M5 既有 Capability 契约，但新增实验域能力、CLI 控制命令、项目实验目录协议与独立归档仓约定）
- 取代/修订：无（为增量扩展；与 ADR-0007 §4/R1/R3 正交叠加，不改写既有默认脚本权限决议）

## 背景

当游戏项目需要长期并发运行**数百至上千个 A/B 实验**、且历史累计实验持续增长时，传统做法面临四类结构性失控：

1. **AOP（隐式织入/环绕切面）不可推理**：切面反向侵入主干，JoinPoint 挂载多个 `Around` 拦截器时顺序敏感、易互相覆盖或静默短路；静态上无法回答“改某行代码/某个组件会影响哪些实验”；实验下线时切面与主干隐式纠缠导致删不干净。
2. **扁平分流与游戏强状态冲突**：单一全局流量池无法并发跑大量实验；网页请求无状态，但游戏存在跨帧模拟、单局状态与持久化存档，局内热切参数或下线持久化实验会导致状态撕裂与坏档。
3. **业务链路认知爆炸与间接串扰**：即便取消 AOP，当一条核心业务流经过多个显式槽位、参数层、脚本模块、Rust ECS 系统与事件通道时，开发者与 AI Agent 仍难以看清“某个玩家究竟执行了哪条链”，也难以发现“Layer A 写组件/发事件 → 主干转发 → Layer B 消费”的传递性跨层串扰。
4. **未生效特性持续膨胀主仓**：以 `enabled = false` 或注释方式留在主仓的废弃实验会持续吞噬代码审查注意力、编译时间与 Git 仓库体积（尤其是包含独占场景/贴图/音频资产的游戏实验）。

本决策参考 Google *Overlapping Experiment Infrastructure: More, Better, Faster Experimentation*（Tang et al., KDD 2010）的正交分层模型、Uber RIBs 的业务状态树与插件槽位隔离范式，以及 Uber Piranha 的基于线上发布态的自动化清理理念，结合 PureEngine 的既有架构不变量定稿。

## 决策（方向已接受，仅设计/规划）

### 1. 彻底拒绝 AOP，采用三级显式扩展 + 单向隔离

- **依赖方向硬反转**：主干永远显式声明扩展点（Parameter / Policy Slot / Feature Scope Slot），严禁主干反向引用实验目录或实验 crate；实验之间严禁相互引用。
- **三级受控变异阶梯**（覆盖数值参数、Lua/JS/TS 脚本与原生 Rust ECS 系统）：
  - **Tier 1（Typed Param Overlay）**：纯数值/开关/文案配置，经代码生成强类型只读视图按 Layer 注入，禁止散落字符串 `ab.get("key")`；
  - **Tier 2（Typed Policy Slot）**：策略算法通过主干显式声明的 **1-of-N** 槽位（Rust Trait / 脚本函数签名）注入唯一实现；多实验协同作用于同一流程时必须显式建模为**固定顺序多阶段管线（Explicit Pipeline Stages）**，严禁隐式环绕嵌套；
  - **Tier 3（RIBs Feature Scope Node / Riblet）**：复杂新玩法、UI 子树与原生 Rust ECS `SystemSet` 封装为独立 Riblet，业务状态树与 Scene/UI 树解耦，向上仅经显式 `Listener`/注册事件通信；Rust 原生实验通过独立子 crate 与 Cargo feature 门禁在依赖图与编译期实现物理隔离与裁剪。
- **生命周期归属回收（`ScopeOwned`）**：将现有 `ScriptOwned` 泛化为支持 `ScopeId` 的归属标记（覆盖实体、`runtime:` 资产、事件订阅与 VM），实验 Scope 在 Phase 1 或 Phase 6 稳定点 `Detach` 时按引用计数原子回收，保证零残留、零泄漏。

### 2. 正交重叠分流、游戏冻结边界与曝光账本

- 采用 Google **`Domain → Layer → Parameter/Slot → LaunchLayer`** 模型：
  - `OverlappingDomain` 内多个正交 Layer 使用独立 `layer_salt` 确定性哈希分桶（建议算法接口抽象在 `pure_spec`，默认确定性 SHA-256 截断取模，与 CAS 哈希同栈）；
  - `NonOverlappingDomain` 单层独占，承载高风险跨系统联动实验；
  - **唯一归属铁律**：同一 Domain 内任一 Parameter 或 Slot 严格归属唯一 Layer；
  - 胜出实验晋升至 `LaunchLayer` 覆盖基底并立即释放原 Layer 流量，触发清理晋升流。
- **游戏特有约束**：
  - `FreezeScope` 四档强制声明：`boot` | `session` | `match` | `save_slot`（存档头固化快照指纹）；
  - 实验自有持久化组件强制声明 `persistent_save_policy = "ephemeral"` 或 `explicit_downgrade`，确保下线后老存档可读；
  - **显式触发曝光**：仅当代码实际读取强类型参数或 Router 实际 `Attach` 实验节点时，在 Phase 6 稳定点写入幂等 `ExposureEvent`。

### 3. 全链路业务解析与复杂度治理（Analyzable by Construction）

- **为可解析性而设计**：核心业务链路入口、阶段与复杂度预算声明于 `experiments/flows.toml`；跨系统/跨 Scope 事件强制注册于 `experiments/catalog.toml`；静态扫描器**硬拒绝动态拼串事件名**，并对 Manifest（`feature.toml`）与代码 AST（Rust `syn` + JS/TS `oxc` + Lua AST）执行双向一致性校验。
- **统一超图 IR（`BusinessFlowGraph`）**：落于 `pure_spec`（零 Bevy 依赖），统一建模 Stage、Slot、Scope、Event、Component、Resource 与源码 `file:line` 锚点。
- **全链路视图与门禁（`pure exp flow`）**：
  - 提供端到端折叠展开（`trace`）、按玩家/分流快照条件投影切片（`slice`）、A/B 链路对比（`diff`）、传递性影响闭包（`impact`）、间接串扰/环路/预算审计（`audit`）、无头 `CausalTraceCollector` 静动一致性校核（`record`）；
  - 交付载体覆盖 **CLI 终端树、Mermaid（PR 评审）、MCP Agent 紧凑切片、以及单文件离线交互式 HTML 浏览器（`view`）**；
  - 门禁分层：单向依赖违例、跨层直接写冲突、动态拼串事件名、事件环路（Tarjan SCC）、Tombstone ID 复用、Manifest↔AST 漂移、静动 Trace 漂移为 **硬 `Error` 阻断**；跨层间接因果串扰与业务链路复杂度超预算默认为 **`Error`（支持带 `owner + reason + expires_at` 的有时限显式豁免）**。

### 4. 未生效特性外置冷归档（独立 Archive Git 仓 + CAS + Tombstone）

- 主仓只保留主干与受配额、TTL（默认 ≤ 90 天）及复杂度预算约束的 `experiments/active/<id>/`；
- 归档与晋升真源必须绑定**已确认的线上发布态/终态决议**（`--decision` / `--deployed-state`），严禁盲信源码默认值，并保护运维 Kill Switch 不被误删；
- 物理迁出目标为**独立只读 Archive Git 仓**（按 `archive/<year>/<exp_id>` 打附注标签，封存源码、Rust 子 crate、测试、`feature.toml`、`flow_snapshot.json`、`contract_fingerprint.json`、`postmortem.md` 与 `assets_cas.toml`）；实验独占大体积美术/音频/场景资产迁入外部 **CAS 对象存储（SHA-256 寻址）**，避免胀大主仓及 Archive Git 仓；
- 主仓 `experiments/tombstones.toml` 永久保留一行不可变墓碑记录，硬拦截旧 `exp_id` 与废弃 `param_key` 复用；
- 按需复活（`pure exp revive`）强制分配新 ID，并自动比对归档指纹与当前主干 Slot/事件契约，输出双重漂移 Diff 报告。

### 5. 客户端交付边界决策（v1 冻结与未来预留）

- **v1 明确拍板**：冻结为 **“主仓物理归档 + 构建期裁剪（Cargo feature 门禁与 bundle 排除）+ 本地 Feature Bundle 挂载”**；严守 [roadmap.md](../roadmap.md) §2 与 [ADR-0006](0006-security-boundaries-and-extension-layers.md) / [ADR-0007](0007-trust-boundaries-and-script-authorization.md) 边界，**v1 不引入 `net` 权限与不可信远程代码执行面**。
- **未来扩展预留**：在 `pure_spec` 预定义引擎无关的 `BundleLoader` 抽象与签名包清单格式（含 `schema_version`、`slot_contract_hash`、`content_sha256`、`signature?`）。未来若在 M6b+ 立项远程按需下发，仅限**经签名的参数与沙箱脚本/资产包**并须先通过新网络认证 ADR；原生 Rust ECS 系统因二进制链接属性原则上保持构建期裁剪，不承诺线上动态热下载。

### 6. 与既有架构不变量的兼容性

- **`pure_spec` 零 Bevy 依赖**：`ExperimentCatalog`、`DiversionEngine`、`BusinessFlowGraph` 与 `BundleLoader` 契约全部落在 `pure_spec`。
- **三平面分离（ADR-0002 / ADR-0007）**：`pure exp` 子命令族与 AST/归档/HTML 生成归属 **Project Control**；`experiment.override/attach/detach/trace` 归属 **Engine Runtime Control**（`Host`/`Rpc`/`Cli` 独占）；`experiment.param/assignment/exposures` 归属 **World Data Plane**（只读最小权限）。
- **与 ADR-0007 R1/R3 关系**：`FeatureAccessScope`（`blast_radius` 读写白名单）仅对声明为实验归属的脚本 VM 与实验 Rust 系统生效，属于实验契约层的附加 Fail-Closed 门禁，**不改变**非实验脚本的 `grants` 默认授权行为或 ADR-0007 R1/R3 待决条款。

## 后果

### 收益

- 影响范围从“全仓隐式猜 Pointcut”收敛为“可静态证明、可运行时强拦截、可按玩家切片的显式超图”；
- 覆盖数值参数、Lua/JS/TS 脚本与原生 Rust ECS 系统，构建期可裁剪未入选实验；
- 主仓长期维持精瘦，杜绝废弃实验与大资产无限堆积，同时保留完整冷归档与契约感知复活能力；
- 对人类开发者（CLI 树 / Mermaid / 离线 HTML）与 AI Agent（MCP 紧凑切片）同时降低大规模并发实验的认知负荷；
- 借助 `no_render` 无头模式与 Pairwise 组合覆盖，可自动化验证大量正交实验叠加。

### 代价

- 研发前期需为每个 Tier 2/3 实验维护 `feature.toml`，主干需显式声明 Slot 与核心业务流 `flows.toml`（约束成本前置）；
- 禁用动态拼串事件名、禁止跨实验直接互引，需要配套脚手架与生成类型降低心智负担；
- `pureengine_cli` 后续需引入 Rust（`syn`）与 Lua AST 解析依赖以及独立 Archive Git 仓/CAS 运维约定（测试与单机开发可通过本地 bare repo + 本地 CAS 目录同构运行）；
- 运行时 `FeatureAccessScope` 与按需 `CausalTraceCollector` 增加少量调度与守卫代码（后者生产默认关闭）。

## 备选方案

| 备选 | 否决/不主选原因 | 重新考虑条件 |
|---|---|---|
| AOP 切面/拦截器织入 | 影响范围不可静态判定、多切面顺序脆弱、难以物理清理归档 | 无（在超大规模长期演进实验场景下明确否决） |
| 主仓内长期保留 `enabled=false` 分支或同仓 Orphan 分支 | 主仓工作树或 `.git` 对象库随历史实验及大资产线性膨胀，代码审查噪声高 | 仅极少数永久运维 Kill Switch（须显式标注，不归入实验 TTL） |
| 仅覆盖脚本实验、排除 Rust 原生系统 | 无法治理重计算玩法/物理/AI 系统实验与构建期裁剪需求 | 纯轻度脚本小游戏项目可只启用脚本子集 |
| v1 直接支持线上远程热下载执行实验包 | 违反 v1 非目标（无 `net` 权限与网络认证 ADR）且引入远程代码执行风险 | M6b+ 立项签名认证网络与沙箱升级 ADR 后评估数据/脚本包子集 |

## 演进与推翻信号

- **静态声明漂移频繁**：若超过 20% 实验在 PR 阶段因 `feature.toml` 与 AST 不一致反复返工且脚手架难以缓解 → 评估由编译器/宏或自动代码生成反推 `feature.toml` 的半自动模式（L1/L2）；
- **Cargo 子 crate 编译膨胀**：若活跃 Rust 实验 crate 超过百个导致全量检查耗时突破团队阈值 → 评估按 Domain 合并编译单元或迁移非热点实验到脚本层（L2）；
- **间接串扰误报率过高**：若核心业务流出现大量合理豁免项 → 修订 `commutative_write` / 只读事件广播判定规则，将误报规则降级或细化数据流灵敏度（L1）；
- **Archive 仓单仓过大**：若独立 Archive Git 仓本身因十年累计实验变得过重 → 按年份分片（`archive-2026` / `archive-2027`）或切换纯 CAS 归档制品索引（L2）；
- **远程动态实验成硬刚需**：若业务上线后需要不发版高频热下发新玩法脚本 → 基于本 ADR 预留的 `BundleLoader` 另立网络传输、签名校验与进程级隔离新 ADR（L3）。

## 实施门禁

> 按「先文档后执行」决议，本 ADR 与 [experiments.md](../experiments.md) 完成评审确认前，不得在 `crates/` 中写入实验子系统实现代码；确认后按 [experiments.md](../experiments.md) §11 的 Phase 1 → Phase 4 顺序推进，并逐阶段补齐反假绿自动化测试与 [status.md](../status.md) 证据回填。
