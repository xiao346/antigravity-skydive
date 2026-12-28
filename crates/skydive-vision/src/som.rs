//! In-memory Set-of-Mark (SoM) badge rendering, smart downscaling, and fast JPEG/PNG encoding.
//!
//! Renders crisp numbered `[1] [2] [3]` badges exclusively onto the IN-MEMORY image copy
//! sent to the multimodal brain — the user's real desktop remains 100% untouched!
//! Uses a built-in 5x7 pixel bitmap font so zero external font files are needed.

use crate::capture::CapturedFrame;
use crate::VisionError;
use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ImageEncoder, Rgb, RgbImage};
use skydive_protocol::{ScreenPoint, UiElementNode};
use std::io::Cursor;

/// Encoded downscaled image (with optional in-memory SoM badges) ready for brain transmission.
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    pub mime: String,
    pub base64: String,
    pub scale_x: f64,
    pub scale_y: f64,
}

/// Look up a `UiElementNode` by its 1-based `som_id`.
pub fn lookup_som_element(elements: &[UiElementNode], som_id: u32) -> Option<&UiElementNode> {
    elements.iter().find(|e| e.som_id == som_id)
}

/// Look up the physical screen center coordinates (`ScreenPoint`) of a 1-based `som_id`.
pub fn lookup_som_center(elements: &[UiElementNode], som_id: u32) -> Option<ScreenPoint> {
    lookup_som_element(elements, som_id).map(|e| e.rect.center())
}

/// Build a compact text manifest of interactive UI elements for fast text-only brain turns.
pub fn format_elements_compact(elements: &[UiElementNode]) -> String {
    let mut out = String::with_capacity(elements.len() * 48);
    for el in elements {
        let center = el.rect.center();
        let focus_mark = if el.focused { " *focused" } else { "" };
        let disabled_mark = if !el.enabled { " *disabled" } else { "" };
        out.push_str(&format!(
            "[{}] {} \"{}\" center=({},{}) rect=({},{},{}x{}){}{}\n",
            el.som_id,
            el.role,
            el.name,
            center.x,
            center.y,
            el.rect.x,
            el.rect.y,
            el.rect.width,
            el.rect.height,
            focus_mark,
            disabled_mark
        ));
    }
    out
}

/// Fast zero-clone RGBA8 -> downscaled RGB8 bilinear resampler (skips unused alpha channel
/// and eliminates the full-frame 8.3 MB RGBA clone previously done before `imageops::resize`).
fn downscale_rgba_to_rgb(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<RgbImage, VisionError> {
    let expected = (src_w as usize)
        .saturating_mul(src_h as usize)
        .saturating_mul(4);
    if src_w == 0 || src_h == 0 || rgba.len() < expected {
        return Err(VisionError::EncodeFailed(format!(
            "frame buffer size mismatch: len={} for {}x{}",
            rgba.len(),
            src_w,
            src_h
        )));
    }

    let mut rgb = RgbImage::new(dst_w, dst_h);
    let dst_raw = rgb.as_mut();

    if dst_w == src_w && dst_h == src_h {
        for (dst, src) in dst_raw
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(rgba[..expected].as_chunks::<4>().0.iter())
        {
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
        }
        return Ok(rgb);
    }

    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let max_x = sw - 1;
    let max_y = sh - 1;

    // Precompute horizontal source indices and 8-bit fractional weights once per frame.
    let mut x_map: Vec<(usize, usize, u32)> = Vec::with_capacity(dw);
    for dx in 0..dw {
        let sx_f = ((dx as f64 + 0.5) * (sw as f64) / (dw as f64) - 0.5).clamp(0.0, max_x as f64);
        let x0 = sx_f.floor() as usize;
        let x1 = (x0 + 1).min(max_x);
        let wx = ((sx_f - x0 as f64) * 256.0).round() as u32;
        x_map.push((x0 * 4, x1 * 4, wx));
    }

    for dy in 0..dh {
        let sy_f = ((dy as f64 + 0.5) * (sh as f64) / (dh as f64) - 0.5).clamp(0.0, max_y as f64);
        let y0 = sy_f.floor() as usize;
        let y1 = (y0 + 1).min(max_y);
        let wy = ((sy_f - y0 as f64) * 256.0).round() as u32;
        let inv_wy = 256 - wy;

        let row0 = &rgba[y0 * sw * 4..(y0 + 1) * sw * 4];
        let row1 = &rgba[y1 * sw * 4..(y1 + 1) * sw * 4];
        let dst_row = &mut dst_raw[dy * dw * 3..(dy + 1) * dw * 3];

        for (dx, &(x0, x1, wx)) in x_map.iter().enumerate() {
            let inv_wx = 256 - wx;
            let w00 = inv_wx * inv_wy;
            let w10 = wx * inv_wy;
            let w01 = inv_wx * wy;
            let w11 = wx * wy;
            let out_idx = dx * 3;
            for c in 0..3 {
                let p00 = row0[x0 + c] as u32;
                let p10 = row0[x1 + c] as u32;
                let p01 = row1[x0 + c] as u32;
                let p11 = row1[x1 + c] as u32;
                let val = (p00 * w00 + p10 * w10 + p01 * w01 + p11 * w11 + 32768) >> 16;
                dst_row[out_idx + c] = val as u8;
            }
        }
    }

    Ok(rgb)
}

/// Render downscaled in-memory RGB buffer with crisp `[1] [2] [3]` SoM overlays.
pub fn render_som_rgb_buffer(
    frame: &CapturedFrame,
    elements: &[UiElementNode],
    max_width: u32,
) -> Result<(RgbImage, f64, f64), VisionError> {
    let target_w = if max_width > 0 && frame.width > max_width {
        max_width
    } else {
        frame.width.max(1)
    };
    let target_h = if target_w < frame.width {
        ((frame.height as f64) * (target_w as f64) / (frame.width as f64))
            .round()
            .max(1.0) as u32
    } else {
        frame.height.max(1)
    };

    let mut rgb = downscale_rgba_to_rgb(&frame.rgba, frame.width, frame.height, target_w, target_h)?;

    let scale_x = (target_w as f64) / (frame.width.max(1) as f64);
    let scale_y = (target_h as f64) / (frame.height.max(1) as f64);

    let mut placed_badges: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(elements.len());

    for el in elements {
        let rx = (((el.rect.x - frame.origin_x) as f64) * scale_x).round() as i32;
        let ry = (((el.rect.y - frame.origin_y) as f64) * scale_y).round() as i32;
        let rw = ((el.rect.width as f64) * scale_x).round().max(2.0) as i32;
        let rh = ((el.rect.height as f64) * scale_y).round().max(2.0) as i32;

        // Skip elements completely outside this monitor's captured frame.
        if rx + rw <= 0 || ry + rh <= 0 || rx >= target_w as i32 || ry >= target_h as i32 {
            continue;
        }

        let badge_color = role_accent_color(&el.role);
        draw_rect_outline(&mut rgb, rx, ry, rw, rh, badge_color);

        let label = format!("[{}]", el.som_id);
        let glyph_scale = 2i32; // 5x7 * 2 => 10x14 crisp digits, clearly legible at 1280x720 Q78
        let char_w = 5 * glyph_scale;
        let char_h = 7 * glyph_scale;
        let spacing = glyph_scale;
        let pad_x = 4i32;
        let pad_y = 3i32;
        let badge_w = (label.len() as i32) * (char_w + spacing) - spacing + pad_x * 2;
        let badge_h = char_h + pad_y * 2;

        // Default anchor: slightly overlapping top-left corner of element box.
        let mut bx = rx.clamp(1, (target_w as i32 - badge_w - 1).max(1));
        let mut by = (ry - badge_h / 2).clamp(1, (target_h as i32 - badge_h - 1).max(1));

        // Lightweight collision nudging so adjacent toolbar badges don't hide each other.
        for _ in 0..4 {
            if !overlaps_any(&placed_badges, bx, by, badge_w, badge_h) {
                break;
            }
            let try_down = (by + badge_h + 2).min((target_h as i32 - badge_h - 1).max(1));
            if !overlaps_any(&placed_badges, bx, try_down, badge_w, badge_h) {
                by = try_down;
                break;
            }
            let try_right = (bx + badge_w + 2).min((target_w as i32 - badge_w - 1).max(1));
            if !overlaps_any(&placed_badges, try_right, by, badge_w, badge_h) {
                bx = try_right;
                break;
            }
            by = try_down;
        }

        placed_badges.push((bx, by, badge_w, badge_h));
        draw_badge(&mut rgb, bx, by, badge_w, badge_h, &label, glyph_scale, badge_color);
    }

    Ok((rgb, scale_x, scale_y))
}

/// Downscale frame to `<= max_width`, annotate in-memory with SoM badges, and encode as fast JPEG (e.g. Q78).
pub fn render_som_image(
    frame: &CapturedFrame,
    elements: &[UiElementNode],
    max_width: u32,
    jpeg_quality: u8,
) -> Result<EncodedFrame, VisionError> {
    let (rgb, scale_x, scale_y) = render_som_rgb_buffer(frame, elements, max_width)?;
    let width = rgb.width();
    let height = rgb.height();

    let mut bytes = Vec::with_capacity((width * height / 6) as usize);
    let mut encoder = JpegEncoder::new_with_quality(&mut bytes, jpeg_quality.clamp(40, 98));
    encoder
        .encode(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
        .map_err(|e| VisionError::EncodeFailed(format!("JPEG encode failed: {e}")))?;

    let base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(EncodedFrame {
        width,
        height,
        bytes,
        mime: "image/jpeg".to_string(),
        base64,
        scale_x,
        scale_y,
    })
}

/// Lossless PNG variant of `render_som_image` (useful when crystal-clear text inspection is preferred).
pub fn render_som_image_png(
    frame: &CapturedFrame,
    elements: &[UiElementNode],
    max_width: u32,
) -> Result<EncodedFrame, VisionError> {
    let (rgb, scale_x, scale_y) = render_som_rgb_buffer(frame, elements, max_width)?;
    let width = rgb.width();
    let height = rgb.height();

    let mut bytes = Vec::new();
    let encoder = PngEncoder::new(Cursor::new(&mut bytes));
    encoder
        .write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
        .map_err(|e| VisionError::EncodeFailed(format!("PNG encode failed: {e}")))?;

    let base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(EncodedFrame {
        width,
        height,
        bytes,
        mime: "image/png".to_string(),
        base64,
        scale_x,
        scale_y,
    })
}

fn role_accent_color(role: &str) -> Rgb<u8> {
    match role {
        "Edit" | "Document" | "ComboBox" | "Slider" => Rgb([0, 128, 224]), // Vivid Blue
        "CheckBox" | "RadioButton" | "TabItem" => Rgb([16, 152, 92]),      // Emerald Green
        "Hyperlink" => Rgb([138, 63, 212]),                                // Vivid Violet
        _ => Rgb([220, 44, 56]),                                           // High-Contrast Crimson
    }
}

fn overlaps_any(boxes: &[(i32, i32, i32, i32)], x: i32, y: i32, w: i32, h: i32) -> bool {
    boxes.iter().any(|&(ox, oy, ow, oh)| {
        x < ox + ow && x + w > ox && y < oy + oh && y + h > oy
    })
}

fn put_pixel_clamped(img: &mut RgbImage, x: i32, y: i32, color: Rgb<u8>) {
    if x >= 0 && y >= 0 && (x as u32) < img.width() && (y as u32) < img.height() {
        img.put_pixel(x as u32, y as u32, color);
    }
}

fn draw_rect_outline(img: &mut RgbImage, x: i32, y: i32, w: i32, h: i32, color: Rgb<u8>) {
    let x1 = x;
    let y1 = y;
    let x2 = x + w - 1;
    let y2 = y + h - 1;
    for thickness in 0..2 {
        for px in (x1 - thickness)..=(x2 + thickness) {
            put_pixel_clamped(img, px, y1 - thickness, color);
            put_pixel_clamped(img, px, y2 + thickness, color);
        }
        for py in (y1 - thickness)..=(y2 + thickness) {
            put_pixel_clamped(img, x1 - thickness, py, color);
            put_pixel_clamped(img, x2 + thickness, py, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_badge(
    img: &mut RgbImage,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
    label: &str,
    scale: i32,
    bg: Rgb<u8>,
) {
    let border = Rgb([255, 255, 255]);
    let fg = Rgb([255, 255, 255]);
    let shadow = Rgb([18, 18, 22]);

    // 1px dark outer halo so white border pops on white web pages too.
    for px in (bx - 1)..=(bx + bw) {
        put_pixel_clamped(img, px, by - 1, shadow);
        put_pixel_clamped(img, px, by + bh, shadow);
    }
    for py in (by - 1)..=(by + bh) {
        put_pixel_clamped(img, bx - 1, py, shadow);
        put_pixel_clamped(img, bx + bw, py, shadow);
    }

    // Solid badge fill + crisp 1px white border.
    for py in by..(by + bh) {
        for px in bx..(bx + bw) {
            let is_edge = px == bx || px == bx + bw - 1 || py == by || py == by + bh - 1;
            put_pixel_clamped(img, px, py, if is_edge { border } else { bg });
        }
    }

    let mut cursor_x = bx + 4;
    let origin_y = by + 3;
    for ch in label.chars() {
        let glyph = glyph_5x7(ch);
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            put_pixel_clamped(
                                img,
                                cursor_x + col * scale + dx,
                                origin_y + (row as i32) * scale + dy,
                                fg,
                            );
                        }
                    }
                }
            }
        }
        cursor_x += 6 * scale;
    }
}

/// Built-in crisp 5x7 pixel font for SoM badge characters `[0-9]`.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        '[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
        ']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
        _ => [0; 7],
    }
}
