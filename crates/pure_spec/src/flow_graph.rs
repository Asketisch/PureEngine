//! Unified business flow hypergraph IR and static/dynamic analyzers (ADR-0008).
//!
//! Zero Bevy dependency: shared by `pureengine` (runtime trace comparison),
//! `pureengine_cli` (`pure exp flow ...`), MCP compact slice tools, and the
//! offline HTML flow browser.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::experiment::{
    ExperimentCatalog, FeatureManifest, FeatureState, FlowCatalog, FlowSpec,
    ResolvedAssignmentSnapshot, WaiverEntry, WaiverRule,
};

/// Source location anchor attached to code-derived graph nodes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct SourceAnchor {
    pub file: String,
    pub line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FlowNodeKind {
    Entry,
    Stage,
    Slot,
    FeatureVariant,
    Event,
    Component,
    Resource,
    ParameterGroup,
    MergePoint,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FlowNode {
    pub id: String,
    pub kind: FlowNodeKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<SourceAnchor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FlowEdgeKind {
    ExecutesNext,
    RoutesTo,
    ReadsParam,
    ReadsData,
    WritesData,
    Emits,
    Subscribes,
    IndirectCoupling,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct FlowEdge {
    pub from: String,
    pub to: String,
    pub kind: FlowEdgeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
}

/// Complete static business flow graph.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BusinessFlowGraph {
    pub nodes: BTreeMap<String, FlowNode>,
    pub edges: Vec<FlowEdge>,
}

/// Facts extracted from source ASTs (JS/TS via `oxc`, Rust via `syn`, Lua via parser).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StaticCodeFacts {
    pub stages: Vec<StageFact>,
    pub events_emitted: Vec<EventUseFact>,
    pub events_subscribed: Vec<EventUseFact>,
    pub data_reads: Vec<DataUseFact>,
    pub data_writes: Vec<DataUseFact>,
    pub param_reads: Vec<ParamUseFact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StageFact {
    pub stage_id: String,
    pub anchor: SourceAnchor,
    #[serde(default)]
    pub exp_id: Option<String>,
    #[serde(default)]
    pub layer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventUseFact {
    pub owner_node: String,
    pub event: String,
    pub anchor: SourceAnchor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DataUseFact {
    pub owner_node: String,
    /// `"component"` or `"resource"`.
    pub kind: String,
    pub name: String,
    pub anchor: SourceAnchor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParamUseFact {
    pub owner_node: String,
    pub parameter: String,
    pub anchor: SourceAnchor,
}

impl BusinessFlowGraph {
    pub fn add_node(&mut self, node: FlowNode) {
        self.nodes
            .entry(node.id.clone())
            .and_modify(|existing| {
                if existing.anchor.is_none() && node.anchor.is_some() {
                    existing.anchor = node.anchor.clone();
                }
                for p in &node.params {
                    if !existing.params.contains(p) {
                        existing.params.push(p.clone());
                    }
                }
            })
            .or_insert(node);
    }

    pub fn add_edge(&mut self, edge: FlowEdge) {
        if !self.edges.contains(&edge) {
            self.edges.push(edge);
        }
    }

    /// Build a unified flow graph from catalog schemas, flow specs, active features,
    /// and optional AST facts.
    pub fn build(
        catalog: &ExperimentCatalog,
        flows: &FlowCatalog,
        features: &[FeatureManifest],
        facts: Option<&StaticCodeFacts>,
    ) -> Self {
        let mut g = Self::default();

        // Register catalog events & components (marking commutative merge points).
        for event_id in catalog.events.keys() {
            g.add_node(FlowNode {
                id: format!("event:{event_id}"),
                kind: FlowNodeKind::Event,
                label: event_id.clone(),
                layer: None,
                exp_id: None,
                variant_id: None,
                anchor: None,
                params: Vec::new(),
                metadata: BTreeMap::new(),
            });
        }
        for (comp_name, spec) in &catalog.components {
            g.add_node(FlowNode {
                id: format!("component:{comp_name}"),
                kind: if spec.commutative_write {
                    FlowNodeKind::MergePoint
                } else {
                    FlowNodeKind::Component
                },
                label: comp_name.clone(),
                layer: None,
                exp_id: None,
                variant_id: None,
                anchor: None,
                params: Vec::new(),
                metadata: spec
                    .merge_strategy
                    .as_ref()
                    .map(|s| BTreeMap::from([("merge_strategy".into(), json!(s))]))
                    .unwrap_or_default(),
            });
        }

        // Register slots and their default implementations.
        for (slot_id, slot) in &catalog.slots {
            let slot_node_id = format!("slot:{slot_id}");
            g.add_node(FlowNode {
                id: slot_node_id.clone(),
                kind: FlowNodeKind::Slot,
                label: slot_id.clone(),
                layer: Some(slot.layer.clone()),
                exp_id: None,
                variant_id: None,
                anchor: None,
                params: Vec::new(),
                metadata: BTreeMap::from([
                    ("tier".into(), json!(slot.tier)),
                    ("default_impl".into(), json!(slot.default_impl)),
                ]),
            });
            for ev in &slot.listener_events {
                let ev_node = format!("event:{ev}");
                g.ensure_event(ev);
                g.add_edge(FlowEdge {
                    from: slot_node_id.clone(),
                    to: ev_node,
                    kind: FlowEdgeKind::Emits,
                    label: Some("listener".into()),
                    layer: Some(slot.layer.clone()),
                });
            }
        }

        // Register flow entry nodes.
        for flow in &flows.flows {
            for entry in &flow.entries {
                if let Some(ev) = entry.strip_prefix("event:") {
                    g.ensure_event(ev);
                } else {
                    g.add_node(FlowNode {
                        id: entry.clone(),
                        kind: FlowNodeKind::Entry,
                        label: entry.clone(),
                        layer: None,
                        exp_id: None,
                        variant_id: None,
                        anchor: None,
                        params: Vec::new(),
                        metadata: BTreeMap::from([("flow".into(), json!(flow.id))]),
                    });
                }
            }
        }

        // Register active/launching/draft experiments and their blast-radius edges.
        for feat in features {
            if matches!(
                feat.feature.state,
                FeatureState::Archived | FeatureState::Promoted
            ) {
                continue;
            }
            let layer_id = feat.experiment.layer.clone();
            let exp_id = feat.feature.id.clone();

            for variant in &feat.experiment.variants {
                let var_node_id = format!("variant:{exp_id}:{}", variant.id);
                let mut params: Vec<String> = variant.params.keys().cloned().collect();
                for p in &feat.blast_radius.reads_parameters {
                    if !params.contains(p) {
                        params.push(p.clone());
                    }
                }
                params.sort();

                g.add_node(FlowNode {
                    id: var_node_id.clone(),
                    kind: FlowNodeKind::FeatureVariant,
                    label: format!("{exp_id}:{}", variant.id),
                    layer: Some(layer_id.clone()),
                    exp_id: Some(exp_id.clone()),
                    variant_id: Some(variant.id.clone()),
                    anchor: (variant.implementation != "none").then(|| SourceAnchor {
                        file: format!("experiments/active/{exp_id}/{}", variant.implementation),
                        line: 1,
                        column: None,
                        symbol: None,
                    }),
                    params: params.clone(),
                    metadata: BTreeMap::from([
                        ("weight_bps".into(), json!(variant.weight_bps)),
                        ("tier".into(), json!(feat.feature.tier)),
                        ("state".into(), json!(feat.feature.state)),
                    ]),
                });

                if let Some(slot_id) = &feat.experiment.slot {
                    g.add_edge(FlowEdge {
                        from: format!("slot:{slot_id}"),
                        to: var_node_id.clone(),
                        kind: FlowEdgeKind::RoutesTo,
                        label: Some(format!("{}%", variant.weight_bps as f64 / 100.0)),
                        layer: Some(layer_id.clone()),
                    });
                }

                // Reads/writes components & resources.
                for comp in &feat.blast_radius.reads_components {
                    let cid = g.ensure_component(comp, catalog);
                    g.add_edge(FlowEdge {
                        from: cid,
                        to: var_node_id.clone(),
                        kind: FlowEdgeKind::ReadsData,
                        label: None,
                        layer: Some(layer_id.clone()),
                    });
                }
                for comp in &feat.blast_radius.writes_components {
                    let cid = g.ensure_component(comp, catalog);
                    g.add_edge(FlowEdge {
                        from: var_node_id.clone(),
                        to: cid,
                        kind: FlowEdgeKind::WritesData,
                        label: None,
                        layer: Some(layer_id.clone()),
                    });
                }
                for res in &feat.blast_radius.reads_resources {
                    let rid = g.ensure_resource(res);
                    g.add_edge(FlowEdge {
                        from: rid,
                        to: var_node_id.clone(),
                        kind: FlowEdgeKind::ReadsData,
                        label: None,
                        layer: Some(layer_id.clone()),
                    });
                }
                for res in &feat.blast_radius.writes_resources {
                    let rid = g.ensure_resource(res);
                    g.add_edge(FlowEdge {
                        from: var_node_id.clone(),
                        to: rid,
                        kind: FlowEdgeKind::WritesData,
                        label: None,
                        layer: Some(layer_id.clone()),
                    });
                }
                for ev in &feat.blast_radius.subscribes_events {
                    let eid = g.ensure_event(ev);
                    g.add_edge(FlowEdge {
                        from: eid,
                        to: var_node_id.clone(),
                        kind: FlowEdgeKind::Subscribes,
                        label: None,
                        layer: Some(layer_id.clone()),
                    });
                }
                for ev in &feat.blast_radius.emits_events {
                    let eid = g.ensure_event(ev);
                    g.add_edge(FlowEdge {
                        from: var_node_id.clone(),
                        to: eid,
                        kind: FlowEdgeKind::Emits,
                        label: None,
                        layer: Some(layer_id.clone()),
                    });
                }
                for p in &params {
                    let pid = g.ensure_param_group(p, catalog);
                    g.add_edge(FlowEdge {
                        from: pid,
                        to: var_node_id.clone(),
                        kind: FlowEdgeKind::ReadsParam,
                        label: Some(p.clone()),
                        layer: Some(layer_id.clone()),
                    });
                }
            }
        }

        // Incorporate AST-derived stages, events, data, and parameter reads.
        if let Some(facts) = facts {
            for st in &facts.stages {
                let sid = if st.stage_id.starts_with("stage:") {
                    st.stage_id.clone()
                } else {
                    format!("stage:{}", st.stage_id)
                };
                g.add_node(FlowNode {
                    id: sid,
                    kind: FlowNodeKind::Stage,
                    label: st.stage_id.clone(),
                    layer: st.layer.clone(),
                    exp_id: st.exp_id.clone(),
                    variant_id: None,
                    anchor: Some(st.anchor.clone()),
                    params: Vec::new(),
                    metadata: BTreeMap::new(),
                });
            }
            for ev in &facts.events_emitted {
                let eid = g.ensure_event(&ev.event);
                g.add_edge(FlowEdge {
                    from: ev.owner_node.clone(),
                    to: eid,
                    kind: FlowEdgeKind::Emits,
                    label: None,
                    layer: g.nodes.get(&ev.owner_node).and_then(|n| n.layer.clone()),
                });
            }
            for ev in &facts.events_subscribed {
                let eid = g.ensure_event(&ev.event);
                g.add_edge(FlowEdge {
                    from: eid,
                    to: ev.owner_node.clone(),
                    kind: FlowEdgeKind::Subscribes,
                    label: None,
                    layer: g.nodes.get(&ev.owner_node).and_then(|n| n.layer.clone()),
                });
            }
            for dr in &facts.data_reads {
                let did = if dr.kind == "resource" {
                    g.ensure_resource(&dr.name)
                } else {
                    g.ensure_component(&dr.name, catalog)
                };
                g.add_edge(FlowEdge {
                    from: did,
                    to: dr.owner_node.clone(),
                    kind: FlowEdgeKind::ReadsData,
                    label: None,
                    layer: g.nodes.get(&dr.owner_node).and_then(|n| n.layer.clone()),
                });
            }
            for dw in &facts.data_writes {
                let did = if dw.kind == "resource" {
                    g.ensure_resource(&dw.name)
                } else {
                    g.ensure_component(&dw.name, catalog)
                };
                g.add_edge(FlowEdge {
                    from: dw.owner_node.clone(),
                    to: did,
                    kind: FlowEdgeKind::WritesData,
                    label: None,
                    layer: g.nodes.get(&dw.owner_node).and_then(|n| n.layer.clone()),
                });
            }
            for pr in &facts.param_reads {
                let pid = g.ensure_param_group(&pr.parameter, catalog);
                g.add_edge(FlowEdge {
                    from: pid,
                    to: pr.owner_node.clone(),
                    kind: FlowEdgeKind::ReadsParam,
                    label: Some(pr.parameter.clone()),
                    layer: g.nodes.get(&pr.owner_node).and_then(|n| n.layer.clone()),
                });
                if let Some(node) = g.nodes.get_mut(&pr.owner_node)
                    && !node.params.contains(&pr.parameter)
                {
                    node.params.push(pr.parameter.clone());
                }
            }
        }

        g
    }

    fn ensure_event(&mut self, event: &str) -> String {
        let id = format!("event:{event}");
        self.add_node(FlowNode {
            id: id.clone(),
            kind: FlowNodeKind::Event,
            label: event.to_string(),
            layer: None,
            exp_id: None,
            variant_id: None,
            anchor: None,
            params: Vec::new(),
            metadata: BTreeMap::new(),
        });
        id
    }

    fn ensure_component(&mut self, name: &str, catalog: &ExperimentCatalog) -> String {
        let id = format!("component:{name}");
        let commutative = catalog
            .components
            .get(name)
            .is_some_and(|c| c.commutative_write);
        self.add_node(FlowNode {
            id: id.clone(),
            kind: if commutative {
                FlowNodeKind::MergePoint
            } else {
                FlowNodeKind::Component
            },
            label: name.to_string(),
            layer: None,
            exp_id: None,
            variant_id: None,
            anchor: None,
            params: Vec::new(),
            metadata: BTreeMap::new(),
        });
        id
    }

    fn ensure_resource(&mut self, name: &str) -> String {
        let id = format!("resource:{name}");
        self.add_node(FlowNode {
            id: id.clone(),
            kind: FlowNodeKind::Resource,
            label: name.to_string(),
            layer: None,
            exp_id: None,
            variant_id: None,
            anchor: None,
            params: Vec::new(),
            metadata: BTreeMap::new(),
        });
        id
    }

    fn ensure_param_group(&mut self, param: &str, catalog: &ExperimentCatalog) -> String {
        let layer = catalog.parameters.get(param).map(|p| p.layer.clone());
        let id = format!("param:{param}");
        self.add_node(FlowNode {
            id: id.clone(),
            kind: FlowNodeKind::ParameterGroup,
            label: param.to_string(),
            layer,
            exp_id: None,
            variant_id: None,
            anchor: None,
            params: vec![param.to_string()],
            metadata: BTreeMap::new(),
        });
        id
    }
}

// ---------------------------------------------------------------------------
// Trace, Slice & A/B Diff
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FlowSlice {
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diversion_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_hash: Option<String>,
    pub folded_params: bool,
    pub nodes: BTreeMap<String, FlowNode>,
    pub edges: Vec<FlowEdge>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub effective_params: BTreeMap<String, Value>,
}

/// Traverse forward from `from` to produce a semantic flow trace.
pub fn trace_flow(graph: &BusinessFlowGraph, from: &str, fold_params: bool) -> FlowSlice {
    let start = normalize_start_id(graph, from);
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    if graph.nodes.contains_key(&start) {
        visited.insert(start.clone());
        queue.push_back(start.clone());
    }

    let mut edges_out = Vec::new();
    while let Some(cur) = queue.pop_front() {
        for edge in &graph.edges {
            if edge.from != cur {
                continue;
            }
            if fold_params && edge.kind == FlowEdgeKind::ReadsParam {
                continue;
            }
            edges_out.push(edge.clone());
            if visited.insert(edge.to.clone()) {
                queue.push_back(edge.to.clone());
            }
        }
    }

    let nodes: BTreeMap<String, FlowNode> = visited
        .into_iter()
        .filter_map(|id| graph.nodes.get(&id).cloned().map(|n| (id, n)))
        .filter(|(_, n)| !(fold_params && n.kind == FlowNodeKind::ParameterGroup))
        .collect();

    FlowSlice {
        origin: start,
        diversion_id: None,
        snapshot_hash: None,
        folded_params: fold_params,
        nodes,
        edges: edges_out,
        effective_params: BTreeMap::new(),
    }
}

/// Partially evaluate `graph` under `snapshot`, pruning all non-selected variants
/// and attaching effective parameter values to the resulting deterministic chain.
pub fn slice_for_assignment(
    graph: &BusinessFlowGraph,
    snapshot: &ResolvedAssignmentSnapshot,
    from: &str,
    fold_params: bool,
) -> FlowSlice {
    let start = normalize_start_id(graph, from);
    let allowed_variant = |node: &FlowNode| -> bool {
        if node.kind != FlowNodeKind::FeatureVariant {
            return true;
        }
        match (&node.layer, &node.exp_id, &node.variant_id) {
            (Some(layer), Some(exp_id), Some(var_id)) => snapshot
                .active_layers
                .get(layer)
                .is_some_and(|a| a.exp_id == *exp_id && a.variant_id == *var_id),
            _ => false,
        }
    };

    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    if let Some(n) = graph.nodes.get(&start)
        && allowed_variant(n)
    {
        visited.insert(start.clone());
        queue.push_back(start.clone());
    }

    let mut edges_out = Vec::new();
    while let Some(cur) = queue.pop_front() {
        for edge in &graph.edges {
            if edge.from != cur {
                continue;
            }
            if fold_params && edge.kind == FlowEdgeKind::ReadsParam {
                continue;
            }
            let Some(target) = graph.nodes.get(&edge.to) else {
                continue;
            };
            if !allowed_variant(target) {
                continue;
            }
            edges_out.push(edge.clone());
            if visited.insert(edge.to.clone()) {
                queue.push_back(edge.to.clone());
            }
        }
    }

    let mut nodes = BTreeMap::new();
    let mut effective_params = BTreeMap::new();
    for id in visited {
        if let Some(node) = graph.nodes.get(&id) {
            if fold_params && node.kind == FlowNodeKind::ParameterGroup {
                continue;
            }
            for p in &node.params {
                if let Some(v) = snapshot.effective_params.get(p) {
                    effective_params.insert(p.clone(), v.clone());
                }
            }
            nodes.insert(id, node.clone());
        }
    }

    FlowSlice {
        origin: start,
        diversion_id: Some(snapshot.diversion_id.clone()),
        snapshot_hash: Some(snapshot.snapshot_hash.clone()),
        folded_params: fold_params,
        nodes,
        edges: edges_out,
        effective_params,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FlowDiff {
    pub origin: String,
    pub added_nodes: Vec<String>,
    pub removed_nodes: Vec<String>,
    pub added_edges: Vec<FlowEdge>,
    pub removed_edges: Vec<FlowEdge>,
    pub changed_params: BTreeMap<String, (Option<Value>, Option<Value>)>,
}

/// Diff two flow slices (`a` baseline vs `b` treatment).
pub fn diff_slices(a: &FlowSlice, b: &FlowSlice) -> FlowDiff {
    let a_nodes: BTreeSet<&str> = a.nodes.keys().map(String::as_str).collect();
    let b_nodes: BTreeSet<&str> = b.nodes.keys().map(String::as_str).collect();
    let a_edges: BTreeSet<&FlowEdge> = a.edges.iter().collect();
    let b_edges: BTreeSet<&FlowEdge> = b.edges.iter().collect();

    let mut all_params: BTreeSet<&str> = BTreeSet::new();
    for k in a.effective_params.keys() {
        all_params.insert(k.as_str());
    }
    for k in b.effective_params.keys() {
        all_params.insert(k.as_str());
    }
    let mut changed_params = BTreeMap::new();
    for p in all_params {
        let va = a.effective_params.get(p).cloned();
        let vb = b.effective_params.get(p).cloned();
        if va != vb {
            changed_params.insert(p.to_string(), (va, vb));
        }
    }

    FlowDiff {
        origin: b.origin.clone(),
        added_nodes: b_nodes
            .difference(&a_nodes)
            .map(|s| s.to_string())
            .collect(),
        removed_nodes: a_nodes
            .difference(&b_nodes)
            .map(|s| s.to_string())
            .collect(),
        added_edges: b_edges.difference(&a_edges).map(|e| (*e).clone()).collect(),
        removed_edges: a_edges.difference(&b_edges).map(|e| (*e).clone()).collect(),
        changed_params,
    }
}

// ---------------------------------------------------------------------------
// Impact Closure, Indirect Cross-Layer Interference & Tarjan Event Cycles
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImpactReport {
    pub target: String,
    pub upstream_nodes: Vec<String>,
    pub downstream_nodes: Vec<String>,
    pub impacted_layers: Vec<String>,
    pub impacted_experiments: Vec<String>,
}

/// Compute transitive upstream and downstream impact closure for any node id/name.
pub fn impact_closure(graph: &BusinessFlowGraph, target: &str) -> ImpactReport {
    let start = normalize_start_id(graph, target);
    let mut down = BTreeSet::new();
    let mut q = VecDeque::new();
    if graph.nodes.contains_key(&start) {
        down.insert(start.clone());
        q.push_back(start.clone());
    }
    while let Some(cur) = q.pop_front() {
        for e in &graph.edges {
            if e.from == cur && down.insert(e.to.clone()) {
                q.push_back(e.to.clone());
            }
        }
    }

    let mut up = BTreeSet::new();
    let mut q_up = VecDeque::new();
    if graph.nodes.contains_key(&start) {
        up.insert(start.clone());
        q_up.push_back(start.clone());
    }
    while let Some(cur) = q_up.pop_front() {
        for e in &graph.edges {
            if e.to == cur && up.insert(e.from.clone()) {
                q_up.push_back(e.from.clone());
            }
        }
    }

    let mut layers = BTreeSet::new();
    let mut exps = BTreeSet::new();
    for id in up.iter().chain(down.iter()) {
        if let Some(node) = graph.nodes.get(id) {
            if let Some(l) = &node.layer {
                layers.insert(l.clone());
            }
            if let Some(e) = &node.exp_id {
                exps.insert(e.clone());
            }
        }
    }

    up.remove(&start);
    down.remove(&start);
    ImpactReport {
        target: start,
        upstream_nodes: up.into_iter().collect(),
        downstream_nodes: down.into_iter().collect(),
        impacted_layers: layers.into_iter().collect(),
        impacted_experiments: exps.into_iter().collect(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InterferenceFinding {
    pub source_layer: String,
    pub target_layer: String,
    pub path: Vec<String>,
    pub waived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiver_id: Option<String>,
}

/// Detect indirect cross-layer coupling where a node in `Layer A` writes a non-commutative
/// component/resource or emits an event that reaches a node in `Layer B` (directly or
/// through neutral core stages/events).
pub fn detect_indirect_cross_layer_interference(
    graph: &BusinessFlowGraph,
    catalog: &ExperimentCatalog,
    waivers: &[WaiverEntry],
    today: &str,
) -> Vec<InterferenceFinding> {
    let mut findings = Vec::new();
    let mut seen_keys: BTreeSet<(String, String, String)> = BTreeSet::new();

    // Only consider edges that carry data or event causality.
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for e in &graph.edges {
        match e.kind {
            FlowEdgeKind::WritesData
            | FlowEdgeKind::ReadsData
            | FlowEdgeKind::Emits
            | FlowEdgeKind::Subscribes
            | FlowEdgeKind::ExecutesNext => {
                // Commutative MergePoints absorb multi-layer appends safely.
                if graph
                    .nodes
                    .get(&e.to)
                    .is_some_and(|n| n.kind == FlowNodeKind::MergePoint)
                {
                    continue;
                }
                adj.entry(e.from.as_str()).or_default().push(e.to.as_str());
            }
            _ => {}
        }
    }

    for (start_id, start_node) in &graph.nodes {
        let Some(src_layer) = &start_node.layer else {
            continue;
        };
        if start_node.kind != FlowNodeKind::FeatureVariant && start_node.kind != FlowNodeKind::Stage
        {
            continue;
        }
        let Some(src_domain) = catalog.layers.get(src_layer).map(|l| l.domain.as_str()) else {
            continue;
        };

        // BFS up to 6 hops through neutral nodes (components, resources, events, core stages).
        let mut queue: VecDeque<Vec<String>> = VecDeque::new();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        visited.insert(start_id.clone());
        queue.push_back(vec![start_id.clone()]);

        while let Some(path) = queue.pop_front() {
            if path.len() > 7 {
                continue;
            }
            let cur = path.last().expect("non-empty path");
            let Some(nexts) = adj.get(cur.as_str()) else {
                continue;
            };
            for &next in nexts {
                if path.iter().any(|p| p == next) {
                    continue;
                }
                let Some(next_node) = graph.nodes.get(next) else {
                    continue;
                };
                if let Some(dst_layer) = &next_node.layer
                    && dst_layer != src_layer
                    && (next_node.kind == FlowNodeKind::FeatureVariant
                        || next_node.kind == FlowNodeKind::Stage)
                {
                    let same_domain = catalog
                        .layers
                        .get(dst_layer)
                        .is_some_and(|l| l.domain == src_domain);
                    if same_domain {
                        let via = path.get(1).cloned().unwrap_or_default();
                        let key = (src_layer.clone(), dst_layer.clone(), via);
                        if seen_keys.insert(key) {
                            let mut full_path = path.clone();
                            full_path.push(next.to_string());
                            let waiver = waivers.iter().find(|w| {
                                w.rule == WaiverRule::IndirectCrossLayerInterference
                                    && w.is_active_on(today)
                                    && full_path
                                        .iter()
                                        .any(|n| w.edge_or_metric.contains(n.as_str()))
                                    && w.edge_or_metric.contains(src_layer.as_str())
                                    && w.edge_or_metric.contains(dst_layer.as_str())
                            });
                            findings.push(InterferenceFinding {
                                source_layer: src_layer.clone(),
                                target_layer: dst_layer.clone(),
                                path: full_path,
                                waived: waiver.is_some(),
                                waiver_id: waiver.map(|w| w.id.clone()),
                            });
                        }
                    }
                    continue;
                }
                if visited.insert(next.to_string()) {
                    let mut next_path = path.clone();
                    next_path.push(next.to_string());
                    queue.push_back(next_path);
                }
            }
        }
    }

    findings
}

/// Detect cross-experiment / cross-stage event cycles using Tarjan's SCC algorithm.
pub fn detect_event_cycles(graph: &BusinessFlowGraph) -> Vec<Vec<String>> {
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut nodes: BTreeSet<String> = BTreeSet::new();
    for e in &graph.edges {
        if matches!(e.kind, FlowEdgeKind::Emits | FlowEdgeKind::Subscribes) {
            nodes.insert(e.from.clone());
            nodes.insert(e.to.clone());
            adj.entry(e.from.clone()).or_default().push(e.to.clone());
        }
    }

    let node_list: Vec<String> = nodes.into_iter().collect();
    let idx_map: BTreeMap<&str, usize> = node_list
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();

    let n = node_list.len();
    let mut index = 0usize;
    let mut indices: Vec<Option<usize>> = vec![None; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut cycles = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn strongconnect(
        v: usize,
        node_list: &[String],
        adj: &BTreeMap<String, Vec<String>>,
        idx_map: &BTreeMap<&str, usize>,
        index: &mut usize,
        indices: &mut [Option<usize>],
        lowlink: &mut [usize],
        on_stack: &mut [bool],
        stack: &mut Vec<usize>,
        cycles: &mut Vec<Vec<String>>,
    ) {
        indices[v] = Some(*index);
        lowlink[v] = *index;
        *index += 1;
        stack.push(v);
        on_stack[v] = true;

        if let Some(nexts) = adj.get(&node_list[v]) {
            for next in nexts {
                if let Some(&w) = idx_map.get(next.as_str()) {
                    if indices[w].is_none() {
                        strongconnect(
                            w, node_list, adj, idx_map, index, indices, lowlink, on_stack, stack,
                            cycles,
                        );
                        lowlink[v] = lowlink[v].min(lowlink[w]);
                    } else if on_stack[w] {
                        lowlink[v] = lowlink[v].min(indices[w].unwrap_or(0));
                    }
                }
            }
        }

        if lowlink[v] == indices[v].unwrap_or(0) {
            let mut scc = Vec::new();
            while let Some(w) = stack.pop() {
                on_stack[w] = false;
                scc.push(node_list[w].clone());
                if w == v {
                    break;
                }
            }
            if scc.len() > 1 {
                scc.sort();
                cycles.push(scc);
            }
        }
    }

    for v in 0..n {
        if indices[v].is_none() {
            strongconnect(
                v,
                &node_list,
                &adj,
                &idx_map,
                &mut index,
                &mut indices,
                &mut lowlink,
                &mut on_stack,
                &mut stack,
                &mut cycles,
            );
        }
    }

    cycles
}

// ---------------------------------------------------------------------------
// Complexity Budget Audit
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BudgetReport {
    pub flow_id: String,
    pub active_layers: usize,
    pub max_active_layers: usize,
    pub structural_slots: usize,
    pub max_structural_slots: usize,
    pub max_event_hops_seen: usize,
    pub max_event_hops_budget: usize,
    pub indirect_cross_layer_edges: usize,
    pub max_indirect_cross_layer_edges: usize,
    pub violations: Vec<String>,
    pub waived: bool,
}

pub fn evaluate_complexity_budgets(
    graph: &BusinessFlowGraph,
    flows: &FlowCatalog,
    interferences: &[InterferenceFinding],
    today: &str,
) -> Vec<BudgetReport> {
    flows
        .flows
        .iter()
        .map(|flow| evaluate_one_budget(graph, flow, &flows.waivers, interferences, today))
        .collect()
}

fn evaluate_one_budget(
    graph: &BusinessFlowGraph,
    flow: &FlowSpec,
    waivers: &[WaiverEntry],
    interferences: &[InterferenceFinding],
    today: &str,
) -> BudgetReport {
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut max_event_hops_seen = 0usize;
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    for entry in &flow.entries {
        let start = normalize_start_id(graph, entry);
        if visited.insert(start.clone()) {
            let hop = usize::from(
                graph
                    .nodes
                    .get(&start)
                    .is_some_and(|n| n.kind == FlowNodeKind::Event),
            );
            queue.push_back((start, hop));
        }
    }

    while let Some((cur, hops)) = queue.pop_front() {
        max_event_hops_seen = max_event_hops_seen.max(hops);
        for e in &graph.edges {
            if e.from != cur {
                continue;
            }
            if e.kind == FlowEdgeKind::ReadsParam {
                continue;
            }
            if visited.insert(e.to.clone()) {
                let next_hops = hops
                    + usize::from(
                        graph
                            .nodes
                            .get(&e.to)
                            .is_some_and(|n| n.kind == FlowNodeKind::Event),
                    );
                queue.push_back((e.to.clone(), next_hops));
            }
        }
    }

    let mut active_layers = BTreeSet::new();
    let mut structural_slots = 0usize;
    for id in &visited {
        if let Some(node) = graph.nodes.get(id) {
            if let Some(l) = &node.layer {
                active_layers.insert(l.clone());
            }
            if node.kind == FlowNodeKind::Slot {
                structural_slots += 1;
            }
        }
    }

    let indirect_count = interferences
        .iter()
        .filter(|inf| !inf.waived && inf.path.iter().any(|n| visited.contains(n)))
        .count();

    let b = &flow.complexity_budget;
    let mut violations = Vec::new();
    if active_layers.len() > b.max_active_layers {
        violations.push(format!(
            "active_layers {} > budget {}",
            active_layers.len(),
            b.max_active_layers
        ));
    }
    if structural_slots > b.max_structural_slots {
        violations.push(format!(
            "structural_slots {} > budget {}",
            structural_slots, b.max_structural_slots
        ));
    }
    if max_event_hops_seen > b.max_event_hops {
        violations.push(format!(
            "event_hops {max_event_hops_seen} > budget {}",
            b.max_event_hops
        ));
    }
    if indirect_count > b.max_indirect_cross_layer_edges {
        violations.push(format!(
            "indirect_cross_layer_edges {indirect_count} > budget {}",
            b.max_indirect_cross_layer_edges
        ));
    }

    let waived = !violations.is_empty()
        && waivers.iter().any(|w| {
            w.rule == WaiverRule::ComplexityBudget && w.target == flow.id && w.is_active_on(today)
        });

    BudgetReport {
        flow_id: flow.id.clone(),
        active_layers: active_layers.len(),
        max_active_layers: b.max_active_layers,
        structural_slots,
        max_structural_slots: b.max_structural_slots,
        max_event_hops_seen,
        max_event_hops_budget: b.max_event_hops,
        indirect_cross_layer_edges: indirect_count,
        max_indirect_cross_layer_edges: b.max_indirect_cross_layer_edges,
        violations,
        waived,
    }
}

// ---------------------------------------------------------------------------
// Runtime Causal Trace & Static-vs-Dynamic Drift Comparison
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TraceAction {
    ScopeAttach,
    ScopeDetach,
    SlotDispatch,
    ParamExposure,
    EventEmit,
    EventDeliver,
    ComponentRead,
    ComponentWrite,
    ResourceRead,
    ResourceWrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CausalTraceEvent {
    pub session_id: String,
    pub sim_step: u64,
    pub world_rev: u64,
    pub scope_id: String,
    pub action: TraceAction,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TraceDriftReport {
    pub undeclared_runtime_edges: Vec<String>,
    pub unexercised_static_nodes: Vec<String>,
    pub matched_events: usize,
}

/// Compare observed runtime causal trace events against a statically projected flow slice.
/// Undeclared runtime writes/emits indicate drift and should fail CI verification.
pub fn compare_static_vs_runtime_trace(
    slice: &FlowSlice,
    trace: &[CausalTraceEvent],
) -> TraceDriftReport {
    let mut undeclared = BTreeSet::new();
    let mut exercised_nodes = BTreeSet::new();
    let mut matched = 0usize;

    let known_targets: BTreeSet<String> = slice
        .nodes
        .values()
        .map(|n| n.label.clone())
        .chain(slice.nodes.keys().cloned())
        .chain(slice.effective_params.keys().cloned())
        .collect();

    for ev in trace {
        let prefixed = match ev.action {
            TraceAction::ComponentRead | TraceAction::ComponentWrite => {
                format!("component:{}", ev.target)
            }
            TraceAction::ResourceRead | TraceAction::ResourceWrite => {
                format!("resource:{}", ev.target)
            }
            TraceAction::EventEmit | TraceAction::EventDeliver => format!("event:{}", ev.target),
            TraceAction::ParamExposure => format!("param:{}", ev.target),
            TraceAction::SlotDispatch => format!("slot:{}", ev.target),
            TraceAction::ScopeAttach | TraceAction::ScopeDetach => ev.target.clone(),
        };
        if slice.nodes.contains_key(&prefixed) || known_targets.contains(&ev.target) {
            exercised_nodes.insert(prefixed);
            matched += 1;
        } else {
            undeclared.insert(format!("{}:{:?}->{}", ev.scope_id, ev.action, ev.target));
        }
    }

    let unexercised: Vec<String> = slice
        .nodes
        .iter()
        .filter(|(id, node)| {
            matches!(
                node.kind,
                FlowNodeKind::FeatureVariant | FlowNodeKind::Slot | FlowNodeKind::Event
            ) && !exercised_nodes.contains(*id)
        })
        .map(|(id, _)| id.clone())
        .collect();

    TraceDriftReport {
        undeclared_runtime_edges: undeclared.into_iter().collect(),
        unexercised_static_nodes: unexercised,
        matched_events: matched,
    }
}

// ---------------------------------------------------------------------------
// Renderers: Terminal Tree, Mermaid, Compact Agent JSON
// ---------------------------------------------------------------------------

pub fn to_terminal_tree(slice: &FlowSlice) -> String {
    let mut out = String::new();
    let header = match (&slice.diversion_id, &slice.snapshot_hash) {
        (Some(pid), Some(h)) => format!(
            "flow {} [player={pid}, snapshot={}]\n",
            slice.origin,
            &h[..h.len().min(19)]
        ),
        _ => format!("flow {} [all variants]\n", slice.origin),
    };
    out.push_str(&header);

    let mut visited = BTreeSet::new();
    fn render_node(
        slice: &FlowSlice,
        id: &str,
        prefix: &str,
        is_last: bool,
        visited: &mut BTreeSet<String>,
        out: &mut String,
    ) {
        let connector = if prefix.is_empty() {
            ""
        } else if is_last {
            "└── "
        } else {
            "├── "
        };
        let node = slice.nodes.get(id);
        let label = node.map(|n| n.label.as_str()).unwrap_or(id);
        let param_badge = node
            .filter(|n| slice.folded_params && !n.params.is_empty())
            .map(|n| format!(" [+{} params]", n.params.len()))
            .unwrap_or_default();
        let anchor = node
            .and_then(|n| n.anchor.as_ref())
            .map(|a| format!(" ({}:{})", a.file, a.line))
            .unwrap_or_default();
        let cycle = if !visited.insert(id.to_string()) {
            " (cycle)"
        } else {
            ""
        };
        out.push_str(&format!(
            "{prefix}{connector}{id} `{label}`{param_badge}{anchor}{cycle}\n"
        ));
        if !cycle.is_empty() {
            return;
        }
        let children: Vec<&FlowEdge> = slice.edges.iter().filter(|e| e.from == id).collect();
        let next_prefix = if prefix.is_empty() {
            "  ".to_string()
        } else if is_last {
            format!("{prefix}    ")
        } else {
            format!("{prefix}│   ")
        };
        for (i, e) in children.iter().enumerate() {
            render_node(
                slice,
                &e.to,
                &next_prefix,
                i + 1 == children.len(),
                visited,
                out,
            );
        }
    }

    if !slice.origin.is_empty() && slice.nodes.contains_key(&slice.origin) {
        render_node(slice, &slice.origin, "", true, &mut visited, &mut out);
    }
    out
}

pub fn to_mermaid(slice: &FlowSlice) -> String {
    let mut out = String::from("flowchart LR\n");
    let mut id_map = BTreeMap::new();
    for (idx, (id, node)) in slice.nodes.iter().enumerate() {
        let mid = format!("N{idx}");
        id_map.insert(id.as_str(), mid.clone());
        let badge = if slice.folded_params && !node.params.is_empty() {
            format!(" [+{}p]", node.params.len())
        } else {
            String::new()
        };
        let safe_label = format!("{}{badge}", node.label).replace('"', "'");
        out.push_str(&format!("  {mid}[\"{safe_label}\"]\n"));
    }
    for e in &slice.edges {
        if let (Some(f), Some(t)) = (id_map.get(e.from.as_str()), id_map.get(e.to.as_str())) {
            let lbl = e
                .label
                .as_deref()
                .map(|l| format!("{:?}: {l}", e.kind))
                .unwrap_or_else(|| format!("{:?}", e.kind));
            out.push_str(&format!("  {f} -->|\"{}\"| {t}\n", lbl.replace('"', "'")));
        }
    }
    out
}

/// Token-bounded compact JSON representation designed for MCP AI Agent consumption.
pub fn to_compact_agent_json(slice: &FlowSlice) -> Value {
    let nodes: Vec<Value> = slice
        .nodes
        .values()
        .map(|n| {
            let mut obj = json!({
                "id": n.id,
                "kind": n.kind,
                "label": n.label,
            });
            if let Some(l) = &n.layer {
                obj["layer"] = json!(l);
            }
            if let Some(a) = &n.anchor {
                obj["at"] = json!(format!("{}:{}", a.file, a.line));
            }
            if !n.params.is_empty() {
                obj["params"] = json!(n.params);
            }
            obj
        })
        .collect();
    let edges: Vec<Value> = slice
        .edges
        .iter()
        .map(|e| json!([e.from, format!("{:?}", e.kind), e.to]))
        .collect();
    json!({
        "origin": slice.origin,
        "player": slice.diversion_id,
        "snapshot_hash": slice.snapshot_hash,
        "nodes": nodes,
        "edges": edges,
        "effective_params": slice.effective_params,
    })
}

fn normalize_start_id(graph: &BusinessFlowGraph, input: &str) -> String {
    if graph.nodes.contains_key(input) {
        return input.to_string();
    }
    for prefix in [
        "event:",
        "stage:",
        "slot:",
        "component:",
        "resource:",
        "param:",
    ] {
        let candidate = format!("{prefix}{input}");
        if graph.nodes.contains_key(&candidate) {
            return candidate;
        }
    }
    input.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::experiment::*;

    fn mk_cat() -> ExperimentCatalog {
        let mut domains = BTreeMap::new();
        domains.insert(
            "ov".into(),
            DomainSpec {
                description: "".into(),
                parent: None,
                traffic_bps: 10_000,
                mode: DomainMode::Overlapping,
                salt: "s".into(),
            },
        );
        let mut layers = BTreeMap::new();
        for (l, salt) in [("layer.a", "sa"), ("layer.b", "sb")] {
            layers.insert(
                l.into(),
                LayerSpec {
                    domain: "ov".into(),
                    salt: salt.into(),
                    owner: "t".into(),
                    freeze_scope: FreezeScope::Match,
                    mode: LayerMode::Experiment,
                },
            );
        }
        let mut events = BTreeMap::new();
        for e in ["e:start", "e:mid", "e:loop1", "e:loop2"] {
            events.insert(
                e.into(),
                EventSpec {
                    payload_schema: None,
                    owner: "t".into(),
                    description: "".into(),
                },
            );
        }
        ExperimentCatalog {
            schema_version: 1,
            vault: None,
            domains,
            layers,
            parameters: BTreeMap::new(),
            slots: BTreeMap::new(),
            events,
            components: BTreeMap::new(),
        }
    }

    fn mk_feat(id: &str, layer: &str, br: BlastRadius) -> FeatureManifest {
        FeatureManifest {
            feature: FeatureMeta {
                id: id.into(),
                owner: "t".into(),
                created_at: "2026-12-01".into(),
                expires_at: "2027-03-01".into(),
                state: FeatureState::Active,
                tier: SlotTier::FeatureScope,
                is_kill_switch: false,
            },
            experiment: ExperimentBinding {
                domain: "ov".into(),
                layer: layer.into(),
                slot: None,
                slot_contract_hash: String::new(),
                freeze_scope: FreezeScope::Match,
                variants: vec![VariantSpec {
                    id: "v1".into(),
                    weight_bps: 10_000,
                    implementation: "scripts/main.ts".into(),
                    params: BTreeMap::new(),
                }],
                param_overrides: BTreeMap::new(),
            },
            rust: None,
            blast_radius: br,
            assets: None,
        }
    }

    #[test]
    fn detects_indirect_cross_layer_interference_and_waiver() {
        let cat = mk_cat();
        let fa = mk_feat(
            "exp_a",
            "layer.a",
            BlastRadius {
                subscribes_events: vec!["e:start".into()],
                writes_components: vec!["SharedBag".into()],
                ..Default::default()
            },
        );
        let fb = mk_feat(
            "exp_b",
            "layer.b",
            BlastRadius {
                reads_components: vec!["SharedBag".into()],
                ..Default::default()
            },
        );
        let flows = FlowCatalog {
            schema_version: 1,
            flows: vec![FlowSpec {
                id: "flow.main".into(),
                description: "".into(),
                entries: vec!["event:e:start".into()],
                terminals: vec![],
                complexity_budget: FlowComplexityBudget {
                    max_active_layers: 1,
                    max_structural_slots: 3,
                    max_event_hops: 4,
                    max_indirect_cross_layer_edges: 0,
                },
            }],
            waivers: vec![],
        };
        let graph = BusinessFlowGraph::build(&cat, &flows, &[fa, fb], None);
        let findings = detect_indirect_cross_layer_interference(&graph, &cat, &[], "2026-12-24");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].source_layer, "layer.a");
        assert_eq!(findings[0].target_layer, "layer.b");
        assert!(!findings[0].waived);

        let budgets = evaluate_complexity_budgets(&graph, &flows, &findings, "2026-12-24");
        assert!(!budgets[0].violations.is_empty());
        assert!(!budgets[0].waived);

        // Waiver silences only while unexpired.
        let active_waiver = WaiverEntry {
            id: "w1".into(),
            rule: WaiverRule::IndirectCrossLayerInterference,
            target: "flow.main".into(),
            edge_or_metric: "layer.a -> component:SharedBag -> layer.b".into(),
            owner: "lead".into(),
            reason: "read-only".into(),
            expires_at: "2027-01-31".into(),
        };
        let f_waived =
            detect_indirect_cross_layer_interference(&graph, &cat, &[active_waiver], "2026-12-24");
        assert!(f_waived[0].waived);
    }

    #[test]
    fn detects_cross_experiment_event_cycle() {
        let cat = mk_cat();
        let fa = mk_feat(
            "exp_a",
            "layer.a",
            BlastRadius {
                subscribes_events: vec!["e:loop2".into()],
                emits_events: vec!["e:loop1".into()],
                ..Default::default()
            },
        );
        let fb = mk_feat(
            "exp_b",
            "layer.b",
            BlastRadius {
                subscribes_events: vec!["e:loop1".into()],
                emits_events: vec!["e:loop2".into()],
                ..Default::default()
            },
        );
        let flows = FlowCatalog {
            schema_version: 1,
            flows: vec![],
            waivers: vec![],
        };
        let graph = BusinessFlowGraph::build(&cat, &flows, &[fa, fb], None);
        let cycles = detect_event_cycles(&graph);
        assert_eq!(cycles.len(), 1);
        assert_eq!(cycles[0].len(), 4);
    }

    #[test]
    fn slice_diff_and_runtime_drift_work_precisely() {
        let mut cat = mk_cat();
        cat.slots.insert(
            "slot.s1".into(),
            SlotSpec {
                layer: "layer.a".into(),
                tier: SlotTier::FeatureScope,
                host_kind: SlotHostKind::Script,
                arity: "one_of_n".into(),
                input_schema: None,
                output_schema: None,
                default_impl: "none".into(),
                listener_events: vec![],
                contract_version: 1,
            },
        );
        cat.parameters.insert(
            "a.mult".into(),
            ParameterSpec {
                layer: "layer.a".into(),
                param_type: ParameterType::F64,
                default: json!(1.0),
                min: None,
                max: None,
                description: "".into(),
            },
        );
        let mut feat = mk_feat(
            "exp_a",
            "layer.a",
            BlastRadius {
                emits_events: vec!["e:mid".into()],
                ..Default::default()
            },
        );
        feat.experiment.slot = Some("slot.s1".into());
        feat.experiment.variants = vec![
            VariantSpec {
                id: "control".into(),
                weight_bps: 5000,
                implementation: "none".into(),
                params: BTreeMap::from([("a.mult".into(), json!(1.0))]),
            },
            VariantSpec {
                id: "treatment".into(),
                weight_bps: 5000,
                implementation: "scripts/main.ts".into(),
                params: BTreeMap::from([("a.mult".into(), json!(2.5))]),
            },
        ];
        let flows = FlowCatalog {
            schema_version: 1,
            flows: vec![],
            waivers: vec![],
        };
        let features = vec![feat];
        let graph = BusinessFlowGraph::build(&cat, &flows, &features, None);

        let snap_ctrl = DiversionEngine::resolve(
            &cat,
            &features,
            &DiversionContext {
                diversion_id: "u1".into(),
                overrides: BTreeMap::from([(
                    "layer.a".into(),
                    VariantOverride {
                        exp_id: "exp_a".into(),
                        variant_id: "control".into(),
                    },
                )]),
                ..Default::default()
            },
        );
        let snap_trt = DiversionEngine::resolve(
            &cat,
            &features,
            &DiversionContext {
                diversion_id: "u1".into(),
                overrides: BTreeMap::from([(
                    "layer.a".into(),
                    VariantOverride {
                        exp_id: "exp_a".into(),
                        variant_id: "treatment".into(),
                    },
                )]),
                ..Default::default()
            },
        );

        let sa = slice_for_assignment(&graph, &snap_ctrl, "slot.s1", true);
        let sb = slice_for_assignment(&graph, &snap_trt, "slot.s1", true);
        assert!(sa.nodes.contains_key("variant:exp_a:control"));
        assert!(!sa.nodes.contains_key("variant:exp_a:treatment"));
        let diff = diff_slices(&sa, &sb);
        assert!(diff.added_nodes.contains(&"variant:exp_a:treatment".into()));
        assert_eq!(
            diff.changed_params["a.mult"],
            (Some(json!(1.0)), Some(json!(2.5)))
        );

        let drift = compare_static_vs_runtime_trace(
            &sb,
            &[
                CausalTraceEvent {
                    session_id: "s1".into(),
                    sim_step: 1,
                    world_rev: 1,
                    scope_id: "exp_a".into(),
                    action: TraceAction::EventEmit,
                    target: "e:mid".into(),
                },
                CausalTraceEvent {
                    session_id: "s1".into(),
                    sim_step: 1,
                    world_rev: 1,
                    scope_id: "exp_a".into(),
                    action: TraceAction::ComponentWrite,
                    target: "SecretUnlisted".into(),
                },
            ],
        );
        assert_eq!(drift.matched_events, 1);
        assert_eq!(drift.undeclared_runtime_edges.len(), 1);
        assert!(to_mermaid(&sb).contains("flowchart LR"));
        assert!(to_terminal_tree(&sb).contains("[+1 params]"));
    }
}
