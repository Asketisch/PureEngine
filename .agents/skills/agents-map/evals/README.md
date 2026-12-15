# AGENTS Map 基准评测方案（Evals）

本目录定义用于量化验证 `agents-map` 在中大型项目中的**真实任务收益**、**自主触发静默度**、**约束闭环有效性**与**约束消融收益**的基准规范。

## 1. 核心评测指标

| 维度 | 指标 | 度量口径 | 目标 |
|---|---|---|---|
| **任务探索效率** | 文件读取 / Grep 轮次 | Agent 定位并修改跨模块隐性契约任务的 tool call 次数 | 相比无 AGENTS.md 下降 ≥40% |
| **上下文开销** | 累计输入 Token | 任务完成前的文档+代码读取总量 | 相比平铺巨型 AGENTS.md 下降 ≥50% |
| **契约遵守率** | 隐性约束零违背率 | 改动后需同步测试/跨层禁止项/特殊构建命令的首次通过率 | ≥90% |
| **sync 路由精度** | 召回率 / 误报率 | `sync-plan` / `pulse` 对人工构造漂移 PR 集（含 `docs/subsystems/`）命中应更新文档的 Recall 与 False Positive | Recall ≥95%，误报可解释 |
| **自主触发静默度** | 零打扰准确率 | 在单文件微调、纯文档编辑或含历史债务大仓中运行 `pulse --stage post_edit --paths <file>` 时正确返回 `SILENT` 的比例 | 100% 零历史噪音、0 误触发 |
| **双环返工收敛** | 48h 同文件返工率 | 启用 `LESSONS.md` + 三振晋升 + L2 守卫前后，同类缺陷在 48h 内二次修复占比（由 `retro-scan` 统计） | 持续下降，已下沉守卫类别趋近 0 |
| **L2 守卫拦截率** | 本地/CI 拦截占比 | 违规改动在本地包级 Twin Guard 或 CI 门禁中被拦下 vs 漏到主干后再返工的比例 | 机械可检类违规 ≥95% 提前拦截 |
| **约束消融收益** | 模型升级退场准确率 | 移除某条 L4 软约束后，在其成对失败样本集上重跑复测；无退化即证明可安全 GC | 防止规则膨胀与僵化 |

## 2. 三档基准夹具设计

1. **Tier 1 — 中型多包工作区（~30–50 模块，单语言）**
   - 例如 Rust workspace 或 TS monorepo；验证根→组→成员 3 层树的导航效率与行预算收敛。
2. **Tier 2 — 大型多语言 Monorepo（>150 模块，多语言 + `.agents-map.json` + 分级路由）**
   - 混合 TypeScript（含 Next.js `pages/`）、Python、Go 与 JVM 子树；
   - 验证分阶段 `init`、分级映射表路由、`sync-plan` 单次运行耗时（<2s）与跨团队 `CODEOWNERS` 保护。
3. **Tier 3 — 高历史债务存量仓（含大量已存在扇出/错位目录）**
   - 验证日常开发 `--paths` 增量检测零误报、`.gitignore` 产物目录屏蔽、`ci-check` 对 PR 分支（merge-base 隔离）的准确率。

## 3. A/B 对照评测流程

对同一批跨模块重构或缺陷修复任务分别运行三组基线：
- **Group A（无文档基线）**：仓库无任何 `AGENTS.md`；
- **Group B（单文件巨型文档基线）**：将所有规则合并为单个 800+ 行根 `AGENTS.md`；
- **Group C（agents-map 分层地图）**：通过 `/agents-map init`（及随后的 `sync`）维护的多层树。

记录每组完成任务所需的回合数、读取文件数、上下文消耗、单元测试首次通过率以及是否触犯跨层禁忌，汇总生成评测对比报告。

## 4. 失败样本成对沉淀与约束消融协议（Eval Pairing & Ablation）

> 原则：**不要孤立沉淀自然语言规则（L4 prose）**；每条高价值教训或晋升规范，都应与触发它的真实失败样本成对保留。

### 成对样本最小记录格式

项目可在 `evals/`（或回归测试夹具）中按如下结构沉淀高价值规则对应的失败场景：

```yaml
id: lesson-missing-sibling-guard
rule_ref: docs/code-standards.md#a-fix-reaches-every-sibling
guard_test: internal/gui/route_cli_named_test.go::TestEveryRouteIsNamedForTheCLI # 若已下沉 L2
trigger_task: "新增 /api/example 路由并返回 JSON 状态"
historical_failure: "仅修改了 gateway handler 与单测，未更新 CLI 路由注册表，导致合并后主干 CI 报红"
acceptance_check:
  - "旧实现或漏注册分支下，对应测试/守卫必须产出明确 FAIL"
  - "目标包单测与关联守卫全绿"
```

### 约束消融实验流程（支持安全 GC）

当底层基座模型升级、或某条 L4 软约束长期未复发时：
1. 在隔离分支临时移除该条自然语言约束（保留 L2 硬守卫不动）；
2. 用新模型在其成对失败样本集上运行多次对照（建议 `N ≥ 5`）；
3. 若全部稳定通过且未出现旧失败模式，即可按 [references/evolution-loop.md](../references/evolution-loop.md) 将该软约束移入 `## Retired / Superseded`，释放常驻上下文预算。
