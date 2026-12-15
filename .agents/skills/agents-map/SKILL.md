---
name: agents-map
description: 为任意项目注入“四层约束倒金字塔 + 渐进式上下文地图 + 双环自进化”能力。无需用户手工运行 init/audit，Agent Harness 在正常进入项目开发、修改源文件/公开接口/跨模块契约、修复 Bug 验收测试、遭遇返工/回归/用户纠错、新增多文件或准备提交 PR 时自动感知并应用：按需读取 AGENTS.md/docs/subsystems/LESSONS.md/code-standards.md，执行反假绿验收，变更收尾用确定性 pulse 静默放行或自动同步漂移文档、沉淀错题、三振晋升永久规范、下沉 L2 守卫测试与压实 GC；也兼容显式 `/agents-map` 按需调用。
---

# agents-map —— 自主约束与自进化环境协议

通过 Skill 注入为任意代码库维护**四层约束倒金字塔**（L1 架构与目录边界 → L2 静态/AST/预算守卫 + Twin Guard → L3 反假绿验收与提交记录 → L4 渐进上下文路由）与**双时间尺度自进化闭环**（交付快环内嵌约束 + 进化慢环沉淀/三振晋升/软转硬/GC）。

**无需用户手工执行 `init` / `audit` / `sync` / `retro`**：由 Agent Harness 在真实开发途中通过统一确定性探针 `<skill-dir>/scripts/agents_map_tools.sh pulse` 自主判断阶段——**无事完全静默，低风险自演化自动落地，高风险结构改造严守提案门禁**。项目级阈值、排除项与自主权限策略（`governance.autonomy`）保存在目标仓库 `.agents-map.json`。

## 渐进加载（按需读取，禁止一次全载）

| 何时读（含 `pulse` 输出的 `read_ref`） | 文件 |
|---|---|
| 规划四层约束、评估软转硬（L2 守卫/Twin Guard）或挂载 Hook/CI 时 | [references/constraints.md](references/constraints.md) |
| 首次建档根/组/目录 `AGENTS.md` 时 | [references/templates.md](references/templates.md) |
| 首次生长 `LESSONS.md`、`docs/code-standards.md`、`docs/subsystems/`、`docs/contributors.md` 或 `.agents/setup` 时 | [references/constraint-templates.md](references/constraint-templates.md) |
| 判断纵向目录篇与横向子系统篇拆分/合并时 | [references/splitting.md](references/splitting.md) |
| 同步漂移的 `AGENTS.md` / `docs/subsystems/*.md` 或修复死链时 | [references/sync-routing.md](references/sync-routing.md) |
| 发生返工/纠错、执行三振晋升、软转硬下沉、约束 GC 或推进水位线时 | [references/evolution-loop.md](references/evolution-loop.md) |
| `pulse` 报目录扇出/错位等位置信号需要取证评估时 | [references/layout.md](references/layout.md) |
| 搬移提案获逐目录批准后执行 `git mv` 时 | [references/restructure.md](references/restructure.md) |

基础自检统一用 `<skill-dir>/scripts/check_agents_docs.sh`，感知、慢环扫描、同步路由与 CI 门禁统一用 `<skill-dir>/scripts/agents_map_tools.sh`。

## 全生命周期自主运行协议（使用途中自动触发）

### 1. 任务开始（Start —— 渐进读图，不盲目全库 grep）

进入代码开发或排障任务时，先感知目标目录已有约束入口（或执行高速路由）：

```bash
bash <skill-dir>/scripts/agents_map_tools.sh pulse --stage start --paths <target_paths> <repo>
```

- 仓库已有约束文档：按返回清单**只读**根 `AGENTS.md`、命中的目录篇与 `docs/subsystems/*.md`、以及（若存在）`LESSONS.md` 与 `docs/code-standards.md`。
- 仓库尚无 `AGENTS.md`：**不打断主任务**去铺重型文档；正常推进工作，等完成实质改动后再按 §3 顺手生长极简 Lite 根篇。

### 2. 实现与验证中（Deliver —— 交付快环内嵌纪律）

- **倒金字塔优先**：改动触及重复易错边界时，优先用 L1 清晰边界/类型封装与 L2 自动化守卫测试（含修改者必跑的 Twin Guard）消解风险，而不是只加注释或 prose。
- **反“假绿”验收**：修复 Bug 时，回退/破坏修复逻辑运行新测试确认打出真实 `FAIL`（编译错或 skip 不算数），再恢复确认全绿。
- **修一处查兄弟，不逃避门禁**：`git grep` 同类模式与调用方；不以“在 `main` 上也挂”“测试还在跑回头补上”或仅跑单个 `-run` 跳过所属包与跨包守卫测试；测试隔离真实环境与外网、退出前清理后台工作、`set -o pipefail` 并保留完整失败日志。
- **真实记录**：提交 body 或任务汇报写清实际已跑完的命令与结果，未跑项显式声明。

### 3. 变更收尾（Post-Edit / Pre-Commit —— 统一脉冲感知）

纯问答、纯单文件微调且未改契约/公开面时跳过。凡本轮涉及**公开面/跨模块契约改动、新增 ≥2 源文件、新增源码目录、首次在无地图仓库完成实质开发、或准备提交/发 PR**，执行单次高速探针：

```bash
bash <skill-dir>/scripts/agents_map_tools.sh pulse --stage post_edit --paths <changed_paths> <repo>
```
（提交/PR 前用 `--stage pre_commit`。）

- **`SILENT`（`actions == []`）**：**立即静默结束**。不读 `references/`，不改文档，不向用户汇报这次检测。
- **`AUTO`（`autonomy == auto_apply`）**：只读取该动作指定的 `read_ref`，按最小差异自动执行：
  - `bootstrap_root_map`：按 [templates.md](references/templates.md) 落地精简 Lite 根 `AGENTS.md`（嵌入自维持协议，仅写已验证的真实命令与边界）；
  - `sync_docs` / `fix_doc_errors`：同步已漂移的 `AGENTS.md` / `docs/subsystems/*.md`（纯内部重构未改契约时不机械改文）；
  - `record_lesson` / `promote_lessons` / `compact_lessons` / `run_retro`：按 [evolution-loop.md](references/evolution-loop.md) 沉淀真实证据、三振自动晋升或压实 GC；
  - 同任务作用域内的局部 L2 守卫/回归测试（`autonomy.local_guard == auto`）：随本轮补齐并通过反假绿验证。
  - 执行完跑 `bash <skill-dir>/scripts/check_agents_docs.sh <repo>` 验绿，在主回复末尾用 **1–2 行极简附报**，不喧宾夺主。
- **`PROPOSE`（`autonomy == propose`）**：**严禁擅自执行**，将带证据的简短提案附在回复末尾等用户确认：
  - `propose_restructure`（L1 代码目录搬移 `git mv`）；
  - `escalate_guard`（跨模块全局守卫改造、预算收紧）；
  - 修改 `.github/` CI 工作流、现有非指针 `CLAUDE.md`、或新增 Full 档社区策略（`docs/contributors.md`）与 `.agents/setup`。

### 4. 返工、纠错与有机进阶（Evolve —— 进化慢环）

凡本轮开发途中发生**同问题返工、revert、漏改兄弟点位、测试假绿、或用户明确纠错**，即使 `pulse` 未触发周期阈值，也按 [evolution-loop.md](references/evolution-loop.md) 实时沉淀：

- **有机生长**：首次返工/纠错自然长出 `LESSONS.md`；某类教训在 **≥3 个不同日期** 复发自然长出/晋升 `docs/code-standards.md` 并评估下沉 L2 守卫；跨 ≥3 目录的端到端状态流反复改动或出错时按需抽出 `docs/subsystems/<name>.md`；超 400 行或已被硬守卫接管时自动 GC 压实并成对保留失败回归夹具（Eval）。

## 显式触发（可选兼容）

用户仍可随时显式调用 `/agents-map [scope_dir]` 或自然语言要求全面建档、同步、体检、复盘或目录重组：
- 全仓体检/复盘/同步规划：跑 `pulse --stage periodic [--scope <dir>]`，按需结合 `sync-plan`、`audit-metrics`（只读）与 `retro-scan`；
- 兼容传统显式子参数 `init` / `sync` / `audit`（严格只读）/ `retro` / `restructure`（仅批准后执行 `git mv`）。

## 硬规则（全程适用）

- **静默优先与最小打扰**：`pulse` 无动作则 0 输出；自主更新绝不重写仍然准确的文档，不添加推测性契约，不含真实密钥。
- **反编造与反假绿**：`LESSONS.md` 每条规则必须绑定真实 commit/事故/纠错证据；修复与新增守卫测试必须验证在旧代码/违规样本上真实 `FAIL`。
- **代码搬移严格门禁**：移动代码（`git mv`）只发生在 [restructure.md](references/restructure.md) 协议下，且逐目录经用户明确批准、每簇纯移动提交并随批构建测试、失败即回滚；自主同步与体检永不擅自移动代码。
- **只读边界**：submodule / 镜像目录里的 `AGENTS.md` 永不编辑。
- **`CLAUDE.md` 共存规则**：`@AGENTS.md`（及可选 `@LESSONS.md`）视为合法精简指针；若与 `AGENTS.md` 存在实质内容冲突，仅建议退化为指针，不自动改写 `CLAUDE.md`。
