<p align="center">
  <a href="README.md">中文</a> · <b>English</b>
</p>

# AGENTS Map — Autonomous Constraints & Self-Evolving Agent Environment Skill

AGENTS Map is a **skill-injected autonomous governance and context-mapping protocol** for coding agent harnesses (Claude Code, Codex, Antigravity, Cursor, OpenCode, etc.).

Beyond maintaining a hierarchical, progressive-disclosure `AGENTS.md` + `docs/subsystems/` map, it operationalizes **Agent Environment Engineering (the 4-Layer Constraint Inverted Pyramid + Dual-Timescale Self-Referential Feedback Loop)** directly inside everyday coding workflows. **Users do not need to remember or manually invoke `init` / `audit` / `sync` / `retro`** — during real tasks, the agent harness runs a fast deterministic probe (`pulse`) to stay silent when nothing drifted, auto-sync drifted contracts, capture verified rework/corrections into `LESSONS.md`, auto-promote lessons seen on ≥3 separate days into `docs/code-standards.md`, push mechanically checkable rules down into L2 guard tests, and compact bloated prose via constraint GC.

## Why Autonomous Skill Injection

- **Zero-command-first**: Manual `/init` or `/audit` workflows decay whenever humans forget to run them. AGENTS Map injects lifecycle behavior via `SKILL.md` and embeds a compact self-sustaining protocol inside the target repo's root `AGENTS.md`, so constraints evolve in-band during real work.
- **Silent by default**: On pure Q&A or trivial edits without contract/structure/rework signals, `pulse` returns `SILENT` immediately — loading zero reference docs, editing nothing, and emitting zero chatter.
- **Event-driven organic progression (`Lite → Standard → Full`)**: Never dumps heavyweight governance files onto a small repo upfront. Artifacts grow only when real work warrants them: a lean root `AGENTS.md` on the first substantive task, `LESSONS.md` on the first real rework/correction, `docs/code-standards.md` on the first 3-strike promotion, `docs/subsystems/` when cross-module flows span multiple directories, and optional `docs/contributors.md` + `.agents/setup` for open-source or high-autonomy repos.

## 4-Layer Constraint Pyramid × Dual-Loop Evolution

1. **L1 Architecture & directory boundaries (eliminate error space)**: single wrapper entrypoints, closed types, and directory-carried subdivision ([references/layout.md](references/layout.md), [references/restructure.md](references/restructure.md)).
2. **L2 Static & architectural guards (block before runtime)**: AST/source-scan guards, reflection/parity coverage guards, size/alloc budgets (met, not silently raised), UI geometric & browserless checks, plus **Twin Guards** placed inside the test package/harness changers actually run and **Sanity Floors** preventing silent 0-match drift ([references/constraints.md](references/constraints.md)).
3. **L3 Runtime verification & gates (expose & stop escapes)**: **anti-fake-green verification** (revert/break the fix to observe a real `FAIL` before restoring to green), banning escape excuses ("fails the same on main", `-run`-only skipping guards, "still running"), sandboxed tests with cleanup & full logs (`set -o pipefail`), real verification records in commit bodies, and optional zero-trust harm checks for external PRs.
4. **L4 Progressive context routing (soft constraints)**: directory-tree `AGENTS.md` (+ `CLAUDE.md` dual-pointer support for `@AGENTS.md` / `@LESSONS.md`), horizontal cross-package `docs/subsystems/`, permanent `docs/code-standards.md`, and living `LESSONS.md`.

**Dual-loop operation**:
- **Fast Delivery Loop**: `pulse --stage start` routes straight to task-relevant docs → coding embeds anti-fake-green & guard discipline → `pulse --stage post_edit` silently passes or auto-syncs drifted `AGENTS.md` / `docs/subsystems/*.md` and adds in-scope regression/guard tests.
- **Slow Evolution Loop**: triggered in-band by rework/revert/user correction or automatically by `pulse` on watermark lag, `Seen ≥ 3×` promotion candidates, or `LESSONS.md` bloat — following [references/evolution-loop.md](references/evolution-loop.md) to record evidence-backed lessons, auto-promote to `docs/code-standards.md`, evaluate L4 → L2/L1 escalation, compact via GC, and pair rules with failure/eval cases.

## Quick Start

The deterministic checker and toolchain require only Bash and Python 3 standard library (zero external dependencies).

Install via [skills CLI](https://skills.sh):

```bash
npx skills add https://github.com/asketisch/agents-map-skill --skill agents-map
```

Or clone manually into your agent tool's skills directory (Claude Code example):

```bash
git clone https://github.com/Asketisch/agents-map-skill ~/.claude/skills/agents-map
```

**Start working normally right away** — no mandatory `/agents-map init` step. Explicit invocation remains available whenever you want an on-demand full-repo sweep, retro, or scoped sync:

```text
/agents-map [scope_dir]
```

(Legacy explicit hints `init` / `sync` / `audit` / `retro` / `restructure` remain 100% backwards-compatible.)

## Autonomy Boundaries (Safe Defaults)

| Tier | Behavior | Covered Actions |
|---|---|---|
| **Silent (`silent`)** | Load no references, edit nothing, report nothing | Pure Q&A or minor edits with no contract/structure/slow-loop signals |
| **Auto-Apply (`auto_apply`)** | Applied automatically, verified, summarized in 1–2 lines at end of reply | Bootstrapping a lean Lite root `AGENTS.md` on first substantive task, syncing drifted `AGENTS.md` / `docs/subsystems/*.md`, recording verified rework into `LESSONS.md`, auto-promoting `Seen ≥ 3×` into `docs/code-standards.md`, GC compaction when bloated, and adding local in-scope L2 regression/guard tests |
| **Propose-Only (`propose`)** | Emits an evidence-backed proposal and waits for explicit approval | **L1 code moves (`git mv`)**, cross-module global guard refactors or budget tightening, editing `.github/` CI workflows or non-pointer `CLAUDE.md`, and adding community policies (`docs/contributors.md`) |

Every autonomy policy and threshold can be customized in `.agents-map.json`.

## Configuration, Harness Hooks & CI Gate

Place an optional `.agents-map.json` at the repo root to persist exclusions, thresholds, and autonomy policies:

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

Beyond skill injection, the same deterministic CLI can be wired into Harness Hooks, Git `pre-push`, CI, or nightly cron (see [references/constraints.md](references/constraints.md) §5):

```yaml
# Zero-LLM PR / CI gate (checks both AGENTS.md and docs/subsystems/ source-link drift)
- name: Check AGENTS map & subsystem drift
  run: |
    bash path/to/agents-map/scripts/agents_map_tools.sh ci-check \
      --base origin/main --format github .
```

## Documentation & Tooling

| File | Contents |
|---|---|
| [SKILL.md](SKILL.md) | Main skill protocol: no-command lifecycle injection, autonomy tiers, progressive loading |
| [references/constraints.md](references/constraints.md) | 4-layer constraint pyramid, cross-language L2 guard / Twin Guard patterns, organic ladder, Hook/CI wiring |
| [references/constraint-templates.md](references/constraint-templates.md) | Self-sustaining root snippet + templates for `LESSONS.md`, `docs/code-standards.md`, `docs/subsystems/`, `docs/contributors.md`, `.agents/setup` |
| [references/evolution-loop.md](references/evolution-loop.md) | Slow evolution loop: in-band & batch retro, 3-strike promotion, L4 → L2/L1 escalation, constraint GC & eval pairing |
| [references/templates.md](references/templates.md) | Four `AGENTS.md` skeletons (with self-sustaining checklist, hierarchical mapping, anti-bloat rules) & shape vocabulary |
| [references/splitting.md](references/splitting.md) | Shape detection, dynamic splitting, vertical `AGENTS.md` vs horizontal `docs/subsystems/`, organic growth |
| [references/sync-routing.md](references/sync-routing.md) | Three-layer drift routing (including `docs/subsystems/` reverse source-link routing & hierarchical mapping) |
| [references/layout.md](references/layout.md) | L1 code-location audit: location inventory, 8 signals, proposal tiers, judgment discipline |
| [references/restructure.md](references/restructure.md) | L1 approval-gated code-move protocol: evidence clustering, pure `git mv` batches, verification & rollback |
| [scripts/check_agents_docs.sh](scripts/check_agents_docs.sh) | Deterministic checker: links, reachability, line budgets, `CLAUDE.md` dual-pointer support, governance & scoped layout signals |
| [scripts/agents_map_tools.sh](scripts/agents_map_tools.sh) | Deterministic engineering CLI: `pulse` / `retro-scan` / `sync-plan` / `audit-metrics` / `ci-check` |
| [evals/README.md](evals/README.md) | Benchmarks, zero-noise autonomy metrics, and paired failure-case ablation protocol |

## Repository

- GitHub: <https://github.com/Asketisch/agents-map-skill>
- skills.sh: <https://www.skills.sh/asketisch/agents-map-skill/agents-map>

## Verification and Limitations

Run `python3 -m unittest discover -s tests` to verify all deterministic scripts and edge-case fixtures. Sync baselines, rework clustering, and semantic routing are deterministic heuristics and do not replace unit tests, anti-fake-green verification, or code review; shallow clones or missing git history report coverage limitations explicitly.
