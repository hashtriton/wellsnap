//! GDI capture in physical pixels. CAPTUREBLT includes layered windows such as menus and tooltips.

use super::{CaptureError, Frame, MonitorInfo};
use std::mem::MaybeUninit;
use std::time::Instant;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, GetDC, HBITMAP, ReleaseDC, SRCCOPY, SelectObject,
};

/// An unselected GDI bitmap. For a cold selection the lower half holds the dimmed version of the top half.
pub struct Bitmap(HBITMAP);

// The capture thread flushes its drawing and deletes its DC before transferring exclusive ownership.
// The selector creates its own DC. No pixel pointer or DC ever crosses threads with the handle.
unsafe impl Send for Bitmap {}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

impl Bitmap {
    pub fn handle(&self) -> HBITMAP {
        self.0
    }

    fn new(w: i32, h: i32) -> Result<(Self, *mut u8), CaptureError> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let dib = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }
            .map_err(|e| CaptureError::Failed(format!("CreateDIBSection: {e}")))?;
        let bitmap = Self(dib);
        if bits.is_null() {
            return Err(CaptureError::Failed("DIB section unavailable".into()));
        }
        Ok((bitmap, bits.cast()))
    }
}

fn blit(m: &MonitorInfo, bitmap: &Bitmap) -> Result<(), CaptureError> {
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(CaptureError::Failed("GetDC failed".into()));
        }
        let mem = CreateCompatibleDC(Some(screen));
        let result = if mem.is_invalid() || SelectObject(mem, bitmap.handle().into()).is_invalid() {
            Err(CaptureError::Failed("no capture DC".into()))
        } else {
            BitBlt(mem, 0, 0, m.width as i32, m.height as i32, Some(screen), m.x, m.y, SRCCOPY | CAPTUREBLT)
                .and_then(|_| GdiFlush().ok())
                .map_err(|e| CaptureError::Failed(format!("BitBlt: {e}")))
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        result
    }
}

pub fn capture(m: &MonitorInfo, preview: bool) -> Result<(Frame, Option<Bitmap>), CaptureError> {
    #[cfg(all(feature = "bench", not(feature = "telemetry")))]
    let fixture = crate::overlay::bench::test_card(m);
    #[cfg(any(not(feature = "bench"), feature = "telemetry"))]
    let fixture = None;
    capture_inner(m, preview, fixture)
}

pub(crate) fn capture_inner(
    m: &MonitorInfo,
    preview: bool,
    fixture: Option<Frame>,
) -> Result<(Frame, Option<Bitmap>), CaptureError> {
    let started = Instant::now();
    let (width, height) = (m.width, m.height);
    let count = u64::from(width) * u64::from(height);
    if count == 0 || count > u64::from(u32::MAX) / 8 || count > isize::MAX as u64 / 8 {
        return Err(CaptureError::Failed(format!("invalid monitor rect {width}x{height}")));
    }
    let h = height as i32;
    let (bitmap, bits) = Bitmap::new(width as i32, if preview { h * 2 } else { h })?;
    if let Some(frame) = fixture {
        assert_eq!(frame.rgba.len(), count as usize * 4);
        for (i, &[r, g, b, _]) in frame.rgba.as_chunks::<4>().0.iter().enumerate() {
            unsafe {
                bits.cast::<[u8; 4]>().add(i).write([b, g, r, 255]);
            }
        }
    } else {
        blit(m, &bitmap)?;
    }
    // Top-down 32 bpp has no row padding. GDI has flushed and the original bitmap is no longer
    // selected into a DC. While the editor copy is made, shade the disjoint lower half in place.
    let len = count as usize * 4;
    let src = unsafe { std::slice::from_raw_parts(bits.cast_const(), len) };
    let rgba = std::thread::scope(|scope| {
        if preview {
            let dim = unsafe { std::slice::from_raw_parts_mut(bits.add(len).cast::<MaybeUninit<u8>>(), len) };
            for (dst, src) in dim.chunks_mut(8 << 20).zip(src.chunks(8 << 20)) {
                scope.spawn(move || {
                    for (dst, &v) in dst.iter_mut().zip(src) {
                        dst.write(((u16::from(v) * 3 + 2) / 5) as u8);
                    }
                });
            }
        }
        super::copy_bgra(src, width, height, width as usize * 4)
    })
    .ok_or_else(|| CaptureError::Failed("invalid DIB pixels".into()))?;
    let frame = Frame { width, height, rgba, capture_ms: started.elapsed().as_secs_f64() * 1000.0 };
    Ok((frame, preview.then_some(bitmap)))
}
