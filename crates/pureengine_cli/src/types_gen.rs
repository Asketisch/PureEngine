use pure_spec::{Value, json};

/// JSON Schema -> TypeScript type conversion for `pure types`.
///
/// Precision rules (deterministic, registry-driven):
/// * titled object schemas become named interfaces (deduplicated by a structural key;
///   the few same-title/different-body collisions get a capability-qualified suffix);
/// * `required` drives optionality, `enum`/`const` become literal unions,
///   `["string","null"]` etc. become unions with `null`, `anyOf`/`oneOf` become unions,
///   `prefixItems` becomes a tuple, `additionalProperties: {}` becomes an index signature;
/// * a schema with no type information (`AnyValue`, `{}`) maps to `unknown` — honest,
///   rather than inventing a shape. Result types use the same rules as params.
struct DtsGen {
    /// structural key -> emitted type name
    named: std::collections::BTreeMap<String, String>,
    /// emitted declarations in first-seen order
    decls: Vec<String>,
    /// `$defs` name -> emitted type name (global pool; first body wins)
    defs: std::collections::BTreeMap<String, String>,
    /// all emitted names, for collision suffixing
    used: std::collections::HashSet<String>,
}

impl DtsGen {
    fn new() -> Self {
        Self {
            named: std::collections::BTreeMap::new(),
            decls: Vec::new(),
            defs: std::collections::BTreeMap::new(),
            used: std::collections::HashSet::new(),
        }
    }

    fn claim(&mut self, base: &str) -> String {
        let mut name = base.to_string();
        let mut n = 2;
        while self.used.contains(&name) {
            name = format!("{base}{n}");
            n += 1;
        }
        self.used.insert(name.clone());
        name
    }

    /// Structural identity of a schema body, ignoring annotations that do not affect types.
    fn key(schema: &Value) -> String {
        fn strip(v: &Value) -> Value {
            match v {
                Value::Object(m) => {
                    let mut out = serde_json::Map::new();
                    for (k, x) in m {
                        if matches!(
                            k.as_str(),
                            "$schema"
                                | "title"
                                | "description"
                                | "default"
                                | "examples"
                                | "deprecated"
                        ) {
                            continue;
                        }
                        out.insert(k.clone(), strip(x));
                    }
                    Value::Object(out)
                }
                Value::Array(a) => Value::Array(a.iter().map(strip).collect()),
                other => other.clone(),
            }
        }
        strip(schema).to_string()
    }

    /// Register the `$defs` of one schema into the global pool (recursively).
    fn absorb_defs(&mut self, schema: &Value) {
        if let Some(defs) = schema.get("$defs").and_then(|d| d.as_object()) {
            for (name, body) in defs {
                if self.defs.contains_key(name) {
                    continue;
                }
                let emitted = self.claim(name);
                self.defs.insert(name.clone(), emitted.clone());
                self.emit_named(&emitted, body);
            }
        }
        match schema {
            Value::Object(m) => {
                for x in m.values() {
                    self.absorb_defs(x);
                }
            }
            Value::Array(a) => {
                for x in a {
                    self.absorb_defs(x);
                }
            }
            _ => {}
        }
    }

    /// Emit a declaration for a named body and record it under its structural key.
    fn emit_named(&mut self, name: &str, body: &Value) {
        let body_type = self.type_of(body);
        // Enum/union aliases use `type`; object bodies use `interface`.
        let is_object = body.get("type").and_then(|t| t.as_str()) == Some("object")
            && body.get("properties").is_some();
        let decl = if is_object {
            format!("interface {name} {}", self.object_body(body))
        } else {
            format!("type {name} = {body_type};")
        };
        self.decls.push(decl);
        self.named.insert(Self::key(body), name.to_string());
    }

    fn object_body(&mut self, schema: &Value) -> String {
        let mut parts: Vec<String> = Vec::new();
        let required: std::collections::HashSet<&str> = schema
            .get("required")
            .and_then(|r| r.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        if let Some(props) = schema.get("properties").and_then(|p| p.as_object()) {
            for (prop, ptype) in props {
                let optional = if required.contains(prop.as_str()) {
                    ""
                } else {
                    "?"
                };
                let ty = if prop == "components"
                    && ptype.get("type").and_then(|v| v.as_str()) == Some("object")
                    && ptype.get("additionalProperties") == Some(&Value::Bool(true))
                {
                    "Components".to_string()
                } else if prop == "color" {
                    // Capability color params are serde_json::Value at the Rust layer,
                    // but every handler funnels them through color_from_json, which
                    // accepts exactly these forms (see caps/render.rs, caps/asset.rs).
                    match self.type_of(ptype).as_str() {
                        "unknown" => {
                            "string | [number, number, number] | [number, number, number, number]"
                                .into()
                        }
                        other => other.to_string(),
                    }
                } else {
                    self.type_of(ptype)
                };
                parts.push(format!("{prop}{optional}: {ty};"));
            }
        }
        match schema.get("additionalProperties") {
            Some(Value::Object(extra)) => {
                // Field with index signature: named index key type.
                let _ = extra;
                parts.push("[key: string]: unknown;".to_string());
            }
            Some(Value::Bool(true)) => parts.push("[key: string]: unknown;".to_string()),
            _ => {}
        }
        // component maps need string index over unknown values
        if schema.get("additionalProperties") == Some(&Value::Bool(true))
            && schema.get("properties").is_none()
        {
            // Record<string, unknown> handled at type_of level; nothing extra here.
        }
        format!("{{ {} }}", parts.join(" "))
    }

    fn type_of(&mut self, schema: &Value) -> String {
        // $ref -> pooled def name (absorbed beforehand by the caller for top-level schemas;
        // nested refs resolve through the same pool).
        if let Some(r) = schema.get("$ref").and_then(|v| v.as_str()) {
            if let Some(short) = r.strip_prefix("#/$defs/") {
                if let Some(emitted) = self.defs.get(short) {
                    return emitted.clone();
                }
                // Unknown def (should not happen after absorb): fall back to its bare name.
                return short.to_string();
            }
            return "unknown".into();
        }
        if let Some(c) = schema.get("const") {
            return ts_literal(c);
        }
        if let Some(enums) = schema.get("enum").and_then(|v| v.as_array()) {
            if enums.is_empty() {
                return "never".into();
            }
            return enums.iter().map(ts_literal).collect::<Vec<_>>().join(" | ");
        }
        for comb in ["anyOf", "oneOf"] {
            if let Some(alts) = schema.get(comb).and_then(|v| v.as_array()) {
                if alts.is_empty() {
                    return "unknown".into();
                }
                let parts: Vec<String> = alts.iter().map(|a| self.type_of(a)).collect();
                // Single-member union collapses.
                if parts.len() == 1 {
                    return parts[0].clone();
                }
                return parts.join(" | ");
            }
        }
        if let Some(tuple) = schema.get("prefixItems").and_then(|v| v.as_array()) {
            let parts: Vec<String> = tuple.iter().map(|a| self.type_of(a)).collect();
            return format!("[{}]", parts.join(", "));
        }
        if let Some(all) = schema.get("allOf").and_then(|v| v.as_array()) {
            let parts: Vec<String> = all.iter().map(|a| self.type_of(a)).collect();
            return parts.join(" & ");
        }
        match schema.get("type") {
            Some(Value::String(t)) => self.type_of_named(t, schema),
            Some(Value::Array(ts)) => {
                let parts: Vec<String> = ts
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(|t| self.type_of_named(t, schema))
                    .collect();
                if parts.is_empty() {
                    "unknown".into()
                } else if parts.len() == 1 {
                    parts[0].clone()
                } else {
                    parts.join(" | ")
                }
            }
            _ => {
                // No type at all (e.g. AnyValue): honest unknown.
                if schema.get("properties").is_some() {
                    self.object_body(schema)
                } else if schema.get("items").is_some() {
                    format!("{}[]", self.type_of(schema.get("items").unwrap()))
                } else {
                    "unknown".into()
                }
            }
        }
    }

    fn type_of_named(&mut self, t: &str, schema: &Value) -> String {
        match t {
            "string" => "string".into(),
            "integer" | "number" => "number".into(),
            "boolean" => "boolean".into(),
            "null" => "null".into(),
            "array" => match schema.get("items") {
                Some(items) => {
                    let inner = self.type_of(items);
                    if inner.contains(" | ") || inner.contains(" & ") {
                        format!("({inner})[]")
                    } else {
                        format!("{inner}[]")
                    }
                }
                None => "unknown[]".into(),
            },
            "object" => {
                if schema.get("properties").is_some() {
                    self.object_body(schema)
                } else {
                    // No declared properties: a string-keyed map of unknown values
                    // (covers the `additionalProperties` and bare-object cases alike).
                    "Record<string, unknown>".into()
                }
            }
            _ => "unknown".into(),
        }
    }

    /// Named (titled) top-level type for a params/result schema; emits the declaration
    /// on first sight and returns its name. Untitleable shapes fall back to inline.
    fn named_type(&mut self, schema: &Value, fallback_base: &str) -> String {
        let key = Self::key(schema);
        if let Some(name) = self.named.get(&key) {
            return name.clone();
        }
        let title = schema
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let base = match title {
            Some(t) => t.to_string(),
            None => fallback_base.to_string(),
        };
        // AnyValue / empty schema: no declaration, plain unknown.
        let bodiless = schema.get("type").is_none()
            && schema.get("properties").is_none()
            && schema.get("enum").is_none()
            && schema.get("anyOf").is_none()
            && schema.get("oneOf").is_none()
            && schema.get("const").is_none()
            && schema.get("$ref").is_none();
        if bodiless {
            return "unknown".into();
        }
        let name = if self.used.contains(&base) {
            // same title, different body: capability-qualified suffix
            let qualified = format!("{}{}", fallback_base, suffix_of(&base));
            if self.used.contains(&qualified) {
                self.claim(&qualified)
            } else {
                self.used.insert(qualified.clone());
                qualified
            }
        } else {
            self.claim(&base)
        };
        self.emit_named(&name, schema);
        name
    }
}

fn suffix_of(title: &str) -> String {
    // turn "ListResult" -> "ListResultList" is handled by caller via fallback; here just
    // return the title itself for the qualified composition fallback_base+title remainder.
    title.to_string()
}

fn ts_literal(v: &Value) -> String {
    match v {
        Value::String(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        _ => "unknown".into(),
    }
}

pub fn gen_dts(
    registry: &pureengine::ctx::CapabilityRegistry,
    component_docs: &std::collections::BTreeMap<String, Value>,
    nested_docs: &std::collections::BTreeMap<String, Value>,
) -> String {
    let mut g = DtsGen::new();
    // Reserve group interface names up front so user type titles cannot collide with them.
    for (group, _) in registry.groups() {
        g.claim(&format!("EngineGroup_{group}"));
    }
    g.claim("Engine");
    g.claim("EngineLog");
    let mut methods: Vec<String> = Vec::new();
    for (group, names) in &registry.groups() {
        let mut group_methods: Vec<String> = Vec::new();
        for name in names {
            let short = name.split_once('.').map(|(_, x)| x).unwrap_or(name);
            let spec = registry.get(name).unwrap();
            if let Some(params) = &spec.params {
                g.absorb_defs(params);
            }
            g.absorb_defs(&spec.result);
            let params_ty = match &spec.params {
                None => "Record<string, never>".to_string(),
                Some(params) => {
                    let fallback = pascal(&format!("{}_params", name.replace('.', "_")));
                    g.named_type(params, &fallback)
                }
            };
            let result_fallback = pascal(&format!("{}_result", name.replace('.', "_")));
            let result_ty = g.named_type(&spec.result, &result_fallback);
            // Params are optional only when the schema allows an empty object:
            // i.e. when the named type has no required fields we still keep `params`
            // optional in the signature for ergonomics? No — precision: a params type
            // with required fields must be passed. Optionality is expressed through
            // the type itself; the parameter is optional iff the type permits `{}`.
            let params_optional = spec
                .params
                .as_ref()
                .map(|p| {
                    let required = p.get("required").and_then(|r| r.as_array());
                    required.map(|r| r.is_empty()).unwrap_or(true)
                })
                .unwrap_or(true);
            let opt = if params_optional { "?" } else { "" };
            group_methods.push(format!(
                "  {short}(params{opt}: {params_ty}): {result_ty}; // {}",
                spec.summary.replace('\n', " ")
            ));
        }
        methods.push(format!(
            "interface EngineGroup_{group} {{\n{}\n}}",
            group_methods.join("\n")
        ));
    }
    let mut s =
        String::from("// Generated by `pure types` from the capability registry. Do not edit.\n");
    s.push_str("// Types are derived from the JSON Schemas in api.json (same registry input).\n");
    // `engine.log` is both the log-level logger and the `log.*` capability group at
    // runtime (group methods are merged into the same table), so type it as an
    // intersection rather than duplicating the `log` property.
    s.push_str("interface EngineLog extends EngineGroup_log { trace(...a: unknown[]): void; debug(...a: unknown[]): void; info(...a: unknown[]): void; warn(...a: unknown[]): void; error(...a: unknown[]): void }\n");
    s.push_str("declare const engine: Engine;\ndeclare global { const engine: Engine; }\ninterface Engine {\n  call(name: string, params?: unknown): unknown;\n  on(event: string, handler: (payload: any) => void): void;\n  on_snapshot(handler: () => unknown): void;\n  log: EngineLog;\n");
    for (group, _) in registry.groups() {
        // The `log` group is already declared above as the merged logger member.
        if group == "log" {
            continue;
        }
        s.push_str(&format!("  {group}: EngineGroup_{group};\n"));
    }
    s.push_str("}\n");
    for decl in &g.decls {
        s.push_str(decl);
        s.push('\n');
    }
    s.push_str(&gen_components_block(component_docs, nested_docs));
    for m in &methods {
        s.push_str(m);
        s.push('\n');
    }
    s.push_str("export default engine;\n");
    s
}

fn pascal(s: &str) -> String {
    let mut out = String::new();
    for part in s.split('_') {
        if part.is_empty() {
            continue;
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() { "Anon".into() } else { out }
}

/// Describe every registered component type through the live registry, for
/// `.d.ts` field-level precision. Enumerates `registry.components` (same
/// source as the CLI/RPC surface) instead of a hand-picked subset, then also
/// describes non-component types referenced by component fields (nested
/// structs, enums) so fields get inline shapes instead of `unknown`.
/// `registry.describe` is reused verbatim, so declarations cannot drift
/// from runtime truth. Types that fail to describe simply fall back.
pub fn describe_components() -> (
    std::collections::BTreeMap<String, Value>,
    std::collections::BTreeMap<String, Value>,
) {
    let mut ctx = pureengine::caps::TestCtx::new();
    let mut names: Vec<String> = Vec::new();
    if let Ok(list) = ctx.call(
        "registry.components",
        json!({ "kind": "component", "limit": 1000 }),
    ) && let Some(types) = list.get("types").and_then(|v| v.as_array())
    {
        for t in types {
            if let Some(n) = t.get("name").and_then(|v| v.as_str()) {
                names.push(n.to_string());
            }
        }
    }
    let mut comps = std::collections::BTreeMap::new();
    for name in &names {
        if let Ok(doc) = ctx.call("registry.describe", json!({ "name": name })) {
            comps.insert(name.clone(), doc);
        }
    }
    // Two rounds are enough: nested types' own fields are covered by round 2.
    let mut nested = std::collections::BTreeMap::new();
    for _ in 0..2 {
        let mut candidates: Vec<String> = Vec::new();
        for doc in comps.values().chain(nested.values()) {
            if let Some(fields) = doc.get("fields").and_then(|f| f.as_array()) {
                for f in fields {
                    if let Some(t) = f.get("type").and_then(|v| v.as_str()) {
                        let base = base_type_name(t);
                        if !is_primitiveish(&base)
                            && !comps.contains_key(&base)
                            && !nested.contains_key(&base)
                            && !candidates.contains(&base)
                        {
                            candidates.push(base);
                        }
                    }
                }
            }
        }
        if candidates.is_empty() {
            break;
        }
        for c in candidates {
            if let Ok(doc) = ctx.call("registry.describe", json!({ "name": c })) {
                nested.insert(c, doc);
            }
        }
    }
    (comps, nested)
}

fn base_type_name(t: &str) -> String {
    let mut s = t.trim();
    while let Some(inner) = s
        .strip_prefix("Option<")
        .or_else(|| s.strip_prefix("Vec<"))
        .or_else(|| s.strip_prefix("Box<"))
        .and_then(|x| x.strip_suffix('>'))
    {
        s = inner.trim();
    }
    s.rsplit("::").next().unwrap_or(s).trim().to_string()
}

fn is_primitiveish(t: &str) -> bool {
    matches!(
        t,
        "bool"
            | "f32"
            | "f64"
            | "usize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "String"
            | "str"
            | "char"
            | "Vec2"
            | "Vec3"
            | "Vec4"
            | "Quat"
            | "Color"
            | "LinearRgba"
            | "Entity"
            | "HashedStr"
    ) || t.starts_with("Handle<")
}

/// `Components` map type for `world.spawn`/`world.set` params: every
/// registered component gets a field-level interface (or scalar/enum type);
/// the index signature keeps script components (unknown names = plain JSON)
/// legal, mirroring runtime semantics.
fn gen_components_block(
    docs: &std::collections::BTreeMap<String, Value>,
    nested: &std::collections::BTreeMap<String, Value>,
) -> String {
    let mut s = String::from(
        "// Component field types (from `registry.describe` on the live type registry).\n// Every field is optional: missing fields keep their defaults (patch semantics).\n// Unknown component names are script components (plain JSON) \u{2014} the index signature allows them.\n",
    );
    let mut members: Vec<String> = Vec::new();
    let mut decls: Vec<String> = Vec::new();
    for (key, doc) in docs {
        let iface = ts_ident(key);
        let fields = doc
            .get("fields")
            .and_then(|f| f.as_array())
            .cloned()
            .unwrap_or_default();
        let named: Vec<&Value> = fields
            .iter()
            .filter(|f| {
                let n = f.get("name").and_then(|v| v.as_str()).unwrap_or("");
                n.chars().all(|c| c.is_ascii_alphabetic() || c == '_')
                    && !n.chars().next().is_some_and(|c| c.is_ascii_digit())
            })
            .collect();
        if !named.is_empty() {
            let lines: Vec<String> = named
                .iter()
                .map(|f| {
                    let fname = f.get("name").and_then(|v| v.as_str()).unwrap();
                    let ftype = f.get("type").and_then(|v| v.as_str()).unwrap_or("?");
                    let accepts = f.get("accepts").and_then(|v| v.as_str()).unwrap_or("");
                    format!("  {fname}?: {};", field_type(ftype, accepts, nested, 0))
                })
                .collect();
            decls.push(format!("interface {iface} {{\n{}\n}}", lines.join("\n")));
            members.push(format!("  \"{key}\"?: {iface};"));
            continue;
        }
        // Scalar / newtype / unit- or payload-enum component: bare JSON value.
        let ty: Option<String> = if key == "Name" {
            Some("string".into())
        } else if doc.get("variants").is_some() {
            enum_union(doc, nested, 0)
        } else if fields.len() == 1 {
            let f = &fields[0];
            let ftype = f.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let accepts = f.get("accepts").and_then(|v| v.as_str()).unwrap_or("");
            match field_type(ftype, accepts, nested, 0).as_str() {
                "unknown" => None,
                other => Some(other.to_string()),
            }
        } else {
            None
        };
        if let Some(ty) = ty {
            decls.push(format!("type {iface} = {ty};"));
            members.push(format!("  \"{key}\"?: {iface};"));
        }
    }
    s.push_str("interface Components {\n  [component: string]: unknown;\n");
    for m in &members {
        s.push_str(m);
        s.push('\n');
    }
    s.push_str("}\n");
    for d in &decls {
        s.push_str(d);
        s.push('\n');
    }
    s
}

fn struct_inline(
    fields: &[Value],
    nested: &std::collections::BTreeMap<String, Value>,
    depth: usize,
) -> Option<String> {
    let named: Vec<&Value> = fields
        .iter()
        .filter(|f| {
            let n = f.get("name").and_then(|v| v.as_str()).unwrap_or("");
            n.chars().all(|c| c.is_ascii_alphabetic() || c == '_')
                && !n.chars().next().is_some_and(|c| c.is_ascii_digit())
        })
        .collect();
    if named.is_empty() {
        return None;
    }
    let lines: Vec<String> = named
        .iter()
        .map(|f| {
            let fname = f.get("name").and_then(|v| v.as_str()).unwrap();
            let ftype = f.get("type").and_then(|v| v.as_str()).unwrap_or("?");
            let accepts = f.get("accepts").and_then(|v| v.as_str()).unwrap_or("");
            format!(
                "{fname}?: {}",
                field_type(ftype, accepts, nested, depth + 1)
            )
        })
        .collect();
    Some(format!("{{ {} }}", lines.join("; ")))
}

/// Enum type -> TS union from `registry.describe` `variants`/`variant_details`:
/// unit variants become string literals, payload variants `{ Variant: T }`.
fn enum_union(
    doc: &Value,
    nested: &std::collections::BTreeMap<String, Value>,
    depth: usize,
) -> Option<String> {
    let variants = doc.get("variants")?.as_array()?;
    let mut parts: Vec<String> = Vec::new();
    for v in variants {
        let name = v.as_str()?;
        let d = doc.get("variant_details").and_then(|x| x.get(name));
        let is_unit = matches!(d, Some(Value::String(s)) if s == "unit") || d.is_none();
        if is_unit {
            parts.push(format!("\"{name}\""));
            continue;
        }
        let Some(fields) = d.and_then(|d| d.get("fields")).and_then(|f| f.as_array()) else {
            parts.push(format!("\"{name}\""));
            continue;
        };
        let all_indexed = fields.iter().all(|f| {
            f.get("name")
                .and_then(|x| x.as_str())
                .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
        });
        if fields.len() == 1 && all_indexed {
            let ft = fields[0].get("type").and_then(|x| x.as_str()).unwrap_or("");
            let acc = fields[0]
                .get("accepts")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            parts.push(format!(
                "{{ \"{name}\": {} }}",
                field_type(ft, acc, nested, depth + 1)
            ));
        } else if all_indexed {
            let tys: Vec<String> = fields
                .iter()
                .map(|f| {
                    field_type(
                        f.get("type").and_then(|x| x.as_str()).unwrap_or(""),
                        f.get("accepts").and_then(|x| x.as_str()).unwrap_or(""),
                        nested,
                        depth + 1,
                    )
                })
                .collect();
            parts.push(format!("{{ \"{name}\": [{}] }}", tys.join(", ")));
        } else if let Some(inner) = struct_inline(fields, nested, depth) {
            parts.push(format!("{{ \"{name}\": {inner} }}"));
        } else {
            parts.push(format!("\"{name}\""));
        }
    }
    (!parts.is_empty()).then(|| parts.join(" | "))
}

/// Map a reflect field's (type name, accepts blurb) to a TS type honouring the
/// engine's forgiving JSON forms (vectors, colours, quats, handles, enums,
/// nested structs via their `registry.describe` cards in `nested`).
fn field_type(
    rust_type: &str,
    accepts: &str,
    nested: &std::collections::BTreeMap<String, Value>,
    depth: usize,
) -> String {
    let t = rust_type.trim();
    if let Some(inner) = t.strip_prefix("Option<").and_then(|s| s.strip_suffix('>')) {
        return format!("{} | null", field_type(inner, "", nested, depth + 1));
    }
    if t.starts_with("Handle<") {
        return "string".into();
    }
    match t {
        "bool" => return "boolean".into(),
        "f32" | "f64" | "usize" | "u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64"
        | "isize" => return "number".into(),
        "String" | "str" | "HashedStr" => return "string".into(),
        "Vec2" | "Vec3" | "Vec4" | "DVec2" | "DVec3" | "DVec4" | "IVec2" | "IVec3" | "IVec4"
        | "UVec2" | "UVec3" | "UVec4" => {
            let n = if t.ends_with('2') { 2 } else if t.ends_with('3') { 3 } else { 4 };
            let labels = match n { 2 => "{ x?: number; y?: number }", 3 => "{ x?: number; y?: number; z?: number }", _ => "{ x?: number; y?: number; z?: number; w?: number }" };
            return format!("[number, number{}] | {labels}", ", number".repeat(n - 2));
        }
        "Quat" => return "{ x?: number; y?: number; z?: number; w?: number } | [number, number, number, number] | { euler_deg: [number, number, number] } | { axis_angle: [number, number, number, number] }".into(),
        "Color" | "LinearRgba" => return "string | [number, number, number] | [number, number, number, number]".into(),
        "Entity" => return "string | number".into(),
        _ => {}
    }
    if depth < 4
        && let Some(doc) = nested.get(t)
    {
        if doc.get("variants").is_some()
            && let Some(u) = enum_union(doc, nested, depth)
        {
            return u;
        }
        if let Some(fields) = doc.get("fields").and_then(|f| f.as_array())
            && let Some(s) = struct_inline(fields, nested, depth)
        {
            return s;
        }
    }
    if accepts.contains("value or null") {
        return "unknown".into();
    }
    if let Some(list) = accepts.split("one of:").nth(1) {
        let variants: Vec<String> = list
            .split(',')
            .map(|v| format!("\"{}\"", v.trim()))
            .filter(|v| *v != "\"\"")
            .collect();
        if !variants.is_empty() {
            return variants.join(" | ");
        }
    }
    if let Some(inner) = t
        .strip_prefix("Vec<")
        .or_else(|| t.strip_prefix("Box<"))
        .and_then(|s| s.strip_suffix('>'))
    {
        let inner_ty = field_type(inner, "", nested, depth + 1);
        return if inner_ty.contains(" | ") {
            format!("({inner_ty})[]")
        } else {
            format!("{inner_ty}[]")
        };
    }
    "unknown".into()
}

/// Component name -> valid TS identifier (`MeshMaterial3d<StandardMaterial>` -> `MeshMaterial3dStandardMaterial`).
fn ts_ident(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let mut out = String::new();
    let mut up = true;
    for ch in cleaned.chars() {
        if ch == '_' {
            up = true;
            continue;
        }
        if up {
            out.extend(ch.to_uppercase());
            up = false;
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "Component".into()
    } else {
        out
    }
}

pub fn gen_lua_annotations(registry: &pureengine::ctx::CapabilityRegistry) -> String {
    let mut s = String::from(
        "-- Generated by `pure types` from the capability registry. Do not edit.\n---@class PureEngine\n---@field call fun(name: string, params?: table): table\n---@field on fun(event: string, handler: fun(payload: table))\n---@field on_snapshot fun(handler: fun(): any)\n",
    );
    for (group, names) in registry.groups() {
        s.push_str(&format!("---@class PureEngine{group}\n"));
        for name in &names {
            let short = name.split_once('.').map(|(_, x)| x).unwrap_or(name);
            let spec = registry.get(name).unwrap();
            s.push_str(&format!(
                "---@field {short} fun(params?: table): table -- {}\n",
                spec.summary.replace('\n', " ")
            ));
        }
    }
    s.push_str("---@type PureEngine\nengine = engine\n");
    s
}

pub fn gen_llms(registry: &pureengine::ctx::CapabilityRegistry) -> String {
    let mut s = String::from("# PureEngine capability summary (generated by `pure types`)\n\n");
    s.push_str(pureengine::caps::system::GUIDE);
    s.push_str("\n## Groups\n");
    for (group, names) in registry.groups() {
        s.push_str(&format!(
            "- `{group}` ({}): {}\n",
            names.len(),
            names.join(", ")
        ));
    }
    s.push_str("\n## Capability Index\n");
    for spec in registry.iter() {
        s.push_str(&format!("- `{}` — {}", spec.name, spec.summary));
        if let Some(p) = &spec.permission {
            s.push_str(&format!(" [perm:{p}]"));
        }
        s.push('\n');
    }
    s
}

/// Generate strongly typed `experiments.d.ts` from `experiments/catalog.toml` (ADR-0008).
pub fn gen_experiments_dts(catalog: &pure_spec::experiment::ExperimentCatalog) -> String {
    use std::collections::BTreeMap;
    let mut by_group: BTreeMap<&str, Vec<(&str, &pure_spec::experiment::ParameterSpec)>> =
        BTreeMap::new();
    for (key, spec) in &catalog.parameters {
        let group = key.split_once('.').map(|(g, _)| g).unwrap_or("global");
        by_group
            .entry(group)
            .or_default()
            .push((key.as_str(), spec));
    }

    let mut s = String::from(
        "// Generated by `pure types` from experiments/catalog.toml. Do not edit.\n\n",
    );
    s.push_str("export interface ExperimentParams {\n");
    for (group, items) in &by_group {
        s.push_str(&format!("  {group}: {{\n"));
        for (full_key, spec) in items {
            let field = full_key.split_once('.').map(|(_, f)| f).unwrap_or(full_key);
            let ts_type = match spec.param_type {
                pure_spec::experiment::ParameterType::Bool => "boolean",
                pure_spec::experiment::ParameterType::I64
                | pure_spec::experiment::ParameterType::F64 => "number",
                pure_spec::experiment::ParameterType::String => "string",
                pure_spec::experiment::ParameterType::Json => "unknown",
            };
            if !spec.description.is_empty() {
                s.push_str(&format!(
                    "    /** {} */\n",
                    spec.description.replace('\n', " ")
                ));
            }
            s.push_str(&format!("    readonly {field}: {ts_type};\n"));
        }
        s.push_str("  };\n");
    }
    s.push_str("}\n\nexport type RegisteredEventName =\n");
    if catalog.events.is_empty() {
        s.push_str("  | never;\n");
    } else {
        for ev in catalog.events.keys() {
            s.push_str(&format!("  | \"{ev}\"\n"));
        }
        s.push_str(";\n");
    }
    s
}

/// Generate ambient TypeScript declarations for the built-in `"pure:test"` Playwright-style spec module (ADR-0013).
pub fn gen_pure_test_dts() -> String {
    r#"// Generated by `pure types` for `tests/*.spec.ts`. Do not edit.

declare module "pure:test" {
  export interface LocatorQuery {
    entity?: string | number;
    key?: string;
    role?: string;
    text?: string;
    text_contains?: string;
    tag?: string;
    visible?: boolean;
    nth?: number;
  }

  export type LocatorTarget = string | LocatorQuery | PureLocator;

  export interface WaitOptions {
    withinFrames?: number;
  }

  export interface ClickOptions {
    button?: "Left" | "Right" | "Middle" | string;
    force?: boolean;
  }

  export interface DragOptions {
    frames?: number;
    button?: "Left" | "Right" | "Middle" | string;
    force?: boolean;
  }

  export interface LocatedMatch {
    entity: string;
    key?: string;
    domain: "ui" | "world" | string;
    role: string;
    label?: string;
    text?: string;
    visible: boolean;
    in_viewport: boolean;
    disabled: boolean;
    actionable: boolean;
    reason?: string;
    occluded_by?: string;
    rect?: [number, number, number, number];
    screen_point?: [number, number];
    world_pos?: [number, number, number];
  }

  export interface PureLocator {
    readonly query: LocatorQuery;
    nth(index: number): PureLocator;
    first(): PureLocator;
    all(): LocatedMatch[];
    count(): number;
    isVisible(): boolean;
    isActionable(): boolean;
    text(): string | null;
    click(opts?: ClickOptions): Record<string, unknown>;
    hover(opts?: { force?: boolean }): Record<string, unknown>;
    dragTo(target: LocatorTarget | [number, number], opts?: DragOptions): Record<string, unknown>;
  }

  export interface PureTestGame {
    call(capability: string, params?: Record<string, unknown>): any;
    locator(query: LocatorTarget): PureLocator;
    step(frames?: number, dt?: number): any;
    stepUntil(until: Record<string, unknown> | Record<string, unknown>[], maxFrames?: number, matchMode?: "any" | "all"): any;
    click(target: LocatorTarget | [number, number], opts?: ClickOptions): any;
    hover(target: LocatorTarget | [number, number], opts?: { force?: boolean }): any;
    drag(from: LocatorTarget | [number, number], to: LocatorTarget | [number, number], opts?: DragOptions): any;
    tap(key: string, holdFrames?: number): any;
    typeText(text: string, framesPerChar?: number): any;
    sequence(steps: Record<string, unknown>[]): any;
    hitTest(x: number, y: number): any;
    locate(query: LocatorTarget): { count: number; matches: LocatedMatch[] };
    snapshot(opts?: { format?: "json" | "yaml" | "both"; include_hidden?: boolean; include_lint?: boolean; min_contrast?: number; save_baseline?: string }): any;
    textView(opts?: { mode?: "viewport" | "top_down" | "side_xy"; width?: number; height?: number; layers?: string[] }): any;
    diff(opts?: { baseline?: string; move_threshold?: number; update_baseline?: boolean }): any;
    visualLint(minContrast?: number): Array<{ kind: string; severity: string; entities: string[]; detail: string }>;
    observe(opts?: Record<string, unknown>): any;
    data(key?: string): any;
    setData(key: string, value: unknown): any;
    events(opts?: { limit?: number; name?: string; since_seq?: number }): any;
    emit(name: string, payload?: unknown): any;
    audioHistory(opts?: { limit?: number; since_seq?: number; kind?: string }): any;
    audioList(): any;
    setViewport(width: number, height: number): any;
    screenshot(opts?: { path?: string; ascii?: boolean; annotate?: string[]; mode?: "auto" | "gpu" | "schematic" }): any;
    checkpoint(label?: string): any;
    restore(checkpointOrId: string | Record<string, unknown>): any;
  }

  export interface PureExpectation {
    readonly not: PureExpectation;
    toBe(expected: unknown): void;
    toEqual(expected: unknown): void;
    toMatchObject(expected: Record<string, unknown>): void;
    toBeTruthy(): void;
    toBeFalsy(): void;
    toBeDefined(): void;
    toBeNull(): void;
    toBeGreaterThan(n: number): void;
    toBeGreaterThanOrEqual(n: number): void;
    toBeLessThan(n: number): void;
    toBeLessThanOrEqual(n: number): void;
    toHaveLength(n: number): void;
    toContain(item: unknown): void;
    toBeVisible(opts?: WaitOptions): void;
    toBeHidden(opts?: WaitOptions): void;
    toBeActionable(opts?: WaitOptions): void;
    toBeInView(opts?: WaitOptions): void;
    toHaveText(expected: string, opts?: WaitOptions): void;
    toContainText(substr: string, opts?: WaitOptions): void;
    toHaveCount(expectedCount: number, opts?: WaitOptions): void;
    toHaveNoIssues(opts?: { strict?: boolean; minContrast?: number }): void;
    toHaveEvent(eventName: string, payloadMatch?: Record<string, unknown>, opts?: WaitOptions): void;
    toContainSound(pathSubstr: string, opts?: WaitOptions & { kind?: string }): void;
    toHaveData(key: string, expected: unknown, opts?: WaitOptions): void;
  }

  export interface TestFn {
    (name: string, fn: (game: PureTestGame) => void): void;
    skip(name: string, fn: (game: PureTestGame) => void): void;
    only(name: string, fn: (game: PureTestGame) => void): void;
  }

  export function describe(name: string, fn: () => void): void;
  export const test: TestFn;
  export const it: TestFn;
  export function beforeEach(fn: (game: PureTestGame) => void): void;
  export function afterEach(fn: (game: PureTestGame) => void): void;
  export function expect(subject: unknown): PureExpectation;
  export const game: PureTestGame;
}
"#
    .to_string()
}
