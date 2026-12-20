use std::ffi::{c_char, c_double, c_float, c_int, c_uint, c_ulong, c_void, CString};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;

use libloading::{Library, Symbol};

pub type FpdfDocument = *mut c_void;
pub type FpdfPage = *mut c_void;
pub type FpdfBitmap = *mut c_void;
pub type FpdfTextPage = *mut c_void;
pub type FpdfSchHandle = *mut c_void;
pub type FpdfAnnotation = *mut c_void;
pub type FpdfPageObject = *mut c_void;

pub const FPDF_BITMAP_BGRA: c_int = 4;
pub const FPDF_ANNOT: c_int = 0x01;
pub const FPDF_LCD_TEXT: c_int = 0x02;
pub const FPDF_PRINTING: c_int = 0x800;

pub const FPDF_ANNOT_HIGHLIGHT: c_int = 9;
pub const FPDF_ANNOT_UNDERLINE: c_int = 10;
pub const FPDF_ANNOT_SQUIGGLY: c_int = 11;
pub const FPDF_ANNOT_STRIKEOUT: c_int = 12;
pub const FPDF_ANNOT_INK: c_int = 15;
pub const FPDF_ANNOT_COLORTYPE_COLOR: c_int = 0;
pub const FPDF_ANNOT_FLAG_PRINT: c_int = 1 << 2;

pub const FPDF_LINECAP_ROUND: c_int = 1;
pub const FPDF_LINEJOIN_ROUND: c_int = 1;
pub const FPDF_FILLMODE_NONE: c_int = 0;

pub const FPDF_NO_INCREMENTAL: c_ulong = 2;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FsRectF {
    pub left: c_float,
    pub top: c_float,
    pub right: c_float,
    pub bottom: c_float,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FsPointF {
    pub x: c_float,
    pub y: c_float,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FsQuadPointsF {
    pub x1: c_float,
    pub y1: c_float,
    pub x2: c_float,
    pub y2: c_float,
    pub x3: c_float,
    pub y3: c_float,
    pub x4: c_float,
    pub y4: c_float,
}

#[repr(C)]
struct FpdfFileAccess {
    m_file_len: c_ulong,
    m_get_block:
        unsafe extern "C" fn(param: *mut c_void, position: c_ulong, p_buf: *mut u8, size: c_ulong) -> c_int,
    m_param: *mut c_void,
}

#[repr(C)]
struct FpdfFileWrite {
    version: c_int,
    write_block:
        unsafe extern "C" fn(p_this: *mut FpdfFileWrite, p_data: *const c_void, size: c_ulong) -> c_int,
}

#[repr(C)]
struct RustFileWrite {
    base: FpdfFileWrite,
    writer: *mut BufWriter<File>,
    failed: bool,
}

unsafe extern "C" fn file_access_get_block(
    param: *mut c_void,
    position: c_ulong,
    p_buf: *mut u8,
    size: c_ulong,
) -> c_int {
    if param.is_null() || p_buf.is_null() {
        return 0;
    }
    let file = &mut *(param as *mut File);
    if file.seek(SeekFrom::Start(position as u64)).is_err() {
        return 0;
    }
    let slice = std::slice::from_raw_parts_mut(p_buf, size as usize);
    let mut read_total = 0usize;
    while read_total < slice.len() {
        match file.read(&mut slice[read_total..]) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(_) => return 0,
        }
    }
    if read_total == slice.len() { 1 } else { 0 }
}

unsafe extern "C" fn file_write_block(
    p_this: *mut FpdfFileWrite,
    p_data: *const c_void,
    size: c_ulong,
) -> c_int {
    if p_this.is_null() || p_data.is_null() {
        return 0;
    }
    let wrapper = &mut *(p_this as *mut RustFileWrite);
    let writer = &mut *wrapper.writer;
    let slice = std::slice::from_raw_parts(p_data as *const u8, size as usize);
    if writer.write_all(slice).is_err() {
        wrapper.failed = true;
        return 0;
    }
    1
}

/// Normalized rectangle in `[0.0, 1.0]` page coordinates (top-left origin, unrotated page space).
#[derive(Debug, Clone, Copy)]
pub struct NormRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

/// Single search hit on a page.
#[derive(Debug, Clone)]
pub struct SearchMatch {
    pub page_index: usize,
    pub rects: Vec<NormRect>,
}

/// Dynamic binding table to `pdfium.dll`.
pub struct PdfiumApi {
    _lib: Library,
    init_library: unsafe extern "C" fn(),
    destroy_library: unsafe extern "C" fn(),
    load_custom_document: unsafe extern "C" fn(*mut FpdfFileAccess, *const c_char) -> FpdfDocument,
    close_document: unsafe extern "C" fn(FpdfDocument),
    get_page_count: unsafe extern "C" fn(FpdfDocument) -> c_int,
    get_page_size_by_index: unsafe extern "C" fn(FpdfDocument, c_int, *mut c_double, *mut c_double) -> c_int,
    load_page: unsafe extern "C" fn(FpdfDocument, c_int) -> FpdfPage,
    close_page: unsafe extern "C" fn(FpdfPage),
    get_page_width: unsafe extern "C" fn(FpdfPage) -> c_double,
    get_page_height: unsafe extern "C" fn(FpdfPage) -> c_double,

    bitmap_create_ex: unsafe extern "C" fn(c_int, c_int, c_int, *mut c_void, c_int) -> FpdfBitmap,
    bitmap_fill_rect: unsafe extern "C" fn(FpdfBitmap, c_int, c_int, c_int, c_int, c_ulong),
    bitmap_destroy: unsafe extern "C" fn(FpdfBitmap),
    render_page_bitmap: unsafe extern "C" fn(FpdfBitmap, FpdfPage, c_int, c_int, c_int, c_int, c_int, c_int),
    device_to_page: unsafe extern "C" fn(
        FpdfPage,
        c_int,
        c_int,
        c_int,
        c_int,
        c_int,
        c_int,
        c_int,
        *mut c_double,
        *mut c_double,
    ) -> c_int,
    page_to_device: unsafe extern "C" fn(
        FpdfPage,
        c_int,
        c_int,
        c_int,
        c_int,
        c_int,
        c_double,
        c_double,
        *mut c_int,
        *mut c_int,
    ) -> c_int,

    text_load_page: unsafe extern "C" fn(FpdfPage) -> FpdfTextPage,
    text_close_page: unsafe extern "C" fn(FpdfTextPage),
    text_get_char_index_at_pos:
        unsafe extern "C" fn(FpdfTextPage, c_double, c_double, c_double, c_double) -> c_int,
    text_get_text: unsafe extern "C" fn(FpdfTextPage, c_int, c_int, *mut u16) -> c_int,
    text_count_rects: unsafe extern "C" fn(FpdfTextPage, c_int, c_int) -> c_int,
    text_get_rect:
        unsafe extern "C" fn(FpdfTextPage, c_int, *mut c_double, *mut c_double, *mut c_double, *mut c_double) -> c_int,
    text_find_start: unsafe extern "C" fn(FpdfTextPage, *const u16, c_ulong, c_int) -> FpdfSchHandle,
    text_find_next: unsafe extern "C" fn(FpdfSchHandle) -> c_int,
    text_find_close: unsafe extern "C" fn(FpdfSchHandle),
    text_get_sch_result_index: unsafe extern "C" fn(FpdfSchHandle) -> c_int,
    text_get_sch_count: unsafe extern "C" fn(FpdfSchHandle) -> c_int,

    page_create_annot: unsafe extern "C" fn(FpdfPage, c_int) -> FpdfAnnotation,
    page_close_annot: unsafe extern "C" fn(FpdfAnnotation),
    page_get_annot_count: unsafe extern "C" fn(FpdfPage) -> c_int,
    page_get_annot: unsafe extern "C" fn(FpdfPage, c_int) -> FpdfAnnotation,
    page_remove_annot: unsafe extern "C" fn(FpdfPage, c_int) -> c_int,
    annot_get_subtype: unsafe extern "C" fn(FpdfAnnotation) -> c_int,
    annot_set_color: unsafe extern "C" fn(FpdfAnnotation, c_int, c_uint, c_uint, c_uint, c_uint) -> c_int,
    annot_set_rect: unsafe extern "C" fn(FpdfAnnotation, *const FsRectF) -> c_int,
    annot_get_rect: unsafe extern "C" fn(FpdfAnnotation, *mut FsRectF) -> c_int,
    annot_append_attachment_points: unsafe extern "C" fn(FpdfAnnotation, *const FsQuadPointsF) -> c_int,
    annot_add_ink_stroke: unsafe extern "C" fn(FpdfAnnotation, *const FsPointF, usize) -> c_int,
    annot_set_border: unsafe extern "C" fn(FpdfAnnotation, c_float, c_float, c_float) -> c_int,
    annot_set_flags: unsafe extern "C" fn(FpdfAnnotation, c_int) -> c_int,
    annot_append_object: unsafe extern "C" fn(FpdfAnnotation, FpdfPageObject) -> c_int,

    pageobj_create_new_path: unsafe extern "C" fn(c_float, c_float) -> FpdfPageObject,
    pageobj_destroy: unsafe extern "C" fn(FpdfPageObject),
    path_line_to: unsafe extern "C" fn(FpdfPageObject, c_float, c_float) -> c_int,
    path_set_draw_mode: unsafe extern "C" fn(FpdfPageObject, c_int, c_int) -> c_int,
    pageobj_set_stroke_color: unsafe extern "C" fn(FpdfPageObject, c_uint, c_uint, c_uint, c_uint) -> c_int,
    pageobj_set_stroke_width: unsafe extern "C" fn(FpdfPageObject, c_float) -> c_int,
    pageobj_set_line_cap: unsafe extern "C" fn(FpdfPageObject, c_int) -> c_int,
    pageobj_set_line_join: unsafe extern "C" fn(FpdfPageObject, c_int) -> c_int,

    create_new_document: unsafe extern "C" fn() -> FpdfDocument,
    import_pages: unsafe extern "C" fn(FpdfDocument, FpdfDocument, *const c_char, c_int) -> c_int,
    save_as_copy: unsafe extern "C" fn(FpdfDocument, *mut FpdfFileWrite, c_ulong) -> c_int,
}

unsafe fn load_sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T, String> {
    let sym: Symbol<T> = lib
        .get(name)
        .map_err(|e| format!("Missing pdfium.dll symbol {:?}: {}", String::from_utf8_lossy(name), e))?;
    Ok(*sym)
}

impl PdfiumApi {
    pub fn load() -> Result<Arc<Self>, String> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("pdfium.dll"));
            }
        }
        candidates.push(PathBuf::from("pdfium.dll"));

        let mut last_err = String::from("pdfium.dll not found next to PDF.exe");
        let mut loaded_lib = None;
        for path in candidates {
            if path.exists() {
                match unsafe { Library::new(&path) } {
                    Ok(lib) => {
                        loaded_lib = Some(lib);
                        break;
                    }
                    Err(e) => last_err = format!("Failed loading {}: {}", path.display(), e),
                }
            }
        }
        let lib = match loaded_lib {
            Some(l) => l,
            None => unsafe { Library::new("pdfium.dll") }
                .map_err(|e| format!("{}; system lookup failed: {}", last_err, e))?,
        };

        unsafe {
            let api = Self {
                init_library: load_sym(&lib, b"FPDF_InitLibrary\0")?,
                destroy_library: load_sym(&lib, b"FPDF_DestroyLibrary\0")?,
                load_custom_document: load_sym(&lib, b"FPDF_LoadCustomDocument\0")?,
                close_document: load_sym(&lib, b"FPDF_CloseDocument\0")?,
                get_page_count: load_sym(&lib, b"FPDF_GetPageCount\0")?,
                get_page_size_by_index: load_sym(&lib, b"FPDF_GetPageSizeByIndex\0")?,
                load_page: load_sym(&lib, b"FPDF_LoadPage\0")?,
                close_page: load_sym(&lib, b"FPDF_ClosePage\0")?,
                get_page_width: load_sym(&lib, b"FPDF_GetPageWidth\0")?,
                get_page_height: load_sym(&lib, b"FPDF_GetPageHeight\0")?,

                bitmap_create_ex: load_sym(&lib, b"FPDFBitmap_CreateEx\0")?,
                bitmap_fill_rect: load_sym(&lib, b"FPDFBitmap_FillRect\0")?,
                bitmap_destroy: load_sym(&lib, b"FPDFBitmap_Destroy\0")?,
                render_page_bitmap: load_sym(&lib, b"FPDF_RenderPageBitmap\0")?,
                device_to_page: load_sym(&lib, b"FPDF_DeviceToPage\0")?,
                page_to_device: load_sym(&lib, b"FPDF_PageToDevice\0")?,

                text_load_page: load_sym(&lib, b"FPDFText_LoadPage\0")?,
                text_close_page: load_sym(&lib, b"FPDFText_ClosePage\0")?,
                text_get_char_index_at_pos: load_sym(&lib, b"FPDFText_GetCharIndexAtPos\0")?,
                text_get_text: load_sym(&lib, b"FPDFText_GetText\0")?,
                text_count_rects: load_sym(&lib, b"FPDFText_CountRects\0")?,
                text_get_rect: load_sym(&lib, b"FPDFText_GetRect\0")?,
                text_find_start: load_sym(&lib, b"FPDFText_FindStart\0")?,
                text_find_next: load_sym(&lib, b"FPDFText_FindNext\0")?,
                text_find_close: load_sym(&lib, b"FPDFText_FindClose\0")?,
                text_get_sch_result_index: load_sym(&lib, b"FPDFText_GetSchResultIndex\0")?,
                text_get_sch_count: load_sym(&lib, b"FPDFText_GetSchCount\0")?,

                page_create_annot: load_sym(&lib, b"FPDFPage_CreateAnnot\0")?,
                page_close_annot: load_sym(&lib, b"FPDFPage_CloseAnnot\0")?,
                page_get_annot_count: load_sym(&lib, b"FPDFPage_GetAnnotCount\0")?,
                page_get_annot: load_sym(&lib, b"FPDFPage_GetAnnot\0")?,
                page_remove_annot: load_sym(&lib, b"FPDFPage_RemoveAnnot\0")?,
                annot_get_subtype: load_sym(&lib, b"FPDFAnnot_GetSubtype\0")?,
                annot_set_color: load_sym(&lib, b"FPDFAnnot_SetColor\0")?,
                annot_set_rect: load_sym(&lib, b"FPDFAnnot_SetRect\0")?,
                annot_get_rect: load_sym(&lib, b"FPDFAnnot_GetRect\0")?,
                annot_append_attachment_points: load_sym(&lib, b"FPDFAnnot_AppendAttachmentPoints\0")?,
                annot_add_ink_stroke: load_sym(&lib, b"FPDFAnnot_AddInkStroke\0")?,
                annot_set_border: load_sym(&lib, b"FPDFAnnot_SetBorder\0")?,
                annot_set_flags: load_sym(&lib, b"FPDFAnnot_SetFlags\0")?,
                annot_append_object: load_sym(&lib, b"FPDFAnnot_AppendObject\0")?,

                pageobj_create_new_path: load_sym(&lib, b"FPDFPageObj_CreateNewPath\0")?,
                pageobj_destroy: load_sym(&lib, b"FPDFPageObj_Destroy\0")?,
                path_line_to: load_sym(&lib, b"FPDFPath_LineTo\0")?,
                path_set_draw_mode: load_sym(&lib, b"FPDFPath_SetDrawMode\0")?,
                pageobj_set_stroke_color: load_sym(&lib, b"FPDFPageObj_SetStrokeColor\0")?,
                pageobj_set_stroke_width: load_sym(&lib, b"FPDFPageObj_SetStrokeWidth\0")?,
                pageobj_set_line_cap: load_sym(&lib, b"FPDFPageObj_SetLineCap\0")?,
                pageobj_set_line_join: load_sym(&lib, b"FPDFPageObj_SetLineJoin\0")?,

                create_new_document: load_sym(&lib, b"FPDF_CreateNewDocument\0")?,
                import_pages: load_sym(&lib, b"FPDF_ImportPages\0")?,
                save_as_copy: load_sym(&lib, b"FPDF_SaveAsCopy\0")?,

                _lib: lib,
            };
            (api.init_library)();
            Ok(Arc::new(api))
        }
    }
}

impl Drop for PdfiumApi {
    fn drop(&mut self) {
        unsafe {
            (self.destroy_library)();
        }
    }
}

/// Streamed PDF document backed by an on-disk `File` handle so 10,000-page PDFs consume minimal RAM.
pub struct PdfDocument {
    api: Arc<PdfiumApi>,
    handle: FpdfDocument,
    _file_access: Box<FpdfFileAccess>,
    _file: Box<File>,
    pub path: PathBuf,
    pub page_count: usize,
}

impl PdfDocument {
    pub fn open(api: Arc<PdfiumApi>, path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("Cannot open {}: {}", path.display(), e))?;
        let file_len = file
            .metadata()
            .map_err(|e| format!("Cannot read metadata for {}: {}", path.display(), e))?
            .len();
        if file_len == 0 || file_len > (u32::MAX as u64) {
            return Err("PDF file is empty or exceeds 4 GB stream limit.".to_string());
        }

        let mut boxed_file = Box::new(file);
        let file_ptr = (&mut *boxed_file) as *mut File as *mut c_void;

        let mut file_access = Box::new(FpdfFileAccess {
            m_file_len: file_len as c_ulong,
            m_get_block: file_access_get_block,
            m_param: file_ptr,
        });

        let handle = unsafe { (api.load_custom_document)(&mut *file_access, ptr::null()) };
        if handle.is_null() {
            return Err(format!("PDFium failed to parse '{}'. It may be encrypted or corrupted.", path.display()));
        }

        let page_count = unsafe { (api.get_page_count)(handle) }.max(0) as usize;
        Ok(Self {
            api,
            handle,
            _file_access: file_access,
            _file: boxed_file,
            path: path.to_path_buf(),
            page_count,
        })
    }

    /// Fast metadata-only page dimensions in PDF points (1/72 inch) without rendering the page.
    pub fn page_size_pts(&self, page_index: usize) -> (f32, f32) {
        if page_index >= self.page_count {
            return (612.0, 792.0);
        }
        let mut w: c_double = 612.0;
        let mut h: c_double = 792.0;
        let ok = unsafe { (self.api.get_page_size_by_index)(self.handle, page_index as c_int, &mut w, &mut h) };
        if ok != 0 && w > 1.0 && h > 1.0 {
            (w as f32, h as f32)
        } else {
            (612.0, 792.0)
        }
    }

    /// Renders a full page into a newly allocated BGRA8 buffer (`width * height * 4`).
    /// `rotation_quadrants`: `0` = 0°, `1` = 90° CW, `2` = 180°, `3` = 270° CW.
    pub fn render_page_bgra(
        &self,
        page_index: usize,
        width: u32,
        height: u32,
        rotation_quadrants: u8,
        for_printing: bool,
    ) -> Result<Vec<u8>, String> {
        if page_index >= self.page_count || width == 0 || height == 0 {
            return Err("Invalid page or bitmap dimensions.".to_string());
        }
        let page = unsafe { (self.api.load_page)(self.handle, page_index as c_int) };
        if page.is_null() {
            return Err(format!("Failed to load page {}", page_index + 1));
        }

        let stride = (width as usize) * 4;
        let mut buf = vec![0xFFu8; stride * (height as usize)];

        unsafe {
            let bmp = (self.api.bitmap_create_ex)(
                width as c_int,
                height as c_int,
                FPDF_BITMAP_BGRA,
                buf.as_mut_ptr() as *mut c_void,
                stride as c_int,
            );
            if bmp.is_null() {
                (self.api.close_page)(page);
                return Err("FPDFBitmap_CreateEx failed.".to_string());
            }
            (self.api.bitmap_fill_rect)(bmp, 0, 0, width as c_int, height as c_int, 0xFFFF_FFFF);
            let mut flags = FPDF_ANNOT | FPDF_LCD_TEXT;
            if for_printing {
                flags |= FPDF_PRINTING;
            }
            (self.api.render_page_bitmap)(
                bmp,
                page,
                0,
                0,
                width as c_int,
                height as c_int,
                (rotation_quadrants % 4) as c_int,
                flags,
            );
            (self.api.bitmap_destroy)(bmp);
            (self.api.close_page)(page);
        }

        Ok(buf)
    }

    /// Renders a clipped sub-rectangle (`tile_x`, `tile_y`, `tile_w`, `tile_h`) of a page whose
    /// full pixel size is `(full_w, full_h)` into a caller-owned reusable `buf` (zero heap churn).
    /// Uses `FPDF_RenderPageBitmap` with negative device offsets so pages are ALWAYS upright.
    #[allow(clippy::too_many_arguments)]
    pub fn render_page_tile_bgra_into(
        &self,
        page_index: usize,
        full_w: u32,
        full_h: u32,
        tile_x: i32,
        tile_y: i32,
        tile_w: u32,
        tile_h: u32,
        rotation_quadrants: u8,
        use_lcd_text: bool,
        buf: &mut Vec<u8>,
    ) -> Result<(), String> {
        if page_index >= self.page_count || tile_w == 0 || tile_h == 0 || full_w == 0 || full_h == 0 {
            return Err("Invalid tile render arguments.".to_string());
        }
        let page = unsafe { (self.api.load_page)(self.handle, page_index as c_int) };
        if page.is_null() {
            return Err(format!("Failed to load page {}", page_index + 1));
        }

        let stride = (tile_w as usize) * 4;
        let needed = stride * (tile_h as usize);
        buf.clear();
        buf.resize(needed, 0xFF);

        unsafe {
            let bmp = (self.api.bitmap_create_ex)(
                tile_w as c_int,
                tile_h as c_int,
                FPDF_BITMAP_BGRA,
                buf.as_mut_ptr() as *mut c_void,
                stride as c_int,
            );
            if bmp.is_null() {
                (self.api.close_page)(page);
                return Err("FPDFBitmap_CreateEx failed for tile.".to_string());
            }
            (self.api.bitmap_fill_rect)(bmp, 0, 0, tile_w as c_int, tile_h as c_int, 0xFFFF_FFFF);
            let flags = if use_lcd_text {
                FPDF_ANNOT | FPDF_LCD_TEXT
            } else {
                FPDF_ANNOT
            };
            (self.api.render_page_bitmap)(
                bmp,
                page,
                -tile_x,
                -tile_y,
                full_w as c_int,
                full_h as c_int,
                (rotation_quadrants % 4) as c_int,
                flags,
            );
            (self.api.bitmap_destroy)(bmp);
            (self.api.close_page)(page);
        }

        Ok(())
    }

    /// Maps an unrotated top-left normalized point `(nx, ny) ∈ [0, 1]^2` into exact PDF user-space
    /// coordinates using `FPDF_DeviceToPage` (accounts for CropBox, MediaBox, and intrinsic /Rotate).
    unsafe fn norm_to_pdf_point(&self, page: FpdfPage, nx: f32, ny: f32) -> (f64, f64) {
        const GRID: c_int = 10_000;
        let dx = (nx.clamp(0.0, 1.0) * (GRID as f32)).round() as c_int;
        let dy = (ny.clamp(0.0, 1.0) * (GRID as f32)).round() as c_int;
        let mut px = 0.0f64;
        let mut py = 0.0f64;
        if (self.api.device_to_page)(page, 0, 0, GRID, GRID, 0, dx, dy, &mut px, &mut py) != 0 {
            (px, py)
        } else {
            let pw = (self.api.get_page_width)(page).max(1.0);
            let ph = (self.api.get_page_height)(page).max(1.0);
            ((nx.clamp(0.0, 1.0) as f64) * pw, ((1.0 - ny.clamp(0.0, 1.0)) as f64) * ph)
        }
    }

    /// Maps a PDF user-space rectangle `(l, t, r, b)` into unrotated top-left normalized `[0, 1]^2`
    /// coordinates using `FPDF_PageToDevice`.
    unsafe fn pdf_rect_to_norm(&self, page: FpdfPage, l: f64, t: f64, r: f64, b: f64) -> NormRect {
        const GRID: c_int = 10_000;
        let (mut dx0, mut dy0, mut dx1, mut dy1) = (0, 0, 0, 0);
        let ok0 = (self.api.page_to_device)(page, 0, 0, GRID, GRID, 0, l, t, &mut dx0, &mut dy0) != 0;
        let ok1 = (self.api.page_to_device)(page, 0, 0, GRID, GRID, 0, r, b, &mut dx1, &mut dy1) != 0;
        if ok0 && ok1 {
            let inv = 1.0 / (GRID as f32);
            let x0 = (dx0 as f32 * inv).clamp(0.0, 1.0);
            let y0 = (dy0 as f32 * inv).clamp(0.0, 1.0);
            let x1 = (dx1 as f32 * inv).clamp(0.0, 1.0);
            let y1 = (dy1 as f32 * inv).clamp(0.0, 1.0);
            NormRect {
                x0: x0.min(x1),
                y0: y0.min(y1),
                x1: x0.max(x1),
                y1: y0.max(y1),
            }
        } else {
            let pw = (self.api.get_page_width)(page).max(1.0);
            let ph = (self.api.get_page_height)(page).max(1.0);
            NormRect {
                x0: (l / pw) as f32,
                y0: (1.0 - (t / ph)) as f32,
                x1: (r / pw) as f32,
                y1: (1.0 - (b / ph)) as f32,
            }
        }
    }

    /// Extracts selected embedded text and normalized highlight rectangles between two unrotated
    /// normalized page coordinates `(nx0, ny0)` and `(nx1, ny1)` (top-left origin).
    pub fn select_text_between(
        &self,
        page_index: usize,
        nx0: f32,
        ny0: f32,
        nx1: f32,
        ny1: f32,
    ) -> (String, Vec<NormRect>) {
        if page_index >= self.page_count {
            return (String::new(), Vec::new());
        }
        unsafe {
            let page = (self.api.load_page)(self.handle, page_index as c_int);
            if page.is_null() {
                return (String::new(), Vec::new());
            }
            let text_page = (self.api.text_load_page)(page);
            if text_page.is_null() {
                (self.api.close_page)(page);
                return (String::new(), Vec::new());
            }

            let (px0, py0) = self.norm_to_pdf_point(page, nx0, ny0);
            let (px1, py1) = self.norm_to_pdf_point(page, nx1, ny1);

            let i0 = (self.api.text_get_char_index_at_pos)(text_page, px0, py0, 20.0, 20.0);
            let i1 = (self.api.text_get_char_index_at_pos)(text_page, px1, py1, 20.0, 20.0);

            let result = if i0 >= 0 && i1 >= 0 {
                let start = i0.min(i1);
                let count = (i0 - i1).abs() + 1;
                let text = self.read_text_range(text_page, start, count);
                let rects = self.read_norm_rects(page, text_page, start, count);
                (text, rects)
            } else {
                (String::new(), Vec::new())
            };

            (self.api.text_close_page)(text_page);
            (self.api.close_page)(page);
            result
        }
    }

    unsafe fn read_text_range(&self, text_page: FpdfTextPage, start: c_int, count: c_int) -> String {
        if count <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (count as usize) + 2];
        let written = (self.api.text_get_text)(text_page, start, count, buf.as_mut_ptr());
        if written <= 1 {
            return String::new();
        }
        let len = (written as usize - 1).min(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    unsafe fn read_norm_rects(
        &self,
        page: FpdfPage,
        text_page: FpdfTextPage,
        start: c_int,
        count: c_int,
    ) -> Vec<NormRect> {
        let n = (self.api.text_count_rects)(text_page, start, count).max(0);
        let mut rects = Vec::with_capacity(n as usize);
        for i in 0..n {
            let (mut l, mut t, mut r, mut b) = (0.0, 0.0, 0.0, 0.0);
            if (self.api.text_get_rect)(text_page, i, &mut l, &mut t, &mut r, &mut b) != 0 {
                rects.push(self.pdf_rect_to_norm(page, l, t, r, b));
            }
        }
        rects
    }

    /// Searches a single page for `query` (case-insensitive) and returns all matches with bounding boxes.
    pub fn search_page(&self, page_index: usize, query: &str) -> Vec<SearchMatch> {
        if page_index >= self.page_count || query.is_empty() {
            return Vec::new();
        }
        let query_utf16: Vec<u16> = query.encode_utf16().chain(std::iter::once(0)).collect();
        let mut matches = Vec::new();

        unsafe {
            let page = (self.api.load_page)(self.handle, page_index as c_int);
            if page.is_null() {
                return matches;
            }
            let text_page = (self.api.text_load_page)(page);
            if text_page.is_null() {
                (self.api.close_page)(page);
                return matches;
            }

            let sch = (self.api.text_find_start)(text_page, query_utf16.as_ptr(), 0, 0);
            if !sch.is_null() {
                while (self.api.text_find_next)(sch) != 0 {
                    let idx = (self.api.text_get_sch_result_index)(sch);
                    let cnt = (self.api.text_get_sch_count)(sch);
                    if idx >= 0 && cnt > 0 {
                        let rects = self.read_norm_rects(page, text_page, idx, cnt);
                        matches.push(SearchMatch { page_index, rects });
                    }
                }
                (self.api.text_find_close)(sch);
            }

            (self.api.text_close_page)(text_page);
            (self.api.close_page)(page);
        }
        matches
    }

    /// Adds a standard PDF `/Highlight` annotation over the provided normalized rectangles.
    /// Readable and erasable in any standards-compliant PDF viewer.
    pub fn add_highlight_annotation(
        &self,
        page_index: usize,
        rects: &[NormRect],
        rgb_hex: u32,
        alpha: u8,
    ) -> Result<(), String> {
        if page_index >= self.page_count || rects.is_empty() {
            return Err("No highlight region selected.".to_string());
        }
        let r = ((rgb_hex >> 16) & 0xFF) as c_uint;
        let g = ((rgb_hex >> 8) & 0xFF) as c_uint;
        let b = (rgb_hex & 0xFF) as c_uint;

        unsafe {
            let page = (self.api.load_page)(self.handle, page_index as c_int);
            if page.is_null() {
                return Err("Failed to load page for highlight.".to_string());
            }

            let annot = (self.api.page_create_annot)(page, FPDF_ANNOT_HIGHLIGHT);
            if annot.is_null() {
                (self.api.close_page)(page);
                return Err("Failed to create PDF highlight annotation.".to_string());
            }

            let _ = (self.api.annot_set_flags)(annot, FPDF_ANNOT_FLAG_PRINT);

            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;

            for nr in rects {
                let (p0x, p0y) = self.norm_to_pdf_point(page, nr.x0.min(nr.x1), nr.y0.min(nr.y1));
                let (p1x, p1y) = self.norm_to_pdf_point(page, nr.x0.max(nr.x1), nr.y0.max(nr.y1));

                let left = (p0x.min(p1x)) as f32;
                let right = (p0x.max(p1x)) as f32;
                let bottom = (p0y.min(p1y)) as f32;
                let top = (p0y.max(p1y)) as f32;

                min_x = min_x.min(left);
                max_x = max_x.max(right);
                min_y = min_y.min(bottom);
                max_y = max_y.max(top);

                let quad = FsQuadPointsF {
                    x1: left,
                    y1: top,
                    x2: right,
                    y2: top,
                    x3: left,
                    y3: bottom,
                    x4: right,
                    y4: bottom,
                };
                let _ = (self.api.annot_append_attachment_points)(annot, &quad);
            }

            let bounds = FsRectF {
                left: min_x,
                top: max_y,
                right: max_x,
                bottom: min_y,
            };
            let _ = (self.api.annot_set_rect)(annot, &bounds);
            let _ = (self.api.annot_set_color)(annot, FPDF_ANNOT_COLORTYPE_COLOR, r, g, b, alpha as c_uint);
            (self.api.page_close_annot)(annot);
            (self.api.close_page)(page);
        }

        Ok(())
    }

    /// Adds a standard PDF `/Ink` annotation (used for both Pen strokes and Freehand Highlighter).
    /// Writes both standard `/InkList` metadata AND a stroked appearance path object so strokes
    /// render immediately in PDFium as well as Chrome, Edge, Acrobat, and other PDF viewers.
    pub fn add_ink_annotation(
        &self,
        page_index: usize,
        norm_points: &[(f32, f32)],
        rgb_hex: u32,
        alpha: u8,
        stroke_width_pts: f32,
    ) -> Result<(), String> {
        if page_index >= self.page_count || norm_points.len() < 2 {
            return Err("Stroke too short.".to_string());
        }
        let r = ((rgb_hex >> 16) & 0xFF) as c_uint;
        let g = ((rgb_hex >> 8) & 0xFF) as c_uint;
        let b = (rgb_hex & 0xFF) as c_uint;

        unsafe {
            let page = (self.api.load_page)(self.handle, page_index as c_int);
            if page.is_null() {
                return Err("Failed to load page for ink annotation.".to_string());
            }

            let annot = (self.api.page_create_annot)(page, FPDF_ANNOT_INK);
            if annot.is_null() {
                (self.api.close_page)(page);
                return Err("Failed to create PDF ink annotation.".to_string());
            }

            let _ = (self.api.annot_set_flags)(annot, FPDF_ANNOT_FLAG_PRINT);

            let mut pts = Vec::with_capacity(norm_points.len());
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;

            for &(nx, ny) in norm_points {
                let (px, py) = self.norm_to_pdf_point(page, nx, ny);
                let x = px as f32;
                let y = py as f32;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                pts.push(FsPointF { x, y });
            }

            let pad = stroke_width_pts.max(4.0);
            let bounds = FsRectF {
                left: min_x - pad,
                top: max_y + pad,
                right: max_x + pad,
                bottom: min_y - pad,
            };

            // 1. Standard /InkList, /Rect, /BS, /C, /CA for cross-viewer interoperability
            let _ = (self.api.annot_add_ink_stroke)(annot, pts.as_ptr(), pts.len());
            let _ = (self.api.annot_set_rect)(annot, &bounds);
            let _ = (self.api.annot_set_border)(annot, 0.0, 0.0, stroke_width_pts);
            let _ = (self.api.annot_set_color)(annot, FPDF_ANNOT_COLORTYPE_COLOR, r, g, b, alpha as c_uint);

            // 2. Append stroked path object so PDFium builds a visible /AP /N appearance stream
            let path_obj = (self.api.pageobj_create_new_path)(pts[0].x, pts[0].y);
            if !path_obj.is_null() {
                for pt in &pts[1..] {
                    let _ = (self.api.path_line_to)(path_obj, pt.x, pt.y);
                }
                let _ = (self.api.pageobj_set_stroke_color)(path_obj, r, g, b, alpha as c_uint);
                let _ = (self.api.pageobj_set_stroke_width)(path_obj, stroke_width_pts);
                let _ = (self.api.pageobj_set_line_cap)(path_obj, FPDF_LINECAP_ROUND);
                let _ = (self.api.pageobj_set_line_join)(path_obj, FPDF_LINEJOIN_ROUND);
                let _ = (self.api.path_set_draw_mode)(path_obj, FPDF_FILLMODE_NONE, 1);
                if (self.api.annot_append_object)(annot, path_obj) == 0 {
                    (self.api.pageobj_destroy)(path_obj);
                }
            }

            (self.api.page_close_annot)(annot);
            (self.api.close_page)(page);
        }

        Ok(())
    }

    /// Erases any markup (`/Highlight`, `/Underline`, `/Squiggly`, `/StrikeOut`) or `/Ink`
    /// annotation touching the normalized point `(nx, ny)`. Works on annotations made in any viewer.
    pub fn erase_annotation_at(&self, page_index: usize, nx: f32, ny: f32, radius_pts: f32) -> bool {
        if page_index >= self.page_count {
            return false;
        }
        unsafe {
            let page = (self.api.load_page)(self.handle, page_index as c_int);
            if page.is_null() {
                return false;
            }
            let (px_d, py_d) = self.norm_to_pdf_point(page, nx, ny);
            let px = px_d as f32;
            let py = py_d as f32;

            let count = (self.api.page_get_annot_count)(page);
            let mut removed = false;

            // Iterate backwards so the topmost annotation is erased first
            for i in (0..count).rev() {
                let annot = (self.api.page_get_annot)(page, i);
                if annot.is_null() {
                    continue;
                }
                let subtype = (self.api.annot_get_subtype)(annot);
                let mut rect = FsRectF {
                    left: 0.0,
                    top: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                };
                let has_rect = (self.api.annot_get_rect)(annot, &mut rect) != 0;
                (self.api.page_close_annot)(annot);

                let erasable = matches!(
                    subtype,
                    FPDF_ANNOT_HIGHLIGHT
                        | FPDF_ANNOT_UNDERLINE
                        | FPDF_ANNOT_SQUIGGLY
                        | FPDF_ANNOT_STRIKEOUT
                        | FPDF_ANNOT_INK
                );
                if has_rect && erasable {
                    let min_x = rect.left.min(rect.right) - radius_pts;
                    let max_x = rect.left.max(rect.right) + radius_pts;
                    let min_y = rect.bottom.min(rect.top) - radius_pts;
                    let max_y = rect.bottom.max(rect.top) + radius_pts;
                    if px >= min_x && px <= max_x && py >= min_y && py <= max_y {
                        if (self.api.page_remove_annot)(page, i) != 0 {
                            removed = true;
                            break;
                        }
                    }
                }
            }

            (self.api.close_page)(page);
            removed
        }
    }

    /// Saves the current document (including all embedded annotations) to `dest_path`.
    pub fn save_to_path(&self, dest_path: &Path) -> Result<(), String> {
        let file = File::create(dest_path)
            .map_err(|e| format!("Cannot create '{}': {}", dest_path.display(), e))?;
        let mut writer = BufWriter::new(file);

        let mut fw = RustFileWrite {
            base: FpdfFileWrite {
                version: 1,
                write_block: file_write_block,
            },
            writer: &mut writer,
            failed: false,
        };

        let ok = unsafe { (self.api.save_as_copy)(self.handle, &mut fw.base, FPDF_NO_INCREMENTAL) };
        let flush_res = writer.flush();

        if ok == 0 || fw.failed || flush_res.is_err() {
            let _ = std::fs::remove_file(dest_path);
            return Err(format!("Failed writing PDF to '{}'.", dest_path.display()));
        }
        Ok(())
    }

    /// Losslessly extracts a user-specified page range (e.g. `"1-12, 45, 80-95"`) into a brand new PDF file.
    pub fn extract_pages_to_pdf(&self, page_range: &str, dest_path: &Path) -> Result<(), String> {
        let cleaned = page_range.trim();
        let range_cstr = if cleaned.is_empty() {
            None
        } else {
            Some(
                CString::new(cleaned)
                    .map_err(|_| "Page range contains invalid characters.".to_string())?,
            )
        };

        let new_doc = unsafe { (self.api.create_new_document)() };
        if new_doc.is_null() {
            return Err("Failed to create target PDF document.".to_string());
        }

        let range_ptr = range_cstr.as_ref().map(|c| c.as_ptr()).unwrap_or(ptr::null());
        let imported = unsafe { (self.api.import_pages)(new_doc, self.handle, range_ptr, 0) };
        if imported == 0 {
            unsafe { (self.api.close_document)(new_doc) };
            return Err(format!(
                "Invalid page range '{}'. Example format: 1-5, 8, 12-20",
                cleaned
            ));
        }

        let file = File::create(dest_path)
            .map_err(|e| format!("Cannot create '{}': {}", dest_path.display(), e))?;
        let mut writer = BufWriter::new(file);
        let mut fw = RustFileWrite {
            base: FpdfFileWrite {
                version: 1,
                write_block: file_write_block,
            },
            writer: &mut writer,
            failed: false,
        };

        let ok = unsafe { (self.api.save_as_copy)(new_doc, &mut fw.base, FPDF_NO_INCREMENTAL) };
        let flush_res = writer.flush();
        unsafe { (self.api.close_document)(new_doc) };

        if ok == 0 || fw.failed || flush_res.is_err() {
            let _ = std::fs::remove_file(dest_path);
            return Err(format!("Failed saving extracted PDF to '{}'.", dest_path.display()));
        }
        Ok(())
    }
}

impl Drop for PdfDocument {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                (self.api.close_document)(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

/// Converts a normalized screen-space point on a rotated page back into unrotated page-space `[0, 1]`.
pub fn unrotate_norm_point(sx: f32, sy: f32, rotation_quadrants: u8) -> (f32, f32) {
    match rotation_quadrants % 4 {
        0 => (sx, sy),
        1 => (sy, 1.0 - sx),
        2 => (1.0 - sx, 1.0 - sy),
        _ => (1.0 - sy, sx),
    }
}

/// Converts an unrotated page-space normalized rectangle into screen-space normalized coordinates
/// for the current page rotation.
pub fn rotate_norm_rect(r: NormRect, rotation_quadrants: u8) -> NormRect {
    let transform = |px: f32, py: f32| -> (f32, f32) {
        match rotation_quadrants % 4 {
            0 => (px, py),
            1 => (1.0 - py, px),
            2 => (1.0 - px, 1.0 - py),
            _ => (py, 1.0 - px),
        }
    };
    let (ax, ay) = transform(r.x0, r.y0);
    let (bx, by) = transform(r.x1, r.y1);
    NormRect {
        x0: ax.min(bx),
        y0: ay.min(by),
        x1: ax.max(bx),
        y1: ay.max(by),
    }
}
