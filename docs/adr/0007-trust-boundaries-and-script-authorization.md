# ADR-0007：信任边界、默认拒绝与按脚本授权

- 状态：已接受（设计定稿，2026-12-16 架构自省冻结链 Step1；§4-6 第一阶段代码已落地并验证，R1/R2 复议项仍待决策）
- 日期：2026-12-16
- 关联：[ADR-0002](0002-single-capability-registry.md)（双平面）、[ADR-0006](0006-security-boundaries-and-extension-layers.md)（权限矩阵/路径域/配额）；T-03、T-36、T-37
- 分级：L2（破坏性契约变更：脚本默认策略收紧、授权粒度变化）
- 取代/修订：修订 ADR-0006 §1（权限矩阵默认策略与授权粒度）、ADR-0002 §1（平面术语三分）

## 背景

上一轮规格通读发现现行权限模型在设计层 fail-open：

1. **无标签默认放行**：`world.despawn`（全仓仅三个 `Destructive` 之一）、`scene.spawn`、`audio.play`、`ui.label/button`、`log.clear`、`asset.create_*` 均无权限标签而对脚本默认开放；`asset.load` 无 `fs.read`，脚本可加载未授权枚举的任意资产文件。`Danger` 与 `permission` 是两套互不映射的词汇，`External` 等级无人使用，风险分级实际失效。
2. **项目级授权冒充脚本级授权**：`grants` 是整项目标签数组，任何脚本可用任何标签，「低权脚本」概念不存在；脚本身份（语言+ID）只用于记账不用于授权，且 `eval` 来源 ID 由调用方给定的 `name` 推导可伪造。`ScriptOwned` 归属清理因此无法按脚本回收。
3. **通配自动扩张**：`"*"` 按现行规则匹配「全部可授予标签」，且新增标签自动并入 `permission::ALL`——未来新增 `net`/`process` 将被所有存量 `"*"` 项目静默获得。
4. **信任边界未声明**：Host/Rpc/Cli 完全不查权限，MCP `eval` 以 Rpc 来源无门禁执行任意代码，全文从未声明 stdio RPC/MCP 客户端的信任模型；`path_guard` 成唯一防线。
5. **术语重叠**：「控制面」一词同时指 Project Control Plane、Engine Runtime Control（`script.*`/`operation.*`）、控制旁路（Phase 1 即时诊断），三者对象与信任域不同，归属判定必然分叉。

## 决策（已接受）

### 1. v1 威胁模型（显式冻结）

v1 脚本为「半可信」代码：项目内脚本可信但可能写错，第三方/共享脚本按不可信对待。协作式超时与内存上限是 UX 保护而非安全保证（T-29）；安全保证只来自本 ADR 的准入、路径域与配额三道引擎侧门禁。未来若引入不可信脚本分发，必须升级进程级隔离（T-29 推翻信号），不得以加大 hook 频率代替。

### 2. 三平面术语（取代含混的「控制面」单称）

| 术语 | 对象 | 信任域 | 示例 |
|---|---|---|---|
| Project Control | 磁盘项目与引擎进程 | 本地操作者（见 §3） | `pure init/check/test/types/run`、MCP 会话启停 |
| Engine Runtime Control | 运行时控制能力（仍经注册表） | 可信 Origin 独占或需标签 | `script.load/unload/reload/eval/clear_errors`（`ControlPlaneOnly`）、`operation.cancel` 他人操作 |
| World Data Plane | 运行中世界 | 按 §4 矩阵 | `world.*`、`asset.*`、查询类能力 |

「控制旁路」仅指 Phase 1 即时执行的只读诊断通路（`system.ping` 等），不再称控制面。

### 3. Origin 与信任边界

- `Host`：引擎进程内代码（宿主装配、帧内系统），可信，不查脚本标签；
- `Cli`：本地操作者发起的 `pure call/run/eval`，可信，不查脚本标签（其自身 CLI 参数解析与退出码契约见 Step5）；
- `Rpc`：本地 stdio JSON-RPC 与 MCP 客户端，可信边界 = **本机同用户进程**。v1 只走 stdio，禁止监听非环回地址；未来若开放网络传输，必须先补令牌认证设计（新 ADR），不得直接沿用 Rpc 无门禁语义；
- `Script { language, script_id }`：按 §4 准入；`script_id` 为项目相对路径（统一 `/`），由加载器签发，**不得**由 `eval` 的 `name` 参数冒充——`eval` 来源固定为 `eval:<language>` 并在调用层强制，不接受调用方自填 ID；
- MCP `eval`/`call` 工具以 Rpc 来源执行，等于把信任边界延伸到 MCP 客户端进程；文档与工具描述必须明示此暴露面，专工具不得绕过注册表另设语义。

### 4. 默认拒绝与逐能力矩阵（唯一推导源）

原则：新增 Mutating 能力忘记贴标签不再默认对脚本开放。准入分三档，由注册表 `danger` + `permission` 双字段唯一推导，禁止逐能力手工例外而不入表：

| 档 | 条件 | 脚本准入 |
|---|---|---|
| A 免标签开放 | `ReadOnly` 且无路径域写、无新分配面 | 默认允许 |
| B 标签准入 | `Mutating`/`Destructive`/`External`，或带新分配面（资产创建、场景生成、播放） | 须在 `permission` 显式贴标签并经 §5 授权；未贴标签的注册在契约测试中失败 |
| C 控制面独占 | `control_plane_only=true` | 仅 `Host/Rpc/Cli`；`Origin::Script` 一律 `PERMISSION_DENIED` |

现行矩阵补全（目标态，代码对齐随 followup 第一阶段）：

| 能力 | 档 | 标签/说明 |
|---|---|---|
| `world.despawn` | B | `world.admin`（`Destructive`，不再免检） |
| `world.clear`、`world.set_resource`、`scene.restore` | B | `world.admin`（ADR-0006 既有） |
| `world.spawn/set/remove/reparent` | B | 须贴标签：建议 `world.write`？—— **冻结为免标签 B′**：仅限操作自身归属实体（见下「归属」），操作他人 `ScriptOwned` 实体需 `world.admin`；无归属体系落地前按 Mutating+标签过渡（见过渡条款） |
| `scene.spawn` | B | `fs.read`（加载任意场景文件进世界，与 `asset.load` 同级），且计入配额 |
| `asset.load` | B | `fs.read`（与 `asset.files`、文件类 `asset.inspect` 同级） |
| `asset.create_*` | B | 免标签但计入 `[limits]` 字节配额（分配面由配额约束，不再靠标签）；超限拒绝码见 Step2 |
| `audio.play/stop/pause/resume/set_volume` | B | 须贴标签 `audio.write`（新增标签）或免标签计配额——**冻结为 `audio.write`** |
| `ui.label/button` | B | 免标签（自有实体创建），`ui.click` 归 `input.inject`（既有） |
| `log.clear` | B | `engine.control`（销毁诊断痕迹属全局影响） |
| `time.set_*`、`render.set_*`、`app.pause/resume/step/set_window` | B | `engine.control`（ADR-0006 既有；`app.step` 的配额与超时见 ADR-0005） |
| `app.quit` | B | `engine.control` + `Destructive` |
| `app.screenshot`、`scene.save` | B | `fs.write`（既有，受输出域约束） |
| `input.key/mouse_*/release_all` | B | `input.inject`（既有） |
| `operation.status` | A | 只读；**仅可查自身发起的 op**，查他人/控制面操作须 `engine.control` |
| `operation.cancel` | B 分级 | 取消自身 op 免标签；取消他人/控制面 op 须 `engine.control`（消解 Step 前的旁路归属矛盾） |
| `script.load/unload/reload/eval/clear_errors` | C | 控制面独占（既有） |
| 其余 `ReadOnly` 查询类 | A | 免标签 |

> 「归属」前置：`ScriptOwned(script_id)` 标记（followup 第三阶段）落地前，B′ 类能力的操作范围收敛为「仅 <script:spawn 的实体」无法判定时，一律要求对应管理标签；落地后按标记放行自有、拦截他人。契约测试以本表为全量清单逐能力断言（无空洞、无未标注）。

`danger` 与 `permission` 的映射复核义务：`Destructive/External` 必须有标签或 `control_plane_only`；`Mutating` 必须在表内有档位；`ReadOnly` 若写文件或新增分配面即升档。`External` 当前无人使用属实，但映射义务保证新增 External 能力不会免检上线。

### 5. 按脚本授权（per-script grants）

- `project.toml` 新增按脚本分桶（与现有整项目 `grants` 并存，语义为「默认桶」）：

```toml
[permissions]
grants = []                      # 默认桶（未单独列出的脚本）

[permissions.scripts."scripts/main.lua"]
grants = ["fs.write"]
```

- 判定：脚本来源先查脚本分桶，命中则以该桶为准（替换而非叠加，避免低权脚本借默认桶提权）；未命中用默认桶。多入口/模块脚本以入口脚本 ID 为桶键，依赖模块不单独授权。
- `ScriptOwned` 回收按脚本 ID 执行，与授权桶 ID 同源，杜绝「甲脚本授权、乙脚本回收」错位。

### 6. 通配 `"*"` 快照语义

`"*"` 展开为**冻结的 v1 标签集合快照** = `{fs.read, fs.write, engine.control, world.admin, input.inject, audio.write}`（现行有效六标签），**不含**预留 `net`/`process`，且新增标签默认不被存量 `"*"` 项目获得。`"*"` 不得突破：控制面独占（C 档）、路径域黑名单、配额上限——三者与标签正交。

### 7. 标签计数口径（全仓唯一表述）

现行有效标签 **6 个**：`fs.read`、`fs.write`、`engine.control`、`world.admin`、`input.inject`、`audio.write`。预留标签 **2 个**：`net`、`process`（v1 无实现能力，`pure check` 对其只警告不授予语义）。全文「六标签」指现行有效六个；`permission::ALL` = 现行六个 + 预留两个，须与本表同步。

## 后果

- 收益：默认拒绝消灭「忘贴标签即免检」类别；per-script 分桶使最小授权可表达；`*` 快照防静默扩张；三平面术语消除归属分叉；信任边界明示后 MCP/RPC 暴露面可审计。
- 代价（L2）：依赖现行免检的部分模板/示例脚本须在 `project.toml` 补标签（如需 `world.admin`/`fs.read`/`audio.write`）；`asset.load` 增加 `fs.read` 要求。迁移期提供 `pure check` 的按脚本缺标签诊断（指出脚本 ID 与所需标签），`"*"` 存量项目行为对现行六标签不变。
- 过渡条款：本 ADR 生效（代码对齐）前，现行基线仍为 ADR-0006 矩阵；两套矩阵并存期间一律标注 `[目标态→ADR-0007]`，不得以新表冒充已强制。

## 备选

1. 维持默认放行、仅补齐漏标：治标，下一个新能力仍可能免检——否决。
2. 细粒度 ACL（到路径/字段/主机策略）：能力最强但配置与误配成本远超 v1 需求（T-36 已论证）——否决，per-script 分桶已足够表达「谁能做什么类别」。
3. 把 Rpc/Cli 也纳入标签检查：破坏本地操作者心智且无威胁模型支撑——否决，以信任边界声明替代。

## 演进与推翻信号

- 出现「同一标签既需放行少数脚本又需拦截其余」的真实场景 → 在分桶之上加细粒度策略（L2）；
- 脚本来源变为不可信第三方分发 → 进程级隔离（T-29），本 ADR 的协作式限制不再构成安全边界；
- 网络传输立项 → 新 ADR 冻结认证与 Origin 映射，Rpc 无门禁语义自动失效。

## 复议记录（2026-12-16 第二轮架构自省）

> 以下三项按 [evolution.md](../evolution.md) §4 模板登记。**已决议（2026-12-24）**：R1 采纳「归属只用于回收」——`world.spawn/set/remove/reparent` 保持默认免标签、不判归属，`ScriptOwned` 仅用于卸载/重载回收与配额归属（原 B′ 归属授权拒绝条款不再启用）；R2 暂维持现状（`pure check` 输出授权清单，暂不增加首次运行确认弹窗）。下文历史论证保留备查。

### R1 B′ 归属授权条款的适用范围

1. **指向决策**：§4 矩阵中 `world.spawn/set/remove/reparent` 的 B′ 条款及其下方的「归属」注释；T-36。
2. **新事实**：
   - Agent 经 RPC、`scene.restore` 或 `scene.spawn` 创建的实体没有 `ScriptOwned` 归属。按「无法判定时一律要求对应管理标签」，默认授权（`grants = []`）的脚本不能修改这些实体。
   - T-26 规定脚本之间只能通过世界状态、事件与 Capability 通信。B′ 禁止低权脚本写其他脚本创建的实体，等于关闭了脚本之间唯一的数据通道。
   - B′ 是免标签的 `Mutating` 能力，与同节 B 档「未贴标签的注册在契约测试中失败」相互矛盾。
   - 过渡条款要求「归属体系落地前按 Mutating+标签过渡」，但矩阵里不存在对应的标签；归属体系排在 followup 第三阶段，权限收紧排在第一阶段。
3. **被证伪的假设**：「运行中的实体通常可以判定归属，且归属等于写授权范围」。在默认工作流（Agent 或场景文件搭建世界、脚本驱动世界）中，多数实体并非由当前脚本创建。
4. **备选对比**：

   | 方案 | 做法 | 代价 |
   |---|---|---|
   | 维持 B′（现状） | 归属即写授权范围 | 主工作流必须普遍授予 `world.admin`，按脚本分桶失去意义 |
   | 归属只用于回收（建议） | `ScriptOwned` 只服务热重载回收与配额归属；`world.spawn/set/remove/reparent` 对 agent 视图内的全部实体免标签开放 | 脚本可以改写其他脚本的数据，依靠 T-26 的 VM 隔离与错误折叠控制影响面 |
   | 新增 `world.write` 标签 | 世界写整体归入 B 档 | 每个玩法脚本都必须授权，模板不再是 `grants = []` |

5. **最小实验**：在 2D Lua 与 2D TS 示例中各补一个双脚本场景——脚本 a 在 `init` 创建实体，脚本 b 在 `update` 中修改它的 `Transform`，再经 RPC `world.spawn` 创建一个实体交给 b 修改；均以 `grants = []` 运行。现行条款预期 `PERMISSION_DENIED`，建议方案预期通过。实验以半天为限。
6. **影响面**：`world.spawn/set/remove/reparent/despawn` 的权限元数据与契约测试清单、[project-format.md](../project-format.md) §3.3、[capabilities.md](../capabilities.md) §6、示例的 `project.toml`。
7. **回滚**：只涉及权限元数据与文档，无数据迁移；恢复 B′ 只需把上述能力的判定改回按归属。

### R2 项目授权确认

1. **指向决策**：§3 信任边界。
2. **新事实**：`grants` 的来源是 `project.toml`，而能写脚本的主体同样能改写它。ADR-0001 至 ADR-0007 都没有定义「运行一个项目」这一步的确认点，用户运行他人提供的项目时没有机会看到并同意授权。
3. **被证伪的假设**：「项目配置的编写者比项目内的脚本更可信」。对 Agent 生成的项目，两者是同一主体；权限标签因此只界定单个脚本的权限范围，不能防御恶意项目的作者。
4. **备选对比**：
   - 不处理（现状）：依赖用户自行查看 `project.toml`。
   - 首次运行确认（建议）：`grants` 非空且与已确认记录不一致时，交互环境请求确认，非交互环境要求显式 `--trust-grants`，确认记录写入 `.pure/`。
   - 一律禁止带授权的项目：不可行，正常项目也需要 `fs.read` 或 `fs.write`。
5. **最小实验**：先让 `pure check` 输出各脚本的授权清单，收集一个里程碑的使用反馈，再决定是否增加确认步骤。
6. **影响面**：`pure run`、`pure mcp`、`pure test` 的启动路径与退出码；project-format §3.3；[cli-and-mcp.md](../cli-and-mcp.md) §8。
7. **回滚**：确认步骤只增加启动期检查，去掉开关即回到现状。

### R3 过渡期规则

R1 确认之前，第一阶段做权限对齐时，`world.spawn/set/remove/reparent` 暂按「免标签、不判归属」实现，并在契约测试中登记为「待 R1 确认」的已知项；不得以引用一个不存在的标签作为过渡规则。
