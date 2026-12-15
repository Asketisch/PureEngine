import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

CHECK = Path(__file__).resolve().parents[1] / 'scripts/check_agents_docs.sh'


class CheckerTests(unittest.TestCase):
    def run_check(self, root, *args):
        return subprocess.run(['bash', str(CHECK), *args, str(root)], capture_output=True, text=True)

    def test_reachable_english_and_spaces(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            child = root / 'deep path' / 'nested'
            child.mkdir(parents=True)
            (root / 'AGENTS.md').write_text('[Guide](<deep path/nested/AGENTS.md>)\n')
            (child / 'AGENTS.md').write_text('# Local instructions\n')
            result = self.run_check(root)
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('[warn]', result.stdout)

    def test_broken_and_unreachable(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('[Missing](missing.md)\n')
            (root / 'child').mkdir()
            (root / 'child/AGENTS.md').write_text('# Child\n')
            result = self.run_check(root)
            self.assertEqual(result.returncode, 1)
            self.assertIn('死链', result.stdout)
            self.assertIn('无法从根篇访问', result.stdout)

    def test_gitfile_submodule_is_excluded(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            (root / 'module').mkdir()
            (root / 'module/.git').write_text('gitdir: elsewhere\n')
            (root / 'module/AGENTS.md').write_text('[Broken](bad)\n')
            self.assertEqual(self.run_check(root).returncode, 0)

    def make_flat(self, tmp, count):
        root = Path(tmp)
        (root / 'AGENTS.md').write_text('# Root\n')
        (root / 'pkg').mkdir()
        for i in range(count):
            (root / 'pkg' / f'f{i}.py').write_text('x = 1\n')
        return root

    def test_structure_flags_flat_directory(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self.make_flat(tmp, 21)
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn('[struct] pkg: 21', result.stdout)

    def test_structure_silent_below_threshold(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = self.run_check(self.make_flat(tmp, 10), '--structure')
            self.assertNotIn('[struct]', result.stdout)

    def test_structure_excludes_tests_generated_and_colocated(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self.make_flat(tmp, 0)
            for name in ('tests', 'target'):
                (root / name).mkdir()
                for i in range(25):
                    (root / name / f'f{i}.py').write_text('x = 1\n')
            for i in range(25):
                (root / 'pkg' / f'f{i}_test.py').write_text('x = 1\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('[struct]', result.stdout)

    def test_structure_off_by_default(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self.make_flat(tmp, 21)
            plain = self.run_check(root)
            self.assertNotIn('[struct]', plain.stdout)
            full = self.run_check(root, '--structure')
            self.assertIn('[struct]', full.stdout)
            self.assertEqual(
                [line for line in full.stdout.splitlines() if '[struct]' not in line],
                plain.stdout.splitlines())

    def test_structure_flags_root_clutter(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            for i in range(12):
                (root / f'script{i}.py').write_text('x = 1\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn('[struct] .: 仓库根直接平铺 12', result.stdout)

    def test_structure_flags_lonely_dir_but_spares_entries_nested_and_uniform(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            for parent, name in (('cmd/serv', 'main.go'), ('lonely', 'util.py'),
                                 ('wrap/deep', 'x.py'), ('wrap/deep/sub', 'y.py'),
                                 ('features/plan', 'plan.ts'), ('features/about', 'about.ts'),
                                 ('hub', 'a.ts'), ('hub', 'b.ts'), ('hub', 'c.ts'),
                                 ('hub/odd', 'x.ts')):
                (root / parent).mkdir(parents=True, exist_ok=True)
                (root / parent / name).write_text('x = 1\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn('[struct] lonely:', result.stdout)
            self.assertIn('[struct] hub/odd', result.stdout)  # 多文件目录旁的孤挂子目录应并入引用者
            self.assertIn('[struct] wrap: 仅含单个子目录(deep)的壳目录', result.stdout)
            self.assertNotIn('[struct] cmd', result.stdout)  # 构建入口不算孤儿
            self.assertNotIn('[struct] wrap/deep:', result.stdout)  # 有源子孙不算孤儿
            self.assertNotIn('[struct] features', result.stdout)  # 兄弟多为单文件属本地惯例

    def test_structure_skips_hidden_and_artifact_dirs(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            for parent in ('dist-visual/assets', '.test-results/real-machine', '.agents/x'):
                (root / parent).mkdir(parents=True)
                for i in range(21):
                    (root / parent / f'f{i}.js').write_text('x = 1\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('[struct]', result.stdout)

    def test_structure_reports_stale_backtick_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'real.md').write_text('# ok\n')
            (root / 'assets').mkdir()
            (root / 'assets/logo.svg').write_text('<svg/>\n')
            (root / 'src/stores').mkdir(parents=True)
            for name in ('ui.ts', 'bus.ts'):
                (root / 'src/stores' / name).write_text('export {}\n')
            for parent, files in (('pkg', ('local.rs', 'other.rs')),
                                  ('pkg/sub', ('nested.rs', 'more.rs')),
                                  ('pkg/lib', ('helper.ts',)),
                                  ('pkg/deep', ())):
                (root / parent).mkdir(parents=True, exist_ok=True)
                for name in files:
                    (root / parent / name).write_text('x\n')
            (root / 'AGENTS.md').write_text(
                '[Guide](real.md)\n[Pkg](pkg/AGENTS.md)\n\n'
                '`real.md`\n`ghost/missing.py`\n`ghost/also.py:42`\n`stores/ui.ts`\n')
            (root / 'pkg/AGENTS.md').write_text('[Deep](deep/AGENTS.md)\n\n`sub/nested.rs`\n')
            (root / 'pkg/deep/AGENTS.md').write_text(
                '# deep\n\n`lib/helper.ts`\n`assets/logo.svg`\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)  # advisory，不计错误
            self.assertIn('位置断言失效 -> ghost/missing.py', result.stdout)
            self.assertIn('位置断言失效 -> ghost/also.py', result.stdout)  # 行号后缀剥掉
            self.assertNotIn('位置断言失效 -> real.md', result.stdout)
            self.assertNotIn('位置断言失效 -> sub/nested.rs', result.stdout)  # 文档相对可解析
            self.assertNotIn('位置断言失效 -> lib/helper.ts', result.stdout)  # 祖先目录可解析
            self.assertNotIn('位置断言失效 -> assets/logo.svg', result.stdout)  # 仓库根可解析
            self.assertNotIn('位置断言失效 -> stores/ui.ts', result.stdout)  # src/ 前缀缩写可解析

    def test_structure_ignores_prose_and_placeholder_tokens(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text(
                '# Root\n\n`pnpm tauri dev`\n`<repo>/src`\n`目录/子目录`\n`docs/*`\n`vendor/x/y.py`\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('[struct]', result.stdout)

    def test_structure_root_at_threshold_is_silent(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            for i in range(10):
                (root / f'script{i}.py').write_text('x = 1\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('[struct]', result.stdout)
            self.assertNotIn('仓库根', result.stdout)

    def test_structure_keeps_source_dirs_that_only_share_an_artifact_prefix(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            (root / 'distribution').mkdir()
            for i in range(21):
                (root / 'distribution' / f'f{i}.py').write_text('x = 1\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn('[struct] distribution:', result.stdout)

    def test_structure_ignores_fenced_backtick_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text(
                '# Root\n\n```\n`ghost/fenced.py`\n```\n\n`ghost/live.py`\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('ghost/fenced.py', result.stdout)
            self.assertIn('位置断言失效 -> ghost/live.py', result.stdout)

    def test_structure_flags_directory_fanout_but_not_at_threshold(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            for name, count in (('wide', 16), ('ok', 15)):
                for i in range(count):
                    child = root / name / f'm{i}'
                    child.mkdir(parents=True)
                    (child / 'a.py').write_text('x = 1\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn('[struct] wide: 16 个直接子目录', result.stdout)
            self.assertNotIn('[struct] ok:', result.stdout)

    def test_nested_overload_under_overloaded_parent_is_reported(self):
        # 回归:旧版在上层超载时截断下钻,嵌套的平铺目录(如 zhuye-tools/src/builtins)被藏起来。
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            packed = root / 'packed'
            packed.mkdir()
            for i in range(21):
                (packed / f'f{i}.py').write_text('x = 1\n')
            for i in range(16):
                child = packed / f'm{i}'
                child.mkdir()
                (child / 'a.py').write_text('x = 1\n')
            inner = packed / 'm0' / 'inner'
            inner.mkdir()
            for j in range(21):
                (inner / f'g{j}.py').write_text('x = 1\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn('[struct] packed: 21 个直接源文件', result.stdout)
            self.assertIn('[struct] packed: 16 个直接子目录', result.stdout)
            self.assertIn('[struct] packed/m0/inner: 21 个直接源文件', result.stdout)

    def test_cargo_bin_single_file_is_not_a_lonely_dir(self):
        # 回归:src/bin/*.rs 是 Cargo 自动发现的构建目标,不是碎目录。
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            (root / 'crates/t/src/bin').mkdir(parents=True)
            (root / 'crates/t/src/lib.rs').write_text('pub fn a() {}\n')
            (root / 'crates/t/src/bin/tool.rs').write_text('fn main() {}\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('crates/t/src/bin', result.stdout)
            self.assertNotIn('壳目录', result.stdout)

    def test_rust_tests_submodule_file_is_not_source(self):
        # 回归:load/tests.rs 只是测试子模块,不能把 load/ 当成单源文件目录。
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            (root / 'crates/c/src/load').mkdir(parents=True)
            (root / 'crates/c/src/lib.rs').write_text('pub fn a() {}\n')
            (root / 'crates/c/src/load/tests.rs').write_text('#[test] fn t() {}\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('crates/c/src/load', result.stdout)

    def test_non_bin_single_file_dir_still_flagged(self):
        # 对照:普通单文件目录仍要报,且不把 crates/ 与 crates/t/ 误报为壳目录。
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            (root / 'crates/t/src/lonely').mkdir(parents=True)
            (root / 'crates/t/src/lib.rs').write_text('pub fn a() {}\n')
            (root / 'crates/t/src/lonely/util.rs').write_text('fn u() {}\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn('[struct] crates/t/src/lonely: 单源文件目录', result.stdout)
            self.assertNotIn('壳目录', result.stdout)

    def test_config_file_overrides_thresholds_and_exclusions(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n\n`docs/generated/api.md`\n')
            (root / 'pages').mkdir()
            for i in range(25):
                (root / 'pages' / f'p{i}.tsx').write_text('export default 1;\n')
            (root / 'legacy').mkdir()
            for i in range(22):
                (root / 'legacy' / f'l{i}.py').write_text('x = 1\n')
            (root / 'small').mkdir()
            for i in range(6):
                (root / 'small' / f's{i}.py').write_text('x = 1\n')
            (root / '.agents-map.json').write_text(json.dumps({
                'structure_exclude_dirs': ['pages'],
                'ignore_structure_paths': ['legacy'],
                'ignore_stale_paths': ['docs/generated/*'],
                'thresholds': {'min_sources': 5},
            }))
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('pages', result.stdout)
            self.assertNotIn('legacy', result.stdout)
            self.assertNotIn('docs/generated/api.md', result.stdout)
            self.assertIn('[struct] small: 6 个直接源文件(>5)', result.stdout)

    def test_default_scan_skips_hidden_and_venv_worktrees(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            for noisy in ('.venv/lib/pkg', '.worktrees/feat', 'out/tmp'):
                (root / noisy).mkdir(parents=True)
                (root / noisy / 'AGENTS.md').write_text('[Broken](missing.md)\n')
            result = self.run_check(root)
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('无法从根篇访问', result.stdout)
            self.assertNotIn('死链', result.stdout)

    def test_respects_gitignore_for_structure_and_docs(self):
        if not shutil.which('git'):
            self.skipTest('git not available')
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(['git', 'init'], cwd=root, check=True, capture_output=True)
            (root / '.gitignore').write_text('custom_gen/\n')
            (root / 'AGENTS.md').write_text('# Root\n')
            (root / 'custom_gen').mkdir()
            (root / 'custom_gen/AGENTS.md').write_text('# Ignored\n')
            for i in range(25):
                (root / 'custom_gen' / f'g{i}.py').write_text('x = 1\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('custom_gen', result.stdout)
            self.assertNotIn('无法从根篇访问', result.stdout)

    def test_paths_scope_filters_legacy_noise(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('[Ok](features/AGENTS.md)\n\n`ghost/root_old.py`\n')
            (root / 'legacy').mkdir()
            for i in range(25):
                (root / 'legacy' / f'old{i}.py').write_text('x = 1\n')
            (root / 'features/ok').mkdir(parents=True)
            (root / 'features/AGENTS.md').write_text('# Features\n')
            (root / 'features/ok/a.ts').write_text('export const a = 1;\n')
            (root / 'features/ok/b.ts').write_text('export const b = 2;\n')
            (root / 'features/over').mkdir(parents=True)
            for i in range(22):
                (root / 'features/over' / f'h{i}.ts').write_text('export const x = 1;\n')

            clean = self.run_check(root, '--structure', '--paths', 'features/ok/a.ts')
            self.assertEqual(clean.returncode, 0, clean.stdout)
            self.assertNotIn('legacy', clean.stdout)
            self.assertNotIn('features/over', clean.stdout)
            self.assertIn('ghost/root_old.py', clean.stdout)  # 祖先链根篇仍可检查失效路径

            scoped = self.run_check(root, '--structure', '--paths', 'features/over')
            self.assertEqual(scoped.returncode, 0, scoped.stdout)
            self.assertIn('[struct] features/over: 22', scoped.stdout)
            self.assertNotIn('legacy', scoped.stdout)

    def test_paths_scope_filters_document_findings_and_keeps_cross_scope_routes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('[Routing](routing/AGENTS.md)\n')
            for folder in ('routing', 'legacy', 'features', 'features/current'):
                (root / folder).mkdir()
            (root / 'routing/AGENTS.md').write_text(
                '[Current](../features/current/AGENTS.md)\n[Missing](old.py)\n'
            )
            (root / 'legacy/AGENTS.md').write_text('# Legacy\n' * 150)
            (root / 'legacy/CLAUDE.md').write_text('# Separate instructions\n')
            (root / 'features/current/AGENTS.md').write_text('# Current\n')
            (root / 'features/current/entry.py').touch()

            scoped = self.run_check(root, '--paths', 'features/current/entry.py')
            self.assertEqual(scoped.returncode, 0, scoped.stdout)
            for unrelated in ('old.py', 'legacy/', 'routing/AGENTS.md'):
                self.assertNotIn(unrelated, scoped.stdout)

            full = self.run_check(root)
            self.assertEqual(full.returncode, 1, full.stdout)
            for finding in ('old.py', '无法从根篇访问: legacy/AGENTS.md', '150 行', 'legacy/CLAUDE.md'):
                self.assertIn(finding, full.stdout)

            (root / 'features/AGENTS.md').write_text('[Missing](parent.py)\n')
            scoped = self.run_check(root, '--paths', 'features/current/entry.py')
            self.assertEqual(scoped.returncode, 1, scoped.stdout)
            self.assertIn('parent.py', scoped.stdout)
            self.assertNotIn('old.py', scoped.stdout)

    def test_structure_works_without_agents_docs(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'flat').mkdir()
            for i in range(22):
                (root / 'flat' / f'f{i}.py').write_text('x = 1\n')
            plain = self.run_check(root)
            self.assertEqual(plain.returncode, 1)
            struct_only = self.run_check(root, '--structure')
            self.assertEqual(struct_only.returncode, 0, struct_only.stdout)
            self.assertIn('[struct] flat: 22', struct_only.stdout)

    def test_camel_case_test_files_excluded(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            pkg = root / 'src/main/java/com/acme'
            pkg.mkdir(parents=True)
            for i in range(25):
                (pkg / f'Service{i}Test.java').write_text('class T {}\n')
                (pkg / f'Handler{i}Tests.cs').write_text('class T {}\n')
                (pkg / f'Api{i}IT.java').write_text('class T {}\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('[struct]', result.stdout)

    def test_stale_path_edge_cases_urls_ranges_cli_and_dirs(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'pkg').mkdir()
            (root / 'pkg/real.py').write_text('x = 1\n')
            (root / 'shared').mkdir()
            (root / 'shared/util.py').write_text('y = 2\n')
            (root / 'pkg/AGENTS.md').write_text(
                '# Pkg\n\n'
                '`https://example.com/a/b.html`\n'
                '`--config=cfg/app.yaml`\n'
                '`pkg/real.py:10-25`\n'
                '`pkg/real.py:10:4`\n'
                '`pkg/real.py#L3-L9`\n'
                '`../shared/util.py`\n'
                '`../shared/missing.py`\n'
                '`crates/deleted_dir/`\n'
                '`@acme/ui`\n'
            )
            (root / 'AGENTS.md').write_text('[Pkg](pkg/AGENTS.md)\n')
            result = self.run_check(root, '--structure')
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('example.com', result.stdout)
            self.assertNotIn('cfg/app.yaml', result.stdout)
            self.assertNotIn('pkg/real.py', result.stdout)
            self.assertNotIn('shared/util.py', result.stdout)
            self.assertNotIn('@acme/ui', result.stdout)
            self.assertIn('位置断言失效 -> ../shared/missing.py', result.stdout)
            self.assertIn('位置断言失效 -> crates/deleted_dir', result.stdout)

    def test_claude_md_conflict_detection_and_pointer_exemption(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('[Sub](sub/AGENTS.md)\n')
            (root / 'CLAUDE.md').write_text('@AGENTS.md\n')
            (root / 'sub').mkdir()
            (root / 'sub/AGENTS.md').write_text('# Sub\n')
            (root / 'sub/CLAUDE.md').write_text('\n'.join(f'Rule {i}' for i in range(10)) + '\n')
            result = self.run_check(root)
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn('sub/CLAUDE.md: 与 sub/AGENTS.md 并存且非精简指针', result.stdout)
            self.assertNotIn('CLAUDE.md: 与 AGENTS.md 并存', result.stdout)

    def test_reference_style_links_checked_and_traversed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'sub').mkdir()
            (root / 'sub/AGENTS.md').write_text('# Sub\n')
            (root / 'AGENTS.md').write_text(
                '[Sub Guide][sub-ref]\n\n[sub-ref]: sub/AGENTS.md\n'
            )
            result = self.run_check(root)
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertNotIn('无法从根篇访问', result.stdout)

    def test_shortcut_reference_and_balanced_inline_links(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'by-reference').mkdir()
            (root / 'by-reference/AGENTS.md').write_text('# Reference\n')
            (root / 'pkg(v2(beta))').mkdir()
            (root / 'pkg(v2(beta))/AGENTS.md').write_text('# Parentheses\n')
            (root / 'AGENTS.md').write_text(
                '[sub   guide]\n'
                '[Inline](pkg(v2(beta))/AGENTS.md "Title")\n'
                '![assets]\n\n'
                '[Sub Guide]: by-reference/AGENTS.md\n'
                '[assets]: missing-image.png\n'
                '[unused]: missing-doc.md\n'
            )
            result = self.run_check(root)
            self.assertEqual(result.returncode, 0, result.stdout)

    def test_multi_repo_workspace_boundary(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('[Repo A](repoA/)\n[Repo B](repoB/AGENTS.md)\n')
            for name in ('repoA', 'repoB'):
                (root / name / '.git').mkdir(parents=True)
                (root / name / 'AGENTS.md').write_text('# Subrepo\n')
                (root / name / 'internal').mkdir()
                (root / name / 'internal/AGENTS.md').write_text('[Broken](missing.md)\n')
            result = self.run_check(root, '--json')
            self.assertEqual(result.returncode, 0, result.stdout)
            payload = json.loads(result.stdout)
            self.assertTrue(payload['multi_repo_workspace'])
            self.assertEqual(payload['doc_count'], 1)
            self.assertEqual(payload['errors'], [])

    def test_json_output_format(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self.make_flat(tmp, 21)
            result = self.run_check(root, '--structure', '--json')
            self.assertEqual(result.returncode, 0, result.stdout)
            data = json.loads(result.stdout)
            self.assertEqual(data['doc_count'], 1)
            self.assertEqual(len(data['errors']), 0)
            self.assertTrue(any(item['kind'] == 'file_fanout' for item in data['structure']))

    def test_claude_md_dual_pointer_with_lessons_no_conflict(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'AGENTS.md').write_text('# Root\n')
            (root / 'LESSONS.md').write_text('# Lessons\n')
            (root / 'CLAUDE.md').write_text('@AGENTS.md\n@LESSONS.md\n')
            result = self.run_check(root, '--json')
            self.assertEqual(result.returncode, 0, result.stdout)
            data = json.loads(result.stdout)
            self.assertEqual(data['claude_conflicts'], [])
            self.assertEqual(data['warnings'], [])
            self.assertEqual(data['governance']['tier'], 'standard')

    def test_governance_docs_links_indexing_bloat_and_structure(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'src').mkdir()
            (root / 'src/real.py').write_text('x = 1\n')
            (root / 'docs/subsystems').mkdir(parents=True)
            (root / 'AGENTS.md').write_text(
                '# Root\n'
                '[Subsystems](docs/subsystems/README.md)\n'
                '[Lessons](LESSONS.md)\n'
            )
            (root / 'docs/subsystems/README.md').write_text(
                '# Subsystems\n[Routing](routing.md)\n'
            )
            (root / 'docs/subsystems/routing.md').write_text(
                '# Routing\n'
                '[Real](../../src/real.py)\n'
                '[Dead](../../src/missing.py)\n'
                'Uses `src/ghost.py`.\n'
            )
            (root / 'docs/subsystems/orphan.md').write_text('# Orphan\n')
            (root / 'docs/code-standards.md').write_text('# Standards\n[Broken](nope.md)\n')
            (root / 'LESSONS.md').write_text(
                '# Lessons\n'
                '[OldLink](deleted/old.md)\n'
                'Historical `deleted/removed.py`.\n'
                + '\n'.join(f'line {i}' for i in range(15))
                + '\n'
            )
            (root / '.agents-map.json').write_text(
                json.dumps({'governance': {'lessons_max_lines': 10}})
            )

            result = self.run_check(root, '--structure', '--json')
            self.assertEqual(result.returncode, 1, result.stdout)
            data = json.loads(result.stdout)
            err_docs = {(e['doc'], e['kind']) for e in data['errors']}
            self.assertIn(('docs/subsystems/routing.md', 'broken_link'), err_docs)
            self.assertIn(('docs/code-standards.md', 'broken_link'), err_docs)
            # LESSONS.md 的历史死链仅作 warning，不阻断
            self.assertNotIn(('LESSONS.md', 'broken_link'), err_docs)

            warn_kinds = {(w['doc'], w['kind']) for w in data['warnings']}
            self.assertIn(('LESSONS.md', 'lessons_broken_link'), warn_kinds)
            self.assertIn(('LESSONS.md', 'lessons_bloat'), warn_kinds)
            self.assertIn(('docs/subsystems/README.md', 'unindexed_subsystem'), warn_kinds)
            self.assertIn(('AGENTS.md', 'unlinked_governance'), warn_kinds)

            stale_docs = {s['path'] for s in data['structure'] if s['kind'] == 'stale_path'}
            self.assertIn('docs/subsystems/routing.md', stale_docs)
            self.assertNotIn('LESSONS.md', stale_docs)

    def test_governance_warnings_silent_under_unrelated_paths_scope(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'src').mkdir()
            (root / 'src/normal.py').write_text('x = 1\n')
            (root / 'src/other.py').write_text('y = 2\n')
            (root / 'AGENTS.md').write_text('# Root\n')
            (root / 'LESSONS.md').write_text('# Lessons\n' + 'line\n' * 50)
            (root / '.agents-map.json').write_text(
                json.dumps({'governance': {'lessons_max_lines': 10}})
            )
            result = self.run_check(root, '--structure', '--paths', 'src/normal.py', '--json')
            self.assertEqual(result.returncode, 0, result.stdout)
            data = json.loads(result.stdout)
            self.assertEqual(data['errors'], [])
            self.assertEqual(data['warnings'], [])
            self.assertEqual(data['structure'], [])

    def test_plural_tests_scripts_os_paths_bundle_dotdirs_and_sibling_examples(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'crates/host/src/mcp').mkdir(parents=True)
            (root / 'crates/host/src/mcp.rs').write_text('pub fn init() {}\n')
            (root / 'crates/host/src/mcp/elicitation_tests.rs').write_text('#[test] fn ok() {}\n')
            (root / 'crates/host/src/state/reload').mkdir(parents=True)
            (root / 'crates/host/src/state/reload.rs').write_text('mod smart_prompt;\n')
            (root / 'crates/host/src/state/reload/smart_prompt.rs').write_text('pub fn run() {}\n')
            (root / 'crates/host/src/state/reload/tests.rs').write_text('#[test] fn r() {}\n')
            (root / 'scripts').mkdir()
            (root / 'scripts/build.sh').write_text('#!/usr/bin/env bash\n')
            (root / 'scripts/helper.py').write_text('print(1)\n')
            (root / 'docs/guides').mkdir(parents=True)
            (root / 'docs/architecture').mkdir(parents=True)
            (root / 'docs/guides/user-guide.md').write_text('# Guide\n')
            (root / 'docs/AGENTS.md').write_text(
                '# Docs\nUse `../guides/user-guide.md`.\n'
            )
            (root / '.gitignore').write_text('.runtime/\n')
            (root / '.runtime/candidates').mkdir(parents=True)
            (root / 'AGENTS.md').write_text(
                '# Root\n'
                '[Docs](docs/AGENTS.md)\n'
                'OS `/usr/bin/cef/`, bundle `Contents/Frameworks/App.app`, '
                'runtime `.runtime/candidates`, missing `crates/host/missing.rs`.\n'
            )
            result = self.run_check(root, '--structure', '--json')
            self.assertEqual(result.returncode, 0, result.stdout)
            data = json.loads(result.stdout)
            kinds_paths = {(item['kind'], item['path']) for item in data['structure']}
            self.assertNotIn(('lonely_dir', 'crates/host/src/mcp'), kinds_paths)
            self.assertNotIn(('lonely_dir', 'crates/host/src/state/reload'), kinds_paths)
            self.assertNotIn(('lonely_dir', 'scripts'), kinds_paths)
            stale_targets = {item.get('target') for item in data['structure'] if item['kind'] == 'stale_path'}
            self.assertEqual(stale_targets, {'crates/host/missing.rs'})


if __name__ == '__main__':
    unittest.main()

if __name__ == '__main__':
    unittest.main()
