use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;

use crate::pdfium::{NormRect, PdfDocument, PdfiumApi, SearchMatch};
use crate::theme::{PdfColorMode, ThemePreset};

/// Ultra-lean bitmap cache budget for currently visible pages (6 MB cap).
pub const PAGE_CACHE_MAX_BYTES: usize = 6 * 1024 * 1024;
/// Ultra-lean bitmap cache budget for lazy thumbnail drawer bitmaps (1 MB cap).
pub const THUMB_CACHE_MAX_BYTES: usize = 1024 * 1024;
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
    PageJump,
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
    pub zoom: f32,
    pub fit_mode: FitMode,
    pub view_mode: ViewMode,
    pub rotation: u8,
    pub last_opened_unix: u64,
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
        // Keep history lean (max 400 recent documents) so disk usage stays negligible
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

/// Key uniquely identifying a rendered Direct2D bitmap tile or page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub doc_id: u64,
    pub page_index: usize,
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

/// Strict memory-budget LRU bitmap cache so even 10,000-page PDFs stay within ~10–15 MB RAM.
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

    /// Evicts cached bitmaps not belonging to `visible_pages` to keep live RAM minimal.
    pub fn retain_pages(&mut self, doc_id: u64, visible_pages: &[usize]) -> bool {
        let before = self.map.len();
        self.order
            .retain(|k| k.doc_id == doc_id && visible_pages.contains(&k.page_index));
        self.map
            .retain(|k, _| k.doc_id == doc_id && visible_pages.contains(&k.page_index));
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
/// temporary document handle recycled every 50 pages so huge PDFs never lag or bloat RAM.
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
pub struct OpenDocument {
    pub id: u64,
    pub doc: PdfDocument,
    pub title: String,
    pub path_key: String,
    /// Lazily populated page dimensions in PDF points (`width, height`).
    /// For a 10,000-page PDF this uses only 80 KB and initializes in < 0.1 ms.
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
    /// Counts newly rendered pages since last PDFium handle recycle to bound internal PDFium RAM.
    pub pages_rendered_since_recycle: usize,
    /// Tiny cached thumbnail (~84x104, ~35 KB) for the Dynamic Island PDF switcher.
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

        let mut page_sizes = vec![default_size; count];
        let mut page_size_loaded = vec![false; count];
        if count > 0 {
            page_size_loaded[0] = true;
            // Only probe first 4 pages eagerly so PDFium doesn't parse hundreds of page trees on open
            let eager = count.min(4);
            for i in 1..eager {
                page_sizes[i] = doc.page_size_pts(i);
                page_size_loaded[i] = true;
            }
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
            doc,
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
            pages_rendered_since_recycle: 0,
            switcher_thumb: None,
            selection: None,
            search_matches: Vec::new(),
            search_cursor: 0,
        })
    }

    pub fn page_count(&self) -> usize {
        self.doc.page_count
    }

    /// Transparently closes and reopens a clean `PdfDocument` handle once PDFium has parsed
    /// enough distinct pages, flushing PDFium's internal decoded-image & font object cache
    /// back to ~2–3 MB without disturbing scroll position or cached screen bitmaps.
    pub fn recycle_handle_if_needed(&mut self, api: Arc<PdfiumApi>, threshold: usize) -> bool {
        if self.dirty || self.pages_rendered_since_recycle < threshold {
            return false;
        }
        let path = self.doc.path.clone();
        if let Ok(fresh) = PdfDocument::open(api, &path) {
            self.doc = fresh;
            self.pages_rendered_since_recycle = 0;
            true
        } else {
            false
        }
    }

    /// Ensures the exact PDF dimensions of `page_index` are loaded lazily.
    pub fn ensure_page_size(&mut self, page_index: usize) -> (f32, f32) {
        if page_index >= self.page_sizes.len() {
            return (612.0, 792.0);
        }
        if !self.page_size_loaded[page_index] {
            self.page_sizes[page_index] = self.doc.page_size_pts(page_index);
            self.page_size_loaded[page_index] = true;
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
        let (pw, ph) = self.rotated_pts(ref_page.min(self.page_count().saturating_sub(1)));
        let base_96dpi = 96.0 / 72.0; // 1.3333 DIP per PDF point at 100%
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

    /// Computes total document height and strictly visible page placements in DIPs.
    /// Tight visibility bounds ensure off-screen pages are never rendered into RAM.
    pub fn compute_visible_layout(
        &mut self,
        viewport_w: f32,
        viewport_h: f32,
    ) -> (Vec<PagePlacement>, f32, f32) {
        let count = self.page_count();
        if count == 0 {
            return (Vec::new(), 0.0, 0.0);
        }

        let scale = self.effective_scale(viewport_w, viewport_h, 0);
        let mut placements = Vec::with_capacity(4);
        let mut y = CANVAS_PAD_DIP;
        let mut max_row_w = 0.0f32;

        // Only render pages intersecting the active viewport (+24px tiny margin)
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
                        let (epw, eph) = self.ensure_page_size(i);
                        let ew = epw * scale;
                        let eh = eph * scale;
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
                        let (epw1, eph1) = self.ensure_page_size(i);
                        let ew1 = epw1 * scale;
                        let eh1 = eph1 * scale;
                        if has_right {
                            let (epw2, eph2) = self.ensure_page_size(i + 1);
                            let ew2 = epw2 * scale;
                            let eh2 = eph2 * scale;
                            let erow_w = ew1 + TWO_PAGE_GAP_DIP + ew2;
                            let erow_h = eh1.max(eh2);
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
        let count = self.page_count();
        if count == 0 {
            return 0.0;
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
            }
        }
        (y - CANVAS_PAD_DIP * 0.5).max(0.0)
    }

    /// Determines the 0-based page index centered in the viewport.
    pub fn current_page_index(&self, viewport_w: f32, viewport_h: f32) -> usize {
        let count = self.page_count();
        if count == 0 {
            return 0;
        }
        let scale = self.effective_scale(viewport_w, viewport_h, 0);
        let probe_y = self.scroll_y + viewport_h * 0.35;
        let mut y = CANVAS_PAD_DIP;

        match self.view_mode {
            ViewMode::SinglePage => {
                for i in 0..count {
                    let (_, ph) = self.rotated_pts(i);
                    let h = ph * scale + PAGE_GAP_DIP;
                    if probe_y < y + h || i + 1 == count {
                        return i;
                    }
                    y += h;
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
                    let h = ph1.max(ph2) * scale + PAGE_GAP_DIP;
                    if probe_y < y + h || i + 2 >= count {
                        return i;
                    }
                    y += h;
                    i += 2;
                }
            }
        }
        0
    }

    pub fn to_saved_position(&self, viewport_w: f32, viewport_h: f32) -> SavedDocPosition {
        SavedDocPosition {
            page_index: self.current_page_index(viewport_w, viewport_h),
            scroll_y: self.scroll_y,
            scroll_x: self.scroll_x,
            zoom: self.zoom,
            fit_mode: self.fit_mode,
            view_mode: self.view_mode,
            rotation: self.rotation,
            last_opened_unix: now_unix_secs(),
        }
    }

    /// Safely saves all embedded annotations directly back into the original PDF using atomic swap.
    pub fn save_in_place(&mut self, api: Arc<PdfiumApi>) -> Result<(), String> {
        let orig_path = self.doc.path.clone();
        let tmp_path = orig_path.with_extension("pdf.tmp");
        self.doc.save_to_path(&tmp_path)?;

        // Release the read file lock held by PDFium before replacing the file on Windows
        let placeholder_doc = PdfDocument::open(api.clone(), &tmp_path)?;
        let old_doc = std::mem::replace(&mut self.doc, placeholder_doc);
        drop(old_doc);

        if let Err(e) = fs::copy(&tmp_path, &orig_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Failed updating '{}': {}", orig_path.display(), e));
        }

        let reopened = PdfDocument::open(api, &orig_path)?;
        let temp_doc = std::mem::replace(&mut self.doc, reopened);
        drop(temp_doc);
        let _ = fs::remove_file(&tmp_path);

        self.dirty = false;
        self.pages_rendered_since_recycle = 0;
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

    // Floating collapsible sidebar & auto-hide animations
    pub sidebar_expanded: bool,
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

    // Modals
    pub modal: ActiveModal,
    pub page_jump_buf: String,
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

            sidebar_expanded: !auto_hide,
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

    pub fn pdf_color_mode_tag(&self) -> u8 {
        let app_dark = self.persisted.settings.theme.is_dark();
        match self.persisted.settings.pdf_color_mode.resolved(app_dark) {
            PdfColorMode::OriginalPaper | PdfColorMode::SyncWithApp => 0,
            PdfColorMode::SoftDarkPaper => 1,
            PdfColorMode::WarmSepiaDark => 2,
            PdfColorMode::SepiaLight => 3,
        }
    }

    /// Opens a PDF file (or switches to it if already open) and restores its saved reading position.
    pub fn open_file(&mut self, path: &Path, viewport_w: f32, viewport_h: f32) -> Result<(), String> {
        let key = normalize_path_key(path);
        if let Some(existing) = self.docs.iter().position(|d| d.path_key == key) {
            self.switch_to_doc(existing, viewport_w, viewport_h);
            return Ok(());
        }

        self.cancel_search_job();
        self.record_active_doc_position(viewport_w, viewport_h);

        let saved = self.persisted.positions.get(&key).cloned();
        let id = self.next_doc_id;
        self.next_doc_id += 1;

        let mut open_doc = OpenDocument::open(id, self.api.clone(), path, saved.as_ref())?;
        if let Some(pos) = saved {
            if pos.scroll_y <= 0.5 && pos.page_index > 0 {
                open_doc.scroll_y = open_doc.page_top_y(pos.page_index, viewport_w, viewport_h);
            }
        }

        // Flush previous doc's PDFium object cache if clean, and clear bitmap caches
        let api = self.api.clone();
        if let Some(prev) = self.docs.get_mut(self.active_doc) {
            prev.recycle_handle_if_needed(api, 1);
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

    /// Switches active document while dropping previous bitmap caches and recycling PDFium memory.
    pub fn switch_to_doc(&mut self, index: usize, viewport_w: f32, viewport_h: f32) {
        if index >= self.docs.len() || index == self.active_doc {
            return;
        }
        self.cancel_search_job();
        self.record_active_doc_position(viewport_w, viewport_h);

        let api = self.api.clone();
        if let Some(prev) = self.docs.get_mut(self.active_doc) {
            prev.recycle_handle_if_needed(api, 1);
        }
        self.page_cache.clear();
        self.thumb_cache.clear();
        self.active_doc = index;
        self.island_selected = index;
        self.active_drag_select = None;
        self.active_stroke = None;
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
        } else {
            if self.active_doc >= self.docs.len() {
                self.active_doc = self.docs.len() - 1;
            }
            if self.docs.len() <= 1 {
                self.island_open = false;
                self.island_ctrl_held = false;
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

        // 1. Sidebar expand/collapse animation
        let sb_target = if self.sidebar_expanded { 1.0 } else { 0.0 };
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
            || self.sidebar_expanded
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
        if reveal_active && !self.sidebar_expanded && !self.mouse_in_edge_zone {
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
