# 四层约束倒金字塔与有机进阶指南（Agent Environment Engineering）

定位：当 `pulse` 或日常开发需要规划项目约束、评估“软约束能否下沉为硬约束”、或判断项目该长出哪一层治理资产时，按需阅读本篇。所有规划遵循**倒金字塔优先级**与**事件驱动有机进阶**——不为空仓库提前堆砌官僚文档，而在真实开发与返工途中逐步把不确定的自然语言规则压缩进确定性环境。

## 1. 四层约束倒金字塔（由强到弱）

约束 Agent 的本质是**把 Agent 执行时的随机波动（行为熵）转移并固化到确定性的环境结构中**。每向上一层压缩错误方差的同时，也会引入刚性、摩擦或维护成本，因此按需选层、宁硬勿软、宁精勿肿：

| 层级 | 机制 | 拦截时机 | 典型实践 | 收益与代价权衡 |
|---|---|---|---|---|
| **L1 架构与目录边界** | 降低系统自由度，让非法状态无法表示 | 消除错误（写不出） | 单一包装入口（如统一进程/配置/环境变量读取器）、封闭类型/枚举、目录结构承载细分（见 [layout.md](layout.md) / [restructure.md](restructure.md)） | 最可靠、零运行时漏网；但改造半径大，过度设计会变僵化 |
| **L2 静态与架构守卫** | 防呆机制与适应度函数（Guard Tests） | 错误发生前 / 编译与单测阶段 | AST / 源码扫描守卫、反射/表驱动全覆盖守卫、体积/分配/延迟预算守卫、UI 几何与无浏览器源码守卫、**Twin Guard** | 机器确定性判定，零注意力消耗；但规则设计粗糙易生误报噪声 |
| **L3 运行时验收与门禁** | 强制验证闭环与执行纪律 | 错误发生后 / 合并发布前 | **反“假绿”验收（旧码必 `FAIL`）**、封死逃避借口、沙箱隔离与退出清理、完整日志留档、提交体验证记录、可选**零信任外部贡献防危害检查** | 捕获逻辑/并发/跨平台/真实集成漏洞；需耗时运行，不能跳过 |
| **L4 渐进式上下文路由** | 软性约束与按需契约披露 | 行动前改变分布 | 纵向 `AGENTS.md` + `CLAUDE.md` 指针、横向 `docs/subsystems/`、永久规范 `docs/code-standards.md`、活体错题本 `LESSONS.md` | 落地成本最低、适配难以形式化的判断；但单独依赖容易被遗忘或绕过 |

**黄金决策问句**：每当要往 `AGENTS.md` 或 `docs/code-standards.md` 新加一条自然语言规则时，先反向自问三步——
1. 能不能靠 **L1** 类型/唯一封装/目录边界让错误根本写不出来？
2. 能不能靠 **L2** 守卫测试（AST/正则/反射/预算/几何）在本地单测直接报红？
3. 能不能靠 **L3** 反假绿测试、沙箱脚本或 CI 门禁挡住？
只有以上三层都无法形式化、或作为过渡期缓冲时，才落在 **L4**，并随复发频率持续向下升维（见 [evolution-loop.md](evolution-loop.md)）。

## 2. L2 架构守卫实战模式（跨语言）

凡是反复被 Agent 遗漏、且机器能判定的约束，优先下沉为自动化守卫测试，而非继续加长提示词：

| 守卫类型 | 防什么典型 Agent 失误 | 跨语言落地方式 |
|---|---|---|
| **AST / 源码扫描守卫** | 绕过统一封装（如直调 `exec.Command` / `os.getenv`）、模块加载期急切编译正则或重 IO 拖慢启动 | Go：`go/parser` + `go/ast` 单测；Python：`ast.parse` + `pytest`；TS/JS：ESLint 自定义规则或 Vitest 源码遍历；Rust：`syn` / 源码扫描单测 / Clippy lint |
| **反射 / 全覆盖守卫** | 新增路由漏注册 CLI/权限、新增枚举或配置字段漏同步序列化/开关/文档表 | 遍历注册表/类型字段（反射或源码正则提取）并与对端清单求差集，缺项直接 `FAIL` 并指明补哪里 |
| **预算守卫（防作弊）** | 核心前端包体积膨胀、热路径内存分配/查询数暴增，且 Agent 擅自调高阈值常量绕过检查 | 断言核心产物字节数、查询次数或单次分配上限；**规则**：超限时先移出代码，严禁无维护者批准调高上限，调高必须在 commit body 说明理由而非在常量旁堆注释 |
| **UI 与无浏览器守卫** | 漏翻译/中英文占位符不一致、Playwright 超时未设导航超时、图标与文字反复错位 | 把不依赖浏览器的静态守卫（i18n key、无 CJK 泄漏、超时配置）放进快速 CI；高频视觉错位压成 Playwright 几何坐标断言（多引擎/多语言/窄宽视口） |
| **Twin Guard（双生守卫）** | 全局守卫写在根包或另一个包里，Agent 只跑自己改的包（或 `-run Foo`）就把违规推上主干 | **把高频漏跑的守卫复制到修改者必跑的包或公共测试 harness（如 Go `TestMain` / Python `conftest.py` / Vitest setup）中**，保证局部运行也能立刻拦截 |
| **Sanity Floor（自检底线）** | 源码格式变化导致守卫正则匹配到 0 个目标，测试静默“假绿”失效 | 所有源码扫描类守卫必须断言扫描到的目标数不低于合理底线（如 `assert len(routes) >= N`），防止守卫静默退化 |

**守卫铁律**：守卫必须直接从代码读取事实源，而不是对比一份手工维护的副本列表；不依赖浏览器的守卫必须进入 CI，否则形同虚设。

## 3. L3 交付快环验收纪律（通用核心）

无论项目语言与规模，Agent 交付代码时均应内嵌以下最小验收底线（Standard/Full 档固化到 `docs/code-standards.md`）：

1. **反“假绿”验收（Break-it / Red-before-Green）**：修复 Bug 时，必须用旧代码（或临时破坏修复逻辑）跑一遍新测试，确认打出指向目标行为的真实 `FAIL`（编译错误与 skip 不算数），再恢复修复确认变绿。
2. **修一处查兄弟，改契约重推下游**：改一个点位后 `git grep` 同类模式（其他分支、同族接口、错误提示、其他调用方与测试）同轮核查。
3. **封死常见逃避借口**：
   - 禁止“在 `main` 上也挂”：主干红灯是立刻要修或建单定位的 Bug，不是放行基线；
   - 禁止“测试还在跑，结果回头补上”：验证记录必须在测试**完整结束**后写入；
   - 禁止只跑 `-run` 单个新测试而跳过所属包或跨包守卫测试。
4. **沙箱隔离、退出清理与完整日志**：
   - 测试绝不碰真实用户配置或外网（用临时 `HOME`、本地 mock/httptest、锁死缓存）；
   - 测试启动的子进程、后台协程或定时器必须在测试返回前退出或等待完毕；
   - 跑测试务必 `set -o pipefail` 并将日志落盘（如 `tee` 或重定向文件）再检索，禁止 `| tail` 吞掉失败用例名。
5. **单提交单目标与记录留痕**：一件事一个提交；并发会话各自使用独立 `git worktree`，提交前核对 `git show --stat HEAD`；提交 body 记录实际跑完的命令、结果以及**未运行的检查项**（诚实声明，不可省略）。
6. **失败读取等于“未知”**：读取/解析配置、权限或状态文件失败时，绝不能静默当作“空/无限制”，安全守卫须 fail-closed，普通配置须保留上次有效值或将损坏文件挪开备份。

## 4. 事件驱动的有机进阶阶梯（Lite → Standard → Full）

本 skill **不要求用户手工选档或执行一次性重型初始化**。项目约束体系随真实工作信号自然生长：

| 阶段 | 自动触发条件（事实信号） | 落地资产 | 自主策略默认 |
|---|---|---|---|
| **Lite（起步）** | 无 `AGENTS.md` 的仓库完成首次实质代码/构建任务 | 精简根 `AGENTS.md`（真实命令 + 导航 + 核心契约 + 反假绿检查表 + 自维持协议） | `auto_apply`（任务收尾顺手落盘） |
| **纵向分层** | 目录具备独立可验证契约，或加权代码量/扇出超阈值（见 [splitting.md](splitting.md)） | 下拆目录篇/组篇 `AGENTS.md`；需移动代码时走 [restructure.md](restructure.md) | 建篇 `auto_apply`；代码 `git mv` 严格 `propose` |
| **横向子系统（Standard）** | 跨 ≥3 个目录的端到端状态流/协议反复被改或反复出 Bug，单目录篇装不下 | `docs/subsystems/README.md` + `<subsystem>.md`（若项目已有如 `docs/architecture/` 承担同类职责，直接通过 `.agents-map.json` `governance.subsystems_dir` 复用，不造重复目录） | `auto_apply`（或随任务顺手抽出） |
| **错题与晋升（Standard）** | 首次出现真实返工/revert/用户纠错 → 建 `LESSONS.md`；首条 `Seen ≥ 3×` → 建 `docs/code-standards.md` | `LESSONS.md`（水位线 + 规则 + 证据 + `Seen N×`）→ `docs/code-standards.md` → L2 守卫测试 | 文档与同域守卫 `auto_apply`；跨模块全局守卫默认 `propose` |
| **Full（高自治/开源）** | 接收不可信社区 PR 出现安全/低质风险，或反复出现多机/沙箱环境初始化失败 | `docs/contributors.md`（零信任防危害审查与归功）+ `.agents/setup` & `.agents/resume` + CI `ci-check` | 策略制定与 CI 文件修改 `propose` |

## 5. 可选：Harness 自动化挂载（将自主感知推到 OS / CI 层）

纯 Skill 注入已可零配置工作；若团队希望把 `pulse` 与 `ci-check` 进一步固化为机械触发（不依赖 LLM 记忆），可按需选用以下任一挂载点（均遵循“先提案、经确认后写入仓库”）：

1. **Agent Harness Hooks（如 Claude Code / 兼容 Hooks 的环境）**：
   - 在工具编辑后或回合结束钩子（`Stop` / `PostToolUse`）运行极速无副作用探针：
     ```bash
     bash <skill-dir>/scripts/agents_map_tools.sh pulse --stage post_edit --paths "$CHANGED_FILES" .
     ```
     无动作输出 `SILENT` 立刻放行，有动作把 `actions[]` 反馈给 Agent。
2. **Git `pre-push` 轻量检查**：
   ```bash
   bash <skill-dir>/scripts/agents_map_tools.sh pulse --stage pre_commit .
   ```
3. **CI PR 门禁（GitHub Actions 等）**：
   ```yaml
   - name: Check AGENTS map & subsystem drift
     run: bash <skill-dir>/scripts/agents_map_tools.sh ci-check --base origin/main --format github .
   ```
4. **定时进化慢环（如每日夜间 `/schedule` 或 Cron）**：
   ```bash
   bash <skill-dir>/scripts/agents_map_tools.sh pulse --stage periodic --json .
   ```
   将周期复盘、三振晋升、软转硬提案与 GC 压实变成独立低频慢环任务。

## 6. `.agents-map.json` 自主治理配置

项目可在根目录 `.agents-map.json` 中覆写默认阈值与自主权限策略（全部字段可选）：

```json
{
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

权限取值：`auto`（满足真实证据与安全边界时自动落地并在末尾简报）、`propose`（只产出带证据提案，等用户确认）、`off`（关闭该类动作）。
