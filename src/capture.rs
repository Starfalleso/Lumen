use std::cmp::{max, min};
use std::ffi::c_void;
use std::fs;
use std::io::Cursor;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::{Arc, Once};

use anyhow::{Context, Result, anyhow};
use gpui::{RenderImage};
use image::{Frame, ImageBuffer, ImageFormat, Rgba, RgbaImage};
use smallvec::SmallVec;
use windows::Win32::Foundation::{BOOL, HGLOBAL, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter,
    IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{
    BI_BITFIELDS, BITMAPINFO, BITMAPINFOHEADER, BITMAPV5HEADER, BitBlt, CAPTUREBLT,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GetDC, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW, ReleaseDC,
    SRCCOPY, SelectObject,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::Shell::{
    DROPFILES, FileOpenDialog, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PICKFOLDERS,
    IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, GetWindowTextW, IsIconic,
    IsWindowVisible, SetCursorPos, USER_DEFAULT_SCREEN_DPI, WS_EX_TOOLWINDOW,
};
use windows::core::{Interface, w};

static DPI_INIT: Once = Once::new();

/// Ensures per-monitor DPI v2 awareness is enabled once per process.
pub fn init_dpi_awareness() {
    DPI_INIT.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

/// Rectangle in physical desktop pixel coordinates (may be negative on secondary monitors).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PhysicalRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn from_points(x1: i32, y1: i32, x2: i32, y2: i32) -> Self {
        let left = min(x1, x2);
        let top = min(y1, y2);
        let right = max(x1, x2);
        let bottom = max(y1, y2);
        Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        }
    }

    pub fn right(self) -> i32 {
        self.x + self.width
    }

    pub fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub fn contains_point(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let left = max(self.x, other.x);
        let top = max(self.y, other.y);
        let right = min(self.right(), other.right());
        let bottom = min(self.bottom(), other.bottom());
        if right > left && bottom > top {
            Some(Self::new(left, top, right - left, bottom - top))
        } else {
            None
        }
    }

    pub fn clamp_to(self, bounds: Self) -> Option<Self> {
        self.intersect(bounds)
    }
}

/// Converts a logical coordinate within a monitor into a monitor-local physical pixel offset.
pub fn logical_to_physical(logical: f32, scale_factor: f32) -> i32 {
    (logical * scale_factor).round() as i32
}

/// Converts a monitor-local physical pixel coordinate into logical GPUI pixels.
pub fn physical_to_logical(physical: i32, scale_factor: f32) -> f32 {
    physical as f32 / scale_factor.max(0.5)
}

/// Snapshot of a single monitor's GPU framebuffer in top-down BGRA (`width * height * 4`).
#[derive(Debug, Clone)]
pub struct MonitorCapture {
    #[allow(dead_code)]
    pub device_name: String,
    pub bounds: PhysicalRect,
    #[allow(dead_code)]
    pub dpi: u32,
    pub scale_factor: f32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl MonitorCapture {
    /// Returns `[R, G, B, A]` for monitor-local physical coordinates `(lx, ly)`.
    pub fn pixel_rgba(&self, lx: i32, ly: i32) -> Option<[u8; 4]> {
        if lx < 0 || ly < 0 || lx >= self.width as i32 || ly >= self.height as i32 {
            return None;
        }
        let idx = ((ly as usize * self.width as usize) + lx as usize) * 4;
        let b = self.bgra[idx];
        let g = self.bgra[idx + 1];
        let r = self.bgra[idx + 2];
        let a = self.bgra[idx + 3];
        Some([r, g, b, a])
    }

    /// Formats the pixel at monitor-local `(lx, ly)` as `#RRGGBB`.
    #[allow(dead_code)]
    pub fn hex_color(&self, lx: i32, ly: i32) -> Option<String> {
        let [r, g, b, _] = self.pixel_rgba(lx, ly)?;
        Some(format_hex_rgb(r, g, b))
    }
}

pub fn format_hex_rgb(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Visible top-level window candidate in Z-order (front-most first).
#[derive(Debug, Clone)]
pub struct WindowCandidate {
    #[allow(dead_code)]
    pub hwnd: isize,
    #[allow(dead_code)]
    pub title: String,
    pub bounds: PhysicalRect,
}

/// Complete desktop snapshot captured before any overlay window is shown.
#[derive(Debug, Clone)]
pub struct FrozenDesktop {
    pub monitors: Vec<MonitorCapture>,
    pub windows: Vec<WindowCandidate>,
}

impl FrozenDesktop {
    /// Finds the topmost candidate window at desktop physical coordinate `(px, py)` clamped to `monitor_bounds`.
    pub fn window_at_point(
        &self,
        px: i32,
        py: i32,
        monitor_bounds: PhysicalRect,
    ) -> Option<PhysicalRect> {
        for win in &self.windows {
            if win.bounds.contains_point(px, py) {
                if let Some(clamped) = win.bounds.clamp_to(monitor_bounds) {
                    if clamped.width >= 16 && clamped.height >= 16 {
                        return Some(clamped);
                    }
                }
            }
        }
        None
    }
}

/// Captures all active monitors and enumerates visible top-level windows before overlay creation.
pub fn freeze_all_monitors() -> Result<FrozenDesktop> {
    init_dpi_awareness();
    let windows = enumerate_visible_windows();
    let monitor_infos = enumerate_monitors()?;
    if monitor_infos.is_empty() {
        return Err(anyhow!("no active monitors found"));
    }

    let mut dxgi_fallback: Option<Vec<(String, Vec<u8>)>> = None;

    let mut monitors = Vec::with_capacity(monitor_infos.len());
    for info in &monitor_infos {
        let bgra = match capture_monitor_gdi(info.bounds) {
            Ok(pixels) => pixels,
            Err(gdi_err) => {
                if dxgi_fallback.is_none() {
                    dxgi_fallback = Some(capture_monitors_dxgi(&monitor_infos).unwrap_or_default());
                }
                dxgi_fallback
                    .as_ref()
                    .and_then(|map| {
                        map.iter()
                            .find(|(name, _)| *name == info.device_name)
                            .map(|(_, buf)| buf.clone())
                    })
                    .with_context(|| {
                        format!(
                            "screen capture failed for {} (GDI: {gdi_err:#})",
                            info.device_name
                        )
                    })?
            }
        };

        monitors.push(MonitorCapture {
            device_name: info.device_name.clone(),
            bounds: info.bounds,
            dpi: info.dpi,
            scale_factor: info.dpi as f32 / USER_DEFAULT_SCREEN_DPI as f32,
            width: info.bounds.width as u32,
            height: info.bounds.height as u32,
            bgra,
        });
    }

    Ok(FrozenDesktop { monitors, windows })
}

#[derive(Debug, Clone)]
struct MonitorInfoEntry {
    device_name: String,
    bounds: PhysicalRect,
    dpi: u32,
}

fn enumerate_monitors() -> Result<Vec<MonitorInfoEntry>> {
    unsafe extern "system" fn enum_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<MonitorInfoEntry>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(hmonitor, &mut mi as *mut _ as *mut _) }.as_bool() {
            let r = mi.monitorInfo.rcMonitor;
            let width = r.right - r.left;
            let height = r.bottom - r.top;
            if width > 0 && height > 0 {
                let len = mi
                    .szDevice
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(mi.szDevice.len());
                let device_name = String::from_utf16_lossy(&mi.szDevice[..len]);

                let mut dpi_x = USER_DEFAULT_SCREEN_DPI;
                let mut dpi_y = USER_DEFAULT_SCREEN_DPI;
                let _ = unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };

                list.push(MonitorInfoEntry {
                    device_name,
                    bounds: PhysicalRect::new(r.left, r.top, width, height),
                    dpi: dpi_x.max(96),
                });
            }
        }
        BOOL(1)
    }

    let mut entries: Vec<MonitorInfoEntry> = Vec::new();
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut entries as *mut _ as isize),
        )
    };
    if !ok.as_bool() {
        return Err(anyhow!("EnumDisplayMonitors failed"));
    }
    Ok(entries)
}

fn enumerate_visible_windows() -> Vec<WindowCandidate> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<WindowCandidate>) };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return BOOL(1);
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }

            let mut cloaked: u32 = 0;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut c_void,
                size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                return BOOL(1);
            }

            let mut rect = RECT::default();
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut rect as *mut RECT as *mut c_void,
                size_of::<RECT>() as u32,
            )
            .is_err()
            {
                if GetWindowRect(hwnd, &mut rect).is_err() {
                    return BOOL(1);
                }
            }

            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            if width < 16 || height < 16 {
                return BOOL(1);
            }

            let mut buf = [0u16; 256];
            let len = GetWindowTextW(hwnd, &mut buf);
            let title = String::from_utf16_lossy(&buf[..len as usize]);
            if title == "Program Manager" || title == "Windows Input Experience" {
                return BOOL(1);
            }

            list.push(WindowCandidate {
                hwnd: hwnd.0 as isize,
                title,
                bounds: PhysicalRect::new(rect.left, rect.top, width, height),
            });
        }
        BOOL(1)
    }

    let mut windows = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut windows as *mut _ as isize));
    }
    windows
}

fn capture_monitors_dxgi(monitors: &[MonitorInfoEntry]) -> Result<Vec<(String, Vec<u8>)>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut results = Vec::new();

    let mut adapter_idx = 0u32;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(adapter_idx) } {
        adapter_idx += 1;

        let mut adapter_device: Option<(ID3D11Device, ID3D11DeviceContext)> = None;
        let mut output_idx = 0u32;
        while let Ok(output) = unsafe { adapter.EnumOutputs(output_idx) } {
            output_idx += 1;

            let desc = match unsafe { output.GetDesc() } {
                Ok(d) => d,
                Err(_) => continue,
            };
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let len = desc
                .DeviceName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.DeviceName.len());
            let device_name = String::from_utf16_lossy(&desc.DeviceName[..len]);

            let Some(mon) = monitors.iter().find(|m| m.device_name == device_name) else {
                continue;
            };

            if adapter_device.is_none() {
                if let Ok(pair) = create_d3d11_device(&adapter) {
                    adapter_device = Some(pair);
                } else {
                    break;
                }
            }
            let Some((ref device, ref context)) = adapter_device else {
                continue;
            };

            if let Ok(bgra) = duplicate_single_output(&output, device, context, mon.bounds) {
                results.push((device_name, bgra));
            }
        }
    }

    Ok(results)
}

fn create_d3d11_device(adapter: &IDXGIAdapter1) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let dxgi_adapter: IDXGIAdapter = adapter.cast()?;
    let feature_levels = [D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            Some(&dxgi_adapter),
            D3D_DRIVER_TYPE_UNKNOWN,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    Ok((
        device.ok_or_else(|| anyhow!("missing D3D11 device"))?,
        context.ok_or_else(|| anyhow!("missing D3D11 context"))?,
    ))
}

fn duplicate_single_output(
    output: &windows::Win32::Graphics::Dxgi::IDXGIOutput,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    expected_bounds: PhysicalRect,
) -> Result<Vec<u8>> {
    let output1: IDXGIOutput1 = output.cast()?;
    let duplication: IDXGIOutputDuplication = unsafe { output1.DuplicateOutput(device)? };

    let mut desktop_resource: Option<IDXGIResource> = None;
    let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();

    // Acquire up to 3 times; ignore empty frames where LastPresentTime == 0.
    let mut acquired = false;
    for attempt in 0..3 {
        let timeout_ms = if attempt == 0 { 50 } else { 30 };
        match unsafe { duplication.AcquireNextFrame(timeout_ms, &mut frame_info, &mut desktop_resource) } {
            Ok(()) => {
                if frame_info.LastPresentTime != 0 || frame_info.AccumulatedFrames > 0 {
                    acquired = true;
                    break;
                }
                desktop_resource = None;
                unsafe {
                    let _ = duplication.ReleaseFrame();
                }
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            Err(e) => return Err(e.into()),
        }
    }

    if !acquired {
        return Err(anyhow!("DXGI desktop duplication produced no updated frame"));
    }

    let copy_result = (|| -> Result<Vec<u8>> {
        let resource = desktop_resource.ok_or_else(|| anyhow!("missing DXGI desktop resource"))?;
        let src_tex: ID3D11Texture2D = resource.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_tex.GetDesc(&mut desc) };

        if desc.Width as i32 != expected_bounds.width
            || desc.Height as i32 != expected_bounds.height
            || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
        {
            return Err(anyhow!(
                "unexpected DXGI texture geometry {}x{} format {:?}",
                desc.Width,
                desc.Height,
                desc.Format
            ));
        }

        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;

        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging))? };
        let staging = staging.ok_or_else(|| anyhow!("failed to create staging texture"))?;

        let dst_res: ID3D11Resource = staging.cast()?;
        let src_res: ID3D11Resource = src_tex.cast()?;
        unsafe { context.CopyResource(&dst_res, &src_res) };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&dst_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };

        let w = desc.Width as usize;
        let h = desc.Height as usize;
        let row_bytes = w * 4;
        let mut bgra = vec![0u8; row_bytes * h];

        unsafe {
            let src_base = mapped.pData as *const u8;
            let src_pitch = mapped.RowPitch as usize;
            for row in 0..h {
                copy_nonoverlapping(
                    src_base.add(row * src_pitch),
                    bgra.as_mut_ptr().add(row * row_bytes),
                    row_bytes,
                );
            }
            context.Unmap(&dst_res, 0);
        }

        // Ensure opaque alpha for screen framebuffer pixels.
        for px in bgra.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Ok(bgra)
    })();

    unsafe {
        let _ = duplication.ReleaseFrame();
    }
    copy_result
}

fn capture_monitor_gdi(bounds: PhysicalRect) -> Result<Vec<u8>> {
    let w = bounds.width;
    let h = bounds.height;
    if w <= 0 || h <= 0 {
        return Err(anyhow!("invalid monitor bounds"));
    }

    unsafe {
        let hdc_screen = GetDC(None);
        if hdc_screen.is_invalid() {
            return Err(anyhow!("GetDC failed"));
        }
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        if hdc_mem.is_invalid() {
            let _ = ReleaseDC(None, hdc_screen);
            return Err(anyhow!("CreateCompatibleDC failed"));
        }

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB (BGRA)
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = null_mut();
        let hbitmap = CreateDIBSection(hdc_screen, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)?;
        let old_obj = SelectObject(hdc_mem, hbitmap);

        let blit_res = BitBlt(
            hdc_mem,
            0,
            0,
            w,
            h,
            hdc_screen,
            bounds.x,
            bounds.y,
            SRCCOPY | CAPTUREBLT,
        );

        let byte_len = (w as usize) * (h as usize) * 4;
        let mut bgra = vec![0u8; byte_len];
        if blit_res.is_ok() && !bits_ptr.is_null() {
            copy_nonoverlapping(bits_ptr as *const u8, bgra.as_mut_ptr(), byte_len);
            for px in bgra.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }

        SelectObject(hdc_mem, old_obj);
        let _ = DeleteObject(hbitmap);
        let _ = DeleteDC(hdc_mem);
        let _ = ReleaseDC(None, hdc_screen);

        blit_res.context("BitBlt failed")?;
        Ok(bgra)
    }
}

/// Crops a monitor-local `PhysicalRect` from `monitor`, returning straight RGBA pixels.
///
/// When `round_corners_radius` is `Some(r)`, applies smooth anti-aliased corner alpha masking
/// so rounded Windows 11 windows do not bleed underlying desktop pixels.
pub fn crop_region(
    monitor: &MonitorCapture,
    local_rect: PhysicalRect,
    round_corners_radius: Option<f32>,
) -> Result<RgbaImage> {
    let mon_local = PhysicalRect::new(0, 0, monitor.width as i32, monitor.height as i32);
    let clamped = local_rect
        .clamp_to(mon_local)
        .ok_or_else(|| anyhow!("selection outside monitor bounds"))?;
    if clamped.is_empty() {
        return Err(anyhow!("empty selection"));
    }

    let w = clamped.width as u32;
    let h = clamped.height as u32;
    let mut out = RgbaImage::new(w, h);
    let stride = monitor.width as usize;

    for row in 0..clamped.height {
        let src_y = (clamped.y + row) as usize;
        for col in 0..clamped.width {
            let src_x = (clamped.x + col) as usize;
            let idx = (src_y * stride + src_x) * 4;
            let b = monitor.bgra[idx];
            let g = monitor.bgra[idx + 1];
            let r = monitor.bgra[idx + 2];
            out.put_pixel(col as u32, row as u32, Rgba([r, g, b, 255]));
        }
    }

    if let Some(radius) = round_corners_radius {
        apply_rounded_corner_alpha_mask(&mut out, radius);
    }

    Ok(out)
}

/// Applies anti-aliased rounded-corner alpha masking to an `RgbaImage`.
pub fn apply_rounded_corner_alpha_mask(img: &mut RgbaImage, radius: f32) {
    let w = img.width() as f32;
    let h = img.height() as f32;
    let r = radius.min(w * 0.5).min(h * 0.5);
    if r <= 0.5 {
        return;
    }

    let ri = r.ceil() as u32;
    let width = img.width();
    let height = img.height();

    for y in 0..height {
        // Only corner rows need SDF evaluation.
        if y >= ri && y < height.saturating_sub(ri) {
            continue;
        }
        for x in 0..width {
            if x >= ri && x < width.saturating_sub(ri) {
                continue;
            }
            let cx = if (x as f32) < r {
                r - 0.5
            } else {
                w - r - 0.5
            };
            let cy = if (y as f32) < r {
                r - 0.5
            } else {
                h - r - 0.5
            };
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt() - r;
            if dist > 0.5 {
                let px = img.get_pixel_mut(x, y);
                px.0[3] = 0;
            } else if dist > -0.5 {
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let px = img.get_pixel_mut(x, y);
                px.0[3] = (px.0[3] as f32 * cov).round() as u8;
            }
        }
    }
}

/// Copies an `RgbaImage` to the Windows clipboard in both `CF_DIBV5` and `"PNG"` formats.
pub fn copy_image_to_clipboard(img: &RgbaImage) -> Result<()> {
    let w = img.width() as i32;
    let h = img.height() as i32;
    if w <= 0 || h <= 0 {
        return Err(anyhow!("cannot copy empty image"));
    }

    // Encode PNG bytes for alpha-preserving apps.
    let mut png_bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .context("encoding PNG for clipboard")?;

    // Build CF_DIBV5 (bottom-up BGRA for broad app compatibility).
    let header_size = size_of::<BITMAPV5HEADER>();
    let pixel_bytes = (w as usize) * (h as usize) * 4;
    let mut dib = vec![0u8; header_size + pixel_bytes];
    let header = BITMAPV5HEADER {
        bV5Size: header_size as u32,
        bV5Width: w,
        bV5Height: h,
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: pixel_bytes as u32,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        bV5CSType: 0x5769_6E20, // LCS_WINDOWS_COLOR_SPACE
        ..Default::default()
    };

    unsafe {
        copy_nonoverlapping(&header as *const _ as *const u8, dib.as_mut_ptr(), header_size);
    }
    let dst_pixels = &mut dib[header_size..];
    for y in 0..(h as usize) {
        let src_y = (h as usize - 1) - y;
        for x in 0..(w as usize) {
            let p = img.get_pixel(x as u32, src_y as u32).0;
            let idx = (y * w as usize + x) * 4;
            dst_pixels[idx] = p[2];
            dst_pixels[idx + 1] = p[1];
            dst_pixels[idx + 2] = p[0];
            dst_pixels[idx + 3] = p[3];
        }
    }

    unsafe {
        OpenClipboard(None).context("OpenClipboard failed")?;
        let res = (|| -> Result<()> {
            EmptyClipboard().context("EmptyClipboard failed")?;

            let png_fmt = RegisterClipboardFormatW(w!("PNG"));
            if png_fmt != 0 {
                set_clipboard_bytes(png_fmt, &png_bytes)?;
            }
            // CF_DIBV5 == 17
            set_clipboard_bytes(17, &dib)?;
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

/// Reads UTF-8 text from the Windows clipboard (`CF_UNICODETEXT`), if present.
pub fn read_text_from_clipboard() -> Result<String> {
    unsafe {
        if IsClipboardFormatAvailable(13).is_err() {
            return Err(anyhow!("no text in clipboard"));
        }
        OpenClipboard(None).context("OpenClipboard failed")?;
        let res = (|| -> Result<String> {
            let handle = GetClipboardData(13).context("GetClipboardData(CF_UNICODETEXT) failed")?;
            let hglobal = HGLOBAL(handle.0 as *mut _);
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return Err(anyhow!("GlobalLock failed"));
            }
            let max_u16 = (GlobalSize(hglobal) / 2).max(1);
            let slice = std::slice::from_raw_parts(ptr, max_u16);
            let len = slice.iter().position(|&c| c == 0).unwrap_or(max_u16);
            let text = String::from_utf16_lossy(&slice[..len]);
            let _ = GlobalUnlock(hglobal);
            Ok(text)
        })();
        let _ = CloseClipboard();
        res
    }
}

/// Reads an `RgbaImage` from the Windows clipboard (`"PNG"`, `CF_DIBV5`, or `CF_DIB`).
pub fn read_image_from_clipboard() -> Result<RgbaImage> {
    unsafe {
        let png_fmt = RegisterClipboardFormatW(w!("PNG"));
        let has_png = png_fmt != 0 && IsClipboardFormatAvailable(png_fmt).is_ok();
        let has_dibv5 = IsClipboardFormatAvailable(17).is_ok();
        let has_dib = IsClipboardFormatAvailable(8).is_ok();
        if !has_png && !has_dibv5 && !has_dib {
            return Err(anyhow!("no image in clipboard"));
        }

        OpenClipboard(None).context("OpenClipboard failed")?;
        let res = (|| -> Result<RgbaImage> {
            if has_png {
                if let Ok(handle) = GetClipboardData(png_fmt) {
                    let hglobal = HGLOBAL(handle.0 as *mut _);
                    let size = GlobalSize(hglobal);
                    let ptr = GlobalLock(hglobal) as *const u8;
                    if !ptr.is_null() && size > 0 {
                        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
                        let _ = GlobalUnlock(hglobal);
                        if let Ok(dyn_img) = image::load_from_memory_with_format(&bytes, ImageFormat::Png) {
                            return Ok(dyn_img.to_rgba8());
                        }
                    } else if !ptr.is_null() {
                        let _ = GlobalUnlock(hglobal);
                    }
                }
            }

            let fmt = if has_dibv5 { 17 } else { 8 };
            let handle = GetClipboardData(fmt).context("GetClipboardData(DIB) failed")?;
            let hglobal = HGLOBAL(handle.0 as *mut _);
            let size = GlobalSize(hglobal);
            let ptr = GlobalLock(hglobal) as *const u8;
            if ptr.is_null() || size < size_of::<BITMAPINFOHEADER>() {
                if !ptr.is_null() {
                    let _ = GlobalUnlock(hglobal);
                }
                return Err(anyhow!("invalid clipboard DIB"));
            }
            let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
            let _ = GlobalUnlock(hglobal);
            decode_dib_to_rgba(&bytes)
        })();
        let _ = CloseClipboard();
        res
    }
}

fn decode_dib_to_rgba(bytes: &[u8]) -> Result<RgbaImage> {
    if bytes.len() < size_of::<BITMAPINFOHEADER>() {
        return Err(anyhow!("DIB header too short"));
    }
    let hdr = unsafe { &*(bytes.as_ptr() as *const BITMAPINFOHEADER) };
    let header_size = hdr.biSize as usize;
    if header_size < size_of::<BITMAPINFOHEADER>() || header_size > bytes.len() {
        return Err(anyhow!("unsupported DIB header size"));
    }
    let width = hdr.biWidth;
    let height_raw = hdr.biHeight;
    if width <= 0 || height_raw == 0 {
        return Err(anyhow!("invalid DIB dimensions"));
    }
    let top_down = height_raw < 0;
    let height = height_raw.unsigned_abs() as usize;
    let w = width as usize;
    let bpp = hdr.biBitCount;
    if bpp != 32 && bpp != 24 {
        return Err(anyhow!("unsupported clipboard DIB bit depth: {bpp}"));
    }

    // BI_BITFIELDS (3) on a 40-byte BITMAPINFOHEADER stores 3 DWORD color masks after the header.
    let mask_bytes = if hdr.biCompression == BI_BITFIELDS.0 && header_size == size_of::<BITMAPINFOHEADER>() {
        12
    } else {
        0
    };
    let pixel_offset = header_size + mask_bytes;
    let row_stride = ((w * (bpp as usize) + 31) / 32) * 4;
    if pixel_offset + row_stride * height > bytes.len() {
        return Err(anyhow!("truncated clipboard DIB pixel buffer"));
    }

    let pixels = &bytes[pixel_offset..];
    let mut out = RgbaImage::new(w as u32, height as u32);
    let mut has_nonzero_alpha = false;
    for y in 0..height {
        let src_y = if top_down { y } else { height - 1 - y };
        let row = &pixels[src_y * row_stride..src_y * row_stride + row_stride];
        for x in 0..w {
            let (r, g, b, a) = if bpp == 32 {
                let i = x * 4;
                let a = row[i + 3];
                if a != 0 {
                    has_nonzero_alpha = true;
                }
                (row[i + 2], row[i + 1], row[i], a)
            } else {
                let i = x * 3;
                has_nonzero_alpha = true;
                (row[i + 2], row[i + 1], row[i], 255)
            };
            out.put_pixel(x as u32, y as u32, Rgba([r, g, b, a]));
        }
    }
    if bpp == 32 && !has_nonzero_alpha {
        for p in out.pixels_mut() {
            p.0[3] = 255;
        }
    }
    Ok(out)
}

/// Copies UTF-8 text to the Windows clipboard as `CF_UNICODETEXT`.
pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_slice =
        unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };

    unsafe {
        OpenClipboard(None).context("OpenClipboard failed")?;
        let res = (|| -> Result<()> {
            EmptyClipboard().context("EmptyClipboard failed")?;
            // CF_UNICODETEXT == 13
            set_clipboard_bytes(13, byte_slice)?;
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

/// Builds a `CF_HDROP` payload (`DROPFILES` header + UTF-16LE path + double null terminator).
pub fn build_cf_hdrop_bytes(path: &Path) -> Vec<u8> {
    let header_size = size_of::<DROPFILES>();
    let dropfiles = DROPFILES {
        pFiles: header_size as u32,
        pt: POINT::default(),
        fNC: BOOL(0),
        fWide: BOOL(1),
    };
    let mut wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    wide.push(0);
    wide.push(0);

    let mut out = vec![0u8; header_size + wide.len() * 2];
    unsafe {
        copy_nonoverlapping(&dropfiles as *const _ as *const u8, out.as_mut_ptr(), header_size);
        copy_nonoverlapping(
            wide.as_ptr() as *const u8,
            out.as_mut_ptr().add(header_size),
            wide.len() * 2,
        );
    }
    out
}

/// Copies a file path to the Windows clipboard as `CF_HDROP` for direct `Ctrl+V` pasting.
pub fn copy_file_to_clipboard(path: &Path) -> Result<()> {
    let bytes = build_cf_hdrop_bytes(path);
    unsafe {
        OpenClipboard(None).context("OpenClipboard failed")?;
        let res = (|| -> Result<()> {
            EmptyClipboard().context("EmptyClipboard failed")?;
            // CF_HDROP == 15
            set_clipboard_bytes(15, &bytes)?;
            Ok(())
        })();
        let _ = CloseClipboard();
        res
    }
}

unsafe fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> Result<()> {
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len())? };
    let ptr = unsafe { GlobalLock(hmem) } as *mut u8;
    if ptr.is_null() {
        return Err(anyhow!("GlobalLock failed"));
    }
    unsafe {
        copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(hmem);
        SetClipboardData(format, windows::Win32::Foundation::HANDLE(hmem.0))?;
    }
    Ok(())
}

/// Generates a timestamped default filename (`Lumen_YYYY-MM-DD_HH-MM-SS.png`).
pub fn default_capture_filename() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "Lumen_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}.png",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

/// Opens a native Windows "Save As" dialog on a dedicated STA thread so modal Win32 dialog
/// loops never re-enter GPUI's main thread or cause `AppCell::borrow_mut` panics.
/// Export format for saving still images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportImageFormat {
    Png,
    Jpg,
    WebP,
}

impl ExportImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            ExportImageFormat::Png => "PNG",
            ExportImageFormat::Jpg => "JPG",
            ExportImageFormat::WebP => "WebP",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            ExportImageFormat::Png => "png",
            ExportImageFormat::Jpg => "jpg",
            ExportImageFormat::WebP => "webp",
        }
    }
}

/// Opens a native Windows "Save As" dialog on a dedicated STA thread so modal Win32 dialog
/// loops never re-enter GPUI's main thread or cause `AppCell::borrow_mut` panics.
pub fn prompt_save_png_path_sta(default_dir: PathBuf) -> Option<PathBuf> {
    prompt_save_image_path_sta(default_dir, ExportImageFormat::Png)
}

/// Opens a native Windows "Save As" dialog for saving a PNG/JPG/WebP screenshot on an STA worker thread.
pub fn prompt_save_image_path_sta(
    default_dir: PathBuf,
    format: ExportImageFormat,
) -> Option<PathBuf> {
    std::thread::Builder::new()
        .name("lumen-save-dialog".to_owned())
        .spawn(move || prompt_save_image_path(&default_dir, None, format))
        .ok()
        .and_then(|jh| jh.join().ok().flatten())
}

/// Opens a native Windows "Save As" dialog for saving a screenshot.
/// Returns `None` if the user cancels.
pub fn prompt_save_image_path(
    default_dir: &Path,
    owner_hwnd: Option<isize>,
    format: ExportImageFormat,
) -> Option<PathBuf> {
    let _ = fs::create_dir_all(default_dir);

    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();

    let default_name = default_capture_filename().replace(".png", &format!(".{}", format.ext()));
    let mut file_buf = vec![0u16; 1024];
    let name_utf16: Vec<u16> = default_name.encode_utf16().collect();
    let copy_len = name_utf16.len().min(file_buf.len() - 1);
    file_buf[..copy_len].copy_from_slice(&name_utf16[..copy_len]);

    let mut initial_dir: Vec<u16> = default_dir
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .collect();
    initial_dir.push(0);

    let filter: Vec<u16> =
        "PNG Image (*.png)\0*.png\0JPEG Image (*.jpg)\0*.jpg\0WebP Image (*.webp)\0*.webp\0All Files (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
    let filter_index = match format {
        ExportImageFormat::Png => 1,
        ExportImageFormat::Jpg => 2,
        ExportImageFormat::WebP => 3,
    };
    let def_ext: Vec<u16> = format.ext().encode_utf16().chain(std::iter::once(0)).collect();

    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner_hwnd
            .filter(|&h| h != 0)
            .map(|h| HWND(h as *mut _))
            .unwrap_or_default(),
        lpstrFilter: windows::core::PCWSTR(filter.as_ptr()),
        nFilterIndex: filter_index,
        lpstrFile: windows::core::PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrInitialDir: windows::core::PCWSTR(initial_dir.as_ptr()),
        lpstrTitle: w!("Save Screenshot As"),
        lpstrDefExt: windows::core::PCWSTR(def_ext.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    let result = if unsafe { GetSaveFileNameW(&mut ofn) }.as_bool() {
        let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
        let chosen = String::from_utf16_lossy(&file_buf[..end]);
        if chosen.is_empty() {
            None
        } else {
            Some(PathBuf::from(chosen))
        }
    } else {
        None
    };

    if com_ok {
        unsafe { CoUninitialize() };
    }
    result
}

/// Opens a native Windows folder picker dialog on a dedicated STA thread so modal Win32 dialog
/// loops never re-enter GPUI's main thread.
pub fn prompt_pick_folder_sta(initial_dir: PathBuf) -> Option<PathBuf> {
    std::thread::Builder::new()
        .name("lumen-folder-dialog".to_owned())
        .spawn(move || prompt_pick_folder(&initial_dir))
        .ok()
        .and_then(|jh| jh.join().ok().flatten())
}

fn prompt_pick_folder(initial_dir: &Path) -> Option<PathBuf> {
    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let result = (|| -> Option<PathBuf> {
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }.ok()?;
        let opts = unsafe { dialog.GetOptions() }.ok()?;
        unsafe {
            dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR)
                .ok()?;
            dialog.SetTitle(w!("Choose Default Save Folder")).ok()?;
        }
        if initial_dir.exists() {
            let mut wide: Vec<u16> = initial_dir
                .as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .collect();
            wide.push(0);
            if let Ok(item) = unsafe {
                SHCreateItemFromParsingName::<_, _, IShellItem>(
                    windows::core::PCWSTR(wide.as_ptr()),
                    None,
                )
            } {
                let _ = unsafe { dialog.SetFolder(&item) };
            }
        }
        if unsafe { dialog.Show(None) }.is_err() {
            return None;
        }
        let item = unsafe { dialog.GetResult() }.ok()?;
        let display = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
        let path_str = unsafe { display.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(display.as_ptr() as *const c_void)) };
        path_str.filter(|s| !s.is_empty()).map(PathBuf::from)
    })();
    if com_ok {
        unsafe { CoUninitialize() };
    }
    result
}

/// Saves `img` as PNG, JPG, or WebP (inferred from `path` extension) to `path`.
pub fn save_image_to_path(img: &RgbaImage, path: &Path) -> Result<PathBuf> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating screenshot folder {}", parent.display()))?;
        }
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "png".to_owned());
    match ext.as_str() {
        "jpg" | "jpeg" => {
            let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
            rgb.save_with_format(path, ImageFormat::Jpeg)
                .with_context(|| format!("saving JPG to {}", path.display()))?;
        }
        "webp" => {
            img.save_with_format(path, ImageFormat::WebP)
                .with_context(|| format!("saving WebP to {}", path.display()))?;
        }
        _ => {
            img.save_with_format(path, ImageFormat::Png)
                .with_context(|| format!("saving PNG to {}", path.display()))?;
        }
    }
    Ok(path.to_path_buf())
}

/// Saves `img` as a timestamped PNG/JPG/WebP inside `dir`, returning the resulting file path.
pub fn save_image_with_ext_to_dir(img: &RgbaImage, dir: &Path, ext: &str) -> Result<PathBuf> {
    fs::create_dir_all(dir)
        .with_context(|| format!("creating screenshot folder {}", dir.display()))?;
    let st = unsafe { GetLocalTime() };
    let base_name = format!(
        "Lumen_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );

    let mut candidate = dir.join(format!("{base_name}.{ext}"));
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = dir.join(format!("{base_name}_{suffix}.{ext}"));
        suffix += 1;
    }

    save_image_to_path(img, &candidate)
}

/// Saves `img` as a timestamped PNG inside `dir`, returning the resulting file path.
#[allow(dead_code)]
pub fn save_image_to_dir(img: &RgbaImage, dir: &Path) -> Result<PathBuf> {
    save_image_with_ext_to_dir(img, dir, "png")
}

/// Captures a screen-coordinate rectangle directly via GDI `BitBlt` into an `RgbaImage`.
pub fn capture_screen_rect_rgba(rect: PhysicalRect) -> Result<RgbaImage> {
    let bgra = capture_monitor_gdi(rect)?;
    let w = rect.width as u32;
    let h = rect.height as u32;
    let mut out = RgbaImage::new(w, h);
    for (idx, px) in out.pixels_mut().enumerate() {
        let base = idx * 4;
        px.0 = [bgra[base + 2], bgra[base + 1], bgra[base], 255];
    }
    Ok(out)
}

/// Moves the cursor to `(screen_x, screen_y)` and dispatches a synthetic mouse wheel scroll event.
pub fn send_scroll_wheel_at(screen_x: i32, screen_y: i32, wheel_delta: i32) {
    unsafe {
        let _ = SetCursorPos(screen_x, screen_y);
        if wheel_delta == 0 {
            return;
        }
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: wheel_delta as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let _ = SendInput(&[input], size_of::<INPUT>() as i32);
    }
}

/// Converts a straight `RgbaImage` into a BGRA GPUI `RenderImage`.
pub fn rgba_to_render_image(img: &RgbaImage) -> Arc<RenderImage> {
    let w = img.width();
    let h = img.height();
    let raw = img.as_raw();
    let mut bgra = Vec::with_capacity(raw.len());
    for px in raw.chunks_exact(4) {
        // GPUI RenderImage expects premultiplied/BGRA channel order (B, G, R, A).
        bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    let buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(w, h, bgra)
        .expect("BGRA buffer dimensions mismatch");
    let frame = Frame::new(buffer);
    let mut frames = SmallVec::new();
    frames.push(frame);
    Arc::new(RenderImage::new(frames))
}

/// Returns the current cursor position in physical screen coordinates.
pub fn cursor_screen_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) }.is_ok() {
        Some((pt.x, pt.y))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_rect_negative_multi_monitor_math() {
        let secondary = PhysicalRect::new(-1920, 0, 1920, 1080);
        let selection = PhysicalRect::from_points(-500, 100, -100, 400);
        assert_eq!(selection, PhysicalRect::new(-500, 100, 400, 300));
        assert!(secondary.contains_point(-1920, 0));
        assert!(!secondary.contains_point(0, 0));

        let overshooting = PhysicalRect::new(-2000, -50, 400, 200);
        let clamped = overshooting.clamp_to(secondary).expect("intersects");
        assert_eq!(clamped, PhysicalRect::new(-1920, 0, 320, 150));
    }

    #[test]
    fn dpi_logical_physical_roundtrip() {
        let scale = 1.5f32;
        assert_eq!(logical_to_physical(100.0, scale), 150);
        assert!((physical_to_logical(150, scale) - 100.0).abs() < 0.01);
    }

    #[test]
    fn hex_color_formatting_from_bgra() {
        let mon = MonitorCapture {
            device_name: "DISPLAY1".into(),
            bounds: PhysicalRect::new(0, 0, 2, 2),
            dpi: 96,
            scale_factor: 1.0,
            width: 2,
            height: 2,
            bgra: vec![
                0xEF, 0xAB, 0x12, 0xFF, // (0,0): R=0x12, G=0xAB, B=0xEF
                0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255,
            ],
        };
        assert_eq!(mon.hex_color(0, 0).as_deref(), Some("#12ABEF"));
        assert_eq!(mon.hex_color(2, 0), None);
    }

    #[test]
    fn rounded_corner_alpha_mask_clears_outer_corners_only() {
        let mut img = RgbaImage::from_pixel(32, 32, Rgba([200, 100, 50, 255]));
        apply_rounded_corner_alpha_mask(&mut img, 8.0);
        assert_eq!(img.get_pixel(0, 0).0[3], 0);
        assert_eq!(img.get_pixel(31, 0).0[3], 0);
        assert_eq!(img.get_pixel(0, 31).0[3], 0);
        assert_eq!(img.get_pixel(31, 31).0[3], 0);
        assert_eq!(img.get_pixel(16, 16).0[3], 255);
    }

    #[test]
    fn cf_hdrop_bytes_include_wide_header_and_double_null() {
        let bytes = build_cf_hdrop_bytes(Path::new(r"C:\Temp\demo.mp4"));
        let p_files = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
        assert_eq!(p_files, size_of::<DROPFILES>());
        assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 1);
        assert!(bytes.len() > p_files + 4);
        assert_eq!(&bytes[bytes.len() - 4..], &[0, 0, 0, 0]);
    }
}
