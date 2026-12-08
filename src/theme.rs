use crate::types::NightVisionMode;
use egui::{Color32, FontData, FontDefinitions, FontFamily, Rounding, Stroke, Style, Visuals};
use std::path::PathBuf;

/// Load a Linux Japanese/CJK fallback font (Noto Sans CJK JP / Noto Sans JP / Droid Sans Fallback /
/// IPA Gothic / VL Gothic) into egui's Proportional and Monospace font stacks so Japanese glyphs
/// render crisply without missing-glyph boxes (`□□□`).
pub fn install_cjk_fonts(ctx: &egui::Context) -> Option<String> {
    let rel_candidates = [
        "opentype/noto/NotoSansCJK-Regular.ttc",
        "noto-cjk/NotoSansCJK-Regular.ttc",
        "google-noto-cjk/NotoSansCJK-Regular.ttc",
        "opentype/noto/NotoSansJP-Regular.otf",
        "truetype/noto/NotoSansJP-Regular.ttf",
        "noto/NotoSansJP-Regular.otf",
        "noto/NotoSansCJKjp-Regular.otf",
        "truetype/droid/DroidSansFallbackFull.ttf",
        "droid/DroidSansFallbackFull.ttf",
        "truetype/fonts-japanese-gothic.ttf",
        "opentype/ipafont-gothic/ipag.ttf",
        "truetype/vlgothic/VL-Gothic-Regular.ttf",
        "truetype/takao-gothic/TakaoPGothic.ttf",
        "truetype/wqy/wqy-zenhei.ttc",
        "truetype/unifont/unifont.ttf",
    ];

    let mut roots = vec![
        PathBuf::from("/usr/share/fonts"),
        PathBuf::from("/usr/local/share/fonts"),
        PathBuf::from("/run/host/fonts"),
        PathBuf::from("/run/host/user-fonts"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        roots.push(PathBuf::from(&home).join(".local/share/fonts"));
        roots.push(PathBuf::from(home).join(".fonts"));
    }

    let mut chosen: Option<(PathBuf, Vec<u8>)> = None;
    'outer: for rel in &rel_candidates {
        for root in &roots {
            let p = root.join(rel);
            if p.is_file() {
                if let Ok(bytes) = std::fs::read(&p) {
                    if !bytes.is_empty() {
                        chosen = Some((p, bytes));
                        break 'outer;
                    }
                }
            }
        }
    }

    let (path, bytes) = chosen?;
    let mut fonts = FontDefinitions::default();
    let mut fd = FontData::from_owned(bytes);
    fd.index = 0; // Index 0 is JP in NotoSansCJK-Regular.ttc (and the sole face in .ttf/.otf)
    fonts.font_data.insert("linux_cjk_jp".to_owned(), fd);

    if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
        prop.push("linux_cjk_jp".to_owned());
    }
    if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
        mono.push("linux_cjk_jp".to_owned());
    }

    ctx.set_fonts(fonts);
    Some(path.to_string_lossy().to_string())
}

#[derive(Debug, Clone, Copy)]
pub struct AppPalette {
    pub night_mode: NightVisionMode,
    pub night_vision: bool,
    pub bg_deep: Color32,
    pub bg_panel: Color32,
    pub bg_card: Color32,
    pub bg_control: Color32,
    pub bg_hover: Color32,
    pub bg_active: Color32,
    pub bg_input: Color32,
    pub border: Color32,
    pub text_primary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub good: Color32,
    pub warn: Color32,
    pub danger: Color32,
    pub rec_red: Color32,
    pub hist_r: Color32,
    pub hist_g: Color32,
    pub hist_b: Color32,
    pub hist_luma: Color32,
    pub ideal_band: Color32,
}

impl AppPalette {
    /// Standard Dark UI (`NightVisionMode::Off`)
    pub fn dark() -> Self {
        Self {
            night_mode: NightVisionMode::Off,
            night_vision: false,
            bg_deep: Color32::from_rgb(9, 12, 18),
            bg_panel: Color32::from_rgb(15, 19, 28),
            bg_card: Color32::from_rgb(22, 28, 40),
            bg_control: Color32::from_rgb(30, 38, 54),
            bg_hover: Color32::from_rgb(38, 50, 72),
            bg_active: Color32::from_rgb(46, 64, 94),
            bg_input: Color32::from_rgb(12, 16, 24),
            border: Color32::from_rgb(46, 58, 80),
            text_primary: Color32::from_rgb(232, 238, 248),
            text_muted: Color32::from_rgb(142, 158, 184),
            accent: Color32::from_rgb(56, 189, 248),
            accent_soft: Color32::from_rgba_unmultiplied(56, 189, 248, 52),
            good: Color32::from_rgb(52, 211, 153),
            warn: Color32::from_rgb(251, 191, 36),
            danger: Color32::from_rgb(248, 113, 113),
            rec_red: Color32::from_rgb(220, 38, 38),
            hist_r: Color32::from_rgb(239, 68, 68),
            hist_g: Color32::from_rgb(34, 197, 94),
            hist_b: Color32::from_rgb(59, 130, 246),
            hist_luma: Color32::from_rgb(226, 232, 240),
            ideal_band: Color32::from_rgba_unmultiplied(34, 197, 94, 38),
        }
    }

    /// Night Red (Improved Astronomy Red — high readability without glare)
    /// Background: #0B0202 | Panels: #170505 | Borders: #5A1414
    /// Primary Text: #FF6B6B | Secondary: #C93B3B | Accent: #FF2E2E
    pub fn night_red() -> Self {
        Self {
            night_mode: NightVisionMode::Red,
            night_vision: true,
            bg_deep: Color32::from_rgb(0x0B, 0x02, 0x02),
            bg_panel: Color32::from_rgb(0x17, 0x05, 0x05),
            bg_card: Color32::from_rgb(0x23, 0x08, 0x08),
            bg_control: Color32::from_rgb(0x32, 0x0C, 0x0C),
            bg_hover: Color32::from_rgb(0x44, 0x10, 0x10),
            bg_active: Color32::from_rgb(0x5E, 0x14, 0x14),
            bg_input: Color32::from_rgb(0x11, 0x03, 0x03),
            border: Color32::from_rgb(0x5A, 0x14, 0x14),
            text_primary: Color32::from_rgb(0xFF, 0x6B, 0x6B),
            text_muted: Color32::from_rgb(0xC9, 0x3B, 0x3B),
            accent: Color32::from_rgb(0xFF, 0x2E, 0x2E),
            accent_soft: Color32::from_rgba_unmultiplied(0xFF, 0x2E, 0x2E, 68),
            good: Color32::from_rgb(0xFF, 0x85, 0x85),
            warn: Color32::from_rgb(0xFF, 0x99, 0x55),
            danger: Color32::from_rgb(0xFF, 0x2E, 0x2E),
            rec_red: Color32::from_rgb(0xCC, 0x18, 0x18),
            hist_r: Color32::from_rgb(0xFF, 0x2E, 0x2E),
            hist_g: Color32::from_rgb(0xE8, 0x5C, 0x5C),
            hist_b: Color32::from_rgb(0xC2, 0x38, 0x38),
            hist_luma: Color32::from_rgb(0xFF, 0x9E, 0x9E),
            ideal_band: Color32::from_rgba_unmultiplied(0xFF, 0x2E, 0x2E, 46),
        }
    }

    /// Night Amber (Warm Orange — comfortable for long lunar/planetary sessions)
    /// Background: #0B0501 | Panels: #1A0D03 | Borders: #6B3408
    /// Primary Text: #FFB347 | Secondary: #D47A1E | Accent: #FF8C00
    pub fn night_amber() -> Self {
        Self {
            night_mode: NightVisionMode::Amber,
            night_vision: true,
            bg_deep: Color32::from_rgb(0x0B, 0x05, 0x01),
            bg_panel: Color32::from_rgb(0x1A, 0x0D, 0x03),
            bg_card: Color32::from_rgb(0x27, 0x14, 0x05),
            bg_control: Color32::from_rgb(0x38, 0x1C, 0x07),
            bg_hover: Color32::from_rgb(0x4D, 0x26, 0x0A),
            bg_active: Color32::from_rgb(0x66, 0x32, 0x0B),
            bg_input: Color32::from_rgb(0x12, 0x08, 0x02),
            border: Color32::from_rgb(0x6B, 0x34, 0x08),
            text_primary: Color32::from_rgb(0xFF, 0xB3, 0x47),
            text_muted: Color32::from_rgb(0xD4, 0x7A, 0x1E),
            accent: Color32::from_rgb(0xFF, 0x8C, 0x00),
            accent_soft: Color32::from_rgba_unmultiplied(0xFF, 0x8C, 0x00, 68),
            good: Color32::from_rgb(0xFF, 0xC8, 0x6B),
            warn: Color32::from_rgb(0xFF, 0x9F, 0x1C),
            danger: Color32::from_rgb(0xFF, 0x52, 0x32),
            rec_red: Color32::from_rgb(0xCC, 0x3B, 0x10),
            hist_r: Color32::from_rgb(0xFF, 0x64, 0x1A),
            hist_g: Color32::from_rgb(0xFF, 0xB3, 0x47),
            hist_b: Color32::from_rgb(0xD4, 0x7A, 0x1E),
            hist_luma: Color32::from_rgb(0xFF, 0xD9, 0x99),
            ideal_band: Color32::from_rgba_unmultiplied(0xFF, 0x8C, 0x00, 46),
        }
    }

    /// Night Purple (Deep Violet/Magenta — low-glare alternative)
    /// Background: #08020D | Panels: #140621 | Borders: #4E1E7A
    /// Primary Text: #D29BFF | Secondary: #9E5CE6 | Accent: #A855F7
    pub fn night_purple() -> Self {
        Self {
            night_mode: NightVisionMode::Purple,
            night_vision: true,
            bg_deep: Color32::from_rgb(0x08, 0x02, 0x0D),
            bg_panel: Color32::from_rgb(0x14, 0x06, 0x21),
            bg_card: Color32::from_rgb(0x1F, 0x0A, 0x33),
            bg_control: Color32::from_rgb(0x2D, 0x10, 0x4A),
            bg_hover: Color32::from_rgb(0x3F, 0x16, 0x66),
            bg_active: Color32::from_rgb(0x55, 0x1F, 0x88),
            bg_input: Color32::from_rgb(0x0E, 0x04, 0x18),
            border: Color32::from_rgb(0x4E, 0x1E, 0x7A),
            text_primary: Color32::from_rgb(0xD2, 0x9B, 0xFF),
            text_muted: Color32::from_rgb(0x9E, 0x5C, 0xE6),
            accent: Color32::from_rgb(0xA8, 0x55, 0xF7),
            accent_soft: Color32::from_rgba_unmultiplied(0xA8, 0x55, 0xF7, 72),
            good: Color32::from_rgb(0xE0, 0xB8, 0xFF),
            warn: Color32::from_rgb(0xE8, 0x79, 0xF9),
            danger: Color32::from_rgb(0xF4, 0x3F, 0x5E),
            rec_red: Color32::from_rgb(0xB8, 0x1D, 0x58),
            hist_r: Color32::from_rgb(0xE8, 0x79, 0xF9),
            hist_g: Color32::from_rgb(0xC0, 0x84, 0xFC),
            hist_b: Color32::from_rgb(0x8B, 0x5C, 0xF6),
            hist_luma: Color32::from_rgb(0xEC, 0xD4, 0xFF),
            ideal_band: Color32::from_rgba_unmultiplied(0xA8, 0x55, 0xF7, 48),
        }
    }

    pub fn for_mode(mode: NightVisionMode) -> Self {
        match mode {
            NightVisionMode::Off => Self::dark(),
            NightVisionMode::Red => Self::night_red(),
            NightVisionMode::Amber => Self::night_amber(),
            NightVisionMode::Purple => Self::night_purple(),
        }
    }
}

pub fn apply_theme(ctx: &egui::Context, mode: NightVisionMode) -> AppPalette {
    apply_palette(ctx, AppPalette::for_mode(mode))
}

pub fn apply_palette(ctx: &egui::Context, p: AppPalette) -> AppPalette {
    let mut style: Style = (*ctx.style()).clone();
    let mut v = Visuals::dark();

    v.window_fill = p.bg_panel;
    v.panel_fill = p.bg_panel;
    v.faint_bg_color = p.bg_card;
    v.extreme_bg_color = p.bg_input;
    v.code_bg_color = p.bg_input;
    v.override_text_color = Some(p.text_primary);
    v.hyperlink_color = p.accent;

    // High-contrast selection, slider trailing fill, and active tab highlight
    v.selection.bg_fill = p.accent_soft;
    v.selection.stroke = Stroke::new(1.5_f32, p.accent);

    // Non-interactive labels & frames
    v.widgets.noninteractive.bg_fill = p.bg_card;
    v.widgets.noninteractive.weak_bg_fill = p.bg_panel;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.1_f32, p.text_primary);
    v.widgets.noninteractive.rounding = Rounding::same(6.0);

    // Inactive buttons, checkboxes, slider tracks & thumbs (clear contrast vs panel!)
    v.widgets.inactive.bg_fill = p.bg_control;
    v.widgets.inactive.weak_bg_fill = p.bg_control;
    v.widgets.inactive.bg_stroke = Stroke::new(1.2_f32, p.border);
    v.widgets.inactive.fg_stroke = Stroke::new(1.4_f32, p.text_primary);
    v.widgets.inactive.rounding = Rounding::same(6.0);

    // Hovered controls
    v.widgets.hovered.bg_fill = p.bg_hover;
    v.widgets.hovered.weak_bg_fill = p.bg_hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.3_f32, p.accent);
    v.widgets.hovered.fg_stroke = Stroke::new(1.6_f32, p.text_primary);
    v.widgets.hovered.rounding = Rounding::same(6.0);

    // Active / pressed controls & dragged slider thumbs
    v.widgets.active.bg_fill = p.bg_active;
    v.widgets.active.weak_bg_fill = p.bg_active;
    v.widgets.active.bg_stroke = Stroke::new(1.6_f32, p.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.8_f32, p.text_primary);
    v.widgets.active.rounding = Rounding::same(6.0);

    // Open dropdowns / ComboBoxes
    v.widgets.open.bg_fill = p.bg_hover;
    v.widgets.open.weak_bg_fill = p.bg_hover;
    v.widgets.open.bg_stroke = Stroke::new(1.3_f32, p.accent);
    v.widgets.open.fg_stroke = Stroke::new(1.4_f32, p.text_primary);
    v.widgets.open.rounding = Rounding::same(6.0);

    v.window_rounding = Rounding::same(8.0);
    v.window_stroke = Stroke::new(1.2_f32, p.border);
    v.popup_shadow = egui::epaint::Shadow::NONE;

    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(6.0, 6.0);
    style.spacing.button_padding = egui::vec2(8.0, 4.0);
    style.spacing.slider_width = 128.0;
    style.spacing.interact_size.y = 24.0;
    ctx.set_style(style);
    p
}

pub fn fine_slider_log_f32(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
    suffix: &str,
    decimals: usize,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.allocate_ui_with_layout(
            egui::vec2(76.0, 22.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.label(egui::RichText::new(label).size(11.5));
            },
        );
        if ui.add_sized([22.0, 22.0], egui::Button::new("-")).clicked() {
            let delta = if *value < 1.0 { 0.05 } else { step };
            *value = (*value - delta).clamp(*range.start(), *range.end());
            changed = true;
        }
        let track_w = (ui.available_width() - 94.0).max(46.0);
        ui.spacing_mut().slider_width = track_w;
        let slider = egui::Slider::new(value, range.clone())
            .logarithmic(true)
            .show_value(false)
            .trailing_fill(true);
        if ui.add(slider).changed() {
            changed = true;
        }
        if ui.add_sized([22.0, 22.0], egui::Button::new("+")).clicked() {
            let delta = if *value < 1.0 { 0.05 } else { step };
            *value = (*value + delta).clamp(*range.start(), *range.end());
            changed = true;
        }
        let drag = egui::DragValue::new(value)
            .range(range)
            .speed(step * 0.25)
            .fixed_decimals(decimals)
            .suffix(suffix);
        if ui.add_sized([62.0, 22.0], drag).changed() {
            changed = true;
        }
    });
    changed
}

/// Reusable high-usability slider with fine-tune `-` / `+` steppers and direct numeric entry.
pub fn fine_slider_f32(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
    suffix: &str,
    decimals: usize,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.allocate_ui_with_layout(
            egui::vec2(76.0, 22.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.label(egui::RichText::new(label).size(11.5));
            },
        );
        if ui.add_sized([22.0, 22.0], egui::Button::new("-")).clicked() {
            *value = (*value - step).clamp(*range.start(), *range.end());
            changed = true;
        }
        let track_w = (ui.available_width() - 94.0).max(46.0);
        ui.spacing_mut().slider_width = track_w;
        let slider = egui::Slider::new(value, range.clone())
            .show_value(false)
            .trailing_fill(true);
        if ui.add(slider).changed() {
            changed = true;
        }
        if ui.add_sized([22.0, 22.0], egui::Button::new("+")).clicked() {
            *value = (*value + step).clamp(*range.start(), *range.end());
            changed = true;
        }
        let drag = egui::DragValue::new(value)
            .range(range)
            .speed(step * 0.5)
            .fixed_decimals(decimals)
            .suffix(suffix);
        if ui.add_sized([62.0, 22.0], drag).changed() {
            changed = true;
        }
    });
    changed
}

/// Compile-time embedded ASTROCAP branding assets (work identically in debug & --release builds
/// with zero relative-path dependencies at runtime).
const ASTROCAP_ICON_PNG: &[u8] = include_bytes!("../assets/astrocap-icon.png");
const ASTROCAP_LOGO_PNG: &[u8] = include_bytes!("../assets/astrocap-logo.png");

fn decode_embedded_png_rgba(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let src = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => src.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for ch in src.chunks_exact(3) {
                out.extend_from_slice(&[ch[0], ch[1], ch[2], 255]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in src {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for ch in src.chunks_exact(2) {
                out.extend_from_slice(&[ch[0], ch[0], ch[0], ch[1]]);
            }
            out
        }
        _ => return None,
    };
    Some((rgba, info.width, info.height))
}

/// Convert RGBA pixels to luminance-preserving monochrome white (with original alpha)
/// so Night Vision tint multiplication keeps cyan/blue logo accents crisp and high-contrast!
fn rgba_to_luma_white(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for ch in rgba.chunks_exact(4) {
        let r = ch[0] as f32;
        let g = ch[1] as f32;
        let b = ch[2] as f32;
        // Perceptual peak-blended luma so vibrant cyan emblem matches white wordmark brightness
        let luma = (0.299 * r + 0.587 * g + 0.114 * b).max(r.max(g).max(b) * 0.85);
        let v = luma.clamp(0.0, 255.0) as u8;
        out.extend_from_slice(&[v, v, v, ch[3]]);
    }
    out
}

/// Decode the embedded `astrocap-icon.png` into native `egui::IconData` for window & taskbar icons.
pub fn load_window_icon() -> Option<egui::IconData> {
    let (rgba, width, height) = decode_embedded_png_rgba(ASTROCAP_ICON_PNG)?;
    Some(egui::IconData { rgba, width, height })
}

pub struct BrandTextures {
    pub icon_color: Option<egui::TextureHandle>,
    pub icon_mono: Option<egui::TextureHandle>,
    pub logo_color: Option<egui::TextureHandle>,
    pub logo_mono: Option<egui::TextureHandle>,
    pub logo_aspect: f32,
}

impl BrandTextures {
    pub fn load(ctx: &egui::Context) -> Self {
        let opts = egui::TextureOptions::LINEAR;
        let (icon_color, icon_mono) = if let Some((rgba, w, h)) = decode_embedded_png_rgba(ASTROCAP_ICON_PNG) {
            let c_img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
            let m_rgba = rgba_to_luma_white(&rgba);
            let m_img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &m_rgba);
            (
                Some(ctx.load_texture("astrocap_brand_icon_color", c_img, opts)),
                Some(ctx.load_texture("astrocap_brand_icon_mono", m_img, opts)),
            )
        } else {
            (None, None)
        };

        let (logo_color, logo_mono, logo_aspect) =
            if let Some((rgba, w, h)) = decode_embedded_png_rgba(ASTROCAP_LOGO_PNG) {
                let c_img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                let m_rgba = rgba_to_luma_white(&rgba);
                let m_img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &m_rgba);
                let aspect = w as f32 / h.max(1) as f32;
                (
                    Some(ctx.load_texture("astrocap_brand_logo_color", c_img, opts)),
                    Some(ctx.load_texture("astrocap_brand_logo_mono", m_img, opts)),
                    aspect,
                )
            } else {
                (None, None, 4.1)
            };

        Self {
            icon_color,
            icon_mono,
            logo_color,
            logo_mono,
            logo_aspect,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_night_vision_palettes_match_exact_high_contrast_spec() {
        let red = AppPalette::for_mode(NightVisionMode::Red);
        assert_eq!(red.bg_deep, Color32::from_rgb(0x0B, 0x02, 0x02));
        assert_eq!(red.bg_panel, Color32::from_rgb(0x17, 0x05, 0x05));
        assert_eq!(red.border, Color32::from_rgb(0x5A, 0x14, 0x14));
        assert_eq!(red.text_primary, Color32::from_rgb(0xFF, 0x6B, 0x6B));
        assert_eq!(red.text_muted, Color32::from_rgb(0xC9, 0x3B, 0x3B));
        assert_eq!(red.accent, Color32::from_rgb(0xFF, 0x2E, 0x2E));

        let amber = AppPalette::for_mode(NightVisionMode::Amber);
        assert_eq!(amber.bg_deep, Color32::from_rgb(0x0B, 0x05, 0x01));
        assert_eq!(amber.bg_panel, Color32::from_rgb(0x1A, 0x0D, 0x03));
        assert_eq!(amber.border, Color32::from_rgb(0x6B, 0x34, 0x08));
        assert_eq!(amber.text_primary, Color32::from_rgb(0xFF, 0xB3, 0x47));
        assert_eq!(amber.text_muted, Color32::from_rgb(0xD4, 0x7A, 0x1E));
        assert_eq!(amber.accent, Color32::from_rgb(0xFF, 0x8C, 0x00));

        let purple = AppPalette::for_mode(NightVisionMode::Purple);
        assert_eq!(purple.bg_deep, Color32::from_rgb(0x08, 0x02, 0x0D));
        assert_eq!(purple.bg_panel, Color32::from_rgb(0x14, 0x06, 0x21));
        assert_eq!(purple.border, Color32::from_rgb(0x4E, 0x1E, 0x7A));
        assert_eq!(purple.text_primary, Color32::from_rgb(0xD2, 0x9B, 0xFF));
        assert_eq!(purple.text_muted, Color32::from_rgb(0x9E, 0x5C, 0xE6));
        assert_eq!(purple.accent, Color32::from_rgb(0xA8, 0x55, 0xF7));

        assert_eq!(NightVisionMode::Off.next(), NightVisionMode::Red);
        assert_eq!(NightVisionMode::Red.next(), NightVisionMode::Amber);
        assert_eq!(NightVisionMode::Amber.next(), NightVisionMode::Purple);
        assert_eq!(NightVisionMode::Purple.next(), NightVisionMode::Off);
    }

    #[test]
    fn test_embedded_branding_icon_and_logo_decode_cleanly() {
        let icon = load_window_icon().expect("Embedded astrocap-icon.png must decode");
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);

        let (logo_rgba, lw, lh) =
            decode_embedded_png_rgba(ASTROCAP_LOGO_PNG).expect("Embedded astrocap-logo.png must decode");
        assert!(lw > lh * 3, "Logo should be horizontal: {}x{}", lw, lh);
        assert_eq!(logo_rgba.len(), (lw * lh * 4) as usize);
        // Verify background transparency exists
        assert_eq!(logo_rgba[3], 0, "Top-left logo corner should be transparent");
    }
}
