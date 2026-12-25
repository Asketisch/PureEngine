//! True AST extraction for JS/TS scripts using `oxc_parser` + `oxc_semantic` (ADR-0008).

use oxc_allocator::Allocator;
use oxc_ast::{
    AstKind,
    ast::{Argument, CallExpression, Expression, ObjectExpression, PropertyKey},
};
use oxc_parser::Parser;
use pure_spec::{EngineError, ErrorCode};

use crate::source_type_for;

/// One extracted static fact from a JS/TS module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsAstFact {
    /// `"import"` | `"stage"` | `"emit"` | `"on"` | `"dynamic_event"`
    /// | `"world_read"` | `"world_write"` | `"resource_read"` | `"resource_write"`
    /// | `"param_read"`
    pub kind: String,
    pub value: String,
    pub line: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JsAstFacts {
    pub facts: Vec<JsAstFact>,
}

fn line_of(source: &str, offset: u32) -> u32 {
    let idx = (offset as usize).min(source.len());
    source[..idx].bytes().filter(|&b| b == b'\n').count() as u32 + 1
}

fn member_chain(expr: &Expression<'_>) -> Option<Vec<String>> {
    match expr {
        Expression::Identifier(id) => Some(vec![id.name.to_string()]),
        Expression::StaticMemberExpression(m) => {
            let mut chain = member_chain(&m.object)?;
            chain.push(m.property.name.to_string());
            Some(chain)
        }
        Expression::ParenthesizedExpression(p) => member_chain(&p.expression),
        Expression::TSAsExpression(a) => member_chain(&a.expression),
        _ => None,
    }
}

fn literal_str(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::StringLiteral(s) => s.value.as_str().map(str::to_string),
        Expression::TemplateLiteral(t) if t.expressions.is_empty() => t
            .quasis
            .first()
            .and_then(|q| q.value.cooked.as_ref().and_then(|c| c.as_str()))
            .map(str::to_string),
        Expression::ParenthesizedExpression(p) => literal_str(&p.expression),
        Expression::TSAsExpression(a) => literal_str(&a.expression),
        _ => None,
    }
}

fn obj_prop_expr<'a>(obj: &'a ObjectExpression<'a>, key: &str) -> Option<&'a Expression<'a>> {
    for prop in &obj.properties {
        if let oxc_ast::ast::ObjectPropertyKind::ObjectProperty(p) = prop {
            let matches_key = match &p.key {
                PropertyKey::StaticIdentifier(id) => id.name == key,
                PropertyKey::StringLiteral(s) => s.value == key,
                _ => false,
            };
            if matches_key {
                return Some(&p.value);
            }
        }
    }
    None
}

fn extract_object_keys(obj: &ObjectExpression<'_>) -> Vec<String> {
    let mut keys = Vec::new();
    for prop in &obj.properties {
        if let oxc_ast::ast::ObjectPropertyKind::ObjectProperty(p) = prop {
            match &p.key {
                PropertyKey::StaticIdentifier(id) => keys.push(id.name.to_string()),
                PropertyKey::StringLiteral(s) => {
                    if let Some(k) = s.value.as_str() {
                        keys.push(k.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    keys
}

fn push_world_call(out: &mut Vec<JsAstFact>, cap: &str, arg: Option<&Argument<'_>>, line: u32) {
    let Some(Argument::ObjectExpression(obj)) = arg else {
        return;
    };
    match cap {
        "world.spawn" | "world.set" => {
            if let Some(Expression::ObjectExpression(comps)) = obj_prop_expr(obj, "components") {
                for key in extract_object_keys(comps) {
                    out.push(JsAstFact {
                        kind: "world_write".into(),
                        value: key,
                        line,
                    });
                }
            }
        }
        "world.remove" => {
            if let Some(Expression::ArrayExpression(arr)) = obj_prop_expr(obj, "components") {
                for el in &arr.elements {
                    if let Some(expr) = el.as_expression()
                        && let Some(name) = literal_str(expr)
                    {
                        out.push(JsAstFact {
                            kind: "world_write".into(),
                            value: name,
                            line,
                        });
                    }
                }
            }
        }
        "world.get" => {
            if let Some(Expression::ArrayExpression(arr)) = obj_prop_expr(obj, "components") {
                for el in &arr.elements {
                    if let Some(expr) = el.as_expression()
                        && let Some(name) = literal_str(expr)
                    {
                        out.push(JsAstFact {
                            kind: "world_read".into(),
                            value: name,
                            line,
                        });
                    }
                }
            }
        }
        "world.get_resource" => {
            if let Some(expr) = obj_prop_expr(obj, "name")
                && let Some(name) = literal_str(expr)
            {
                out.push(JsAstFact {
                    kind: "resource_read".into(),
                    value: name,
                    line,
                });
            }
        }
        "world.set_resource" => {
            if let Some(expr) = obj_prop_expr(obj, "name")
                && let Some(name) = literal_str(expr)
            {
                out.push(JsAstFact {
                    kind: "resource_write".into(),
                    value: name,
                    line,
                });
            }
        }
        "experiment.param" => {
            if let Some(expr) = obj_prop_expr(obj, "key")
                && let Some(key) = literal_str(expr)
            {
                out.push(JsAstFact {
                    kind: "param_read".into(),
                    value: key,
                    line,
                });
            }
        }
        _ => {}
    }
}

fn inspect_call(source: &str, call: &CallExpression<'_>, out: &mut Vec<JsAstFact>) {
    let line = line_of(source, call.span.start);
    let Some(chain) = member_chain(&call.callee) else {
        return;
    };
    let parts: Vec<&str> = chain.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["engine", "flow", "stage"] => {
            if let Some(arg0) = call.arguments.first().and_then(Argument::as_expression)
                && let Some(stage_id) = literal_str(arg0)
            {
                out.push(JsAstFact {
                    kind: "stage".into(),
                    value: stage_id,
                    line,
                });
            }
        }
        ["engine", "emit"] | ["emit"] => {
            if let Some(arg0) = call.arguments.first().and_then(Argument::as_expression) {
                if let Some(ev) = literal_str(arg0) {
                    out.push(JsAstFact {
                        kind: "emit".into(),
                        value: ev,
                        line,
                    });
                } else {
                    out.push(JsAstFact {
                        kind: "dynamic_event".into(),
                        value: "emit(<non-literal>)".into(),
                        line,
                    });
                }
            }
        }
        ["engine", "on"] | ["on"] => {
            if let Some(arg0) = call.arguments.first().and_then(Argument::as_expression) {
                if let Some(ev) = literal_str(arg0) {
                    out.push(JsAstFact {
                        kind: "on".into(),
                        value: ev,
                        line,
                    });
                } else {
                    out.push(JsAstFact {
                        kind: "dynamic_event".into(),
                        value: "on(<non-literal>)".into(),
                        line,
                    });
                }
            }
        }
        ["engine", "call"] => {
            if let Some(arg0) = call.arguments.first().and_then(Argument::as_expression)
                && let Some(cap) = literal_str(arg0)
            {
                push_world_call(out, &cap, call.arguments.get(1), line);
            }
        }
        ["engine", group, name] => {
            let cap = format!("{group}.{name}");
            push_world_call(out, &cap, call.arguments.first(), line);
        }
        _ => {}
    }
}

/// Extract static flow/experiment facts from a JS/TS file using `oxc_parser`.
pub fn analyze_script_ast(source: &str, path: &str) -> Result<JsAstFacts, EngineError> {
    let allocator = Allocator::default();
    let source_type = source_type_for(path);
    let ret = Parser::new(&allocator, source, source_type).parse();
    if !ret.diagnostics.is_empty() {
        return Err(EngineError::new(
            ErrorCode::ScriptError,
            format!("oxc parse error in {path}: {}", ret.diagnostics[0]),
        ));
    }
    let sem_ret = oxc_semantic::SemanticBuilder::new()
        .with_build_nodes(true)
        .build(&ret.program);
    let mut facts = Vec::new();
    for node in sem_ret.semantic.nodes().iter() {
        match node.kind() {
            AstKind::ImportDeclaration(decl) => {
                if let Some(src) = decl.source.value.as_str() {
                    facts.push(JsAstFact {
                        kind: "import".into(),
                        value: src.to_string(),
                        line: line_of(source, decl.span.start),
                    });
                }
            }
            AstKind::CallExpression(call) => {
                inspect_call(source, call, &mut facts);
            }
            AstKind::StaticMemberExpression(member) => {
                if let Some(mut chain) = member_chain(&member.object) {
                    chain.push(member.property.name.to_string());
                    if chain.len() == 3 && chain[0] == "params" {
                        facts.push(JsAstFact {
                            kind: "param_read".into(),
                            value: format!("{}.{}", chain[1], chain[2]),
                            line: line_of(source, member.span.start),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    Ok(JsAstFacts { facts })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_stage_events_world_and_rejects_dynamic_concat() {
        let src = r#"
import { engine } from "pureengine";
engine.flow.stage("combat.resolve_kill", () => {
  const crit = params.combat.crit_multiplier;
  engine.world.spawn({ components: { BountyMark: { v: crit } } });
  engine.on("combat:enemy_killed", () => {
    engine.emit("slot.match.side_quest:completed", {});
    engine.emit("dyn_" + crit, {});
  });
});
"#;
        let out = analyze_script_ast(src, "test.ts").expect("parse ok");
        assert!(
            out.facts
                .iter()
                .any(|f| f.kind == "stage" && f.value == "combat.resolve_kill")
        );
        assert!(
            out.facts
                .iter()
                .any(|f| f.kind == "param_read" && f.value == "combat.crit_multiplier")
        );
        assert!(
            out.facts
                .iter()
                .any(|f| f.kind == "world_write" && f.value == "BountyMark")
        );
        assert!(
            out.facts
                .iter()
                .any(|f| f.kind == "on" && f.value == "combat:enemy_killed")
        );
        assert!(
            out.facts
                .iter()
                .any(|f| f.kind == "emit" && f.value == "slot.match.side_quest:completed")
        );
        assert!(out.facts.iter().any(|f| f.kind == "dynamic_event"));
    }
}
