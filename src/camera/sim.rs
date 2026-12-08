use crate::types::{
    BayerPattern, CameraControls, CameraInfo, ColorSpace, ConnectionType, HardwareCapabilities,
    RawFrame,
};
use chrono::Utc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimTarget {
    Jupiter,
    Saturn,
    Moon,
    Sun,
    StarfieldBahtinov,
}

impl SimTarget {
    pub fn from_camera_id(id: &str) -> Self {
        match id {
            "sim:saturn" => Self::Saturn,
            "sim:moon" => Self::Moon,
            "sim:sun" => Self::Sun,
            "sim:stars" => Self::StarfieldBahtinov,
            _ => Self::Jupiter,
        }
    }
}

pub fn simulator_cameras() -> Vec<CameraInfo> {
    vec![
        CameraInfo {
            id: "sim:jupiter".into(),
            name: "Sim: Jupiter & Moons (IMX585)".into(),
            sensor_info: "1280x960 • 2.9µm • RGGB 12-bit".into(),
            max_width: 1280,
            max_height: 960,
            pixel_size_um: 2.9,
            is_color: true,
            native_bayer: BayerPattern::Rggb,
            max_bit_depth: 16,
            connection: ConnectionType::Simulator,
            device_path: None,
            capabilities: HardwareCapabilities::default(),
            sensor_name: Some("IMX585".into()),
            recommended_gain: Some(120.0),
            recommended_offset: Some(10.0),
        },
        CameraInfo {
            id: "sim:saturn".into(),
            name: "Sim: Saturn & Rings (IMX678)".into(),
            sensor_info: "1280x960 • 2.0µm • RGGB 12-bit".into(),
            max_width: 1280,
            max_height: 960,
            pixel_size_um: 2.0,
            is_color: true,
            native_bayer: BayerPattern::Rggb,
            max_bit_depth: 16,
            connection: ConnectionType::Simulator,
            device_path: None,
            capabilities: HardwareCapabilities::default(),
            sensor_name: Some("IMX678".into()),
            recommended_gain: Some(150.0),
            recommended_offset: Some(10.0),
        },
        CameraInfo {
            id: "sim:moon".into(),
            name: "Sim: Lunar Craters (IMX178M)".into(),
            sensor_info: "1280x960 • 2.4µm • Mono 14-bit".into(),
            max_width: 1280,
            max_height: 960,
            pixel_size_um: 2.4,
            is_color: false,
            native_bayer: BayerPattern::Off,
            max_bit_depth: 16,
            connection: ConnectionType::Simulator,
            device_path: None,
            capabilities: HardwareCapabilities::default(),
            sensor_name: Some("IMX178M".into()),
            recommended_gain: Some(20.0),
            recommended_offset: Some(0.0),
        },
        CameraInfo {
            id: "sim:sun".into(),
            name: "Sim: Solar H-Alpha & Sunspots".into(),
            sensor_info: "1280x960 • 2.9µm • RGGB 12-bit".into(),
            max_width: 1280,
            max_height: 960,
            pixel_size_um: 2.9,
            is_color: true,
            native_bayer: BayerPattern::Rggb,
            max_bit_depth: 16,
            connection: ConnectionType::Simulator,
            device_path: None,
            capabilities: HardwareCapabilities::default(),
            sensor_name: Some("IMX585".into()),
            recommended_gain: Some(10.0),
            recommended_offset: Some(0.0),
        },
        CameraInfo {
            id: "sim:stars".into(),
            name: "Sim: Starfield & Bahtinov Focus".into(),
            sensor_info: "1280x960 • 3.76µm • RGGB 16-bit".into(),
            max_width: 1280,
            max_height: 960,
            pixel_size_um: 3.76,
            is_color: true,
            native_bayer: BayerPattern::Rggb,
            max_bit_depth: 16,
            connection: ConnectionType::Simulator,
            device_path: None,
            capabilities: HardwareCapabilities::default(),
            sensor_name: Some("IMX533".into()),
            recommended_gain: Some(100.0),
            recommended_offset: Some(30.0),
        },
    ]
}

pub struct SimGenerator {
    target: SimTarget,
    seq: u64,
    rng: u64,
    t_sec: f32,
}

impl SimGenerator {
    pub fn new(camera_id: &str) -> Self {
        Self {
            target: SimTarget::from_camera_id(camera_id),
            seq: 0,
            rng: 0x9E37_79B9_7F4A_7C15,
            t_sec: 0.0,
        }
    }

    #[inline]
    fn next_rand(&mut self) -> f32 {
        // Fast xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        ((x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32) / 16_777_216.0
    }

    /// Generate a realistic astronomical frame with seeing turbulence, mount drift,
    /// focus defocus (controlled by focuser), hot pixels, vignetting, and exact pixel format.
    pub fn generate_frame(
        &mut self,
        controls: &CameraControls,
        sensor_w: u32,
        sensor_h: u32,
        defocus_px: f32,
        bahtinov_mask_sim: bool,
    ) -> RawFrame {
        self.seq += 1;
        self.t_sec += 0.033;

        let bin = controls.binning.clamp(1, 4);
        let roi = controls.roi.clamped(sensor_w, sensor_h);
        let w = (roi.width / bin).max(64) & !1;
        let h = (roi.height / bin).max(64) & !1;

        // Exposure + Gain photometric multiplier calibrated so default 15ms / gain 60 hits ~65% histogram!
        let exp_factor = ((controls.exposure_us as f32) / 15_000.0).clamp(0.05, 8.0).powf(0.65);
        let gain_factor = 10f32.powf((controls.gain - 60.0) / 180.0).clamp(0.25, 5.0);
        let flux_scale = exp_factor * gain_factor;

        // Subtle realistic mount drift + atmospheric seeing jitter
        let drift_x = (self.t_sec * 0.22).sin() * 28.0 + (self.t_sec * 3.7).sin() * 1.1;
        let drift_y = (self.t_sec * 0.16).cos() * 18.0 + (self.t_sec * 4.3).cos() * 1.0;

        // Sensor-space center of target
        let target_cx = sensor_w as f32 * 0.5 + drift_x;
        let target_cy = sensor_h as f32 * 0.5 + drift_y;

        // Render scene into RGB float buffer
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        let blur_sigma = defocus_px.abs().min(10.0);
        let sharpness_k = 1.0 / (1.0 + blur_sigma * 0.35);
        let read_noise = 1.8 + controls.gain * 0.035;

        match self.target {
            SimTarget::Jupiter => {
                self.render_jupiter(&mut rgb, w, h, roi, bin, target_cx, target_cy, flux_scale, sharpness_k, read_noise);
            }
            SimTarget::Saturn => {
                self.render_saturn(&mut rgb, w, h, roi, bin, target_cx, target_cy, flux_scale, sharpness_k, read_noise);
            }
            SimTarget::Moon => {
                self.render_moon(&mut rgb, w, h, roi, bin, target_cx, target_cy, flux_scale, sharpness_k, read_noise);
            }
            SimTarget::Sun => {
                self.render_sun(&mut rgb, w, h, roi, bin, target_cx, target_cy, flux_scale, sharpness_k, read_noise);
            }
            SimTarget::StarfieldBahtinov => {
                self.render_stars(&mut rgb, w, h, roi, bin, drift_x * 0.2, drift_y * 0.2, flux_scale, defocus_px, bahtinov_mask_sim, read_noise);
            }
        }

        // Apply subtle focus defocus box-blur if focuser is moved away from best focus
        if blur_sigma > 0.45 && self.target != SimTarget::StarfieldBahtinov {
            let rad = (blur_sigma.round() as usize).clamp(1, 5);
            box_blur_rgb(&mut rgb, w as usize, h as usize, rad);
        }

        // Encode into the selected ColorSpace (genuine Bayer mosaic for RAW8/RAW16!)
        let native_bayer = if self.target == SimTarget::Moon {
            BayerPattern::Off
        } else {
            BayerPattern::Rggb
        };
        let enc_bayer = match controls.bayer_mode {
            BayerPattern::Auto | BayerPattern::Off => BayerPattern::Rggb,
            other => other,
        };

        let data = encode_color_space(&rgb, w as usize, h as usize, controls.color_space, enc_bayer);

        RawFrame {
            width: w,
            height: h,
            color_space: controls.color_space,
            native_bayer,
            timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
            data,
            exposure_us: controls.exposure_us,
            gain: controls.gain,
            sensor_temp_c: None,
            seq_num: self.seq,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_jupiter(
        &mut self,
        rgb: &mut [u8],
        w: u32,
        h: u32,
        roi: crate::types::RoiRect,
        bin: u32,
        cx: f32,
        cy: f32,
        flux: f32,
        sharp_k: f32,
        noise: f32,
    ) {
        let rx = 148.0f32;
        let ry = 138.0f32; // Jupiter oblateness ~0.065
        let rot = self.t_sec * 0.08;
        let seeing_phase = self.t_sec * 5.2;

        // Galilean moons Io & Europa
        let io_x = cx - 235.0;
        let io_y = cy + 16.0;
        let eur_x = cx + 260.0;
        let eur_y = cy - 18.0;
        let shadow_x = cx - 42.0 + (self.t_sec * 1.4).sin() * 6.0;
        let shadow_y = cy + 18.0;

        let wu = w as usize;
        let hu = h as usize;
        let bf = bin as f32;

        for y in 0..hu {
            let sy = roi.y as f32 + y as f32 * bf;
            let dy_n = (sy - cy) / ry;
            let dy2 = dy_n * dy_n;
            // Atmospheric ripple along rows
            let ripple = (sy * 0.045 + seeing_phase).sin() * 0.012;

            for x in 0..wu {
                let sx = roi.x as f32 + x as f32 * bf;
                let dx_n = (sx - cx) / rx;
                let r2 = dx_n * dx_n + dy2;

                // Sky dark current pedestal + subtle optical vignetting
                let vx = (x as f32 / wu as f32) - 0.5;
                let vy = (y as f32 / hu as f32) - 0.5;
                let vig = (1.0 - 0.18 * (vx * vx + vy * vy)).max(0.75);
                let n = (self.next_rand() - 0.5) * noise;

                let mut pr = 4.0 + n;
                let mut pg = 4.5 + n;
                let mut pb = 6.0 + n;

                if r2 < 1.04 {
                    // Limb darkening + antialiased edge
                    let edge = ((1.02 - r2) * 18.0).clamp(0.0, 1.0);
                    let mu = (1.0 - r2.min(0.999)).sqrt();
                    let limb = 0.28 + 0.72 * mu.powf(0.55);

                    // Cloud bands (EZ, NEB, SEB, NTB, STB, polar hoods)
                    let lat = dy_n + ripple;
                    let lon = dx_n / mu.max(0.22) + rot;
                    let turb = ((lon * 6.0 + (lat * 18.0).sin() * 0.7).sin() * 0.06
                        + (lon * 13.0 - lat * 12.0).cos() * 0.03)
                        * sharp_k;

                    let neb = (-((lat + 0.22) / 0.11).powi(2)).exp();
                    let seb = (-((lat - 0.24) / 0.13).powi(2)).exp();
                    let ntb = (-((lat + 0.50) / 0.07).powi(2)).exp();
                    let stb = (-((lat - 0.52) / 0.06).powi(2)).exp();
                    let polar = (lat.abs() - 0.68).clamp(0.0, 0.35) * 1.4;

                    // Great Red Spot (SEB south)
                    let grs_dx = (dx_n - 0.22) / 0.21;
                    let grs_dy = (dy_n - 0.29) / 0.125;
                    let grs_r2 = grs_dx * grs_dx + grs_dy * grs_dy;
                    let grs = (-grs_r2 * 1.8).exp();

                    let mut cr = 212.0 + turb * 160.0;
                    let mut cg = 194.0 + turb * 130.0;
                    let mut cb = 162.0 + turb * 90.0;

                    // Darken reddish-brown belts
                    let belt = (neb * 0.95 + seb * 0.85 + ntb * 0.55 + stb * 0.45).min(1.1);
                    cr -= belt * 48.0;
                    cg -= belt * 82.0;
                    cb -= belt * 92.0;

                    // Apply GRS ochre-terracotta swirl
                    cr = cr * (1.0 - grs * 0.75) + 215.0 * (grs * 0.75);
                    cg = cg * (1.0 - grs * 0.75) + 98.0 * (grs * 0.75);
                    cb = cb * (1.0 - grs * 0.75) + 64.0 * (grs * 0.75);

                    // Polar blue-grey hood
                    cr -= polar * 65.0;
                    cg -= polar * 52.0;
                    cb -= polar * 30.0;

                    // Io shadow transit dark dot
                    let sd2 = (sx - shadow_x).powi(2) + (sy - shadow_y).powi(2);
                    let shadow = 1.0 - 0.88 * (-sd2 / 52.0).exp();

                    let k = edge * limb * shadow * flux * 0.82;
                    pr += cr * k;
                    pg += cg * k;
                    pb += cb * k;
                } else {
                    // Galilean Moons
                    let d_io = (sx - io_x).powi(2) + (sy - io_y).powi(2);
                    if d_io < 120.0 {
                        let m = (-d_io / (22.0 + (1.0 - sharp_k) * 35.0)).exp() * flux;
                        pr += 210.0 * m;
                        pg += 192.0 * m;
                        pb += 125.0 * m;
                    }
                    let d_eur = (sx - eur_x).powi(2) + (sy - eur_y).powi(2);
                    if d_eur < 100.0 {
                        let m = (-d_eur / (18.0 + (1.0 - sharp_k) * 30.0)).exp() * flux;
                        pr += 195.0 * m;
                        pg += 190.0 * m;
                        pb += 182.0 * m;
                    }
                }

                // Deterministic fixed hot pixels (demonstrates Live Dark Frame removal!)
                let hash = ((x as u32).wrapping_mul(73856093) ^ (y as u32).wrapping_mul(19349663)) & 0x1FFF;
                if hash == 42 {
                    pr += 110.0;
                    pg += 30.0;
                } else if hash == 777 {
                    pg += 95.0;
                    pb += 80.0;
                }

                let idx = (y * wu + x) * 3;
                rgb[idx] = (pr * vig).clamp(0.0, 255.0) as u8;
                rgb[idx + 1] = (pg * vig).clamp(0.0, 255.0) as u8;
                rgb[idx + 2] = (pb * vig).clamp(0.0, 255.0) as u8;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_saturn(
        &mut self,
        rgb: &mut [u8],
        w: u32,
        h: u32,
        roi: crate::types::RoiRect,
        bin: u32,
        cx: f32,
        cy: f32,
        flux: f32,
        _sharp_k: f32,
        noise: f32,
    ) {
        let tilt = 0.32f32; // ring tilt angle
        let cos_t = tilt.cos();
        let sin_t = tilt.sin();
        let wu = w as usize;
        let hu = h as usize;
        let bf = bin as f32;

        for y in 0..hu {
            let sy = roi.y as f32 + y as f32 * bf - cy;
            for x in 0..wu {
                let sx = roi.x as f32 + x as f32 * bf - cx;
                let rx = sx * cos_t + sy * sin_t;
                let ry = -sx * sin_t + sy * cos_t;

                let n = (self.next_rand() - 0.5) * noise;
                let mut pr = 4.0 + n;
                let mut pg = 4.5 + n;
                let mut pb = 5.5 + n;

                // Ring plane ellipse
                let ring_r = ((rx / 215.0).powi(2) + (ry / 62.0).powi(2)).sqrt();
                let in_ring = ring_r > 0.52 && ring_r < 1.02;
                let cassini = (ring_r - 0.82).abs() < 0.032;

                // Planet globe
                let gr2 = (rx / 88.0).powi(2) + (ry / 79.0).powi(2);
                let in_globe = gr2 < 1.0;

                // Draw back rings, globe, then front rings
                if in_ring && (!in_globe || ry > 0.0) {
                    let bright = if cassini {
                        0.12
                    } else if ring_r > 0.85 {
                        0.72
                    } else if ring_r > 0.62 {
                        0.96
                    } else {
                        0.38
                    };
                    let k = bright * flux * 0.85;
                    pr = 216.0 * k;
                    pg = 198.0 * k;
                    pb = 158.0 * k;
                } else if in_globe {
                    let mu = (1.0 - gr2).sqrt();
                    let limb = 0.30 + 0.70 * mu.powf(0.55);
                    let band = (ry / 79.0 * 9.0).sin() * 14.0;
                    let k = limb * flux * 0.82;
                    pr = (218.0 + band) * k;
                    pg = (196.0 + band * 0.8) * k;
                    pb = (142.0 + band * 0.4) * k;
                }

                let idx = (y * wu + x) * 3;
                rgb[idx] = pr.clamp(0.0, 255.0) as u8;
                rgb[idx + 1] = pg.clamp(0.0, 255.0) as u8;
                rgb[idx + 2] = pb.clamp(0.0, 255.0) as u8;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_moon(
        &mut self,
        rgb: &mut [u8],
        w: u32,
        h: u32,
        roi: crate::types::RoiRect,
        bin: u32,
        cx: f32,
        cy: f32,
        flux: f32,
        sharp_k: f32,
        noise: f32,
    ) {
        // High-contrast lunar crater field near terminator — ideal for Edge-Contrast Focus
        let craters: [(f32, f32, f32); 9] = [
            (-180.0, -90.0, 74.0),
            (60.0, -140.0, 56.0),
            (170.0, 40.0, 92.0),
            (-90.0, 120.0, 64.0),
            (10.0, 20.0, 42.0),
            (-240.0, 70.0, 38.0),
            (230.0, -110.0, 46.0),
            (-25.0, -180.0, 32.0),
            (110.0, 175.0, 50.0),
        ];
        let wu = w as usize;
        let hu = h as usize;
        let bf = bin as f32;

        for y in 0..hu {
            let sy = roi.y as f32 + y as f32 * bf - cy;
            for x in 0..wu {
                let sx = roi.x as f32 + x as f32 * bf - cx;
                // Terminator illumination from right-to-left
                let term = ((sx + 360.0) / 480.0).clamp(0.04, 1.0);
                // Regolith micro-relief
                let tex = ((sx * 0.05).sin() * (sy * 0.05).cos() * 14.0
                    + (sx * 0.17 + sy * 0.13).sin() * 9.0 * sharp_k)
                    * term;
                let mut val = 118.0 * term + tex;

                for &(crx, cry, rad) in &craters {
                    let dx = sx - crx;
                    let dy = sy - cry;
                    let d = (dx * dx + dy * dy).sqrt();
                    if d < rad * 1.25 {
                        let rn = d / rad;
                        if (rn - 1.0).abs() < 0.16 {
                            // Sunlit rim vs shadowed rim
                            let side = dx / d.max(1.0);
                            val += side * 78.0 * sharp_k * term;
                        } else if rn < 0.84 {
                            // Crater floor + central peak
                            val -= 28.0 * term;
                            if rn < 0.16 {
                                val += 46.0 * sharp_k * term;
                            }
                        }
                    }
                }

                let n = (self.next_rand() - 0.5) * noise;
                let v = (val * flux * 0.85 + n).clamp(0.0, 255.0) as u8;
                let idx = (y * wu + x) * 3;
                rgb[idx] = v;
                rgb[idx + 1] = v;
                rgb[idx + 2] = (v as f32 * 0.96) as u8;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sun(
        &mut self,
        rgb: &mut [u8],
        w: u32,
        h: u32,
        roi: crate::types::RoiRect,
        bin: u32,
        cx: f32,
        cy: f32,
        flux: f32,
        sharp_k: f32,
        noise: f32,
    ) {
        let rad = 280.0f32;
        let spots = [(-65.0f32, -32.0f32, 22.0f32), (-30.0, -18.0, 12.0), (88.0, 54.0, 18.0)];
        let wu = w as usize;
        let hu = h as usize;
        let bf = bin as f32;

        for y in 0..hu {
            let sy = roi.y as f32 + y as f32 * bf - cy;
            for x in 0..wu {
                let sx = roi.x as f32 + x as f32 * bf - cx;
                let r2 = (sx * sx + sy * sy) / (rad * rad);
                let n = (self.next_rand() - 0.5) * noise;
                let mut pr = 4.0 + n;
                let mut pg = 2.0 + n;
                let mut pb = 1.0 + n;

                if r2 < 1.02 {
                    let edge = ((1.01 - r2) * 28.0).clamp(0.0, 1.0);
                    let mu = (1.0 - r2.min(0.999)).sqrt();
                    let limb = 0.35 + 0.65 * mu.powf(0.45);
                    let gran = ((sx * 0.14).sin() * (sy * 0.14).cos() * 14.0
                        + (sx * 0.31 - sy * 0.27).sin() * 8.0)
                        * sharp_k;

                    let mut spot_mul = 1.0f32;
                    for &(ax, ay, ar) in &spots {
                        let d = ((sx - ax).powi(2) + (sy - ay).powi(2)).sqrt();
                        if d < ar {
                            spot_mul *= if d < ar * 0.45 { 0.18 } else { 0.58 };
                        }
                    }

                    let k = edge * limb * spot_mul * flux * 0.85;
                    pr = (242.0 + gran) * k;
                    pg = (146.0 + gran * 0.7) * k;
                    pb = (36.0 + gran * 0.2) * k;
                }

                let idx = (y * wu + x) * 3;
                rgb[idx] = pr.clamp(0.0, 255.0) as u8;
                rgb[idx + 1] = pg.clamp(0.0, 255.0) as u8;
                rgb[idx + 2] = pb.clamp(0.0, 255.0) as u8;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_stars(
        &mut self,
        rgb: &mut [u8],
        w: u32,
        h: u32,
        roi: crate::types::RoiRect,
        bin: u32,
        dx_drift: f32,
        dy_drift: f32,
        flux: f32,
        defocus_px: f32,
        bahtinov: bool,
        noise: f32,
    ) {
        // Multi-star field centered around a bright focus star (640, 480)
        let stars: [(f32, f32, f32, (f32, f32, f32)); 11] = [
            (640.0, 480.0, 245.0, (0.92, 0.96, 1.00)), // Primary bright focus star
            (460.0, 340.0, 210.0, (1.00, 0.86, 0.68)),
            (810.0, 390.0, 195.0, (0.85, 0.92, 1.00)),
            (530.0, 600.0, 185.0, (1.00, 0.95, 0.85)),
            (760.0, 580.0, 175.0, (1.00, 0.78, 0.58)),
            (380.0, 510.0, 165.0, (0.90, 0.94, 1.00)),
            (890.0, 490.0, 160.0, (1.00, 0.92, 0.75)),
            (610.0, 290.0, 155.0, (0.88, 0.93, 1.00)),
            (690.0, 660.0, 150.0, (1.00, 0.88, 0.72)),
            (510.0, 450.0, 140.0, (0.94, 0.97, 1.00)),
            (740.0, 440.0, 135.0, (1.00, 0.96, 0.86)),
        ];

        // Sigma increases directly with focuser defocus -> live FWHM response!
        let sigma = (1.6 + defocus_px.abs() * 0.95).clamp(1.2, 14.0);
        let inv_2sig2 = 1.0 / (2.0 * sigma * sigma);
        let wu = w as usize;
        let hu = h as usize;
        let bf = bin as f32;

        // Fill dark sky background
        for px in rgb.chunks_exact_mut(3) {
            let n = (self.next_rand() - 0.5) * noise;
            px[0] = (6.0 + n).clamp(0.0, 255.0) as u8;
            px[1] = (7.0 + n).clamp(0.0, 255.0) as u8;
            px[2] = (10.0 + n).clamp(0.0, 255.0) as u8;
        }

        for (i, &(sx0, sy0, amp, col)) in stars.iter().enumerate() {
            let cx = (sx0 + dx_drift - roi.x as f32) / bf;
            let cy = (sy0 + dy_drift - roi.y as f32) / bf;
            let rad = (sigma * 4.2).ceil() as isize;
            let x0 = (cx as isize - rad).max(0) as usize;
            let x1 = (cx as isize + rad).min(wu as isize - 1).max(0) as usize;
            let y0 = (cy as isize - rad).max(0) as usize;
            let y1 = (cy as isize + rad).min(hu as isize - 1).max(0) as usize;

            for y in y0..=y1 {
                let dy = y as f32 - cy;
                for x in x0..=x1 {
                    let dx = x as f32 - cx;
                    let v = amp * flux * (-(dx * dx + dy * dy) * inv_2sig2).exp();
                    let idx = (y * wu + x) * 3;
                    rgb[idx] = (rgb[idx] as f32 + v * col.0).clamp(0.0, 255.0) as u8;
                    rgb[idx + 1] = (rgb[idx + 1] as f32 + v * col.1).clamp(0.0, 255.0) as u8;
                    rgb[idx + 2] = (rgb[idx + 2] as f32 + v * col.2).clamp(0.0, 255.0) as u8;
                }
            }

            // Realistic 3-spike Bahtinov diffraction pattern on primary star (center spike shifts with defocus!)
            if bahtinov && i == 0 {
                let spike_len = 84.0f32;
                let shift_y = (defocus_px * 1.8).clamp(-10.0, 10.0);
                let angles = [0.0f32, 20.0f32.to_radians(), -20.0f32.to_radians()];
                for (ai, &ang) in angles.iter().enumerate() {
                    let ca = ang.cos();
                    let sa = ang.sin();
                    let y_off = if ai == 0 { shift_y } else { 0.0 };
                    for t in (-spike_len as isize)..=(spike_len as isize) {
                        let tf = t as f32;
                        let px_f = cx + tf * ca;
                        let py_f = cy + y_off + tf * sa;
                        let env = (1.0 - (tf.abs() / spike_len)).powf(1.3) * 180.0 * flux;
                        for oy in -1isize..=1 {
                            let ix = px_f.round() as isize;
                            let iy = py_f.round() as isize + oy;
                            if ix >= 0 && ix < wu as isize && iy >= 0 && iy < hu as isize {
                                let wgt = if oy == 0 { 1.0 } else { 0.35 };
                                let idx = (iy as usize * wu + ix as usize) * 3;
                                rgb[idx] = (rgb[idx] as f32 + env * wgt).clamp(0.0, 255.0) as u8;
                                rgb[idx + 1] = (rgb[idx + 1] as f32 + env * wgt).clamp(0.0, 255.0) as u8;
                                rgb[idx + 2] = (rgb[idx + 2] as f32 + env * wgt).clamp(0.0, 255.0) as u8;
                            }
                        }
                    }
                }
            }
        }
    }
}

fn box_blur_rgb(rgb: &mut [u8], w: usize, h: usize, radius: usize) {
    let mut tmp = vec![0u8; rgb.len()];
    let div = (radius * 2 + 1) as u32;
    // Horizontal pass
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            for k in 0..=(radius * 2) {
                let sx = (x + k).saturating_sub(radius).min(w - 1);
                let i = (row + sx) * 3;
                sr += rgb[i] as u32;
                sg += rgb[i + 1] as u32;
                sb += rgb[i + 2] as u32;
            }
            let o = (row + x) * 3;
            tmp[o] = (sr / div) as u8;
            tmp[o + 1] = (sg / div) as u8;
            tmp[o + 2] = (sb / div) as u8;
        }
    }
    // Vertical pass
    for y in 0..h {
        for x in 0..w {
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            for k in 0..=(radius * 2) {
                let sy = (y + k).saturating_sub(radius).min(h - 1);
                let i = (sy * w + x) * 3;
                sr += tmp[i] as u32;
                sg += tmp[i + 1] as u32;
                sb += tmp[i + 2] as u32;
            }
            let o = (y * w + x) * 3;
            rgb[o] = (sr / div) as u8;
            rgb[o + 1] = (sg / div) as u8;
            rgb[o + 2] = (sb / div) as u8;
        }
    }
}

fn encode_color_space(
    rgb: &[u8],
    w: usize,
    h: usize,
    cs: ColorSpace,
    bayer: BayerPattern,
) -> Vec<u8> {
    let (rx, ry) = match bayer {
        BayerPattern::Rggb | BayerPattern::Auto | BayerPattern::Off => (0usize, 0usize),
        BayerPattern::Grbg => (1, 0),
        BayerPattern::Gbrg => (0, 1),
        BayerPattern::Bggr => (1, 1),
    };

    match cs {
        ColorSpace::Rgb24 | ColorSpace::Mjpg => rgb.to_vec(),
        ColorSpace::Mono8 => {
            let mut out = vec![0u8; w * h];
            for i in 0..w * h {
                let o = i * 3;
                out[i] = ((77u32 * rgb[o] as u32 + 150u32 * rgb[o + 1] as u32 + 29u32 * rgb[o + 2] as u32) >> 8) as u8;
            }
            out
        }
        ColorSpace::Mono16 => {
            let mut out = vec![0u8; w * h * 2];
            for i in 0..w * h {
                let o = i * 3;
                let v8 = ((77u32 * rgb[o] as u32 + 150u32 * rgb[o + 1] as u32 + 29u32 * rgb[o + 2] as u32) >> 8) as u16;
                let v16 = (v8 << 8) | v8;
                out[i * 2..i * 2 + 2].copy_from_slice(&v16.to_le_bytes());
            }
            out
        }
        ColorSpace::Raw8 => {
            let mut out = vec![0u8; w * h];
            for y in 0..h {
                let is_r_row = (y & 1) == ry;
                for x in 0..w {
                    let is_r_col = (x & 1) == rx;
                    let o = (y * w + x) * 3;
                    out[y * w + x] = if is_r_row && is_r_col {
                        rgb[o]
                    } else if !is_r_row && !is_r_col {
                        rgb[o + 2]
                    } else {
                        rgb[o + 1]
                    };
                }
            }
            out
        }
        ColorSpace::Raw16 => {
            let mut out = vec![0u8; w * h * 2];
            for y in 0..h {
                let is_r_row = (y & 1) == ry;
                for x in 0..w {
                    let is_r_col = (x & 1) == rx;
                    let o = (y * w + x) * 3;
                    let v8 = if is_r_row && is_r_col {
                        rgb[o]
                    } else if !is_r_row && !is_r_col {
                        rgb[o + 2]
                    } else {
                        rgb[o + 1]
                    } as u16;
                    let v16 = (v8 << 8) | v8;
                    let di = (y * w + x) * 2;
                    out[di..di + 2].copy_from_slice(&v16.to_le_bytes());
                }
            }
            out
        }
        ColorSpace::Yuyv => {
            let mut out = vec![0u8; w * h * 2];
            for i in 0..(w * h / 2) {
                let o0 = i * 6;
                let (r0, g0, b0) = (rgb[o0] as f32, rgb[o0 + 1] as f32, rgb[o0 + 2] as f32);
                let (r1, g1, b1) = (rgb[o0 + 3] as f32, rgb[o0 + 4] as f32, rgb[o0 + 5] as f32);
                let y0 = (0.299 * r0 + 0.587 * g0 + 0.114 * b0).clamp(0.0, 255.0) as u8;
                let y1 = (0.299 * r1 + 0.587 * g1 + 0.114 * b1).clamp(0.0, 255.0) as u8;
                let rm = 0.5 * (r0 + r1);
                let gm = 0.5 * (g0 + g1);
                let bm = 0.5 * (b0 + b1);
                let u = (-0.1687 * rm - 0.3313 * gm + 0.5 * bm + 128.0).clamp(0.0, 255.0) as u8;
                let v = (0.5 * rm - 0.4187 * gm - 0.0813 * bm + 128.0).clamp(0.0, 255.0) as u8;
                out[i * 4] = y0;
                out[i * 4 + 1] = u;
                out[i * 4 + 2] = y1;
                out[i * 4 + 3] = v;
            }
            out
        }
    }
}
