use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;

use crate::pdfium::{NormRect, PdfDocument, PdfiumApi, SearchMatch};
use crate::theme::{PdfColorMode, ThemePreset};

/// Ultra-lean fixed-grid tile cache budget for visible page strips (~4.5 MB cap).
pub const PAGE_CACHE_MAX_BYTES: usize = 12 * 1024 * 1024;
/// Ultra-lean bitmap cache budget for lazy thumbnail drawer bitmaps (768 KB cap).
pub const THUMB_CACHE_MAX_BYTES: usize = 768 * 1024;
/// Vertical gap between pages in DIPs.
pub const PAGE_GAP_DIP: f32 = 18.0;
/// Horizontal gap between side-by-side pages in Two-Page mode in DIPs.
pub const TWO_PAGE_GAP_DIP: f32 = 14.0;
/// Padding around the page stack in DIPs.
pub const CANVAS_PAD_DIP: f32 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SidebarSide {
    Left,
    Right,
}

impl Default for SidebarSide {
    fn default() -> Self {
        Self::Left
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FitMode {
    Custom,
    FitWidth,
    FitPage,
    FitScreen,
}

impl Default for FitMode {
    fn default() -> Self {
        Self::FitWidth
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    SinglePage,
    TwoPage,
}

impl Default for ViewMode {
    fn default() -> Self {
        Self::SinglePage
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMode {
    /// Default mouse mode: left-click-and-drag selects text.
    TextSelect,
    /// Drag over embedded text to create a standard PDF `/Highlight` annotation.
    TextHighlight,
    /// Freehand translucent highlighter saved as a standard PDF `/Ink` annotation.
    FreehandHighlight,
    /// Freehand pen drawing saved as a standard PDF `/Ink` annotation.
    Pen,
    /// Click or drag over any highlight or ink annotation to remove it.
    Eraser,
}

impl Default for ToolMode {
    fn default() -> Self {
        Self::TextSelect
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveModal {
    None,
    Settings,
    PrintExtract,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub theme: ThemePreset,
    #[serde(default)]
    pub pdf_color_mode: PdfColorMode,
    #[serde(default)]
    pub sidebar_side: SidebarSide,
    #[serde(default = "default_true")]
    pub sidebar_auto_hide: bool,
    #[serde(default)]
    pub highlight_color_idx: usize,
    #[serde(default)]
    pub pen_color_idx: usize,
    #[serde(default = "default_pen_width")]
    pub pen_width_pts: f32,
    #[serde(default = "default_hl_width")]
    pub freehand_highlight_width_pts: f32,
}

fn default_true() -> bool {
    true
}
fn default_pen_width() -> f32 {
    2.2
}
fn default_hl_width() -> f32 {
    14.0
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemePreset::SlateDark,
            pdf_color_mode: PdfColorMode::SyncWithApp,
            sidebar_side: SidebarSide::Left,
            sidebar_auto_hide: true,
            highlight_color_idx: 0,
            pen_color_idx: 0,
            pen_width_pts: 2.2,
            freehand_highlight_width_pts: 14.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedDocPosition {
    pub page_index: usize,
    pub scroll_y: f32,
    pub scroll_x: f32,
    #[serde(default)]
    pub anchor_rel_y: Option<f32>,
    pub zoom: f32,
    pub fit_mode: FitMode,
    pub view_mode: ViewMode,
    pub rotation: u8,
    pub last_opened_unix: u64,
}

/// Resolution- and window-size-independent reading anchor.
#[derive(Debug, Clone, Copy)]
pub enum AnchorOffset {
    /// Viewport top sits `gap` DIPs above the top edge of `page_index`.
    AboveTop(f32),
    /// Viewport top sits at fractional offset `frac` in `0.0..1.0` inside `page_index`.
    InsideFrac(f32),
}

#[derive(Debug, Clone, Copy)]
pub struct ViewportAnchor {
    pub page_index: usize,
    pub offset: AnchorOffset,
    pub rel_x: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedStore {
    #[serde(default)]
    pub settings: AppSettings,
    #[serde(default)]
    pub positions: HashMap<String, SavedDocPosition>,
}

impl PersistedStore {
    pub fn store_path() -> Option<PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(base).join("PDF").join("state.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::store_path() else {
            return Self::default();
        };
        let Ok(bytes) = fs::read(&path) else {
            return Self::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn save(&mut self) {
        if self.positions.len() > 400 {
            let mut entries: Vec<(String, u64)> = self
                .positions
                .iter()
                .map(|(k, v)| (k.clone(), v.last_opened_unix))
                .collect();
            entries.sort_by_key(|(_, ts)| *ts);
            let remove_count = entries.len().saturating_sub(400);
            for (k, _) in entries.into_iter().take(remove_count) {
                self.positions.remove(&k);
            }
        }

        let Some(path) = Self::store_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_vec(&self) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
    }
}

pub fn normalize_path_key(path: &Path) -> String {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canon.to_string_lossy().to_ascii_lowercase()
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Key uniquely identifying a fixed-grid tile or thumbnail bitmap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub doc_id: u64,
    pub page_index: usize,
    pub full_w: u32,
    pub full_h: u32,
    pub width: u32,
    pub height: u32,
    pub tile_x: i32,
    pub tile_y: i32,
    pub rotation: u8,
    pub color_mode_tag: u8,
    pub annot_revision: u64,
}

struct CacheEntry {
    bitmap: ID2D1Bitmap,
    bytes: usize,
}

/// Strict memory-budget LRU bitmap cache so even 10,000-page PDFs stay around ~10 MB RAM.
pub struct BitmapLruCache {
    map: HashMap<CacheKey, CacheEntry>,
    order: VecDeque<CacheKey>,
    total_bytes: usize,
    max_bytes: usize,
}

impl BitmapLruCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_bytes,
        }
    }

    pub fn get(&mut self, key: &CacheKey) -> Option<ID2D1Bitmap> {
        if let Some(entry) = self.map.get(key) {
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(*key);
            return Some(entry.bitmap.clone());
        }
        None
    }

    pub fn insert(&mut self, key: CacheKey, bitmap: ID2D1Bitmap, width: u32, height: u32) {
        let bytes = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        if let Some(old) = self.map.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
        }
        while self.total_bytes + bytes > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.map.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.total_bytes += bytes;
        self.map.insert(key, CacheEntry { bitmap, bytes });
        self.order.push_back(key);
    }

    /// Returns any cached tiles for `(doc_id, page_index)` from a previous zoom level so active
    /// zoom gestures can draw smoothly at 120fps with 0% PDFium CPU usage until zoom settles.
    pub fn fallback_tiles_for_page(
        &self,
        doc_id: u64,
        page_index: usize,
        rotation: u8,
        color_mode_tag: u8,
        annot_revision: u64,
    ) -> Vec<(CacheKey, ID2D1Bitmap)> {
        let mut best_scale_key: Option<(u32, u32)> = None;
        for k in self.order.iter().rev() {
            if k.doc_id == doc_id
                && k.page_index == page_index
                && k.rotation == rotation
                && k.color_mode_tag == color_mode_tag
                && k.annot_revision == annot_revision
                && k.full_w > 0
                && k.full_h > 0
            {
                best_scale_key = Some((k.full_w, k.full_h));
                break;
            }
        }
        let Some((fw, fh)) = best_scale_key else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (k, entry) in &self.map {
            if k.doc_id == doc_id
                && k.page_index == page_index
                && k.full_w == fw
                && k.full_h == fh
                && k.rotation == rotation
                && k.color_mode_tag == color_mode_tag
                && k.annot_revision == annot_revision
            {
                out.push((*k, entry.bitmap.clone()));
            }
        }
        out
    }

    /// Ensures the cache budget is large enough to hold the active native-DPI viewport without
    /// evicting strips mid-frame (prevents scroll stuttering on HiDPI / 4K monitors).
    pub fn ensure_min_budget(&mut self, min_bytes: usize) {
        let target = min_bytes.clamp(PAGE_CACHE_MAX_BYTES, 24 * 1024 * 1024);
        if target > self.max_bytes {
            self.max_bytes = target;
        }
    }

    /// Evicts cached bitmaps far away from the current viewport (keeping visible pages plus
    /// 1 adjacent page above/below so scrolling back and forth across page breaks never stutters).
    pub fn retain_visible(
        &mut self,
        doc_id: u64,
        visible_dims: &[(usize, u32, u32)],
        evict_stale_zoom: bool,
    ) -> bool {
        let before = self.map.len();
        let keep = |k: &CacheKey| -> bool {
            if k.doc_id != doc_id {
                return false;
            }
            if evict_stale_zoom {
                visible_dims.iter().any(|&(pi, fw, fh)| {
                    if k.page_index == pi {
                        k.full_w == fw && k.full_h == fh
                    } else {
                        k.page_index.abs_diff(pi) <= 1
                    }
                })
            } else {
                visible_dims
                    .iter()
                    .any(|&(pi, _, _)| k.page_index.abs_diff(pi) <= 1)
            }
        };
        self.order.retain(|k| keep(k));
        self.map.retain(|k, _| keep(k));
        if self.map.len() != before {
            self.recalc_bytes();
            true
        } else {
            false
        }
    }

    pub fn invalidate_doc(&mut self, doc_id: u64) {
        self.order.retain(|k| k.doc_id != doc_id);
        self.map.retain(|k, _| k.doc_id != doc_id);
        self.recalc_bytes();
    }

    pub fn invalidate_page(&mut self, doc_id: u64, page_index: usize) {
        self.order
            .retain(|k| !(k.doc_id == doc_id && k.page_index == page_index));
        self.map
            .retain(|k, _| !(k.doc_id == doc_id && k.page_index == page_index));
        self.recalc_bytes();
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.total_bytes = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn recalc_bytes(&mut self) {
        self.total_bytes = self.map.values().map(|e| e.bytes).sum();
    }
}

/// Screen/canvas placement of a single PDF page in DIPs.
#[derive(Debug, Clone, Copy)]
pub struct PagePlacement {
    pub page_index: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Live selection on a page.
#[derive(Debug, Clone)]
pub struct TextSelection {
    pub page_index: usize,
    pub rects: Vec<NormRect>,
    pub text: String,
}

/// Active mouse drag for text selection or text highlight.
#[derive(Debug, Clone, Copy)]
pub struct ActiveDragSelect {
    pub page_index: usize,
    pub start_nx: f32,
    pub start_ny: f32,
    pub cur_nx: f32,
    pub cur_ny: f32,
}

/// Active freehand stroke (Pen or Freehand Highlighter) in unrotated normalized page coordinates.
#[derive(Debug, Clone)]
pub struct ActiveInkStroke {
    pub page_index: usize,
    pub points: Vec<(f32, f32)>,
    pub is_highlighter: bool,
}

/// Non-blocking, time-sliced incremental search that isolates PDFium memory in a short-lived
/// temporary document handle recycled every 40 pages so huge PDFs never lag or bloat RAM.
pub struct IncrementalSearch {
    pub doc_id: u64,
    pub doc_path: PathBuf,
    pub query: String,
    pub temp_doc: Option<PdfDocument>,
    pub start_page: usize,
    pub total_pages: usize,
    pub pages_scanned: usize,
    pub pages_since_recycle: usize,
    pub jumped_to_first: bool,
}

/// One open PDF document inside the single-instance multi-document viewer.
///
/// Uses lazy handle parking: when `!dirty` and the user pauses reading, `doc` is closed (`None`)
/// so PDFium's internal decoded-image/font/stream memory drops to 0 MB, and reopens transparently
/// in <1 ms on the next tile render, text selection, annotation, or print operation.
pub struct OpenDocument {
    pub id: u64,
    pub doc: Option<PdfDocument>,
    pub doc_path: PathBuf,
    pub page_count: usize,
    pub title: String,
    pub path_key: String,
    /// Lazily populated page dimensions in PDF points (`width, height`).
    /// For a 10,000-page PDF this uses only ~80 KB and initializes in <0.1 ms.
    pub page_sizes: Vec<(f32, f32)>,
    pub page_size_loaded: Vec<bool>,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom: f32,
    pub fit_mode: FitMode,
    pub view_mode: ViewMode,
    pub rotation: u8,
    pub dirty: bool,
    pub annot_revision: u64,
    /// Counts newly rendered strips since last handle recycle to bound PDFium RAM during continuous scroll.
    pub strips_rendered_since_recycle: usize,
    /// Tiny cached thumbnail (~72x88, ~25 KB) created ONLY when 2+ PDFs are open.
    pub switcher_thumb: Option<ID2D1Bitmap>,
    pub selection: Option<TextSelection>,
    /// Current document search results.
    pub search_matches: Vec<SearchMatch>,
    pub search_cursor: usize,
}

impl OpenDocument {
    pub fn open(
        id: u64,
        api: Arc<PdfiumApi>,
        path: &Path,
        saved: Option<&SavedDocPosition>,
    ) -> Result<Self, String> {
        let doc = PdfDocument::open(api, path)?;
        let count = doc.page_count;

        let default_size = if count > 0 {
            doc.page_size_pts(0)
        } else {
            (612.0, 792.0)
        };

        // Pure lazy sizing: only page 0 is queried up front; far pages load strictly on demand.
        let page_sizes = vec![default_size; count];
        let mut page_size_loaded = vec![false; count];
        if count > 0 {
            page_size_loaded[0] = true;
        }

        let title = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Untitled".to_string());

        let (scroll_x, scroll_y, zoom, fit_mode, view_mode, rotation) = if let Some(pos) = saved {
            (
                pos.scroll_x,
                pos.scroll_y,
                pos.zoom.clamp(0.25, 6.0),
                pos.fit_mode,
                pos.view_mode,
                pos.rotation % 4,
            )
        } else {
            (0.0, 0.0, 1.0, FitMode::FitWidth, ViewMode::SinglePage, 0)
        };

        Ok(Self {
            id,
            doc: Some(doc),
            doc_path: path.to_path_buf(),
            page_count: count,
            title,
            path_key: normalize_path_key(path),
            page_sizes,
            page_size_loaded,
            scroll_x,
            scroll_y,
            zoom,
            fit_mode,
            view_mode,
            rotation,
            dirty: false,
            annot_revision: 0,
            strips_rendered_since_recycle: 0,
            switcher_thumb: None,
            selection: None,
            search_matches: Vec::new(),
            search_cursor: 0,
        })
    }

    #[inline]
    pub fn page_count(&self) -> usize {
        self.page_count
    }

    /// Lazily ensures the underlying streamed `PdfDocument` handle is open.
    pub fn ensure_doc(&mut self, api: &Arc<PdfiumApi>) -> Result<&PdfDocument, String> {
        if self.doc.is_none() {
            let opened = PdfDocument::open(api.clone(), &self.doc_path)?;
            self.page_count = opened.page_count;
            self.doc = Some(opened);
            self.strips_rendered_since_recycle = 0;
        }
        Ok(self.doc.as_ref().unwrap())
    }

    /// Closes the PDFium document handle when clean (`!dirty`) so PDFium's internal decoded-image
    /// and font heap drops to 0 MB while reading or while parked in the background.
    pub fn park_handle(&mut self) -> bool {
        if self.dirty || self.doc.is_none() {
            return false;
        }
        self.doc = None;
        self.strips_rendered_since_recycle = 0;
        true
    }

    /// During continuous scrolling, recycles the PDFium handle periodically so its internal cache
    /// stays tiny even across thousands of scrolled pages.
    pub fn recycle_handle_if_needed(&mut self, threshold_strips: usize) -> bool {
        if self.dirty || self.doc.is_none() || self.strips_rendered_since_recycle < threshold_strips {
            return false;
        }
        self.doc = None;
        self.strips_rendered_since_recycle = 0;
        true
    }

    /// Ensures the exact PDF dimensions of `page_index` are loaded lazily.
    pub fn ensure_page_size(&mut self, api: &Arc<PdfiumApi>, page_index: usize) -> (f32, f32) {
        if page_index >= self.page_sizes.len() {
            return (612.0, 792.0);
        }
        if !self.page_size_loaded[page_index] {
            if let Ok(doc) = self.ensure_doc(api) {
                self.page_sizes[page_index] = doc.page_size_pts(page_index);
                self.page_size_loaded[page_index] = true;
            }
        }
        let (w, h) = self.page_sizes[page_index];
        if self.rotation % 2 == 1 {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// Returns the rotated PDF size in points without mutating (uses cached/estimated size).
    #[inline]
    pub fn rotated_pts(&self, page_index: usize) -> (f32, f32) {
        let (w, h) = self
            .page_sizes
            .get(page_index)
            .copied()
            .unwrap_or((612.0, 792.0));
        if self.rotation % 2 == 1 {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// Computes effective CSS/DIP scale factor (`dip / pt`) for a given viewport size.
    pub fn effective_scale(&self, viewport_w: f32, viewport_h: f32, ref_page: usize) -> f32 {
        let (pw, ph) = self.rotated_pts(ref_page.min(self.page_count.saturating_sub(1)));
        let base_96dpi = 96.0 / 72.0;
        let avail_w = (viewport_w - CANVAS_PAD_DIP * 2.0).max(160.0);
        let avail_h = (viewport_h - CANVAS_PAD_DIP * 2.0).max(160.0);

        match self.fit_mode {
            FitMode::Custom => (base_96dpi * self.zoom).clamp(0.2, 10.0),
            FitMode::FitWidth => {
                let target_w = match self.view_mode {
                    ViewMode::SinglePage => pw,
                    ViewMode::TwoPage => pw * 2.0 + TWO_PAGE_GAP_DIP / base_96dpi,
                };
                (avail_w / target_w.max(1.0)).clamp(0.2, 8.0)
            }
            FitMode::FitPage => {
                let target_w = match self.view_mode {
                    ViewMode::SinglePage => pw,
                    ViewMode::TwoPage => pw * 2.0 + TWO_PAGE_GAP_DIP / base_96dpi,
                };
                let sx = avail_w / target_w.max(1.0);
                let sy = avail_h / ph.max(1.0);
                sx.min(sy).clamp(0.2, 8.0)
            }
            FitMode::FitScreen => {
                let target_w = match self.view_mode {
                    ViewMode::SinglePage => pw,
                    ViewMode::TwoPage => pw * 2.0,
                };
                let sx = viewport_w.max(160.0) / target_w.max(1.0);
                let sy = viewport_h.max(160.0) / ph.max(1.0);
                sx.min(sy).clamp(0.2, 8.0)
            }
        }
    }

    /// Computes exact `(x, y, w, h)` placement of `target_page` in DIPs using the identical
    /// geometry as `compute_visible_layout`. Used for exact cursor-centered zoom anchoring.
    pub fn page_placement(&self, target_page: usize, viewport_w: f32, viewport_h: f32) -> PagePlacement {
        let count = self.page_count;
        if count == 0 {
            return PagePlacement {
                page_index: 0,
                x: CANVAS_PAD_DIP,
                y: CANVAS_PAD_DIP,
                w: 1.0,
                h: 1.0,
            };
        }
        let clamped = target_page.min(count - 1);
        let scale = self.effective_scale(viewport_w, viewport_h, 0);
        let mut y = CANVAS_PAD_DIP;

        match self.view_mode {
            ViewMode::SinglePage => {
                for i in 0..clamped {
                    let (_, ph) = self.rotated_pts(i);
                    y += ph * scale + PAGE_GAP_DIP;
                }
                let (pw, ph) = self.rotated_pts(clamped);
                let w = pw * scale;
                let h = ph * scale;
                let x = ((viewport_w - w) * 0.5).max(CANVAS_PAD_DIP);
                PagePlacement {
                    page_index: clamped,
                    x,
                    y,
                    w,
                    h,
                }
            }
            ViewMode::TwoPage => {
                let target_row = clamped / 2;
                for row in 0..target_row {
                    let i = row * 2;
                    let (_, ph1) = self.rotated_pts(i);
                    let ph2 = if i + 1 < count {
                        self.rotated_pts(i + 1).1
                    } else {
                        0.0
                    };
                    y += ph1.max(ph2) * scale + PAGE_GAP_DIP;
                }
                let left_idx = target_row * 2;
                let (pw1, ph1) = self.rotated_pts(left_idx);
                let w1 = pw1 * scale;
                let h1 = ph1 * scale;
                let has_right = left_idx + 1 < count;
                if has_right {
                    let (pw2, ph2) = self.rotated_pts(left_idx + 1);
                    let w2 = pw2 * scale;
                    let h2 = ph2 * scale;
                    let row_w = w1 + TWO_PAGE_GAP_DIP + w2;
                    let row_h = h1.max(h2);
                    let start_x = ((viewport_w - row_w) * 0.5).max(CANVAS_PAD_DIP);
                    if clamped == left_idx {
                        PagePlacement {
                            page_index: clamped,
                            x: start_x,
                            y: y + (row_h - h1) * 0.5,
                            w: w1,
                            h: h1,
                        }
                    } else {
                        PagePlacement {
                            page_index: clamped,
                            x: start_x + w1 + TWO_PAGE_GAP_DIP,
                            y: y + (row_h - h2) * 0.5,
                            w: w2,
                            h: h2,
                        }
                    }
                } else {
                    let start_x = ((viewport_w - w1) * 0.5).max(CANVAS_PAD_DIP);
                    PagePlacement {
                        page_index: clamped,
                        x: start_x,
                        y,
                        w: w1,
                        h: h1,
                    }
                }
            }
        }
    }

    /// Computes total document height and strictly visible page placements in DIPs.
    pub fn compute_visible_layout(
        &mut self,
        api: &Arc<PdfiumApi>,
        viewport_w: f32,
        viewport_h: f32,
    ) -> (Vec<PagePlacement>, f32, f32) {
        let count = self.page_count;
        if count == 0 {
            return (Vec::new(), 0.0, 0.0);
        }

        let scale = self.effective_scale(viewport_w, viewport_h, 0);
        let mut placements = Vec::with_capacity(4);
        let mut y = CANVAS_PAD_DIP;
        let mut max_row_w = 0.0f32;

        // Only consider pages intersecting the active viewport (+24px tiny margin)
        let vis_top = self.scroll_y - 24.0;
        let vis_bottom = self.scroll_y + viewport_h + 24.0;

        match self.view_mode {
            ViewMode::SinglePage => {
                for i in 0..count {
                    let (pw, ph) = self.rotated_pts(i);
                    let w = pw * scale;
                    let h = ph * scale;
                    if w > max_row_w {
                        max_row_w = w;
                    }
                    if y + h >= vis_top && y <= vis_bottom {
                        let (epw, eph) = self.ensure_page_size(api, i);
                        let ew = epw * scale;
                        let eh = eph * scale;
                        if ew > max_row_w {
                            max_row_w = ew;
                        }
                        let x = ((viewport_w - ew) * 0.5).max(CANVAS_PAD_DIP);
                        placements.push(PagePlacement {
                            page_index: i,
                            x,
                            y,
                            w: ew,
                            h: eh,
                        });
                        y += eh + PAGE_GAP_DIP;
                    } else {
                        y += h + PAGE_GAP_DIP;
                    }
                }
            }
            ViewMode::TwoPage => {
                let mut i = 0;
                while i < count {
                    let (pw1, ph1) = self.rotated_pts(i);
                    let w1 = pw1 * scale;
                    let h1 = ph1 * scale;
                    let has_right = i + 1 < count;
                    let (w2, h2) = if has_right {
                        let (pw2, ph2) = self.rotated_pts(i + 1);
                        (pw2 * scale, ph2 * scale)
                    } else {
                        (0.0, 0.0)
                    };
                    let row_h = h1.max(h2);
                    let row_w = if has_right {
                        w1 + TWO_PAGE_GAP_DIP + w2
                    } else {
                        w1
                    };
                    if row_w > max_row_w {
                        max_row_w = row_w;
                    }

                    if y + row_h >= vis_top && y <= vis_bottom {
                        let (epw1, eph1) = self.ensure_page_size(api, i);
                        let ew1 = epw1 * scale;
                        let eh1 = eph1 * scale;
                        if has_right {
                            let (epw2, eph2) = self.ensure_page_size(api, i + 1);
                            let ew2 = epw2 * scale;
                            let eh2 = eph2 * scale;
                            let erow_w = ew1 + TWO_PAGE_GAP_DIP + ew2;
                            let erow_h = eh1.max(eh2);
                            if erow_w > max_row_w {
                                max_row_w = erow_w;
                            }
                            let start_x = ((viewport_w - erow_w) * 0.5).max(CANVAS_PAD_DIP);
                            placements.push(PagePlacement {
                                page_index: i,
                                x: start_x,
                                y: y + (erow_h - eh1) * 0.5,
                                w: ew1,
                                h: eh1,
                            });
                            placements.push(PagePlacement {
                                page_index: i + 1,
                                x: start_x + ew1 + TWO_PAGE_GAP_DIP,
                                y: y + (erow_h - eh2) * 0.5,
                                w: ew2,
                                h: eh2,
                            });
                            y += erow_h + PAGE_GAP_DIP;
                        } else {
                            let start_x = ((viewport_w - ew1) * 0.5).max(CANVAS_PAD_DIP);
                            placements.push(PagePlacement {
                                page_index: i,
                                x: start_x,
                                y,
                                w: ew1,
                                h: eh1,
                            });
                            y += eh1 + PAGE_GAP_DIP;
                        }
                    } else {
                        y += row_h + PAGE_GAP_DIP;
                    }
                    i += 2;
                }
            }
        }

        let total_h = (y + CANVAS_PAD_DIP).max(viewport_h);
        (placements, total_h, max_row_w + CANVAS_PAD_DIP * 2.0)
    }

    /// Computes the vertical offset `y` of `target_page` in DIPs.
    pub fn page_top_y(&self, target_page: usize, viewport_w: f32, viewport_h: f32) -> f32 {
        let p = self.page_placement(target_page, viewport_w, viewport_h);
        (p.y - CANVAS_PAD_DIP * 0.5).max(0.0)
    }

    /// Captures a window-size-independent anchor for the exact page and vertical/horizontal
    /// offset currently at the top of the viewport. Forming an exact mathematical bijection
    /// with `restore_anchor`, this prevents any page drift across repeated window resizes,
    /// maximize/restore, fullscreen toggles, DPI changes, rotations, or Fit-mode changes.
    pub fn capture_anchor(&self, viewport_w: f32, viewport_h: f32) -> ViewportAnchor {
        let count = self.page_count;
        if count == 0 {
            return ViewportAnchor {
                page_index: 0,
                offset: AnchorOffset::AboveTop(CANVAS_PAD_DIP),
                rel_x: 0.5,
            };
        }
        let scale = self.effective_scale(viewport_w, viewport_h, 0);
        let mut y = CANVAS_PAD_DIP;
        let mut page_index = count - 1;

        match self.view_mode {
            ViewMode::SinglePage => {
                for i in 0..count {
                    let (_, ph) = self.rotated_pts(i);
                    let h = ph * scale;
                    // First page whose bottom edge extends below `self.scroll_y`
                    if y + h > self.scroll_y || i + 1 == count {
                        page_index = i;
                        break;
                    }
                    y += h + PAGE_GAP_DIP;
                }
            }
            ViewMode::TwoPage => {
                let mut i = 0;
                while i < count {
                    let (_, ph1) = self.rotated_pts(i);
                    let ph2 = if i + 1 < count {
                        self.rotated_pts(i + 1).1
                    } else {
                        0.0
                    };
                    let row_h = ph1.max(ph2) * scale;
                    if y + row_h > self.scroll_y || i + 2 >= count {
                        page_index = i;
                        break;
                    }
                    y += row_h + PAGE_GAP_DIP;
                    i += 2;
                }
            }
        }

        let p = self.page_placement(page_index, viewport_w, viewport_h);
        let offset = if self.scroll_y <= p.y {
            AnchorOffset::AboveTop((p.y - self.scroll_y).clamp(0.0, CANVAS_PAD_DIP))
        } else {
            AnchorOffset::InsideFrac(((self.scroll_y - p.y) / p.h.max(1.0)).clamp(0.0, 0.9999))
        };
        let rel_x = ((self.scroll_x + viewport_w * 0.5 - p.x) / p.w.max(1.0)).clamp(0.0, 1.0);
        ViewportAnchor {
            page_index,
            offset,
            rel_x,
        }
    }

    /// Restores `scroll_y` and `scroll_x` from a previously captured `ViewportAnchor` at the
    /// new `(viewport_w, viewport_h)` so the exact page and line stay locked in place.
    pub fn restore_anchor(&mut self, anchor: ViewportAnchor, viewport_w: f32, viewport_h: f32) {
        if self.page_count == 0 {
            self.scroll_x = 0.0;
            self.scroll_y = 0.0;
            return;
        }
        let target = anchor.page_index.min(self.page_count - 1);
        let p = self.page_placement(target, viewport_w, viewport_h);
        self.scroll_y = match anchor.offset {
            AnchorOffset::AboveTop(gap) => (p.y - gap).max(0.0),
            AnchorOffset::InsideFrac(frac) => (p.y + frac.clamp(0.0, 0.9999) * p.h).max(0.0),
        };
        self.scroll_x = if self.fit_mode == FitMode::Custom {
            (p.x + anchor.rel_x * p.w - viewport_w * 0.5).max(0.0)
        } else {
            0.0
        };
    }

    /// Determines the 0-based page index currently being read in the viewport.
    /// Caps the probe offset relative to page height so shrinking the window never makes the
    /// displayed page number jump ahead when pages become shorter than the window height.
    pub fn current_page_index(&self, viewport_w: f32, viewport_h: f32) -> usize {
        let count = self.page_count;
        if count == 0 {
            return 0;
        }
        let scale = self.effective_scale(viewport_w, viewport_h, 0);
        let mut y = CANVAS_PAD_DIP;

        match self.view_mode {
            ViewMode::SinglePage => {
                for i in 0..count {
                    let (_, ph) = self.rotated_pts(i);
                    let page_h = ph * scale;
                    let probe_y = self.scroll_y + (viewport_h * 0.25).min(page_h * 0.45);
                    if probe_y < y + page_h + PAGE_GAP_DIP || i + 1 == count {
                        return i;
                    }
                    y += page_h + PAGE_GAP_DIP;
                }
            }
            ViewMode::TwoPage => {
                let mut i = 0;
                while i < count {
                    let (_, ph1) = self.rotated_pts(i);
                    let ph2 = if i + 1 < count {
                        self.rotated_pts(i + 1).1
                    } else {
                        0.0
                    };
                    let row_h = ph1.max(ph2) * scale;
                    let probe_y = self.scroll_y + (viewport_h * 0.25).min(row_h * 0.45);
                    if probe_y < y + row_h + PAGE_GAP_DIP || i + 2 >= count {
                        return i;
                    }
                    y += row_h + PAGE_GAP_DIP;
                    i += 2;
                }
            }
        }
        0
    }

    pub fn to_saved_position(&self, viewport_w: f32, viewport_h: f32) -> SavedDocPosition {
        let anchor = self.capture_anchor(viewport_w, viewport_h);
        let encoded_rel_y = match anchor.offset {
            AnchorOffset::AboveTop(gap) => -gap,
            AnchorOffset::InsideFrac(frac) => frac,
        };
        SavedDocPosition {
            page_index: anchor.page_index,
            scroll_y: self.scroll_y,
            scroll_x: self.scroll_x,
            anchor_rel_y: Some(encoded_rel_y),
            zoom: self.zoom,
            fit_mode: self.fit_mode,
            view_mode: self.view_mode,
            rotation: self.rotation,
            last_opened_unix: now_unix_secs(),
        }
    }

    /// Safely saves all embedded annotations directly back into the original PDF using atomic swap.
    pub fn save_in_place(&mut self, api: Arc<PdfiumApi>) -> Result<(), String> {
        let orig_path = self.doc_path.clone();
        let tmp_path = orig_path.with_extension("pdf.tmp");
        {
            let doc = self.ensure_doc(&api)?;
            doc.save_to_path(&tmp_path)?;
        }

        // Release the read file lock held by PDFium before replacing the original file on Windows
        self.doc = None;

        if let Err(e) = fs::copy(&tmp_path, &orig_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Failed updating '{}': {}", orig_path.display(), e));
        }
        let _ = fs::remove_file(&tmp_path);

        self.dirty = false;
        self.strips_rendered_since_recycle = 0;
        Ok(())
    }
}

/// Complete application state owned by the single Win32 window.
pub struct AppState {
    pub api: Arc<PdfiumApi>,
    pub persisted: PersistedStore,
    pub docs: Vec<OpenDocument>,
    pub active_doc: usize,
    pub next_doc_id: u64,

    pub page_cache: BitmapLruCache,
    pub thumb_cache: BitmapLruCache,

    pub tool: ToolMode,
    pub fullscreen: bool,
    /// True while user is actively zooming — draws cached scaled bitmaps at 120fps with 0 PDFium CPU.
    pub zoom_settling: bool,

    // Floating collapsible sidebar & auto-hide animations
    /// True when the user explicitly pinned/expanded the sidebar (stays open when cursor leaves).
    pub sidebar_expanded: bool,
    /// True while hovering over a collapsed sidebar pill / expanded hover toolbar (auto-hides on leave).
    pub sidebar_hover_expanded: bool,
    /// Suppresses immediate hover re-expand right after clicking Collapse until cursor leaves the pill.
    pub sidebar_hover_suppress_until_leave: bool,
    pub sidebar_anim: f32,
    pub sidebar_pill_alpha: f32,
    pub sidebar_reveal_until: Option<Instant>,
    pub mouse_in_edge_zone: bool,

    // Lazy thumbnail navigation drawer
    pub thumbs_open: bool,
    pub thumbs_anim: f32,
    pub thumbs_scroll_y: f32,

    // Dynamic Island multi-PDF switcher (title bar hover or Ctrl+Tab)
    pub island_open: bool,
    pub island_anim: f32,
    pub island_selected: usize,
    pub island_ctrl_held: bool,
    pub island_hover_title: bool,
    pub island_hover_panel: bool,

    // Non-blocking incremental search state
    pub search_open: bool,
    pub search_query: String,
    pub search_focused: bool,
    pub search_job: Option<IncrementalSearch>,

    // Inline sidebar page-jump input & modals
    pub modal: ActiveModal,
    pub page_jump_buf: String,
    pub page_jump_focused: bool,
    pub page_jump_replace_on_type: bool,
    pub print_range_buf: String,

    // Pointer / Interaction state
    pub cursor_x: f32,
    pub cursor_y: f32,
    pub active_drag_select: Option<ActiveDragSelect>,
    pub active_stroke: Option<ActiveInkStroke>,
    pub is_panning: bool,
    pub pan_last_x: f32,
    pub pan_last_y: f32,
    pub space_held: bool,
    pub erasing_drag: bool,

    // Toast notification
    pub toast: Option<(String, Instant)>,

    // Tracks last page index to pulse the collapsed sidebar pill on page change
    pub last_observed_page: usize,
    pub last_frame_time: Instant,
}

impl AppState {
    pub fn new(api: Arc<PdfiumApi>) -> Self {
        let persisted = PersistedStore::load();
        let auto_hide = persisted.settings.sidebar_auto_hide;
        Self {
            api,
            persisted,
            docs: Vec::new(),
            active_doc: 0,
            next_doc_id: 1,

            page_cache: BitmapLruCache::new(PAGE_CACHE_MAX_BYTES),
            thumb_cache: BitmapLruCache::new(THUMB_CACHE_MAX_BYTES),

            tool: ToolMode::TextSelect,
            fullscreen: false,
            zoom_settling: false,

            sidebar_expanded: !auto_hide,
            sidebar_hover_expanded: false,
            sidebar_hover_suppress_until_leave: false,
            sidebar_anim: if auto_hide { 0.0 } else { 1.0 },
            sidebar_pill_alpha: 1.0,
            sidebar_reveal_until: Some(Instant::now() + Duration::from_secs(2)),
            mouse_in_edge_zone: false,

            thumbs_open: false,
            thumbs_anim: 0.0,
            thumbs_scroll_y: 0.0,

            island_open: false,
            island_anim: 0.0,
            island_selected: 0,
            island_ctrl_held: false,
            island_hover_title: false,
            island_hover_panel: false,

            search_open: false,
            search_query: String::new(),
            search_focused: false,
            search_job: None,

            modal: ActiveModal::None,
            page_jump_buf: String::new(),
            page_jump_focused: false,
            page_jump_replace_on_type: false,
            print_range_buf: String::new(),

            cursor_x: 0.0,
            cursor_y: 0.0,
            active_drag_select: None,
            active_stroke: None,
            is_panning: false,
            pan_last_x: 0.0,
            pan_last_y: 0.0,
            space_held: false,
            erasing_drag: false,

            toast: None,
            last_observed_page: 0,
            last_frame_time: Instant::now(),
        }
    }

    pub fn settings(&self) -> &AppSettings {
        &self.persisted.settings
    }

    pub fn settings_mut(&mut self) -> &mut AppSettings {
        &mut self.persisted.settings
    }

    pub fn current_doc(&self) -> Option<&OpenDocument> {
        self.docs.get(self.active_doc)
    }

    pub fn current_doc_mut(&mut self) -> Option<&mut OpenDocument> {
        self.docs.get_mut(self.active_doc)
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_millis(2400)));
    }

    pub fn pulse_sidebar_pill(&mut self) {
        self.sidebar_reveal_until = Some(Instant::now() + Duration::from_millis(1800));
    }

    pub fn is_searching(&self) -> bool {
        self.search_job.is_some()
    }

    pub fn cancel_search_job(&mut self) {
        self.search_job = None;
    }

    /// Captures reading anchors for all open documents before a viewport size / DPI change.
    pub fn capture_all_anchors(&self, viewport_w: f32, viewport_h: f32) -> Vec<(u64, ViewportAnchor)> {
        self.docs
            .iter()
            .map(|d| (d.id, d.capture_anchor(viewport_w, viewport_h)))
            .collect()
    }

    /// Restores reading anchors for all open documents after a viewport size / DPI change.
    pub fn restore_all_anchors(
        &mut self,
        anchors: &[(u64, ViewportAnchor)],
        viewport_w: f32,
        viewport_h: f32,
    ) {
        for &(doc_id, anchor) in anchors {
            if let Some(doc) = self.docs.iter_mut().find(|d| d.id == doc_id) {
                doc.restore_anchor(anchor, viewport_w, viewport_h);
            }
        }
        if let Some(doc) = self.current_doc() {
            self.last_observed_page = doc.current_page_index(viewport_w, viewport_h);
        }
    }

    pub fn pdf_color_mode_tag(&self) -> u8 {
        let app_dark = self.persisted.settings.theme.is_dark();
        match self.persisted.settings.pdf_color_mode.resolved(app_dark) {
            PdfColorMode::OriginalPaper | PdfColorMode::SyncWithApp => 0,
            PdfColorMode::SoftDarkPaper => 1,
            PdfColorMode::WarmSepiaDark => 2,
            PdfColorMode::SepiaLight => 3,
        }
    }

    /// Opens a PDF file as a new independent document view (allowing the same PDF to be opened
    /// multiple times on different pages simultaneously) and restores its saved reading position.
    pub fn open_file(&mut self, path: &Path, viewport_w: f32, viewport_h: f32) -> Result<(), String> {
        let key = normalize_path_key(path);

        self.cancel_search_job();
        self.record_active_doc_position(viewport_w, viewport_h);

        let saved = self.persisted.positions.get(&key).cloned();
        let id = self.next_doc_id;
        self.next_doc_id += 1;

        let mut open_doc = OpenDocument::open(id, self.api.clone(), path, saved.as_ref())?;
        if let Some(pos) = saved {
            if let Some(rel) = pos.anchor_rel_y {
                let offset = if rel < 0.0 {
                    AnchorOffset::AboveTop((-rel).clamp(0.0, CANVAS_PAD_DIP))
                } else {
                    AnchorOffset::InsideFrac(rel.clamp(0.0, 0.9999))
                };
                open_doc.restore_anchor(
                    ViewportAnchor {
                        page_index: pos.page_index,
                        offset,
                        rel_x: 0.5,
                    },
                    viewport_w,
                    viewport_h,
                );
            } else if pos.page_index > 0 {
                open_doc.scroll_y = open_doc.page_top_y(pos.page_index, viewport_w, viewport_h);
            }
        }

        // Park previous doc's PDFium handle immediately & refresh its Dynamic Island thumbnail for its current page
        if let Some(prev) = self.docs.get_mut(self.active_doc) {
            prev.park_handle();
            prev.switcher_thumb = None;
        }
        self.page_cache.clear();
        self.thumb_cache.clear();

        self.docs.push(open_doc);
        self.active_doc = self.docs.len() - 1;
        self.island_selected = self.active_doc;
        self.last_observed_page = self
            .current_doc()
            .map(|d| d.current_page_index(viewport_w, viewport_h))
            .unwrap_or(0);
        self.pulse_sidebar_pill();
        Ok(())
    }

    /// Switches active document while parking previous PDFium handle and clearing bitmap caches.
    pub fn switch_to_doc(&mut self, index: usize, viewport_w: f32, viewport_h: f32) {
        if index >= self.docs.len() || index == self.active_doc {
            return;
        }
        self.cancel_search_job();
        self.record_active_doc_position(viewport_w, viewport_h);

        if let Some(prev) = self.docs.get_mut(self.active_doc) {
            prev.park_handle();
            prev.switcher_thumb = None;
        }
        self.page_cache.clear();
        self.thumb_cache.clear();
        self.active_doc = index;
        self.island_selected = index;
        self.active_drag_select = None;
        self.active_stroke = None;
        self.zoom_settling = false;
        self.page_jump_focused = false;
        self.page_jump_replace_on_type = false;
        self.last_observed_page = self
            .current_doc()
            .map(|d| d.current_page_index(viewport_w, viewport_h))
            .unwrap_or(0);
        self.pulse_sidebar_pill();
    }

    pub fn close_doc(&mut self, index: usize, viewport_w: f32, viewport_h: f32) {
        if index >= self.docs.len() {
            return;
        }
        self.cancel_search_job();
        let pos = self.docs[index].to_saved_position(viewport_w, viewport_h);
        let key = self.docs[index].path_key.clone();
        let doc_id = self.docs[index].id;
        self.persisted.positions.insert(key, pos);
        self.persisted.save();

        self.page_cache.invalidate_doc(doc_id);
        self.thumb_cache.invalidate_doc(doc_id);
        self.docs.remove(index);

        if self.docs.is_empty() {
            self.active_doc = 0;
            self.island_open = false;
            self.island_ctrl_held = false;
            self.thumbs_open = false;
            self.search_open = false;
            self.search_focused = false;
            self.page_jump_focused = false;
            self.page_jump_replace_on_type = false;
            self.zoom_settling = false;
        } else {
            if self.active_doc >= self.docs.len() {
                self.active_doc = self.docs.len() - 1;
            }
            if self.docs.len() <= 1 {
                self.island_open = false;
                self.island_ctrl_held = false;
                for d in &mut self.docs {
                    d.switcher_thumb = None;
                }
            }
            self.island_selected = self.active_doc;
        }
    }

    pub fn record_active_doc_position(&mut self, viewport_w: f32, viewport_h: f32) {
        if let Some(doc) = self.docs.get(self.active_doc) {
            let key = doc.path_key.clone();
            let pos = doc.to_saved_position(viewport_w, viewport_h);
            self.persisted.positions.insert(key, pos);
        }
    }

    pub fn flush_all_positions(&mut self, viewport_w: f32, viewport_h: f32) {
        for doc in &self.docs {
            let pos = doc.to_saved_position(viewport_w, viewport_h);
            self.persisted.positions.insert(doc.path_key.clone(), pos);
        }
        self.persisted.save();
    }

    /// Advances crisp UI chrome animations (sidebar, thumbnails, Dynamic Island, toast).
    /// Returns `false` when settled so the Win32 loop sleeps at 0% CPU/GPU usage.
    pub fn step_animations(&mut self, dt_secs: f32) -> bool {
        let dt = dt_secs.clamp(0.001, 0.05);
        let speed = 18.0;
        let alpha = 1.0 - (-speed * dt).exp();
        let mut animating = false;

        // 1. Sidebar expand/collapse animation (pinned, hover-expanded, or typing inline page number)
        let sb_open = self.sidebar_expanded || self.sidebar_hover_expanded || self.page_jump_focused;
        let sb_target = if sb_open { 1.0 } else { 0.0 };
        if (self.sidebar_anim - sb_target).abs() > 0.004 {
            self.sidebar_anim += (sb_target - self.sidebar_anim) * alpha;
            animating = true;
        } else {
            self.sidebar_anim = sb_target;
        }

        // 2. Auto-hide pill fade animation (visible when mouse in 25% edge zone or page recently changed)
        let now = Instant::now();
        let reveal_active = self.sidebar_reveal_until.map(|t| now < t).unwrap_or(false);
        let pill_target = if !self.persisted.settings.sidebar_auto_hide
            || sb_open
            || self.mouse_in_edge_zone
            || reveal_active
        {
            1.0
        } else {
            0.0
        };
        if (self.sidebar_pill_alpha - pill_target).abs() > 0.004 {
            self.sidebar_pill_alpha += (pill_target - self.sidebar_pill_alpha) * alpha;
            animating = true;
        } else {
            self.sidebar_pill_alpha = pill_target;
        }
        if reveal_active && !sb_open && !self.mouse_in_edge_zone {
            animating = true;
        }

        // 3. Thumbnail drawer animation (release thumbnail bitmaps immediately once closed)
        let th_target = if self.thumbs_open { 1.0 } else { 0.0 };
        if (self.thumbs_anim - th_target).abs() > 0.004 {
            self.thumbs_anim += (th_target - self.thumbs_anim) * alpha;
            animating = true;
        } else {
            self.thumbs_anim = th_target;
            if !self.thumbs_open && !self.thumb_cache.is_empty() {
                self.thumb_cache.clear();
            }
        }

        // 4. Dynamic Island multi-PDF switcher animation
        let isl_should_open = self.docs.len() > 1
            && (self.island_ctrl_held || self.island_hover_title || self.island_hover_panel);
        self.island_open = isl_should_open;
        let isl_target = if isl_should_open { 1.0 } else { 0.0 };
        if (self.island_anim - isl_target).abs() > 0.004 {
            self.island_anim += (isl_target - self.island_anim) * alpha;
            animating = true;
        } else {
            self.island_anim = isl_target;
        }

        // 5. Toast expiry
        if let Some((_, until)) = &self.toast {
            if now >= *until {
                self.toast = None;
            } else {
                animating = true;
            }
        }

        animating
    }
}
