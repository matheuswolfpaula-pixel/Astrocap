use crate::types::{AutoCenterState, ColorSpace, RawFrame, RoiRect};
use std::collections::VecDeque;

// ============================================================================
// 1. Lunar & Solar Surface Feature Tracking (Normalized Cross-Correlation)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackingMode {
    PlanetaryCentroid,
    SurfaceFeature,
}

impl Default for TrackingMode {
    fn default() -> Self {
        Self::PlanetaryCentroid
    }
}

#[derive(Debug, Clone)]
pub struct SurfaceTracker {
    pub mode: TrackingMode,
    pub pick_mode: bool,
    pub template: Vec<f32>,
    pub template_w: usize,
    pub template_h: usize,
    pub template_mean: f32,
    pub template_norm: f32,
    pub anchor_x: f32,
    pub anchor_y: f32,
    pub cur_x: f32,
    pub cur_y: f32,
    pub confidence: f32,
    pub locked: bool,
    pub holding_last: bool,
}

impl Default for SurfaceTracker {
    fn default() -> Self {
        Self {
            mode: TrackingMode::PlanetaryCentroid,
            pick_mode: false,
            template: Vec::new(),
            template_w: 32,
            template_h: 32,
            template_mean: 0.0,
            template_norm: 0.0,
            anchor_x: 0.0,
            anchor_y: 0.0,
            cur_x: 0.0,
            cur_y: 0.0,
            confidence: 0.0,
            locked: false,
            holding_last: false,
        }
    }
}

impl SurfaceTracker {
    pub fn has_template(&self) -> bool {
        !self.template.is_empty() && self.template_norm > 1e-3
    }

    pub fn clear(&mut self) {
        self.template.clear();
        self.template_norm = 0.0;
        self.confidence = 0.0;
        self.locked = false;
        self.holding_last = false;
    }

    /// Capture a grayscale reference template centered at `(cx, cy)` (e.g., lunar crater rim or sunspot).
    pub fn set_anchor_from_rgb(
        &mut self,
        rgb: &[u8],
        w: u32,
        h: u32,
        cx: f32,
        cy: f32,
        patch_w: usize,
        patch_h: usize,
    ) -> bool {
        let wu = w as usize;
        let hu = h as usize;
        let pw = patch_w.clamp(16, 64) & !1;
        let ph = patch_h.clamp(16, 64) & !1;
        if wu < pw + 4 || hu < ph + 4 || rgb.len() < wu * hu * 3 {
            return false;
        }
        let half_w = pw / 2;
        let half_h = ph / 2;
        let ix = (cx.round() as isize).clamp(half_w as isize, (wu - half_w - 1) as isize) as usize;
        let iy = (cy.round() as isize).clamp(half_h as isize, (hu - half_h - 1) as isize) as usize;

        let mut patch = Vec::with_capacity(pw * ph);
        let mut sum = 0.0f64;
        for dy in 0..ph {
            let y = iy - half_h + dy;
            let row = y * wu;
            for dx in 0..pw {
                let x = ix - half_w + dx;
                let idx = (row + x) * 3;
                let l = 0.299 * rgb[idx] as f32 + 0.587 * rgb[idx + 1] as f32 + 0.114 * rgb[idx + 2] as f32;
                patch.push(l);
                sum += l as f64;
            }
        }
        let mean = (sum / patch.len() as f64) as f32;
        let mut norm2 = 0.0f64;
        for v in &mut patch {
            *v -= mean;
            norm2 += (*v as f64) * (*v as f64);
        }
        let norm = norm2.sqrt() as f32;
        if norm < 10.0 {
            return false;
        }

        self.template = patch;
        self.template_w = pw;
        self.template_h = ph;
        self.template_mean = mean;
        self.template_norm = norm;
        self.anchor_x = ix as f32;
        self.anchor_y = iy as f32;
        self.cur_x = ix as f32;
        self.cur_y = iy as f32;
        self.confidence = 1.0;
        self.locked = true;
        self.holding_last = false;
        true
    }

    /// Track the locked surface feature using coarse-to-fine Normalized Cross-Correlation (NCC).
    /// Feeds tracked coordinates directly into `AutoCenterState` so Auto-Align, CutOut, and
    /// INDI Planetary Auto-Guiding all work seamlessly for lunar craters and sunspots!
    pub fn update(&mut self, rgb: &[u8], w: u32, h: u32, ac: &mut AutoCenterState) {
        if !self.has_template() {
            self.locked = false;
            self.holding_last = false;
            return;
        }
        let wu = w as usize;
        let hu = h as usize;
        let pw = self.template_w;
        let ph = self.template_h;
        let half_w = pw / 2;
        let half_h = ph / 2;
        if wu < pw + 6 || hu < ph + 6 || rgb.len() < wu * hu * 3 {
            self.locked = false;
            self.holding_last = true;
            return;
        }

        let eval_ncc = |cx: usize, cy: usize, stride: usize| -> f32 {
            let mut sum = 0.0f64;
            let mut cnt = 0u32;
            let x0 = cx - half_w;
            let y0 = cy - half_h;
            let mut dy = 0;
            while dy < ph {
                let row = (y0 + dy) * wu;
                let mut dx = 0;
                while dx < pw {
                    let idx = (row + x0 + dx) * 3;
                    let l = 0.299 * rgb[idx] as f32 + 0.587 * rgb[idx + 1] as f32 + 0.114 * rgb[idx + 2] as f32;
                    sum += l as f64;
                    cnt += 1;
                    dx += stride;
                }
                dy += stride;
            }
            let mean = (sum / cnt.max(1) as f64) as f32;
            let mut dot = 0.0f64;
            let mut t_n2 = 0.0f64;
            let mut f_n2 = 0.0f64;
            let mut dy = 0;
            while dy < ph {
                let row = (y0 + dy) * wu;
                let trow = dy * pw;
                let mut dx = 0;
                while dx < pw {
                    let idx = (row + x0 + dx) * 3;
                    let l = (0.299 * rgb[idx] as f32 + 0.587 * rgb[idx + 1] as f32 + 0.114 * rgb[idx + 2] as f32) - mean;
                    let tv = self.template[trow + dx];
                    dot += (l * tv) as f64;
                    t_n2 += (tv * tv) as f64;
                    f_n2 += (l * l) as f64;
                    dx += stride;
                }
                dy += stride;
            }
            let denom = (t_n2 * f_n2).sqrt();
            if denom > 1e-3 {
                (dot / denom) as f32
            } else {
                -1.0
            }
        };

        let search_r: isize = 24;
        let min_x = half_w + 1;
        let max_x = wu - half_w - 2;
        let min_y = half_h + 1;
        let max_y = hu - half_h - 2;
        let base_x = (self.cur_x.round() as isize).clamp(min_x as isize, max_x as isize);
        let base_y = (self.cur_y.round() as isize).clamp(min_y as isize, max_y as isize);

        // Coarse pass (step 2, subsample 2)
        let mut best_x = base_x as usize;
        let mut best_y = base_y as usize;
        let mut best_score = -2.0f32;
        let mut sy = -search_r;
        while sy <= search_r {
            let cy = (base_y + sy).clamp(min_y as isize, max_y as isize) as usize;
            let mut sx = -search_r;
            while sx <= search_r {
                let cx = (base_x + sx).clamp(min_x as isize, max_x as isize) as usize;
                let s = eval_ncc(cx, cy, 2);
                if s > best_score {
                    best_score = s;
                    best_x = cx;
                    best_y = cy;
                }
                sx += 2;
            }
            sy += 2;
        }

        // Fine pass (+/- 2 px around coarse peak, full pixel sampling)
        let fx0 = best_x as isize;
        let fy0 = best_y as isize;
        best_score = -2.0;
        for sy in -2..=2isize {
            let cy = (fy0 + sy).clamp(min_y as isize, max_y as isize) as usize;
            for sx in -2..=2isize {
                let cx = (fx0 + sx).clamp(min_x as isize, max_x as isize) as usize;
                let s = eval_ncc(cx, cy, 1);
                if s > best_score {
                    best_score = s;
                    best_x = cx;
                    best_y = cy;
                }
            }
        }

        self.confidence = best_score.clamp(0.0, 1.0);
        if best_score >= 0.45 {
            // Sub-pixel parabolic refinement around peak
            let smx = eval_ncc((best_x - 1).max(min_x), best_y, 1);
            let spx = eval_ncc((best_x + 1).min(max_x), best_y, 1);
            let smy = eval_ncc(best_x, (best_y - 1).max(min_y), 1);
            let spy = eval_ncc(best_x, (best_y + 1).min(max_y), 1);
            let dx_sub = parabolic_peak(smx, best_score, spx);
            let dy_sub = parabolic_peak(smy, best_score, spy);

            self.cur_x = best_x as f32 + dx_sub;
            self.cur_y = best_y as f32 + dy_sub;
            self.locked = true;
            self.holding_last = false;

            // Mirror into AutoCenterState so preview Auto-Align, CutOut, and Auto-Guide stay unified!
            ac.centroid_x = self.cur_x;
            ac.centroid_y = self.cur_y;
            ac.has_valid_centroid = true;
            ac.locked = true;
            ac.holding_last = false;
        } else {
            // Graceful fallback: hold last valid position without jumping
            self.locked = false;
            self.holding_last = true;
            ac.locked = false;
            ac.holding_last = true;
        }

        if ac.has_valid_centroid {
            let cw = ac.cutout_w.min(w) & !1;
            let ch = ac.cutout_h.min(h) & !1;
            let rx = ((ac.centroid_x - cw as f32 * 0.5).clamp(0.0, (w - cw) as f32) as u32) & !1;
            let ry = ((ac.centroid_y - ch as f32 * 0.5).clamp(0.0, (h - ch) as f32) as u32) & !1;
            ac.cutout_rect = Some(RoiRect { x: rx, y: ry, width: cw, height: ch });
        }
    }
}

fn parabolic_peak(left: f32, center: f32, right: f32) -> f32 {
    let denom = left - 2.0 * center + right;
    if denom.abs() > 1e-5 {
        (0.5 * (left - right) / denom).clamp(-0.5, 0.5)
    } else {
        0.0
    }
}

// ============================================================================
// 2. Real-Time Seeing Monitor & Seeing-Triggered Auto-Capture Gate
// ============================================================================

#[derive(Debug, Clone)]
pub struct SeeingMonitor {
    pub enabled: bool,
    pub gate_enabled: bool,
    pub threshold_pct: f32,
    pub current_pct: f32,
    pub average_pct: f32,
    pub reference_peak: f32,
    pub paused_waiting: bool,
    pub skipped_frames: u64,
    pub history: VecDeque<f32>,
}

impl Default for SeeingMonitor {
    fn default() -> Self {
        Self {
            enabled: true,
            gate_enabled: false,
            threshold_pct: 60.0,
            current_pct: 0.0,
            average_pct: 0.0,
            reference_peak: 1.0,
            paused_waiting: false,
            skipped_frames: 0,
            history: VecDeque::with_capacity(128),
        }
    }
}

impl SeeingMonitor {
    pub fn reset(&mut self) {
        self.reference_peak = 1.0;
        self.current_pct = 0.0;
        self.average_pct = 0.0;
        self.skipped_frames = 0;
        self.history.clear();
    }

    /// Update live seeing quality (0–100% relative scale) from the current ROI edge-contrast score.
    pub fn update(&mut self, edge_score: f32) {
        if edge_score <= 0.001 {
            self.current_pct = 0.0;
        } else {
            // Track adaptive peak with very slow decay (0.9985/frame) so sudden bad seeing
            // registers as a clear drop while long-term elevation/transparency changes adapt cleanly
            if edge_score > self.reference_peak {
                self.reference_peak = edge_score;
            } else {
                self.reference_peak = (self.reference_peak * 0.9985).max(edge_score);
            }
            self.current_pct = ((edge_score / self.reference_peak.max(0.01)) * 100.0).clamp(0.0, 100.0);
        }

        if self.history.len() >= 120 {
            self.history.pop_front();
        }
        self.history.push_back(self.current_pct);

        if !self.history.is_empty() {
            let sum: f32 = self.history.iter().copied().sum();
            self.average_pct = sum / self.history.len() as f32;
        }
    }

    /// Evaluate whether the current frame passes the Seeing-Triggered Capture Gate.
    pub fn allow_record_frame(&mut self, is_recording: bool) -> bool {
        if !is_recording || !self.gate_enabled {
            self.paused_waiting = false;
            return true;
        }
        if self.current_pct >= self.threshold_pct {
            self.paused_waiting = false;
            true
        } else {
            self.paused_waiting = true;
            self.skipped_frames += 1;
            false
        }
    }
}

// ============================================================================
// 3. Planetary & Lunar Live Stacking (Preview-Only with 2-Scale Wavelets)
// ============================================================================

#[derive(Debug, Clone)]
pub struct LiveStacker {
    pub enabled: bool,
    pub keep_best_pct: f32,
    pub fine_detail: f32,
    pub medium_detail: f32,
    pub denoise: f32,
    pub stacked_count: u32,
    pub rejected_count: u32,
    width: usize,
    height: usize,
    ref_x: Option<f32>,
    ref_y: Option<f32>,
    accum: Vec<f32>,
    recent_scores: VecDeque<f32>,
    pub last_output_rgb: Vec<u8>,
}

impl Default for LiveStacker {
    fn default() -> Self {
        Self {
            enabled: false,
            keep_best_pct: 50.0,
            fine_detail: 0.45,
            medium_detail: 0.30,
            denoise: 0.15,
            stacked_count: 0,
            rejected_count: 0,
            width: 0,
            height: 0,
            ref_x: None,
            ref_y: None,
            accum: Vec::new(),
            recent_scores: VecDeque::with_capacity(64),
            last_output_rgb: Vec::new(),
        }
    }
}

impl LiveStacker {
    pub fn reset(&mut self) {
        self.stacked_count = 0;
        self.rejected_count = 0;
        self.width = 0;
        self.height = 0;
        self.ref_x = None;
        self.ref_y = None;
        self.accum.clear();
        self.recent_scores.clear();
        self.last_output_rgb.clear();
    }

    pub fn dims(&self) -> (u32, u32) {
        (self.width as u32, self.height as u32)
    }

    /// Feed a live frame with its sharpness quality score and optional alignment anchor `(cx, cy)`.
    /// Returns the wavelet-sharpened stacked RGB24 image when active.
    pub fn process_frame(
        &mut self,
        rgb: &[u8],
        w: usize,
        h: usize,
        quality_score: f32,
        align_pos: Option<(f32, f32)>,
    ) -> Option<&[u8]> {
        if !self.enabled || w < 16 || h < 16 || rgb.len() < w * h * 3 {
            return None;
        }
        if self.width != w || self.height != h {
            self.reset();
            self.width = w;
            self.height = h;
            self.accum = vec![0.0f32; w * h * 3];
        }

        if self.recent_scores.len() >= 60 {
            self.recent_scores.pop_front();
        }
        self.recent_scores.push_back(quality_score);

        // Keep Best % selection gate (always accept first 3 frames to initialize stack immediately)
        let accept = if self.stacked_count < 3 || self.keep_best_pct >= 99.5 {
            true
        } else {
            let mut sorted: Vec<f32> = self.recent_scores.iter().copied().collect();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let frac_reject = (1.0 - (self.keep_best_pct / 100.0).clamp(0.05, 1.0)).clamp(0.0, 0.95);
            let cut_idx = ((sorted.len() as f32 * frac_reject) as usize).min(sorted.len().saturating_sub(1));
            quality_score >= sorted[cut_idx]
        };

        if accept {
            let (shift_x, shift_y) = if let Some((cx, cy)) = align_pos {
                if self.ref_x.is_none() {
                    self.ref_x = Some(cx);
                    self.ref_y = Some(cy);
                }
                let rx = self.ref_x.unwrap_or(cx);
                let ry = self.ref_y.unwrap_or(cy);
                ((rx - cx).round() as isize, (ry - cy).round() as isize)
            } else {
                (0, 0)
            };

            for y in 0..h {
                let sy = y as isize - shift_y;
                if sy < 0 || sy >= h as isize {
                    continue;
                }
                let src_row = sy as usize * w;
                let dst_row = y * w;
                for x in 0..w {
                    let sx = x as isize - shift_x;
                    if sx < 0 || sx >= w as isize {
                        continue;
                    }
                    let si = (src_row + sx as usize) * 3;
                    let di = (dst_row + x) * 3;
                    self.accum[di] += rgb[si] as f32;
                    self.accum[di + 1] += rgb[si + 1] as f32;
                    self.accum[di + 2] += rgb[si + 2] as f32;
                }
            }
            self.stacked_count += 1;
        } else {
            self.rejected_count += 1;
        }

        if self.stacked_count == 0 {
            return None;
        }

        let inv_n = 1.0 / self.stacked_count as f32;
        let mut avg = vec![0.0f32; w * h * 3];
        for (dst, &src) in avg.iter_mut().zip(self.accum.iter()) {
            *dst = (src * inv_n).clamp(0.0, 255.0);
        }

        // Apply real-time 2-scale Wavelet Sharpening + Denoise
        self.last_output_rgb = apply_wavelets_rgb(&avg, w, h, self.fine_detail, self.medium_detail, self.denoise);
        Some(&self.last_output_rgb)
    }
}

fn box_blur_rgb_f32(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    let mut tmp = vec![0.0f32; w * h * 3];
    let mut dst = vec![0.0f32; w * h * 3];
    let r = radius as isize;
    let inv_k = 1.0 / (2 * radius + 1) as f32;

    // Horizontal pass
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let (mut sr, mut sg, mut sb) = (0.0f32, 0.0f32, 0.0f32);
            for dx in -r..=r {
                let sx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                let i = (row + sx) * 3;
                sr += src[i];
                sg += src[i + 1];
                sb += src[i + 2];
            }
            let o = (row + x) * 3;
            tmp[o] = sr * inv_k;
            tmp[o + 1] = sg * inv_k;
            tmp[o + 2] = sb * inv_k;
        }
    }
    // Vertical pass
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let (mut sr, mut sg, mut sb) = (0.0f32, 0.0f32, 0.0f32);
            for dy in -r..=r {
                let sy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                let i = (sy * w + x) * 3;
                sr += tmp[i];
                sg += tmp[i + 1];
                sb += tmp[i + 2];
            }
            let o = (row + x) * 3;
            dst[o] = sr * inv_k;
            dst[o + 1] = sg * inv_k;
            dst[o + 2] = sb * inv_k;
        }
    }
    dst
}

pub fn apply_wavelets_rgb(
    avg: &[f32],
    w: usize,
    h: usize,
    fine_detail: f32,
    medium_detail: f32,
    denoise: f32,
) -> Vec<u8> {
    let mut out = vec![0u8; w * h * 3];
    if fine_detail <= 0.005 && medium_detail <= 0.005 && denoise <= 0.005 {
        for (d, &s) in out.iter_mut().zip(avg.iter()) {
            *d = s.clamp(0.0, 255.0) as u8;
        }
        return out;
    }

    let blur1 = box_blur_rgb_f32(avg, w, h, 1); // 3x3 fine scale
    let blur2 = box_blur_rgb_f32(&blur1, w, h, 2); // ~7x7 medium scale
    let noise_thresh = denoise.clamp(0.0, 1.0) * 14.0;
    let fine_k = fine_detail.clamp(0.0, 3.0);
    let med_k = medium_detail.clamp(0.0, 3.0);
    let den_blend = denoise.clamp(0.0, 1.0) * 0.65;

    for i in 0..avg.len() {
        let base = avg[i];
        let b1 = blur1[i];
        let b2 = blur2[i];
        let mut d_fine = base - b1;
        let d_med = b1 - b2;

        // Soft noise coring on fine wavelet layer
        if noise_thresh > 0.05 {
            let mag = d_fine.abs();
            if mag < noise_thresh {
                d_fine *= 1.0 - den_blend;
            }
        }
        let val = base + d_fine * fine_k + d_med * med_k;
        out[i] = val.clamp(0.0, 255.0) as u8;
    }
    out
}

// ============================================================================
// 4. ADC (Atmospheric Dispersion Corrector) Alignment Assistant
// ============================================================================

#[derive(Debug, Clone)]
pub struct AdcAnalyzer {
    pub enabled: bool,
    /// Red channel offset relative to Green in pixels
    pub dx_r: f32,
    pub dy_r: f32,
    /// Blue channel offset relative to Green in pixels
    pub dx_b: f32,
    pub dy_b: f32,
    /// Total Red-to-Blue chromatic dispersion in pixels
    pub dispersion_px: f32,
    pub aligned: bool,
    pub valid: bool,
}

impl Default for AdcAnalyzer {
    fn default() -> Self {
        Self {
            enabled: false,
            dx_r: 0.0,
            dy_r: 0.0,
            dx_b: 0.0,
            dy_b: 0.0,
            dispersion_px: 0.0,
            aligned: false,
            valid: false,
        }
    }
}

impl AdcAnalyzer {
    /// Measure sub-pixel Red and Blue chromatic displacement relative to Green on the planet disk.
    pub fn analyze(&mut self, rgb: &[u8], w: u32, h: u32, roi: Option<RoiRect>) {
        if !self.enabled || w < 16 || h < 16 || rgb.len() < (w * h * 3) as usize {
            self.valid = false;
            return;
        }
        let wu = w as usize;
        let hu = h as usize;
        let (x0, y0, x1, y1) = if let Some(r) = roi {
            let rx0 = (r.x as usize).min(wu.saturating_sub(1));
            let ry0 = (r.y as usize).min(hu.saturating_sub(1));
            let rx1 = ((r.x + r.width) as usize).clamp(rx0 + 1, wu);
            let ry1 = ((r.y + r.height) as usize).clamp(ry0 + 1, hu);
            (rx0, ry0, rx1, ry1)
        } else {
            (0, 0, wu, hu)
        };

        // Find peak brightness per channel in ROI
        let (mut pr, mut pg, mut pb) = (0u8, 0u8, 0u8);
        for y in (y0..y1).step_by(2) {
            let row = y * wu;
            for x in (x0..x1).step_by(2) {
                let i = (row + x) * 3;
                pr = pr.max(rgb[i]);
                pg = pg.max(rgb[i + 1]);
                pb = pb.max(rgb[i + 2]);
            }
        }
        if pg < 30 || pr < 20 || pb < 20 {
            self.valid = false;
            return;
        }
        let tr = (pr as f32 * 0.22).max(18.0);
        let tg = (pg as f32 * 0.22).max(18.0);
        let tb = (pb as f32 * 0.22).max(18.0);

        let (mut sxr, mut syr, mut wr) = (0.0f64, 0.0f64, 0.0f64);
        let (mut sxg, mut syg, mut wg) = (0.0f64, 0.0f64, 0.0f64);
        let (mut sxb, mut syb, mut wb) = (0.0f64, 0.0f64, 0.0f64);

        for y in y0..y1 {
            let row = y * wu;
            let yf = y as f64;
            for x in x0..x1 {
                let i = (row + x) * 3;
                let xf = x as f64;
                let r = rgb[i] as f32;
                let g = rgb[i + 1] as f32;
                let b = rgb[i + 2] as f32;
                if r > tr {
                    let wt = (r - tr) as f64;
                    sxr += xf * wt;
                    syr += yf * wt;
                    wr += wt;
                }
                if g > tg {
                    let wt = (g - tg) as f64;
                    sxg += xf * wt;
                    syg += yf * wt;
                    wg += wt;
                }
                if b > tb {
                    let wt = (b - tb) as f64;
                    sxb += xf * wt;
                    syb += yf * wt;
                    wb += wt;
                }
            }
        }

        if wr < 50.0 || wg < 50.0 || wb < 50.0 {
            self.valid = false;
            return;
        }

        let gx = sxg / wg;
        let gy = syg / wg;
        let rx = (sxr / wr - gx) as f32;
        let ry = (syr / wr - gy) as f32;
        let bx = (sxb / wb - gx) as f32;
        let by = (syb / wb - gy) as f32;

        // Smooth with light EMA when already valid so the bullseye needle is calm
        if self.valid {
            let a = 0.35;
            self.dx_r += (rx - self.dx_r) * a;
            self.dy_r += (ry - self.dy_r) * a;
            self.dx_b += (bx - self.dx_b) * a;
            self.dy_b += (by - self.dy_b) * a;
        } else {
            self.dx_r = rx;
            self.dy_r = ry;
            self.dx_b = bx;
            self.dy_b = by;
        }
        let ddx = self.dx_r - self.dx_b;
        let ddy = self.dy_r - self.dy_b;
        self.dispersion_px = (ddx * ddx + ddy * ddy).sqrt();
        self.aligned = self.dispersion_px < 0.35;
        self.valid = true;
    }
}

// ============================================================================
// 5. Live Horizontal Banding Suppression Filter (CMOS High-Gain Row Bias)
// ============================================================================

#[derive(Debug, Clone)]
pub struct BandingFilter {
    pub enabled: bool,
    /// Correction strength in 0.0..=1.0
    pub strength: f32,
    /// When false, preview only; when true, also applied to recorded frames!
    pub apply_to_recording: bool,
}

impl Default for BandingFilter {
    fn default() -> Self {
        Self {
            enabled: false,
            strength: 0.60,
            apply_to_recording: false,
        }
    }
}

impl BandingFilter {
    /// Suppress horizontal CMOS readout bands on an RGB24 frame using robust background per-row means
    /// (bright foreground planet/star pixels are excluded from the row bias estimate so no dark streaks occur).
    pub fn apply_rgb(&self, rgb: &mut [u8], w: u32, h: u32) {
        if !self.enabled || self.strength <= 0.005 || w < 8 || h < 4 {
            return;
        }
        let wu = w as usize;
        let hu = h as usize;
        if rgb.len() < wu * hu * 3 {
            return;
        }

        // Compute global rough median/mean + clip threshold to exclude bright planet/stars
        let mut g_sum = [0.0f64; 3];
        let mut g_cnt = 0u64;
        for px in rgb.chunks_exact(3).step_by(4) {
            g_sum[0] += px[0] as f64;
            g_sum[1] += px[1] as f64;
            g_sum[2] += px[2] as f64;
            g_cnt += 1;
        }
        if g_cnt == 0 {
            return;
        }
        let rough_mean = [
            (g_sum[0] / g_cnt as f64) as f32,
            (g_sum[1] / g_cnt as f64) as f32,
            (g_sum[2] / g_cnt as f64) as f32,
        ];
        // Exclude bright foreground > rough_mean + 45 from row bias estimation
        let clip = [
            (rough_mean[0] + 45.0).min(240.0),
            (rough_mean[1] + 45.0).min(240.0),
            (rough_mean[2] + 45.0).min(240.0),
        ];

        let mut row_means = vec![[0.0f32; 3]; hu];
        let mut bg_sum = [0.0f64; 3];
        let mut bg_rows = 0u64;
        let x_step = if wu > 640 { 2 } else { 1 };

        for y in 0..hu {
            let row = y * wu;
            let mut r_s = [0.0f64; 3];
            let mut r_c = [0u64; 3];
            let mut x = 0;
            while x < wu {
                let i = (row + x) * 3;
                for c in 0..3 {
                    let v = rgb[i + c] as f32;
                    if v <= clip[c] {
                        r_s[c] += v as f64;
                        r_c[c] += 1;
                    }
                }
                x += x_step;
            }
            for c in 0..3 {
                row_means[y][c] = if r_c[c] > 4 {
                    (r_s[c] / r_c[c] as f64) as f32
                } else {
                    rough_mean[c]
                };
                bg_sum[c] += row_means[y][c] as f64;
            }
            bg_rows += 1;
        }
        if bg_rows == 0 {
            return;
        }
        let global_bg = [
            (bg_sum[0] / bg_rows as f64) as f32,
            (bg_sum[1] / bg_rows as f64) as f32,
            (bg_sum[2] / bg_rows as f64) as f32,
        ];

        let k = self.strength.clamp(0.0, 1.0);
        for y in 0..hu {
            let delta = [
                (row_means[y][0] - global_bg[0]) * k,
                (row_means[y][1] - global_bg[1]) * k,
                (row_means[y][2] - global_bg[2]) * k,
            ];
            let row = y * wu;
            for x in 0..wu {
                let i = (row + x) * 3;
                rgb[i] = (rgb[i] as f32 - delta[0]).clamp(0.0, 255.0) as u8;
                rgb[i + 1] = (rgb[i + 1] as f32 - delta[1]).clamp(0.0, 255.0) as u8;
                rgb[i + 2] = (rgb[i + 2] as f32 - delta[2]).clamp(0.0, 255.0) as u8;
            }
        }
    }

    /// Apply horizontal banding suppression directly to a `RawFrame` when `apply_to_recording` is enabled.
    /// Respects even/odd Bayer row parity on RAW8/RAW16 so debayer color balance is preserved!
    pub fn apply_to_raw_frame(&self, frame: &RawFrame) -> RawFrame {
        if !self.enabled || !self.apply_to_recording || self.strength <= 0.005 {
            return frame.clone();
        }
        let mut out = frame.clone();
        let wu = out.width as usize;
        let hu = out.height as usize;
        let k = self.strength.clamp(0.0, 1.0);

        match out.color_space {
            ColorSpace::Rgb24 => {
                self.apply_rgb(&mut out.data, out.width, out.height);
            }
            ColorSpace::Raw8 | ColorSpace::Mono8 if out.data.len() >= wu * hu => {
                let parity_groups = if out.color_space == ColorSpace::Raw8 { 2 } else { 1 };
                for parity in 0..parity_groups {
                    let mut row_m = Vec::with_capacity(hu);
                    let mut g_sum = 0.0f64;
                    let mut g_cnt = 0u64;
                    let mut y = parity;
                    while y < hu {
                        let row = &out.data[y * wu..(y + 1) * wu];
                        let s: u64 = row.iter().map(|&v| v as u64).sum();
                        let m = s as f32 / wu.max(1) as f32;
                        row_m.push((y, m));
                        g_sum += m as f64;
                        g_cnt += 1;
                        y += parity_groups;
                    }
                    let g_mean = (g_sum / g_cnt.max(1) as f64) as f32;
                    for (ry, m) in row_m {
                        let delta = (m - g_mean) * k;
                        for px in &mut out.data[ry * wu..(ry + 1) * wu] {
                            *px = (*px as f32 - delta).clamp(0.0, 255.0) as u8;
                        }
                    }
                }
            }
            ColorSpace::Raw16 | ColorSpace::Mono16 if out.data.len() >= wu * hu * 2 => {
                let parity_groups = if out.color_space == ColorSpace::Raw16 { 2 } else { 1 };
                for parity in 0..parity_groups {
                    let mut row_m = Vec::with_capacity(hu);
                    let mut g_sum = 0.0f64;
                    let mut g_cnt = 0u64;
                    let mut y = parity;
                    while y < hu {
                        let mut s = 0.0f64;
                        for x in 0..wu {
                            let i = (y * wu + x) * 2;
                            s += u16::from_le_bytes([out.data[i], out.data[i + 1]]) as f64;
                        }
                        let m = (s / wu.max(1) as f64) as f32;
                        row_m.push((y, m));
                        g_sum += m as f64;
                        g_cnt += 1;
                        y += parity_groups;
                    }
                    let g_mean = (g_sum / g_cnt.max(1) as f64) as f32;
                    for (ry, m) in row_m {
                        let delta = (m - g_mean) * k;
                        for x in 0..wu {
                            let i = (ry * wu + x) * 2;
                            let v = u16::from_le_bytes([out.data[i], out.data[i + 1]]) as f32;
                            let nv = (v - delta).clamp(0.0, 65535.0) as u16;
                            out.data[i..i + 2].copy_from_slice(&nv.to_le_bytes());
                        }
                    }
                }
            }
            ColorSpace::Yuyv if out.data.len() >= wu * hu * 2 => {
                // Adjust Y (luma) bytes only (even byte indices in Y0 U Y1 V)
                let mut row_m = vec![0.0f32; hu];
                let mut g_sum = 0.0f64;
                for y in 0..hu {
                    let row = &out.data[y * wu * 2..(y + 1) * wu * 2];
                    let mut s = 0u64;
                    for ch in row.chunks_exact(2) {
                        s += ch[0] as u64;
                    }
                    row_m[y] = s as f32 / wu.max(1) as f32;
                    g_sum += row_m[y] as f64;
                }
                let g_mean = (g_sum / hu.max(1) as f64) as f32;
                for y in 0..hu {
                    let delta = (row_m[y] - g_mean) * k;
                    let row = &mut out.data[y * wu * 2..(y + 1) * wu * 2];
                    for ch in row.chunks_exact_mut(2) {
                        ch[0] = (ch[0] as f32 - delta).clamp(0.0, 255.0) as u8;
                    }
                }
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_phase6_surface_tracker_ncc_tracks_shifted_crater() {
        let (w, h) = (128u32, 128u32);
        let make_crater = |cx: i32, cy: i32| {
            let mut rgb = vec![60u8; (w * h * 3) as usize];
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    let dx = (x - cx) as f32;
                    let dy = (y - cy) as f32;
                    let r = (dx * dx + dy * dy).sqrt();
                    // High-contrast sunlit crater rim + shadow floor
                    let v = if r < 6.0 {
                        20.0
                    } else if r < 10.0 {
                        if dx > 0.0 { 220.0 } else { 40.0 }
                    } else {
                        75.0
                    };
                    let i = ((y as u32 * w + x as u32) * 3) as usize;
                    rgb[i] = v as u8;
                    rgb[i + 1] = v as u8;
                    rgb[i + 2] = v as u8;
                }
            }
            rgb
        };

        let frame1 = make_crater(64, 64);
        let frame2 = make_crater(71, 59); // shifted (+7, -5)

        let mut tracker = SurfaceTracker::default();
        tracker.mode = TrackingMode::SurfaceFeature;
        assert!(tracker.set_anchor_from_rgb(&frame1, w, h, 64.0, 64.0, 32, 32));

        let mut ac = AutoCenterState { auto_align: true, cutout_enabled: true, cutout_w: 64, cutout_h: 64, ..Default::default() };
        tracker.update(&frame2, w, h, &mut ac);
        assert!(tracker.locked);
        assert!(tracker.confidence > 0.90);
        assert!((tracker.cur_x - 71.0).abs() < 0.8, "Expected x~71, got {}", tracker.cur_x);
        assert!((tracker.cur_y - 59.0).abs() < 0.8, "Expected y~59, got {}", tracker.cur_y);
        assert!((ac.centroid_x - 71.0).abs() < 0.8);

        // Blank/clouded frame triggers graceful hold-last fallback
        let blank = vec![50u8; (w * h * 3) as usize];
        tracker.update(&blank, w, h, &mut ac);
        assert!(!tracker.locked && tracker.holding_last);
        assert!((tracker.cur_x - 71.0).abs() < 0.8);
    }

    #[test]
    fn test_phase6_seeing_gate_live_stack_adc_and_banding() {
        // 1. Seeing Monitor & Capture Gate
        let mut seeing = SeeingMonitor::default();
        seeing.gate_enabled = true;
        seeing.threshold_pct = 70.0;
        seeing.update(100.0);
        assert!(seeing.current_pct >= 99.0);
        assert!(seeing.allow_record_frame(true));
        assert!(!seeing.paused_waiting);
        seeing.update(45.0);
        assert!(!seeing.allow_record_frame(true));
        assert!(seeing.paused_waiting);
        assert_eq!(seeing.skipped_frames, 1);

        // 2. Live Stacker + Wavelet Sharpening
        let mut stacker = LiveStacker::default();
        stacker.enabled = true;
        stacker.keep_best_pct = 50.0;
        let mut f = vec![40u8; 32 * 32 * 3];
        for y in 10..22 {
            for x in 10..22 {
                let i = (y * 32 + x) * 3;
                f[i] = 160;
                f[i + 1] = 160;
                f[i + 2] = 160;
            }
        }
        assert!(stacker.process_frame(&f, 32, 32, 80.0, Some((16.0, 16.0))).is_some());
        assert!(stacker.process_frame(&f, 32, 32, 85.0, Some((16.0, 16.0))).is_some());
        assert!(stacker.process_frame(&f, 32, 32, 90.0, Some((16.0, 16.0))).is_some());
        assert_eq!(stacker.stacked_count, 3);

        // 3. ADC Chromatic Dispersion Measurement: shift Red +2px X, Blue -2px X relative to Green!
        let mut disp_rgb = vec![0u8; 64 * 64 * 3];
        for y in 24..40 {
            for x in 24..40 {
                disp_rgb[(y * 64 + x + 2) * 3] = 200;     // Red shifted +2px
                disp_rgb[(y * 64 + x) * 3 + 1] = 200;     // Green centered
                disp_rgb[(y * 64 + x - 2) * 3 + 2] = 200; // Blue shifted -2px
            }
        }
        let mut adc = AdcAnalyzer { enabled: true, ..Default::default() };
        adc.analyze(&disp_rgb, 64, 64, None);
        assert!(adc.valid);
        assert!(!adc.aligned);
        assert!((adc.dx_r - 2.0).abs() < 0.25);
        assert!((adc.dx_b + 2.0).abs() < 0.25);
        assert!((adc.dispersion_px - 4.0).abs() < 0.3);

        // 4. Horizontal Banding Suppression flattens alternating row bias
        let mut banded = vec![0u8; 32 * 16 * 3];
        for y in 0..16 {
            let v = if y % 2 == 0 { 60u8 } else { 40u8 };
            for x in 0..32 {
                let i = (y * 32 + x) * 3;
                banded[i] = v;
                banded[i + 1] = v;
                banded[i + 2] = v;
            }
        }
        let bf = BandingFilter { enabled: true, strength: 1.0, apply_to_recording: true };
        bf.apply_rgb(&mut banded, 32, 16);
        assert!((banded[0] as i32 - banded[32 * 3] as i32).abs() <= 1);
    }
}
