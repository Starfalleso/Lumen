use std::env;
use std::fs;
use std::mem::{ManuallyDrop, size_of};
use std::path::{Path, PathBuf};
use std::ptr::copy_nonoverlapping;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, Point, Render, RenderImage, SharedString, Window,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowKind, WindowOptions, div,
    img, prelude::*, px, size,
};
use image::RgbaImage;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{
    BOOL, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC,
    E_NOTIMPL, HGLOBAL, HWND, POINT, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{
    DATADIR_GET, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC,
    IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize,
    OleUninitialize,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{DROPFILES, SHCreateStdEnumFmtEtc};
use windows::core::{HRESULT, implement};

use crate::beautify::{StudioTool, StudioWindow};
use crate::capture::{
    PhysicalRect, copy_image_to_clipboard, prompt_save_png_path_sta, rgba_to_render_image,
    save_image_to_path,
};
use crate::config::{Config, StackCorner};
use crate::pin::PinWindow;
use crate::theme::ThemePalette;
use crate::win_window;

const CARD_W: i32 = 264;
const CARD_H: i32 = 178;
const STACK_MARGIN: i32 = 16;
const STACK_GAP: i32 = 10;
const MAX_STACK_CARDS: usize = 4;
const CF_HDROP_FORMAT: u16 = 15;

static NEXT_CARD_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_CARDS: OnceLock<Mutex<Vec<StackEntry>>> = OnceLock::new();

#[derive(Clone)]
struct StackEntry {
    id: u64,
    handle: AnyWindowHandle,
    hwnd: isize,
    corner: StackCorner,
}

fn active_cards() -> &'static Mutex<Vec<StackEntry>> {
    ACTIVE_CARDS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Computes the physical screen rectangle for stack card `index` (`0` = newest/primary corner).
pub fn compute_stack_card_rect(
    work_area: PhysicalRect,
    corner: StackCorner,
    index: usize,
    card_w: i32,
    card_h: i32,
    margin: i32,
    gap: i32,
) -> PhysicalRect {
    let offset_y = (index as i32) * (card_h + gap);
    let x = match corner {
        StackCorner::BottomRight | StackCorner::TopRight => work_area.right() - margin - card_w,
        StackCorner::BottomLeft | StackCorner::TopLeft => work_area.x + margin,
    };
    let y = match corner {
        StackCorner::BottomRight | StackCorner::BottomLeft => {
            work_area.bottom() - margin - card_h - offset_y
        }
        StackCorner::TopRight | StackCorner::TopLeft => work_area.y + margin + offset_y,
    };
    PhysicalRect::new(x, y, card_w, card_h)
}

/// Manages floating corner thumbnail cards for recent captures.
pub struct CornerStack;

impl CornerStack {
    /// Pushes a new thumbnail preview card into the configured corner stack.
    pub fn push(
        image: RgbaImage,
        saved_path: Option<PathBuf>,
        config: Config,
        cx: &mut App,
    ) -> Result<()> {
        let _ = crate::history::record_capture(&image, config.history_limit);
        let evicted = {
            let mut lock = active_cards().lock().expect("stack lock");
            if lock.len() >= MAX_STACK_CARDS {
                Some(lock.remove(0))
            } else {
                None
            }
        };
        if let Some(old) = evicted {
            let _ = old.handle.update(cx, |_, window, _| {
                uninstall_guard(window);
                window.remove_window();
            });
        }

        let card_id = NEXT_CARD_ID.fetch_add(1, Ordering::Relaxed);
        let (work_area, _) = win_window::primary_work_area();
        let existing_count = active_cards().lock().expect("stack lock").len();
        let rect = compute_stack_card_rect(
            work_area,
            config.stack_corner,
            existing_count,
            CARD_W,
            CARD_H,
            STACK_MARGIN,
            STACK_GAP,
        );

        let opts = WindowOptions {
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
        };

        let palette = config.theme.palette();
        let timeout_ms = config.stack_timeout_secs * 1000;
        let mut hwnd_out = 0isize;

        let handle = cx.open_window(opts, |window, cx| {
            if let Ok(raw) = HasWindowHandle::window_handle(window) {
                if let RawWindowHandle::Win32(win32) = raw.as_raw() {
                    let hwnd = HWND(win32.hwnd.get() as *mut _);
                    hwnd_out = hwnd.0 as isize;
                    let _ = win_window::style_overlay_window(
                        hwnd,
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        false,
                    );
                }
            }

            let view = cx.new(|cx| {
                let mut card = StackCardView::new(
                    card_id,
                    image,
                    saved_path,
                    config.clone(),
                    palette,
                    timeout_ms,
                );
                card.start_auto_dismiss_timer(cx);
                card
            });
            view
        })?;

        active_cards().lock().expect("stack lock").push(StackEntry {
            id: card_id,
            handle: handle.into(),
            hwnd: hwnd_out,
            corner: config.stack_corner,
        });
        reflow_stack_windows();

        Ok(())
    }

    /// Closes all active floating stack cards cleanly.
    pub fn close_all(cx: &mut App) {
        let entries = std::mem::take(&mut *active_cards().lock().expect("stack lock"));
        for entry in entries {
            let _ = entry.handle.update(cx, |_, window, _| {
                uninstall_guard(window);
                window.remove_window();
            });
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

fn remove_and_reflow(card_id: u64) {
    active_cards()
        .lock()
        .expect("stack lock")
        .retain(|e| e.id != card_id);
    reflow_stack_windows();
}

fn reflow_stack_windows() {
    let entries = active_cards().lock().expect("stack lock").clone();
    let (work_area, _) = win_window::primary_work_area();

    for (idx, entry) in entries.iter().enumerate() {
        if entry.hwnd == 0 {
            continue;
        }
        let hwnd = HWND(entry.hwnd as *mut _);
        let scale = win_window::window_scale_factor(hwnd);
        let phys_w = (CARD_W as f32 * scale).round() as i32;
        let phys_h = (CARD_H as f32 * scale).round() as i32;
        let phys_margin = (STACK_MARGIN as f32 * scale).round() as i32;
        let phys_gap = (STACK_GAP as f32 * scale).round() as i32;
        let rect = compute_stack_card_rect(
            work_area,
            entry.corner,
            idx,
            phys_w,
            phys_h,
            phys_margin,
            phys_gap,
        );
        win_window::move_resize_topmost(hwnd, rect.x, rect.y, rect.width, rect.height);
    }
}

struct StackCardView {
    card_id: u64,
    image: RgbaImage,
    render_image: Arc<RenderImage>,
    saved_path: Option<PathBuf>,
    config: Config,
    palette: ThemePalette,
    remaining_ms: u64,
    hovered: bool,
    dragging: bool,
    drag_origin: Option<(f32, f32)>,
    toast: Option<String>,
}

impl StackCardView {
    fn new(
        card_id: u64,
        image: RgbaImage,
        saved_path: Option<PathBuf>,
        config: Config,
        palette: ThemePalette,
        timeout_ms: u64,
    ) -> Self {
        let render_image = rgba_to_render_image(&image);
        Self {
            card_id,
            image,
            render_image,
            saved_path,
            config,
            palette,
            remaining_ms: timeout_ms,
            hovered: false,
            dragging: false,
            drag_origin: None,
            toast: None,
        }
    }

    fn start_auto_dismiss_timer(&mut self, cx: &mut Context<Self>) {
        // 0 means stay on screen indefinitely until manually dismissed.
        if self.remaining_ms == 0 {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;

                let should_stop = this.update(cx, |card, cx| {
                    if !card.hovered && !card.dragging {
                        card.remaining_ms = card.remaining_ms.saturating_sub(200);
                        if card.remaining_ms == 0 {
                            let id = card.card_id;
                            App::defer(cx, move |cx| {
                                let target = active_cards()
                                    .lock()
                                    .expect("stack lock")
                                    .iter()
                                    .find(|e| e.id == id)
                                    .map(|e| e.handle);
                                if let Some(handle) = target {
                                    let _ = handle.update(cx, |_, window, _| {
                                        uninstall_guard(window);
                                        window.remove_window();
                                    });
                                }
                                remove_and_reflow(id);
                            });
                            return true;
                        }
                    }
                    false
                });

                match should_stop {
                    Ok(true) | Err(_) => break,
                    Ok(false) => {}
                }
            }
        })
        .detach();
    }

    fn close_card(&self, window: &mut Window) {
        uninstall_guard(window);
        window.remove_window();
        remove_and_reflow(self.card_id);
    }

    #[allow(dead_code)]
    fn ensure_drag_file_path(&mut self) -> Result<PathBuf> {
        if let Some(ref existing) = self.saved_path {
            if existing.exists() {
                return Ok(existing.clone());
            }
        }
        let temp_dir = env::temp_dir().join("Lumen");
        fs::create_dir_all(&temp_dir)?;
        let temp_path = temp_dir.join(format!("Lumen_capture_{}.png", self.card_id));
        self.image
            .save_with_format(&temp_path, image::ImageFormat::Png)
            .with_context(|| format!("writing temp PNG {}", temp_path.display()))?;
        self.saved_path = Some(temp_path.clone());
        Ok(temp_path)
    }

    #[allow(dead_code)]
    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if event.button == MouseButton::Left {
            self.drag_origin = Some((f32::from(event.position.x), f32::from(event.position.y)));
        }
    }

    #[allow(dead_code)]
    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((sx, sy)) = self.drag_origin else {
            return;
        };
        let dx = f32::from(event.position.x) - sx;
        let dy = f32::from(event.position.y) - sy;
        if (dx * dx + dy * dy).sqrt() < 6.0 {
            return;
        }

        self.drag_origin = None;
        self.dragging = false;
        cx.notify();
    }

    #[allow(dead_code)]
    fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if event.button == MouseButton::Left {
            self.drag_origin = None;
        }
    }
}

impl Render for StackCardView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dims = format!("{} × {}", self.image.width(), self.image.height());
        let hint = self
            .toast
            .clone()
            .unwrap_or_else(|| format!("Captured  •  {dims}"));

        let action_btn = |id: &'static str, label: &'static str, accent: bool| {
            div()
                .id(id)
                .px_2()
                .py_0p5()
                .rounded(px(5.0))
                .bg(if accent {
                    self.palette.accent
                } else {
                    self.palette.surface_elevated
                })
                .border_1()
                .border_color(self.palette.border)
                .text_xs()
                .text_color(if accent {
                    gpui::black()
                } else {
                    self.palette.text_primary
                })
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(label)
        };

        div()
            .id("lumen-stack-card")
            .size_full()
            .p_2()
            .rounded(px(12.0))
            .bg(self.palette.surface)
            .border_1()
            .border_color(if self.hovered {
                self.palette.accent
            } else {
                self.palette.border
            })
            .flex()
            .flex_col()
            .gap_1p5()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hovered = *hovered;
                cx.notify();
            }))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .rounded(px(8.0))
                    .overflow_hidden()
                    .bg(self.palette.surface_elevated)
                    .cursor_grab()
                    .child(
                        img(self.render_image.clone())
                            .w_full()
                            .h_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .child(
                        div()
                            .id("stack-close-btn")
                            .absolute()
                            .top(px(5.0))
                            .right(px(5.0))
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(6.0))
                            .bg(self.palette.surface)
                            .border_1()
                            .border_color(self.palette.border)
                            .text_xs()
                            .text_color(self.palette.danger)
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, window, _| {
                                this.close_card(window);
                            }))
                            .child("✕"),
                    ),
            )
            .child(
                if self.hovered {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(action_btn("stack-copy", "Copy", true).on_click(cx.listener(
                            |this, _, _, cx| {
                                match copy_image_to_clipboard(&this.image) {
                                    Ok(()) => this.toast = Some("Copied".into()),
                                    Err(err) => this.toast = Some(format!("Copy failed: {err}")),
                                }
                                cx.notify();
                            },
                        )))
                        .child(action_btn("stack-pin", "Pin", false).on_click(cx.listener(
                            |this, _, window, cx| {
                                let img = this.image.clone();
                                let cfg = this.config.clone();
                                this.close_card(window);
                                App::defer(cx, move |cx| {
                                    let _ = PinWindow::open(img, None, cfg, cx);
                                });
                            },
                        )))
                        .child(action_btn("stack-save", "Save", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.dragging = true;
                                let save_dir = this.config.save_dir.clone();
                                let img = this.image.clone();
                                cx.spawn(async move |this, cx| {
                                    let chosen = cx
                                        .background_executor()
                                        .spawn(async move { prompt_save_png_path_sta(save_dir) })
                                        .await;
                                    let save_res =
                                        chosen.map(|path| save_image_to_path(&img, &path));
                                    let _ = this.update(cx, |card, cx| {
                                        match save_res {
                                            Some(Ok(path)) => {
                                                card.saved_path = Some(path);
                                                card.toast = Some("Saved".into());
                                            }
                                            Some(Err(err)) => {
                                                card.toast = Some(format!("Save failed: {err}"));
                                            }
                                            None => {}
                                        }
                                        card.dragging = false;
                                        cx.notify();
                                    });
                                })
                                .detach();
                            },
                        )))
                        .child(action_btn("stack-beautify", "Edit", false).on_click(
                            cx.listener(|this, _, window, cx| {
                                let img = this.image.clone();
                                let cfg = this.config.clone();
                                this.close_card(window);
                                App::defer(cx, move |cx| {
                                    let _ = StudioWindow::open(img, StudioTool::Select, cfg, cx);
                                });
                            }),
                        ))
                } else {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px_1()
                        .text_xs()
                        .text_color(self.palette.text_muted)
                        .child(SharedString::from(hint))
                },
            )
    }
}

#[implement(IDataObject)]
struct FileDropDataObject {
    hdrop_bytes: Vec<u8>,
}

impl FileDropDataObject {
    fn new(path: &Path) -> Result<Self> {
        let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
        let header_size = size_of::<DROPFILES>();
        // Double NUL terminator for DROPFILES file list.
        let path_bytes = (wide.len() + 2) * 2;
        let mut buf = vec![0u8; header_size + path_bytes];

        let dropfiles = DROPFILES {
            pFiles: header_size as u32,
            pt: POINT::default(),
            fNC: BOOL(0),
            fWide: BOOL(1),
        };
        unsafe {
            copy_nonoverlapping(
                &dropfiles as *const _ as *const u8,
                buf.as_mut_ptr(),
                header_size,
            );
            copy_nonoverlapping(
                wide.as_ptr() as *const u8,
                buf.as_mut_ptr().add(header_size),
                wide.len() * 2,
            );
        }

        Ok(Self { hdrop_bytes: buf })
    }

    fn matches_hdrop(fmt: *const FORMATETC) -> bool {
        if fmt.is_null() {
            return false;
        }
        let f = unsafe { &*fmt };
        f.cfFormat == CF_HDROP_FORMAT && (f.tymed & TYMED_HGLOBAL.0 as u32) != 0
    }
}

impl IDataObject_Impl for FileDropDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if !FileDropDataObject::matches_hdrop(pformatetcin) {
            return Err(DV_E_FORMATETC.into());
        }

        unsafe {
            let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, self.hdrop_bytes.len())?;
            let ptr = GlobalLock(hmem) as *mut u8;
            if ptr.is_null() {
                return Err(windows::core::Error::from_win32());
            }
            copy_nonoverlapping(self.hdrop_bytes.as_ptr(), ptr, self.hdrop_bytes.len());
            let _ = GlobalUnlock(hmem);

            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: hmem },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        }
    }

    fn GetDataHere(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *mut STGMEDIUM,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if FileDropDataObject::matches_hdrop(pformatetc) {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        if !pformatetcout.is_null() {
            unsafe {
                (*pformatetcout).ptd = std::ptr::null_mut();
            }
        }
        S_OK
    }

    fn SetData(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *const STGMEDIUM,
        _frelease: BOOL,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let fmts = [FORMATETC {
            cfFormat: CF_HDROP_FORMAT,
            ptd: std::ptr::null_mut(),
            dwAspect: 1, // DVASPECT_CONTENT
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        }];
        unsafe { SHCreateStdEnumFmtEtc(&fmts) }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Option<&IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(E_NOTIMPL.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IDropSource)]
struct SimpleDropSource;

impl IDropSource_Impl for SimpleDropSource_Impl {
    fn QueryContinueDrag(
        &self,
        fescapepressed: BOOL,
        grfkeystate: MODIFIERKEYS_FLAGS,
    ) -> HRESULT {
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if (grfkeystate.0 & MK_LBUTTON.0) == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Initiates a synchronous Win32 OLE `CF_HDROP` drag-and-drop operation for `path`.
#[allow(dead_code)]
pub fn start_file_drag(path: &Path) -> Result<()> {
    let data_obj: IDataObject = FileDropDataObject::new(path)?.into();
    let drop_source: IDropSource = SimpleDropSource.into();

    unsafe {
        let ole_init = OleInitialize(None);
        let did_init = ole_init.is_ok();
        if let Err(ref err) = ole_init {
            if err.code() != S_FALSE {
                return Err(anyhow!("OleInitialize failed: {err:?}"));
            }
        }

        let mut effect = DROPEFFECT(0);
        let hr = DoDragDrop(&data_obj, &drop_source, DROPEFFECT_COPY, &mut effect);
        if did_init {
            OleUninitialize();
        }

        if hr == DRAGDROP_S_DROP || hr == DRAGDROP_S_CANCEL || hr == S_OK {
            Ok(())
        } else {
            Err(anyhow!("DoDragDrop failed with HRESULT {hr:?}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_card_layout_supports_all_four_corners() {
        let work = PhysicalRect::new(0, 0, 1920, 1040);

        let br0 = compute_stack_card_rect(work, StackCorner::BottomRight, 0, 260, 170, 16, 10);
        let br1 = compute_stack_card_rect(work, StackCorner::BottomRight, 1, 260, 170, 16, 10);
        assert_eq!(br0, PhysicalRect::new(1644, 854, 260, 170));
        assert_eq!(br1, PhysicalRect::new(1644, 674, 260, 170));

        let bl0 = compute_stack_card_rect(work, StackCorner::BottomLeft, 0, 260, 170, 16, 10);
        assert_eq!(bl0, PhysicalRect::new(16, 854, 260, 170));

        let tr0 = compute_stack_card_rect(work, StackCorner::TopRight, 0, 260, 170, 16, 10);
        let tr1 = compute_stack_card_rect(work, StackCorner::TopRight, 1, 260, 170, 16, 10);
        assert_eq!(tr0, PhysicalRect::new(1644, 16, 260, 170));
        assert_eq!(tr1, PhysicalRect::new(1644, 196, 260, 170));

        let tl0 = compute_stack_card_rect(work, StackCorner::TopLeft, 0, 260, 170, 16, 10);
        assert_eq!(tl0, PhysicalRect::new(16, 16, 260, 170));
    }
}
