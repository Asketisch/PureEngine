//! Unified path domains (ADR-0006 §2, project-format §4).
use pure_spec::EngineError;
use std::path::{Component, Path, PathBuf};
fn err(msg: &str) -> EngineError {
    EngineError::param_error(
        "path",
        msg,
        Some(
            "write only under `.pure/screenshots/`, `.pure/saves/`, `.pure/data/`, or `.pure/replays/`, relative to the project root"
                .into(),
        ),
    )
}
fn normalized_rel(path: &Path) -> Option<PathBuf> {
    if path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        return None;
    }
    Some(out)
}
fn canonical_or_parent(p: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    let mut cur = p.to_path_buf();
    while !cur.as_os_str().is_empty() && std::fs::canonicalize(&cur).is_err() {
        if !cur.pop() {
            break;
        }
    }
    let base = std::fs::canonicalize(&cur).unwrap_or(cur.clone());
    let rest = p.strip_prefix(&cur).unwrap_or(p);
    let mut out = base;
    for c in rest.components() {
        if let Component::Normal(s) = c {
            out.push(s)
        }
    }
    out
}
pub fn project_root(ctx: &mut crate::ctx::EngineCtx) -> PathBuf {
    ctx.session()
        .project
        .as_ref()
        .map(|p| p.root.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}
pub fn is_blacklisted(root: &Path, target: &Path) -> bool {
    let rels = [
        "project.toml",
        "AGENTS.md",
        "AGENTS.MD",
        "scripts",
        "tests",
        "assets",
    ];
    let root_c = canonical_or_parent(root);
    let t_c = canonical_or_parent(target);
    if let Ok(rel) = t_c.strip_prefix(&root_c)
        && rels
            .iter()
            .any(|b| rel == Path::new(b) || rel.starts_with(Path::new(b)))
    {
        return true;
    }
    // lexical fallback when dirs do not exist yet
    if let Ok(rel) = target.strip_prefix(root)
        && rels
            .iter()
            .any(|b| rel == Path::new(b) || rel.starts_with(Path::new(b)))
    {
        return true;
    }
    false
}
/// Resolve a caller-relative output path into `.pure/{screenshots,saves,data,replays}`.
pub fn resolve_output(root: &Path, relative: &Path, kind: &str) -> Result<PathBuf, EngineError> {
    if !matches!(kind, "screenshots" | "saves" | "data" | "replays") {
        return Err(err("unknown `.pure` output domain"));
    }
    let prefix = PathBuf::from(".pure").join(kind);
    let stripped = relative.strip_prefix(&prefix).unwrap_or(relative);
    let rel = normalized_rel(stripped)
        .ok_or_else(|| err("output paths must be relative and stay inside the project"))?;
    let target = root.join(".pure").join(kind).join(&rel);
    if is_blacklisted(root, &target) {
        return Err(err("output path is on the hard blacklist"));
    }
    let domain = canonical_or_parent(&root.join(".pure").join(kind));
    let resolved = canonical_or_parent(&target);
    if !resolved.starts_with(&domain) {
        return Err(err("output path escapes its `.pure` domain"));
    }
    Ok(target)
}
/// Resolve a read path under `.pure/{kind}` (or any allowed `.pure` read domain if `kind` matches).
pub fn resolve_domain_read(
    root: &Path,
    relative: &Path,
    kind: &str,
) -> Result<PathBuf, EngineError> {
    resolve_output(root, relative, kind)
}
/// Atomically write bytes to `target` using a sibling temp file + rename to prevent
/// half-written files on crash.
pub fn atomic_write(target: &Path, bytes: &[u8]) -> Result<(), EngineError> {
    use std::io::Write;
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| EngineError::io(parent.display(), &e))?;
    }
    let file_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("data");
    let tmp = target.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
    {
        let mut file =
            std::fs::File::create(&tmp).map_err(|e| EngineError::io(tmp.display(), &e))?;
        file.write_all(bytes)
            .map_err(|e| EngineError::io(tmp.display(), &e))?;
        file.sync_all()
            .map_err(|e| EngineError::io(tmp.display(), &e))?;
    }
    std::fs::rename(&tmp, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        EngineError::io(target.display(), &e)
    })
}
/// Screenshot: accept `<domain>/<name>` or bare filename (-> screenshots domain).
pub fn resolve_screenshot(root: &Path, relative: &Path) -> Result<PathBuf, EngineError> {
    let rel = normalized_rel(relative)
        .ok_or_else(|| err("screenshot paths must be relative and stay inside the project"))?;
    let target = if rel.starts_with(Path::new(".pure")) {
        root.join(&rel)
    } else {
        root.join(".pure/screenshots").join(&rel)
    };
    if is_blacklisted(root, &target) {
        return Err(err("screenshot path is on the hard blacklist"));
    }
    let d1 = canonical_or_parent(&root.join(".pure/screenshots"));
    let d2 = canonical_or_parent(&root.join(".pure/saves"));
    let resolved = canonical_or_parent(&target);
    if !resolved.starts_with(&d1) && !resolved.starts_with(&d2) {
        return Err(err("screenshot path escapes the output domain"));
    }
    Ok(target)
}

/// Read-only path under the project root (or `.pure/screenshots/<name>` for bare filenames).
pub fn resolve_project_read(root: &Path, relative: &Path) -> Result<PathBuf, EngineError> {
    let rel = normalized_rel(relative).ok_or_else(|| {
        EngineError::param_error(
            "path",
            "path must be relative and stay inside the project",
            Some(
                "use a relative path like `.pure/screenshots/base.png` or `tests/golden.png`"
                    .into(),
            ),
        )
    })?;
    let direct = root.join(&rel);
    let target = if direct.exists() || rel.components().count() > 1 {
        direct
    } else {
        root.join(".pure/screenshots").join(&rel)
    };
    let root_c = canonical_or_parent(root);
    let resolved = canonical_or_parent(&target);
    if !resolved.starts_with(&root_c) {
        return Err(EngineError::param_error(
            "path",
            "path escapes the project root",
            None,
        ));
    }
    Ok(target)
}
pub fn assert_not_blacklisted(root: &Path, target: &Path) -> Result<(), EngineError> {
    if is_blacklisted(root, target) {
        Err(err("refusing to overwrite a protected project path"))
    } else {
        Ok(())
    }
}
