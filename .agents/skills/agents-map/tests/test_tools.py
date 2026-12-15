import json
import os
import shutil
import subprocess
import tempfile
import time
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


@unittest.skipUnless(shutil.which('git'), 'git is required for tool tests')
class ToolsTests(unittest.TestCase):
    def run_tools(self, *args) -> subprocess.CompletedProcess:
        return subprocess.run(['bash', str(TOOLS), *args], capture_output=True, text=True)

    def test_sync_plan_independent_baselines_and_routing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'crates/core/src').mkdir(parents=True)
            (root / 'crates/web/src').mkdir(parents=True)
            (root / 'crates/core/src/lib.rs').write_text('pub fn core_v1() {}\n')
            (root / 'crates/web/src/lib.rs').write_text('pub fn web_v1() {}\n')
            (root / 'crates/AGENTS.md').write_text('# Crates Layer\n')
            (root / 'crates/core/AGENTS.md').write_text(
                '# Core\n\n## 本地契约与同步点\n\n- **`core_v1`**: 保持稳定。\n'
            )
            (root / 'crates/web/AGENTS.md').write_text('# Web\n')
            (root / 'AGENTS.md').write_text(
                '[Crates](crates/AGENTS.md)\n[Core](crates/core/AGENTS.md)\n[Web](crates/web/AGENTS.md)\n\n'
                '| 代码改动 | 同步更新 |\n|---|---|\n'
                '| `crates/core/**` | [crates/core/AGENTS.md](crates/core/AGENTS.md) |\n'
                '| `ghost/removed/**` | [AGENTS.md](AGENTS.md) |\n'
            )
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'init')

            # Commit 2: 只修改 core 代码（不更新 core/AGENTS.md），并顺便更新 web/AGENTS.md 使其基线更新到最新
            (root / 'crates/core/src/lib.rs').write_text('pub fn core_v2() {}\n')
            (root / 'crates/web/AGENTS.md').write_text('# Web\nUpdated\n')
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'update core and web doc')

            res = self.run_tools('sync-plan', '--json', str(root))
            self.assertEqual(res.returncode, 0, res.stderr)
            plan = json.loads(res.stdout)

            by_doc = {t['doc']: t for t in plan['targets']}
            self.assertIn('crates/core/AGENTS.md', by_doc)
            self.assertIn('crates/AGENTS.md', by_doc)  # 公开入口 lib.rs 变更联动父层组篇
            self.assertNotIn('crates/web/AGENTS.md', by_doc)

            core_entry = by_doc['crates/core/AGENTS.md']
            self.assertIn('public_surface', core_entry['reasons'])
            self.assertIn('core_v1', core_entry['assertion_candidates'])
            self.assertTrue(any(r['pattern'] == 'ghost/removed/**' for r in plan['stale_mapping_rows']))

    def test_sync_plan_hierarchical_mapping_and_scope(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'groups/auth/api').mkdir(parents=True)
            (root / 'groups/billing/api').mkdir(parents=True)
            (root / 'groups/auth/api/login.py').write_text('def login(): pass\n')
            (root / 'groups/billing/api/pay.py').write_text('def pay(): pass\n')
            (root / '.github/workflows').mkdir(parents=True)
            (root / '.github/workflows/ci.yml').write_text('name: CI\n')
            (root / 'groups/AGENTS.md').write_text('# Groups\n')
            (root / 'groups/auth/AGENTS.md').write_text(
                '# Auth\n\n| 代码改动 | 同步更新 |\n|---|---|\n'
                '| `api/*.py` | [groups/AGENTS.md](../AGENTS.md) |\n'
                '| `/.github/workflows/` | [groups/auth/AGENTS.md](AGENTS.md) |\n'
            )
            (root / 'groups/billing/AGENTS.md').write_text('# Billing\n')
            (root / 'AGENTS.md').write_text(
                '[Auth](groups/auth/AGENTS.md)\n[Billing](groups/billing/AGENTS.md)\n'
            )
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'init')

            (root / 'groups/auth/api/login.py').write_text('def login_v2(): pass\n')
            (root / 'groups/billing/api/pay.py').write_text('def pay_v2(): pass\n')
            (root / '.github/workflows/ci.yml').write_text('name: Updated CI\n')
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'change both')

            res = self.run_tools('sync-plan', '--scope', 'groups/auth', '--json', str(root))
            self.assertEqual(res.returncode, 0, res.stderr)
            plan = json.loads(res.stdout)
            docs = {t['doc']: t for t in plan['targets']}
            self.assertEqual(set(docs), {'groups/AGENTS.md', 'groups/auth/AGENTS.md'})
            self.assertTrue(docs['groups/AGENTS.md']['outside_scope'])
            self.assertFalse(docs['groups/auth/AGENTS.md']['outside_scope'])
            self.assertIn('mapping:groups/auth/AGENTS.md#L5', docs['groups/AGENTS.md']['reasons'])
            self.assertEqual(plan['stale_mapping_rows'], [])

            res = self.run_tools('sync-plan', '--json', str(root))
            self.assertEqual(res.returncode, 0, res.stderr)
            docs = {t['doc']: t for t in json.loads(res.stdout)['targets']}
            self.assertIn('mapping:groups/auth/AGENTS.md#L6', docs['groups/auth/AGENTS.md']['reasons'])

            res = self.run_tools('audit-metrics', '--scope', 'groups/auth/api', '--json', str(root))
            self.assertEqual(res.returncode, 0, res.stderr)
            freshness = {row['doc']: row for row in json.loads(res.stdout)['freshness_matrix']}
            owner = freshness['groups/auth/AGENTS.md']
            self.assertTrue(owner['outside_scope'])
            self.assertEqual(owner['commits_in_window'], 2)

    def test_sync_plan_reports_cross_scope_mapping_from_targets_own_baseline(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'api').mkdir()
            (root / 'sdk').mkdir()
            first_source = root / 'api/first.py'
            second_source = root / 'api/second.py'
            first_source.write_text('first = 1\n')
            second_source.write_text('second = 1\n')
            (root / 'api/AGENTS.md').write_text('# API\n')
            sdk_doc = root / 'sdk/AGENTS.md'
            sdk_doc.write_text('# SDK\n')
            (root / 'AGENTS.md').write_text(
                '# Root\n\n| 代码改动 | 同步更新 |\n|---|---|\n'
                '| `api/*.py` | [SDK](sdk/AGENTS.md) |\n'
            )
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'baseline')
            first_source.write_text('first = 2\n')
            sdk_doc.write_text('# SDK\n\nReviewed API changes.\n')
            git(root, 'commit', '-am', 'change API and review SDK docs')
            sdk_baseline = git(root, 'rev-parse', 'HEAD').stdout.strip()
            second_source.write_text('second = 2\n')
            git(root, 'commit', '-am', 'change API again')

            result = self.run_tools('sync-plan', '--scope', 'api', '--json', str(root))
            self.assertEqual(result.returncode, 0, result.stderr)
            by_doc = {t['doc']: t for t in json.loads(result.stdout)['targets']}
            self.assertCountEqual(by_doc['api/AGENTS.md']['matched_changes'], ['api/first.py', 'api/second.py'])
            sdk = by_doc['sdk/AGENTS.md']
            self.assertTrue(sdk['outside_scope'])
            self.assertEqual(sdk['baseline'], sdk_baseline)
            self.assertEqual(sdk['matched_changes'], ['api/second.py'])
            self.assertIn('mapping:AGENTS.md#L5', sdk['reasons'])

    def test_sync_plan_includes_index_changes_canceled_in_worktree(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            source = root / 'app.py'
            source.write_text('x = 1\n')
            (root / 'AGENTS.md').write_text('# Map\n')
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'base')

            source.write_text('x = 2\n')
            git(root, 'add', 'app.py')
            source.write_text('x = 1\n')

            result = self.run_tools('sync-plan', '--json', str(root))
            self.assertEqual(result.returncode, 0, result.stderr)
            targets = json.loads(result.stdout)['targets']
            self.assertEqual([(t['doc'], t['matched_changes']) for t in targets], [('AGENTS.md', ['app.py'])])

    def test_sync_plan_non_git_degrades_gracefully(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Non-git\n')
            res = self.run_tools('sync-plan', '--json', str(root))
            self.assertEqual(res.returncode, 0, res.stderr)
            plan = json.loads(res.stdout)
            self.assertFalse(plan['git']['is_git_repo'])
            self.assertTrue(plan['git']['limitations'])

    def test_audit_metrics_freshness_matrix_and_weighted_loc(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'mod_a').mkdir()
            (root / 'data').mkdir()
            (root / 'mod_a/core.py').write_text('\n'.join(f'x_{i} = {i}' for i in range(100)) + '\n')
            (root / 'data/big.json').write_text('{\n' + ',\n'.join(f'  "k{i}": {i}' for i in range(100)) + '\n}\n')
            (root / 'mod_a/AGENTS.md').write_text('# Mod A\n')
            (root / 'AGENTS.md').write_text('[ModA](mod_a/AGENTS.md)\n')
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'init', env={
                'GIT_AUTHOR_DATE': '2026-01-01T00:00:00+0000',
                'GIT_COMMITTER_DATE': '2026-01-01T00:00:00+0000',
            })

            # 10 天后只改代码不改文档
            (root / 'mod_a/core.py').write_text('\n'.join(f'y_{i} = {i}' for i in range(100)) + '\n')
            git(root, 'add', 'mod_a/core.py')
            git(root, 'commit', '-m', 'churn mod_a', env={
                'GIT_AUTHOR_DATE': '2026-01-11T00:00:00+0000',
                'GIT_COMMITTER_DATE': '2026-01-11T00:00:00+0000',
            })

            res = self.run_tools('audit-metrics', '--since', '2025-01-01', '--json', str(root))
            self.assertEqual(res.returncode, 0, res.stderr)
            metrics = json.loads(res.stdout)
            matrix = {row['doc']: row for row in metrics['freshness_matrix']}
            self.assertEqual(matrix['mod_a/AGENTS.md']['commits_after_doc'], 1)
            self.assertAlmostEqual(matrix['mod_a/AGENTS.md']['lag_days'], 10.0, places=0)

            size_by_dir = {row['dir']: row for row in metrics['size_summary']}
            # Python (W=1.0, ~100 行) 应明显高于同约 102 行 JSON (W=0.08)
            self.assertGreater(size_by_dir['mod_a']['weighted_loc'], size_by_dir['data']['weighted_loc'] * 5)

    def test_ci_check_merge_base_isolation_and_strict_modes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            (root / 'a').mkdir()
            (root / 'b').mkdir()
            (root / 'a/one.py').write_text('x = 1\n')
            (root / 'b/two.py').write_text('y = 2\n')
            (root / 'a/AGENTS.md').write_text('# A\n')
            (root / 'b/AGENTS.md').write_text('# B\n')
            (root / 'AGENTS.md').write_text(
                '[A](a/AGENTS.md)\n[B](b/AGENTS.md)\n\n'
                '| 代码改动 | 同步更新 |\n|---|---|\n'
                '| `a/**` | [a/AGENTS.md](a/AGENTS.md) |\n'
                '| `b/**` | [b/AGENTS.md](b/AGENTS.md) |\n'
            )
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'base')

            # 从 main 拉出 feature 分支改 a/ 但没改 a/AGENTS.md
            git(root, 'checkout', '-b', 'feat')
            (root / 'a/one.py').write_text('x = 2\n')
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'feat change a')

            # 同时 main 上别人改了 b/ 且没改 b/AGENTS.md（测试 merge-base 隔离）
            git(root, 'checkout', 'main')
            (root / 'b/two.py').write_text('y = 99\n')
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'main change b')

            git(root, 'checkout', 'feat')
            warn_res = self.run_tools('ci-check', '--base', 'main', '--format', 'json', str(root))
            self.assertEqual(warn_res.returncode, 0, warn_res.stderr)
            ci_data = json.loads(warn_res.stdout)
            unsynced = {item['doc'] for item in ci_data['unsynced_docs']}
            self.assertEqual(unsynced, {'a/AGENTS.md'})  # b/AGENTS.md 被 merge-base 隔离，不误伤 PR

            strict_res = self.run_tools('ci-check', '--base', 'main', '--strict-mapping', '--format', 'github', str(root))
            self.assertEqual(strict_res.returncode, 1)
            self.assertIn('::error file=a/AGENTS.md', strict_res.stdout)

    def test_ci_check_fails_on_invalid_refs_or_inconsistent_checkout(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            doc = root / 'AGENTS.md'
            doc.write_text('# Map\n')
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'base')
            git(root, 'checkout', '-b', 'feature')
            doc.write_text('# Map\n\n[Missing](docs/missing.md)\n')
            git(root, 'commit', '-am', 'introduce broken link')
            git(root, 'checkout', 'main')

            for refs in (
                ('--base', 'missing'),
                ('--base', 'main', '--head', 'missing'),
                ('--base', 'main', '--head', 'feature'),
            ):
                with self.subTest(refs=refs):
                    res = self.run_tools('ci-check', *refs, '--strict-mapping', '--format', 'json', str(root))
                    self.assertEqual(res.returncode, 1, res.stderr)
                    self.assertEqual(json.loads(res.stdout)['blocking_errors'][0]['kind'], 'git_diff')
            self.assertEqual(git(root, 'branch', '--show-current').stdout.strip(), 'main')

            git(root, 'checkout', 'feature')
            res = self.run_tools('ci-check', '--base', 'main', '--head', 'feature', '--format', 'json', str(root))
            self.assertEqual(res.returncode, 1, res.stderr)
            self.assertEqual(json.loads(res.stdout)['blocking_errors'][0]['kind'], 'broken_link')

            doc.write_text('# Map\n')
            res = self.run_tools('ci-check', '--base', 'main', '--format', 'json', str(root))
            self.assertEqual(res.returncode, 1, res.stderr)
            self.assertEqual(json.loads(res.stdout)['blocking_errors'][0]['kind'], 'git_diff')

    def test_large_repo_performance_benchmark(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git(root, 'init', '-b', 'main')
            # 模拟大型 monorepo：50 模块 × 10 子目录 × 5 文件 = 2,500+ 文件，500+ 目录，51 篇 AGENTS.md
            nav_lines = ['# Root Map\n']
            mapping_lines = ['\n| 代码改动 | 同步更新 |', '|---|---|']
            modules = []
            for m in range(50):
                mod_dir = root / f'packages/mod_{m:02d}'
                mod_dir.mkdir(parents=True)
                modules.append(mod_dir)
                rel = mod_dir.relative_to(root).as_posix()
                nav_lines.append(f'- [mod_{m:02d}]({rel}/AGENTS.md)')
                mapping_lines.append(f'| `{rel}/**` | [模块]({rel}/AGENTS.md) |')
                (mod_dir / 'AGENTS.md').write_text(f'# Mod {m}\n\n`sub_00/file_0.ts`\n')
                for s in range(10):
                    sub_dir = mod_dir / f'sub_{s:02d}'
                    sub_dir.mkdir()
                    for f in range(5):
                        (sub_dir / f'file_{f}.ts').write_text(f'export const v_{f} = {f};\n')
            (root / 'AGENTS.md').write_text('\n'.join(nav_lines + mapping_lines) + '\n')
            git(root, 'add', '.')
            git(root, 'commit', '-m', 'baseline')
            for mod_dir in modules[:10]:
                doc = mod_dir / 'AGENTS.md'
                doc.write_text(doc.read_text() + '\nContract reviewed.\n')
                git(root, 'commit', '-m', 'review module', '--', str(doc))
            for mod_dir in modules:
                (mod_dir / 'sub_00/file_0.ts').write_text('export const v_0 = 99;\n')
            git(root, 'commit', '-am', 'change modules')

            t0 = time.monotonic()
            sync = self.run_tools('sync-plan', '--json', str(root))
            elapsed_sync = time.monotonic() - t0
            self.assertEqual(sync.returncode, 0, sync.stderr)
            plan = json.loads(sync.stdout)
            self.assertEqual(len({b['commit'] for b in plan['baselines'].values()}), 11)
            self.assertEqual(len(plan['targets']), 50)
            self.assertEqual(plan['stale_mapping_rows'], [])
            self.assertLess(elapsed_sync, 5.0, f'sync-plan too slow: {elapsed_sync:.2f}s')

            t0 = time.monotonic()
            chk = self.run_tools('audit-metrics', '--json', str(root))
            elapsed_metrics = time.monotonic() - t0
            self.assertEqual(chk.returncode, 0, chk.stderr)
            self.assertLess(elapsed_metrics, 5.0, f'audit-metrics too slow: {elapsed_metrics:.2f}s')

            chk_script = Path(__file__).resolve().parents[1] / 'scripts/check_agents_docs.sh'
            t1 = time.monotonic()
            res = subprocess.run(
                ['bash', str(chk_script), '--structure', '--json', str(root)],
                capture_output=True, text=True,
            )
            elapsed_check = time.monotonic() - t1
            self.assertEqual(res.returncode, 0, res.stderr)
            payload = json.loads(res.stdout)
            self.assertEqual(payload['doc_count'], 51)
            self.assertEqual(payload['errors'], [])
            self.assertLess(elapsed_check, 5.0, f'checker --structure too slow: {elapsed_check:.2f}s')


if __name__ == '__main__':
    unittest.main()
