//! Native canvas channel display. Adapted from PhotoCraft v0.7.0's
//! ui-egui/channel_view.rs, MIT OR Apache-2.0 (see src/shared/core/licenses/photocraft).
//! Overlay coverage is display state; exported/project composites stay untouched.
use photocraft_engine::{
    DocState,
    channel_cmds::color_count,
    doc::{AlphaChannel, ColorMode, Surface},
    mask_view_cmds::{self, MaskViewMode},
};
use photocraft_raster::{from_rgba, to_rgba};

fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}
fn samples(surface: &Surface, width: u32, height: u32, mut row: impl FnMut(usize, &[f32])) {
    let mut values = vec![0.0; width as usize];
    for y in 0..height {
        surface.sample_row_strided(y as i32, 0, 1, 0, &mut values);
        row(y as usize * width as usize, &values);
    }
}
fn grayscale(surface: &Surface, width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![0; width as usize * height as usize * 4];
    samples(surface, width, height, |offset, values| {
        for (x, &value) in values.iter().enumerate() {
            let value = byte(value);
            out[(offset + x) * 4..(offset + x) * 4 + 4]
                .copy_from_slice(&[value, value, value, 255]);
        }
    });
    out
}
fn tint(
    out: &mut [u8],
    surface: &Surface,
    width: u32,
    height: u32,
    color: [f32; 3],
    opacity: f32,
    coverage: impl Fn(f32) -> f32,
) {
    samples(surface, width, height, |offset, values| {
        for (x, &value) in values.iter().enumerate() {
            let pixel = &mut out[(offset + x) * 4..(offset + x) * 4 + 4];
            let overlay = (coverage(value.clamp(0.0, 1.0)) * opacity).clamp(0.0, 1.0);
            let base = pixel[3] as f32 / 255.0;
            let alpha = overlay + base * (1.0 - overlay);
            if alpha > 0.0 {
                for k in 0..3 {
                    pixel[k] = byte(
                        (color[k] * overlay + pixel[k] as f32 / 255.0 * base * (1.0 - overlay))
                            / alpha,
                    );
                }
            }
            pixel[3] = byte(alpha);
        }
    });
}
pub(super) fn render(state: &DocState, in_color: bool) -> Vec<u8> {
    let doc = &state.doc;
    let view = &state.channel_view;
    let (width, height) = (doc.size.width, doc.size.height);
    let layer_mask = mask_view_cmds::current(state).and_then(|v| {
        doc.layer(v.layer)
            .and_then(|l| l.mask.as_ref())
            .map(|m| (m, v.mode))
    });
    if let Some((mask, MaskViewMode::Gray)) = layer_mask {
        return grayscale(&mask.surface, width, height);
    }
    let mut composite = photocraft_compose::render(doc, doc.bounds())
        .to_rgba8()
        .pixels;
    if view.is_plain(doc) {
        return composite;
    }
    let colors = color_count(doc);
    let visible = view.visible_colors(colors);
    let mut overlays: Vec<_> = (0..doc.channels.len())
        .filter(|i| view.alpha_shown(*i))
        .map(|i| &doc.channels[i])
        .collect();
    let mut solo_quick = false;
    let mut solo_mask = false;
    if visible == 0 {
        if !overlays.is_empty() {
            composite = grayscale(&overlays.remove(0).surface, width, height);
        } else if let Some(quick) = doc.quick_mask.as_ref().filter(|_| !view.quick_mask_hidden) {
            solo_quick = true;
            composite = grayscale(&quick.surface, width, height);
        } else if let Some((mask, _)) = layer_mask {
            solo_mask = true;
            composite = grayscale(&mask.surface, width, height);
        } else if let Some(mask) = state
            .active_layer
            .and_then(|id| doc.layer(id))
            .and_then(|l| l.mask.as_ref())
        {
            solo_mask = true;
            composite = grayscale(&mask.surface, width, height);
        }
    } else if visible < colors {
        let fmt = doc.pixel_format();
        let shown: Vec<_> = (0..colors).filter(|k| view.color_visible(*k)).collect();
        for pixel in composite.chunks_exact_mut(4) {
            let a = pixel[3] as f32 / 255.0;
            // Photoshop's channel views read the composite over white.
            let rgba = [
                pixel[0] as f32 / 255.0 * a + 1.0 - a,
                pixel[1] as f32 / 255.0 * a + 1.0 - a,
                pixel[2] as f32 / 255.0 * a + 1.0 - a,
                1.0,
            ];
            let mut native = from_rgba(&fmt, rgba);
            if shown.len() == 1 && !in_color {
                let value = native[shown[0]];
                let gray = byte(if fmt.mode == ColorMode::Cmyk {
                    1.0 - value
                } else {
                    value
                });
                pixel.copy_from_slice(&[gray, gray, gray, 255]);
            } else {
                for (k, value) in native[..colors].iter_mut().enumerate() {
                    if !view.color_visible(k) {
                        *value = if fmt.mode == ColorMode::Lab && (k > 0 || in_color) {
                            0.5
                        } else {
                            0.0
                        };
                    }
                }
                let rgba = to_rgba(&fmt, &native);
                pixel.copy_from_slice(&[byte(rgba[0]), byte(rgba[1]), byte(rgba[2]), 255]);
            }
        }
    }
    for channel in overlays.into_iter().chain(
        doc.quick_mask
            .as_ref()
            .filter(|_| !view.quick_mask_hidden && !solo_quick),
    ) {
        let (color, opacity) = channel
            .spot
            .map_or((channel.color, channel.opacity), |(ink, solidity)| {
                (ink, 0.5 + 0.5 * solidity)
            });
        tint(
            &mut composite,
            &channel.surface,
            width,
            height,
            color.to_rgb(),
            opacity,
            |value| channel.overlay_coverage(value),
        );
    }
    if !solo_mask && let Some((mask, MaskViewMode::Overlay)) = layer_mask {
        tint(
            &mut composite,
            &mask.surface,
            width,
            height,
            AlphaChannel::DEFAULT_COLOR.to_rgb(),
            0.5,
            |value| 1.0 - value,
        );
    }
    composite
}
