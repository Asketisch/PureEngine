//! Independent Archive Git repository + CAS cold archival & contract-aware revive (ADR-0008).
//!
//! Physically moves retired or promoted experiments out of the main repository into an
//! independent read-only Archive Git repository (`archive/<year>/<exp_id>` annotated tag),
//! stores exclusive binary assets in content-addressed storage (SHA-256), and appends an
//! immutable single-line tombstone entry to `experiments/tombstones.toml`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
};

use pure_spec::experiment::{
    ExperimentCatalog, FeatureManifest, FlowCatalog, TombstoneEntry, TombstoneKind,
    TombstoneLedger, TombstoneOutcome, compute_slot_contract_hash, sha256_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveOptions {
    pub exp_id: String,
    pub decision: String,
    pub reason: String,
    pub outcome: TombstoneOutcome,
    pub vault_repo: String,
    pub cas_store: String,
    pub deployed_state: Option<PathBuf>,
    pub confirm_kill_switch: bool,
    pub today: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractFingerprint {
    pub exp_id: String,
    pub archived_at: String,
    pub engine_schema_version: u32,
    pub slot_id: Option<String>,
    pub slot_contract_hash: Option<String>,
    pub events: BTreeMap<String, Option<serde_json::Value>>,
    pub components: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetsCasManifest {
    pub entries: Vec<CasAssetEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CasAssetEntry {
    pub relative_path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveSummary {
    pub exp_id: String,
    pub outcome: TombstoneOutcome,
    pub vault_tag: String,
    pub cas_assets_uploaded: usize,
    pub contract_hash: String,
    pub removed_from_main: bool,
}

pub fn archive_experiment(
    root: &Path,
    catalog: &ExperimentCatalog,
    flows: &FlowCatalog,
    features: &[FeatureManifest],
    tombstones: &mut TombstoneLedger,
    opts: &ArchiveOptions,
) -> Result<ArchiveSummary, String> {
    if !matches!(opts.decision.as_str(), "keep-treatment" | "discard") {
        return Err(format!(
            "invalid --decision `{}`; expected `keep-treatment` or `discard`",
            opts.decision
        ));
    }
    let feat = features
        .iter()
        .find(|f| f.feature.id == opts.exp_id)
        .ok_or_else(|| format!("active experiment `{}` not found", opts.exp_id))?;

    if feat.feature.is_kill_switch && !opts.confirm_kill_switch {
        return Err(format!(
            "experiment `{}` is marked `is_kill_switch = true`; pass --confirm-kill-switch to archive",
            opts.exp_id
        ));
    }

    let exp_dir = root.join("experiments").join("active").join(&opts.exp_id);
    if !exp_dir.is_dir() {
        return Err(format!(
            "experiment directory missing: {}",
            exp_dir.display()
        ));
    }

    // 1. Validate deployed state file when provided.
    let deployed_state_json = if let Some(path) = &opts.deployed_state {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read --deployed-state {}: {e}", path.display()))?;
        let val: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid JSON in --deployed-state: {e}"))?;
        Some(val)
    } else {
        None
    };

    // 2. Contract fingerprint & flow snapshot.
    let slot_hash = feat
        .experiment
        .slot
        .as_deref()
        .and_then(|sid| compute_slot_contract_hash(catalog, sid));
    let mut events_fp = BTreeMap::new();
    for ev in feat
        .blast_radius
        .emits_events
        .iter()
        .chain(feat.blast_radius.subscribes_events.iter())
    {
        events_fp.insert(
            ev.clone(),
            catalog
                .events
                .get(ev)
                .map(|s| serde_json::to_value(s).unwrap_or(json!({}))),
        );
    }
    let mut components: Vec<String> = feat
        .blast_radius
        .reads_components
        .iter()
        .chain(feat.blast_radius.writes_components.iter())
        .cloned()
        .collect();
    components.sort();
    components.dedup();
    let fingerprint = ContractFingerprint {
        exp_id: opts.exp_id.clone(),
        archived_at: opts.today.clone(),
        engine_schema_version: catalog.schema_version,
        slot_id: feat.experiment.slot.clone(),
        slot_contract_hash: slot_hash.clone(),
        events: events_fp,
        components,
    };
    let contract_hash = format!(
        "sha256:{}",
        sha256_hex(
            serde_json::to_string(&fingerprint)
                .unwrap_or_default()
                .as_bytes()
        )
    );

    // 3. Upload exclusive assets/ to external CAS store (file:// or local path).
    let cas_root = resolve_local_uri(&opts.cas_store).map_err(|e| {
        format!(
            "unsupported CAS store `{}` in local archive driver: {e} (use file:///abs/path or local path)",
            opts.cas_store
        )
    })?;
    let mut cas_entries = Vec::new();
    let assets_dir = exp_dir.join("assets");
    if assets_dir.is_dir() {
        for asset_file in walk_all_files(&assets_dir) {
            let rel = asset_file
                .strip_prefix(&assets_dir)
                .unwrap_or(&asset_file)
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = std::fs::read(&asset_file)
                .map_err(|e| format!("cannot read asset {}: {e}", asset_file.display()))?;
            let digest = sha256_hex(&bytes);
            let blob_dir = cas_root.join("blobs").join("sha256").join(&digest[..2]);
            std::fs::create_dir_all(&blob_dir)
                .map_err(|e| format!("cannot create CAS dir {}: {e}", blob_dir.display()))?;
            let blob_path = blob_dir.join(&digest);
            if !blob_path.exists() {
                std::fs::write(&blob_path, &bytes)
                    .map_err(|e| format!("cannot write CAS blob {}: {e}", blob_path.display()))?;
            }
            cas_entries.push(CasAssetEntry {
                relative_path: rel,
                sha256: digest,
                bytes: bytes.len() as u64,
            });
        }
    }
    let cas_manifest = AssetsCasManifest {
        entries: cas_entries,
    };

    // 4. Stage bundle and commit + tag into independent Archive Git repository.
    let year = opts.today.get(..4).unwrap_or("2026");
    let vault_tag = format!("archive/{year}/{}", opts.exp_id);
    let stage_root = std::env::temp_dir().join(format!(
        "pure_exp_archive_{}_{}",
        opts.exp_id,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&stage_root);
    std::fs::create_dir_all(&stage_root)
        .map_err(|e| format!("cannot create temp staging dir: {e}"))?;

    // Clone or initialize staging repo linked to vault_repo.
    let vault_target = resolve_local_uri(&opts.vault_repo)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| opts.vault_repo.clone());
    let clone_ok = Command::new("git")
        .args(["clone", &vault_target, stage_root.to_str().unwrap_or(".")])
        .status()
        .is_ok_and(|s| s.success());
    if !clone_ok {
        return Err(format!(
            "failed to clone independent Archive Git repo `{}`",
            opts.vault_repo
        ));
    }

    let dest_dir = stage_root.join(year).join(&opts.exp_id);
    let _ = std::fs::remove_dir_all(&dest_dir);
    std::fs::create_dir_all(&dest_dir).map_err(|e| format!("cannot create archive subdir: {e}"))?;
    copy_dir_excluding(&exp_dir, &dest_dir, &["assets"])?;

    // Write contract fingerprint, flow snapshot, CAS manifest, resolution & postmortem.
    let full_graph =
        pure_spec::flow_graph::BusinessFlowGraph::build(catalog, flows, features, None);
    let flow_snap = json!({
        "exp_id": opts.exp_id,
        "slot": feat.experiment.slot,
        "layer": feat.experiment.layer,
        "impact": feat.experiment.slot.as_deref().map(|s| pure_spec::flow_graph::impact_closure(&full_graph, s)),
    });
    std::fs::write(
        dest_dir.join("contract_fingerprint.json"),
        serde_json::to_string_pretty(&fingerprint).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    std::fs::write(
        dest_dir.join("flow_snapshot.json"),
        serde_json::to_string_pretty(&flow_snap).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    std::fs::write(
        dest_dir.join("assets_cas.toml"),
        toml::to_string_pretty(&cas_manifest).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    std::fs::write(
        dest_dir.join("resolution.json"),
        serde_json::to_string_pretty(&json!({
            "decision": opts.decision,
            "outcome": opts.outcome,
            "reason": opts.reason,
            "archived_at": opts.today,
            "deployed_state": deployed_state_json,
        }))
        .unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    std::fs::write(
        dest_dir.join("postmortem.md"),
        format!(
            "# Postmortem: {}\n\n- Outcome: {:?}\n- Decision: {}\n- Archived at: {}\n- Reason: {}\n",
            opts.exp_id, opts.outcome, opts.decision, opts.today, opts.reason
        ),
    )
    .map_err(|e| e.to_string())?;

    git_in(&stage_root, &["config", "user.name", "pure-exp-archiver"])?;
    git_in(&stage_root, &["config", "user.email", "pure-exp@local"])?;
    git_in(&stage_root, &["add", "-A"])?;
    git_in(
        &stage_root,
        &[
            "commit",
            "-m",
            &format!(
                "archive({}): {} ({})",
                opts.exp_id, opts.decision, opts.reason
            ),
        ],
    )?;
    git_in(
        &stage_root,
        &[
            "tag",
            "-a",
            &vault_tag,
            "-m",
            &format!("Archived {} ({:?})", opts.exp_id, opts.outcome),
        ],
    )?;
    git_in(&stage_root, &["push", "origin", "HEAD", "--tags"])?;
    let _ = std::fs::remove_dir_all(&stage_root);

    // 5. Append immutable tombstone entry in main repo ONLY after vault push succeeds.
    tombstones.entries.push(TombstoneEntry {
        kind: TombstoneKind::Experiment,
        id: opts.exp_id.clone(),
        outcome: opts.outcome,
        retired_at: opts.today.clone(),
        vault_tag: vault_tag.clone(),
        contract_hash: contract_hash.clone(),
    });
    let tomb_path = root.join("experiments").join("tombstones.toml");
    std::fs::write(
        &tomb_path,
        toml::to_string_pretty(tombstones).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("cannot update tombstones.toml: {e}"))?;

    // 6. Physically remove active experiment directory from main repo.
    std::fs::remove_dir_all(&exp_dir)
        .map_err(|e| format!("cannot remove {}: {e}", exp_dir.display()))?;

    Ok(ArchiveSummary {
        exp_id: opts.exp_id.clone(),
        outcome: opts.outcome,
        vault_tag,
        cas_assets_uploaded: cas_manifest.entries.len(),
        contract_hash,
        removed_from_main: true,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviveSummary {
    pub old_id: String,
    pub new_id: String,
    pub vault_tag: String,
    pub restored_assets: usize,
    pub contract_drift_count: usize,
    pub diff_report_path: String,
}

pub fn revive_experiment(
    root: &Path,
    catalog: &ExperimentCatalog,
    tombstones: &TombstoneLedger,
    old_id: &str,
    new_id: &str,
    vault_repo: &str,
    cas_store: &str,
) -> Result<ReviveSummary, String> {
    if !pure_spec::experiment::is_valid_experiment_id(new_id) {
        return Err(format!("invalid --as experiment id `{new_id}`"));
    }
    if tombstones
        .entries
        .iter()
        .any(|e| e.kind == TombstoneKind::Experiment && e.id == new_id)
    {
        return Err(format!(
            "cannot revive as `{new_id}`: id is locked in tombstones.toml"
        ));
    }
    let tomb = tombstones
        .entries
        .iter()
        .find(|e| e.kind == TombstoneKind::Experiment && e.id == old_id)
        .ok_or_else(|| format!("tombstone for `{old_id}` not found"))?;
    let vault_tag = tomb.vault_tag.clone();
    let year = vault_tag.split('/').nth(1).unwrap_or("2026");

    let stage_root =
        std::env::temp_dir().join(format!("pure_exp_revive_{}_{}", old_id, std::process::id()));
    let _ = std::fs::remove_dir_all(&stage_root);
    let vault_target = resolve_local_uri(vault_repo)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| vault_repo.to_string());
    let clone_ok = Command::new("git")
        .args([
            "clone",
            "--branch",
            &vault_tag,
            "--depth",
            "1",
            &vault_target,
            stage_root.to_str().unwrap_or("."),
        ])
        .status()
        .is_ok_and(|s| s.success());
    if !clone_ok {
        return Err(format!(
            "failed to checkout tag `{vault_tag}` from Archive Git repo `{vault_repo}`"
        ));
    }

    let archived_dir = stage_root.join(year).join(old_id);
    if !archived_dir.is_dir() {
        let _ = std::fs::remove_dir_all(&stage_root);
        return Err(format!(
            "archive payload `{year}/{old_id}` missing in tag `{vault_tag}`"
        ));
    }

    let new_dir = root.join("experiments").join("active").join(new_id);
    if new_dir.exists() {
        let _ = std::fs::remove_dir_all(&stage_root);
        return Err(format!(
            "target directory already exists: {}",
            new_dir.display()
        ));
    }
    std::fs::create_dir_all(&new_dir).map_err(|e| e.to_string())?;
    copy_dir_excluding(&archived_dir, &new_dir, &[])?;

    // Rewrite feature.toml id -> new_id and force state -> draft.
    let feat_path = new_dir.join("feature.toml");
    if feat_path.is_file() {
        let raw = std::fs::read_to_string(&feat_path).map_err(|e| e.to_string())?;
        if let Ok(mut feat) = toml::from_str::<FeatureManifest>(&raw) {
            feat.feature.id = new_id.to_string();
            feat.feature.state = pure_spec::experiment::FeatureState::Draft;
            std::fs::write(
                &feat_path,
                toml::to_string_pretty(&feat).unwrap_or_default(),
            )
            .map_err(|e| e.to_string())?;
        }
    }

    // Restore exclusive assets from CAS and verify SHA-256 integrity.
    let mut restored_assets = 0usize;
    let cas_file = archived_dir.join("assets_cas.toml");
    if cas_file.is_file() {
        let cas_root = resolve_local_uri(cas_store)?;
        let raw = std::fs::read_to_string(&cas_file).map_err(|e| e.to_string())?;
        let cas: AssetsCasManifest = toml::from_str(&raw).map_err(|e| e.to_string())?;
        for entry in cas.entries {
            let blob_path = cas_root
                .join("blobs")
                .join("sha256")
                .join(&entry.sha256[..2])
                .join(&entry.sha256);
            let bytes = std::fs::read(&blob_path)
                .map_err(|e| format!("missing CAS blob {}: {e}", entry.sha256))?;
            let actual = sha256_hex(&bytes);
            if actual != entry.sha256 {
                return Err(format!(
                    "CAS integrity mismatch for `{}`: expected {}, got {actual}",
                    entry.relative_path, entry.sha256
                ));
            }
            let out_path = new_dir.join("assets").join(&entry.relative_path);
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&out_path, &bytes).map_err(|e| e.to_string())?;
            restored_assets += 1;
        }
    }

    // Compute contract & event drift report comparing archived fingerprint to current catalog.
    let mut drift_lines = Vec::new();
    let fp_path = archived_dir.join("contract_fingerprint.json");
    if fp_path.is_file() {
        let raw = std::fs::read_to_string(&fp_path).map_err(|e| e.to_string())?;
        if let Ok(fp) = serde_json::from_str::<ContractFingerprint>(&raw) {
            if let Some(slot_id) = &fp.slot_id {
                let current_hash = compute_slot_contract_hash(catalog, slot_id);
                if current_hash != fp.slot_contract_hash {
                    drift_lines.push(format!(
                        "- SLOT DRIFT `{slot_id}`: archived={:?}, current={current_hash:?}",
                        fp.slot_contract_hash
                    ));
                }
            }
            for (ev_name, old_val) in &fp.events {
                let cur_val = catalog
                    .events
                    .get(ev_name)
                    .map(|s| serde_json::to_value(s).unwrap_or(json!({})));
                if cur_val != *old_val {
                    drift_lines.push(format!(
                        "- EVENT DRIFT `{ev_name}`: schema changed or event removed"
                    ));
                }
            }
        }
    }

    let diff_path = new_dir.join("revive_diff.md");
    let diff_text = if drift_lines.is_empty() {
        format!("# Revive Diff: `{old_id}` -> `{new_id}`\n\nNo contract drift detected.\n")
    } else {
        format!(
            "# Revive Diff: `{old_id}` -> `{new_id}`\n\n{}\n",
            drift_lines.join("\n")
        )
    };
    std::fs::write(&diff_path, &diff_text).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&stage_root);

    Ok(ReviveSummary {
        old_id: old_id.to_string(),
        new_id: new_id.to_string(),
        vault_tag,
        restored_assets,
        contract_drift_count: drift_lines.len(),
        diff_report_path: diff_path.display().to_string(),
    })
}

fn resolve_local_uri(uri: &str) -> Result<PathBuf, String> {
    if let Some(rest) = uri.strip_prefix("file://") {
        return Ok(PathBuf::from(rest));
    }
    if uri.contains("://") {
        return Err("only file:// and local filesystem paths are supported offline".into());
    }
    Ok(PathBuf::from(uri))
}

fn git_in(dir: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|e| format!("failed to run git {args:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

fn walk_all_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk_all_files(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn copy_dir_excluding(src: &Path, dst: &Path, exclude: &[&str]) -> Result<(), String> {
    let entries = std::fs::read_dir(src).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if exclude.iter().any(|ex| *ex == name_s) {
            continue;
        }
        let sp = entry.path();
        let dp = dst.join(&name);
        if sp.is_dir() {
            std::fs::create_dir_all(&dp).map_err(|e| e.to_string())?;
            copy_dir_excluding(&sp, &dp, &[])?;
        } else {
            std::fs::copy(&sp, &dp).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
