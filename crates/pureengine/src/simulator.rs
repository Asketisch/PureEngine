//! Cocos-style simulator runtime: overlay HUD, script error banner, hotkeys, and Relaunch.
//!
//! Only enabled when [`EngineConfig::simulator`](crate::engine::EngineConfig::simulator) is
//! `true`. All overlay entities are marked [`EngineOwned`] so `world.query`, `scene.snapshot`,
//! `collision.*`, and `world.clear` ignore them completely.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use bevy::{
    ecs::hierarchy::ChildOf,
    input::{ButtonInput, keyboard::KeyCode},
    prelude::*,
    text::FontSize,
    ui::{
        BackgroundColor, BorderColor, Display, FlexDirection, Node, PositionType, UiRect,
        UiTargetCamera, Val, ZIndex,
    },
    window::{PrimaryWindow, Window, WindowResolution},
};

use crate::{
    ctx::EngineCtx,
    engine::{EngineConfig, EngineOwned, Mode},
    log_buffer::LogLevel,
    rpc,
};

/// Built-in resolution presets cycled by `F8` (in addition to the project's manifest size).
pub const RESOLUTION_PRESETS: &[(u32, u32)] = &[(1280, 720), (800, 600), (390, 844)];

const MANIFEST_POLL_INTERVAL: Duration = Duration::from_millis(350);
const NOTICE_LIFETIME_FRAMES: u64 = 180;
const MAX_BANNER_ERRORS: usize = 3;

#[derive(Component)]
struct SimHudRoot;

#[derive(Component)]
struct SimHudText;

#[derive(Component)]
struct SimErrorRoot;

#[derive(Component)]
struct SimErrorText;

/// Runtime state of the simulator overlay and manifest watcher.
#[derive(Resource, Debug, Clone)]
pub struct SimulatorState {
    pub show_hud: bool,
    pub show_errors: bool,
    pub reload_count: u64,
    pub last_reload_frame: u64,
    pub relaunch_requested: bool,
    pub auto_relaunch_on_manifest_change: bool,
    pub base_title: String,
    pub project_size: (u32, u32),
    pub window_size_override: Option<(u32, u32)>,
    pending_resize: Option<(u32, u32)>,
    preset_index: usize,
    pub manifest_path: Option<PathBuf>,
    manifest_snapshot: Option<String>,
    last_manifest_poll: Instant,
    last_notice: Option<(String, u64)>,
    last_error_signature: Option<String>,
    hud_root: Option<Entity>,
    hud_text: Option<Entity>,
    error_root: Option<Entity>,
    error_text: Option<Entity>,
}

impl SimulatorState {
    pub fn new(config: &EngineConfig) -> Self {
        let manifest_path = config.project.as_ref().map(|p| p.root.join("project.toml"));
        let manifest_snapshot = manifest_path
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok());
        let project_size = (config.width, config.height);
        Self {
            show_hud: config.sim_hud,
            show_errors: false,
            reload_count: 0,
            last_reload_frame: 0,
            relaunch_requested: false,
            auto_relaunch_on_manifest_change: config.auto_relaunch_on_manifest_change,
            base_title: config.title.clone(),
            project_size,
            window_size_override: config.window_size_override,
            pending_resize: None,
            preset_index: 0,
            manifest_path,
            manifest_snapshot,
            last_manifest_poll: Instant::now(),
            last_notice: None,
            last_error_signature: None,
            hud_root: None,
            hud_text: None,
            error_root: None,
            error_text: None,
        }
    }

    pub fn format_title(base_title: &str, width: u32, height: u32) -> String {
        format!("[SIM] {base_title} ({width}x{height})")
    }

    pub fn note_reload(&mut self, frame: u64, count: usize) {
        self.reload_count = self.reload_count.saturating_add(count as u64);
        self.last_reload_frame = frame;
        self.set_notice(format!("reloaded {count} script(s)"), frame);
    }

    pub fn set_notice(&mut self, message: impl Into<String>, frame: u64) {
        self.last_notice = Some((message.into(), frame));
    }

    pub fn request_relaunch(&mut self, reason: impl Into<String>, frame: u64) {
        let reason = reason.into();
        self.relaunch_requested = true;
        self.set_notice(format!("relaunching: {reason}"), frame);
    }

    /// Cycle through `[project_size, ...RESOLUTION_PRESETS]` without duplicates.
    pub fn cycle_window_size(&mut self, frame: u64) -> (u32, u32) {
        let mut sizes = vec![self.project_size];
        for &preset in RESOLUTION_PRESETS {
            if !sizes.contains(&preset) {
                sizes.push(preset);
            }
        }
        self.preset_index = (self.preset_index + 1) % sizes.len();
        let next = sizes[self.preset_index];
        self.window_size_override = Some(next);
        self.pending_resize = Some(next);
        self.set_notice(format!("size {}x{}", next.0, next.1), frame);
        next
    }

    /// Poll `project.toml` for on-disk changes. Returns `true` if a relaunch was requested.
    pub fn poll_manifest_change(&mut self, frame: u64, force: bool) -> bool {
        if self.relaunch_requested {
            return true;
        }
        if !force && self.last_manifest_poll.elapsed() < MANIFEST_POLL_INTERVAL {
            return false;
        }
        self.last_manifest_poll = Instant::now();
        let Some(path) = self.manifest_path.as_deref() else {
            return false;
        };
        let Ok(current) = std::fs::read_to_string(path) else {
            // Transient save errors (editor atomic replace) are ignored until readable again.
            return false;
        };
        let changed = match &self.manifest_snapshot {
            Some(prev) => prev != &current,
            None => false,
        };
        self.manifest_snapshot = Some(current);
        if !changed {
            return false;
        }
        if self.auto_relaunch_on_manifest_change {
            self.request_relaunch("project.toml changed", frame);
            true
        } else {
            self.set_notice("project.toml changed (Shift+F5 to relaunch)", frame);
            false
        }
    }

    fn active_notice(&self, frame: u64) -> Option<&str> {
        self.last_notice
            .as_ref()
            .filter(|(_, at)| frame.saturating_sub(*at) <= NOTICE_LIFETIME_FRAMES)
            .map(|(msg, _)| msg.as_str())
    }
}

/// Spawn the HUD and error banner UI entities, all tagged with [`EngineOwned`].
pub(crate) fn spawn_overlay(world: &mut World) {
    let Some(initial_hud) = world.get_resource::<SimulatorState>().map(|s| s.show_hud) else {
        return;
    };
    let hud_root = world
        .spawn((
            EngineOwned,
            SimHudRoot,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(8.0),
                right: Val::Px(8.0),
                bottom: Val::Px(8.0),
                padding: UiRect::axes(Val::Px(10.0), Val::Px(5.0)),
                display: if initial_hud {
                    Display::Flex
                } else {
                    Display::None
                },
                ..default()
            },
            BackgroundColor(Color::srgba(0.06, 0.08, 0.12, 0.78)),
            BorderColor::all(Color::srgba(0.35, 0.45, 0.62, 0.55)),
            ZIndex(999),
        ))
        .id();
    let hud_text = world
        .spawn((
            EngineOwned,
            SimHudText,
            Text::new("SIM"),
            TextFont {
                font_size: FontSize::Px(13.0),
                ..default()
            },
            TextColor(Color::srgba(0.92, 0.95, 1.0, 0.95)),
            ChildOf(hud_root),
        ))
        .id();

    let error_root = world
        .spawn((
            EngineOwned,
            SimErrorRoot,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(8.0),
                right: Val::Px(8.0),
                top: Val::Px(8.0),
                padding: UiRect::axes(Val::Px(12.0), Val::Px(8.0)),
                flex_direction: FlexDirection::Column,
                display: Display::None,
                ..default()
            },
            BackgroundColor(Color::srgba(0.45, 0.07, 0.08, 0.92)),
            BorderColor::all(Color::srgba(0.95, 0.35, 0.35, 0.9)),
            ZIndex(1000),
        ))
        .id();
    let error_text = world
        .spawn((
            EngineOwned,
            SimErrorText,
            Text::new(""),
            TextFont {
                font_size: FontSize::Px(14.0),
                ..default()
            },
            TextColor(Color::srgba(1.0, 0.94, 0.94, 1.0)),
            ChildOf(error_root),
        ))
        .id();

    if let Some(mut sim) = world.get_resource_mut::<SimulatorState>() {
        sim.hud_root = Some(hud_root);
        sim.hud_text = Some(hud_text);
        sim.error_root = Some(error_root);
        sim.error_text = Some(error_text);
    }
}

/// Phase-1 hook: handle simulator hotkeys and poll `project.toml` for changes.
pub(crate) fn handle_input_and_manifest(ctx: &mut EngineCtx) {
    let Some(mut sim) = ctx.world().remove_resource::<SimulatorState>() else {
        return;
    };
    let frame = ctx.session().frame;
    let mode = ctx.session().mode;

    if sim.poll_manifest_change(frame, false) {
        ctx.log(
            LogLevel::Info,
            "project.toml changed; requesting simulator relaunch",
        );
        ctx.session().actions.quit = Some(0);
    }

    if mode == Mode::Windowed {
        let mut trigger_reload = false;
        let mut trigger_relaunch = false;
        let mut toggle_pause = false;
        let mut step_once = false;
        let mut quick_checkpoint = false;
        let mut dump_incident = false;
        let mut take_shot = false;
        let mut resized: Option<(u32, u32)> = None;

        if let Some(keys) = ctx.world().get_resource::<ButtonInput<KeyCode>>() {
            let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
            if keys.just_pressed(KeyCode::F3) {
                sim.show_hud = !sim.show_hud;
            }
            if keys.just_pressed(KeyCode::F5) {
                if shift {
                    trigger_relaunch = true;
                } else {
                    trigger_reload = true;
                }
            }
            if keys.just_pressed(KeyCode::F6) {
                toggle_pause = true;
            }
            if keys.just_pressed(KeyCode::F7) {
                step_once = true;
            }
            if keys.just_pressed(KeyCode::F8) {
                resized = Some(sim.cycle_window_size(frame));
            }
            if keys.just_pressed(KeyCode::F9) {
                sim.show_errors = !sim.show_errors;
            }
            if keys.just_pressed(KeyCode::F10) {
                quick_checkpoint = true;
            }
            if keys.just_pressed(KeyCode::F11) {
                dump_incident = true;
            }
            if keys.just_pressed(KeyCode::F12) {
                take_shot = true;
            }
        }

        if trigger_relaunch {
            sim.request_relaunch("Shift+F5", frame);
            ctx.session().actions.quit = Some(0);
        }
        if trigger_reload {
            ctx.session().actions.reload = true;
            sim.set_notice("reloading...", frame);
        }
        if toggle_pause {
            let next_paused = !ctx.session().paused;
            ctx.session().actions.paused = Some(next_paused);
            sim.set_notice(if next_paused { "paused" } else { "resumed" }, frame);
        }
        if step_once {
            if ctx.session().paused {
                ctx.session().actions.steps = ctx.session().actions.steps.saturating_add(1);
                sim.set_notice("step +1", frame);
            } else {
                sim.set_notice("pause first (F6) to step", frame);
            }
        }
        if let Some((w, h)) = resized {
            ctx.session().width = w;
            ctx.session().height = h;
        }
        if quick_checkpoint {
            match ctx.call_as(
                crate::ctx::Origin::Host,
                "state.checkpoint",
                pure_spec::json!({ "label": format!("sim-bookmark-{frame}"), "pinned": true }),
            ) {
                Ok(v) => {
                    let slot = v.get("slot_id").and_then(|s| s.as_str()).unwrap_or("ok");
                    sim.set_notice(format!("checkpoint {slot}"), frame);
                }
                Err(err) => {
                    ctx.log(
                        LogLevel::Warn,
                        format!("simulator checkpoint failed: {err}"),
                    );
                    sim.set_notice(format!("ckpt failed: {:?}", err.code), frame);
                }
            }
        }
        if dump_incident {
            match ctx.call_as(
                crate::ctx::Origin::Host,
                "replay.dump_incident",
                pure_spec::json!({
                    "single_file": true,
                    "reason": format!("manual F11 dump at frame {frame}"),
                }),
            ) {
                Ok(v) => {
                    let p = v.get("path").and_then(|s| s.as_str()).unwrap_or("saved");
                    sim.set_notice(format!("dumped {p}"), frame);
                }
                Err(err) => {
                    ctx.log(
                        LogLevel::Warn,
                        format!("simulator incident dump failed: {err}"),
                    );
                    sim.set_notice(format!("dump failed: {:?}", err.code), frame);
                }
            }
        }
        if take_shot {
            request_sim_screenshot(ctx, &mut sim, frame);
        }
    }

    ctx.world().insert_resource(sim);
}

fn request_sim_screenshot(ctx: &mut EngineCtx, sim: &mut SimulatorState, frame: u64) {
    if ctx.session().busy() {
        sim.set_notice("busy; retry F12", frame);
        return;
    }
    let root = ctx
        .session()
        .project
        .as_ref()
        .map(|p| p.root.clone())
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = root.join(".pure").join("screenshots");
    if let Err(err) = std::fs::create_dir_all(&dir) {
        sim.set_notice(format!("screenshot dir error: {err}"), frame);
        return;
    }
    let path = dir.join(format!("sim-{frame}.png"));
    match rpc::request_screenshot(ctx, &path, false) {
        Ok(()) => sim.set_notice(format!("saved sim-{frame}.png"), frame),
        Err(err) => {
            ctx.log(
                LogLevel::Warn,
                format!("simulator screenshot failed: {err}"),
            );
            sim.set_notice(format!("shot failed: {:?}", err.code), frame);
        }
    }
}

/// Phase-6 hook: sync overlay text, error banner visibility, camera target, and window resize.
pub(crate) fn sync_overlay(world: &mut World) {
    let Some(mut sim) = world.remove_resource::<SimulatorState>() else {
        return;
    };
    let Some(session) = world.get_resource::<crate::ctx::Session>() else {
        world.insert_resource(sim);
        return;
    };
    let mode = session.mode;
    let frame = session.frame;
    let sim_step = session.sim_step;
    let world_rev = session.world_rev;
    let paused = session.paused;
    let fps = session.fps;
    let world_tainted = session.world_tainted;
    let errors = session.script_errors().to_vec();

    // Auto-show banner when errors change or appear; auto-hide once cleared.
    let error_sig = if errors.is_empty() && !world_tainted {
        None
    } else {
        let mut sig = if world_tainted {
            "tainted|".to_string()
        } else {
            String::new()
        };
        for err in &errors {
            sig.push_str(&format!(
                "{}:{}:{}:{}|",
                err.script, err.event, err.message, err.count
            ));
        }
        Some(sig)
    };
    if error_sig != sim.last_error_signature {
        sim.show_errors = error_sig.is_some();
        sim.last_error_signature = error_sig;
    }

    if mode == Mode::Windowed
        && let Some((w, h)) = sim.pending_resize.take()
    {
        let title = SimulatorState::format_title(&sim.base_title, w, h);
        let mut q = world.query_filtered::<&mut Window, With<PrimaryWindow>>();
        if let Some(mut window) = q.iter_mut(world).next() {
            window.resolution = WindowResolution::new(w, h);
            window.title = title;
        }
    }

    // Bind UI roots to the first active camera if one exists.
    if mode == Mode::Windowed {
        let camera = world
            .query_filtered::<Entity, With<Camera>>()
            .iter(world)
            .next();
        for root in [sim.hud_root, sim.error_root].into_iter().flatten() {
            if let Some(cam) = camera {
                let needs_update = world
                    .get::<UiTargetCamera>(root)
                    .is_none_or(|t| t.entity() != cam);
                if needs_update && let Ok(mut e) = world.get_entity_mut(root) {
                    e.insert(UiTargetCamera(cam));
                }
            }
        }
    }

    if let Some(hud_root) = sim.hud_root
        && let Some(mut node) = world.get_mut::<Node>(hud_root)
    {
        node.display = if sim.show_hud {
            Display::Flex
        } else {
            Display::None
        };
    }
    if let Some(hud_text) = sim.hud_text
        && let Some(mut text) = world.get_mut::<Text>(hud_text)
    {
        let run_state = if paused { "PAUSED" } else { "RUN" };
        let notice = sim
            .active_notice(frame)
            .map(|n| format!(" | {n}"))
            .unwrap_or_default();
        text.0 = format!(
            "FPS {fps:.0} | f {frame} | sim {sim_step} | rev {world_rev} | {run_state} | reloads {}{notice} | F3 HUD · F5 Reload · Shift+F5 Relaunch · F6 Pause · F7 Step · F8 Size · F9 Err · F10 Ckpt · F11 Dump · F12 Shot",
            sim.reload_count
        );
    }

    let show_error_banner = sim.show_errors && (!errors.is_empty() || world_tainted);
    if let Some(error_root) = sim.error_root
        && let Some(mut node) = world.get_mut::<Node>(error_root)
    {
        node.display = if show_error_banner {
            Display::Flex
        } else {
            Display::None
        };
    }
    if let Some(error_text) = sim.error_text
        && let Some(mut text) = world.get_mut::<Text>(error_text)
    {
        let mut lines = Vec::new();
        if world_tainted {
            lines.push(
                "WORLD TAINTED: a capability handler panicked; press Shift+F5 to relaunch."
                    .to_string(),
            );
        }
        for err in errors.iter().take(MAX_BANNER_ERRORS) {
            let loc = match err.line {
                Some(line) => format!("{}:{line}", err.script),
                None => err.script.clone(),
            };
            lines.push(format!(
                "{loc} [{}] {} (x{})",
                err.event, err.message, err.count
            ));
        }
        if errors.len() > MAX_BANNER_ERRORS {
            lines.push(format!(
                "... and {} more error(s) (F9 toggle)",
                errors.len() - MAX_BANNER_ERRORS
            ));
        }
        text.0 = lines.join("\n");
    }

    world.insert_resource(sim);
}

/// Clear stale script errors for currently loaded scripts after a hot reload.
pub(crate) fn clear_stale_errors_after_reload(ctx: &mut EngineCtx, frame: u64) {
    let loaded_ids: Vec<String> = ctx
        .hub()
        .map(|hub| {
            hub.list()
                .into_iter()
                .filter(|info| info.status == crate::script::ScriptStatus::Loaded)
                .map(|info| info.id)
                .collect()
        })
        .unwrap_or_default();
    if !loaded_ids.is_empty() {
        ctx.session().clear_script_errors_before(&loaded_ids, frame);
    }
}

/// Convenience helper used by unit tests to ensure capability-level isolation.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ctx::Origin,
        engine::{Engine, Hosts},
        project::Project,
    };
    use pure_spec::json;

    fn temp_project_dir(tag: &str, manifest: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pureengine-sim-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(dir.join("project.toml"), manifest).unwrap();
        std::fs::write(dir.join("scripts/main.lua"), "return {}").unwrap();
        dir
    }

    const BASE_MANIFEST: &str = r#"
[project]
name = "sim-test"
entry = "scripts/main.lua"
dimension = "2d"

[window]
width = 960
height = 540
"#;

    #[test]
    fn simulator_hud_entities_marked_engine_owned() {
        // Capture baseline world.query entries without simulator mode (Bevy may register an
        // internal entity even in MinimalPlugins + InputPlugin).
        let mut base_cfg = EngineConfig::no_render();
        base_cfg.frames = Some(1);
        let mut base_engine = Engine::build(base_cfg, Hosts::default()).expect("build baseline");
        base_engine.start_manual(false);
        let base_ids: Vec<String> = {
            let world = base_engine.app.world_mut();
            let mut session = world.remove_resource::<crate::ctx::Session>().unwrap();
            let mut hub = world.remove_non_send::<crate::script::ScriptHub>().unwrap();
            let ids = {
                let mut ctx = EngineCtx::new(world, &mut session, &mut hub);
                let q = ctx
                    .call_as(Origin::Cli, "world.query", json!({}))
                    .expect("baseline world.query");
                q["matches"]
                    .as_array()
                    .expect("matches")
                    .iter()
                    .filter_map(|m| m["entity"].as_str().map(str::to_string))
                    .collect()
            };
            world.insert_resource(session);
            world.insert_non_send(hub);
            ids
        };

        let mut cfg = EngineConfig::no_render();
        cfg.simulator = true;
        cfg.frames = Some(1);
        let mut engine = Engine::build(cfg, Hosts::default()).expect("build simulator engine");
        engine.start_manual(false);

        let sim = engine
            .app
            .world()
            .get_resource::<SimulatorState>()
            .expect("SimulatorState inserted");
        let overlay = [
            sim.hud_root.unwrap(),
            sim.hud_text.unwrap(),
            sim.error_root.unwrap(),
            sim.error_text.unwrap(),
        ];
        for e in overlay {
            assert!(
                engine.app.world().get::<EngineOwned>(e).is_some(),
                "overlay entity {e:?} must carry EngineOwned"
            );
        }

        let overlay_ids: Vec<String> = overlay
            .iter()
            .map(|e| crate::entity_id::encode(*e))
            .collect();
        // Verify agent-facing world.query and world.clear ignore all simulator overlay entities.
        let world = engine.app.world_mut();
        let mut session = world.remove_resource::<crate::ctx::Session>().unwrap();
        let mut hub = world.remove_non_send::<crate::script::ScriptHub>().unwrap();
        {
            let mut ctx = EngineCtx::new(world, &mut session, &mut hub);
            let queried = ctx
                .call_as(Origin::Cli, "world.query", json!({}))
                .expect("world.query");
            let matches: Vec<String> = queried["matches"]
                .as_array()
                .expect("matches array")
                .iter()
                .filter_map(|m| m["entity"].as_str().map(str::to_string))
                .collect();
            for id in &overlay_ids {
                assert!(
                    !matches.contains(id),
                    "HUD entity {id} leaked into world.query: {matches:?}"
                );
            }
            assert_eq!(
                matches.len(),
                base_ids.len(),
                "simulator added visible entities to world.query: base={base_ids:?} sim={matches:?}"
            );
            let cleared = ctx
                .call_as(Origin::Cli, "world.clear", json!({ "except": matches }))
                .expect("world.clear");
            assert_eq!(
                cleared["despawned"], 0,
                "world.clear must skip EngineOwned HUD: {cleared}"
            );
        }
        world.insert_resource(session);
        world.insert_non_send(hub);
        for e in overlay {
            assert!(
                engine.app.world().get_entity(e).is_ok(),
                "overlay entity {e:?} disappeared after world.clear"
            );
        }
    }

    #[test]
    fn clean_on_reload_override_does_not_mutate_manifest() {
        let dir = temp_project_dir("clean-override", BASE_MANIFEST);
        let manifest_path = dir.join("project.toml");
        let before = std::fs::read_to_string(&manifest_path).unwrap();
        let project = Project::load(&dir).expect("load project");
        assert!(!project.config.scripts.clean_on_reload);

        let mut cfg = EngineConfig::no_render();
        cfg.apply_project(&project);
        cfg.simulator = true;
        cfg.clean_on_reload_override = Some(true);
        cfg.watch_override = Some(false);
        let engine = Engine::build(cfg, Hosts::default()).expect("build");

        let hub = engine
            .app
            .world()
            .get_non_send::<crate::script::ScriptHub>()
            .expect("ScriptHub");
        assert!(hub.config().clean_on_reload);
        assert!(!hub.config().watch);
        let after = std::fs::read_to_string(&manifest_path).unwrap();
        assert_eq!(
            before, after,
            "simulator override must not mutate project.toml"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_change_triggers_relaunch_flag() {
        let dir = temp_project_dir("relaunch", BASE_MANIFEST);
        let project = Project::load(&dir).expect("load project");
        let mut cfg = EngineConfig::no_render();
        cfg.apply_project(&project);
        cfg.simulator = true;
        cfg.auto_relaunch_on_manifest_change = true;
        let mut sim = SimulatorState::new(&cfg);
        assert!(!sim.poll_manifest_change(1, true));
        assert!(!sim.relaunch_requested);

        let updated = BASE_MANIFEST.replace("height = 540", "height = 720");
        std::fs::write(dir.join("project.toml"), updated).unwrap();
        assert!(sim.poll_manifest_change(2, true));
        assert!(sim.relaunch_requested);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_change_without_auto_relaunch_sets_notice_only() {
        let dir = temp_project_dir("relaunch-manual", BASE_MANIFEST);
        let project = Project::load(&dir).expect("load project");
        let mut cfg = EngineConfig::no_render();
        cfg.apply_project(&project);
        cfg.simulator = true;
        cfg.auto_relaunch_on_manifest_change = false;
        let mut sim = SimulatorState::new(&cfg);

        let updated = BASE_MANIFEST.replace("width = 960", "width = 1024");
        std::fs::write(dir.join("project.toml"), updated).unwrap();
        assert!(!sim.poll_manifest_change(5, true));
        assert!(!sim.relaunch_requested);
        assert!(
            sim.active_notice(6).is_some_and(|n| n.contains("Shift+F5")),
            "expected Shift+F5 notice"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cycle_window_size_and_format_title() {
        let mut cfg = EngineConfig::no_render();
        cfg.title = "Demo".to_string();
        cfg.width = 1280;
        cfg.height = 720;
        cfg.simulator = true;
        let mut sim = SimulatorState::new(&cfg);
        // 1280x720 matches project_size, so it should not repeat twice in a row.
        assert_eq!(sim.cycle_window_size(1), (800, 600));
        assert_eq!(sim.cycle_window_size(2), (390, 844));
        assert_eq!(sim.cycle_window_size(3), (1280, 720));
        assert_eq!(
            SimulatorState::format_title("Demo", 1280, 720),
            "[SIM] Demo (1280x720)"
        );
    }

    #[test]
    fn stale_errors_cleared_only_before_reload_frame() {
        let mut session =
            crate::ctx::Session::new(std::sync::Arc::new(crate::caps::build_registry()));
        let mk = |frame, msg: &str| crate::script::ScriptError {
            script: "scripts/main.lua".to_string(),
            language: crate::project::Language::Lua,
            event: "update".to_string(),
            message: msg.to_string(),
            line: Some(1),
            column: None,
            source_line: None,
            frame,
            count: 1,
        };
        session.report_script_error(mk(3, "old error"));
        session.report_script_error(mk(10, "new error"));
        session.clear_script_errors_before(&["scripts/main.lua".to_string()], 10);
        let remaining = session.script_errors();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].message, "new error");
    }
}
