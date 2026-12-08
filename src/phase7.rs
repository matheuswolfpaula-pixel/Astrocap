use std::path::PathBuf;
use std::process::Command;

// ============================================================================
// 1. V-Curve Auto-Focus Routine (FWHM minimization / Edge-Contrast maximization)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoFocusStatus {
    Idle,
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone)]
pub struct AutoFocusRoutine {
    pub status: AutoFocusStatus,
    pub step_size: i32,
    pub num_steps: usize,
    pub settle_frames: u32,
    /// true = minimize FWHM/HFD (stars); false = maximize Edge Contrast (planets/Moon)
    pub minimize_metric: bool,
    pub schedule: Vec<i32>,
    pub cur_idx: usize,
    pub frames_waited: u32,
    pub sample_accum: Vec<f32>,
    pub samples: Vec<(i32, f32)>,
    pub best_pos: Option<i32>,
    pub best_metric: Option<f32>,
    /// Fitted quadratic y = a*x^2 + b*x + c (in normalized x = (pos - x0) / scale)
    pub fit_coeffs: Option<(f64, f64, f64, f64, f64)>,
    pub status_detail: String,
}

impl Default for AutoFocusRoutine {
    fn default() -> Self {
        Self {
            status: AutoFocusStatus::Idle,
            step_size: 100,
            num_steps: 9,
            settle_frames: 3,
            minimize_metric: false,
            schedule: Vec::new(),
            cur_idx: 0,
            frames_waited: 0,
            sample_accum: Vec::new(),
            samples: Vec::new(),
            best_pos: None,
            best_metric: None,
            fit_coeffs: None,
            status_detail: String::new(),
        }
    }
}

impl AutoFocusRoutine {
    pub fn is_running(&self) -> bool {
        self.status == AutoFocusStatus::Running
    }

    /// Start a V-Curve sweep centered around `current_pos`, returning the first target focuser position.
    pub fn start(&mut self, current_pos: i32, minimize_metric: bool) -> i32 {
        let n = self.num_steps.clamp(5, 15) | 1; // odd count centered at current_pos
        let step = self.step_size.clamp(10, 2000);
        let half = (n / 2) as i32;
        let mut sched = Vec::with_capacity(n);
        for i in -half..=half {
            sched.push((current_pos + i * step).clamp(0, 100_000));
        }
        let first = sched[0];
        self.status = AutoFocusStatus::Running;
        self.minimize_metric = minimize_metric;
        self.schedule = sched;
        self.cur_idx = 0;
        self.frames_waited = 0;
        self.sample_accum.clear();
        self.samples.clear();
        self.best_pos = None;
        self.best_metric = None;
        self.fit_coeffs = None;
        self.status_detail = format!("Step 1/{} -> {}", n, first);
        first
    }

    pub fn abort(&mut self) {
        self.status = AutoFocusStatus::Idle;
        self.status_detail = "Aborted".into();
    }

    /// Feed the live focus metric (`mean_fwhm` in star mode, `edge_score` in planetary mode).
    /// Returns `Some(target_pos)` whenever the focuser should move to a new position.
    pub fn tick(&mut self, metric: f32) -> Option<i32> {
        if self.status != AutoFocusStatus::Running || self.cur_idx >= self.schedule.len() {
            return None;
        }
        if self.frames_waited < self.settle_frames {
            self.frames_waited += 1;
            return None;
        }
        if metric.is_finite() && metric > 0.001 {
            self.sample_accum.push(metric);
        } else {
            self.sample_accum.push(if self.minimize_metric { 25.0 } else { 0.0 });
        }

        if self.sample_accum.len() < 3 {
            return None;
        }

        let avg = self.sample_accum.iter().copied().sum::<f32>() / self.sample_accum.len() as f32;
        let pos = self.schedule[self.cur_idx];
        self.samples.push((pos, avg));
        self.sample_accum.clear();
        self.frames_waited = 0;
        self.cur_idx += 1;

        if self.cur_idx < self.schedule.len() {
            let next_pos = self.schedule[self.cur_idx];
            self.status_detail = format!(
                "Step {}/{} -> {}",
                self.cur_idx + 1,
                self.schedule.len(),
                next_pos
            );
            return Some(next_pos);
        }

        // Sweep finished: fit quadratic V-curve & find optimal focus position
        if let Some((best_p, best_m, fit)) = fit_vcurve_best_pos(&self.samples, self.minimize_metric) {
            self.best_pos = Some(best_p);
            self.best_metric = Some(best_m);
            self.fit_coeffs = fit;
            self.status = AutoFocusStatus::Completed;
            self.status_detail = format!("Optimal: {} ({:.2})", best_p, best_m);
            Some(best_p)
        } else {
            self.status = AutoFocusStatus::Failed;
            self.status_detail = "Insufficient contrast / stars".into();
            None
        }
    }

    /// Evaluate the fitted quadratic curve at position `x` for UI plotting.
    pub fn eval_fit(&self, pos: f64) -> Option<f32> {
        let (a, b, c, x0, scale) = self.fit_coeffs?;
        let xn = (pos - x0) / scale;
        Some((a * xn * xn + b * xn + c) as f32)
    }
}

/// Fit a least-squares parabola `y = a*xn^2 + b*xn + c` to sampled `(position, metric)` pairs.
/// Returns `(best_pos, best_metric, Option<(a, b, c, x0, scale)>)`.
pub fn fit_vcurve_best_pos(
    samples: &[(i32, f32)],
    minimize: bool,
) -> Option<(i32, f32, Option<(f64, f64, f64, f64, f64)>)> {
    if samples.len() < 3 {
        return None;
    }

    let min_x = samples.iter().map(|s| s.0).min().unwrap() as f64;
    let max_x = samples.iter().map(|s| s.0).max().unwrap() as f64;
    let x0 = 0.5 * (min_x + max_x);
    let scale = (0.5 * (max_x - min_x)).max(1.0);

    // Best observed sample as robust fallback
    let best_sample = if minimize {
        samples
            .iter()
            .copied()
            .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    } else {
        samples
            .iter()
            .copied()
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    }?;

    // Normal equations for 3x3 Vandermonde system [sum(x^4), sum(x^3), sum(x^2)] ...
    let (mut s0, mut s1, mut s2, mut s3, mut s4) = (0.0f64, 0.0, 0.0, 0.0, 0.0);
    let (mut sy0, mut sy1, mut sy2) = (0.0f64, 0.0, 0.0);
    for &(px, py) in samples {
        let x = (px as f64 - x0) / scale;
        let x2 = x * x;
        let y = py as f64;
        s0 += 1.0;
        s1 += x;
        s2 += x2;
        s3 += x2 * x;
        s4 += x2 * x2;
        sy0 += y;
        sy1 += x * y;
        sy2 += x2 * y;
    }

    let m = [
        [s4, s3, s2, sy2],
        [s3, s2, s1, sy1],
        [s2, s1, s0, sy0],
    ];
    if let Some([a, b, c]) = solve_3x3(m) {
        let valid_curvature = if minimize { a > 1e-6 } else { a < -1e-6 };
        if valid_curvature {
            let xn_vert = -b / (2.0 * a);
            if (-1.05..=1.05).contains(&xn_vert) {
                let best_p = (x0 + xn_vert * scale).round().clamp(min_x, max_x) as i32;
                let best_y = (a * xn_vert * xn_vert + b * xn_vert + c) as f32;
                return Some((best_p, best_y, Some((a, b, c, x0, scale))));
            }
        }
        return Some((best_sample.0, best_sample.1, Some((a, b, c, x0, scale))));
    }

    Some((best_sample.0, best_sample.1, None))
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

// ============================================================================
// 2. Guided Polar Alignment Assistant (astap_cli + Built-in Rotation Fallback)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hemisphere {
    North,
    South,
}

impl Default for Hemisphere {
    fn default() -> Self {
        Self::North
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolarAlignStep {
    Idle,
    Step1Captured,
    Step2Solved,
    Aligned,
}

impl Default for PolarAlignStep {
    fn default() -> Self {
        Self::Idle
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PoleStar {
    pub x: f32,
    pub y: f32,
    pub flux: f32,
}

#[derive(Debug, Clone)]
pub struct PolarAlignAssistant {
    pub enabled: bool,
    pub hemisphere: Hemisphere,
    pub step: PolarAlignStep,
    /// Plate scale in arcseconds per pixel (e.g. 2.0"/px for guide scope / planetary setup)
    pub arcsec_per_px: f32,
    /// Approximate RA rotation angle between Step 1 and Step 2 (degrees, typically 60°–90°)
    pub expected_rot_deg: f32,
    pub astap_available: bool,
    pub solver_used: String,
    pub frame1_stars: Vec<PoleStar>,
    pub frame2_stars: Vec<PoleStar>,
    pub frame1_ra_dec: Option<(f64, f64)>,
    pub frame2_ra_dec: Option<(f64, f64)>,
    /// Solved mount RA axis position in image pixels
    pub ra_axis_px: Option<(f32, f32)>,
    /// True Celestial Pole (NCP / SCP) position in image pixels
    pub true_pole_px: Option<(f32, f32)>,
    /// Tracked guide star current position and target position for live Step 3 knob adjustment
    pub ref_star_start: Option<(f32, f32)>,
    pub ref_star_cur: Option<(f32, f32)>,
    pub ref_star_target: Option<(f32, f32)>,
    /// Polar alignment errors in arcminutes (Alt > 0 = move UP, Az > 0 = move RIGHT/EAST)
    pub alt_err_arcmin: f32,
    pub az_err_arcmin: f32,
    pub total_err_arcmin: f32,
    pub status_msg: String,
}

impl Default for PolarAlignAssistant {
    fn default() -> Self {
        let astap = check_astap_cli_installed();
        Self {
            enabled: false,
            hemisphere: Hemisphere::North,
            step: PolarAlignStep::Idle,
            arcsec_per_px: 3.0,
            expected_rot_deg: 60.0,
            astap_available: astap,
            solver_used: if astap {
                "astap_cli".into()
            } else {
                "Built-in Star Centroid Solver".into()
            },
            frame1_stars: Vec::new(),
            frame2_stars: Vec::new(),
            frame1_ra_dec: None,
            frame2_ra_dec: None,
            ra_axis_px: None,
            true_pole_px: None,
            ref_star_start: None,
            ref_star_cur: None,
            ref_star_target: None,
            alt_err_arcmin: 0.0,
            az_err_arcmin: 0.0,
            total_err_arcmin: 0.0,
            status_msg: String::new(),
        }
    }
}

impl PolarAlignAssistant {
    pub fn reset(&mut self) {
        self.step = PolarAlignStep::Idle;
        self.frame1_stars.clear();
        self.frame2_stars.clear();
        self.frame1_ra_dec = None;
        self.frame2_ra_dec = None;
        self.ra_axis_px = None;
        self.true_pole_px = None;
        self.ref_star_start = None;
        self.ref_star_cur = None;
        self.ref_star_target = None;
        self.alt_err_arcmin = 0.0;
        self.az_err_arcmin = 0.0;
        self.total_err_arcmin = 0.0;
        self.status_msg.clear();
    }

    /// Step 1: Capture initial frame near the celestial pole and detect stars (plus optional `astap_cli` solve).
    pub fn capture_step1(&mut self, rgb: &[u8], w: u32, h: u32) -> Result<usize, String> {
        let stars = detect_pole_stars(rgb, w as usize, h as usize);
        if stars.is_empty() {
            return Err("No bright stars detected — point near the pole and increase exposure/gain".into());
        }
        self.frame1_stars = stars;
        self.frame2_stars.clear();
        self.frame1_ra_dec = if self.astap_available {
            try_solve_with_astap(rgb, w, h)
        } else {
            None
        };
        self.solver_used = if self.frame1_ra_dec.is_some() {
            "astap_cli WCS".into()
        } else {
            "Built-in Star Centroid Solver".into()
        };
        self.step = PolarAlignStep::Step1Captured;
        self.status_msg = format!(
            "Step 1 OK ({} stars, {})",
            self.frame1_stars.len(),
            self.solver_used
        );
        Ok(self.frame1_stars.len())
    }

    /// Step 2: Capture second frame after rotating RA ~60°–90° and solve polar alignment error vector.
    pub fn capture_step2(&mut self, rgb: &[u8], w: u32, h: u32) -> Result<(), String> {
        if self.frame1_stars.is_empty() {
            return Err("Capture Step 1 first".into());
        }
        let stars2 = detect_pole_stars(rgb, w as usize, h as usize);
        if stars2.is_empty() {
            return Err("No bright stars detected in Step 2 frame".into());
        }
        self.frame2_stars = stars2;
        self.frame2_ra_dec = if self.astap_available {
            try_solve_with_astap(rgb, w, h)
        } else {
            None
        };

        let cx = w as f32 * 0.5;
        let cy = h as f32 * 0.5;
        let true_pole = (cx, cy);

        // Solve mount RA rotation axis from either WCS solutions or 2D star-field rotation geometry
        let (axis_x, axis_y) = if let (Some((ra1, dec1)), Some((ra2, dec2))) =
            (self.frame1_ra_dec, self.frame2_ra_dec)
        {
            self.solver_used = "astap_cli WCS".into();
            // Convert pole angular distance (90 - |dec_mid|) into pixel offset from frame center
            let dec_mid = 0.5 * (dec1 + dec2);
            let pole_deg = match self.hemisphere {
                Hemisphere::North => 90.0 - dec_mid,
                Hemisphere::South => 90.0 + dec_mid,
            };
            let ra_mid = 0.5 * (ra1 + ra2);
            let r_px = (pole_deg.abs() * 3600.0 / self.arcsec_per_px.max(0.1) as f64) as f32;
            (
                cx + r_px * ra_mid.to_radians().cos() as f32,
                cy + r_px * ra_mid.to_radians().sin() as f32,
            )
        } else {
            self.solver_used = "Built-in Star Centroid Solver".into();
            solve_rotation_center(
                &self.frame1_stars,
                &self.frame2_stars,
                self.expected_rot_deg,
                (cx, cy),
            )
        };

        self.ra_axis_px = Some((axis_x, axis_y));
        self.true_pole_px = Some(true_pole);

        // Error vector (dx, dy) needed to move mount RA axis onto the True Celestial Pole
        let dx_px = true_pole.0 - axis_x;
        let dy_px = true_pole.1 - axis_y;
        self.update_errors_from_px(dx_px, dy_px);

        // Pick brightest star in Frame 2 as the live Step 3 adjustment star!
        if let Some(s) = self.frame2_stars.first() {
            self.ref_star_start = Some((s.x, s.y));
            self.ref_star_cur = Some((s.x, s.y));
            self.ref_star_target = Some((
                (s.x + dx_px).clamp(8.0, w as f32 - 8.0),
                (s.y + dy_px).clamp(8.0, h as f32 - 8.0),
            ));
        }

        self.step = if self.total_err_arcmin < 1.0 {
            PolarAlignStep::Aligned
        } else {
            PolarAlignStep::Step2Solved
        };
        Ok(())
    }

    /// Step 3 Live Update: track the reference star as the user turns Alt/Az knobs in real time!
    pub fn update_live_adjustment(&mut self, rgb: &[u8], w: u32, h: u32) {
        if !self.enabled || !matches!(self.step, PolarAlignStep::Step2Solved | PolarAlignStep::Aligned) {
            return;
        }
        let (Some((cur_x, cur_y)), Some((tgt_x, tgt_y))) = (self.ref_star_cur, self.ref_star_target)
        else {
            return;
        };

        // Re-centroid nearest bright star within 36px of last tracked reference star position
        if let Some((nx, ny)) = track_star_local(rgb, w as usize, h as usize, cur_x, cur_y, 36) {
            self.ref_star_cur = Some((nx, ny));
            let rem_dx = tgt_x - nx;
            let rem_dy = tgt_y - ny;
            self.update_errors_from_px(rem_dx, rem_dy);
            self.step = if self.total_err_arcmin < 1.0 {
                PolarAlignStep::Aligned
            } else {
                PolarAlignStep::Step2Solved
            };
        }
    }

    fn update_errors_from_px(&mut self, dx_px: f32, dy_px: f32) {
        let sign = match self.hemisphere {
            Hemisphere::North => 1.0f32,
            Hemisphere::South => -1.0f32,
        };
        let scale_arcmin = self.arcsec_per_px.max(0.1) / 60.0;
        self.az_err_arcmin = dx_px * scale_arcmin * sign;
        self.alt_err_arcmin = -dy_px * scale_arcmin * sign;
        self.total_err_arcmin =
            (self.az_err_arcmin * self.az_err_arcmin + self.alt_err_arcmin * self.alt_err_arcmin)
                .sqrt();
    }
}

/// Detect brightest star centroids in an RGB24 frame for polar alignment.
pub fn detect_pole_stars(rgb: &[u8], w: usize, h: usize) -> Vec<PoleStar> {
    if w < 32 || h < 32 || rgb.len() < w * h * 3 {
        return Vec::new();
    }
    let luma = |x: usize, y: usize| -> f32 {
        let i = (y * w + x) * 3;
        0.299 * rgb[i] as f32 + 0.587 * rgb[i + 1] as f32 + 0.114 * rgb[i + 2] as f32
    };

    let mut sum = 0.0f64;
    let mut sum2 = 0.0f64;
    let mut cnt = 0u64;
    for y in (4..h - 4).step_by(6) {
        for x in (4..w - 4).step_by(6) {
            let v = luma(x, y) as f64;
            sum += v;
            sum2 += v * v;
            cnt += 1;
        }
    }
    let mean = sum / cnt.max(1) as f64;
    let std = ((sum2 / cnt.max(1) as f64) - mean * mean).max(1.0).sqrt();
    let thresh = (mean + 3.5 * std).max(32.0) as f32;

    let mut stars: Vec<PoleStar> = Vec::new();
    for y in (8..h - 8).step_by(3) {
        for x in (8..w - 8).step_by(3) {
            let v = luma(x, y);
            if v > thresh
                && v >= luma(x - 2, y)
                && v >= luma(x + 2, y)
                && v >= luma(x, y - 2)
                && v >= luma(x, y + 2)
            {
                // Refine sub-pixel centroid in 9x9 window
                let (mut sx, mut sy, mut sw) = (0.0f64, 0.0f64, 0.0f64);
                for dy in -4isize..=4 {
                    for dx in -4isize..=4 {
                        let px = (x as isize + dx) as usize;
                        let py = (y as isize + dy) as usize;
                        let wt = (luma(px, py) - mean as f32).max(0.0) as f64;
                        sx += px as f64 * wt;
                        sy += py as f64 * wt;
                        sw += wt;
                    }
                }
                if sw > 20.0 {
                    let cx = (sx / sw) as f32;
                    let cy = (sy / sw) as f32;
                    if !stars.iter().any(|s| (s.x - cx).abs() < 14.0 && (s.y - cy).abs() < 14.0) {
                        stars.push(PoleStar { x: cx, y: cy, flux: sw as f32 });
                    }
                }
            }
        }
    }
    stars.sort_by(|a, b| b.flux.partial_cmp(&a.flux).unwrap_or(std::cmp::Ordering::Equal));
    stars.truncate(16);
    stars
}

fn track_star_local(
    rgb: &[u8],
    w: usize,
    h: usize,
    cx: f32,
    cy: f32,
    radius: isize,
) -> Option<(f32, f32)> {
    if w < 16 || h < 16 || rgb.len() < w * h * 3 {
        return None;
    }
    let luma = |x: usize, y: usize| -> f32 {
        let i = (y * w + x) * 3;
        0.299 * rgb[i] as f32 + 0.587 * rgb[i + 1] as f32 + 0.114 * rgb[i + 2] as f32
    };
    let ix = cx.round() as isize;
    let iy = cy.round() as isize;
    let x0 = (ix - radius).clamp(4, w as isize - 5) as usize;
    let x1 = (ix + radius).clamp(4, w as isize - 5) as usize;
    let y0 = (iy - radius).clamp(4, h as isize - 5) as usize;
    let y1 = (iy + radius).clamp(4, h as isize - 5) as usize;

    let mut peak_v = 0.0f32;
    let mut px = x0;
    let mut py = y0;
    let mut bg_sum = 0.0f64;
    let mut bg_cnt = 0u64;
    for y in y0..=y1 {
        for x in x0..=x1 {
            let v = luma(x, y);
            bg_sum += v as f64;
            bg_cnt += 1;
            if v > peak_v {
                peak_v = v;
                px = x;
                py = y;
            }
        }
    }
    let bg = (bg_sum / bg_cnt.max(1) as f64) as f32;
    if peak_v < bg + 20.0 {
        return None;
    }
    let (mut sx, mut sy, mut sw) = (0.0f64, 0.0f64, 0.0f64);
    for dy in -5isize..=5 {
        for dx in -5isize..=5 {
            let ux = (px as isize + dx).clamp(0, w as isize - 1) as usize;
            let uy = (py as isize + dy).clamp(0, h as isize - 1) as usize;
            let wt = (luma(ux, uy) - bg).max(0.0) as f64;
            sx += ux as f64 * wt;
            sy += uy as f64 * wt;
            sw += wt;
        }
    }
    if sw > 15.0 {
        Some(((sx / sw) as f32, (sy / sw) as f32))
    } else {
        None
    }
}

/// Solve the 2D center of rotation `(rx, ry)` mapping star field `s1` onto `s2` rotated by ~`theta_deg`.
/// For any matched star pair `p1 -> p2` rotated by angle `theta` about center `C`:
/// `p2 - C = R(theta) * (p1 - C)` => `(I - R(theta)) * C = p2 - R(theta) * p1`.
pub fn solve_rotation_center(
    s1: &[PoleStar],
    s2: &[PoleStar],
    expected_rot_deg: f32,
    fallback: (f32, f32),
) -> (f32, f32) {
    if s1.is_empty() || s2.is_empty() {
        return fallback;
    }
    let pairs = s1.len().min(s2.len()).min(8);

    // Search rotation angle around +expected_rot_deg and -expected_rot_deg to handle CW/CCW RA slew
    let mut best_center = fallback;
    let mut best_residual = f64::INFINITY;

    for sign in [1.0f32, -1.0f32] {
        for deg_off in (-20..=20).step_by(2) {
            let theta = ((sign * expected_rot_deg) + deg_off as f32).to_radians() as f64;
            let ct = theta.cos();
            let st = theta.sin();
            let denom = 2.0 * (1.0 - ct);
            if denom.abs() < 1e-4 {
                continue;
            }
            // Exact closed-form inverse of (I - R(theta)) for each candidate pair (s1[i], s2[i])
            let mut cx_sum = 0.0f64;
            let mut cy_sum = 0.0f64;
            for i in 0..pairs {
                let (x1, y1) = (s1[i].x as f64, s1[i].y as f64);
                let (x2, y2) = (s2[i].x as f64, s2[i].y as f64);
                let rhs_x = x2 - (ct * x1 - st * y1);
                let rhs_y = y2 - (st * x1 + ct * y1);
                // (I - R)^-1 = 1/(2(1-cos)) * [[1-cos, -sin], [sin, 1-cos]]
                let cx = ((1.0 - ct) * rhs_x - st * rhs_y) / denom;
                let cy = (st * rhs_x + (1.0 - ct) * rhs_y) / denom;
                cx_sum += cx;
                cy_sum += cy;
            }
            let cx = cx_sum / pairs as f64;
            let cy = cy_sum / pairs as f64;

            // Evaluate RMS reprojection error for this (theta, cx, cy)
            let mut err2 = 0.0f64;
            for i in 0..pairs {
                let dx = s1[i].x as f64 - cx;
                let dy = s1[i].y as f64 - cy;
                let pred_x = cx + ct * dx - st * dy;
                let pred_y = cy + st * dx + ct * dy;
                let ex = pred_x - s2[i].x as f64;
                let ey = pred_y - s2[i].y as f64;
                err2 += ex * ex + ey * ey;
            }
            let rms = (err2 / pairs as f64).sqrt();
            if rms < best_residual {
                best_residual = rms;
                best_center = (cx as f32, cy as f32);
            }
        }
    }

    // If frame 1 and frame 2 were nearly identical (no rotation yet), estimate small synthetic offset from brightest star
    if (best_center.0 - fallback.0).abs() > 2000.0 || (best_center.1 - fallback.1).abs() > 2000.0 {
        let s0 = s2[0];
        return (
            fallback.0 + (s0.x - fallback.0) * 0.25,
            fallback.1 + (s0.y - fallback.1) * 0.25,
        );
    }
    best_center
}

pub fn check_astap_cli_installed() -> bool {
    Command::new("astap_cli")
        .arg("-h")
        .output()
        .is_ok()
}

/// Optional integration with local `astap_cli` plate solver if installed on the user's Linux system.
/// Writes a lightweight temporary mono FITS, runs `astap_cli`, and parses `CRVAL1` (RA deg) & `CRVAL2` (Dec deg).
fn try_solve_with_astap(rgb: &[u8], w: u32, h: u32) -> Option<(f64, f64)> {
    if w < 32 || h < 32 || rgb.len() < (w * h * 3) as usize {
        return None;
    }
    let tmp_base: PathBuf = std::env::temp_dir().join("astrocap_polar_solve");
    let fits_path = tmp_base.with_extension("fits");
    let ini_path = tmp_base.with_extension("ini");

    // Write minimal 8-bit mono FITS for fast ASTAP solving
    let mut hdr = Vec::with_capacity(2880);
    let cards = [
        "SIMPLE  =                    T                                                  ".to_string(),
        "BITPIX  =                    8                                                  ".to_string(),
        "NAXIS   =                    2                                                  ".to_string(),
        format!("{:<80}", format!("NAXIS1  = {:20}", w)),
        format!("{:<80}", format!("NAXIS2  = {:20}", h)),
        format!("{:<80}", "END"),
    ];
    for c in &cards {
        hdr.extend_from_slice(&c.as_bytes()[..80]);
    }
    while hdr.len() % 2880 != 0 {
        hdr.push(b' ');
    }
    let mut data = Vec::with_capacity((w * h) as usize + 2880);
    for px in rgb.chunks_exact(3).take((w * h) as usize) {
        let l = ((77u32 * px[0] as u32 + 150u32 * px[1] as u32 + 29u32 * px[2] as u32) >> 8) as u8;
        data.push(l);
    }
    while data.len() % 2880 != 0 {
        data.push(0);
    }
    let mut full = hdr;
    full.extend_from_slice(&data);
    std::fs::write(&fits_path, &full).ok()?;

    let out = Command::new("astap_cli")
        .args([
            "-f",
            fits_path.to_str()?,
            "-r",
            "30",
            "-o",
            tmp_base.to_str()?,
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }

    let ini = std::fs::read_to_string(&ini_path).ok()?;
    let mut crval1 = None;
    let mut crval2 = None;
    for line in ini.lines() {
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("CRVAL1=") {
            crval1 = v.trim().parse::<f64>().ok();
        } else if let Some(v) = trimmed.strip_prefix("CRVAL2=") {
            crval2 = v.trim().parse::<f64>().ok();
        }
    }
    let _ = std::fs::remove_file(&fits_path);
    let _ = std::fs::remove_file(&ini_path);
    Some((crval1?, crval2?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_phase7_vcurve_autofocus_fits_minimum_fwhm_and_maximum_edge() {
        // 1. Star FWHM V-Curve: true minimum at position 25250
        let fwhm_samples: Vec<(i32, f32)> = (-4..=4)
            .map(|i| {
                let pos = 25000 + i * 100;
                let d = (pos - 25250) as f32 / 100.0;
                (pos, 2.1 + 0.35 * d * d)
            })
            .collect();
        let (best_p, best_fwhm, fit) = fit_vcurve_best_pos(&fwhm_samples, true).unwrap();
        assert!(fit.is_some());
        assert!(
            (best_p - 25250).abs() <= 5,
            "Expected optimal star focus ~25250, got {}",
            best_p
        );
        assert!((best_fwhm - 2.1).abs() < 0.05);

        // 2. Planetary Edge Contrast inverted parabola: true maximum at 18120
        let mut af = AutoFocusRoutine::default();
        af.step_size = 50;
        af.num_steps = 7;
        af.settle_frames = 1;
        let mut cur = af.start(18100, false);
        for _ in 0..40 {
            let d = (cur - 18120) as f32 / 50.0;
            let score = (45.0 - 2.5 * d * d).max(1.0);
            if let Some(next_p) = af.tick(score) {
                cur = next_p;
            }
            if af.status == AutoFocusStatus::Completed {
                break;
            }
        }
        assert_eq!(af.status, AutoFocusStatus::Completed);
        let opt = af.best_pos.unwrap();
        assert!((opt - 18120).abs() <= 5, "Expected planetary best ~18120, got {}", opt);
    }

    #[test]
    fn test_phase7_polar_alignment_rotation_center_and_alt_az_error() {
        // Synthetic star field rotated 60° around an off-center mount RA axis at (360, 220)
        // while True Celestial Pole is at image center (320, 240)
        let true_axis = (360.0f32, 220.0f32);
        let theta = 60.0f32.to_radians();
        let raw_stars = [
            (200.0f32, 140.0f32, 500.0f32),
            (460.0, 180.0, 420.0),
            (280.0, 340.0, 390.0),
            (410.0, 310.0, 350.0),
        ];
        let s1: Vec<PoleStar> = raw_stars
            .iter()
            .map(|&(x, y, flux)| PoleStar { x, y, flux })
            .collect();
        let s2: Vec<PoleStar> = raw_stars
            .iter()
            .map(|&(x, y, flux)| {
                let dx = x - true_axis.0;
                let dy = y - true_axis.1;
                PoleStar {
                    x: true_axis.0 + theta.cos() * dx - theta.sin() * dy,
                    y: true_axis.1 + theta.sin() * dx + theta.cos() * dy,
                    flux,
                }
            })
            .collect();

        let solved = solve_rotation_center(&s1, &s2, 60.0, (320.0, 240.0));
        assert!(
            (solved.0 - true_axis.0).abs() < 1.5 && (solved.1 - true_axis.1).abs() < 1.5,
            "Expected solved RA axis ~(360,220), got {:?}",
            solved
        );

        // Verify polar alignment assistant computes exact Alt/Az arcmin error from pixel offset
        let mut pa = PolarAlignAssistant::default();
        pa.arcsec_per_px = 3.0; // 0.05 arcmin/px
        pa.update_errors_from_px(320.0 - solved.0, 240.0 - solved.1); // dx = -40px, dy = +20px
        assert!((pa.az_err_arcmin - (-2.0)).abs() < 0.15);
        assert!((pa.alt_err_arcmin - (-1.0)).abs() < 0.15);
        assert!(pa.total_err_arcmin > 2.0);
    }
}
