//! Business flow analyzer CLI, headless causal trace checker, offline HTML browser,
//! and MCP compact slice handlers (ADR-0008).

use std::{collections::BTreeMap, path::Path};

use pure_spec::{
    Value,
    experiment::{
        DiversionContext, DiversionEngine, ExperimentCatalog, FeatureManifest, FlowCatalog,
        VariantOverride,
    },
    flow_graph::{
        BusinessFlowGraph, CausalTraceEvent, FlowSlice, compare_static_vs_runtime_trace,
        detect_event_cycles, detect_indirect_cross_layer_interference, diff_slices,
        evaluate_complexity_budgets, impact_closure, slice_for_assignment, to_compact_agent_json,
        to_mermaid, to_terminal_tree, trace_flow,
    },
    json,
};
use pureengine::{
    engine::{Engine, Mode},
    project::LoadedProject,
};

/// Build the unified static flow graph + AST report for `root`.
pub fn build_project_graph(
    root: &Path,
    catalog: &ExperimentCatalog,
    flows: &FlowCatalog,
    features: &[FeatureManifest],
    strict: bool,
) -> (BusinessFlowGraph, crate::exp_ast::ProjectAstReport) {
    let ast_report = crate::exp_ast::scan_project(root, catalog, features, strict);
    let graph = BusinessFlowGraph::build(catalog, flows, features, Some(&ast_report.facts));
    (graph, ast_report)
}

/// Format a flow slice as `tree`, `mermaid`, or `json`.
pub fn format_slice(slice: &FlowSlice, format: &str) -> String {
    match format {
        "mermaid" => to_mermaid(slice),
        "json" => serde_json::to_string_pretty(&to_compact_agent_json(slice)).unwrap_or_default(),
        _ => to_terminal_tree(slice),
    }
}

/// Parse `"layer=exp:variant"` CLI override flags.
pub fn parse_overrides(raw: &[String]) -> Result<BTreeMap<String, VariantOverride>, String> {
    let mut map = BTreeMap::new();
    for item in raw {
        let (layer, rhs) = item
            .split_once('=')
            .ok_or_else(|| format!("invalid --override `{item}`; expected layer=exp:variant"))?;
        let (exp_id, var_id) = rhs
            .split_once(':')
            .ok_or_else(|| format!("invalid --override `{item}`; expected layer=exp:variant"))?;
        map.insert(
            layer.trim().to_string(),
            VariantOverride {
                exp_id: exp_id.trim().to_string(),
                variant_id: var_id.trim().to_string(),
            },
        );
    }
    Ok(map)
}

/// Run a flow audit returning structured JSON and whether any unwaived errors exist.
pub fn run_audit(
    graph: &BusinessFlowGraph,
    catalog: &ExperimentCatalog,
    flows: &FlowCatalog,
    today: &str,
) -> (Value, bool) {
    let interferences =
        detect_indirect_cross_layer_interference(graph, catalog, &flows.waivers, today);
    let cycles = detect_event_cycles(graph);
    let budgets = evaluate_complexity_budgets(graph, flows, &interferences, today);

    let unwaived_inf = interferences.iter().any(|i| !i.waived);
    let has_cycle = !cycles.is_empty();
    let budget_fail = budgets
        .iter()
        .any(|b| !b.violations.is_empty() && !b.waived);
    let has_error = unwaived_inf || has_cycle || budget_fail;

    let report = json!({
        "ok": !has_error,
        "indirect_interferences": interferences,
        "event_cycles": cycles,
        "complexity_budgets": budgets,
    });
    (report, has_error)
}

/// Run a deterministic headless `no_render` session with `CausalTraceCollector` enabled
/// and compare observed runtime edges against the statically projected flow slice.
#[allow(clippy::too_many_arguments)]
pub fn record_and_verify(
    project: &LoadedProject,
    graph: &BusinessFlowGraph,
    catalog: &ExperimentCatalog,
    features: &[FeatureManifest],
    from: &str,
    player: &str,
    overrides: BTreeMap<String, VariantOverride>,
    steps: u64,
) -> Result<(Value, bool), String> {
    let ctx = DiversionContext {
        diversion_id: player.to_string(),
        overrides: overrides.clone(),
        ..Default::default()
    };
    let snap = DiversionEngine::resolve(catalog, features, &ctx);
    let slice = slice_for_assignment(graph, &snap, from, true);

    let mut config = crate::base_config(Some(project), Mode::NoRender);
    config.frames = Some(steps);
    let mut engine = Engine::build(config, crate::hosts_for(Some(project)))
        .map_err(|e| format!("engine build failed: {e}"))?;
    // Apply diversion context, overrides, and enable causal tracing.
    if let Some(mut session) = engine
        .app
        .world_mut()
        .get_resource_mut::<pureengine::ctx::Session>()
    {
        session.experiments.diversion_ctx = ctx;
        session.experiments.snapshot = snap.clone();
        session.experiments.trace_enabled = true;
    }
    let _ = engine.run();

    let trace_events: Vec<CausalTraceEvent> = engine
        .report
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.experiments.trace_events.clone()))
        .unwrap_or_default();
    let drift = compare_static_vs_runtime_trace(&slice, &trace_events);
    let has_error = !drift.undeclared_runtime_edges.is_empty();
    let out = json!({
        "ok": !has_error,
        "player": player,
        "snapshot_hash": snap.snapshot_hash,
        "trace_events_count": trace_events.len(),
        "drift": drift,
    });
    Ok((out, has_error))
}

/// Generate a self-contained, zero-CDN, single-file offline interactive HTML flow browser.
pub fn write_offline_html(
    out_path: &Path,
    graph: &BusinessFlowGraph,
    catalog: &ExperimentCatalog,
    flows: &FlowCatalog,
    features: &[FeatureManifest],
    today: &str,
) -> Result<(), String> {
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let interferences =
        detect_indirect_cross_layer_interference(graph, catalog, &flows.waivers, today);
    let cycles = detect_event_cycles(graph);
    let budgets = evaluate_complexity_budgets(graph, flows, &interferences, today);

    let embedded = json!({
        "graph": graph,
        "catalog": catalog,
        "flows": flows,
        "features": features,
        "audit": {
            "indirect_interferences": interferences,
            "event_cycles": cycles,
            "complexity_budgets": budgets,
        }
    });
    let payload_json = serde_json::to_string(&embedded)
        .unwrap_or_else(|_| "{}".into())
        .replace("</", "<\\/");

    let html = HTML_TEMPLATE.replace("__PURE_FLOW_DATA__", &payload_json);
    std::fs::write(out_path, html).map_err(|e| format!("cannot write {}: {e}", out_path.display()))
}

/// MCP read-only helper serving `exp_flow_slice`, `exp_flow_diff`, and `exp_flow_impact`.
pub fn handle_mcp_tool(name: &str, args: &Value, project_arg: Option<&Path>) -> Value {
    let root = match project_arg {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().unwrap_or_else(|_| ".".into()),
    };
    let (catalog, flows, features, _tombstones) = match crate::exp_cmd::load_exp_workspace(&root) {
        Ok(x) => x,
        Err(e) => {
            return json!({"content":[{"type":"text","text":e}],"isError":true});
        }
    };
    let (graph, _) = build_project_graph(&root, &catalog, &flows, &features, false);
    let result = match name {
        "exp_flow_slice" => {
            let from = args.get("from").and_then(Value::as_str).unwrap_or("");
            let player = args
                .get("player")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let snap = DiversionEngine::resolve(
                &catalog,
                &features,
                &DiversionContext {
                    diversion_id: player.to_string(),
                    ..Default::default()
                },
            );
            to_compact_agent_json(&slice_for_assignment(&graph, &snap, from, true))
        }
        "exp_flow_diff" => {
            let from = args.get("from").and_then(Value::as_str).unwrap_or("");
            let a = args.get("a").and_then(Value::as_str).unwrap_or("control");
            let b = args.get("b").and_then(Value::as_str).unwrap_or("treatment");
            let sa = slice_for_assignment(
                &graph,
                &DiversionEngine::resolve(
                    &catalog,
                    &features,
                    &DiversionContext {
                        diversion_id: a.into(),
                        ..Default::default()
                    },
                ),
                from,
                true,
            );
            let sb = slice_for_assignment(
                &graph,
                &DiversionEngine::resolve(
                    &catalog,
                    &features,
                    &DiversionContext {
                        diversion_id: b.into(),
                        ..Default::default()
                    },
                ),
                from,
                true,
            );
            serde_json::to_value(diff_slices(&sa, &sb)).unwrap_or(json!({}))
        }
        "exp_flow_impact" => {
            let target = args.get("target").and_then(Value::as_str).unwrap_or("");
            serde_json::to_value(impact_closure(&graph, target)).unwrap_or(json!({}))
        }
        _ => {
            return json!({"content":[{"type":"text","text":format!("unknown flow tool `{name}`")}],"isError":true});
        }
    };
    json!({"content":[{"type":"text","text":serde_json::to_string(&result).unwrap_or_default()}]})
}

pub fn trace_cmd(graph: &BusinessFlowGraph, from: &str, fold_params: bool, format: &str) -> String {
    format_slice(&trace_flow(graph, from, fold_params), format)
}

const HTML_TEMPLATE: &str = r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>PureEngine Business Flow Browser (Offline)</title>
<style>
  :root { --bg:#0f141b; --panel:#161d27; --border:#273244; --fg:#e6edf3; --muted:#8b9bb4; --accent:#58a6ff; --warn:#f0b429; --err:#f85149; --ok:#3fb950; }
  * { box-sizing:border-box; }
  body { margin:0; font-family:ui-monospace,SFMono-Regular,Menlo,monospace; background:var(--bg); color:var(--fg); font-size:13px; }
  header { padding:12px 16px; border-bottom:1px solid var(--border); background:var(--panel); display:flex; gap:12px; align-items:center; flex-wrap:wrap; }
  header h1 { font-size:14px; margin:0; color:var(--accent); }
  input, select, button { background:#0b1016; color:var(--fg); border:1px solid var(--border); padding:5px 8px; border-radius:4px; font-family:inherit; font-size:12px; }
  button { cursor:pointer; background:#1f324a; border-color:var(--accent); }
  main { display:grid; grid-template-columns:280px 1fr 320px; height:calc(100vh - 53px); }
  section { padding:12px; overflow:auto; border-right:1px solid var(--border); }
  section:last-child { border-right:none; }
  .card { background:var(--panel); border:1px solid var(--border); border-radius:6px; padding:10px; margin-bottom:10px; }
  .node { padding:6px 8px; border:1px solid var(--border); border-radius:4px; margin:4px 0; cursor:pointer; background:#121923; }
  .node:hover, .node.sel { border-color:var(--accent); background:#182436; }
  .node.inf { border-color:var(--warn); }
  .badge { display:inline-block; padding:1px 5px; border-radius:3px; font-size:11px; margin-left:6px; background:#233044; color:var(--muted); }
  .err { color:var(--err); } .warn { color:var(--warn); } .ok { color:var(--ok); }
  pre { white-space:pre-wrap; word-break:break-word; margin:4px 0 0; color:#c9d1d9; }
</style>
</head>
<body>
<header>
  <h1>PureEngine Flow Browser</h1>
  <label>Player ID <input id="player" value="player_42" /></label>
  <label>Filter <input id="search" placeholder="node/layer/exp" /></label>
  <label><input id="fold" type="checkbox" checked /> Fold Tier-1 Params</label>
  <button id="sliceBtn">Compute Slice</button>
  <span id="summary" class="badge"></span>
</header>
<main>
  <section id="left"></section>
  <section id="center"></section>
  <section id="right"></section>
</main>
<script id="flow-data" type="application/json">__PURE_FLOW_DATA__</script>
<script>
const DATA = JSON.parse(document.getElementById("flow-data").textContent);

// Pure JS FIPS 180-4 SHA-256 matching pure_spec::experiment::hash_bps
function sha256(str) {
  const utf8 = new TextEncoder().encode(str);
  const K = [0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2];
  const r = (n,x) => (x>>>n)|(x<<(32-n));
  let H = [0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19];
  const l = utf8.length, padLen = ((l + 9 + 63) & ~63);
  const buf = new Uint8Array(padLen); buf.set(utf8); buf[l] = 0x80;
  const dv = new DataView(buf.buffer);
  dv.setUint32(padLen - 4, (l * 8) >>> 0, false);
  dv.setUint32(padLen - 8, Math.floor((l * 8) / 0x100000000), false);
  const W = new Uint32Array(64);
  for (let o = 0; o < padLen; o += 64) {
    for (let i = 0; i < 16; i++) W[i] = dv.getUint32(o + i * 4, false);
    for (let i = 16; i < 64; i++) {
      const s0 = r(7,W[i-15])^r(18,W[i-15])^(W[i-15]>>>3);
      const s1 = r(17,W[i-2])^r(19,W[i-2])^(W[i-2]>>>10);
      W[i] = (W[i-16]+s0+W[i-7]+s1)>>>0;
    }
    let [a,b,c,d,e,f,g,h] = H;
    for (let i = 0; i < 64; i++) {
      const S1 = r(6,e)^r(11,e)^r(25,e), ch = (e&f)^((~e)&g);
      const t1 = (h+S1+ch+K[i]+W[i])>>>0;
      const S0 = r(2,a)^r(13,a)^r(22,a), maj = (a&b)^(a&c)^(b&c);
      const t2 = (S0+maj)>>>0;
      h=g; g=f; f=e; e=(d+t1)>>>0; d=c; c=b; b=a; a=(t1+t2)>>>0;
    }
    H = [(H[0]+a)>>>0,(H[1]+b)>>>0,(H[2]+c)>>>0,(H[3]+d)>>>0,(H[4]+e)>>>0,(H[5]+f)>>>0,(H[6]+g)>>>0,(H[7]+h)>>>0];
  }
  const hi = BigInt(H[0]) << 32n | BigInt(H[1]);
  return Number(hi % 10000n);
}

function resolveSnapshot(pid) {
  const active = {};
  const layers = DATA.catalog.layers || {};
  for (const [lid, spec] of Object.entries(layers)) {
    if (spec.mode === "launch") continue;
    const bucket = sha256(pid + ":" + lid + ":" + (spec.salt || ""));
    const feats = (DATA.features || []).filter(f => f.feature.state === "active" && f.experiment.layer === lid)
      .sort((a,b) => a.feature.id.localeCompare(b.feature.id));
    let cur = 0;
    for (const f of feats) {
      for (const v of (f.experiment.variants || [])) {
        const end = cur + v.weight_bps;
        if (bucket >= cur && bucket < end) {
          active[lid] = { exp_id: f.feature.id, variant_id: v.id, bucket };
          cur = 99999; break;
        }
        cur = end;
      }
      if (cur >= 99999) break;
    }
  }
  return active;
}

let selectedNode = null;
function render() {
  const pid = document.getElementById("player").value.trim() || "player_42";
  const q = document.getElementById("search").value.trim().toLowerCase();
  const fold = document.getElementById("fold").checked;
  const active = resolveSnapshot(pid);
  const infNodes = new Set((DATA.audit.indirect_interferences || []).flatMap(x => x.path || []));

  document.getElementById("left").innerHTML =
    `<div class="card"><strong>Active Layers (${Object.keys(active).length})</strong>` +
    Object.entries(active).map(([l,a]) => `<div>${l} <span class="badge">${a.exp_id}:${a.variant_id} @${a.bucket}</span></div>`).join("") +
    `</div><div class="card"><strong>Audit</strong>` +
    `<div>Indirect: <span class="${(DATA.audit.indirect_interferences||[]).some(i=>!i.waived)?'err':'ok'}">${(DATA.audit.indirect_interferences||[]).length}</span></div>` +
    `<div>Cycles: <span class="${(DATA.audit.event_cycles||[]).length?'err':'ok'}">${(DATA.audit.event_cycles||[]).length}</span></div>` +
    (DATA.audit.complexity_budgets||[]).map(b => `<div>${b.flow_id}: <span class="${b.violations.length&&!b.waived?'err':'ok'}">L=${b.active_layers}/${b.max_active_layers} S=${b.structural_slots}/${b.max_structural_slots}</span></div>`).join("") +
    `</div>`;

  const nodes = Object.values(DATA.graph.nodes || {}).filter(n => {
    if (fold && n.kind === "parameter_group") return false;
    if (n.kind === "feature_variant") {
      const a = active[n.layer];
      if (!a || a.exp_id !== n.exp_id || a.variant_id !== n.variant_id) return false;
    }
    if (q && !(n.id + " " + n.label + " " + (n.layer||"")).toLowerCase().includes(q)) return false;
    return true;
  });

  document.getElementById("summary").textContent = `${nodes.length} nodes visible`;
  const center = document.getElementById("center");
  center.innerHTML = nodes.map(n => {
    const cls = ["node", selectedNode===n.id?"sel":"", infNodes.has(n.id)?"inf":""].join(" ");
    const badge = (fold && n.params && n.params.length) ? `<span class="badge">+${n.params.length}p</span>` : "";
    const at = n.anchor ? `<span class="badge">${n.anchor.file}:${n.anchor.line}</span>` : "";
    return `<div class="${cls}" data-id="${n.id}"><strong>${n.kind}</strong> ${n.label}${badge}${at}</div>`;
  }).join("");
  center.querySelectorAll(".node").forEach(el => el.onclick = () => { selectedNode = el.dataset.id; render(); });

  const right = document.getElementById("right");
  if (!selectedNode || !DATA.graph.nodes[selectedNode]) {
    right.innerHTML = `<div class="card">Click a node to inspect anchors, params, and edges.</div>`;
  } else {
    const n = DATA.graph.nodes[selectedNode];
    const outs = (DATA.graph.edges||[]).filter(e => e.from === n.id);
    const ins = (DATA.graph.edges||[]).filter(e => e.to === n.id);
    right.innerHTML = `<div class="card"><strong>${n.id}</strong><pre>${JSON.stringify(n, null, 2)}</pre></div>` +
      `<div class="card"><strong>Incoming (${ins.length})</strong>${ins.map(e=>`<div>${e.from} --${e.kind}--></div>`).join("")}</div>` +
      `<div class="card"><strong>Outgoing (${outs.length})</strong>${outs.map(e=>`<div>--${e.kind}--> ${e.to}</div>`).join("")}</div>`;
  }
}
document.getElementById("sliceBtn").onclick = render;
document.getElementById("search").oninput = render;
document.getElementById("fold").onchange = render;
render();
</script>
</body>
</html>
"#;
