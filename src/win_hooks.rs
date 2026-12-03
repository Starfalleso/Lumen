use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    RegisterHotKey, UnregisterHotKey, VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7,
    VK_F8, VK_F9, VK_F10, VK_F11, VK_F12, VK_MENU, VK_SHIFT, VK_SNAPSHOT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, MSG, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP, WM_HOTKEY,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::config::Config;

const HOTKEY_FALLBACK_ID: i32 = 1;
const HOTKEY_FULLSCREEN_ID: i32 = 2;
const HOTKEY_OCR_ID: i32 = 3;
const HOTKEY_RECORD_MP4_ID: i32 = 4;
const HOTKEY_RECORD_GIF_ID: i32 = 5;
const HOTKEY_SCROLL_ID: i32 = 6;
const ALL_HOTKEY_IDS: [i32; 6] = [
    HOTKEY_FALLBACK_ID,
    HOTKEY_FULLSCREEN_ID,
    HOTKEY_OCR_ID,
    HOTKEY_RECORD_MP4_ID,
    HOTKEY_RECORD_GIF_ID,
    HOTKEY_SCROLL_ID,
];

const WM_LUMEN_SET_PRTSC_HOOK: u32 = WM_APP + 10;
const WM_LUMEN_RELOAD_HOTKEYS: u32 = WM_APP + 11;

/// High-level commands dispatched from global hooks, tray menu, and CLI IPC into GPUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureCommand {
    Region,
    FullScreen,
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

#[derive(Debug, Clone, Default)]
struct HotkeyBindings {
    fallback: String,
    fullscreen: String,
    ocr: String,
    record_mp4: String,
    record_gif: String,
    scroll: String,
}

impl HotkeyBindings {
    fn from_config(cfg: &Config) -> Self {
        Self {
            fallback: cfg.fallback_hotkey.clone(),
            fullscreen: cfg.hotkey_fullscreen.clone(),
            ocr: cfg.hotkey_ocr.clone(),
            record_mp4: cfg.hotkey_record_mp4.clone(),
            record_gif: cfg.hotkey_record_gif.clone(),
            scroll: cfg.hotkey_scroll.clone(),
        }
    }
}

static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static PRINT_SCREEN_ENABLED: AtomicBool = AtomicBool::new(true);
static OVERLAY_ACTIVE: AtomicBool = AtomicBool::new(false);
static SCROLL_ACTIVE: AtomicBool = AtomicBool::new(false);
static mut GLOBAL_SENDER: Option<Sender<CaptureCommand>> = None;

static DESIRED_HOTKEYS: OnceLock<Mutex<HotkeyBindings>> = OnceLock::new();
static SCROLL_FLAGS: OnceLock<Mutex<(Option<Arc<AtomicBool>>, Option<Arc<AtomicBool>>)>> =
    OnceLock::new();

fn desired_hotkeys() -> &'static Mutex<HotkeyBindings> {
    DESIRED_HOTKEYS.get_or_init(|| Mutex::new(HotkeyBindings::default()))
}

fn scroll_flags() -> &'static Mutex<(Option<Arc<AtomicBool>>, Option<Arc<AtomicBool>>)> {
    SCROLL_FLAGS.get_or_init(|| Mutex::new((None, None)))
}

/// Parses a human-readable hotkey string like `"Ctrl+Shift+O"` or `"Alt+Shift+S"`
/// into Win32 `RegisterHotKey` modifiers and virtual-key code.
pub fn parse_hotkey(spec: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut mods = MOD_NOREPEAT.0;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL.0,
            "alt" => mods |= MOD_ALT.0,
            "shift" => mods |= MOD_SHIFT.0,
            "win" | "super" | "meta" => mods |= MOD_WIN.0,
            "space" => vk = Some(VK_SPACE.0 as u32),
            "prtsc" | "printscreen" | "snapshot" => vk = Some(VK_SNAPSHOT.0 as u32),
            "f1" => vk = Some(VK_F1.0 as u32),
            "f2" => vk = Some(VK_F2.0 as u32),
            "f3" => vk = Some(VK_F3.0 as u32),
            "f4" => vk = Some(VK_F4.0 as u32),
            "f5" => vk = Some(VK_F5.0 as u32),
            "f6" => vk = Some(VK_F6.0 as u32),
            "f7" => vk = Some(VK_F7.0 as u32),
            "f8" => vk = Some(VK_F8.0 as u32),
            "f9" => vk = Some(VK_F9.0 as u32),
            "f10" => vk = Some(VK_F10.0 as u32),
            "f11" => vk = Some(VK_F11.0 as u32),
            "f12" => vk = Some(VK_F12.0 as u32),
            other if other.len() == 1 => {
                let ch = other.as_bytes()[0].to_ascii_uppercase();
                if ch.is_ascii_alphanumeric() {
                    vk = Some(ch as u32);
                }
            }
            _ => return None,
        }
    }

    vk.map(|key| (HOT_KEY_MODIFIERS(mods), key))
}

unsafe fn register_all_hotkeys(bindings: &HotkeyBindings) {
    for id in ALL_HOTKEY_IDS {
        let _ = unsafe { UnregisterHotKey(None, id) };
    }
    let pairs = [
        (HOTKEY_FALLBACK_ID, bindings.fallback.as_str()),
        (HOTKEY_FULLSCREEN_ID, bindings.fullscreen.as_str()),
        (HOTKEY_OCR_ID, bindings.ocr.as_str()),
        (HOTKEY_RECORD_MP4_ID, bindings.record_mp4.as_str()),
        (HOTKEY_RECORD_GIF_ID, bindings.record_gif.as_str()),
        (HOTKEY_SCROLL_ID, bindings.scroll.as_str()),
    ];
    for (id, spec) in pairs {
        if let Some((mods, vk)) = parse_hotkey(spec) {
            let _ = unsafe { RegisterHotKey(None, id, mods, vk) };
        }
    }
}

/// Handle to the background Win32 hotkey/hook thread.
pub struct HookController {
    thread_id: u32,
}

impl HookController {
    /// Spawns the dedicated Win32 message-pump thread for `WH_KEYBOARD_LL` and `RegisterHotKey`.
    pub fn start(cfg: &Config, tx: Sender<CaptureCommand>) -> Self {
        PRINT_SCREEN_ENABLED.store(cfg.replace_print_screen, Ordering::SeqCst);
        *desired_hotkeys().lock().expect("hotkeys lock") = HotkeyBindings::from_config(cfg);

        let (tid_tx, tid_rx) = std::sync::mpsc::channel();
        thread::Builder::new()
            .name("lumen-win-hooks".to_owned())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                HOOK_THREAD_ID.store(tid, Ordering::SeqCst);
                GLOBAL_SENDER = Some(tx);

                let initial = desired_hotkeys().lock().expect("hotkeys lock").clone();
                register_all_hotkeys(&initial);

                // Keep WH_KEYBOARD_LL installed so Escape always cancels an active overlay
                // or scroll capture regardless of focus.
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
                        WM_HOTKEY => {
                            if !OVERLAY_ACTIVE.load(Ordering::Relaxed) {
                                let cmd = match msg.wParam.0 as i32 {
                                    HOTKEY_FALLBACK_ID => Some(CaptureCommand::Region),
                                    HOTKEY_FULLSCREEN_ID => Some(CaptureCommand::FullScreen),
                                    HOTKEY_OCR_ID => Some(CaptureCommand::Ocr),
                                    HOTKEY_RECORD_MP4_ID => Some(CaptureCommand::RecordMp4),
                                    HOTKEY_RECORD_GIF_ID => Some(CaptureCommand::RecordGif),
                                    HOTKEY_SCROLL_ID => Some(CaptureCommand::Scroll),
                                    _ => None,
                                };
                                if let Some(cmd) = cmd {
                                    send_command(cmd);
                                }
                            }
                        }
                        WM_LUMEN_SET_PRTSC_HOOK => {
                            let enable = msg.wParam.0 != 0;
                            PRINT_SCREEN_ENABLED.store(enable, Ordering::SeqCst);
                        }
                        WM_LUMEN_RELOAD_HOTKEYS => {
                            let updated = desired_hotkeys().lock().expect("hotkeys lock").clone();
                            register_all_hotkeys(&updated);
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
                for id in ALL_HOTKEY_IDS {
                    let _ = UnregisterHotKey(None, id);
                }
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

    /// Re-registers all configurable global hotkeys from `cfg`.
    pub fn update_hotkeys(&self, cfg: &Config) {
        *desired_hotkeys().lock().expect("hotkeys lock") = HotkeyBindings::from_config(cfg);
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(
                    self.thread_id,
                    WM_LUMEN_RELOAD_HOTKEYS,
                    WPARAM(0),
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

/// Registers active scroll capture stop/cancel flags for global `Space` / `Esc` interruption.
pub fn set_scroll_hooks(
    active: bool,
    stop_requested: Option<Arc<AtomicBool>>,
    cancelled: Option<Arc<AtomicBool>>,
) {
    SCROLL_ACTIVE.store(active, Ordering::SeqCst);
    let mut lock = scroll_flags().lock().expect("scroll flags lock");
    *lock = (stop_requested, cancelled);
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

        if SCROLL_ACTIVE.load(Ordering::Relaxed) {
            if info.vkCode == VK_ESCAPE.0 as u32 {
                if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                    if let Ok(lock) = scroll_flags().try_lock() {
                        if let Some(ref cancel) = lock.1 {
                            cancel.store(true, Ordering::SeqCst);
                        }
                        if let Some(ref stop) = lock.0 {
                            stop.store(true, Ordering::SeqCst);
                        }
                    }
                    return LRESULT(1);
                }
                if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                    return LRESULT(1);
                }
            } else if info.vkCode == VK_SPACE.0 as u32 {
                if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                    if let Ok(lock) = scroll_flags().try_lock() {
                        if let Some(ref stop) = lock.0 {
                            stop.store(true, Ordering::SeqCst);
                        }
                    }
                    return LRESULT(1);
                }
                if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                    return LRESULT(1);
                }
            }
        }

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
