#!/usr/bin/env python3
"""检查 AGENTS.md 的本地链接、可达性、行数预算与 CLAUDE.md 并存冲突，不预设文档语言。

--structure 额外给出代码位置初筛(advisory, 不计 error)：文件扇出、目录扇出、
根目录散件、碎目录/壳目录、失效的路径断言。判据见 references/layout.md。
"""
import argparse
import json
import os
import re
import sys
from pathlib import Path
from urllib.parse import unquote, urlsplit

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from agents_map_common import (  # noqa: E402
    ENTRY_DIRS,
    ENTRY_STEMS,
    RepoFilter,
    SCRIPT_EXTS,
    discover_agents_docs,
    discover_governance_docs,
    is_convention_wrapper,
    is_source_file,
    load_config,
    matches_any_pattern,
)

FENCE_RE = re.compile(r'(?ms)^[ \t]*(`{3,}|~{3,})[^\n]*\n.*?^[ \t]*\1[ \t]*$')
INLINE_CODE_RE = re.compile(r'`[^`\n]*`')
BACKTICK_RE = re.compile(r'`([^`\n]+)`')
UNWRAPPED_LINK_ATOM = r'(?:\\[()]|\\(?![()])|[^\\()\s])'
BALANCED_LINK_PART = UNWRAPPED_LINK_ATOM
# 常见实现允许目标内括号嵌套至少三层。
for _ in range(3):
    BALANCED_LINK_PART = rf'(?:{UNWRAPPED_LINK_ATOM}|\({BALANCED_LINK_PART}*\))'
LINK_USE_RE = re.compile(
    rf'(?P<image>!)?\[(?P<label>[^\]\n]*)\]'
    rf'(?:\(\s*(?P<inline><[^>\n]*>|{BALANCED_LINK_PART}*)'
    r'''(?:\s+(?:"[^"\n]*"|'[^'\n]*'|\([^)\n]*\)))?\s*\)'''
    r'|\[(?P<reference>[^\]\n]*)\])?'
)
REF_DEF_RE = re.compile(r'(?m)^[ \t]*\[([^\]]+)\]:[ \t]*(<[^>]+>|[^\s]+)')
LINE_REF_RE = re.compile(r'(?:#L\d+(?:-L?\d+)?|:\d+(?:-\d+|:\d+)?)$')
PATHISH_RE = re.compile(r'\.[A-Za-z0-9]{1,8}$')
DIR_ASCII_RE = re.compile(r'^[A-Za-z0-9_.\-/]+$')
PATH_TOKEN_SKIP = set(' <>{*|$~"\'?=()[]&;')
OS_ABS_PREFIXES = (
    '/usr/', '/etc/', '/var/', '/tmp/', '/opt/', '/bin/', '/sbin/',
    '/dev/', '/proc/', '/sys/', '/home/', '/root/',
    '/Applications/', '/Library/', '/System/', '/Volumes/',
)
BUNDLE_INTERNALS_RE = re.compile(r'^Contents/(?:Frameworks|Resources|MacOS)/')


def strip_fences(content: str) -> str:
    return FENCE_RE.sub('', content)


def extract_link_targets(content: str) -> list[str]:
    """剥除代码块与行内代码后，提取行内链接与引用式链接目标。"""
    text = INLINE_CODE_RE.sub('', strip_fences(content))
    ref_defs = {}
    for m in REF_DEF_RE.finditer(text):
        key = ' '.join(m.group(1).split()).casefold()
        ref_defs.setdefault(key, m.group(2).strip('<>'))
    targets = []
    for m in LINK_USE_RE.finditer(REF_DEF_RE.sub('', text)):
        if m.group('image'):
            continue
        inline = m.group('inline')
        if inline is not None:
            targets.append(re.sub(r'\\([()])', r'\1', inline.strip('<>')))
        else:
            key = ' '.join((m.group('reference') or m.group('label')).split()).casefold()
            if key in ref_defs:
                targets.append(ref_defs[key])
    return targets


def is_claude_pointer(claude_path: Path) -> bool:
    """判断 CLAUDE.md 是否已退化为指向 AGENTS.md 的精简指针（不构成矛盾）。"""
    try:
        lines = [ln.strip() for ln in claude_path.read_text(encoding='utf-8').splitlines() if ln.strip()]
    except OSError:
        return True
    if not lines:
        return True
    joined = '\n'.join(lines)
    return len(lines) <= 5 and ('AGENTS.md' in joined or '@AGENTS.md' in joined)


def resolve_scope_paths(root: Path, raw_paths: list[str]) -> tuple[set[Path], set[Path], set[Path], set[Path]] | None:
    """将 --paths 参数解析为 (direct_dirs_recursive, exact_parent_dirs, ancestor_targets, explicit_files)。"""
    if not raw_paths:
        return None
    direct_dirs: set[Path] = set()
    exact_dirs: set[Path] = set()
    ancestor_targets: set[Path] = set()
    explicit_files: set[Path] = set()
    for item in raw_paths:
        for part in item.split(','):
            token = part.strip()
            if not token:
                continue
            cand = Path(token)
            resolved = (cand if cand.is_absolute() else root / cand).resolve()
            if not (resolved == root or resolved.is_relative_to(root)):
                continue
            if resolved.is_file():
                explicit_files.add(resolved)
                target_dir = resolved.parent
                exact_dirs.add(target_dir)
            elif resolved.is_dir():
                target_dir = resolved
                direct_dirs.add(target_dir)
            else:
                target_dir = resolved if resolved.suffix == '' else resolved.parent
                while target_dir != root and not target_dir.exists():
                    target_dir = target_dir.parent
                exact_dirs.add(target_dir)
            cur = target_dir
            while True:
                ancestor_targets.add(cur)
                if cur == root:
                    break
                cur = cur.parent
    return direct_dirs, exact_dirs, ancestor_targets, explicit_files


def _check_markdown_links(
    doc: Path,
    root: Path,
    result: dict,
    broken_as_warning: bool = False,
) -> set[Path]:
    """检查单篇 Markdown 文档的本地相对链接，返回已解析且存在的目标路径集合。"""
    resolved_targets: set[Path] = set()
    try:
        content = doc.read_text(encoding='utf-8')
    except OSError:
        return resolved_targets
    rel = doc.relative_to(root).as_posix()
    for target in extract_link_targets(content):
        url = urlsplit(target)
        if url.scheme or url.netloc or target.startswith('#'):
            continue
        path = unquote(url.path)
        if not path:
            continue
        dest = (root / path.lstrip('/') if path.startswith('/') else doc.parent / path).resolve()
        if not dest.exists():
            if broken_as_warning:
                result['warnings'].append({
                    'doc': rel,
                    'kind': 'lessons_broken_link',
                    'target': target,
                    'message': f'{rel}: 历史链接已失效 -> {target}',
                })
            else:
                result['errors'].append({
                    'doc': rel,
                    'kind': 'broken_link',
                    'target': target,
                    'message': f'{rel}: 死链 -> {target}',
                })
        elif not (dest == root or dest.is_relative_to(root)):
            result['warnings'].append({
                'doc': rel,
                'kind': 'external_link',
                'target': target,
                'message': f'{rel}: 链接指向仓库根目录之外 -> {target}',
            })
        else:
            resolved_targets.add(dest)
    return resolved_targets


def is_in_scope(path: Path, direct_dirs: set[Path], exact_dirs: set[Path]) -> bool:
    if path in exact_dirs:
        return True
    return any(path == d or path.is_relative_to(d) for d in direct_dirs)


def check_stale_backtick_paths(
    doc: Path,
    root: Path,
    repo_filter: RepoFilter,
) -> list[dict]:
    """检查文档中反引号包裹的路径断言是否失效（layout.md 信号 7）。"""
    rel = doc.relative_to(root).as_posix()
    bases = [doc.parent]
    for anc in doc.parent.parents:
        if anc == root or anc.is_relative_to(root):
            bases.append(anc)
        else:
            break

    try:
        raw_content = doc.read_text(encoding='utf-8')
    except OSError:
        return []

    findings = []
    reported: set[str] = set()
    ignore_stale = repo_filter.cfg['ignore_stale_paths']
    for token in BACKTICK_RE.findall(strip_fences(raw_content)):
        cleaned = LINE_REF_RE.sub('', token.strip())
        if not cleaned or '/' not in cleaned:
            continue
        is_dir_hint = cleaned.endswith('/')
        t = cleaned.rstrip('/')
        if not t or '/' not in t:
            continue
        if any(ch in t for ch in PATH_TOKEN_SKIP):
            continue
        parsed = urlsplit(t)
        if parsed.scheme:
            continue
        if t.startswith('@') and t.count('/') == 1:
            continue
        if t in reported:
            continue

        if t.startswith(OS_ABS_PREFIXES):
            continue
        if BUNDLE_INTERNALS_RE.match(t):
            continue
        if t.startswith('..'):
            try:
                rel_dest = (doc.parent / t).resolve()
            except OSError:
                continue
            if not rel_dest.is_relative_to(root):
                continue
            if rel_dest.exists():
                continue
            # 目录索引篇（如 docs/AGENTS.md）常举例其直接子目录之间如何用 ../<sibling> 互链
            found_from_child = False
            try:
                for child_dir in doc.parent.iterdir():
                    if not child_dir.is_dir() or child_dir.name.startswith('.'):
                        continue
                    sub_dest = (child_dir / t).resolve()
                    if sub_dest.is_relative_to(root) and sub_dest.exists():
                        found_from_child = True
                        break
            except OSError:
                pass
            if found_from_child:
                continue
        else:
            repo_rel = t.removeprefix('/')
            if any((base / repo_rel).exists() or (base / 'src' / repo_rel).exists() for base in bases):
                continue

        first_seg = t.removeprefix('./').removeprefix('/').split('/')[0]
        if first_seg in repo_filter.cfg['exclude_dirs'] or first_seg in repo_filter.ignored_dirs:
            continue
        if first_seg.startswith('.') and not (root / first_seg).exists():
            continue
        if any(t == sm or t.startswith(sm + '/') for sm in repo_filter.submodules):
            continue
        if matches_any_pattern(t, ignore_stale):
            continue

        if is_dir_hint:
            if not DIR_ASCII_RE.match(t) or t.startswith('-'):
                continue
        elif not PATHISH_RE.search(t):
            continue

        reported.add(t)
        findings.append({
            'path': rel,
            'kind': 'stale_path',
            'target': cleaned if is_dir_hint else t,
            'message': f'{rel}: 位置断言失效 -> {t}（文档登记的路径不存在，见 references/layout.md）',
        })
    return findings


def run_check(
    root: Path,
    structure: bool = False,
    raw_paths: list[str] | None = None,
    config_path: Path | None = None,
) -> dict:
    """执行完整校验并返回结构化结果字典。"""
    root = root.resolve()
    cfg = load_config(root, config_path)
    repo_filter = RepoFilter(root, cfg)
    thresholds = cfg['thresholds']
    gov_docs = discover_governance_docs(root, cfg)
    scope = resolve_scope_paths(root, raw_paths or [])
    direct_dirs, exact_dirs, ancestor_targets, explicit_files = scope if scope else (set(), set(), set(), set())
    has_scope = scope is not None

    def gov_in_scope(path: Path) -> bool:
        if not has_scope:
            return True
        return path in explicit_files or any(path == d or path.is_relative_to(d) for d in direct_dirs)

    result = {
        'root': str(root),
        'doc_count': 0,
        'multi_repo_workspace': repo_filter.multi_repo_workspace,
        'config_file': cfg['config_file'],
        'governance': {
            'tier': gov_docs['inferred_tier'],
            'lessons': gov_docs['lessons_rel'],
            'standards': gov_docs['standards_rel'],
            'contributors': gov_docs['contributors_rel'],
            'subsystems_index': gov_docs['subsystems_index_rel'],
            'subsystems_count': len(gov_docs['subsystems']),
            'agent_setup': gov_docs['agent_setup_rels'],
        },
        'errors': [],
        'warnings': [],
        'structure': [],
        'claude_conflicts': [],
    }

    if cfg['config_error']:
        result['warnings'].append({
            'doc': '.agents-map.json',
            'kind': 'config',
            'message': cfg['config_error'],
        })

    docs = discover_agents_docs(root, repo_filter)
    result['doc_count'] = len(docs)
    checked_docs = {
        doc for doc in docs
        if not has_scope or doc.parent in ancestor_targets or is_in_scope(doc.parent, direct_dirs, exact_dirs)
    }

    if not docs and not structure:
        result['errors'].append({
            'doc': '.',
            'kind': 'no_docs',
            'message': '未发现任何 AGENTS.md',
        })
        return result

    if docs:
        edges = {doc: set() for doc in docs}
        for doc in docs:
            rel = doc.relative_to(root).as_posix()
            content = doc.read_text(encoding='utf-8')
            should_report = doc in checked_docs
            if should_report:
                lines = content.splitlines()
                limit = thresholds['root_max_lines'] if doc == root / 'AGENTS.md' else thresholds['doc_max_lines']
                if len(lines) > limit:
                    result['warnings'].append({
                        'doc': rel,
                        'kind': 'line_budget',
                        'lines': len(lines),
                        'limit': limit,
                        'message': f'{rel}: {len(lines)} 行 > {limit}，考虑精简或拆分',
                    })

                claude_file = doc.parent / 'CLAUDE.md'
                if claude_file.is_file() and not is_claude_pointer(claude_file):
                    claude_rel = claude_file.relative_to(root).as_posix()
                    result['claude_conflicts'].append(claude_rel)
                    result['warnings'].append({
                        'doc': claude_rel,
                        'kind': 'claude_conflict',
                        'message': f'{claude_rel}: 与 {rel} 并存且非精简指针（建议退化为指向 AGENTS.md 的指针，不自动修改）',
                    })

            for target in extract_link_targets(content):
                url = urlsplit(target)
                if url.scheme or url.netloc or target.startswith('#'):
                    continue
                path = unquote(url.path)
                if not path:
                    continue
                dest = (root / path.lstrip('/') if path.startswith('/') else doc.parent / path).resolve()
                if dest in edges:
                    edges[doc].add(dest)
                elif dest / 'AGENTS.md' in edges:
                    edges[doc].add(dest / 'AGENTS.md')
                elif not should_report:
                    continue
                elif not dest.exists():
                    result['errors'].append({
                        'doc': rel,
                        'kind': 'broken_link',
                        'target': target,
                        'message': f'{rel}: 死链 -> {target}',
                    })
                elif not (dest == root or dest.is_relative_to(root)):
                    result['warnings'].append({
                        'doc': rel,
                        'kind': 'external_link',
                        'target': target,
                        'message': f'{rel}: 链接指向仓库根目录之外 -> {target}',
                    })

        start = root / 'AGENTS.md'
        if start in edges:
            seen, pending = set(), [start]
            while pending:
                cur = pending.pop()
                if cur not in seen:
                    seen.add(cur)
                    pending.extend(edges[cur] - seen)
            for doc in docs:
                if doc in checked_docs and doc not in seen:
                    rel = doc.relative_to(root).as_posix()
                    result['errors'].append({
                        'doc': rel,
                        'kind': 'unreachable',
                        'message': f'无法从根篇访问: {rel}',
                    })
        else:
            result['warnings'].append({
                'doc': '.',
                'kind': 'no_root',
                'message': '无根篇，无法检查从根篇的可达性',
            })
    elif structure:
        result['warnings'].append({
            'doc': '.',
            'kind': 'no_docs',
            'message': '未发现任何 AGENTS.md，仅输出结构初筛信号',
        })

    # 存在感知的约束体系治理文档检查（未启用约束文档或 --paths 仅指向无关源码时保持 0 噪音）
    if gov_docs['all_files']:
        sub_index = gov_docs['subsystems_index']
        sub_index_targets: set[Path] = set()
        for gdoc in [p for p in (gov_docs['standards'], gov_docs['contributors'], sub_index) if p is not None]:
            if gov_in_scope(gdoc):
                targets = _check_markdown_links(gdoc, root, result, broken_as_warning=False)
                if gdoc == sub_index:
                    sub_index_targets = targets
        for sub_doc in gov_docs['subsystems']:
            if gov_in_scope(sub_doc):
                _check_markdown_links(sub_doc, root, result, broken_as_warning=False)

        if sub_index is not None and gov_docs['subsystems'] and gov_in_scope(sub_index):
            sub_index_rel = sub_index.relative_to(root).as_posix()
            for sub_doc in gov_docs['subsystems']:
                if sub_doc.resolve() not in sub_index_targets:
                    sub_rel = sub_doc.relative_to(root).as_posix()
                    result['warnings'].append({
                        'doc': sub_index_rel,
                        'kind': 'unindexed_subsystem',
                        'target': sub_rel,
                        'message': f'{sub_index_rel}: 未索引子系统参考 -> {sub_rel}',
                    })

        lessons_doc = gov_docs['lessons']
        if lessons_doc is not None and gov_in_scope(lessons_doc):
            _check_markdown_links(lessons_doc, root, result, broken_as_warning=True)
            try:
                lesson_lines = lessons_doc.read_text(encoding='utf-8').splitlines()
            except OSError:
                lesson_lines = []
            max_lesson_lines = cfg['governance']['lessons_max_lines']
            if max_lesson_lines > 0 and len(lesson_lines) > max_lesson_lines:
                lessons_rel = lessons_doc.relative_to(root).as_posix()
                result['warnings'].append({
                    'doc': lessons_rel,
                    'kind': 'lessons_bloat',
                    'lines': len(lesson_lines),
                    'limit': max_lesson_lines,
                    'message': f'{lessons_rel}: {len(lesson_lines)} 行 > {max_lesson_lines}，建议晋升满 3 次教训并压实归档历史条目',
                })

        root_agents = root / 'AGENTS.md'
        if root_agents.is_file() and gov_in_scope(root_agents):
            root_targets: set[Path] = set()
            try:
                root_content = root_agents.read_text(encoding='utf-8')
            except OSError:
                root_content = ''
            for target in extract_link_targets(root_content):
                url = urlsplit(target)
                if url.scheme or url.netloc or target.startswith('#'):
                    continue
                path = unquote(url.path)
                if not path:
                    continue
                dest = (root / path.lstrip('/') if path.startswith('/') else root / path).resolve()
                root_targets.add(dest)
            claude_root = root / 'CLAUDE.md'
            claude_text = ''
            if claude_root.is_file():
                try:
                    claude_text = claude_root.read_text(encoding='utf-8')
                except OSError:
                    claude_text = ''
            for entry_doc in (gov_docs['lessons'], gov_docs['standards'], sub_index, gov_docs['contributors']):
                if entry_doc is None:
                    continue
                entry_rel = entry_doc.relative_to(root).as_posix()
                linked_in_root = entry_doc.resolve() in root_targets
                linked_in_claude = (entry_doc == gov_docs['lessons'] and entry_rel in claude_text)
                if not linked_in_root and not linked_in_claude:
                    result['warnings'].append({
                        'doc': 'AGENTS.md',
                        'kind': 'unlinked_governance',
                        'target': entry_rel,
                        'message': f'AGENTS.md: 根篇未链接已存在的治理文档 -> {entry_rel}',
                    })

    if structure:
        source_dirs: set[Path] = set()
        nodes: list[tuple[Path, list[str], list[str]]] = []
        child_names: dict[Path, list[str]] = {}
        root_sources = 0

        for current, dirs, files in os.walk(root, followlinks=False):
            base = Path(current)
            kept = sorted(d for d in dirs if not repo_filter.is_struct_prunable(base, d))
            dirs[:] = kept
            child_names[base] = kept

            sources = [f for f in files if is_source_file(f)]
            non_hidden_files = [f for f in files if not f.startswith('.')]
            if sources:
                source_dirs.add(base)
            nodes.append((base, sources, non_hidden_files))
            if base == root:
                root_sources = len(sources)

            rel = '.' if base == root else base.relative_to(root).as_posix()
            if has_scope and not is_in_scope(base, direct_dirs, exact_dirs):
                continue
            if rel != '.' and repo_filter.is_structure_path_ignored(rel):
                continue
            if len(sources) > thresholds['min_sources']:
                result['structure'].append({
                    'path': rel,
                    'kind': 'file_fanout',
                    'count': len(sources),
                    'threshold': thresholds['min_sources'],
                    'message': f'{rel}: {len(sources)} 个直接源文件(>{thresholds["min_sources"]})，评估按功能分子目录(见 references/restructure.md)',
                })

        if root_sources > thresholds['root_max_sources']:
            if not has_scope or is_in_scope(root, direct_dirs, exact_dirs):
                result['structure'].append({
                    'path': '.',
                    'kind': 'root_clutter',
                    'count': root_sources,
                    'threshold': thresholds['root_max_sources'],
                    'message': f'.: 仓库根直接平铺 {root_sources} 个源文件(>{thresholds["root_max_sources"]})，评估是否违反项目落点约定(见 references/layout.md)',
                })

        substantial: set[Path] = set()
        for src_dir in source_dirs:
            cur = src_dir
            while True:
                substantial.add(cur)
                if cur == root:
                    break
                parent = cur.parent
                if parent != root and not parent.is_relative_to(root):
                    break
                cur = parent

        for base, names in child_names.items():
            rel = '.' if base == root else base.relative_to(root).as_posix()
            if has_scope and base not in ancestor_targets and not is_in_scope(base, direct_dirs, exact_dirs):
                continue
            if rel != '.' and repo_filter.is_structure_path_ignored(rel):
                continue
            count = sum(1 for name in names if (base / name) in substantial)
            if count > thresholds['max_child_dirs']:
                result['structure'].append({
                    'path': rel,
                    'kind': 'dir_fanout',
                    'count': count,
                    'threshold': thresholds['max_child_dirs'],
                    'message': f'{rel}: {count} 个直接子目录(>{thresholds["max_child_dirs"]})，评估插入分组层(见 references/restructure.md)',
                })

        single_sources_by_parent: dict[Path, int] = {}
        multi_sources_by_parent: dict[Path, int] = {}
        for base, sources, _ in nodes:
            if len(sources) == 1:
                counts = single_sources_by_parent
            elif len(sources) > 1:
                counts = multi_sources_by_parent
            else:
                continue
            counts[base.parent] = counts.get(base.parent, 0) + 1

        for base, sources, non_hidden_files in nodes:
            if base == root:
                continue
            rel = base.relative_to(root).as_posix()
            if has_scope and not is_in_scope(base, direct_dirs, exact_dirs):
                continue
            if repo_filter.is_structure_path_ignored(rel):
                continue

            kept = child_names.get(base, [])
            has_sub_sources = any((base / child) in substantial for child in kept)

            # 壳目录（layout.md 信号 4）：无直接文件且仅含单个有源码子目录
            if (
                not non_hidden_files
                and len(kept) == 1
                and has_sub_sources
                and not is_convention_wrapper(base, root, kept[0])
            ):
                result['structure'].append({
                    'path': rel,
                    'kind': 'shell_dir',
                    'child': kept[0],
                    'message': f'{rel}: 仅含单个子目录({kept[0]})的壳目录，评估扁平化或按语义合并(见 references/layout.md)',
                })
                continue

            # 碎目录（单源文件且无源子目录且兄弟目录不以单文件为主）
            if len(sources) != 1 or base.name in ENTRY_DIRS or Path(sources[0]).stem in ENTRY_STEMS:
                continue
            if base == root / 'scripts':
                continue
            # Rust 同名模块伴生目录（如 state/reload.rs + state/reload/{smart_prompt.rs, tests.rs}）属于语言布局惯例
            if Path(sources[0]).suffix == '.rs' and (base.parent / f'{base.name}.rs').is_file():
                continue
            if sum(1 for fn in non_hidden_files if is_source_file(fn) or Path(fn).suffix.lower() in SCRIPT_EXTS) > 1:
                continue
            if has_sub_sources:
                continue
            singles = single_sources_by_parent[base.parent] - 1
            multis = multi_sources_by_parent.get(base.parent, 0)
            if singles and multis <= singles:
                continue
            result['structure'].append({
                'path': rel,
                'kind': 'lonely_dir',
                'message': f'{rel}: 单源文件目录，评估并入其引用者所在目录(见 references/layout.md)',
            })

        for doc in docs:
            if doc in checked_docs:
                result['structure'].extend(check_stale_backtick_paths(doc, root, repo_filter))
        for sub_doc in gov_docs['subsystems']:
            if gov_in_scope(sub_doc):
                result['structure'].extend(check_stale_backtick_paths(sub_doc, root, repo_filter))

    return result


def print_text_report(result: dict) -> None:
    for item in result['errors']:
        print(f'  [ERROR] {item["message"]}')
    for item in result['warnings']:
        print(f'  [warn] {item["message"]}')
    for item in result['structure']:
        print(f'  [struct] {item["message"]}')
    print(f'AGENTS.md 自检({result["root"]}): {result["doc_count"]} 篇 | error={len(result["errors"])}')


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog='check_agents_docs.sh',
        description='检查 AGENTS.md 链接/可达性/行预算，可选 --structure 做位置信号初筛。',
    )
    parser.add_argument('repo_root', nargs='?', default='.', help='目标仓库根目录（默认当前目录）')
    parser.add_argument('--structure', action='store_true', help='输出代码位置与失效路径断言初筛信号')
    parser.add_argument('--paths', action='append', default=[], help='仅报告指定路径关联的目录与祖先（可重复或逗号分隔）')
    parser.add_argument('--config', type=Path, default=None, help='显式指定 .agents-map.json 路径')
    parser.add_argument('--json', action='store_true', help='输出 JSON 格式结果')
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    root = Path(args.repo_root).resolve()
    if not root.is_dir():
        print(f'错误: 目录不存在: {root}', file=sys.stderr)
        return 2
    res = run_check(root, structure=args.structure, raw_paths=args.paths, config_path=args.config)
    if args.json:
        print(json.dumps(res, ensure_ascii=False, indent=2))
    else:
        print_text_report(res)
    return 1 if res['errors'] else 0


if __name__ == '__main__':
    sys.exit(main())
