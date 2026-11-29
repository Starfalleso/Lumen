use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::thread;

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
    UnregisterHotKey, VK_ESCAPE, VK_MENU, VK_SHIFT, VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, MSG, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP, WM_HOTKEY,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const HOTKEY_FALLBACK_ID: i32 = 1;
const WM_LUMEN_SET_PRTSC_HOOK: u32 = WM_APP + 10;

/// High-level commands dispatched from global hooks, tray menu, and CLI IPC into GPUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureCommand {
    Region,
    DelayedRegion(u64),
    Window,
    Scroll,
    Ocr,
    RecordMp4,
    RecordGif,
    OpenHistory,
    OpenSettings,
    ReloadConfig,
    CancelOverlay,
    TogglePrintScreen(bool),
    ToggleStartWithWindows(bool),
    Quit,
}

static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static PRINT_SCREEN_ENABLED: AtomicBool = AtomicBool::new(true);
static OVERLAY_ACTIVE: AtomicBool = AtomicBool::new(false);
static mut GLOBAL_SENDER: Option<Sender<CaptureCommand>> = None;

/// Handle to the background Win32 hotkey/hook thread.
pub struct HookController {
    thread_id: u32,
}

impl HookController {
    /// Spawns the dedicated Win32 message-pump thread for `WH_KEYBOARD_LL` and `RegisterHotKey`.
    pub fn start(initial_replace_prtsc: bool, tx: Sender<CaptureCommand>) -> Self {
        PRINT_SCREEN_ENABLED.store(initial_replace_prtsc, Ordering::SeqCst);

        let (tid_tx, tid_rx) = std::sync::mpsc::channel();
        thread::Builder::new()
            .name("lumen-win-hooks".to_owned())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                HOOK_THREAD_ID.store(tid, Ordering::SeqCst);
                GLOBAL_SENDER = Some(tx);

                let _ = RegisterHotKey(
                    None,
                    HOTKEY_FALLBACK_ID,
                    HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0),
                    b'S' as u32,
                );

                // Keep WH_KEYBOARD_LL installed so Escape always cancels an active overlay
                // regardless of focus or whether Print Screen interception is enabled.
                let hook: Option<HHOOK> = SetWindowsHookExW(
                    WH_KEYBOARD_LL,
                    Some(low_level_keyboard_proc),
                    HINSTANCE::default(),
                    0,
                )
                .ok();

                let _ = tid_tx.send(tid);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    match msg.message {
                        WM_HOTKEY if msg.wParam.0 as i32 == HOTKEY_FALLBACK_ID => {
                            if !OVERLAY_ACTIVE.load(Ordering::Relaxed) {
                                send_command(CaptureCommand::Region);
                            }
                        }
                        WM_LUMEN_SET_PRTSC_HOOK => {
                            let enable = msg.wParam.0 != 0;
                            PRINT_SCREEN_ENABLED.store(enable, Ordering::SeqCst);
                        }
                        _ => {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                }

                if let Some(h) = hook {
                    let _ = UnhookWindowsHookEx(h);
                }
                let _ = UnregisterHotKey(None, HOTKEY_FALLBACK_ID);
                GLOBAL_SENDER = None;
            })
            .expect("failed to spawn hook thread");

        let thread_id = tid_rx.recv().unwrap_or(0);
        Self { thread_id }
    }

    /// Live-toggles interception of the Print Screen (`VK_SNAPSHOT`) key.
    pub fn set_replace_print_screen(&self, enabled: bool) {
        PRINT_SCREEN_ENABLED.store(enabled, Ordering::SeqCst);
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(
                    self.thread_id,
                    WM_LUMEN_SET_PRTSC_HOOK,
                    WPARAM(usize::from(enabled)),
                    LPARAM(0),
                );
            }
        }
    }
}

/// Marks whether a fullscreen capture overlay is currently open for focus-independent `Esc`.
pub fn set_overlay_active(active: bool) {
    OVERLAY_ACTIVE.store(active, Ordering::SeqCst);
}

/// Returns whether a capture overlay is currently marked active.
pub fn is_overlay_active() -> bool {
    OVERLAY_ACTIVE.load(Ordering::Relaxed)
}

impl Drop for HookController {
    fn drop(&mut self) {
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn send_command(cmd: CaptureCommand) {
    unsafe {
        if let Some(ref sender) = *(&raw const GLOBAL_SENDER) {
            let _ = sender.send(cmd);
        }
    }
}

unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;

        if info.vkCode == VK_ESCAPE.0 as u32 && OVERLAY_ACTIVE.load(Ordering::Relaxed) {
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                send_command(CaptureCommand::CancelOverlay);
                return LRESULT(1);
            }
            if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                return LRESULT(1);
            }
        }

        if info.vkCode == VK_SNAPSHOT.0 as u32 && PRINT_SCREEN_ENABLED.load(Ordering::Relaxed) {
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                if OVERLAY_ACTIVE.load(Ordering::Relaxed) {
                    return LRESULT(1);
                }
                let alt_down = unsafe { GetAsyncKeyState(VK_MENU.0 as i32) } < 0;
                let shift_down = unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) } < 0;
                let cmd = if alt_down {
                    CaptureCommand::Window
                } else if shift_down {
                    CaptureCommand::Ocr
                } else {
                    CaptureCommand::Region
                };
                send_command(cmd);
                return LRESULT(1);
            }
            if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
