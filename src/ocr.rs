use std::sync::mpsc::{self, Receiver};
use std::thread;

use windows::Foundation::Rect;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the main window when an on-demand OCR worker finishes.
pub const WM_APP_OCR_DONE: u32 = WM_APP + 12;

/// Normalized word bounding box in `[0.0, 1.0]` page coordinates (top-left origin).
#[derive(Debug, Clone)]
pub struct OcrWordBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl OcrWordBox {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center_x(&self) -> f32 {
        self.x + self.w * 0.5
    }

    pub fn center_y(&self) -> f32 {
        self.y + self.h * 0.5
    }

    pub fn intersects_norm_rect(&self, rx0: f32, ry0: f32, rx1: f32, ry1: f32) -> bool {
        let min_x = rx0.min(rx1);
        let max_x = rx0.max(rx1);
        let min_y = ry0.min(ry1);
        let max_y = ry0.max(ry1);
        self.right() >= min_x && self.x <= max_x && self.bottom() >= min_y && self.y <= max_y
    }
}

/// Complete OCR output for a single rendered PDF page.
#[derive(Debug, Clone)]
pub struct OcrPageResult {
    pub page_index: usize,
    pub words: Vec<OcrWordBox>,
    pub full_text: String,
}

impl OcrPageResult {
    /// Extracts layout-formatted text for words intersecting a normalized selection rectangle.
    pub fn extract_text_in_rect(&self, rx0: f32, ry0: f32, rx1: f32, ry1: f32) -> String {
        let selected: Vec<&OcrWordBox> = self
            .words
            .iter()
            .filter(|w| w.intersects_norm_rect(rx0, ry0, rx1, ry1))
            .collect();
        format_words_preserving_layout(&selected)
    }

    /// Extracts layout-formatted text between two normalized drag points (reading order).
    pub fn extract_text_between_points(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> String {
        if self.words.is_empty() {
            return String::new();
        }
        // If drag is mostly vertical/boxy, fall back to bounding rect selection;
        // otherwise select in natural reading order between start and end word indices.
        let mut ordered: Vec<(usize, &OcrWordBox)> = self.words.iter().enumerate().collect();
        ordered.sort_by(|a, b| {
            let dy = (a.1.center_y() - b.1.center_y()).abs();
            let line_tol = a.1.h.max(b.1.h) * 0.55;
            if dy <= line_tol {
                a.1.x.total_cmp(&b.1.x)
            } else {
                a.1.center_y().total_cmp(&b.1.center_y())
            }
        });

        let nearest = |px: f32, py: f32| -> usize {
            ordered
                .iter()
                .enumerate()
                .min_by(|(_, (_, wa)), (_, (_, wb))| {
                    let da = dist_to_box(px, py, wa);
                    let db = dist_to_box(px, py, wb);
                    da.total_cmp(&db)
                })
                .map(|(idx, _)| idx)
                .unwrap_or(0)
        };

        let i0 = nearest(x0, y0);
        let i1 = nearest(x1, y1);
        let (lo, hi) = if i0 <= i1 { (i0, i1) } else { (i1, i0) };

        let slice: Vec<&OcrWordBox> = ordered[lo..=hi].iter().map(|(_, w)| *w).collect();
        format_words_preserving_layout(&slice)
    }
}

fn dist_to_box(px: f32, py: f32, w: &OcrWordBox) -> f32 {
    let dx = if px < w.x {
        w.x - px
    } else if px > w.right() {
        px - w.right()
    } else {
        0.0
    };
    let dy = if py < w.y {
        w.y - py
    } else if py > w.bottom() {
        py - w.bottom()
    } else {
        0.0
    };
    // Weight vertical distance higher so lines stay crisp
    dx * dx + (dy * 2.5) * (dy * 2.5)
}

/// Payload delivered back to the UI thread when an async OCR job completes.
#[derive(Debug)]
pub struct OcrJobOutput {
    pub doc_id: u64,
    pub page_index: usize,
    pub copy_rect: Option<(f32, f32, f32, f32)>,
    pub copy_whole_page: bool,
    pub result: Result<OcrPageResult, String>,
}

/// Spawns a lightweight one-shot background thread to run Windows native WinRT OCR.
/// Zero memory or threads are retained when OCR is idle.
pub fn spawn_ocr_job(
    hwnd: HWND,
    doc_id: u64,
    page_index: usize,
    bgra: Vec<u8>,
    width: u32,
    height: u32,
    copy_rect: Option<(f32, f32, f32, f32)>,
    copy_whole_page: bool,
) -> Receiver<OcrJobOutput> {
    let (tx, rx) = mpsc::channel();
    let hwnd_raw = hwnd.0 as usize;

    thread::spawn(move || {
        let result = recognize_bgra_on_worker(page_index, &bgra, width, height);
        let _ = tx.send(OcrJobOutput {
            doc_id,
            page_index,
            copy_rect,
            copy_whole_page,
            result,
        });
        // Wake the Win32 WaitMessage loop immediately with zero polling
        unsafe {
            let target = HWND(hwnd_raw as *mut core::ffi::c_void);
            let _ = PostMessageW(target, WM_APP_OCR_DONE, WPARAM(0), LPARAM(0));
        }
    });

    rx
}

struct RoGuard(bool);

impl RoGuard {
    fn init_mta() -> Self {
        let ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
        Self(ok)
    }
}

impl Drop for RoGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

fn create_ocr_engine() -> Result<OcrEngine, String> {
    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }
    let langs = OcrEngine::AvailableRecognizerLanguages()
        .map_err(|e| format!("Windows OCR unavailable: {}", e))?;
    let count = langs.Size().unwrap_or(0);
    if count == 0 {
        return Err(
            "No Windows OCR language pack installed. Install a language pack in Windows Settings."
                .to_string(),
        );
    }
    let first = langs
        .GetAt(0)
        .map_err(|e| format!("Failed to read OCR language: {}", e))?;
    OcrEngine::TryCreateFromLanguage(&first)
        .map_err(|e| format!("Failed to initialize Windows OCR engine: {}", e))
}

/// Runs Windows 10/11 built-in `Windows.Media.Ocr` on a BGRA8 image buffer.
fn recognize_bgra_on_worker(
    page_index: usize,
    bgra: &[u8],
    width: u32,
    height: u32,
) -> Result<OcrPageResult, String> {
    if width == 0 || height == 0 || bgra.len() < (width as usize * height as usize * 4) {
        return Err("Invalid image buffer for OCR.".to_string());
    }

    let _ro = RoGuard::init_mta();
    let engine = create_ocr_engine()?;

    // Respect Windows OcrEngine::MaxImageDimension (typically 2600px) to prevent E_INVALIDARG
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).min(2600);
    let (work_buf, work_w, work_h) = if width > max_dim || height > max_dim {
        downscale_bgra_box(bgra, width, height, max_dim)
    } else {
        (bgra.to_vec(), width, height)
    };

    let writer = DataWriter::new().map_err(|e| format!("DataWriter::new failed: {}", e))?;
    writer
        .WriteBytes(&work_buf)
        .map_err(|e| format!("DataWriter::WriteBytes failed: {}", e))?;
    let ibuf = writer
        .DetachBuffer()
        .map_err(|e| format!("DataWriter::DetachBuffer failed: {}", e))?;

    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &ibuf,
        BitmapPixelFormat::Bgra8,
        work_w as i32,
        work_h as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .map_err(|e| format!("SoftwareBitmap creation failed: {}", e))?;

    let async_op = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| format!("OcrEngine::RecognizeAsync failed: {}", e))?;
    let ocr_res = async_op
        .get()
        .map_err(|e| format!("OCR recognition failed: {}", e))?;

    let inv_w = 1.0 / (work_w as f32);
    let inv_h = 1.0 / (work_h as f32);

    let mut words = Vec::new();
    let lines = ocr_res
        .Lines()
        .map_err(|e| format!("Failed reading OCR lines: {}", e))?;
    let line_count = lines.Size().unwrap_or(0);

    for li in 0..line_count {
        let Ok(line) = lines.GetAt(li) else {
            continue;
        };
        let Ok(line_words) = line.Words() else {
            continue;
        };
        let word_count = line_words.Size().unwrap_or(0);
        for wi in 0..word_count {
            let Ok(word) = line_words.GetAt(wi) else {
                continue;
            };
            let text = word.Text().map(|s| s.to_string()).unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            let r: Rect = word.BoundingRect().unwrap_or(Rect {
                X: 0.0,
                Y: 0.0,
                Width: 0.0,
                Height: 0.0,
            });
            words.push(OcrWordBox {
                text,
                x: (r.X * inv_w).clamp(0.0, 1.0),
                y: (r.Y * inv_h).clamp(0.0, 1.0),
                w: (r.Width * inv_w).clamp(0.0, 1.0),
                h: (r.Height * inv_h).clamp(0.0, 1.0),
            });
        }
    }

    let refs: Vec<&OcrWordBox> = words.iter().collect();
    let full_text = format_words_preserving_layout(&refs);

    Ok(OcrPageResult {
        page_index,
        words,
        full_text,
    })
}

/// Fast bilinear-ish area downscale so pages larger than `OcrEngine::MaxImageDimension` still OCR cleanly.
fn downscale_bgra_box(src: &[u8], w: u32, h: u32, max_dim: u32) -> (Vec<u8>, u32, u32) {
    let scale = (max_dim as f32 / w.max(h) as f32).min(1.0);
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    let mut dst = vec![0u8; (nw as usize) * (nh as usize) * 4];

    for y in 0..nh {
        let sy = ((y as f32 + 0.5) / scale).floor().clamp(0.0, (h - 1) as f32) as u32;
        for x in 0..nw {
            let sx = ((x as f32 + 0.5) / scale).floor().clamp(0.0, (w - 1) as f32) as u32;
            let si = ((sy * w + sx) * 4) as usize;
            let di = ((y * nw + x) * 4) as usize;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }

    (dst, nw, nh)
}

/// Reconstructs clean, human-readable text with preserved line breaks, paragraph spacing,
/// and column tabs from OCR word bounding boxes.
pub fn format_words_preserving_layout(words: &[&OcrWordBox]) -> String {
    if words.is_empty() {
        return String::new();
    }

    // Group words into visual horizontal lines based on vertical center proximity
    let mut sorted: Vec<&OcrWordBox> = words.to_vec();
    sorted.sort_by(|a, b| a.center_y().total_cmp(&b.center_y()));

    let mut lines: Vec<Vec<&OcrWordBox>> = Vec::new();
    for word in sorted {
        let mut placed = false;
        if let Some(last_line) = lines.last_mut() {
            let ref_h = last_line
                .iter()
                .map(|w| w.h)
                .fold(0.0f32, f32::max)
                .max(word.h);
            let avg_cy =
                last_line.iter().map(|w| w.center_y()).sum::<f32>() / (last_line.len() as f32);
            if (word.center_y() - avg_cy).abs() <= ref_h * 0.55 {
                last_line.push(word);
                placed = true;
            }
        }
        if !placed {
            lines.push(vec![word]);
        }
    }

    // Sort words left-to-right within each visual line
    for line in &mut lines {
        line.sort_by(|a, b| a.x.total_cmp(&b.x));
    }

    // Compute median line height for accurate paragraph break detection
    let mut line_heights: Vec<f32> = lines
        .iter()
        .map(|l| l.iter().map(|w| w.h).fold(0.0f32, f32::max))
        .filter(|h| *h > 0.0)
        .collect();
    line_heights.sort_by(f32::total_cmp);
    let median_h = if line_heights.is_empty() {
        0.015
    } else {
        line_heights[line_heights.len() / 2]
    };

    let mut out = String::new();
    let mut prev_bottom: Option<f32> = None;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        let line_top = line.iter().map(|w| w.y).fold(f32::INFINITY, f32::min);
        let line_bottom = line.iter().map(|w| w.bottom()).fold(0.0f32, f32::max);

        if let Some(pb) = prev_bottom {
            let vgap = line_top - pb;
            if vgap > median_h * 0.95 {
                out.push_str("\r\n\r\n");
            } else {
                out.push_str("\r\n");
            }
        }

        for (idx, word) in line.iter().enumerate() {
            if idx > 0 {
                let prev = line[idx - 1];
                let gap = (word.x - prev.right()).max(0.0);
                let char_w = (prev.w / (prev.text.chars().count().max(1) as f32)).max(median_h * 0.35);
                if gap > char_w * 3.2 {
                    out.push('\t');
                } else {
                    out.push(' ');
                }
            }
            out.push_str(&word.text);
        }

        prev_bottom = Some(line_bottom);
    }

    out
}
