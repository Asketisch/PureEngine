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
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ScreenshotInfo {
    /// The PNG that was written.
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// Luminance preview, one character per sampled cell (newlines included).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ascii: Option<String>,
    /// Most common colors, most frequent first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colors: Option<Vec<ColorShare>>,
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
    if let Some(pending) = &ctx.session().pending {
        return Err(EngineError::invalid_state(pending.busy_message()));
    }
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
    complete_rev(image, path, preview, String::new(), 0)
}
pub fn complete_rev(
    image: Image,
    path: &Path,
    preview: bool,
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
    dynamic.save(path).map_err(|err: image::ImageError| {
        EngineError::io(path.display(), &std::io::Error::other(err.to_string()))
    })?;
    let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let (ascii, colors) = if preview {
        let rgba = dynamic.to_rgba8();
        (Some(ascii_preview(&rgba)), Some(dominant_colors(&rgba)))
    } else {
        (None, None)
    };
    let info = ScreenshotInfo {
        path: path.to_string_lossy().into_owned(),
        width,
        height,
        bytes,
        ascii,
        colors,
        session_id,
        world_rev,
    };
    serde_json::to_value(info)
        .map_err(|err| EngineError::internal(format!("encode screenshot info: {err}")))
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

fn dominant_colors(rgba: &image::RgbaImage) -> Vec<ColorShare> {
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
}
