#!/usr/bin/env python3
"""AGENTS Map 脚本共享基础设施（仅依赖 Python 3 标准库）。

提供：
- `.agents-map.json` 项目级配置加载与默认值合并
- `.gitmodules` / 多仓工作区 / `.gitignore` 安全识别
- 目录剪枝与源码 / 测试文件识别
- `AGENTS.md` 树发现与最近祖先定位
"""
import configparser
import fnmatch
import json
import os
import re
import shutil
import subprocess
from pathlib import Path

DEFAULT_EXCLUDED = frozenset({
    '.git', 'target', 'node_modules', 'dist', 'build', 'vendor',
    '__pycache__', 'venv', '.venv', '.tox', '.worktrees', '.next',
    '.nuxt', '.cache', '.agents', '.pytest_cache', '.mypy_cache',
    '.ruff_cache', '.gradle', '.idea', '.vscode', 'out', 'Pods',
    'obj', 'third_party',
})

DEFAULT_STRUCT_EXCLUDE_DIRS = frozenset({
    'tests', 'test', 'spec', 'docs', 'examples', 'benches', 'migrations',
    '__tests__', 'e2e', 'fixtures', 'testdata', 'mocks', '__mocks__',
    '__snapshots__', 'stories', 'generated', 'gen', 'public', 'static',
    'assets', 'locales', 'i18n',
})

ARTIFACT_BASENAMES = ('dist', 'target', 'coverage')

SOURCE_EXTS = frozenset({
    '.rs', '.py', '.ts', '.tsx', '.js', '.jsx', '.mjs', '.mts', '.cts', '.cjs',
    '.vue', '.svelte', '.go', '.rb', '.java', '.kt', '.scala', '.dart', '.zig',
    '.c', '.h', '.cc', '.cxx', '.cpp', '.hpp', '.hh', '.hxx', '.mm', '.m',
    '.cs', '.swift', '.php',
})

# 测试文件：test_*、*_test.*、*_tests.*、*.test.*、*.spec.*、tests.rs、conftest.py 及驼峰 *Test/*Tests/*Spec/*IT
TEST_NAME_RE = re.compile(
    r'^(?:tests?\.|test_|conftest\.py$|.*[_\.-](?:tests?|specs?)\.|\w*_tests?\.)'
    r'|.*(?:Tests?|Spec|IT)\.(?:java|kt|scala|cs|swift|php)$'
)

SCRIPT_EXTS = frozenset({
    '.sh', '.bash', '.zsh', '.fish', '.ps1', '.bat', '.cmd',
})

# 各语言构建/模块入口文件干名，不算碎目录（restructure.md §6）。
ENTRY_STEMS = frozenset({
    'main', 'index', 'lib', 'mod', '__init__', '__main__',
    'doc', 'build', 'package-info', 'module-info',
})

# 目录名即入口约定：如 Cargo 自动发现 src/bin/*.rs。
ENTRY_DIRS = frozenset({'bin'})

# Java/Kotlin/C#/Go 与常见 workspace 容器层级，不当作异常壳目录误报。
CONVENTION_WRAPPER_NAMES = frozenset({
    'src', 'main', 'java', 'kotlin', 'scala', 'groovy', 'resources',
    'lib', 'libs', 'app', 'apps', 'pkg', 'pkgs', 'cmd', 'internal',
    'crates', 'packages', 'modules', 'services', 'plugins', 'extensions',
})

# 子目录本身是语言源根时，其父目录属于模块/包边界，不算壳目录。
SOURCE_ROOT_CHILD_NAMES = frozenset({'src', 'lib', 'include', 'app', 'pkg', 'internal'})

DEFAULT_THRESHOLDS = {
    'root_max_lines': 200,
    'doc_max_lines': 130,
    'min_sources': 20,
    'root_max_sources': 10,
    'max_child_dirs': 15,
}

DEFAULT_AUTONOMY = {
    'doc_sync': 'auto',
    'lessons_evolution': 'auto',
    'local_guard': 'auto',
    'global_guard': 'propose',
    'restructure': 'propose',
}

VALID_AUTONOMY_MODES = frozenset({'auto', 'propose', 'off'})

DEFAULT_GOVERNANCE = {
    'lessons_file': 'LESSONS.md',
    'standards_file': 'docs/code-standards.md',
    'subsystems_dir': 'docs/subsystems',
    'contributors_file': 'docs/contributors.md',
    'promotion_threshold': 3,
    'lessons_max_lines': 400,
    'rework_window_hours': 48,
    'large_commit_lines': 300,
    'retro_commit_interval': 20,
    'autonomy': dict(DEFAULT_AUTONOMY),
}

MANIFEST_FILES = frozenset({
    'Cargo.toml', 'package.json', 'pnpm-workspace.yaml', 'turbo.json',
    'pyproject.toml', 'setup.py', 'setup.cfg', 'go.mod', 'go.work',
    'pom.xml', 'build.gradle', 'build.gradle.kts', 'settings.gradle',
    'settings.gradle.kts', 'Package.swift', 'CMakeLists.txt', 'meson.build',
    'composer.json', 'Gemfile', 'Makefile', 'justfile',
})


def load_config(root: Path, config_path: Path | None = None) -> dict:
    """加载可选 `.agents-map.json` 配置并与默认值合并。"""
    cfg = {
        'exclude_dirs': set(DEFAULT_EXCLUDED),
        'exclude_paths': [],
        'structure_exclude_dirs': set(DEFAULT_STRUCT_EXCLUDE_DIRS),
        'ignore_structure_paths': [],
        'ignore_stale_paths': [],
        'respect_gitignore': True,
        'thresholds': dict(DEFAULT_THRESHOLDS),
        'governance': {
            **{k: v for k, v in DEFAULT_GOVERNANCE.items() if k != 'autonomy'},
            'autonomy': dict(DEFAULT_AUTONOMY),
        },
        'config_file': None,
        'config_error': None,
    }
    target = config_path if config_path is not None else root / '.agents-map.json'
    if not target.is_file():
        return cfg
    try:
        raw = json.loads(target.read_text(encoding='utf-8'))
    except (OSError, json.JSONDecodeError) as exc:
        cfg['config_error'] = f'{target}: 配置解析失败 ({exc})'
        return cfg
    if not isinstance(raw, dict):
        cfg['config_error'] = f'{target}: 顶层必须是 JSON 对象'
        return cfg

    cfg['config_file'] = str(target)
    for item in raw.get('exclude_dirs', []):
        if isinstance(item, str) and item.strip():
            norm = item.strip().strip('/')
            if '/' in norm:
                cfg['exclude_paths'].append(norm)
            else:
                cfg['exclude_dirs'].add(norm)
    for item in raw.get('structure_exclude_dirs', []):
        if isinstance(item, str) and item.strip():
            norm = item.strip().strip('/')
            if '/' in norm:
                cfg['ignore_structure_paths'].append(norm)
            else:
                cfg['structure_exclude_dirs'].add(norm)
    for key in ('ignore_structure_paths', 'ignore_stale_paths'):
        vals = raw.get(key, [])
        if isinstance(vals, list):
            cfg[key].extend(str(v).strip().strip('/') for v in vals if isinstance(v, str) and v.strip())
    if isinstance(raw.get('respect_gitignore'), bool):
        cfg['respect_gitignore'] = raw['respect_gitignore']
    raw_thresh = raw.get('thresholds', {})
    if isinstance(raw_thresh, dict):
        for k, default_v in DEFAULT_THRESHOLDS.items():
            val = raw_thresh.get(k)
            if isinstance(val, int) and not isinstance(val, bool) and val >= 0:
                cfg['thresholds'][k] = val

    raw_gov = raw.get('governance', {})
    if isinstance(raw_gov, dict):
        for key in ('lessons_file', 'standards_file', 'subsystems_dir', 'contributors_file'):
            val = raw_gov.get(key)
            if isinstance(val, str) and val.strip():
                cfg['governance'][key] = val.strip().strip('/')
        for key, min_val in (
            ('promotion_threshold', 1),
            ('lessons_max_lines', 0),
            ('rework_window_hours', 1),
            ('large_commit_lines', 1),
            ('retro_commit_interval', 1),
        ):
            val = raw_gov.get(key)
            if isinstance(val, int) and not isinstance(val, bool) and val >= min_val:
                cfg['governance'][key] = val
        raw_autonomy = raw_gov.get('autonomy', {})
        if isinstance(raw_autonomy, dict):
            for key in DEFAULT_AUTONOMY:
                val = raw_autonomy.get(key)
                if isinstance(val, str) and val.strip() in VALID_AUTONOMY_MODES:
                    cfg['governance']['autonomy'][key] = val.strip()
    return cfg


def parse_submodules(root: Path) -> set[str]:
    """读取 `.gitmodules` 中的 submodule 相对路径，失败时静默退回 INI 解析。"""
    gitmodules = root / '.gitmodules'
    if not gitmodules.is_file():
        return set()
    if shutil.which('git'):
        try:
            res = subprocess.run(
                ['git', 'config', '-f', str(gitmodules), '--get-regexp', r'\.path$'],
                capture_output=True, text=True, timeout=5,
            )
            if res.returncode == 0:
                return {
                    line.split(None, 1)[1].strip('/')
                    for line in res.stdout.splitlines()
                    if len(line.split(None, 1)) == 2
                }
        except (OSError, subprocess.SubprocessError):
            pass
    parser = configparser.ConfigParser()
    try:
        parser.read(gitmodules, encoding='utf-8')
        paths = set()
        for sec in parser.sections():
            if parser.has_option(sec, 'path'):
                paths.add(parser.get(sec, 'path').strip().strip('/'))
        return paths
    except (OSError, configparser.Error):
        return set()


def collect_git_ignored_dirs(root: Path) -> set[str]:
    """在 git 仓库中单次列出被 `.gitignore` 忽略的未跟踪目录，失败时返回空集。"""
    if not shutil.which('git'):
        return set()
    try:
        probe = subprocess.run(
            ['git', '-C', str(root), 'rev-parse', '--is-inside-work-tree'],
            capture_output=True, text=True, timeout=3,
        )
        if probe.returncode != 0 or probe.stdout.strip() != 'true':
            return set()
        res = subprocess.run(
            ['git', '-C', str(root), 'ls-files', '--others', '--ignored', '--exclude-standard', '--directory', '-z'],
            capture_output=True, timeout=5,
        )
        if res.returncode != 0:
            return set()
        ignored = set()
        for raw_entry in res.stdout.split(b'\x00'):
            if not raw_entry:
                continue
            entry = raw_entry.decode('utf-8', errors='replace')
            if entry.endswith('/'):
                ignored.add(entry.rstrip('/'))
        return ignored
    except (OSError, subprocess.SubprocessError):
        return set()


def is_multi_repo_workspace(root: Path) -> bool:
    """判断目录是否为不包含自身 `.git`、但直接子目录含多个独立 git 仓库的多仓工作区（模板 D）。"""
    if (root / '.git').exists():
        return False
    git_children = 0
    try:
        for entry in root.iterdir():
            if entry.is_dir() and not entry.name.startswith('.') and (entry / '.git').exists():
                git_children += 1
                if git_children >= 2:
                    return True
    except OSError:
        return False
    return False


def is_struct_artifact(name: str) -> bool:
    """结构扫描跳过的目录名：点开头或产物名本身及连字符变体（保留 distribution/ 等源码目录）。"""
    if name.startswith('.'):
        return True
    return any(name == stem or name.startswith(stem + '-') for stem in ARTIFACT_BASENAMES)


def matches_any_pattern(rel_posix: str, patterns: list[str]) -> bool:
    """检查相对路径是否精确命中或 glob 匹配任一模式。"""
    for pat in patterns:
        if rel_posix == pat or rel_posix.startswith(pat + '/') or fnmatch.fnmatch(rel_posix, pat):
            return True
    return False


class RepoFilter:
    """统一管理文档扫描与结构扫描的目录剪枝逻辑。"""

    def __init__(self, root: Path, cfg: dict | None = None):
        self.root = root.resolve()
        self.cfg = cfg if cfg is not None else load_config(self.root)
        self.submodules = parse_submodules(self.root)
        self.ignored_dirs = collect_git_ignored_dirs(self.root) if self.cfg['respect_gitignore'] else set()
        self.multi_repo_workspace = is_multi_repo_workspace(self.root)

    def _rel(self, path: Path) -> str:
        if path == self.root:
            return '.'
        return path.relative_to(self.root).as_posix()

    def is_doc_prunable(self, base: Path, name: str) -> bool:
        if name in self.cfg['exclude_dirs']:
            return True
        child = base / name
        # 跳过子模块或独立内嵌仓库（含 .git 文件或 .git 目录）
        if (child / '.git').exists():
            return True
        rel = self._rel(child)
        if rel in self.submodules or rel in self.ignored_dirs:
            return True
        return matches_any_pattern(rel, self.cfg['exclude_paths'])

    def is_struct_prunable(self, base: Path, name: str) -> bool:
        if self.is_doc_prunable(base, name):
            return True
        if name in self.cfg['structure_exclude_dirs'] or is_struct_artifact(name):
            return True
        return False

    def is_structure_path_ignored(self, rel_posix: str) -> bool:
        return matches_any_pattern(rel_posix, self.cfg['ignore_structure_paths'])


def discover_agents_docs(root: Path, repo_filter: RepoFilter) -> list[Path]:
    """按剪枝规则发现仓库内全部需要治理的 AGENTS.md（已排序）。"""
    docs = []
    for current, dirs, files in os.walk(root, followlinks=False):
        base = Path(current)
        dirs[:] = sorted(d for d in dirs if not repo_filter.is_doc_prunable(base, d))
        if 'AGENTS.md' in files:
            docs.append(base / 'AGENTS.md')
    docs.sort()
    return docs


def nearest_agents_doc(rel_posix: str, doc_dirs: set[str]) -> str | None:
    """给定相对仓库根的路径（文件或目录），向上找最近的 AGENTS.md 所在目录（'.' 表示根）。"""
    p = Path(rel_posix)
    cur = p if rel_posix == '.' else p.parent
    while True:
        key = '.' if cur == Path('.') else cur.as_posix()
        if key in doc_dirs:
            return key
        if key == '.':
            return None
        cur = cur.parent


def is_source_file(filename: str) -> bool:
    """判断文件名是否为非测试源文件。"""
    return Path(filename).suffix in SOURCE_EXTS and not TEST_NAME_RE.match(filename)


def is_convention_wrapper(base: Path, root: Path, child_name: str | None = None) -> bool:
    """判断单子目录容器是否属于语言/框架/包结构常规层级（如 src/main/java/... 或 pkg/src）。"""
    if base.name in CONVENTION_WRAPPER_NAMES:
        return True
    if child_name and child_name in SOURCE_ROOT_CHILD_NAMES:
        return True
    rel_parts = base.relative_to(root).parts
    # JVM 包前缀链检测：如 src/main/java/com/acme/pkg
    jvm_markers = {'java', 'kotlin', 'scala', 'groovy'}
    if any(part in jvm_markers for part in rel_parts[:-1]):
        return True
    return False


def is_governance_doc_rel(rel_posix: str, cfg: dict) -> bool:
    """判断相对仓库根路径是否属于受治理的约束体系文档（非 AGENTS.md）。"""
    gov = cfg['governance']
    norm = rel_posix.strip().strip('/')
    if norm in (gov['lessons_file'], gov['standards_file'], gov['contributors_file']):
        return True
    sub_dir = gov['subsystems_dir']
    if sub_dir and norm.startswith(sub_dir + '/') and norm.endswith('.md'):
        return True
    return False


def discover_governance_docs(root: Path, cfg: dict | None = None) -> dict:
    """按存在性探测仓库内已落地的约束与治理文档，并推断当前有机演进阶段。"""
    resolved_root = root.resolve()
    eff_cfg = cfg if cfg is not None else load_config(resolved_root)
    gov = eff_cfg['governance']

    def _opt_file(rel: str) -> Path | None:
        if not rel:
            return None
        cand = resolved_root / rel
        return cand if cand.is_file() else None

    lessons = _opt_file(gov['lessons_file'])
    standards = _opt_file(gov['standards_file'])
    contributors = _opt_file(gov['contributors_file'])

    sub_dir = resolved_root / gov['subsystems_dir'] if gov['subsystems_dir'] else None
    subsystems_index: Path | None = None
    subsystems: list[Path] = []
    if sub_dir is not None and sub_dir.is_dir():
        idx = sub_dir / 'README.md'
        if idx.is_file():
            subsystems_index = idx
        subsystems = sorted(
            p for p in sub_dir.glob('*.md')
            if p.is_file() and p.name != 'README.md'
        )

    agent_setup = [
        resolved_root / '.agents' / name
        for name in ('setup', 'resume')
        if (resolved_root / '.agents' / name).is_file()
    ]

    has_root_agents = (resolved_root / 'AGENTS.md').is_file()
    has_claude_md = (resolved_root / 'CLAUDE.md').is_file()

    if contributors or agent_setup:
        tier = 'full'
    elif lessons or standards or subsystems or subsystems_index:
        tier = 'standard'
    elif has_root_agents:
        tier = 'lite'
    else:
        tier = 'none'

    all_files: list[Path] = []
    for item in (lessons, standards, contributors, subsystems_index):
        if item is not None:
            all_files.append(item)
    all_files.extend(subsystems)

    def _rel(p: Path | None) -> str | None:
        return p.relative_to(resolved_root).as_posix() if p is not None else None

    return {
        'lessons': lessons,
        'standards': standards,
        'contributors': contributors,
        'subsystems_index': subsystems_index,
        'subsystems': subsystems,
        'agent_setup': agent_setup,
        'all_files': all_files,
        'lessons_rel': _rel(lessons),
        'standards_rel': _rel(standards),
        'contributors_rel': _rel(contributors),
        'subsystems_index_rel': _rel(subsystems_index),
        'subsystems_rels': [p.relative_to(resolved_root).as_posix() for p in subsystems],
        'agent_setup_rels': [p.relative_to(resolved_root).as_posix() for p in agent_setup],
        'has_root_agents': has_root_agents,
        'has_claude_md': has_claude_md,
        'inferred_tier': tier,
    }
