<p align="center">
  <b>中文</b> · <a href="README.en.md">English</a>
</p>

# AGENTS Map —— 自主约束与自进化 Agent 环境 Skill

AGENTS Map 是一个面向任意 Agent Harness（Claude Code、Codex、Antigravity、Cursor、OpenCode 等）的**注入式约束与自进化 Skill**。

它不仅为项目维护「分层渐进式上下文地图（`AGENTS.md` + `docs/subsystems/`）」，更将 **Agent Environment Engineering（四层约束倒金字塔 + 双时间尺度自参考反馈闭环）** 落实到日常开发全流程：**安装后无需用户反复手工敲 `init` / `audit` / `sync` / `retro`**——Agent 在真实使用途中通过确定性探针 `pulse` 自动感知项目状态、静默放行无漂移改动、自动同步契约文档、在踩坑与返工时自动沉淀 `LESSONS.md`、满三次不同日期自动晋升 `docs/code-standards.md`、推动可机检规则下沉为 L2 守卫测试，并在超限时自动压实 GC。

## 为什么是“注入式自主演进”

- **不靠人记命令**：传统文档工具或手动 `/audit` 一旦人忘了跑，地图就会腐烂、同样错误反复踩坑。AGENTS Map 通过 `SKILL.md` 生命周期注入 + 目标仓库根 `AGENTS.md` 自维持协议，把约束与迭代直接嵌入真实交付过程。
- **静默优先、零打扰**：日常单文件微调或纯问答时，`pulse` 毫秒级判定 `SILENT` 直接结束，不读重文档、不改文件、不输出废话。
- **事件驱动有机进阶（Lite → Standard → Full）**：不为小仓库提前铺满重型文档，而是随真实工作信号自然长出根篇、`LESSONS.md`、`docs/code-standards.md`、`docs/subsystems/`、L2 守卫测试以及面向开源项目的 `docs/contributors.md` 与 `.agents/setup`。

## 四层约束倒金字塔 × 双环自进化

1. **L1 架构与目录边界（消除错误）**：单一入口封装、类型边界与目录承载细分（[references/layout.md](references/layout.md) / [references/restructure.md](references/restructure.md)）。
2. **L2 静态与架构守卫（错误发生前拦截）**：AST/源码扫描、反射全覆盖、体积/分配预算、UI 几何断言，搭配放进修改者必跑测试包的 **Twin Guard** 与防空匹配 **Sanity Floor**（[references/constraints.md](references/constraints.md)）。
3. **L3 运行时验收与门禁（错误暴露与拦截）**：**反“假绿”验收**（回退/破坏修复逻辑确认新测试真实 `FAIL` 再恢复变绿）、封死“main 上也挂 / 只跑单个 `-run` / 测试还在跑回头补”等逃避借口、沙箱隔离与完整日志留档、提交体验证记录，以及开源项目按需启用的零信任外部 PR 防危害检查。
4. **L4 渐进式上下文路由（按需披露）**：纵向目录树 `AGENTS.md`（+ `CLAUDE.md` 双指针兼容 `@AGENTS.md` / `@LESSONS.md`）、横向跨包子系统契约 `docs/subsystems/`、永久规范 `docs/code-standards.md` 与活体错题本 `LESSONS.md`。

**双环运转**：
- **交付快环**：任务开始按 `pulse --stage start` 精准读图 → 编码中遵守反假绿与守卫纪律 → 收尾跑 `pulse --stage post_edit` 自动同步漂移文档或顺手补齐局部守卫测试。
- **进化慢环**：发生返工/revert/用户纠错，或 `pulse` 检出水位线滞后、待晋升 `Seen ≥ 3×`、`LESSONS.md` 膨胀时，自动按 [references/evolution-loop.md](references/evolution-loop.md) 沉淀证据、三振晋升永久规范、评估软转硬下沉、执行约束 GC 压实并成对保留失败样本（Eval）。

## 快速开始

自检与确定性工具链仅依赖 Bash 和 Python 3 标准库（零第三方依赖）。

推荐通过 [skills CLI](https://skills.sh) 安装：

```bash
npx skills add https://github.com/asketisch/agents-map-skill --skill agents-map
```

或手动克隆到对应 Agent 工具的 skills 目录（以 Claude Code 为例）：

```bash
git clone https://github.com/Asketisch/agents-map-skill ~/.claude/skills/agents-map
```

**安装后即可直接正常开发**，无需先跑初始化命令——Agent 在任务启动、实质变更收尾与踩坑返工时会自动通过 `pulse` 介入。若需要手动触发一次全仓体检、复盘或指定子目录同步，仍完全兼容显式调用：

```text
/agents-map [scope_dir]
```

（传统子意图 `init` / `sync` / `audit` / `retro` / `restructure` 亦全部向后兼容。）

## 自主权限边界（默认安全策略）

| 级别 | 默认行为 | 覆盖动作 |
|---|---|---|
| **静默（`silent`）** | 不读参考文档、不改文件、不汇报 | 纯问答、无契约/结构/慢环信号的微调 |
| **自动执行（`auto_apply`）** | 随任务自动落地，验绿后在回复末尾 1–2 行极简附报 | 首次实质任务落精简 Lite 根篇、同步漂移的 `AGENTS.md` / `docs/subsystems/*.md`、基于真实证据沉淀 `LESSONS.md`、`Seen ≥ 3×` 自动晋升 `docs/code-standards.md`、超限 GC 压实、本轮任务域内的局部 L2 回归/守卫测试 |
| **门禁提案（`propose`）** | 仅产出带证据的提案，经用户批准后才执行 | **L1 代码目录搬移（`git mv`）**、跨模块全局守卫改造与预算收紧、修改 `.github/` CI 工作流或非指针 `CLAUDE.md`、制定 `docs/contributors.md` 社区策略 |

所有权限与阈值均可在目标仓库 `.agents-map.json` 中自定义。

## 项目工程配置、Harness 挂载与 CI 门禁

在目标仓库根放置可选 `.agents-map.json`，持久化例外目录、拆分阈值与自主治理策略：

```json
{
  "exclude_dirs": ["generated", "third_party"],
  "structure_exclude_dirs": ["pages", "icons"],
  "ignore_structure_paths": ["src/legacy/flat_handlers"],
  "ignore_stale_paths": ["docs/generated/*"],
  "thresholds": {
    "root_max_lines": 200,
    "doc_max_lines": 130,
    "min_sources": 20,
    "root_max_sources": 10,
    "max_child_dirs": 15
  },
  "governance": {
    "lessons_file": "LESSONS.md",
    "standards_file": "docs/code-standards.md",
    "subsystems_dir": "docs/subsystems",
    "contributors_file": "docs/contributors.md",
    "promotion_threshold": 3,
    "lessons_max_lines": 400,
    "rework_window_hours": 48,
    "large_commit_lines": 300,
    "retro_commit_interval": 20,
    "autonomy": {
      "doc_sync": "auto",
      "lessons_evolution": "auto",
      "local_guard": "auto",
      "global_guard": "propose",
      "restructure": "propose"
    }
  }
}
```

除纯 Skill 注入外，还可按需将确定性工具挂载到 Harness Hook、Git `pre-push`、CI 或定时慢环（详见 [references/constraints.md](references/constraints.md) §5）：

```yaml
# PR / CI 零 LLM 门禁（同时校验 AGENTS.md 与 docs/subsystems/ 源链接漂移）
- name: Check AGENTS map & subsystem drift
  run: |
    bash path/to/agents-map/scripts/agents_map_tools.sh ci-check \
      --base origin/main --format github .
```

## 文档与工具清单

| 文档 / 脚本 | 内容 |
|---|---|
| [SKILL.md](SKILL.md) | Skill 主协议：无命令全生命周期自主注入流程、自主权限分级与渐进加载路由 |
| [references/constraints.md](references/constraints.md) | 四层约束倒金字塔、多语言 L2 守卫/Twin Guard 模式、有机进阶阶梯与 Harness/CI 挂载 |
| [references/constraint-templates.md](references/constraint-templates.md) | 自维持协议嵌入片段 + `LESSONS.md` / `docs/code-standards.md` / `docs/subsystems/` / `docs/contributors.md` / `.agents/setup` 模板 |
| [references/evolution-loop.md](references/evolution-loop.md) | 进化慢环协议：实时与批量复盘、三振晋升、软转硬下沉、约束 GC 压实与 Eval 成对沉淀 |
| [references/templates.md](references/templates.md) | 四种 `AGENTS.md` 篇型骨架（含自维持检查表、分级映射与反水词规则）与形态词汇映射 |
| [references/splitting.md](references/splitting.md) | 形态识别、动态拆分规则、纵向目录篇 vs 横向子系统篇分工与有机生长原则 |
| [references/sync-routing.md](references/sync-routing.md) | 三层信号路由（含 `docs/subsystems/` 源链接反向路由与分级映射表） |
| [references/layout.md](references/layout.md) | L1 代码位置体检：位置清单、8 类位置信号、提案分级与判定纪律 |
| [references/restructure.md](references/restructure.md) | L1 代码搬移门禁协议：聚类取证、逐目录批准、纯 `git mv` 分批验证与回滚 |
| [scripts/check_agents_docs.sh](scripts/check_agents_docs.sh) | 确定性自检：链接/可达性/行预算/`CLAUDE.md` 双指针兼容 + 治理文档与增量结构信号 |
| [scripts/agents_map_tools.sh](scripts/agents_map_tools.sh) | 确定性工程工具链：`pulse` / `retro-scan` / `sync-plan` / `audit-metrics` / `ci-check` |
| [evals/README.md](evals/README.md) | 基准评测、自主静默度与失败样本成对消融评测方案 |

## 仓库

- GitHub: <https://github.com/Asketisch/agents-map-skill>
- skills.sh: <https://www.skills.sh/asketisch/agents-map-skill/agents-map>

## 验证与局限

运行 `python3 -m unittest discover -s tests` 校验全部确定性工具链与边界夹具。同步基线、返工聚类与语义路由均属确定性启发式，不能替代真实的单元测试、反假绿验证与代码审查；浅克隆或无 git 历史时会显式声明覆盖限制。
