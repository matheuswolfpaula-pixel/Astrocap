use crate::types::{
    AutoCenterState, BayerPattern, CameraControls, ColorSpace, DetectedStar, DisplayStretch,
    FocusAssistMode, FocusMetrics, HistogramStats, RawFrame, RoiRect,
};
use std::collections::VecDeque;
use std::fs;
use std::path::Path;

const CAL_MAGIC: &[u8; 8] = b"ACALDF01";

#[derive(Debug, Clone)]
pub struct CalibrationState {
    pub master_dark: Option<Vec<f32>>,
    pub dark_w: u32,
    pub dark_h: u32,
    pub dark_bit_depth: u32,
    pub dark_frames_count: u32,
    pub dark_target_frames: u32,
    pub apply_dark: bool,
    pub capturing_dark_remaining: u32,
    dark_accum: Vec<f64>,
    dark_accum_count: u32,

    pub master_flat: Option<Vec<f32>>,
    pub flat_w: u32,
    pub flat_h: u32,
    pub flat_bit_depth: u32,
    pub flat_frames_count: u32,
    pub flat_target_frames: u32,
    pub apply_flat: bool,
    pub capturing_flat_remaining: u32,
    flat_accum: Vec<f64>,
    flat_accum_count: u32,

    pub mismatch_warning: Option<String>,
}

impl Default for CalibrationState {
    fn default() -> Self {
        Self {
            master_dark: None,
            dark_w: 0,
            dark_h: 0,
            dark_bit_depth: 8,
            dark_frames_count: 0,
            dark_target_frames: 20,
            apply_dark: false,
            capturing_dark_remaining: 0,
            dark_accum: Vec::new(),
            dark_accum_count: 0,
            master_flat: None,
            flat_w: 0,
            flat_h: 0,
            flat_bit_depth: 8,
            flat_frames_count: 0,
            flat_target_frames: 20,
            apply_flat: false,
            capturing_flat_remaining: 0,
            flat_accum: Vec::new(),
            flat_accum_count: 0,
            mismatch_warning: None,
        }
    }
}

impl CalibrationState {
    pub fn start_dark_capture(&mut self, n: u32) {
        self.dark_accum.clear();
        self.dark_accum_count = 0;
        self.capturing_dark_remaining = n.max(1);
        self.mismatch_warning = None;
    }

    pub fn start_flat_capture(&mut self, n: u32) {
        self.flat_accum.clear();
        self.flat_accum_count = 0;
        self.capturing_flat_remaining = n.max(1);
        self.mismatch_warning = None;
    }

    pub fn clear_dark(&mut self) {
        self.master_dark = None;
        self.apply_dark = false;
        self.dark_frames_count = 0;
        self.capturing_dark_remaining = 0;
        self.mismatch_warning = None;
    }

    pub fn clear_flat(&mut self) {
        self.master_flat = None;
        self.apply_flat = false;
        self.flat_frames_count = 0;
        self.capturing_flat_remaining = 0;
        self.mismatch_warning = None;
    }

    /// Accumulate RGB24 frames into an averaged Master Dark or normalized Master Flat buffer.
    pub fn feed_rgb(&mut self, w: u32, h: u32, bit_depth: u32, rgb: &[u8]) {
        if self.capturing_dark_remaining > 0 {
            if self.dark_accum.len() != rgb.len() {
                self.dark_accum = vec![0.0; rgb.len()];
                self.dark_accum_count = 0;
            }
            for (acc, &v) in self.dark_accum.iter_mut().zip(rgb.iter()) {
                *acc += v as f64;
            }
            self.dark_accum_count += 1;
            self.capturing_dark_remaining -= 1;
            if self.capturing_dark_remaining == 0 && self.dark_accum_count > 0 {
                let inv = 1.0 / self.dark_accum_count as f64;
                self.master_dark = Some(self.dark_accum.iter().map(|&v| (v * inv) as f32).collect());
                self.dark_w = w;
                self.dark_h = h;
                self.dark_bit_depth = bit_depth;
                self.dark_frames_count = self.dark_accum_count;
                self.apply_dark = true;
                self.mismatch_warning = None;
            }
        }
        if self.capturing_flat_remaining > 0 {
            if self.flat_accum.len() != rgb.len() {
                self.flat_accum = vec![0.0; rgb.len()];
                self.flat_accum_count = 0;
            }
            for (acc, &v) in self.flat_accum.iter_mut().zip(rgb.iter()) {
                *acc += v as f64;
            }
            self.flat_accum_count += 1;
            self.capturing_flat_remaining -= 1;
            if self.capturing_flat_remaining == 0 && self.flat_accum_count > 0 {
                let inv = 1.0 / self.flat_accum_count as f64;
                let avg: Vec<f32> = self.flat_accum.iter().map(|&v| (v * inv) as f32).collect();
                let mean = avg.iter().copied().sum::<f32>() / avg.len().max(1) as f32;
                // Store normalized flat-field multiplier (mean / pixel_val == 1 / normalized_flat)
                // so real-time flat correction is a fast multiply with zero FPS drop!
                let norm: Vec<f32> = avg
                    .iter()
                    .map(|&v| if v > 4.0 { (mean / v).clamp(0.4, 2.5) } else { 1.0 })
                    .collect();
                self.master_flat = Some(norm);
                self.flat_w = w;
                self.flat_h = h;
                self.flat_bit_depth = bit_depth;
                self.flat_frames_count = self.flat_accum_count;
                self.apply_flat = true;
                self.mismatch_warning = None;
            }
        }
    }

    /// Apply real-time dark subtraction (`frame - dark`) and flat-field division (`frame / normalized_flat`).
    /// Automatically disables calibration and returns a non-blocking warning if frame resolution/ROI/bit-depth changes.
    pub fn apply_to_rgb(&mut self, w: u32, h: u32, bit_depth: u32, rgb: &mut [u8]) -> Option<String> {
        let mut new_warn: Option<String> = None;

        if self.apply_dark {
            if let Some(ref dark) = self.master_dark {
                if self.dark_w == w
                    && self.dark_h == h
                    && self.dark_bit_depth == bit_depth
                    && dark.len() == rgb.len()
                {
                    for (px, &d) in rgb.iter_mut().zip(dark.iter()) {
                        *px = (*px as f32 - d).clamp(0.0, 255.0) as u8;
                    }
                } else {
                    self.apply_dark = false;
                    new_warn = Some(format!(
                        "Live Dark auto-disabled: frame {}x{} ({}-bit) != Master Dark {}x{} ({}-bit)",
                        w, h, bit_depth, self.dark_w, self.dark_h, self.dark_bit_depth
                    ));
                }
            }
        }

        if self.apply_flat {
            if let Some(ref flat) = self.master_flat {
                if self.flat_w == w
                    && self.flat_h == h
                    && self.flat_bit_depth == bit_depth
                    && flat.len() == rgb.len()
                {
                    for (px, &g) in rgb.iter_mut().zip(flat.iter()) {
                        *px = (*px as f32 * g).clamp(0.0, 255.0) as u8;
                    }
                } else {
                    self.apply_flat = false;
                    let msg = format!(
                        "Live Flat auto-disabled: frame {}x{} ({}-bit) != Master Flat {}x{} ({}-bit)",
                        w, h, bit_depth, self.flat_w, self.flat_h, self.flat_bit_depth
                    );
                    new_warn = Some(match new_warn {
                        Some(prev) => format!("{} • {}", prev, msg),
                        None => msg,
                    });
                }
            }
        }

        if let Some(ref wmsg) = new_warn {
            self.mismatch_warning = Some(wmsg.clone());
        }
        new_warn
    }

    pub fn save_dark(&self, path: &Path) -> Result<(), String> {
        let buf = self
            .master_dark
            .as_ref()
            .ok_or_else(|| "No Master Dark captured yet".to_string())?;
        save_calibration_file(
            path,
            1,
            self.dark_w,
            self.dark_h,
            self.dark_bit_depth,
            self.dark_frames_count,
            buf,
        )
    }

    pub fn load_dark(&mut self, path: &Path) -> Result<(), String> {
        let (kind, w, h, bits, frames, buf) = load_calibration_file(path)?;
        if kind != 1 {
            return Err("Selected file is not an AstroCap Master Dark (.adark)".into());
        }
        self.master_dark = Some(buf);
        self.dark_w = w;
        self.dark_h = h;
        self.dark_bit_depth = bits;
        self.dark_frames_count = frames;
        self.apply_dark = true;
        self.mismatch_warning = None;
        Ok(())
    }

    pub fn save_flat(&self, path: &Path) -> Result<(), String> {
        let buf = self
            .master_flat
            .as_ref()
            .ok_or_else(|| "No Master Flat captured yet".to_string())?;
        save_calibration_file(
            path,
            2,
            self.flat_w,
            self.flat_h,
            self.flat_bit_depth,
            self.flat_frames_count,
            buf,
        )
    }

    pub fn load_flat(&mut self, path: &Path) -> Result<(), String> {
        let (kind, w, h, bits, frames, buf) = load_calibration_file(path)?;
        if kind != 2 {
            return Err("Selected file is not an AstroCap Master Flat (.aflat)".into());
        }
        self.master_flat = Some(buf);
        self.flat_w = w;
        self.flat_h = h;
        self.flat_bit_depth = bits;
        self.flat_frames_count = frames;
        self.apply_flat = true;
        self.mismatch_warning = None;
        Ok(())
    }
}

fn save_calibration_file(
    path: &Path,
    kind: u8,
    w: u32,
    h: u32,
    bit_depth: u32,
    frames: u32,
    data: &[f32],
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Create calibration folder failed: {}", e))?;
    }
    let mut bytes = Vec::with_capacity(25 + data.len() * 4);
    bytes.extend_from_slice(CAL_MAGIC);
    bytes.push(kind);
    bytes.extend_from_slice(&w.to_le_bytes());
    bytes.extend_from_slice(&h.to_le_bytes());
    bytes.extend_from_slice(&bit_depth.to_le_bytes());
    bytes.extend_from_slice(&frames.to_le_bytes());
    for &v in data {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    fs::write(path, &bytes).map_err(|e| format!("Failed to write {}: {}", path.display(), e))
}

fn load_calibration_file(path: &Path) -> Result<(u8, u32, u32, u32, u32, Vec<f32>), String> {
    let bytes = fs::read(path).map_err(|e| format!("Failed to read {}: {}", path.display(), e))?;
    if bytes.len() < 25 || &bytes[0..8] != CAL_MAGIC {
        return Err("Invalid AstroCap calibration file header".into());
    }
    let kind = bytes[8];
    let w = u32::from_le_bytes(bytes[9..13].try_into().unwrap());
    let h = u32::from_le_bytes(bytes[13..17].try_into().unwrap());
    let bit_depth = u32::from_le_bytes(bytes[17..21].try_into().unwrap());
    let frames = u32::from_le_bytes(bytes[21..25].try_into().unwrap());
    let expected_floats = (w as usize) * (h as usize) * 3;
    let payload = &bytes[25..];
    if payload.len() != expected_floats * 4 {
        return Err("Calibration file payload size mismatch".into());
    }
    let mut data = Vec::with_capacity(expected_floats);
    for ch in payload.chunks_exact(4) {
        data.push(f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]));
    }
    Ok((kind, w, h, bit_depth, frames, data))
}

/// Convert any RawFrame into an RGB24 buffer (performing debayering, YUYV, MJPG, or 16->8 scaling).
pub fn decode_to_rgb24(frame: &RawFrame, bayer_mode: BayerPattern) -> Vec<u8> {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let mut rgb = vec![0u8; w * h * 3];

    match frame.color_space {
        ColorSpace::Rgb24 => {
            let n = rgb.len().min(frame.data.len());
            rgb[..n].copy_from_slice(&frame.data[..n]);
        }
        ColorSpace::Mono8 => {
            for (i, &v) in frame.data.iter().take(w * h).enumerate() {
                let o = i * 3;
                rgb[o] = v;
                rgb[o + 1] = v;
                rgb[o + 2] = v;
            }
        }
        ColorSpace::Mono16 => {
            for i in 0..(w * h).min(frame.data.len() / 2) {
                let v16 = u16::from_le_bytes([frame.data[i * 2], frame.data[i * 2 + 1]]);
                let v = (v16 >> 8) as u8;
                let o = i * 3;
                rgb[o] = v;
                rgb[o + 1] = v;
                rgb[o + 2] = v;
            }
        }
        ColorSpace::Raw8 => {
            let pat = match bayer_mode {
                BayerPattern::Auto => frame.native_bayer,
                other => other,
            };
            if pat == BayerPattern::Off {
                for (i, &v) in frame.data.iter().take(w * h).enumerate() {
                    let o = i * 3;
                    rgb[o] = v;
                    rgb[o + 1] = v;
                    rgb[o + 2] = v;
                }
            } else {
                debayer_bilinear_8(&frame.data, w, h, pat, &mut rgb);
            }
        }
        ColorSpace::Raw16 => {
            let pat = match bayer_mode {
                BayerPattern::Auto => frame.native_bayer,
                other => other,
            };
            let mut raw8 = vec![0u8; w * h];
            for i in 0..(w * h).min(frame.data.len() / 2) {
                let v16 = u16::from_le_bytes([frame.data[i * 2], frame.data[i * 2 + 1]]);
                raw8[i] = (v16 >> 8) as u8;
            }
            if pat == BayerPattern::Off {
                for (i, &v) in raw8.iter().enumerate() {
                    let o = i * 3;
                    rgb[o] = v;
                    rgb[o + 1] = v;
                    rgb[o + 2] = v;
                }
            } else {
                debayer_bilinear_8(&raw8, w, h, pat, &mut rgb);
            }
        }
        ColorSpace::Yuyv => {
            let pairs = (w * h / 2).min(frame.data.len() / 4);
            for i in 0..pairs {
                let y0 = frame.data[i * 4] as f32;
                let u = frame.data[i * 4 + 1] as f32 - 128.0;
                let y1 = frame.data[i * 4 + 2] as f32;
                let v = frame.data[i * 4 + 3] as f32 - 128.0;
                let o0 = i * 6;
                rgb[o0] = (y0 + 1.402 * v).clamp(0.0, 255.0) as u8;
                rgb[o0 + 1] = (y0 - 0.344136 * u - 0.714136 * v).clamp(0.0, 255.0) as u8;
                rgb[o0 + 2] = (y0 + 1.772 * u).clamp(0.0, 255.0) as u8;
                rgb[o0 + 3] = (y1 + 1.402 * v).clamp(0.0, 255.0) as u8;
                rgb[o0 + 4] = (y1 - 0.344136 * u - 0.714136 * v).clamp(0.0, 255.0) as u8;
                rgb[o0 + 5] = (y1 + 1.772 * u).clamp(0.0, 255.0) as u8;
            }
        }
        ColorSpace::Mjpg => {
            let mut dec = jpeg_decoder::Decoder::new(&frame.data[..]);
            if let Ok(pixels) = dec.decode() {
                if let Some(info) = dec.info() {
                    if info.pixel_format == jpeg_decoder::PixelFormat::RGB24 {
                        let n = rgb.len().min(pixels.len());
                        rgb[..n].copy_from_slice(&pixels[..n]);
                    } else if info.pixel_format == jpeg_decoder::PixelFormat::L8 {
                        for (i, &v) in pixels.iter().take(w * h).enumerate() {
                            rgb[i * 3] = v;
                            rgb[i * 3 + 1] = v;
                            rgb[i * 3 + 2] = v;
                        }
                    }
                }
            } else {
                // Fallback if simulated MJPG stored RGB24
                let n = rgb.len().min(frame.data.len());
                rgb[..n].copy_from_slice(&frame.data[..n]);
            }
        }
    }
    rgb
}

/// Fast bilinear Bayer demosaicing supporting RGGB, BGGR, GRBG, GBRG.
fn debayer_bilinear_8(raw: &[u8], w: usize, h: usize, pat: BayerPattern, out: &mut [u8]) {
    if raw.len() < w * h || w < 2 || h < 2 {
        return;
    }
    // Offset (x0, y0) of the Red pixel within each 2x2 Bayer cell
    let (rx, ry) = match pat {
        BayerPattern::Rggb | BayerPattern::Auto => (0usize, 0usize),
        BayerPattern::Grbg => (1, 0),
        BayerPattern::Gbrg => (0, 1),
        BayerPattern::Bggr => (1, 1),
        BayerPattern::Off => return,
    };

    for y in 0..h {
        let ym1 = y.saturating_sub(1);
        let yp1 = (y + 1).min(h - 1);
        let row_m = ym1 * w;
        let row_c = y * w;
        let row_p = yp1 * w;
        let is_red_row = (y & 1) == ry;

        for x in 0..w {
            let xm1 = x.saturating_sub(1);
            let xp1 = (x + 1).min(w - 1);
            let is_red_col = (x & 1) == rx;
            let c = raw[row_c + x] as u32;

            let (r, g, b) = if is_red_row && is_red_col {
                // On R pixel
                let g_val = (raw[row_m + x] as u32
                    + raw[row_p + x] as u32
                    + raw[row_c + xm1] as u32
                    + raw[row_c + xp1] as u32)
                    >> 2;
                let b_val = (raw[row_m + xm1] as u32
                    + raw[row_m + xp1] as u32
                    + raw[row_p + xm1] as u32
                    + raw[row_p + xp1] as u32)
                    >> 2;
                (c, g_val, b_val)
            } else if !is_red_row && !is_red_col {
                // On B pixel
                let r_val = (raw[row_m + xm1] as u32
                    + raw[row_m + xp1] as u32
                    + raw[row_p + xm1] as u32
                    + raw[row_p + xp1] as u32)
                    >> 2;
                let g_val = (raw[row_m + x] as u32
                    + raw[row_p + x] as u32
                    + raw[row_c + xm1] as u32
                    + raw[row_c + xp1] as u32)
                    >> 2;
                (r_val, g_val, c)
            } else if is_red_row && !is_red_col {
                // On G pixel in Red row
                let r_val = (raw[row_c + xm1] as u32 + raw[row_c + xp1] as u32) >> 1;
                let b_val = (raw[row_m + x] as u32 + raw[row_p + x] as u32) >> 1;
                (r_val, c, b_val)
            } else {
                // On G pixel in Blue row
                let r_val = (raw[row_m + x] as u32 + raw[row_p + x] as u32) >> 1;
                let b_val = (raw[row_c + xm1] as u32 + raw[row_c + xp1] as u32) >> 1;
                (r_val, c, b_val)
            };

            let o = (row_c + x) * 3;
            out[o] = r as u8;
            out[o + 1] = g as u8;
            out[o + 2] = b as u8;
        }
    }
}

/// Decompiled constants from SharpCap.StarDetector.dll (ImageBase 0x180000000):
/// - MaskOverexposed (0x1814E6900): 0.99 clipping threshold
/// - ApplyGamma (0x1814E5BC0): 1.5e-5 LUT epsilon floor
/// - ContrastFocusScore / Centroid / NewDetectStars (0x1814DA770 / 0x1814DB1B0 / 0x1814EB990): 1/256 scaling
pub const OVEREXPOSED_THRESHOLD_FRAC: f32 = 0.99;
pub const OVEREXPOSED_8BIT_THRESHOLD: u8 = 252; // floor(255.0 * 0.99) = 252 -> >= 253
pub const GAMMA_LUT_EPSILON: f32 = 1.5e-5;
pub const U16_TO_U8_SCALE: f32 = 0.003_906_25; // 1.0 / 256.0

/// Apply white balance, gamma, contrast, offset, and saturation to preview RGB
/// (kept clean so live histogram and focus analysis measure true un-tinted pixel values).
pub fn apply_display_adjustments(
    rgb: &mut [u8],
    controls: &CameraControls,
) -> (f32, f32, f32) {
    let mut wb_r = controls.wb_r;
    let mut wb_g = controls.wb_g;
    let mut wb_b = controls.wb_b;

    if controls.auto_wb && rgb.len() >= 30 {
        let mut sr = 0u64;
        let mut sg = 0u64;
        let mut sb = 0u64;
        let mut cnt = 0u64;
        for chunk in rgb.chunks_exact(3).step_by(8) {
            if chunk[0] > 18 || chunk[1] > 18 || chunk[2] > 18 {
                sr += chunk[0] as u64;
                sg += chunk[1] as u64;
                sb += chunk[2] as u64;
                cnt += 1;
            }
        }
        if cnt > 20 {
            let avg = (sr + sg + sb) as f32 / (3.0 * cnt as f32);
            wb_r = (avg / (sr as f32 / cnt as f32).max(1.0)).clamp(0.5, 2.5);
            wb_g = (avg / (sg as f32 / cnt as f32).max(1.0)).clamp(0.5, 2.5);
            wb_b = (avg / (sb as f32 / cnt as f32).max(1.0)).clamp(0.5, 2.5);
        }
    }

    let inv_gamma = 1.0 / controls.gamma.clamp(0.2, 4.0);
    let contrast_k = (controls.contrast / 50.0).clamp(0.1, 3.0);
    let sat_k = (controls.saturation / 50.0).clamp(0.0, 2.5);
    let offset = controls.offset;

    // Build 256-entry gamma/contrast LUT using SharpCap's 1.5e-5 epsilon floor (ApplyGamma 0x1814E5BC0)
    let mut lut = [0u8; 256];
    for i in 0..256 {
        let mut v = i as f32 + offset;
        v = (v - 128.0) * contrast_k + 128.0;
        let norm = (v / 255.0).clamp(0.0, 1.0);
        lut[i] = if norm <= GAMMA_LUT_EPSILON {
            0
        } else {
            (norm.powf(inv_gamma) * 255.0).clamp(0.0, 255.0) as u8
        };
    }

    for px in rgb.chunks_exact_mut(3) {
        let r0 = (px[0] as f32 * wb_r).clamp(0.0, 255.0) as usize;
        let g0 = (px[1] as f32 * wb_g).clamp(0.0, 255.0) as usize;
        let b0 = (px[2] as f32 * wb_b).clamp(0.0, 255.0) as usize;

        let mut r = lut[r0] as f32;
        let mut g = lut[g0] as f32;
        let mut b = lut[b0] as f32;

        if (sat_k - 1.0).abs() > 0.02 {
            let luma = 0.299 * r + 0.587 * g + 0.114 * b;
            r = (luma + (r - luma) * sat_k).clamp(0.0, 255.0);
            g = (luma + (g - luma) * sat_k).clamp(0.0, 255.0);
            b = (luma + (b - luma) * sat_k).clamp(0.0, 255.0);
        }

        px[0] = r as u8;
        px[1] = g as u8;
        px[2] = b as u8;
    }

    (wb_r, wb_g, wb_b)
}

/// Standard PixInsight / Siril Midtones Transfer Function (MTF) for non-linear deep-sky stretching.
/// Maps `x in [0, 1]` through midtones balance `m in (0, 1)` (`m = 0.5` is linear identity;
/// `m < 0.5` lifts faint DSO nebulae/galaxies cleanly without clipping bright cores).
pub fn mtf(m: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let mc = m.clamp(0.001, 0.999);
    if (mc - 0.5).abs() < 1e-4 {
        return x;
    }
    (((mc - 1.0) * x) / ((2.0 * mc - 1.0) * x - mc)).clamp(0.0, 1.0)
}

/// Automatically compute Screen Transfer Function (STF) Black Point, Midtones (MTF), and White Point
/// from live frame luminance Median and Median Absolute Deviation (MAD).
pub fn compute_auto_stretch_params(rgb: &[u8]) -> (f32, f32, f32) {
    if rgb.len() < 30 {
        return (0.0, 0.5, 1.0);
    }
    let mut hist = [0u32; 256];
    let step = if rgb.len() > 400_000 * 3 { 4 } else { 1 };
    let mut count = 0u32;
    for px in rgb.chunks_exact(3).step_by(step) {
        let l = ((77u32 * px[0] as u32 + 150u32 * px[1] as u32 + 29u32 * px[2] as u32) >> 8) as usize;
        hist[l] += 1;
        count += 1;
    }
    if count == 0 {
        return (0.0, 0.5, 1.0);
    }

    // Find exact 50th percentile (median) bin
    let half = count / 2;
    let mut acc = 0u32;
    let mut med_bin = 0usize;
    for (b, &c) in hist.iter().enumerate() {
        acc += c;
        if acc >= half {
            med_bin = b;
            break;
        }
    }

    // Compute MAD (median of |x - med_bin|) via distance histogram
    let mut dev_hist = [0u32; 256];
    for (b, &c) in hist.iter().enumerate() {
        let d = b.abs_diff(med_bin);
        dev_hist[d] += c;
    }
    let mut dev_acc = 0u32;
    let mut mad_bin = 1usize;
    for (d, &c) in dev_hist.iter().enumerate() {
        dev_acc += c;
        if dev_acc >= half {
            mad_bin = d.max(1);
            break;
        }
    }

    let med = med_bin as f32 / 255.0;
    let sigma = (mad_bin as f32 / 255.0) * 1.4826;
    let black = (med - 2.8 * sigma).clamp(0.0, 0.90);
    let white = 1.0f32;
    let span = (white - black).max(0.05);
    let med_norm = ((med - black) / span).clamp(0.004, 0.95);

    // Solve MTF midtones `m` so normalized median maps to target background brightness (0.25)
    let target = 0.25f32;
    let denom = med_norm * (2.0 * target - 1.0) - target;
    let mid = if denom.abs() > 1e-5 {
        ((med_norm * (target - 1.0)) / denom).clamp(0.02, 0.85)
    } else {
        0.25
    };
    (black, mid, white)
}

/// Apply preview-only Screen Transfer Function (STF) stretch via a 256-entry LUT.
/// Strictly preview-only — never alters raw sensor data written to disk!
pub fn apply_display_stretch(rgb: &mut [u8], stretch: &mut DisplayStretch) {
    if stretch.auto_stretch {
        let (b, m, w) = compute_auto_stretch_params(rgb);
        stretch.black_point = b;
        stretch.midtones = m;
        stretch.white_point = w;
        stretch.enabled = true;
    }
    if !stretch.enabled || stretch.is_identity() {
        return;
    }

    let black = stretch.black_point.clamp(0.0, 0.95);
    let white = stretch.white_point.clamp(black + 0.02, 1.0);
    let inv_span = 1.0 / (white - black);
    let mid = stretch.midtones.clamp(0.01, 0.99);

    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let x = ((i as f32 / 255.0) - black) * inv_span;
        let y = mtf(mid, x.clamp(0.0, 1.0));
        *slot = (y * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    for px in rgb.iter_mut() {
        *px = lut[*px as usize];
    }
}

/// Apply preview-only visual effects AFTER histogram and focus analysis:
/// - Highlight Clipping Overlay: paints saturated pixels (255) bright red (never written to disk)
/// - Night Vision red tint for dark adaptation
pub fn apply_preview_post_effects(
    rgb: &mut [u8],
    highlight_overexposed: bool,
    night_vision_tint: bool,
) {
    if !highlight_overexposed && !night_vision_tint {
        return;
    }
    for px in rgb.chunks_exact_mut(3) {
        let r = px[0];
        let g = px[1];
        let b = px[2];
        if highlight_overexposed && (r == 255 || g == 255 || b == 255) {
            px[0] = 255;
            px[1] = 24;
            px[2] = 24;
        } else if night_vision_tint {
            let luma = (0.35 * r as f32 + 0.55 * g as f32 + 0.10 * b as f32).clamp(0.0, 255.0) as u8;
            px[0] = luma;
            px[1] = (luma / 10).min(18);
            px[2] = 0;
        }
    }
}

/// Apply preview flip & rotation without touching the raw capture stream.
pub fn transform_preview(
    rgb: &[u8],
    w: usize,
    h: usize,
    flip_h: bool,
    flip_v: bool,
    rotate_deg: u16,
) -> (Vec<u8>, usize, usize) {
    if !flip_h && !flip_v && rotate_deg == 0 {
        return (rgb.to_vec(), w, h);
    }
    let (out_w, out_h) = match rotate_deg {
        90 | 270 => (h, w),
        _ => (w, h),
    };
    let mut out = vec![0u8; out_w * out_h * 3];
    for y in 0..h {
        let sy = if flip_v { h - 1 - y } else { y };
        for x in 0..w {
            let sx = if flip_h { w - 1 - x } else { x };
            let (dx, dy) = match rotate_deg {
                90 => (h - 1 - sy, sx),
                180 => (w - 1 - sx, h - 1 - sy),
                270 => (sy, w - 1 - sx),
                _ => (sx, sy),
            };
            let si = (y * w + x) * 3;
            let di = (dy * out_w + dx) * 3;
            out[di] = rgb[si];
            out[di + 1] = rgb[si + 1];
            out[di + 2] = rgb[si + 2];
        }
    }
    (out, out_w, out_h)
}

/// Compute real-time RGB + Luma histogram over either the full frame or an active CutOut ROI.
/// Reports exact Peak Fill Percentage (0-100%), ideal 50-75% planetary exposure range,
/// and exact percentage of pixels saturated at 255 for clipping warnings.
pub fn compute_histogram_roi(
    rgb: &[u8],
    w: u32,
    h: u32,
    roi: Option<RoiRect>,
) -> HistogramStats {
    let mut stats = HistogramStats::default();
    if rgb.len() < 3 || w == 0 || h == 0 {
        return stats;
    }
    let width = w as usize;
    let height = h as usize;
    if rgb.len() < width * height * 3 {
        return stats;
    }

    let (x0, y0, x1, y1) = if let Some(r) = roi {
        let rx0 = (r.x as usize).min(width.saturating_sub(1));
        let ry0 = (r.y as usize).min(height.saturating_sub(1));
        let rx1 = ((r.x + r.width) as usize).clamp(rx0 + 1, width);
        let ry1 = ((r.y + r.height) as usize).clamp(ry0 + 1, height);
        stats.roi_active = true;
        (rx0, ry0, rx1, ry1)
    } else {
        (0, 0, width, height)
    };

    let roi_area = (x1 - x0) * (y1 - y0);
    let step = if roi_area > 600_000 { 2 } else { 1 };
    let mut luma_sum = 0u64;
    let mut count = 0u64;

    let mut y = y0;
    while y < y1 {
        let row_off = y * width;
        let mut x = x0;
        while x < x1 {
            let idx = (row_off + x) * 3;
            let r = rgb[idx];
            let g = rgb[idx + 1];
            let b = rgb[idx + 2];
            let luma = ((77u32 * r as u32 + 150u32 * g as u32 + 29u32 * b as u32) >> 8) as u8;
            stats.bins_r[r as usize] += 1;
            stats.bins_g[g as usize] += 1;
            stats.bins_b[b as usize] += 1;
            stats.bins_luma[luma as usize] += 1;
            luma_sum += luma as u64;
            count += 1;
            let m = r.max(g).max(b);
            if m == 255 {
                stats.clipped_pixels += 1;
            }
            x += step;
        }
        y += step;
    }

    // Use 99.8th percentile high-end bin (ignores isolated hot pixels) for planetary Peak Fill %
    let ignore_top = (count / 1500).max(2) as u32;
    let mut accum = 0u32;
    let mut peak_bin = 0usize;
    for b in (0..256).rev() {
        accum += stats.bins_r[b].max(stats.bins_g[b]).max(stats.bins_b[b]);
        if accum >= ignore_top {
            peak_bin = b;
            break;
        }
    }

    // Ignore dark sky background floor (bins 0..22) when scaling linear plot max
    // so the planetary disk's RGB distribution inside 20-80% is clearly visible!
    let mut max_bin = 1u32;
    for b in 22..256 {
        max_bin = max_bin
            .max(stats.bins_r[b])
            .max(stats.bins_g[b])
            .max(stats.bins_b[b])
            .max(stats.bins_luma[b]);
    }
    if max_bin <= 2 {
        for b in 4..256 {
            max_bin = max_bin
                .max(stats.bins_r[b])
                .max(stats.bins_g[b])
                .max(stats.bins_b[b])
                .max(stats.bins_luma[b]);
        }
    }

    stats.max_bin = max_bin;
    stats.peak_fill_pct = (peak_bin as f32 / 255.0) * 100.0;
    stats.clipped_pct = if count > 0 {
        (stats.clipped_pixels as f32 / count as f32) * 100.0
    } else {
        0.0
    };
    stats.is_clipping = (stats.clipped_pixels >= 4 && stats.clipped_pct >= 0.01)
        || stats.peak_fill_pct >= (OVEREXPOSED_THRESHOLD_FRAC * 100.0);
    stats.in_ideal_range = stats.peak_fill_pct >= 50.0 && stats.peak_fill_pct <= 75.0;
    stats.mean_luma = if count > 0 { luma_sum as f32 / count as f32 } else { 0.0 };
    stats
}

/// Convenience full-buffer RGB + Luma histogram (used by unit tests & simple callers).
#[allow(dead_code)]
pub fn compute_histogram(rgb: &[u8]) -> HistogramStats {
    let px = (rgb.len() / 3) as u32;
    compute_histogram_roi(rgb, px, 1, None)
}

/// Update Focus Assistants (Edge-Contrast Sharpness, Multi-Star FWHM, Bahtinov Mask).
/// When `focus_roi` is provided (user-drawn Focus Box or active CutOut box), the Tenengrad/Sobel
/// edge-contrast sharpness score is measured strictly inside that region.
pub fn analyze_focus(
    rgb: &[u8],
    w: usize,
    h: usize,
    focus_roi: Option<RoiRect>,
    mode: FocusAssistMode,
    metrics: &mut FocusMetrics,
) {
    if w < 16 || h < 16 || rgb.len() < w * h * 3 {
        return;
    }

    // 1. Edge-Contrast (Tenengrad Sobel gradient energy) — restricted to focus_roi when active
    let (x0, y0, x1, y1) = if let Some(r) = focus_roi {
        let rx0 = (r.x as usize).clamp(2, w.saturating_sub(6));
        let ry0 = (r.y as usize).clamp(2, h.saturating_sub(6));
        let rx1 = ((r.x + r.width) as usize).clamp(rx0 + 4, w - 2);
        let ry1 = ((r.y + r.height) as usize).clamp(ry0 + 4, h - 2);
        (rx0, ry0, rx1, ry1)
    } else {
        (2, 2, w - 2, h - 2)
    };

    let step = if (x1 - x0) > 640 { 2 } else { 1 };
    let mut grad_sum = 0.0f64;
    let mut active_cnt = 0u64;
    let luma_at = |x: usize, y: usize| -> f32 {
        let i = (y * w + x) * 3;
        0.299 * rgb[i] as f32 + 0.587 * rgb[i + 1] as f32 + 0.114 * rgb[i + 2] as f32
    };

    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let c = luma_at(x, y);
            if c > 8.0 {
                let gx = -luma_at(x - 1, y - 1) + luma_at(x + 1, y - 1)
                    - 2.0 * luma_at(x - 1, y)
                    + 2.0 * luma_at(x + 1, y)
                    - luma_at(x - 1, y + 1)
                    + luma_at(x + 1, y + 1);
                let gy = -luma_at(x - 1, y - 1) - 2.0 * luma_at(x, y - 1) - luma_at(x + 1, y - 1)
                    + luma_at(x - 1, y + 1)
                    + 2.0 * luma_at(x, y + 1)
                    + luma_at(x + 1, y + 1);
                let mag2 = (gx * gx + gy * gy) as f64;
                grad_sum += mag2.sqrt();
                active_cnt += 1;
            }
            x += step;
        }
        y += step;
    }
    let score = if active_cnt > 10 {
        (grad_sum / active_cnt as f64) as f32
    } else {
        0.0
    };

    metrics.edge_score = score;
    if score > metrics.edge_peak {
        metrics.edge_peak = score;
    }
    if metrics.history.len() >= 120 {
        metrics.history.pop_front();
    }
    metrics.history.push_back(score);

    // 2. Multi-Star FWHM / HFD Detection (restricted to focus_roi when active)
    if mode == FocusAssistMode::MultiStarFwhm {
        metrics.stars.clear();
        let sx0 = x0.max(8);
        let sy0 = y0.max(8);
        let sx1 = x1.min(w.saturating_sub(8));
        let sy1 = y1.min(h.saturating_sub(8));

        // Estimate local sky background mean & stddev inside focus ROI
        let mut sum = 0.0f64;
        let mut sum2 = 0.0f64;
        let mut n = 0u64;
        let bg_step = if (sx1 - sx0) > 300 { 6 } else { 3 };
        let mut yy = sy0;
        while yy < sy1 {
            let mut xx = sx0;
            while xx < sx1 {
                let v = luma_at(xx, yy) as f64;
                sum += v;
                sum2 += v * v;
                n += 1;
                xx += bg_step;
            }
            yy += bg_step;
        }
        let mean = sum / n.max(1) as f64;
        let std = ((sum2 / n.max(1) as f64) - mean * mean).max(1.0).sqrt();
        let thresh = (mean + 3.8 * std).max(36.0) as f32;

        let mut candidates: Vec<(usize, usize, f32)> = Vec::new();
        for yy in (sy0..sy1).step_by(3) {
            for xx in (sx0..sx1).step_by(3) {
                let v = luma_at(xx, yy);
                if v > thresh
                    && v >= luma_at(xx - 2, yy)
                    && v >= luma_at(xx + 2, yy)
                    && v >= luma_at(xx, yy - 2)
                    && v >= luma_at(xx, yy + 2)
                {
                    if !candidates
                        .iter()
                        .any(|&(cx, cy, _)| cx.abs_diff(xx) < 16 && cy.abs_diff(yy) < 16)
                    {
                        candidates.push((xx, yy, v));
                    }
                }
            }
        }
        candidates.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
        candidates.truncate(12);

        for (sx, sy, peak) in candidates {
            let half = mean as f32 + (peak - mean as f32) * 0.5;
            // Measure radial half-max across 4 axes -> FWHM
            let dirs = [(1isize, 0isize), (-1, 0), (0, 1), (0, -1)];
            let mut r_sum = 0.0f32;
            for (dx, dy) in dirs {
                let mut dist = 1.0f32;
                let mut prev = peak;
                for r in 1..20isize {
                    let nx = (sx as isize + dx * r).clamp(0, w as isize - 1) as usize;
                    let ny = (sy as isize + dy * r).clamp(0, h as isize - 1) as usize;
                    let cur = luma_at(nx, ny);
                    if cur <= half {
                        let frac = ((prev - half) / (prev - cur).max(0.01)).clamp(0.0, 1.0);
                        dist = (r as f32 - 1.0) + frac;
                        break;
                    }
                    prev = cur;
                    dist = r as f32;
                }
                r_sum += dist;
            }
            let fwhm = (r_sum / 2.0).clamp(0.8, 30.0);

            // Compute Half Flux Diameter (HFD = 2 * sum(flux * r) / sum(flux)) inside 12px aperture
            let mut flux_sum = 0.0f64;
            let mut r_flux_sum = 0.0f64;
            let bg_floor = (mean + 1.5 * std) as f32;
            for dy in -12isize..=12 {
                let ny = (sy as isize + dy).clamp(0, h as isize - 1) as usize;
                for dx in -12isize..=12 {
                    let r2 = (dx * dx + dy * dy) as f64;
                    if r2 > 144.0 {
                        continue;
                    }
                    let nx = (sx as isize + dx).clamp(0, w as isize - 1) as usize;
                    let f = (luma_at(nx, ny) - bg_floor).max(0.0) as f64;
                    if f > 0.0 {
                        flux_sum += f;
                        r_flux_sum += f * r2.sqrt();
                    }
                }
            }
            let hfd = if flux_sum > 10.0 {
                ((2.0 * r_flux_sum / flux_sum) as f32).clamp(0.9, 32.0)
            } else {
                fwhm * 1.1
            };

            metrics.stars.push(DetectedStar {
                x: sx as f32,
                y: sy as f32,
                fwhm_px: fwhm,
                hfd_px: hfd,
                peak,
            });
        }
        if !metrics.stars.is_empty() {
            let n_stars = metrics.stars.len() as f32;
            metrics.mean_fwhm = metrics.stars.iter().map(|s| s.fwhm_px).sum::<f32>() / n_stars;
            metrics.mean_hfd = metrics.stars.iter().map(|s| s.hfd_px).sum::<f32>() / n_stars;
            metrics.min_fwhm = metrics
                .stars
                .iter()
                .map(|s| s.fwhm_px)
                .fold(f32::INFINITY, f32::min);
            if metrics.best_fwhm <= 0.001 || metrics.mean_fwhm < metrics.best_fwhm {
                metrics.best_fwhm = metrics.mean_fwhm;
            }
            if metrics.fwhm_history.len() >= 120 {
                metrics.fwhm_history.pop_front();
            }
            metrics.fwhm_history.push_back(metrics.mean_fwhm);
        } else {
            metrics.mean_fwhm = 0.0;
            metrics.min_fwhm = 0.0;
            metrics.mean_hfd = 0.0;
        }
    }

    // 3. Bahtinov Mask Diffraction Spike Analyzer (3-spike Radon angle detection + focus error meter)
    if mode == FocusAssistMode::BahtinovMask {
        let bx0 = x0.max(16);
        let by0 = y0.max(16);
        let bx1 = x1.min(w.saturating_sub(16));
        let by1 = y1.min(h.saturating_sub(16));

        let mut best_v = 0.0f32;
        let mut bx = w / 2;
        let mut by = h / 2;
        for yy in (by0..by1).step_by(3) {
            for xx in (bx0..bx1).step_by(3) {
                let v = luma_at(xx, yy);
                if v > best_v {
                    best_v = v;
                    bx = xx;
                    by = yy;
                }
            }
        }
        if best_v > 55.0 {
            metrics.bahtinov_center = Some((bx as f32, by as f32));

            // Radial Radon scan over 0..180° (2° step) to detect the 3 prominent diffraction spike angles
            let mut angular_energy = [0.0f32; 90];
            for (k, slot) in angular_energy.iter_mut().enumerate() {
                let ang = ((k * 2) as f32).to_radians();
                let ca = ang.cos();
                let sa = ang.sin();
                let mut e = 0.0f32;
                for r in (10..=52).step_by(3) {
                    for sgn in [-1.0f32, 1.0f32] {
                        let px = (bx as f32 + sgn * r as f32 * ca).round() as isize;
                        let py = (by as f32 + sgn * r as f32 * sa).round() as isize;
                        if px >= 1 && px < w as isize - 1 && py >= 1 && py < h as isize - 1 {
                            e += luma_at(px as usize, py as usize);
                        }
                    }
                }
                *slot = e;
            }
            // Pick top 3 separated angular peaks (at least 10° apart)
            let mut peaks: Vec<(f32, f32)> = Vec::new();
            for k in 0..90 {
                let prev = angular_energy[(k + 89) % 90];
                let cur = angular_energy[k];
                let next = angular_energy[(k + 1) % 90];
                if cur >= prev && cur >= next {
                    let deg = (k * 2) as f32;
                    peaks.push((deg, cur));
                }
            }
            peaks.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            let mut chosen: Vec<f32> = Vec::with_capacity(3);
            for (deg, _) in peaks {
                let too_close = chosen.iter().any(|&c| {
                    let d = (deg - c).abs();
                    d.min(180.0 - d) < 10.0
                });
                if !too_close {
                    chosen.push(deg);
                    if chosen.len() == 3 {
                        break;
                    }
                }
            }
            let (a0, a_mid, a2) = if chosen.len() == 3 {
                // Convert to [-90, 90] and sort so the central spike is in the middle
                let mut norm: Vec<f32> = chosen
                    .into_iter()
                    .map(|d| if d > 90.0 { d - 180.0 } else { d })
                    .collect();
                norm.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                (norm[0], norm[1], norm[2])
            } else {
                (-20.0, 0.0, 20.0)
            };
            metrics.bahtinov_angles_deg = [a0, a_mid, a2];

            // Measure perpendicular shift of the central spike relative to the X-spikes intersection
            let ca = a_mid.to_radians().cos();
            let sa = a_mid.to_radians().sin();
            let nx = -sa;
            let ny = ca;
            let mut weighted_perp = 0.0f32;
            let mut weight_sum = 0.0f32;
            for along in [-42isize, -32, -24, 24, 32, 42] {
                for perp in -12isize..=12 {
                    let sx = (bx as f32 + along as f32 * ca + perp as f32 * nx).round() as isize;
                    let sy = (by as f32 + along as f32 * sa + perp as f32 * ny).round() as isize;
                    if sx >= 2 && sx < w as isize - 2 && sy >= 2 && sy < h as isize - 2 {
                        let v = (luma_at(sx as usize, sy as usize) - 25.0).max(0.0);
                        weighted_perp += perp as f32 * v;
                        weight_sum += v;
                    }
                }
            }
            let err = if weight_sum > 10.0 {
                weighted_perp / weight_sum
            } else {
                0.0
            };
            metrics.bahtinov_error_px = err;
            metrics.bahtinov_error_arcsec = err * 1.25;
            metrics.bahtinov_in_focus = err.abs() < 0.75;
        } else {
            metrics.bahtinov_center = None;
            metrics.bahtinov_error_px = 0.0;
            metrics.bahtinov_error_arcsec = 0.0;
            metrics.bahtinov_in_focus = false;
        }
    }
}

/// Real-time Planet Auto-Align & CutOut weighted-threshold centroid tracker.
/// Also runs when Planetary Auto-Guiding is active (`force_track = true`).
/// Holds the last valid centroid position smoothly if the planet briefly dims or leaves frame.
pub fn update_auto_center(rgb: &[u8], w: u32, h: u32, state: &mut AutoCenterState) {
    update_auto_center_with_guide(rgb, w, h, state, false);
}

pub fn update_auto_center_with_guide(
    rgb: &[u8],
    w: u32,
    h: u32,
    state: &mut AutoCenterState,
    force_track: bool,
) {
    if (!state.tracking_active() && !force_track) || w < 64 || h < 64 || rgb.len() < (w * h * 3) as usize {
        state.locked = false;
        state.holding_last = false;
        state.cutout_rect = None;
        return;
    }

    let wu = w as usize;
    let hu = h as usize;
    let mut peak = 0u8;
    for px in rgb.chunks_exact(3).step_by(4) {
        let l = px[0].max(px[1]).max(px[2]);
        if l > peak {
            peak = l;
        }
    }
    let thresh = ((peak as f32) * (state.threshold_pct / 100.0)).max(22.0);
    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    let mut sum_w = 0.0f64;

    for y in (0..hu).step_by(2) {
        for x in (0..wu).step_by(2) {
            let i = (y * wu + x) * 3;
            let l = 0.299 * rgb[i] as f32 + 0.587 * rgb[i + 1] as f32 + 0.114 * rgb[i + 2] as f32;
            if l > thresh {
                let wt = (l - thresh) as f64;
                sum_x += x as f64 * wt;
                sum_y += y as f64 * wt;
                sum_w += wt;
            }
        }
    }

    if sum_w > 80.0 {
        let cx = (sum_x / sum_w) as f32;
        let cy = (sum_y / sum_w) as f32;
        if state.has_valid_centroid {
            // Smooth exponential damping to suppress atmospheric seeing jitter
            state.centroid_x = (state.centroid_x * 0.65 + cx * 0.35).clamp(0.0, (w - 1) as f32);
            state.centroid_y = (state.centroid_y * 0.65 + cy * 0.35).clamp(0.0, (h - 1) as f32);
        } else {
            state.centroid_x = cx.clamp(0.0, (w - 1) as f32);
            state.centroid_y = cy.clamp(0.0, (h - 1) as f32);
            state.has_valid_centroid = true;
        }
        state.locked = true;
        state.holding_last = false;
    } else if state.has_valid_centroid {
        // Planet briefly left frame or dropped below threshold -> HOLD last valid centroid cleanly!
        state.centroid_x = state.centroid_x.clamp(0.0, (w - 1) as f32);
        state.centroid_y = state.centroid_y.clamp(0.0, (h - 1) as f32);
        state.locked = false;
        state.holding_last = true;
    } else {
        // No planet seen yet: initialize cleanly to frame center so CutOut never jumps or crashes
        state.centroid_x = w as f32 * 0.5;
        state.centroid_y = h as f32 * 0.5;
        state.locked = false;
        state.holding_last = false;
    }

    let cw = (state.cutout_w.min(w) & !1).max(64.min(w & !1));
    let ch = (state.cutout_h.min(h) & !1).max(64.min(h & !1));
    let rx = (state.centroid_x as i32 - (cw as i32 / 2))
        .clamp(0, (w.saturating_sub(cw)) as i32) as u32
        & !1;
    let ry = (state.centroid_y as i32 - (ch as i32 / 2))
        .clamp(0, (h.saturating_sub(ch)) as i32) as u32
        & !1;
    state.cutout_rect = Some(RoiRect {
        x: rx,
        y: ry,
        width: cw,
        height: ch,
    });
}

/// Crop a RawFrame to a centered CutOut ROI while preserving even X/Y/W/H alignment
/// (keeping YUYV 4:2:2 macropixel and Bayer 2x2 parity intact!).
pub fn crop_raw_frame(frame: &RawFrame, rect: RoiRect) -> RawFrame {
    let cw = (rect.width.min(frame.width) & !1).max(2);
    let ch = (rect.height.min(frame.height) & !1).max(2);
    let rx = rect.x.min(frame.width.saturating_sub(cw)) & !1;
    let ry = rect.y.min(frame.height.saturating_sub(ch)) & !1;
    if cw == frame.width && ch == frame.height {
        return frame.clone();
    }
    let bpp = match frame.color_space {
        ColorSpace::Raw8 | ColorSpace::Mono8 => 1usize,
        ColorSpace::Raw16 | ColorSpace::Mono16 | ColorSpace::Yuyv => 2,
        ColorSpace::Rgb24 => 3,
        ColorSpace::Mjpg => return frame.clone(),
    };
    let src_stride = frame.width as usize * bpp;
    let dst_stride = cw as usize * bpp;
    let mut out = vec![0u8; dst_stride * ch as usize];
    for row in 0..ch as usize {
        let sy = ry as usize + row;
        let src_off = sy * src_stride + rx as usize * bpp;
        let dst_off = row * dst_stride;
        if src_off + dst_stride <= frame.data.len() {
            out[dst_off..dst_off + dst_stride]
                .copy_from_slice(&frame.data[src_off..src_off + dst_stride]);
        }
    }
    RawFrame {
        width: cw,
        height: ch,
        color_space: frame.color_space,
        native_bayer: frame.native_bayer,
        timestamp_utc_ns: frame.timestamp_utc_ns,
        data: out,
        exposure_us: frame.exposure_us,
        gain: frame.gain,
        sensor_temp_c: frame.sensor_temp_c,
        seq_num: frame.seq_num,
    }
}

pub fn reset_focus_peak(metrics: &mut FocusMetrics) {
    metrics.edge_peak = metrics.edge_score;
    metrics.history = VecDeque::with_capacity(128);
    metrics.best_fwhm = metrics.mean_fwhm;
    metrics.fwhm_history.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::sim::SimGenerator;

    #[test]
    fn test_debayer_histogram_focus_calibration_and_autocenter() {
        let mut ctrl = CameraControls::default();
        ctrl.roi = RoiRect { x: 440, y: 280, width: 400, height: 400 };
        let mut sim = SimGenerator::new("sim:jupiter");

        // Debayer + Histogram + Auto-Centering on Jupiter
        let raw_sharp = sim.generate_frame(&ctrl, 1280, 960, 0.0, false);
        let rgb_sharp = decode_to_rgb24(&raw_sharp, BayerPattern::Auto);
        let hist = compute_histogram(&rgb_sharp);
        assert!(hist.peak_fill_pct > 25.0 && hist.peak_fill_pct <= 100.0);

        let mut ac = AutoCenterState {
            auto_align: true,
            cutout_enabled: true,
            cutout_w: 200,
            cutout_h: 200,
            ..Default::default()
        };
        update_auto_center(&rgb_sharp, raw_sharp.width, raw_sharp.height, &mut ac);
        assert!(ac.locked);
        assert!(!ac.holding_last);
        let saved_cx = ac.centroid_x;
        let saved_cy = ac.centroid_y;
        let cut = ac.cutout_rect.expect("cutout rect");
        assert_eq!(cut.width, 200);
        assert_eq!(cut.height, 200);

        // Verify hold-last-valid centroid when a dark/empty frame arrives!
        let dark_rgb = vec![0u8; rgb_sharp.len()];
        update_auto_center(&dark_rgb, raw_sharp.width, raw_sharp.height, &mut ac);
        assert!(!ac.locked);
        assert!(ac.holding_last);
        assert!((ac.centroid_x - saved_cx).abs() < 0.01);
        assert!((ac.centroid_y - saved_cy).abs() < 0.01);
        assert!(ac.cutout_rect.is_some());

        // Verify CutOut cropping preserves exact 200x200 size
        let cropped = crop_raw_frame(&raw_sharp, cut);
        assert_eq!(cropped.width, 200);
        assert_eq!(cropped.height, 200);
        assert_eq!(cropped.data.len(), 200 * 200);

        // Focus sharpness must drop when defocused!
        let mut fm_sharp = FocusMetrics::default();
        analyze_focus(&rgb_sharp, raw_sharp.width as usize, raw_sharp.height as usize, Some(cut), FocusAssistMode::EdgeContrast, &mut fm_sharp);

        let raw_blur = sim.generate_frame(&ctrl, 1280, 960, 6.0, false);
        let rgb_blur = decode_to_rgb24(&raw_blur, BayerPattern::Auto);
        let mut fm_blur = FocusMetrics::default();
        analyze_focus(&rgb_blur, raw_blur.width as usize, raw_blur.height as usize, Some(cut), FocusAssistMode::EdgeContrast, &mut fm_blur);
        assert!(fm_sharp.edge_score > fm_blur.edge_score);

        // Multi-star FWHM & Bahtinov test on Starfield simulator
        let mut star_sim = SimGenerator::new("sim:stars");
        let star_raw = star_sim.generate_frame(&ctrl, 1280, 960, 0.0, true);
        let star_rgb = decode_to_rgb24(&star_raw, BayerPattern::Auto);
        let mut fm_star = FocusMetrics::default();
        analyze_focus(&star_rgb, star_raw.width as usize, star_raw.height as usize, None, FocusAssistMode::MultiStarFwhm, &mut fm_star);
        assert!(!fm_star.stars.is_empty());
        assert!(fm_star.mean_fwhm > 1.0 && fm_star.mean_fwhm < 15.0);

        analyze_focus(&star_rgb, star_raw.width as usize, star_raw.height as usize, None, FocusAssistMode::BahtinovMask, &mut fm_star);
        assert!(fm_star.bahtinov_center.is_some());

        // Live Dark & Flat calibration
        let mut cal = CalibrationState::default();
        cal.start_dark_capture(2);
        cal.feed_rgb(raw_sharp.width, raw_sharp.height, 8, &rgb_sharp);
        cal.feed_rgb(raw_sharp.width, raw_sharp.height, 8, &rgb_sharp);
        assert!(cal.master_dark.is_some() && cal.apply_dark);
        let mut dark_sub = rgb_sharp.clone();
        assert!(cal.apply_to_rgb(raw_sharp.width, raw_sharp.height, 8, &mut dark_sub).is_none());
        assert_eq!(dark_sub.iter().copied().max().unwrap_or(1), 0);
    }

    #[test]
    fn test_phase4_calibration_flat_division_mismatch_and_save_load() {
        let tmp_dir = std::env::temp_dir().join("astrocap_phase4_cal_tests");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let (w, h) = (16u32, 16u32);
        let n = (w * h * 3) as usize;

        // 1. Capture 2-frame Master Dark (constant hot-pixel bias = 20)
        let mut cal = CalibrationState::default();
        cal.start_dark_capture(2);
        cal.feed_rgb(w, h, 8, &vec![20u8; n]);
        cal.feed_rgb(w, h, 8, &vec![20u8; n]);
        assert!(cal.apply_dark && cal.dark_frames_count == 2);

        // 2. Capture 2-frame Master Flat with left half bright (200) and right half vignetted (100)
        let mut flat_frame = vec![0u8; n];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let v = if x < 8 { 200u8 } else { 100u8 };
                let i = (y * w as usize + x) * 3;
                flat_frame[i] = v;
                flat_frame[i + 1] = v;
                flat_frame[i + 2] = v;
            }
        }
        cal.start_flat_capture(2);
        cal.feed_rgb(w, h, 8, &flat_frame);
        cal.feed_rgb(w, h, 8, &flat_frame);
        assert!(cal.apply_flat && cal.flat_frames_count == 2);

        // Apply Dark + Flat to a live frame whose signal matches the vignetted illumination + dark bias
        let mut live = flat_frame.iter().map(|&v| (v / 2).saturating_add(20)).collect::<Vec<u8>>();
        assert!(cal.apply_to_rgb(w, h, 8, &mut live).is_none());
        // After dark subtraction (100 left, 50 right) & normalized flat division (*0.75 left, *1.5 right) -> both equal ~75!
        let left_px = live[0];
        let right_px = live[8 * 3];
        assert!((left_px as i32 - right_px as i32).abs() <= 2, "Expected flat field equalization, got {} vs {}", left_px, right_px);

        // 3. Round-trip Save & Load Master Dark and Master Flat
        let dark_path = tmp_dir.join("master_dark.adark");
        let flat_path = tmp_dir.join("master_flat.aflat");
        cal.save_dark(&dark_path).unwrap();
        cal.save_flat(&flat_path).unwrap();

        let mut cal2 = CalibrationState::default();
        cal2.load_dark(&dark_path).unwrap();
        cal2.load_flat(&flat_path).unwrap();
        assert!(cal2.apply_dark && cal2.apply_flat);
        assert_eq!(cal2.dark_w, w);
        assert_eq!(cal2.flat_frames_count, 2);

        // 4. Resolution/ROI mismatch auto-disables calibration with non-blocking warning
        let mut resized = vec![100u8; (32 * 32 * 3) as usize];
        let warn = cal2.apply_to_rgb(32, 32, 8, &mut resized);
        assert!(warn.is_some());
        assert!(!cal2.apply_dark);
        assert!(!cal2.apply_flat);
        assert!(cal2.mismatch_warning.is_some());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_phase3_roi_histogram_clipping_and_focus_box() {
        // Construct a 100x100 RGB frame: dark background, with a 20x20 patch at (10,10)
        // where 100 pixels are saturated at 255 (25% of the 20x20 ROI, 1% of the 100x100 frame),
        // and a sharp checkerboard inside (60,60,30,30) for Focus ROI testing.
        let w = 100u32;
        let h = 100u32;
        let mut rgb = vec![0u8; (w * h * 3) as usize];

        for y in 10..30 {
            for x in 10..30 {
                let i = ((y * w + x) * 3) as usize;
                if y < 15 {
                    // 5 * 20 = 100 saturated pixels at 255
                    rgb[i] = 255;
                    rgb[i + 1] = 255;
                    rgb[i + 2] = 255;
                } else {
                    // Ideal ~60% exposure (153/255)
                    rgb[i] = 153;
                    rgb[i + 1] = 153;
                    rgb[i + 2] = 153;
                }
            }
        }
        // Sharp high-contrast 2x2 pattern in (60..90, 60..90)
        for y in 60..90 {
            for x in 60..90 {
                let i = ((y * w + x) * 3) as usize;
                let v = if ((x / 2) + (y / 2)) % 2 == 0 { 180u8 } else { 40u8 };
                rgb[i] = v;
                rgb[i + 1] = v;
                rgb[i + 2] = v;
            }
        }

        // Full frame histogram: 100 / 10000 = 1.0% clipped
        let full_h = compute_histogram_roi(&rgb, w, h, None);
        assert!(!full_h.roi_active);
        assert_eq!(full_h.clipped_pixels, 100);
        assert!((full_h.clipped_pct - 1.0).abs() < 0.05);
        assert!(full_h.is_clipping);

        // CutOut ROI around (10,10,20,20): 100 / 400 = 25.0% clipped
        let cut_roi = RoiRect { x: 10, y: 10, width: 20, height: 20 };
        let cut_h = compute_histogram_roi(&rgb, w, h, Some(cut_roi));
        assert!(cut_h.roi_active);
        assert_eq!(cut_h.clipped_pixels, 100);
        assert!((cut_h.clipped_pct - 25.0).abs() < 0.1);
        assert!(cut_h.is_clipping);

        // CutOut ROI on the non-clipping checkerboard (60,60,30,30): 0% clipped, ~70.6% peak fill (ideal!)
        let ideal_roi = RoiRect { x: 60, y: 60, width: 30, height: 30 };
        let ideal_h = compute_histogram_roi(&rgb, w, h, Some(ideal_roi));
        assert_eq!(ideal_h.clipped_pixels, 0);
        assert!(!ideal_h.is_clipping);
        assert!(ideal_h.in_ideal_range);

        // Focus Assist inside checkerboard Focus ROI vs flat dark ROI
        let mut fm_sharp = FocusMetrics::default();
        analyze_focus(&rgb, w as usize, h as usize, Some(ideal_roi), FocusAssistMode::EdgeContrast, &mut fm_sharp);
        let mut fm_empty = FocusMetrics::default();
        let empty_roi = RoiRect { x: 5, y: 60, width: 30, height: 30 };
        analyze_focus(&rgb, w as usize, h as usize, Some(empty_roi), FocusAssistMode::EdgeContrast, &mut fm_empty);
        assert!(fm_sharp.edge_score > 100.0);
        assert_eq!(fm_empty.edge_score, 0.0);

        // Preview-only highlight clipping overlay paints 255 pixels bright red (255, 24, 24)
        let mut preview = rgb.clone();
        apply_preview_post_effects(&mut preview, true, false);
        let sat_idx = ((10 * w + 10) * 3) as usize;
        assert_eq!((preview[sat_idx], preview[sat_idx + 1], preview[sat_idx + 2]), (255, 24, 24));
        // Non-saturated pixel remains untouched
        let ok_idx = ((20 * w + 15) * 3) as usize;
        assert_eq!((preview[ok_idx], preview[ok_idx + 1], preview[ok_idx + 2]), (153, 153, 153));
    }

    #[test]
    fn test_phase5_display_stretch_stf_auto_and_manual() {
        assert!((mtf(0.5, 0.25) - 0.25).abs() < 1e-4);
        assert!(mtf(0.15, 0.10) > 0.35);

        let mut rgb = vec![8u8; 64 * 64 * 3];
        for y in 20..44 {
            for x in 20..44 {
                let i = (y * 64 + x) * 3;
                rgb[i] = 20;
                rgb[i + 1] = 22;
                rgb[i + 2] = 26;
            }
        }
        let mut stf = DisplayStretch {
            auto_stretch: true,
            ..Default::default()
        };
        apply_display_stretch(&mut rgb, &mut stf);
        let stretched_nebula = rgb[(32 * 64 + 32) * 3 + 2];
        assert!(stretched_nebula > 110, "Expected stretched nebula > 110, got {}", stretched_nebula);
        assert!(stf.midtones < 0.45);
    }
}
