//! End-to-end tests for `pure exp` (AST checks, flow browser, independent Archive Git repo + CAS).

use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn pure_bin() -> &'static str {
    env!("CARGO_BIN_EXE_pure")
}

fn temp_dir(label: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "pure_exp_cli_{label}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn init_bare_git_repo(path: &Path) {
    // Create a bare repo with an initial empty commit so cloning HEAD succeeds cleanly.
    let work = temp_dir("vault_seed");
    assert!(
        Command::new("git")
            .args(["init", "--bare", path.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&work)
            .args(["init"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&work)
            .args(["config", "user.name", "seed"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&work)
            .args(["config", "user.email", "seed@local"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(work.join("README.md"), "# Archive Vault\n").unwrap();
    assert!(
        Command::new("git")
            .current_dir(&work)
            .args(["add", "README.md"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&work)
            .args(["commit", "-m", "init vault"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&work)
            .args(["remote", "add", "origin", path.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(&work)
            .args(["push", "origin", "HEAD:main"])
            .status()
            .unwrap()
            .success()
    );
    let _ = std::fs::remove_dir_all(&work);
}

fn seed_project(root: &Path, vault: &Path, cas: &Path) {
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::create_dir_all(root.join("experiments/active/exp_bounty_v1/scripts")).unwrap();
    std::fs::create_dir_all(root.join("experiments/active/exp_bounty_v1/assets")).unwrap();
    std::fs::write(
        root.join("project.toml"),
        r#"[project]
name = "ab-test-proj"
entry = "scripts/main.ts"
dimension = "2d"

[permissions]
grants = []
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("scripts/main.ts"),
        r#"import { engine } from "pureengine";
engine.flow.stage("combat.resolve_kill", () => {
  engine.on("combat:enemy_killed", () => {});
});
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("experiments/catalog.toml"),
        format!(
            r#"schema_version = 1

[vault]
archive_repo = "file://{}"
cas_store = "file://{}"

[domains.default]
traffic_bps = 10000
mode = "overlapping"
salt = "root_salt"

[layers."layer.events"]
domain = "default"
salt = "events_salt_1"
owner = "gameplay"
freeze_scope = "match"

[slots."slot.match.side_quest"]
layer = "layer.events"
tier = "feature_scope"
host_kind = "script"
arity = "one_of_n"
default_impl = "none"
listener_events = ["slot.match.side_quest:done"]
contract_version = 1

[events."combat:enemy_killed"]
owner = "combat"

[events."slot.match.side_quest:done"]
owner = "gameplay"
"#,
            vault.display(),
            cas.display()
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("experiments/flows.toml"),
        r#"schema_version = 1

[[flows]]
id = "flow.combat_kill"
description = "Kill flow"
entries = ["event:combat:enemy_killed"]
terminals = ["event:slot.match.side_quest:done"]

[flows.complexity_budget]
max_active_layers = 4
max_structural_slots = 2
max_event_hops = 4
max_indirect_cross_layer_edges = 0
"#,
    )
    .unwrap();
    std::fs::write(root.join("experiments/tombstones.toml"), "entries = []\n").unwrap();
    std::fs::write(
        root.join("experiments/active/exp_bounty_v1/feature.toml"),
        r#"[feature]
id = "exp_bounty_v1"
owner = "gameplay"
created_at = "2026-12-01"
expires_at = "2027-03-01"
state = "active"
tier = "feature_scope"
is_kill_switch = false

[experiment]
domain = "default"
layer = "layer.events"
slot = "slot.match.side_quest"
freeze_scope = "match"

[[experiment.variants]]
id = "control"
weight_bps = 5000
impl = "none"

[[experiment.variants]]
id = "treatment"
weight_bps = 5000
impl = "scripts/main.ts"

[blast_radius]
reads_components = []
writes_components = ["BountyMark"]
emits_events = ["slot.match.side_quest:done"]
subscribes_events = ["combat:enemy_killed"]
persistent_save_policy = "ephemeral"

[assets]
exclusive_root = "assets/"
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("experiments/active/exp_bounty_v1/scripts/main.ts"),
        r#"import { engine } from "pureengine";
engine.on("combat:enemy_killed", () => {
  engine.world.spawn({ components: { BountyMark: { active: true } } });
  engine.emit("slot.match.side_quest:done", {});
});
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("experiments/active/exp_bounty_v1/assets/badge.bin"),
        b"PURE_CAS_BADGE_BINARY_PAYLOAD_1234",
    )
    .unwrap();
}

#[test]
fn exp_check_rejects_violations_and_passes_clean_project() {
    let root = temp_dir("checks");
    let vault = temp_dir("checks_vault");
    let cas = temp_dir("checks_cas");
    seed_project(&root, &vault, &cas);

    // Clean baseline passes.
    let ok = Command::new(pure_bin())
        .args(["--project", root.to_str().unwrap(), "exp", "check"])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&ok.stderr)
    );

    // Anti-false-green 1: core imports experiment.
    std::fs::write(
        root.join("scripts/main.ts"),
        r#"import "../experiments/active/exp_bounty_v1/scripts/main.ts";"#,
    )
    .unwrap();
    let bad_dir = Command::new(pure_bin())
        .args([
            "--project",
            root.to_str().unwrap(),
            "exp",
            "check",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!bad_dir.status.success());
    assert!(
        String::from_utf8_lossy(&bad_dir.stdout).contains("unidirectional_dependency_violation")
    );

    // Anti-false-green 2: dynamic event concatenation + manifest drift.
    std::fs::write(
        root.join("scripts/main.ts"),
        r#"import { engine } from "pureengine"; engine.flow.stage("combat.resolve_kill", () => {});"#,
    )
    .unwrap();
    std::fs::write(
        root.join("experiments/active/exp_bounty_v1/scripts/main.ts"),
        r#"import { engine } from "pureengine";
const k = "x";
engine.emit("dyn_" + k, {});
engine.world.spawn({ components: { UndeclaredComp: {} } });
"#,
    )
    .unwrap();
    let bad_dyn = Command::new(pure_bin())
        .args([
            "--project",
            root.to_str().unwrap(),
            "exp",
            "check",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!bad_dyn.status.success());
    let out = String::from_utf8_lossy(&bad_dyn.stdout);
    assert!(out.contains("dynamic_event_name"), "stdout={out}");
    assert!(out.contains("manifest_ast_drift"), "stdout={out}");

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&vault);
    let _ = std::fs::remove_dir_all(&cas);
}

#[test]
fn exp_flow_view_archive_and_revive_roundtrip() {
    let root = temp_dir("roundtrip");
    let vault = temp_dir("roundtrip_vault.git");
    let cas = temp_dir("roundtrip_cas");
    init_bare_git_repo(&vault);
    seed_project(&root, &vault, &cas);

    // Offline HTML browser has zero CDN links and embeds SHA-256 diversion.
    let html_out = root.join(".pure/flow.html");
    let view = Command::new(pure_bin())
        .args([
            "--project",
            root.to_str().unwrap(),
            "exp",
            "flow",
            "view",
            "--out",
            html_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        view.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&view.stderr)
    );
    let html = std::fs::read_to_string(&html_out).unwrap();
    assert!(html.contains("function sha256"));
    assert!(!html.contains("https://cdn."));

    // Archive to independent bare git repo + CAS.
    let arc = Command::new(pure_bin())
        .args([
            "--project",
            root.to_str().unwrap(),
            "exp",
            "archive",
            "exp_bounty_v1",
            "--decision",
            "discard",
            "--reason",
            "flat retention",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        arc.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&arc.stderr)
    );
    assert!(!root.join("experiments/active/exp_bounty_v1").exists());
    let tomb = std::fs::read_to_string(root.join("experiments/tombstones.toml")).unwrap();
    assert!(tomb.contains("exp_bounty_v1"));

    // Tombstone prevents reusing retired ID.
    let reuse = Command::new(pure_bin())
        .args([
            "--project",
            root.to_str().unwrap(),
            "exp",
            "new",
            "exp_bounty_v1",
            "--layer",
            "layer.events",
        ])
        .output()
        .unwrap();
    assert!(!reuse.status.success());

    // Mutate catalog contract to trigger contract drift on revive.
    let cat_path = root.join("experiments/catalog.toml");
    let cat_mut = std::fs::read_to_string(&cat_path)
        .unwrap()
        .replace("contract_version = 1", "contract_version = 2");
    std::fs::write(&cat_path, cat_mut).unwrap();

    // Revive under a brand-new ID.
    let rev = Command::new(pure_bin())
        .args([
            "--project",
            root.to_str().unwrap(),
            "exp",
            "revive",
            "exp_bounty_v1",
            "--as",
            "exp_bounty_v2",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        rev.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&rev.stderr)
    );
    let badge =
        std::fs::read(root.join("experiments/active/exp_bounty_v2/assets/badge.bin")).unwrap();
    assert_eq!(badge, b"PURE_CAS_BADGE_BINARY_PAYLOAD_1234");
    let diff_md =
        std::fs::read_to_string(root.join("experiments/active/exp_bounty_v2/revive_diff.md"))
            .unwrap();
    assert!(diff_md.contains("SLOT DRIFT"), "diff_md={diff_md}");

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&vault);
    let _ = std::fs::remove_dir_all(&cas);
}
