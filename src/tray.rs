use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::thread;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DispatchMessageW, GetCursorPos, GetMessageW, HICON, ICONINFO,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PostMessageW, RegisterClassW,
    SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage,
    WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONUP, WM_QUIT, WM_RBUTTONUP, WNDCLASSW,
    WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

use crate::win_hooks::CaptureCommand;

const TRAY_RGBA_64: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tray_icon_64.rgba"));

const WM_LUMEN_TRAY_CALLBACK: u32 = WM_APP + 20;
const TRAY_ICON_ID: u32 = 1;

const ID_CAPTURE_REGION: usize = 1001;
const ID_CAPTURE_WINDOW: usize = 1002;
const ID_CAPTURE_OCR: usize = 1003;
const ID_TOGGLE_PRTSC: usize = 1004;
const ID_QUIT: usize = 1005;
const ID_DELAY_3S: usize = 1006;
const ID_DELAY_5S: usize = 1007;
const ID_CAPTURE_SCROLL: usize = 1008;
const ID_OPEN_HISTORY: usize = 1009;
const ID_OPEN_SETTINGS: usize = 1010;
const ID_RECORD_MP4: usize = 1011;
const ID_RECORD_GIF: usize = 1012;
const ID_TOGGLE_STARTUP: usize = 1013;

static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static REPLACE_PRTSC_STATE: AtomicBool = AtomicBool::new(true);
static STARTUP_STATE: AtomicBool = AtomicBool::new(false);
static mut TRAY_SENDER: Option<Sender<CaptureCommand>> = None;

/// Handle to the system tray icon thread.
pub struct TrayController {
    hwnd: isize,
}

impl TrayController {
    /// Spawns the native Win32 system tray icon and context menu thread.
    pub fn start(
        initial_replace_prtsc: bool,
        initial_startup: bool,
        tx: Sender<CaptureCommand>,
    ) -> Self {
        REPLACE_PRTSC_STATE.store(initial_replace_prtsc, Ordering::SeqCst);
        STARTUP_STATE.store(initial_startup, Ordering::SeqCst);
        let (hwnd_tx, hwnd_rx) = std::sync::mpsc::channel();

        thread::Builder::new()
            .name("lumen-tray".to_owned())
            .spawn(move || unsafe {
                TRAY_SENDER = Some(tx);

                let hinstance = GetModuleHandleW(None).unwrap_or_default();
                let class_name = w!("LumenTrayWindowClass");

                let wc = WNDCLASSW {
                    lpfnWndProc: Some(tray_wnd_proc),
                    hInstance: hinstance.into(),
                    lpszClassName: class_name,
                    ..Default::default()
                };
                RegisterClassW(&wc);

                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class_name,
                    w!("Lumen Tray"),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    hinstance,
                    None,
                )
                .unwrap_or_default();

                TRAY_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
                let hicon = create_tray_hicon_64();

                let mut nid = NOTIFYICONDATAW {
                    cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: hwnd,
                    uID: TRAY_ICON_ID,
                    uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                    uCallbackMessage: WM_LUMEN_TRAY_CALLBACK,
                    hIcon: hicon,
                    ..Default::default()
                };
                copy_wide_tip(&mut nid.szTip, "Lumen — Screenshot Utility");
                let _ = Shell_NotifyIconW(NIM_ADD, &nid);

                let _ = hwnd_tx.send(hwnd.0 as isize);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                if !hicon.is_invalid() {
                    let _ = DestroyIcon(hicon);
                }
                TRAY_HWND.store(0, Ordering::SeqCst);
                TRAY_SENDER = None;
            })
            .expect("failed to spawn tray thread");

        let hwnd = hwnd_rx.recv().unwrap_or(0);
        Self { hwnd }
    }

    /// Updates the checked state shown in the tray context menu.
    pub fn sync_replace_print_screen(&self, enabled: bool) {
        REPLACE_PRTSC_STATE.store(enabled, Ordering::SeqCst);
    }

    /// Updates the checked state of "Start with Windows" in the tray context menu.
    pub fn sync_start_with_windows(&self, enabled: bool) {
        STARTUP_STATE.store(enabled, Ordering::SeqCst);
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                let _ = PostMessageW(HWND(self.hwnd as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn copy_wide_tip(dst: &mut [u16; 128], text: &str) {
    let encoded: Vec<u16> = text.encode_utf16().collect();
    let count = encoded.len().min(dst.len() - 1);
    dst[..count].copy_from_slice(&encoded[..count]);
    dst[count] = 0;
}

unsafe fn create_tray_hicon_64() -> HICON {
    const SIZE: i32 = 64;
    if TRAY_RGBA_64.len() != (SIZE as usize * SIZE as usize * 4) {
        return HICON::default();
    }

    unsafe {
        let hdc = CreateCompatibleDC(None);
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            ..Default::default()
        };

        let mut bits_ptr: *mut std::ffi::c_void = null_mut();
        let Ok(color_bmp) = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        else {
            let _ = DeleteDC(hdc);
            return HICON::default();
        };

        if !bits_ptr.is_null() {
            let dst = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, TRAY_RGBA_64.len());
            for (src_px, dst_px) in TRAY_RGBA_64.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                // RGBA -> BGRA
                dst_px[0] = src_px[2];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[0];
                dst_px[3] = src_px[3];
            }
        }

        let mask_bmp = CreateBitmap(SIZE, SIZE, 1, 1, None);
        let icon_info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let hicon = CreateIconIndirect(&icon_info).unwrap_or_default();

        let _ = DeleteObject(color_bmp);
        let _ = DeleteObject(mask_bmp);
        let _ = DeleteDC(hdc);
        hicon
    }
}

fn emit_tray_command(cmd: CaptureCommand) {
    unsafe {
        if let Some(ref sender) = *(&raw const TRAY_SENDER) {
            let _ = sender.send(cmd);
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_LUMEN_TRAY_CALLBACK => {
            let event = (lparam.0 & 0xFFFF) as u32;
            match event {
                WM_LBUTTONUP => emit_tray_command(CaptureCommand::Region),
                WM_RBUTTONUP => unsafe { show_context_menu(hwnd) },
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };

    let prtsc_checked = if REPLACE_PRTSC_STATE.load(Ordering::SeqCst) {
        MF_CHECKED
    } else {
        MF_UNCHECKED
    };
    let startup_checked = if STARTUP_STATE.load(Ordering::SeqCst) {
        MF_CHECKED
    } else {
        MF_UNCHECKED
    };

    unsafe {
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_CAPTURE_REGION,
            w!("Capture Region (PrtSc)"),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_CAPTURE_WINDOW,
            w!("Capture Window (Alt+PrtSc)"),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_CAPTURE_OCR,
            w!("Pull Text (Shift+PrtSc)"),
        );
        let _ = AppendMenuW(menu, MF_STRING, ID_CAPTURE_SCROLL, w!("Scrolling Capture"));
        let _ = AppendMenuW(menu, MF_STRING, ID_DELAY_3S, w!("Delayed Capture (3s)"));
        let _ = AppendMenuW(menu, MF_STRING, ID_DELAY_5S, w!("Delayed Capture (5s)"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_RECORD_MP4, w!("Record Video (MP4)"));
        let _ = AppendMenuW(menu, MF_STRING, ID_RECORD_GIF, w!("Record Animated GIF"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_OPEN_HISTORY, w!("Capture History..."));
        let _ = AppendMenuW(menu, MF_STRING, ID_OPEN_SETTINGS, w!("Settings..."));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING | prtsc_checked,
            ID_TOGGLE_PRTSC,
            w!("Replace Print Screen Key"),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING | startup_checked,
            ID_TOGGLE_STARTUP,
            w!("Start with Windows"),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("Quit Lumen"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | windows::Win32::UI::WindowsAndMessaging::TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);

        match cmd.0 as usize {
            ID_CAPTURE_REGION => emit_tray_command(CaptureCommand::Region),
            ID_CAPTURE_WINDOW => emit_tray_command(CaptureCommand::Window),
            ID_CAPTURE_OCR => emit_tray_command(CaptureCommand::Ocr),
            ID_CAPTURE_SCROLL => emit_tray_command(CaptureCommand::Scroll),
            ID_DELAY_3S => emit_tray_command(CaptureCommand::DelayedRegion(3)),
            ID_DELAY_5S => emit_tray_command(CaptureCommand::DelayedRegion(5)),
            ID_RECORD_MP4 => emit_tray_command(CaptureCommand::RecordMp4),
            ID_RECORD_GIF => emit_tray_command(CaptureCommand::RecordGif),
            ID_OPEN_HISTORY => emit_tray_command(CaptureCommand::OpenHistory),
            ID_OPEN_SETTINGS => emit_tray_command(CaptureCommand::OpenSettings),
            ID_TOGGLE_PRTSC => {
                let next = !REPLACE_PRTSC_STATE.load(Ordering::SeqCst);
                REPLACE_PRTSC_STATE.store(next, Ordering::SeqCst);
                emit_tray_command(CaptureCommand::TogglePrintScreen(next));
            }
            ID_TOGGLE_STARTUP => {
                let next = !STARTUP_STATE.load(Ordering::SeqCst);
                STARTUP_STATE.store(next, Ordering::SeqCst);
                emit_tray_command(CaptureCommand::ToggleStartWithWindows(next));
            }
            ID_QUIT => {
                emit_tray_command(CaptureCommand::Quit);
                let _ = PostMessageW(hwnd, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            _ => {}
        }
    }
}
