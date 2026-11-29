<p align="center">
  <img src="assets/lumen.svg" width="104" alt="Lumen logo" />
</p>

<h1 align="center">Lumen</h1>

<p align="center">
  <em>A fast, lightweight, CleanShot-style screenshot, pin, beautify, OCR, and screen recording utility for Windows 11.</em>
</p>

<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-2024_Edition-orange?style=flat-square&logo=rust" />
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

1. Download and run **`LumenSetup-0.1.0.exe`** from **[GitHub Releases](https://github.com/Starfalleso/Lumen/releases/latest)** (per-user install to `%LOCALAPPDATA%\Programs\Lumen`, no admin prompt required).
2. In Windows 11, open **Settings → Accessibility → Keyboard** and turn **Off** **"Use the Print screen key to open screen capture"** so `PrtSc` opens Lumen directly.
3. Press **`PrtSc`** anytime — Lumen stays quietly in the system tray and trims idle working-set RAM after captures.

## Highlights

- **Instant capture overlay.** Captures desktop framebuffers immediately without blocking on GPU duplication timeouts, complete with a floating top mode bar (`Region`, `Window`, `Full`, `Scroll`, `Pull Text`, `● MP4`, `● GIF`), single-canvas `11×11` pixel loupe, `#HEX` eyedropper (`C`), and quick action bar.
- **Floating corner stack & always-on-top pins.** Keep up to 4 recent captures tucked into any screen corner with native OLE drag-and-drop (`CF_HDROP`), or pin any capture on top with smooth diagonal corner resize, `+` / `-` zoom, and scroll-wheel opacity.
- **Beautify & Annotate Studio.** Compose with gradient, solid, transparent, or auto-matched backgrounds, aspect-ratio presets, and window frame chrome. Annotate with `Select` (drag, resize, live recolor, double-click text edit), `Arrow`, `Line`, `Rect`, `Pen`, `Highlight`, `Text`, `Step` badge, `Spotlight`, `Blur`, `Crop`, Undo/Redo, and offline **Auto-Blur Secrets**.
- **Pull Text (offline OCR).** Extract text from any screen region using native `Windows.Media.Ocr` with automatic dark-mode inversion retry and punctuation cleanup.
- **Native MP4 & GIF recording.** Hardware/software H.264 `MP4` with WASAPI system audio + microphone muxed as AAC (toggleable `Sys`/`Mic` right on the HUD) and adaptive 255-color median-cut + Floyd-Steinberg delta-frame animated `GIF89a`, with a live click-through capture border, optional `3s`/`5s` countdown, and automatic `CF_HDROP` clipboard copy + corner Done card.
- **Delayed capture, scrolling stitch, history & settings.** Includes `3s` / `5s` countdown timers, vertical scrolling capture stitching, a local Capture History Gallery, and a native Settings window backed by live hot-reloaded `%APPDATA%\lumen\config.toml`.
- **Single-binary simplicity.** Statically linked CRT (`+crt-static`), pure Win32 tray & global hook threads, and automatic idle RAM trimming.

## Shortcuts

| Context | Shortcut | Action |
| --- | --- | --- |
| Global | `PrtSc` | Capture Region (ignored while overlay is open) |
| Global | `Alt + PrtSc` | Capture Window |
| Global | `Shift + PrtSc` | Pull Text (OCR) |
| Global | `Alt + Shift + S` | Fallback capture hotkey |
| Overlay | `F` or `Ctrl + A` | Select full monitor |
| Overlay | `C` | Copy hovered pixel `#HEX` color |
| Overlay | `Enter` or `Ctrl + C` | Copy active selection |
| Overlay | `Ctrl + S` | Save active selection |
| Overlay | `Esc` or Right-click | Cancel overlay |
| Pin Window | `+` / `-` or Mouse Wheel | Zoom / Adjust opacity |

## CLI & IPC

<details id="cli--ipc">
<summary><strong>Named-pipe CLI flags</strong> — dispatch commands directly to the running tray daemon</summary>

A running Lumen instance owns `Local\LumenSingleInstance` and listens on `\\.\pipe\lumen-ipc`:

```text
--capture | --region     Open region capture overlay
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

# Run tests, build release binary, stage MSIX layout, and compile output\LumenSetup-0.1.0.exe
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
