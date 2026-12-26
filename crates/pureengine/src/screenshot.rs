//! Screenshots: an agent's eyes.
//!
//! `app.screenshot` asks the renderer to capture a frame. The capture lands a couple of
//! frames later (see [`PendingCaptures`]), then gets encoded here. Besides the PNG on disk,
//! the result carries a text preview — a luminance ASCII rendering and the dominant
//! colors — so a text-only agent can tell "a red square on black" without opening the file.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

use bevy::{
    ecs::{observer::On, resource::Resource, system::ResMut},
    image::Image,
    render::{
        render_resource::TextureUsages,
        view::window::screenshot::{Screenshot, ScreenshotCaptured},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wgpu::TextureFormat;

use pure_spec::{EngineError, ErrorCode};

use crate::{ctx::EngineCtx, engine::HeadlessTarget, rpc::Pending};

/// Finished captures waiting to be encoded (filled by the observers on screenshot entities).
#[derive(Resource, Default)]
pub struct PendingCaptures(pub VecDeque<Capture>);

pub struct Capture {
    pub path: PathBuf,
    pub image: Image,
    pub session_id: String,
    pub world_rev: u64,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotParams {
    /// Where to write the PNG. Default: `.pure/screenshots/<frame>.png` under the project.
    #[serde(default)]
    pub path: Option<String>,
    /// Include a text preview (`ascii` and `colors`) in the result.
    #[serde(default = "default_true")]
    pub ascii: bool,
    /// Optional semantic overlays burned into the PNG: `entity_ids`, `screen_rects`, `colliders`, `ui_bounds`, `grid`.
    #[serde(default)]
    pub annotate: Vec<String>,
    /// Capture backend: `"auto"` (default: GPU when rendering, CPU schematic PNG in `no_render`), `"gpu"` (require GPU), or `"schematic"` (pure-Rust CPU wireframe/UI PNG).
    #[serde(default)]
    pub mode: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_tolerance() -> u8 {
    8
}

fn default_max_diff_ratio() -> f64 {
    0.01
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ScreenshotInfo {
    /// The PNG that was written.
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// `"gpu"` or `"schematic"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_mode: Option<&'static str>,
    /// Luminance preview, one character per sampled cell (newlines included).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ascii: Option<String>,
    /// Most common colors, most frequent first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colors: Option<Vec<ColorShare>>,
    /// Number of overlay shapes/labels drawn when `annotate` was requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations_drawn: Option<usize>,
    pub session_id: String,
    pub world_rev: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ColorShare {
    /// `#rrggbb`.
    pub hex: String,
    /// Fraction of pixels, 0..1.
    pub share: f64,
}

#[derive(Debug, Clone)]
pub struct AnnotationBox {
    pub rect: [f32; 4],
    pub color: [u8; 4],
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AnnotationOverlay {
    pub grid: bool,
    pub boxes: Vec<AnnotationBox>,
}

const ANNOTATE_OPTIONS: &[&str] = &[
    "entity_ids",
    "screen_rects",
    "colliders",
    "ui_bounds",
    "grid",
];

fn build_overlay(
    ctx: &mut EngineCtx,
    annotate: &[String],
) -> Result<Option<AnnotationOverlay>, EngineError> {
    if annotate.is_empty() {
        return Ok(None);
    }
    let mut want_ids = false;
    let mut want_rects = false;
    let mut want_colliders = false;
    let mut want_ui = false;
    let mut want_grid = false;
    for raw in annotate {
        match raw.as_str() {
            "entity_ids" => want_ids = true,
            "screen_rects" => want_rects = true,
            "colliders" => want_colliders = true,
            "ui_bounds" => want_ui = true,
            "grid" => want_grid = true,
            other => {
                return Err(EngineError::param_error(
                    "annotate",
                    format!("unknown annotation overlay `{other}`"),
                    Some(ANNOTATE_OPTIONS.join(", ")),
                ));
            }
        }
    }
    let mut overlay = AnnotationOverlay {
        grid: want_grid,
        boxes: Vec::new(),
    };
    if want_ids || want_rects || want_colliders || want_ui {
        if let Ok(snap) = crate::caps::render::collect_viewport_snapshot(ctx, None, &[]) {
            if want_ids || want_rects {
                for ent in &snap.entities {
                    if !matches!(ent.visibility, "in_view" | "partial") {
                        continue;
                    }
                    let label = if want_ids {
                        Some(
                            ent.key
                                .clone()
                                .or_else(|| ent.name.clone())
                                .unwrap_or_else(|| ent.entity.clone()),
                        )
                    } else {
                        None
                    };
                    overlay.boxes.push(AnnotationBox {
                        rect: ent.screen_rect,
                        color: [0, 229, 255, 255],
                        label,
                    });
                }
            }
            if want_colliders {
                for ent in &snap.entities {
                    if let Some(cr) = ent.collider_rect
                        && matches!(ent.visibility, "in_view" | "partial")
                    {
                        overlay.boxes.push(AnnotationBox {
                            rect: cr,
                            color: [255, 214, 0, 255],
                            label: None,
                        });
                    }
                }
            }
            if want_ui {
                for u in &snap.ui {
                    if u.offscreen {
                        continue;
                    }
                    overlay.boxes.push(AnnotationBox {
                        rect: u.rect,
                        color: [255, 64, 129, 255],
                        label: want_ids.then(|| u.key.clone().unwrap_or_else(|| u.entity.clone())),
                    });
                }
            }
        } else if want_ui {
            // Pure-UI / camera-less worlds still have Taffy-solved UI bounds.
            let w = ctx.session().width.max(1);
            let h = ctx.session().height.max(1);
            let ui_layout = crate::headless::ui_layout_cpu::solve_ui_layout(ctx.world(), [w, h]);
            for &ent in &ui_layout.draw_order {
                let Some(rect_info) = ui_layout.by_entity.get(&ent) else {
                    continue;
                };
                if !rect_info.effective_visible || rect_info.offscreen {
                    continue;
                }
                let entity_id = crate::entity_id::encode(ent);
                let label = want_ids.then(|| {
                    ctx.world()
                        .get::<crate::engine::PureEntityKey>(ent)
                        .map(|k| k.0.clone())
                        .unwrap_or(entity_id)
                });
                overlay.boxes.push(AnnotationBox {
                    rect: rect_info.rect,
                    color: [255, 64, 129, 255],
                    label,
                });
            }
        }
    }
    Ok(Some(overlay))
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotDiffParams {
    /// Path to baseline PNG (relative to project root, or bare filename under `.pure/screenshots/`).
    pub baseline: String,
    /// Path to current PNG (relative to project root, or bare filename under `.pure/screenshots/`).
    pub current: String,
    /// Per-channel difference tolerance (`0..=255`). Default `8`.
    #[serde(default = "default_tolerance")]
    pub tolerance: u8,
    /// Maximum fraction of differing pixels (`0.0..=1.0`) allowed for `matched: true`. Default `0.01`.
    #[serde(default = "default_max_diff_ratio")]
    pub max_diff_ratio: f64,
    /// Optional `[x, y, w, h]` regions to exclude from comparison (e.g. clocks/FPS counters).
    #[serde(default)]
    pub ignore_rects: Vec<[u32; 4]>,
    /// Optional path under `.pure/screenshots/` to write a visual diff heatmap PNG.
    #[serde(default)]
    pub diff_out: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ScreenshotDiffResult {
    pub matched: bool,
    pub size_mismatch: bool,
    pub width: u32,
    pub height: u32,
    pub baseline_size: [u32; 2],
    pub current_size: [u32; 2],
    pub total_pixels: u64,
    pub ignored_pixels: u64,
    pub diff_pixels: u64,
    pub diff_ratio: f64,
    pub mae: f64,
    pub rmse: f64,
    pub max_channel_diff: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_path: Option<String>,
}

/// Compare two RGBA images with tolerance, ignore regions, and optional diff heatmap output.
pub fn diff_rgba(
    baseline: &image::RgbaImage,
    current: &image::RgbaImage,
    tolerance: u8,
    max_diff_ratio: f64,
    ignore_rects: &[[u32; 4]],
) -> (ScreenshotDiffResult, Option<image::RgbaImage>) {
    let (bw, bh) = baseline.dimensions();
    let (cw, ch) = current.dimensions();
    if bw != cw || bh != ch {
        return (
            ScreenshotDiffResult {
                matched: false,
                size_mismatch: true,
                width: cw,
                height: ch,
                baseline_size: [bw, bh],
                current_size: [cw, ch],
                total_pixels: (bw as u64) * (bh as u64),
                ignored_pixels: 0,
                diff_pixels: (cw as u64) * (ch as u64),
                diff_ratio: 1.0,
                mae: 255.0,
                rmse: 255.0,
                max_channel_diff: 255,
                diff_path: None,
            },
            None,
        );
    }

    let mut diff_img = image::RgbaImage::new(bw, bh);
    let mut ignored_pixels = 0u64;
    let mut diff_pixels = 0u64;
    let mut abs_sum = 0.0f64;
    let mut sq_sum = 0.0f64;
    let mut max_ch = 0u8;
    let total_pixels = (bw as u64) * (bh as u64);

    for y in 0..bh {
        for x in 0..bw {
            let ignored = ignore_rects.iter().any(|&[rx, ry, rw, rh]| {
                x >= rx && x < rx.saturating_add(rw) && y >= ry && y < ry.saturating_add(rh)
            });
            let a = baseline.get_pixel(x, y).0;
            let b = current.get_pixel(x, y).0;
            if ignored {
                ignored_pixels += 1;
                diff_img.put_pixel(x, y, image::Rgba([b[0] / 3, b[1] / 3, b[2] / 3, 255]));
                continue;
            }
            let dr = a[0].abs_diff(b[0]);
            let dg = a[1].abs_diff(b[1]);
            let db = a[2].abs_diff(b[2]);
            let da = a[3].abs_diff(b[3]);
            let peak = dr.max(dg).max(db).max(da);
            max_ch = max_ch.max(peak);
            let mean_px = (dr as f64 + dg as f64 + db as f64 + da as f64) * 0.25;
            abs_sum += mean_px;
            sq_sum += ((dr as f64).powi(2)
                + (dg as f64).powi(2)
                + (db as f64).powi(2)
                + (da as f64).powi(2))
                * 0.25;
            if peak > tolerance {
                diff_pixels += 1;
                diff_img.put_pixel(x, y, image::Rgba([255, 32, 96, 255]));
            } else {
                let gray = ((b[0] as u16 + b[1] as u16 + b[2] as u16) / 6) as u8;
                diff_img.put_pixel(x, y, image::Rgba([gray, gray, gray, 255]));
            }
        }
    }

    let compared = total_pixels.saturating_sub(ignored_pixels).max(1) as f64;
    let diff_ratio = (diff_pixels as f64 / compared * 100_000.0).round() / 100_000.0;
    let mae = (abs_sum / compared * 1000.0).round() / 1000.0;
    let rmse = ((sq_sum / compared).sqrt() * 1000.0).round() / 1000.0;
    let matched = diff_ratio <= max_diff_ratio;

    (
        ScreenshotDiffResult {
            matched,
            size_mismatch: false,
            width: bw,
            height: bh,
            baseline_size: [bw, bh],
            current_size: [cw, ch],
            total_pixels,
            ignored_pixels,
            diff_pixels,
            diff_ratio,
            mae,
            rmse,
            max_channel_diff: max_ch,
            diff_path: None,
        },
        Some(diff_img),
    )
}

pub fn diff(
    ctx: &mut EngineCtx,
    params: ScreenshotDiffParams,
) -> Result<ScreenshotDiffResult, EngineError> {
    if !params.max_diff_ratio.is_finite() || !(0.0..=1.0).contains(&params.max_diff_ratio) {
        return Err(EngineError::param_error(
            "max_diff_ratio",
            "must be finite and in 0.0..=1.0",
            None,
        ));
    }
    if params.diff_out.is_some()
        && let crate::ctx::Origin::Script { script, .. } = &ctx.session().origin
    {
        let sid = script.clone();
        if !ctx
            .session()
            .permissions
            .grants_for(&sid, crate::project::permission::FS_WRITE)
        {
            return Err(EngineError::permission_denied(
                crate::project::permission::FS_WRITE,
                "writing `diff_out` requires permission `fs.write`",
            ));
        }
    }
    let root = crate::path_guard::project_root(ctx);
    let base_path = crate::path_guard::resolve_project_read(&root, Path::new(&params.baseline))?;
    let curr_path = crate::path_guard::resolve_project_read(&root, Path::new(&params.current))?;
    let base_img = image::open(&base_path)
        .map_err(|e| EngineError::io(base_path.display(), &std::io::Error::other(e.to_string())))?
        .to_rgba8();
    let curr_img = image::open(&curr_path)
        .map_err(|e| EngineError::io(curr_path.display(), &std::io::Error::other(e.to_string())))?
        .to_rgba8();
    let (mut result, maybe_heatmap) = diff_rgba(
        &base_img,
        &curr_img,
        params.tolerance,
        params.max_diff_ratio,
        &params.ignore_rects,
    );
    if let (Some(diff_out), Some(heatmap)) = (params.diff_out, maybe_heatmap) {
        let out_path = crate::path_guard::resolve_screenshot(&root, Path::new(&diff_out))?;
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|err| EngineError::io(out_path.display(), &err))?;
        }
        heatmap.save(&out_path).map_err(|e| {
            EngineError::io(out_path.display(), &std::io::Error::other(e.to_string()))
        })?;
        result.diff_path = Some(out_path.to_string_lossy().into_owned());
    }
    Ok(result)
}

/// Characters from darkest to brightest.
const RAMP: &str = " .:-=+*#%@";
const PREVIEW_WIDTH: usize = 64;

/// Ask for a capture. The result is delivered later by [`complete`], once the renderer
/// has produced it — see [`Pending::Screenshot`].
pub fn request(
    ctx: &mut EngineCtx,
    path: Option<String>,
    ascii: bool,
    for_exit: bool,
) -> Result<Value, EngineError> {
    request_with_annotations(ctx, path, ascii, &[], for_exit)
}

pub fn request_with_annotations(
    ctx: &mut EngineCtx,
    path: Option<String>,
    ascii: bool,
    annotate: &[String],
    for_exit: bool,
) -> Result<Value, EngineError> {
    if let Some(pending) = &ctx.session().pending {
        return Err(EngineError::invalid_state(pending.busy_message()));
    }
    let overlay = build_overlay(ctx, annotate)?;
    let id = if for_exit {
        None
    } else {
        ctx.session().current_request.clone()
    };
    let frame = ctx.frame();
    let raw_path = path.map(PathBuf::from);
    let path = match raw_path {
        Some(p) if for_exit => {
            // Operator-specified exit path: still barred from protected files.
            let root = crate::path_guard::project_root(ctx);
            crate::path_guard::assert_not_blacklisted(&root, &p)?;
            p
        }
        Some(p) => {
            let root = crate::path_guard::project_root(ctx);
            crate::path_guard::resolve_screenshot(&root, &p)?
        }
        None => default_path(ctx, frame),
    };
    let target = if ctx.session().headless {
        let handle = ctx
            .world()
            .get_resource::<HeadlessTarget>()
            .map(|target| target.0.clone())
            .ok_or_else(|| EngineError::unsupported("no off-screen target in this build"))?;
        Screenshot::image(handle)
    } else if !ctx.session().mode.renders() {
        return Err(EngineError::unsupported(
            "`app.screenshot` needs a renderer: run with `--headless` or a window",
        ));
    } else {
        Screenshot::primary_window()
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| EngineError::io(path.display(), &err))?;
    }
    let shown = path.to_string_lossy().into_owned();
    let observer_path = path.clone();
    let cap_session = ctx.session().session_id.clone();
    let cap_rev = ctx.session().world_rev;
    ctx.world().spawn(target).observe(
        move |trigger: On<ScreenshotCaptured>, mut queue: ResMut<PendingCaptures>| {
            bevy::log::info!("screenshot captured for {}", observer_path.display());
            queue.0.push_back(Capture {
                path: observer_path.clone(),
                image: trigger.image.clone(),
                session_id: cap_session.clone(),
                world_rev: cap_rev,
            });
        },
    );
    let op_id = ctx.session().next_op_id();
    ctx.session().set_pending(Pending::Screenshot {
        id,
        op_id: op_id.clone(),
        path,
        ascii,
        overlay,
        started: std::time::Instant::now(),
        for_exit,
    });
    Ok(
        json!({ "op_id": op_id, "capability": "app.screenshot", "status": "accepted", "path": shown }),
    )
}

fn default_path(ctx: &mut EngineCtx, frame: u64) -> PathBuf {
    let root = ctx
        .session()
        .project
        .as_ref()
        .map(|p| p.root.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    root.join(".pure")
        .join("screenshots")
        .join(format!("frame-{frame:06}.png"))
}

/// Encode a finished capture and build the result.
pub fn complete(image: Image, path: &Path, preview: bool) -> Result<Value, EngineError> {
    complete_rev(image, path, preview, None, String::new(), 0)
}
pub fn complete_rev(
    image: Image,
    path: &Path,
    preview: bool,
    overlay: Option<&AnnotationOverlay>,
    session_id: String,
    world_rev: u64,
) -> Result<Value, EngineError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| EngineError::io(path.display(), &err))?;
    }
    let width = image.width();
    let height = image.height();
    let dynamic = image
        .try_into_dynamic()
        .map_err(|err: bevy::image::IntoDynamicImageError| {
            EngineError::new(
                ErrorCode::Render,
                format!("cannot convert the capture: {err}"),
            )
        })?;
    let mut rgba = dynamic.to_rgba8();
    let annotations_drawn = overlay.map(|ov| draw_annotations(&mut rgba, ov));
    if annotations_drawn.is_some() {
        rgba.save(path).map_err(|err: image::ImageError| {
            EngineError::io(path.display(), &std::io::Error::other(err.to_string()))
        })?;
    } else {
        dynamic.save(path).map_err(|err: image::ImageError| {
            EngineError::io(path.display(), &std::io::Error::other(err.to_string()))
        })?;
    }
    let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let (ascii, colors) = if preview {
        (Some(ascii_preview(&rgba)), Some(dominant_colors(&rgba)))
    } else {
        (None, None)
    };
    let info = ScreenshotInfo {
        path: path.to_string_lossy().into_owned(),
        width,
        height,
        bytes,
        render_mode: Some("gpu"),
        ascii,
        colors,
        annotations_drawn,
        session_id,
        world_rev,
    };
    serde_json::to_value(info)
        .map_err(|err| EngineError::internal(format!("encode screenshot info: {err}")))
}

fn color_to_rgba8(color: bevy::color::Color) -> [u8; 4] {
    let s = color.to_srgba();
    [
        (s.red.clamp(0.0, 1.0) * 255.0).round() as u8,
        (s.green.clamp(0.0, 1.0) * 255.0).round() as u8,
        (s.blue.clamp(0.0, 1.0) * 255.0).round() as u8,
        (s.alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

fn blend_px(img: &mut image::RgbaImage, x: i32, y: i32, src: [u8; 4]) {
    if x < 0 || y < 0 || (x as u32) >= img.width() || (y as u32) >= img.height() {
        return;
    }
    let a = src[3] as u32;
    if a == 0 {
        return;
    }
    if a == 255 {
        img.put_pixel(x as u32, y as u32, image::Rgba(src));
        return;
    }
    let dst = img.get_pixel(x as u32, y as u32).0;
    let inv = 255 - a;
    let out = [
        ((src[0] as u32 * a + dst[0] as u32 * inv) / 255) as u8,
        ((src[1] as u32 * a + dst[1] as u32 * inv) / 255) as u8,
        ((src[2] as u32 * a + dst[2] as u32 * inv) / 255) as u8,
        255,
    ];
    img.put_pixel(x as u32, y as u32, image::Rgba(out));
}

fn draw_filled_rect(img: &mut image::RgbaImage, rect: [f32; 4], color: [u8; 4]) {
    let x0 = (rect[0].floor() as i32).max(0);
    let y0 = (rect[1].floor() as i32).max(0);
    let x1 = ((rect[0] + rect[2]).ceil() as i32).min(img.width() as i32);
    let y1 = ((rect[1] + rect[3]).ceil() as i32).min(img.height() as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for y in y0..y1 {
        for x in x0..x1 {
            blend_px(img, x, y, color);
        }
    }
}

fn deterministic_entity_color(label: &str) -> [u8; 4] {
    const PALETTE: [[u8; 4]; 6] = [
        [56, 189, 248, 220],  // cyan
        [248, 113, 113, 220], // coral
        [74, 222, 128, 220],  // emerald
        [250, 204, 21, 220],  // amber
        [192, 132, 252, 220], // violet
        [251, 146, 60, 220],  // orange
    ];
    let mut h = 2166136261u32;
    for b in label.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(16777619);
    }
    PALETTE[(h as usize) % PALETTE.len()]
}

fn lookup_entity_schematic_color(
    world: &bevy::ecs::world::World,
    entity_ref: &str,
    fallback_label: &str,
) -> [u8; 4] {
    let Ok(ent) = crate::entity_id::resolve(world, &json!(entity_ref)) else {
        return deterministic_entity_color(fallback_label);
    };
    let Ok(eref) = world.get_entity(ent) else {
        return deterministic_entity_color(fallback_label);
    };
    if let Some(sprite) = eref.get::<bevy::sprite::Sprite>() {
        return color_to_rgba8(sprite.color);
    }
    if let Some(mat2) =
        eref.get::<bevy::sprite_render::MeshMaterial2d<bevy::sprite_render::ColorMaterial>>()
        && let Some(assets) =
            world.get_resource::<bevy::asset::Assets<bevy::sprite_render::ColorMaterial>>()
        && let Some(m) = assets.get(&mat2.0)
    {
        return color_to_rgba8(m.color);
    }
    if let Some(mat3) = eref.get::<bevy::pbr::MeshMaterial3d<bevy::pbr::StandardMaterial>>()
        && let Some(assets) =
            world.get_resource::<bevy::asset::Assets<bevy::pbr::StandardMaterial>>()
        && let Some(m) = assets.get(&mat3.0)
    {
        return color_to_rgba8(m.base_color);
    }
    deterministic_entity_color(fallback_label)
}

/// Pure-Rust CPU schematic PNG renderer for `Mode::NoRender` and `mode: "schematic"` (ADR-0013 Tier A).
///
/// Renders camera background, projected 2D/3D entity boxes + colliders, and Taffy-solved UI
/// boxes with crisp 3×5 labels without requiring any GPU adapter.
pub fn render_schematic(
    ctx: &mut EngineCtx,
    path: Option<String>,
    ascii: bool,
    annotate: &[String],
    for_exit: bool,
) -> Result<Value, EngineError> {
    let overlay = build_overlay(ctx, annotate)?;
    let frame = ctx.frame();
    let path = match path.map(PathBuf::from) {
        Some(p) if for_exit => {
            let root = crate::path_guard::project_root(ctx);
            crate::path_guard::assert_not_blacklisted(&root, &p)?;
            p
        }
        Some(p) => {
            let root = crate::path_guard::project_root(ctx);
            crate::path_guard::resolve_screenshot(&root, &p)?
        }
        None => default_path(ctx, frame),
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| EngineError::io(path.display(), &err))?;
    }

    let (w, h, session_id, world_rev) = {
        let s = ctx.session();
        (
            s.width.max(1),
            s.height.max(1),
            s.session_id.clone(),
            s.world_rev,
        )
    };
    let bg = ctx
        .world()
        .get_resource::<bevy::camera::ClearColor>()
        .map(|c| color_to_rgba8(c.0))
        .unwrap_or([17, 24, 39, 255]);
    let mut img = image::RgbaImage::from_pixel(w, h, image::Rgba(bg));

    // Faint reference grid every 128 px for spatial readability.
    let grid_color = [
        bg[0].saturating_add(16),
        bg[1].saturating_add(18),
        bg[2].saturating_add(24),
        255,
    ];
    for gx in (128..w).step_by(128) {
        for gy in (0..h).step_by(4) {
            put_px(&mut img, gx as i32, gy as i32, grid_color);
        }
    }
    for gy in (128..h).step_by(128) {
        for gx in (0..w).step_by(4) {
            put_px(&mut img, gx as i32, gy as i32, grid_color);
        }
    }

    // 1. Projected 2D/3D entities (gracefully skipped on pure-UI / pre-camera frames).
    if let Ok(snap) = crate::caps::render::collect_viewport_snapshot(ctx, None, &[]) {
        for ent in &snap.entities {
            if !matches!(ent.visibility, "in_view" | "partial") {
                continue;
            }
            let label = ent
                .key
                .clone()
                .or_else(|| ent.name.clone())
                .unwrap_or_else(|| ent.entity.clone());
            let fill = lookup_entity_schematic_color(ctx.world(), &ent.entity, &label);
            let rect = [
                ent.screen_rect[0],
                ent.screen_rect[1],
                ent.screen_rect[2].max(4.0),
                ent.screen_rect[3].max(4.0),
            ];
            draw_filled_rect(
                &mut img,
                rect,
                [fill[0], fill[1], fill[2], fill[3].max(160)],
            );
            draw_rect_outline(&mut img, rect, [241, 245, 249, 255]);
            if let Some(cr) = ent.collider_rect {
                draw_rect_outline(&mut img, cr, [250, 204, 21, 220]);
            }
            draw_label(
                &mut img,
                rect[0] as i32 + 2,
                rect[1] as i32 + 2,
                &label,
                [255, 255, 255, 255],
            );
        }
    }

    // 2. Taffy-solved CPU UI layers in paint order.
    let ui_layout = crate::headless::ui_layout_cpu::solve_ui_layout(ctx.world(), [w, h]);
    for &ent in &ui_layout.draw_order {
        let Some(rect_info) = ui_layout.by_entity.get(&ent) else {
            continue;
        };
        if !rect_info.effective_visible || rect_info.rect[2] <= 0.5 || rect_info.rect[3] <= 0.5 {
            continue;
        }
        let Ok(eref) = ctx.world().get_entity(ent) else {
            continue;
        };
        if let Some(bg_comp) = eref.get::<bevy::ui::prelude::BackgroundColor>() {
            let rgba = color_to_rgba8(bg_comp.0);
            if rgba[3] > 0 {
                draw_filled_rect(&mut img, rect_info.rect, rgba);
            }
        }
        let border_rgba = eref
            .get::<bevy::ui::prelude::BorderColor>()
            .map(|b| color_to_rgba8(b.top))
            .filter(|c| c[3] > 0)
            .or_else(|| {
                let is_interactive = eref.contains::<bevy::ui_widgets::Button>()
                    || eref
                        .get::<crate::headless::PureSemantic>()
                        .is_some_and(|s| matches!(s.role.as_str(), "button" | "dialog" | "input"));
                is_interactive.then_some([148, 163, 184, 255])
            });
        if let Some(bc) = border_rgba {
            draw_rect_outline(&mut img, rect_info.rect, bc);
        }
        let text_label = eref
            .get::<bevy::ui::prelude::Text>()
            .map(|t| t.0.clone())
            .filter(|t| !t.trim().is_empty())
            .or_else(|| {
                eref.get::<crate::headless::PureSemantic>()
                    .map(|s| s.label.clone())
                    .filter(|t| !t.trim().is_empty())
            });
        if let Some(txt) = text_label {
            let fg = eref
                .get::<bevy::text::TextColor>()
                .map(|c| color_to_rgba8(c.0))
                .unwrap_or([241, 245, 249, 255]);
            draw_label(
                &mut img,
                rect_info.rect[0] as i32 + 4,
                rect_info.rect[1] as i32 + 4,
                &txt,
                fg,
            );
        }
    }

    let annotations_drawn = overlay.as_ref().map(|ov| draw_annotations(&mut img, ov));
    img.save(&path).map_err(|err: image::ImageError| {
        EngineError::io(path.display(), &std::io::Error::other(err.to_string()))
    })?;
    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let (ascii_out, colors) = if ascii {
        (Some(ascii_preview(&img)), Some(dominant_colors(&img)))
    } else {
        (None, None)
    };
    let info = ScreenshotInfo {
        path: path.to_string_lossy().into_owned(),
        width: w,
        height: h,
        bytes,
        render_mode: Some("schematic"),
        ascii: ascii_out,
        colors,
        annotations_drawn,
        session_id,
        world_rev,
    };
    serde_json::to_value(info)
        .map_err(|err| EngineError::internal(format!("encode screenshot info: {err}")))
}

fn put_px(img: &mut image::RgbaImage, x: i32, y: i32, color: [u8; 4]) {
    if x >= 0 && y >= 0 && (x as u32) < img.width() && (y as u32) < img.height() {
        img.put_pixel(x as u32, y as u32, image::Rgba(color));
    }
}

fn draw_rect_outline(img: &mut image::RgbaImage, rect: [f32; 4], color: [u8; 4]) {
    let x0 = rect[0].floor() as i32;
    let y0 = rect[1].floor() as i32;
    let x1 = (rect[0] + rect[2]).ceil() as i32;
    let y1 = (rect[1] + rect[3]).ceil() as i32;
    for t in 0..2 {
        for x in x0..=x1 {
            put_px(img, x, y0 + t, color);
            put_px(img, x, y1 - t, color);
        }
        for y in y0..=y1 {
            put_px(img, x0 + t, y, color);
            put_px(img, x1 - t, y, color);
        }
    }
}

fn glyph_3x5(ch: char) -> [u8; 5] {
    match ch.to_ascii_uppercase() {
        'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'B' => [0b110, 0b101, 0b110, 0b101, 0b110],
        'C' => [0b011, 0b100, 0b100, 0b100, 0b011],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        'G' => [0b011, 0b100, 0b101, 0b101, 0b011],
        'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'I' => [0b111, 0b010, 0b010, 0b010, 0b111],
        'J' => [0b001, 0b001, 0b001, 0b101, 0b010],
        'K' => [0b101, 0b101, 0b110, 0b101, 0b101],
        'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b111, 0b101, 0b101, 0b101, 0b101],
        'O' => [0b010, 0b101, 0b101, 0b101, 0b010],
        'P' => [0b110, 0b101, 0b110, 0b100, 0b100],
        'Q' => [0b010, 0b101, 0b101, 0b111, 0b011],
        'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        'S' => [0b011, 0b100, 0b010, 0b001, 0b110],
        'T' => [0b111, 0b010, 0b010, 0b010, 0b010],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b111],
        'V' => [0b101, 0b101, 0b101, 0b101, 0b010],
        'W' => [0b101, 0b101, 0b111, 0b111, 0b101],
        'X' => [0b101, 0b101, 0b010, 0b101, 0b101],
        'Y' => [0b101, 0b101, 0b010, 0b010, 0b010],
        'Z' => [0b111, 0b001, 0b010, 0b100, 0b111],
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        ':' => [0b000, 0b010, 0b000, 0b010, 0b000],
        '-' => [0b000, 0b000, 0b111, 0b000, 0b000],
        '_' => [0b000, 0b000, 0b000, 0b000, 0b111],
        '.' => [0b000, 0b000, 0b000, 0b000, 0b010],
        '/' => [0b001, 0b001, 0b010, 0b100, 0b100],
        _ => [0; 5],
    }
}

fn draw_label(img: &mut image::RgbaImage, x: i32, y: i32, text: &str, fg: [u8; 4]) {
    let text: String = text.chars().take(24).collect();
    let pad = 2;
    let cw = 4;
    let w = (text.len() as i32) * cw + pad * 2;
    let h = 5 + pad * 2;
    let base_x = x.clamp(0, (img.width() as i32 - w).max(0));
    let base_y = y.clamp(0, (img.height() as i32 - h).max(0));
    for yy in base_y..base_y + h {
        for xx in base_x..base_x + w {
            put_px(img, xx, yy, [16, 16, 20, 220]);
        }
    }
    for (idx, ch) in text.chars().enumerate() {
        let rows = glyph_3x5(ch);
        let gx = base_x + pad + (idx as i32) * cw;
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..3 {
                if (bits >> (2 - rx)) & 1 == 1 {
                    put_px(img, gx + rx, base_y + pad + ry as i32, fg);
                }
            }
        }
    }
}

/// Burn grid lines, bounding boxes, and compact ASCII labels onto an RGBA capture.
pub fn draw_annotations(img: &mut image::RgbaImage, overlay: &AnnotationOverlay) -> usize {
    let mut drawn = 0usize;
    let (w, h) = img.dimensions();
    if overlay.grid && w >= 3 && h >= 3 {
        let color = [180, 200, 220, 255];
        for i in 1..=2 {
            let gx = (w * i / 3) as i32;
            let gy = (h * i / 3) as i32;
            for y in (0..h as i32).step_by(2) {
                put_px(img, gx, y, color);
            }
            for x in (0..w as i32).step_by(2) {
                put_px(img, x, gy, color);
            }
        }
        drawn += 1;
    }
    for b in &overlay.boxes {
        draw_rect_outline(img, b.rect, b.color);
        if let Some(label) = &b.label {
            draw_label(
                img,
                b.rect[0] as i32,
                (b.rect[1] as i32 - 10).max(0),
                label,
                b.color,
            );
        }
        drawn += 1;
    }
    drawn
}

/// An empty image cameras can render into off-screen and screenshots can copy from
/// (`COPY_SRC | RENDER_ATTACHMENT`).
pub fn make_target(width: u32, height: u32) -> Image {
    let mut image = Image::new_target_texture(
        width.max(1),
        height.max(1),
        TextureFormat::Rgba8UnormSrgb,
        None,
    );
    image.texture_descriptor.usage |= TextureUsages::COPY_SRC | TextureUsages::RENDER_ATTACHMENT;
    image
}

fn ascii_preview(rgba: &image::RgbaImage) -> String {
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return String::new();
    }
    let cell_w = (width as usize / PREVIEW_WIDTH).max(1);
    let cell_h = cell_w * 2;
    let ramp: Vec<char> = RAMP.chars().collect();
    let top = ramp.len() - 1;
    let mut out = String::new();
    let mut y = 0usize;
    while y < height as usize {
        let mut x = 0usize;
        while x < width as usize {
            let lum = average_luminance(rgba, x, y, cell_w, cell_h);
            let index = ((lum.clamp(0.0, 1.0) * top as f64).round() as usize).min(top);
            out.push(ramp[index]);
            x += cell_w;
        }
        out.push('\n');
        y += cell_h;
    }
    out
}

fn average_luminance(rgba: &image::RgbaImage, x: usize, y: usize, w: usize, h: usize) -> f64 {
    let (width, height) = rgba.dimensions();
    let mut sum = 0.0f64;
    let mut count = 0u64;
    for yy in y..(y + h).min(height as usize) {
        for xx in x..(x + w).min(width as usize) {
            let [r, g, b, _] = rgba.get_pixel(xx as u32, yy as u32).0;
            sum += (0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64) / 255.0;
            count += 1;
        }
    }
    if count == 0 { 0.0 } else { sum / count as f64 }
}

pub(crate) fn dominant_colors(rgba: &image::RgbaImage) -> Vec<ColorShare> {
    use std::collections::HashMap;
    let mut buckets: HashMap<u16, u64> = HashMap::new();
    for pixel in rgba.pixels() {
        let [r, g, b, _] = pixel.0;
        let key = ((r >> 4) as u16) << 8 | ((g >> 4) as u16) << 4 | (b >> 4) as u16;
        *buckets.entry(key).or_default() += 1;
    }
    let total = (rgba.width() * rgba.height()).max(1) as f64;
    let mut top: Vec<(u16, u64)> = buckets.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    top.into_iter()
        .take(5)
        .map(|(key, count)| ColorShare {
            hex: format!(
                "#{:02x}{:02x}{:02x}",
                ((key >> 8) & 15) * 17,
                ((key >> 4) & 15) * 17,
                (key & 15) * 17
            ),
            share: (count as f64 / total * 1000.0).round() / 1000.0,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_reflects_a_bright_square_on_black() {
        let mut img = image::RgbaImage::new(64, 64);
        for y in 16..48 {
            for x in 16..48 {
                img.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
            }
        }
        let preview = ascii_preview(&img);
        // cell_h = cell_w * 2 == 2, so row 2 covers y=4..6 (all black) and the square
        // appears from row 8 (y=16..) down. Assert shape, not a guessed row.
        let rows: Vec<&str> = preview.lines().collect();
        assert!(rows.len() >= 16, "{preview}");
        assert!(
            rows[0].trim().is_empty(),
            "first row must be blank: {:?}",
            rows[0]
        );
        assert!(
            rows[12].contains('@'),
            "middle row must contain the square: {:?}",
            rows[12]
        );
        let colors = dominant_colors(&img);
        assert_eq!(colors[0].hex, "#000000");
        assert!((colors[0].share - 0.75).abs() < 0.01);
        assert_eq!(colors[1].hex, "#ffffff");
    }

    #[test]
    fn draw_annotations_marks_grid_box_and_label() {
        let mut img = image::RgbaImage::from_pixel(120, 90, image::Rgba([0, 0, 0, 255]));
        let overlay = AnnotationOverlay {
            grid: true,
            boxes: vec![AnnotationBox {
                rect: [20.0, 20.0, 30.0, 25.0],
                color: [0, 229, 255, 255],
                label: Some("HERO".to_string()),
            }],
        };
        let drawn = draw_annotations(&mut img, &overlay);
        assert_eq!(drawn, 2);
        // Vertical 1/3 grid line at x=40.
        assert_eq!(img.get_pixel(40, 0).0, [180, 200, 220, 255]);
        // Top border of box at (25, 20).
        assert_eq!(img.get_pixel(25, 20).0, [0, 229, 255, 255]);
        // Label background pill above box at (22, 12).
        assert_ne!(img.get_pixel(22, 12).0, [0, 0, 0, 255]);
    }

    #[test]
    fn diff_rgba_detects_changes_respects_ignore_rects_and_size_mismatch() {
        let base = image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255]));
        let mut curr = base.clone();
        let (same, _) = diff_rgba(&base, &curr, 0, 0.0, &[]);
        assert!(same.matched);
        assert_eq!(same.diff_pixels, 0);
        assert_eq!(same.mae, 0.0);

        for y in 2..6 {
            for x in 2..6 {
                curr.put_pixel(x, y, image::Rgba([200, 20, 30, 255]));
            }
        }
        let (changed, heatmap) = diff_rgba(&base, &curr, 8, 0.01, &[]);
        assert!(!changed.matched);
        assert_eq!(changed.diff_pixels, 16);
        assert!(changed.mae > 0.0);
        assert_eq!(heatmap.unwrap().get_pixel(3, 3).0, [255, 32, 96, 255]);

        let (masked, _) = diff_rgba(&base, &curr, 8, 0.0, &[[2, 2, 4, 4]]);
        assert!(masked.matched);
        assert_eq!(masked.ignored_pixels, 16);
        assert_eq!(masked.diff_pixels, 0);

        let other_size = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]));
        let (mismatch, hm) = diff_rgba(&base, &other_size, 8, 1.0, &[]);
        assert!(!mismatch.matched);
        assert!(mismatch.size_mismatch);
        assert!(hm.is_none());
    }

    #[test]
    fn app_screenshot_diff_writes_heatmap_and_enforces_paths_and_permissions() {
        let root = std::env::temp_dir().join(format!(
            "pure-shot-diff-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let shots = root.join(".pure/screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let base = image::RgbaImage::from_pixel(16, 16, image::Rgba([0, 0, 0, 255]));
        let mut curr = base.clone();
        curr.put_pixel(4, 4, image::Rgba([255, 255, 255, 255]));
        base.save(shots.join("base.png")).unwrap();
        curr.save(shots.join("curr.png")).unwrap();

        let mut ctx = crate::caps::TestCtx::new();
        ctx.with(|ctx, _| {
            let manifest = crate::project::manifest_template(
                "shot_diff",
                "scripts/main.lua",
                crate::project::Dimension::D2,
            );
            ctx.session().project = Some(crate::project::LoadedProject {
                root: root.clone(),
                config: crate::project::Project::parse(&manifest).unwrap(),
            });
            let res = ctx
                .call(
                    "app.screenshot_diff",
                    json!({
                        "baseline": "base.png",
                        "current": "curr.png",
                        "tolerance": 4,
                        "max_diff_ratio": 0.0,
                        "diff_out": "heatmap.png"
                    }),
                )
                .unwrap();
            assert_eq!(res["matched"], false);
            assert_eq!(res["diff_pixels"], 1);
            assert!(shots.join("heatmap.png").is_file());

            // Escape attempt rejected.
            let err = ctx
                .call(
                    "app.screenshot_diff",
                    json!({ "baseline": "../outside.png", "current": "curr.png" }),
                )
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams);

            // Script without fs.write may compare but cannot write diff_out.
            ctx.session().permissions = crate::project::Permissions {
                grants: vec!["fs.read".to_string()],
                scripts: Default::default(),
            };
            let err = ctx
                .call_as(
                    crate::ctx::Origin::script("lua", "scripts/test.lua"),
                    "app.screenshot_diff",
                    json!({ "baseline": "base.png", "current": "curr.png", "diff_out": "blocked.png" }),
                )
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::PermissionDenied);
        })
        .unwrap();

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn app_screenshot_schematic_annotate_succeeds_without_camera() {
        let root = std::env::temp_dir().join(format!(
            "pure-shot-nocam-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut ctx = crate::caps::TestCtx::new();
        ctx.with(|ctx, _| {
            let manifest = crate::project::manifest_template(
                "shot_nocam",
                "scripts/main.lua",
                crate::project::Dimension::D2,
            );
            ctx.session().project = Some(crate::project::LoadedProject {
                root: root.clone(),
                config: crate::project::Project::parse(&manifest).unwrap(),
            });
            ctx.session().mode = crate::engine::Mode::NoRender;
            ctx.call(
                "ui.label",
                json!({ "text": "NoCamHUD", "position": [16, 16], "font_size": 16 }),
            )
            .unwrap();
            let res = ctx
                .call(
                    "app.screenshot",
                    json!({
                        "mode": "schematic",
                        "annotate": ["grid", "ui_bounds", "entity_ids"],
                        "path": "nocam.png"
                    }),
                )
                .unwrap();
            assert_eq!(res["render_mode"], "schematic");
            assert!(res["width"].as_u64().unwrap() > 0);
            let overlay = build_overlay(
                ctx,
                &[
                    "grid".to_string(),
                    "ui_bounds".to_string(),
                    "entity_ids".to_string(),
                ],
            )
            .unwrap()
            .unwrap();
            assert!(overlay.grid);
            assert_eq!(overlay.boxes.len(), 1);
            assert!(overlay.boxes[0].label.is_some());
        })
        .unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }
}
