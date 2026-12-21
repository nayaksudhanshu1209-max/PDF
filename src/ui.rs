use std::ffi::c_void;
use std::time::Instant;

use windows::core::{w, Error};
use windows_numerics::Vector2;
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use crate::pdfium::{rotate_norm_rect, NormRect};
use crate::registry;
use crate::state::{
    ActiveModal, AppState, CacheKey, FitMode, PagePlacement, SidebarSide, ToolMode, ViewMode,
};
use crate::theme::{
    apply_pdf_color_mode, Color, PdfColorMode, ThemePalette, ThemePreset, HIGHLIGHT_COLORS,
    PEN_COLORS,
};

pub const TITLEBAR_H: f32 = 38.0;
pub const WIN_BTN_W: f32 = 46.0;
pub const SIDEBAR_W: f32 = 48.0;
pub const THUMB_DRAWER_W: f32 = 212.0;
pub const THUMB_ITEM_H: f32 = 176.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    // Title bar window controls
    WinMinimize,
    WinMaximize,
    WinClose,

    // Empty state / file
    OpenFile,
    SaveFile,

    // Sidebar controls
    ToggleSidebar,
    ToggleThumbs,
    SetTool(ToolMode),
    SelectHighlightColor(usize),
    SelectPenColor(usize),
    ZoomIn,
    ZoomOut,
    CycleFitMode,
    OpenPageJump,
    ToggleViewMode,
    RotatePage,
    ToggleSearch,
    OpenPrintModal,
    ToggleFullscreen,
    OpenSettings,

    // Thumbnail item click
    JumpToPage(usize),

    // Dynamic Island switcher
    SwitchDoc(usize),
    CloseDoc(usize),

    // Search bar
    FocusSearch,
    SearchPrev,
    SearchNext,
    CloseSearch,

    // Modals
    CloseModal,
    SetTheme(ThemePreset),
    SetPdfColorMode(PdfColorMode),
    SetSidebarSide(SidebarSide),
    ToggleAutoHide,
    RegisterDefaultApp,
    UnregisterDefaultApp,

    // Print / Extract modal
    PrintRangeAll,
    PrintRangeCurrent,
    ExtractRangeToPdf,
    PrintToPhysicalPrinter,

}

#[derive(Debug, Clone)]
pub struct HitRegion {
    pub rect: D2D_RECT_F,
    pub action: UiAction,
}

/// Snapshot of layout geometry computed on the most recent frame for instant mouse hit-testing.
#[derive(Default)]
pub struct FrameLayout {
    pub win_w: f32,
    pub win_h: f32,
    pub top_offset: f32,
    pub title_hit_rect: D2D_RECT_F,
    pub island_panel_rect: D2D_RECT_F,
    pub thumb_drawer_rect: D2D_RECT_F,
    pub sidebar_rect: D2D_RECT_F,
    pub swatch_pill_rect: D2D_RECT_F,
    pub search_bar_rect: D2D_RECT_F,
    pub modal_rect: D2D_RECT_F,
    pub visible_pages: Vec<PagePlacement>,
    pub total_doc_h: f32,
    pub total_doc_w: f32,
    pub hit_regions: Vec<HitRegion>,
    pub hovered_tooltip: Option<(D2D_RECT_F, &'static str)>,
}

impl FrameLayout {
    pub fn hit_test_action(&self, x: f32, y: f32) -> Option<UiAction> {
        // Iterate in reverse so topmost drawn elements (modals, island, popovers) win
        for region in self.hit_regions.iter().rev() {
            if rect_contains(region.rect, x, y) {
                return Some(region.action);
            }
        }
        None
    }

    pub fn is_over_chrome(&self, state: &AppState, x: f32, y: f32) -> bool {
        if state.modal != ActiveModal::None {
            return true;
        }
        if !state.fullscreen && y < TITLEBAR_H {
            return true;
        }
        if state.island_anim > 0.05 && rect_contains(self.island_panel_rect, x, y) {
            return true;
        }
        if state.thumbs_anim > 0.05 && rect_contains(self.thumb_drawer_rect, x, y) {
            return true;
        }
        if state.search_open && rect_contains(self.search_bar_rect, x, y) {
            return true;
        }
        if rect_contains(self.sidebar_rect, x, y) || rect_contains(self.swatch_pill_rect, x, y) {
            return true;
        }
        self.hit_test_action(x, y).is_some()
    }

    /// Maps a window DIP coordinate `(x, y)` to `(page_index, screen_norm_x, screen_norm_y)`.
    pub fn hit_test_page(&self, state: &AppState, x: f32, y: f32) -> Option<(usize, f32, f32)> {
        let doc = state.current_doc()?;
        let canvas_y = y - self.top_offset + doc.scroll_y;
        let canvas_x = x + doc.scroll_x;
        for p in &self.visible_pages {
            if canvas_x >= p.x && canvas_x <= p.x + p.w && canvas_y >= p.y && canvas_y <= p.y + p.h {
                let nx = ((canvas_x - p.x) / p.w.max(1.0)).clamp(0.0, 1.0);
                let ny = ((canvas_y - p.y) / p.h.max(1.0)).clamp(0.0, 1.0);
                return Some((p.page_index, nx, ny));
            }
        }
        None
    }
}

#[inline]
pub fn rect_contains(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

#[inline]
pub fn mk_rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

/// Estimates pixel width of Segoe UI 13pt SemiBold text so the title pill hugs the PDF name.
fn estimate_title_text_width(text: &str) -> f32 {
    let mut w = 0.0f32;
    for ch in text.chars() {
        w += match ch {
            ' ' => 4.0,
            'i' | 'l' | 'I' | 'j' | 't' | 'f' | 'r' | '1' | '.' | ',' | ':' | ';' | '!' | '|'
            | '\'' | '-' => 4.4,
            'm' | 'w' | 'M' | 'W' | 'G' | 'O' | 'Q' | '@' | '%' => 10.6,
            'A'..='Z' => 8.6,
            c if c.is_ascii() => 7.1,
            _ => 8.2,
        };
    }
    w
}

/// Computes the exact full-size bounding rect and per-card width of the Dynamic Island tab switcher
/// strictly for `doc_count` tabs (2 tabs -> area of 2 tabs, more tabs -> wider, no fixed width).
/// Docked flush to `top_offset` (bottom of title bar) with zero gap.
pub fn dynamic_island_metrics(doc_count: usize, win_w: f32, top_offset: f32) -> (D2D_RECT_F, f32) {
    if doc_count <= 1 {
        return (mk_rect(0.0, 0.0, 0.0, 0.0), 148.0);
    }
    let base_card_w = 148.0f32;
    let card_h = 182.0f32;
    let gap = 12.0f32;
    let pad = 14.0f32;
    let max_panel_w = (win_w - 48.0).max(200.0);
    let avail_cards_w = (max_panel_w - pad * 2.0 - ((doc_count - 1) as f32) * gap).max(80.0);
    let eff_card_w = (avail_cards_w / (doc_count as f32)).clamp(84.0, base_card_w);
    let panel_w = ((doc_count as f32) * eff_card_w + ((doc_count - 1) as f32) * gap + pad * 2.0)
        .min(max_panel_w);
    let panel_h = card_h + pad * 2.0;
    let panel_x = (win_w - panel_w) * 0.5;
    let panel_y = top_offset;
    (
        mk_rect(panel_x, panel_y, panel_x + panel_w, panel_y + panel_h),
        eff_card_w,
    )
}

pub fn dynamic_island_target_rect(doc_count: usize, win_w: f32, top_offset: f32) -> D2D_RECT_F {
    dynamic_island_metrics(doc_count, win_w, top_offset).0
}

/// Returns the collapsed sidebar pill rect for consistent hover hit-testing and drawing.
pub fn sidebar_pill_rect(side: SidebarSide, win_w: f32, top_offset: f32) -> D2D_RECT_F {
    let margin = 14.0;
    let pill_size = 38.0;
    let top_y = top_offset + 14.0;
    let px = match side {
        SidebarSide::Left => margin,
        SidebarSide::Right => win_w - margin - pill_size,
    };
    mk_rect(px, top_y, px + pill_size, top_y + pill_size)
}

/// Computes `(btn_h, gap, jp_h, sep_h, full_h)` for the expanded floating sidebar.
fn sidebar_layout_metrics(win_h: f32, top_offset: f32, has_doc: bool) -> (f32, f32, f32, f32, f32) {
    let avail_h = (win_h - top_offset - 28.0).max(160.0);
    let pad_y = 6.0;
    if has_doc {
        let g = if avail_h < 570.0 { 1.0 } else { 2.0 };
        let jp = if avail_h < 570.0 { 28.0 } else { 32.0 };
        let sp = if avail_h < 570.0 { 4.0 } else { 6.0 };
        let fixed = pad_y * 2.0 + 18.0 * g + jp + 3.0 * sp;
        let bh = ((avail_h - fixed) / 18.0).clamp(18.0, 27.0);
        let total = (fixed + 18.0 * bh).min(avail_h);
        (bh, g, jp, sp, total)
    } else {
        let bh = 30.0;
        let g = 3.0;
        let sp = 7.0;
        let total = pad_y * 2.0 + 3.0 * bh + 2.0 * g + sp;
        (bh, g, 0.0, sp, total)
    }
}

/// Returns the full target bounding rect of the expanded floating sidebar.
pub fn sidebar_expanded_rect(
    side: SidebarSide,
    win_w: f32,
    win_h: f32,
    top_offset: f32,
    has_doc: bool,
) -> D2D_RECT_F {
    let margin = 14.0;
    let base_x = match side {
        SidebarSide::Left => margin,
        SidebarSide::Right => win_w - margin - SIDEBAR_W,
    };
    let top_y = top_offset + 14.0;
    let (_, _, _, _, full_h) = sidebar_layout_metrics(win_h, top_offset, has_doc);
    mk_rect(base_x, top_y, base_x + SIDEBAR_W, top_y + full_h)
}

/// Returns true if `(x, y)` lies inside the hover-expanded sidebar or its color-swatch bridge.
#[allow(clippy::too_many_arguments)]
pub fn sidebar_hover_zone_contains(
    side: SidebarSide,
    win_w: f32,
    win_h: f32,
    top_offset: f32,
    has_doc: bool,
    swatch_rect: D2D_RECT_F,
    x: f32,
    y: f32,
) -> bool {
    let sb = sidebar_expanded_rect(side, win_w, win_h, top_offset, has_doc);
    let pad = 4.0;
    if rect_contains(
        mk_rect(sb.left - pad, sb.top - pad, sb.right + pad, sb.bottom + pad),
        x,
        y,
    ) {
        return true;
    }
    if swatch_rect.right > swatch_rect.left && swatch_rect.bottom > swatch_rect.top {
        let bridge = mk_rect(
            sb.left.min(swatch_rect.left) - 4.0,
            swatch_rect.top - 6.0,
            sb.right.max(swatch_rect.right) + 4.0,
            swatch_rect.bottom + 6.0,
        );
        if rect_contains(bridge, x, y) {
            return true;
        }
    }
    false
}

pub struct UiRenderer {
    d2d_factory: ID2D1Factory,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    round_stroke: ID2D1StrokeStyle,

    fmt_title: IDWriteTextFormat,
    fmt_body: IDWriteTextFormat,
    fmt_body_center: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_small_center: IDWriteTextFormat,
    fmt_small_right: IDWriteTextFormat,
    fmt_heading: IDWriteTextFormat,

    scratch_bgra: Vec<u8>,
    pub layout: FrameLayout,
}

impl UiRenderer {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let d2d_factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| format!("D2D1CreateFactory failed: {}", e))?;

            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory failed: {}", e))?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let round_stroke = d2d_factory
                .CreateStrokeStyle(&stroke_props, None)
                .map_err(|e| format!("CreateStrokeStyle failed: {}", e))?;

            let make_fmt = |font: windows::core::PCWSTR,
                            size: f32,
                            weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
                            halign: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
                            valign: windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT|
             -> Result<IDWriteTextFormat, String> {
                let fmt = dwrite_factory
                    .CreateTextFormat(
                        font,
                        None,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("en-us"),
                    )
                    .map_err(|e| format!("CreateTextFormat failed: {}", e))?;
                let _ = fmt.SetTextAlignment(halign);
                let _ = fmt.SetParagraphAlignment(valign);
                let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                if let Ok(sign) = dwrite_factory.CreateEllipsisTrimmingSign(&fmt) {
                    let trim = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    let _ = fmt.SetTrimming(&trim, &sign);
                }
                Ok(fmt)
            };

            let fmt_title = make_fmt(
                w!("Segoe UI"),
                13.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_body = make_fmt(
                w!("Segoe UI"),
                13.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_body_center = make_fmt(
                w!("Segoe UI"),
                13.0,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_small = make_fmt(
                w!("Segoe UI"),
                11.5,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_small_center = make_fmt(
                w!("Segoe UI"),
                11.0,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_small_right = make_fmt(
                w!("Segoe UI"),
                11.5,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            )?;
            let fmt_heading = make_fmt(
                w!("Segoe UI"),
                16.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            )?;

            Ok(Self {
                d2d_factory,
                rt: None,
                brush: None,
                round_stroke,
                fmt_title,
                fmt_body,
                fmt_body_center,
                fmt_small,
                fmt_small_center,
                fmt_small_right,
                fmt_heading,
                scratch_bgra: Vec::new(),
                layout: FrameLayout::default(),
            })
        }
    }

    pub fn ensure_render_target(
        &mut self,
        hwnd: HWND,
        phys_w: u32,
        phys_h: u32,
        dpi: f32,
    ) -> Result<(), String> {
        if self.rt.is_some() {
            return Ok(());
        }
        unsafe {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: phys_w.max(1),
                    height: phys_h.max(1),
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = self
                .d2d_factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)
                .map_err(|e| format!("CreateHwndRenderTarget failed: {}", e))?;
            rt.SetDpi(dpi, dpi);
            let brush = rt
                .CreateSolidColorBrush(&Color::from_hex(0xFFFFFF).to_d2d(), None)
                .map_err(|e| format!("CreateSolidColorBrush failed: {}", e))?;
            self.rt = Some(rt);
            self.brush = Some(brush);
        }
        Ok(())
    }

    pub fn resize(&mut self, phys_w: u32, phys_h: u32, dpi: f32) {
        if let Some(rt) = &self.rt {
            unsafe {
                rt.SetDpi(dpi, dpi);
                let _ = rt.Resize(&D2D_SIZE_U {
                    width: phys_w.max(1),
                    height: phys_h.max(1),
                });
            }
        }
    }

    pub fn discard_device_resources(&mut self, state: &mut AppState) {
        state.page_cache.clear();
        state.thumb_cache.clear();
        for doc in &mut state.docs {
            doc.switcher_thumb = None;
        }
        self.release_scratch_buffer();
        self.brush = None;
        self.rt = None;
    }

    pub fn release_scratch_buffer(&mut self) {
        self.scratch_bgra = Vec::new();
    }

    fn upload_bitmap(rt: &ID2D1HwndRenderTarget, bgra: &[u8], w: u32, h: u32) -> Option<ID2D1Bitmap> {
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U {
                    width: w,
                    height: h,
                },
                Some(bgra.as_ptr() as *const c_void),
                w * 4,
                &props,
            )
            .ok()
        }
    }

    pub fn render(
        &mut self,
        hwnd: HWND,
        state: &mut AppState,
        phys_w: u32,
        phys_h: u32,
        dpi: f32,
        is_maximized: bool,
    ) -> bool {
        if self.ensure_render_target(hwnd, phys_w, phys_h, dpi).is_err() {
            return false;
        }
        let mut reclaimed_mem = false;

        let scale_dpi = (dpi / 96.0).max(1.0);
        let win_w = (phys_w as f32) / scale_dpi;
        let win_h = (phys_h as f32) / scale_dpi;
        let top_offset = if state.fullscreen { 0.0 } else { TITLEBAR_H };
        let viewport_h = (win_h - top_offset).max(1.0);

        let palette = ThemePalette::for_preset(state.settings().theme);
        let pdf_color_mode = state.settings().pdf_color_mode;
        let color_tag = state.pdf_color_mode_tag();

        // Reset hit-test state for this frame
        self.layout.win_w = win_w;
        self.layout.win_h = win_h;
        self.layout.top_offset = top_offset;
        self.layout.hit_regions.clear();
        self.layout.hovered_tooltip = None;
        self.layout.island_panel_rect = mk_rect(0.0, 0.0, 0.0, 0.0);
        self.layout.thumb_drawer_rect = mk_rect(0.0, 0.0, 0.0, 0.0);
        self.layout.sidebar_rect = mk_rect(0.0, 0.0, 0.0, 0.0);
        self.layout.swatch_pill_rect = mk_rect(0.0, 0.0, 0.0, 0.0);
        self.layout.search_bar_rect = mk_rect(0.0, 0.0, 0.0, 0.0);
        self.layout.modal_rect = mk_rect(0.0, 0.0, 0.0, 0.0);

        // Compute visible PDF pages before entering D2D draw pass
        let api_clone = state.api.clone();
        let (visible_pages, total_h, total_w) = if let Some(doc) = state.current_doc_mut() {
            let (pages, th, tw) = doc.compute_visible_layout(&api_clone, win_w, viewport_h);
            let max_sy = (th - viewport_h).max(0.0);
            let max_sx = (tw - win_w).max(0.0);
            doc.scroll_y = doc.scroll_y.clamp(0.0, max_sy);
            doc.scroll_x = doc.scroll_x.clamp(0.0, max_sx);
            (pages, th, tw)
        } else {
            (Vec::new(), 0.0, 0.0)
        };

        self.layout.visible_pages = visible_pages;
        self.layout.total_doc_h = total_h;
        self.layout.total_doc_w = total_w;

        // Detect page change to gently pulse the collapsed auto-hide pill
        if let Some(doc) = state.current_doc() {
            let cur_page = doc.current_page_index(win_w, viewport_h);
            if cur_page != state.last_observed_page {
                state.last_observed_page = cur_page;
                state.pulse_sidebar_pill();
            }
        }

        let Some(rt) = self.rt.clone() else { return false };
        let Some(brush) = self.brush.clone() else { return false };

        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&palette.canvas_bg.to_d2d()));

            // 1. PDF Viewport or Welcome Screen
            if state.docs.is_empty() {
                self.draw_empty_state(&rt, &brush, state, &palette, win_w, win_h, top_offset);
            } else {
                self.draw_pdf_viewport(
                    &rt,
                    &brush,
                    state,
                    &palette,
                    pdf_color_mode,
                    color_tag,
                    scale_dpi,
                    win_w,
                    win_h,
                    top_offset,
                );
            }

            // 2. Lazy Page Thumbnail Drawer
            if !state.docs.is_empty() && state.thumbs_anim > 0.01 {
                self.draw_thumbnail_drawer(
                    &rt,
                    &brush,
                    state,
                    &palette,
                    pdf_color_mode,
                    color_tag,
                    win_w,
                    win_h,
                    top_offset,
                );
            }

            // 3. Floating Collapsible Sidebar (Left or Right, auto-hide pill + expanded toolbar)
            self.draw_floating_sidebar(&rt, &brush, state, &palette, win_w, win_h, top_offset);

            // 4. Floating Search Bar
            if state.search_open && !state.docs.is_empty() {
                self.draw_search_bar(&rt, &brush, state, &palette, win_w, top_offset);
            }

            // 5. Minimal Custom Title Bar (hidden in fullscreen)
            if !state.fullscreen {
                self.draw_titlebar(&rt, &brush, state, &palette, win_w, is_maximized);
            }

            // 6. Dynamic Island Multi-PDF Switcher (only when 2+ PDFs open)
            if state.docs.len() > 1 && state.island_anim > 0.01 {
                self.draw_dynamic_island(
                    &rt,
                    &brush,
                    state,
                    &palette,
                    pdf_color_mode,
                    win_w,
                    top_offset,
                );
            }

            // 7. Hover Tooltip (for sidebar controls)
            if state.modal == ActiveModal::None {
                if let Some((btn_rect, tip)) = self.layout.hovered_tooltip {
                    self.draw_tooltip(&rt, &brush, state, &palette, btn_rect, tip, win_w);
                }
            }

            // 8. Active Modal Overlay (Settings, Print/Extract, Page Jump)
            if state.modal != ActiveModal::None {
                self.draw_modal(&rt, &brush, state, &palette, win_w, win_h);
            }

            // 9. Bottom-Center Toast Notification
            if let Some((msg, until)) = &state.toast {
                if Instant::now() < *until {
                    self.draw_toast(&rt, &brush, &palette, msg, win_w, win_h);
                }
            }

            let end_res: Result<(), Error> = rt.EndDraw(None, None);
            if let Err(e) = end_res {
                if e.code() == D2DERR_RECREATE_TARGET {
                    self.discard_device_resources(state);
                }
            }
        }

        // Ensure cache can hold ~1.6x current native-DPI viewport without mid-frame thrashing
        let viewport_bytes = (phys_w as usize)
            .saturating_mul(phys_h as usize)
            .saturating_mul(4);
        state
            .page_cache
            .ensure_min_budget(viewport_bytes.saturating_mul(8) / 5);

        // Evict far off-screen bitmaps (keeping visible + 1 adjacent page) & recycle PDFium gently
        if !state.docs.is_empty() {
            let active_idx = state.active_doc;
            let doc_id = state.docs[active_idx].id;
            let eff_dpi_scale = scale_dpi.min(3.0);
            let vis_dims: Vec<(usize, u32, u32)> = self
                .layout
                .visible_pages
                .iter()
                .map(|p| {
                    let fw = (p.w * eff_dpi_scale).round().max(1.0) as u32;
                    let fh = (p.h * eff_dpi_scale).round().max(1.0) as u32;
                    (p.page_index, fw, fh)
                })
                .collect();
            if state
                .page_cache
                .retain_visible(doc_id, &vis_dims, !state.zoom_settling)
            {
                reclaimed_mem = true;
            }
            // Recycle clean PDFium handle only after ~180 newly rendered strips (~30-40 pages)
            // so smooth scrolling never hits a reopen stutter while 10,000-page PDFs stay bounded.
            if state.docs[active_idx].recycle_handle_if_needed(180) {
                reclaimed_mem = true;
            }
        }
        reclaimed_mem
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_pdf_viewport(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &mut AppState,
        palette: &ThemePalette,
        pdf_color_mode: PdfColorMode,
        color_tag: u8,
        scale_dpi: f32,
        win_w: f32,
        win_h: f32,
        top_offset: f32,
    ) {
        let clip_rect = mk_rect(0.0, top_offset, win_w, win_h);
        rt.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

        let active_idx = state.active_doc;
        let doc_id = state.docs[active_idx].id;
        let scroll_x = state.docs[active_idx].scroll_x;
        let scroll_y = state.docs[active_idx].scroll_y;
        let rotation = state.docs[active_idx].rotation;
        let annot_rev = state.docs[active_idx].annot_revision;

        // Use ClearType LCD subpixel AA on light paper; clean grayscale AA on inverted dark paper
        let use_lcd_text = !matches!(
            pdf_color_mode.resolved(palette.is_dark),
            PdfColorMode::SoftDarkPaper | PdfColorMode::WarmSepiaDark
        );
        let eff_dpi_scale = scale_dpi.min(3.0);
        let inv_scale_dpi = 1.0 / scale_dpi;
        let is_exact_native = (eff_dpi_scale - scale_dpi).abs() < 0.001;

        for p in self.layout.visible_pages.clone() {
            // Snap page origin & dimensions to exact physical pixels so 1:1 native tiles have
            // zero subpixel bilinear blur (razor-sharp text identical to Edge / Acrobat).
            let raw_sx = p.x - scroll_x;
            let raw_sy = p.y - scroll_y + top_offset;
            let px_sx = (raw_sx * scale_dpi).round();
            let px_sy = (raw_sy * scale_dpi).round();
            let full_px_w = (p.w * eff_dpi_scale).round().max(1.0) as u32;
            let full_px_h = (p.h * eff_dpi_scale).round().max(1.0) as u32;

            let sx = px_sx * inv_scale_dpi;
            let sy = px_sy * inv_scale_dpi;
            let disp_w = if is_exact_native {
                (full_px_w as f32) * inv_scale_dpi
            } else {
                p.w
            };
            let disp_h = if is_exact_native {
                (full_px_h as f32) * inv_scale_dpi
            } else {
                p.h
            };
            let page_rect = mk_rect(sx, sy, sx + disp_w, sy + disp_h);

            // Soft drop shadow beneath page
            let shadow_rect = D2D1_ROUNDED_RECT {
                rect: mk_rect(sx + 2.0, sy + 4.0, sx + disp_w + 2.0, sy + disp_h + 6.0),
                radiusX: 3.0,
                radiusY: 3.0,
            };
            brush.SetColor(&palette.page_shadow.to_d2d());
            rt.FillRoundedRectangle(&shadow_rect, brush);

            // Fill soft page background first in case a tile hasn't painted yet
            brush.SetColor(&palette.surface.to_d2d());
            rt.FillRectangle(&page_rect, brush);

            let mut drew_zoom_preview = false;
            if state.zoom_settling {
                let fallbacks = state.page_cache.fallback_tiles_for_page(
                    doc_id,
                    p.page_index,
                    rotation,
                    color_tag,
                    annot_rev,
                );
                if !fallbacks.is_empty() {
                    for (fk, fbmp) in fallbacks {
                        let inv_fw = 1.0 / (fk.full_w.max(1) as f32);
                        let inv_fh = 1.0 / (fk.full_h.max(1) as f32);
                        let dest = mk_rect(
                            sx + (fk.tile_x as f32) * inv_fw * disp_w,
                            sy + (fk.tile_y as f32) * inv_fh * disp_h,
                            sx + ((fk.tile_x as f32) + (fk.width as f32)) * inv_fw * disp_w,
                            sy + ((fk.tile_y as f32) + (fk.height as f32)) * inv_fh * disp_h,
                        );
                        rt.DrawBitmap(
                            &fbmp,
                            Some(&dest),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                    drew_zoom_preview = true;
                }
            }

            if !drew_zoom_preview {
                let vis_l = sx.max(0.0);
                let vis_t = sy.max(top_offset);
                let vis_r = (sx + disp_w).min(win_w);
                let vis_b = (sy + disp_h).min(win_h);

                if vis_r > vis_l + 0.5 && vis_b > vis_t + 0.5 {
                    let tile_w_step: u32 = if full_px_w <= 1600 { full_px_w } else { 512 };
                    let tile_h_step: u32 = 256;

                    let vis_px_l = (((vis_l - sx) * eff_dpi_scale).floor().max(0.0) as u32)
                        .min(full_px_w.saturating_sub(1));
                    let vis_px_t = (((vis_t - sy) * eff_dpi_scale).floor().max(0.0) as u32)
                        .min(full_px_h.saturating_sub(1));
                    let vis_px_r = (((vis_r - sx) * eff_dpi_scale).ceil().max(1.0) as u32)
                        .min(full_px_w);
                    let vis_px_b = (((vis_b - sy) * eff_dpi_scale).ceil().max(1.0) as u32)
                        .min(full_px_h);

                    let col_start = vis_px_l / tile_w_step.max(1);
                    let col_end = (vis_px_r.saturating_sub(1)) / tile_w_step.max(1);
                    let row_start = vis_px_t / tile_h_step;
                    let row_end = (vis_px_b.saturating_sub(1)) / tile_h_step;

                    let inv_fw = 1.0 / (full_px_w as f32);
                    let inv_fh = 1.0 / (full_px_h as f32);
                    let api = state.api.clone();
                    let interp = if is_exact_native {
                        D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR
                    } else {
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR
                    };

                    for row in row_start..=row_end {
                        let ty = row * tile_h_step;
                        let th = (full_px_h.saturating_sub(ty)).min(tile_h_step);
                        if th == 0 {
                            continue;
                        }
                        for col in col_start..=col_end {
                            let tx = col * tile_w_step;
                            let tw = (full_px_w.saturating_sub(tx)).min(tile_w_step);
                            if tw == 0 {
                                continue;
                            }

                            let key = CacheKey {
                                doc_id,
                                page_index: p.page_index,
                                full_w: full_px_w,
                                full_h: full_px_h,
                                width: tw,
                                height: th,
                                tile_x: tx as i32,
                                tile_y: ty as i32,
                                rotation,
                                color_mode_tag: color_tag,
                                annot_revision: annot_rev,
                            };

                            let bmp = if let Some(cached) = state.page_cache.get(&key) {
                                Some(cached)
                            } else {
                                let render_ok = if let Ok(pdf) =
                                    state.docs[active_idx].ensure_doc(&api)
                                {
                                    pdf.render_page_tile_bgra_into(
                                        p.page_index,
                                        full_px_w,
                                        full_px_h,
                                        tx as i32,
                                        ty as i32,
                                        tw,
                                        th,
                                        rotation,
                                        use_lcd_text,
                                        &mut self.scratch_bgra,
                                    )
                                    .is_ok()
                                } else {
                                    false
                                };
                                if render_ok {
                                    state.docs[active_idx].strips_rendered_since_recycle += 1;
                                    apply_pdf_color_mode(
                                        &mut self.scratch_bgra,
                                        pdf_color_mode,
                                        palette.is_dark,
                                    );
                                    if let Some(uploaded) =
                                        Self::upload_bitmap(rt, &self.scratch_bgra, tw, th)
                                    {
                                        state.page_cache.insert(key, uploaded.clone(), tw, th);
                                        Some(uploaded)
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            };

                            if let Some(bitmap) = bmp {
                                let dest = if is_exact_native {
                                    mk_rect(
                                        (px_sx + tx as f32) * inv_scale_dpi,
                                        (px_sy + ty as f32) * inv_scale_dpi,
                                        (px_sx + (tx + tw) as f32) * inv_scale_dpi,
                                        (px_sy + (ty + th) as f32) * inv_scale_dpi,
                                    )
                                } else {
                                    mk_rect(
                                        sx + (tx as f32) * inv_fw * disp_w,
                                        sy + (ty as f32) * inv_fh * disp_h,
                                        sx + ((tx + tw) as f32) * inv_fw * disp_w,
                                        sy + ((ty + th) as f32) * inv_fh * disp_h,
                                    )
                                };
                                rt.DrawBitmap(
                                    &bitmap,
                                    Some(&dest),
                                    1.0,
                                    interp,
                                    None,
                                );
                            }
                        }
                    }
                }
            }

            // Subtle crisp border around each page
            brush.SetColor(&palette.border.with_alpha(0.55).to_d2d());
            rt.DrawRectangle(&page_rect, brush, 1.0, None);

            // Overlay 1: Search match highlights
            let doc = &state.docs[active_idx];
            for (mi, m) in doc.search_matches.iter().enumerate() {
                if m.page_index != p.page_index {
                    continue;
                }
                let col = if mi == doc.search_cursor {
                    palette.search_match_active
                } else {
                    palette.search_match
                };
                brush.SetColor(&col.to_d2d());
                for nr in &m.rects {
                    let sr = rotate_norm_rect(*nr, rotation);
                    let r = norm_to_screen(sr, sx, sy, p.w, p.h);
                    rt.FillRectangle(&r, brush);
                }
            }

            // Overlay 2: Text selection / live text-highlight preview rectangles
            if let Some(sel) = &doc.selection {
                if sel.page_index == p.page_index {
                    let fill_col = if state.tool == ToolMode::TextHighlight {
                        let idx = state.settings().highlight_color_idx % HIGHLIGHT_COLORS.len();
                        Color::from_hex(HIGHLIGHT_COLORS[idx].1).with_alpha(0.42)
                    } else {
                        palette.selection_fill
                    };
                    brush.SetColor(&fill_col.to_d2d());
                    for nr in &sel.rects {
                        let sr = rotate_norm_rect(*nr, rotation);
                        let r = norm_to_screen(sr, sx, sy, p.w, p.h);
                        rt.FillRectangle(&r, brush);
                    }
                }
            } else if let Some(drag) = state.active_drag_select {
                // Live rectangular preview when TextHighlight is dragged over a scanned/image region
                if state.tool == ToolMode::TextHighlight && drag.page_index == p.page_index {
                    let idx = state.settings().highlight_color_idx % HIGHLIGHT_COLORS.len();
                    let col = Color::from_hex(HIGHLIGHT_COLORS[idx].1).with_alpha(0.36);
                    let rx0 = sx + drag.start_nx.min(drag.cur_nx) * p.w;
                    let rx1 = sx + drag.start_nx.max(drag.cur_nx) * p.w;
                    let mut ry0 = sy + drag.start_ny.min(drag.cur_ny) * p.h;
                    let mut ry1 = sy + drag.start_ny.max(drag.cur_ny) * p.h;
                    if (ry1 - ry0) < 12.0 {
                        let mid = (ry0 + ry1) * 0.5;
                        ry0 = mid - 7.0;
                        ry1 = mid + 7.0;
                    }
                    brush.SetColor(&col.to_d2d());
                    rt.FillRectangle(&mk_rect(rx0, ry0, rx1, ry1), brush);
                }
            }

            // Overlay 4: Active freehand ink / highlighter stroke preview
            if let Some(stroke) = &state.active_stroke {
                if stroke.page_index == p.page_index && stroke.points.len() >= 2 {
                    let (hex, alpha, width_pts) = if stroke.is_highlighter {
                        let idx = state.settings().highlight_color_idx % HIGHLIGHT_COLORS.len();
                        (
                            HIGHLIGHT_COLORS[idx].1,
                            0.38,
                            state.settings().freehand_highlight_width_pts,
                        )
                    } else {
                        let idx = state.settings().pen_color_idx % PEN_COLORS.len();
                        (PEN_COLORS[idx].1, 0.92, state.settings().pen_width_pts)
                    };
                    let col = Color::from_hex(hex).with_alpha(alpha);
                    brush.SetColor(&col.to_d2d());
                    let scale = doc.effective_scale(win_w, win_h - top_offset, p.page_index);
                    let stroke_dip = (width_pts * scale).max(1.5);

                    for pair in stroke.points.windows(2) {
                        let p0 = unrot_pt_to_screen(pair[0].0, pair[0].1, rotation, sx, sy, p.w, p.h);
                        let p1 = unrot_pt_to_screen(pair[1].0, pair[1].1, rotation, sx, sy, p.w, p.h);
                        rt.DrawLine(p0, p1, brush, stroke_dip, Some(&self.round_stroke));
                    }
                }
            }
        }

        // Minimal vertical scrollbar indicator on the edge opposite the sidebar
        let viewport_h = (win_h - top_offset).max(1.0);
        if self.layout.total_doc_h > viewport_h + 2.0 {
            let track_h = viewport_h - 24.0;
            let thumb_h = ((viewport_h / self.layout.total_doc_h) * track_h).clamp(28.0, track_h);
            let frac = (scroll_y / (self.layout.total_doc_h - viewport_h).max(1.0)).clamp(0.0, 1.0);
            let ty = top_offset + 12.0 + frac * (track_h - thumb_h);
            let tx = match state.settings().sidebar_side {
                SidebarSide::Left => win_w - 8.0,
                SidebarSide::Right => 4.0,
            };
            let sb = D2D1_ROUNDED_RECT {
                rect: mk_rect(tx, ty, tx + 4.0, ty + thumb_h),
                radiusX: 2.0,
                radiusY: 2.0,
            };
            brush.SetColor(&palette.text_muted.with_alpha(0.45).to_d2d());
            rt.FillRoundedRectangle(&sb, brush);
        }

        rt.PopAxisAlignedClip();
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_empty_state(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &AppState,
        palette: &ThemePalette,
        win_w: f32,
        win_h: f32,
        top_offset: f32,
    ) {
        let cx = win_w * 0.5;
        let cy = top_offset + (win_h - top_offset) * 0.48;

        // Minimalist Slate Blue folded-page emblem
        let doc_w = 58.0;
        let doc_h = 74.0;
        let dl = cx - doc_w * 0.5;
        let dt = cy - 92.0;
        let page_rr = D2D1_ROUNDED_RECT {
            rect: mk_rect(dl, dt, dl + doc_w, dt + doc_h),
            radiusX: 8.0,
            radiusY: 8.0,
        };
        brush.SetColor(&palette.surface_elevated.to_d2d());
        rt.FillRoundedRectangle(&page_rr, brush);
        brush.SetColor(&palette.border.to_d2d());
        rt.DrawRoundedRectangle(&page_rr, brush, 1.5, None);

        // Slate Blue bookmark ribbon inside icon
        brush.SetColor(&palette.accent.to_d2d());
        let bm = D2D1_ROUNDED_RECT {
            rect: mk_rect(dl + 11.0, dt, dl + 21.0, dt + 26.0),
            radiusX: 2.0,
            radiusY: 2.0,
        };
        rt.FillRoundedRectangle(&bm, brush);

        // Subtle text lines on icon
        brush.SetColor(&palette.text_muted.with_alpha(0.55).to_d2d());
        for row in 0..3 {
            let ly = dt + 36.0 + (row as f32) * 10.0;
            let lw = if row == 2 { 24.0 } else { 36.0 };
            let line = D2D1_ROUNDED_RECT {
                rect: mk_rect(dl + 11.0, ly, dl + 11.0 + lw, ly + 4.0),
                radiusX: 2.0,
                radiusY: 2.0,
            };
            rt.FillRoundedRectangle(&line, brush);
        }

        // Heading & subtitle
        self.draw_str(
            rt,
            brush,
            "Drop a PDF anywhere to read",
            &self.fmt_title,
            mk_rect(cx - 180.0, cy - 4.0, cx + 180.0, cy + 20.0),
            palette.text_primary,
        );
        self.draw_str(
            rt,
            brush,
            "Instant startup  ·  Soft dark reading  ·  Ultra-light RAM",
            &self.fmt_small_center,
            mk_rect(cx - 210.0, cy + 22.0, cx + 210.0, cy + 42.0),
            palette.text_secondary,
        );

        // Open PDF Slate Blue button
        let btn = mk_rect(cx - 72.0, cy + 58.0, cx + 72.0, cy + 94.0);
        let hovered = rect_contains(btn, state.cursor_x, state.cursor_y);
        let btn_rr = D2D1_ROUNDED_RECT {
            rect: btn,
            radiusX: 10.0,
            radiusY: 10.0,
        };
        brush.SetColor(
            &(if hovered {
                palette.accent_hover
            } else {
                palette.accent
            })
            .to_d2d(),
        );
        rt.FillRoundedRectangle(&btn_rr, brush);
        self.draw_str(
            rt,
            brush,
            "Open PDF",
            &self.fmt_body_center,
            btn,
            Color::from_hex(0xF5F7FA),
        );
        self.layout.hit_regions.push(HitRegion {
            rect: btn,
            action: UiAction::OpenFile,
        });

        self.draw_str(
            rt,
            brush,
            "Ctrl+O Open   ·   Ctrl+Tab Switch PDFs   ·   F11 Fullscreen",
            &self.fmt_small_center,
            mk_rect(cx - 240.0, cy + 114.0, cx + 240.0, cy + 134.0),
            palette.text_muted,
        );
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_titlebar(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &AppState,
        palette: &ThemePalette,
        win_w: f32,
        is_maximized: bool,
    ) {
        let tb_rect = mk_rect(0.0, 0.0, win_w, TITLEBAR_H);
        brush.SetColor(&palette.titlebar_bg.to_d2d());
        rt.FillRectangle(&tb_rect, brush);

        // Subtle 1px bottom hairline
        brush.SetColor(&palette.border.with_alpha(0.75).to_d2d());
        rt.DrawLine(
            Vector2::new(0.0, TITLEBAR_H - 0.5 ),
            Vector2::new(win_w, TITLEBAR_H - 0.5 ),
            brush,
            1.0,
            None,
        );

        // Centered App Name ("PDF") or current PDF filename
        let title_text = if let Some(doc) = state.current_doc() {
            if doc.dirty {
                format!("{}  •", doc.title)
            } else {
                doc.title.clone()
            }
        } else {
            "PDF".to_string()
        };

        let display_title = if state.docs.len() > 1 {
            format!("{}  ▾", title_text)
        } else {
            title_text
        };

        let max_title_w = (win_w - WIN_BTN_W * 6.0 - 40.0).clamp(120.0, 480.0);
        let pill_w = (estimate_title_text_width(&display_title) + 28.0).clamp(72.0, max_title_w);
        // Full vertical span (0.0..TITLEBAR_H) eliminates both the top-of-name dead zone and the
        // bottom gap meeting the tab switcher so hover never drops or flickers.
        let title_hit = mk_rect(
            (win_w - pill_w) * 0.5,
            0.0,
            (win_w + pill_w) * 0.5,
            TITLEBAR_H,
        );
        self.layout.title_hit_rect = title_hit;

        // Subtle pill highlight behind centered title when 2+ PDFs are open and hovered/active
        if state.docs.len() > 1 && (state.island_hover_title || state.island_open) {
            let pill = D2D1_ROUNDED_RECT {
                rect: mk_rect(title_hit.left + 2.0, 5.0, title_hit.right - 2.0, TITLEBAR_H - 5.0),
                radiusX: 8.0,
                radiusY: 8.0,
            };
            brush.SetColor(&palette.surface_hover.to_d2d());
            rt.FillRoundedRectangle(&pill, brush);
        }

        self.draw_str(
            rt,
            brush,
            &display_title,
            &self.fmt_title,
            mk_rect(title_hit.left + 8.0, 2.0, title_hit.right - 8.0, TITLEBAR_H - 2.0),
            palette.text_primary,
        );

        // Minimal 3 Window Control Buttons: Minimize, Maximize/Restore, Close
        let close_r = mk_rect(win_w - WIN_BTN_W, 0.0, win_w, TITLEBAR_H);
        let max_r = mk_rect(win_w - WIN_BTN_W * 2.0, 0.0, win_w - WIN_BTN_W, TITLEBAR_H);
        let min_r = mk_rect(win_w - WIN_BTN_W * 3.0, 0.0, win_w - WIN_BTN_W * 2.0, TITLEBAR_H);

        // Minimize
        let min_hov = rect_contains(min_r, state.cursor_x, state.cursor_y);
        if min_hov {
            brush.SetColor(&palette.surface_hover.to_d2d());
            rt.FillRectangle(&min_r, brush);
        }
        brush.SetColor(&palette.text_secondary.to_d2d());
        let mcx = (min_r.left + min_r.right) * 0.5;
        let mcy = TITLEBAR_H * 0.5;
        rt.DrawLine(
            Vector2::new(mcx - 5.0, mcy + 0.5 ),
            Vector2::new(mcx + 5.0, mcy + 0.5 ),
            brush,
            1.2,
            None,
        );
        self.layout.hit_regions.push(HitRegion {
            rect: min_r,
            action: UiAction::WinMinimize,
        });

        // Maximize / Restore
        let max_hov = rect_contains(max_r, state.cursor_x, state.cursor_y);
        if max_hov {
            brush.SetColor(&palette.surface_hover.to_d2d());
            rt.FillRectangle(&max_r, brush);
        }
        brush.SetColor(&palette.text_secondary.to_d2d());
        let xcx = (max_r.left + max_r.right) * 0.5;
        let xcy = TITLEBAR_H * 0.5;
        if is_maximized {
            let back = mk_rect(xcx - 2.5, xcy - 5.0, xcx + 5.0, xcy + 2.5);
            let front = mk_rect(xcx - 5.0, xcy - 2.5, xcx + 2.5, xcy + 5.0);
            rt.DrawRectangle(&back, brush, 1.1, None);
            brush.SetColor(&palette.titlebar_bg.to_d2d());
            rt.FillRectangle(&front, brush);
            brush.SetColor(&palette.text_secondary.to_d2d());
            rt.DrawRectangle(&front, brush, 1.1, None);
        } else {
            rt.DrawRectangle(
                &mk_rect(xcx - 4.5, xcy - 4.5, xcx + 4.5, xcy + 4.5),
                brush,
                1.2,
                None,
            );
        }
        self.layout.hit_regions.push(HitRegion {
            rect: max_r,
            action: UiAction::WinMaximize,
        });

        // Close
        let close_hov = rect_contains(close_r, state.cursor_x, state.cursor_y);
        if close_hov {
            brush.SetColor(&palette.danger.to_d2d());
            rt.FillRectangle(&close_r, brush);
        }
        brush.SetColor(
            &(if close_hov {
                Color::from_hex(0xFFFFFF)
            } else {
                palette.text_secondary
            })
            .to_d2d(),
        );
        let ccx = (close_r.left + close_r.right) * 0.5;
        let ccy = TITLEBAR_H * 0.5;
        rt.DrawLine(
            Vector2::new(ccx - 4.5, ccy - 4.5 ),
            Vector2::new(ccx + 4.5, ccy + 4.5 ),
            brush,
            1.3,
            None,
        );
        rt.DrawLine(
            Vector2::new(ccx + 4.5, ccy - 4.5 ),
            Vector2::new(ccx - 4.5, ccy + 4.5 ),
            brush,
            1.3,
            None,
        );
        self.layout.hit_regions.push(HitRegion {
            rect: close_r,
            action: UiAction::WinClose,
        });
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_floating_sidebar(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &AppState,
        palette: &ThemePalette,
        win_w: f32,
        win_h: f32,
        top_offset: f32,
    ) {
        let side = state.settings().sidebar_side;
        let margin = 14.0;
        let base_x = match side {
            SidebarSide::Left => margin,
            SidebarSide::Right => win_w - margin - SIDEBAR_W,
        };
        let top_y = top_offset + 14.0;
        let has_doc = !state.docs.is_empty();

        // Collapsed state: shrinks cleanly into a single toggle pill that fades in on 25% edge hover or page change.
        // Hovering the pill expands the sidebar automatically; clicking pins it expanded.
        let alpha_vis = state.sidebar_pill_alpha.clamp(0.0, 1.0);
        if state.sidebar_anim < 0.05 {
            if alpha_vis < 0.02 {
                return;
            }
            let pill_rect = sidebar_pill_rect(side, win_w, top_offset);
            self.layout.sidebar_rect = pill_rect;

            let hovered = rect_contains(pill_rect, state.cursor_x, state.cursor_y);
            let rr = D2D1_ROUNDED_RECT {
                rect: pill_rect,
                radiusX: 11.0,
                radiusY: 11.0,
            };
            brush.SetColor(
                &(if hovered {
                    palette.surface_hover
                } else {
                    palette.surface
                })
                .with_alpha(alpha_vis * 0.96)
                .to_d2d(),
            );
            rt.FillRoundedRectangle(&rr, brush);
            brush.SetColor(&palette.border.with_alpha(alpha_vis).to_d2d());
            rt.DrawRoundedRectangle(&rr, brush, 1.0, None);

            let cx = (pill_rect.left + pill_rect.right) * 0.5;
            let cy = (pill_rect.top + pill_rect.bottom) * 0.5;
            brush.SetColor(&palette.text_primary.with_alpha(alpha_vis).to_d2d());
            for dy in [-5.0f32, 0.0, 5.0] {
                rt.DrawLine(
                    Vector2::new(cx - 7.0, cy + dy),
                    Vector2::new(cx + 7.0, cy + dy),
                    brush,
                    1.6,
                    Some(&self.round_stroke),
                );
            }

            if hovered {
                self.layout.hovered_tooltip = Some((pill_rect, "Expand Sidebar (Ctrl+B)"));
            }
            self.layout.hit_regions.push(HitRegion {
                rect: pill_rect,
                action: UiAction::ToggleSidebar,
            });
            return;
        }

        // Expanded floating toolbar — dynamically sized so ALL icons always fit inside bounds
        let pad_y = 6.0;
        let (btn_h, gap, jp_h, sep_h, full_h) = sidebar_layout_metrics(win_h, top_offset, has_doc);

        let anim_h = 38.0 + (full_h - 38.0) * state.sidebar_anim;
        let sb_rect = mk_rect(base_x, top_y, base_x + SIDEBAR_W, top_y + anim_h);
        self.layout.sidebar_rect = sb_rect;

        let shadow_rr = D2D1_ROUNDED_RECT {
            rect: mk_rect(sb_rect.left, sb_rect.top + 3.0, sb_rect.right, sb_rect.bottom + 5.0),
            radiusX: 13.0,
            radiusY: 13.0,
        };
        brush.SetColor(&palette.page_shadow.with_alpha(0.32).to_d2d());
        rt.FillRoundedRectangle(&shadow_rr, brush);

        let sb_rr = D2D1_ROUNDED_RECT {
            rect: sb_rect,
            radiusX: 13.0,
            radiusY: 13.0,
        };
        brush.SetColor(&palette.surface.to_d2d());
        rt.FillRoundedRectangle(&sb_rr, brush);
        brush.SetColor(&palette.border.to_d2d());
        rt.DrawRoundedRectangle(&sb_rr, brush, 1.0, None);

        rt.PushAxisAlignedClip(&sb_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

        let mut y = top_y + pad_y;
        let pad_x = 5.0;
        let bw = SIDEBAR_W - pad_x * 2.0;

        let add_btn = |renderer: &mut Self,
                       y_pos: &mut f32,
                       icon: SidebarIcon,
                       active: bool,
                       badge_dot: bool,
                       action: UiAction,
                       tip: &'static str| {
            let r = mk_rect(base_x + pad_x, *y_pos, base_x + pad_x + bw, *y_pos + btn_h);
            if r.bottom <= sb_rect.bottom + 1.0 {
                let hovered = rect_contains(r, state.cursor_x, state.cursor_y);
                if active || hovered {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: r,
                        radiusX: 8.0,
                        radiusY: 8.0,
                    };
                    let fill = if active {
                        palette.accent_soft
                    } else {
                        palette.surface_hover
                    };
                    brush.SetColor(&fill.to_d2d());
                    rt.FillRoundedRectangle(&rr, brush);
                    if active {
                        brush.SetColor(&palette.accent.with_alpha(0.75).to_d2d());
                        rt.DrawRoundedRectangle(&rr, brush, 1.0, None);
                    }
                }
                let fg = if active {
                    palette.accent_hover
                } else if hovered {
                    palette.text_primary
                } else {
                    palette.text_secondary
                };
                renderer.draw_sidebar_icon(rt, brush, r, icon, fg);
                if badge_dot {
                    brush.SetColor(&palette.accent.to_d2d());
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2::new(r.right - 6.0, r.top + 6.0),
                            radiusX: 3.0,
                            radiusY: 3.0,
                        },
                        brush,
                    );
                }
                if hovered {
                    renderer.layout.hovered_tooltip = Some((r, tip));
                }
                renderer.layout.hit_regions.push(HitRegion {
                    rect: r,
                    action,
                });
            }
            *y_pos += btn_h + gap;
        };

        let draw_sep = |y_pos: &mut f32| {
            let sy_line = *y_pos + sep_h * 0.5 - gap * 0.5;
            brush.SetColor(&palette.border.with_alpha(0.65).to_d2d());
            rt.DrawLine(
                Vector2::new(base_x + 10.0, sy_line),
                Vector2::new(base_x + SIDEBAR_W - 10.0, sy_line),
                brush,
                1.0,
                None,
            );
            *y_pos += sep_h;
        };

        // Top Pin / Collapse button
        let (toggle_icon, toggle_tip) = if state.sidebar_expanded {
            (
                if side == SidebarSide::Left {
                    SidebarIcon::CollapseLeft
                } else {
                    SidebarIcon::CollapseRight
                },
                "Collapse Sidebar (Ctrl+B)",
            )
        } else {
            (
                if side == SidebarSide::Left {
                    SidebarIcon::ExpandRight
                } else {
                    SidebarIcon::ExpandLeft
                },
                "Keep Sidebar Expanded (Ctrl+B)",
            )
        };
        add_btn(
            self,
            &mut y,
            toggle_icon,
            false,
            false,
            UiAction::ToggleSidebar,
            toggle_tip,
        );

        // Open PDF button
        add_btn(
            self,
            &mut y,
            SidebarIcon::Open,
            false,
            false,
            UiAction::OpenFile,
            "Open PDF (Ctrl+O)",
        );

        if has_doc {
            let doc = state.current_doc().unwrap();
            let viewport_h = (win_h - top_offset).max(1.0);
            let cur_page = doc.current_page_index(win_w, viewport_h) + 1;
            let total_pages = doc.page_count().max(1);
            let is_two_page = doc.view_mode == ViewMode::TwoPage;
            let fit_mode = doc.fit_mode;
            let is_dirty = doc.dirty;

            // Thumbnails / Contents toggle
            add_btn(
                self,
                &mut y,
                SidebarIcon::Thumbnails,
                state.thumbs_open,
                false,
                UiAction::ToggleThumbs,
                "Pages & Thumbnails (T)",
            );

            draw_sep(&mut y);

            // Annotation & Reading Tools
            add_btn(
                self,
                &mut y,
                SidebarIcon::CursorText,
                state.tool == ToolMode::TextSelect,
                false,
                UiAction::SetTool(ToolMode::TextSelect),
                "Text Select (V)",
            );
            add_btn(
                self,
                &mut y,
                SidebarIcon::TextHighlight,
                state.tool == ToolMode::TextHighlight,
                false,
                UiAction::SetTool(ToolMode::TextHighlight),
                "Text Highlight (H)",
            );
            add_btn(
                self,
                &mut y,
                SidebarIcon::FreehandHighlight,
                state.tool == ToolMode::FreehandHighlight,
                false,
                UiAction::SetTool(ToolMode::FreehandHighlight),
                "Freehand Highlight (Shift+H)",
            );
            add_btn(
                self,
                &mut y,
                SidebarIcon::Pen,
                state.tool == ToolMode::Pen,
                false,
                UiAction::SetTool(ToolMode::Pen),
                "Pen Draw (P)",
            );
            add_btn(
                self,
                &mut y,
                SidebarIcon::Eraser,
                state.tool == ToolMode::Eraser,
                false,
                UiAction::SetTool(ToolMode::Eraser),
                "Eraser (E)",
            );

            draw_sep(&mut y);

            // Zoom & Fit Controls
            add_btn(
                self,
                &mut y,
                SidebarIcon::ZoomIn,
                false,
                false,
                UiAction::ZoomIn,
                "Zoom In (Ctrl++)",
            );
            add_btn(
                self,
                &mut y,
                SidebarIcon::ZoomOut,
                false,
                false,
                UiAction::ZoomOut,
                "Zoom Out (Ctrl+-)",
            );
            let fit_tip = match fit_mode {
                FitMode::FitWidth => "Fit Width · Cycle Fit (F)",
                FitMode::FitPage => "Fit Page · Cycle Fit (F)",
                FitMode::FitScreen => "Fit Screen · Cycle Fit (F)",
                FitMode::Custom => "Cycle Fit Mode (F)",
            };
            add_btn(
                self,
                &mut y,
                SidebarIcon::FitMode,
                fit_mode != FitMode::Custom,
                false,
                UiAction::CycleFitMode,
                fit_tip,
            );

            // Inline Page Jumper Textbox (`cur / total`) — type page number directly with no popup
            let jp_rect = mk_rect(base_x + 4.0, y, base_x + SIDEBAR_W - 4.0, y + jp_h);
            if jp_rect.bottom <= sb_rect.bottom + 1.0 {
                let jp_hov = rect_contains(jp_rect, state.cursor_x, state.cursor_y);
                let jp_focused = state.page_jump_focused;
                let jp_rr = D2D1_ROUNDED_RECT {
                    rect: jp_rect,
                    radiusX: 7.0,
                    radiusY: 7.0,
                };
                brush.SetColor(
                    &(if jp_focused {
                        palette.canvas_bg
                    } else if jp_hov {
                        palette.surface_hover
                    } else {
                        palette.surface_elevated
                    })
                    .to_d2d(),
                );
                rt.FillRoundedRectangle(&jp_rr, brush);
                if jp_focused {
                    brush.SetColor(&palette.accent.to_d2d());
                    rt.DrawRoundedRectangle(&jp_rr, brush, 1.5, None);
                }

                let half_jp = jp_h * 0.5;
                let top_line = mk_rect(
                    jp_rect.left + 1.0,
                    jp_rect.top + 1.0,
                    jp_rect.right - 1.0,
                    jp_rect.top + half_jp + 1.0,
                );
                if jp_focused {
                    if state.page_jump_replace_on_type && !state.page_jump_buf.is_empty() {
                        let sel_bg = D2D1_ROUNDED_RECT {
                            rect: mk_rect(
                                top_line.left + 3.0,
                                top_line.top + 1.0,
                                top_line.right - 3.0,
                                top_line.bottom - 1.0,
                            ),
                            radiusX: 3.0,
                            radiusY: 3.0,
                        };
                        brush.SetColor(&palette.accent_soft.to_d2d());
                        rt.FillRoundedRectangle(&sel_bg, brush);
                        self.draw_str(
                            rt,
                            brush,
                            &state.page_jump_buf,
                            &self.fmt_small_center,
                            top_line,
                            palette.text_primary,
                        );
                    } else {
                        let edit_str = format!("{}|", state.page_jump_buf);
                        self.draw_str(
                            rt,
                            brush,
                            &edit_str,
                            &self.fmt_small_center,
                            top_line,
                            palette.text_primary,
                        );
                    }
                } else {
                    self.draw_str(
                        rt,
                        brush,
                        &format!("{}", cur_page),
                        &self.fmt_small_center,
                        top_line,
                        palette.text_primary,
                    );
                }
                self.draw_str(
                    rt,
                    brush,
                    &format!("/{}", total_pages),
                    &self.fmt_small_center,
                    mk_rect(
                        jp_rect.left,
                        jp_rect.top + half_jp - 1.0,
                        jp_rect.right,
                        jp_rect.bottom - 1.0,
                    ),
                    palette.text_muted,
                );
                if jp_hov {
                    self.layout.hovered_tooltip = Some((
                        jp_rect,
                        if jp_focused {
                            "Type Page · Enter to Jump (Esc Cancel)"
                        } else {
                            "Go to Page (Ctrl+G)"
                        },
                    ));
                }
                self.layout.hit_regions.push(HitRegion {
                    rect: jp_rect,
                    action: UiAction::OpenPageJump,
                });
            }
            y += jp_h + gap;

            // View Mode, Rotate, Search, Print/Extract, Save, Fullscreen
            add_btn(
                self,
                &mut y,
                SidebarIcon::TwoPage,
                is_two_page,
                false,
                UiAction::ToggleViewMode,
                if is_two_page {
                    "Single-Page View (D)"
                } else {
                    "Two-Page View (D)"
                },
            );
            add_btn(
                self,
                &mut y,
                SidebarIcon::Rotate,
                false,
                false,
                UiAction::RotatePage,
                "Rotate 90° (R)",
            );
            add_btn(
                self,
                &mut y,
                SidebarIcon::Search,
                state.search_open,
                false,
                UiAction::ToggleSearch,
                "Search Text (Ctrl+F)",
            );
            add_btn(
                self,
                &mut y,
                SidebarIcon::Print,
                false,
                false,
                UiAction::OpenPrintModal,
                "Print / Save Pages (Ctrl+P)",
            );
            add_btn(
                self,
                &mut y,
                SidebarIcon::Save,
                is_dirty,
                is_dirty,
                UiAction::SaveFile,
                "Save Annotations (Ctrl+S)",
            );
            add_btn(
                self,
                &mut y,
                SidebarIcon::Fullscreen,
                state.fullscreen,
                false,
                UiAction::ToggleFullscreen,
                "Fullscreen (F11)",
            );
        }

        draw_sep(&mut y);

        // Settings button at the bottom of the sidebar
        add_btn(
            self,
            &mut y,
            SidebarIcon::Settings,
            state.modal == ActiveModal::Settings,
            false,
            UiAction::OpenSettings,
            "Settings (Ctrl+,)",
        );

        rt.PopAxisAlignedClip();

        // Companion Color Swatch Pill when Highlight / Pen tool is active
        if has_doc
            && state.sidebar_anim > 0.9
            && matches!(
                state.tool,
                ToolMode::TextHighlight | ToolMode::FreehandHighlight | ToolMode::Pen
            )
        {
            let is_pen = state.tool == ToolMode::Pen;
            let swatches = if is_pen { &PEN_COLORS } else { &HIGHLIGHT_COLORS };
            let active_swatch = if is_pen {
                state.settings().pen_color_idx % swatches.len()
            } else {
                state.settings().highlight_color_idx % swatches.len()
            };
            let sw_w = 34.0;
            let sw_h = (swatches.len() as f32) * 28.0 + 12.0;
            let sw_x = match side {
                SidebarSide::Left => sb_rect.right + 8.0,
                SidebarSide::Right => sb_rect.left - 8.0 - sw_w,
            };
            let sw_y = top_y + pad_y + 3.0 * (btn_h + gap) + sep_h + (btn_h + gap);
            let sw_rect = mk_rect(sw_x, sw_y, sw_x + sw_w, sw_y + sw_h);
            self.layout.swatch_pill_rect = sw_rect;
            let sw_rr = D2D1_ROUNDED_RECT {
                rect: sw_rect,
                radiusX: 11.0,
                radiusY: 11.0,
            };
            brush.SetColor(&palette.surface_elevated.to_d2d());
            rt.FillRoundedRectangle(&sw_rr, brush);
            brush.SetColor(&palette.border.to_d2d());
            rt.DrawRoundedRectangle(&sw_rr, brush, 1.0, None);

            for (idx, &(_, hex)) in swatches.iter().enumerate() {
                let cy = sw_y + 20.0 + (idx as f32) * 28.0;
                let cx = sw_x + sw_w * 0.5;
                let dot_rect = mk_rect(cx - 12.0, cy - 12.0, cx + 12.0, cy + 12.0);
                if idx == active_swatch {
                    brush.SetColor(&palette.text_primary.to_d2d());
                    rt.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2::new(cx, cy),
                            radiusX: 10.5,
                            radiusY: 10.5,
                        },
                        brush,
                        1.6,
                        None,
                    );
                }
                brush.SetColor(&Color::from_hex(hex).to_d2d());
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2::new(cx, cy),
                        radiusX: 7.5,
                        radiusY: 7.5,
                    },
                    brush,
                );
                let act = if is_pen {
                    UiAction::SelectPenColor(idx)
                } else {
                    UiAction::SelectHighlightColor(idx)
                };
                self.layout.hit_regions.push(HitRegion {
                    rect: dot_rect,
                    action: act,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_thumbnail_drawer(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &mut AppState,
        palette: &ThemePalette,
        pdf_color_mode: PdfColorMode,
        color_tag: u8,
        win_w: f32,
        win_h: f32,
        top_offset: f32,
    ) {
        let side = state.settings().sidebar_side;
        let sb_offset = 14.0 + (SIDEBAR_W + 10.0) * state.sidebar_anim;
        let drawer_w = THUMB_DRAWER_W * state.thumbs_anim;
        let drawer_x = match side {
            SidebarSide::Left => sb_offset,
            SidebarSide::Right => win_w - sb_offset - drawer_w,
        };
        let drawer_y = top_offset + 14.0;
        let drawer_h = (win_h - top_offset - 28.0).max(160.0);
        let drawer_rect = mk_rect(drawer_x, drawer_y, drawer_x + drawer_w, drawer_y + drawer_h);
        self.layout.thumb_drawer_rect = drawer_rect;

        let rr = D2D1_ROUNDED_RECT {
            rect: drawer_rect,
            radiusX: 13.0,
            radiusY: 13.0,
        };
        brush.SetColor(&palette.surface.to_d2d());
        rt.FillRoundedRectangle(&rr, brush);
        brush.SetColor(&palette.border.to_d2d());
        rt.DrawRoundedRectangle(&rr, brush, 1.0, None);

        rt.PushAxisAlignedClip(&drawer_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

        let header_h = 38.0;
        let active_idx = state.active_doc;
        let page_count = state.docs[active_idx].page_count();
        let doc_id = state.docs[active_idx].id;
        let rotation = state.docs[active_idx].rotation;
        let annot_rev = state.docs[active_idx].annot_revision;
        let cur_page = state.docs[active_idx].current_page_index(win_w, (win_h - top_offset).max(1.0));

        self.draw_str(
            rt,
            brush,
            &format!("Pages ({})", page_count),
            &self.fmt_body,
            mk_rect(drawer_x + 14.0, drawer_y + 4.0, drawer_x + drawer_w - 14.0, drawer_y + header_h),
            palette.text_primary,
        );
        brush.SetColor(&palette.border.with_alpha(0.6).to_d2d());
        rt.DrawLine(
            Vector2::new(drawer_x + 10.0, drawer_y + header_h ),
            Vector2::new(drawer_x + drawer_w - 10.0, drawer_y + header_h ),
            brush,
            1.0,
            None,
        );

        let list_top = drawer_y + header_h + 6.0;
        let list_h = (drawer_h - header_h - 12.0).max(40.0);
        let total_list_h = (page_count as f32) * THUMB_ITEM_H;
        let max_scroll = (total_list_h - list_h).max(0.0);
        state.thumbs_scroll_y = state.thumbs_scroll_y.clamp(0.0, max_scroll);

        // Strict virtualization: ONLY compute and render thumbnails currently scrolled into view
        let first_vis = ((state.thumbs_scroll_y / THUMB_ITEM_H).floor().max(0.0) as usize)
            .min(page_count.saturating_sub(1));
        let vis_slots = ((list_h / THUMB_ITEM_H).ceil() as usize) + 2;
        let last_vis = (first_vis + vis_slots).min(page_count);

        let list_clip = mk_rect(drawer_x + 2.0, list_top, drawer_x + drawer_w - 2.0, drawer_y + drawer_h - 4.0);
        rt.PushAxisAlignedClip(&list_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

        for pi in first_vis..last_vis {
            let item_y = list_top + (pi as f32) * THUMB_ITEM_H - state.thumbs_scroll_y;
            let card = mk_rect(
                drawer_x + 14.0,
                item_y + 4.0,
                drawer_x + THUMB_DRAWER_W - 14.0,
                item_y + THUMB_ITEM_H - 6.0,
            );
            let is_cur = pi == cur_page;
            let hovered = rect_contains(card, state.cursor_x, state.cursor_y);

            let card_rr = D2D1_ROUNDED_RECT {
                rect: card,
                radiusX: 9.0,
                radiusY: 9.0,
            };
            if is_cur || hovered {
                brush.SetColor(
                    &(if is_cur {
                        palette.accent_soft
                    } else {
                        palette.surface_hover
                    })
                    .to_d2d(),
                );
                rt.FillRoundedRectangle(&card_rr, brush);
            }
            if is_cur {
                brush.SetColor(&palette.accent.to_d2d());
                rt.DrawRoundedRectangle(&card_rr, brush, 1.5, None);
            }

            // Lazily render compact thumbnail bitmap into the 768 KB thumb_cache
            let api = state.api.clone();
            let (pw, ph) = state.docs[active_idx].ensure_page_size(&api, pi);
            let max_tw = 88.0f32;
            let max_th = 104.0f32;
            let sc = (max_tw / pw.max(1.0)).min(max_th / ph.max(1.0));
            let tw = (pw * sc).round().max(16.0) as u32;
            let th = (ph * sc).round().max(16.0) as u32;

            let key = CacheKey {
                doc_id,
                page_index: pi,
                full_w: tw,
                full_h: th,
                width: tw,
                height: th,
                tile_x: -1,
                tile_y: -1,
                rotation,
                color_mode_tag: color_tag,
                annot_revision: annot_rev,
            };

            let bmp = if let Some(cached) = state.thumb_cache.get(&key) {
                Some(cached)
            } else {
                let render_ok = if let Ok(pdf) = state.docs[active_idx].ensure_doc(&api) {
                    pdf.render_page_tile_bgra_into(
                        pi,
                        tw,
                        th,
                        0,
                        0,
                        tw,
                        th,
                        rotation,
                        false,
                        &mut self.scratch_bgra,
                    )
                    .is_ok()
                } else {
                    false
                };
                if render_ok {
                    state.docs[active_idx].strips_rendered_since_recycle += 1;
                    apply_pdf_color_mode(&mut self.scratch_bgra, pdf_color_mode, palette.is_dark);
                    if let Some(uploaded) = Self::upload_bitmap(rt, &self.scratch_bgra, tw, th) {
                        state.thumb_cache.insert(key, uploaded.clone(), tw, th);
                        Some(uploaded)
                    } else {
                        None
                    }
                } else {
                    None
                }
            };

            let disp_sc = (132.0 / (tw as f32).max(1.0)).min(126.0 / (th as f32).max(1.0));
            let dw = (tw as f32) * disp_sc;
            let dh = (th as f32) * disp_sc;
            let img_x = card.left + ((card.right - card.left) - dw) * 0.5;
            let img_y = card.top + 8.0 + (126.0 - dh) * 0.5;
            let img_rect = mk_rect(img_x, img_y, img_x + dw, img_y + dh);

            if let Some(bitmap) = bmp {
                rt.DrawBitmap(
                    &bitmap,
                    Some(&img_rect),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            } else {
                brush.SetColor(&palette.surface_elevated.to_d2d());
                rt.FillRectangle(&img_rect, brush);
            }
            brush.SetColor(&palette.border.with_alpha(0.6).to_d2d());
            rt.DrawRectangle(&img_rect, brush, 1.0, None);

            // Page number label under thumbnail
            self.draw_str(
                rt,
                brush,
                &format!("{}", pi + 1),
                &self.fmt_small_center,
                mk_rect(card.left, card.bottom - 24.0, card.right, card.bottom - 4.0),
                if is_cur {
                    palette.accent_hover
                } else {
                    palette.text_secondary
                },
            );

            self.layout.hit_regions.push(HitRegion {
                rect: card,
                action: UiAction::JumpToPage(pi),
            });
        }

        rt.PopAxisAlignedClip();
        rt.PopAxisAlignedClip();
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_dynamic_island(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &mut AppState,
        palette: &ThemePalette,
        pdf_color_mode: PdfColorMode,
        win_w: f32,
        top_offset: f32,
    ) {
        let count = state.docs.len();
        if count <= 1 {
            return;
        }
        let card_h = 182.0;
        let gap = 12.0;
        let pad = 14.0;
        let (target_rect, card_w) = dynamic_island_metrics(count, win_w, top_offset);
        self.layout.island_panel_rect = target_rect;

        let panel_w = target_rect.right - target_rect.left;
        let panel_h = target_rect.bottom - target_rect.top;
        let t = state.island_anim.clamp(0.0, 1.0);
        let title_w = (self.layout.title_hit_rect.right - self.layout.title_hit_rect.left)
            .clamp(80.0, panel_w);
        let anim_w = title_w + (panel_w - title_w) * t;
        let anim_h = (panel_h * t).max(10.0);
        let panel_x = (win_w - anim_w) * 0.5;
        let panel_y = target_rect.top; // Flush to bottom of titlebar (zero gap)
        let panel_rect = mk_rect(panel_x, panel_y, panel_x + anim_w, panel_y + anim_h);

        // Clip at `panel_y` so the panel's top edge connects seamlessly flush to the title bar
        // while keeping smooth rounded bottom corners.
        let flush_clip = mk_rect(0.0, panel_y, win_w, panel_y + anim_h + 24.0);
        rt.PushAxisAlignedClip(&flush_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

        // Soft drop shadow (only below the title bar)
        let shadow_rr = D2D1_ROUNDED_RECT {
            rect: mk_rect(panel_x, panel_y - 12.0, panel_x + anim_w, panel_y + anim_h + 9.0),
            radiusX: 16.0,
            radiusY: 16.0,
        };
        brush.SetColor(&palette.page_shadow.with_alpha(0.42 * t).to_d2d());
        rt.FillRoundedRectangle(&shadow_rr, brush);

        let panel_rr = D2D1_ROUNDED_RECT {
            rect: mk_rect(panel_x, panel_y - 16.0, panel_x + anim_w, panel_y + anim_h),
            radiusX: 16.0,
            radiusY: 16.0,
        };
        brush.SetColor(&palette.surface_elevated.with_alpha(0.98 * t).to_d2d());
        rt.FillRoundedRectangle(&panel_rr, brush);
        brush.SetColor(&palette.border.with_alpha(t).to_d2d());
        rt.DrawRoundedRectangle(&panel_rr, brush, 1.2, None);

        if t < 0.35 {
            rt.PopAxisAlignedClip();
            return;
        }

        rt.PushAxisAlignedClip(&panel_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

        let total_cards_w = (count as f32) * card_w + ((count - 1) as f32) * gap;
        let start_x = panel_x + ((anim_w - total_cards_w) * 0.5).max(pad);
        let card_y = panel_y + pad;

        for idx in 0..count {
            let cx = start_x + (idx as f32) * (card_w + gap);
            let card = mk_rect(cx, card_y, cx + card_w, card_y + card_h);
            let is_selected = if state.island_ctrl_held {
                idx == state.island_selected
            } else {
                idx == state.active_doc
            };
            let hovered = rect_contains(card, state.cursor_x, state.cursor_y);

            let card_rr = D2D1_ROUNDED_RECT {
                rect: card,
                radiusX: 11.0,
                radiusY: 11.0,
            };
            let bg = if is_selected {
                palette.accent_soft
            } else if hovered {
                palette.surface_hover
            } else {
                palette.surface
            };
            brush.SetColor(&bg.with_alpha(t).to_d2d());
            rt.FillRoundedRectangle(&card_rr, brush);

            if is_selected {
                brush.SetColor(&palette.accent.with_alpha(t).to_d2d());
                rt.DrawRoundedRectangle(&card_rr, brush, 2.0, None);
            } else {
                brush.SetColor(&palette.border.with_alpha(0.6 * t).to_d2d());
                rt.DrawRoundedRectangle(&card_rr, brush, 1.0, None);
            }

            // Lazily render & cache a single tiny ~72x88 thumbnail (~25 KB) per open PDF
            if state.docs[idx].switcher_thumb.is_none() && state.docs[idx].page_count() > 0 {
                let api = state.api.clone();
                let pi = state.docs[idx].current_page_index(win_w, 800.0);
                let (pw, ph) = state.docs[idx].ensure_page_size(&api, pi);
                let sc = (72.0 / pw.max(1.0)).min(88.0 / ph.max(1.0));
                let tw = (pw * sc).round().max(16.0) as u32;
                let th = (ph * sc).round().max(16.0) as u32;
                let rot = state.docs[idx].rotation;
                let ok = if let Ok(pdf) = state.docs[idx].ensure_doc(&api) {
                    pdf.render_page_tile_bgra_into(
                        pi,
                        tw,
                        th,
                        0,
                        0,
                        tw,
                        th,
                        rot,
                        false,
                        &mut self.scratch_bgra,
                    )
                    .is_ok()
                } else {
                    false
                };
                if ok {
                    apply_pdf_color_mode(&mut self.scratch_bgra, pdf_color_mode, palette.is_dark);
                    state.docs[idx].switcher_thumb = Self::upload_bitmap(rt, &self.scratch_bgra, tw, th);
                }
                // Re-park background PDFs immediately so Dynamic Island keeps 0 MB PDFium overhead
                if idx != state.active_doc {
                    state.docs[idx].park_handle();
                }
            }

            if let Some(thumb) = &state.docs[idx].switcher_thumb {
                let sz = thumb.GetSize();
                let max_img_w = (card_w - 24.0).max(48.0);
                let sc = (max_img_w / sz.width.max(1.0)).min(126.0 / sz.height.max(1.0));
                let dw = sz.width * sc;
                let dh = sz.height * sc;
                let ix = cx + (card_w - dw) * 0.5;
                let iy = card_y + 10.0 + (126.0 - dh) * 0.5;
                let dst = mk_rect(ix, iy, ix + dw, iy + dh);
                rt.DrawBitmap(thumb, Some(&dst), t, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                brush.SetColor(&palette.border.with_alpha(0.6 * t).to_d2d());
                rt.DrawRectangle(&dst, brush, 1.0, None);
            }

            // Filename at the bottom of the card
            let title = &state.docs[idx].title;
            self.draw_str(
                rt,
                brush,
                title,
                &self.fmt_small_center,
                mk_rect(cx + 8.0, card.bottom - 34.0, card.right - 8.0, card.bottom - 8.0),
                if is_selected {
                    palette.text_primary.with_alpha(t)
                } else {
                    palette.text_secondary.with_alpha(t)
                },
            );

            // Card click action
            self.layout.hit_regions.push(HitRegion {
                rect: card,
                action: UiAction::SwitchDoc(idx),
            });

            // Subtle close (×) pill on hover in top-right corner of card
            let close_btn = mk_rect(card.right - 24.0, card.top + 6.0, card.right - 6.0, card.top + 24.0);
            if hovered {
                let c_hov = rect_contains(close_btn, state.cursor_x, state.cursor_y);
                let c_rr = D2D1_ROUNDED_RECT {
                    rect: close_btn,
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                brush.SetColor(
                    &(if c_hov {
                        palette.danger
                    } else {
                        palette.surface_active
                    })
                    .to_d2d(),
                );
                rt.FillRoundedRectangle(&c_rr, brush);
                let bx = (close_btn.left + close_btn.right) * 0.5;
                let by = (close_btn.top + close_btn.bottom) * 0.5;
                brush.SetColor(&Color::from_hex(0xFFFFFF).to_d2d());
                rt.DrawLine(
                    Vector2::new(bx - 3.5, by - 3.5 ),
                    Vector2::new(bx + 3.5, by + 3.5 ),
                    brush,
                    1.3,
                    None,
                );
                rt.DrawLine(
                    Vector2::new(bx + 3.5, by - 3.5 ),
                    Vector2::new(bx - 3.5, by + 3.5 ),
                    brush,
                    1.3,
                    None,
                );
                self.layout.hit_regions.push(HitRegion {
                    rect: close_btn,
                    action: UiAction::CloseDoc(idx),
                });
            }
        }

        rt.PopAxisAlignedClip();
        rt.PopAxisAlignedClip();
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_search_bar(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &AppState,
        palette: &ThemePalette,
        win_w: f32,
        top_offset: f32,
    ) {
        let bar_w = 356.0;
        let bar_h = 42.0;
        let bar_x = match state.settings().sidebar_side {
            SidebarSide::Left => win_w - bar_w - 18.0,
            SidebarSide::Right => 18.0,
        };
        let bar_y = top_offset + 14.0;
        let bar_rect = mk_rect(bar_x, bar_y, bar_x + bar_w, bar_y + bar_h);
        self.layout.search_bar_rect = bar_rect;

        let rr = D2D1_ROUNDED_RECT {
            rect: bar_rect,
            radiusX: 11.0,
            radiusY: 11.0,
        };
        brush.SetColor(&palette.surface_elevated.to_d2d());
        rt.FillRoundedRectangle(&rr, brush);
        brush.SetColor(&palette.border.to_d2d());
        rt.DrawRoundedRectangle(&rr, brush, 1.1, None);

        // Dedicated clickable input field so clicking it ALWAYS focuses typing
        let input_box = mk_rect(bar_x + 7.0, bar_y + 6.0, bar_x + 198.0, bar_y + bar_h - 6.0);
        let inp_rr = D2D1_ROUNDED_RECT {
            rect: input_box,
            radiusX: 7.0,
            radiusY: 7.0,
        };
        brush.SetColor(&palette.canvas_bg.to_d2d());
        rt.FillRoundedRectangle(&inp_rr, brush);
        brush.SetColor(
            &(if state.search_focused {
                palette.accent
            } else {
                palette.border
            })
            .to_d2d(),
        );
        rt.DrawRoundedRectangle(&inp_rr, brush, if state.search_focused { 1.4 } else { 1.0 }, None);

        self.layout.hit_regions.push(HitRegion {
            rect: input_box,
            action: UiAction::FocusSearch,
        });

        let input_text_r = mk_rect(input_box.left + 8.0, input_box.top, input_box.right - 6.0, input_box.bottom);
        let (text, col) = if state.search_query.is_empty() {
            if state.search_focused {
                ("| Search in PDF…".to_string(), palette.text_muted)
            } else {
                ("Click to search…".to_string(), palette.text_muted)
            }
        } else if state.search_focused {
            (format!("{}|", state.search_query), palette.text_primary)
        } else {
            (state.search_query.clone(), palette.text_primary)
        };
        self.draw_str(rt, brush, &text, &self.fmt_body, input_text_r, col);

        // Live match count / searching progress
        let count_str = if let Some(doc) = state.current_doc() {
            if state.search_query.trim().is_empty() {
                String::new()
            } else if state.is_searching() {
                if doc.search_matches.is_empty() {
                    "…".to_string()
                } else {
                    format!("{}/{}…", doc.search_cursor + 1, doc.search_matches.len())
                }
            } else if doc.search_matches.is_empty() {
                "0/0".to_string()
            } else {
                format!("{}/{}", doc.search_cursor + 1, doc.search_matches.len())
            }
        } else {
            String::new()
        };
        self.draw_str(
            rt,
            brush,
            &count_str,
            &self.fmt_small_right,
            mk_rect(bar_x + 200.0, bar_y + 4.0, bar_x + 262.0, bar_y + bar_h - 4.0),
            palette.text_secondary,
        );

        // Prev / Next / Close buttons
        let btns = [
            (mk_rect(bar_x + 268.0, bar_y + 7.0, bar_x + 294.0, bar_y + 35.0), "↑", UiAction::SearchPrev),
            (mk_rect(bar_x + 296.0, bar_y + 7.0, bar_x + 322.0, bar_y + 35.0), "↓", UiAction::SearchNext),
            (mk_rect(bar_x + 324.0, bar_y + 7.0, bar_x + 350.0, bar_y + 35.0), "×", UiAction::CloseSearch),
        ];
        for (r, lbl, act) in btns {
            if rect_contains(r, state.cursor_x, state.cursor_y) {
                brush.SetColor(&palette.surface_hover.to_d2d());
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: r,
                        radiusX: 6.0,
                        radiusY: 6.0,
                    },
                    brush,
                );
            }
            self.draw_str(rt, brush, lbl, &self.fmt_body_center, r, palette.text_primary);
            self.layout.hit_regions.push(HitRegion {
                rect: r,
                action: act,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_modal(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &AppState,
        palette: &ThemePalette,
        win_w: f32,
        win_h: f32,
    ) {
        // Dim backdrop
        let full = mk_rect(0.0, 0.0, win_w, win_h);
        brush.SetColor(&Color::rgba(0.0, 0.0, 0.0, 0.48).to_d2d());
        rt.FillRectangle(&full, brush);
        self.layout.hit_regions.push(HitRegion {
            rect: full,
            action: UiAction::CloseModal,
        });

        match state.modal {
            ActiveModal::Settings => self.draw_settings_modal(rt, brush, state, palette, win_w, win_h),
            ActiveModal::PrintExtract => self.draw_print_modal(rt, brush, state, palette, win_w, win_h),
            ActiveModal::None => {}
        }
    }

    unsafe fn draw_settings_modal(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &AppState,
        palette: &ThemePalette,
        win_w: f32,
        win_h: f32,
    ) {
        let mw = 520.0f32.min(win_w - 40.0);
        let mh = 432.0f32.min(win_h - 40.0);
        let mx = (win_w - mw) * 0.5;
        let my = (win_h - mh) * 0.5;
        let mr = mk_rect(mx, my, mx + mw, my + mh);
        self.layout.modal_rect = mr;

        // Absorb backdrop clicks inside modal card
        let rr = D2D1_ROUNDED_RECT {
            rect: mr,
            radiusX: 16.0,
            radiusY: 16.0,
        };
        brush.SetColor(&palette.surface_elevated.to_d2d());
        rt.FillRoundedRectangle(&rr, brush);
        brush.SetColor(&palette.border.to_d2d());
        rt.DrawRoundedRectangle(&rr, brush, 1.2, None);

        // Header
        self.draw_str(
            rt,
            brush,
            "Settings",
            &self.fmt_heading,
            mk_rect(mx + 22.0, my + 18.0, mx + mw - 60.0, my + 44.0),
            palette.text_primary,
        );
        let close_r = mk_rect(mx + mw - 44.0, my + 14.0, mx + mw - 14.0, my + 44.0);
        if rect_contains(close_r, state.cursor_x, state.cursor_y) {
            brush.SetColor(&palette.surface_hover.to_d2d());
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: close_r,
                    radiusX: 8.0,
                    radiusY: 8.0,
                },
                brush,
            );
        }
        self.draw_str(rt, brush, "×", &self.fmt_heading, mk_rect(close_r.left + 9.0, close_r.top + 4.0, close_r.right, close_r.bottom), palette.text_secondary);
        self.layout.hit_regions.push(HitRegion {
            rect: close_r,
            action: UiAction::CloseModal,
        });

        let mut y = my + 58.0;

        // Section 1: App Theme
        self.draw_str(
            rt,
            brush,
            "App Theme (Non-OLED Soft Palette)",
            &self.fmt_small,
            mk_rect(mx + 22.0, y, mx + mw - 22.0, y + 18.0),
            palette.text_secondary,
        );
        y += 24.0;
        let btn_w = (mw - 44.0 - 24.0) / 4.0;
        for (i, &preset) in ThemePreset::ALL.iter().enumerate() {
            let bx = mx + 22.0 + (i as f32) * (btn_w + 8.0);
            let r = mk_rect(bx, y, bx + btn_w, y + 34.0);
            let active = state.settings().theme == preset;
            self.draw_choice_pill(rt, brush, state, palette, r, preset.label(), active, UiAction::SetTheme(preset));
        }
        y += 50.0;

        // Section 2: PDF Page Color Mode
        self.draw_str(
            rt,
            brush,
            "PDF Page Dark Mode & Paper Theme",
            &self.fmt_small,
            mk_rect(mx + 22.0, y, mx + mw - 22.0, y + 18.0),
            palette.text_secondary,
        );
        y += 24.0;
        let p_btn_w = (mw - 44.0 - 16.0) / 3.0;
        for (i, &mode) in PdfColorMode::ALL.iter().enumerate() {
            let col = i % 3;
            let row = i / 3;
            let bx = mx + 22.0 + (col as f32) * (p_btn_w + 8.0);
            let by = y + (row as f32) * 40.0;
            let r = mk_rect(bx, by, bx + p_btn_w, by + 32.0);
            let active = state.settings().pdf_color_mode == mode;
            self.draw_choice_pill(rt, brush, state, palette, r, mode.label(), active, UiAction::SetPdfColorMode(mode));
        }
        y += 94.0;

        // Section 3: Floating Sidebar & Reading Behavior
        self.draw_str(
            rt,
            brush,
            "Floating Sidebar & Navigation",
            &self.fmt_small,
            mk_rect(mx + 22.0, y, mx + mw - 22.0, y + 18.0),
            palette.text_secondary,
        );
        y += 24.0;
        let half_w = (mw - 44.0 - 10.0) * 0.5;
        let q_w = (half_w - 6.0) * 0.5;
        self.draw_choice_pill(
            rt,
            brush,
            state,
            palette,
            mk_rect(mx + 22.0, y, mx + 22.0 + q_w, y + 32.0),
            "Dock Left",
            state.settings().sidebar_side == SidebarSide::Left,
            UiAction::SetSidebarSide(SidebarSide::Left),
        );
        self.draw_choice_pill(
            rt,
            brush,
            state,
            palette,
            mk_rect(mx + 22.0 + q_w + 6.0, y, mx + 22.0 + half_w, y + 32.0),
            "Dock Right",
            state.settings().sidebar_side == SidebarSide::Right,
            UiAction::SetSidebarSide(SidebarSide::Right),
        );
        self.draw_choice_pill(
            rt,
            brush,
            state,
            palette,
            mk_rect(mx + 22.0 + half_w + 10.0, y, mx + mw - 22.0, y + 32.0),
            if state.settings().sidebar_auto_hide {
                "Auto-Hide Sidebar: ON"
            } else {
                "Auto-Hide Sidebar: OFF"
            },
            state.settings().sidebar_auto_hide,
            UiAction::ToggleAutoHide,
        );
        y += 48.0;

        // Section 4: Windows Default PDF Handler & File Explorer PDF Icon
        let is_reg = registry::is_registered();
        self.draw_str(
            rt,
            brush,
            if is_reg {
                "Default PDF Handler  ·  File Icon Registered (HKCU)"
            } else {
                "Default PDF Handler  ·  Register .pdf Icon (No Admin Needed)"
            },
            &self.fmt_small,
            mk_rect(mx + 22.0, y, mx + mw - 22.0, y + 18.0),
            palette.text_secondary,
        );
        y += 24.0;

        let reg_btn = mk_rect(mx + 22.0, y, mx + mw - 144.0, y + 36.0);
        let reg_hov = rect_contains(reg_btn, state.cursor_x, state.cursor_y);
        brush.SetColor(
            &(if reg_hov {
                palette.accent_hover
            } else {
                palette.accent
            })
            .to_d2d(),
        );
        rt.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: reg_btn,
                radiusX: 9.0,
                radiusY: 9.0,
            },
            brush,
        );
        self.draw_str(
            rt,
            brush,
            "Register .pdf Icon & Set as Default",
            &self.fmt_body_center,
            reg_btn,
            Color::from_hex(0xF5F7FA),
        );
        self.layout.hit_regions.push(HitRegion {
            rect: reg_btn,
            action: UiAction::RegisterDefaultApp,
        });

        let unreg_btn = mk_rect(mx + mw - 134.0, y, mx + mw - 22.0, y + 36.0);
        self.draw_choice_pill(
            rt,
            brush,
            state,
            palette,
            unreg_btn,
            "Unregister",
            false,
            UiAction::UnregisterDefaultApp,
        );
    }

    unsafe fn draw_print_modal(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &AppState,
        palette: &ThemePalette,
        win_w: f32,
        win_h: f32,
    ) {
        let mw = 460.0f32.min(win_w - 40.0);
        let mh = 266.0;
        let mx = (win_w - mw) * 0.5;
        let my = (win_h - mh) * 0.5;
        let mr = mk_rect(mx, my, mx + mw, my + mh);
        self.layout.modal_rect = mr;

        let rr = D2D1_ROUNDED_RECT {
            rect: mr,
            radiusX: 16.0,
            radiusY: 16.0,
        };
        brush.SetColor(&palette.surface_elevated.to_d2d());
        rt.FillRoundedRectangle(&rr, brush);
        brush.SetColor(&palette.border.to_d2d());
        rt.DrawRoundedRectangle(&rr, brush, 1.2, None);

        let total = state.current_doc().map(|d| d.page_count()).unwrap_or(0);
        self.draw_str(
            rt,
            brush,
            "Print / Save Page Range",
            &self.fmt_heading,
            mk_rect(mx + 22.0, my + 18.0, mx + mw - 22.0, my + 44.0),
            palette.text_primary,
        );
        self.draw_str(
            rt,
            brush,
            &format!("Enter pages or ranges (1–{}), e.g. 1-5, 8, 12-20 (blank = All)", total),
            &self.fmt_small,
            mk_rect(mx + 22.0, my + 52.0, mx + mw - 22.0, my + 72.0),
            palette.text_secondary,
        );

        // Input box
        let inp = mk_rect(mx + 22.0, my + 80.0, mx + mw - 22.0, my + 118.0);
        brush.SetColor(&palette.canvas_bg.to_d2d());
        rt.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: inp,
                radiusX: 9.0,
                radiusY: 9.0,
            },
            brush,
        );
        brush.SetColor(&palette.accent.to_d2d());
        rt.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: inp,
                radiusX: 9.0,
                radiusY: 9.0,
            },
            brush,
            1.4,
            None,
        );
        let range_disp = if state.print_range_buf.is_empty() {
            "All pages|".to_string()
        } else {
            format!("{}|", state.print_range_buf)
        };
        self.draw_str(
            rt,
            brush,
            &range_disp,
            &self.fmt_body,
            mk_rect(inp.left + 12.0, inp.top, inp.right - 12.0, inp.bottom),
            if state.print_range_buf.is_empty() {
                palette.text_muted
            } else {
                palette.text_primary
            },
        );

        // Quick preset pills
        self.draw_choice_pill(
            rt,
            brush,
            state,
            palette,
            mk_rect(mx + 22.0, my + 130.0, mx + 126.0, my + 160.0),
            "All Pages",
            state.print_range_buf.is_empty(),
            UiAction::PrintRangeAll,
        );
        self.draw_choice_pill(
            rt,
            brush,
            state,
            palette,
            mk_rect(mx + 134.0, my + 130.0, mx + 256.0, my + 160.0),
            "Current Page",
            false,
            UiAction::PrintRangeCurrent,
        );

        // Primary action: Save selected pages directly to a new PDF file
        let save_btn = mk_rect(mx + 22.0, my + 196.0, mx + mw * 0.5 + 18.0, my + 236.0);
        let sh = rect_contains(save_btn, state.cursor_x, state.cursor_y);
        brush.SetColor(&(if sh { palette.accent_hover } else { palette.accent }).to_d2d());
        rt.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: save_btn,
                radiusX: 10.0,
                radiusY: 10.0,
            },
            brush,
        );
        self.draw_str(
            rt,
            brush,
            "Save as New PDF…",
            &self.fmt_body_center,
            save_btn,
            Color::from_hex(0xF5F7FA),
        );
        self.layout.hit_regions.push(HitRegion {
            rect: save_btn,
            action: UiAction::ExtractRangeToPdf,
        });

        // Secondary action: Print to Windows printer
        let prt_btn = mk_rect(mx + mw * 0.5 + 28.0, my + 196.0, mx + mw - 22.0, my + 236.0);
        self.draw_choice_pill(
            rt,
            brush,
            state,
            palette,
            prt_btn,
            "Print to Printer…",
            false,
            UiAction::PrintToPhysicalPrinter,
        );
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_choice_pill(
        &mut self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &AppState,
        palette: &ThemePalette,
        rect: D2D_RECT_F,
        label: &str,
        active: bool,
        action: UiAction,
    ) {
        let hovered = rect_contains(rect, state.cursor_x, state.cursor_y);
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: 8.0,
            radiusY: 8.0,
        };
        let fill = if active {
            palette.accent_soft
        } else if hovered {
            palette.surface_hover
        } else {
            palette.surface
        };
        brush.SetColor(&fill.to_d2d());
        rt.FillRoundedRectangle(&rr, brush);
        brush.SetColor(
            &(if active {
                palette.accent
            } else {
                palette.border
            })
            .to_d2d(),
        );
        rt.DrawRoundedRectangle(&rr, brush, if active { 1.4 } else { 1.0 }, None);

        self.draw_str(
            rt,
            brush,
            label,
            &self.fmt_small_center,
            rect,
            if active {
                palette.text_primary
            } else {
                palette.text_secondary
            },
        );
        self.layout.hit_regions.push(HitRegion {
            rect,
            action,
        });
    }

    unsafe fn draw_tooltip(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        state: &AppState,
        palette: &ThemePalette,
        anchor: D2D_RECT_F,
        text: &str,
        win_w: f32,
    ) {
        let tw = (text.len() as f32 * 6.8 + 20.0).clamp(64.0, 276.0);
        let th = 26.0;
        let cy = (anchor.top + anchor.bottom) * 0.5;
        let x = match state.settings().sidebar_side {
            SidebarSide::Left => (anchor.right + 12.0).min(win_w - tw - 10.0),
            SidebarSide::Right => (anchor.left - tw - 12.0).max(10.0),
        };
        let r = mk_rect(x, cy - th * 0.5, x + tw, cy + th * 0.5);
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: 7.0,
            radiusY: 7.0,
        };
        brush.SetColor(&palette.surface_elevated.to_d2d());
        rt.FillRoundedRectangle(&rr, brush);
        brush.SetColor(&palette.border.to_d2d());
        rt.DrawRoundedRectangle(&rr, brush, 1.0, None);
        self.draw_str(rt, brush, text, &self.fmt_small_center, r, palette.text_primary);
    }

    unsafe fn draw_toast(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        palette: &ThemePalette,
        msg: &str,
        win_w: f32,
        win_h: f32,
    ) {
        let tw = (msg.len() as f32 * 7.2 + 34.0).clamp(130.0, 440.0);
        let th = 34.0;
        let r = mk_rect((win_w - tw) * 0.5, win_h - th - 22.0, (win_w + tw) * 0.5, win_h - 22.0);
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: 10.0,
            radiusY: 10.0,
        };
        brush.SetColor(&palette.surface_elevated.to_d2d());
        rt.FillRoundedRectangle(&rr, brush);
        brush.SetColor(&palette.accent.with_alpha(0.8).to_d2d());
        rt.DrawRoundedRectangle(&rr, brush, 1.2, None);
        self.draw_str(rt, brush, msg, &self.fmt_small_center, r, palette.text_primary);
    }

    unsafe fn draw_str(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        color: Color,
    ) {
        if text.is_empty() {
            return;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        brush.SetColor(&color.to_d2d());
        rt.DrawText(
            &wide,
            fmt,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }

    /// Crisp procedural vector icons for the floating sidebar (zero external font/image dependencies).
    unsafe fn draw_sidebar_icon(
        &self,
        rt: &ID2D1HwndRenderTarget,
        brush: &ID2D1SolidColorBrush,
        rect: D2D_RECT_F,
        icon: SidebarIcon,
        color: Color,
    ) {
        let cx = (rect.left + rect.right) * 0.5;
        let cy = (rect.top + rect.bottom) * 0.5;
        brush.SetColor(&color.to_d2d());
        let st = Some(&self.round_stroke);
        let pt = |x: f32, y: f32| Vector2::new(x, y);

        match icon {
            SidebarIcon::CollapseLeft => {
                rt.DrawLine(pt(cx + 2.0, cy - 5.0), pt(cx - 3.0, cy), brush, 1.6, st);
                rt.DrawLine(pt(cx - 3.0, cy), pt(cx + 2.0, cy + 5.0), brush, 1.6, st);
                rt.DrawLine(pt(cx - 6.0, cy - 5.5), pt(cx - 6.0, cy + 5.5), brush, 1.5, st);
            }
            SidebarIcon::CollapseRight => {
                rt.DrawLine(pt(cx - 2.0, cy - 5.0), pt(cx + 3.0, cy), brush, 1.6, st);
                rt.DrawLine(pt(cx + 3.0, cy), pt(cx - 2.0, cy + 5.0), brush, 1.6, st);
                rt.DrawLine(pt(cx + 6.0, cy - 5.5), pt(cx + 6.0, cy + 5.5), brush, 1.5, st);
            }
            SidebarIcon::ExpandRight => {
                rt.DrawLine(pt(cx - 2.0, cy - 5.0), pt(cx + 3.0, cy), brush, 1.6, st);
                rt.DrawLine(pt(cx + 3.0, cy), pt(cx - 2.0, cy + 5.0), brush, 1.6, st);
                rt.DrawLine(pt(cx - 6.0, cy - 5.5), pt(cx - 6.0, cy + 5.5), brush, 1.5, st);
            }
            SidebarIcon::ExpandLeft => {
                rt.DrawLine(pt(cx + 2.0, cy - 5.0), pt(cx - 3.0, cy), brush, 1.6, st);
                rt.DrawLine(pt(cx - 3.0, cy), pt(cx + 2.0, cy + 5.0), brush, 1.6, st);
                rt.DrawLine(pt(cx + 6.0, cy - 5.5), pt(cx + 6.0, cy + 5.5), brush, 1.5, st);
            }
            SidebarIcon::Open => {
                rt.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: mk_rect(cx - 7.0, cy - 5.0, cx + 7.0, cy + 6.0),
                        radiusX: 2.0,
                        radiusY: 2.0,
                    },
                    brush,
                    1.4,
                    st,
                );
                rt.DrawLine(pt(cx - 7.0, cy - 2.0), pt(cx - 1.0, cy - 2.0), brush, 1.4, st);
                rt.DrawLine(pt(cx - 1.0, cy - 2.0), pt(cx + 1.0, cy - 5.0), brush, 1.4, st);
            }
            SidebarIcon::Thumbnails => {
                for (dx, dy) in [(-5.5, -5.5), (1.0, -5.5), (-5.5, 1.0), (1.0, 1.0)] {
                    rt.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: mk_rect(cx + dx, cy + dy, cx + dx + 4.5, cy + dy + 4.5),
                            radiusX: 1.0,
                            radiusY: 1.0,
                        },
                        brush,
                        1.3,
                        None,
                    );
                }
            }
            SidebarIcon::CursorText => {
                rt.DrawLine(pt(cx, cy - 6.5), pt(cx, cy + 6.5), brush, 1.5, st);
                rt.DrawLine(pt(cx - 3.5, cy - 6.5), pt(cx + 3.5, cy - 6.5), brush, 1.5, st);
                rt.DrawLine(pt(cx - 3.5, cy + 6.5), pt(cx + 3.5, cy + 6.5), brush, 1.5, st);
            }
            SidebarIcon::TextHighlight => {
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: mk_rect(cx - 7.0, cy - 3.0, cx + 7.0, cy + 4.0),
                        radiusX: 2.0,
                        radiusY: 2.0,
                    },
                    brush,
                );
                rt.DrawLine(pt(cx - 5.0, cy + 6.5), pt(cx + 5.0, cy + 6.5), brush, 1.6, st);
            }
            SidebarIcon::FreehandHighlight => {
                rt.DrawLine(pt(cx - 6.0, cy + 4.0), pt(cx - 1.0, cy - 3.0), brush, 3.0, st);
                rt.DrawLine(pt(cx - 1.0, cy - 3.0), pt(cx + 3.0, cy + 1.0), brush, 3.0, st);
                rt.DrawLine(pt(cx + 3.0, cy + 1.0), pt(cx + 6.5, cy - 4.0), brush, 3.0, st);
            }
            SidebarIcon::Pen => {
                rt.DrawLine(pt(cx - 5.5, cy + 5.5), pt(cx + 5.5, cy - 5.5), brush, 1.8, st);
                rt.DrawLine(pt(cx - 5.5, cy + 5.5), pt(cx - 2.0, cy + 5.5), brush, 1.5, st);
                rt.DrawLine(pt(cx + 2.5, cy - 5.5), pt(cx + 5.5, cy - 2.5), brush, 1.5, st);
            }
            SidebarIcon::Eraser => {
                rt.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: mk_rect(cx - 6.5, cy - 4.0, cx + 6.5, cy + 4.0),
                        radiusX: 2.0,
                        radiusY: 2.0,
                    },
                    brush,
                    1.5,
                    None,
                );
                rt.DrawLine(pt(cx - 1.0, cy - 4.0), pt(cx - 1.0, cy + 4.0), brush, 1.4, None);
                rt.DrawLine(pt(cx - 6.0, cy + 6.5), pt(cx + 6.0, cy + 6.5), brush, 1.3, st);
            }
            SidebarIcon::ZoomIn => {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(cx - 1.5, cy - 1.5),
                        radiusX: 5.5,
                        radiusY: 5.5,
                    },
                    brush,
                    1.4,
                    None,
                );
                rt.DrawLine(pt(cx + 2.5, cy + 2.5), pt(cx + 6.5, cy + 6.5), brush, 1.6, st);
                rt.DrawLine(pt(cx - 4.0, cy - 1.5), pt(cx + 1.0, cy - 1.5), brush, 1.3, st);
                rt.DrawLine(pt(cx - 1.5, cy - 4.0), pt(cx - 1.5, cy + 1.0), brush, 1.3, st);
            }
            SidebarIcon::ZoomOut => {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(cx - 1.5, cy - 1.5),
                        radiusX: 5.5,
                        radiusY: 5.5,
                    },
                    brush,
                    1.4,
                    None,
                );
                rt.DrawLine(pt(cx + 2.5, cy + 2.5), pt(cx + 6.5, cy + 6.5), brush, 1.6, st);
                rt.DrawLine(pt(cx - 4.0, cy - 1.5), pt(cx + 1.0, cy - 1.5), brush, 1.3, st);
            }
            SidebarIcon::FitMode => {
                rt.DrawLine(pt(cx - 6.5, cy), pt(cx + 6.5, cy), brush, 1.4, st);
                rt.DrawLine(pt(cx - 6.5, cy), pt(cx - 3.5, cy - 3.0), brush, 1.4, st);
                rt.DrawLine(pt(cx - 6.5, cy), pt(cx - 3.5, cy + 3.0), brush, 1.4, st);
                rt.DrawLine(pt(cx + 6.5, cy), pt(cx + 3.5, cy - 3.0), brush, 1.4, st);
                rt.DrawLine(pt(cx + 6.5, cy), pt(cx + 3.5, cy + 3.0), brush, 1.4, st);
            }
            SidebarIcon::TwoPage => {
                rt.DrawRectangle(&mk_rect(cx - 7.0, cy - 5.5, cx - 1.0, cy + 5.5), brush, 1.3, None);
                rt.DrawRectangle(&mk_rect(cx + 1.0, cy - 5.5, cx + 7.0, cy + 5.5), brush, 1.3, None);
            }
            SidebarIcon::Rotate => {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(cx, cy),
                        radiusX: 5.5,
                        radiusY: 5.5,
                    },
                    brush,
                    1.4,
                    None,
                );
                rt.DrawLine(pt(cx + 3.0, cy - 6.5), pt(cx + 6.5, cy - 3.0), brush, 1.5, st);
                rt.DrawLine(pt(cx + 6.5, cy - 3.0), pt(cx + 2.5, cy - 2.0), brush, 1.5, st);
            }
            SidebarIcon::Search => {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(cx - 1.5, cy - 1.5),
                        radiusX: 5.2,
                        radiusY: 5.2,
                    },
                    brush,
                    1.5,
                    None,
                );
                rt.DrawLine(pt(cx + 2.2, cy + 2.2), pt(cx + 6.5, cy + 6.5), brush, 1.7, st);
            }
            SidebarIcon::Print => {
                rt.DrawRectangle(&mk_rect(cx - 4.5, cy - 6.5, cx + 4.5, cy - 2.0), brush, 1.3, None);
                rt.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: mk_rect(cx - 7.0, cy - 2.0, cx + 7.0, cy + 4.0),
                        radiusX: 1.5,
                        radiusY: 1.5,
                    },
                    brush,
                    1.3,
                    None,
                );
                rt.DrawRectangle(&mk_rect(cx - 4.0, cy + 1.5, cx + 4.0, cy + 6.5), brush, 1.3, None);
            }
            SidebarIcon::Save => {
                rt.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: mk_rect(cx - 6.0, cy - 6.0, cx + 6.0, cy + 6.0),
                        radiusX: 1.8,
                        radiusY: 1.8,
                    },
                    brush,
                    1.4,
                    None,
                );
                rt.DrawRectangle(&mk_rect(cx - 3.0, cy - 6.0, cx + 2.5, cy - 1.5), brush, 1.2, None);
                rt.DrawRectangle(&mk_rect(cx - 3.5, cy + 1.5, cx + 3.5, cy + 6.0), brush, 1.2, None);
            }
            SidebarIcon::Fullscreen => {
                let d = 6.0;
                let a = 3.0;
                // 4 corners
                rt.DrawLine(pt(cx - d, cy - d), pt(cx - a, cy - d), brush, 1.5, st);
                rt.DrawLine(pt(cx - d, cy - d), pt(cx - d, cy - a), brush, 1.5, st);
                rt.DrawLine(pt(cx + d, cy - d), pt(cx + a, cy - d), brush, 1.5, st);
                rt.DrawLine(pt(cx + d, cy - d), pt(cx + d, cy - a), brush, 1.5, st);
                rt.DrawLine(pt(cx - d, cy + d), pt(cx - a, cy + d), brush, 1.5, st);
                rt.DrawLine(pt(cx - d, cy + d), pt(cx - d, cy + a), brush, 1.5, st);
                rt.DrawLine(pt(cx + d, cy + d), pt(cx + a, cy + d), brush, 1.5, st);
                rt.DrawLine(pt(cx + d, cy + d), pt(cx + d, cy + a), brush, 1.5, st);
            }
            SidebarIcon::Settings => {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(cx, cy),
                        radiusX: 3.0,
                        radiusY: 3.0,
                    },
                    brush,
                    1.5,
                    None,
                );
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: pt(cx, cy),
                        radiusX: 6.2,
                        radiusY: 6.2,
                    },
                    brush,
                    1.3,
                    None,
                );
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum SidebarIcon {
    CollapseLeft,
    CollapseRight,
    ExpandRight,
    ExpandLeft,
    Open,
    Thumbnails,
    CursorText,
    TextHighlight,
    FreehandHighlight,
    Pen,
    Eraser,
    ZoomIn,
    ZoomOut,
    FitMode,
    TwoPage,
    Rotate,
    Search,
    Print,
    Save,
    Fullscreen,
    Settings,
}

fn norm_to_screen(nr: NormRect, sx: f32, sy: f32, w: f32, h: f32) -> D2D_RECT_F {
    mk_rect(
        sx + nr.x0.min(nr.x1) * w,
        sy + nr.y0.min(nr.y1) * h,
        sx + nr.x0.max(nr.x1) * w,
        sy + nr.y0.max(nr.y1) * h,
    )
}

fn unrot_pt_to_screen(
    ux: f32,
    uy: f32,
    rotation: u8,
    sx: f32,
    sy: f32,
    w: f32,
    h: f32,
) -> Vector2 {
    let (rx, ry) = match rotation % 4 {
        0 => (ux, uy),
        1 => (1.0 - uy, ux),
        2 => (1.0 - ux, 1.0 - uy),
        _ => (uy, 1.0 - ux),
    };
    Vector2::new(sx + rx * w, sy + ry * h)
}
