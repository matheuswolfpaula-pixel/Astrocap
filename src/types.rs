use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorSpace {
    Raw8,
    Raw16,
    Rgb24,
    Yuyv,
    Mjpg,
    Mono8,
    Mono16,
}

impl ColorSpace {
    pub const ALL: [ColorSpace; 7] = [
        ColorSpace::Raw8,
        ColorSpace::Raw16,
        ColorSpace::Rgb24,
        ColorSpace::Yuyv,
        ColorSpace::Mjpg,
        ColorSpace::Mono8,
        ColorSpace::Mono16,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Raw8 => "RAW8",
            Self::Raw16 => "RAW16",
            Self::Rgb24 => "RGB24",
            Self::Yuyv => "YUYV",
            Self::Mjpg => "MJPG",
            Self::Mono8 => "MONO8",
            Self::Mono16 => "MONO16",
        }
    }

    pub fn bit_depth(self) -> u32 {
        match self {
            Self::Raw16 | Self::Mono16 => 16,
            _ => 8,
        }
    }

    pub fn is_raw_bayer(self) -> bool {
        matches!(self, Self::Raw8 | Self::Raw16)
    }

    pub fn is_mono(self) -> bool {
        matches!(self, Self::Mono8 | Self::Mono16)
    }

    pub fn bytes_per_pixel_approx(self) -> usize {
        match self {
            Self::Raw8 | Self::Mono8 => 1,
            Self::Raw16 | Self::Mono16 | Self::Yuyv => 2,
            Self::Rgb24 | Self::Mjpg => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BayerPattern {
    Auto,
    Rggb,
    Bggr,
    Grbg,
    Gbrg,
    Off,
}

impl BayerPattern {
    pub const ALL: [BayerPattern; 6] = [
        Self::Auto,
        Self::Rggb,
        Self::Bggr,
        Self::Grbg,
        Self::Gbrg,
        Self::Off,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Rggb => "RGGB",
            Self::Bggr => "BGGR",
            Self::Grbg => "GRBG",
            Self::Gbrg => "GBRG",
            Self::Off => "Off (Mono)",
        }
    }

    pub fn ser_color_id(self, native: BayerPattern) -> i32 {
        let resolved = match self {
            Self::Auto => native,
            other => other,
        };
        match resolved {
            Self::Rggb => 8,
            Self::Grbg => 9,
            Self::Gbrg => 10,
            Self::Bggr => 11,
            _ => 0,
        }
    }

    pub fn fits_str(self, native: BayerPattern) -> Option<&'static str> {
        let resolved = match self {
            Self::Auto => native,
            other => other,
        };
        match resolved {
            Self::Rggb => Some("RGGB"),
            Self::Bggr => Some("BGGR"),
            Self::Grbg => Some("GRBG"),
            Self::Gbrg => Some("GBRG"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoiRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl RoiRect {
    pub fn full(w: u32, h: u32) -> Self {
        Self { x: 0, y: 0, width: w, height: h }
    }

    /// Align ROI width to multiple of 8 and height/origin to multiple of 2
    /// (matching SharpCap.Cameras.ASI.dll GetUnbinnedWidthMultiple/HeightMultiple 0x004C00/0x004C7C).
    pub fn clamped(self, max_w: u32, max_h: u32) -> Self {
        let w = (self.width.clamp(64, max_w) & !7).max(64);
        let h = (self.height.clamp(64, max_h) & !1).max(64);
        let x = self.x.min(max_w.saturating_sub(w)) & !1;
        let y = self.y.min(max_h.saturating_sub(h)) & !1;
        Self { x, y, width: w, height: h }
    }

    pub fn centered(w: u32, h: u32, max_w: u32, max_h: u32) -> Self {
        let cw = (w.min(max_w) & !7).max(64);
        let ch = (h.min(max_h) & !1).max(64);
        let x = ((max_w - cw) / 2) & !1;
        let y = ((max_h - ch) / 2) & !1;
        Self { x, y, width: cw, height: ch }
    }
}

pub const ROI_PRESETS: [(&str, Option<(u32, u32)>); 6] = [
    ("Full", None),
    ("1280x960", Some((1280, 960))),
    ("800x600", Some((800, 600))),
    ("640x480", Some((640, 480))),
    ("480x480", Some((480, 480))),
    ("320x240", Some((320, 240))),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionType {
    V4L2,
    Dslr,
    Indi,
    SdkZwo,
    SdkSvbony,
    SdkQhy,
    SdkPlayerOne,
    SdkToupTek,
    Simulator,
}

impl ConnectionType {
    pub fn badge(self) -> &'static str {
        match self {
            Self::V4L2 => "V4L2",
            Self::Dslr => "DSLR",
            Self::Indi => "INDI",
            Self::SdkZwo
            | Self::SdkSvbony
            | Self::SdkQhy
            | Self::SdkPlayerOne
            | Self::SdkToupTek => "SDK",
            Self::Simulator => "SIM",
        }
    }

    pub fn is_simulator(self) -> bool {
        matches!(self, Self::Simulator)
    }

    pub fn is_native_sdk(self) -> bool {
        matches!(
            self,
            Self::SdkZwo
                | Self::SdkSvbony
                | Self::SdkQhy
                | Self::SdkPlayerOne
                | Self::SdkToupTek
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ControlRange {
    pub supported: bool,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub default: f32,
}

impl ControlRange {
    pub fn range(min: f32, max: f32, step: f32, default: f32) -> Self {
        Self { supported: true, min, max, step: step.max(0.001), default }
    }

    pub fn unsupported(min: f32, max: f32, step: f32, default: f32) -> Self {
        Self { supported: false, min, max, step, default }
    }
}

#[derive(Debug, Clone)]
pub struct HardwareCapabilities {
    pub exposure_ms: ControlRange,
    pub auto_exposure_supported: bool,
    pub gain: ControlRange,
    pub brightness: ControlRange,
    pub contrast: ControlRange,
    pub gamma: ControlRange,
    pub saturation: ControlRange,
    pub sharpness: ControlRange,
    pub wb_temp: ControlRange,
    pub auto_wb_supported: bool,
    pub supported_formats: Vec<ColorSpace>,
    pub supported_resolutions: Vec<(u32, u32)>,
}

impl Default for HardwareCapabilities {
    fn default() -> Self {
        Self {
            exposure_ms: ControlRange::range(0.001, 600_000.0, 1.0, 15.0),
            auto_exposure_supported: true,
            gain: ControlRange::range(0.0, 450.0, 5.0, 60.0),
            brightness: ControlRange::range(-50.0, 100.0, 2.0, 0.0),
            contrast: ControlRange::range(10.0, 100.0, 2.0, 50.0),
            gamma: ControlRange::range(0.3, 2.5, 0.05, 1.0),
            saturation: ControlRange::range(0.0, 100.0, 5.0, 55.0),
            sharpness: ControlRange::range(0.0, 100.0, 5.0, 0.0),
            wb_temp: ControlRange::range(2800.0, 6500.0, 100.0, 4600.0),
            auto_wb_supported: true,
            supported_formats: ColorSpace::ALL.to_vec(),
            supported_resolutions: vec![(1280, 960), (800, 600), (640, 480), (480, 480), (320, 240)],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DslrControls {
    pub iso: String,
    pub iso_choices: Vec<String>,
    pub shutter_speed: String,
    pub shutter_choices: Vec<String>,
    pub aperture: String,
    pub aperture_choices: Vec<String>,
    pub white_balance: String,
    pub wb_choices: Vec<String>,
}

impl Default for DslrControls {
    fn default() -> Self {
        Self {
            iso: "800".into(),
            iso_choices: vec![
                "Auto".into(), "100".into(), "200".into(), "400".into(),
                "800".into(), "1600".into(), "3200".into(), "6400".into(),
            ],
            shutter_speed: "1/250".into(),
            shutter_choices: vec![
                "1/4000".into(), "1/2000".into(), "1/1000".into(), "1/500".into(),
                "1/250".into(), "1/125".into(), "1/60".into(), "1/30".into(),
                "1/15".into(), "1/8".into(), "1/4".into(), "1/2".into(),
                "1".into(), "2".into(), "4".into(), "10".into(), "30".into(), "Bulb".into(),
            ],
            aperture: "5.6".into(),
            aperture_choices: vec![
                "1.8".into(), "2.8".into(), "4".into(), "5.6".into(), "8".into(), "11".into(), "16".into(),
            ],
            white_balance: "Daylight".into(),
            wb_choices: vec![
                "Auto".into(), "Daylight".into(), "Shadow".into(), "Cloudy".into(),
                "Tungsten".into(), "Fluorescent".into(), "Flash".into(),
            ],
        }
    }
}

#[derive(Debug, Clone)]
pub struct CameraInfo {
    pub id: String,
    pub name: String,
    pub sensor_info: String,
    pub max_width: u32,
    pub max_height: u32,
    pub pixel_size_um: f32,
    pub is_color: bool,
    pub native_bayer: BayerPattern,
    pub max_bit_depth: u32,
    pub connection: ConnectionType,
    pub device_path: Option<String>,
    pub capabilities: HardwareCapabilities,
    pub sensor_name: Option<String>,
    pub recommended_gain: Option<f32>,
    pub recommended_offset: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraControls {
    /// Exposure in microseconds (1 us to 600,000,000 us = 600s)
    pub exposure_us: f64,
    pub long_exposure_mode: bool,
    pub auto_exposure: bool,
    pub gain: f32,
    pub offset: f32,
    pub gamma: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub sharpness: f32,
    pub wb_r: f32,
    pub wb_g: f32,
    pub wb_b: f32,
    pub wb_temp: f32,
    pub auto_wb: bool,
    pub color_space: ColorSpace,
    pub bayer_mode: BayerPattern,
    /// When true and color_space is RAW8/RAW16, save raw un-debayered data while displaying color preview.
    pub record_raw_preview_color: bool,
    pub binning: u32,
    pub flip_h: bool,
    pub flip_v: bool,
    pub rotate_deg: u16,
    pub roi: RoiRect,
    pub fps_limit: f32,
    pub dslr: DslrControls,
}

impl Default for CameraControls {
    fn default() -> Self {
        Self {
            exposure_us: 15_000.0, // 15 ms planetary default (from SharpCap Planetary profile)
            long_exposure_mode: false,
            auto_exposure: false,
            gain: 60.0,
            offset: 0.0,
            gamma: 1.0,
            contrast: 50.0,
            saturation: 55.0,
            sharpness: 0.0,
            wb_r: 1.05,
            wb_g: 1.00,
            wb_b: 1.08,
            wb_temp: 4600.0,
            auto_wb: false,
            color_space: ColorSpace::Raw8,
            bayer_mode: BayerPattern::Auto,
            record_raw_preview_color: true,
            binning: 1,
            flip_h: false,
            flip_v: false,
            rotate_deg: 0,
            roi: RoiRect { x: 160, y: 90, width: 960, height: 720 },
            fps_limit: 0.0, // 0 = maximum
            dslr: DslrControls::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub color_space: ColorSpace,
    pub native_bayer: BayerPattern,
    pub timestamp_utc_ns: i64,
    pub data: Vec<u8>,
    pub exposure_us: f64,
    pub gain: f32,
    pub sensor_temp_c: Option<f32>,
    pub seq_num: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureFormat {
    Ser,
    Avi,
    Fits,
    Png,
    Tiff,
}

impl CaptureFormat {
    pub const ALL: [CaptureFormat; 5] = [
        Self::Ser,
        Self::Avi,
        Self::Fits,
        Self::Png,
        Self::Tiff,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ser => ".SER (Lossless Astro Video)",
            Self::Avi => ".AVI (Uncompressed Video)",
            Self::Fits => "FITS (Single / Sequence)",
            Self::Png => ".PNG (Lossless Still/Seq)",
            Self::Tiff => ".TIFF (Lossless Still/Seq)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Ser => "SER",
            Self::Avi => "AVI",
            Self::Fits => "FITS",
            Self::Png => "PNG",
            Self::Tiff => "TIFF",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Ser => "ser",
            Self::Avi => "avi",
            Self::Fits => "fits",
            Self::Png => "png",
            Self::Tiff => "tiff",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureLimit {
    Unlimited,
    Seconds(u64),
    Frames(u64),
}

impl CaptureLimit {
    pub fn label(self) -> String {
        match self {
            Self::Unlimited => "Unlimited".to_string(),
            Self::Seconds(s) => format!("{}s", s),
            Self::Frames(f) => format!("{} frames", f),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureSettings {
    pub target_name: String,
    pub output_dir: String,
    pub format: CaptureFormat,
    pub limit: CaptureLimit,
    pub custom_seconds: u64,
    pub custom_frames: u64,
    pub batch_enabled: bool,
    pub batch_count: u32,
    pub batch_delay_secs: u64,
    pub winjupos_naming: bool,
    pub write_sidecar_txt: bool,
    pub ring_buffer_mb: usize,
    pub observer: String,
    pub telescope: String,
    #[serde(default)]
    pub active_filter: String,
    #[serde(default = "default_true")]
    pub append_filter_to_filename: bool,
    #[serde(default)]
    pub panel_tag: Option<String>,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        let default_dir = std::env::var("HOME")
            .map(|h| format!("{}/AstroCap_Captures", h))
            .unwrap_or_else(|_| "./captures".to_string());
        Self {
            target_name: "Jupiter".to_string(),
            output_dir: default_dir,
            format: CaptureFormat::Ser,
            limit: CaptureLimit::Seconds(120),
            custom_seconds: 90,
            custom_frames: 2000,
            batch_enabled: false,
            batch_count: 5,
            batch_delay_secs: 15,
            winjupos_naming: true,
            write_sidecar_txt: true,
            ring_buffer_mb: 256,
            observer: "Observer".to_string(),
            telescope: "SCT 200mm f/10".to_string(),
            active_filter: "L".to_string(),
            append_filter_to_filename: false,
            panel_tag: None,
        }
    }
}

pub const CUTOUT_PRESETS: [(&str, u32, u32); 5] = [
    ("200x200", 200, 200),
    ("320x320", 320, 320),
    ("400x400", 400, 400),
    ("512x512", 512, 512),
    ("640x480", 640, 480),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetProfile {
    pub name: String,
    pub target_name: String,
    pub controls: CameraControls,
    #[serde(default = "default_cutout_dim")]
    pub cutout_w: u32,
    #[serde(default = "default_cutout_dim")]
    pub cutout_h: u32,
    #[serde(default)]
    pub cutout_enabled: bool,
    #[serde(default = "default_true")]
    pub winjupos_naming: bool,
    pub format: CaptureFormat,
    pub limit: CaptureLimit,
}

fn default_cutout_dim() -> u32 { 320 }
fn default_true() -> bool { true }

impl TargetProfile {
    pub fn built_in_profiles() -> Vec<TargetProfile> {
        vec![
            TargetProfile {
                name: "Jupiter".into(),
                target_name: "Jupiter".into(),
                controls: CameraControls {
                    exposure_us: 12_000.0,
                    gain: 65.0,
                    offset: 0.0,
                    gamma: 1.0,
                    wb_r: 1.05,
                    wb_g: 1.00,
                    wb_b: 1.08,
                    color_space: ColorSpace::Raw8,
                    bayer_mode: BayerPattern::Auto,
                    roi: RoiRect { x: 240, y: 120, width: 800, height: 600 },
                    ..Default::default()
                },
                cutout_w: 320,
                cutout_h: 320,
                cutout_enabled: false,
                winjupos_naming: true,
                format: CaptureFormat::Ser,
                limit: CaptureLimit::Seconds(180),
            },
            TargetProfile {
                name: "Saturn".into(),
                target_name: "Saturn".into(),
                controls: CameraControls {
                    exposure_us: 25_000.0,
                    gain: 110.0,
                    offset: 0.0,
                    gamma: 1.05,
                    wb_r: 1.04,
                    wb_g: 1.00,
                    wb_b: 1.02,
                    color_space: ColorSpace::Raw8,
                    bayer_mode: BayerPattern::Auto,
                    roi: RoiRect { x: 320, y: 180, width: 640, height: 480 },
                    ..Default::default()
                },
                cutout_w: 320,
                cutout_h: 320,
                cutout_enabled: false,
                winjupos_naming: true,
                format: CaptureFormat::Ser,
                limit: CaptureLimit::Seconds(240),
            },
            TargetProfile {
                name: "Mars".into(),
                target_name: "Mars".into(),
                controls: CameraControls {
                    exposure_us: 6_000.0,
                    gain: 80.0,
                    offset: 0.0,
                    gamma: 1.0,
                    wb_r: 1.08,
                    wb_g: 1.00,
                    wb_b: 0.96,
                    color_space: ColorSpace::Raw8,
                    bayer_mode: BayerPattern::Auto,
                    roi: RoiRect { x: 400, y: 240, width: 480, height: 480 },
                    ..Default::default()
                },
                cutout_w: 200,
                cutout_h: 200,
                cutout_enabled: false,
                winjupos_naming: true,
                format: CaptureFormat::Ser,
                limit: CaptureLimit::Seconds(180),
            },
            TargetProfile {
                name: "Moon".into(),
                target_name: "Moon".into(),
                controls: CameraControls {
                    exposure_us: 4_500.0,
                    gain: 20.0,
                    offset: 0.0,
                    gamma: 1.0,
                    wb_r: 1.00,
                    wb_g: 1.00,
                    wb_b: 1.00,
                    color_space: ColorSpace::Mono8,
                    bayer_mode: BayerPattern::Off,
                    roi: RoiRect { x: 0, y: 0, width: 1280, height: 960 },
                    ..Default::default()
                },
                cutout_w: 640,
                cutout_h: 480,
                cutout_enabled: false,
                winjupos_naming: false,
                format: CaptureFormat::Ser,
                limit: CaptureLimit::Seconds(60),
            },
            TargetProfile {
                name: "Sun".into(),
                target_name: "Sun".into(),
                controls: CameraControls {
                    exposure_us: 1_500.0,
                    gain: 10.0,
                    offset: 0.0,
                    gamma: 1.1,
                    wb_r: 1.00,
                    wb_g: 1.00,
                    wb_b: 1.00,
                    color_space: ColorSpace::Raw16,
                    bayer_mode: BayerPattern::Auto,
                    roi: RoiRect { x: 0, y: 0, width: 1280, height: 960 },
                    ..Default::default()
                },
                cutout_w: 640,
                cutout_h: 480,
                cutout_enabled: false,
                winjupos_naming: false,
                format: CaptureFormat::Ser,
                limit: CaptureLimit::Seconds(60),
            },
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomMode {
    Fit,
    Pct50,
    Pct100,
    Pct200,
    Pct400,
    Custom,
}

impl ZoomMode {
    pub fn scale(self) -> Option<f32> {
        match self {
            Self::Fit | Self::Custom => None,
            Self::Pct50 => Some(0.5),
            Self::Pct100 => Some(1.0),
            Self::Pct200 => Some(2.0),
            Self::Pct400 => Some(4.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusAssistMode {
    EdgeContrast,
    MultiStarFwhm,
    BahtinovMask,
}

impl FocusAssistMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::EdgeContrast => "Edge Contrast (Planetary/Lunar)",
            Self::MultiStarFwhm => "Multi-Star FWHM",
            Self::BahtinovMask => "Bahtinov Mask",
        }
    }
}

#[derive(Debug, Clone)]
pub struct HistogramStats {
    pub bins_r: [u32; 256],
    pub bins_g: [u32; 256],
    pub bins_b: [u32; 256],
    pub bins_luma: [u32; 256],
    pub max_bin: u32,
    pub peak_fill_pct: f32,
    pub clipped_pixels: u32,
    pub clipped_pct: f32,
    pub is_clipping: bool,
    pub in_ideal_range: bool,
    pub roi_active: bool,
    pub mean_luma: f32,
}

impl Default for HistogramStats {
    fn default() -> Self {
        Self {
            bins_r: [0; 256],
            bins_g: [0; 256],
            bins_b: [0; 256],
            bins_luma: [0; 256],
            max_bin: 1,
            peak_fill_pct: 0.0,
            clipped_pixels: 0,
            clipped_pct: 0.0,
            is_clipping: false,
            in_ideal_range: false,
            roi_active: false,
            mean_luma: 0.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DetectedStar {
    pub x: f32,
    pub y: f32,
    pub fwhm_px: f32,
    pub hfd_px: f32,
    pub peak: f32,
}

#[derive(Debug, Clone)]
pub struct FocusMetrics {
    pub edge_score: f32,
    pub edge_peak: f32,
    pub history: VecDeque<f32>,
    pub stars: Vec<DetectedStar>,
    pub mean_fwhm: f32,
    pub min_fwhm: f32,
    pub mean_hfd: f32,
    pub best_fwhm: f32,
    pub fwhm_history: VecDeque<f32>,
    pub bahtinov_error_px: f32,
    pub bahtinov_error_arcsec: f32,
    pub bahtinov_in_focus: bool,
    pub bahtinov_center: Option<(f32, f32)>,
    pub bahtinov_angles_deg: [f32; 3],
}

impl Default for FocusMetrics {
    fn default() -> Self {
        Self {
            edge_score: 0.0,
            edge_peak: 0.0,
            history: VecDeque::with_capacity(128),
            stars: Vec::new(),
            mean_fwhm: 0.0,
            min_fwhm: 0.0,
            mean_hfd: 0.0,
            best_fwhm: 0.0,
            fwhm_history: VecDeque::with_capacity(128),
            bahtinov_error_px: 0.0,
            bahtinov_error_arcsec: 0.0,
            bahtinov_in_focus: false,
            bahtinov_center: None,
            bahtinov_angles_deg: [-20.0, 0.0, 20.0],
        }
    }
}

#[derive(Debug, Clone)]
pub struct AutoCenterState {
    /// Preview stabilization: shifts viewport smoothly so planet stays dead-center.
    pub auto_align: bool,
    /// CutOut recording mode: crops recorded SER/AVI frames around tracked centroid.
    pub cutout_enabled: bool,
    pub cutout_w: u32,
    pub cutout_h: u32,
    pub threshold_pct: f32,
    pub locked: bool,
    pub holding_last: bool,
    pub has_valid_centroid: bool,
    pub centroid_x: f32,
    pub centroid_y: f32,
    pub cutout_rect: Option<RoiRect>,
}

impl Default for AutoCenterState {
    fn default() -> Self {
        Self {
            auto_align: false,
            cutout_enabled: false,
            cutout_w: 320,
            cutout_h: 320,
            threshold_pct: 18.0,
            locked: false,
            holding_last: false,
            has_valid_centroid: false,
            centroid_x: 0.0,
            centroid_y: 0.0,
            cutout_rect: None,
        }
    }
}

impl AutoCenterState {
    pub fn tracking_active(&self) -> bool {
        self.auto_align || self.cutout_enabled
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NightVisionMode {
    Off,
    Red,
    Amber,
    Purple,
}

impl Default for NightVisionMode {
    fn default() -> Self {
        Self::Off
    }
}

impl NightVisionMode {
    pub const ALL: [NightVisionMode; 4] = [
        Self::Off,
        Self::Red,
        Self::Amber,
        Self::Purple,
    ];

    pub fn is_active(self) -> bool {
        self != Self::Off
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off (Standard Dark)",
            Self::Red => "Night Red",
            Self::Amber => "Night Amber",
            Self::Purple => "Night Purple",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Off => "Night: Off",
            Self::Red => "Night Red",
            Self::Amber => "Night Amber",
            Self::Purple => "Night Purple",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Red,
            Self::Red => Self::Amber,
            Self::Amber => Self::Purple,
            Self::Purple => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlayColor {
    Red,
    Green,
    Cyan,
    White,
}

impl OverlayColor {
    pub const ALL: [OverlayColor; 4] = [
        Self::Red,
        Self::Green,
        Self::Cyan,
        Self::White,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Red => "Red",
            Self::Green => "Green",
            Self::Cyan => "Cyan",
            Self::White => "White",
        }
    }

    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Red => (239, 68, 68),
            Self::Green => (34, 197, 94),
            Self::Cyan => (56, 189, 248),
            Self::White => (241, 245, 249),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OverlayConfig {
    pub enabled: bool,
    pub crosshair: bool,
    pub bullseye: bool,
    pub grid: bool,
    pub color: OverlayColor,
    pub opacity_pct: f32,
    pub highlight_overexposed: bool,
    pub show_fwhm_boxes: bool,
    pub show_bahtinov_lines: bool,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            crosshair: true,
            bullseye: false,
            grid: false,
            color: OverlayColor::Cyan,
            opacity_pct: 65.0,
            highlight_overexposed: false,
            show_fwhm_boxes: true,
            show_bahtinov_lines: true,
        }
    }
}

/// Preview-only Screen Transfer Function (STF) display stretch for faint Deep-Sky Objects.
/// Never alters raw pixel data written to disk (.SER / .AVI / .FITS).
#[derive(Debug, Clone)]
pub struct DisplayStretch {
    pub enabled: bool,
    pub auto_stretch: bool,
    pub black_point: f32,
    pub midtones: f32,
    pub white_point: f32,
}

impl Default for DisplayStretch {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_stretch: false,
            black_point: 0.0,
            midtones: 0.5,
            white_point: 1.0,
        }
    }
}

impl DisplayStretch {
    pub fn reset(&mut self) {
        self.enabled = false;
        self.auto_stretch = false;
        self.black_point = 0.0;
        self.midtones = 0.5;
        self.white_point = 1.0;
    }

    pub fn is_identity(&self) -> bool {
        !self.auto_stretch
            && self.black_point <= 0.001
            && (self.midtones - 0.5).abs() <= 0.002
            && self.white_point >= 0.999
    }
}

/// Planetary Auto-Guiding state driving INDI timed pulse corrections (`TELESCOPE_TIMED_GUIDE_NS/WE`).
#[derive(Debug, Clone)]
pub struct PlanetaryGuideState {
    pub enabled: bool,
    pub lock_point: Option<(f32, f32)>,
    pub deadzone_px: f32,
    pub aggressiveness_pct: f32,
    pub max_pulse_ms: u32,
    pub invert_ra: bool,
    pub invert_dec: bool,
    pub last_dx: f32,
    pub last_dy: f32,
    pub last_ra_pulse_ms: i32,
    pub last_dec_pulse_ms: i32,
}

impl Default for PlanetaryGuideState {
    fn default() -> Self {
        Self {
            enabled: false,
            lock_point: None,
            deadzone_px: 1.5,
            aggressiveness_pct: 65.0,
            max_pulse_ms: 500,
            invert_ra: false,
            invert_dec: false,
            last_dx: 0.0,
            last_dy: 0.0,
            last_ra_pulse_ms: 0,
            last_dec_pulse_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TelemetrySnapshot {
    pub acq_fps: f32,
    pub display_fps: f32,
    pub dropped_frames: u64,
    pub ring_used_frames: usize,
    pub ring_cap_frames: usize,
    pub ring_used_mb: f32,
    pub ring_cap_mb: f32,
    pub disk_write_mb_s: f32,
    pub is_recording: bool,
    pub recorded_frames: u64,
    pub record_elapsed_s: f64,
    pub batch_active: bool,
    pub batch_current: u32,
    pub batch_total: u32,
    pub batch_wait_remaining_s: f64,
    pub last_saved_file: Option<String>,
    pub sensor_temp_c: Option<f32>,
}
