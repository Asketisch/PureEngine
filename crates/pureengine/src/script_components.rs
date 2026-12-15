//! Script-defined components.
//!
//! A Lua or TypeScript game needs per-entity state (`Velocity`, `Health`, ...) but there is
//! no Rust type behind those names. Rather than inventing a second query language, the
//! engine stores them in one map component and lets `world.spawn` / `world.query` /
//! `world.get` treat them exactly like built-in components:

//!
//! ```json
//! { "components": { "Transform": { "translation": [0, 0, 0] }, "Velocity": { "x": 1, "y": 0 } } }
//! ```
//!
//! Anything that is not the short name of a registered Rust type becomes a script
//! component (a near-miss of a built-in name is reported as an error instead).

use std::collections::BTreeMap;

use bevy::ecs::component::Component;
use serde_json::Value;

/// Per-entity storage of script components: name → arbitrary JSON.
#[derive(Component, Clone, Debug, Default, PartialEq)]
pub struct ScriptComponents(pub BTreeMap<String, Value>);

impl ScriptComponents {
    /// Insert or merge a component. Objects merge field by field; other values replace.
    pub fn set(&mut self, name: &str, value: Value) {
        match (self.0.get_mut(name), &value) {
            (Some(Value::Object(existing)), Value::Object(incoming)) => {
                for (key, field) in incoming {
                    existing.insert(key.clone(), field.clone());
                }
            }
            _ => {
                self.0.insert(name.to_string(), value);
            }
        }
    }

    pub fn remove(&mut self, name: &str) -> Option<Value> {
        self.0.remove(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }
}

/// Names must look like identifiers so they can be used as object keys everywhere.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_') && name.len() <= 64
}

/// Is `name` close enough to a registered type that it is probably a typo?
pub fn looks_like_typo(similarity: f64) -> bool {
    similarity >= 0.85
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn objects_merge_and_scalars_replace() {
        let mut components = ScriptComponents::default();
        components.set("Velocity", json!({ "x": 1, "y": 2 }));
        components.set("Velocity", json!({ "y": 3 }));
        assert_eq!(components.0["Velocity"], json!({ "x": 1, "y": 3 }));
        components.set("Health", json!(10));
        components.set("Health", json!(5));
        assert_eq!(components.0["Health"], json!(5));
        assert_eq!(components.remove("Health"), Some(json!(5)));
    }

    #[test]
    fn names_must_be_identifiers() {
        assert!(valid_name("Velocity"));
        assert!(valid_name("_private2"));
        assert!(!valid_name("2fast"));
        assert!(!valid_name("has space"));
        assert!(!valid_name(""));
    }
}
