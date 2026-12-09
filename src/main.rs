#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod annotate;
mod audio;
mod beautify;
mod capture;
mod config;
mod gif_encode;
mod gif_trim;
mod history;
mod ocr;
mod overlay;
mod pin;
mod qr;
mod recorder;
mod scroll_capture;
mod settings;
mod stack;
mod system;
mod theme;
mod timer;
mod tray;
mod win_hooks;
mod win_window;

use std::env;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use gpui::{
    AppContext, Application, Bounds, Point, WindowBounds, WindowKind, WindowOptions, px, size,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_PIPE_CONNECTED, GetLastError, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
    ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
use windows::core::w;

use crate::beautify::StudioWindow;
use crate::config::Config;
use crate::history::HistoryWindow;
use crate::overlay::{CaptureMode, OverlaySession};
use crate::pin::PinWindow;
use crate::recorder::RecordingSession;
use crate::scroll_capture::ScrollCaptureSession;
use crate::settings::SettingsWindow;
use crate::stack::CornerStack;
use crate::timer::TimerOverlay;
use crate::tray::TrayController;
use crate::win_hooks::{CaptureCommand, HookController};

const IPC_PIPE_NAME: windows::core::PCWSTR = w!(r"\\.\pipe\lumen-ipc");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliAction {
    DaemonOnly,
    Command(CaptureCommand),
}

fn parse_cli_args(args: impl IntoIterator<Item = String>) -> CliAction {
    for arg in args.into_iter().skip(1) {
        match arg.as_str() {
            "--capture" | "--region" => return CliAction::Command(CaptureCommand::Region),
            "--fullscreen" => return CliAction::Command(CaptureCommand::FullScreen),
            "--delay3" => return CliAction::Command(CaptureCommand::DelayedRegion(3)),
            "--delay5" => return CliAction::Command(CaptureCommand::DelayedRegion(5)),
            "--window" => return CliAction::Command(CaptureCommand::Window),
            "--scroll" => return CliAction::Command(CaptureCommand::Scroll),
            "--ocr" => return CliAction::Command(CaptureCommand::Ocr),
            "--record" | "--record-mp4" => return CliAction::Command(CaptureCommand::RecordMp4),
            "--record-gif" => return CliAction::Command(CaptureCommand::RecordGif),
            "--history" => return CliAction::Command(CaptureCommand::OpenHistory),
            "--settings" => return CliAction::Command(CaptureCommand::OpenSettings),
            "--cancel" => return CliAction::Command(CaptureCommand::CancelOverlay),
            "--quit" => return CliAction::Command(CaptureCommand::Quit),
            _ => {}
        }
    }
    CliAction::DaemonOnly
}

struct MutexGuard(HANDLE);

impl Drop for MutexGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn try_acquire_single_instance() -> Option<MutexGuard> {
    unsafe {
        let handle = CreateMutexW(None, false, w!(r"Local\LumenSingleInstance")).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            None
        } else {
            Some(MutexGuard(handle))
        }
    }
}

fn send_ipc_command(cmd: CaptureCommand) {
    let payload = match cmd {
        CaptureCommand::Region => b"region".as_slice(),
        CaptureCommand::FullScreen => b"fullscreen".as_slice(),
        CaptureCommand::DelayedRegion(3) => b"delay3".as_slice(),
        CaptureCommand::DelayedRegion(_) => b"delay5".as_slice(),
        CaptureCommand::Window => b"window".as_slice(),
        CaptureCommand::Scroll => b"scroll".as_slice(),
        CaptureCommand::Ocr => b"ocr".as_slice(),
        CaptureCommand::RecordMp4 => b"record_mp4".as_slice(),
        CaptureCommand::RecordGif => b"record_gif".as_slice(),
        CaptureCommand::OpenHistory => b"history".as_slice(),
        CaptureCommand::OpenSettings => b"settings".as_slice(),
        CaptureCommand::ReloadConfig => b"reload".as_slice(),
        CaptureCommand::CancelOverlay => b"cancel".as_slice(),
        CaptureCommand::Quit => b"quit".as_slice(),
        CaptureCommand::TogglePrintScreen(_) | CaptureCommand::ToggleStartWithWindows(_) => return,
    };

    for _ in 0..5 {
        unsafe {
            if let Ok(pipe) = CreateFileW(
                IPC_PIPE_NAME,
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            ) {
                let mut written = 0u32;
                let _ = WriteFile(pipe, Some(payload), Some(&mut written), None);
                let _ = CloseHandle(pipe);
                return;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn spawn_ipc_server(tx: Sender<CaptureCommand>) {
    thread::Builder::new()
        .name("lumen-ipc-server".to_owned())
        .spawn(move || loop {
            unsafe {
                // PIPE_ACCESS_INBOUND == 1
                let pipe = CreateNamedPipeW(
                    IPC_PIPE_NAME,
                    windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(1),
                    PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    256,
                    256,
                    0,
                    None,
                );
                if pipe.is_invalid() {
                    thread::sleep(Duration::from_millis(200));
                    continue;
                }

                let connected = match ConnectNamedPipe(pipe, None) {
                    Ok(()) => true,
                    Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
                };
                if connected {
                    let mut buf = [0u8; 64];
                    let mut read = 0u32;
                    if ReadFile(pipe, Some(&mut buf), Some(&mut read), None).is_ok() && read > 0 {
                        let msg = std::str::from_utf8(&buf[..read as usize])
                            .unwrap_or("")
                            .trim();
                        let cmd = match msg {
                            "region" => Some(CaptureCommand::Region),
                            "fullscreen" => Some(CaptureCommand::FullScreen),
                            "delay3" => Some(CaptureCommand::DelayedRegion(3)),
                            "delay5" => Some(CaptureCommand::DelayedRegion(5)),
                            "window" => Some(CaptureCommand::Window),
                            "scroll" => Some(CaptureCommand::Scroll),
                            "ocr" => Some(CaptureCommand::Ocr),
                            "record_mp4" => Some(CaptureCommand::RecordMp4),
                            "record_gif" => Some(CaptureCommand::RecordGif),
                            "history" => Some(CaptureCommand::OpenHistory),
                            "settings" => Some(CaptureCommand::OpenSettings),
                            "reload" => Some(CaptureCommand::ReloadConfig),
                            "cancel" => Some(CaptureCommand::CancelOverlay),
                            "quit" => Some(CaptureCommand::Quit),
                            _ => None,
                        };
                        if let Some(cmd) = cmd {
                            let _ = tx.send(cmd);
                        }
                    }
                    let _ = DisconnectNamedPipe(pipe);
                }
                let _ = CloseHandle(pipe);
            }
        })
        .expect("failed to spawn IPC server thread");
}

struct DaemonAnchorView;

impl gpui::Render for DaemonAnchorView {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        gpui::Empty
    }
}

fn main() {
    capture::init_dpi_awareness();
    let cli_action = parse_cli_args(env::args());

    let Some(_instance_guard) = try_acquire_single_instance() else {
        let cmd = match cli_action {
            CliAction::Command(cmd) => cmd,
            CliAction::DaemonOnly => CaptureCommand::Region,
        };
        send_ipc_command(cmd);
        return;
    };

    if matches!(
        cli_action,
        CliAction::Command(CaptureCommand::Quit | CaptureCommand::CancelOverlay)
    ) {
        return;
    }

    let mut cfg = Config::load_or_default();
    if cfg.start_with_windows && !system::is_packaged_msix() && !system::is_startup_enabled() {
        let _ = system::set_startup_enabled(true);
    } else if !cfg.start_with_windows && system::is_startup_enabled() {
        cfg.start_with_windows = true;
    }

    let (tx, rx) = mpsc::channel::<CaptureCommand>();

    if let CliAction::Command(cmd) = cli_action {
        let _ = tx.send(cmd);
    }

    spawn_ipc_server(tx.clone());
    let hooks = HookController::start(&cfg, tx.clone());
    let tray = TrayController::start(cfg.replace_print_screen, cfg.start_with_windows, tx.clone());
    let cmd_tx = tx;

    Application::new().run(move |cx| {
        // GPUI's Windows backend posts WM_QUIT when the last open window closes. Keep a tiny
        // hidden anchor window alive for the lifetime of the daemon so closing an overlay or
        // studio window does not exit the tray application.
        let mut anchor_window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Point::new(px(0.0), px(0.0)),
                        size: size(px(1.0), px(1.0)),
                    })),
                    titlebar: None,
                    focus: false,
                    show: false,
                    kind: WindowKind::PopUp,
                    is_movable: false,
                    is_resizable: false,
                    is_minimizable: false,
                    ..Default::default()
                },
                |_, cx| cx.new(|_| DaemonAnchorView),
            )
            .ok();
        system::trim_working_set();

        cx.spawn(async move |cx| {
            let hooks = hooks;
            let tray = tray;
            let mut last_cfg_mtime = config::config_modified_time();
            let mut cfg_poll_ticks = 0u32;
            loop {
                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        CaptureCommand::Region => {
                            let cfg_snapshot = cfg.clone();
                            let _ = cx.update(|cx| {
                                if let Err(e) = OverlaySession::open(CaptureMode::Region, cfg_snapshot, cx) {
                                    eprintln!("Lumen region capture error: {e:#}");
                                }
                            });
                        }
                        CaptureCommand::FullScreen => {
                            let cfg_snapshot = cfg.clone();
                            let _ = cx.update(|cx| {
                                if let Err(e) = overlay::capture_full_screen_now(cfg_snapshot, cx) {
                                    eprintln!("Lumen fullscreen capture error: {e:#}");
                                }
                            });
                        }
                        CaptureCommand::DelayedRegion(secs) => {
                            let cfg_snapshot = cfg.clone();
                            let tx_clone = cmd_tx.clone();
                            let _ = cx.update(|cx| {
                                if let Err(e) = TimerOverlay::start(secs, cfg_snapshot, tx_clone, cx) {
                                    eprintln!("Lumen timer capture error: {e:#}");
                                }
                            });
                        }
                        CaptureCommand::Window => {
                            let cfg_snapshot = cfg.clone();
                            let _ = cx.update(|cx| {
                                if let Err(e) = OverlaySession::open(CaptureMode::Window, cfg_snapshot, cx) {
                                    eprintln!("Lumen window capture error: {e:#}");
                                }
                            });
                        }
                        CaptureCommand::Scroll => {
                            let cfg_snapshot = cfg.clone();
                            let _ = cx.update(|cx| {
                                if let Err(e) = OverlaySession::open(CaptureMode::Scroll, cfg_snapshot, cx) {
                                    eprintln!("Lumen scroll capture error: {e:#}");
                                }
                            });
                        }
                        CaptureCommand::Ocr => {
                            let cfg_snapshot = cfg.clone();
                            let _ = cx.update(|cx| {
                                if let Err(e) = OverlaySession::open(CaptureMode::Ocr, cfg_snapshot, cx) {
                                    eprintln!("Lumen Pull Text capture error: {e:#}");
                                }
                            });
                        }
                        CaptureCommand::RecordMp4 => {
                            let cfg_snapshot = cfg.clone();
                            let _ = cx.update(|cx| {
                                if let Err(e) = OverlaySession::open(CaptureMode::RecordMp4, cfg_snapshot, cx) {
                                    eprintln!("Lumen MP4 record error: {e:#}");
                                }
                            });
                        }
                        CaptureCommand::RecordGif => {
                            let cfg_snapshot = cfg.clone();
                            let _ = cx.update(|cx| {
                                if let Err(e) = OverlaySession::open(CaptureMode::RecordGif, cfg_snapshot, cx) {
                                    eprintln!("Lumen GIF record error: {e:#}");
                                }
                            });
                        }
                        CaptureCommand::OpenHistory => {
                            let cfg_snapshot = cfg.clone();
                            let _ = cx.update(|cx| {
                                if let Err(e) = HistoryWindow::open(cfg_snapshot, cx) {
                                    eprintln!("Lumen history gallery error: {e:#}");
                                }
                            });
                        }
                        CaptureCommand::OpenSettings => {
                            let cfg_snapshot = cfg.clone();
                            let tx_clone = cmd_tx.clone();
                            let _ = cx.update(|cx| {
                                if let Err(e) = SettingsWindow::open(cfg_snapshot, tx_clone, cx) {
                                    eprintln!("Lumen settings window error: {e:#}");
                                }
                            });
                        }
                        CaptureCommand::ReloadConfig => {
                            cfg = Config::load_or_default();
                            last_cfg_mtime = config::config_modified_time();
                            hooks.set_replace_print_screen(cfg.replace_print_screen);
                            hooks.update_hotkeys(&cfg);
                            tray.sync_replace_print_screen(cfg.replace_print_screen);
                            tray.sync_start_with_windows(cfg.start_with_windows);
                            let _ = system::set_startup_enabled(cfg.start_with_windows);
                        }
                        CaptureCommand::CancelOverlay => {
                            let _ = cx.update(|cx| {
                                TimerOverlay::close_active(cx);
                                ScrollCaptureSession::close_active(cx);
                                RecordingSession::close_active(cx);
                                OverlaySession::close_active(cx);
                            });
                            system::trim_working_set();
                        }
                        CaptureCommand::TogglePrintScreen(enabled) => {
                            cfg.replace_print_screen = enabled;
                            hooks.set_replace_print_screen(enabled);
                            tray.sync_replace_print_screen(enabled);
                            let _ = cfg.save();
                            last_cfg_mtime = config::config_modified_time();
                        }
                        CaptureCommand::ToggleStartWithWindows(enabled) => {
                            if system::set_startup_enabled(enabled).is_ok() {
                                cfg.start_with_windows = enabled;
                                tray.sync_start_with_windows(enabled);
                                let _ = cfg.save();
                                last_cfg_mtime = config::config_modified_time();
                            } else {
                                tray.sync_start_with_windows(cfg.start_with_windows);
                            }
                        }
                        CaptureCommand::Quit => {
                            let _ = cx.update(|cx| {
                                TimerOverlay::close_active(cx);
                                ScrollCaptureSession::close_active(cx);
                                RecordingSession::close_active(cx);
                                OverlaySession::close_active(cx);
                                CornerStack::close_all(cx);
                                PinWindow::close_all(cx);
                                StudioWindow::close_all(cx);
                                HistoryWindow::close_all(cx);
                                SettingsWindow::close_all(cx);
                                if let Some(anchor) = anchor_window.take() {
                                    let _ = anchor.update(cx, |_, window, _| {
                                        window.remove_window();
                                    });
                                }
                                cx.quit();
                            });
                            return;
                        }
                    }
                }

                // Belt-and-suspenders focus-independent Escape fallback while overlay is open.
                if win_hooks::is_overlay_active()
                    && unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } < 0
                {
                    let _ = cx.update(|cx| {
                        OverlaySession::close_active(cx);
                    });
                }

                // Live hot-reload of external `%APPDATA%\lumen\config.toml` edits (~1.5s interval).
                cfg_poll_ticks = cfg_poll_ticks.wrapping_add(1);
                if cfg_poll_ticks % 125 == 0 {
                    let mtime = config::config_modified_time();
                    if mtime != last_cfg_mtime {
                        last_cfg_mtime = mtime;
                        cfg = Config::load_or_default();
                        hooks.set_replace_print_screen(cfg.replace_print_screen);
                        hooks.update_hotkeys(&cfg);
                        tray.sync_replace_print_screen(cfg.replace_print_screen);
                        tray.sync_start_with_windows(cfg.start_with_windows);
                        let _ = system::set_startup_enabled(cfg.start_with_windows);
                    }
                }

                cx.background_executor()
                    .timer(Duration::from_millis(12))
                    .await;
            }
        })
        .detach();
    });
}
