#!/usr/bin/env python3
"""AGENTS Map 确定性工程工具链（仅依赖 Python 3 标准库）。

提供面向 Harness 自主注入、大型项目与 CI 的五个子命令：
- pulse         : 统一高速感知引擎（状态/增量漂移/结构/慢环触发 → 静默或输出 auto_apply/propose 动作）
- retro-scan    : 进化慢环扫描器（水位线后 git 返工/绕过挖掘 + LESSONS.md 三振待晋升与膨胀解析）
- sync-plan     : 收集各 AGENTS.md / docs/subsystems/*.md 独立基线与 diff，计算三层信号路由
- audit-metrics : 产出高变更目录 × 文档新鲜度矩阵 + 子树加权代码量 + 约束治理健康摘要
- ci-check      : 面向 PR / CI 的零 LLM 门禁（链接/可达性/失效断言 + PR 映射与子系统漂移检查）
"""
import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from bisect import bisect_left
from pathlib import Path
from urllib.parse import unquote, urlsplit

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from agents_map_common import (  # noqa: E402
    MANIFEST_FILES,
    RepoFilter,
    SCRIPT_EXTS,
    TEST_NAME_RE,
    discover_agents_docs,
    discover_governance_docs,
    is_governance_doc_rel,
    is_source_file,
    load_config,
    matches_any_pattern,
    nearest_agents_doc,
)
from check_agents_docs import extract_link_targets, run_check  # noqa: E402

# splitting.md 语言密度系数表（以 Rust/Python = 1.0 为基线）
LANG_WEIGHTS = {
    'C': 1.1,
    'Rust': 1.0, 'Python': 1.0, 'Ruby': 1.0,
    'TypeScript': 0.9, 'Swift': 0.9,
    'Go': 0.8, 'JavaScript': 0.8, 'C++': 0.8, 'CPP': 0.8, 'PHP': 0.8,
    'C#': 0.7, 'CSharp': 0.7, 'Kotlin': 0.7, 'Java': 0.7, 'Scala': 0.7,
    'Dart': 0.8, 'Zig': 0.9, 'Vue': 0.7, 'Svelte': 0.7,
    'HTML': 0.25, 'CSS': 0.25, 'SCSS': 0.25, 'SQL': 0.3,
    'JSON': 0.08, 'YAML': 0.08, 'TOML': 0.05, 'XML': 0.08,
    'Markdown': 0.0,
}

EXT_TO_LANG = {
    '.c': 'C', '.h': 'C',
    '.rs': 'Rust', '.py': 'Python', '.rb': 'Ruby',
    '.ts': 'TypeScript', '.tsx': 'TypeScript', '.mts': 'TypeScript', '.cts': 'TypeScript',
    '.swift': 'Swift',
    '.go': 'Go',
    '.js': 'JavaScript', '.jsx': 'JavaScript', '.mjs': 'JavaScript', '.cjs': 'JavaScript',
    '.cpp': 'C++', '.cc': 'C++', '.cxx': 'C++', '.hpp': 'C++', '.hh': 'C++', '.hxx': 'C++', '.mm': 'C++', '.m': 'C',
    '.php': 'PHP',
    '.cs': 'C#', '.kt': 'Kotlin', '.kts': 'Kotlin', '.java': 'Java', '.scala': 'Scala',
    '.dart': 'Dart', '.zig': 'Zig', '.vue': 'Vue', '.svelte': 'Svelte',
    '.html': 'HTML', '.htm': 'HTML', '.css': 'CSS', '.scss': 'SCSS', '.sql': 'SQL',
    '.json': 'JSON', '.yaml': 'YAML', '.yml': 'YAML', '.toml': 'TOML', '.xml': 'XML',
    '.md': 'Markdown',
}

ENTRY_FILE_NAMES = frozenset({
    'lib.rs', 'mod.rs', 'main.rs',
    'index.ts', 'index.tsx', 'index.js', 'index.jsx', 'index.mjs', 'index.mts',
    '__init__.py', 'doc.go', 'Package.swift', 'composer.json',
})

TOP_LEVEL_WATCH_DIRS = ('scripts/', 'tests/', 'sdks/', '.github/', 'docs/')

LINK_OR_CODE_RE = re.compile(r'\[[^\]]*\]\(([^)\s]+)\)|`([^`\n]+)`')
BOLD_OR_CODE_RE = re.compile(r'\*\*([^*\n]+)\*\*|`([^`\n]+)`')

LOCK_OR_GENERATED_NAMES = frozenset({
    'package-lock.json', 'pnpm-lock.yaml', 'yarn.lock', 'Cargo.lock',
    'go.sum', 'poetry.lock', 'uv.lock', 'composer.lock', 'Gemfile.lock',
    'Podfile.lock',
})

WATERMARK_RE = re.compile(
    r'<!--\s*reviewed-through\s*:\s*([0-9a-fA-F]{7,40})(?:\s*\(([^)]+)\))?\s*-->'
)
ARCHIVE_SECTION_RE = re.compile(
    r'moved to (?:the )?code standards|promoted|retired|superseded|archived|已晋升|已归档|已退场',
    re.IGNORECASE,
)
SEEN_RE = re.compile(
    r'(?:Seen|复现|出现)\s*(\d+)\s*(?:[×xX]|次)\s*(?:\(([^)]*)\))?',
    re.IGNORECASE,
)
DATE_TOKEN_RE = re.compile(r'\b(?:\d{4}-\d{2}-\d{2}|\d{2}-\d{2})\b')
ALREADY_MOVED_RE = re.compile(
    r'(?:moved to|is in) (?:the )?code standards|see \[moved to the code standards\]|已晋升至|已移入永久规范',
    re.IGNORECASE,
)
REVERT_RE = re.compile(r'^(?:revert\b|回退[:：])|this reverts commit\b', re.IGNORECASE)
FIX_SUBJECT_RE = re.compile(
    r'\b(?:fix(?:es|ed|ing)?|bug|hotfix|revert|regress(?:ion)?|repair|broken|oops|follow-?up|retry|patch)\b'
    r'|修复|修补|回退|返工|兜底|误报|漏掉|回归',
    re.IGNORECASE,
)
VERIFICATION_RECORD_RE = re.compile(
    r'\b(?:test(?:s|ed|ing)?|spec|vet|lint|build|check(?:s|ed)?|verif(?:y|ied|ication)|pass(?:ed)?|green|red|fail(?:ed|s)?|ok|not run|ran|running|pytest|unittest|vitest|jest|cargo test|go test|npm test)\b'
    r'|验证|测试|单测|通过|未运行|未执行|回归|构建|自检',
    re.IGNORECASE,
)
BYPASS_PATTERNS = (
    (re.compile(r'same on (?:origin/)?main|fails? (?:the )?same on (?:origin/)?main|在\s*(?:origin/)?main\s*上也挂', re.I), 'fails_same_on_main'),
    (re.compile(r'still running at push|still running\b|result follows|run later|测试还在跑|回头补上|稍后补', re.I), 'unfinished_verification'),
    (re.compile(r'--no-verify|skip(?:ped|ping)?\s+tests?|跳过测试|跳过检查', re.I), 'skipped_checks'),
    (re.compile(r'(?:raise|bump|increase)\w*\s+(?:the\s+)?(?:size\s+|script\s+|alloc\s+)?budget|调高.*(?:上限|预算)', re.I), 'budget_raised'),
)
CI_FOLLOWUP_RE = re.compile(
    r'\b(?:fix(?:es|ed|ing)?\s+(?:ci|lint|fmt|gofmt|format|guard|tests?|build|flake)|gofmt|red on (?:main|ci))\b'
    r'|^(?:fix|chore)\([^)]*\b(?:ci|lint|fmt|test|gate|build|docs-gate)\b[^)]*\)\s*:'
    r'|修复\s*(?:ci|lint|格式|单测|守卫|构建)',
    re.IGNORECASE,
)

DOC_OR_DATA_EXTS = frozenset({
    '.md', '.mdx', '.txt', '.rst', '.svg', '.png', '.jpg', '.jpeg', '.ico', '.icns',
})


def _run_git(root: Path, args: list[str], binary: bool = False, timeout: int = 15):
    if not shutil.which('git'):
        return None
    try:
        return subprocess.run(
            ['git', '-C', str(root), *args],
            capture_output=True,
            text=not binary,
            timeout=timeout,
        )
    except (OSError, subprocess.SubprocessError):
        return None


def get_git_status_info(root: Path) -> dict:
    """探测 git 仓库可用性、HEAD 与浅克隆状态。"""
    info = {
        'is_git_repo': False,
        'has_head': False,
        'is_shallow': False,
        'limitations': [],
    }
    res = _run_git(root, ['rev-parse', '--is-inside-work-tree'])
    if not res or res.returncode != 0 or res.stdout.strip() != 'true':
        info['limitations'].append('非 git 仓库或 git 不可用，缺失提交基线与历史变更集，需退化为全量审查')
        return info
    info['is_git_repo'] = True

    head_res = _run_git(root, ['rev-parse', '--verify', 'HEAD'])
    if head_res and head_res.returncode == 0:
        info['has_head'] = True
    else:
        info['limitations'].append('仓库尚无提交记录（无 HEAD），仅检查暂存区与工作区文件')

    shallow_res = _run_git(root, ['rev-parse', '--is-shallow-repository'])
    if shallow_res and shallow_res.returncode == 0 and shallow_res.stdout.strip() == 'true':
        info['is_shallow'] = True
        info['limitations'].append('浅克隆仓库（shallow clone），历史可能不完整，请勿报告全面覆盖')
    return info


def batch_doc_baselines(root: Path, doc_rels: list[str]) -> dict[str, dict | None]:
    """用单次 git log 批量获取所有已跟踪 AGENTS.md 的最近一次修改提交。"""
    result: dict[str, dict | None] = {rel: None for rel in doc_rels}
    if not doc_rels:
        return result

    ls_res = _run_git(root, ['ls-files', '-z', '--', *doc_rels], binary=True)
    if not ls_res or ls_res.returncode != 0:
        return result
    tracked = {
        p.decode('utf-8', errors='replace')
        for p in ls_res.stdout.split(b'\x00')
        if p
    }
    remaining = set(tracked)
    if not remaining:
        return result

    try:
        proc = subprocess.Popen(
            ['git', '-C', str(root), 'log', '--format=__CMT__%H\t%ct', '--name-only', '-z', '--', *sorted(tracked)],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        )
    except OSError:
        return result

    cur_hash: str | None = None
    cur_ts: int | None = None
    buf = b''
    try:
        assert proc.stdout is not None
        while remaining:
            chunk = proc.stdout.read(65536)
            if not chunk:
                break
            buf += chunk
            parts = buf.split(b'\x00')
            buf = parts.pop()
            for raw in parts:
                token = raw.decode('utf-8', errors='replace').lstrip('\n')
                if not token:
                    continue
                if token.startswith('__CMT__'):
                    meta = token[7:].split('\t', 1)
                    cur_hash = meta[0]
                    cur_ts = int(meta[1]) if len(meta) > 1 and meta[1].isdigit() else None
                elif cur_hash and token in remaining:
                    result[token] = {'commit': cur_hash, 'timestamp': cur_ts}
                    remaining.remove(token)
                    if not remaining:
                        break
        if buf and remaining:
            token = buf.decode('utf-8', errors='replace').lstrip('\n')
            if token and not token.startswith('__CMT__') and cur_hash and token in remaining:
                result[token] = {'commit': cur_hash, 'timestamp': cur_ts}
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
        else:
            proc.wait()
    return result


def parse_git_diff_raw(raw_bytes: bytes) -> list[dict]:
    """解析 `git diff --raw -z` 输出，精确提取 mode、status、old_path、new_path。"""
    tokens = [t.decode('utf-8', errors='replace') for t in raw_bytes.split(b'\x00')]
    entries = []
    i = 0
    n = len(tokens)
    while i < n:
        meta = tokens[i]
        if not meta:
            i += 1
            continue
        if not meta.startswith(':'):
            i += 1
            continue
        cols = meta[1:].split()
        if len(cols) < 5:
            i += 1
            continue
        old_mode, new_mode, _, _, status = cols[:5]
        is_submodule = (old_mode == '160000' or new_mode == '160000')
        if status.startswith(('R', 'C')) and i + 2 < n:
            old_path, new_path = tokens[i + 1], tokens[i + 2]
            i += 3
        elif i + 1 < n:
            old_path, new_path = None, tokens[i + 1]
            i += 2
        else:
            break
        entries.append({
            'status': status,
            'old_path': old_path,
            'new_path': new_path,
            'is_submodule': is_submodule,
        })
    return entries


def is_excluded_rel_path(rel_posix: str, repo_filter: RepoFilter) -> bool:
    """判断相对仓库根的文件路径是否落在排除目录或 submodule 内部。"""
    if matches_any_pattern(rel_posix, repo_filter.cfg['exclude_paths']):
        return True
    for sm in repo_filter.submodules:
        if rel_posix == sm or rel_posix.startswith(sm + '/'):
            return True
    for ign in repo_filter.ignored_dirs:
        if rel_posix == ign or rel_posix.startswith(ign + '/'):
            return True
    parts = rel_posix.split('/')[:-1]
    if any(part in repo_filter.cfg['exclude_dirs'] for part in parts):
        return True
    return False


def glob_to_regex(pattern: str) -> re.Pattern:
    """将常见路径 glob（含 ** 与尾部 /）编译为正则。"""
    pat = pattern.strip().removeprefix('./').removeprefix('/')
    if pat.endswith('/'):
        pat += '**'
    if '*' not in pat and '?' not in pat:
        # 既匹配精确文件也匹配以此命名的目录前缀
        return re.compile('^' + re.escape(pat) + '(?:/.*)?$')
    i = 0
    out = ['^']
    n = len(pat)
    while i < n:
        if pat[i:i + 3] == '**/':
            out.append('(?:.*/)?')
            i += 3
        elif pat[i:i + 2] == '**':
            out.append('.*')
            i += 2
        elif pat[i] == '*':
            out.append('[^/]*')
            i += 1
        elif pat[i] == '?':
            out.append('[^/]')
            i += 1
        else:
            out.append(re.escape(pat[i]))
            i += 1
    out.append('$')
    return re.compile(''.join(out))


def _resolve_doc_target(raw_target: str, source_doc: Path, root: Path, cfg: dict | None = None) -> str | None:
    """将映射表目标解析为相对仓库根的 AGENTS.md 或受治理约束文档路径。"""
    t = raw_target.strip().strip('<>').split('#')[0].split('?')[0].rstrip('/')
    if not t or '://' in t or t.startswith('mailto:'):
        return None
    cand = (root / t.lstrip('/')) if t.startswith('/') else (source_doc.parent / t)
    resolved = cand.resolve()
    if not (resolved == root or resolved.is_relative_to(root)):
        return None
    if resolved.is_dir():
        resolved = resolved / 'AGENTS.md'
    elif resolved.name != 'AGENTS.md' and not resolved.suffix:
        resolved = resolved / 'AGENTS.md'
    rel = resolved.relative_to(root).as_posix()
    if resolved.name == 'AGENTS.md':
        return rel
    if cfg is not None and is_governance_doc_rel(rel, cfg):
        return rel
    return None


def parse_mapping_tables(root: Path, docs: list[Path], cfg: dict | None = None) -> list[dict]:
    """从根篇及各级路由篇中解析「代码改动 → 同步更新」映射表（支持 P2 分级路由与子系统文档）。"""
    rules = []
    for doc in docs:
        try:
            lines = doc.read_text(encoding='utf-8').splitlines()
        except OSError:
            continue
        doc_rel = doc.relative_to(root).as_posix()
        doc_dir_rel = '' if doc.parent == root else doc.parent.relative_to(root).as_posix()
        i = 0
        while i < len(lines) - 1:
            line = lines[i].strip()
            sep = lines[i + 1].strip()
            if line.startswith('|') and sep.startswith('|') and '-' in sep and re.match(r'^\|[\s:|\-]+\|$', sep):
                headers = [h.strip().lower() for h in line.strip('|').split('|')]
                is_mapping_header = (
                    len(headers) >= 2
                    and any(k in headers[0] for k in ('代码改动', 'code change', '变更', '改动', '路径', 'path'))
                    and any(k in headers[1] for k in ('同步', '更新', 'sync', 'target', 'agents', 'doc'))
                )
                if is_mapping_header:
                    j = i + 2
                    while j < len(lines) and lines[j].strip().startswith('|'):
                        row_line = lines[j].strip()
                        cols = [c.strip() for c in row_line.strip('|').split('|')]
                        if len(cols) >= 2:
                            left, right = cols[0], cols[1]
                            patterns = [m for m in re.findall(r'`([^`\n]+)`', left) if m.strip()]
                            targets = []
                            for link_m in LINK_OR_CODE_RE.finditer(right):
                                raw_t = link_m.group(1) or link_m.group(2)
                                if not raw_t:
                                    continue
                                norm_t = _resolve_doc_target(raw_t, doc, root, cfg)
                                if norm_t and norm_t not in targets:
                                    targets.append(norm_t)
                            if patterns and targets:
                                normalized_pats = []
                                for p in patterns:
                                    p_clean = p.strip()
                                    root_relative = p_clean.startswith('/')
                                    explicit_local = p_clean.startswith('./')
                                    p_clean = p_clean.removeprefix('./').removeprefix('/')
                                    if doc_dir_rel and not root_relative and (
                                        explicit_local or (p_clean != doc_dir_rel and not p_clean.startswith(doc_dir_rel + '/'))
                                    ):
                                        p_clean = f'{doc_dir_rel}/{p_clean}'
                                    normalized_pats.append({
                                        'raw': p,
                                        'effective': p_clean,
                                        'regex': glob_to_regex(p_clean),
                                    })
                                rules.append({
                                    'source_doc': doc_rel,
                                    'line': j + 1,
                                    'left': left,
                                    'patterns': normalized_pats,
                                    'targets': targets,
                                })
                        j += 1
                    i = j
                    continue
            i += 1
    return rules


def _build_subsystem_source_index(
    root: Path,
    gov_docs: dict,
    repo_filter: RepoFilter,
) -> tuple[dict[str, list[str]], dict[str, list[str]]]:
    """解析 docs/subsystems/*.md 中的本地源码链接，建立 source -> [subsystem_doc] 反向索引。"""
    file_index: dict[str, set[str]] = {}
    dir_index: dict[str, set[str]] = {}
    sub_dir_prefix = repo_filter.cfg['governance']['subsystems_dir'].strip('/')

    for sub_doc in gov_docs['subsystems']:
        sub_rel = sub_doc.relative_to(root).as_posix()
        try:
            content = sub_doc.read_text(encoding='utf-8')
        except OSError:
            continue
        for target in extract_link_targets(content):
            url = urlsplit(target)
            if url.scheme or url.netloc or target.startswith('#'):
                continue
            path = unquote(url.path)
            if not path:
                continue
            dest = (root / path.lstrip('/') if path.startswith('/') else sub_doc.parent / path).resolve()
            if not (dest == root or dest.is_relative_to(root)) or not dest.exists():
                continue
            src_rel = dest.relative_to(root).as_posix()
            if src_rel == '.' or src_rel == sub_rel:
                continue
            if sub_dir_prefix and (src_rel == sub_dir_prefix or src_rel.startswith(sub_dir_prefix + '/')):
                continue
            if is_governance_doc_rel(src_rel, repo_filter.cfg) or src_rel == 'AGENTS.md' or src_rel.endswith('/AGENTS.md'):
                continue
            if is_excluded_rel_path(src_rel, repo_filter):
                continue
            if dest.is_dir():
                dir_index.setdefault(src_rel, set()).add(sub_rel)
            else:
                file_index.setdefault(src_rel, set()).add(sub_rel)

    return (
        {k: sorted(v) for k, v in file_index.items()},
        {k: sorted(v) for k, v in dir_index.items()},
    )


def _match_subsystem_links(
    rel_posix: str,
    subsystem_index: tuple[dict[str, list[str]], dict[str, list[str]]] | None,
) -> list[str]:
    """根据源码文件路径查找链接了它的横向子系统参考文档。"""
    if not subsystem_index or not rel_posix:
        return []
    file_index, dir_index = subsystem_index
    matched: set[str] = set()
    if rel_posix in file_index:
        matched.update(file_index[rel_posix])
    if dir_index:
        cur = Path(rel_posix).parent
        while cur != Path('.'):
            key = cur.as_posix()
            if key in dir_index:
                matched.update(dir_index[key])
            cur = cur.parent
    return sorted(matched)


def extract_assertion_candidates(doc_path: Path, limit: int = 25) -> list[str]:
    """提取文档「契约/同步点/禁止事项」小节下的加粗断言与反引号标识符清单，供 Agent 做信号 3 核查。"""
    try:
        lines = doc_path.read_text(encoding='utf-8').splitlines()
    except OSError:
        return []
    in_section = False
    seen = set()
    candidates = []
    for ln in lines:
        stripped = ln.strip()
        if stripped.startswith('#'):
            lower = stripped.lower()
            in_section = any(
                k in lower for k in (
                    '契约', '同步点', '禁止', '约束', '不变量',
                    'contract', 'forbidden', 'prohibit', 'invariant',
                    'responsibilit', 'constraint', 'boundary', 'failure',
                    'compatib', 'source of truth',
                )
            )
            continue
        if not in_section:
            continue
        for m in BOLD_OR_CODE_RE.finditer(ln):
            val = (m.group(1) or m.group(2) or '').strip().strip('`').strip()
            if val and len(val) >= 2 and val not in seen:
                seen.add(val)
                candidates.append(val)
                if len(candidates) >= limit:
                    return candidates
    return candidates


def is_public_entry_file(rel_posix: str, doc_dir: str | None = None) -> bool:
    name = Path(rel_posix).name
    if name == 'mod.rs' and doc_dir is not None:
        # Rust 深层子模块 mod.rs 仅在其直接位于归属文档根目录或其 src/ 下时才视为该文档公开入口
        parent = Path(rel_posix).parent.as_posix()
        allowed = {doc_dir, f'{doc_dir}/src'} if doc_dir != '.' else {'.', 'src'}
        if parent not in allowed:
            return False
    if name in ENTRY_FILE_NAMES:
        return True
    if name.endswith(('.h', '.hpp', '.hh')) and ('include/' in rel_posix or '/src/' not in rel_posix):
        return True
    return False


def _collect_tracked_files(root: Path, repo_filter: RepoFilter) -> list[str]:
    res = _run_git(root, ['ls-files', '-z'], binary=True)
    if res and res.returncode == 0:
        files = []
        for raw in res.stdout.split(b'\x00'):
            if not raw:
                continue
            p = raw.decode('utf-8', errors='replace')
            if not is_excluded_rel_path(p, repo_filter):
                files.append(p)
        return files
    out = []
    for current, dirs, filenames in os.walk(root, followlinks=False):
        base = Path(current)
        dirs[:] = [d for d in dirs if not repo_filter.is_doc_prunable(base, d)]
        for fn in filenames:
            out.append((base / fn).relative_to(root).as_posix())
    return out


def _pattern_matches_tracked_file(pattern: dict, tracked_files: list[str]) -> bool:
    prefix = re.split(r'[*?]', pattern['effective'], maxsplit=1)[0]
    for index in range(bisect_left(tracked_files, prefix), len(tracked_files)):
        path = tracked_files[index]
        if not path.startswith(prefix):
            break
        if pattern['regex'].match(path):
            return True
    return False


def _collect_local_changes(root: Path, has_head: bool, repo_filter: RepoFilter) -> tuple[list[dict], list[dict]]:
    """收集暂存、未暂存与未跟踪的本地变更。"""
    changes = []
    submodule_changes = []
    if has_head:
        for diff_args in (['--cached', 'HEAD'], []):
            res = _run_git(root, ['diff', '--raw', '-z', '--find-renames=40%', *diff_args, '--'], binary=True)
            if res and res.returncode == 0:
                for item in parse_git_diff_raw(res.stdout):
                    if item['is_submodule']:
                        submodule_changes.append(item)
                    elif not is_excluded_rel_path(item['new_path'], repo_filter):
                        changes.append(item)
        untracked = _run_git(root, ['ls-files', '--others', '--exclude-standard', '-z'], binary=True)
        if untracked and untracked.returncode == 0:
            for raw in untracked.stdout.split(b'\x00'):
                if not raw:
                    continue
                p = raw.decode('utf-8', errors='replace')
                if not is_excluded_rel_path(p, repo_filter):
                    changes.append({'status': '?', 'old_path': None, 'new_path': p, 'is_submodule': False})
    else:
        st = _run_git(root, ['status', '--porcelain', '-z', '-uall'], binary=True)
        if st and st.returncode == 0:
            tokens = [t.decode('utf-8', errors='replace') for t in st.stdout.split(b'\x00') if t]
            for tok in tokens:
                if len(tok) < 4:
                    continue
                p = tok[3:]
                if not is_excluded_rel_path(p, repo_filter):
                    changes.append({'status': tok[:2].strip() or '?', 'old_path': None, 'new_path': p, 'is_submodule': False})
    return changes, submodule_changes


def _normalize_scope_prefix(root: Path, scope: str | None) -> str | None:
    if not scope:
        return None
    cand = Path(scope)
    resolved = (cand if cand.is_absolute() else root / cand).resolve()
    if resolved == root:
        return None
    if resolved.is_relative_to(root):
        return resolved.relative_to(root).as_posix().rstrip('/')
    return scope.strip().strip('/')


def _path_in_scope(rel_posix: str, scope_prefix: str | None) -> bool:
    if not scope_prefix:
        return True
    return rel_posix == scope_prefix or rel_posix.startswith(scope_prefix + '/')


def _doc_relevant_to_scope(doc_rel: str, scope_prefix: str | None) -> bool:
    doc_dir = Path(doc_rel).parent.as_posix()
    return _path_in_scope(doc_dir, scope_prefix) or (
        scope_prefix is not None and (doc_dir == '.' or _path_in_scope(scope_prefix, doc_dir))
    )


def _collect_doc_index(root: Path, repo_filter: RepoFilter) -> tuple[list[Path], list[str], dict[str, str]]:
    """发现全仓 AGENTS.md 并返回 (路径列表, 相对路径列表, {目录相对路径: 文档相对路径})。"""
    all_docs = discover_agents_docs(root, repo_filter)
    all_doc_rels = [d.relative_to(root).as_posix() for d in all_docs]
    doc_dirs = {
        ('.' if Path(rel).parent == Path('.') else Path(rel).parent.as_posix()): rel
        for rel in all_doc_rels
    }
    return all_docs, all_doc_rels, doc_dirs


def _route_change_signals(
    change: dict,
    root: Path,
    doc_dirs: dict[str, str],
    mapping_rules: list[dict],
    include_ancestor_signal: bool = True,
    subsystem_index: tuple[dict[str, list[str]], dict[str, list[str]]] | None = None,
) -> list[tuple[str, str, dict]]:
    """对单条变更计算信号 1（结构性 + 子系统源链接）与信号 2（映射表），返回 [(doc_rel, reason, meta)]。"""
    new_p = change['new_path']
    old_p = change['old_path']
    status = change['status']
    dir_keys = doc_dirs.keys()
    hits: list[tuple[str, str, dict]] = []

    anc_dir = nearest_agents_doc(new_p, dir_keys)
    if anc_dir is not None:
        target_doc = doc_dirs[anc_dir]
        pub = is_public_entry_file(new_p, anc_dir)
        if include_ancestor_signal:
            hits.append((target_doc, 'nearest_ancestor', {'path': new_p, 'public': pub}))
        if pub:
            hits.append((target_doc, 'public_surface', {'path': new_p, 'public': True}))
            # 公开入口变化联动父级路由/组篇「跨层边界」
            if anc_dir != '.':
                parent_anc = nearest_agents_doc(anc_dir, dir_keys)
                if parent_anc is not None:
                    hits.append((doc_dirs[parent_anc], 'child_public_surface', {'path': new_p, 'public': True}))

    if status.startswith('R') and old_p and Path(old_p).parent != Path(new_p).parent:
        pair = {'from': old_p, 'to': new_p, 'status': status}
        for p_side in (old_p, new_p):
            p_anc = nearest_agents_doc(p_side, dir_keys)
            if p_anc is not None:
                hits.append((doc_dirs[p_anc], 'cross_dir_rename', {'rename': pair}))
    elif status in ('A', 'D', '?'):
        for watch in TOP_LEVEL_WATCH_DIRS:
            if new_p.startswith(watch):
                watch_doc = watch.rstrip('/') + '/AGENTS.md'
                if (root / watch_doc).is_file():
                    hits.append((watch_doc, 'top_level_dir_change', {'path': new_p}))
        if not include_ancestor_signal and anc_dir is not None and is_public_entry_file(new_p):
            hits.append((doc_dirs[anc_dir], 'entry_or_structure_change', {'path': new_p}))

    for rule in mapping_rules:
        if any(pat['regex'].match(new_p) or (old_p and pat['regex'].match(old_p)) for pat in rule['patterns']):
            reason = f'mapping:{rule["source_doc"]}#L{rule["line"]}'
            for td in rule['targets']:
                hits.append((td, reason, {'path': new_p}))

    if subsystem_index is not None:
        sub_hits: set[str] = set(_match_subsystem_links(new_p, subsystem_index))
        if old_p:
            sub_hits.update(_match_subsystem_links(old_p, subsystem_index))
        for sub_doc in sorted(sub_hits):
            hits.append((sub_doc, 'subsystem_source_link', {'path': new_p}))
    return hits


def compute_sync_plan(
    root: Path,
    scope: str | None = None,
    base_ref: str | None = None,
    config_path: Path | None = None,
) -> dict:
    """运行信号 1（结构性 + 子系统源链接）与信号 2（映射表），产出按目标文档分组的 sync 计划。"""
    root = root.resolve()
    cfg = load_config(root, config_path)
    repo_filter = RepoFilter(root, cfg)
    scope_prefix = _normalize_scope_prefix(root, scope)
    git_info = get_git_status_info(root)

    all_docs, all_doc_rels, doc_dirs = _collect_doc_index(root, repo_filter)
    gov_docs = discover_governance_docs(root, cfg)
    mapping_rules = parse_mapping_tables(root, all_docs, cfg)
    subsystem_index = _build_subsystem_source_index(root, gov_docs, repo_filter)

    baseline_rels = sorted(
        set(all_doc_rels)
        | set(gov_docs['subsystems_rels'])
        | {td for rule in mapping_rules for td in rule['targets'] if (root / td).is_file()}
    )
    baselines = batch_doc_baselines(root, baseline_rels) if git_info['has_head'] else {rel: None for rel in baseline_rels}
    local_changes, local_submodules = _collect_local_changes(root, git_info['has_head'], repo_filter)
    tracked_files = sorted(_collect_tracked_files(root, repo_filter))

    unique_patterns = {pat['effective']: pat for rule in mapping_rules for pat in rule['patterns']}
    pattern_matches = {
        effective: _pattern_matches_tracked_file(pattern, tracked_files)
        for effective, pattern in unique_patterns.items()
    }
    stale_mapping_rows = [
        {
            'source_doc': rule['source_doc'],
            'line': rule['line'],
            'pattern': pat_info['raw'],
            'targets': rule['targets'],
        }
        for rule in mapping_rules
        for pat_info in rule['patterns']
        if not pattern_matches[pat_info['effective']]
    ]

    routed_targets: dict[str, dict] = {}
    submodule_events: list[dict] = []
    seen_sub_keys: set[tuple[str, str]] = set()

    def record_submodule(change: dict) -> None:
        new_p, old_p = change['new_path'], change['old_path']
        if not _path_in_scope(new_p, scope_prefix) and not (old_p and _path_in_scope(old_p, scope_prefix)):
            return
        key = (new_p, change['status'])
        if key not in seen_sub_keys:
            seen_sub_keys.add(key)
            submodule_events.append(change)

    def ensure_target(doc_rel: str) -> dict:
        if doc_rel not in routed_targets:
            base_info = baselines.get(doc_rel)
            routed_targets[doc_rel] = {
                'doc': doc_rel,
                'baseline': base_ref or (base_info['commit'] if base_info else None),
                'exists': (root / doc_rel).is_file(),
                'reasons': set(),
                'matched_changes': [],
                'renames': [],
                'public_surface_touched': False,
                'assertion_candidates': extract_assertion_candidates(root / doc_rel) if (root / doc_rel).is_file() else [],
            }
        return routed_targets[doc_rel]

    def apply_change(change: dict, rules: list[dict], doc_candidates: set[str] | None = None) -> None:
        new_p, old_p = change['new_path'], change['old_path']
        if new_p == 'AGENTS.md' or new_p.endswith('/AGENTS.md') or is_governance_doc_rel(new_p, cfg):
            return
        if scope_prefix and not _path_in_scope(new_p, scope_prefix) and not (old_p and _path_in_scope(old_p, scope_prefix)):
            return
        for doc_rel, reason, meta in _route_change_signals(
            change, root, doc_dirs, rules, include_ancestor_signal=True, subsystem_index=subsystem_index,
        ):
            if doc_candidates is not None and doc_rel not in doc_candidates:
                continue
            entry = ensure_target(doc_rel)
            entry['reasons'].add(reason)
            if meta.get('public'):
                entry['public_surface_touched'] = True
            p = meta.get('path')
            if p and p not in entry['matched_changes'] and len(entry['matched_changes']) < 40:
                entry['matched_changes'].append(p)
            rn = meta.get('rename')
            if rn and rn not in entry['renames'] and len(entry['renames']) < 20:
                entry['renames'].append(rn)

    if git_info['has_head']:
        docs_by_anchor: dict[str, set[str] | None] = {}
        no_baseline_docs = 0
        if base_ref:
            docs_by_anchor[base_ref] = None
        else:
            # 规则、跨目录重命名或子系统源链接可把作用域内变更路由到仓库任意文档，并按其自身基线取 diff。
            for rel, info in baselines.items():
                if info and info.get('commit'):
                    docs_by_anchor.setdefault(info['commit'], set()).add(rel)
                else:
                    no_baseline_docs += 1
        if no_baseline_docs:
            git_info['limitations'].append(
                f'{no_baseline_docs} 篇文档无历史提交基线（未提交或浅克隆），需结合完整审查'
            )
        for anchor, doc_candidates in docs_by_anchor.items():
            rules = mapping_rules if doc_candidates is None else [
                rule for rule in mapping_rules if doc_candidates.intersection(rule['targets'])
            ]
            res = _run_git(root, ['diff', '--raw', '-z', '--find-renames=40%', f'{anchor}..HEAD', '--'], binary=True)
            if not res or res.returncode != 0:
                git_info['limitations'].append(f'无法读取基线 {anchor} 至 HEAD 的变更，需结合完整审查')
                continue
            for entry in parse_git_diff_raw(res.stdout):
                if entry['is_submodule']:
                    record_submodule(entry)
                elif not is_excluded_rel_path(entry['new_path'], repo_filter):
                    apply_change(entry, rules, doc_candidates)

    for ch in local_changes:
        apply_change(ch, mapping_rules)
    for ch in local_submodules:
        record_submodule(ch)

    targets_list = []
    for doc_rel in sorted(routed_targets.keys()):
        item = routed_targets[doc_rel]
        item['outside_scope'] = not _path_in_scope(doc_rel, scope_prefix)
        item['reasons'] = sorted(item['reasons'])
        targets_list.append(item)

    return {
        'root': str(root),
        'scope': scope_prefix or '.',
        'git': git_info,
        'doc_count': len(all_doc_rels),
        'subsystems_count': len(gov_docs['subsystems']),
        'baselines': baselines,
        'targets': targets_list,
        'stale_mapping_rows': stale_mapping_rows,
        'submodule_pointer_changes': submodule_events,
    }


def _scan_dir_structure_counts(root: Path, repo_filter: RepoFilter, scope_prefix: str | None) -> tuple[dict[str, int], dict[str, int]]:
    """只做目录树遍历统计直接源文件与直接子目录数（不读取文件内容，用于搭配 tokei）。"""
    dir_direct_sources: dict[str, int] = {}
    dir_child_dirs: dict[str, int] = {}
    walk_root = (root / scope_prefix) if scope_prefix else root
    if not walk_root.is_dir():
        return dir_direct_sources, dir_child_dirs
    for current, dirs, files in os.walk(walk_root, followlinks=False):
        base = Path(current)
        kept = sorted(d for d in dirs if not repo_filter.is_struct_prunable(base, d))
        dirs[:] = kept
        rel_dir = '.' if base == root else base.relative_to(root).as_posix()
        dir_direct_sources[rel_dir] = sum(1 for fn in files if is_source_file(fn))
        dir_child_dirs[rel_dir] = len(kept)
    return dir_direct_sources, dir_child_dirs


def _weighted_loc_builtin(root: Path, repo_filter: RepoFilter, scope_prefix: str | None) -> dict:
    """无 tokei 时使用的纯 Python 加权代码量近似统计（按 splitting.md 密度表）。"""
    dir_loc: dict[str, float] = {}
    dir_direct_sources: dict[str, int] = {}
    dir_child_dirs: dict[str, set[str]] = {}

    walk_root = (root / scope_prefix) if scope_prefix else root
    if not walk_root.is_dir():
        return {'engine': 'builtin-weighted', 'nodes': {}}

    for current, dirs, files in os.walk(walk_root, followlinks=False):
        base = Path(current)
        kept = sorted(d for d in dirs if not repo_filter.is_struct_prunable(base, d))
        dirs[:] = kept
        rel_dir = '.' if base == root else base.relative_to(root).as_posix()
        dir_child_dirs.setdefault(rel_dir, set()).update(kept)

        local_weighted = 0.0
        direct_src = 0
        for fn in files:
            if is_source_file(fn):
                direct_src += 1
            ext = Path(fn).suffix.lower()
            lang = EXT_TO_LANG.get(ext)
            if not lang:
                continue
            weight = LANG_WEIGHTS.get(lang, 0.5)
            if weight <= 0:
                continue
            try:
                loc = 0
                with (base / fn).open('r', encoding='utf-8', errors='ignore') as fh:
                    for raw_ln in fh:
                        s = raw_ln.strip()
                        if not s or s.startswith(('//', '#', '/*', '*')):
                            continue
                        loc += 1
                local_weighted += loc * weight
            except OSError:
                continue

        dir_direct_sources[rel_dir] = direct_src
        # 向上累加子树加权代码量直到 root
        cur = base
        while True:
            cur_rel = '.' if cur == root else cur.relative_to(root).as_posix()
            dir_loc[cur_rel] = dir_loc.get(cur_rel, 0.0) + local_weighted
            if cur == root:
                break
            cur = cur.parent

    nodes = {}
    for d in sorted(dir_loc.keys()):
        nodes[d] = {
            'weighted_loc': int(round(dir_loc[d])),
            'direct_sources': dir_direct_sources.get(d, 0),
            'direct_child_dirs': len(dir_child_dirs.get(d, set())),
        }
    return {'engine': 'builtin-weighted', 'nodes': nodes}


def _weighted_loc_tokei(root: Path, scope_prefix: str | None) -> dict | None:
    """若 PATH 中有 tokei，调用单次 `tokei --output json` 按目录树聚合。"""
    if not shutil.which('tokei'):
        return None
    target = (root / scope_prefix) if scope_prefix else root
    try:
        res = subprocess.run(
            ['tokei', '--output', 'json', str(target)],
            capture_output=True, text=True, timeout=30,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if res.returncode != 0 or not res.stdout.strip():
        return None
    try:
        data = json.loads(res.stdout)
    except json.JSONDecodeError:
        return None

    dir_loc: dict[str, float] = {}
    for lang, info in data.items():
        if lang == 'Total' or not isinstance(info, dict):
            continue
        weight = LANG_WEIGHTS.get(lang, 0.5)
        if weight <= 0:
            continue
        for report in info.get('reports', []):
            fname = report.get('name', '')
            code = report.get('stats', {}).get('code', 0)
            if not fname or not code:
                continue
            try:
                fpath = Path(fname).resolve()
                cur = fpath.parent
                while cur == root or cur.is_relative_to(root):
                    rel = '.' if cur == root else cur.relative_to(root).as_posix()
                    dir_loc[rel] = dir_loc.get(rel, 0.0) + code * weight
                    if cur == root:
                        break
                    cur = cur.parent
            except OSError:
                continue
    return {'engine': 'tokei', 'dir_loc': {k: int(round(v)) for k, v in dir_loc.items()}}


def compute_audit_metrics(
    root: Path,
    since: str = '3.months',
    scope: str | None = None,
    top: int = 20,
    config_path: Path | None = None,
) -> dict:
    """计算高变更 × 文档新鲜度矩阵与子树加权代码量。"""
    root = root.resolve()
    cfg = load_config(root, config_path)
    repo_filter = RepoFilter(root, cfg)
    scope_prefix = _normalize_scope_prefix(root, scope)
    git_info = get_git_status_info(root)

    _, doc_rels, doc_dirs = _collect_doc_index(root, repo_filter)
    baselines = batch_doc_baselines(root, doc_rels) if git_info['has_head'] else {rel: None for rel in doc_rels}
    now_ts = int(time.time())

    # 统计高变更目录与各文档责任域滞后情况
    doc_churn: dict[str, dict] = {
        rel: {
            'doc': rel,
            'doc_timestamp': baselines[rel]['timestamp'] if baselines.get(rel) else None,
            'commits_in_window': 0,
            'commits_after_doc': 0,
            'files_touched': set(),
            'last_code_timestamp': None,
        }
        for rel in doc_rels
    }
    dir_churn: dict[str, int] = {}

    if git_info['has_head']:
        log_args = ['log', f'--since={since}', '--format=__CMT__%ct', '--name-only', '-z']
        if scope_prefix:
            log_args.extend(['--', scope_prefix])
        res = _run_git(root, log_args, binary=True, timeout=30)
        if res and res.returncode == 0:
            cur_ts = 0
            commit_docs_seen: set[str] = set()
            commit_dirs_seen: set[str] = set()
            for raw in res.stdout.split(b'\x00'):
                tok = raw.decode('utf-8', errors='replace').lstrip('\n')
                if not tok:
                    continue
                if tok.startswith('__CMT__'):
                    cur_ts = int(tok[7:]) if tok[7:].isdigit() else 0
                    commit_docs_seen.clear()
                    commit_dirs_seen.clear()
                    continue
                if tok == 'AGENTS.md' or tok.endswith('/AGENTS.md'):
                    continue
                if is_excluded_rel_path(tok, repo_filter):
                    continue
                parent_rel = '.' if Path(tok).parent == Path('.') else Path(tok).parent.as_posix()
                if parent_rel not in commit_dirs_seen:
                    dir_churn[parent_rel] = dir_churn.get(parent_rel, 0) + 1
                    commit_dirs_seen.add(parent_rel)
                anc_dir = nearest_agents_doc(tok, doc_dirs.keys())
                if anc_dir is not None:
                    drel = doc_dirs[anc_dir]
                    rec = doc_churn[drel]
                    rec['files_touched'].add(tok)
                    if rec['last_code_timestamp'] is None or cur_ts > rec['last_code_timestamp']:
                        rec['last_code_timestamp'] = cur_ts
                    if drel not in commit_docs_seen:
                        rec['commits_in_window'] += 1
                        if rec['doc_timestamp'] is None or cur_ts > rec['doc_timestamp']:
                            rec['commits_after_doc'] += 1
                        commit_docs_seen.add(drel)

    freshness_matrix = []
    for rel, rec in doc_churn.items():
        if not _doc_relevant_to_scope(rel, scope_prefix):
            continue
        lag_days = None
        if rec['last_code_timestamp'] and rec['doc_timestamp']:
            diff_sec = rec['last_code_timestamp'] - rec['doc_timestamp']
            lag_days = max(0, round(diff_sec / 86400, 1))
        elif rec['last_code_timestamp'] and rec['doc_timestamp'] is None:
            lag_days = round((now_ts - rec['last_code_timestamp']) / 86400, 1)
        freshness_matrix.append({
            'doc': rel,
            'outside_scope': not _path_in_scope(rel, scope_prefix),
            'commits_in_window': rec['commits_in_window'],
            'commits_after_doc': rec['commits_after_doc'],
            'unique_files_touched': len(rec['files_touched']),
            'lag_days': lag_days,
        })
    freshness_matrix.sort(
        key=lambda x: (x['commits_after_doc'], x['commits_in_window'], x['lag_days'] or 0),
        reverse=True,
    )

    top_churn_dirs = [
        {'dir': d, 'commits': c, 'nearest_doc': doc_dirs.get(nearest_agents_doc(d + '/x', doc_dirs.keys()) or '', None)}
        for d, c in sorted(dir_churn.items(), key=lambda kv: kv[1], reverse=True)[:top]
    ]

    # 计算子树加权代码量与结构指标（有 tokei 时不重复打开所有源文件）
    tokei_res = _weighted_loc_tokei(root, scope_prefix)
    if tokei_res:
        engine = tokei_res['engine']
        dir_srcs, dir_children = _scan_dir_structure_counts(root, repo_filter, scope_prefix)
        all_dirs = sorted(set(dir_srcs.keys()) | set(tokei_res['dir_loc'].keys()))
        nodes_map = {
            d: {
                'weighted_loc': tokei_res['dir_loc'].get(d, 0),
                'direct_sources': dir_srcs.get(d, 0),
                'direct_child_dirs': dir_children.get(d, 0),
            }
            for d in all_dirs
        }
    else:
        builtin_stats = _weighted_loc_builtin(root, repo_filter, scope_prefix)
        engine = builtin_stats['engine']
        nodes_map = builtin_stats['nodes']

    node_rows = []
    for d, metrics in nodes_map.items():
        wloc = metrics['weighted_loc']
        depth = 0 if d == '.' else d.count('/') + 1
        if depth > 3 and not scope_prefix:
            continue
        signals = []
        if wloc > 30000:
            signals.append('>30k 加权代码量')
        if metrics['direct_sources'] > cfg['thresholds']['min_sources']:
            signals.append(f'文件扇出({metrics["direct_sources"]})')
        if metrics['direct_child_dirs'] > cfg['thresholds']['max_child_dirs']:
            signals.append(f'目录扇出({metrics["direct_child_dirs"]})')
        node_rows.append({
            'dir': d,
            'weighted_loc': wloc,
            'direct_sources': metrics['direct_sources'],
            'direct_child_dirs': metrics['direct_child_dirs'],
            'has_doc': (d in doc_dirs),
            'signals': signals,
        })
    node_rows.sort(key=lambda r: r['weighted_loc'], reverse=True)

    gov_docs = discover_governance_docs(root, cfg)
    gov_summary = _build_governance_summary(root, cfg, gov_docs, git_info)

    return {
        'root': str(root),
        'scope': scope_prefix or '.',
        'since': since,
        'git': git_info,
        'loc_engine': engine,
        'doc_count': len(doc_rels),
        'governance': gov_summary,
        'freshness_matrix': freshness_matrix[:top],
        'top_churn_dirs': top_churn_dirs,
        'size_summary': node_rows[:max(top, 30)],
    }


def parse_lessons_file(lessons_path: Path, cfg: dict) -> dict:
    """解析 LESSONS.md 的水位线、行数膨胀、活跃条目、Seen 计数与三振待晋升候选。"""
    gov = cfg['governance']
    threshold = gov['promotion_threshold']
    max_lines = gov['lessons_max_lines']
    try:
        raw = lessons_path.read_text(encoding='utf-8')
    except OSError:
        return {
            'exists': False,
            'lines': 0,
            'max_lines': max_lines,
            'bloat': False,
            'watermark': None,
            'active_count': 0,
            'archived_count': 0,
            'promotion_candidates': [],
            'near_promotion': [],
        }

    lines = raw.splitlines()
    wm_match = WATERMARK_RE.search(raw)
    watermark = (
        {
            'commit': wm_match.group(1),
            'raw_date': wm_match.group(2).strip() if wm_match.group(2) else None,
        }
        if wm_match
        else None
    )

    active_entries: list[dict] = []
    archived_count = 0
    current_section = ''
    in_archive = False
    in_fence = False
    current: dict | None = None

    def flush_current() -> None:
        nonlocal current
        if current is None:
            return
        block = ' '.join(ln.strip() for ln in current['lines'] if ln.strip())
        if not block:
            current = None
            return
        if current['style'] == 'heading':
            title = current['lines'][0].lstrip('#').strip().strip('*').strip()
        else:
            bold_m = re.search(r'\*\*([^*]+)\*\*', block)
            if bold_m:
                title = bold_m.group(1).strip()
            else:
                title = current['lines'][0].lstrip('- ').strip()
        title = title.rstrip('.。:：').strip()
        seen_matches = list(SEEN_RE.finditer(block))
        declared_seen = 0
        dates: list[str] = []
        if seen_matches:
            last_m = seen_matches[-1]
            declared_seen = int(last_m.group(1))
            dates = sorted(set(DATE_TOKEN_RE.findall(last_m.group(2) or '')))
        distinct_days = len(dates) if dates else declared_seen
        already_moved = bool(ALREADY_MOVED_RE.search(block))
        active_entries.append({
            'title': title[:160],
            'section': current['section'],
            'line': current['line'],
            'declared_seen': declared_seen,
            'distinct_days': distinct_days,
            'dates': dates,
            'already_moved': already_moved,
        })
        current = None

    for idx, line in enumerate(lines, start=1):
        stripped = line.strip()
        if stripped.startswith(('```', '~~~')):
            in_fence = not in_fence
            if current is not None:
                current['lines'].append(line)
            continue
        if in_fence:
            if current is not None:
                current['lines'].append(line)
            continue

        if line.startswith('## ') and not line.startswith('### '):
            flush_current()
            current_section = line[3:].strip()
            in_archive = bool(ARCHIVE_SECTION_RE.search(current_section))
            continue

        if not current_section:
            continue

        if in_archive:
            if line.startswith(('- **', '* **', '### ', '**')):
                archived_count += 1
            continue

        is_heading_start = line.startswith('### ')
        is_bold_start = line.startswith('**')
        is_bullet_start = (
            line.startswith(('- **', '* **'))
            and (current is None or current['style'] == 'bullet')
        )
        if is_heading_start or is_bold_start or is_bullet_start:
            flush_current()
            style = 'heading' if is_heading_start else ('bullet' if is_bullet_start else 'bold')
            current = {
                'section': current_section,
                'line': idx,
                'style': style,
                'lines': [line],
            }
        elif current is not None:
            current['lines'].append(line)

    flush_current()

    promotion_candidates = [
        e for e in active_entries
        if not e['already_moved'] and e['distinct_days'] >= threshold
    ]
    near_promotion = [
        e for e in active_entries
        if not e['already_moved'] and threshold > 1 and e['distinct_days'] == threshold - 1
    ]

    return {
        'exists': True,
        'lines': len(lines),
        'max_lines': max_lines,
        'bloat': bool(max_lines > 0 and len(lines) > max_lines),
        'watermark': watermark,
        'active_count': len([e for e in active_entries if not e['already_moved']]),
        'archived_count': archived_count + len([e for e in active_entries if e['already_moved']]),
        'promotion_threshold': threshold,
        'promotion_candidates': promotion_candidates,
        'near_promotion': near_promotion,
    }


def _commits_behind_watermark(root: Path, watermark_commit: str | None) -> int | None:
    if not watermark_commit:
        return None
    if not _resolve_commit(root, watermark_commit):
        return None
    res = _run_git(root, ['rev-list', '--count', f'{watermark_commit}..HEAD'])
    if res and res.returncode == 0 and res.stdout.strip().isdigit():
        return int(res.stdout.strip())
    return None


def _get_head_watermark(root: Path) -> str | None:
    res = _run_git(root, ['log', '-1', '--format=%h\t%ci', 'HEAD'])
    if not res or res.returncode != 0 or not res.stdout.strip():
        return None
    parts = res.stdout.strip().split('\t', 1)
    if len(parts) == 2:
        # 去掉秒数，保持简洁如 2026-10-13 23:30 +0800
        ts_clean = re.sub(r'^(\d{4}-\d{2}-\d{2} \d{2}:\d{2}):\d{2}', r'\1', parts[1].strip())
        return f'<!-- reviewed-through: {parts[0]} ({ts_clean}) -->'
    return f'<!-- reviewed-through: {parts[0]} -->'


def _build_governance_summary(root: Path, cfg: dict, gov_docs: dict, git_info: dict) -> dict:
    """构建约束与治理体系健康摘要，供 audit-metrics / retro-scan / pulse 共享。"""
    lessons_info = (
        parse_lessons_file(gov_docs['lessons'], cfg)
        if gov_docs['lessons'] is not None
        else None
    )
    wm_commit = lessons_info['watermark']['commit'] if (lessons_info and lessons_info['watermark']) else None
    wm_valid = bool(wm_commit and git_info['has_head'] and _resolve_commit(root, wm_commit))
    wm_behind = _commits_behind_watermark(root, wm_commit) if wm_valid else None

    return {
        'tier': gov_docs['inferred_tier'],
        'has_root_agents': gov_docs['has_root_agents'],
        'has_claude_md': gov_docs['has_claude_md'],
        'lessons_file': gov_docs['lessons_rel'],
        'standards_file': gov_docs['standards_rel'],
        'contributors_file': gov_docs['contributors_rel'],
        'subsystems_index': gov_docs['subsystems_index_rel'],
        'subsystems_count': len(gov_docs['subsystems']),
        'agent_setup': gov_docs['agent_setup_rels'],
        'lessons_lines': lessons_info['lines'] if lessons_info else 0,
        'lessons_bloat': lessons_info['bloat'] if lessons_info else False,
        'promotion_candidates_count': len(lessons_info['promotion_candidates']) if lessons_info else 0,
        'near_promotion_count': len(lessons_info['near_promotion']) if lessons_info else 0,
        'watermark_commit': wm_commit,
        'watermark_valid': wm_valid,
        'watermark_commits_behind': wm_behind,
    }


def _parse_git_log_numstat_z(raw_bytes: bytes) -> list[dict]:
    """解析 `git log --format=__CMT__%x1f%H%x1f%ct%x1f%s%x1f%b%x1f__NUMSTAT__ --numstat -z` 输出。"""
    tokens = [t.decode('utf-8', errors='replace') for t in raw_bytes.split(b'\x00')]
    commits: list[dict] = []
    cur: dict | None = None
    i = 0
    n = len(tokens)
    while i < n:
        tok = tokens[i]
        stripped = tok.lstrip('\n')
        if stripped.startswith('__CMT__\x1f'):
            parts = stripped.split('\x1f', 5)
            if len(parts) >= 5:
                cur = {
                    'commit': parts[1],
                    'short': parts[1][:10],
                    'timestamp': int(parts[2]) if parts[2].isdigit() else 0,
                    'subject': parts[3].strip(),
                    'body': parts[4].strip(),
                    'files': [],
                }
                commits.append(cur)
            i += 1
            continue
        if cur is not None and '\t' in stripped:
            cols = stripped.split('\t', 2)
            if len(cols) == 3:
                add_s, del_s, path_s = cols
                added = int(add_s) if add_s.isdigit() else 0
                deleted = int(del_s) if del_s.isdigit() else 0
                if path_s == '' and i + 2 < n:
                    # rename 格式: <add>\t<del>\t\0<old>\0<new>\0
                    cur['files'].append({
                        'path': tokens[i + 2],
                        'old_path': tokens[i + 1],
                        'added': added,
                        'deleted': deleted,
                    })
                    i += 3
                    continue
                if path_s:
                    cur['files'].append({
                        'path': path_s,
                        'old_path': None,
                        'added': added,
                        'deleted': deleted,
                    })
        i += 1
    return commits


def _scan_git_rework(
    root: Path,
    cfg: dict,
    repo_filter: RepoFilter,
    git_info: dict,
    watermark_commit: str | None = None,
    since: str | None = None,
    scope_prefix: str | None = None,
    max_commits: int = 500,
) -> dict:
    """扫描指定范围内的 git 历史，提取返工、revert、缺验证记录的大提交与绕过信号。"""
    gov = cfg['governance']
    window_sec = gov['rework_window_hours'] * 3600
    large_threshold = gov['large_commit_lines']

    out = {
        'range': None,
        'scanned_commits': 0,
        'truncated': False,
        'revert_commits': [],
        'rapid_rework_clusters': [],
        'large_commits_without_record': [],
        'bypass_or_excuse_signals': [],
        'ci_or_guard_followups': [],
        'limitations': [],
    }
    if not git_info['has_head']:
        out['limitations'].append('无 git HEAD，无法执行历史返工扫描')
        return out

    log_args = [
        'log', '-n', str(max_commits + 1),
        '--format=__CMT__%x1f%H%x1f%ct%x1f%s%x1f%b%x1f__NUMSTAT__',
        '--numstat', '-z',
    ]
    if since:
        log_args.append(f'--since={since}')
        out['range'] = f'since={since}'
    elif watermark_commit and _resolve_commit(root, watermark_commit):
        log_args.append(f'{watermark_commit}..HEAD')
        out['range'] = f'{watermark_commit[:10]}..HEAD'
    else:
        if watermark_commit:
            out['limitations'].append(f'LESSONS.md 水位线提交 {watermark_commit} 无法解析，退回最近 7 天窗口')
        log_args.append('--since=7.days')
        out['range'] = 'since=7.days'

    if scope_prefix:
        log_args.extend(['--', scope_prefix])

    res = _run_git(root, log_args, binary=True, timeout=30)
    if not res or res.returncode != 0:
        out['limitations'].append('git log 执行失败，无法完成返工扫描')
        return out

    commits = _parse_git_log_numstat_z(res.stdout)
    if len(commits) > max_commits:
        out['truncated'] = True
        out['limitations'].append(f'扫描范围超过 {max_commits} 个提交，仅分析最近 {max_commits} 条（可用 --max-commits 调整）')
        commits = commits[:max_commits]
    out['scanned_commits'] = len(commits)

    file_events: dict[str, list[dict]] = {}
    rename_aliases: dict[str, str] = {}

    # commits 为逆序（HEAD → 旧），向下遍历时动态反向传递 rename 映射，将历史路径统一归并到当前路径
    for cmt in commits:
        subject = cmt['subject']
        body = cmt['body']
        full_text = f'{subject}\n{body}' if body else subject
        is_revert = bool(REVERT_RE.search(full_text))
        is_fix = bool(FIX_SUBJECT_RE.search(subject)) or is_revert

        if is_revert:
            out['revert_commits'].append({
                'commit': cmt['short'],
                'timestamp': cmt['timestamp'],
                'subject': subject,
            })

        matched_bypass = [label for pat, label in BYPASS_PATTERNS if pat.search(full_text)]
        if matched_bypass:
            out['bypass_or_excuse_signals'].append({
                'commit': cmt['short'],
                'timestamp': cmt['timestamp'],
                'subject': subject,
                'signals': matched_bypass,
            })

        if CI_FOLLOWUP_RE.search(subject):
            out['ci_or_guard_followups'].append({
                'commit': cmt['short'],
                'timestamp': cmt['timestamp'],
                'subject': subject,
            })

        code_churn = 0
        for fentry in cmt['files']:
            raw_path = fentry['path']
            old_path = fentry.get('old_path')
            if not raw_path:
                continue
            current_path = rename_aliases.get(raw_path, raw_path)
            if old_path:
                rename_aliases[old_path] = current_path
            fpath = current_path
            if scope_prefix and not _path_in_scope(fpath, scope_prefix):
                continue
            if is_excluded_rel_path(fpath, repo_filter):
                continue
            if fpath == 'AGENTS.md' or fpath.endswith('/AGENTS.md') or is_governance_doc_rel(fpath, cfg):
                continue
            fname = Path(fpath).name
            ext = Path(fpath).suffix.lower()
            if fname in LOCK_OR_GENERATED_NAMES:
                continue
            is_code_or_config = (
                ext not in DOC_OR_DATA_EXTS
                and (
                    is_source_file(fname)
                    or bool(TEST_NAME_RE.match(fname))
                    or ext in SCRIPT_EXTS
                    or ext in ('.yml', '.yaml', '.toml', '.mjs', '.cjs', '.sql')
                    or fname in MANIFEST_FILES
                )
            )
            if is_code_or_config:
                code_churn += fentry['added'] + fentry['deleted']
            if is_source_file(fname):
                file_events.setdefault(fpath, []).append({
                    'commit': cmt['short'],
                    'timestamp': cmt['timestamp'],
                    'subject': subject,
                    'is_fix': is_fix,
                })

        if code_churn >= large_threshold and (not body or not VERIFICATION_RECORD_RE.search(body)):
            out['large_commits_without_record'].append({
                'commit': cmt['short'],
                'timestamp': cmt['timestamp'],
                'subject': subject,
                'changed_lines': code_churn,
                'empty_body': not bool(body),
            })

    # 识别 rework_window_hours 窗口内同一源文件的快速返工聚类
    clusters = []
    for fpath, events in sorted(file_events.items()):
        if len(events) < 2:
            continue
        events_asc = sorted(events, key=lambda e: e['timestamp'])
        cluster: list[dict] = [events_asc[0]]
        for ev in events_asc[1:]:
            if ev['timestamp'] - cluster[-1]['timestamp'] <= window_sec:
                cluster.append(ev)
            else:
                if len(cluster) >= 2 and any(e['is_fix'] for e in cluster[1:]):
                    span_h = round((cluster[-1]['timestamp'] - cluster[0]['timestamp']) / 3600, 1)
                    clusters.append({
                        'file': fpath,
                        'commit_count': len(cluster),
                        'span_hours': span_h,
                        'commits': [{'commit': e['commit'], 'subject': e['subject']} for e in cluster],
                    })
                cluster = [ev]
        if len(cluster) >= 2 and any(e['is_fix'] for e in cluster[1:]):
            span_h = round((cluster[-1]['timestamp'] - cluster[0]['timestamp']) / 3600, 1)
            clusters.append({
                'file': fpath,
                'commit_count': len(cluster),
                'span_hours': span_h,
                'commits': [{'commit': e['commit'], 'subject': e['subject']} for e in cluster],
            })
    clusters.sort(key=lambda c: (c['commit_count'], -c['span_hours']), reverse=True)
    out['rapid_rework_clusters'] = clusters[:30]
    return out


def compute_retro_scan(
    root: Path,
    since: str | None = None,
    scope: str | None = None,
    max_commits: int = 500,
    config_path: Path | None = None,
) -> dict:
    """进化慢环确定性扫描：解析 LESSONS.md 状态 + 挖掘 git 历史返工与绕过信号。"""
    root = root.resolve()
    cfg = load_config(root, config_path)
    repo_filter = RepoFilter(root, cfg)
    scope_prefix = _normalize_scope_prefix(root, scope)
    git_info = get_git_status_info(root)
    gov_docs = discover_governance_docs(root, cfg)

    lessons = (
        parse_lessons_file(gov_docs['lessons'], cfg)
        if gov_docs['lessons'] is not None
        else {
            'exists': False,
            'lines': 0,
            'max_lines': cfg['governance']['lessons_max_lines'],
            'bloat': False,
            'watermark': None,
            'active_count': 0,
            'archived_count': 0,
            'promotion_threshold': cfg['governance']['promotion_threshold'],
            'promotion_candidates': [],
            'near_promotion': [],
        }
    )
    wm_commit = lessons['watermark']['commit'] if lessons.get('watermark') else None
    rework = _scan_git_rework(
        root,
        cfg,
        repo_filter,
        git_info,
        watermark_commit=wm_commit,
        since=since,
        scope_prefix=scope_prefix,
        max_commits=max_commits,
    )
    gov_summary = _build_governance_summary(root, cfg, gov_docs, git_info)
    recommended_watermark = _get_head_watermark(root) if git_info['has_head'] else None

    return {
        'root': str(root),
        'scope': scope_prefix or '.',
        'git': git_info,
        'governance': gov_summary,
        'lessons': lessons,
        'rework': rework,
        'recommended_watermark': recommended_watermark,
    }


def _normalize_raw_paths(root: Path, raw_paths: list[str] | None) -> list[str]:
    """将 --paths 参数展开为相对仓库根的 posix 路径列表。"""
    out: list[str] = []
    if not raw_paths:
        return out
    for item in raw_paths:
        for part in item.split(','):
            token = part.strip()
            if not token:
                continue
            cand = Path(token)
            resolved = (cand if cand.is_absolute() else root / cand).resolve()
            if resolved == root:
                if '.' not in out:
                    out.append('.')
            elif resolved.is_relative_to(root):
                rel = resolved.relative_to(root).as_posix()
                if rel not in out:
                    out.append(rel)
    return out


def compute_pulse(
    root: Path,
    stage: str = 'post_edit',
    raw_paths: list[str] | None = None,
    scope: str | None = None,
    config_path: Path | None = None,
) -> dict:
    """Harness 自主感知统一引擎：根据当前阶段与变更路径决定静默跳过或输出确定性行动清单。"""
    root = root.resolve()
    cfg = load_config(root, config_path)
    repo_filter = RepoFilter(root, cfg)
    scope_prefix = _normalize_scope_prefix(root, scope)
    git_info = get_git_status_info(root)
    gov_docs = discover_governance_docs(root, cfg)
    autonomy = cfg['governance']['autonomy']
    all_docs, _, doc_dirs = _collect_doc_index(root, repo_filter)
    mapping_rules = parse_mapping_tables(root, all_docs, cfg)
    subsystem_index = _build_subsystem_source_index(root, gov_docs, repo_filter)
    rel_paths = _normalize_raw_paths(root, raw_paths)

    def resolve_autonomy(policy_key: str) -> str | None:
        mode = autonomy.get(policy_key, 'propose')
        if mode == 'off':
            return None
        return 'auto_apply' if mode == 'auto' else 'propose'

    entry_docs = [
        p for p in (
            'AGENTS.md' if gov_docs['has_root_agents'] else None,
            gov_docs['lessons_rel'],
            gov_docs['standards_rel'],
            gov_docs['subsystems_index_rel'],
            gov_docs['contributors_rel'],
        )
        if p is not None
    ]

    actions: list[dict] = []

    def add_action(
        kind: str,
        policy_key: str,
        priority: str,
        reason: str,
        targets: list[str],
        read_ref: str,
    ) -> None:
        mode = resolve_autonomy(policy_key)
        if mode is None:
            return
        actions.append({
            'kind': kind,
            'autonomy': mode,
            'priority': priority,
            'reason': reason,
            'targets': targets,
            'read_ref': read_ref,
        })

    # 1. stage=start：纯高速路由，给出本任务必读上下文，不打断主任务
    if stage == 'start':
        relevant_docs: list[str] = list(entry_docs)
        probe_paths = list(rel_paths)
        if scope_prefix and scope_prefix not in probe_paths:
            probe_paths.append(scope_prefix)
        for p in probe_paths:
            if p == '.':
                continue
            anc = nearest_agents_doc(p, doc_dirs.keys())
            if anc is not None and doc_dirs[anc] not in relevant_docs:
                relevant_docs.append(doc_dirs[anc])
            for sdoc in _match_subsystem_links(p, subsystem_index):
                if sdoc not in relevant_docs:
                    relevant_docs.append(sdoc)
            for rule in mapping_rules:
                if any(pat['regex'].match(p) for pat in rule['patterns']):
                    for td in rule['targets']:
                        if (root / td).is_file() and td not in relevant_docs:
                            relevant_docs.append(td)
        return {
            'root': str(root),
            'stage': stage,
            'tier': gov_docs['inferred_tier'],
            'autonomy': autonomy,
            'silent': True,
            'bootstrap_deferred': not gov_docs['has_root_agents'],
            'entry_docs': entry_docs,
            'relevant_docs': relevant_docs,
            'actions': [],
        }

    # 2. 收集本轮受影响路径（post_edit / pre_commit / periodic）
    local_changes, _ = _collect_local_changes(root, git_info['has_head'], repo_filter) if git_info['is_git_repo'] else ([], [])
    effective_changes: list[dict] = []
    seen_change_paths: set[str] = set()

    for ch in local_changes:
        p = ch['new_path']
        if scope_prefix and not _path_in_scope(p, scope_prefix):
            continue
        if rel_paths and not any(p == rp or p.startswith(rp + '/') or rp == '.' for rp in rel_paths):
            continue
        effective_changes.append(ch)
        seen_change_paths.add(p)

    for rp in rel_paths:
        if rp == '.' or rp in seen_change_paths or is_excluded_rel_path(rp, repo_filter):
            continue
        if (root / rp).is_dir():
            for current, dirs, files in os.walk(root / rp, followlinks=False):
                base = Path(current)
                dirs[:] = [d for d in dirs if not repo_filter.is_struct_prunable(base, d)]
                for fn in files:
                    rel_f = (base / fn).relative_to(root).as_posix()
                    if rel_f not in seen_change_paths:
                        effective_changes.append({'status': 'M', 'old_path': None, 'new_path': rel_f, 'is_submodule': False})
                        seen_change_paths.add(rel_f)
        else:
            effective_changes.append({'status': 'M', 'old_path': None, 'new_path': rp, 'is_submodule': False})
            seen_change_paths.add(rp)

    substantive_sources = [
        ch['new_path'] for ch in effective_changes
        if is_source_file(Path(ch['new_path']).name) or Path(ch['new_path']).name in MANIFEST_FILES
    ]
    lessons_touched = bool(gov_docs['lessons_rel'] and gov_docs['lessons_rel'] in seen_change_paths)

    # 2a. 冷启动 Lite 顺手建档（仅当尚未有根 AGENTS.md 且本轮有实质源码改动或处于 pre_commit/periodic）
    if not gov_docs['has_root_agents'] and (substantive_sources or stage in ('pre_commit', 'periodic')):
        add_action(
            'bootstrap_root_map',
            'doc_sync',
            'medium',
            '仓库尚无根 AGENTS.md，可顺手基于已验证的真实命令与边界生成精简 Lite 根篇',
            ['AGENTS.md'],
            'references/templates.md',
        )

    # 2b. 增量/全仓文档与结构校验
    check_paths = None if stage == 'periodic' else (rel_paths if rel_paths else ([scope_prefix] if scope_prefix else (sorted(seen_change_paths) if seen_change_paths else None)))
    if stage == 'periodic' or check_paths or gov_docs['has_root_agents']:
        check_res = run_check(
            root,
            structure=True,
            raw_paths=check_paths,
            config_path=config_path,
        )
    else:
        check_res = {'errors': [], 'warnings': [], 'structure': []}

    if check_res['errors']:
        err_docs = sorted({e.get('doc', 'AGENTS.md') for e in check_res['errors'] if e.get('kind') != 'no_docs'})
        if err_docs:
            add_action(
                'fix_doc_errors',
                'doc_sync',
                'high',
                f'发现 {len(check_res["errors"])} 项文档链接或可达性错误',
                err_docs,
                'references/sync-routing.md',
            )

    # 2c. 漂移同步路由
    drift_docs: dict[str, set[str]] = {}
    touched_in_turn = {
        ch['new_path'] for ch in effective_changes
        if ch['new_path'] == 'AGENTS.md'
        or ch['new_path'].endswith('/AGENTS.md')
        or is_governance_doc_rel(ch['new_path'], cfg)
    }
    if stage == 'periodic':
        plan = compute_sync_plan(root, scope=scope_prefix, config_path=config_path)
        for t in plan['targets']:
            if not t['outside_scope']:
                drift_docs.setdefault(t['doc'], set()).update(t['reasons'])
    elif effective_changes and (gov_docs['has_root_agents'] or gov_docs['subsystems']):
        ancestor_counts: dict[str, int] = {}
        for ch in effective_changes:
            p = ch['new_path']
            if p in touched_in_turn:
                continue
            for doc_rel, reason, _ in _route_change_signals(
                ch, root, doc_dirs, mapping_rules,
                include_ancestor_signal=False,
                subsystem_index=subsystem_index,
            ):
                if doc_rel not in touched_in_turn:
                    drift_docs.setdefault(doc_rel, set()).add(reason)
            if stage == 'pre_commit' and is_source_file(Path(p).name):
                anc = nearest_agents_doc(p, doc_dirs.keys())
                if anc is not None and doc_dirs[anc] not in touched_in_turn:
                    ancestor_counts[doc_dirs[anc]] = ancestor_counts.get(doc_dirs[anc], 0) + 1
        for doc_rel, cnt in ancestor_counts.items():
            if cnt >= 2:
                drift_docs.setdefault(doc_rel, set()).add(f'multi_file_edit({cnt})')

    for st in check_res['structure']:
        if st['kind'] != 'stale_path':
            continue
        if stage == 'periodic' or st['path'] in touched_in_turn:
            drift_docs.setdefault(st['path'], set()).add('stale_path')
            continue
        # 增量阶段仅当失效断言路径与本轮变更路径重叠时才触发 sync_docs，防止存量文档债务在无关编辑时反复弹窗
        tgt = st.get('target', '').removeprefix('./').removeprefix('/').rstrip('/')
        if tgt and any(
            cp == tgt or cp.startswith(tgt + '/') or tgt.startswith(cp + '/')
            for cp in seen_change_paths
        ):
            drift_docs.setdefault(st['path'], set()).add('stale_path')

    if drift_docs:
        add_action(
            'sync_docs',
            'doc_sync',
            'high',
            f'{len(drift_docs)} 篇地图/子系统文档命中本轮变更信号，需核查并同步最小契约差异',
            sorted(drift_docs.keys()),
            'references/sync-routing.md',
        )

    # 2d. L1 目录布局/扇出信号（始终走 restructure 策略，默认 propose）
    struct_signals = [
        s for s in check_res['structure']
        if s['kind'] in ('file_fanout', 'dir_fanout', 'root_clutter', 'lonely_dir', 'shell_dir')
    ]
    if struct_signals:
        add_action(
            'propose_restructure',
            'restructure',
            'low',
            f'检测到 {len(struct_signals)} 处目录布局/扇出信号（仅评估或提案，严禁未经批准 git mv）',
            sorted({s['path'] for s in struct_signals}),
            'references/layout.md',
        )

    # 2e. 进化慢环触发（仅在 periodic、pre_commit、或 post_edit 涉及实质源码/LESSONS 时评估，纯改 README 不打扰）
    should_check_slow_loop = (
        stage in ('pre_commit', 'periodic')
        or bool(substantive_sources)
        or lessons_touched
    )
    gov_summary = _build_governance_summary(root, cfg, gov_docs, git_info)
    retro_summary: dict | None = None

    if should_check_slow_loop:
        lessons_info = parse_lessons_file(gov_docs['lessons'], cfg) if gov_docs['lessons'] is not None else None
        if lessons_info and lessons_info['promotion_candidates']:
            titles = [c['title'] for c in lessons_info['promotion_candidates'][:5]]
            add_action(
                'promote_lessons',
                'lessons_evolution',
                'high',
                f'LESSONS.md 有 {len(lessons_info["promotion_candidates"])} 条教训达到三振晋升阈值（≥{lessons_info["promotion_threshold"]}×），需晋升至 {cfg["governance"]["standards_file"]}',
                titles,
                'references/evolution-loop.md',
            )
            add_action(
                'escalate_guard',
                'global_guard',
                'medium',
                '评估已晋升或高频复发规则是否可下沉为 L2 确定性守卫测试（含 Twin Guard）',
                titles,
                'references/constraints.md',
            )

        if lessons_info and lessons_info['bloat']:
            add_action(
                'compact_lessons',
                'lessons_evolution',
                'medium',
                f'{gov_docs["lessons_rel"]} 已达 {lessons_info["lines"]} 行（预算 {lessons_info["max_lines"]} 行），建议执行约束 GC 与历史流水压实',
                [gov_docs['lessons_rel']],
                'references/evolution-loop.md',
            )

        interval = cfg['governance']['retro_commit_interval']
        behind = gov_summary['watermark_commits_behind']
        if stage == 'periodic':
            retro = compute_retro_scan(root, scope=scope_prefix, config_path=config_path)
            retro_summary = {
                'scanned_commits': retro['rework']['scanned_commits'],
                'reverts': len(retro['rework']['revert_commits']),
                'rework_clusters': len(retro['rework']['rapid_rework_clusters']),
                'large_no_record': len(retro['rework']['large_commits_without_record']),
                'bypass_signals': len(retro['rework']['bypass_or_excuse_signals']),
            }
            if (
                retro['rework']['revert_commits']
                or retro['rework']['rapid_rework_clusters']
                or retro['rework']['bypass_or_excuse_signals']
                or retro['rework']['large_commits_without_record']
            ):
                add_action(
                    'run_retro',
                    'lessons_evolution',
                    'medium',
                    f'近期历史检出返工/绕过信号（revert={retro_summary["reverts"]}, 返工簇={retro_summary["rework_clusters"]}, 缺记录大提交={retro_summary["large_no_record"]}, 绕过={retro_summary["bypass_signals"]}）',
                    [gov_docs['lessons_rel'] or cfg['governance']['lessons_file']],
                    'references/evolution-loop.md',
                )
        elif behind is not None and behind >= interval:
            add_action(
                'run_retro',
                'lessons_evolution',
                'medium',
                f'距上次复盘水位线已新增 {behind} 个提交（阈值 {interval}），建议执行增量复盘',
                [gov_docs['lessons_rel'] or cfg['governance']['lessons_file']],
                'references/evolution-loop.md',
            )
        elif git_info['has_head'] and substantive_sources:
            # 轻量快查最近 5 个提交中是否刚发生 revert 或对当前改动文件的 48h 返工
            quick_rework = _scan_git_rework(
                root, cfg, repo_filter, git_info,
                since=f'{cfg["governance"]["rework_window_hours"]}.hours',
                scope_prefix=scope_prefix,
                max_commits=10,
            )
            touched_set = set(substantive_sources)
            hit_clusters = [c for c in quick_rework['rapid_rework_clusters'] if c['file'] in touched_set]
            if hit_clusters or quick_rework['revert_commits']:
                add_action(
                    'record_lesson',
                    'lessons_evolution',
                    'medium',
                    f'检测到近期返工/回退信号（同文件返工={len(hit_clusters)}, revert={len(quick_rework["revert_commits"])}），请核查根因并沉淀至 {cfg["governance"]["lessons_file"]}',
                    [c['file'] for c in hit_clusters] or [r['commit'] for r in quick_rework['revert_commits'][:3]],
                    'references/evolution-loop.md',
                )

    return {
        'root': str(root),
        'stage': stage,
        'tier': gov_docs['inferred_tier'],
        'autonomy': autonomy,
        'silent': len(actions) == 0,
        'entry_docs': entry_docs,
        'governance': gov_summary,
        'retro_summary': retro_summary,
        'actions': actions,
    }


def _resolve_commit(root: Path, ref: str) -> str | None:
    res = _run_git(root, ['rev-parse', '--verify', '--end-of-options', f'{ref}^{{commit}}'])
    return res.stdout.strip() if res and res.returncode == 0 else None


def _detect_default_base(root: Path) -> str | None:
    for ref in ('origin/main', 'origin/master', 'main', 'master', 'HEAD~1'):
        if _resolve_commit(root, ref):
            return ref
    return None


def _collect_ci_diff(root: Path, base_ref: str | None, head_ref: str) -> tuple[str | None, list[dict], str | None]:
    base_commit = _resolve_commit(root, base_ref) if base_ref else None
    if not base_commit:
        return None, [], f'无法解析 PR 基准 {base_ref or "(未找到默认基准)"}，请获取基准分支并检查 --base'
    head_commit = _resolve_commit(root, head_ref)
    if not head_commit:
        return None, [], f'无法解析 PR 目标 {head_ref}，请检查 --head'
    if head_commit != _resolve_commit(root, 'HEAD'):
        return None, [], f'PR 目标 {head_ref} 与工作树当前提交不同，请在所选提交的干净工作树中运行检查'
    status = _run_git(root, ['status', '--porcelain', '--untracked-files=normal', '--ignore-submodules=all'], binary=True)
    if not status or status.returncode != 0:
        return None, [], '无法验证 PR 工作树状态'
    if status.stdout:
        return None, [], 'PR 工作树包含本地变更，请在所选提交的干净工作树中运行检查'

    # 使用 merge-base，排除 PR 分叉后基准分支新增的提交。
    merge_base = _run_git(root, ['merge-base', base_commit, head_commit])
    if not merge_base or merge_base.returncode != 0 or not merge_base.stdout.strip():
        return None, [], f'无法找到 {base_ref} 与 {head_ref} 的共同祖先，请检查引用并获取完整历史'
    diff_base = merge_base.stdout.strip()
    diff = _run_git(root, ['diff', '--raw', '-z', '--find-renames=40%', diff_base, head_commit, '--'], binary=True)
    if not diff or diff.returncode != 0:
        return diff_base, [], f'无法读取 {base_ref} 至 {head_ref} 的 PR 变更'
    return diff_base, parse_git_diff_raw(diff.stdout), None


def compute_ci_check(
    root: Path,
    base_ref: str | None = None,
    head_ref: str = 'HEAD',
    strict_mapping: bool = False,
    strict_stale: bool = False,
    config_path: Path | None = None,
) -> dict:
    """面向 PR / CI 的零 LLM 门禁检查。"""
    root = root.resolve()
    chosen_base = base_ref or _detect_default_base(root)
    diff_base, changed_entries, git_error = _collect_ci_diff(root, chosen_base, head_ref)
    git_errors = [{'kind': 'git_diff', 'message': git_error}] if git_error else []
    check_res = {'errors': [], 'warnings': [], 'structure': []}
    cfg = load_config(root, config_path)
    repo_filter = RepoFilter(root, cfg)
    doc_dirs: dict[str, str] = {}
    mapping_rules: list[dict] = []
    subsystem_index: tuple[dict[str, list[str]], dict[str, list[str]]] = ({}, {})
    if not git_error:
        check_res = run_check(root, structure=True, config_path=config_path)
        if changed_entries:
            all_docs, _, doc_dirs = _collect_doc_index(root, repo_filter)
            gov_docs = discover_governance_docs(root, cfg)
            mapping_rules = parse_mapping_tables(root, all_docs, cfg)
            subsystem_index = _build_subsystem_source_index(root, gov_docs, repo_filter)
    stale_paths = [s for s in check_res['structure'] if s['kind'] == 'stale_path']

    touched_docs = {
        e['new_path'] for e in changed_entries
        if e['new_path'] == 'AGENTS.md'
        or e['new_path'].endswith('/AGENTS.md')
        or is_governance_doc_rel(e['new_path'], cfg)
    }
    expected_sync: dict[str, set[str]] = {}

    for entry in changed_entries:
        if entry['is_submodule']:
            continue
        new_p = entry['new_path']
        if new_p in touched_docs or is_excluded_rel_path(new_p, repo_filter):
            continue
        for doc_rel, reason, _ in _route_change_signals(
            entry, root, doc_dirs, mapping_rules,
            include_ancestor_signal=False,
            subsystem_index=subsystem_index,
        ):
            expected_sync.setdefault(doc_rel, set()).add(reason)

    unsynced_docs = [
        {'doc': doc, 'reasons': sorted(reasons)}
        for doc, reasons in sorted(expected_sync.items())
        if doc not in touched_docs
    ]

    exit_errors = [*git_errors, *check_res['errors']]
    if strict_stale:
        exit_errors.extend({'doc': s['path'], 'kind': 'stale_path', 'message': s['message']} for s in stale_paths)
    if strict_mapping:
        exit_errors.extend({
            'doc': u['doc'],
            'kind': 'unsynced_mapping',
            'message': f'{u["doc"]}: 本次变更命中映射/结构规则({", ".join(u["reasons"])})但未更新该文档',
        } for u in unsynced_docs)

    return {
        'root': str(root),
        'base': chosen_base,
        'diff_base': diff_base,
        'head': head_ref,
        'strict_mapping': strict_mapping,
        'strict_stale': strict_stale,
        'doc_errors': check_res['errors'],
        'git_errors': git_errors,
        'warnings': check_res['warnings'],
        'stale_paths': stale_paths,
        'unsynced_docs': unsynced_docs,
        'failed': bool(exit_errors),
        'blocking_errors': exit_errors,
    }


def _print_sync_plan_text(plan: dict) -> None:
    print(f'=== sync-plan ({plan["root"]} | scope={plan["scope"]} | docs={plan["doc_count"]}) ===')
    for lim in plan['git']['limitations']:
        print(f'  [limit] {lim}')
    if plan['stale_mapping_rows']:
        print('\n[映射表腐烂行（匹配 0 个 tracked 文件）]')
        for row in plan['stale_mapping_rows']:
            print(f'  - {row["source_doc"]}#L{row["line"]}: `{row["pattern"]}` -> {", ".join(row["targets"])}')
    if plan['submodule_pointer_changes']:
        print('\n[Submodule 指针变更（只报告，不改镜像内容）]')
        for sub in plan['submodule_pointer_changes']:
            print(f'  - {sub["status"]} {sub["new_path"]}')
    if not plan['targets']:
        print('\n未检测到命中任何 AGENTS.md 的代码变更（未命中仅表示基于现有信号无可检测漂移）。')
        return
    print(f'\n[路由命中文档 ({len(plan["targets"])} 篇)]')
    for t in plan['targets']:
        anchor = (t['baseline'] or 'NO_BASELINE')[:10]
        pub = ' | 涉及公开入口' if t['public_surface_touched'] else ''
        exist_tag = '' if t['exists'] else ' [目标文档不存在]'
        scope_tag = ' [作用域外，仅报告]' if t['outside_scope'] else ''
        print(f'  * {t["doc"]}{exist_tag}{scope_tag} (anchor={anchor}{pub})')
        print(f'    信号: {", ".join(t["reasons"])}')
        if t['matched_changes']:
            sample = ', '.join(t['matched_changes'][:6])
            extra = f' ...(+{len(t["matched_changes"]) - 6})' if len(t['matched_changes']) > 6 else ''
            print(f'    变更: {sample}{extra}')
        if t['renames']:
            for rn in t['renames'][:4]:
                print(f'    搬移: {rn["from"]} -> {rn["to"]} ({rn["status"]})')
        if t['assertion_candidates']:
            print(f'    信号3待核对标识符: {", ".join(t["assertion_candidates"][:8])}')


def _print_audit_metrics_text(metrics: dict) -> None:
    print(f'=== audit-metrics ({metrics["root"]} | scope={metrics["scope"]} | since={metrics["since"]} | loc={metrics["loc_engine"]}) ===')
    for lim in metrics['git']['limitations']:
        print(f'  [limit] {lim}')
    print('\n[高变更 × 文档新鲜度矩阵]')
    print('| 文档 | 窗口提交 | 文档后提交 | 滞后天数 | 触及文件 |')
    print('|---|---|---|---|---|')
    for row in metrics['freshness_matrix']:
        lag = f'{row["lag_days"]}d' if row['lag_days'] is not None else '-'
        doc_label = row['doc'] + ('（作用域外）' if row['outside_scope'] else '')
        print(f'| {doc_label} | {row["commits_in_window"]} | {row["commits_after_doc"]} | {lag} | {row["unique_files_touched"]} |')
    print('\n[子树加权代码量 Top]')
    print('| 目录 | 加权代码量 | 直接源文件 | 直接子目录 | 有篇 | 信号 |')
    print('|---|---|---|---|---|---|')
    for row in metrics['size_summary'][:20]:
        sig = ', '.join(row['signals']) if row['signals'] else '-'
        has_doc = 'Y' if row['has_doc'] else 'N'
        print(f'| {row["dir"]} | {row["weighted_loc"]} | {row["direct_sources"]} | {row["direct_child_dirs"]} | {has_doc} | {sig} |')
    gov = metrics.get('governance')
    if gov:
        print(
            f'\n[约束与治理摘要] tier={gov["tier"]} | subsystems={gov["subsystems_count"]} | '
            f'lessons={gov["lessons_lines"]}行(bloat={gov["lessons_bloat"]}) | '
            f'待晋升={gov["promotion_candidates_count"]} | 水位线滞后={gov["watermark_commits_behind"]}'
        )


def _print_retro_scan_text(res: dict) -> None:
    gov = res['governance']
    les = res['lessons']
    rw = res['rework']
    print(f'=== retro-scan ({res["root"]} | scope={res["scope"]} | tier={gov["tier"]} | range={rw["range"]}) ===')
    for lim in [*res['git']['limitations'], *rw['limitations']]:
        print(f'  [limit] {lim}')
    if les['exists']:
        wm = les['watermark']['commit'][:10] if les['watermark'] else 'NONE'
        bloat_tag = ' [BLOAT]' if les['bloat'] else ''
        print(
            f'\n[LESSONS.md] {les["lines"]}/{les["max_lines"]} 行{bloat_tag} | '
            f'watermark={wm} | active={les["active_count"]} | archived={les["archived_count"]}'
        )
        if les['promotion_candidates']:
            print(f'  [待晋升（Seen ≥ {les["promotion_threshold"]}× 不同日期）]')
            for item in les['promotion_candidates']:
                print(f'    - L{item["line"]} ({item["distinct_days"]}d): {item["title"]}')
        if les['near_promotion']:
            print('  [观察名单（差 1 次达到晋升）]')
            for item in les['near_promotion'][:10]:
                print(f'    - L{item["line"]} ({item["distinct_days"]}d): {item["title"]}')
    else:
        print('\n[LESSONS.md] 尚未建立（将在出现真实返工/纠错时自动生长）')

    print(
        f'\n[Git 返工与绕过扫描] scanned={rw["scanned_commits"]} | '
        f'reverts={len(rw["revert_commits"])} | rework_clusters={len(rw["rapid_rework_clusters"])} | '
        f'large_no_record={len(rw["large_commits_without_record"])} | '
        f'bypass={len(rw["bypass_or_excuse_signals"])} | ci_followups={len(rw["ci_or_guard_followups"])}'
    )
    if rw['revert_commits']:
        print('  [Revert 提交]')
        for c in rw['revert_commits'][:10]:
            print(f'    - {c["commit"]} {c["subject"]}')
    if rw['rapid_rework_clusters']:
        print('  [短时同文件返工簇]')
        for cl in rw['rapid_rework_clusters'][:10]:
            shas = ', '.join(c['commit'] for c in cl['commits'][:4])
            print(f'    - {cl["file"]}: {cl["commit_count"]} 次 / {cl["span_hours"]}h ({shas})')
    if rw['bypass_or_excuse_signals']:
        print('  [疑似逃避/绕过信号]')
        for b in rw['bypass_or_excuse_signals'][:10]:
            print(f'    - {b["commit"]} [{",".join(b["signals"])}] {b["subject"]}')
    if rw['large_commits_without_record']:
        print('  [缺少验证记录的大提交]')
        for lg in rw['large_commits_without_record'][:10]:
            print(f'    - {lg["commit"]} ({lg["changed_lines"]} 行) {lg["subject"]}')
    if res['recommended_watermark']:
        print(f'\n推荐新水位线: {res["recommended_watermark"]}')


def _print_pulse_text(res: dict) -> None:
    if res['stage'] == 'start':
        print(f'=== pulse (stage=start | tier={res["tier"]}) ===')
        if res['relevant_docs']:
            print('本任务优先阅读:')
            for d in res['relevant_docs']:
                print(f'  - {d}')
        elif res.get('bootstrap_deferred'):
            print('尚无 AGENTS.md；正常推进任务，完成实质改动后再自动顺手落精简根篇。')
        return
    if res['silent']:
        print(f'=== pulse (stage={res["stage"]} | tier={res["tier"]}) === SILENT (0 actions)')
        return
    print(f'=== pulse (stage={res["stage"]} | tier={res["tier"]} | actions={len(res["actions"])}) ===')
    for act in res['actions']:
        tag = 'AUTO' if act['autonomy'] == 'auto_apply' else 'PROPOSE'
        targets = ', '.join(act['targets'][:5])
        extra = f' ...(+{len(act["targets"]) - 5})' if len(act['targets']) > 5 else ''
        print(f'  [{tag}][{act["priority"]}] {act["kind"]}: {act["reason"]}')
        if targets:
            print(f'    目标: {targets}{extra}')
        print(f'    参考: {act["read_ref"]}')


def _print_ci_check_text(res: dict, fmt: str) -> None:
    if fmt == 'github':
        for err in res['git_errors']:
            print(f'::error title=AGENTS Map Git Error::{err["message"]}')
        for err in res['doc_errors']:
            file_arg = err.get('doc', 'AGENTS.md')
            print(f'::error file={file_arg},title=AGENTS Map Error::{err["message"]}')
        for w in res['warnings']:
            file_arg = w.get('doc', 'AGENTS.md')
            print(f'::warning file={file_arg},title=AGENTS Map Warning::{w["message"]}')
        stale_level = 'error' if res.get('strict_stale') else 'warning'
        for st in res['stale_paths']:
            print(f'::{stale_level} file={st["path"]},title=Stale Documented Path::{st["message"]}')
        map_level = 'error' if res.get('strict_mapping') else 'warning'
        for un in res['unsynced_docs']:
            print(f'::{map_level} file={un["doc"]},title=AGENTS.md Possibly Stale::{un["doc"]} 命中变更规则({", ".join(un["reasons"])})但本次未更新')
        return

    print(f'=== ci-check ({res["root"]} | {res["base"]}..{res["head"]}) ===')
    for err in [*res['git_errors'], *res['doc_errors']]:
        print(f'  [ERROR] {err["message"]}')
    for w in res['warnings']:
        print(f'  [warn] {w["message"]}')
    for st in res['stale_paths']:
        print(f'  [warn:stale] {st["message"]}')
    for un in res['unsynced_docs']:
        print(f'  [warn:sync] {un["doc"]}: 命中变更规则({", ".join(un["reasons"])})但本次未同步')
    status = 'FAILED' if res['failed'] else 'PASSED'
    print(f'结果: {status} | doc_errors={len(res["doc_errors"])} | stale={len(res["stale_paths"])} | unsynced={len(res["unsynced_docs"])}')


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog='agents_map_tools.sh',
        description='AGENTS Map 确定性工程工具链（pulse / retro-scan / sync-plan / audit-metrics / ci-check）。',
    )
    sub = parser.add_subparsers(dest='command', required=True)

    p_pulse = sub.add_parser('pulse', help='Harness 自主感知引擎：一次判断静默跳过或输出 auto_apply/propose 动作')
    p_pulse.add_argument('repo_root', nargs='?', default='.', help='目标仓库根目录')
    p_pulse.add_argument('--stage', choices=('start', 'post_edit', 'pre_commit', 'periodic'), default='post_edit', help='生命周期阶段')
    p_pulse.add_argument('--paths', action='append', default=[], help='本轮触及路径（可重复或逗号分隔）')
    p_pulse.add_argument('--scope', default=None, help='限定子目录作用域')
    p_pulse.add_argument('--config', type=Path, default=None, help='显式指定 .agents-map.json 路径')
    p_pulse.add_argument('--json', action='store_true', help='输出 JSON 格式')

    p_retro = sub.add_parser('retro-scan', help='进化慢环扫描：解析 LESSONS.md 三振待晋升/膨胀并挖掘 git 返工信号')
    p_retro.add_argument('repo_root', nargs='?', default='.', help='目标仓库根目录')
    p_retro.add_argument('--since', default=None, help='显式覆盖水位线的时间窗口（如 7.days）')
    p_retro.add_argument('--scope', default=None, help='仅扫描指定子目录')
    p_retro.add_argument('--max-commits', type=int, default=500, help='最多扫描提交数（默认 500）')
    p_retro.add_argument('--config', type=Path, default=None, help='显式指定 .agents-map.json 路径')
    p_retro.add_argument('--json', action='store_true', help='输出 JSON 格式')

    p_sync = sub.add_parser('sync-plan', help='生成基于独立基线与三层信号 1/2 的同步计划')
    p_sync.add_argument('repo_root', nargs='?', default='.', help='目标仓库根目录')
    p_sync.add_argument('--scope', default=None, help='仅输出与该子目录相关的变更与文档')
    p_sync.add_argument('--base', default=None, help='显式覆盖所有文档基线 ref')
    p_sync.add_argument('--config', type=Path, default=None, help='显式指定 .agents-map.json 路径')
    p_sync.add_argument('--json', action='store_true', help='输出 JSON 格式')

    p_audit = sub.add_parser('audit-metrics', help='统计高变更×新鲜度矩阵与加权代码量')
    p_audit.add_argument('repo_root', nargs='?', default='.', help='目标仓库根目录')
    p_audit.add_argument('--since', default='3.months', help='git churn 统计窗口（默认 3.months）')
    p_audit.add_argument('--scope', default=None, help='仅审计指定子目录')
    p_audit.add_argument('--top', type=int, default=20, help='Top 条目数上限')
    p_audit.add_argument('--config', type=Path, default=None, help='显式指定 .agents-map.json 路径')
    p_audit.add_argument('--json', action='store_true', help='输出 JSON 格式')

    p_ci = sub.add_parser('ci-check', help='面向 PR / CI 的零 LLM 门禁检查')
    p_ci.add_argument('repo_root', nargs='?', default='.', help='目标仓库根目录')
    p_ci.add_argument('--base', default=None, help='PR 基准 ref（如 origin/main）')
    p_ci.add_argument('--head', default='HEAD', help='PR 目标 ref（必须与干净工作树的 HEAD 一致）')
    p_ci.add_argument('--strict-mapping', action='store_true', help='命中映射表但未同步文档时返回非 0')
    p_ci.add_argument('--strict-stale', action='store_true', help='存在失效路径断言时返回非 0')
    p_ci.add_argument('--format', choices=('text', 'json', 'github'), default='text', help='输出格式')
    p_ci.add_argument('--config', type=Path, default=None, help='显式指定 .agents-map.json 路径')

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    root = Path(args.repo_root).resolve()
    if not root.is_dir():
        print(f'错误: 目录不存在: {root}', file=sys.stderr)
        return 2

    if args.command == 'pulse':
        res = compute_pulse(
            root,
            stage=args.stage,
            raw_paths=args.paths,
            scope=args.scope,
            config_path=args.config,
        )
        if args.json:
            print(json.dumps(res, ensure_ascii=False, indent=2))
        else:
            _print_pulse_text(res)
        return 0

    if args.command == 'retro-scan':
        res = compute_retro_scan(
            root,
            since=args.since,
            scope=args.scope,
            max_commits=args.max_commits,
            config_path=args.config,
        )
        if args.json:
            print(json.dumps(res, ensure_ascii=False, indent=2))
        else:
            _print_retro_scan_text(res)
        return 0

    if args.command == 'sync-plan':
        plan = compute_sync_plan(root, scope=args.scope, base_ref=args.base, config_path=args.config)
        if args.json:
            print(json.dumps(plan, ensure_ascii=False, indent=2))
        else:
            _print_sync_plan_text(plan)
        return 0

    if args.command == 'audit-metrics':
        metrics = compute_audit_metrics(
            root, since=args.since, scope=args.scope, top=args.top, config_path=args.config,
        )
        if args.json:
            print(json.dumps(metrics, ensure_ascii=False, indent=2))
        else:
            _print_audit_metrics_text(metrics)
        return 0

    if args.command == 'ci-check':
        res = compute_ci_check(
            root,
            base_ref=args.base,
            head_ref=args.head,
            strict_mapping=args.strict_mapping,
            strict_stale=args.strict_stale,
            config_path=args.config,
        )
        if args.format == 'json':
            print(json.dumps(res, ensure_ascii=False, indent=2))
        else:
            _print_ci_check_text(res, args.format)
        return 1 if res['failed'] else 0

    return 0


if __name__ == '__main__':
    sys.exit(main())
