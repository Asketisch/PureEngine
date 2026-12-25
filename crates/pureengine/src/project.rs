//! `project.toml` — the machine-readable description of a PureEngine project.
//!
//! Everything an agent needs to run, check and extend a project lives in this one file.
//! Unknown fields are rejected so typos surface immediately instead of being ignored.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use pure_spec::json;

/// Resolve a script under the project root, rejecting absolute paths and symlink escapes.
pub fn resolve_script_path(
    root: &Path,
    relative: &Path,
) -> Result<PathBuf, pure_spec::EngineError> {
    if !relative.is_relative()
        || relative
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(pure_spec::EngineError::param_error(
            "path",
            "script paths must stay inside the project directory",
            None,
        ));
    }
    let root =
        std::fs::canonicalize(root).map_err(|e| pure_spec::EngineError::io(root.display(), &e))?;
    let candidate = root.join(relative);
    let resolved = std::fs::canonicalize(&candidate)
        .map_err(|e| pure_spec::EngineError::io(candidate.display(), &e))?;
    if !resolved.starts_with(&root) {
        return Err(pure_spec::EngineError::param_error(
            "path",
            "script path resolves outside the project directory",
            None,
        ));
    }
    Ok(resolved)
}

/// Which rendering setup the project is primarily written for. Both are always available;
/// the value drives templates, the default camera and `pure init`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
pub enum Dimension {
    #[serde(rename = "2d")]
    #[default]
    D2,
    #[serde(rename = "3d")]
    D3,
}

impl Dimension {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::D2 => "2d",
            Self::D3 => "3d",
        }
    }
}

/// Script languages PureEngine can host.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Lua,
    Js,
    Ts,
}

impl Language {
    /// Detect the language from a file extension.
    pub fn from_path(path: &Path) -> Option<Self> {
        match path
            .extension()
            .and_then(|e| e.to_str())?
            .to_ascii_lowercase()
            .as_str()
        {
            "lua" => Some(Self::Lua),
            "js" | "mjs" | "cjs" => Some(Self::Js),
            "ts" | "mts" | "cts" => Some(Self::Ts),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lua => "lua",
            Self::Js => "js",
            Self::Ts => "ts",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectInfo {
    pub name: String,
    /// Main script, relative to the project directory (`.lua`, `.js` or `.ts`).
    pub entry: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub dimension: Dimension,
    /// Optional PureEngine version requirement (e.g. `0.1`, `>=0.1.0`, `^0.1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_version: Option<String>,
    /// Optional `project.toml` schema version (current version is `1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
}

fn default_version() -> String {
    "0.1.0".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowConfig {
    pub title: Option<String>,
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    #[serde(default = "default_true")]
    pub resizable: bool,
    #[serde(default = "default_true")]
    pub vsync: bool,
    #[serde(default)]
    pub transparent: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: None,
            width: default_width(),
            height: default_height(),
            resizable: true,
            vsync: true,
            transparent: false,
        }
    }
}

fn default_width() -> u32 {
    1280
}

fn default_height() -> u32 {
    720
}

fn default_true() -> bool {
    true
}

/// Permission tags a script may hold (ADR-0007 §4/§7). Six effective tags plus the
/// reserved `net`/`process` (no capability uses them in v1; `pure check` warns).
pub mod permission {
    pub const FS_READ: &str = "fs.read";
    pub const FS_WRITE: &str = "fs.write";
    pub const ENGINE_CONTROL: &str = "engine.control";
    pub const WORLD_ADMIN: &str = "world.admin";
    pub const INPUT_INJECT: &str = "input.inject";
    pub const AUDIO_WRITE: &str = "audio.write";
    pub const NET: &str = "net";
    pub const PROCESS: &str = "process";

    /// Effective v1 tags; `"*"` snapshots exactly this frozen set (ADR-0007 §6).
    pub const EFFECTIVE: [&str; 6] = [
        FS_READ,
        FS_WRITE,
        ENGINE_CONTROL,
        WORLD_ADMIN,
        INPUT_INJECT,
        AUDIO_WRITE,
    ];
    pub const RESERVED: [&str; 2] = [NET, PROCESS];
    pub const ALL: [&str; 8] = [
        FS_READ,
        FS_WRITE,
        ENGINE_CONTROL,
        WORLD_ADMIN,
        INPUT_INJECT,
        AUDIO_WRITE,
        NET,
        PROCESS,
    ];
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    /// Default bucket: tags for scripts without their own bucket.
    #[serde(default)]
    pub grants: Vec<String>,
    /// Per-script buckets keyed by script id (project-relative, `/` separators).
    /// A matching bucket *replaces* the default bucket for that script.
    #[serde(default)]
    pub scripts: std::collections::BTreeMap<String, ScriptGrants>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptGrants {
    #[serde(default)]
    pub grants: Vec<String>,
}

fn bucket_grants(grants: &[String], tag: &str) -> bool {
    grants
        .iter()
        .any(|g| g == tag || (g == "*" && permission::EFFECTIVE.contains(&tag)))
}

impl Permissions {
    pub fn grants(&self, tag: &str) -> bool {
        bucket_grants(&self.grants, tag)
    }

    /// Grants for `script_id` (by bucket when present, else the default bucket).
    pub fn grants_for(&self, script_id: &str, tag: &str) -> bool {
        match self.scripts.get(script_id) {
            Some(bucket) => bucket_grants(&bucket.grants, tag),
            None => self.grants(tag),
        }
    }

    /// Unknown tags across all buckets, for `pure check` (deduped by caller context).
    pub fn unknown_grants(&self) -> Vec<&str> {
        let mut out: Vec<&str> = self
            .grants
            .iter()
            .map(String::as_str)
            .filter(|g| *g != "*" && !permission::ALL.contains(g))
            .collect();
        for bucket in self.scripts.values() {
            out.extend(
                bucket
                    .grants
                    .iter()
                    .map(String::as_str)
                    .filter(|g| *g != "*" && !permission::ALL.contains(g)),
            );
        }
        out
    }
}

/// `[limits]` session quotas (ADR-0006 §3, ADR-0009). Zero in any field is rejected.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default = "default_max_entities")]
    pub max_entities: u64,
    #[serde(default = "default_max_runtime_assets")]
    pub max_runtime_assets: u64,
    #[serde(default = "default_max_runtime_asset_bytes")]
    pub max_runtime_asset_bytes: u64,
    #[serde(default = "default_max_checkpoint_slots")]
    pub max_checkpoint_slots: usize,
    #[serde(default = "default_max_checkpoint_bytes")]
    pub max_checkpoint_bytes: u64,
    #[serde(default = "default_max_data_store_bytes")]
    pub max_data_store_bytes: u64,
    #[serde(default = "default_max_replay_journal_events")]
    pub max_replay_journal_events: usize,
}
const fn default_max_entities() -> u64 {
    10_000
}
const fn default_max_runtime_assets() -> u64 {
    1_024
}
const fn default_max_runtime_asset_bytes() -> u64 {
    256 * 1024 * 1024
}
const fn default_max_checkpoint_slots() -> usize {
    16
}
const fn default_max_checkpoint_bytes() -> u64 {
    64 * 1024 * 1024
}
const fn default_max_data_store_bytes() -> u64 {
    16 * 1024 * 1024
}
const fn default_max_replay_journal_events() -> usize {
    100_000
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entities: default_max_entities(),
            max_runtime_assets: default_max_runtime_assets(),
            max_runtime_asset_bytes: default_max_runtime_asset_bytes(),
            max_checkpoint_slots: default_max_checkpoint_slots(),
            max_checkpoint_bytes: default_max_checkpoint_bytes(),
            max_data_store_bytes: default_max_data_store_bytes(),
            max_replay_journal_events: default_max_replay_journal_events(),
        }
    }
}
impl Limits {
    pub fn validate(&self) -> Vec<(&'static str, &'static str)> {
        let mut errors = Vec::new();
        for (field, value) in [
            ("max_entities", self.max_entities),
            ("max_runtime_assets", self.max_runtime_assets),
            ("max_runtime_asset_bytes", self.max_runtime_asset_bytes),
            ("max_checkpoint_slots", self.max_checkpoint_slots as u64),
            ("max_checkpoint_bytes", self.max_checkpoint_bytes),
            ("max_data_store_bytes", self.max_data_store_bytes),
            (
                "max_replay_journal_events",
                self.max_replay_journal_events as u64,
            ),
        ] {
            if value == 0 {
                errors.push((
                    field,
                    "must be positive (or omit the field for the default)",
                ));
            }
        }
        errors
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptsConfig {
    /// Extra scripts loaded after `project.entry`. Each gets its own isolated VM.
    #[serde(default)]
    pub entries: Vec<String>,
    /// Milliseconds a single script callback may run before it is interrupted.
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Memory budget per script VM, in MiB.
    #[serde(default = "default_memory_mb")]
    pub memory_mb: u64,
    /// Reload scripts when their files change.
    #[serde(default = "default_true")]
    pub watch: bool,
    /// How many script errors to keep in `script.errors`.
    #[serde(default = "default_max_errors")]
    pub max_errors: usize,
    #[serde(default)]
    pub clean_on_reload: bool,
}

impl Default for ScriptsConfig {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            timeout_ms: default_timeout_ms(),
            memory_mb: default_memory_mb(),
            watch: true,
            max_errors: default_max_errors(),
            clean_on_reload: false,
        }
    }
}

fn default_timeout_ms() -> u64 {
    1000
}

fn default_memory_mb() -> u64 {
    64
}

fn default_max_errors() -> usize {
    50
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeConfig {
    /// Upper bound for a frame's delta, in seconds (spikes are clamped).
    #[serde(default = "default_max_delta")]
    pub max_delta: f64,
    /// Fixed-timestep length, in seconds.
    #[serde(default = "default_fixed_delta")]
    pub fixed_delta: f64,
    /// Multiplier applied to game time.
    #[serde(default = "default_time_scale")]
    pub time_scale: f64,
}

impl Default for TimeConfig {
    fn default() -> Self {
        Self {
            max_delta: default_max_delta(),
            fixed_delta: default_fixed_delta(),
            time_scale: default_time_scale(),
        }
    }
}

impl TimeConfig {
    /// Validate values before passing them to Bevy's time resources.
    pub fn validate(&self) -> Vec<(&'static str, &'static str)> {
        let mut errors = Vec::new();
        for (field, value) in [
            ("max_delta", self.max_delta),
            ("fixed_delta", self.fixed_delta),
        ] {
            if std::time::Duration::try_from_secs_f64(value).map_or(true, |v| v.is_zero()) {
                errors.push((
                    field,
                    "must be positive, finite, and representable as a nonzero duration",
                ));
            }
        }
        if !self.time_scale.is_finite()
            || self.time_scale < 0.0
            || !(self.time_scale as f32).is_finite()
        {
            errors.push((
                "time_scale",
                "must be nonnegative, finite, and representable as f32",
            ));
        }
        errors
    }
}

fn default_max_delta() -> f64 {
    0.25
}

fn default_fixed_delta() -> f64 {
    1.0 / 60.0
}

fn default_time_scale() -> f64 {
    1.0
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum MsaaSetting {
    #[default]
    Off,
    Sample2,
    Sample4,
    Sample8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderConfig {
    #[serde(default)]
    pub msaa: MsaaSetting,
    /// `"low"` or `"high"` power preference for the GPU adapter.
    #[serde(default = "default_power_preference")]
    pub power_preference: String,
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            msaa: MsaaSetting::Off,
            power_preference: default_power_preference(),
        }
    }
}

fn default_power_preference() -> String {
    "high".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub project: ProjectInfo,
    #[serde(default)]
    pub window: WindowConfig,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub scripts: ScriptsConfig,
    #[serde(default)]
    pub time: TimeConfig,
    #[serde(default)]
    pub render: RenderConfig,
    #[serde(default)]
    pub limits: Limits,
}

/// A project loaded from disk together with its root directory.
#[derive(Debug, Clone)]
pub struct LoadedProject {
    pub config: Project,
    pub root: PathBuf,
}

/// Everything `pure check` (and loading) can complain about in a project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectProblem {
    /// `"error"` or `"warning"`.
    pub severity: &'static str,
    /// Where the problem is, e.g. `project.toml` or a script path.
    pub path: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl ProjectProblem {
    pub fn error(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: "error",
            path: path.into(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn warning(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: "warning",
            path: path.into(),
            message: message.into(),
            hint: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn to_value(&self) -> pure_spec::Value {
        json!(self)
    }
}

impl Project {
    /// Parse and validate `project.toml`.
    pub fn parse(text: &str) -> Result<Project, ProjectProblem> {
        let config: Project = toml::from_str(text).map_err(|err| {
            let mut problem = ProjectProblem::error("project.toml", format!("invalid TOML: {err}"));
            if let Some(range) = err.span() {
                let offset = range.start.min(text.len());
                let line = text[..offset].matches('\n').count() + 1;
                problem =
                    problem.with_hint(format!("the problem starts on line {line} of project.toml"));
            }
            problem
        })?;
        Ok(config)
    }

    /// Load `project.toml` from `root`, or explain what is wrong.
    pub fn load(root: &Path) -> Result<LoadedProject, ProjectProblem> {
        let path = root.join("project.toml");
        let text = std::fs::read_to_string(&path).map_err(|err| {
            ProjectProblem::error(
                path.display().to_string(),
                format!("cannot read project.toml: {err}"),
            )
            .with_hint("run `pure init <name>` to create a project here")
        })?;
        let config = Self::parse(&text)?;
        Ok(LoadedProject {
            config,
            root: root.to_path_buf(),
        })
    }

    /// Every script entry (main entry first), relative to the project root.
    pub fn script_entries(&self) -> Vec<PathBuf> {
        let mut entries = vec![PathBuf::from(&self.project.entry)];
        entries.extend(self.scripts.entries.iter().map(PathBuf::from));
        entries
    }

    /// Static checks that need the files on disk: existence, language, permission tags.
    pub fn check(&self, root: &Path) -> Vec<ProjectProblem> {
        let mut problems = Vec::new();
        if let Some(sv) = self.project.schema_version
            && sv != 1
        {
            problems.push(
                ProjectProblem::warning(
                    "project.toml",
                    format!(
                        "unsupported [project] schema_version `{sv}` (this engine expects `1`)"
                    ),
                )
                .with_hint("update `schema_version = 1` or upgrade PureEngine"),
            );
        }
        if let Some(req) = self.project.engine_version.as_deref()
            && !engine_version_matches(req, crate::engine::ENGINE_VERSION)
        {
            problems.push(
                ProjectProblem::warning(
                    "project.toml",
                    format!(
                        "project requires engine_version `{req}`, but current PureEngine is `{}`",
                        crate::engine::ENGINE_VERSION
                    ),
                )
                .with_hint("align `[project] engine_version` or run with a matching engine build"),
            );
        }
        for (field, message) in self.time.validate() {
            problems.push(ProjectProblem::error(
                "project.toml",
                format!("invalid [time] {field}: {message}"),
            ));
        }
        for (field, message) in self.limits.validate() {
            problems.push(ProjectProblem::error(
                "project.toml",
                format!("invalid [limits] {field}: {message}"),
            ));
        }
        if self.permissions.grants.iter().any(|g| g == "*")
            || self
                .permissions
                .scripts
                .values()
                .any(|b| b.grants.iter().any(|g| g == "*"))
        {
            problems.push(
                ProjectProblem::warning(
                    "project.toml",
                    "wildcard grant expands to the six effective v1 tags",
                )
                .with_hint("prefer explicit tags so a future tag is not granted silently"),
            );
        }
        for grant in self.permissions.unknown_grants() {
            problems.push(
                ProjectProblem::warning(
                    "project.toml",
                    format!("unknown permission tag `{grant}` in `[permissions] grants`"),
                )
                .with_hint(format!("valid tags: {}", permission::ALL.join(", "))),
            );
        }
        for entry in self.script_entries() {
            let path = root.join(&entry);
            if !path.is_file() {
                problems.push(ProjectProblem::error(
                    entry.display().to_string(),
                    format!("script `{}` does not exist", entry.display()),
                ));
                continue;
            }
            if Language::from_path(&entry).is_none() {
                problems.push(
                    ProjectProblem::error(
                        entry.display().to_string(),
                        format!("script `{}` has an unsupported extension", entry.display()),
                    )
                    .with_hint("use .lua, .js or .ts"),
                );
            }
            if !entry.is_relative() {
                problems.push(ProjectProblem::error(
                    entry.display().to_string(),
                    "script paths must be relative to the project directory",
                ));
            }
        }
        problems
    }
}

/// The canonical `project.toml` written by `pure init`.
pub fn manifest_template(name: &str, entry: &str, dimension: Dimension) -> String {
    format!(
        "[project]\nname = \"{name}\"\nversion = \"0.1.0\"\ndescription = \"\"\nentry = \"{entry}\"\ndimension = \"{dim}\"\n\n\
         [window]\ntitle = \"{name}\"\nwidth = 1280\nheight = 720\nresizable = true\nvsync = true\n\n\
         [permissions]\n# Tags granted to scripts. Untagged capabilities are always allowed.\n\
         # Available: fs.read, fs.write, engine.control, world.admin, input.inject, audio.write\ngrants = []\n\n\
         [scripts]\n# Extra scripts, each in its own isolated VM.\nentries = []\n\
         # Milliseconds a single callback may run before it is interrupted.\ntimeout_ms = 1000\n\
         # Memory budget per script VM, in MiB.\nmemory_mb = 64\n\
         # Reload scripts when their files change.\nwatch = true\n\n\
         [time]\n# Upper bound for a frame's delta, in seconds.\nmax_delta = 0.25\n\
         # Fixed-timestep length, in seconds.\nfixed_delta = 0.016666666666666666\n\
         # Multiplier applied to game time.\ntime_scale = 1.0\n\n\
         [render]\n# off | sample2 | sample4 | sample8\nmsaa = \"off\"\n\
         # low | high\npower_preference = \"high\"\n",
        dim = dimension.as_str(),
    )
}

fn parse_ver_parts(raw: &str) -> Option<(u64, u64, u64, usize)> {
    let clean = raw.trim().split('-').next().unwrap_or(raw.trim());
    let parts: Vec<&str> = clean.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let maj = parts[0].parse::<u64>().ok()?;
    let min = parts
        .get(1)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let pat = parts
        .get(2)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    Some((maj, min, pat, parts.len()))
}

/// Lightweight semver compatibility check supporting `X`, `X.Y`, `X.Y.Z`, `^X.Y.Z`, `>=X.Y.Z`, `=X.Y.Z`.
pub fn engine_version_matches(requirement: &str, current: &str) -> bool {
    let req = requirement.trim();
    if req.is_empty() || req == "*" {
        return true;
    }
    let Some((cmaj, cmin, cpat, _)) = parse_ver_parts(current) else {
        return false;
    };
    let cur = (cmaj, cmin, cpat);
    if let Some(rest) = req.strip_prefix(">=") {
        return parse_ver_parts(rest).is_some_and(|(a, b, c, _)| cur >= (a, b, c));
    }
    if let Some(rest) = req.strip_prefix('^') {
        let Some((rmaj, rmin, rpat, _)) = parse_ver_parts(rest) else {
            return false;
        };
        if rmaj > 0 {
            return cmaj == rmaj && cur >= (rmaj, rmin, rpat);
        }
        return cmaj == 0 && cmin == rmin && cpat >= rpat;
    }
    let exact = req.strip_prefix('=').unwrap_or(req);
    let Some((rmaj, rmin, rpat, n)) = parse_ver_parts(exact) else {
        return false;
    };
    match n {
        1 => cmaj == rmaj,
        2 => cmaj == rmaj && cmin == rmin,
        _ => cur == (rmaj, rmin, rpat),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_manifest_uses_defaults() {
        let project =
            Project::parse("[project]\nname = \"demo\"\nentry = \"scripts/main.lua\"").unwrap();
        assert_eq!(project.window.width, 1280);
        assert!(project.permissions.grants.is_empty());
        assert_eq!(
            project.script_entries(),
            vec![PathBuf::from("scripts/main.lua")]
        );
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let err = Project::parse("[project]\nname = \"demo\"\nentry = \"x.lua\"\nwindwo = 1")
            .unwrap_err();
        assert!(err.message.contains("invalid TOML"), "{err:?}");
    }

    #[test]
    fn template_round_trips() {
        let text = manifest_template("demo", "scripts/main.ts", Dimension::D3);
        let project = Project::parse(&text).unwrap();
        assert_eq!(project.project.dimension, Dimension::D3);
        assert_eq!(project.window.title.as_deref(), Some("demo"));
    }

    #[test]
    fn language_detection_and_permissions() {
        assert_eq!(Language::from_path(Path::new("a/b.TS")), Some(Language::Ts));
        assert_eq!(Language::from_path(Path::new("a/b.txt")), None);
        let permissions = Permissions {
            grants: vec!["*".into()],
            ..Default::default()
        };
        assert!(permissions.grants(permission::FS_READ));
        assert!(
            !permissions.grants(permission::NET),
            "reserved tags are not in the * snapshot"
        );
        assert_eq!(Permissions::default().unknown_grants(), Vec::<&str>::new());
    }

    #[test]
    fn engine_and_schema_version_checks_warn_on_mismatch() {
        assert!(engine_version_matches("0.1", "0.1.0"));
        assert!(engine_version_matches("^0.1.0", "0.1.5"));
        assert!(!engine_version_matches("^0.2.0", "0.1.0"));
        assert!(engine_version_matches(">=0.1.0", "0.2.0"));
        assert!(!engine_version_matches(">=0.2.0", "0.1.9"));

        let root = std::env::temp_dir().join(format!("pure-ver-check-{}", std::process::id()));
        let _ = std::fs::create_dir_all(root.join("scripts"));
        let _ = std::fs::write(root.join("scripts/main.lua"), "");
        let proj = Project::parse(
            "[project]\nname = \"v\"\nentry = \"scripts/main.lua\"\nengine_version = \"^9.0.0\"\nschema_version = 2\n",
        )
        .unwrap();
        let problems = proj.check(&root);
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            problems
                .iter()
                .any(|p| p.message.contains("schema_version")),
            "{problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|p| p.message.contains("engine_version")),
            "{problems:?}"
        );
    }
}
