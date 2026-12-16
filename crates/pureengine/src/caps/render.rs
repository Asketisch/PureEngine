//! `render.*` — what the GPU is doing and how the frame looks.

use bevy::{
    camera::ClearColor,
    light::GlobalAmbientLight,
    prelude::{Camera, Color, Entity},
    render::{renderer::RenderAdapterInfo, view::Msaa},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use pure_spec::{EngineError, registry::Danger};

use crate::{
    ctx::EngineCtx, engine::RenderDefaults, project::MsaaSetting, project::permission,
    reflect_json::color_from_json,
};

use super::Result;

#[derive(Debug, Serialize, JsonSchema)]
pub struct RenderInfo {
    /// `windowed`, `headless` or `no_render`.
    pub mode: &'static str,
    /// `Metal`, `Vulkan`, `Gl`, ... or `null` without a renderer.
    pub backend: Option<String>,
    /// GPU name, e.g. `Apple M2`.
    pub adapter: Option<String>,
    pub device_type: Option<String>,
    /// Off-screen resolution (headless) or the configured window size.
    pub width: u32,
    pub height: u32,
    /// `off`, `sample2`, `sample4` or `sample8`.
    pub msaa: String,
    pub cameras: usize,
}

fn msaa_label(msaa: Msaa) -> &'static str {
    match msaa {
        Msaa::Off => "off",
        Msaa::Sample2 => "sample2",
        Msaa::Sample4 => "sample4",
        Msaa::Sample8 => "sample8",
    }
}

fn info(ctx: &mut EngineCtx, (): ()) -> Result<RenderInfo> {
    let (mode, width, height) = {
        let session = ctx.session();
        (session.mode, session.width, session.height)
    };
    let world = ctx.world();
    let adapter = world.get_resource::<RenderAdapterInfo>();
    let msaa: String = world
        .get_resource::<RenderDefaults>()
        .map(|d| msaa_label(d.msaa).to_string())
        .unwrap_or_else(|| "off".to_string());
    let cameras = world
        .iter_entities()
        .filter(|reference| reference.contains::<Camera>())
        .count();
    Ok(RenderInfo {
        mode: mode.as_str(),
        backend: adapter.map(|a| format!("{:?}", a.backend)),
        adapter: adapter.map(|a| a.name.clone()),
        device_type: adapter.map(|a| format!("{:?}", a.device_type)),
        width,
        height,
        msaa,
        cameras,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColorParams {
    /// `"#rrggbb"`, a CSS color name, or `[r, g, b, a]`.
    pub color: Value,
}

fn set_clear_color(ctx: &mut EngineCtx, params: ColorParams) -> Result<Value> {
    let (r, g, b, a) = color_from_json(&params.color, "color")?;
    let color = Color::srgba(r, g, b, a);
    ctx.world().init_resource::<ClearColor>();
    ctx.world().resource_mut::<ClearColor>().0 = color;
    Ok(json!({ "clear_color": [r, g, b, a] }))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MsaaParams {
    /// `off`, `sample2`, `sample4` or `sample8`.
    pub msaa: MsaaSetting,
}

fn set_msaa(ctx: &mut EngineCtx, params: MsaaParams) -> Result<Value> {
    let msaa = match params.msaa {
        MsaaSetting::Off => Msaa::Off,
        MsaaSetting::Sample2 => Msaa::Sample2,
        MsaaSetting::Sample4 => Msaa::Sample4,
        MsaaSetting::Sample8 => Msaa::Sample8,
    };
    if let Some(mut defaults) = ctx.world().get_resource_mut::<RenderDefaults>() {
        defaults.msaa = msaa;
    }
    // Cameras already in the world pick it up right away.
    let cameras: Vec<Entity> = {
        let world = &*ctx.world();
        world
            .iter_entities()
            .filter(|reference| reference.contains::<Camera>())
            .map(|reference| reference.id())
            .collect()
    };
    for entity in cameras {
        if let Ok(mut target) = ctx.world().get_entity_mut(entity) {
            target.insert(msaa);
        }
    }
    Ok(json!({ "msaa": msaa_label(msaa) }))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AmbientParams {
    /// Color of the light that reaches every surface.
    #[serde(default)]
    pub color: Option<Value>,
    /// How strong it is (default in Bevy: 80.0 for 3D, 0.0 without it).
    #[serde(default)]
    pub brightness: Option<f64>,
}

fn set_ambient(ctx: &mut EngineCtx, params: AmbientParams) -> Result<Value> {
    let color = match &params.color {
        Some(color) => Some(color_from_json(color, "color")?),
        None => None,
    };
    let Some(mut ambient) = ctx.world().get_resource_mut::<GlobalAmbientLight>() else {
        return Err(EngineError::unsupported(
            "`render.set_ambient` needs a renderer: run with `--headless` or a window",
        ));
    };
    if let Some((r, g, b, a)) = color {
        ambient.color = Color::srgba(r, g, b, a);
    }
    if let Some(brightness) = params.brightness
        && brightness.is_finite()
    {
        ambient.brightness = brightness.clamp(0.0, 100_000.0) as f32;
    }
    Ok(json!({ "brightness": ambient.brightness as f64 }))
}

pub fn register(registry: &mut crate::ctx::CapabilityRegistry) {
    registry
        .capability::<(), RenderInfo>(
            "render.info",
            "GPU, backend, resolution, MSAA and camera count",
        )
        .danger(Danger::ReadOnly)
        .handler(info);

    registry
        .capability::<ColorParams, Value>("render.set_clear_color", "Set the background color")
        .example("dark blue", json!({ "color": "#001133" }))
        .permission(permission::ENGINE_CONTROL)
        .handler(set_clear_color);

    registry
        .capability::<MsaaParams, Value>("render.set_msaa", "Set anti-aliasing for every camera")
        .permission(permission::ENGINE_CONTROL)
        .handler(set_msaa);

    registry
        .capability::<AmbientParams, Value>("render.set_ambient", "Adjust the ambient light")
        .description("With no ambient light, surfaces facing away from every light are black. 3D scenes usually want a brightness of a few hundred.")
        .example("soft daylight", json!({ "color": "#ffffff", "brightness": 300.0 }))
        .permission(permission::ENGINE_CONTROL)
        .requires("render")
        .handler(set_ambient);
}
