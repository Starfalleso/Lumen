# Lumen Architecture

Internal engineering reference for **Lumen** — a single-binary, GPU-accelerated Windows 11 screenshot, pin, beautify, OCR, and screen recording utility written in Rust with **GPUI** (`gpui = "0.2.2"`), **Windows crate** (`windows = "0.58"`), and static CRT linking (`+crt-static` in [.cargo/config.toml](.cargo/config.toml)).

---

## 1. High-Level System Overview

Lumen runs as a **single-instance background tray daemon** that spawns short-lived, borderless or studio GPUI windows on demand and trims idle working-set memory after captures close.

```mermaid
flowchart LR
    CLI["CLI Invocations<br/>(--capture, --ocr, --quit...)"] -->|Named Pipe \\\\.\\pipe\\lumen-ipc| IPC["lumen-ipc-server thread"]
    HOOK["lumen-win-hooks thread<br/>(WH_KEYBOARD_LL + RegisterHotKey)"] -->|mpsc::Sender| MAIN
    TRAY["lumen-tray thread<br/>(Win32 Tray Icon + Menu)"] -->|mpsc::Sender| MAIN
    IPC -->|mpsc::Sender| MAIN

    subgraph MAIN["Main Thread — GPUI Application Event Loop (~12ms poll + async tasks)"]
        ANCHOR["Hidden DaemonAnchorView<br/>(keeps GPUI alive when 0 visible windows)"]
        CFG["Config Watcher<br/>(%APPDATA%\\lumen\\config.toml)"]
        OV["OverlaySession<br/>(Multi-monitor Capture + Top Mode Bar)"]
        TIM["TimerOverlay (3s / 5s)"]
        SCR["ScrollCaptureSession"]
        REC["RecordingSession (MP4 / GIF)"]
        TRIM["GifTrimWindow (Preview & Trim)"]
        STU["StudioWindow<br/>(Beautify + Annotate + Crop)"]
        PIN["PinWindow (Always-on-Top)"]
        STK["CornerStack"]
        HIS["HistoryWindow"]
        SET["SettingsWindow"]
    end
```

---

## 2. Process & Threading Model

| Thread / Entity | File | Responsibility |
| --- | --- | --- |
| **Single-Instance Guard** | [src/main.rs](src/main.rs) | Acquires `Local\LumenSingleInstance` mutex; secondary launches forward CLI actions over `\\.\pipe\lumen-ipc` and exit immediately. |
| **`lumen-ipc-server`** | [src/main.rs](src/main.rs) | Blocking `CreateNamedPipeW` loop parsing line/token commands into `CaptureCommand`. |
| **`lumen-win-hooks`** | [src/win_hooks.rs](src/win_hooks.rs) | Dedicated Win32 `GetMessageW` pump hosting `WH_KEYBOARD_LL` (for `VK_SNAPSHOT` and `VK_ESCAPE`) and `RegisterHotKey` (`Alt+Shift+S`). |
| **`lumen-tray`** | [src/tray.rs](src/tray.rs) | Dedicated Win32 hidden HWND + `Shell_NotifyIconW` tray icon with `64×64` RGBA icon generated from [assets/lumen.svg](assets/lumen.svg) in [build.rs](build.rs). |
| **GPUI Main Thread** | [src/main.rs](src/main.rs) | Owns `Application::new()`, drains `rx` every `12ms`, hot-reloads `config.toml` every ~`1.5s`, and dispatches window lifecycles. |
| **Background Capture / Encode / Audio Threads** | [src/recorder.rs](src/recorder.rs), [src/audio.rs](src/audio.rs), [src/scroll_capture.rs](src/scroll_capture.rs) | Worker threads capture screen rectangles (`capture_screen_rect_rgba`), run `lumen-audio-sys` / `lumen-audio-mic` WASAPI capture loops, stitch scroll frames, or encode H.264/AAC MP4 & delta GIF89a off the UI thread. |

---

## 3. Module Map

| Module | Role & Key Symbols |
| --- | --- |
| [src/main.rs](src/main.rs) | Entrypoint, CLI parser (`parse_cli_args`), single-instance mutex, IPC named pipe, `DaemonAnchorView`, command dispatcher, config hot-reload loop. |
| [src/audio.rs](src/audio.rs) | Native WASAPI `AudioMixer` + `list_audio_devices` enumerating active endpoints and capturing desktop loopback (`AUDCLNT_STREAMFLAGS_LOOPBACK`) and microphone streams, resampling and mixing to 48 kHz stereo PCM16. |
| [src/capture.rs](src/capture.rs) | DPI v2 init (`init_dpi_awareness`), `freeze_all_monitors` (GDI `BitBlt` primary + lazy DXGI Desktop Duplication fallback), window Z-order enumeration, `crop_region` with AA rounded corners, clipboard write & read (`CF_DIBV5`, `CF_DIB`, `PNG`, `CF_UNICODETEXT`, `CF_HDROP`), Win32 Save & Folder Picker dialogs (`prompt_save_image_path_sta`, `prompt_pick_folder_sta`), `save_image_with_ext_to_dir`, `rgba_to_render_image`, `send_scroll_wheel_at`. |
| [src/overlay.rs](src/overlay.rs) | Multi-monitor `OverlaySession` & `OverlayView`, `execute_after_capture_pipeline` (Redact → QR → OCR → Copy → Save → Studio/Pin/Stack), `capture_full_screen_now`: transparent GPUI overlay over Win32 GDI backdrops, top floating mode bar (`Region`, `Full`, `Scroll`, `Pull Text`, `● MP4`, `● GIF`, `✕`), mutually exclusive `Region` / `Full` toggling (`reset_to_hovering`), fresh drag inside snapped windows, 8 adjustable selection handles + interior move (with `finalize_pointer_release` & `is_left_mouse_down()` dropped-release recovery and toolbar `on_mouse_up` drag forwarding), optional instant copy on release, span-merged `11×11` pixel loupe (`paint_quad`), `#HEX` / `RGB` eyedropper (`C` / `Shift+C`), quick action bar (incl. `Scan QR`, hidden while actively moving/resizing), `SetCapture`/`ClipCursor` drag lock. |
| [src/beautify.rs](src/beautify.rs) | `StudioWindow` / `StudioView`: floating top/bottom pills, collapsible Beautify sidebar with Style Presets + custom saved presets, 8-icon grouped ShareX-style left rail with hover tooltips & contextual sub-mode pills (`Rect`/`Ellipse`/`Line` + `Fill`, `Pen`/`Highlight`, `Text`/`Callout`/`Step ①`, `Blur`/`Pixelate`/`Smart Erase`, `Spotlight`/`Magnify 2×`, `Crop`), HSV color wheel + brightness bar + Hex/RGB/HSL input + eyedropper, QR Code generator popover (`shape_line` caret/drag-selection/`Space` support; `Scan`, `Paste`, Stamp, Copy, Pin), `Ctrl+V` clipboard image paste, `Space+Drag` / middle-mouse canvas pan, 4-corner resize handles, `Shift`-constrain, mode-aware **Auto-Redact**, `Esc` cancel/reset (`Ctrl+W` closes), canvas compositing (`CarbonDark`, `TokyoNight`, `CatppuccinMocha`, `NocturneViolet`, `Obsidian`, `SolidSlate`, `SolidLight`, `Transparent`, `AutoMatch`), `AspectPreset`, window frame chrome, `PNG`/`JPG`/`WebP` export, direct `gpui::canvas` `window.paint_image` preview with exact inverse mouse mapping. |
| [src/annotate.rs](src/annotate.rs) | Antialiased Win32 GDI `"Segoe UI"` text rendering (`gdi_measure_text`, `gdi_draw_text_into`), `Arrow`, `Line`, `Rect` (`filled`), `Ellipse` (`filled`), `Pen`, `Highlight`, wrapped `Text`, `Callout`, `ImageStamp` (`crisp` nearest-neighbor for QR / triangle for logos), `StepBadge`, `Spotlight`, `Magnify`, `Blur`, `Pixelate`, `SmartErase`, `AnnotationHistory` undo/redo, hit-testing, endpoint/box resize (`is_box_resizable`, `set_rect_bounds`), and `constrain_drag_point` helpers. |
| [src/qr.rs](src/qr.rs) | Pure-Rust QR Code Byte-mode encoder (`encode_qr_matrix`, `render_qr_rgba`), Versions 1–10 (ECC Level M), GF(256) Reed-Solomon ECC, ISO/IEC 18004 MSB-first format bits with timing-pattern skipping, 8-mask penalty scoring, and offline QR scanner/decoder (`decode_qr_rgba` via `rqrr`, `--no-default-features`, with inverted dark-mode retry). |
| [src/ocr.rs](src/ocr.rs) | Offline `Windows.Media.Ocr` (`recognize_image`), `CatmullRom` upscaling + 24px padding + dark-mode inversion retry, `clean_extracted_text`, and regex `detect_secret_boxes` for **Auto-Blur Secrets**. |
| [src/pin.rs](src/pin.rs) | Always-on-top borderless `PinWindow` with Win32 `SetCapture`/`ReleaseCapture`, top-left anchored `-` / `+` and scroll-wheel proportional scaling, `Ctrl + Scroll` opacity, and responsive corner controls. |
| [src/stack.rs](src/stack.rs) | `CornerStack` (up to 4 floating corner cards per configurable corner & timeout, `0` = never auto-dismiss, hover pauses countdown) with quick Copy, Pin, Studio, Save, and Dismiss actions. |
| [src/recorder.rs](src/recorder.rs) | Native Windows Media Foundation `Mp4SinkWriter` (H.264 + optional 48 kHz stereo AAC audio, hardware transform fallback), optional cursor & click ripples, click-through `RecordingBorderView`, DPI-scaled `RecordingHudView` (`Sys`/`Mic` toggles, countdown, Pause/Resume), and post-save `RecordingDoneView` card (`CF_HDROP` auto-copy, respects `stack_timeout_secs == 0`). |
| [src/gif_encode.rs](src/gif_encode.rs) | Zero-dependency pure-Rust GIF89a encoder (255-color adaptive median-cut palette, RGB555 LUT, Floyd-Steinberg dithering, duplicate-frame coalescing, and transparent changed-region delta frames). |
| [src/gif_trim.rs](src/gif_trim.rs) | Lightweight post-recording `GifTrimWindow` for previewing captured GIF frames and trimming start/end frames before encoding & copying. |
| [src/scroll_capture.rs](src/scroll_capture.rs) | `stitch_vertical_frames` overlap detector/blender (`max_overlap = bh - 8`, right-edge scrollbar exclusion, sticky-header/footer interior-band fallback, raw-buffer slice merge) + `ScrollCaptureSession` (synthetic wheel events via `SendInput` with 20ms cursor settle, continuous scrolling until `Esc`/`Space`/right-click/HUD without cursor-movement abort, non-capturable HUD -> opens stitched capture in Studio). |
| [src/timer.rs](src/timer.rs) | Non-capturable countdown overlay (`3s` / `5s`) triggering region capture when countdown hits zero. |
| [src/history.rs](src/history.rs) | Persistent PNG ring buffer under `%LOCALAPPDATA%\lumen\history\` (`history_stats`, `clear_history_dir`, `prune_history_dir`) + `HistoryWindow` GPUI gallery (Copy, Pin, Edit in Studio, Reveal, Delete, Clear All). |
| [src/settings.rs](src/settings.rs) | Multi-page 7-tab GPUI `SettingsWindow` (**General**, **Capture & Stack**, **Automation**, **Hotkeys**, **Recording**, **Storage & History**, **About**; `Ctrl+1..7`) with theme swatches, 2×2 corner picker, `Never` auto-dismiss, live pipeline preview, all 6 editable hotkeys + conflict warnings, WASAPI device selectors & refresh, native folder picker, history usage & 2-click clear/reset, and preset removal. |
| [src/config.rs](src/config.rs) | `Config`, `AfterCaptureTasks`, `AutoSaveFormat`, and `CustomBeautifyPreset` TOML schema (`%APPDATA%\lumen\config.toml`), `history_dir()`, `default_save_dir()`, `config_modified_time()`. |
| [src/theme.rs](src/theme.rs) | Shared dark/light UI theme palettes (`ThemeId`, `ThemePalette`). |
| [src/win_hooks.rs](src/win_hooks.rs) | `HookController`, `CaptureCommand`, `parse_hotkey`, dynamic multi-hotkey `RegisterHotKey`, atomic `OVERLAY_ACTIVE`, `SCROLL_ACTIVE` (global `Esc`/`Space` stops & stitches), and `PRINT_SCREEN_ENABLED` guards. |
| [src/win_window.rs](src/win_window.rs) | Low-level Win32 window styling (`style_overlay_window`, `create_backdrop_window`, `destroy_backdrop_window`, `make_click_through`, `exclude_from_capture`, `clip_cursor_rect`, `WM_NCHITTEST` `HTCLIENT` + `WM_SETTINGCHANGE` guard subclass, DPI work-area queries). |
| [src/system.rs](src/system.rs) | `is_packaged_msix()`, `is_startup_enabled()` / `set_startup_enabled()` (`HKCU\...\Run`), `trim_working_set()` (`K32EmptyWorkingSet`). |
| [build.rs](build.rs) | Rasterizes [assets/lumen.svg](assets/lumen.svg) via `resvg` into embedded multi-resolution `.ico` (`winresource`) and `OUT_DIR/tray_icon_64.rgba`. |

---

## 4. Critical GPUI & Win32 Invariants

Future edits **must preserve** these invariants discovered and verified against `gpui = "0.2.2"` on Windows 11:

1. **Daemon Anchor Window (`src/main.rs`)**:
   - `gpui 0.2.2`'s Windows backend (`WM_GPUI_CLOSE_ONE_WINDOW` in `platform/windows/platform.rs`) calls `PostQuitMessage(0)` whenever `raw_window_handles` becomes empty.
   - `DaemonAnchorView` (1×1 `WindowKind::PopUp`, `show: false`, `focus: false`) MUST remain open for the daemon lifetime and be explicitly removed right before `cx.quit()`.

2. **Re-entrant Win32 Sizing (`src/pin.rs`)**:
   - Never call `SetWindowPos` synchronously inside GPUI mouse/render callbacks (causes re-entrant `WM_SIZE` borrow conflicts on `Window`). Always wrap `SetWindowPos` inside `App::defer(cx, ...)`.

3. **Exact Coordinate Mapping in Studio (`src/beautify.rs`)**:
   - Never pair sibling `gpui::img` with `canvas` for interactive overlays; `gpui::img` sets `style.aspect_ratio` differently from `Bounds<Pixels>`. `StudioView` paints `preview_image` directly inside `gpui::canvas` with `ObjectFit::Contain.get_bounds(...)` and maps pointer events through `map_point_to_source`.

4. **GPU Atlas Leak Prevention (`src/overlay.rs`, `src/beautify.rs`)**:
   - Whenever replacing or closing a `RenderImage`, call `window.drop_image(img)` before dropping/removing the window so GPUI frees `DirectXAtlas` tiles.

5. **Overlay Input & Self-Capture Guards (`src/win_hooks.rs`, `src/overlay.rs`)**:
   - `OVERLAY_ACTIVE` is set while overlays are open so `PrtSc` (`VK_SNAPSHOT`) and `Alt+Shift+S` are swallowed rather than re-freezing the dimmed overlay.
   - `capture::freeze_all_monitors()` captures via GDI `BitBlt` first and keeps DXGI Desktop Duplication as a lazy error fallback to avoid D3D11/AcquireNextFrame timeout stalls on static desktops.
   - Recording and countdown HUDs enable `WDA_EXCLUDEFROMCAPTURE` so they never appear inside captures/recordings.

6. **Overlay Performance & Release Safety (`src/overlay.rs`)**:
   - Keep per-mousemove work O(1) lightweight: the `11×11` loupe uses a single `canvas` with horizontally span-merged `window.paint_quad` calls instead of 121 separate quads/divs, `on_mouse_move` skips `cx.notify()` when local pixel `(lx, ly)` or adjusted `rect` has not changed, and `quick-bar` is hidden while actively moving/resizing.
   - `on_mouse_move` checks `win_window::is_left_mouse_down()` to recover from any missed/swallowed `WM_LBUTTONUP`, and both `quick-bar` and `top-mode-panel` forward `on_mouse_up` for active drags before `cx.stop_propagation()`.

7. **Modal Win32 Dialogs Off Main Thread (`src/capture.rs`)**:
   - Never run synchronous Win32 modal loops (`GetSaveFileNameW`, `IFileOpenDialog::Show`) on the GPUI main thread — nested message pumping re-enters GPUI's timer/task loop while `AppCell` is mutably borrowed (`BorrowMutError` panic). Always use `prompt_save_png_path_sta` / `prompt_pick_folder_sta` on a dedicated STA background thread and await/return the result cleanly.

8. **Studio Preview Frame Budget (`src/beautify.rs`)**:
   - Drag-time handlers in `on_canvas_mouse_move` must call `mark_preview_dirty()` (not `rebuild_preview`) so a burst of mouse events between frames costs one rebuild, performed at the top of `StudioView::render`. Discrete actions (mouse down/up, buttons) still rebuild immediately.
   - The static gradient + shadow background is cached in `bg_cache` (`render_beautified_cached`, keyed by `BgKey`). Clear `bg_cache` whenever `preview_source` changes (crop / reset crop) because `AutoMatch` samples the source image.

9. **Win32 GDI Backdrop & Edge Hit-Testing (`src/win_window.rs`, `src/overlay.rs`)**:
   - The frozen desktop snapshot is rendered in a pure Win32 GDI `BitBlt` window (`create_backdrop_window`) underneath a `WindowBackgroundAppearance::Transparent` GPUI overlay (`+1px` height) to avoid Windows 11 DWM DirectFlip / MPO edge stalls.
   - `#lumen-overlay-root` keeps `.bg(gpui::rgba(0x00000001))` and `guarded_wndproc` returns `HTCLIENT` on `WM_NCHITTEST` so transparent pixels and 1px monitor edges remain hit-test solid.

---

## 5. Build, Test & Packaging Notes

- **Compiler / Linker**:
  - `.cargo/config.toml` sets `-C target-feature=+crt-static` for zero `VCRUNTIME` / `UCRTBASE` runtime dependencies.
  - Note on sandboxed builds: `gpui = "0.2.2"` compiles HLSL shaders with `fxc.exe` during `cargo build` (`#include "alpha_correction.hlsl"`), and `sccache.exe` (`RUSTC_WRAPPER`) requires socket access if enabled.
- **Commands**:
  - Unit tests (47 tests covering geometry, annotation hit-testing/wrapping/filled shapes/callout/stamp/resize/Shift-constrain, beautify compositing/caching/6-handle text resize, QR matrix/rendering & encode/decode roundtrip, OCR preprocessing/regex, WASAPI resampling/mixing, adaptive GIF89a deltas, H.264/AAC MP4 muxing, `CF_HDROP` clipboard payloads, scroll stitching incl. sticky headers, config, history, pin resize):
    ```powershell
    cargo test --offline
    ```
  - Release build & installer (`output/LumenSetup-0.4.0.exe` via [packaging/inno/lumen.iss](packaging/inno/lumen.iss), automated on `v*` tags via [.github/workflows/release.yml](.github/workflows/release.yml)):
    ```powershell
    cargo build --release --offline
    .\packaging\build-installer.ps1
    ```
