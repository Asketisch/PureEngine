//! The capability registry: the single contract behind every front end.
//!
//! A *capability* is a named operation (`"world.spawn"`) with a JSON-Schema description of
//! its params and result, documented examples, a danger class and a typed handler. The CLI,
//! the JSON-RPC server, the MCP server and every scripting language expose exactly this
//! registry — nothing is reachable one way and not the other.

use std::{any::TypeId, collections::BTreeMap, marker::PhantomData, sync::Arc};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use strsim::jaro_winkler;

use crate::error::{EngineError, ErrorCode};

/// How much harm a capability can do. Front ends use it for confirmations and for
/// `--dry-run` style previews.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Danger {
    /// Observes state; changes nothing.
    #[default]
    ReadOnly,
    /// Changes engine state (spawn, set, load...). Reversible by other capabilities.
    Mutating,
    /// Destroys data (despawn, clear, overwrite files). Cannot be undone.
    Destructive,
    /// Reaches outside the engine: network, child processes, writes outside the project.
    External,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stability {
    #[default]
    Stable,
    /// May change signature or behaviour in minor releases.
    Experimental,
}

/// A documented, schema-validated example call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Example {
    pub title: String,
    pub params: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl Example {
    pub fn new(title: impl Into<String>, params: Value) -> Self {
        Self {
            title: title.into(),
            params,
            description: None,
        }
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// Whether a capability finishes within one frame or produces an async operation envelope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Execution {
    #[default]
    Sync,
    Async,
}

impl Execution {
    pub fn is_sync(&self) -> bool {
        matches!(self, Self::Sync)
    }
}

/// Atomicity guarantee declared by a capability (ADR-0002).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Atomicity {
    All,
    #[default]
    None,
    PartialReported,
}

/// Primary side-effect domain of a capability (ADR-0002).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SideEffects {
    #[default]
    World,
    Files,
    Process,
}

/// Behavioral contract metadata for callers and planners (ADR-0002).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct Behavior {
    pub atomicity: Atomicity,
    pub side_effects: SideEffects,
    pub retryable: bool,
    pub idempotent: bool,
}

/// Shared JSON Schema for the ADR-0002 async acceptance envelope (`{op_id, capability, status}`).
pub fn accepted_envelope_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "op_id": { "type": "string", "description": "Monotonic operation id (`op-<session_id>-<seq>`)." },
            "capability": { "type": "string" },
            "status": {
                "type": "string",
                "enum": ["accepted", "running", "succeeded", "failed", "timed_out", "cancelled"]
            }
        },
        "required": ["op_id", "capability", "status"]
    })
}

/// The machine-readable description of one capability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CapabilitySpec {
    /// Dotted name, unique across the registry: `"<group>.<name>"`.
    pub name: String,
    pub group: String,
    /// One line.
    pub summary: String,
    /// Full explanation (markdown).
    pub description: String,
    /// JSON Schema of the params object, or `None` when the capability takes no params.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    /// JSON Schema of the result.
    pub result: Value,
    /// Sync (default) or cross-frame async execution (ADR-0002).
    #[serde(default, skip_serializing_if = "Execution::is_sync")]
    pub execution: Execution,
    /// JSON Schema of the acceptance envelope; present only when `execution == Async`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted: Option<Value>,
    /// Optional behavioral metadata (atomicity, side effects, retry/idempotency).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behavior: Option<Behavior>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<Example>,
    /// Error codes this capability can return beyond the common ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ErrorCode>,
    pub danger: Danger,
    pub stability: Stability,
    /// Permission a *script* needs to call it (`None` = always allowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// Engine Runtime Control only: script origins are always rejected, granted or not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub control_plane_only: bool,
    /// Optional precondition: `"window"`, `"audio"`, ... Calls fail with `UNSUPPORTED`
    /// when it is not met.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<String>,
    /// Name of the params field a bare CLI argument maps to (`pure describe world.spawn`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positional: Option<String>,
}

impl CapabilitySpec {
    /// Name without the group prefix.
    pub fn short_name(&self) -> &str {
        self.name
            .split_once('.')
            .map(|(_, s)| s)
            .unwrap_or(&self.name)
    }
}

/// An erased handler: `params` in, `result` out.
pub type Handler<C> = Arc<dyn Fn(&mut C, Value) -> Result<Value, EngineError> + Send + Sync>;

/// The typed shape every capability handler has.
pub type TypedHandler<C, P, R> = fn(&mut C, P) -> Result<R, EngineError>;

struct Entry<C> {
    spec: CapabilitySpec,
    handler: Handler<C>,
}

/// All capabilities bound to a context type `C` (the engine's `EngineCtx`).
pub struct Registry<C> {
    entries: BTreeMap<String, Entry<C>>,
}

impl<C: 'static> Default for Registry<C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<C: 'static> Registry<C> {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    /// Start registering a capability with typed params `P` and result `R`.
    pub fn capability<P, R>(
        &mut self,
        name: &str,
        summary: impl Into<String>,
    ) -> CapabilityBuilder<'_, C, P, R>
    where
        P: DeserializeOwned + JsonSchema + 'static,
        R: Serialize + JsonSchema + 'static,
    {
        let (group, _short) = match name.split_once('.') {
            Some((g, s)) if !g.is_empty() && !s.is_empty() => (g.to_string(), s.to_string()),
            _ => panic!("capability name `{name}` must look like `group.name`"),
        };
        let params = schema_of::<P>();
        CapabilityBuilder {
            registry: self,
            spec: CapabilitySpec {
                name: name.to_string(),
                group,
                summary: summary.into(),
                description: String::new(),
                params: if params.is_null() { None } else { Some(params) },
                result: schema_of::<R>(),
                execution: Execution::Sync,
                accepted: None,
                behavior: None,
                examples: Vec::new(),
                errors: Vec::new(),
                danger: Danger::Mutating,
                stability: Stability::Stable,
                permission: None,
                control_plane_only: false,
                requires: None,
                positional: None,
            },
            _marker: PhantomData,
        }
    }

    pub fn get(&self, name: &str) -> Option<&CapabilitySpec> {
        self.entries.get(name).map(|e| &e.spec)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &CapabilitySpec> {
        self.entries.values().map(|e| &e.spec)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(|s| s.as_str())
    }

    /// `group -> [capability names]`, sorted.
    pub fn groups(&self) -> BTreeMap<&str, Vec<&str>> {
        let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for spec in self.iter() {
            groups
                .entry(spec.group.as_str())
                .or_default()
                .push(spec.name.as_str());
        }
        groups
    }

    /// Closest registered names to `input` (best first), for "did you mean" hints.
    pub fn suggest(&self, input: &str, limit: usize) -> Vec<String> {
        let input = input.trim();
        let lower = input.to_ascii_lowercase();
        let mut scored: Vec<(f64, &str)> = self
            .names()
            .map(|name| {
                let n = name.to_ascii_lowercase();
                let mut score = jaro_winkler(&lower, &n);
                // Matching on the bare short name too, so `spawn` finds `world.spawn`.
                if let Some((_, short)) = name.rsplit_once('.') {
                    score = score.max(jaro_winkler(&lower, &short.to_ascii_lowercase()) * 0.95);
                }
                if n.contains(&lower) || lower.contains(&n) {
                    score += 0.05;
                }
                (score.min(1.0), name)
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

    /// Look a capability up or fail with suggestions.
    pub fn resolve(&self, name: &str) -> Result<Resolved<'_, C>, EngineError> {
        self.entries
            .get(name)
            .map(Resolved)
            .ok_or_else(|| EngineError::unknown_capability(name, &self.suggest(name, 3)))
    }

    /// Call a capability. Panics inside the handler are caught and reported as `INTERNAL`
    /// so one bad call cannot take the process down.
    pub fn call(&self, ctx: &mut C, name: &str, params: Value) -> Result<Value, EngineError> {
        self.resolve(name)?.call(ctx, params)
    }

    /// The whole registry as one JSON document (what `system.schema` returns).
    pub fn schema_document(&self) -> Value {
        let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for spec in self.iter() {
            groups
                .entry(spec.group.as_str())
                .or_default()
                .push(spec.name.as_str());
        }
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "PureEngine capability registry",
            "capabilities": self.iter().collect::<Vec<_>>(),
            "groups": groups,
            "errors": ErrorCode::ALL.iter().map(|c| json!({
                "code": c,
                "json_rpc": c.json_rpc(),
                "doc": c.doc(),
            })).collect::<Vec<_>>(),
        })
    }
}

impl ErrorCode {
    /// Every error class, in declaration order.
    pub const ALL: [ErrorCode; 13] = [
        ErrorCode::InvalidParams,
        ErrorCode::UnknownCapability,
        ErrorCode::NotFound,
        ErrorCode::StaleEntity,
        ErrorCode::InvalidState,
        ErrorCode::PermissionDenied,
        ErrorCode::Unsupported,
        ErrorCode::ScriptError,
        ErrorCode::Timeout,
        ErrorCode::Io,
        ErrorCode::Render,
        ErrorCode::Internal,
        ErrorCode::QuotaExceeded,
    ];
}

/// A capability looked up by name; lets callers inspect the spec (e.g. for permission
/// checks) before calling.
pub struct Resolved<'a, C>(&'a Entry<C>);

impl<C: 'static> Resolved<'_, C> {
    pub fn spec(&self) -> &CapabilitySpec {
        &self.0.spec
    }

    /// Invoke the handler. Panics are caught and reported as `INTERNAL` so one bad call
    /// cannot take the process down.
    pub fn call(self, ctx: &mut C, params: Value) -> Result<Value, EngineError> {
        let name = self.0.spec.name.as_str();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (self.0.handler)(ctx, params)
        }));
        match outcome {
            Ok(result) => result,
            Err(panic) => {
                let text = panic_message(&panic);
                Err(EngineError::internal(format!("`{name}` panicked: {text}"))
                    .with_hint("this is an engine bug — please report it with the params that triggered it"))
            }
        }
    }
}

fn panic_message(panic: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = panic.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// JSON Schema for `T`; `null` for `()` (no params).
pub fn schema_of<T: JsonSchema + 'static>() -> Value {
    if TypeId::of::<T>() == TypeId::of::<()>() {
        return Value::Null;
    }
    let schema = schemars::schema_for!(T);
    serde_json::to_value(&schema).unwrap_or_else(|_| json!({}))
}

/// Builder returned by [`Registry::capability`]; finishes with [`.handler(...)`](CapabilityBuilder::handler).
pub struct CapabilityBuilder<'a, C, P, R> {
    registry: &'a mut Registry<C>,
    spec: CapabilitySpec,
    _marker: PhantomData<fn(P) -> R>,
}

impl<C: 'static, P, R> CapabilityBuilder<'_, C, P, R>
where
    P: DeserializeOwned + JsonSchema + 'static,
    R: Serialize + JsonSchema + 'static,
{
    /// Full description (markdown). Replaces any earlier one.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.spec.description = description.into();
        self
    }

    /// Append a paragraph to the description.
    pub fn doc(mut self, paragraph: impl Into<String>) -> Self {
        if !self.spec.description.is_empty() {
            self.spec.description.push_str("\n\n");
        }
        self.spec.description.push_str(&paragraph.into());
        self
    }

    pub fn example(mut self, title: impl Into<String>, params: Value) -> Self {
        self.spec.examples.push(Example::new(title, params));
        self
    }

    /// Error codes callers should handle in addition to the generic ones.
    pub fn errors(mut self, errors: &[ErrorCode]) -> Self {
        self.spec.errors = errors.to_vec();
        self
    }

    pub fn danger(mut self, danger: Danger) -> Self {
        self.spec.danger = danger;
        self
    }

    pub fn experimental(mut self) -> Self {
        self.spec.stability = Stability::Experimental;
        self
    }

    /// Permission a *script* must hold to call this (`None` = always allowed).
    pub fn permission(mut self, permission: &str) -> Self {
        self.spec.permission = Some(permission.to_string());
        self
    }

    /// Restrict to trusted origins (Host/Rpc/Cli): scripts are always rejected.
    pub fn control_plane_only(mut self) -> Self {
        self.spec.control_plane_only = true;
        self
    }

    pub fn requires(mut self, requires: &str) -> Self {
        self.spec.requires = Some(requires.to_string());
        self
    }

    /// The params field that a bare CLI argument maps to.
    pub fn positional(mut self, field: &str) -> Self {
        self.spec.positional = Some(field.to_string());
        self
    }

    /// Mark this capability as cross-frame async with the given acceptance envelope Schema.
    pub fn async_op(mut self, accepted: Value) -> Self {
        self.spec.execution = Execution::Async;
        self.spec.accepted = Some(accepted);
        self
    }

    /// Declare optional behavioral metadata (atomicity, side effects, retry/idempotency).
    pub fn behavior(mut self, behavior: Behavior) -> Self {
        self.spec.behavior = Some(behavior);
        self
    }

    /// Finish registration with the typed handler.
    pub fn handler(self, handler: TypedHandler<C, P, R>) {
        let takes_no_params = self.spec.params.is_none();
        let schema = self.spec.params.clone().unwrap_or(Value::Null);
        let erased: Handler<C> = Arc::new(move |ctx, params| {
            let parsed: P = decode_params(params, takes_no_params, &schema)?;
            let result = handler(ctx, parsed)?;
            encode_result(result)
        });
        let CapabilityBuilder { registry, spec, .. } = self;
        if registry
            .entries
            .insert(
                spec.name.clone(),
                Entry {
                    spec,
                    handler: erased,
                },
            )
            .is_some()
        {
            panic!("capability registered twice");
        }
    }
}

fn decode_params<P: DeserializeOwned>(
    params: Value,
    takes_no_params: bool,
    schema: &Value,
) -> Result<P, EngineError> {
    // No-params capabilities tolerate `null`, `{}` and `[]`.
    if takes_no_params
        && (params.is_null()
            || params.as_object().is_some_and(|o| o.is_empty())
            || params.as_array().is_some_and(|a| a.is_empty()))
    {
        return serde_json::from_value(Value::Null)
            .map_err(|e| EngineError::internal(format!("failed to decode empty params: {e}")));
    }
    serde_path_to_error::deserialize(params).map_err(|err| {
        let path = err.path().to_string();
        EngineError::param_error(
            path,
            err.inner().to_string(),
            Some(
                "compare with `details.schema`, or run `system.describe` for this capability"
                    .into(),
            ),
        )
        .with_details(json!({ "path": err.path().to_string(), "schema": schema }))
    })
}

fn encode_result<R: Serialize>(result: R) -> Result<Value, EngineError> {
    serde_json::to_value(result)
        .map_err(|e| EngineError::internal(format!("failed to encode result: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ctx {
        total: i32,
    }

    #[derive(schemars::JsonSchema, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Add {
        /// Amount to add.
        amount: i32,
    }

    fn registry() -> Registry<Ctx> {
        let mut reg = Registry::new();
        reg.capability::<Add, i32>("math.add", "Add to the total")
            .description("Adds `amount` to the running total.")
            .example("add two", json!({ "amount": 2 }))
            .handler(|ctx: &mut Ctx, p| {
                ctx.total += p.amount;
                Ok(ctx.total)
            });
        reg.capability::<(), String>("math.read", "Read the total")
            .danger(Danger::ReadOnly)
            .handler(|ctx: &mut Ctx, ()| Ok(ctx.total.to_string()));
        reg
    }

    #[test]
    fn typed_round_trip() {
        let reg = registry();
        let mut ctx = Ctx { total: 40 };
        assert_eq!(
            reg.call(&mut ctx, "math.add", json!({ "amount": 2 }))
                .unwrap(),
            42
        );
        assert_eq!(reg.call(&mut ctx, "math.read", Value::Null).unwrap(), "42");
        assert_eq!(reg.call(&mut ctx, "math.read", json!({})).unwrap(), "42");
    }

    #[test]
    fn param_errors_point_at_the_path() {
        let reg = registry();
        let mut ctx = Ctx { total: 0 };
        let err = reg
            .call(&mut ctx, "math.add", json!({ "amount": "two" }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
        assert_eq!(err.details["path"], "amount");

        let err = reg
            .call(&mut ctx, "math.add", json!({ "ammount": 2 }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
        assert!(err.message.contains("ammount"), "{}", err.message);
    }

    #[test]
    fn unknown_names_get_suggestions() {
        let reg = registry();
        let mut ctx = Ctx { total: 0 };
        let err = reg
            .call(&mut ctx, "math.ad", json!({ "amount": 1 }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnknownCapability);
        assert_eq!(err.details["suggestions"][0], "math.add");
        assert_eq!(reg.suggest("read", 3), vec!["math.read".to_string()]);
    }

    #[test]
    fn handler_panics_become_internal_errors() {
        let mut reg: Registry<Ctx> = Registry::new();
        reg.capability::<(), ()>("boom.go", "Panics")
            .handler(|_: &mut Ctx, ()| panic!("kaboom"));
        let mut ctx = Ctx { total: 0 };
        let err = reg.call(&mut ctx, "boom.go", Value::Null).unwrap_err();
        assert_eq!(err.code, ErrorCode::Internal);
        assert!(err.message.contains("kaboom"));
    }

    #[test]
    fn schema_document_is_self_describing() {
        let doc = registry().schema_document();
        assert!(doc["capabilities"].is_array());
        assert_eq!(doc["groups"]["math"], json!(["math.add", "math.read"]));
        let add = doc["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "math.add")
            .unwrap();
        assert_eq!(add["params"]["properties"]["amount"]["type"], "integer");
        assert_eq!(
            add["params"]["properties"]["amount"]["description"],
            "Amount to add."
        );
        assert!(add.get("execution").is_none());
        assert!(add.get("accepted").is_none());
    }

    #[test]
    fn async_capability_exposes_execution_and_accepted_schema() {
        let mut reg: Registry<Ctx> = Registry::new();
        reg.capability::<(), Value>("job.run", "Runs across frames")
            .async_op(accepted_envelope_schema())
            .behavior(Behavior {
                atomicity: Atomicity::PartialReported,
                side_effects: SideEffects::Files,
                retryable: true,
                idempotent: false,
            })
            .handler(|_: &mut Ctx, ()| Ok(json!({ "ok": true })));
        let spec = reg.get("job.run").unwrap();
        let val = serde_json::to_value(spec).unwrap();
        assert_eq!(val["execution"], "async");
        assert_eq!(
            val["accepted"]["required"],
            json!(["op_id", "capability", "status"])
        );
        assert_eq!(val["behavior"]["atomicity"], "partial_reported");
        assert_eq!(val["behavior"]["side_effects"], "files");
        assert_eq!(val["behavior"]["retryable"], true);
        assert_eq!(val["behavior"]["idempotent"], false);
    }

    #[cfg(feature = "schema-check")]
    #[test]
    fn declared_examples_match_their_schemas() {
        assert_eq!(check::validate_examples(&registry()), Vec::<String>::new());
    }

    #[test]
    fn errors_list_has_no_duplicates() {
        let mut all: Vec<ErrorCode> = ErrorCode::ALL.to_vec();
        all.sort_by_key(|c| format!("{c:?}"));
        let before = all.len();
        all.dedup_by_key(|c| format!("{c:?}"));
        assert_eq!(before, all.len());
    }
}

#[cfg(feature = "schema-check")]
pub mod check {
    //! Validation of declared schemas against their examples. Used by test suites and `pure check`.
    use super::*;
    use jsonschema::validator_for;

    /// Validate every example against its capability's params schema. Returns the failures.
    pub fn validate_examples<C: 'static>(registry: &Registry<C>) -> Vec<String> {
        let mut failures = Vec::new();
        for spec in registry.iter() {
            if spec.params.is_none() {
                if let Some(example) = spec.examples.first()
                    && !example.params.is_null()
                {
                    failures.push(format!(
                        "{}: takes no params but example `{}` has some",
                        spec.name, example.title
                    ));
                }
                continue;
            }
            let Some(params_schema) = spec.params.as_ref() else {
                continue;
            };
            let Ok(validator) = validator_for(params_schema) else {
                failures.push(format!("{}: params schema does not compile", spec.name));
                continue;
            };
            for example in &spec.examples {
                if let Err(err) = validator.validate(&example.params) {
                    failures.push(format!(
                        "{}: example `{}` is invalid: {err}",
                        spec.name, example.title
                    ));
                }
            }
        }
        failures
    }
}
