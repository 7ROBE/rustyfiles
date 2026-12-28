//! Pure-Rust background-rendered 2×2 Folder Thumbnail Collage (`rf-win::folder_collage`).
//!
//! Renders a crisp modern Fluent/Windows-style rounded folder preview holding up to 4 mini-thumbnails
//! (2×2 grid) of the images inside a folder, completely Explorer-free and without loading shell
//! thumbnail provider DLLs into this process.
//!
//! Used by the Desktop Cover's folder tiles (Milestone 6) on background worker threads only.

use std::path::{Path, PathBuf};

use crate::thumbs::Bgra;

/// Maximum directory entries inspected when searching a folder for previewable images.
const MAX_SCAN: usize = 64;

fn is_previewable_image(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "jfif" | "png" | "webp" | "bmp" | "gif" | "tif" | "tiff"
        )
    })
}

/// Finds up to 4 local, non-offline image files directly inside `dir` (sorted naturally).
pub fn find_preview_images(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in rd.flatten().take(MAX_SCAN) {
        let p = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        if !is_previewable_image(&p) {
            continue;
        }
        // Never trigger cloud hydration for OneDrive/iCloud online-only placeholders
        if crate::thumbs::is_online_only_path(&p) {
            continue;
        }
        found.push(p);
    }
    found.sort_by(|a, b| {
        let an = a.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
        let bn = b.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
        rf_core::sort::natural_cmp(&an, &bn)
    });
    found.truncate(4);
    found
}

/// Renders a 2×2 folder thumbnail preview card at `size × size` BGRA pixels if `dir` contains
/// at least one local image (and does not carry a custom `desktop.ini` folder icon).
/// Returns `None` for empty/non-image/custom-icon folders so they keep their regular folder icon.
pub fn render_folder_2x2(dir: &Path, size: u32) -> Option<Bgra> {
    let size = size.clamp(40, 256);
    if !dir.is_dir() {
        return None;
    }
    // Respect user-customized desktop.ini folder icons
    if crate::folder_custom::folder_icon(dir).is_some() {
        return None;
    }
    let files = find_preview_images(dir);
    if files.is_empty() {
        return None;
    }
    let cell_px = ((size as f32) * 0.42).round().max(16.0) as u32;
    let mut tiles: Vec<Bgra> = Vec::with_capacity(files.len());
    for f in &files {
        if let Some(b) = crate::look::decode::own_picture_thumbnail(f, cell_px) {
            if b.width > 0 && b.height > 0 {
                tiles.push(b);
            }
        }
        if tiles.len() >= 4 {
            break;
        }
    }
    if tiles.is_empty() {
        return None;
    }
    Some(compose_folder_card(size, &tiles))
}

/// Pure pixel compositor: draws a sleek rounded Fluent folder silhouette (warm golden-amber back tab +
/// frosted front plate) containing up to 4 center-cropped rounded thumbnails in a crisp 2×2 grid.
pub fn compose_folder_card(size: u32, tiles: &[Bgra]) -> Bgra {
    let s = size.clamp(32, 256);
    let mut buf = vec![0u8; (s as usize) * (s as usize) * 4];
    let sf = s as f32;

    // 1. Back folder tab (top-left) + back folder body (warm Fluent amber)
    let pad_x = (sf * 0.05).round();
    let tab_top = (sf * 0.08).round();
    let tab_w = (sf * 0.44).round();
    let tab_h = (sf * 0.16).round();
    let body_top = (sf * 0.17).round();
    let body_bot = (sf * 0.94).round();
    let body_r = (sf * 0.10).clamp(4.0, 18.0);
    let tab_r = (sf * 0.06).clamp(3.0, 10.0);

    fill_rounded_rect(&mut buf, s, s, pad_x, tab_top, tab_w, tab_h + tab_r, tab_r, [36, 152, 224, 245]); // warm amber BGRA
    fill_rounded_rect(
        &mut buf,
        s,
        s,
        pad_x,
        body_top,
        sf - pad_x * 2.0,
        body_bot - body_top,
        body_r,
        [52, 186, 248, 252],
    );

    // Subtle dark inner tray behind the 2×2 photo tiles so thumbnails pop cleanly
    let inner_l = (sf * 0.10).round();
    let inner_t = (sf * 0.23).round();
    let inner_w = sf - inner_l * 2.0;
    let inner_h = (sf * 0.65).round();
    fill_rounded_rect(
        &mut buf,
        s,
        s,
        inner_l,
        inner_t,
        inner_w,
        inner_h,
        (body_r * 0.65).max(3.0),
        [34, 38, 46, 228],
    );

    // 2. Place 1..4 thumbnails in a balanced 2×2 grid inside the inner tray
    let gap = (sf * 0.032).clamp(2.0, 6.0);
    let cell_w = ((inner_w - gap * 3.0) * 0.5).max(6.0);
    let cell_h = ((inner_h - gap * 3.0) * 0.5).max(6.0);
    let tile_r = (sf * 0.045).clamp(2.0, 7.0);

    if tiles.len() == 1 {
        // Single image fills the whole preview tray cleanly
        blit_cover_rounded(
            &mut buf,
            s,
            s,
            &tiles[0],
            inner_l + gap,
            inner_t + gap,
            inner_w - gap * 2.0,
            inner_h - gap * 2.0,
            tile_r,
        );
    } else {
        for (idx, tile) in tiles.iter().take(4).enumerate() {
            let col = (idx % 2) as f32;
            let row = (idx / 2) as f32;
            let tx = inner_l + gap + col * (cell_w + gap);
            let ty = inner_t + gap + row * (cell_h + gap);
            blit_cover_rounded(&mut buf, s, s, tile, tx, ty, cell_w, cell_h, tile_r);
        }
    }

    // 3. Subtle translucent golden lip across the bottom edge so it still reads unmistakably as a folder
    let lip_h = (sf * 0.08).clamp(3.0, 14.0);
    fill_rounded_rect(
        &mut buf,
        s,
        s,
        pad_x,
        body_bot - lip_h,
        sf - pad_x * 2.0,
        lip_h,
        (body_r * 0.5).max(2.0),
        [44, 174, 245, 220],
    );

    Bgra { width: s, height: s, data: buf }
}

fn sdf_rounded_rect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let r = r.min(w * 0.5).min(h * 0.5);
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let qx = (px - cx).abs() - (w * 0.5 - r);
    let qy = (py - cy).abs() - (h * 0.5 - r);
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

#[inline]
fn blend_bgra(buf: &mut [u8], idx: usize, src: [u8; 4], cov: f32) {
    let sa = (src[3] as f32 / 255.0) * cov.clamp(0.0, 1.0);
    if sa <= 0.001 {
        return;
    }
    let da = buf[idx + 3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.001 {
        return;
    }
    for c in 0..3 {
        let num = src[c] as f32 * sa + buf[idx + c] as f32 * da * (1.0 - sa);
        buf[idx + c] = (num / out_a).round().clamp(0.0, 255.0) as u8;
    }
    buf[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn fill_rounded_rect(buf: &mut [u8], w: u32, h: u32, rx: f32, ry: f32, rw: f32, rh: f32, rad: f32, bgra: [u8; 4]) {
    let x0 = (rx - 1.0).floor().clamp(0.0, w as f32) as u32;
    let y0 = (ry - 1.0).floor().clamp(0.0, h as f32) as u32;
    let x1 = (rx + rw + 1.0).ceil().clamp(0.0, w as f32) as u32;
    let y1 = (ry + rh + 1.0).ceil().clamp(0.0, h as f32) as u32;
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let d = sdf_rounded_rect(px, py, rx, ry, rw, rh, rad);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
                blend_bgra(buf, idx, bgra, cov);
            }
        }
    }
}

/// Center-crops (`object-fit: cover`) `src` into rounded box `(dx, dy, dw, dh)` on `dst` with bilinear sampling.
#[allow(clippy::too_many_arguments)]
fn blit_cover_rounded(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src: &Bgra,
    dx: f32,
    dy: f32,
    dw: f32,
    dh: f32,
    rad: f32,
) {
    if src.width == 0 || src.height == 0 || dw <= 1.0 || dh <= 1.0 || src.data.len() < (src.width * src.height * 4) as usize {
        return;
    }
    let sw = src.width as f32;
    let sh = src.height as f32;
    let scale = (dw / sw).max(dh / sh);
    let vis_w = dw / scale;
    let vis_h = dh / scale;
    let crop_x = (sw - vis_w) * 0.5;
    let crop_y = (sh - vis_h) * 0.5;

    let x0 = (dx - 1.0).floor().clamp(0.0, dst_w as f32) as u32;
    let y0 = (dy - 1.0).floor().clamp(0.0, dst_h as f32) as u32;
    let x1 = (dx + dw + 1.0).ceil().clamp(0.0, dst_w as f32) as u32;
    let y1 = (dy + dh + 1.0).ceil().clamp(0.0, dst_h as f32) as u32;

    for y in y0..y1 {
        let py = y as f32 + 0.5;
        let v = ((py - dy) / dh).clamp(0.0, 1.0);
        let sy = (crop_y + v * vis_h).clamp(0.0, sh - 1.001);
        let sy0 = sy.floor() as u32;
        let sy1 = (sy0 + 1).min(src.height - 1);
        let fy = sy - sy0 as f32;
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let d = sdf_rounded_rect(px, py, dx, dy, dw, dh, rad);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let u = ((px - dx) / dw).clamp(0.0, 1.0);
            let sx = (crop_x + u * vis_w).clamp(0.0, sw - 1.001);
            let sx0 = sx.floor() as u32;
            let sx1 = (sx0 + 1).min(src.width - 1);
            let fx = sx - sx0 as f32;

            let i00 = ((sy0 * src.width + sx0) * 4) as usize;
            let i10 = ((sy0 * src.width + sx1) * 4) as usize;
            let i01 = ((sy1 * src.width + sx0) * 4) as usize;
            let i11 = ((sy1 * src.width + sx1) * 4) as usize;
            let mut sample = [0u8; 4];
            for c in 0..4 {
                let top = src.data[i00 + c] as f32 * (1.0 - fx) + src.data[i10 + c] as f32 * fx;
                let bot = src.data[i01 + c] as f32 * (1.0 - fx) + src.data[i11 + c] as f32 * fx;
                sample[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
            let dst_idx = ((y as usize) * (dst_w as usize) + (x as usize)) * 4;
            blend_bgra(dst, dst_idx, sample, cov);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_tile(b: u8, g: u8, r: u8) -> Bgra {
        let mut data = vec![0u8; 16 * 16 * 4];
        for px in data.chunks_exact_mut(4) {
            px.copy_from_slice(&[b, g, r, 255]);
        }
        Bgra { width: 16, height: 16, data }
    }

    #[test]
    fn compose_folder_card_places_four_distinct_tiles_with_transparent_corners() {
        let tiles = [
            solid_tile(255, 0, 0),   // Blue (top-left)
            solid_tile(0, 255, 0),   // Green (top-right)
            solid_tile(0, 0, 255),   // Red (bottom-left)
            solid_tile(0, 255, 255), // Yellow (bottom-right)
        ];
        let out = compose_folder_card(96, &tiles);
        assert_eq!((out.width, out.height), (96, 96));
        assert_eq!(out.data.len(), 96 * 96 * 4);
        // Top-right corner outside folder silhouette stays transparent
        let corner_a = out.data[((2 * 96 + 93) * 4) + 3];
        assert_eq!(corner_a, 0, "outside folder silhouette must stay transparent");
        // Sample center of top-left tile (~x=30, y=38) -> predominantly blue
        let tl = &out.data[((38 * 96 + 30) * 4)..((38 * 96 + 30) * 4 + 4)];
        assert!(tl[0] > 200 && tl[2] < 40 && tl[3] == 255, "top-left blue tile: {tl:?}");
        // Sample center of bottom-right tile (~x=66, y=68) -> predominantly yellow (G+R)
        let br = &out.data[((68 * 96 + 66) * 4)..((68 * 96 + 66) * 4 + 4)];
        assert!(br[1] > 200 && br[2] > 200 && br[0] < 40 && br[3] == 255, "bottom-right yellow tile: {br:?}");
    }
}
