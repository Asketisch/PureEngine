# 进化慢环与自主演进协议（错题沉淀 → 三振晋升 → 软转硬 → GC & Eval）

定位：当 `pulse` 输出 `record_lesson`、`promote_lessons`、`compact_lessons`、`run_retro` 或 `escalate_guard`，或者开发途中发生返工、revert、用户明确纠错、以及用户显式要求复盘时，按需阅读本篇。

核心目标：**把交付快环中每一次真实失误转化为更严密的确定性约束，同时通过 GC 与消融评测防止规则库膨胀与僵化。**

---

## 1. 双触发路径（实时微演进 + 周期慢环）

| 触发场景 | 怎么发生 | 第一步动作 |
|---|---|---|
| **实时微演进（In-Band）** | 本轮开发刚经历同问题返工、revert、漏改兄弟点位、测试假绿被抓、或用户明确纠错 | 直接基于本轮真实事实（diff / 报错 / 用户纠正）走 §2–§4；无需扫全仓历史 |
| **批量慢环（Watermark / Periodic）** | `pulse` 检出水位线滞后超 `retro_commit_interval`、存在 `Seen ≥ 3×` 待晋升、或 `LESSONS.md` 膨胀；或定时/人工触发 | 先跑确定性扫描器：<br>`bash <skill-dir>/scripts/agents_map_tools.sh retro-scan [--since ...] [--scope ...] <repo>` |

## 2. 根因归类与错题沉淀（归纳，不拍脑袋）

1. **必须核查真实证据**：对 `retro-scan` 筛出的 `revert_commits`、`rapid_rework_clusters`、`bypass_or_excuse_signals`、`large_commits_without_record` 与 `ci_or_guard_followups`，用 `git show --stat` / `git show` 核对真实 diff 与原因；**严禁仅凭提交标题猜测，严禁在没有真实事故证据时编造教训**。
2. **按“失败类别”归并，不记流水账**：
   - 问清楚“哪一类系统性盲区导致了返工”：例如“只修上报点位漏修兄弟分支”“修改共享 helper 波及其他 vendor”“只跑 `-run` 绕过跨包守卫”“把读文件失败当空列表”“测试假绿未在旧码验证 `FAIL`”。
   - 真正一次性偶发笔误、无通用防范价值的噪音直接丢弃，不污染 `LESSONS.md`。
3. **去重叠加 `Seen N× (日期)`**：
   - 先查现有 `LESSONS.md`（若尚不存在，按 [constraint-templates.md](constraint-templates.md) 模板 E 自动创建，并挂载到根 `AGENTS.md` 导航表）。
   - **同类已存在**：不新开重复条目，在原条目下追加本次事故证据（commit sha / issue / 日期），并把 `Seen N× (日期列表)` 按**不同日期**去重累加。
   - **新失败类别**：按「**加粗可执行规则** + 事故证据（commit/issue）+ 具体防呆/验证动作 + `Seen 1× (YYYY-MM-DD)`」写入对应分类节。

## 3. 三振晋升（`Seen ≥ 3×` 不同日期 → `docs/code-standards.md`）

只要活跃区某条教训在 **≥ `promotion_threshold`（默认 3）个不同日期** 复发（`retro-scan` 列出在 `promotion_candidates`）：

1. **提炼永久规则**：将其从具体案例抽离成清晰、无歧义的永久验收/编码/测试规范，写入 `docs/code-standards.md` 对应章节（若仓库尚无 `docs/code-standards.md`，按 [constraint-templates.md](constraint-templates.md) 模板 F 自然创建并链接到根 `AGENTS.md`）。
2. **原条目归档瘦身**：将 `LESSONS.md` 中该条目收拢为 `## Moved to the code standards` 下的一行精简索引（保留规则名、复发日期与关键 commit/守卫测试名），释放活跃区上下文。
3. **不丢历史细节**：若原条目包含有价值的踩坑细节且未完全覆盖进规范，保留关键 commit sha 供后续 `git show` 回溯。

## 4. 约束升维：软约束（L4）→ 硬约束（L2 / L1）

每条新晋升规范、或任何 `Seen ≥ 2×` 且具机械特征的违规，**必须做一次倒金字塔下沉评估**（详见 [constraints.md](constraints.md) §1–§2）：

1. **L1 判断**：能否用类型系统、唯一包装入口或目录边界让违规根本写不出来？
2. **L2 判断（首选下沉目标）**：能否写一个快速确定的守卫测试（AST/源码扫描、反射全覆盖、体积/分配预算、UI 几何或无浏览器源码检查）？
   - **必须设计 Twin Guard**：确认该守卫会运行在修改者日常必跑的测试包或公共 harness（`TestMain` / `conftest.py` / setup）里，避免只跑局部测试时绕过；
   - **必须加 Sanity Floor**：源码扫描类守卫须断言匹配目标数 ≥ 下限，防止正则漂移后静默匹配 0 项假绿；
   - **必须做反假绿自证**：手工造一条违规样本验证守卫确实报 `FAIL`，再恢复跑绿。
3. **自主执行权限边界（遵循 `.agents-map.json` 的 `governance.autonomy`）**：
   - **同任务作用域内的局部守卫 / 回归测试**（`autonomy.local_guard == "auto"`）：本轮即可直接补齐并验证通过；
   - **跨模块全局守卫 / 修改构建预算 / 改动 CI `.github/`**（`autonomy.global_guard == "propose"` 默认）：仅输出带目标文件、断言逻辑、Twin Guard 落点与反假绿步骤的清晰提案，待用户批准后落地（若项目配置为 `"auto"` 且工作树干净则可直接落地并随批跑全量测试）。

## 5. 约束 GC（降级 / 压实）与 Eval 成对沉淀

防止规则系统只增不减、拖垮上下文或随模型演进僵化（补齐单向升维的短板）：

### A. 约束 GC 与压实触发条件

| 信号 | 动作 |
|---|---|
| `LESSONS.md` 超过 `lessons_max_lines`（默认 400 行） | 将已完成吸收的旧周期流水日志压实为一行一句要点，并在开头标注历史快照锚点（如 `Full log: git show <sha>:LESSONS.md`） |
| 某条软规则已成功下沉为 L2 自动化守卫，且连续多周期零人工绕过 | 在 `LESSONS.md` / `docs/code-standards.md` 中将其精简为“由 `<GuardTestName>` 强制守护”的一行指针，移出长段散文说明 |
| 对应模块/旧特性已删除，或经消融实验证明新基座模型在无该软约束时仍稳定通过 | 移入 `## Retired / Superseded`（注明日期与原因），后续周期可直接清理 |

### B. Eval 成对沉淀（不要孤立沉淀自然语言规则）

每当向 `LESSONS.md` 写入高价值规则或向 `docs/code-standards.md` 晋升规范时，**成对保留可回放的失败样本**：
- **代码可测类**：优先固化为仓库内的回归单测或 L2 守卫测试（最强的活体 Eval）；
- **行为/流程/难以单测类**：在规则条目或项目 `evals/` 中用 2–3 行记录「触发输入/场景 + 历史失败特征 + 期望验收信号」（格式见 [evals/README.md](../evals/README.md)），便于未来切换或升级基座模型时做**约束消融实验**（拿掉该软约束重跑失败样本集，若全部稳定通过即可安全 GC 释放上下文）。

## 6. 水位线推进与收敛自检

1. 完成批量复盘扫描范围的处理后，将 `LESSONS.md` 顶部注释推进至 `retro-scan` 输出的 `recommended_watermark`：
   ```markdown
   <!-- reviewed-through: <short-sha> (<YYYY-MM-DD HH:MM +0800>) -->
   ```
   （若仅为本轮实时单条纠错、未扫描此前遗留历史，**不要**跳推旧水位线，以免漏掉中间提交。）
2. 运行基础自检确认全图与约束文档无死链、格式正确：
   ```bash
   bash <skill-dir>/scripts/check_agents_docs.sh <repo>
   ```
3. 若本轮属于后台自主触发，在任务回复末尾用 **1–2 行极简附报**说明“沉淀/晋升/压实了哪条规则（或提出哪项 L2 守卫提案）”，绝不喧宾夺主。
