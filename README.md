<p align="center">
  <img src="assets/lumen.svg" width="104" alt="Lumen logo" />
</p>

<h1 align="center">Lumen</h1>

<p align="center">
  <em>A fast, lightweight, CleanShot-style screenshot, pin, beautify, OCR, and screen recording utility for Windows 11.</em>
</p>

<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2021_Edition-orange?style=flat-square&logo=rust" />
  <img alt="GPUI" src="https://img.shields.io/badge/UI-GPUI_0.2.2-5865F2?style=flat-square" />
  <img alt="Platform" src="https://img.shields.io/badge/Windows-11-0078D4?style=flat-square&logo=windows11" />
  <img alt="Runtime Deps" src="https://img.shields.io/badge/Dependencies-Zero_Runtime-10B981?style=flat-square" />
  <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/License-GPLv3%2B-blue?style=flat-square" /></a>
</p>

<p align="center">
  <a href="#quickstart">Quickstart</a> •
  <a href="#highlights">Highlights</a> •
  <a href="#shortcuts">Shortcuts</a> •
  <a href="#cli--ipc">CLI</a> •
  <a href="ARCHITECTURE.md">Architecture</a> •
  <a href="LICENSE">License</a>
</p>

---

**Lumen** replaces the heavy Windows Snipping Tool with a GPU-accelerated, single-binary daemon written in Rust and GPUI (`+crt-static`, zero external DLLs, FFmpeg, or runtimes). Press `PrtSc` to capture immediately, float thumbnails in the corner, pin references on top, annotate or beautify in Studio, pull text offline, or record crisp MP4s and animated GIFs.

## Quickstart

1. Download and run **`LumenSetup-0.4.0.exe`** from **[GitHub Releases](https://github.com/Starfalleso/Lumen/releases/latest)** (per-user install to `%LOCALAPPDATA%\Programs\Lumen`, no admin prompt required).
2. During setup, keep **"Use Lumen for the Print Screen (PrtSc) key"** checked (uninstalling automatically restores Windows Snipping Tool), or toggle it manually in Windows **Settings → Accessibility → Keyboard**.
3. Press **`PrtSc`** anytime — Lumen stays quietly in the system tray and trims idle working-set RAM after captures.

## Highlights

- **Instant capture overlay.** Captures desktop framebuffers immediately without blocking on GPU duplication timeouts, complete with a floating top mode bar (`Region`, `Full`, `Scroll`, `Pull Text`, `● MP4`, `● GIF`), clean `Region` / `Full` toggling (click `Region` or `Full` again to re-select), fresh region dragging inside snapped windows, adjustable 8-handle region fine-tuning, optional **Instant Copy on Release**, span-merged `11×11` pixel loupe, `#HEX` / `RGB` eyedropper (`C` / `Shift + C`), and a quick action bar with **`Scan QR`** decoding (auto-hidden while dragging for smooth resizing).
- **Floating corner stack & always-on-top pins.** Keep up to 4 recent captures tucked into any screen corner with configurable auto-dismiss seconds **or `Never` (indefinite)** (pauses on hover), or pin any capture on top with smooth `-` / `+` and scroll-wheel zoom (anchored in place) plus `Ctrl + Scroll` opacity.
- **Lumen Studio (Beautify & Annotate).** Floating top/bottom pills, collapsible **Beautify Frame** sidebar with one-click **Style Presets** (*Nocturne Card*, *Docs*, *Minimal*, *Clean Window*, or custom saved presets), and `PNG` / `JPG` / `WebP` export. Features an 8-icon grouped ShareX-style left rail with hover tooltips and contextual sub-mode pills (`Select`, `Arrow`, `Shape` [`Rect` / `Ellipse` / `Line` + `Fill` toggle], `Draw` [`Pen` / `Highlight`], `Text` [`Text` / `Callout` / `Step ①`], `Redact` [`Blur` / `Pixelate` / `Smart Erase`], `Focus` [`Spotlight` / `Magnify 2×`], `Crop`), HSV **Color Wheel** with brightness bar, Hex/RGB/HSL input & eyedropper, 4-corner resize handles, `Shift`-constrain (`1:1` shapes / `45°` arrows & lines), `Ctrl + V` clipboard image paste, `Space + Drag` / middle-mouse canvas pan, Undo/Redo, mode-aware **Auto-Redact** (offline OCR), and a built-in **QR Code Generator & Scanner** (full cursor/drag-selection/`Space` support; `Scan`, `Paste`, Stamp, Copy, or Pin).
- **Pull Text (offline OCR) & QR Scanner.** Extract text from any screen region using native `Windows.Media.Ocr` with automatic dark-mode inversion retry and punctuation cleanup, and decode QR codes offline (including inverted dark-mode codes) with `rqrr`.
- **Automate Tasks (After Capture).** Configure a ShareX-style post-capture pipeline in Settings: **Auto-Redact Secrets**, **Auto-Scan QR Code**, **Auto-Copy Text (OCR)**, **Copy Image**, **Auto-Save** (`PNG` / `JPG` / `WebP`), and destination (**Auto-Open Studio**, **Auto-Pin**, or **Corner Stack**).
- **Native MP4 & GIF recording.** Hardware/software H.264 `MP4` with selectable WASAPI output/microphone devices muxed as AAC (toggleable `Sys`/`Mic` right on the HUD), optional **Click Ripples**, adaptive 255-color `GIF89a`, and a post-recording **GIF Preview & Trim** window for clipping start/end frames before copying.
- **Multi-page Settings, hotkeys, scrolling stitch & history.** A 7-tab sidebar Preferences window (**General**, **Capture & Stack**, **Automation**, **Hotkeys**, **Recording**, **Storage & History**, **About**; `Ctrl + 1..7` to switch tabs) with native **`Browse...`** folder selection, live history usage & 2-click cleanup, duplicate-hotkey conflict warnings for all 6 global hotkeys, and hot-reloadable `%APPDATA%\lumen\config.toml`. Scrolling capture runs continuously with sticky-header fallback stitching (cursor movement won't abort it) until you press `Esc` / `Space` / right-click / HUD **Done & Stitch** (or **Cancel** to discard).
- **Single-binary simplicity.** Statically linked CRT (`+crt-static`), pure Win32 tray & global hook threads, and automatic idle RAM trimming.

## Shortcuts

| Context | Shortcut | Action |
| --- | --- | --- |
| Global | `PrtSc` | Capture Region (ignored while overlay is open) |
| Global | `Alt + PrtSc` | Capture Window |
| Global | `Shift + PrtSc` | Pull Text (OCR) |
| Global | `Alt + Shift + S` | Fallback capture hotkey (configurable + optional Full Screen / OCR / MP4 / GIF / Scroll hotkeys in Settings) |
| Overlay | `F` or `Ctrl + A` | Select full monitor |
| Overlay | `C` / `Shift + C` | Copy hovered pixel `#HEX` or `RGB` color |
| Overlay | `Enter` or `Ctrl + C` | Copy active selection |
| Overlay | `Ctrl + S` | Save active selection |
| Overlay | `Esc` or Right-click | Cancel overlay |
| Scroll Capture | `Esc` / `Space` / Right-click | Stop & open stitched capture in Studio |
| Scroll Capture | HUD **Cancel** | Discard scroll capture |
| Studio | `Shift` + Drag | Constrain shapes to `1:1`, arrows/lines to `45°` |
| Studio | `Ctrl + Scroll` | Zoom canvas (`50%–400%`) |
| Studio | `Space + Drag` or Middle-drag | Pan zoomed canvas |
| Studio | `Ctrl + V` | Paste clipboard image as movable/resizable layer |
| Studio | `Ctrl + Z` / `Ctrl + Y` | Undo / Redo annotation |
| Studio | `Esc` | Cancel active drag/selection or return to `Select` (`Ctrl + W` closes Studio) |
| Settings | `Ctrl + 1..7` | Switch between Settings pages (`Esc` or `Ctrl + W` closes) |
| Pin Window | `+` / `-` or Mouse Wheel | Scale pin size (`Ctrl + Wheel` adjusts opacity) |

## CLI & IPC

<details id="cli--ipc">
<summary><strong>Named-pipe CLI flags</strong> — dispatch commands directly to the running tray daemon</summary>

A running Lumen instance owns `Local\LumenSingleInstance` and listens on `\\.\pipe\lumen-ipc`:

```text
--capture | --region     Open region capture overlay
--fullscreen             Capture current monitor immediately
--delay3  | --delay5     Start 3s or 5s delayed capture
--window                 Capture a window
--scroll                 Start scrolling capture
--ocr                    Start Pull Text (OCR) capture
--record  | --record-mp4 Record region to MP4
--record-gif             Record region to animated GIF
--history                Open Capture History gallery
--settings               Open Settings window
--cancel                 Cancel active overlay, timer, or recording
--quit                   Quit background daemon cleanly
```

</details>

<details>
<summary><strong>Configuration &amp; storage paths</strong> — TOML config with live ~1.5s hot-reload</summary>

- **Config**: `%APPDATA%\lumen\config.toml` (auto-reloaded on external edits; also configurable via the tray **Settings...** window)
- **Capture History**: `%LOCALAPPDATA%\lumen\history\` (PNG ring buffer)
- **Default Saves**: `%USERPROFILE%\Pictures\Lumen\`

</details>

<details>
<summary><strong>Building &amp; packaging from source</strong> — Rust + MSVC + Inno Setup 6</summary>

```powershell
# Run unit tests
cargo test

# Build optimized release binary (static CRT via .cargo/config.toml)
cargo build --release

# Run tests, build release binary, and compile output\LumenSetup-0.4.0.exe
.\packaging\build-installer.ps1
```

Key files:
- Build & crate manifest: [Cargo.toml](Cargo.toml), [.cargo/config.toml](.cargo/config.toml), [build.rs](build.rs)
- Packaging: [packaging/build-installer.ps1](packaging/build-installer.ps1), [packaging/inno/lumen.iss](packaging/inno/lumen.iss), [packaging/msix/AppxManifest.xml](packaging/msix/AppxManifest.xml)
- Technical overview: [ARCHITECTURE.md](ARCHITECTURE.md)

</details>

## Architecture & Contributing

See **[ARCHITECTURE.md](ARCHITECTURE.md)** for the complete module map, threading model, GPUI/Win32 invariants, and build/test notes.

## License

Copyright (C) 2026 Vagner Lopes — licensed under **GNU GPL v3.0 or later (`GPL-3.0-or-later`)**, see [LICENSE](LICENSE).
