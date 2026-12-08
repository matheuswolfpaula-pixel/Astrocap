use crate::types::RoiRect;
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelescopeType {
    Newtonian,
    MaksutovCassegrain,
    SchmidtCassegrain,
}

impl Default for TelescopeType {
    fn default() -> Self {
        Self::Newtonian
    }
}

#[derive(Debug, Clone, Default)]
pub struct DonutAnalysis {
    pub valid: bool,
    pub outer_cx: f32,
    pub outer_cy: f32,
    pub outer_r: f32,
    pub inner_cx: f32,
    pub inner_cy: f32,
    pub inner_r: f32,
    pub dx_px: f32,
    pub dy_px: f32,
    pub error_px: f32,
    pub error_pct: f32,
    pub collimated: bool,
}

#[derive(Debug, Clone)]
pub struct CollimationState {
    pub enabled: bool,
    pub telescope: TelescopeType,

    // Newtonian concentric geometry & spider vanes
    pub outer_radius_px: f32,
    pub inner_radius_px: f32,
    pub ring_count: u8,
    pub show_center_dot: bool,
    pub center_offset_x: f32,
    pub center_offset_y: f32,
    pub click_to_center_mode: bool,
    pub spider_enabled: bool,
    pub spider_angle_deg: f32,
    pub fast_newtonian_offset: bool,
    pub fast_offset_px: f32,

    // Mak & SCT Defocused Star Test Concentricity Analyzer + Seeing Averaging
    pub auto_analyze_donut: bool,
    pub tolerance_pct: f32,
    pub smooth_frames: usize,
    pub donut: DonutAnalysis,

    // Interactive 3-Screw Collimation Map Overlay
    pub screw_guide_enabled: bool,
    pub screw_angle_deg: f32,
    pub screw_mirror_flip: bool,

    // Rolling preview-only frame averaging buffer (never touches recorded raw frames)
    avg_ring: VecDeque<Vec<u8>>,
    avg_dims: (u32, u32),
}

impl Default for CollimationState {
    fn default() -> Self {
        Self {
            enabled: false,
            telescope: TelescopeType::Newtonian,
            outer_radius_px: 190.0,
            inner_radius_px: 58.0,
            ring_count: 4,
            show_center_dot: true,
            center_offset_x: 0.0,
            center_offset_y: 0.0,
            click_to_center_mode: false,
            spider_enabled: true,
            spider_angle_deg: 0.0,
            fast_newtonian_offset: false,
            fast_offset_px: 8.0,
            auto_analyze_donut: true,
            tolerance_pct: 4.0,
            smooth_frames: 1,
            donut: DonutAnalysis::default(),
            screw_guide_enabled: true,
            screw_angle_deg: 90.0,
            screw_mirror_flip: false,
            avg_ring: VecDeque::with_capacity(32),
            avg_dims: (0, 0),
        }
    }
}

impl CollimationState {
    pub fn set_telescope(&mut self, t: TelescopeType) {
        self.telescope = t;
        match t {
            TelescopeType::Newtonian => {
                self.spider_enabled = true;
            }
            TelescopeType::MaksutovCassegrain | TelescopeType::SchmidtCassegrain => {
                self.auto_analyze_donut = true;
                if self.smooth_frames < 5 {
                    self.smooth_frames = 6;
                }
            }
        }
    }

    pub fn reset_center(&mut self) {
        self.center_offset_x = 0.0;
        self.center_offset_y = 0.0;
        self.click_to_center_mode = false;
    }

    pub fn clear_averaging(&mut self) {
        self.avg_ring.clear();
    }

    /// Preview-only rolling frame averaging (1..=30 frames) to smooth atmospheric seeing
    /// while adjusting collimation screws on a defocused star.
    pub fn apply_seeing_averaging(&mut self, rgb: &mut [u8], w: u32, h: u32) {
        let cap = self.smooth_frames.clamp(1, 30);
        if !self.enabled || cap <= 1 || rgb.len() != (w * h * 3) as usize {
            self.avg_ring.clear();
            return;
        }
        if self.avg_dims != (w, h) {
            self.avg_ring.clear();
            self.avg_dims = (w, h);
        }
        while self.avg_ring.len() >= cap {
            self.avg_ring.pop_front();
        }
        self.avg_ring.push_back(rgb.to_vec());

        let n = self.avg_ring.len();
        if n <= 1 {
            return;
        }
        let len = rgb.len();
        let mut sums = vec![0u32; len];
        for frame in &self.avg_ring {
            for (acc, &px) in sums.iter_mut().zip(frame.iter()) {
                *acc += px as u32;
            }
        }
        let div = n as u32;
        for (dst, s) in rgb.iter_mut().zip(sums.into_iter()) {
            *dst = (s / div) as u8;
        }
    }

    /// Run real-time defocused star donut concentricity analysis (Mak / SCT / Newtonian star test).
    pub fn analyze_donut(&mut self, rgb: &[u8], w: u32, h: u32, roi: Option<RoiRect>) {
        let should_run = self.enabled
            && (self.telescope != TelescopeType::Newtonian || self.auto_analyze_donut);
        if !should_run {
            self.donut.valid = false;
            return;
        }
        if let Some(meas) = detect_defocused_star_donut(rgb, w, h, roi, self.tolerance_pct) {
            if self.donut.valid {
                // Smooth EMA so live readout and arrow stay calm during seeing fluctuations
                let a = 0.45;
                self.donut.outer_cx += (meas.outer_cx - self.donut.outer_cx) * a;
                self.donut.outer_cy += (meas.outer_cy - self.donut.outer_cy) * a;
                self.donut.outer_r += (meas.outer_r - self.donut.outer_r) * a;
                self.donut.inner_cx += (meas.inner_cx - self.donut.inner_cx) * a;
                self.donut.inner_cy += (meas.inner_cy - self.donut.inner_cy) * a;
                self.donut.inner_r += (meas.inner_r - self.donut.inner_r) * a;
                self.donut.dx_px = self.donut.inner_cx - self.donut.outer_cx;
                self.donut.dy_px = self.donut.inner_cy - self.donut.outer_cy;
                self.donut.error_px =
                    (self.donut.dx_px * self.donut.dx_px + self.donut.dy_px * self.donut.dy_px)
                        .sqrt();
                self.donut.error_pct =
                    (self.donut.error_px / self.donut.outer_r.max(1.0)) * 100.0;
                self.donut.collimated = self.donut.error_pct <= self.tolerance_pct;
            } else {
                self.donut = meas;
            }
        } else {
            self.donut.valid = false;
        }
    }

    /// Compute the 3 collimation screw positions (1, 2, 3) spaced 120° apart around `(cx, cy, radius)`.
    pub fn screw_positions(&self, cx: f32, cy: f32, radius: f32) -> [(u8, f32, f32); 3] {
        let dir = if self.screw_mirror_flip { -1.0f32 } else { 1.0f32 };
        let mut out = [(1u8, cx, cy); 3];
        for i in 0..3 {
            let deg = self.screw_angle_deg + dir * (i as f32 * 120.0);
            let rad = deg.to_radians();
            out[i] = (
                (i + 1) as u8,
                cx + radius * rad.cos(),
                cy - radius * rad.sin(),
            );
        }
        out
    }
}

/// Detect the outer bright defocused star disk and inner dark central obstruction shadow,
/// fitting an unbiased outer circle from 36 radial rim points and measuring exact concentricity error.
pub fn detect_defocused_star_donut(
    rgb: &[u8],
    w: u32,
    h: u32,
    roi: Option<RoiRect>,
    tolerance_pct: f32,
) -> Option<DonutAnalysis> {
    let wu = w as usize;
    let hu = h as usize;
    if wu < 32 || hu < 32 || rgb.len() < wu * hu * 3 {
        return None;
    }
    let luma = |x: usize, y: usize| -> f32 {
        let i = (y * wu + x) * 3;
        0.299 * rgb[i] as f32 + 0.587 * rgb[i + 1] as f32 + 0.114 * rgb[i + 2] as f32
    };

    let (x0, y0, x1, y1) = if let Some(r) = roi {
        let rx0 = (r.x as usize).min(wu.saturating_sub(2));
        let ry0 = (r.y as usize).min(hu.saturating_sub(2));
        let rx1 = ((r.x + r.width) as usize).clamp(rx0 + 2, wu);
        let ry1 = ((r.y + r.height) as usize).clamp(ry0 + 2, hu);
        (rx0, ry0, rx1, ry1)
    } else {
        (0, 0, wu, hu)
    };

    // 1. Estimate background floor and peak brightness in ROI
    let mut bg_sum = 0.0f64;
    let mut bg_cnt = 0u64;
    let mut peak = 0.0f32;
    let step = if (x1 - x0) > 400 { 2 } else { 1 };
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let v = luma(x, y);
            bg_sum += v as f64;
            bg_cnt += 1;
            if v > peak {
                peak = v;
            }
            x += step;
        }
        y += step;
    }
    let bg = (bg_sum / bg_cnt.max(1) as f64) as f32;
    if peak < bg + 35.0 || peak < 45.0 {
        return None;
    }

    // 2. Find rough bounding box and centroid of bright defocused disk
    let ring_thresh = bg + (peak - bg) * 0.28;
    let (mut min_x, mut max_x) = (x1, x0);
    let (mut min_y, mut max_y) = (y1, y0);
    let (mut bright_sum, mut bright_cnt) = (0.0f64, 0u64);
    for y in y0..y1 {
        for x in x0..x1 {
            let v = luma(x, y);
            if v >= ring_thresh {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                bright_sum += v as f64;
                bright_cnt += 1;
            }
        }
    }
    if bright_cnt < 40 || max_x <= min_x + 10 || max_y <= min_y + 10 {
        return None;
    }

    let rough_cx = 0.5 * (min_x + max_x) as f32;
    let rough_cy = 0.5 * (min_y + max_y) as f32;
    let rough_r = 0.25 * ((max_x - min_x) + (max_y - min_y)) as f32;
    if rough_r < 8.0 {
        return None;
    }

    // 3. Fit unbiased outer circle by finding the outermost bright edge pixel along 36 radial rays!
    let mut rim_pts: Vec<(f64, f64)> = Vec::with_capacity(36);
    let max_scan = (rough_r * 1.45).ceil() as usize;
    for k in 0..36 {
        let ang = (k as f32 * 10.0).to_radians();
        let ca = ang.cos();
        let sa = ang.sin();
        let mut last_bright: Option<(f64, f64)> = None;
        for r in 2..=max_scan {
            let px = (rough_cx + r as f32 * ca).round() as isize;
            let py = (rough_cy + r as f32 * sa).round() as isize;
            if px < x0 as isize || px >= x1 as isize || py < y0 as isize || py >= y1 as isize {
                break;
            }
            if luma(px as usize, py as usize) >= ring_thresh {
                last_bright = Some((px as f64, py as f64));
            }
        }
        if let Some(pt) = last_bright {
            rim_pts.push(pt);
        }
    }

    let (outer_cx, outer_cy, outer_r) = fit_circle_kasa(&rim_pts)
        .filter(|&(cx, cy, r)| {
            r >= 8.0
                && r <= rough_r * 1.6
                && (cx - rough_cx).abs() < rough_r * 0.5
                && (cy - rough_cy).abs() < rough_r * 0.5
        })
        .unwrap_or((rough_cx, rough_cy, rough_r));

    // 4. Detect inner dark central obstruction shadow strictly inside r < outer_r * 0.80
    let ring_mean = (bright_sum / bright_cnt.max(1) as f64) as f32;
    let shadow_thresh = bg + (ring_mean - bg) * 0.45;
    let search_r = outer_r * 0.80;
    let sx0 = ((outer_cx - search_r).floor() as isize).clamp(x0 as isize, x1 as isize - 1) as usize;
    let sx1 = ((outer_cx + search_r).ceil() as isize).clamp(x0 as isize, x1 as isize - 1) as usize;
    let sy0 = ((outer_cy - search_r).floor() as isize).clamp(y0 as isize, y1 as isize - 1) as usize;
    let sy1 = ((outer_cy + search_r).ceil() as isize).clamp(y0 as isize, y1 as isize - 1) as usize;

    let (mut ix_sum, mut iy_sum, mut iw_sum, mut shadow_px) = (0.0f64, 0.0f64, 0.0f64, 0u64);
    for y in sy0..=sy1 {
        let dy = y as f32 - outer_cy;
        for x in sx0..=sx1 {
            let dx = x as f32 - outer_cx;
            if dx * dx + dy * dy <= search_r * search_r {
                let v = luma(x, y);
                if v < shadow_thresh {
                    let wt = (shadow_thresh - v).max(1.0) as f64;
                    ix_sum += x as f64 * wt;
                    iy_sum += y as f64 * wt;
                    iw_sum += wt;
                    shadow_px += 1;
                }
            }
        }
    }

    if shadow_px < 12 || iw_sum <= 1.0 {
        return None;
    }

    let inner_cx = (ix_sum / iw_sum) as f32;
    let inner_cy = (iy_sum / iw_sum) as f32;
    let inner_r = ((shadow_px as f32 / std::f32::consts::PI).sqrt()).clamp(3.0, outer_r * 0.78);

    let dx_px = inner_cx - outer_cx;
    let dy_px = inner_cy - outer_cy;
    let error_px = (dx_px * dx_px + dy_px * dy_px).sqrt();
    let error_pct = (error_px / outer_r.max(1.0)) * 100.0;

    Some(DonutAnalysis {
        valid: true,
        outer_cx,
        outer_cy,
        outer_r,
        inner_cx,
        inner_cy,
        inner_r,
        dx_px,
        dy_px,
        error_px,
        error_pct,
        collimated: error_pct <= tolerance_pct,
    })
}

/// Kåsa algebraic least-squares circle fit: solves `x^2 + y^2 = A*x + B*y + C`.
fn fit_circle_kasa(pts: &[(f64, f64)]) -> Option<(f32, f32, f32)> {
    if pts.len() < 8 {
        return None;
    }
    let n = pts.len() as f64;
    let (mut sx, mut sy, mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut srx, mut sry, mut sr) = (0.0, 0.0, 0.0);
    for &(x, y) in pts {
        let r2 = x * x + y * y;
        sx += x;
        sy += y;
        sxx += x * x;
        syy += y * y;
        sxy += x * y;
        srx += r2 * x;
        sry += r2 * y;
        sr += r2;
    }
    let m = [
        [sxx, sxy, sx, srx],
        [sxy, syy, sy, sry],
        [sx, sy, n, sr],
    ];
    let [a, b, c] = solve_3x3(m)?;
    let cx = 0.5 * a;
    let cy = 0.5 * b;
    let r2 = c + cx * cx + cy * cy;
    if r2 <= 4.0 || !r2.is_finite() {
        return None;
    }
    Some((cx as f32, cy as f32, r2.sqrt() as f32))
}

fn solve_3x3(mut a: [[f64; 4]; 3]) -> Option<[f64; 3]> {
    for col in 0..3 {
        let mut piv = col;
        for row in (col + 1)..3 {
            if a[row][col].abs() > a[piv][col].abs() {
                piv = row;
            }
        }
        if a[piv][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, piv);
        let div = a[col][col];
        for c in col..4 {
            a[col][c] /= div;
        }
        for row in 0..3 {
            if row != col {
                let f = a[row][col];
                for c in col..4 {
                    a[row][c] -= f * a[col][c];
                }
            }
        }
    }
    Some([a[0][3], a[1][3], a[2][3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_star_donut(
        w: u32,
        h: u32,
        outer_cx: f32,
        outer_cy: f32,
        outer_r: f32,
        inner_cx: f32,
        inner_cy: f32,
        inner_r: f32,
    ) -> Vec<u8> {
        let mut rgb = vec![10u8; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let d_out = ((x as f32 - outer_cx).powi(2) + (y as f32 - outer_cy).powi(2)).sqrt();
                let d_in = ((x as f32 - inner_cx).powi(2) + (y as f32 - inner_cy).powi(2)).sqrt();
                let v = if d_out <= outer_r && d_in >= inner_r {
                    210u8
                } else {
                    12u8
                };
                let i = ((y * w + x) * 3) as usize;
                rgb[i] = v;
                rgb[i + 1] = v;
                rgb[i + 2] = v;
            }
        }
        rgb
    }

    #[test]
    fn test_phase9_donut_concentricity_collimated_and_misaligned() {
        // 1. Misaligned SCT/Mak donut: outer @ (100,100, r=42), inner shadow shifted (+6, -4)
        let misaligned = make_star_donut(200, 200, 100.0, 100.0, 42.0, 106.0, 96.0, 15.0);
        let m = detect_defocused_star_donut(&misaligned, 200, 200, None, 4.0).unwrap();
        assert!(m.valid);
        assert!(!m.collimated);
        assert!((m.outer_cx - 100.0).abs() < 1.2, "outer_cx={}", m.outer_cx);
        assert!((m.outer_cy - 100.0).abs() < 1.2, "outer_cy={}", m.outer_cy);
        assert!((m.dx_px - 6.0).abs() < 1.5, "dx_px={}", m.dx_px);
        assert!((m.dy_px - (-4.0)).abs() < 1.5, "dy_px={}", m.dy_px);
        assert!(m.error_pct > 12.0);

        // 2. Well-collimated concentric donut: outer @ (100,100), inner @ (100,100)
        let aligned = make_star_donut(200, 200, 100.0, 100.0, 42.0, 100.0, 100.0, 15.0);
        let a = detect_defocused_star_donut(&aligned, 200, 200, None, 4.0).unwrap();
        assert!(a.valid);
        assert!(a.collimated, "Expected collimated, got error_pct={}", a.error_pct);
        assert!(a.error_px < 1.0);
    }

    #[test]
    fn test_phase9_seeing_frame_averaging_and_three_screw_map() {
        let mut st = CollimationState::default();
        st.enabled = true;
        st.smooth_frames = 4;

        let mut f1 = vec![100u8; 16 * 16 * 3];
        st.apply_seeing_averaging(&mut f1, 16, 16);
        assert_eq!(f1[0], 100);

        let mut f2 = vec![200u8; 16 * 16 * 3];
        st.apply_seeing_averaging(&mut f2, 16, 16);
        assert_eq!(f2[0], 150);

        // Verify 3-screw map places screws 120° apart and flips handedness on mirror toggle
        st.screw_angle_deg = 90.0;
        st.screw_mirror_flip = false;
        let s_norm = st.screw_positions(100.0, 100.0, 50.0);
        assert!((s_norm[0].1 - 100.0).abs() < 0.2 && (s_norm[0].2 - 50.0).abs() < 0.2);

        st.screw_mirror_flip = true;
        let s_flip = st.screw_positions(100.0, 100.0, 50.0);
        assert!((s_norm[1].1 - s_flip[2].1).abs() < 0.2);
    }
}
