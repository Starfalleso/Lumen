use std::cell::Cell;
use std::collections::HashMap;
use std::mem::size_of;
use std::sync::{Mutex, OnceLock};

use anyhow::Result;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_LBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CallWindowProcW, GWL_EXSTYLE, GWL_STYLE, GWLP_WNDPROC, GetCursor,
    GetWindowLongPtrW, GetWindowRect, HTCLIENT, HWND_TOPMOST, IDC_ARROW, LoadCursorW,
    SPI_GETWORKAREA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_SHOWWINDOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetCursor, SetForegroundWindow,
    SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, SystemParametersInfoW,
    USER_DEFAULT_SCREEN_DPI, WDA_EXCLUDEFROMCAPTURE, WM_NCDESTROY, WM_SETCURSOR, WM_SETTINGCHANGE,
    WNDPROC, WS_BORDER, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_THICKFRAME,
};

use crate::capture::PhysicalRect;

/// Sentinel border color telling Windows 11 DWM to suppress any window border.
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

static ORIGINAL_WNDPROCS: OnceLock<Mutex<HashMap<isize, isize>>> = OnceLock::new();

thread_local! {
    static IN_SETTING_CHANGE: Cell<bool> = const { Cell::new(false) };
}

fn wndproc_map() -> &'static Mutex<HashMap<isize, isize>> {
    ORIGINAL_WNDPROCS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Applies borderless topmost overlay styling and exact physical pixel placement to an `HWND`.
///
/// When `activate` is `true`, activates and brings the window to the foreground so it receives
/// keyboard input (`Esc`, `C`, `Enter`, `Ctrl+C`, `Ctrl+S`). Installs a `WNDPROC` subclass with
/// a `WM_SETTINGCHANGE` re-entrancy guard to prevent recursive DWM/GPUI loops on Windows 11.
pub fn style_overlay_window(
    hwnd: HWND,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    activate: bool,
) -> Result<()> {
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let new_ex_style =
            (ex_style | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) & !WS_EX_APPWINDOW.0;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex_style as isize);

        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let new_style =
            (style & !(WS_CAPTION.0 | WS_THICKFRAME.0 | WS_BORDER.0)) | WS_POPUP.0;
        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style as isize);

        let border_color = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_color as *const u32 as *const _,
            size_of::<u32>() as u32,
        );

        let corner_pref = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const _ as *const _,
            size_of::<u32>() as u32,
        );

        let ncrp = DWMNCRP_DISABLED;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            &ncrp as *const _ as *const _,
            size_of::<u32>() as u32,
        );

        install_settingchange_guard(hwnd);

        let flags = if activate {
            SWP_FRAMECHANGED | SWP_SHOWWINDOW
        } else {
            SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW
        };

        SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, flags)?;

        if activate {
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    Ok(())
}

/// Returns the primary monitor work area (excluding taskbar) in physical screen coordinates,
/// plus its scale factor (`dpi / 96.0`).
pub fn primary_work_area() -> (PhysicalRect, f32) {
    let mut rect = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rect as *mut RECT as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    let bounds = if ok.is_ok() {
        PhysicalRect::new(
            rect.left,
            rect.top,
            (rect.right - rect.left).max(320),
            (rect.bottom - rect.top).max(240),
        )
    } else {
        PhysicalRect::new(0, 0, 1920, 1040)
    };
    (bounds, 1.0)
}

/// Returns the DPI scale factor for `hwnd` (`1.0` at 96 DPI).
pub fn window_scale_factor(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / USER_DEFAULT_SCREEN_DPI as f32
    }
}

/// Returns the current bounding rectangle of `hwnd` in physical screen coordinates.
pub fn window_rect(hwnd: HWND) -> Option<PhysicalRect> {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
        Some(PhysicalRect::new(
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        ))
    } else {
        None
    }
}

/// Repositions `hwnd` without changing its size or stealing focus.
pub fn move_topmost(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

/// Moves and resizes `hwnd` in physical pixels while keeping it topmost.
pub fn move_resize_topmost(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

/// Captures mouse input to `hwnd` so fast drags/resizes continue outside window bounds.
pub fn capture_mouse(hwnd: HWND) {
    unsafe {
        let _ = SetCapture(hwnd);
    }
}

/// Releases any Win32 mouse capture previously acquired via `capture_mouse`.
pub fn release_mouse_capture() {
    unsafe {
        let _ = ReleaseCapture();
    }
}

/// Returns `true` if the physical left mouse button is currently pressed.
pub fn is_left_mouse_down() -> bool {
    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 }
}

/// Excludes `hwnd` from screen capture / desktop duplication (Windows 10 2004+ / Windows 11).
pub fn exclude_from_capture(hwnd: HWND) {
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
}

/// Makes `hwnd` mouse click-through (`WS_EX_TRANSPARENT | WS_EX_LAYERED`) and excludes it from capture.
pub fn make_click_through(hwnd: HWND) {
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (ex_style | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize,
        );
    }
    exclude_from_capture(hwnd);
}

/// Installs the `WM_SETTINGCHANGE` re-entrancy guard subclass on `hwnd` (idempotent).
pub fn install_settingchange_guard(hwnd: HWND) {
    let key = hwnd.0 as isize;
    let mut map = wndproc_map().lock().expect("wndproc map poisoned");
    if map.contains_key(&key) {
        return;
    }
    unsafe {
        let prev = SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            guarded_wndproc as *const () as isize,
        );
        if prev != 0 {
            map.insert(key, prev);
        }
    }
}

/// Restores the original `WNDPROC` for `hwnd` if it was subclassed.
pub fn uninstall_settingchange_guard(hwnd: HWND) {
    let key = hwnd.0 as isize;
    let prev = wndproc_map()
        .lock()
        .expect("wndproc map poisoned")
        .remove(&key);
    if let Some(prev_proc) = prev {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, prev_proc);
        }
    }
}

unsafe extern "system" fn guarded_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_SETTINGCHANGE {
        let already_inside = IN_SETTING_CHANGE.with(|flag| {
            if flag.get() {
                true
            } else {
                flag.set(true);
                false
            }
        });
        if already_inside {
            return LRESULT(0);
        }

        let res = call_original_wndproc(hwnd, msg, wparam, lparam);
        IN_SETTING_CHANGE.with(|flag| flag.set(false));
        return res;
    }

    if msg == WM_SETCURSOR && (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
        let res = call_original_wndproc(hwnd, msg, wparam, lparam);
        unsafe {
            if GetCursor().is_invalid() {
                if let Ok(arrow) = LoadCursorW(HINSTANCE::default(), IDC_ARROW) {
                    SetCursor(arrow);
                }
            }
        }
        return res;
    }

    if msg == WM_NCDESTROY {
        let orig = wndproc_map()
            .lock()
            .expect("wndproc map poisoned")
            .remove(&(hwnd.0 as isize));
        if let Some(prev_ptr) = orig {
            let prev_proc: WNDPROC = unsafe { std::mem::transmute(prev_ptr) };
            return unsafe { CallWindowProcW(prev_proc, hwnd, msg, wparam, lparam) };
        }
    }

    call_original_wndproc(hwnd, msg, wparam, lparam)
}

fn call_original_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let orig = wndproc_map()
        .lock()
        .expect("wndproc map poisoned")
        .get(&(hwnd.0 as isize))
        .copied();
    if let Some(prev_ptr) = orig {
        let prev_proc: WNDPROC = unsafe { std::mem::transmute(prev_ptr) };
        unsafe { CallWindowProcW(prev_proc, hwnd, msg, wparam, lparam) }
    } else {
        LRESULT(0)
    }
}
