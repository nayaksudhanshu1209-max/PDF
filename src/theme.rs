use serde::{Deserialize, Serialize};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemePreset {
    SlateDark,
    WarmCharcoal,
    NordSoft,
    CleanLight,
}

impl Default for ThemePreset {
    fn default() -> Self {
        Self::SlateDark
    }
}

impl ThemePreset {
    pub const ALL: [ThemePreset; 4] = [
        ThemePreset::SlateDark,
        ThemePreset::WarmCharcoal,
        ThemePreset::NordSoft,
        ThemePreset::CleanLight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::SlateDark => "Soft Slate Dark",
            Self::WarmCharcoal => "Warm Charcoal",
            Self::NordSoft => "Nord Slate",
            Self::CleanLight => "Soft Light",
        }
    }

    pub fn is_dark(self) -> bool {
        !matches!(self, Self::CleanLight)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PdfColorMode {
    SyncWithApp,
    OriginalPaper,
    SoftDarkPaper,
    WarmSepiaDark,
    SepiaLight,
}

impl Default for PdfColorMode {
    fn default() -> Self {
        Self::SyncWithApp
    }
}

impl PdfColorMode {
    pub const ALL: [PdfColorMode; 5] = [
        PdfColorMode::SyncWithApp,
        PdfColorMode::OriginalPaper,
        PdfColorMode::SoftDarkPaper,
        PdfColorMode::WarmSepiaDark,
        PdfColorMode::SepiaLight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::SyncWithApp => "Match App Theme",
            Self::OriginalPaper => "Original Paper",
            Self::SoftDarkPaper => "Soft Dark Paper",
            Self::WarmSepiaDark => "Warm Dark Sepia",
            Self::SepiaLight => "Warm Light Paper",
        }
    }

    pub fn resolved(self, app_is_dark: bool) -> PdfColorMode {
        match self {
            Self::SyncWithApp => {
                if app_is_dark {
                    Self::SoftDarkPaper
                } else {
                    Self::OriginalPaper
                }
            }
            other => other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn from_hex(hex: u32) -> Self {
        let r = ((hex >> 16) & 0xFF) as f32 / 255.0;
        let g = ((hex >> 8) & 0xFF) as f32 / 255.0;
        let b = (hex & 0xFF) as f32 / 255.0;
        Self { r, g, b, a: 1.0 }
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    pub const fn to_d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: self.r,
            g: self.g,
            b: self.b,
            a: self.a,
        }
    }

    pub fn to_rgba_u8(self) -> (u8, u8, u8, u8) {
        (
            (self.r.clamp(0.0, 1.0) * 255.0) as u8,
            (self.g.clamp(0.0, 1.0) * 255.0) as u8,
            (self.b.clamp(0.0, 1.0) * 255.0) as u8,
            (self.a.clamp(0.0, 1.0) * 255.0) as u8,
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub canvas_bg: Color,
    pub titlebar_bg: Color,
    pub surface: Color,
    pub surface_elevated: Color,
    pub surface_hover: Color,
    pub surface_active: Color,
    pub border: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub accent_soft: Color,
    pub danger: Color,
    pub page_shadow: Color,
    pub selection_fill: Color,
    pub search_match: Color,
    pub search_match_active: Color,
    pub is_dark: bool,
    pub dwm_border_colorref: u32,
}

impl ThemePalette {
    pub fn for_preset(preset: ThemePreset) -> Self {
        // Core Slate Blue accent across all themes
        let slate_blue = Color::from_hex(0x5B7FA6);
        let slate_blue_hover = Color::from_hex(0x6E94BC);

        match preset {
            ThemePreset::SlateDark => Self {
                canvas_bg: Color::from_hex(0x16171C),
                titlebar_bg: Color::from_hex(0x1B1D24),
                surface: Color::from_hex(0x20232B).with_alpha(0.96),
                surface_elevated: Color::from_hex(0x242832).with_alpha(0.98),
                surface_hover: Color::from_hex(0x2C313E),
                surface_active: Color::from_hex(0x353C4B),
                border: Color::from_hex(0x303644),
                text_primary: Color::from_hex(0xE4E7EE),
                text_secondary: Color::from_hex(0x9FA7B8),
                text_muted: Color::from_hex(0x6E7688),
                accent: slate_blue,
                accent_hover: slate_blue_hover,
                accent_soft: slate_blue.with_alpha(0.22),
                danger: Color::from_hex(0xC95A62),
                page_shadow: Color::rgba(0.0, 0.0, 0.0, 0.38),
                selection_fill: slate_blue.with_alpha(0.32),
                search_match: Color::from_hex(0xD8A657).with_alpha(0.35),
                search_match_active: Color::from_hex(0xE89B4C).with_alpha(0.65),
                is_dark: true,
                dwm_border_colorref: 0x0044_3630, // COLORREF is 0x00BBGGRR
            },
            ThemePreset::WarmCharcoal => Self {
                canvas_bg: Color::from_hex(0x181716),
                titlebar_bg: Color::from_hex(0x1E1C1A),
                surface: Color::from_hex(0x242220).with_alpha(0.96),
                surface_elevated: Color::from_hex(0x2B2825).with_alpha(0.98),
                surface_hover: Color::from_hex(0x332F2B),
                surface_active: Color::from_hex(0x3D3833),
                border: Color::from_hex(0x383430),
                text_primary: Color::from_hex(0xE8E3DC),
                text_secondary: Color::from_hex(0xA9A197),
                text_muted: Color::from_hex(0x787169),
                accent: slate_blue,
                accent_hover: slate_blue_hover,
                accent_soft: slate_blue.with_alpha(0.24),
                danger: Color::from_hex(0xC95A62),
                page_shadow: Color::rgba(0.0, 0.0, 0.0, 0.42),
                selection_fill: slate_blue.with_alpha(0.34),
                search_match: Color::from_hex(0xD8A657).with_alpha(0.35),
                search_match_active: Color::from_hex(0xE89B4C).with_alpha(0.65),
                is_dark: true,
                dwm_border_colorref: 0x0030_3438,
            },
            ThemePreset::NordSoft => Self {
                canvas_bg: Color::from_hex(0x1E222A),
                titlebar_bg: Color::from_hex(0x232832),
                surface: Color::from_hex(0x282E3A).with_alpha(0.96),
                surface_elevated: Color::from_hex(0x2E3543).with_alpha(0.98),
                surface_hover: Color::from_hex(0x363F50),
                surface_active: Color::from_hex(0x404B60),
                border: Color::from_hex(0x3A4354),
                text_primary: Color::from_hex(0xE5E9F0),
                text_secondary: Color::from_hex(0xA3B0C4),
                text_muted: Color::from_hex(0x748196),
                accent: Color::from_hex(0x648AB3),
                accent_hover: Color::from_hex(0x789EC7),
                accent_soft: Color::from_hex(0x648AB3).with_alpha(0.24),
                danger: Color::from_hex(0xBF616A),
                page_shadow: Color::rgba(0.0, 0.0, 0.0, 0.36),
                selection_fill: Color::from_hex(0x648AB3).with_alpha(0.34),
                search_match: Color::from_hex(0xEBCB8B).with_alpha(0.35),
                search_match_active: Color::from_hex(0xD08770).with_alpha(0.65),
                is_dark: true,
                dwm_border_colorref: 0x0054_433A,
            },
            ThemePreset::CleanLight => Self {
                canvas_bg: Color::from_hex(0xE9ECF1),
                titlebar_bg: Color::from_hex(0xF3F5F8),
                surface: Color::from_hex(0xFAFBFD).with_alpha(0.96),
                surface_elevated: Color::from_hex(0xFFFFFF).with_alpha(0.98),
                surface_hover: Color::from_hex(0xE5E9F0),
                surface_active: Color::from_hex(0xD8DFEA),
                border: Color::from_hex(0xCFD6E2),
                text_primary: Color::from_hex(0x1E222B),
                text_secondary: Color::from_hex(0x525B6D),
                text_muted: Color::from_hex(0x7F889A),
                accent: Color::from_hex(0x4B7099),
                accent_hover: Color::from_hex(0x3E6188),
                accent_soft: Color::from_hex(0x4B7099).with_alpha(0.16),
                danger: Color::from_hex(0xC94F58),
                page_shadow: Color::rgba(0.08, 0.11, 0.18, 0.16),
                selection_fill: Color::from_hex(0x4B7099).with_alpha(0.26),
                search_match: Color::from_hex(0xE5B54D).with_alpha(0.40),
                search_match_active: Color::from_hex(0xE58A3C).with_alpha(0.70),
                is_dark: false,
                dwm_border_colorref: 0x00E2_D6CF,
            },
        }
    }
}

/// Curated annotation swatch palette (RGB hex values)
pub const HIGHLIGHT_COLORS: [(&str, u32); 4] = [
    ("Warm Amber", 0xE8C75A),
    ("Slate Blue", 0x5B7FA6),
    ("Soft Mint", 0x62B38B),
    ("Muted Rose", 0xD47683),
];

pub const PEN_COLORS: [(&str, u32); 4] = [
    ("Slate Blue", 0x5B7FA6),
    ("Soft Coral", 0xD96B6B),
    ("Sage Green", 0x5EA880),
    ("Ink Graphite", 0x2B303B),
];

/// Transforms a BGRA8 rendered PDF page buffer in-place according to the active PDF color mode.
///
/// Uses a fast hue-preserving luminance inversion for soft dark modes so pure white paper maps to
/// gentle charcoal (never harsh #000000 OLED black) and pure black ink maps to soft off-white,
/// while preserving the hues of colored charts, highlights, and diagrams.
pub fn apply_pdf_color_mode(bgra: &mut [u8], mode: PdfColorMode, app_is_dark: bool) {
    let resolved = mode.resolved(app_is_dark);
    match resolved {
        PdfColorMode::OriginalPaper | PdfColorMode::SyncWithApp => {}
        PdfColorMode::SoftDarkPaper => {
            invert_luminance_soft(bgra, (28.0, 30.0, 36.0), (222.0, 225.0, 232.0));
        }
        PdfColorMode::WarmSepiaDark => {
            invert_luminance_soft(bgra, (31.0, 28.0, 25.0), (226.0, 217.0, 202.0));
        }
        PdfColorMode::SepiaLight => {
            for px in bgra.chunks_exact_mut(4) {
                let b = px[0] as u32;
                let g = px[1] as u32;
                let r = px[2] as u32;
                px[2] = ((r * 246) >> 8) as u8;
                px[1] = ((g * 238) >> 8) as u8;
                px[0] = ((b * 218) >> 8) as u8;
            }
        }
    }
}

#[inline]
fn invert_luminance_soft(bgra: &mut [u8], bg_rgb: (f32, f32, f32), fg_rgb: (f32, f32, f32)) {
    let (bg_r, bg_g, bg_b) = bg_rgb;
    let (fg_r, fg_g, fg_b) = fg_rgb;
    let span_r = fg_r - bg_r;
    let span_g = fg_g - bg_g;
    let span_b = fg_b - bg_b;

    for px in bgra.chunks_exact_mut(4) {
        let b = px[0] as f32;
        let g = px[1] as f32;
        let r = px[2] as f32;

        // Perceptual luminance in [0, 255]
        let lum = 0.299 * r + 0.587 * g + 0.114 * b;
        // Invert luminance: white (255) -> 0.0 (bg), black (0) -> 1.0 (fg)
        let inv_t = 1.0 - (lum * (1.0 / 255.0));

        let base_r = bg_r + inv_t * span_r;
        let base_g = bg_g + inv_t * span_g;
        let base_b = bg_b + inv_t * span_b;

        // Preserve chromatic hue with gentle damping so colored diagrams stay natural
        let chroma_scale = 0.78;
        let out_r = base_r + (r - lum) * chroma_scale;
        let out_g = base_g + (g - lum) * chroma_scale;
        let out_b = base_b + (b - lum) * chroma_scale;

        px[2] = out_r.clamp(0.0, 255.0) as u8;
        px[1] = out_g.clamp(0.0, 255.0) as u8;
        px[0] = out_b.clamp(0.0, 255.0) as u8;
    }
}
