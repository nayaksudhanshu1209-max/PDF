#![windows_subsystem = "windows"]

mod pdfium;
mod registry;
mod state;
mod theme;
mod ui;

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Instant;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_BORDER_COLOR,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, DeleteDC, EndPaint, GetDeviceCaps, GetMonitorInfoW, InvalidateRect,
    MonitorFromWindow, ScreenToClient, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HDC, HORZRES, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY,
    UpdateWindow, VERTRES,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData, COPYDATASTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, PrintDlgW, OFN_EXPLORER, OFN_FILEMUSTEXIST,
    OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW, PD_ALLPAGES, PD_NOSELECTION,
    PD_RETURNDC, PRINTDLGW,
};
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_ADD, VK_BACK, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_F11, VK_HOME, VK_LEFT, VK_NEXT,
    VK_NUMPAD0, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_SPACE, VK_SUBTRACT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetClientRect, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, IsIconic, IsZoomed, KillTimer, LoadCursorW, LoadIconW, MessageBoxW,
    PostQuitMessage, RegisterClassExW, SendMessageW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, CS_DBLCLKS,
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, GWLP_USERDATA, GWL_STYLE, HTBOTTOM,
    HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTMAXBUTTON, HTRIGHT, HTTOP,
    HTTOPLEFT, HTTOPRIGHT, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDNO, IDYES, MB_ICONERROR,
    MB_ICONQUESTION, MB_OK, MB_YESNOCANCEL, MSG, NCCALCSIZE_PARAMS, SWP_FRAMECHANGED,
    SWP_NOOWNERZORDER, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, WM_CHAR,
    WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS,
    WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCHITTEST,
    WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPEDWINDOW, WS_POPUP,
    WS_THICKFRAME, WS_VISIBLE,
};

use crate::pdfium::{unrotate_norm_point, NormRect, PdfDocument, PdfiumApi};
use crate::state::{
    ActiveDragSelect, ActiveInkStroke, ActiveModal, AppState, FitMode, IncrementalSearch,
    SidebarSide, TextSelection, ToolMode, ViewMode,
};
use crate::theme::{ThemePalette, HIGHLIGHT_COLORS, PEN_COLORS};
use crate::ui::{rect_contains, UiAction, UiRenderer, TITLEBAR_H, WIN_BTN_W};

const WINDOW_CLASS: PCWSTR = w!("PDFNativeViewerWindowClass");
const MUTEX_NAME: PCWSTR = w!("Local\\PDFNativeViewerSingleInstanceMutex");
const COPYDATA_OPEN_FILE: usize = 0x5044_4631; // "PDF1"
const ANIM_TIMER_ID: usize = 101;
const SEARCH_DEBOUNCE_TIMER_ID: usize = 102;
const SEARCH_STEP_TIMER_ID: usize = 103;
const MEM_TRIM_TIMER_ID: usize = 104;
const ZOOM_SETTLE_TIMER_ID: usize = 105;
const CF_UNICODETEXT_FMT: u32 = 13;

#[link(name = "kernel32")]
extern "system" {
    fn GetProcessHeap() -> *mut c_void;
    fn HeapCompact(hheap: *mut c_void, dwflags: u32) -> usize;
}

/// Compacts fragmented heap blocks without paging out active working-set RAM to disk
/// (avoids the 0 MB working-set eviction that causes page-fault stutters on scroll).
fn compact_process_heap() {
    unsafe {
        let heap = GetProcessHeap();
        if !heap.is_null() {
            HeapCompact(heap, 0);
        }
    }
}

#[repr(C)]
struct DocInfoW {
    cb_size: i32,
    lpsz_doc_name: *const u16,
    lpsz_output: *const u16,
    lpsz_datatype: *const u16,
    fw_type: u32,
}

#[link(name = "gdi32")]
extern "system" {
    fn StartDocW(hdc: HDC, lpdi: *const DocInfoW) -> i32;
    fn StartPage(hdc: HDC) -> i32;
    fn EndPage(hdc: HDC) -> i32;
    fn EndDoc(hdc: HDC) -> i32;
}

struct WindowApp {
    hwnd: HWND,
    state: AppState,
    ui: UiRenderer,
    dpi: f32,
    phys_w: u32,
    phys_h: u32,
    anim_timer_active: bool,
    tracking_mouse: bool,
    last_hover_action: Option<UiAction>,
    last_over_chrome: bool,
    saved_style: isize,
    saved_rect: RECT,
}

impl WindowApp {
    fn new(hwnd: HWND, state: AppState, ui: UiRenderer) -> Self {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        Self {
            hwnd,
            state,
            ui,
            dpi,
            phys_w: (rc.right - rc.left).max(1) as u32,
            phys_h: (rc.bottom - rc.top).max(1) as u32,
            anim_timer_active: false,
            tracking_mouse: false,
            last_hover_action: None,
            last_over_chrome: false,
            saved_style: 0,
            saved_rect: RECT::default(),
        }
    }

    fn scale(&self) -> f32 {
        (self.dpi / 96.0).max(1.0)
    }

    fn dip_w(&self) -> f32 {
        (self.phys_w as f32) / self.scale()
    }

    fn dip_h(&self) -> f32 {
        (self.phys_h as f32) / self.scale()
    }

    fn viewport_h(&self) -> f32 {
        let top = if self.state.fullscreen { 0.0 } else { TITLEBAR_H };
        (self.dip_h() - top).max(1.0)
    }

    fn to_dip(&self, lparam: LPARAM) -> (f32, f32) {
        let px = (lparam.0 & 0xFFFF) as i16 as f32;
        let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let s = self.scale();
        (px / s, py / s)
    }

    fn request_redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn ensure_anim_timer(&mut self) {
        if !self.anim_timer_active {
            unsafe {
                SetTimer(Some(self.hwnd), ANIM_TIMER_ID, 16, None);
            }
            self.anim_timer_active = true;
            self.state.last_frame_time = Instant::now();
        }
    }

    fn stop_anim_timer(&mut self) {
        if self.anim_timer_active {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), ANIM_TIMER_ID);
            }
            self.anim_timer_active = false;
        }
    }

    fn schedule_mem_trim(&self) {
        unsafe {
            SetTimer(Some(self.hwnd), MEM_TRIM_TIMER_ID, 650, None);
        }
    }

    fn schedule_zoom_settle(&mut self) {
        self.state.zoom_settling = true;
        unsafe {
            SetTimer(Some(self.hwnd), ZOOM_SETTLE_TIMER_ID, 110, None);
        }
    }

    fn stop_search_timers(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), SEARCH_DEBOUNCE_TIMER_ID);
            let _ = KillTimer(Some(self.hwnd), SEARCH_STEP_TIMER_ID);
        }
    }

    fn schedule_search_debounce(&mut self) {
        self.state.cancel_search_job();
        unsafe {
            let _ = KillTimer(Some(self.hwnd), SEARCH_STEP_TIMER_ID);
            SetTimer(Some(self.hwnd), SEARCH_DEBOUNCE_TIMER_ID, 200, None);
        }
    }

    fn cancel_search(&mut self) {
        self.stop_search_timers();
        self.state.cancel_search_job();
    }

    fn apply_dwm_styling(&self) {
        let palette = ThemePalette::for_preset(self.state.settings().theme);
        unsafe {
            // Subtle 1px frame extension gives native window drop shadow on Win 10 & Win 11
            let margins = MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 1,
                cyBottomHeight: 0,
            };
            let _ = DwmExtendFrameIntoClientArea(self.hwnd, &margins);

            let dark_val: i32 = if palette.is_dark { 1 } else { 0 };
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_val as *const _ as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );

            // Windows 11 native rounded corners & themed 1px border (safely ignored on Windows 10)
            let corner_pref = if self.state.fullscreen {
                DWMWCP_DONOTROUND
            } else {
                DWMWCP_ROUND
            };
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner_pref as *const _ as *const c_void,
                std::mem::size_of_val(&corner_pref) as u32,
            );

            let border_color: u32 = palette.dwm_border_colorref;
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_BORDER_COLOR,
                &border_color as *const _ as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    fn open_path(&mut self, path: &Path) {
        let vw = self.dip_w();
        let vh = self.viewport_h();
        match self.state.open_file(path, vw, vh) {
            Ok(()) => {
                self.cancel_search();
                self.ensure_anim_timer();
                self.schedule_mem_trim();
                self.request_redraw();
            }
            Err(e) => {
                self.state.set_toast(e);
                self.ensure_anim_timer();
                self.request_redraw();
            }
        }
    }

    fn open_file_dialog(&mut self) {
        if let Some(path) = show_open_pdf_dialog(self.hwnd) {
            self.open_path(&path);
        }
    }

    fn save_active_doc(&mut self) -> bool {
        let api = self.state.api.clone();
        let res = if let Some(doc) = self.state.current_doc_mut() {
            Some(doc.save_in_place(api))
        } else {
            None
        };
        match res {
            Some(Ok(())) => {
                self.state.set_toast("Saved annotations to PDF");
                self.ensure_anim_timer();
                self.request_redraw();
                true
            }
            Some(Err(e)) => {
                self.state.set_toast(e);
                self.ensure_anim_timer();
                self.request_redraw();
                false
            }
            None => true,
        }
    }

    /// Prompts to save if the document at `index` has unsaved embedded annotations.
    /// Returns `true` if safe to proceed with closing, `false` if user clicked Cancel.
    fn confirm_close_doc(&mut self, index: usize) -> bool {
        let Some(doc) = self.state.docs.get(index) else {
            return true;
        };
        if !doc.dirty {
            return true;
        }
        let msg = format!(
            "Save annotations to \"{}.pdf\" before closing?",
            doc.title
        );
        let msg_w = to_wide_null(&msg);
        let cap_w = to_wide_null("PDF");
        let resp = unsafe {
            MessageBoxW(
                Some(self.hwnd),
                PCWSTR(msg_w.as_ptr()),
                PCWSTR(cap_w.as_ptr()),
                MB_YESNOCANCEL | MB_ICONQUESTION,
            )
        };
        if resp == IDYES {
            let api = self.state.api.clone();
            if let Some(d) = self.state.docs.get_mut(index) {
                match d.save_in_place(api) {
                    Ok(()) => true,
                    Err(e) => {
                        show_error_box(self.hwnd, &e);
                        false
                    }
                }
            } else {
                true
            }
        } else {
            resp == IDNO
        }
    }

    fn toggle_fullscreen(&mut self) {
        let anchors = self.state.capture_all_anchors(self.dip_w(), self.viewport_h());
        self.state.fullscreen = !self.state.fullscreen;
        unsafe {
            if self.state.fullscreen {
                self.saved_style = GetWindowLongPtrW(self.hwnd, GWL_STYLE);
                let _ = GetWindowRect(self.hwnd, &mut self.saved_rect);

                let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    let r = mi.rcMonitor;
                    SetWindowLongPtrW(self.hwnd, GWL_STYLE, (WS_POPUP.0 | WS_VISIBLE.0) as isize);
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                    );
                }
            } else {
                let restore_style = if self.saved_style != 0 {
                    self.saved_style
                } else {
                    (WS_OVERLAPPEDWINDOW.0 | WS_VISIBLE.0) as isize
                };
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, restore_style);
                let r = self.saved_rect;
                let w = (r.right - r.left).max(640);
                let h = (r.bottom - r.top).max(480);
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    r.left,
                    r.top,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
            }
        }
        let new_vw = self.dip_w();
        let new_vh = self.viewport_h();
        self.state.restore_all_anchors(&anchors, new_vw, new_vh);
        self.apply_dwm_styling();
        self.schedule_mem_trim();
        self.request_redraw();
    }

    fn toggle_maximize(&mut self) {
        if self.state.fullscreen {
            self.toggle_fullscreen();
            return;
        }
        unsafe {
            if IsZoomed(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_MAXIMIZE);
            }
        }
    }

    fn jump_to_page(&mut self, page_index: usize) {
        let vw = self.dip_w();
        let vh = self.viewport_h();
        if let Some(doc) = self.state.current_doc_mut() {
            if doc.page_count() == 0 {
                return;
            }
            let clamped = page_index.min(doc.page_count() - 1);
            doc.scroll_y = doc.page_top_y(clamped, vw, vh);
        }
        self.state.pulse_sidebar_pill();
        self.ensure_anim_timer();
        self.schedule_mem_trim();
        self.request_redraw();
    }

    fn adjust_zoom_center(&mut self, factor: f32) {
        let vw = self.dip_w();
        let vh = self.viewport_h();
        let top = if self.state.fullscreen { 0.0 } else { TITLEBAR_H };
        self.adjust_zoom_at(factor, vw * 0.5, top + vh * 0.5);
    }

    /// Cursor-centered zoom: pins the exact document point under `(anchor_x, anchor_y)` in place
    /// across both X and Y axes, draws cached scaled bitmaps at 120fps during rapid wheel zoom,
    /// and re-renders crisp fixed-grid tiles once after 110ms settle.
    fn adjust_zoom_at(&mut self, factor: f32, anchor_x: f32, anchor_y: f32) {
        let vw = self.dip_w();
        let vh = self.viewport_h();
        let top = if self.state.fullscreen { 0.0 } else { TITLEBAR_H };
        let ax = anchor_x.clamp(0.0, vw);
        let vy = (anchor_y - top).clamp(0.0, vh);

        // Locate the page under the cursor (or nearest visible page if cursor is in a margin/gap)
        let anchor_info = if let Some(doc) = self.state.current_doc() {
            let canvas_x = ax + doc.scroll_x;
            let canvas_y = vy + doc.scroll_y;
            self.ui
                .layout
                .visible_pages
                .iter()
                .min_by(|a, b| {
                    let dist = |p: &crate::state::PagePlacement| -> f32 {
                        let dx = if canvas_x < p.x {
                            p.x - canvas_x
                        } else if canvas_x > p.x + p.w {
                            canvas_x - (p.x + p.w)
                        } else {
                            0.0
                        };
                        let dy = if canvas_y < p.y {
                            p.y - canvas_y
                        } else if canvas_y > p.y + p.h {
                            canvas_y - (p.y + p.h)
                        } else {
                            0.0
                        };
                        dx * dx + dy * dy
                    };
                    dist(a).total_cmp(&dist(b))
                })
                .map(|p| {
                    let rel_x = (canvas_x - p.x) / p.w.max(1.0);
                    let rel_y = (canvas_y - p.y) / p.h.max(1.0);
                    (p.page_index, rel_x, rel_y)
                })
        } else {
            None
        };

        let zoom_pct = if let Some(doc) = self.state.current_doc_mut() {
            let ref_page = anchor_info
                .map(|(pi, _, _)| pi)
                .unwrap_or_else(|| doc.current_page_index(vw, vh));
            let cur_scale = doc.effective_scale(vw, vh, 0);
            let cur_zoom = cur_scale / (96.0 / 72.0);
            let new_zoom = (cur_zoom * factor).clamp(0.25, 6.0);
            if (new_zoom - cur_zoom).abs() < 0.001 && doc.fit_mode == FitMode::Custom {
                return;
            }

            let (page_idx, rel_x, rel_y) = anchor_info.unwrap_or_else(|| {
                let p = doc.page_placement(ref_page, vw, vh);
                let cx = ax + doc.scroll_x;
                let cy = vy + doc.scroll_y;
                (
                    ref_page,
                    (cx - p.x) / p.w.max(1.0),
                    (cy - p.y) / p.h.max(1.0),
                )
            });

            doc.fit_mode = FitMode::Custom;
            doc.zoom = new_zoom;

            let p_new = doc.page_placement(page_idx, vw, vh);
            let new_canvas_x = p_new.x + rel_x * p_new.w;
            let new_canvas_y = p_new.y + rel_y * p_new.h;
            doc.scroll_x = (new_canvas_x - ax).max(0.0);
            doc.scroll_y = (new_canvas_y - vy).max(0.0);

            Some((new_zoom * 100.0).round() as u32)
        } else {
            None
        };

        if let Some(pct) = zoom_pct {
            self.state.set_toast(format!("Zoom {}%", pct));
            self.schedule_zoom_settle();
            self.ensure_anim_timer();
            self.request_redraw();
        }
    }

    /// Starts a non-blocking, time-sliced incremental search on an isolated temporary PdfDocument
    /// handle so typing never lags and even 10,000-page PDFs stay within ~10-15 MB RAM.
    fn start_incremental_search(&mut self) {
        self.stop_search_timers();
        self.state.cancel_search_job();

        let query = self.state.search_query.trim().to_string();
        let vw = self.dip_w();
        let vh = self.viewport_h();

        let job_info = if let Some(doc) = self.state.current_doc_mut() {
            doc.search_matches.clear();
            doc.search_cursor = 0;
            if query.is_empty() || doc.page_count() == 0 {
                None
            } else {
                Some((
                    doc.id,
                    doc.doc_path.clone(),
                    doc.current_page_index(vw, vh),
                    doc.page_count(),
                ))
            }
        } else {
            None
        };

        let Some((doc_id, doc_path, start_page, total_pages)) = job_info else {
            self.request_redraw();
            return;
        };

        // Open a dedicated temporary PdfDocument handle for scanning so the main handle stays lean
        let temp_doc = PdfDocument::open(self.state.api.clone(), &doc_path).ok();
        self.state.search_job = Some(IncrementalSearch {
            doc_id,
            doc_path,
            query,
            temp_doc,
            start_page,
            total_pages,
            pages_scanned: 0,
            pages_since_recycle: 0,
            jumped_to_first: false,
        });

        // Perform one immediate 8ms slice so matches on/near the current page highlight right away
        self.step_incremental_search();
        if self.state.search_job.is_some() {
            unsafe {
                SetTimer(Some(self.hwnd), SEARCH_STEP_TIMER_ID, 10, None);
            }
        }
    }

    fn step_incremental_search(&mut self) {
        let vw = self.dip_w();
        let vh = self.viewport_h();
        let api = self.state.api.clone();

        let Some(mut job) = self.state.search_job.take() else {
            self.stop_search_timers();
            return;
        };

        // Verify the target document is still active
        let doc_matches = self
            .state
            .current_doc()
            .map(|d| d.id == job.doc_id)
            .unwrap_or(false);
        if !doc_matches {
            self.stop_search_timers();
            self.schedule_mem_trim();
            return;
        }

        let slice_start = Instant::now();
        let mut new_hits = Vec::new();
        let mut total_found = self
            .state
            .current_doc()
            .map(|d| d.search_matches.len())
            .unwrap_or(0);

        // Scan up to 8 ms per timer tick so UI typing/scrolling stays 100% responsive
        while job.pages_scanned < job.total_pages && total_found < 1000 {
            let pi = (job.start_page + job.pages_scanned) % job.total_pages;

            let hits = if let Some(tdoc) = &job.temp_doc {
                tdoc.search_page(pi, &job.query)
            } else if let Some(doc) = self.state.current_doc_mut() {
                doc.ensure_doc(&api)
                    .map(|pdf| pdf.search_page(pi, &job.query))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            job.pages_scanned += 1;
            job.pages_since_recycle += 1;

            if !hits.is_empty() {
                total_found += hits.len();
                new_hits.extend(hits);
            }

            // Recycle temporary PDFium search handle every 50 pages so its parser cache stays tiny
            if job.pages_since_recycle >= 40 && job.temp_doc.is_some() {
                job.temp_doc = None;
                if job.pages_scanned < job.total_pages && total_found < 1000 {
                    job.temp_doc = PdfDocument::open(api.clone(), &job.doc_path).ok();
                }
                job.pages_since_recycle = 0;
                break;
            }

            if slice_start.elapsed().as_millis() >= 8 {
                break;
            }
        }

        if !new_hits.is_empty() {
            if let Some(doc) = self.state.current_doc_mut() {
                doc.search_matches.extend(new_hits);
                if !job.jumped_to_first {
                    if let Some(first) = doc.search_matches.first() {
                        doc.scroll_y = doc.page_top_y(first.page_index, vw, vh);
                        job.jumped_to_first = true;
                    }
                }
            }
        }

        let finished = job.pages_scanned >= job.total_pages || total_found >= 1000;
        if finished {
            drop(job);
            unsafe {
                let _ = KillTimer(Some(self.hwnd), SEARCH_STEP_TIMER_ID);
            }
            self.schedule_mem_trim();
        } else {
            self.state.search_job = Some(job);
        }

        self.request_redraw();
    }

    fn step_search(&mut self, delta: isize) {
        let vw = self.dip_w();
        let vh = self.viewport_h();
        if let Some(doc) = self.state.current_doc_mut() {
            let n = doc.search_matches.len();
            if n == 0 {
                return;
            }
            let next = ((doc.search_cursor as isize + delta).rem_euclid(n as isize)) as usize;
            doc.search_cursor = next;
            let target_page = doc.search_matches[next].page_index;
            doc.scroll_y = doc.page_top_y(target_page, vw, vh);
        }
        self.request_redraw();
    }

    fn execute_action(&mut self, action: UiAction) {
        let vw = self.dip_w();
        let vh = self.viewport_h();

        match action {
            UiAction::WinMinimize => unsafe {
                let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
            },
            UiAction::WinMaximize => self.toggle_maximize(),
            UiAction::WinClose => unsafe {
                SendMessageW(self.hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));
            },
            UiAction::OpenFile => self.open_file_dialog(),
            UiAction::SaveFile => {
                self.save_active_doc();
            }
            UiAction::ToggleSidebar => {
                if self.state.sidebar_expanded {
                    // Collapse pinned sidebar and switch back to hover-to-expand mode
                    self.state.sidebar_expanded = false;
                    self.state.sidebar_hover_expanded = false;
                    self.state.sidebar_hover_suppress_until_leave = true;
                    self.state.page_jump_focused = false;
                    self.state.page_jump_replace_on_type = false;
                    self.state.pulse_sidebar_pill();
                } else {
                    // Pin sidebar permanently expanded until user clicks Collapse
                    self.state.sidebar_expanded = true;
                    self.state.sidebar_hover_expanded = false;
                    self.state.sidebar_hover_suppress_until_leave = false;
                }
                self.ensure_anim_timer();
            }
            UiAction::ToggleThumbs => {
                self.state.thumbs_open = !self.state.thumbs_open;
                if self.state.thumbs_open {
                    if let Some(doc) = self.state.current_doc() {
                        let cur = doc.current_page_index(vw, vh);
                        self.state.thumbs_scroll_y =
                            ((cur as f32) * ui::THUMB_ITEM_H - vh * 0.35).max(0.0);
                    }
                } else {
                    self.state.thumb_cache.clear();
                    self.schedule_mem_trim();
                }
                self.ensure_anim_timer();
            }
            UiAction::SetTool(tool) => {
                self.state.tool = tool;
            }
            UiAction::SelectHighlightColor(idx) => {
                self.state.settings_mut().highlight_color_idx = idx;
                self.state.persisted.save();
            }
            UiAction::SelectPenColor(idx) => {
                self.state.settings_mut().pen_color_idx = idx;
                self.state.persisted.save();
            }
            UiAction::ZoomIn => self.adjust_zoom_center(1.18),
            UiAction::ZoomOut => self.adjust_zoom_center(1.0 / 1.18),
            UiAction::CycleFitMode => {
                if let Some(doc) = self.state.current_doc_mut() {
                    let anchor = doc.capture_anchor(vw, vh);
                    let next = match doc.fit_mode {
                        FitMode::FitWidth => FitMode::FitPage,
                        FitMode::FitPage => FitMode::FitScreen,
                        FitMode::FitScreen | FitMode::Custom => FitMode::FitWidth,
                    };
                    doc.fit_mode = next;
                    doc.restore_anchor(anchor, vw, vh);
                    let label = match next {
                        FitMode::FitWidth => "Fit to Width",
                        FitMode::FitPage => "Fit to Page",
                        FitMode::FitScreen => "Fit to Screen",
                        FitMode::Custom => "Custom Zoom",
                    };
                    self.state.set_toast(label);
                    self.ensure_anim_timer();
                    self.schedule_mem_trim();
                }
            }
            UiAction::OpenPageJump => {
                if let Some(doc) = self.state.current_doc() {
                    let cur = doc.current_page_index(vw, vh) + 1;
                    self.state.page_jump_buf = cur.to_string();
                    self.state.page_jump_focused = true;
                    self.state.page_jump_replace_on_type = true;
                    self.state.search_focused = false;
                    if !self.state.sidebar_expanded && self.state.sidebar_anim < 0.06 {
                        self.state.sidebar_anim = 0.06;
                    }
                    self.ensure_anim_timer();
                }
            }
            UiAction::ToggleViewMode => {
                if let Some(doc) = self.state.current_doc_mut() {
                    let anchor = doc.capture_anchor(vw, vh);
                    doc.view_mode = match doc.view_mode {
                        ViewMode::SinglePage => ViewMode::TwoPage,
                        ViewMode::TwoPage => ViewMode::SinglePage,
                    };
                    doc.restore_anchor(anchor, vw, vh);
                    let msg = if doc.view_mode == ViewMode::TwoPage {
                        "Two-Page View"
                    } else {
                        "Single-Page View"
                    };
                    self.state.set_toast(msg);
                    self.ensure_anim_timer();
                    self.schedule_mem_trim();
                }
            }
            UiAction::RotatePage => {
                if let Some(doc) = self.state.current_doc_mut() {
                    let anchor = doc.capture_anchor(vw, vh);
                    doc.rotation = (doc.rotation + 1) % 4;
                    doc.switcher_thumb = None;
                    doc.restore_anchor(anchor, vw, vh);
                }
                self.state.page_cache.clear();
                self.state.thumb_cache.clear();
                self.schedule_mem_trim();
            }
            UiAction::ToggleSearch => {
                self.state.search_open = !self.state.search_open;
                self.state.search_focused = self.state.search_open;
                if !self.state.search_open {
                    self.cancel_search();
                    if let Some(doc) = self.state.current_doc_mut() {
                        doc.search_matches.clear();
                    }
                    self.schedule_mem_trim();
                } else if !self.state.search_query.trim().is_empty() {
                    self.start_incremental_search();
                }
            }
            UiAction::OpenPrintModal => {
                if !self.state.docs.is_empty() {
                    self.state.print_range_buf.clear();
                    self.state.modal = ActiveModal::PrintExtract;
                }
            }
            UiAction::ToggleFullscreen => self.toggle_fullscreen(),
            UiAction::OpenSettings => {
                self.state.modal = if self.state.modal == ActiveModal::Settings {
                    ActiveModal::None
                } else {
                    ActiveModal::Settings
                };
            }
            UiAction::JumpToPage(pi) => self.jump_to_page(pi),
            UiAction::SwitchDoc(idx) => {
                self.cancel_search();
                self.state.switch_to_doc(idx, vw, vh);
                self.state.island_hover_panel = false;
                self.state.island_hover_title = false;
                self.state.island_ctrl_held = false;
                self.ensure_anim_timer();
                self.schedule_mem_trim();
            }
            UiAction::CloseDoc(idx) => {
                if self.confirm_close_doc(idx) {
                    self.cancel_search();
                    self.state.close_doc(idx, vw, vh);
                    self.ensure_anim_timer();
                    self.schedule_mem_trim();
                }
            }
            UiAction::FocusSearch => {
                self.state.search_open = true;
                self.state.search_focused = true;
            }
            UiAction::SearchPrev => self.step_search(-1),
            UiAction::SearchNext => self.step_search(1),
            UiAction::CloseSearch => {
                self.cancel_search();
                self.state.search_open = false;
                self.state.search_focused = false;
                if let Some(doc) = self.state.current_doc_mut() {
                    doc.search_matches.clear();
                }
                self.schedule_mem_trim();
            }
            UiAction::CloseModal => {
                self.state.modal = ActiveModal::None;
            }
            UiAction::SetTheme(preset) => {
                self.state.settings_mut().theme = preset;
                self.state.persisted.save();
                self.state.page_cache.clear();
                self.state.thumb_cache.clear();
                for d in &mut self.state.docs {
                    d.switcher_thumb = None;
                }
                self.apply_dwm_styling();
            }
            UiAction::SetPdfColorMode(mode) => {
                self.state.settings_mut().pdf_color_mode = mode;
                self.state.persisted.save();
                self.state.page_cache.clear();
                self.state.thumb_cache.clear();
                for d in &mut self.state.docs {
                    d.switcher_thumb = None;
                }
            }
            UiAction::SetSidebarSide(side) => {
                self.state.settings_mut().sidebar_side = side;
                self.state.persisted.save();
            }
            UiAction::ToggleAutoHide => {
                let next = !self.state.settings().sidebar_auto_hide;
                self.state.settings_mut().sidebar_auto_hide = next;
                self.state.persisted.save();
                if !next {
                    self.state.sidebar_expanded = true;
                }
                self.ensure_anim_timer();
            }
            UiAction::RegisterDefaultApp => match registry::open_default_apps_settings(self.hwnd) {
                Ok(()) => {
                    self.state
                        .set_toast("Registered .pdf icon — pick PDF in Default Apps");
                    self.ensure_anim_timer();
                }
                Err(e) => {
                    self.state.set_toast(e);
                    self.ensure_anim_timer();
                }
            },
            UiAction::UnregisterDefaultApp => match registry::unregister_pdf_association() {
                Ok(()) => {
                    self.state.set_toast("Unregistered .pdf file association");
                    self.ensure_anim_timer();
                }
                Err(e) => {
                    self.state.set_toast(e);
                    self.ensure_anim_timer();
                }
            },
            UiAction::PrintRangeAll => {
                self.state.print_range_buf.clear();
            }
            UiAction::PrintRangeCurrent => {
                if let Some(doc) = self.state.current_doc() {
                    let cur = doc.current_page_index(vw, vh) + 1;
                    self.state.print_range_buf = cur.to_string();
                }
            }
            UiAction::ExtractRangeToPdf => {
                self.extract_range_to_new_pdf();
            }
            UiAction::PrintToPhysicalPrinter => {
                self.print_to_windows_printer();
            }
        }
        self.request_redraw();
    }

    fn extract_range_to_new_pdf(&mut self) {
        let Some(default_name) = self
            .state
            .current_doc()
            .map(|d| format!("{}-extract.pdf", d.title))
        else {
            return;
        };
        let Some(dest) = show_save_pdf_dialog(self.hwnd, &default_name) else {
            return;
        };
        let range = self.state.print_range_buf.clone();
        let api = self.state.api.clone();
        let res = if let Some(doc) = self.state.current_doc_mut() {
            doc.ensure_doc(&api)
                .and_then(|pdf| pdf.extract_pages_to_pdf(&range, &dest))
        } else {
            return;
        };
        self.schedule_mem_trim();
        match res {
            Ok(()) => {
                self.state.modal = ActiveModal::None;
                self.state.set_toast(format!(
                    "Saved {}",
                    dest.file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| "new PDF".to_string())
                ));
                self.ensure_anim_timer();
            }
            Err(e) => {
                self.state.set_toast(e);
                self.ensure_anim_timer();
            }
        }
    }

    fn print_to_windows_printer(&mut self) {
        let Some((page_count, title, rot)) = self
            .state
            .current_doc()
            .map(|d| (d.page_count(), d.title.clone(), d.rotation))
        else {
            return;
        };
        if page_count == 0 {
            return;
        }
        let pages = parse_page_range_indices(&self.state.print_range_buf, page_count);
        if pages.is_empty() {
            self.state.set_toast("Invalid page range for printing");
            self.ensure_anim_timer();
            return;
        }

        unsafe {
            let mut pd: PRINTDLGW = std::mem::zeroed();
            pd.lStructSize = std::mem::size_of::<PRINTDLGW>() as u32;
            pd.hwndOwner = self.hwnd;
            pd.Flags = PD_RETURNDC | PD_ALLPAGES | PD_NOSELECTION;
            pd.nFromPage = 1;
            pd.nToPage = pages.len().min(u16::MAX as usize) as u16;
            pd.nMinPage = 1;
            pd.nMaxPage = page_count.min(u16::MAX as usize) as u16;

            if !PrintDlgW(&mut pd).as_bool() || pd.hDC.is_invalid() {
                return;
            }

            let hdc = pd.hDC;
            let doc_name_w = to_wide_null(&title);
            let di = DocInfoW {
                cb_size: std::mem::size_of::<DocInfoW>() as i32,
                lpsz_doc_name: doc_name_w.as_ptr(),
                lpsz_output: ptr::null(),
                lpsz_datatype: ptr::null(),
                fw_type: 0,
            };

            let api = self.state.api.clone();
            let mut printed = 0usize;
            if StartDocW(hdc, &di) > 0 {
                let dev_w = GetDeviceCaps(Some(hdc), HORZRES).max(1);
                let dev_h = GetDeviceCaps(Some(hdc), VERTRES).max(1);
                let max_raster = 2400.0f32;

                for &pi in &pages {
                    if StartPage(hdc) <= 0 {
                        break;
                    }
                    let rendered = if let Some(doc) = self.state.current_doc_mut() {
                        let (pw, ph) = doc.ensure_page_size(&api, pi);
                        let r_scale = (max_raster / pw.max(ph).max(1.0)).min(300.0 / 72.0);
                        let rw = (pw * r_scale).round().max(64.0) as u32;
                        let rh = (ph * r_scale).round().max(64.0) as u32;
                        doc.ensure_doc(&api)
                            .and_then(|pdf| pdf.render_page_bgra(pi, rw, rh, rot, true))
                            .ok()
                            .map(|bgra| (bgra, rw, rh))
                    } else {
                        None
                    };

                    if let Some((bgra, rw, rh)) = rendered {
                        let fit = (dev_w as f32 / rw as f32).min(dev_h as f32 / rh as f32);
                        let dw = (rw as f32 * fit).round() as i32;
                        let dh = (rh as f32 * fit).round() as i32;
                        let dx = (dev_w - dw) / 2;
                        let dy = (dev_h - dh) / 2;

                        let bmi = BITMAPINFO {
                            bmiHeader: BITMAPINFOHEADER {
                                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                                biWidth: rw as i32,
                                biHeight: -(rh as i32), // Top-down DIB
                                biPlanes: 1,
                                biBitCount: 32,
                                biCompression: BI_RGB.0,
                                ..Default::default()
                            },
                            ..Default::default()
                        };

                        StretchDIBits(
                            hdc,
                            dx,
                            dy,
                            dw,
                            dh,
                            0,
                            0,
                            rw as i32,
                            rh as i32,
                            Some(bgra.as_ptr() as *const c_void),
                            &bmi,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        );
                        printed += 1;
                    }
                    EndPage(hdc);
                }
                EndDoc(hdc);
            }
            let _ = DeleteDC(hdc);

            self.state.modal = ActiveModal::None;
            self.state
                .set_toast(format!("Sent {} page(s) to printer", printed));
            self.ensure_anim_timer();
        }
    }

    /// Updates Dynamic Island hover state against the full-height title pill (0..TITLEBAR_H)
    /// and the exact tab-count target rect docked flush at TITLEBAR_H (zero gap, no fixed area,
    /// no shrink/expand flicker).
    fn update_island_hover(&mut self, x: f32, y: f32) {
        if self.state.docs.len() <= 1
            || self.state.fullscreen
            || self.state.modal != ActiveModal::None
        {
            if self.state.island_hover_title || self.state.island_hover_panel {
                self.state.island_hover_title = false;
                self.state.island_hover_panel = false;
                self.ensure_anim_timer();
            }
            return;
        }
        let over_title = rect_contains(self.ui.layout.title_hit_rect, x, y);
        let target_panel = ui::dynamic_island_target_rect(
            self.state.docs.len(),
            self.dip_w(),
            TITLEBAR_H,
        );
        let over_panel = (self.state.island_open || self.state.island_anim > 0.01)
            && rect_contains(target_panel, x, y);
        if over_title != self.state.island_hover_title
            || over_panel != self.state.island_hover_panel
        {
            self.state.island_hover_title = over_title;
            self.state.island_hover_panel = over_panel;
            self.ensure_anim_timer();
        }
    }

    /// Expands a collapsed sidebar automatically when hovering over its toggle pill,
    /// keeps it open while interacting with any sidebar button or color swatch, and hides
    /// it again once the cursor moves away (unless pinned via `sidebar_expanded`).
    fn update_sidebar_hover(&mut self, x: f32, y: f32) {
        if self.state.sidebar_expanded || self.state.modal != ActiveModal::None {
            if self.state.sidebar_hover_expanded {
                self.state.sidebar_hover_expanded = false;
                self.ensure_anim_timer();
            }
            self.state.sidebar_hover_suppress_until_leave = false;
            return;
        }

        let side = self.state.settings().sidebar_side;
        let win_w = self.dip_w().max(1.0);
        let win_h = self.dip_h().max(1.0);
        let top_offset = if self.state.fullscreen { 0.0 } else { TITLEBAR_H };
        let pill_r = ui::sidebar_pill_rect(side, win_w, top_offset);

        if self.state.sidebar_hover_suppress_until_leave {
            if !rect_contains(pill_r, x, y) {
                self.state.sidebar_hover_suppress_until_leave = false;
            } else {
                return;
            }
        }

        if !self.state.sidebar_hover_expanded {
            if rect_contains(pill_r, x, y) {
                self.state.sidebar_hover_expanded = true;
                if self.state.sidebar_anim < 0.06 {
                    self.state.sidebar_anim = 0.06;
                }
                self.ensure_anim_timer();
                self.request_redraw();
            }
        } else {
            let inside = rect_contains(pill_r, x, y)
                || ui::sidebar_hover_zone_contains(
                    side,
                    win_w,
                    win_h,
                    top_offset,
                    !self.state.docs.is_empty(),
                    self.ui.layout.swatch_pill_rect,
                    x,
                    y,
                );
            if !inside {
                self.state.sidebar_hover_expanded = false;
                self.ensure_anim_timer();
                self.request_redraw();
            }
        }
    }

    fn handle_mouse_move(&mut self, x: f32, y: f32) {
        self.state.cursor_x = x;
        self.state.cursor_y = y;

        // Track WM_MOUSELEAVE so auto-hide & Dynamic Island cleanly close when cursor leaves window
        if !self.tracking_mouse {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                if TrackMouseEvent(&mut tme).is_ok() {
                    self.tracking_mouse = true;
                }
            }
        }

        // 25% edge zone auto-hide detection for floating sidebar
        let win_w = self.dip_w().max(1.0);
        let in_edge = match self.state.settings().sidebar_side {
            SidebarSide::Left => x <= win_w * 0.25,
            SidebarSide::Right => x >= win_w * 0.75,
        };
        if in_edge != self.state.mouse_in_edge_zone {
            self.state.mouse_in_edge_zone = in_edge;
            self.ensure_anim_timer();
        }

        // Hover-to-expand collapsed sidebar + Dynamic Island hover tracking
        self.update_sidebar_hover(x, y);
        self.update_island_hover(x, y);

        // Active hand pan (Space+Drag or Middle-Drag)
        if self.state.is_panning {
            let dx = x - self.state.pan_last_x;
            let dy = y - self.state.pan_last_y;
            self.state.pan_last_x = x;
            self.state.pan_last_y = y;
            if let Some(doc) = self.state.current_doc_mut() {
                doc.scroll_x = (doc.scroll_x - dx).max(0.0);
                doc.scroll_y = (doc.scroll_y - dy).max(0.0);
            }
            self.request_redraw();
            return;
        }

        // Active freehand ink / highlighter stroke
        if self.state.active_stroke.is_some() {
            if let Some((pi, sx, sy)) = self.ui.layout.hit_test_page(&self.state, x, y) {
                let rot = self.state.current_doc().map(|d| d.rotation).unwrap_or(0);
                let (ux, uy) = unrotate_norm_point(sx, sy, rot);
                if let Some(stroke) = &mut self.state.active_stroke {
                    if stroke.page_index == pi {
                        let push = stroke
                            .points
                            .last()
                            .map(|&(lx, ly)| (lx - ux).hypot(ly - uy) > 0.0025)
                            .unwrap_or(true);
                        if push {
                            stroke.points.push((ux, uy));
                        }
                    }
                }
            }
            self.request_redraw();
            return;
        }

        // Active eraser drag
        if self.state.erasing_drag {
            self.try_erase_at(x, y);
            return;
        }

        // Active text selection / text highlight / OCR box drag
        if let Some(mut drag) = self.state.active_drag_select {
            if let Some((pi, sx, sy)) = self.ui.layout.hit_test_page(&self.state, x, y) {
                if pi == drag.page_index {
                    drag.cur_nx = sx;
                    drag.cur_ny = sy;
                    self.state.active_drag_select = Some(drag);

                    if matches!(self.state.tool, ToolMode::TextSelect | ToolMode::TextHighlight) {
                        let api = self.state.api.clone();
                        if let Some(doc) = self.state.current_doc_mut() {
                            let rot = doc.rotation;
                            let (u0x, u0y) = unrotate_norm_point(drag.start_nx, drag.start_ny, rot);
                            let (u1x, u1y) = unrotate_norm_point(drag.cur_nx, drag.cur_ny, rot);
                            if let Ok(pdf) = doc.ensure_doc(&api) {
                                let (text, rects) = pdf.select_text_between(pi, u0x, u0y, u1x, u1y);
                                if !rects.is_empty() {
                                    doc.selection = Some(TextSelection {
                                        page_index: pi,
                                        rects,
                                        text,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            self.request_redraw();
            return;
        }

        // Only repaint on passive mouse motion when chrome hover state actually changes.
        // Plain mouse movement over the PDF canvas triggers 0 repaints (0% CPU / 0% GPU).
        let hovered_action = self.ui.layout.hit_test_action(x, y);
        let over_chrome = self.ui.layout.is_over_chrome(&self.state, x, y);
        let chrome_changed = hovered_action != self.last_hover_action
            || (over_chrome != self.last_over_chrome)
            || (over_chrome && self.state.modal != ActiveModal::None);
        self.last_hover_action = hovered_action;
        self.last_over_chrome = over_chrome;
        if chrome_changed {
            self.request_redraw();
        }
    }

    fn try_erase_at(&mut self, x: f32, y: f32) {
        let Some((pi, sx, sy)) = self.ui.layout.hit_test_page(&self.state, x, y) else {
            return;
        };
        let api = self.state.api.clone();
        let mut erased_doc_id = None;
        if let Some(doc) = self.state.current_doc_mut() {
            let (ux, uy) = unrotate_norm_point(sx, sy, doc.rotation);
            let erased = doc
                .ensure_doc(&api)
                .map(|pdf| pdf.erase_annotation_at(pi, ux, uy, 12.0))
                .unwrap_or(false);
            if erased {
                doc.dirty = true;
                doc.annot_revision += 1;
                doc.switcher_thumb = None;
                erased_doc_id = Some(doc.id);
            }
        }
        if let Some(doc_id) = erased_doc_id {
            self.state.page_cache.invalidate_page(doc_id, pi);
            self.state.thumb_cache.invalidate_page(doc_id, pi);
            self.request_redraw();
        }
    }

    fn handle_lbutton_down(&mut self, x: f32, y: f32) {
        self.state.cursor_x = x;
        self.state.cursor_y = y;

        // 1. Check modal hit regions first
        if self.state.modal != ActiveModal::None {
            if rect_contains(self.ui.layout.modal_rect, x, y) {
                if let Some(act) = self.ui.layout.hit_test_action(x, y) {
                    if act != UiAction::CloseModal || !rect_contains(self.ui.layout.modal_rect, x, y) {
                        self.execute_action(act);
                    } else if act == UiAction::CloseModal {
                        // Clicking the explicit modal close (×) button still closes
                        self.execute_action(act);
                    }
                }
            } else {
                self.state.modal = ActiveModal::None;
                self.request_redraw();
            }
            return;
        }

        // 2. Check UI chrome buttons (sidebar, thumbnails, Dynamic Island, titlebar, search)
        if let Some(act) = self.ui.layout.hit_test_action(x, y) {
            if act != UiAction::OpenPageJump && self.state.page_jump_focused {
                self.state.page_jump_focused = false;
                self.state.page_jump_replace_on_type = false;
                self.ensure_anim_timer();
            }
            self.execute_action(act);
            return;
        }
        if self.state.page_jump_focused {
            self.state.page_jump_focused = false;
            self.state.page_jump_replace_on_type = false;
            self.ensure_anim_timer();
            self.request_redraw();
        }
        if self.ui.layout.is_over_chrome(&self.state, x, y) {
            return;
        }

        // Unfocus search bar when clicking canvas
        self.state.search_focused = false;

        // 3. Space + left drag = hand pan
        if self.state.space_held {
            self.state.is_panning = true;
            self.state.pan_last_x = x;
            self.state.pan_last_y = y;
            unsafe {
                SetCapture(self.hwnd);
            }
            return;
        }

        // 4. Page canvas interactions
        let Some((pi, sx, sy)) = self.ui.layout.hit_test_page(&self.state, x, y) else {
            if let Some(doc) = self.state.current_doc_mut() {
                doc.selection = None;
            }
            self.request_redraw();
            return;
        };

        match self.state.tool {
            ToolMode::TextSelect | ToolMode::TextHighlight => {
                if let Some(doc) = self.state.current_doc_mut() {
                    doc.selection = None;
                }
                self.state.active_drag_select = Some(ActiveDragSelect {
                    page_index: pi,
                    start_nx: sx,
                    start_ny: sy,
                    cur_nx: sx,
                    cur_ny: sy,
                });
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            ToolMode::FreehandHighlight | ToolMode::Pen => {
                let rot = self.state.current_doc().map(|d| d.rotation).unwrap_or(0);
                let (ux, uy) = unrotate_norm_point(sx, sy, rot);
                self.state.active_stroke = Some(ActiveInkStroke {
                    page_index: pi,
                    points: vec![(ux, uy)],
                    is_highlighter: self.state.tool == ToolMode::FreehandHighlight,
                });
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            ToolMode::Eraser => {
                self.state.erasing_drag = true;
                self.try_erase_at(x, y);
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
        }
        self.request_redraw();
    }

    fn handle_lbutton_up(&mut self) {
        unsafe {
            let _ = ReleaseCapture();
        }
        if self.state.is_panning {
            self.state.is_panning = false;
            return;
        }
        if self.state.erasing_drag {
            self.state.erasing_drag = false;
            return;
        }

        // Finalize freehand Pen or Freehand Highlight ink annotation
        if let Some(stroke) = self.state.active_stroke.take() {
            if stroke.points.len() >= 2 {
                let (hex, alpha, width_pts) = if stroke.is_highlighter {
                    let idx = self.state.settings().highlight_color_idx % HIGHLIGHT_COLORS.len();
                    (
                        HIGHLIGHT_COLORS[idx].1,
                        100u8,
                        self.state.settings().freehand_highlight_width_pts,
                    )
                } else {
                    let idx = self.state.settings().pen_color_idx % PEN_COLORS.len();
                    (PEN_COLORS[idx].1, 240u8, self.state.settings().pen_width_pts)
                };
                let api = self.state.api.clone();
                let mut changed = None;
                let mut err_msg = None;
                if let Some(doc) = self.state.current_doc_mut() {
                    match doc.ensure_doc(&api).and_then(|pdf| {
                        pdf.add_ink_annotation(
                            stroke.page_index,
                            &stroke.points,
                            hex,
                            alpha,
                            width_pts,
                        )
                    }) {
                        Ok(()) => {
                            doc.dirty = true;
                            doc.annot_revision += 1;
                            doc.switcher_thumb = None;
                            changed = Some((doc.id, stroke.page_index));
                        }
                        Err(e) => err_msg = Some(e),
                    }
                }
                if let Some((doc_id, pi)) = changed {
                    self.state.page_cache.invalidate_page(doc_id, pi);
                    self.state.thumb_cache.invalidate_page(doc_id, pi);
                } else if let Some(e) = err_msg {
                    self.state.set_toast(e);
                    self.ensure_anim_timer();
                }
            }
            self.request_redraw();
            return;
        }

        // Finalize text selection or text highlight
        if let Some(drag) = self.state.active_drag_select.take() {
            if self.state.tool == ToolMode::TextHighlight {
                let hl_idx = self.state.settings().highlight_color_idx % HIGHLIGHT_COLORS.len();
                let hex = HIGHLIGHT_COLORS[hl_idx].1;
                let api = self.state.api.clone();
                let mut changed = None;
                let mut err_msg = None;
                if let Some(doc) = self.state.current_doc_mut() {
                    let mut target_rects: Vec<NormRect> = doc
                        .selection
                        .take()
                        .map(|s| s.rects)
                        .unwrap_or_default();

                    // Fallback: if dragged over a scanned/image region with no embedded text,
                    // create a clean rectangular highlight box across the dragged area.
                    if target_rects.is_empty()
                        && (drag.cur_nx - drag.start_nx).hypot(drag.cur_ny - drag.start_ny) > 0.008
                    {
                        let rot = doc.rotation;
                        let (u0x, u0y) = unrotate_norm_point(drag.start_nx, drag.start_ny, rot);
                        let (u1x, u1y) = unrotate_norm_point(drag.cur_nx, drag.cur_ny, rot);
                        let mut y0 = u0y.min(u1y);
                        let mut y1 = u0y.max(u1y);
                        // Ensure single-line horizontal drags have comfortable highlight height
                        if (y1 - y0) < 0.014 {
                            let mid = (y0 + y1) * 0.5;
                            y0 = (mid - 0.008).max(0.0);
                            y1 = (mid + 0.008).min(1.0);
                        }
                        target_rects.push(NormRect {
                            x0: u0x.min(u1x),
                            y0,
                            x1: u0x.max(u1x),
                            y1,
                        });
                    }

                    if !target_rects.is_empty() {
                        match doc.ensure_doc(&api).and_then(|pdf| {
                            pdf.add_highlight_annotation(
                                drag.page_index,
                                &target_rects,
                                hex,
                                115,
                            )
                        }) {
                            Ok(()) => {
                                doc.dirty = true;
                                doc.annot_revision += 1;
                                doc.switcher_thumb = None;
                                changed = Some((doc.id, drag.page_index));
                            }
                            Err(e) => err_msg = Some(e),
                        }
                    }
                }
                if let Some((doc_id, pi)) = changed {
                    self.state.page_cache.invalidate_page(doc_id, pi);
                    self.state.thumb_cache.invalidate_page(doc_id, pi);
                } else if let Some(e) = err_msg {
                    self.state.set_toast(e);
                    self.ensure_anim_timer();
                }
            }
            self.request_redraw();
        }
    }

    fn handle_mouse_wheel(&mut self, delta: i16, ctrl: bool, shift: bool) {
        let steps = (delta as f32) / 120.0;

        // Scroll thumbnail drawer independently when cursor is over it
        if self.state.thumbs_open
            && rect_contains(
                self.ui.layout.thumb_drawer_rect,
                self.state.cursor_x,
                self.state.cursor_y,
            )
        {
            self.state.thumbs_scroll_y = (self.state.thumbs_scroll_y - steps * 140.0).max(0.0);
            self.request_redraw();
            return;
        }

        if self.state.modal != ActiveModal::None || self.state.docs.is_empty() {
            return;
        }

        if ctrl {
            self.adjust_zoom_at(if steps > 0.0 { 1.12 } else { 1.0 / 1.12 }, self.state.cursor_x, self.state.cursor_y);
            return;
        }

        let vw = self.dip_w();
        let vh = self.viewport_h();
        if let Some(doc) = self.state.current_doc_mut() {
            if shift {
                let max_x = (self.ui.layout.total_doc_w - vw).max(0.0);
                doc.scroll_x = (doc.scroll_x - steps * 96.0).clamp(0.0, max_x);
            } else {
                let max_y = (self.ui.layout.total_doc_h - vh).max(0.0);
                doc.scroll_y = (doc.scroll_y - steps * 105.0).clamp(0.0, max_y);
            }
        }
        self.schedule_mem_trim();
        self.request_redraw();
    }

    fn handle_key_down(&mut self, vk: u16) {
        let ctrl = is_vk_down(VK_CONTROL.0);
        let shift = is_vk_down(VK_SHIFT.0);

        if vk == VK_SPACE.0 {
            self.state.space_held = true;
        }

        // Escape cancels modal, inline page jump, search, Dynamic Island, fullscreen, or active tool
        if vk == VK_ESCAPE.0 {
            if self.state.modal != ActiveModal::None {
                self.state.modal = ActiveModal::None;
            } else if self.state.page_jump_focused {
                self.state.page_jump_focused = false;
                self.state.page_jump_replace_on_type = false;
                self.ensure_anim_timer();
            } else if self.state.search_open {
                self.execute_action(UiAction::CloseSearch);
            } else if self.state.island_ctrl_held {
                self.state.island_ctrl_held = false;
                self.ensure_anim_timer();
            } else if self.state.fullscreen {
                self.toggle_fullscreen();
            } else if self.state.tool != ToolMode::TextSelect {
                self.state.tool = ToolMode::TextSelect;
            }
            self.request_redraw();
            return;
        }

        // Dynamic Island Ctrl+Tab / Ctrl+Shift+Tab live switcher (strictly only when 2+ PDFs open):
        // Selects the next/previous tab AND immediately displays that PDF in the main viewer while
        // keeping the Dynamic Island open until Ctrl is released.
        if ctrl && vk == VK_TAB.0 && self.state.docs.len() > 1 {
            let n = self.state.docs.len();
            let base = if self.state.island_ctrl_held {
                self.state.island_selected
            } else {
                self.state.island_ctrl_held = true;
                self.state.active_doc
            };
            let next = if shift {
                (base + n - 1) % n
            } else {
                (base + 1) % n
            };
            let vw = self.dip_w();
            let vh = self.viewport_h();
            self.cancel_search();
            self.state.switch_to_doc(next, vw, vh);
            self.state.island_selected = next;
            if self.state.island_anim < 0.40 {
                self.state.island_anim = 0.40;
            }
            self.ensure_anim_timer();
            self.request_redraw();
            return;
        }

        // Modal text input controls (Backspace / Enter / Ctrl+, toggle)
        match self.state.modal {
            ActiveModal::PrintExtract => {
                if vk == VK_BACK.0 {
                    self.state.print_range_buf.pop();
                    self.request_redraw();
                } else if vk == VK_RETURN.0 {
                    self.execute_action(UiAction::ExtractRangeToPdf);
                }
                return;
            }
            ActiveModal::Settings => {
                if ctrl && vk == VK_OEM_COMMA.0 {
                    self.state.modal = ActiveModal::None;
                    self.request_redraw();
                }
                return;
            }
            ActiveModal::None => {}
        }

        // Inline sidebar page-jump textbox editing (no popup window)
        if self.state.page_jump_focused {
            if vk == VK_BACK.0 {
                if self.state.page_jump_replace_on_type || ctrl {
                    self.state.page_jump_buf.clear();
                    self.state.page_jump_replace_on_type = false;
                } else {
                    self.state.page_jump_buf.pop();
                }
                self.request_redraw();
                return;
            } else if vk == VK_RETURN.0 {
                if let Ok(num) = self.state.page_jump_buf.trim().parse::<usize>() {
                    if num >= 1 {
                        self.jump_to_page(num - 1);
                    }
                }
                self.state.page_jump_focused = false;
                self.state.page_jump_replace_on_type = false;
                self.ensure_anim_timer();
                self.request_redraw();
                return;
            } else if !ctrl && vk != VK_F11.0 {
                return;
            }
        }

        // Search input editing
        if self.state.search_open && self.state.search_focused {
            if vk == VK_BACK.0 {
                if ctrl {
                    self.state.search_query.clear();
                } else {
                    self.state.search_query.pop();
                }
                if self.state.search_query.trim().is_empty() {
                    self.cancel_search();
                    if let Some(doc) = self.state.current_doc_mut() {
                        doc.search_matches.clear();
                        doc.search_cursor = 0;
                    }
                } else {
                    self.schedule_search_debounce();
                }
                self.request_redraw();
                return;
            } else if vk == VK_RETURN.0 {
                let need_start = self.state.search_job.is_none()
                    && self
                        .state
                        .current_doc()
                        .map(|d| d.search_matches.is_empty())
                        .unwrap_or(false)
                    && !self.state.search_query.trim().is_empty();
                if need_start {
                    self.start_incremental_search();
                } else {
                    self.step_search(if shift { -1 } else { 1 });
                }
                return;
            } else if ctrl && vk == 0x56 {
                // Ctrl+V paste into search bar
                if let Some(pasted) = read_text_from_clipboard(self.hwnd) {
                    for ch in pasted.chars() {
                        if !ch.is_control() && self.state.search_query.len() < 64 {
                            self.state.search_query.push(ch);
                        }
                    }
                    self.start_incremental_search();
                }
                return;
            }
        }

        // Global shortcuts
        if vk == VK_F11.0 {
            self.toggle_fullscreen();
            return;
        }
        if ctrl {
            match vk {
                0x42 => self.execute_action(UiAction::ToggleSidebar),          // Ctrl+B Toggle Sidebar
                0x4F => self.open_file_dialog(),                               // Ctrl+O Open PDF
                0x53 => {
                    self.save_active_doc();                                    // Ctrl+S Save Annotations
                }
                0x46 => {
                    self.state.page_jump_focused = false;
                    self.state.page_jump_replace_on_type = false;
                    self.state.search_open = true;                             // Ctrl+F Search Text
                    self.state.search_focused = true;
                    self.request_redraw();
                }
                0x47 => self.execute_action(UiAction::OpenPageJump),           // Ctrl+G Inline Go to Page
                0x50 => self.execute_action(UiAction::OpenPrintModal),         // Ctrl+P Print / Extract
                0x57 => {                                                      // Ctrl+W Close PDF
                    if !self.state.docs.is_empty() {
                        let idx = self.state.active_doc;
                        self.execute_action(UiAction::CloseDoc(idx));
                    }
                }
                0x43 => {                                                      // Ctrl+C Copy Text
                    if let Some(doc) = self.state.current_doc() {
                        if let Some(sel) = &doc.selection {
                            if !sel.text.is_empty() {
                                copy_text_to_clipboard(self.hwnd, &sel.text);
                                self.state.set_toast("Copied text to clipboard");
                                self.ensure_anim_timer();
                                self.request_redraw();
                            }
                        }
                    }
                }
                v if v == VK_OEM_PLUS.0 || v == VK_ADD.0 => self.adjust_zoom_center(1.18),
                v if v == VK_OEM_MINUS.0 || v == VK_SUBTRACT.0 => self.adjust_zoom_center(1.0 / 1.18),
                v if v == 0x30 || v == VK_NUMPAD0.0 => {                       // Ctrl+0 / Numpad 0 Fit Width
                    let vw = self.dip_w();
                    let vh = self.viewport_h();
                    if let Some(doc) = self.state.current_doc_mut() {
                        let anchor = doc.capture_anchor(vw, vh);
                        doc.fit_mode = FitMode::FitWidth;
                        doc.restore_anchor(anchor, vw, vh);
                    }
                    self.schedule_mem_trim();
                    self.request_redraw();
                }
                v if v == VK_OEM_COMMA.0 => self.execute_action(UiAction::OpenSettings), // Ctrl+, Settings
                _ => {}
            }
            return;
        }

        // Single-key tool, view, and navigation shortcuts (when not typing in search or inline page box)
        if !self.state.search_focused && !self.state.page_jump_focused && !self.state.docs.is_empty() {
            let vw = self.dip_w();
            let vh = self.viewport_h();
            let cur = self
                .state
                .current_doc()
                .map(|d| d.current_page_index(vw, vh))
                .unwrap_or(0);
            let total = self.state.current_doc().map(|d| d.page_count()).unwrap_or(1);

            match vk {
                v if v == VK_NEXT.0 || v == VK_RIGHT.0 => {
                    self.jump_to_page((cur + 1).min(total.saturating_sub(1)));
                }
                v if v == VK_PRIOR.0 || v == VK_LEFT.0 => {
                    self.jump_to_page(cur.saturating_sub(1));
                }
                v if v == VK_HOME.0 => self.jump_to_page(0),
                v if v == VK_END.0 => self.jump_to_page(total.saturating_sub(1)),
                v if v == VK_DOWN.0 => self.handle_mouse_wheel(-120, false, false),
                v if v == VK_UP.0 => self.handle_mouse_wheel(120, false, false),
                0x54 => self.execute_action(UiAction::ToggleThumbs),                     // T: Thumbnails
                0x56 => self.execute_action(UiAction::SetTool(ToolMode::TextSelect)),    // V: Text Select
                0x48 => {                                                                // H / Shift+H: Highlighters
                    if shift {
                        self.execute_action(UiAction::SetTool(ToolMode::FreehandHighlight));
                    } else {
                        self.execute_action(UiAction::SetTool(ToolMode::TextHighlight));
                    }
                }
                0x50 => self.execute_action(UiAction::SetTool(ToolMode::Pen)),           // P: Pen Draw
                0x45 => self.execute_action(UiAction::SetTool(ToolMode::Eraser)),        // E: Eraser
                0x46 => self.execute_action(UiAction::CycleFitMode),                     // F: Cycle Fit Mode
                0x44 => self.execute_action(UiAction::ToggleViewMode),                   // D: 1/2-Page View
                0x52 => self.execute_action(UiAction::RotatePage),                       // R: Rotate 90°
                _ => {}
            }
        }
    }

    fn handle_key_up(&mut self, vk: u16) {
        if vk == VK_SPACE.0 {
            self.state.space_held = false;
        }
        // When user releases Ctrl after Ctrl+Tab switching, collapse Dynamic Island leaving the selected PDF open
        if vk == VK_CONTROL.0 && self.state.island_ctrl_held {
            let target = self.state.island_selected;
            self.state.island_ctrl_held = false;
            if target != self.state.active_doc {
                let vw = self.dip_w();
                let vh = self.viewport_h();
                self.state.switch_to_doc(target, vw, vh);
            }
            self.ensure_anim_timer();
            self.schedule_mem_trim();
            self.request_redraw();
        }
    }

    fn handle_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        match self.state.modal {
            ActiveModal::PrintExtract => {
                if (ch.is_ascii_digit() || matches!(ch, '-' | ',' | ' '))
                    && self.state.print_range_buf.len() < 48
                {
                    self.state.print_range_buf.push(ch);
                    self.request_redraw();
                }
            }
            ActiveModal::None if self.state.page_jump_focused => {
                if ch.is_ascii_digit() {
                    if self.state.page_jump_replace_on_type {
                        self.state.page_jump_buf.clear();
                        self.state.page_jump_replace_on_type = false;
                    }
                    if self.state.page_jump_buf.len() < 7 {
                        self.state.page_jump_buf.push(ch);
                        self.request_redraw();
                    }
                }
            }
            ActiveModal::None if self.state.search_open && self.state.search_focused => {
                if self.state.search_query.len() < 64 {
                    self.state.search_query.push(ch);
                    self.schedule_search_debounce();
                    self.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn hit_test_nc(&self, screen_x: i32, screen_y: i32) -> LRESULT {
        if self.state.fullscreen {
            return LRESULT(HTCLIENT as isize);
        }
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let s = self.scale();
        let x = (pt.x as f32) / s;
        let y = (pt.y as f32) / s;
        let w = self.dip_w();
        let h = self.dip_h();
        let maximized = unsafe { IsZoomed(self.hwnd).as_bool() };

        // Keep the PDF name area in the titlebar (full height 0..TITLEBAR_H) as HTCLIENT when 2+
        // PDFs are open so hovering the top or bottom of the PDF name never hits HTTOP/HTCAPTION
        // or triggers WM_MOUSELEAVE flicker.
        if self.state.docs.len() > 1
            && self.state.modal == ActiveModal::None
            && rect_contains(self.ui.layout.title_hit_rect, x, y)
        {
            return LRESULT(HTCLIENT as isize);
        }

        // Full window resize handles on all 8 edges when not maximized
        if !maximized {
            let border = 6.0;
            let left = x < border;
            let right = x >= w - border;
            let top = y < border;
            let bottom = y >= h - border;
            if top && left {
                return LRESULT(HTTOPLEFT as isize);
            }
            if top && right {
                return LRESULT(HTTOPRIGHT as isize);
            }
            if bottom && left {
                return LRESULT(HTBOTTOMLEFT as isize);
            }
            if bottom && right {
                return LRESULT(HTBOTTOMRIGHT as isize);
            }
            if left {
                return LRESULT(HTLEFT as isize);
            }
            if right {
                return LRESULT(HTRIGHT as isize);
            }
            if top {
                return LRESULT(HTTOP as isize);
            }
            if bottom {
                return LRESULT(HTBOTTOM as isize);
            }
        }

        // Custom minimal titlebar hit-testing
        if y >= 0.0 && y < TITLEBAR_H {
            // Windows 11 Snap Layouts flyout works automatically when Maximize button reports HTMAXBUTTON
            let max_left = w - WIN_BTN_W * 2.0;
            let max_right = w - WIN_BTN_W;
            if x >= max_left && x < max_right && self.state.modal == ActiveModal::None {
                return LRESULT(HTMAXBUTTON as isize);
            }
            // Minimize and Close buttons handled as client clicks
            if x >= w - WIN_BTN_W * 3.0 {
                return LRESULT(HTCLIENT as isize);
            }
            // Keep centered PDF name interactive when 2+ PDFs open so Dynamic Island hover triggers cleanly
            if self.state.docs.len() > 1 && rect_contains(self.ui.layout.title_hit_rect, x, y) {
                return LRESULT(HTCLIENT as isize);
            }
            if self.state.modal == ActiveModal::None {
                return LRESULT(HTCAPTION as isize);
            }
        }

        LRESULT(HTCLIENT as isize)
    }

    fn update_cursor(&self) {
        let cursor_id = if self.state.is_panning || self.state.space_held {
            IDC_HAND
        } else if let Some(act) = self.ui.layout.hit_test_action(self.state.cursor_x, self.state.cursor_y) {
            if act == UiAction::FocusSearch || act == UiAction::OpenPageJump {
                IDC_IBEAM
            } else {
                IDC_HAND
            }
        } else if self.ui.layout.is_over_chrome(&self.state, self.state.cursor_x, self.state.cursor_y)
        {
            IDC_ARROW
        } else if self
            .ui
            .layout
            .hit_test_page(&self.state, self.state.cursor_x, self.state.cursor_y)
            .is_some()
        {
            match self.state.tool {
                ToolMode::TextSelect | ToolMode::TextHighlight => IDC_IBEAM,
                ToolMode::FreehandHighlight | ToolMode::Pen | ToolMode::Eraser => IDC_CROSS,
            }
        } else {
            IDC_ARROW
        };

        unsafe {
            if let Ok(cur) = LoadCursorW(None, cursor_id) {
                SetCursor(Some(cur));
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowApp;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),

        WM_NCCALCSIZE => {
            if wparam.0 != 0 && !app.state.fullscreen {
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                if IsZoomed(hwnd).as_bool() {
                    // Trim hidden resize border when maximized so content aligns flush to screen edge
                    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(mon, &mut mi).as_bool() {
                        params.rgrc[0] = mi.rcWork;
                    }
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_NCHITTEST => {
            let sx = (lparam.0 & 0xFFFF) as i16 as i32;
            let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            app.hit_test_nc(sx, sy)
        }

        WM_NCMOUSEMOVE => {
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let s = app.scale();
            let x = (pt.x as f32) / s;
            let y = (pt.y as f32) / s;
            app.state.cursor_x = x;
            app.state.cursor_y = y;
            app.update_sidebar_hover(x, y);
            app.update_island_hover(x, y);
            let act = app.ui.layout.hit_test_action(x, y);
            if act != app.last_hover_action {
                app.last_hover_action = act;
                app.request_redraw();
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_NCLBUTTONDOWN => {
            if wparam.0 as u32 == HTMAXBUTTON {
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_NCLBUTTONUP => {
            if wparam.0 as u32 == HTMAXBUTTON {
                app.toggle_maximize();
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                app.update_cursor();
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_SIZE => {
            // SIZE_MINIMIZED == 1: ignore minimized 0x0 client size so scroll/page position is untouched
            let raw_w = (lparam.0 & 0xFFFF) as u32;
            let raw_h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if wparam.0 == 1 || raw_w == 0 || raw_h == 0 {
                return LRESULT(0);
            }
            let anchors = app.state.capture_all_anchors(app.dip_w(), app.viewport_h());
            app.phys_w = raw_w;
            app.phys_h = raw_h;
            app.ui.resize(app.phys_w, app.phys_h, app.dpi);
            let new_vw = app.dip_w();
            let new_vh = app.viewport_h();
            app.state.restore_all_anchors(&anchors, new_vw, new_vh);
            app.schedule_mem_trim();
            app.request_redraw();
            LRESULT(0)
        }

        WM_DPICHANGED => {
            let anchors = app.state.capture_all_anchors(app.dip_w(), app.viewport_h());
            app.dpi = ((wparam.0 & 0xFFFF) as u32).max(96) as f32;
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOOWNERZORDER,
            );
            app.ui.resize(app.phys_w, app.phys_h, app.dpi);
            let new_vw = app.dip_w();
            let new_vh = app.viewport_h();
            app.state.restore_all_anchors(&anchors, new_vw, new_vh);
            app.schedule_mem_trim();
            app.request_redraw();
            LRESULT(0)
        }

        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let maximized = IsZoomed(hwnd).as_bool();
            let reclaimed = app
                .ui
                .render(hwnd, &mut app.state, app.phys_w, app.phys_h, app.dpi, maximized);
            let _ = EndPaint(hwnd, &ps);
            if reclaimed {
                app.schedule_mem_trim();
            }
            LRESULT(0)
        }

        WM_TIMER => {
            match wparam.0 {
                ANIM_TIMER_ID => {
                    let now = Instant::now();
                    let dt = now.duration_since(app.state.last_frame_time).as_secs_f32();
                    app.state.last_frame_time = now;
                    let still_animating = app.state.step_animations(dt);
                    if !still_animating {
                        app.stop_anim_timer();
                    }
                    app.request_redraw();
                }
                SEARCH_DEBOUNCE_TIMER_ID => {
                    let _ = KillTimer(Some(hwnd), SEARCH_DEBOUNCE_TIMER_ID);
                    app.start_incremental_search();
                }
                SEARCH_STEP_TIMER_ID => {
                    app.step_incremental_search();
                }
                ZOOM_SETTLE_TIMER_ID => {
                    let _ = KillTimer(Some(hwnd), ZOOM_SETTLE_TIMER_ID);
                    app.state.zoom_settling = false;
                    app.request_redraw();
                    app.schedule_mem_trim();
                }
                MEM_TRIM_TIMER_ID => {
                    let _ = KillTimer(Some(hwnd), MEM_TRIM_TIMER_ID);
                    if !app.state.is_searching() && !app.state.zoom_settling {
                        app.ui.release_scratch_buffer();
                    }
                    compact_process_heap();
                }
                _ => {}
            }
            LRESULT(0)
        }

        WM_MOUSEMOVE => {
            let (x, y) = app.to_dip(lparam);
            app.handle_mouse_move(x, y);
            LRESULT(0)
        }

        WM_MOUSELEAVE => {
            app.tracking_mouse = false;
            app.last_hover_action = None;
            app.last_over_chrome = false;
            app.state.mouse_in_edge_zone = false;
            app.state.sidebar_hover_expanded = false;
            app.state.sidebar_hover_suppress_until_leave = false;

            let mut pt = POINT::default();
            let still_on_island = GetCursorPos(&mut pt).is_ok()
                && ScreenToClient(hwnd, &mut pt).as_bool()
                && {
                    let s = app.scale();
                    let cx = (pt.x as f32) / s;
                    let cy = (pt.y as f32) / s;
                    app.state.docs.len() > 1
                        && !app.state.fullscreen
                        && app.state.modal == ActiveModal::None
                        && (rect_contains(app.ui.layout.title_hit_rect, cx, cy)
                            || ((app.state.island_open || app.state.island_anim > 0.01)
                                && rect_contains(
                                    ui::dynamic_island_target_rect(
                                        app.state.docs.len(),
                                        app.dip_w(),
                                        TITLEBAR_H,
                                    ),
                                    cx,
                                    cy,
                                )))
                };
            if !still_on_island {
                app.state.island_hover_title = false;
                app.state.island_hover_panel = false;
            }
            app.ensure_anim_timer();
            app.request_redraw();
            LRESULT(0)
        }

        WM_KILLFOCUS => {
            app.state.space_held = false;
            if app.state.island_ctrl_held {
                app.state.island_ctrl_held = false;
                app.ensure_anim_timer();
                app.request_redraw();
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_LBUTTONDOWN => {
            let (x, y) = app.to_dip(lparam);
            app.handle_lbutton_down(x, y);
            LRESULT(0)
        }

        WM_LBUTTONUP => {
            app.handle_lbutton_up();
            LRESULT(0)
        }

        WM_LBUTTONDBLCLK => {
            let (x, y) = app.to_dip(lparam);
            if !app.state.fullscreen && y < TITLEBAR_H && x < app.dip_w() - WIN_BTN_W * 3.0 {
                app.toggle_maximize();
            }
            LRESULT(0)
        }

        WM_MBUTTONDOWN => {
            let (x, y) = app.to_dip(lparam);
            // Middle-click a Dynamic Island card to close that PDF quickly
            if app.state.island_anim > 0.2 {
                if let Some(UiAction::SwitchDoc(idx)) = app.ui.layout.hit_test_action(x, y) {
                    app.execute_action(UiAction::CloseDoc(idx));
                    return LRESULT(0);
                }
            }
            app.state.is_panning = true;
            app.state.pan_last_x = x;
            app.state.pan_last_y = y;
            SetCapture(hwnd);
            LRESULT(0)
        }

        WM_MBUTTONUP => {
            let _ = ReleaseCapture();
            app.state.is_panning = false;
            LRESULT(0)
        }

        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let ctrl = is_vk_down(VK_CONTROL.0);
            let shift = is_vk_down(VK_SHIFT.0);
            app.handle_mouse_wheel(delta, ctrl, shift);
            LRESULT(0)
        }

        WM_MOUSEHWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            app.handle_mouse_wheel(-delta, false, true);
            LRESULT(0)
        }

        WM_KEYDOWN => {
            app.handle_key_down((wparam.0 & 0xFFFF) as u16);
            LRESULT(0)
        }

        WM_KEYUP => {
            app.handle_key_up((wparam.0 & 0xFFFF) as u16);
            LRESULT(0)
        }

        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                app.handle_char(ch);
            }
            LRESULT(0)
        }

        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut c_void);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; (len as usize) + 1];
                    DragQueryFileW(hdrop, i, Some(&mut buf));
                    let path_str = String::from_utf16_lossy(&buf[..len as usize]);
                    let path = PathBuf::from(path_str);
                    if path
                        .extension()
                        .map(|e| e.eq_ignore_ascii_case("pdf"))
                        .unwrap_or(false)
                    {
                        app.open_path(&path);
                    }
                }
            }
            DragFinish(hdrop);
            LRESULT(0)
        }

        WM_COPYDATA => {
            let cds = &*(lparam.0 as *const COPYDATASTRUCT);
            if cds.dwData == COPYDATA_OPEN_FILE && !cds.lpData.is_null() && cds.cbData >= 2 {
                let u16_len = (cds.cbData as usize) / 2;
                let slice = std::slice::from_raw_parts(cds.lpData as *const u16, u16_len);
                let trimmed = match slice.iter().position(|&c| c == 0) {
                    Some(end) => &slice[..end],
                    None => slice,
                };
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let path = PathBuf::from(std::ffi::OsString::from_wide(trimmed));
                if path.exists() {
                    app.open_path(&path);
                }
                let _ = SetForegroundWindow(hwnd);
                return LRESULT(1);
            }
            LRESULT(0)
        }

        WM_CLOSE => {
            // Prompt to save any document with unsaved embedded annotations before exit
            for i in 0..app.state.docs.len() {
                if !app.confirm_close_doc(i) {
                    return LRESULT(0);
                }
            }
            let vw = app.dip_w();
            let vh = app.viewport_h();
            app.cancel_search();
            let _ = KillTimer(Some(hwnd), MEM_TRIM_TIMER_ID);
            let _ = KillTimer(Some(hwnd), ZOOM_SETTLE_TIMER_ID);
            app.state.flush_all_positions(vw, vh);
            app.stop_anim_timer();
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn is_vk_down(vk: u16) -> bool {
    unsafe { (GetKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn show_error_box(hwnd: HWND, msg: &str) {
    let m = to_wide_null(msg);
    let c = to_wide_null("PDF");
    unsafe {
        MessageBoxW(Some(hwnd), PCWSTR(m.as_ptr()), PCWSTR(c.as_ptr()), MB_OK | MB_ICONERROR);
    }
}

fn copy_text_to_clipboard(hwnd: HWND, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * 2;
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) {
            let dst = GlobalLock(hmem) as *mut u16;
            if !dst.is_null() {
                ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                let _ = GlobalUnlock(hmem);
                let _ = SetClipboardData(
                    CF_UNICODETEXT_FMT,
                    Some(windows::Win32::Foundation::HANDLE(hmem.0)),
                );
            }
        }
        let _ = CloseClipboard();
    }
}

fn read_text_from_clipboard(hwnd: HWND) -> Option<String> {
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return None;
        }
        let result = if let Ok(handle) = GetClipboardData(CF_UNICODETEXT_FMT) {
            let hmem = HGLOBAL(handle.0);
            let ptr_u16 = GlobalLock(hmem) as *const u16;
            if !ptr_u16.is_null() {
                let mut len = 0usize;
                while len < 256 && *ptr_u16.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr_u16, len);
                let s = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(hmem);
                Some(s)
            } else {
                None
            }
        } else {
            None
        };
        let _ = CloseClipboard();
        result
    }
}

fn show_open_pdf_dialog(hwnd: HWND) -> Option<PathBuf> {
    let mut file_buf = vec![0u16; 1024];
    let filter: Vec<u16> = "PDF Documents (*.pdf)\0*.pdf\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = hwnd;
        ofn.lpstrFilter = PCWSTR(filter.as_ptr());
        ofn.lpstrFile = PWSTR(file_buf.as_mut_ptr());
        ofn.nMaxFile = file_buf.len() as u32;
        ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST;
        if GetOpenFileNameW(&mut ofn).as_bool() {
            let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
            if end > 0 {
                return Some(PathBuf::from(std::ffi::OsString::from_wide(&file_buf[..end])));
            }
        }
    }
    None
}

fn show_save_pdf_dialog(hwnd: HWND, default_name: &str) -> Option<PathBuf> {
    let mut file_buf = vec![0u16; 1024];
    let def_w: Vec<u16> = default_name.encode_utf16().collect();
    let copy_len = def_w.len().min(file_buf.len() - 1);
    file_buf[..copy_len].copy_from_slice(&def_w[..copy_len]);

    let filter: Vec<u16> = "PDF Document (*.pdf)\0*.pdf\0\0".encode_utf16().collect();
    let def_ext = to_wide_null("pdf");

    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = hwnd;
        ofn.lpstrFilter = PCWSTR(filter.as_ptr());
        ofn.lpstrFile = PWSTR(file_buf.as_mut_ptr());
        ofn.nMaxFile = file_buf.len() as u32;
        ofn.lpstrDefExt = PCWSTR(def_ext.as_ptr());
        ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST;
        if GetSaveFileNameW(&mut ofn).as_bool() {
            let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
            if end > 0 {
                return Some(PathBuf::from(std::ffi::OsString::from_wide(&file_buf[..end])));
            }
        }
    }
    None
}

/// Parses human-friendly page ranges like `"1-5, 8, 12-15"` (or empty = all pages) into 0-based indices.
fn parse_page_range_indices(spec: &str, total: usize) -> Vec<usize> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return (0..total).collect();
    }
    let mut out = Vec::new();
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some((a_str, b_str)) = token.split_once('-') {
            let Ok(a) = a_str.trim().parse::<usize>() else { continue };
            let Ok(b) = b_str.trim().parse::<usize>() else { continue };
            if a == 0 || b == 0 {
                continue;
            }
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            for p in lo..=hi.min(total) {
                out.push(p - 1);
            }
        } else if let Ok(p) = token.parse::<usize>() {
            if p >= 1 && p <= total {
                out.push(p - 1);
            }
        }
    }
    out
}

/// Forwards CLI PDF file arguments to an already-running `PDF.exe` window (single-instance Dynamic Island).
fn forward_to_existing_instance(args: &[PathBuf]) -> bool {
    unsafe {
        let Ok(existing) = FindWindowW(WINDOW_CLASS, PCWSTR::null()) else {
            return false;
        };
        if existing.0.is_null() {
            return false;
        }
        for path in args {
            let wide = to_wide_null(&path.to_string_lossy());
            let cds = COPYDATASTRUCT {
                dwData: COPYDATA_OPEN_FILE,
                cbData: (wide.len() * 2) as u32,
                lpData: wide.as_ptr() as *mut c_void,
            };
            SendMessageW(
                existing,
                WM_COPYDATA,
                Some(WPARAM(0)),
                Some(LPARAM(&cds as *const _ as isize)),
            );
        }
        if IsIconic(existing).as_bool() {
            let _ = ShowWindow(existing, SW_RESTORE);
        }
        let _ = SetForegroundWindow(existing);
        true
    }
}

fn main() {
    let cli_paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .collect();

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        // Single-instance check: open new files into the existing window for Dynamic Island switching
        let _mutex = CreateMutexW(None, false, MUTEX_NAME);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if forward_to_existing_instance(&cli_paths) {
                CoUninitialize();
                return;
            }
        }

        let api = match PdfiumApi::load() {
            Ok(a) => a,
            Err(e) => {
                show_error_box(HWND::default(), &format!("Failed to load PDF engine:\n{}", e));
                CoUninitialize();
                return;
            }
        };

        let ui = match UiRenderer::new() {
            Ok(u) => u,
            Err(e) => {
                show_error_box(HWND::default(), &format!("Failed to initialize Direct2D:\n{}", e));
                CoUninitialize();
                return;
            }
        };

        let hinstance: HINSTANCE = GetModuleHandleW(None)
            .map(|m| m.into())
            .unwrap_or_default();
        let app_icon = LoadIconW(Some(hinstance), PCWSTR(1 as *const u16)).unwrap_or_default();
        let arrow_cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            hIcon: app_icon,
            hIconSm: app_icon,
            hCursor: arrow_cursor,
            lpszClassName: WINDOW_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let hwnd = match CreateWindowExW(
            Default::default(),
            WINDOW_CLASS,
            w!("PDF"),
            WS_OVERLAPPEDWINDOW | WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1180,
            820,
            None,
            None,
            Some(hinstance),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                show_error_box(HWND::default(), &format!("Failed to create window: {}", e));
                CoUninitialize();
                return;
            }
        };

        let state = AppState::new(api);
        let app = Box::new(WindowApp::new(hwnd, state, ui));
        app.apply_dwm_styling();

        let app_ptr = Box::into_raw(app);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize);

        // Force WM_NCCALCSIZE to take effect before initial paint
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
        );
        DragAcceptFiles(hwnd, true);

        for path in &cli_paths {
            (*app_ptr).open_path(path);
        }

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        (*app_ptr).schedule_mem_trim();

        // Pure event-driven Win32 loop: sleeps at 0% CPU & 0% GPU when idle
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Clean shutdown & resource drop
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(app_ptr));
        CoUninitialize();
    }
}
