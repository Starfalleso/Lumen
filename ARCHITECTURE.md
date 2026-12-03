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
| [src/capture.rs](src/capture.rs) | DPI v2 init (`init_dpi_awareness`), `freeze_all_monitors` (GDI `BitBlt` primary + lazy DXGI Desktop Duplication fallback), window Z-order enumeration, `crop_region` with AA rounded corners, clipboard (`CF_DIBV5`, `PNG`, `CF_UNICODETEXT`, `CF_HDROP`), Win32 Save dialog (`PNG`/`JPG`/`WebP`), `rgba_to_render_image`. |
| [src/overlay.rs](src/overlay.rs) | Multi-monitor `OverlaySession` & `OverlayView` + `capture_full_screen_now`: transparent GPUI overlay over Win32 GDI backdrops, top floating mode bar (`Region`, `Full`, `Scroll`, `Pull Text`, `● MP4`, `● GIF`, `✕`), 8 adjustable selection handles + interior move, optional instant copy on release, single-canvas `11×11` pixel loupe (`paint_quad`), `#HEX` eyedropper (`C`), quick action bar, `SetCapture`/`ClipCursor` drag lock. |
| [src/beautify.rs](src/beautify.rs) | `StudioWindow` / `StudioView`: defaults to raw screenshot (`enabled: false`), one-click Style Presets + custom saved presets, canvas compositing (`CarbonDark`, `TokyoNight`, `CatppuccinMocha`, `NocturneViolet`, `Obsidian`, `SolidSlate`, `SolidLight`, `Transparent`, `AutoMatch`), `AspectPreset`, window frame chrome, `PNG`/`JPG`/`WebP` export, direct `gpui::canvas` `window.paint_image` preview with exact inverse mouse mapping, interactive tool & crop editing (with edge wrap-width & corner font-size text box handles). |
| [src/annotate.rs](src/annotate.rs) | Antialiased Win32 GDI `"Segoe UI"` text rendering (`gdi_measure_text`, `gdi_draw_text_into`), `Arrow`, `Line`, `Rect`, `Pen`, `Highlight`, wrapped `Text`, `StepBadge`, `Spotlight`, `Blur`, `AnnotationHistory` undo/redo, hit-testing, endpoint & resize helpers. |
| [src/ocr.rs](src/ocr.rs) | Offline `Windows.Media.Ocr` (`recognize_image`), `CatmullRom` upscaling + 24px padding + dark-mode inversion retry, `clean_extracted_text`, and regex `detect_secret_boxes` for **Auto-Blur Secrets**. |
| [src/pin.rs](src/pin.rs) | Always-on-top borderless `PinWindow` with Win32 `SetCapture`/`ReleaseCapture`, top-left anchored `-` / `+` and scroll-wheel proportional scaling, `Ctrl + Scroll` opacity, and responsive corner controls. |
| [src/stack.rs](src/stack.rs) | `CornerStack` (up to 4 floating corner cards per configurable corner & timeout) with quick Copy, Pin, Studio, Save, and Dismiss actions. |
| [src/recorder.rs](src/recorder.rs) | Native Windows Media Foundation `Mp4SinkWriter` (H.264 + optional 48 kHz stereo AAC audio, hardware transform fallback), optional cursor & click ripples, click-through `RecordingBorderView`, DPI-scaled `RecordingHudView` (`Sys`/`Mic` toggles, countdown, Pause/Resume), and post-save `RecordingDoneView` card (`CF_HDROP` auto-copy). |
| [src/gif_encode.rs](src/gif_encode.rs) | Zero-dependency pure-Rust GIF89a encoder (255-color adaptive median-cut palette, RGB555 LUT, Floyd-Steinberg dithering, duplicate-frame coalescing, and transparent changed-region delta frames). |
| [src/gif_trim.rs](src/gif_trim.rs) | Lightweight post-recording `GifTrimWindow` for previewing captured GIF frames and trimming start/end frames before encoding & copying. |
| [src/scroll_capture.rs](src/scroll_capture.rs) | `stitch_vertical_frames` overlap detector/blender + `ScrollCaptureSession` (synthetic wheel events via `SendInput`, instant `Space`/`Esc`/right-click/mouse-jiggle interruption, non-capturable HUD -> opens stitched capture in Studio). |
| [src/timer.rs](src/timer.rs) | Non-capturable countdown overlay (`3s` / `5s`) triggering region capture when countdown hits zero. |
| [src/history.rs](src/history.rs) | Persistent PNG ring buffer under `%LOCALAPPDATA%\lumen\history\` + `HistoryWindow` GPUI gallery (Copy, Pin, Edit in Studio, Reveal, Delete, Clear All). |
| [src/settings.rs](src/settings.rs) | Native GPUI `SettingsWindow` editing `Config`, interactive custom global hotkey capture, WASAPI device selectors, registry startup toggle, save path presets, and theme preview. |
| [src/config.rs](src/config.rs) | `Config` & `CustomBeautifyPreset` TOML schema (`%APPDATA%\lumen\config.toml`), `history_dir()`, `default_save_dir()`, `config_modified_time()`. |
| [src/theme.rs](src/theme.rs) | Shared dark/light UI theme palettes (`ThemeId`, `ThemePalette`). |
| [src/win_hooks.rs](src/win_hooks.rs) | `HookController`, `CaptureCommand`, `parse_hotkey`, dynamic multi-hotkey `RegisterHotKey`, atomic `OVERLAY_ACTIVE`, `SCROLL_ACTIVE`, and `PRINT_SCREEN_ENABLED` guards. |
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

6. **Overlay Performance (`src/overlay.rs`)**:
   - Keep per-mousemove work O(1) lightweight: the `11×11` loupe uses a single `canvas` + `window.paint_quad` calls instead of 121+ child `div()` elements, and `on_mouse_move` skips `cx.notify()` when local pixel `(lx, ly)` has not changed.

7. **Modal Win32 Dialogs Off Main Thread (`src/capture.rs`)**:
   - Never run synchronous Win32 modal loops (`GetSaveFileNameW`) on the GPUI main thread — nested message pumping re-enters GPUI's timer/task loop while `AppCell` is mutably borrowed (`BorrowMutError` panic). Always use `prompt_save_png_path_sta` on a dedicated STA background thread and await it via `cx.background_executor()`.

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
  - Unit tests (40 tests covering geometry, annotation hit-testing/wrapping, beautify compositing/caching, OCR preprocessing/regex, WASAPI resampling/mixing, adaptive GIF89a deltas, H.264/AAC MP4 muxing, `CF_HDROP` clipboard payloads, scroll stitching, config, history, pin resize):
    ```powershell
    cargo test --offline
    ```
  - Release build & installer (`output/LumenSetup-0.2.0.exe` via [packaging/inno/lumen.iss](packaging/inno/lumen.iss), automated on `v*` tags via [.github/workflows/release.yml](.github/workflows/release.yml)):
    ```powershell
    cargo build --release --offline
    .\packaging\build-installer.ps1
    ```
