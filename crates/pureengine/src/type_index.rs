//! Name resolution over Bevy's `TypeRegistry`.
//!
//! Agents (and scripts) name components by their short type name — `Transform`,
//! `MeshMaterial3d<StandardMaterial>` — or by full type path. This module builds the lookup
//! tables once per registry state and classifies every registered type.

use std::{collections::HashMap, sync::Arc};

use bevy::{
    ecs::{
        reflect::{AppTypeRegistry, ReflectComponent, ReflectMessage, ReflectResource},
        resource::Resource,
        world::World,
    },
    reflect::TypeRegistry,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use pure_spec::{EngineError, ErrorCode};

use crate::log_buffer::LogLevel;

/// What a registered Rust type is in the ECS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TypeKind {
    Component,
    Resource,
    Message,
    Type,
}

#[derive(Debug, Clone)]
pub struct TypeEntry {
    pub type_id: std::any::TypeId,
    pub type_path: String,
    /// Human-facing name: `Transform`, `MeshMaterial3d<StandardMaterial>`.
    pub name: String,
    pub kind: TypeKind,
    pub docs: Option<&'static str>,
}

/// Cached lookup tables. Rebuilt whenever the registry grows.
pub struct TypeIndex {
    entries: HashMap<std::any::TypeId, TypeEntry>,
    by_name: HashMap<String, Vec<std::any::TypeId>>,
    by_name_ci: HashMap<String, Vec<std::any::TypeId>>,
    by_path: HashMap<String, std::any::TypeId>,
    count: usize,
}

#[derive(Resource, Default)]
pub struct TypeIndexRes {
    count: usize,
    index: Option<Arc<TypeIndex>>,
}

/// A short human-facing name for a type path: last segment, generic arguments shortened.
pub fn short_name(type_path: &str) -> String {
    fn ident(segment: &str) -> &str {
        segment.rsplit("::").next().unwrap_or(segment)
    }
    match type_path.split_once('<') {
        None => ident(type_path).to_string(),
        Some((base, rest)) => {
            let args = rest.strip_suffix('>').unwrap_or(rest);
            let mut depth = 0usize;
            let mut parts: Vec<&str> = Vec::new();
            let mut start = 0usize;
            for (i, ch) in args.char_indices() {
                match ch {
                    '<' | '(' => depth += 1,
                    '>' | ')' => depth = depth.saturating_sub(1),
                    ',' if depth == 0 => {
                        parts.push(&args[start..i]);
                        start = i + 1;
                    }
                    _ => {}
                }
            }
            parts.push(&args[start..]);
            let rendered: Vec<String> = parts
                .iter()
                .map(|part| {
                    let part = part.trim();
                    if part.len() > 24 || part.contains("::") && !part.contains('<') {
                        ident(part).to_string()
                    } else {
                        short_name(part)
                    }
                })
                .collect();
            format!("{}<{}>", ident(base), rendered.join(", "))
        }
    }
}

impl TypeIndex {
    pub fn build(registry: &TypeRegistry) -> Self {
        let mut index = Self {
            entries: HashMap::new(),
            by_name: HashMap::new(),
            by_name_ci: HashMap::new(),
            by_path: HashMap::new(),
            count: 0,
        };
        for registration in registry.iter() {
            let info = registration.type_info();
            let type_path = info.type_path().to_string();
            // Registering `ReflectResource` / `ReflectMessage` also registers `ReflectComponent`
            // (resources and messages live on entities), so those are checked first.
            let kind = if registration.data::<ReflectResource>().is_some() {
                TypeKind::Resource
            } else if registration.data::<ReflectMessage>().is_some() {
                TypeKind::Message
            } else if registration.data::<ReflectComponent>().is_some() {
                TypeKind::Component
            } else {
                TypeKind::Type
            };
            let entry = TypeEntry {
                type_id: registration.type_id(),
                type_path: type_path.clone(),
                name: short_name(&type_path),
                kind,
                docs: info.docs(),
            };
            index.by_path.insert(type_path, entry.type_id);
            index
                .by_name
                .entry(entry.name.clone())
                .or_default()
                .push(entry.type_id);
            index
                .by_name_ci
                .entry(entry.name.to_ascii_lowercase())
                .or_default()
                .push(entry.type_id);
            index.entries.insert(entry.type_id, entry);
            index.count += 1;
        }
        index
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn entry(&self, type_id: std::any::TypeId) -> Option<&TypeEntry> {
        self.entries.get(&type_id)
    }

    pub fn entries(&self) -> impl Iterator<Item = &TypeEntry> {
        self.entries.values()
    }

    /// Does the type have `ReflectDefault` registered?
    /// Resolve a type by short name, full path, or case-insensitive name.
    pub fn resolve(&self, name: &str) -> Result<&TypeEntry, EngineError> {
        let name = name.trim();
        if let Some(id) = self.by_path.get(name) {
            return Ok(&self.entries[id]);
        }
        let candidates: &[std::any::TypeId] = self
            .by_name
            .get(name)
            .or_else(|| self.by_name_ci.get(&name.to_ascii_lowercase()))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        match candidates.len() {
            1 => Ok(&self.entries[&candidates[0]]),
            0 => Err(self.not_found(name)),
            _ => {
                let paths: Vec<String> = candidates
                    .iter()
                    .map(|id| self.entries[id].type_path.clone())
                    .collect();
                let err = EngineError::new(
                    ErrorCode::NotFound,
                    format!("type name `{name}` is ambiguous"),
                )
                .with_hint("use the full type path");
                Err(err.with_details(json!({ "kind": "type", "value": name, "candidates": paths })))
            }
        }
    }

    pub fn resolve_kind(&self, name: &str, kind: TypeKind) -> Result<&TypeEntry, EngineError> {
        let entry = self.resolve(name)?;
        if entry.kind != kind {
            return Err(EngineError::new(
                ErrorCode::InvalidParams,
                format!(
                    "`{}` is a {} here, not a {}",
                    entry.name,
                    kind_label(entry.kind),
                    kind_label(kind)
                ),
            ));
        }
        Ok(entry)
    }

    fn not_found(&self, name: &str) -> EngineError {
        let suggestions = self.suggest(name, 4);
        let mut err = EngineError::not_found("type", name);
        if !suggestions.is_empty() {
            err = err.with_hint(format!("did you mean `{}`?", suggestions[0]));
        }
        err.with_details(json!({ "kind": "type", "value": name, "suggestions": suggestions }))
    }

    /// Closest type names, best first.
    pub fn suggest(&self, input: &str, limit: usize) -> Vec<String> {
        let lower = input.to_ascii_lowercase();
        let mut scored: Vec<(f64, &str)> = self
            .entries
            .values()
            .map(|entry| {
                let name = entry.name.to_ascii_lowercase();
                let mut score = strsim::jaro_winkler(&lower, &name);
                if name.contains(&lower) || lower.contains(&name) {
                    score += 0.05;
                }
                (score.min(1.0), entry.name.as_str())
            })
            .filter(|(score, _)| *score >= 0.6)
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, name)| name.to_string())
            .collect()
    }

    /// How similar `input` is to the closest known name (0..1). Used to tell a typo of a
    /// built-in component from an intentional script component.
    pub fn similarity(&self, input: &str) -> f64 {
        let lower = input.to_ascii_lowercase();
        self.entries
            .values()
            .map(|entry| strsim::jaro_winkler(&lower, &entry.name.to_ascii_lowercase()))
            .fold(0.0, f64::max)
    }
}

fn kind_label(kind: TypeKind) -> &'static str {
    match kind {
        TypeKind::Component => "component",
        TypeKind::Resource => "resource",
        TypeKind::Message => "message",
        TypeKind::Type => "plain type",
    }
}

/// Get the cached index for `world`, rebuilding it if the registry grew.
pub fn index(world: &mut World) -> Arc<TypeIndex> {
    let registry_arc = world.resource::<AppTypeRegistry>().clone();
    let registry = registry_arc.read();
    let count = registry.iter().count();
    let mut res = world.resource_mut::<TypeIndexRes>();
    if let Some(index) = &res.index
        && res.count == count
    {
        return index.clone();
    }
    let index = Arc::new(TypeIndex::build(&registry));
    res.count = count;
    res.index = Some(index.clone());
    index
}

/// Log a warning once when a type lacks `ReflectDefault`, so engine maintainers can add it
/// to the registration list.
pub fn warn_no_default(ctx: &mut crate::ctx::EngineCtx, name: &str) {
    ctx.log(
        LogLevel::Warn,
        format!("type `{name}` has no registered default; construct all of its fields explicitly"),
    );
}

/// The list entry closest to `input` (for "did you mean" hints). `None` when nothing is close.
pub fn best_match(input: &str, candidates: &[String]) -> Option<String> {
    let lower = input.to_ascii_lowercase();
    candidates
        .iter()
        .map(|candidate| {
            (
                strsim::jaro_winkler(&lower, &candidate.to_ascii_lowercase()),
                candidate.clone(),
            )
        })
        .filter(|(score, _)| *score >= 0.7)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, candidate)| candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names_strip_paths_and_keep_generics() {
        assert_eq!(
            short_name("bevy_transform::components::transform::Transform"),
            "Transform"
        );
        assert_eq!(
            short_name(
                "bevy_pbr::mesh_material::MeshMaterial3d<bevy_pbr::pbr_material::StandardMaterial>"
            ),
            "MeshMaterial3d<StandardMaterial>"
        );
        assert_eq!(
            short_name("core::option::Option<alloc::vec::Vec<u32>>"),
            "Option<Vec<u32>>"
        );
        assert_eq!(short_name("glam::Vec3"), "Vec3");
    }

    #[test]
    fn empty_index_has_no_matches() {
        let index = TypeIndex::build(&TypeRegistry::empty());
        assert!(index.resolve("Transform").is_err());
        assert!(index.is_empty());
    }
}
