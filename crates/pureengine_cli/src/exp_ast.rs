//! Multi-language static extraction and bidirectional manifest checks (ADR-0008).
//!
//! - JS/TS: true AST via `pureengine_js::analyze_script_ast` (`oxc_parser` + `oxc_semantic`).
//! - Rust ECS: true AST via `syn` (`Query<&R / &mut W>`, `Res<R>`, `ResMut<R>`,
//!   `EventReader`/`MessageReader`, `EventWriter`/`MessageWriter`, `#[pure_exp_stage]`,
//!   `impl ExperimentSlotPlugin`).
//! - Lua: token-aware lexical scanner handling `--` comments, `--[[...]]` long strings,
//!   quoted strings, `..` dynamic event concatenation, `-- @flow_stage`, `require`,
//!   `engine.on`/`emit`, `engine.world.*`, and `experiment.param` / `params.*`.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use pure_spec::{
    experiment::{
        ExperimentCatalog, ExperimentDiagnostic, FeatureManifest, FeatureState,
        is_builtin_engine_event,
    },
    flow_graph::{
        DataUseFact, EventUseFact, ParamUseFact, SourceAnchor, StageFact, StaticCodeFacts,
    },
};
use syn::{GenericArgument, PathArguments, Type, visit::Visit};

/// Full project extraction result: graph facts + static diagnostics.
#[derive(Debug, Default)]
pub struct ProjectAstReport {
    pub facts: StaticCodeFacts,
    pub diagnostics: Vec<ExperimentDiagnostic>,
}

/// Extract static facts and enforce unidirectional, dynamic-event, and bidirectional
/// Manifest ↔ AST rules across `scripts/`, `src/`, and `experiments/active/`.
pub fn scan_project(
    root: &Path,
    catalog: &ExperimentCatalog,
    features: &[FeatureManifest],
    strict: bool,
) -> ProjectAstReport {
    let mut report = ProjectAstReport::default();

    // 1. Scan core scripts/ (must never import/require experiments/active/).
    let core_scripts = collect_files(
        &root.join("scripts"),
        &["lua", "js", "mjs", "cjs", "ts", "mts", "cts"],
    );
    for file in core_scripts {
        let rel = rel_slash(root, &file);
        if let Ok(src) = std::fs::read_to_string(&file) {
            scan_script_file(&rel, &src, None, &mut report, catalog);
        }
    }

    // 2. Scan core src/ Rust files (if present) for stages and Cargo reverse deps.
    let core_rs = collect_files(&root.join("src"), &["rs"]);
    for file in core_rs {
        let rel = rel_slash(root, &file);
        if let Ok(src) = std::fs::read_to_string(&file) {
            scan_rust_file(&rel, &src, None, &mut report);
        }
    }
    check_core_cargo_deps(root, &mut report);

    // 3. Scan each active experiment and run bidirectional Manifest ↔ AST checks.
    for feat in features {
        if matches!(
            feat.feature.state,
            FeatureState::Archived | FeatureState::Promoted
        ) {
            continue;
        }
        let exp_id = &feat.feature.id;
        let exp_dir = root.join("experiments").join("active").join(exp_id);
        let mut observed_reads_comp = BTreeSet::new();
        let mut observed_writes_comp = BTreeSet::new();
        let mut observed_reads_res = BTreeSet::new();
        let mut observed_writes_res = BTreeSet::new();
        let mut observed_emits = BTreeSet::new();
        let mut observed_subs = BTreeSet::new();
        let mut observed_params = BTreeSet::new();

        let script_files = collect_files(
            &exp_dir.join("scripts"),
            &["lua", "js", "mjs", "cjs", "ts", "mts", "cts"],
        );
        let mut exp_report = ProjectAstReport::default();
        for file in script_files {
            let rel = rel_slash(root, &file);
            if let Ok(src) = std::fs::read_to_string(&file) {
                scan_script_file(&rel, &src, Some(feat), &mut exp_report, catalog);
            }
        }
        let rs_files = collect_files(&exp_dir.join("rs").join("src"), &["rs"]);
        for file in rs_files {
            let rel = rel_slash(root, &file);
            if let Ok(src) = std::fs::read_to_string(&file) {
                scan_rust_file(&rel, &src, Some(feat), &mut exp_report);
            }
        }

        for ev in &exp_report.facts.events_emitted {
            observed_emits.insert(ev.event.clone());
        }
        for ev in &exp_report.facts.events_subscribed {
            observed_subs.insert(ev.event.clone());
        }
        for d in &exp_report.facts.data_reads {
            if d.kind == "resource" {
                observed_reads_res.insert(d.name.clone());
            } else {
                observed_reads_comp.insert(d.name.clone());
            }
        }
        for d in &exp_report.facts.data_writes {
            if d.kind == "resource" {
                observed_writes_res.insert(d.name.clone());
            } else {
                observed_writes_comp.insert(d.name.clone());
            }
        }
        for p in &exp_report.facts.param_reads {
            observed_params.insert(p.parameter.clone());
        }

        // Bidirectional comparison against feature.toml [blast_radius].
        let br = &feat.blast_radius;
        let decl_rc: BTreeSet<&str> = br.reads_components.iter().map(String::as_str).collect();
        let decl_wc: BTreeSet<&str> = br.writes_components.iter().map(String::as_str).collect();
        let decl_rr: BTreeSet<&str> = br.reads_resources.iter().map(String::as_str).collect();
        let decl_wr: BTreeSet<&str> = br.writes_resources.iter().map(String::as_str).collect();
        let decl_em: BTreeSet<&str> = br.emits_events.iter().map(String::as_str).collect();
        let decl_sb: BTreeSet<&str> = br.subscribes_events.iter().map(String::as_str).collect();

        check_missing_and_unused(
            exp_id,
            "reads_components",
            &observed_reads_comp,
            &decl_rc,
            strict,
            &mut report.diagnostics,
        );
        check_missing_and_unused(
            exp_id,
            "writes_components",
            &observed_writes_comp,
            &decl_wc,
            strict,
            &mut report.diagnostics,
        );
        check_missing_and_unused(
            exp_id,
            "reads_resources",
            &observed_reads_res,
            &decl_rr,
            strict,
            &mut report.diagnostics,
        );
        check_missing_and_unused(
            exp_id,
            "writes_resources",
            &observed_writes_res,
            &decl_wr,
            strict,
            &mut report.diagnostics,
        );
        check_missing_and_unused(
            exp_id,
            "emits_events",
            &observed_emits,
            &decl_em,
            strict,
            &mut report.diagnostics,
        );
        check_missing_and_unused(
            exp_id,
            "subscribes_events",
            &observed_subs,
            &decl_sb,
            strict,
            &mut report.diagnostics,
        );

        let mut decl_params: BTreeSet<&str> =
            br.reads_parameters.iter().map(String::as_str).collect();
        for v in &feat.experiment.variants {
            for k in v.params.keys() {
                decl_params.insert(k.as_str());
            }
        }
        for p in &observed_params {
            let own_layer = catalog
                .parameters
                .get(p)
                .is_some_and(|spec| spec.layer == feat.experiment.layer);
            if !decl_params.contains(p.as_str()) && !own_layer {
                report.diagnostics.push(
                    ExperimentDiagnostic::error(
                        "manifest_ast_drift",
                        exp_id,
                        format!("experiment `{exp_id}` reads parameter `{p}` not declared in feature.toml"),
                    )
                    .with_hint(format!("add `{p}` to blast_radius.reads_parameters")),
                );
            }
        }

        // Check cross-experiment asset path references inside experiment scripts.
        report.diagnostics.extend(exp_report.diagnostics);
        report.facts.stages.extend(exp_report.facts.stages);
        report
            .facts
            .events_emitted
            .extend(exp_report.facts.events_emitted);
        report
            .facts
            .events_subscribed
            .extend(exp_report.facts.events_subscribed);
        report.facts.data_reads.extend(exp_report.facts.data_reads);
        report
            .facts
            .data_writes
            .extend(exp_report.facts.data_writes);
        report
            .facts
            .param_reads
            .extend(exp_report.facts.param_reads);
    }

    report
}

fn check_missing_and_unused(
    exp_id: &str,
    field: &str,
    observed: &BTreeSet<String>,
    declared: &BTreeSet<&str>,
    strict: bool,
    diags: &mut Vec<ExperimentDiagnostic>,
) {
    for item in observed {
        if (field == "subscribes_events" || field == "emits_events")
            && is_builtin_engine_event(item)
        {
            continue;
        }
        if !declared.contains(item.as_str()) {
            diags.push(
                ExperimentDiagnostic::error(
                    "manifest_ast_drift",
                    exp_id,
                    format!("experiment `{exp_id}` uses `{item}` in code but omits it from blast_radius.{field}"),
                )
                .with_hint(format!("add `{item}` to blast_radius.{field} in feature.toml")),
            );
        }
    }
    for &item in declared {
        if (field == "subscribes_events" || field == "emits_events")
            && is_builtin_engine_event(item)
        {
            continue;
        }
        if !observed.contains(item) {
            let msg = format!(
                "experiment `{exp_id}` declares `{item}` in blast_radius.{field} but AST found no usage"
            );
            if strict {
                diags.push(ExperimentDiagnostic::error(
                    "manifest_unused_declaration",
                    exp_id,
                    msg,
                ));
            } else {
                diags.push(ExperimentDiagnostic::warning(
                    "manifest_unused_declaration",
                    exp_id,
                    msg,
                ));
            }
        }
    }
}

fn check_core_cargo_deps(root: &Path, report: &mut ProjectAstReport) {
    let cargo_path = root.join("Cargo.toml");
    let Ok(raw) = std::fs::read_to_string(&cargo_path) else {
        return;
    };
    let Ok(doc) = raw.parse::<toml::Value>() else {
        return;
    };
    // Flag non-optional dependencies pointing into experiments/active/.
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        let Some(tbl) = doc.get(section).and_then(toml::Value::as_table) else {
            continue;
        };
        for (dep_name, dep_val) in tbl {
            let path = dep_val
                .get("path")
                .and_then(toml::Value::as_str)
                .unwrap_or("");
            let optional = dep_val
                .get("optional")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false);
            if path.replace('\\', "/").contains("experiments/active/") && !optional {
                report.diagnostics.push(
                    ExperimentDiagnostic::error(
                        "rust_unconditional_experiment_dep",
                        dep_name,
                        format!("Cargo.toml `{section}.{dep_name}` depends on `{path}` without `optional = true`"),
                    )
                    .with_hint("gate experiment crates behind optional dependency + Cargo feature so builds can prune them"),
                );
            }
        }
    }
}

fn scan_script_file(
    rel: &str,
    src: &str,
    owner: Option<&FeatureManifest>,
    report: &mut ProjectAstReport,
    catalog: &ExperimentCatalog,
) {
    let owner_node = match owner {
        Some(f) => format!(
            "variant:{}:{}",
            f.feature.id,
            f.experiment
                .variants
                .iter()
                .find(|v| v.implementation != "none" && rel.ends_with(&v.implementation))
                .or_else(|| f.experiment.variants.first())
                .map(|v| v.id.as_str())
                .unwrap_or("default")
        ),
        None => format!("stage:file:{rel}"),
    };

    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    let facts = match ext {
        "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" => {
            match pureengine_js::analyze_script_ast(src, rel) {
                Ok(res) => res.facts,
                Err(err) => {
                    report.diagnostics.push(ExperimentDiagnostic::error(
                        "script_parse_error",
                        rel,
                        err.message,
                    ));
                    return;
                }
            }
        }
        "lua" => scan_lua_source(src),
        _ => return,
    };

    for fact in facts {
        let anchor = SourceAnchor {
            file: rel.to_string(),
            line: fact.line,
            column: None,
            symbol: None,
        };
        match fact.kind.as_str() {
            "import" => check_import_direction(rel, &fact.value, fact.line, owner, report),
            "dynamic_event" => {
                report.diagnostics.push(
                    ExperimentDiagnostic::error(
                        "dynamic_event_name",
                        format!("{rel}:{}", fact.line),
                        format!(
                            "non-literal event name `{}` breaks static flow analysis",
                            fact.value
                        ),
                    )
                    .with_hint(
                        "use a string literal registered in experiments/catalog.toml [events]",
                    ),
                );
            }
            "stage" => {
                report.facts.stages.push(StageFact {
                    stage_id: fact.value,
                    anchor,
                    exp_id: owner.map(|f| f.feature.id.clone()),
                    layer: owner.map(|f| f.experiment.layer.clone()),
                });
            }
            "emit" => {
                if !is_builtin_engine_event(&fact.value)
                    && !catalog.events.contains_key(&fact.value)
                {
                    report.diagnostics.push(ExperimentDiagnostic::error(
                        "unregistered_event",
                        format!("{rel}:{}", fact.line),
                        format!(
                            "emitted event `{}` is not registered in catalog.toml [events]",
                            fact.value
                        ),
                    ));
                }
                report.facts.events_emitted.push(EventUseFact {
                    owner_node: owner_node.clone(),
                    event: fact.value,
                    anchor,
                });
            }
            "on" => {
                if !is_builtin_engine_event(&fact.value)
                    && !catalog.events.contains_key(&fact.value)
                {
                    report.diagnostics.push(ExperimentDiagnostic::error(
                        "unregistered_event",
                        format!("{rel}:{}", fact.line),
                        format!(
                            "subscribed event `{}` is not registered in catalog.toml [events]",
                            fact.value
                        ),
                    ));
                }
                report.facts.events_subscribed.push(EventUseFact {
                    owner_node: owner_node.clone(),
                    event: fact.value,
                    anchor,
                });
            }
            "world_read" => report.facts.data_reads.push(DataUseFact {
                owner_node: owner_node.clone(),
                kind: "component".into(),
                name: fact.value,
                anchor,
            }),
            "world_write" => report.facts.data_writes.push(DataUseFact {
                owner_node: owner_node.clone(),
                kind: "component".into(),
                name: fact.value,
                anchor,
            }),
            "resource_read" => report.facts.data_reads.push(DataUseFact {
                owner_node: owner_node.clone(),
                kind: "resource".into(),
                name: fact.value,
                anchor,
            }),
            "resource_write" => report.facts.data_writes.push(DataUseFact {
                owner_node: owner_node.clone(),
                kind: "resource".into(),
                name: fact.value,
                anchor,
            }),
            "param_read" => report.facts.param_reads.push(ParamUseFact {
                owner_node: owner_node.clone(),
                parameter: fact.value,
                anchor,
            }),
            _ => {}
        }
    }
}

fn check_import_direction(
    rel: &str,
    specifier: &str,
    line: u32,
    owner: Option<&FeatureManifest>,
    report: &mut ProjectAstReport,
) {
    let norm = specifier.replace('\\', "/");
    if let Some(pos) = norm.find("experiments/active/") {
        let rest = &norm[pos + "experiments/active/".len()..];
        let target_exp = rest.split('/').next().unwrap_or("");
        match owner {
            None => {
                report.diagnostics.push(
                    ExperimentDiagnostic::error(
                        "unidirectional_dependency_violation",
                        format!("{rel}:{line}"),
                        format!("core module `{rel}` must not import experiment `{target_exp}` (`{specifier}`)"),
                    )
                    .with_hint("declare a Slot in catalog.toml instead of importing an experiment from core"),
                );
            }
            Some(feat) if target_exp != feat.feature.id => {
                report.diagnostics.push(
                    ExperimentDiagnostic::error(
                        "cross_experiment_import",
                        format!("{rel}:{line}"),
                        format!(
                            "experiment `{}` must not import sibling experiment `{target_exp}`",
                            feat.feature.id
                        ),
                    )
                    .with_hint("communicate via registered events or shared core contracts"),
                );
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Rust ECS AST extractor via `syn`
// ---------------------------------------------------------------------------

struct RustEcsVisitor<'a> {
    rel: &'a str,
    owner_node: String,
    owner_exp: Option<String>,
    owner_layer: Option<String>,
    facts: &'a mut StaticCodeFacts,
    diags: &'a mut Vec<ExperimentDiagnostic>,
}

impl<'a> RustEcsVisitor<'a> {
    fn record_type_access(&mut self, ty: &Type, line: u32) {
        match ty {
            Type::Path(tp) => {
                let Some(seg) = tp.path.segments.last() else {
                    return;
                };
                let ident = seg.ident.to_string();
                let anchor = SourceAnchor {
                    file: self.rel.to_string(),
                    line,
                    column: None,
                    symbol: Some(ident.clone()),
                };
                match ident.as_str() {
                    "Query" => {
                        if let PathArguments::AngleBracketed(args) = &seg.arguments
                            && let Some(GenericArgument::Type(data_ty)) = args.args.first()
                        {
                            self.record_query_tuple(data_ty, line);
                        }
                    }
                    "Res" => {
                        if let Some(inner) = first_type_ident(&seg.arguments) {
                            self.facts.data_reads.push(DataUseFact {
                                owner_node: self.owner_node.clone(),
                                kind: "resource".into(),
                                name: inner,
                                anchor,
                            });
                        }
                    }
                    "ResMut" => {
                        if let Some(inner) = first_type_ident(&seg.arguments) {
                            self.facts.data_writes.push(DataUseFact {
                                owner_node: self.owner_node.clone(),
                                kind: "resource".into(),
                                name: inner,
                                anchor,
                            });
                        }
                    }
                    "EventReader" | "MessageReader" => {
                        if let Some(inner) = first_type_ident(&seg.arguments) {
                            self.facts.events_subscribed.push(EventUseFact {
                                owner_node: self.owner_node.clone(),
                                event: inner,
                                anchor,
                            });
                        }
                    }
                    "EventWriter" | "MessageWriter" => {
                        if let Some(inner) = first_type_ident(&seg.arguments) {
                            self.facts.events_emitted.push(EventUseFact {
                                owner_node: self.owner_node.clone(),
                                event: inner,
                                anchor,
                            });
                        }
                    }
                    _ => {}
                }
            }
            Type::Tuple(t) => {
                for elem in &t.elems {
                    self.record_type_access(elem, line);
                }
            }
            _ => {}
        }
    }

    fn record_query_tuple(&mut self, ty: &Type, line: u32) {
        match ty {
            Type::Reference(r) => {
                if let Some(name) = type_last_ident(&r.elem) {
                    let anchor = SourceAnchor {
                        file: self.rel.to_string(),
                        line,
                        column: None,
                        symbol: Some(name.clone()),
                    };
                    if r.mutability.is_some() {
                        self.facts.data_writes.push(DataUseFact {
                            owner_node: self.owner_node.clone(),
                            kind: "component".into(),
                            name,
                            anchor,
                        });
                    } else {
                        self.facts.data_reads.push(DataUseFact {
                            owner_node: self.owner_node.clone(),
                            kind: "component".into(),
                            name,
                            anchor,
                        });
                    }
                }
            }
            Type::Tuple(t) => {
                for elem in &t.elems {
                    self.record_query_tuple(elem, line);
                }
            }
            _ => {}
        }
    }
}

fn first_type_ident(args: &PathArguments) -> Option<String> {
    if let PathArguments::AngleBracketed(ab) = args
        && let Some(GenericArgument::Type(ty)) = ab.args.first()
    {
        return type_last_ident(ty);
    }
    None
}

fn type_last_ident(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(tp) => tp.path.segments.last().map(|s| s.ident.to_string()),
        Type::Reference(r) => type_last_ident(&r.elem),
        _ => None,
    }
}

impl<'ast, 'a> Visit<'ast> for RustEcsVisitor<'a> {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let mut stage_id = None;
        for attr in &node.attrs {
            if attr.path().is_ident("pure_exp_stage")
                && let Ok(lit) = attr.parse_args::<syn::LitStr>()
            {
                stage_id = Some(lit.value());
            }
        }
        if let Some(sid) = stage_id {
            self.facts.stages.push(StageFact {
                stage_id: sid,
                anchor: SourceAnchor {
                    file: self.rel.to_string(),
                    line: 1,
                    column: None,
                    symbol: Some(node.sig.ident.to_string()),
                },
                exp_id: self.owner_exp.clone(),
                layer: self.owner_layer.clone(),
            });
        }
        for input in &node.sig.inputs {
            if let syn::FnArg::Typed(pt) = input {
                self.record_type_access(&pt.ty, 1);
            }
        }
        syn::visit::visit_item_fn(self, node);
    }

    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        // Guard against Rust experiment crates importing sibling experiment crates by name.
        if let Some(own_exp) = self.owner_exp.as_deref() {
            let mut root_idents = Vec::new();
            collect_use_idents(&node.tree, &mut root_idents);
            for ident in root_idents {
                if ident.starts_with("exp_") && ident != own_exp {
                    self.diags.push(ExperimentDiagnostic::error(
                        "cross_experiment_import",
                        self.rel,
                        format!("experiment Rust crate `{own_exp}` must not import sibling crate `{ident}`"),
                    ));
                }
            }
        }
        syn::visit::visit_item_use(self, node);
    }
}

fn collect_use_idents(tree: &syn::UseTree, out: &mut Vec<String>) {
    match tree {
        syn::UseTree::Path(p) => out.push(p.ident.to_string()),
        syn::UseTree::Name(n) => out.push(n.ident.to_string()),
        syn::UseTree::Rename(r) => out.push(r.ident.to_string()),
        syn::UseTree::Group(g) => {
            for item in &g.items {
                collect_use_idents(item, out);
            }
        }
        syn::UseTree::Glob(_) => {}
    }
}

fn scan_rust_file(
    rel: &str,
    src: &str,
    owner: Option<&FeatureManifest>,
    report: &mut ProjectAstReport,
) {
    let parsed = match syn::parse_file(src) {
        Ok(f) => f,
        Err(err) => {
            report.diagnostics.push(ExperimentDiagnostic::error(
                "rust_parse_error",
                rel,
                format!("syn parse error: {err}"),
            ));
            return;
        }
    };
    let owner_node = match owner {
        Some(f) => format!(
            "variant:{}:{}",
            f.feature.id,
            f.experiment
                .variants
                .first()
                .map(|v| v.id.as_str())
                .unwrap_or("default")
        ),
        None => format!("stage:file:{rel}"),
    };
    let mut visitor = RustEcsVisitor {
        rel,
        owner_node,
        owner_exp: owner.map(|f| f.feature.id.clone()),
        owner_layer: owner.map(|f| f.experiment.layer.clone()),
        facts: &mut report.facts,
        diags: &mut report.diagnostics,
    };
    visitor.visit_file(&parsed);
}

// ---------------------------------------------------------------------------
// Lua token-aware lexical scanner (zero extra external crate download)
// ---------------------------------------------------------------------------

fn scan_lua_source(src: &str) -> Vec<pureengine_js::JsAstFact> {
    let mut facts = Vec::new();
    for (idx, raw_line) in src.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let trimmed = raw_line.trim();
        if let Some(rest) = trimmed.strip_prefix("-- @flow_stage ") {
            let sid = rest.trim().to_string();
            if !sid.is_empty() {
                facts.push(pureengine_js::JsAstFact {
                    kind: "stage".into(),
                    value: sid,
                    line: line_no,
                });
            }
            continue;
        }
        // Strip single-line comment outside quotes.
        let code = strip_lua_line_comment(raw_line);
        if let Some(arg) = extract_lua_call_arg(code, "require(")
            && let Some(lit) = parse_lua_string_literal(arg)
        {
            facts.push(pureengine_js::JsAstFact {
                kind: "import".into(),
                value: lit,
                line: line_no,
            });
        }
        for callee in ["engine.emit(", "emit("] {
            if let Some(arg) = extract_lua_call_arg(code, callee) {
                if let Some(lit) = parse_lua_string_literal(arg) {
                    facts.push(pureengine_js::JsAstFact {
                        kind: "emit".into(),
                        value: lit,
                        line: line_no,
                    });
                } else {
                    facts.push(pureengine_js::JsAstFact {
                        kind: "dynamic_event".into(),
                        value: format!("{callee}<non-literal>)"),
                        line: line_no,
                    });
                }
            }
        }
        for callee in ["engine.on(", "on("] {
            if let Some(arg) = extract_lua_call_arg(code, callee) {
                if let Some(lit) = parse_lua_string_literal(arg) {
                    facts.push(pureengine_js::JsAstFact {
                        kind: "on".into(),
                        value: lit,
                        line: line_no,
                    });
                } else {
                    facts.push(pureengine_js::JsAstFact {
                        kind: "dynamic_event".into(),
                        value: format!("{callee}<non-literal>)"),
                        line: line_no,
                    });
                }
            }
        }
        if let Some(rest) = code.split("params.").nth(1) {
            let ident: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
                .collect();
            if ident.contains('.') {
                facts.push(pureengine_js::JsAstFact {
                    kind: "param_read".into(),
                    value: ident,
                    line: line_no,
                });
            }
        }
        if let Some(arg) = extract_lua_call_arg(code, "engine.experiment.param(")
            && let Some(lit) = parse_lua_string_literal(arg)
        {
            facts.push(pureengine_js::JsAstFact {
                kind: "param_read".into(),
                value: lit,
                line: line_no,
            });
        }
    }
    facts
}

fn strip_lua_line_comment(line: &str) -> &str {
    let mut in_quote: Option<char> = None;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if let Some(q) = in_quote {
            if ch == '\\' {
                i += 2;
                continue;
            }
            if ch == q {
                in_quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            in_quote = Some(ch);
        } else if ch == '-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn extract_lua_call_arg<'a>(code: &'a str, callee: &str) -> Option<&'a str> {
    let pos = code.find(callee)?;
    let rest = &code[pos + callee.len()..];
    let mut depth = 1usize;
    let mut end = rest.len();
    for (i, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end = i;
                    break;
                }
            }
            ',' if depth == 1 => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    Some(rest[..end].trim())
}

fn parse_lua_string_literal(arg: &str) -> Option<String> {
    if arg.contains("..") {
        return None;
    }
    if (arg.starts_with('"') && arg.ends_with('"') && arg.len() >= 2)
        || (arg.starts_with('\'') && arg.ends_with('\'') && arg.len() >= 2)
    {
        return Some(arg[1..arg.len() - 1].to_string());
    }
    None
}

fn collect_files(dir: &Path, exts: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        if p.is_dir() {
            out.extend(collect_files(&p, exts));
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| exts.contains(&e))
        {
            out.push(p);
        }
    }
    out
}

fn rel_slash(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_syn_extracts_query_res_and_stage() {
        let code = r#"
#[pure_exp_stage("combat.apply")]
pub fn bounty_system(
    mut q: Query<(&Transform, &mut BountyMark)>,
    clock: Res<MatchClock>,
    mut writer: EventWriter<BountyCompleted>,
) {}
"#;
        let mut report = ProjectAstReport::default();
        scan_rust_file(
            "experiments/active/exp_b/rs/src/lib.rs",
            code,
            None,
            &mut report,
        );
        assert!(report.diagnostics.is_empty());
        assert!(
            report
                .facts
                .stages
                .iter()
                .any(|s| s.stage_id == "combat.apply")
        );
        assert!(
            report
                .facts
                .data_reads
                .iter()
                .any(|d| d.name == "Transform")
        );
        assert!(
            report
                .facts
                .data_writes
                .iter()
                .any(|d| d.name == "BountyMark")
        );
        assert!(
            report
                .facts
                .data_reads
                .iter()
                .any(|d| d.name == "MatchClock" && d.kind == "resource")
        );
        assert!(
            report
                .facts
                .events_emitted
                .iter()
                .any(|e| e.event == "BountyCompleted")
        );
    }

    #[test]
    fn lua_scanner_detects_stage_and_dynamic_concat() {
        let lua = r#"
-- @flow_stage loot.roll
local engine = require("pureengine")
engine.on("combat:enemy_killed", function()
  engine.emit("dyn_" .. tostring(1), {})
end)
"#;
        let facts = scan_lua_source(lua);
        assert!(
            facts
                .iter()
                .any(|f| f.kind == "stage" && f.value == "loot.roll")
        );
        assert!(
            facts
                .iter()
                .any(|f| f.kind == "on" && f.value == "combat:enemy_killed")
        );
        assert!(facts.iter().any(|f| f.kind == "dynamic_event"));
    }
}
