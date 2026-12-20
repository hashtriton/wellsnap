//! Temporary Windows selector. One top-down DIB contains the frozen frame above its dimmed copy.
//! WM_PAINT only blits from it. The DC belongs to the selector thread.

use crate::capture::{Bitmap, MonitorInfo};
use std::io::Write;
use windows::Win32::Foundation::{COLORREF, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::core::w;

const WHITE: COLORREF = COLORREF(0xffffff);
const ACCENT: COLORREF = COLORREF(0xff6633); // COLORREF is 0x00bbggrr.

pub(super) struct Surface {
    dc: HDC,
    bitmap: Bitmap,
    font: HFONT,
    width: i32,
    height: i32,
    scale: f64,
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            // Deleting the memory DC first deselects its bitmap.
            if !self.dc.is_invalid() {
                let _ = DeleteDC(self.dc);
            }
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font.into());
            }
        }
    }
}

impl Surface {
    pub(super) fn new(bitmap: Bitmap, m: &MonitorInfo) -> Result<Self, String> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut surface = Self {
                dc,
                bitmap,
                font: HFONT::default(),
                width: m.width as i32,
                height: m.height as i32,
                scale: m.scale,
            };
            if dc.is_invalid() || SelectObject(dc, surface.bitmap.handle().into()).is_invalid() {
                return Err("could not select the frozen screen bitmap".into());
            }
            surface.font = CreateFontW(
                -surface.px(12),
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe UI"),
            );
            Ok(surface)
        }
    }

    fn px(&self, n: i32) -> i32 {
        ((n as f64 * self.scale).round() as i32).max(1)
    }

    pub(super) fn paint(&self, dc: HDC, crop: Option<RECT>, pointer: Option<POINT>, loupe: bool) {
        let (w, h) = (self.width, self.height);
        let saved = unsafe { SaveDC(dc) };
        if saved == 0 {
            return;
        }
        unsafe {
            if !self.font.is_invalid() {
                SelectObject(dc, self.font.into());
            }
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, WHITE);
        }
        let blit = |x, y, width, height, offset| {
            if width > 0 && height > 0 {
                let _ = unsafe { BitBlt(dc, x, y, width, height, Some(self.dc), x, y + offset, SRCCOPY) };
            }
        };
        if let Some(r) = crop.filter(|r| r.right > r.left && r.bottom > r.top) {
            let (x, y, cw, ch) = (r.left, r.top, r.right - r.left, r.bottom - r.top);
            // Each pixel is written once, so the selected part never flashes dark during a drag.
            blit(0, 0, w, y, h);
            blit(0, y, x, ch, h);
            blit(r.right, y, w - r.right, ch, h);
            blit(0, r.bottom, w, h - r.bottom, h);
            blit(x, y, cw, ch, 0);
            self.outline(dc, r, ACCENT);
            let above = y - self.px(28);
            let top = if above >= 0 { above } else { y + self.px(4) };
            self.label(dc, x, top, format_args!("{cw} x {ch}"));
        } else {
            blit(0, 0, w, h, h);
        }
        if let Some(p) = pointer.filter(|_| loupe) {
            self.magnify(dc, p);
        }
        unsafe {
            let _ = RestoreDC(dc, saved);
        }
    }

    fn outline(&self, dc: HDC, mut rect: RECT, inner: COLORREF) {
        unsafe {
            let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
            for color in [inner, WHITE] {
                SetDCBrushColor(dc, color);
                for _ in 0..self.px(1) {
                    rect.left -= 1;
                    rect.right += 1;
                    rect.top -= 1;
                    rect.bottom += 1;
                    FrameRect(dc, &rect, brush);
                }
            }
        }
    }

    fn label(&self, dc: HDC, x: i32, y: i32, text: std::fmt::Arguments<'_>) {
        // Both labels are short ASCII strings. Format them without allocating on every mouse move.
        let mut bytes = [0u8; 40];
        let capacity = bytes.len();
        let mut rest = bytes.as_mut_slice();
        if rest.write_fmt(text).is_err() {
            return;
        }
        let len = capacity - rest.len();
        let text = &mut bytes[..len];
        let mut size = SIZE::default();
        unsafe {
            let _ = GetTextExtentPoint32A(dc, text, &mut size);
            let (w, h) = (size.cx + self.px(12), self.px(22));
            let (left, top) = (x.min(self.width - w).max(0), y.min(self.height - h).max(0));
            let mut rect = RECT { left, top, right: left + w, bottom: top + h };
            SetDCBrushColor(dc, COLORREF(0x1e1816));
            FillRect(dc, &rect, HBRUSH(GetStockObject(DC_BRUSH).0));
            DrawTextA(dc, text, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
    }

    fn magnify(&self, dc: HDC, p: POINT) {
        let (cx, cy) = (p.x.clamp(0, self.width - 1), p.y.clamp(0, self.height - 1));
        let cell = self.px(10);
        let size = 15 * cell;
        let gap = self.px(24);
        let place = |cursor: i32, extent: i32, limit: i32| {
            if cursor + gap + extent <= limit { cursor + gap } else { (cursor - gap - extent).max(0) }
        };
        let x = place(cx, size, self.width);
        let y = place(cy, size + self.px(28), self.height);
        let rect = RECT { left: x, top: y, right: x + size, bottom: y + size };
        // Clip the source explicitly at the screen edges, especially above the dimmed half of our DIB.
        let (sx, sy) = ((cx - 7).max(0), (cy - 7).max(0));
        let (sw, sh) = ((cx + 8).min(self.width) - sx, (cy + 8).min(self.height) - sy);
        let dx = x + (sx + 7 - cx) * cell;
        let dy = y + (sy + 7 - cy) * cell;
        let color = unsafe {
            if sw < 15 || sh < 15 {
                FillRect(dc, &rect, HBRUSH(GetStockObject(BLACK_BRUSH).0));
            }
            SetStretchBltMode(dc, COLORONCOLOR);
            let _ = StretchBlt(dc, dx, dy, sw * cell, sh * cell, Some(self.dc), sx, sy, sw, sh, SRCCOPY);
            FrameRect(dc, &rect, HBRUSH(GetStockObject(WHITE_BRUSH).0));
            GetPixel(self.dc, cx, cy).0
        };
        let (left, top) = (x + 7 * cell, y + 7 * cell);
        self.outline(dc, RECT { left, top, right: left + cell, bottom: top + cell }, COLORREF(0));
        let rgb = color.swap_bytes() >> 8;
        self.label(dc, x, y + size + self.px(6), format_args!("{cx}, {cy}   #{rgb:06X}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_preserves_rgb_inside_the_crop_and_dims_only_outside() {
        let m = MonitorInfo { id: "0".into(), name: "test".into(), x: 0, y: 0, width: 96, height: 96, scale: 1.0 };
        let build = || {
            let frame = crate::capture::Frame {
                width: 96,
                height: 96,
                rgba: [200, 100, 50, 255].repeat(96 * 96),
                capture_ms: 0.0,
            };
            let (f, bitmap) = crate::capture::capture_fixture(&m, true, Some(frame)).unwrap();
            assert_eq!(f.rgba[..4], [200, 100, 50, 255]);
            Surface::new(bitmap.unwrap(), &m).unwrap()
        };
        let source = build();
        let target = build();
        let crop = RECT { left: 20, top: 40, right: 80, bottom: 80 };
        source.paint(target.dc, Some(crop), None, false);
        unsafe {
            assert_eq!(GetPixel(target.dc, 20, 40), COLORREF(0x3264c8));
            assert_eq!(GetPixel(target.dc, 19, 40), ACCENT);
            assert_eq!(GetPixel(target.dc, 18, 40), WHITE);
            assert_eq!(GetPixel(target.dc, 90, 90), COLORREF(0x1e3c78));
        }
    }
}
