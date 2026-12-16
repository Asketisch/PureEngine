//! Unified path domains (ADR-0006 §2, project-format §4).
use pure_spec::EngineError;
use std::path::{Component, Path, PathBuf};
fn err(msg: &str) -> EngineError {
    EngineError::param_error(
        "path",
        msg,
        Some(
            "write only under `.pure/screenshots/` or `.pure/saves/`, relative to the project root"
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
/// Resolve a caller-relative output path into `.pure/saves` (bare name) or validate inside `.pure/{screenshots,saves}`.
pub fn resolve_output(root: &Path, relative: &Path, kind: &str) -> Result<PathBuf, EngineError> {
    let rel = normalized_rel(relative)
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
pub fn assert_not_blacklisted(root: &Path, target: &Path) -> Result<(), EngineError> {
    if is_blacklisted(root, target) {
        Err(err("refusing to overwrite a protected project path"))
    } else {
        Ok(())
    }
}
