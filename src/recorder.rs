use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, CursorStyle, Point, Render, SharedString,
    Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowKind,
    WindowOptions, div, prelude::*, px, size,
};
use image::RgbaImage;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::Media::MediaFoundation::{
    IMFSinkWriter, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION,
    MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Audio,
    MFMediaType_Video, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup, MFVideoFormat_H264,
    MFVideoFormat_RGB32, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::core::PCWSTR;

use crate::audio::AudioMixer;
use crate::capture::{self, PhysicalRect};
use crate::config::Config;
use crate::gif_encode::GifEncoder;
use crate::gif_trim::{GifTrimWindow, RecordedGifClip};
use crate::stack::compute_stack_card_rect;
use crate::theme::ThemePalette;
use crate::win_window;

const AUDIO_SAMPLE_RATE: u32 = 48_000;
const AUDIO_CHANNELS: u32 = 2;

/// Output container format for screen recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordFormat {
    Mp4,
    Gif,
}

impl RecordFormat {
    fn label(self) -> &'static str {
        match self {
            RecordFormat::Mp4 => "MP4",
            RecordFormat::Gif => "GIF",
        }
    }

    fn ext(self) -> &'static str {
        match self {
            RecordFormat::Mp4 => "mp4",
            RecordFormat::Gif => "gif",
        }
    }
}

#[inline]
fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

/// Hardware/software-accelerated H.264 (+ optional AAC audio) MP4 writer built directly on
/// Windows Media Foundation.
pub struct Mp4SinkWriter {
    writer: Option<IMFSinkWriter>,
    video_stream_index: u32,
    audio_stream_index: Option<u32>,
    width: u32,
    height: u32,
    frame_duration_hns: i64,
    mf_started: bool,
    com_initialized: bool,
    finalized: bool,
}

impl Mp4SinkWriter {
    /// Creates an H.264 MP4 sink writer at `path` for `width x height` at `fps`,
    /// optionally muxing a 48 kHz stereo AAC audio stream from 16-bit PCM input.
    pub fn new(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        enable_audio: bool,
    ) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("creating recording dir {}", parent.display()))?;
            }
        }

        let even_w = (width & !1).max(16);
        let even_h = (height & !1).max(16);
        let fps = fps.clamp(10, 60);
        let bitrate = if fps >= 50 { 10_000_000 } else { 6_000_000 };

        let mut com_initialized = false;
        let mut mf_started = false;

        unsafe {
            let hr_com = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr_com.is_ok() {
                com_initialized = true;
            }
        }

        let init_res = (|| -> Result<(IMFSinkWriter, u32, Option<u32>)> {
            unsafe {
                MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).context("MFStartup failed")?;
            }
            mf_started = true;

            let wide_path: Vec<u16> = path
                .as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();

            let writer = unsafe {
                let mut attrs = None;
                let with_hw = if MFCreateAttributes(&mut attrs, 1).is_ok() {
                    if let Some(ref a) = attrs {
                        let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
                    }
                    MFCreateSinkWriterFromURL(
                        PCWSTR(wide_path.as_ptr()),
                        None,
                        attrs.as_ref(),
                    )
                } else {
                    Err(windows::core::Error::from_hresult(
                        windows::Win32::Foundation::E_FAIL,
                    ))
                };
                match with_hw {
                    Ok(w) => w,
                    Err(_) => MFCreateSinkWriterFromURL(PCWSTR(wide_path.as_ptr()), None, None)
                        .context("MFCreateSinkWriterFromURL failed")?,
                }
            };

            let out_type = unsafe { MFCreateMediaType().context("MFCreateMediaType output")? };
            unsafe {
                out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
                out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
                out_type.SetUINT32(
                    &MF_MT_INTERLACE_MODE,
                    MFVideoInterlace_Progressive.0 as u32,
                )?;
                out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(even_w, even_h))?;
                out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
                out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
            }
            let video_stream_index =
                unsafe { writer.AddStream(&out_type).context("AddStream H.264")? };

            let in_type = unsafe { MFCreateMediaType().context("MFCreateMediaType input")? };
            unsafe {
                in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
                in_type.SetUINT32(
                    &MF_MT_INTERLACE_MODE,
                    MFVideoInterlace_Progressive.0 as u32,
                )?;
                in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(even_w, even_h))?;
                in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
                in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;

                writer
                    .SetInputMediaType(video_stream_index, &in_type, None)
                    .context("SetInputMediaType RGB32")?;
            }

            let audio_stream_index = if enable_audio {
                unsafe { configure_aac_audio_stream(&writer) }.ok()
            } else {
                None
            };

            unsafe {
                writer.BeginWriting().context("BeginWriting")?;
            }

            Ok((writer, video_stream_index, audio_stream_index))
        })();

        match init_res {
            Ok((writer, video_stream_index, audio_stream_index)) => Ok(Self {
                writer: Some(writer),
                video_stream_index,
                audio_stream_index,
                width: even_w,
                height: even_h,
                frame_duration_hns: 10_000_000i64 / fps as i64,
                mf_started,
                com_initialized,
                finalized: false,
            }),
            Err(err) => {
                unsafe {
                    if mf_started {
                        let _ = MFShutdown();
                    }
                    if com_initialized {
                        CoUninitialize();
                    }
                }
                Err(err)
            }
        }
    }

    /// Returns `true` if an AAC audio stream was configured on this writer.
    #[allow(dead_code)]
    pub fn has_audio_stream(&self) -> bool {
        self.audio_stream_index.is_some()
    }

    /// Writes one RGBA frame as bottom-up RGB32/BGRA into the H.264 stream.
    pub fn write_frame(&mut self, img: &RgbaImage, frame_index: u64) -> Result<()> {
        let Some(ref writer) = self.writer else {
            return Err(anyhow!("sink writer already finalized"));
        };
        let owned;
        let frame = if img.width() != self.width || img.height() != self.height {
            owned = image::imageops::resize(
                img,
                self.width,
                self.height,
                image::imageops::FilterType::Triangle,
            );
            &owned
        } else {
            img
        };

        let w = self.width as usize;
        let h = self.height as usize;
        let buf_len = (w * h * 4) as u32;

        unsafe {
            let buffer = MFCreateMemoryBuffer(buf_len).context("MFCreateMemoryBuffer")?;
            let mut dst_ptr: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut dst_ptr, None, None).context("Buffer Lock")?;
            let dst = std::slice::from_raw_parts_mut(dst_ptr, buf_len as usize);

            // RGB32 in Media Foundation defaults to bottom-up BGRA scanlines.
            for row in 0..h {
                let src_y = (h - 1 - row) as u32;
                let row_off = row * w * 4;
                for col in 0..w {
                    let p = frame.get_pixel(col as u32, src_y).0;
                    let idx = row_off + col * 4;
                    dst[idx] = p[2];
                    dst[idx + 1] = p[1];
                    dst[idx + 2] = p[0];
                    dst[idx + 3] = 255;
                }
            }

            let _ = buffer.Unlock();
            buffer.SetCurrentLength(buf_len)?;

            let sample = MFCreateSample().context("MFCreateSample")?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(frame_index as i64 * self.frame_duration_hns)?;
            sample.SetSampleDuration(self.frame_duration_hns)?;

            writer
                .WriteSample(self.video_stream_index, &sample)
                .context("WriteSample video")?;
        }
        Ok(())
    }

    /// Writes interleaved 48 kHz 16-bit stereo PCM samples into the AAC audio stream.
    pub fn write_audio_pcm16(
        &mut self,
        samples: &[i16],
        audio_frames_written: &mut u64,
    ) -> Result<()> {
        let Some(stream_idx) = self.audio_stream_index else {
            return Ok(());
        };
        let Some(ref writer) = self.writer else {
            return Err(anyhow!("sink writer already finalized"));
        };
        let num_frames = samples.len() / AUDIO_CHANNELS as usize;
        if num_frames == 0 {
            return Ok(());
        }

        let byte_len = (num_frames * AUDIO_CHANNELS as usize * 2) as u32;
        let pts_hns = ((*audio_frames_written as i128) * 10_000_000i128
            / AUDIO_SAMPLE_RATE as i128) as i64;
        let dur_hns =
            ((num_frames as i128) * 10_000_000i128 / AUDIO_SAMPLE_RATE as i128) as i64;

        unsafe {
            let buffer = MFCreateMemoryBuffer(byte_len).context("MFCreateMemoryBuffer audio")?;
            let mut dst_ptr: *mut u8 = std::ptr::null_mut();
            buffer
                .Lock(&mut dst_ptr, None, None)
                .context("Audio Buffer Lock")?;
            std::ptr::copy_nonoverlapping(
                samples.as_ptr() as *const u8,
                dst_ptr,
                byte_len as usize,
            );
            let _ = buffer.Unlock();
            buffer.SetCurrentLength(byte_len)?;

            let sample = MFCreateSample().context("MFCreateSample audio")?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts_hns)?;
            sample.SetSampleDuration(dur_hns.max(1))?;

            writer
                .WriteSample(stream_idx, &sample)
                .context("WriteSample audio")?;
        }

        *audio_frames_written += num_frames as u64;
        Ok(())
    }

    /// Flushes and finalizes the MP4 container cleanly.
    pub fn finish(mut self) -> Result<()> {
        self.finalize_inner()
    }

    fn finalize_inner(&mut self) -> Result<()> {
        if self.finalized {
            return Ok(());
        }
        self.finalized = true;
        let res = if let Some(writer) = self.writer.take() {
            unsafe { writer.Finalize().context("IMFSinkWriter Finalize") }
        } else {
            Ok(())
        };
        unsafe {
            if self.mf_started {
                let _ = MFShutdown();
                self.mf_started = false;
            }
            if self.com_initialized {
                CoUninitialize();
                self.com_initialized = false;
            }
        }
        res
    }
}

unsafe fn configure_aac_audio_stream(writer: &IMFSinkWriter) -> Result<u32> {
    let out_type = unsafe { MFCreateMediaType().context("MFCreateMediaType AAC out")? };
    unsafe {
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)?;
        out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS)?;
        out_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)?; // 192 kbps
    }
    let stream_idx = unsafe { writer.AddStream(&out_type).context("AddStream AAC")? };

    let in_type = unsafe { MFCreateMediaType().context("MFCreateMediaType PCM in")? };
    unsafe {
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)?;
        in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS)?;
        in_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, AUDIO_CHANNELS * 2)?;
        in_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AUDIO_SAMPLE_RATE * AUDIO_CHANNELS * 2)?;
        writer
            .SetInputMediaType(stream_idx, &in_type, None)
            .context("SetInputMediaType PCM")?;
    }
    Ok(stream_idx)
}

impl Drop for Mp4SinkWriter {
    fn drop(&mut self) {
        let _ = self.finalize_inner();
    }
}

struct RecordingState {
    hud_handle: AnyWindowHandle,
    border_handle: Option<AnyWindowHandle>,
    stop_requested: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

static ACTIVE_RECORDING: OnceLock<Mutex<Option<RecordingState>>> = OnceLock::new();
static ACTIVE_DONE_CARD: OnceLock<Mutex<Option<AnyWindowHandle>>> = OnceLock::new();

fn active_recording() -> &'static Mutex<Option<RecordingState>> {
    ACTIVE_RECORDING.get_or_init(|| Mutex::new(None))
}

fn active_done_card() -> &'static Mutex<Option<AnyWindowHandle>> {
    ACTIVE_DONE_CARD.get_or_init(|| Mutex::new(None))
}

fn next_recording_path(save_dir: &Path, format: RecordFormat) -> Result<PathBuf> {
    fs::create_dir_all(save_dir)
        .with_context(|| format!("creating recording folder {}", save_dir.display()))?;
    let st = unsafe { GetLocalTime() };
    let base = format!(
        "Lumen_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );
    let ext = format.ext();
    let mut candidate = save_dir.join(format!("{base}.{ext}"));
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = save_dir.join(format!("{base}_{suffix}.{ext}"));
        suffix += 1;
    }
    Ok(candidate)
}

/// Manages an active screen recording session (H.264 MP4 or animated GIF), live click-through
/// border overlay, floating non-capturable HUD, and post-recording corner Done card.
#[derive(Clone, Copy)]
struct ClickRipple {
    x: i32,
    y: i32,
    born: Instant,
    is_right: bool,
}

fn blend_ring_pixel(img: &mut RgbaImage, px_x: i32, px_y: i32, color: [u8; 3], alpha: f32) {
    if px_x < 0 || px_y < 0 || px_x >= img.width() as i32 || px_y >= img.height() as i32 {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.01 {
        return;
    }
    let p = img.get_pixel_mut(px_x as u32, px_y as u32);
    p[0] = ((p[0] as f32 * (1.0 - a)) + (color[0] as f32 * a)).round() as u8;
    p[1] = ((p[1] as f32 * (1.0 - a)) + (color[1] as f32 * a)).round() as u8;
    p[2] = ((p[2] as f32 * (1.0 - a)) + (color[2] as f32 * a)).round() as u8;
    p[3] = 255;
}

fn draw_circle_ring(
    img: &mut RgbaImage,
    cx: i32,
    cy: i32,
    radius: f32,
    thickness: f32,
    color: [u8; 3],
    alpha: f32,
) {
    let r_outer = (radius + thickness).ceil() as i32;
    let r_min = (radius - thickness).max(0.0);
    let r_max = radius + thickness;
    for dy in -r_outer..=r_outer {
        for dx in -r_outer..=r_outer {
            let d = ((dx * dx + dy * dy) as f32).sqrt();
            if d >= r_min && d <= r_max {
                let edge = 1.0 - ((d - radius).abs() / thickness.max(0.5)).min(1.0);
                blend_ring_pixel(img, cx + dx, cy + dy, color, alpha * edge);
            }
        }
    }
}

fn draw_click_ripples(
    img: &mut RgbaImage,
    ripples: &[ClickRipple],
    cursor_rel: Option<(i32, i32)>,
) {
    if let Some((cx, cy)) = cursor_rel {
        draw_circle_ring(img, cx, cy, 8.0, 1.8, [255, 220, 90], 0.45);
    }
    let now = Instant::now();
    for r in ripples {
        let t = now.duration_since(r.born).as_secs_f32() / 0.38;
        if t >= 1.0 {
            continue;
        }
        let radius = 6.0 + t * 24.0;
        let alpha = (1.0 - t) * 0.85;
        let color = if r.is_right {
            [248, 113, 113]
        } else {
            [56, 189, 248]
        };
        draw_circle_ring(img, r.x, r.y, radius, 2.4, color, alpha);
    }
}

pub struct RecordingSession;

impl RecordingSession {
    /// Starts recording `screen_rect` into `format` using a non-capturable HUD pill and border.
    pub fn start(
        screen_rect: PhysicalRect,
        format: RecordFormat,
        config: Config,
        cx: &mut App,
    ) -> Result<()> {
        Self::close_active(cx);

        let even_rect = PhysicalRect::new(
            screen_rect.x,
            screen_rect.y,
            (screen_rect.width & !1).max(16),
            (screen_rect.height & !1).max(16),
        );
        let output_path = next_recording_path(&config.save_dir, format)?;

        let (work, _) = win_window::primary_work_area();
        let logical_w = if format == RecordFormat::Mp4 {
            536.0f32
        } else {
            408.0f32
        };
        let logical_h = 54.0f32;
        let init_x = work.x as f32 + (work.width as f32 - logical_w) * 0.5;
        let init_y = work.y as f32 + 18.0;

        let paused = Arc::new(AtomicBool::new(false));
        let stop_requested = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let elapsed_secs = Arc::new(AtomicU64::new(0));
        let countdown_secs = config.record_countdown_secs.min(10);
        let countdown_remaining = Arc::new(AtomicU64::new(countdown_secs));
        let skip_countdown = Arc::new(AtomicBool::new(false));
        let sys_audio = Arc::new(AtomicBool::new(config.record_system_audio));
        let mic_audio = Arc::new(AtomicBool::new(config.record_microphone));
        let palette = config.theme.palette();

        // Live click-through recording boundary frame excluded from screen capture.
        let border_x = even_rect.x - 3;
        let border_y = even_rect.y - 3;
        let border_w = even_rect.width + 6;
        let border_h = even_rect.height + 6;
        let paused_border = paused.clone();
        let cd_border = countdown_remaining.clone();
        let border_window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Point::new(px(border_x as f32), px(border_y as f32)),
                        size: size(px(border_w as f32), px(border_h as f32)),
                    })),
                    titlebar: None,
                    focus: false,
                    show: true,
                    kind: WindowKind::PopUp,
                    is_movable: false,
                    is_resizable: false,
                    is_minimizable: false,
                    window_background: WindowBackgroundAppearance::Transparent,
                    window_decorations: Some(WindowDecorations::Client),
                    ..Default::default()
                },
                move |window, cx| {
                    if let Ok(raw) = HasWindowHandle::window_handle(window) {
                        if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                            let hwnd = HWND(win32.hwnd.get() as *mut _);
                            let _ = win_window::style_overlay_window(
                                hwnd, border_x, border_y, border_w, border_h, false,
                            );
                            win_window::make_click_through(hwnd);
                        }
                    }
                    cx.new(|_| RecordingBorderView {
                        palette,
                        paused: paused_border,
                        countdown_remaining: cd_border,
                    })
                },
            )
            .ok();
        let border_handle: Option<AnyWindowHandle> = border_window.map(Into::into);

        let paused_view = paused.clone();
        let stop_view = stop_requested.clone();
        let cancel_view = cancelled.clone();
        let elapsed_view = elapsed_secs.clone();
        let cd_view = countdown_remaining.clone();
        let skip_view = skip_countdown.clone();
        let sys_view = sys_audio.clone();
        let mic_view = mic_audio.clone();

        let hud_handle = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Point::new(px(init_x), px(init_y)),
                    size: size(px(logical_w), px(logical_h)),
                })),
                titlebar: None,
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            move |window, cx| {
                if let Ok(raw) = HasWindowHandle::window_handle(window) {
                    if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                        let hwnd = HWND(win32.hwnd.get() as *mut _);
                        let scale = win_window::window_scale_factor(hwnd);
                        let phys_w = (logical_w * scale).round() as i32;
                        let phys_h = (logical_h * scale).round() as i32;
                        let phys_x = work.x + (work.width - phys_w) / 2;
                        let phys_y = work.y + (18.0 * scale).round() as i32;
                        let _ = win_window::style_overlay_window(
                            hwnd, phys_x, phys_y, phys_w, phys_h, false,
                        );
                        win_window::exclude_from_capture(hwnd);
                    }
                }
                cx.new(|_| RecordingHudView {
                    format,
                    palette,
                    paused: paused_view,
                    stop_requested: stop_view,
                    cancelled: cancel_view,
                    elapsed_secs: elapsed_view,
                    countdown_remaining: cd_view,
                    skip_countdown: skip_view,
                    sys_audio: sys_view,
                    mic_audio: mic_view,
                })
            },
        )?;

        let any_hud: AnyWindowHandle = hud_handle.into();
        *active_recording().lock().expect("rec lock") = Some(RecordingState {
            hud_handle: any_hud,
            border_handle,
            stop_requested: stop_requested.clone(),
            cancelled: cancelled.clone(),
        });

        let paused_worker = paused.clone();
        let stop_worker = stop_requested.clone();
        let cancel_worker = cancelled.clone();
        let elapsed_worker = elapsed_secs.clone();
        let cd_worker = countdown_remaining;
        let skip_cd_worker = skip_countdown;
        let out_worker = output_path.clone();
        let sys_worker = sys_audio;
        let mic_worker = mic_audio;
        let cfg_worker = config.clone();

        let join_handle = thread::Builder::new()
            .name("lumen-recorder".to_owned())
            .spawn(move || -> Result<Option<RecordedGifClip>> {
                if countdown_secs > 0 {
                    let total_ms = countdown_secs * 1000;
                    let cd_start = Instant::now();
                    loop {
                        if cancel_worker.load(Ordering::SeqCst)
                            || stop_worker.load(Ordering::SeqCst)
                            || skip_cd_worker.load(Ordering::SeqCst)
                        {
                            break;
                        }
                        let elapsed_ms = cd_start.elapsed().as_millis() as u64;
                        if elapsed_ms >= total_ms {
                            break;
                        }
                        let rem_secs = (total_ms - elapsed_ms).div_ceil(1000);
                        cd_worker.store(rem_secs, Ordering::SeqCst);
                        thread::sleep(Duration::from_millis(80));
                    }
                }
                cd_worker.store(0, Ordering::SeqCst);
                if cancel_worker.load(Ordering::SeqCst) || stop_worker.load(Ordering::SeqCst) {
                    return Ok(None);
                }

                enum Encoder {
                    Mp4(Mp4SinkWriter),
                    Gif(GifEncoder),
                }

                let mp4_fps = cfg_worker.mp4_fps.clamp(15, 60);
                let gif_fps = cfg_worker.gif_fps.clamp(5, 30);
                let (enc_w, enc_h, frame_interval_ms) = match format {
                    RecordFormat::Mp4 => (
                        even_rect.width as u32,
                        even_rect.height as u32,
                        (1000 / mp4_fps as u64).max(16),
                    ),
                    RecordFormat::Gif => {
                        let rw = even_rect.width as u32;
                        let rh = even_rect.height as u32;
                        let max_w = cfg_worker.gif_max_width;
                        let interval = (1000 / gif_fps as u64).max(33);
                        if max_w > 0 && rw > max_w {
                            let scaled_h =
                                (((rh as f32 * (max_w as f32 / rw as f32)).round() as u32) & !1)
                                    .max(16);
                            (max_w, scaled_h, interval)
                        } else {
                            (rw, rh, interval)
                        }
                    }
                };

                let mixer = if format == RecordFormat::Mp4 {
                    Some(AudioMixer::start(
                        sys_worker,
                        mic_worker,
                        paused_worker.clone(),
                        cfg_worker.audio_output_device.clone(),
                        cfg_worker.audio_input_device.clone(),
                    ))
                } else {
                    None
                };
                let enable_audio = mixer.as_ref().is_some_and(AudioMixer::has_any_stream);

                let delay_cs = (100 / gif_fps as u16).max(2);
                let mut encoder = match format {
                    RecordFormat::Mp4 => Encoder::Mp4(Mp4SinkWriter::new(
                        &out_worker,
                        enc_w,
                        enc_h,
                        mp4_fps,
                        enable_audio,
                    )?),
                    RecordFormat::Gif => Encoder::Gif(GifEncoder::new(
                        &out_worker,
                        enc_w as u16,
                        enc_h as u16,
                        delay_cs,
                    )?),
                };

                let mut frame_idx = 0u64;
                let mut audio_frames_written = 0u64;
                let mut active_ms = 0u64;
                let mut last_tick = Instant::now();
                let mut ripples: Vec<ClickRipple> = Vec::new();
                let mut prev_lbutton = false;
                let mut prev_rbutton = false;
                let click_ripples_enabled = cfg_worker.record_click_ripples;

                loop {
                    if stop_worker.load(Ordering::SeqCst) || cancel_worker.load(Ordering::SeqCst) {
                        break;
                    }

                    let now = Instant::now();
                    let dt = now.duration_since(last_tick).as_millis() as u64;
                    last_tick = now;

                    if paused_worker.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(40));
                        continue;
                    }

                    active_ms += dt;
                    elapsed_worker.store(active_ms / 1000, Ordering::SeqCst);

                    let cursor_rel = if click_ripples_enabled {
                        let ldown = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0;
                        let rdown = unsafe { GetAsyncKeyState(VK_RBUTTON.0 as i32) } < 0;
                        let rel = capture::cursor_screen_pos().and_then(|(cx, cy)| {
                            let rx = cx - even_rect.x;
                            let ry = cy - even_rect.y;
                            if rx >= 0 && ry >= 0 && rx < even_rect.width && ry < even_rect.height {
                                Some((rx, ry))
                            } else {
                                None
                            }
                        });
                        if ldown && !prev_lbutton {
                            if let Some((rx, ry)) = rel {
                                ripples.push(ClickRipple {
                                    x: rx,
                                    y: ry,
                                    born: now,
                                    is_right: false,
                                });
                            }
                        }
                        if rdown && !prev_rbutton {
                            if let Some((rx, ry)) = rel {
                                ripples.push(ClickRipple {
                                    x: rx,
                                    y: ry,
                                    born: now,
                                    is_right: true,
                                });
                            }
                        }
                        prev_lbutton = ldown;
                        prev_rbutton = rdown;
                        ripples.retain(|r| now.duration_since(r.born).as_millis() < 400);
                        rel
                    } else {
                        None
                    };

                    if let Ok(mut raw_img) = capture::capture_screen_rect_rgba(even_rect) {
                        if click_ripples_enabled {
                            draw_click_ripples(&mut raw_img, &ripples, cursor_rel);
                        }
                        match &mut encoder {
                            Encoder::Mp4(w) => {
                                let _ = w.write_frame(&raw_img, frame_idx);
                                if let Some(ref audio) = mixer {
                                    let target_audio = (active_ms * AUDIO_SAMPLE_RATE as u64) / 1000;
                                    let needed =
                                        target_audio.saturating_sub(audio_frames_written) as usize;
                                    if needed >= 480 {
                                        let pcm = audio.drain_pcm16_stereo(needed);
                                        let _ = w.write_audio_pcm16(&pcm, &mut audio_frames_written);
                                    }
                                }
                            }
                            Encoder::Gif(g) => {
                                let _ = g.write_frame(&raw_img);
                            }
                        }
                        frame_idx += 1;
                    }

                    let spent = Instant::now().duration_since(now).as_millis() as u64;
                    if spent < frame_interval_ms {
                        thread::sleep(Duration::from_millis(frame_interval_ms - spent));
                    }
                }

                if let (Encoder::Mp4(w), Some(audio)) = (&mut encoder, &mixer) {
                    let target_audio = (active_ms * AUDIO_SAMPLE_RATE as u64) / 1000;
                    let needed = target_audio.saturating_sub(audio_frames_written) as usize;
                    if needed > 0 {
                        let pcm = audio.drain_pcm16_stereo(needed);
                        let _ = w.write_audio_pcm16(&pcm, &mut audio_frames_written);
                    }
                }
                if let Some(audio) = mixer {
                    audio.stop();
                }

                if cancel_worker.load(Ordering::SeqCst) {
                    drop(encoder);
                    return Ok(None);
                }

                match encoder {
                    Encoder::Mp4(w) => {
                        w.finish()?;
                        Ok(None)
                    }
                    Encoder::Gif(g) => {
                        if cfg_worker.gif_trim_after_record {
                            let (path, width, height, delay_cs, frames) = g.into_frames();
                            Ok(Some(RecordedGifClip {
                                path,
                                width,
                                height,
                                delay_cs,
                                frames,
                            }))
                        } else {
                            g.finish()?;
                            Ok(None)
                        }
                    }
                }
            })?;

        let done_cfg = config;
        cx.spawn(async move |cx| {
            while !stop_requested.load(Ordering::SeqCst) && !cancelled.load(Ordering::SeqCst) {
                if hud_handle.update(cx, |_, _, cx| cx.notify()).is_err() {
                    cancelled.store(true, Ordering::SeqCst);
                    break;
                }
                if let Some(bw) = border_window {
                    let _ = bw.update(cx, |_, _, cx| cx.notify());
                }
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
            }

            let was_cancelled = cancelled.load(Ordering::SeqCst);
            let _ = hud_handle.update(cx, |_, window, _| {
                uninstall_guard(window);
                window.remove_window();
            });
            if let Some(bh) = border_handle {
                let _ = bh.update(cx, |_, window, _| {
                    uninstall_guard(window);
                    window.remove_window();
                });
            }
            clear_if_matches(any_hud);

            let res = cx
                .background_executor()
                .spawn(async move { join_handle.join() })
                .await;

            if was_cancelled {
                let _ = fs::remove_file(&output_path);
            } else if let Ok(Ok(Some(clip))) = res {
                let _ = cx.update(|cx| {
                    let _ = GifTrimWindow::open(clip, done_cfg, cx);
                    crate::system::trim_working_set();
                });
                return;
            } else if matches!(res, Ok(Ok(None))) && output_path.exists() {
                let _ = capture::copy_file_to_clipboard(&output_path);
                let path_for_card = output_path.clone();
                let _ = cx.update(|cx| {
                    let _ = open_done_card(path_for_card, format, done_cfg, cx);
                    crate::system::trim_working_set();
                });
                return;
            }
            crate::system::trim_working_set();
        })
        .detach();

        Ok(())
    }

    /// Cancels and stops any active screen recording session cleanly.
    pub fn close_active(cx: &mut App) {
        if let Some(done_handle) = active_done_card().lock().expect("done lock").take() {
            let _ = done_handle.update(cx, |_, window, _| {
                uninstall_guard(window);
                window.remove_window();
            });
        }
        let Some(state) = active_recording().lock().expect("rec lock").take() else {
            return;
        };
        state.cancelled.store(true, Ordering::SeqCst);
        state.stop_requested.store(true, Ordering::SeqCst);
        let _ = state.hud_handle.update(cx, |_, window, _| {
            uninstall_guard(window);
            window.remove_window();
        });
        if let Some(bh) = state.border_handle {
            let _ = bh.update(cx, |_, window, _| {
                uninstall_guard(window);
                window.remove_window();
            });
        }
    }
}

fn clear_if_matches(handle: AnyWindowHandle) {
    let mut slot = active_recording().lock().expect("rec lock");
    if let Some(ref current) = *slot {
        if current.hud_handle.window_id() == handle.window_id() {
            *slot = None;
        }
    }
}

fn uninstall_guard(window: &Window) {
    if let Ok(raw) = HasWindowHandle::window_handle(window) {
        if let RawWindowHandle::Win32(win32) = raw.as_raw() {
            win_window::uninstall_settingchange_guard(HWND(win32.hwnd.get() as *mut _));
        }
    }
}

struct RecordingBorderView {
    palette: ThemePalette,
    paused: Arc<AtomicBool>,
    countdown_remaining: Arc<AtomicU64>,
}

impl Render for RecordingBorderView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let is_countdown = self.countdown_remaining.load(Ordering::Relaxed) > 0;
        let is_paused = self.paused.load(Ordering::Relaxed);
        div()
            .size_full()
            .border(px(3.0))
            .border_color(if is_countdown {
                self.palette.accent
            } else if is_paused {
                self.palette.text_muted
            } else {
                self.palette.danger
            })
            .rounded(px(2.0))
    }
}

struct RecordingHudView {
    format: RecordFormat,
    palette: ThemePalette,
    paused: Arc<AtomicBool>,
    stop_requested: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    elapsed_secs: Arc<AtomicU64>,
    countdown_remaining: Arc<AtomicU64>,
    skip_countdown: Arc<AtomicBool>,
    sys_audio: Arc<AtomicBool>,
    mic_audio: Arc<AtomicBool>,
}

impl Render for RecordingHudView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cd_rem = self.countdown_remaining.load(Ordering::Relaxed);
        let secs = self.elapsed_secs.load(Ordering::Relaxed);
        let mins = secs / 60;
        let rem_secs = secs % 60;
        let is_paused = self.paused.load(Ordering::Relaxed);
        let sys_on = self.sys_audio.load(Ordering::Relaxed);
        let mic_on = self.mic_audio.load(Ordering::Relaxed);

        let chip = |id: SharedString, label: SharedString, primary: bool, danger: bool| {
            div()
                .id(id)
                .flex_shrink_0()
                .whitespace_nowrap()
                .px_2()
                .py_1()
                .rounded(px(6.0))
                .bg(if primary {
                    self.palette.accent
                } else {
                    self.palette.surface_elevated
                })
                .border_1()
                .border_color(if primary {
                    self.palette.accent
                } else {
                    self.palette.border
                })
                .text_xs()
                .text_color(if primary {
                    gpui::black()
                } else if danger {
                    self.palette.danger
                } else {
                    self.palette.text_primary
                })
                .cursor_pointer()
                .child(label)
        };

        let mut controls = div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .gap_1p5();

        if cd_rem > 0 {
            controls = controls
                .child(
                    chip("rec-start-now".into(), "Start Now".into(), true, false).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.skip_countdown.store(true, Ordering::SeqCst);
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    chip("rec-cancel".into(), "✕".into(), false, true).on_click(cx.listener(
                        |this, _, window, _| {
                            this.cancelled.store(true, Ordering::SeqCst);
                            this.stop_requested.store(true, Ordering::SeqCst);
                            clear_if_matches(Window::window_handle(window));
                            uninstall_guard(window);
                            window.remove_window();
                        },
                    )),
                );
        } else {
            if self.format == RecordFormat::Mp4 {
                controls = controls
                    .child(
                        chip(
                            "rec-sys".into(),
                            if sys_on { "Sys" } else { "Sys×" }.into(),
                            sys_on,
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let next = !this.sys_audio.load(Ordering::SeqCst);
                            this.sys_audio.store(next, Ordering::SeqCst);
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "rec-mic".into(),
                            if mic_on { "Mic" } else { "Mic×" }.into(),
                            mic_on,
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let next = !this.mic_audio.load(Ordering::SeqCst);
                            this.mic_audio.store(next, Ordering::SeqCst);
                            cx.notify();
                        })),
                    );
            }

            controls = controls
                .child(
                    chip(
                        "rec-pause".into(),
                        if is_paused { "Resume" } else { "Pause" }.into(),
                        false,
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = !this.paused.load(Ordering::SeqCst);
                        this.paused.store(next, Ordering::SeqCst);
                        cx.notify();
                    })),
                )
                .child(
                    chip("rec-stop".into(), "Stop & Save".into(), true, false).on_click(
                        cx.listener(|this, _, _, _| {
                            this.stop_requested.store(true, Ordering::SeqCst);
                        }),
                    ),
                )
                .child(
                    chip("rec-cancel".into(), "✕".into(), false, true).on_click(cx.listener(
                        |this, _, window, _| {
                            this.cancelled.store(true, Ordering::SeqCst);
                            this.stop_requested.store(true, Ordering::SeqCst);
                            clear_if_matches(Window::window_handle(window));
                            uninstall_guard(window);
                            window.remove_window();
                        },
                    )),
                );
        }

        let status_text = if cd_rem > 0 {
            format!("{}  Starting in {cd_rem}s", self.format.label())
        } else {
            format!("{}  {:02}:{:02}", self.format.label(), mins, rem_secs)
        };

        div()
            .id("lumen-rec-hud")
            .size_full()
            .px_3()
            .rounded(px(12.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(if cd_rem > 0 {
                self.palette.accent
            } else if is_paused {
                self.palette.border
            } else {
                self.palette.danger
            })
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(9.0))
                            .h(px(9.0))
                            .rounded(px(999.0))
                            .bg(if cd_rem > 0 {
                                self.palette.accent
                            } else if is_paused {
                                self.palette.text_muted
                            } else {
                                self.palette.danger
                            }),
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(self.palette.text_primary)
                            .child(SharedString::from(status_text)),
                    ),
            )
            .child(controls)
    }
}

fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub fn open_done_card(
    path: PathBuf,
    format: RecordFormat,
    config: Config,
    cx: &mut App,
) -> Result<()> {
    if let Some(prev) = active_done_card().lock().expect("done lock").take() {
        let _ = prev.update(cx, |_, window, _| {
            uninstall_guard(window);
            window.remove_window();
        });
    }

    let (work, _) = win_window::primary_work_area();
    let card_w = 312i32;
    let card_h = 112i32;
    let rect = compute_stack_card_rect(
        work,
        config.stack_corner,
        0,
        card_w,
        card_h,
        16,
        10,
    );
    let palette = config.theme.palette();
    let timeout_ms = if config.stack_timeout_secs == 0 {
        0
    } else {
        config.stack_timeout_secs.max(6) * 1000
    };
    let file_size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);

    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Point::new(px(rect.x as f32), px(rect.y as f32)),
                size: size(px(rect.width as f32), px(rect.height as f32)),
            })),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        },
        move |window, cx| {
            if let Ok(raw) = HasWindowHandle::window_handle(window) {
                if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                    let _ = win_window::style_overlay_window(
                        HWND(win32.hwnd.get() as *mut _),
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        false,
                    );
                }
            }
            cx.new(|cx| {
                let mut view = RecordingDoneView {
                    path,
                    format,
                    file_size,
                    palette,
                    remaining_ms: timeout_ms,
                    hovered: false,
                    toast: Some("Copied to clipboard".to_owned()),
                };
                view.start_auto_dismiss(cx);
                view
            })
        },
    )?;

    let any_handle: AnyWindowHandle = handle.into();
    *active_done_card().lock().expect("done lock") = Some(any_handle);
    Ok(())
}

struct RecordingDoneView {
    path: PathBuf,
    format: RecordFormat,
    file_size: u64,
    palette: ThemePalette,
    remaining_ms: u64,
    hovered: bool,
    toast: Option<String>,
}

impl RecordingDoneView {
    fn start_auto_dismiss(&mut self, cx: &mut Context<Self>) {
        // 0 means stay on screen indefinitely until manually dismissed.
        if self.remaining_ms == 0 {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;

                let done = this.update(cx, |card, cx| {
                    if !card.hovered {
                        card.remaining_ms = card.remaining_ms.saturating_sub(200);
                        if card.remaining_ms == 0 {
                            App::defer(cx, |cx| {
                                if let Some(h) =
                                    active_done_card().lock().expect("done lock").take()
                                {
                                    let _ = h.update(cx, |_, window, _| {
                                        uninstall_guard(window);
                                        window.remove_window();
                                    });
                                }
                            });
                            return true;
                        }
                    }
                    false
                });

                if !matches!(done, Ok(false)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn close_self(&self, window: &mut Window) {
        let mut slot = active_done_card().lock().expect("done lock");
        if let Some(h) = *slot {
            if h.window_id() == Window::window_handle(window).window_id() {
                *slot = None;
            }
        }
        uninstall_guard(window);
        window.remove_window();
    }
}

impl Render for RecordingDoneView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let filename = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string());
        let subtitle = match &self.toast {
            Some(msg) => format!("{}  •  {}", format_file_size(self.file_size), msg),
            None => format_file_size(self.file_size),
        };

        let chip = |id: &'static str, label: &'static str, primary: bool, danger: bool| {
            div()
                .id(id)
                .px_2()
                .py_1()
                .rounded(px(6.0))
                .bg(if primary {
                    self.palette.accent
                } else {
                    self.palette.surface_elevated
                })
                .border_1()
                .border_color(if primary {
                    self.palette.accent
                } else {
                    self.palette.border
                })
                .text_xs()
                .text_color(if primary {
                    gpui::black()
                } else if danger {
                    self.palette.danger
                } else {
                    self.palette.text_primary
                })
                .cursor_pointer()
                .child(label)
        };

        div()
            .id("lumen-rec-done-card")
            .size_full()
            .p_3()
            .rounded(px(12.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(self.palette.border)
            .cursor(CursorStyle::Arrow)
            .flex()
            .flex_col()
            .justify_between()
            .on_hover(cx.listener(|this, hovered, _, _| {
                this.hovered = *hovered;
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(5.0))
                                    .bg(self.palette.accent)
                                    .text_xs()
                                    .text_color(gpui::black())
                                    .child(self.format.label()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.palette.text_muted)
                                    .child(SharedString::from(subtitle)),
                            ),
                    )
                    .child(
                        div()
                            .id("done-close")
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(5.0))
                            .text_xs()
                            .text_color(self.palette.text_muted)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, _| {
                                this.close_self(window);
                            }))
                            .child("✕"),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(self.palette.text_primary)
                    .truncate()
                    .child(SharedString::from(filename)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(
                        chip("done-open", "Open", true, false).on_click(cx.listener(
                            |this, _, _, _| {
                                let _ = Command::new("explorer.exe").arg(&this.path).spawn();
                            },
                        )),
                    )
                    .child(
                        chip("done-reveal", "Reveal", false, false).on_click(cx.listener(
                            |this, _, _, _| {
                                let arg = format!("/select,{}", this.path.display());
                                let _ = Command::new("explorer.exe").arg(arg).spawn();
                            },
                        )),
                    )
                    .child(
                        chip("done-copy", "Copy", false, false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.toast = Some(
                                    if capture::copy_file_to_clipboard(&this.path).is_ok() {
                                        "Copied file".to_owned()
                                    } else {
                                        "Copy failed".to_owned()
                                    },
                                );
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        chip("done-delete", "Delete", false, true).on_click(cx.listener(
                            |this, _, window, _| {
                                let _ = fs::remove_file(&this.path);
                                this.close_self(window);
                            },
                        )),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn mp4_sink_writer_encodes_valid_mp4_file() {
        let path = std::env::temp_dir().join(format!("lumen_test_rec_{}.mp4", std::process::id()));
        let _ = fs::remove_file(&path);

        let mut writer =
            Mp4SinkWriter::new(&path, 128, 96, 30, false).expect("mp4 sink writer");
        for i in 0..5u64 {
            let mut frame = RgbaImage::from_pixel(128, 96, Rgba([24, 30, 46, 255]));
            let x0 = (i as u32) * 16;
            for y in 20..70 {
                for x in x0..(x0 + 24).min(128) {
                    frame.put_pixel(x, y, Rgba([96, 165, 250, 255]));
                }
            }
            writer.write_frame(&frame, i).expect("write frame");
        }
        writer.finish().expect("finalize mp4");

        let bytes = fs::read(&path).expect("read mp4");
        assert!(bytes.len() > 256, "expected non-empty MP4 bytes");
        assert!(
            bytes.windows(4).any(|w| w == b"ftyp"),
            "expected ISO BMFF ftyp atom"
        );

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn mp4_sink_writer_encodes_valid_mp4_with_aac_audio() {
        let path =
            std::env::temp_dir().join(format!("lumen_test_rec_aac_{}.mp4", std::process::id()));
        let _ = fs::remove_file(&path);

        let mut writer =
            Mp4SinkWriter::new(&path, 128, 96, 30, true).expect("mp4 aac sink writer");
        assert!(writer.has_audio_stream(), "expected AAC audio stream");

        let mut audio_frames = 0u64;
        for i in 0..5u64 {
            let frame = RgbaImage::from_pixel(128, 96, Rgba([28, 34, 48, 255]));
            writer.write_frame(&frame, i).expect("write video frame");

            let pcm = vec![1024i16; 1600 * 2];
            writer
                .write_audio_pcm16(&pcm, &mut audio_frames)
                .expect("write audio pcm");
        }
        writer.finish().expect("finalize aac mp4");

        let bytes = fs::read(&path).expect("read aac mp4");
        assert!(bytes.len() > 512, "expected non-empty MP4+AAC bytes");
        assert!(bytes.windows(4).any(|w| w == b"ftyp"));
        assert!(
            bytes.windows(4).any(|w| w == b"mp4a"),
            "expected AAC mp4a track box"
        );

        let _ = fs::remove_file(&path);
    }
}
