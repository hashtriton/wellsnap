//! Windows fast path for repeated snapshots. Only devices and outputs survive a capture.
//! Desktop duplication starts on the hotkey and ends before we give the caller any pixels.
//! Anything unsupported or slow falls back to GDI in the caller.

use super::MonitorInfo;
use std::mem::MaybeUninit;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
use windows::core::Interface;

// One budget across any pointer-only updates and the GPU readback, not a fresh wait per update.
const WAIT: Duration = Duration::from_millis(60);

struct Output {
    rect: RECT,
    output: IDXGIOutput1,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

struct Cache {
    generation: u64,
    monitors: Vec<MonitorInfo>,
    outputs: Vec<Output>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache { generation: 0, monitors: Vec::new(), outputs: Vec::new() });

/// A generation belongs to exactly one display layout. Retire devices outside the lock. A worker
/// still creating a device or reading a screen cannot repopulate the cache after an idle release.
pub fn release() {
    let old = {
        let Ok(mut cache) = CACHE.lock() else { return };
        cache.generation = cache.generation.wrapping_add(1);
        cache.monitors.clear();
        std::mem::take(&mut cache.outputs)
    };
    drop(old);
}

pub fn prewarm(monitors: &[MonitorInfo]) {
    let (generation, old) = {
        let Ok(mut cache) = CACHE.lock() else { return };
        if cache.monitors == monitors {
            return;
        }
        cache.generation = cache.generation.wrapping_add(1);
        cache.monitors = monitors.to_vec();
        (cache.generation, std::mem::take(&mut cache.outputs))
    };
    let monitors = monitors.to_vec();
    let result = std::thread::Builder::new().name("display-devices".into()).spawn(move || {
        drop(old);
        let outputs = enumerate(&monitors, generation);
        if let Ok(mut cache) = CACHE.lock()
            && cache.generation == generation
        {
            cache.outputs = outputs;
        }
    });
    if result.is_err()
        && let Ok(mut cache) = CACHE.lock()
        && cache.generation == generation
    {
        cache.monitors.clear();
    }
}

/// Move the device out for exclusive use of its immediate context. Another request for the same
/// monitor uses GDI. Other monitors can duplicate concurrently, even on the same adapter.
pub fn try_capture(m: &MonitorInfo) -> Option<(u32, u32, Vec<u8>)> {
    let (generation, output) = {
        let mut cache = CACHE.try_lock().ok()?;
        let i = cache.outputs.iter().position(|o| matches_rect(o.rect, m))?;
        (cache.generation, cache.outputs.swap_remove(i))
    };
    let pixels = output.capture(m);
    let valid = output.current();
    let mut cache = CACHE.lock().ok()?;
    if cache.generation != generation {
        return None;
    }
    if !valid {
        cache.monitors.clear(); // Re-enumerate on the next prewarm, even for the same screen dimensions.
        return None;
    }
    cache.outputs.push(output);
    pixels.map(|rgba| (m.width, m.height, rgba))
}

fn matches_rect(r: RECT, m: &MonitorInfo) -> bool {
    r.left == m.x
        && r.top == m.y
        && r.right > r.left
        && r.bottom > r.top
        && r.right.abs_diff(r.left) == m.width
        && r.bottom.abs_diff(r.top) == m.height
}

fn matches_mode(mode: &DXGI_OUTDUPL_DESC, m: &MonitorInfo) -> bool {
    mode.Rotation == DXGI_MODE_ROTATION_IDENTITY
        && mode.ModeDesc.Format == DXGI_FORMAT_B8G8R8A8_UNORM
        && mode.ModeDesc.Width == m.width
        && mode.ModeDesc.Height == m.height
}

fn screen(output: &IDXGIOutput1) -> Option<RECT> {
    let desc = unsafe { output.GetDesc() }.ok()?;
    if !desc.AttachedToDesktop.as_bool() || desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
        return None;
    }
    // A cached DXGI output can outlive unplugging or rearranging the physical display.
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let active = unsafe { GetMonitorInfoW(desc.Monitor, &mut info) }.as_bool();
    (active && info.rcMonitor == desc.DesktopCoordinates).then_some(info.rcMonitor)
}

fn enumerate(monitors: &[MonitorInfo], generation: u64) -> Vec<Output> {
    let mut outputs = Vec::new();
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return outputs };
    for a in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(a) }) else { break };
        for i in 0.. {
            let Ok(output) = (unsafe { adapter.EnumOutputs(i) }) else { break };
            let Ok(output) = output.cast::<IDXGIOutput1>() else { continue };
            let Some(rect) = screen(&output) else { continue };
            if !monitors.iter().any(|m| matches_rect(rect, m)) || outputs.iter().any(|o: &Output| o.rect == rect) {
                continue;
            }
            if !CACHE.lock().is_ok_and(|cache| cache.generation == generation) {
                return Vec::new();
            }
            let (mut device, mut context) = (None, None);
            let result = unsafe {
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(0),
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            };
            if let (Ok(()), Some(device), Some(context)) = (result, device, context) {
                outputs.push(Output { rect, output, device, context });
            }
        }
    }
    outputs
}

impl Output {
    fn current(&self) -> bool {
        unsafe { self.device.GetDeviceRemovedReason() }.is_ok() && screen(&self.output) == Some(self.rect)
    }

    fn capture(&self, m: &MonitorInfo) -> Option<Vec<u8>> {
        if !self.current() {
            return None;
        }
        let deadline = Instant::now() + WAIT;
        let dup = unsafe { self.output.DuplicateOutput(&self.device) }.ok()?;
        let mode = unsafe { dup.GetDesc() };
        if !matches_mode(&mode, m) {
            return None;
        }
        loop {
            let remaining = deadline.checked_duration_since(Instant::now())?.as_millis() as u32;
            let (mut info, mut resource) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
            unsafe { dup.AcquireNextFrame(remaining, &mut info, &mut resource) }.ok()?;
            let frame = Acquired(Some(&dup));
            // The first successful acquisition can describe only a mouse update.
            if info.LastPresentTime == 0 {
                drop(resource);
                frame.finish()?;
                continue;
            }
            let texture = resource?.cast::<ID3D11Texture2D>().ok()?;
            let pixels = self.readback(&texture, m, deadline)?;
            drop(texture);
            frame.finish()?; // A desktop switch during readback can invalidate the frame.
            return Some(pixels);
        }
    }

    fn readback(&self, texture: &ID3D11Texture2D, m: &MonitorInfo, deadline: Instant) -> Option<Vec<u8>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        if desc.Width != m.width
            || desc.Height != m.height
            || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            || desc.ArraySize != 1
            || desc.MipLevels != 1
            || desc.SampleDesc.Count != 1
        {
            return None;
        }
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;
        let mut staging = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging)) }.ok()?;
        let staging = staging?;
        let ctx = &self.context;
        unsafe {
            ctx.CopyResource(&staging, texture);
            ctx.Flush();
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let flags = D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32;
        loop {
            match unsafe { ctx.Map(&staging, 0, D3D11_MAP_READ, flags, Some(&mut mapped)) } {
                Ok(()) => break,
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_micros(500));
                }
                Err(_) => return None,
            }
        }
        let _mapped = Mapped(ctx, &staging);
        let stride = mapped.RowPitch as usize;
        let row = (m.width as usize).checked_mul(4)?;
        let len = (m.height as usize).checked_sub(1)?.checked_mul(stride)?.checked_add(row)?;
        if mapped.pData.is_null() || stride < row || len > isize::MAX as usize {
            return None;
        }
        // SAFETY: the mapped BGRA texture stays readable until _mapped drops, after the copy joins
        // all workers. CopyResource initializes the pixels, but the row padding may be uninitialized.
        unsafe {
            let bytes = std::slice::from_raw_parts(mapped.pData.cast::<MaybeUninit<u8>>(), len);
            super::copy_bgra_rows(bytes, m.width, m.height, stride)
        }
    }
}

struct Acquired<'a>(Option<&'a IDXGIOutputDuplication>);

impl Acquired<'_> {
    fn finish(mut self) -> Option<()> {
        unsafe { self.0.take()?.ReleaseFrame() }.ok()
    }
}

impl Drop for Acquired<'_> {
    fn drop(&mut self) {
        if let Some(dup) = self.0 {
            let _ = unsafe { dup.ReleaseFrame() };
        }
    }
}

struct Mapped<'a>(&'a ID3D11DeviceContext, &'a ID3D11Texture2D);

impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        unsafe { self.0.Unmap(self.1, 0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_MODE_DESC, DXGI_MODE_ROTATION_ROTATE180,
    };

    fn left_screen() -> MonitorInfo {
        MonitorInfo { id: "1".into(), name: String::new(), x: -2560, y: -200, width: 2560, height: 1440, scale: 1.5 }
    }

    #[test]
    fn only_the_same_physical_screen_matches_even_at_mixed_dpi() {
        let m = left_screen();
        let left = RECT { left: -2560, top: -200, right: 0, bottom: 1240 };
        assert!(matches_rect(left, &m));
        assert!(!matches_rect(RECT { left: 0, right: 2560, ..left }, &m));
        assert!(!matches_rect(RECT { bottom: 1440, ..left }, &m));
    }

    #[test]
    fn rotated_resized_and_non_bgra_desktops_use_the_fallback() {
        let m = left_screen();
        let mut mode = DXGI_OUTDUPL_DESC {
            Rotation: DXGI_MODE_ROTATION_IDENTITY,
            ModeDesc: DXGI_MODE_DESC {
                Width: m.width,
                Height: m.height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(matches_mode(&mode, &m));
        assert!(!matches_mode(&DXGI_OUTDUPL_DESC { Rotation: DXGI_MODE_ROTATION_ROTATE180, ..mode }, &m));
        mode.ModeDesc.Width -= 1;
        assert!(!matches_mode(&mode, &m));
        mode.ModeDesc.Width = m.width;
        mode.ModeDesc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        assert!(!matches_mode(&mode, &m));
    }
}
