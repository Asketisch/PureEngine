import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parents[1] / 'scripts/agents_map_tools.sh'


def git(cwd: Path, *args: str, env: dict | None = None) -> subprocess.CompletedProcess:
    merged_env = os.environ.copy()
    merged_env.setdefault('GIT_AUTHOR_NAME', 'Test')
    merged_env.setdefault('GIT_AUTHOR_EMAIL', 'test@example.com')
    merged_env.setdefault('GIT_COMMITTER_NAME', 'Test')
    merged_env.setdefault('GIT_COMMITTER_EMAIL', 'test@example.com')
    if env:
        merged_env.update(env)
    return subprocess.run(
        ['git', '-C', str(cwd), *args],
        capture_output=True, text=True, check=True, env=merged_env,
    )


def commit_at(cwd: Path, message: str, ts: int) -> str:
    stamp = f'{ts} +0800'
    env = {'GIT_AUTHOR_DATE': stamp, 'GIT_COMMITTER_DATE': stamp}
    git(cwd, 'add', '-A')
    git(cwd, 'commit', '-m', message, env=env)
    return git(cwd, 'rev-parse', 'HEAD').stdout.strip()


@unittest.skipUnless(shutil.which('git'), 'git is required for evolution tests')
class EvolutionTests(unittest.TestCase):
    def run_tools(self, *args) -> subprocess.CompletedProcess:
        return subprocess.run(['bash', str(TOOLS), *args], capture_output=True, text=True)

    def test_retro_scan_lessons_parsing_english_chinese_and_archive(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'AGENTS.md').write_text('# Root\n[Lessons](LESSONS.md)\n')
            base_sha = commit_at(root, 'init', 1760000000)

            (root / 'LESSONS.md').write_text(
                f'<!-- reviewed-through: {base_sha[:9]} (2026-10-10 10:00 +0800) -->\n'
                '# Lessons from merged work\n\n'
                '## Fix the class, not the sample\n\n'
                '**A fix reaches every sibling.**\n'
                '- Caught in three days.\n'
                '- Seen 3× (2026-10-05, 2026-10-06, 2026-10-07).\n\n'
                '**Wrapped multi-line near promotion rule.**\n'
                '- Seen 2× (2026-10-08,\n'
                '  2026-10-09).\n\n'
                '**Same day triple does not promote yet.**\n'
                '- Seen 3× (2026-10-05, 2026-10-05, 2026-10-05).\n\n'
                '**修改共享工具须同步全包测试。**\n'
                '- 复现 3× (2026-11-01, 2026-11-02, 2026-11-03)。\n\n'
                '**Already promoted note.**\n'
                '- Seen 4× (2026-10-01, 2026-10-02, 2026-10-03, 2026-10-04); moved to the code standards.\n\n'
                '## Moved to the code standards\n\n'
                '- **Old promoted rule** (10-01, 10-02, 10-03).\n'
            )
            commit_at(root, 'docs: add lessons', 1760003600)

            res = self.run_tools('retro-scan', '--json', str(root))
            self.assertEqual(res.returncode, 0, res.stderr)
            data = json.loads(res.stdout)
            les = data['lessons']
            self.assertTrue(les['exists'])
            self.assertEqual(les['watermark']['commit'], base_sha[:9])
            self.assertTrue(data['governance']['watermark_valid'])

            promo_titles = [c['title'] for c in les['promotion_candidates']]
            self.assertIn('A fix reaches every sibling', promo_titles)
            self.assertIn('修改共享工具须同步全包测试', promo_titles)
            self.assertNotIn('Same day triple does not promote yet', promo_titles)
            self.assertNotIn('Already promoted note', promo_titles)
            self.assertNotIn('Old promoted rule', promo_titles)
            self.assertEqual(len(promo_titles), 2)

            near_titles = [c['title'] for c in les['near_promotion']]
            self.assertEqual(near_titles, ['Wrapped multi-line near promotion rule'])
            self.assertEqual(les['archived_count'], 2)
            self.assertTrue(data['recommended_watermark'].startswith('<!-- reviewed-through:'))

    def test_retro_scan_git_rework_bypass_and_scope(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'pkg/auth').mkdir(parents=True)
            (root / 'pkg/billing').mkdir(parents=True)
            (root / 'pkg/auth/login.py').write_text('def login(): return True\n')
            (root / 'pkg/billing/pay.py').write_text('def pay(): return 1\n')
            (root / 'AGENTS.md').write_text('# Root\n[Lessons](LESSONS.md)\n')
            wm_sha = commit_at(root, 'init', 1760000000)
            (root / 'LESSONS.md').write_text(f'<!-- reviewed-through: {wm_sha[:9]} -->\n# Lessons\n')
            commit_at(root, 'docs: set watermark', 1760000100)

            # 1. 短时同文件快速返工（2 小时内二次修复）
            (root / 'pkg/auth/login.py').write_text('def login(tok): return bool(tok)\n')
            commit_at(root, 'feat(auth): validate token', 1760010000)
            (root / 'pkg/auth/login.py').write_text('def login(tok): return bool(tok and tok.strip())\n')
            commit_at(root, 'fix(auth): reject blank token', 1760017200)

            # 2. Revert 提交
            (root / 'pkg/auth/cache.py').write_text('CACHE = {}\n')
            commit_at(root, 'Revert "feat(auth): cache tokens"', 1760020000)

            # 3. 超过 300 行且缺少验证记录的大提交
            (root / 'pkg/auth/big_unverified.py').write_text('\n'.join(f'X_{i} = {i}' for i in range(320)) + '\n')
            commit_at(root, 'feat(auth): big drop without body', 1760025000)

            # 4. 超过 300 行但带完整验证记录的大提交（不应误报）
            (root / 'pkg/auth/big_verified.py').write_text('\n'.join(f'Y_{i} = {i}' for i in range(320)) + '\n')
            commit_at(
                root,
                'feat(auth): verified module\n\nVerified: pytest pkg/auth passed (12 ok); break-it test failed on old code.',
                1760026000,
            )

            # 5. 绕过/逃避信号 + CI 补修提交
            (root / 'pkg/auth/budget.py').write_text('BUDGET = 999\n')
            commit_at(
                root,
                'fix ci: raise budget for auth\n\nTestX fails the same on origin/main; full suite still running at push.',
                1760027000,
            )

            # 6. 另一子域的返工（用于验证 --scope 隔离）
            (root / 'pkg/billing/pay.py').write_text('def pay(n): return n\n')
            commit_at(root, 'feat(billing): amount', 1760030000)
            (root / 'pkg/billing/pay.py').write_text('def pay(n): return max(0, n)\n')
            commit_at(root, 'fix(billing): reject negative amount', 1760033600)

            res = self.run_tools('retro-scan', '--json', str(root))
            self.assertEqual(res.returncode, 0, res.stderr)
            rw = json.loads(res.stdout)['rework']

            self.assertEqual(len(rw['revert_commits']), 1)
            rework_files = {c['file'] for c in rw['rapid_rework_clusters']}
            self.assertIn('pkg/auth/login.py', rework_files)
            self.assertIn('pkg/billing/pay.py', rework_files)

            large_subjects = [c['subject'] for c in rw['large_commits_without_record']]
            self.assertIn('feat(auth): big drop without body', large_subjects)
            self.assertNotIn('feat(auth): verified module', large_subjects)

            self.assertEqual(len(rw['bypass_or_excuse_signals']), 1)
            bypass_tags = set(rw['bypass_or_excuse_signals'][0]['signals'])
            self.assertTrue({'fails_same_on_main', 'unfinished_verification', 'budget_raised'}.issubset(bypass_tags))
            self.assertEqual(len(rw['ci_or_guard_followups']), 1)

            # --scope 仅聚焦 pkg/auth
            scoped = self.run_tools('retro-scan', '--scope', 'pkg/auth', '--json', str(root))
            self.assertEqual(scoped.returncode, 0, scoped.stderr)
            scoped_files = {c['file'] for c in json.loads(scoped.stdout)['rework']['rapid_rework_clusters']}
            self.assertIn('pkg/auth/login.py', scoped_files)
            self.assertNotIn('pkg/billing/pay.py', scoped_files)

    def test_subsystem_source_link_routing_in_sync_plan_and_ci_check(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'internal/gateway').mkdir(parents=True)
            (root / 'internal/auth').mkdir(parents=True)
            (root / 'docs/subsystems').mkdir(parents=True)

            (root / 'internal/gateway/router.go').write_text('package gateway\nfunc Route() {}\n')
            (root / 'internal/auth/token.go').write_text('package auth\nfunc Parse() {}\n')
            (root / 'docs/subsystems/README.md').write_text(
                '# Subsystems\n[Gateway](gateway.md)\n[Auth](auth.md)\n'
            )
            (root / 'docs/subsystems/gateway.md').write_text(
                '# Gateway\n\n## Responsibilities\n\n'
                '| Part | Source |\n|---|---|\n'
                '| Routing | [`router.go`](../../internal/gateway/router.go) |\n'
            )
            (root / 'docs/subsystems/auth.md').write_text(
                '# Auth\n\n## Constraints\n\n- **`Parse`**: rejects expired tokens.\n'
            )
            (root / 'AGENTS.md').write_text(
                '# Root\n'
                '[Subsystems](docs/subsystems/README.md)\n\n'
                '| 代码改动 | 同步更新 |\n|---|---|\n'
                '| `internal/auth/**` | [docs/subsystems/auth.md](docs/subsystems/auth.md) |\n'
            )
            commit_at(root, 'init', 1760000000)

            git(root, 'checkout', '-b', 'feat/routing')
            (root / 'internal/gateway/router.go').write_text('package gateway\nfunc Route() int { return 1 }\n')
            (root / 'internal/auth/token.go').write_text('package auth\nfunc Parse() bool { return true }\n')
            commit_at(root, 'feat: update gateway and auth', 1760003600)

            sync_res = self.run_tools('sync-plan', '--json', str(root))
            self.assertEqual(sync_res.returncode, 0, sync_res.stderr)
            by_doc = {t['doc']: t for t in json.loads(sync_res.stdout)['targets']}
            self.assertIn('docs/subsystems/gateway.md', by_doc)
            self.assertIn('subsystem_source_link', by_doc['docs/subsystems/gateway.md']['reasons'])
            self.assertIn('docs/subsystems/auth.md', by_doc)
            self.assertTrue(any(r.startswith('mapping:') for r in by_doc['docs/subsystems/auth.md']['reasons']))
            self.assertIn('Parse', by_doc['docs/subsystems/auth.md']['assertion_candidates'])

            # PR 未更新子系统文档时 ci-check --strict-mapping 失败
            ci_fail = self.run_tools('ci-check', '--base', 'main', '--strict-mapping', '--format', 'json', str(root))
            self.assertEqual(ci_fail.returncode, 1, ci_fail.stdout)
            unsynced = {u['doc'] for u in json.loads(ci_fail.stdout)['unsynced_docs']}
            self.assertEqual(unsynced, {'docs/subsystems/gateway.md', 'docs/subsystems/auth.md'})

            # 同步两份子系统文档后 ci-check --strict-mapping 通过
            (root / 'docs/subsystems/gateway.md').write_text(
                (root / 'docs/subsystems/gateway.md').read_text() + '\nUpdated.\n'
            )
            (root / 'docs/subsystems/auth.md').write_text(
                (root / 'docs/subsystems/auth.md').read_text() + '\nUpdated.\n'
            )
            commit_at(root, 'docs: sync subsystem refs', 1760007200)
            ci_ok = self.run_tools('ci-check', '--base', 'main', '--strict-mapping', '--format', 'json', str(root))
            self.assertEqual(ci_ok.returncode, 0, ci_ok.stdout)

    def test_pulse_autonomous_lifecycle_stages_and_silent_mode(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'src').mkdir()
            (root / 'src/app.py').write_text('def main(): pass\n')
            commit_at(root, 'init without agents', 1760000000)

            # 1. 冷启动（无 AGENTS.md）：start 不打断，post_edit 有实质源码改动时自动建议顺手落根篇
            p_start = self.run_tools('pulse', '--stage', 'start', '--paths', 'src/app.py', '--json', str(root))
            self.assertEqual(p_start.returncode, 0, p_start.stderr)
            d_start = json.loads(p_start.stdout)
            self.assertEqual(d_start['tier'], 'none')
            self.assertTrue(d_start['bootstrap_deferred'])
            self.assertTrue(d_start['silent'])

            p_boot = self.run_tools('pulse', '--stage', 'post_edit', '--paths', 'src/app.py', '--json', str(root))
            d_boot = json.loads(p_boot.stdout)
            self.assertFalse(d_boot['silent'])
            self.assertEqual(d_boot['actions'][0]['kind'], 'bootstrap_root_map')
            self.assertEqual(d_boot['actions'][0]['autonomy'], 'auto_apply')

            # 2. 落地 Standard 体系：正常微调内部文件应 100% 静默
            (root / 'docs/subsystems').mkdir(parents=True)
            (root / 'src/helper.py').write_text('def helper(): return 1\n')
            (root / 'src/router.py').write_text('def route(): return 1\n')
            (root / 'README.md').write_text('# Demo\n')
            (root / 'docs/subsystems/README.md').write_text('# Subsystems\n[Routing](routing.md)\n')
            (root / 'docs/subsystems/routing.md').write_text('# Routing\n[`router.py`](../../src/router.py)\n')
            (root / 'docs/code-standards.md').write_text('# Standards\n')
            (root / 'AGENTS.md').write_text(
                '# Root\n'
                '[Subsystems](docs/subsystems/README.md)\n'
                '[Standards](docs/code-standards.md)\n'
                '[Lessons](LESSONS.md)\n'
            )
            base_sha = commit_at(root, 'docs: bootstrap governance', 1760001000)
            (root / 'LESSONS.md').write_text(
                f'<!-- reviewed-through: {base_sha[:9]} -->\n# Lessons\n\n'
                '## Verification\n\n'
                '**One rule.**\n- Seen 1× (2026-10-05).\n'
            )
            commit_at(root, 'docs: add lessons', 1760002000)

            # stage=start 精准命中子系统文档
            p_route = self.run_tools('pulse', '--stage', 'start', '--paths', 'src/router.py', '--json', str(root))
            rel_docs = json.loads(p_route.stdout)['relevant_docs']
            self.assertIn('AGENTS.md', rel_docs)
            self.assertIn('LESSONS.md', rel_docs)
            self.assertIn('docs/subsystems/routing.md', rel_docs)

            # 修改普通内部文件 -> 必须 SILENT
            (root / 'src/helper.py').write_text('def helper(): return 2\n')
            p_silent = self.run_tools('pulse', '--stage', 'post_edit', '--paths', 'src/helper.py', '--json', str(root))
            d_silent = json.loads(p_silent.stdout)
            self.assertTrue(d_silent['silent'], d_silent)
            self.assertEqual(d_silent['actions'], [])

            # 3. 修改被子系统链接的源码 + 平铺扇出目录 -> sync_docs(auto_apply) + propose_restructure(propose)
            (root / 'src/router.py').write_text('def route(): return 2\n')
            (root / 'flat').mkdir()
            for i in range(21):
                (root / 'flat' / f'm{i}.py').write_text('x = 1\n')
            p_mixed = self.run_tools('pulse', '--stage', 'post_edit', '--paths', 'src/router.py,flat', '--json', str(root))
            acts = {a['kind']: a for a in json.loads(p_mixed.stdout)['actions']}
            self.assertIn('sync_docs', acts)
            self.assertEqual(acts['sync_docs']['autonomy'], 'auto_apply')
            self.assertIn('docs/subsystems/routing.md', acts['sync_docs']['targets'])
            self.assertIn('propose_restructure', acts)
            self.assertEqual(acts['propose_restructure']['autonomy'], 'propose')

            # 4. 慢环触发：三振待晋升 + 膨胀 -> 改 README 保持静默，改源码触发 promote/escalate/compact
            (root / 'LESSONS.md').write_text(
                f'<!-- reviewed-through: {base_sha[:9]} -->\n# Lessons\n\n'
                '## Verification\n\n'
                '**Always check siblings.**\n- Seen 3× (2026-10-05, 2026-10-06, 2026-10-07).\n'
                + 'filler\n' * 30
            )
            (root / '.agents-map.json').write_text(json.dumps({
                'governance': {
                    'lessons_max_lines': 15,
                    'retro_commit_interval': 2,
                }
            }))
            (root / 'README.md').write_text('# Demo updated\n')
            p_readme = self.run_tools('pulse', '--stage', 'post_edit', '--paths', 'README.md', '--json', str(root))
            self.assertTrue(json.loads(p_readme.stdout)['silent'])

            p_evolve = self.run_tools('pulse', '--stage', 'post_edit', '--paths', 'src/helper.py', '--json', str(root))
            e_acts = {a['kind']: a for a in json.loads(p_evolve.stdout)['actions']}
            self.assertEqual(e_acts['promote_lessons']['autonomy'], 'auto_apply')
            self.assertEqual(e_acts['escalate_guard']['autonomy'], 'propose')
            self.assertEqual(e_acts['compact_lessons']['autonomy'], 'auto_apply')

            # 5. 验证 .agents-map.json 覆写 autonomy（global_guard=auto, restructure=off）
            (root / '.agents-map.json').write_text(json.dumps({
                'governance': {
                    'lessons_max_lines': 15,
                    'autonomy': {'global_guard': 'auto', 'restructure': 'off'},
                }
            }))
            p_override = self.run_tools('pulse', '--stage', 'post_edit', '--paths', 'src/helper.py,flat', '--json', str(root))
            o_acts = {a['kind']: a for a in json.loads(p_override.stdout)['actions']}
            self.assertEqual(o_acts['escalate_guard']['autonomy'], 'auto_apply')
            self.assertNotIn('propose_restructure', o_acts)

    def test_audit_metrics_governance_summary_and_tiers(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'src').mkdir()
            (root / 'src/a.py').write_text('x = 1\n')
            (root / 'AGENTS.md').write_text('# Root\n')
            commit_at(root, 'lite', 1760000000)

            m_lite = json.loads(self.run_tools('audit-metrics', '--json', str(root)).stdout)
            self.assertEqual(m_lite['governance']['tier'], 'lite')

            (root / 'docs/contributors.md').parent.mkdir(parents=True)
            (root / 'docs/contributors.md').write_text('# Contributors\n')
            (root / '.agents').mkdir()
            (root / '.agents/setup').write_text('#!/usr/bin/env bash\n')
            commit_at(root, 'full', 1760003600)

            m_full = json.loads(self.run_tools('audit-metrics', '--json', str(root)).stdout)
            self.assertEqual(m_full['governance']['tier'], 'full')
            self.assertEqual(m_full['governance']['agent_setup'], ['.agents/setup'])

    def test_retro_scan_unifies_renames_and_pulse_ignores_preexisting_stale_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'crates/old-host/src/services/auth').mkdir(parents=True)
            (root / 'crates/old-host/src/services/auth/mod.rs').write_text('pub fn m() {}\n')
            (root / 'crates/old-host/src/services/auth/flow.rs').write_text('pub fn f() {}\n')
            (root / 'crates/old-host/src/services/auth/flow_tests.rs').write_text('#[test] fn t() {}\n')
            (root / 'AGENTS.md').write_text('# Root\nOld doc `ghost/old_file.rs`.\n')
            wm_sha = commit_at(root, 'init', 1760000000)
            (root / 'LESSONS.md').write_text(f'<!-- reviewed-through: {wm_sha[:9]} -->\n# Lessons\n')
            commit_at(root, 'docs: watermark', 1760000100)

            # 1. 重命名前的编辑 + 测试文件多次编辑 + 纯 docs 大提交 + conventional fix(ci)
            (root / 'crates/old-host/src/services/auth/flow.rs').write_text('pub fn f() -> i32 { 1 }\n')
            (root / 'crates/old-host/src/services/auth/flow_tests.rs').write_text('#[test] fn t() { assert!(true); }\n')
            commit_at(root, 'feat: update flow', 1760001000)
            (root / 'crates/old-host/src/services/auth/flow_tests.rs').write_text('#[test] fn t() { assert_eq!(1, 1); }\n')
            commit_at(root, 'test: fix flow tests', 1760002000)

            # 目录重命名 crates/old-host -> crates/host
            shutil.move(str(root / 'crates/old-host'), str(root / 'crates/host'))
            commit_at(root, 'refactor(crates): rename old-host to host', 1760003000)

            # 重命名后的修复提交 -> 应归并到 crates/host/... 而非分裂成 old-host
            (root / 'crates/host/src/services/auth/flow.rs').write_text('pub fn f() -> i32 { 2 }\n')
            commit_at(root, 'fix: handle flow edge case', 1760004000)

            # 纯 Markdown 大提交不应被误报为缺少测试记录的大代码提交
            (root / 'GUIDE.md').write_text('\n'.join(f'doc line {i}' for i in range(350)) + '\n')
            commit_at(root, 'docs: add long user guide', 1760005000)

            # conventional-commit fix(ci): 应被识别为 CI 后续修补
            (root / 'ci.yml').write_text('on: push\n')
            commit_at(root, 'fix(ci): repair windows runner', 1760006000)

            retro = json.loads(self.run_tools('retro-scan', '--json', str(root)).stdout)
            rw = retro['rework']
            rework_files = {c['file'] for c in rw['rapid_rework_clusters']}
            self.assertIn('crates/host/src/services/auth/flow.rs', rework_files)
            self.assertNotIn('crates/old-host/src/services/auth/flow.rs', rework_files)
            self.assertNotIn('crates/host/src/services/auth/flow_tests.rs', rework_files)
            self.assertEqual([c['subject'] for c in rw['large_commits_without_record']], [])
            self.assertEqual(len(rw['ci_or_guard_followups']), 1)

            # 2. 在含历史 stale_path 的仓库中，pulse --stage post_edit 编辑正常内部文件或深层 mod.rs 应静默
            for rel_p in (
                'crates/host/src/services/auth/flow.rs',
                'crates/host/src/services/auth/mod.rs',
            ):
                p_res = json.loads(self.run_tools('pulse', '--stage', 'post_edit', '--paths', rel_p, '--json', str(root)).stdout)
                self.assertTrue(p_res['silent'], f'{rel_p} should be silent despite preexisting stale_path: {p_res}')


if __name__ == '__main__':
    unittest.main()
