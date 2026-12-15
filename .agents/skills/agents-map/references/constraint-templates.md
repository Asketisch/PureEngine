# 约束体系文档骨架模板

定位：仅在项目自然进阶到对应阶段、需要首次创建或补全约束治理文档（`LESSONS.md`、`docs/code-standards.md`、`docs/subsystems/`、`docs/contributors.md`、`.agents/setup`）时按需读取本篇。**文档语言必须跟随目标仓库**（英文仓库写英文，中文仓库写中文）；**只写代码与真实事件证实过的内容，严禁填水词或照抄未发生的假设规则**。

---

## 嵌入片段：根 `AGENTS.md` 自维持约束与进化协议

生成或更新任意目标仓库的根 `AGENTS.md` 时，在「开发流程检查表」或独立小节中嵌入如下精简协议（6–8 行，按目标仓库语言改写），确保即便未来在未加载本 skill 的 Harness 中，项目自身约束闭环仍持续运转：

```markdown
## 自主约束与进化协议

1. **改前读图**：修改代码前先按导航表只读命中的目录 `AGENTS.md`、对应 `docs/subsystems/` 契约，以及（若存在）`LESSONS.md` 与 `docs/code-standards.md`。
2. **反假绿验收**：修复 Bug 必须用旧代码（或破坏改动）确认新测试真实 `FAIL`，再恢复跑绿；不以“main 上也挂”或“只跑单个测试”跳过所属包与守卫测试；提交/汇报写明已跑完的命令、结果及未跑项。
3. **契约同步**：变更公开面、目录边界或子系统行为时，同轮更新对应 `AGENTS.md` / `docs/subsystems/` 的最小差异并校验链接有效。
4. **错题沉淀与下沉**：发生返工、revert 或纠错时，将「规则 + 真实 commit/现象证据 + `Seen N× (日期)`」记入 `LESSONS.md`；同类教训在 ≥3 个不同日期复现即晋升 `docs/code-standards.md`，能机器判定的优先下沉为自动化守卫测试（含修改者必跑的 Twin Guard）。
```

---

## 模板 E：`LESSONS.md`（活体错题本 — 首次真实返工/纠错时生长）

```markdown
<!-- reviewed-through: <short-sha> (<YYYY-MM-DD HH:MM +0800>) -->
# Lessons from merged work

Before changing code, read this file: what recent work got wrong and the rule that would have caught it.
Each entry is a **bold enforceable rule**, followed by concrete evidence (commit/issue/incident), how to verify/prevent it, and `Seen N× (YYYY-MM-DD, ...)`.
A lesson seen on **3 or more separate days** promotes into [docs/code-standards.md](docs/code-standards.md) and moves into [Moved to the code standards](#moved-to-the-code-standards). Prefer turning mechanically checkable rules into automated guard tests.

## Problem framing & reproduction

**<Bold rule describing what to check before coding.>**
- <Commit sha / issue / real incident evidence — never fabricated.>
- <Concrete check or fixture rule that catches it next time.>
- Seen 1× (<YYYY-MM-DD>).

## Fix the class, not the sample

**<Bold rule scoping a fix to the whole failure class and sibling sites.>**
- <Commit sha / issue / evidence.>
- <Actionable grep / test check.>
- Seen 1× (<YYYY-MM-DD>).

## Verification & tests

**<Bold rule closing a verification blind spot or flake class.>**
- <Commit sha / issue / evidence.>
- <Concrete test / guard command.>
- Seen 1× (<YYYY-MM-DD>).

## Moved to the code standards

- **<Promoted rule summary>** (<MM-DD>, <MM-DD>, <MM-DD>). <One-line pointer to guard test or key commit sha.>

## Retired / Superseded

- **<Retired rule summary>** (retired <YYYY-MM-DD>): <Covered by `<GuardTestName>` / module removed / ablation-verified unnecessary.>
```

> 中文仓库将标题与 `Seen N× (YYYY-MM-DD)` 替换为对应中文即可（`retro-scan` 同时识别 `Seen N× (...)`、`复现 N× (...)`、`出现 N 次 (...)` 及 `## 已晋升` / `## 已归档`）。

---

## 模板 F：`docs/code-standards.md`（永久验收与审查规范 — 首次三振晋升或确立验收底线时生长）

```markdown
# Code standards

Permanent engineering, testing, review, and commit rules for this repository.
Subsystem-specific contracts and review steps live in [docs/subsystems/README.md](subsystems/README.md) (when present).

## What a change contains

| Rule | What a reviewer checks |
| --- | --- |
| A change does only what its goal needs. | No unrelated refactors, extra features, or silent policy shifts in the same change. |
| A fix reaches every sibling of the bug. | Grep for the same pattern across callers, branches, error messages, and sibling modules. |
| A change re-derives what depends on it. | Formulas, defaults, selectors, and async timings update every caller, saved copy, and test. |
| A failed read or parse means "unknown". | Never silently treat unreadable/corrupt input as empty; security checks fail closed. |
| A size/perf budget is met, not silently raised. | Move code out or optimize first; raising a budget requires maintainer sign-off and a reason in the commit body. |

## Tests

| Rule | What a reviewer checks |
| --- | --- |
| A fix comes with a test that fails without it. | Revert/break the fix and observe a real `FAIL` (not compile error or skip), then restore to green. |
| Tests stay isolated and deterministic. | No live network calls, no writes to real user config/HOME, and every spawned process/goroutine/timer exits before the test returns. |
| A failing test on `main` is a bug now. | Never ship past "fails the same on main"; fix it or file/track its cause first. |
| Logs and runs finish before recording. | Use `set -o pipefail`, save full logs before grepping (never hide failure names behind `\| tail`), and never record "still running". |

## Acceptance criteria

1. **Red-before-green verified**: name the new test and what it failed with on the old code.
2. **Build, lint, and full relevant suite**: run `<fmt / lint / typecheck>` and the owning packages + guard tests (not only `-run` on one test).
3. **Real surface check (where applicable)**: note what was exercised against real dependencies/platforms and explicitly list anything **not run**.
4. **Docs and guards aligned**: update owning `AGENTS.md` / `docs/subsystems/` if contracts changed, and verify all local doc links resolve.

## Reviewing a change

- **Run it & break it on purpose**: do not review diffs by eye alone; verify new tests catch manual breakage.
- **Follow the whole path**: trace from input through callers, state transitions, side effects, and sibling sites.
- **Docs match source**: verify linked files and named symbols exist and match actual behavior.

## Commits & worktrees

- **One commit, one goal**: independent fixes go in separate commits so reverts stay clean.
- **Verification record in commit body**: large or risky commits record exact commands run, pass/fail output, and what was not run.
- **Isolated worktree**: concurrent sessions work in separate worktrees and inspect `git show --stat HEAD` before pushing.

## Project-specific rules & guards

<!-- Promoted lessons (Seen >= 3x) and L2 guard test pointers grow here. -->
```

---

## 模板 G：`docs/subsystems/README.md` 与 `docs/subsystems/<name>.md`（横向子系统参考）

### 索引页 `docs/subsystems/README.md`

```markdown
# Subsystem design references

These pages describe cross-module responsibilities, runtime paths, state transitions, and contracts.
Start with the subsystem relevant to your task, then verify the linked source files before changing code.

| Subsystem | Reference |
| --- | --- |
| <One-line scope of cross-module capability> | [<Subsystem Name>](<subsystem-slug>.md) |

## Maintain a reference

Update the owning reference in the same change when altering a documented responsibility, interface, state transition, runtime path, compatibility rule, or failure behavior. Internal refactors preserving these contracts need no prose churn.
Keep each fact in one place and link to source files and named symbols rather than copying volatile implementation details.

## Describe semantic changes (PR / handoff)

For each affected subsystem, state: trigger condition, before/after observable behavior, interface/state/compatibility/failure impact, links to the owning reference and source files, and verification evidence (including checks not run).

## Review a change

1. Identify the affected subsystem and the actual runtime path.
2. Compare claimed before/after behavior with base and head implementations, tracing callers and state transitions beyond changed lines.
3. Verify changed contracts are updated in the owning reference and all source links resolve.
4. Verify cited tests exercise the claimed behavior; flag any unrun checks.
```

### 单份子系统参考 `docs/subsystems/<name>.md`

```markdown
# <Subsystem Name>

<2–4 sentences: what this subsystem owns, where it sits in the system, and what adjacent subsystems it links to.>

## Responsibilities and sources of truth

| Part | Responsibility & key invariants | Source |
| --- | --- | --- |
| <Capability / stage> | <Observable contract, named symbols, edge/failure behavior> | [`<file>`](../../<path/to/file>) |

## Main runtime paths & state transitions

- **<Path name>**: <entry> → <decision/state change> → <side effect / output>.

## Constraints, compatibility & failure behavior

- **<Bold invariant>**: <What must hold, what fails closed, how older persisted state/peers are handled.>

## Verification

```bash
<Exact package, integration, and guard test commands covering this subsystem>
```
```

---

## 模板 H：`docs/contributors.md`（Full 档按需：零信任外部贡献治理）

```markdown
# Community contributions: harm checks, credit, and review tiers

## Look for harm first (before running untrusted code)

Stop and escalate to a human maintainer before running or merging any external patch that:
- modifies CI workflows (`.github/`), build/release/publish scripts, Dockerfiles, or deployment configs;
- adds outbound network hosts, telemetry, uploads, or reads/writes credentials, tokens, cookies, or keychains outside its stated goal;
- adds new dependencies, install scripts, binaries, minified/encoded blobs, or dynamic code evaluation.

## Fast-close without full review

- Reverses a documented deliberate maintainer decision without new evidence;
- Resubmits a previously rejected approach unchanged, or arrives as low-value automated burst PRs.

## Attribution

- Credit patches, fixtures, root causes, or branches from reporters using `Co-authored-by: <name> <email>` git trailers (prose thanks alone does not count); verify with `git log -1 --format='%(trailers:key=Co-authored-by)'`.

## Review tiers (Agent proposes with evidence; maintainer decides)

- **Watched**: useful contributors with recurring gaps — list specific extra checks (e.g., break-it test, sibling grep).
- **Extra care**: diff every line against stated goal, run full harm scan, run locally on current `main`, merge with `--match-head-commit`.
- **Blocked**: only set by human maintainer after repeated low-value bursts or deceptive changes.
```

---

## 模板 I：`.agents/setup` & `.agents/resume`（Full 档按需：幂等沙箱环境准备）

```bash
#!/usr/bin/env bash
# .agents/setup — Idempotent sandbox bootstrap for coding agents.
# Installs pinned toolchain versions and warms dependency/build caches so every
# agent session starts fast and reproducibly.
set -euo pipefail
cd "$(dirname "$0")/.."

# 1. Verify / install pinned toolchain (read version from go.mod / .nvmrc / pyproject.toml / rust-toolchain.toml)
# 2. Warm dependency & build caches
# 3. Verify minimal sanity command
```

```bash
#!/usr/bin/env bash
# .agents/resume — Fast wake check verifying .agents/setup toolchain is ready.
set -euo pipefail
# Verify expected toolchain binaries & print versions; fail fast with rerun hint if missing.
```
