//! Crisp native Segoe UI GDI text rasterizer onto top-down BGRA8888 screenshot buffers (`rf-win`).
//!
//! Used when exporting annotated screenshots (Clipboard / Save PNG / Pin) so Text annotations
//! look razor-sharp in the final PNG.

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DT_LEFT, DT_NOPREFIX,
    DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, FONT_CHARSET, FW_SEMIBOLD, GetDC, HGDIOBJ,
    OUT_TT_PRECIS, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::core::w;

/// Draws crisp antialiased `Segoe UI` text onto a top-down BGRA8888 pixel buffer at `(x, y)`
/// with a subtle drop shadow for legibility on both light and dark captures.
pub fn draw_text_bgra(
    buf: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    text: &str,
    rgba: [u8; 4],
    font_size: f32,
) {
    if text.is_empty() || width == 0 || height == 0 || buf.len() < (width as usize) * (height as usize) * 4 {
        return;
    }
    let px_h = -(font_size.clamp(11.0, 96.0).round() as i32);
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return;
    }

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // Top-down matching our BGRA buffer
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return;
        };
        let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));
        let len = (width as usize) * (height as usize) * 4;
        if !bits.is_null() {
            // Seed DIB with current screenshot pixels so GDI antialiases directly over the real background
            std::ptr::copy_nonoverlapping(buf.as_ptr(), bits as *mut u8, len);

            let font = CreateFontW(
                px_h,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(0),
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let old_font = SelectObject(mem_dc, HGDIOBJ(font.0));
            SetBkMode(mem_dc, TRANSPARENT);

            let rx = x.round() as i32;
            let ry = y.round() as i32;
            // Subtle shadow for crisp readability
            let mut shadow_r = RECT { left: rx + 1, top: ry + 1, right: width as i32 - 4, bottom: height as i32 - 4 };
            SetTextColor(mem_dc, COLORREF(0x0010_1010));
            DrawTextW(mem_dc, &mut wide, &mut shadow_r, DT_LEFT | DT_NOPREFIX | DT_WORDBREAK);

            // Foreground text (COLORREF is 0x00BBGGRR)
            let cr = ((rgba[2] as u32) << 16) | ((rgba[1] as u32) << 8) | (rgba[0] as u32);
            let mut main_r = RECT { left: rx, top: ry, right: width as i32 - 4, bottom: height as i32 - 4 };
            SetTextColor(mem_dc, COLORREF(cr));
            DrawTextW(mem_dc, &mut wide, &mut main_r, DT_LEFT | DT_NOPREFIX | DT_WORDBREAK);

            SelectObject(mem_dc, old_font);
            let _ = DeleteObject(HGDIOBJ(font.0));

            let rendered = std::slice::from_raw_parts(bits as *const u8, len);
            buf[..len].copy_from_slice(rendered);
            // Restore opaque alpha on painted pixels (GDI zeroes alpha channel on touched pixels)
            for px in buf[..len].chunks_exact_mut(4) {
                if px[3] == 0 && (px[0] != 0 || px[1] != 0 || px[2] != 0) {
                    px[3] = 255;
                }
            }
        }
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
    }
}

/// Renders an entire annotated screenshot (optionally cropped) into a fresh BGRA `Frame`.
pub fn render_annotated_frame(
    base: &super::frame::Frame,
    doc: &rf_core::snip_annot::AnnotDoc,
) -> super::frame::Frame {
    let mut bgra = base.bgra.clone();
    rf_core::snip_annot::render_annotations_bgra(&mut bgra, base.width, base.height, &doc.items, draw_text_bgra);
    if let Some(crop) = doc.crop {
        if let Some((cropped, cw, ch)) = rf_core::snip_annot::crop_bgra(&bgra, base.width, base.height, crop) {
            return super::frame::Frame { width: cw, height: ch, bgra: cropped };
        }
    }
    super::frame::Frame { width: base.width, height: base.height, bgra }
}
