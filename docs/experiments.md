# 大规模 A/B 实验与全链路解析规格（Experiments Spec）

> 状态：**部分实现 [V0 非GPU]**（2026-12-24，依据 [ADR-0008](adr/0008-scalable-ab-experiment-architecture.md)；Phase 1–4 核心已编码并通过非 GPU 自动化验证，见 [status.md](status.md)）。
> 残余边界：Lua 静态抽取当前采用词法扫描器（非 `full_moon` 全 AST）；CAS 对象存储仅实现本地/`file://` 驱动（`s3://` 等云存储未接）；`#[pure_exp_stage]` 为 `syn` 识别约定、尚未独立 proc-macro crate；Tier 1 AST 自动删分支重写未实现；未在 GPU/Windows 实机验证。

---

## 1. 目标、范围与非目标

### 1.1 目标

1. **高并发正交实验**：支撑数百至上千个并发实验（Google `Domain → Layer → Parameter/Slot → LaunchLayer`），兼顾统计独立与游戏强状态安全（`FreezeScope` + 存档降级）；
2. **彻底非 AOP 的显式隔离**：主干仅开放强类型扩展点，覆盖 **数值参数（Tier 1）**、**策略槽位（Tier 2）** 与 **RIBs 业务范围子树 / 原生 Rust ECS 系统（Tier 3）**；
3. **全链路业务解析与复杂度治理**：静动结合构建统一 `BusinessFlowGraph` 超图，覆盖 Rust / TS / JS / Lua，提供端到端展开、玩家条件投影切片、A/B Diff、间接跨层串扰检测、事件环路检测、复杂度预算门禁、无头因果 Trace 校核及多形态输出（CLI 树 / Mermaid / MCP 紧凑切片 / 单文件离线交互式 HTML 浏览器）；
4. **独立仓物理冷归档**：对未生效/已下线/已晋升特性执行主仓物理移除，源码与契约快照迁入**独立只读 Archive Git 仓**，独占大资产迁入 **CAS 对象存储**，主仓仅保留极轻量 `tombstones.toml` 防复用锁。

### 1.2 v1 范围边界与非目标

- **v1 客户端交付边界（冻结）**：仅支持**主仓物理归档 + 构建期裁剪（Cargo feature / bundle 排除）+ 本地 Feature Bundle 挂载**，严守 [roadmap.md](roadmap.md) §2 与 [ADR-0006](adr/0006-security-boundaries-and-extension-layers.md) / [ADR-0007](adr/0007-trust-boundaries-and-script-authorization.md)（v1 不引入 `net` 权限与不可信远程代码执行）；
- **预留而非实现**：在 `pure_spec` 冻结 `BundleLoader` 抽象与签名包清单，供 M6b+ 在新网络认证 ADR 立项后承接“经签名的远程参数/脚本/资产包按需下发”（原生 Rust ECS 系统保持构建期裁剪）；
- **不在本规格内**：实验平台后端统计计算（SRM/p-value/CUPED）、线上实时分流配置推送服务、可视化实验运营后台。

---

## 2. 总体架构与目录布局

```mermaid
flowchart TD
    subgraph CP["1. 正交实验控制面 (pure_spec)"]
        CAT["catalog.toml + flows.toml"]
        DIV["DiversionEngine (Domain/Layer/Launch)"]
        FG["BusinessFlowGraph 超图与静态分析器"]
    end

    subgraph EXP["2. 显式扩展与隔离层 (Rust ECS + Scripts)"]
        T1["Tier 1: Typed Param Overlay"]
        T2["Tier 2: Typed Policy Slot (1-of-N / 显式多阶段)"]
        T3["Tier 3: Feature Scope / Riblet (Lua/JS/TS + Rust SystemSet)"]
        SC["FeatureAccessScope + ScopeOwned"]
    end

    subgraph RUN["3. PureEngine 确定性运行时 (7-Phase Pipeline)"]
        SNAP["Frozen AssignmentSnapshot"]
        LED["ExposureLedger (幂等)"]
        TRC["CausalTraceCollector (按需)"]
    end

    subgraph TOOL["4. Project Control 工具链 (pure exp)"]
        AST["多语言 AST 抽取 (syn + oxc + Lua parser)"]
        FLOW["pure exp flow (CLI / Mermaid / MCP / 离线 HTML)"]
        CHK["pure exp check / verify --pairwise"]
        ARC["pure exp promote / archive / revive"]
    end

    subgraph VAULT["5. 独立冷归档层 (脱离主仓)"]
        AGIT["独立只读 Archive Git 仓 (archive/YYYY/exp_id)"]
        CAS["CAS 对象存储 (blobs/sha256)"]
    end

    CAT --> DIV --> SNAP
    CAT --> FG
    SNAP --> T1 & T2 & T3
    T1 & T2 & T3 --> SC --> RUN
    SC --> LED & TRC
    AST --> FG
    TRC --> FLOW
    FG --> FLOW & CHK
    ARC --> AGIT & CAS
```

### 2.1 主仓与独立 Archive 仓布局

```text
主仓库（保持精瘦：仅存主干 + 活跃/在研实验 + 墓碑索引）
├── project.toml                       # 主项目清单（保持向后兼容，可选 [experiments] 指针）
├── Cargo.toml                         # 可选引用活跃 Rust 实验子 crate（受 feature 门禁控制）
├── src/                               # 核心 Rust 游戏主干（含 Slot Trait，严禁依赖实验 crate）
├── scripts/                           # 核心 Lua/JS/TS 主干（含 flow stage 锚点，严禁 import experiments/）
└── experiments/
    ├── catalog.toml                   # Domain / Layer / Parameter / Slot / Event 唯一 Schema 真源
    ├── flows.toml                     # 核心业务链路定义、复杂度预算与显式豁免表
    ├── tombstones.toml                # 不可变墓碑索引（每条 1 行，永久防 ID/Key 复用）
    └── active/                        # 受配额 + TTL(<=90天) + 复杂度预算约束
        └── exp_2026_bounty_hunt_v1/
            ├── feature.toml           # 影响面声明 + 生命周期元数据 + Rust/Script/Asset 入口
            ├── rs/                    # [可选] 独立 Rust 实验子 crate（Cargo.toml + src/lib.rs）
            ├── scripts/               # [可选] 独占 Lua/JS/TS 逻辑（独立 VM 运行）
            ├── assets/                # [可选] 独占贴图/场景/音频（归档时迁入 CAS）
            └── tests/                 # 对照组 vs 实验组无头回归测试

独立只读 Archive Git 仓库（完全脱离主仓 .git 对象库）
└── tags: archive/<year>/<exp_id>      # Annotated tag
    ├── feature.toml                   # 归档时刻完整清单
    ├── rs/ · scripts/ · tests/        # 完整源码与测试
    ├── assets_cas.toml                # 独占大资产 SHA-256 列表（无二进制入 Git）
    ├── contract_fingerprint.json      # 归档时刻所依赖 Slot/Event/Component 的 Schema 指纹
    ├── flow_snapshot.json             # 归档时刻该实验所在的业务链路超图切片
    ├── resolution.json                # 终态决议来源（deployed_state / owner / decision）
    └── postmortem.md                  # 实验结论、指标摘要与下线/晋升原因

外部 CAS 对象存储（S3 / MinIO / 制品库，或本地目录 file://...）
└── blobs/sha256/<2-char>/<64-char>    # 内容寻址独占美术/场景/音频大资产
```

---

## 3. 配置契约与 Schema（拒绝未知字段）

所有 TOML 清单均遵循 PureEngine 单文件严格反序列化规则（[project-format.md](project-format.md) §1）：**未知字段必须报错拒绝**，禁止静默忽略拼写错误。

### 3.1 `experiments/catalog.toml`

```toml
schema_version = 1

[vault]
# 独立归档 Git 仓 URI（支持 ssh/https/file:// 本地只读裸仓用于离线测试）
archive_repo = "git@github.com:org/game-experiments-archive.git"
# 外部 CAS 根 URI（支持 s3:// / https:// / file://）
cas_store = "s3://game-exp-cas/blobs"

[domains.default]
description = "全量默认流量根域"
traffic_bps = 10000                    # 基点 0..=10000

[domains.overlapping_default]
parent = "default"
traffic_bps = 9000
mode = "overlapping"                   # overlapping | non_overlapping

[domains.non_overlapping_major]
parent = "default"
traffic_bps = 1000
mode = "non_overlapping"               # 单层互斥，承载跨系统联动大改

[layers."layer.combat_core"]
domain = "overlapping_default"
salt = "combat_core_v1_salt_8c3a"      # 每层独立 salt，严禁跨层复用
owner = "combat-team"
freeze_scope = "match"                 # boot | session | match | save_slot

[layers."layer.match_events"]
domain = "overlapping_default"
salt = "match_events_v1_salt_2f91"
owner = "gameplay-team"
freeze_scope = "match"

[layers.launch]
domain = "default"
mode = "launch"                        # Google Launch Layer：胜出实验覆盖默认基底，释放原层流量

# Tier 1 参数：同一 Domain 内严格归属唯一 Layer
[parameters."combat.crit_multiplier"]
layer = "layer.combat_core"
type = "f64"                           # bool | i64 | f64 | string | json
default = 1.5
min = 1.0
max = 5.0
description = "暴击伤害倍率"

# Tier 2 / Tier 3 显式槽位：主干开放契约，唯一归属 Layer
[slots."slot.combat.damage_formula"]
layer = "layer.combat_core"
tier = "policy_slot"                   # policy_slot | feature_scope
host_kind = "rust_and_script"          # rust | script | rust_and_script
arity = "one_of_n"                     # 固定为 one_of_n；多步叠加必须拆为显式 pipeline_stage
input_schema = "schemas/damage_in.json"
output_schema = "schemas/damage_out.json"
default_impl = "core::combat::DefaultDamagePolicy"
contract_version = 1

[slots."slot.match.side_quest"]
layer = "layer.match_events"
tier = "feature_scope"
host_kind = "script"
arity = "one_of_n"
default_impl = "none"
listener_events = ["slot.match.side_quest:completed", "slot.match.side_quest:aborted"]
contract_version = 1

# 强类型事件目录：禁止代码中出现未注册或动态拼串事件
[events."combat:enemy_killed"]
payload_schema = "schemas/enemy_killed.json"
owner = "combat-team"

[events."slot.match.side_quest:completed"]
payload_schema = "schemas/side_quest_completed.json"
owner = "gameplay-team"

# 可交换共享组件白名单：仅允许显式标注为可交换汇总的组件跨 Layer 写
[components."DamageModifierQueue"]
commutative_write = true
merge_strategy = "ordered_append_by_stage"
```

### 3.2 `experiments/active/<exp_id>/feature.toml`

```toml
[feature]
id = "exp_2026_bounty_hunt_v1"         # ^[a-z][a-z0-9_]{2,63}$，入墓碑永不复用
owner = "gameplay-team"
created_at = "2026-12-25"
expires_at = "2027-03-25"              # 强制 TTL，默认 <= 90 天（超期触发 check 报错）
state = "active"                       # draft | active | launching | archiving | archived
tier = "feature_scope"                 # param_only | policy_slot | feature_scope
is_kill_switch = false                 # true 时豁免自动归档建议，仍须每年复审

[experiment]
domain = "overlapping_default"
layer = "layer.match_events"
slot = "slot.match.side_quest"
slot_contract_hash = "sha256:9f82c1..." # 挂载时主干槽位+事件契约指纹（供 revive Diff）
freeze_scope = "match"
variants = [
  { id = "control", weight_bps = 5000, impl = "none" },
  { id = "treatment_a", weight_bps = 5000, impl = "scripts/main.ts" }
]

# 若含原生 Rust ECS 系统，显式声明隔离 crate 与 Cargo feature
[rust]
crate_path = "rs"                      # 位于 experiments/active/<id>/rs/
cargo_feature = "exp_2026_bounty_hunt_v1"
system_set = "BountyHuntSystems"
schedule_phase = "phase4_simulation"   # phase4_simulation | phase5_propagation

[blast_radius]
reads_components = ["Transform", "Health", "PlayerTag"]
writes_components = ["BountyMark", "BountyHud"]
reads_resources = ["MatchClock"]
writes_resources = []
reads_parameters = ["combat.crit_multiplier"]   # 仅允许读取本实验显式声明的跨层只读或同层参数
emits_events = ["slot.match.side_quest:completed", "slot.match.side_quest:aborted"]
subscribes_events = ["update", "combat:enemy_killed"]
capabilities_grants = ["fs.read"]      # 仍须符合 ADR-0007 标签授权（本字段只收紧、不越权放宽）
persistent_save_policy = "ephemeral"   # ephemeral | explicit_downgrade
downgrade_fn = ""                      # explicit_downgrade 时必填

[assets]
exclusive_root = "assets/"
```

### 3.3 `experiments/flows.toml`

```toml
schema_version = 1

[[flows]]
id = "flow.combat_kill_reward"
description = "击杀结算 → 掉落 → 支线推进 → 奖励展示"
entries = ["event:combat:enemy_killed"]
terminals = ["stage:ui.show_reward_toast", "event:match:victory"]

[flows.complexity_budget]
max_active_layers = 6
max_structural_slots = 3
max_event_hops = 4
max_indirect_cross_layer_edges = 0

# 有时限显式豁免（过期自动变回 Error，杜绝永久挂起）
[[waivers]]
id = "waiver_2026_001"
rule = "indirect_cross_layer_interference" # | complexity_budget
target = "flow.combat_kill_reward"
edge_or_metric = "layer.economy:Inventory -> layer.match_events:exp_2026_bounty_hunt_v1"
owner = "gameplay-lead"
reason = "支线判定仅只读已入包计数，不回写经济组件，计划 Q1 结束下线"
expires_at = "2027-02-01"
```

### 3.4 `experiments/tombstones.toml`

```toml
# 永久只读防复用账本：每个已归档/晋升的 exp_id 与废弃 param_key 占一行，禁止删除或改写
[[entries]]
kind = "experiment"                    # experiment | parameter | slot
id = "exp_2026_old_crit_curve"
outcome = "archived"                   # archived | promoted | deprecated
retired_at = "2026-12-20"
vault_tag = "archive/2026/exp_2026_old_crit_curve"
contract_hash = "sha256:41ab09..."
```

---

## 4. 正交分流算法与游戏强状态语义

### 4.1 确定性分层分流（`DiversionEngine`）

落于 `pure_spec::experiment`，零 Bevy 依赖、零墙钟/随机源依赖：

1. **输入**：`ExperimentCatalog` + `DiversionContext { diversion_id, region?, client_version?, overrides? }`；
2. **Launch Layer 先置基底**：按晋升顺序将 `LaunchLayer` 的参数与默认槽位实现写入基底表；
3. **Domain 路由**：从根域递归向下，对子域按 `bucket = hash_bps(diversion_id, domain_id, domain_salt)`（SHA-256 前 8 字节大端 `u64 % 10_000`）命中互斥子域；
4. **Layer 正交分桶**：对命中 Domain 内的每个 Layer 独立计算 `hash_bps(diversion_id, layer_id, layer_salt)`；同一 Layer 内按 `weight_bps` 区间选择至多一个活跃实验变体（其余流量走 `control`）；
5. **覆盖注入（仅受控环境）**：`overrides` 仅在 `Origin::Host | Rpc | Cli` 的测试/调试会话允许覆盖分流结果，并在输出快照中标记 `overridden = true` 禁止混入生产分析日志；
6. **输出**：不可变 `ResolvedAssignmentSnapshot { catalog_version, snapshot_hash, active_layers, effective_params, effective_slots, overridden }`。

> **不变式**：同一 `(catalog, diversion_id)` 在任意平台、任意运行模式下必须产出逐字节一致的 `snapshot_hash`；同层权重之和不得超过 `10_000`；任一 Parameter / Slot 在同一 Domain 内仅可绑定一个 Layer。

### 4.2 `FreezeScope` 与存档兼容性

| 级别 | 冻结时机 | 适用场景 | 外部配置热变时行为 |
|---|---|---|---|
| `boot` | 进程/引擎启动 | 渲染策略、启动加载流 | 本次运行不生效，下次启动生效 |
| `session` | 登录/进入游戏会话 | 大厅布局、商城入口 | 当前会话不变，重开会话生效 |
| `match` | 进入单局/单副本 | 战斗公式、AI、掉落、支线 | 局内绝不热切，下一局生效 |
| `save_slot` | 新建存档时刻 | 影响长期数值/经济/任务的持久化实验 | 存档头写入 `assignment_snapshot`；老存档读档按原快照执行或走 `downgrade_fn` |

- 实验组件若设为 `ephemeral`，存档序列化器自动跳过该组件；
- 若设为 `explicit_downgrade`，归档前 `pure exp archive` 强制检查主干已注册对应的迁移函数，防止删实验导致坏档。

### 4.3 显式触发曝光（`ExposureLedger`）

- 仅分桶命中**不记曝光**；
- 仅在以下两个真实触达点，在 **Phase 6 稳定点**按 `(session_id, exp_id, variant_id, layer_id)` 幂等写入 `ExposureEvent { session_id, sim_step, world_rev, exp_id, variant_id, layer_id, trigger }`：
  1. 代码首次调用强类型参数读取器（`experiment.param` / Rust `ParamView::get`）；
  2. Router 实际 `Attach` 对应 Tier 2/3 实现（`experiment.attach_feature` 或 Rust Slot 首次派发）。

---

## 5. 原生 Rust ECS 系统 + 脚本 + 资产全形态隔离

### 5.1 Rust 原生 ECS 系统实验隔离规范

为了在不引入动态链接/AOP 的前提下支持 Rust 原生玩法/物理/AI 系统实验：

1. **Cargo 依赖图单向铁律**：
   - 每个含原生 Rust 代码的实验置于 `experiments/active/<id>/rs/` 作为独立子 crate；
   - **主干 crate 绝不依赖实验 crate**；仅最外层装配二进制/壳 crate 通过可选依赖 + Cargo feature 汇总当前入选实验：
     ```toml
     # 装配层 Cargo.toml（构建期裁剪：不启用 feature 则完全不编译、不链接）
     [features]
     default = []
     exp_2026_bounty_hunt_v1 = ["dep:exp_2026_bounty_hunt_v1"]

     [dependencies]
     exp_2026_bounty_hunt_v1 = { path = "experiments/active/exp_2026_bounty_hunt_v1/rs", optional = true }
     ```
2. **显式受控调度与确定性（对齐 ADR-0005）**：
   - 实验 crate 只能实现主干公开的 `ExperimentSlotPlugin` / `PolicySlot` Trait，并将系统登记进 PureEngine 的 **Phase 4（`Simulation Step`）** 或 **Phase 5（`Propagation`）** 显式 `SystemSet`；
   - 每个实验 `SystemSet` 挂载 `.run_if(experiment_active("exp_2026_bounty_hunt_v1"))` 条件（读取冻结的 `AssignmentSnapshot`），未命中玩家该系统零执行开销；
   - 未经主干受控调度登记的实验系统会被 `pure exp check`（Rust `syn` 扫描）与 `app.info` 诊断直接标红拦截，确保不破坏单步确定性。
3. **Rust 侧读写声明一致性**：
   - 借助 `#[pure_exp_system(feature = "exp_...")]` 属性宏（或显式注册元数据）+ `syn` 静态扫描函数签名中的 `Query<(&Read, &mut Write)>`、`Res<R>`、`ResMut<R>`、`EventWriter<E>`、`EventReader<E>`，直接与 `feature.toml` 的 `[blast_radius]` 执行逐类型双向校核！
   - 对无法通过静态类型推断的泛型/动态 World 访问，要求显式标注或硬拒绝。
4. **Rust 实验归档与构建裁剪**：
   - 归档时移除装配层 `Cargo.toml` 中对应的 optional dependency 与 feature 行，将 `rs/` 迁入独立 Archive Git 仓，主仓 `cargo check` 零破坏。

### 5.2 Lua / JS / TS 脚本实验隔离规范

1. 每个实验脚本运行在**独立 VM**（复用 [scripting.md](scripting.md) §4.1 T-26）；
2. **与 ADR-0007 叠加关系**：实验脚本仍受 `project.toml` 按脚本 `grants` 标签分桶、`path_guard` 与 `[limits]` 配额约束；在此之上，引擎附加 **`FeatureAccessScope`（Fail-Closed）**——在 `EngineCtx::call_as` 中拦截实验 VM 对未在 `feature.toml` 声明的组件读写、资源读写、参数读取或事件 emit/subscribe，返回 `PERMISSION_DENIED`（`details.reason = "scope_violation"`，带声明缺失字段与修复建议）；
3. **非实验脚本零影响**：不在 `experiments/active/` 下的普通主干脚本不挂 `FeatureAccessScope`，ADR-0007 R1/R3 待决规则保持原样；
4. **`ScopeOwned` 零泄漏回收**：将既有 `ScriptOwned` 泛化为 `ScopeOwned(ScopeId)`（`ScopeId = Script(id) | Experiment(exp_id)`）。Router 在 Phase 1 / Phase 6 稳定点执行 `Detach` 时，按引用计数回收该实验创建的所有实体、`runtime:` 资产、事件订阅与 VM。

### 5.3 重度美术/场景资产隔离规范

- 实验独占资产仅允许放在 `experiments/active/<exp_id>/assets/`；
- 主干资产与其它实验严禁引用该目录（由 `pure exp check` 扫描场景/脚本/Rust 字符串与资产清单强校验）；
- 归档时将二进制资产上传外部 **CAS 对象存储**（SHA-256 寻址，自动去重），仅在 Archive Git 仓保留 `assets_cas.toml` 映射表。

---

## 6. 全链路业务解析器与复杂度治理（`pure exp flow`）

### 6.1 为可解析性而设计（Analyzable by Construction）

所有参与业务链路解析的代码必须满足 4 条静态可证规则：

1. **核心流与阶段显式锚定**：核心链路登记于 `experiments/flows.toml`；主干系统/脚本使用显式阶段标记（TS/JS：`engine.flow.stage("combat.resolve_kill", ...)`；Lua：`-- @flow_stage combat.resolve_kill`；Rust：`#[pure_exp_stage("combat.resolve_kill")]`）；
2. **强类型事件总线，严禁动态拼串**：跨 Scope 事件必须在 `catalog.toml` `[events]` 节注册；AST 扫描硬拒绝非字面量事件名（如 `emit("evt_" + x)` 或 Lua `emit("evt_" .. x)`）；
3. **禁止字符串黑盒读参数**：Tier 1 参数只能经 `pure types` 生成的强类型访问器（Rust `ParamView` / TS `params.combat.crit_multiplier` / Lua `params.combat.crit_multiplier`）读取；
4. **Manifest ↔ AST 双向一致性**：代码里实际访问的组件、资源、参数、事件与模块依赖必须与 `feature.toml` 一致——漏声明报 `Error`，冗余未用声明报 `Warning`（`pure exp check --strict` 可升为 `Error`）。

### 6.2 多语言 AST 抽取器（复用现状 + 增量引入）

| 语言 / 来源 | 解析器 | 抽取信息 | 依赖状态（相对当前工作区） |
|---|---|---|---|
| **JS / TS** | `oxc_parser` + `oxc_semantic` | `import`、`engine.flow.stage`、`emit`/`on`、`world.get/set/spawn`、强类型参数读取 | **已存在**（`pureengine_js` 已依赖 `oxc_*` 0.163） |
| **Rust ECS** | `syn` + `cargo metadata` | Crate 依赖边、`Query<Read/Write>`、`Res`/`ResMut`、`EventReader/Writer`、Slot Trait 实现、`#[pure_exp_stage]` | Phase 3 新增（仅 `pureengine_cli` 构建依赖，不入 `pure_spec`） |
| **Lua** | `full_moon`（或经评估选型的纯 Rust Lua 5.4 parser） | `require`、`@flow_stage` 注释、`emit`/`on`、`world.*`、参数读取 | Phase 3 新增（不入 `pure_spec`） |
| **Manifest** | `toml` + `serde` | `catalog.toml`、`flows.toml`、`feature.toml`、`tombstones.toml` | **已存在**（工作区已依赖 `toml` 0.9） |

### 6.3 统一超图 IR：`BusinessFlowGraph`（落于 `pure_spec::flow_graph`）

- **节点类型**：`Entry`、`Stage`、`Slot`、`FeatureVariant`、`Event`、`Component`、`Resource`、`ParameterGroup`、`MergePoint`（可交换汇合点）；每个代码衍生节点携带 `SourceAnchor { file, line, column?, symbol }`；
- **边类型**：`ExecutesNext`（阶段顺序）、`RoutesTo`（Slot → 变体）、`ReadsParam`、`ReadsData` / `WritesData`、`Emits` / `Subscribes`、`IndirectCoupling`（分析 pass 派生边）；
- **折叠策略**：默认 `--fold-params` 将 Tier 1 纯参数折叠为对应 Stage/Variant 的角标（如 `[+4 params]`），防止超大图淹没核心控制流；展开 `--expand-params` 显示逐参数读点。

### 6.4 五项核心分析算法与全链路门禁表

| 检查 / 分析项 | 算法 | 违例默认级别 |
|---|---|---|
| 单向依赖违例（主干→实验、实验 A→B、资产越界） | Rust `cargo metadata` + JS/Lua 模块引用图 | **`Error`（硬阻断）** |
| 跨层直接写冲突（同 Domain 不同 Layer 写同非可交换组件/资源） | 写集合交集检测 | **`Error`（硬阻断）** |
| 动态拼串事件名 / 未注册事件 | AST 字面量判定 + Catalog 存在性校验 | **`Error`（硬阻断）** |
| 跨实验事件环路 | Tarjan 强连通分量（SCC） | **`Error`（硬阻断）** |
| Tombstone ID/Key 复用 / TTL 超期 | 哈希表查重 + 日期比对 | **`Error`（硬阻断）** |
| Manifest ↔ AST 双向漂移 | 集合差集（漏声明 vs 冗余声明） | 漏声明 **`Error`** / 冗余 `Warning` |
| **跨层间接因果串扰**（`Layer A 写 X/发 E1 → 主干转发 → Layer B 读 X/订 E2`） | 图可达性闭包（过滤 `commutative_write` 汇合） | **`Error`（支持有时限 `[[waivers]]` 豁免）** |
| **核心链路复杂度预算超限**（活跃层数、结构分叉数、事件跳数、串扰边数） | 有界图遍历统计 vs `flows.toml` | **`Error`（支持有时限 `[[waivers]]` 豁免）** |
| **静动一致性漂移**（静态切片 vs 无头 `CausalTraceCollector`） | 边集合对称差 | 未声明的运行时边 **`Error`** / 未覆盖静态边 `Warning` |

### 6.5 `pure exp flow` 命令与多形态交付载体

| 子命令 / 载体 | 典型用法 | 输出与价值 |
|---|---|---|
| `trace` | `pure exp flow trace --from combat:enemy_killed --fold-params --format tree\|mermaid\|json` | 端到端业务链路展开，附 `file:line` 锚点 |
| `slice` | `pure exp flow slice --from flow.combat_kill_reward --player u_98123` | 代入 `ResolvedAssignmentSnapshot` 做部分求值，剪掉无关变体、替换参数实值，输出该玩家的**唯一确定性执行链** |
| `diff` | `pure exp flow diff --from flow.combat_kill_reward --a baseline --b exp_2026_bounty_hunt_v1` | PR 评论友好的 A/B 链路 Diff（仅高亮新增/替换节点、边与参数变化） |
| `impact` | `pure exp flow impact --component Inventory` / `--event combat:enemy_killed` / `--file scripts/combat.ts:48` | 传递性上游/下游影响闭包，回答“改这里会影响哪些 Layer 与实验” |
| `audit` | `pure exp flow audit --budget` | 输出间接跨层串扰路径、事件环路与各核心链路复杂度预算使用率 |
| `record` | `pure exp flow record --from flow.combat_kill_reward --player u_98123 --steps 120` | 拉起 PureEngine `no_render` 无头会话，采集真实 `CausalTraceCollector` 并输出静动漂移报告 |
| `view` | `pure exp flow view --out .pure/flow.html` | **单文件零后端离线交互式 HTML 业务链路浏览器**：内嵌压缩超图 JSON 与 `DiversionEngine` 等价 JS 投影逻辑，支持切换 `player_id` 实时重算切片、高亮间接串扰、检索节点并展示 `file:line` 与生效参数 |
| **MCP 工具** | `exp_flow_slice` / `exp_flow_diff` / `exp_flow_impact` | 只读工具，按固定 Token 预算返回高度压缩 JSON 切片，防止海量实验撑爆 Agent 上下文 |

> 安全约束：`pure exp flow view` 生成的 `.pure/flow.html` 属于本地开发构建产物（不入仓，不走脚本 `fs.write`，由 Project Control CLI 直接写入 `.pure/`）；HTML 内严禁外链 CDN 脚本，保证离线可用与确定性。

---

## 7. 能力契约（三平面严格分离）

### 7.1 Project Control Plane（`pure exp` CLI，非世界注册表）

- `pure exp new <id> --layer <layer> --slot <slot> --tier <tier> --ttl 60d [--with-rust]`
- `pure exp check [--strict]`（集成进 `pure check`）
- `pure exp flow trace | slice | diff | impact | audit | record | view`
- `pure exp verify --pairwise [--max-steps N]`（在 `no_render` 下按 Pairwise 2-wise 矩阵批量运行组合测试）
- `pure exp promote <id> --deployed-state <file> --vault <uri>`
- `pure exp archive <id> --decision <keep-treatment|discard> --reason <text> [--deployed-state <file>] --vault <uri>`
- `pure exp revive <old_id> --as <new_id> --vault <uri>`

### 7.2 Engine Data Plane & Runtime Control（注册表能力，仅规划）

| Capability | 平面 / 档位 | `danger` | 摘要 |
|---|---|---|---|
| `experiment.param` | World Data Plane / A（实验脚本仅可查 `blast_radius` 声明参数） | `ReadOnly` | 读取当前冻结快照中的参数值，并按触发点在 Phase 6 登记幂等曝光 |
| `experiment.assignment` | World Data Plane / A | `ReadOnly` | 返回当前 `snapshot_hash`、活跃 Layer 及对应变体清单 |
| `experiment.exposures` | World Data Plane / A | `ReadOnly` | 查询本会话已触发的幂等曝光账本 |
| `experiment.override` | Engine Runtime Control / C（`control_plane_only`） | `Mutating` | 无头/调试会话内覆盖分流变体（仅 `Host`/`Rpc`/`Cli`，置位 `overridden = true`） |
| `experiment.attach_feature` | Engine Runtime Control / C | `Mutating` | 在 Phase 1 / Phase 6 稳定点显式挂载指定 Feature Scope |
| `experiment.detach_feature` | Engine Runtime Control / C | `Destructive` | 在稳定点卸载指定 Feature Scope 并按 `ScopeOwned` 回收实体/资产/订阅/VM |
| `experiment.trace` | Engine Runtime Control / C | `Mutating` | 启停或导出 `CausalTraceCollector`（生产默认关闭，零热路径开销） |

> 错误码沿用现有注册表枚举（[capabilities.md](capabilities.md) §3.1），不新增碎片化错误码：越界写未声明组件或跨 Layer 未授权读取返回 `PERMISSION_DENIED`（`details.reason = "scope_violation"`）；未知实验/参数/Slot 返回 `NOT_FOUND`（附候选建议）；在模拟中途调用 attach/detach 返回 `INVALID_STATE`；清单契约错误归入 `INVALID_PARAMS`。

---

## 8. 独立 Archive Git 仓冷归档、清理与契约感知复活

```mermaid
stateDiagram-v2
    [*] --> Draft: pure exp new
    Draft --> Active: pure exp check + flow audit + Pairwise 冒烟通过
    Active --> Launching: 胜出 -> 移入 Launch Layer 释放原层流量
    Active --> Archiving: 未胜出 / TTL 超期 / 预算腾挪
    Launching --> Promoted: pure exp promote (合入主干默认 + AST 清理 + 旧实现入 Archive 仓)
    Launching --> Archiving: 全量期发现回归 -> 紧急回滚
    Archiving --> Archived: pure exp archive (推独立 Archive 仓 + 上传 CAS + 写 Tombstone + 主仓删除)
    Promoted --> [*]
    Archived --> Draft: pure exp revive --as new_id (拉回源码/CAS + 契约与链路双重漂移 Diff)
```

### 8.1 归档事务步骤（`pure exp archive`）

1. **前置校验（Fail-Closed）**：必须提供 `--decision` 与已确认的 `--deployed-state` 决议文件（防止盲信源码旧默认值，借鉴 Uber Piranha / ICSE-SEIP 2020）；若 `is_kill_switch = true` 且无 `--confirm-kill-switch`，硬拒绝；确认主干与其它活跃实验对本实验零反向引用；若 `persistent_save_policy = "explicit_downgrade"`，确认迁移函数已合入主干；
2. **生成归档元数据**：
   - `contract_fingerprint.json`：记录归档时刻所依赖 `Slot`、`Event`、`Component` Schema 哈希及 `engine_schema_version`；
   - `flow_snapshot.json`：截取该实验所在业务链路超图切片；
   - `resolution.json` 与 `postmortem.md`（含原因、线上指标快照、Owner 签名信息）；
3. **CAS 上传独占大资产**：计算 `assets/` 下全部文件 SHA-256，幂等上传至外部 `cas_store`，写入 `assets_cas.toml`；
4. **推送至独立 Archive Git 仓**：在临时工作树将源码（`rs/`、`scripts/`、`tests/`）、清单与元数据提交至独立 Archive Git 仓，创建附注标签 `archive/<year>/<exp_id>` 并推送校验远端提交成功；
5. **写入主仓 Tombstone**：仅当步骤 3–4 均成功确认后，向主仓 `experiments/tombstones.toml` 追加一行不可变记录；
6. **主仓物理删除与 AST 清理**：
   - 删除 `experiments/active/<exp_id>/`；
   - 若含 Rust crate，移除装配层 `Cargo.toml` 对应 optional dependency 与 feature 行；
   - 若为 Tier 1 残留条件分支，利用 `oxc`（TS/JS）、`syn`（Rust）与 Lua AST 工具按已确认决议值执行常量折叠与死分支删除（输出最小 Diff，人工/PR 审查后合入）；
7. **自动验收**：执行 `pure exp check && cargo check --workspace` 与相关回归测试；任一步失败回滚主仓工作区变更（不删已推送的冷归档标签，仅标重试提示）。

### 8.2 契约与链路双重感知复活（`pure exp revive`）

1. 强制要求 `--as <new_id>`，校验 `<new_id>` 不在 `tombstones.toml` 中；
2. 从独立 Archive Git 仓拉取 `archive/<year>/<old_id>` 标签内容至 `experiments/active/<new_id>/`，按 `assets_cas.toml` 从 CAS 恢复并校验 SHA-256；
3. 自动将归档时刻的 `contract_fingerprint.json` + `flow_snapshot.json` 与当前主干 `catalog.toml` + `flows.toml` 比对，生成 `revive_diff.md`（精确列出：已改名/删除的 Slot 字段、已变更的事件载荷、新出现的跨层串扰或复杂度预算缺口）；
4. 初始状态强制置为 `draft`，必须通过 `pure exp check`、`pure exp flow audit` 与 Pairwise 回归后方可切为 `active`。

---

## 9. 客户端交付与 `BundleLoader` 预留接口（v1 冻结决策）

- **v1 现行方案**：本地目录挂载 + 构建期裁剪（Rust 实验通过 Cargo feature 不编入非目标包；脚本/资产实验仅打包目标配置命中的活跃目录）。
- **`pure_spec` 预留抽象（不启用网络）**：
  ```rust
  pub struct BundleManifest {
      pub bundle_id: String,
      pub exp_id: String,
      pub layer_id: String,
      pub schema_version: u32,
      pub slot_contract_hash: String,
      pub content_sha256: String,
      pub signature: Option<String>, // v1 本地可为空；未来远程下发强制校验
  }

  pub trait BundleLoader {
      fn list_available(&self) -> Vec<BundleManifest>;
      fn load_verified(&self, manifest: &BundleManifest) -> Result<LoadedBundle, EngineError>;
  }
  ```
- **未来远程化门槛**：M6b+ 若启动远程按需下发，必须另立新 ADR 冻结传输认证、公钥验签、回滚与沙箱进程级隔离（T-29），且**仅限数据/脚本/资产 Bundle**；原生 Rust ECS 系统不承诺线上热下载执行。

---

## 10. 安全、性能与确定性不变量

1. **`pure_spec` 零 Bevy 依赖**：分流算法、超图 IR、分析算法与 `BundleLoader` 契约全在 `pure_spec`；
2. **控制/数据分层**：`pure exp` 不得绕过注册表修改运行中世界；`experiment.override/attach/detach/trace` 严格 `control_plane_only`；
3. **无静默失败**：无分流配置/归档不可达时不得静默放开实验，参数读取严格按 `catalog.toml` 的 `default` 回退并记结构化告警；
4. **生产零追踪开销**：`CausalTraceCollector` 默认关闭（单个原子布尔/Option 判定），仅在无头验证或显式调试开启；
5. **Pairwise 组合测试**：`pure exp verify --pairwise` 基于覆盖数组生成 2-wise 测试用例（如 100 个二元 Layer 仅需十余组用例覆盖全部两两叠加），在 `no_render` 模式下断言零 panic、零 `PERMISSION_DENIED{scope_violation}`、零 `QUOTA_EXCEEDED`、核心不变量稳定与静动 Trace 零未声明漂移。

---

## 11. 分阶段实施路线与反假绿验证门槛

> 按「先文档后执行」原则，以下 Phase 1–4 需在本文档与 [ADR-0008](adr/0008-scalable-ab-experiment-architecture.md) 评审确认后方可依次执行。

| 阶段 | 主要落点 | 核心产出 | 反假绿验证门槛 |
|---|---|---|---|
| **Phase 0（当前）** | `docs/adr/0008-...`、`docs/experiments.md`、`docs/tradeoffs.md`、`docs/roadmap.md`、`docs/README.md` | 架构决策、完整规格与台账同步 | 链接检查、围栏检查、状态冻结语法合规 |
| **Phase 1：契约与超图分析引擎** | `crates/pure_spec/src/experiment.rs`、`crates/pure_spec/src/flow_graph.rs` | `ExperimentCatalog`、`DiversionEngine`、`BusinessFlowGraph`、间接串扰/Tarjan 环路/预算审计、Mermaid/Tree/JSON 导出、`BundleLoader` trait | 卡方均匀性+正交性；同 Parameter 跨 Layer 必 FAIL；Tombstone 复用必 FAIL；间接串扰与事件环路必检出；切片/Diff 精确性 |
| **Phase 2：运行时隔离、曝光与 Trace** | `crates/pureengine/src/experiments.rs`、`crates/pureengine/src/caps/experiment.rs`、`ctx.rs`、`script.rs` | `ExperimentRuntime`、`ScopeOwned`、`FeatureAccessScope`、`ExposureLedger`、`CausalTraceCollector`、7 项规划能力、Rust `ExperimentSlotPlugin` | 实验越界写组件必 `PERMISSION_DENIED`；Detach 后实体与 `runtime:` 字节归零；未触达路径曝光为 0；`FreezeScope=match` 局内不撕裂；注入未声明边必触发静动漂移 FAIL |
| **Phase 3：全链路 AST、`pure exp` CLI、HTML 与独立仓归档** | `crates/pureengine_cli/src/exp_*.rs` | `oxc` + `syn` + Lua AST 双向抽取校验、`pure exp new/check/flow/verify/promote/archive/revive`、离线单文件 `.pure/flow.html`、`pure types` 实验声明、MCP 切片工具 | 主干→实验/实验互引/动态拼串事件/Manifest 漂移/超预算/Rust 未受控系统 6 类反假绿样本全 FAIL；本地 bare Archive Git 仓 + 本地 CAS 归档→主仓清空→契约变更→复活双重 Diff 闭环；12 层 Pairwise 无头验证 |
| **Phase 4：端到端混合实验示例** | `examples/ab_lab_2d_mixed/` | 含数值层 + 脚本 Riblet 层 + 原生 Rust ECS Policy Slot 层 + 独占资产的完整示例 | 完整跑通 `check` → `flow trace/slice/diff/audit/record/view` → `verify --pairwise` → `archive` → `revive` |

---

## 12. 与现有文档的同步点

- [ADR-0008](adr/0008-scalable-ab-experiment-architecture.md)：方向决策与备选对比；
- [tradeoffs.md](tradeoffs.md)：T-39（非 AOP 显式 Slot/RIBs）、T-40（Google 正交层与跨层写门禁）、T-41（覆盖 Rust ECS 系统的独立子 crate + Cargo feature 裁剪）、T-42（全链路业务解析超图与静动校核门禁）、T-43（独立 Archive Git 仓 + CAS + Tombstone 冷归档）；
- [roadmap.md](roadmap.md) & [README.md](README.md)：后续扩展指针（不改写既有已冻结 M1–M5 口径）。
