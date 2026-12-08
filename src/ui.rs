use crate::camera::folder_monitor::FOLDER_MONITOR_CAM_ID;
use crate::camera::CameraManager;
use crate::capture::{save_rgb_snapshot, save_snapshot, CaptureEngine};
use crate::i18n::{tr, Language};
use crate::image_proc::{
    analyze_focus, apply_display_adjustments, apply_display_stretch, apply_preview_post_effects,
    compute_histogram_roi, crop_raw_frame, decode_to_rgb24, reset_focus_peak, transform_preview,
    update_auto_center_with_guide, CalibrationState,
};
use crate::phase6::{
    AdcAnalyzer, BandingFilter, LiveStacker, SeeingMonitor, SurfaceTracker, TrackingMode,
};
use crate::phase7::{
    AutoFocusRoutine, AutoFocusStatus, Hemisphere, PolarAlignAssistant, PolarAlignStep,
};
use crate::phase8::{
    MosaicPanelStatus, MosaicPhase, MosaicPlanner, SequenceAction, SequenceRunState,
    SessionSequencer,
};
use crate::phase9::{CollimationState, TelescopeType};
use crate::plugins::{
    pick_zip_file_dialog, OverlayShape, PluginManager, PluginPayload, PluginType,
};
use crate::theme::{
    apply_palette, fine_slider_f32, fine_slider_log_f32, load_window_icon, AppPalette,
    BrandTextures,
};
use crate::types::{
    AutoCenterState, BayerPattern, CameraControls, CaptureFormat, CaptureLimit, CaptureSettings,
    ColorSpace, ConnectionType, DisplayStretch, FocusAssistMode, FocusMetrics,
    HardwareCapabilities, HistogramStats, NightVisionMode, OverlayColor, OverlayConfig,
    PlanetaryGuideState, RawFrame, RoiRect, TargetProfile, TelemetrySnapshot, ZoomMode,
    CUTOUT_PRESETS, ROI_PRESETS,
};
use egui::{
    Color32, ColorImage, Pos2, Rect, RichText, Rounding, Sense, Shape, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Camera,
    Capture,
    Assist,
    Hardware,
}

pub struct AstroCapApp {
    camera_mgr: CameraManager,
    capture_engine: CaptureEngine,
    controls: CameraControls,
    capture_settings: CaptureSettings,
    profiles: Vec<TargetProfile>,
    active_profile_name: String,
    is_custom_target: bool,
    auto_save_profile: bool,
    new_profile_name: String,

    // Display & UI state
    night_vision_mode: NightVisionMode,
    language: Language,
    sidebar_open: bool,
    active_tab: SidebarTab,
    zoom_mode: ZoomMode,
    zoom_custom: f32,
    pan_offset: Vec2,
    roi_edit_mode: bool,
    roi_drag_start: Option<Pos2>,
    roi_drag_current: Option<Pos2>,
    roi_panning: bool,
    roi_pan_origin: Option<(Pos2, RoiRect)>,
    hist_log_scale: bool,
    hist_show_rgb: bool,
    hist_show_luma: bool,
    focus_mode: FocusAssistMode,
    focus_roi: Option<RoiRect>,
    focus_roi_edit_mode: bool,
    focus_drag_start: Option<Pos2>,
    focus_drag_current: Option<Pos2>,
    overlays: OverlayConfig,
    auto_center: AutoCenterState,
    calibration: CalibrationState,
    display_stretch: DisplayStretch,
    planetary_guide: PlanetaryGuideState,
    last_guide_pulse_at: Instant,
    mount_held_ns: i8,
    mount_held_we: i8,
    show_shortcuts_modal: bool,
    show_credits_modal: bool,

    // Phase 6: Surface Feature Tracking, Seeing Monitor, Live Stacking, ADC & Banding
    surface_tracker: SurfaceTracker,
    surface_drag_start: Option<Pos2>,
    surface_drag_current: Option<Pos2>,
    seeing_monitor: SeeingMonitor,
    seeing_show_hud: bool,
    live_stacker: LiveStacker,
    adc_analyzer: AdcAnalyzer,
    banding_filter: BandingFilter,
    last_decoded_rgb: Vec<u8>,
    last_decoded_dims: (u32, u32),

    // Phase 7: V-Curve Auto-Focus, Focuser GoTo, Filter Wheel Rename & Guided Polar Alignment
    autofocus: AutoFocusRoutine,
    focuser_goto_edit: i32,
    filter_rename_edit: String,
    polar_align: PolarAlignAssistant,

    // Phase 8: Mosaic Planner, Advanced Session Sequencer & Dual-Monitor Detachable Preview
    mosaic: MosaicPlanner,
    sequencer: SessionSequencer,
    preview_detached: bool,

    // Phase 9: Optical Collimation Assistant (Newtonian, Mak, SCT)
    collimation: CollimationState,

    // Phase 10: Community Addon / Plugin System
    plugin_mgr: PluginManager,
    show_plugins_modal: bool,
    plugin_zip_path_edit: String,
    pending_hook_approval: Option<(String, String)>,
    last_hook_triggered_file: Option<String>,

    // Frame processing & texture state
    brand_textures: Option<BrandTextures>,
    preview_tex: Option<TextureHandle>,
    preview_size: (usize, usize),
    last_raw_frame: Option<Arc<RawFrame>>,
    last_seq_processed: u64,
    histogram: HistogramStats,
    focus_metrics: FocusMetrics,
    telemetry: TelemetrySnapshot,
    disp_frame_count: u32,
    disp_fps_timer: Instant,
    toast_msg: Option<(String, Instant)>,

    // INDI UI fields
    indi_host_edit: String,
    indi_port_edit: u16,

    // Screenshot automation mode (--screenshot <path.png>)
    screenshot_path: Option<PathBuf>,
    screenshot_started_at: Instant,
    screenshot_frame_counter: u32,
    screenshot_requested: bool,
    screenshot_last_req_frame: u32,
    screenshot_saved: bool,
    screenshot_saved_at: Option<Instant>,
}

impl AstroCapApp {
    pub fn new(screenshot_path: Option<PathBuf>) -> Self {
        let initial_controls = CameraControls::default();
        let camera_mgr = CameraManager::new(initial_controls);
        let controls = camera_mgr.current_controls();
        let mut profiles = TargetProfile::built_in_profiles();
        if let Some(saved) = load_user_profiles() {
            for p in saved {
                if let Some(slot) = profiles.iter_mut().find(|x| x.name == p.name) {
                    *slot = p;
                } else {
                    profiles.push(p);
                }
            }
        }
        let mut capture_settings = CaptureSettings::default();
        if let Some(jup) = profiles.iter().find(|p| p.name == "Jupiter") {
            capture_settings.limit = jup.limit;
            capture_settings.winjupos_naming = jup.winjupos_naming;
        }
        let app_cfg = load_app_config();
        let plugin_mgr = PluginManager::init(
            &app_cfg.plugin_enabled,
            app_cfg.approved_hook_plugins.clone(),
            app_cfg.active_theme_plugin_id.clone(),
        );
        let mut app = Self {
            camera_mgr,
            capture_engine: CaptureEngine::new(),
            controls,
            capture_settings,
            profiles,
            active_profile_name: "Jupiter".into(),
            is_custom_target: false,
            auto_save_profile: false,
            new_profile_name: String::new(),
            night_vision_mode: app_cfg.night_vision_mode,
            language: app_cfg.language,
            sidebar_open: true,
            active_tab: SidebarTab::Camera,
            zoom_mode: ZoomMode::Fit,
            zoom_custom: 1.0,
            pan_offset: Vec2::ZERO,
            roi_edit_mode: false,
            roi_drag_start: None,
            roi_drag_current: None,
            roi_panning: false,
            roi_pan_origin: None,
            hist_log_scale: false,
            hist_show_rgb: true,
            hist_show_luma: true,
            focus_mode: FocusAssistMode::EdgeContrast,
            focus_roi: None,
            focus_roi_edit_mode: false,
            focus_drag_start: None,
            focus_drag_current: None,
            overlays: OverlayConfig::default(),
            auto_center: AutoCenterState::default(),
            calibration: CalibrationState::default(),
            display_stretch: DisplayStretch::default(),
            planetary_guide: PlanetaryGuideState::default(),
            last_guide_pulse_at: Instant::now(),
            mount_held_ns: 0,
            mount_held_we: 0,
            show_shortcuts_modal: false,
            show_credits_modal: false,
            surface_tracker: SurfaceTracker::default(),
            surface_drag_start: None,
            surface_drag_current: None,
            seeing_monitor: SeeingMonitor::default(),
            seeing_show_hud: true,
            live_stacker: LiveStacker::default(),
            adc_analyzer: AdcAnalyzer::default(),
            banding_filter: BandingFilter::default(),
            last_decoded_rgb: Vec::new(),
            last_decoded_dims: (0, 0),
            autofocus: AutoFocusRoutine::default(),
            focuser_goto_edit: 25000,
            filter_rename_edit: String::new(),
            polar_align: PolarAlignAssistant::default(),
            mosaic: MosaicPlanner::default(),
            sequencer: SessionSequencer::default(),
            preview_detached: false,
            collimation: CollimationState::default(),
            plugin_mgr,
            show_plugins_modal: false,
            plugin_zip_path_edit: String::new(),
            pending_hook_approval: None,
            last_hook_triggered_file: None,
            brand_textures: None,
            preview_tex: None,
            preview_size: (960, 720),
            last_raw_frame: None,
            last_seq_processed: 0,
            histogram: HistogramStats::default(),
            focus_metrics: FocusMetrics::default(),
            telemetry: TelemetrySnapshot::default(),
            disp_frame_count: 0,
            disp_fps_timer: Instant::now(),
            toast_msg: None,
            indi_host_edit: "127.0.0.1".into(),
            indi_port_edit: 7624,
            screenshot_path,
            screenshot_started_at: Instant::now(),
            screenshot_frame_counter: 0,
            screenshot_requested: false,
            screenshot_last_req_frame: 0,
            screenshot_saved: false,
            screenshot_saved_at: None,
        };
        app.sync_plugin_profiles();
        app
    }

    fn sync_plugin_profiles(&mut self) {
        let (plugin_targets, plugin_sensors) = self.plugin_mgr.collect_enabled_profiles();
        // Merge community sensor specs without overwriting built-in defaults
        self.camera_mgr.sensor_db.merge_plugin_sensors(plugin_sensors);
        // Merge community target presets without overwriting built-in defaults
        let built_in_names: Vec<String> = TargetProfile::built_in_profiles()
            .into_iter()
            .map(|p| p.name)
            .collect();
        for tp in plugin_targets {
            if built_in_names.iter().any(|b| b.eq_ignore_ascii_case(&tp.name)) {
                continue;
            }
            if !self.profiles.iter().any(|p| p.name.eq_ignore_ascii_case(&tp.name)) {
                self.profiles.push(tp);
            }
        }
    }

    fn active_app_palette(&self) -> AppPalette {
        self.plugin_mgr
            .active_theme_palette()
            .unwrap_or_else(|| AppPalette::for_mode(self.night_vision_mode))
    }

    fn persist_app_config(&self) {
        save_app_config(&AppConfig {
            night_vision_mode: self.night_vision_mode,
            language: self.language,
            plugin_enabled: self.plugin_mgr.enabled_map(),
            approved_hook_plugins: self.plugin_mgr.approved_hooks.clone(),
            active_theme_plugin_id: self.plugin_mgr.active_theme_plugin_id.clone(),
        });
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_msg = Some((msg.into(), Instant::now()));
    }

    /// Apply a Target Profile while preserving V4L2 YUYV/resolution hardware compatibility.
    fn apply_target_profile(&mut self, prof: TargetProfile) {
        let cur_cam = self.camera_mgr.selected_camera().cloned();
        let mut next_ctrl = prof.controls.clone();

        if let Some(cam) = cur_cam {
            if cam.connection == ConnectionType::V4L2 {
                // Keep V4L2 safe format (e.g. YUYV) if profile format isn't supported by this UVC camera
                if !cam.capabilities.supported_formats.is_empty()
                    && !cam.capabilities.supported_formats.contains(&next_ctrl.color_space)
                {
                    next_ctrl.color_space = if cam.capabilities.supported_formats.contains(&ColorSpace::Yuyv) {
                        ColorSpace::Yuyv
                    } else {
                        cam.capabilities.supported_formats[0]
                    };
                }
                // Preserve safe V4L2 resolution if profile ROI isn't a discrete V4L2 mode
                if !cam.capabilities.supported_resolutions.is_empty()
                    && !cam
                        .capabilities
                        .supported_resolutions
                        .contains(&(next_ctrl.roi.width, next_ctrl.roi.height))
                {
                    next_ctrl.roi = self.controls.roi;
                }
            } else {
                next_ctrl.roi = next_ctrl.roi.clamped(cam.max_width, cam.max_height);
            }
        }

        self.controls = next_ctrl;
        self.capture_settings.target_name = prof.target_name;
        self.capture_settings.format = prof.format;
        self.capture_settings.limit = prof.limit;
        self.capture_settings.winjupos_naming = prof.winjupos_naming;
        self.auto_center.cutout_w = prof.cutout_w;
        self.auto_center.cutout_h = prof.cutout_h;
        self.auto_center.cutout_enabled = prof.cutout_enabled;
        self.active_profile_name = prof.name.clone();
        self.is_custom_target = false;
        self.camera_mgr.update_controls(&self.controls);
        self.show_toast(format!("Loaded profile: {}", prof.name));
    }

    /// Save the current exposure/gain/gamma/WB/format/ROI/CutOut/limit into the active Target Profile JSON.
    fn save_current_to_profile(&mut self, name: String) {
        let prof = TargetProfile {
            name: name.clone(),
            target_name: self.capture_settings.target_name.clone(),
            controls: self.controls.clone(),
            cutout_w: self.auto_center.cutout_w,
            cutout_h: self.auto_center.cutout_h,
            cutout_enabled: self.auto_center.cutout_enabled,
            winjupos_naming: self.capture_settings.winjupos_naming,
            format: self.capture_settings.format,
            limit: self.capture_settings.limit,
        };
        if let Some(slot) = self.profiles.iter_mut().find(|x| x.name == name) {
            *slot = prof;
        } else {
            self.profiles.push(prof);
        }
        self.active_profile_name = name.clone();
        save_user_profiles(&self.profiles);
        self.show_toast(format!("Saved '{}' profile to config", name));
    }

    fn process_incoming_frame(&mut self, ctx: &egui::Context) {
        // Sync active INDI filter wheel name into capture settings for WinJUPOS / FITS metadata
        let active_filt = self.camera_mgr.indi.active_filter_name();
        if !active_filt.is_empty() && self.capture_settings.active_filter != active_filt {
            self.capture_settings.active_filter = active_filt;
        }

        // Tick Phase 8 Mosaic Planner & Advanced Session Sequencer state machines
        self.tick_mosaic_automation();
        self.tick_session_sequencer();

        // Check batch repeat timer
        if self.capture_engine.poll_batch_ready() {
            if let Some(cam) = self.camera_mgr.selected_camera().cloned() {
                match self.capture_engine.start_recording(
                    self.capture_settings.clone(),
                    cam,
                    self.controls.clone(),
                    false,
                ) {
                    Ok(p) => self.show_toast(format!(
                        "Batch {}/{}: {}",
                        self.capture_engine.batch_current,
                        self.capture_engine.batch_total,
                        p.file_name().unwrap_or_default().to_string_lossy()
                    )),
                    Err(e) => self.show_toast(e),
                }
            }
        }

        // Sync queried DSLR config options and still-capture download results
        if let Some(queried_dslr) = self.camera_mgr.take_dslr_queried_controls() {
            self.controls.dslr = queried_dslr;
            self.camera_mgr.update_controls(&self.controls);
        }
        if let Some(still_res) = self.camera_mgr.take_dslr_still_result() {
            match still_res {
                Ok(path) => self.show_toast(format!(
                    "DSLR Still saved: {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )),
                Err(e) => self.show_toast(e),
            }
        }

        let Some(raw) = self.camera_mgr.latest_frame() else {
            return;
        };
        if raw.seq_num == self.last_seq_processed {
            return;
        }
        self.last_seq_processed = raw.seq_num;

        // Decode to RGB24 for live preview, calibration, histogram, focus & tracking
        let mut rgb = decode_to_rgb24(&raw, self.controls.bayer_mode);

        // Live dark/flat master capture & on-the-fly calibration (auto-disables with warning on ROI/res mismatch)
        let bit_depth = raw.color_space.bit_depth();
        self.calibration.feed_rgb(raw.width, raw.height, bit_depth, &rgb);
        if let Some(cal_warn) = self.calibration.apply_to_rgb(raw.width, raw.height, bit_depth, &mut rgb) {
            self.show_toast(cal_warn);
        }

        // Live Horizontal Banding Suppression on preview RGB (row-bias correction excluding bright planet pixels)
        self.banding_filter.apply_rgb(&mut rgb, raw.width, raw.height);

        // Retain latest decoded RGB frame only when interactive surface anchor picking or Polar Align needs it
        if self.surface_tracker.pick_mode || self.polar_align.enabled {
            self.last_decoded_rgb = rgb.clone();
            self.last_decoded_dims = (raw.width, raw.height);
        }

        // Real-time Planet Centroid OR Lunar/Solar Surface Feature Tracking
        if self.surface_tracker.mode == TrackingMode::SurfaceFeature
            && self.surface_tracker.has_template()
        {
            self.surface_tracker
                .update(&rgb, raw.width, raw.height, &mut self.auto_center);
        } else {
            update_auto_center_with_guide(
                &rgb,
                raw.width,
                raw.height,
                &mut self.auto_center,
                self.planetary_guide.enabled,
            );
        }

        // Planetary Auto-Guiding via INDI Timed Pulse Guiding (`TELESCOPE_TIMED_GUIDE_NS/WE`)
        if self.planetary_guide.enabled && self.auto_center.locked {
            let (tx, ty) = self
                .planetary_guide
                .lock_point
                .unwrap_or((raw.width as f32 * 0.5, raw.height as f32 * 0.5));
            let dx = self.auto_center.centroid_x - tx;
            let dy = self.auto_center.centroid_y - ty;
            self.planetary_guide.last_dx = dx;
            self.planetary_guide.last_dy = dy;

            let dz = self.planetary_guide.deadzone_px.max(0.1);
            if (dx.abs() > dz || dy.abs() > dz) && self.last_guide_pulse_at.elapsed().as_millis() >= 400 {
                let agg = (self.planetary_guide.aggressiveness_pct / 100.0).clamp(0.05, 1.0);
                let max_p = self.planetary_guide.max_pulse_ms.clamp(20, 5000) as f32;
                let mut ra_ms = if dx.abs() > dz {
                    (dx * 25.0 * agg).clamp(-max_p, max_p).round() as i32
                } else {
                    0
                };
                let mut dec_ms = if dy.abs() > dz {
                    (dy * 25.0 * agg).clamp(-max_p, max_p).round() as i32
                } else {
                    0
                };
                if self.planetary_guide.invert_ra {
                    ra_ms = -ra_ms;
                }
                if self.planetary_guide.invert_dec {
                    dec_ms = -dec_ms;
                }
                if ra_ms != 0 || dec_ms != 0 {
                    self.camera_mgr.indi.send_pulse_guide(ra_ms, dec_ms);
                    self.planetary_guide.last_ra_pulse_ms = ra_ms;
                    self.planetary_guide.last_dec_pulse_ms = dec_ms;
                    self.last_guide_pulse_at = Instant::now();
                }
            }
        } else if !self.planetary_guide.enabled {
            self.planetary_guide.last_dx = 0.0;
            self.planetary_guide.last_dy = 0.0;
            self.planetary_guide.last_ra_pulse_ms = 0;
            self.planetary_guide.last_dec_pulse_ms = 0;
        }

        // Apply display WB/gamma/contrast/saturation (clean true colors for histogram, ADC & focus)
        let (wb_r, wb_g, wb_b) = apply_display_adjustments(&mut rgb, &self.controls);
        if self.controls.auto_wb {
            self.controls.wb_r = wb_r;
            self.controls.wb_g = wb_g;
            self.controls.wb_b = wb_b;
        }

        // Live RGB/Luma Histogram (uses active CutOut region when CutOut is enabled, else full frame)
        let hist_roi = if self.auto_center.cutout_enabled {
            self.auto_center.cutout_rect
        } else {
            None
        };
        self.histogram = compute_histogram_roi(&rgb, raw.width, raw.height, hist_roi);

        // Simple Auto-Exposure loop targeting 62% planetary peak fill
        if self.controls.auto_exposure {
            let err = 62.0 - self.histogram.peak_fill_pct;
            if err.abs() > 4.0 {
                let factor = (1.0 + (err * 0.004) as f64).clamp(0.85, 1.18);
                let max_exp = if self.controls.long_exposure_mode {
                    600_000_000.0
                } else {
                    1_000_000.0
                };
                self.controls.exposure_us = (self.controls.exposure_us * factor).clamp(1.0, max_exp);
                self.camera_mgr.update_controls(&self.controls);
            }
        }

        // Focus Assistants + Real-Time Seeing Monitor evaluated on active focus/CutOut/tracked ROI
        let active_focus_roi = self.focus_roi.or(if self.auto_center.cutout_enabled {
            self.auto_center.cutout_rect
        } else if self.surface_tracker.mode == TrackingMode::SurfaceFeature
            && self.surface_tracker.has_template()
        {
            self.auto_center.cutout_rect
        } else {
            None
        });
        analyze_focus(
            &rgb,
            raw.width as usize,
            raw.height as usize,
            active_focus_roi,
            self.focus_mode,
            &mut self.focus_metrics,
        );
        self.seeing_monitor.update(self.focus_metrics.edge_score);

        // V-Curve Auto-Focus state machine (steps focuser & moves to optimal fitted focus position)
        if self.autofocus.is_running() {
            let metric = if self.autofocus.minimize_metric {
                self.focus_metrics.mean_fwhm
            } else {
                self.focus_metrics.edge_score
            };
            if let Some(target_pos) = self.autofocus.tick(metric) {
                self.camera_mgr.indi.move_focuser_to(target_pos);
                self.focuser_goto_edit = target_pos;
                if self.autofocus.status == AutoFocusStatus::Completed {
                    self.show_toast(format!("Auto-Focus optimal position: {}", target_pos));
                }
            }
        }

        // Guided Polar Alignment Step 3 live star tracking & Alt/Az knob guidance
        if self.polar_align.enabled {
            self.polar_align.update_live_adjustment(&rgb, raw.width, raw.height);
        }

        // Feed recording pipeline (decoupled via RAM ring buffer) with optional Seeing-Triggered Gate
        // and optional recorded-frame horizontal banding suppression.
        let is_rec = self.capture_engine.is_recording();
        if self.seeing_monitor.allow_record_frame(is_rec) && is_rec {
            let rec_frame = if self.auto_center.cutout_enabled {
                if let Some(cut) = self.auto_center.cutout_rect {
                    let cropped = crop_raw_frame(&raw, cut);
                    if self.banding_filter.enabled && self.banding_filter.apply_to_recording {
                        Arc::new(self.banding_filter.apply_to_raw_frame(&cropped))
                    } else {
                        Arc::new(cropped)
                    }
                } else if self.banding_filter.enabled && self.banding_filter.apply_to_recording {
                    Arc::new(self.banding_filter.apply_to_raw_frame(&raw))
                } else {
                    Arc::clone(&raw)
                }
            } else if self.banding_filter.enabled && self.banding_filter.apply_to_recording {
                Arc::new(self.banding_filter.apply_to_raw_frame(&raw))
            } else {
                Arc::clone(&raw)
            };
            self.capture_engine.push_frame(rec_frame);
        }

        // Real-Time ADC (Atmospheric Dispersion Corrector) R/B vs G sub-pixel offset analysis
        if self.adc_analyzer.enabled {
            self.adc_analyzer.analyze(&rgb, raw.width, raw.height, hist_roi);
        }

        // Phase 9: Optical Collimation Seeing Averaging & Defocused Star Concentricity Analyzer
        // Strictly preview-only (applied AFTER raw recording push so .SER/.AVI/.FITS stay untouched!)
        if self.collimation.enabled {
            self.collimation.apply_seeing_averaging(&mut rgb, raw.width, raw.height);
            self.collimation.analyze_donut(&rgb, raw.width, raw.height, hist_roi);
        }

        // Planetary & Lunar Live Stacking (strictly preview & snapshot only — never alters .SER recording)
        if self.live_stacker.enabled {
            let align_pos = if self.auto_center.has_valid_centroid {
                Some((self.auto_center.centroid_x, self.auto_center.centroid_y))
            } else {
                None
            };
            if let Some(stacked) = self.live_stacker.process_frame(
                &rgb,
                raw.width as usize,
                raw.height as usize,
                self.focus_metrics.edge_score,
                align_pos,
            ) {
                rgb = stacked.to_vec();
            }
        }

        // Preview-only Screen Transfer Function (STF) Display Stretch (never written to disk!)
        apply_display_stretch(&mut rgb, &mut self.display_stretch);

        // Preview-only Highlight Clipping Overlay (bright red on 255 pixels)
        // Applied strictly AFTER histogram/focus and NEVER written to disk.
        // Live camera preview canvas stays completely untinted in Night Vision modes
        // so the user can accurately judge planetary/lunar color balance!
        apply_preview_post_effects(&mut rgb, self.overlays.highlight_overexposed, false);

        // Preview-only Flip/Rotate
        let (disp_rgb, dw, dh) = transform_preview(
            &rgb,
            raw.width as usize,
            raw.height as usize,
            self.controls.flip_h,
            self.controls.flip_v,
            self.controls.rotate_deg,
        );

        let color_img = ColorImage::from_rgb([dw, dh], &disp_rgb);
        let tex_opts = if self.zoom_mode == ZoomMode::Pct200 || self.zoom_mode == ZoomMode::Pct400 {
            TextureOptions::NEAREST
        } else {
            TextureOptions::LINEAR
        };
        if let Some(ref mut handle) = self.preview_tex {
            handle.set(color_img, tex_opts);
        } else {
            self.preview_tex = Some(ctx.load_texture("live_preview", color_img, tex_opts));
        }
        self.preview_size = (dw, dh);
        let is_real_temp_backend = self
            .camera_mgr
            .selected_camera()
            .map(|c| {
                matches!(
                    c.connection,
                    ConnectionType::Indi
                        | ConnectionType::SdkZwo
                        | ConnectionType::SdkSvbony
                        | ConnectionType::SdkQhy
                        | ConnectionType::SdkPlayerOne
                        | ConnectionType::SdkToupTek
                )
            })
            .unwrap_or(false);
        self.telemetry.sensor_temp_c = if is_real_temp_backend {
            raw.sensor_temp_c.filter(|t| t.is_finite())
        } else {
            None
        };
        self.last_raw_frame = Some(raw);

        // Update display FPS
        self.disp_frame_count += 1;
        let dt = self.disp_fps_timer.elapsed().as_secs_f32();
        if dt >= 0.4 {
            self.telemetry.display_fps = self.disp_frame_count as f32 / dt;
            self.disp_frame_count = 0;
            self.disp_fps_timer = Instant::now();
        }
    }

    fn update_telemetry(&mut self) {
        let cap = self.capture_engine.snapshot_status();
        self.telemetry.acq_fps = self.camera_mgr.acq_fps();
        self.telemetry.dropped_frames = cap.dropped_frames;
        self.telemetry.ring_used_frames = cap.ring_used_frames;
        self.telemetry.ring_cap_frames = cap.ring_cap_frames;
        self.telemetry.ring_used_mb = cap.ring_used_mb;
        self.telemetry.ring_cap_mb = self.capture_settings.ring_buffer_mb as f32;
        self.telemetry.disk_write_mb_s = cap.disk_write_mb_s;
        self.telemetry.is_recording = cap.active;
        self.telemetry.recorded_frames = cap.recorded_frames;
        self.telemetry.record_elapsed_s = cap.elapsed_s;
        self.telemetry.batch_active = self.capture_engine.batch_active;
        self.telemetry.batch_current = self.capture_engine.batch_current;
        self.telemetry.batch_total = self.capture_engine.batch_total;
        self.telemetry.batch_wait_remaining_s = self.capture_engine.batch_wait_remaining_s();
        if let Some(f) = cap.last_file {
            if self.last_hook_triggered_file.as_deref() != Some(f.as_str()) {
                self.last_hook_triggered_file = Some(f.clone());
                let cam_name = self
                    .camera_mgr
                    .selected_camera()
                    .map(|c| c.name.as_str())
                    .unwrap_or("Unknown");
                self.plugin_mgr.trigger_post_capture_hooks(
                    &f,
                    &self.capture_settings.target_name,
                    cam_name,
                    &self.capture_settings.active_filter,
                );
            }
            self.telemetry.last_saved_file = Some(f);
        }
    }

    fn handle_screenshot_mode(&mut self, ctx: &egui::Context) {
        let Some(ref out_path) = self.screenshot_path.clone() else {
            return;
        };
        self.screenshot_frame_counter += 1;
        ctx.request_repaint_after(std::time::Duration::from_millis(10));

        // If already saved and viewport close is delayed by compositor/camera teardown, exit cleanly
        if self.screenshot_saved {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            if self
                .screenshot_saved_at
                .map(|t| t.elapsed() >= std::time::Duration::from_millis(400))
                .unwrap_or(false)
            {
                std::process::exit(0);
            }
            return;
        }

        // Check if screenshot event arrived
        let captured_img: Option<Arc<ColorImage>> = ctx.input(|i| {
            for ev in &i.raw.events {
                if let egui::Event::Screenshot { image, .. } = ev {
                    return Some(Arc::clone(image));
                }
            }
            None
        });

        if let Some(img) = captured_img {
            if let Some(parent) = out_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let write_ok = (|| -> std::io::Result<()> {
                let file = std::fs::File::create(out_path)?;
                let mut w = std::io::BufWriter::new(file);
                {
                    let mut enc = png::Encoder::new(&mut w, img.size[0] as u32, img.size[1] as u32);
                    enc.set_color(png::ColorType::Rgba);
                    enc.set_depth(png::BitDepth::Eight);
                    let mut writer = enc
                        .write_header()
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
                    let mut bytes = Vec::with_capacity(img.pixels.len() * 4);
                    for px in &img.pixels {
                        bytes.extend_from_slice(&px.to_array());
                    }
                    writer
                        .write_image_data(&bytes)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
                }
                std::io::Write::flush(&mut w)?;
                Ok(())
            })();

            if write_ok.is_ok() {
                self.screenshot_saved = true;
                self.screenshot_saved_at = Some(Instant::now());
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
        }

        // Draw ~120 frames (or at least 15 populated frames / 8s wall time under slow unfocused software rendering)
        let ready = self.screenshot_frame_counter >= 115
            || (self.screenshot_frame_counter >= 15
                && self.preview_tex.is_some()
                && self.screenshot_started_at.elapsed() >= std::time::Duration::from_secs(8));

        if ready
            && (!self.screenshot_requested
                || self.screenshot_frame_counter.saturating_sub(self.screenshot_last_req_frame) >= 12)
        {
            self.screenshot_requested = true;
            self.screenshot_last_req_frame = self.screenshot_frame_counter;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
        } else if self.screenshot_started_at.elapsed() >= std::time::Duration::from_secs(35) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            std::process::exit(1);
        }
    }

    fn toggle_recording(&mut self) {
        let is_rec = self.capture_engine.is_recording();
        let batch_active = self.capture_engine.batch_active;
        if is_rec || batch_active {
            self.capture_engine.stop_recording();
            self.seeing_monitor.paused_waiting = false;
            self.show_toast("Capture / Batch stopped & finalized cleanly");
        } else if let Some(cam) = self.camera_mgr.selected_camera().cloned() {
            self.seeing_monitor.skipped_frames = 0;
            self.seeing_monitor.paused_waiting = false;
            match self.capture_engine.start_recording(
                self.capture_settings.clone(),
                cam,
                self.controls.clone(),
                true,
            ) {
                Ok(path) => self.show_toast(format!(
                    "Recording -> {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )),
                Err(e) => self.show_toast(e),
            }
        }
    }

    fn take_snapshot(&mut self) {
        if let (Some(frame), Some(cam)) = (
            self.last_raw_frame.clone(),
            self.camera_mgr.selected_camera().cloned(),
        ) {
            match save_snapshot(&frame, &self.capture_settings, &cam, &self.controls) {
                Ok(path) => self.show_toast(format!(
                    "Snapshot saved: {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )),
                Err(e) => self.show_toast(e),
            }
        }
    }

    fn calibration_path(&self, kind: &str, w: u32, h: u32) -> PathBuf {
        let ext = if kind == "dark" { "adark" } else { "aflat" };
        PathBuf::from(&self.capture_settings.output_dir)
            .join("calibration")
            .join(format!("master_{}_{}x{}.{}", kind, w, h, ext))
    }

    fn handle_keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        // Strictly ignore field hotkeys whenever the user is typing in a text field or numeric editor
        if ctx.wants_keyboard_input() {
            return;
        }
        let mut toggle_rec = false;
        let mut do_snap = false;
        let mut toggle_align = false;
        let mut toggle_cutout = false;
        let mut set_zoom: Option<ZoomMode> = None;
        let mut toggle_nv = false;
        let mut esc = false;

        ctx.input(|i| {
            let no_mods = !i.modifiers.ctrl && !i.modifiers.alt && !i.modifiers.command;
            if no_mods {
                if i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::R) {
                    toggle_rec = true;
                }
                if i.key_pressed(egui::Key::S) {
                    do_snap = true;
                }
                if i.key_pressed(egui::Key::A) {
                    toggle_align = true;
                }
                if i.key_pressed(egui::Key::C) {
                    toggle_cutout = true;
                }
                if i.key_pressed(egui::Key::F) {
                    set_zoom = Some(ZoomMode::Fit);
                } else if i.key_pressed(egui::Key::Num1) {
                    set_zoom = Some(ZoomMode::Pct100);
                } else if i.key_pressed(egui::Key::Num2) {
                    set_zoom = Some(ZoomMode::Pct200);
                }
                if i.key_pressed(egui::Key::N) {
                    toggle_nv = true;
                }
                if i.key_pressed(egui::Key::Escape) {
                    esc = true;
                }
            }
        });

        if toggle_rec {
            self.toggle_recording();
        }
        if do_snap {
            self.take_snapshot();
        }
        if toggle_align {
            self.auto_center.auto_align = !self.auto_center.auto_align;
            self.show_toast(if self.auto_center.auto_align {
                "Planet Auto-Align: ON"
            } else {
                "Planet Auto-Align: OFF"
            });
        }
        if toggle_cutout {
            self.auto_center.cutout_enabled = !self.auto_center.cutout_enabled;
            self.show_toast(if self.auto_center.cutout_enabled {
                format!(
                    "CutOut Box: ON ({}x{})",
                    self.auto_center.cutout_w, self.auto_center.cutout_h
                )
            } else {
                "CutOut Box: OFF".into()
            });
        }
        if let Some(zm) = set_zoom {
            self.zoom_mode = zm;
            if zm == ZoomMode::Fit {
                self.pan_offset = Vec2::ZERO;
            }
            let lbl = match zm {
                ZoomMode::Fit => "Zoom: Fit to Window",
                ZoomMode::Pct100 => "Zoom: 100%",
                ZoomMode::Pct200 => "Zoom: 200%",
                _ => "Zoom updated",
            };
            self.show_toast(lbl);
        }
        if toggle_nv {
            self.plugin_mgr.active_theme_plugin_id = None;
            self.night_vision_mode = self.night_vision_mode.next();
            self.persist_app_config();
            let t = tr(self.language);
            self.show_toast(t.night_mode_label(self.night_vision_mode));
        }
        if esc {
            if self.show_plugins_modal {
                self.show_plugins_modal = false;
                self.pending_hook_approval = None;
            } else if self.show_credits_modal {
                self.show_credits_modal = false;
            } else if self.show_shortcuts_modal {
                self.show_shortcuts_modal = false;
            } else {
                self.roi_edit_mode = false;
                self.focus_roi_edit_mode = false;
                self.surface_tracker.pick_mode = false;
                self.collimation.click_to_center_mode = false;
            }
        }
    }

    fn render_shortcuts_modal(&mut self, ctx: &egui::Context, p: &AppPalette) {
        if !self.show_shortcuts_modal {
            return;
        }
        let t = tr(self.language);
        let mut open = self.show_shortcuts_modal;
        egui::Window::new(t.shortcuts_title)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(p.bg_panel)
                    .stroke(Stroke::new(1.2_f32, p.accent))
                    .rounding(Rounding::same(8.0))
                    .inner_margin(egui::Margin::same(14.0)),
            )
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(t.shortcuts_subtitle)
                        .size(11.0)
                        .color(p.text_muted),
                );
                ui.add_space(8.0);
                egui::Grid::new("shortcuts_grid")
                    .num_columns(2)
                    .spacing([18.0, 6.0])
                    .show(ui, |ui| {
                        for (key, desc) in [
                            ("Space / R", t.sc_rec),
                            ("S", t.sc_snap),
                            ("A", t.sc_align),
                            ("C", t.sc_cutout),
                            ("F", t.sc_fit),
                            ("1 / 2", t.sc_zoom),
                            ("N", t.sc_night),
                            ("Esc", t.sc_esc),
                        ] {
                            ui.label(RichText::new(key).monospace().strong().size(12.0).color(p.accent));
                            ui.label(RichText::new(desc).size(11.5).color(p.text_primary));
                            ui.end_row();
                        }
                    });
                ui.add_space(10.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(t.close).clicked() {
                        self.show_shortcuts_modal = false;
                    }
                });
            });
        if !open {
            self.show_shortcuts_modal = false;
        }
    }

    fn render_credits_modal(&mut self, ctx: &egui::Context, p: &AppPalette) {
        if !self.show_credits_modal {
            return;
        }
        let t = tr(self.language);

        // Subtle click-outside dimmer backdrop (never interrupts live camera preview!)
        let screen_rect = ctx.screen_rect();
        let backdrop = egui::Area::new(egui::Id::new("credits_backdrop"))
            .order(egui::Order::Middle)
            .fixed_pos(screen_rect.min)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen_rect.size(), Sense::click());
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 125));
                resp.clicked()
            });
        if backdrop.inner {
            self.show_credits_modal = false;
            return;
        }

        let mut open = self.show_credits_modal;
        egui::Window::new(t.menu_credits)
            .id(egui::Id::new("astrocap_credits_modal"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(400.0)
            .max_width(420.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(p.bg_panel)
                    .stroke(Stroke::new(1.3_f32, p.accent))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(egui::Margin::same(18.0)),
            )
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    let brand_tint = if p.night_vision { p.text_primary } else { Color32::WHITE };
                    if let Some(ref bt) = self.brand_textures {
                        let icon_tex = if p.night_vision { &bt.icon_mono } else { &bt.icon_color };
                        if let Some(tex) = icon_tex {
                            ui.add(
                                egui::Image::new((tex.id(), Vec2::new(68.0, 68.0)))
                                    .tint(brand_tint)
                                    .rounding(Rounding::same(12.0)),
                            );
                            ui.add_space(6.0);
                        }
                        let logo_tex = if p.night_vision { &bt.logo_mono } else { &bt.logo_color };
                        if let Some(tex) = logo_tex {
                            let h = 30.0f32;
                            let w = (h * bt.logo_aspect).clamp(96.0, 160.0);
                            ui.add(egui::Image::new((tex.id(), Vec2::new(w, h))).tint(brand_tint));
                            ui.add_space(4.0);
                        }
                    }

                    ui.label(
                        RichText::new("ASTROCAP")
                            .strong()
                            .size(16.0)
                            .color(p.accent),
                    );
                    ui.label(
                        RichText::new("v1.0.0")
                            .monospace()
                            .size(11.5)
                            .color(p.text_muted),
                    );
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(10.0);

                    ui.label(
                        RichText::new(t.credits_body)
                            .size(12.5)
                            .color(p.text_primary),
                    );
                    ui.add_space(12.0);

                    egui::Frame::none()
                        .fill(p.bg_card)
                        .rounding(Rounding::same(6.0))
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .inner_margin(egui::Margin::symmetric(14.0, 8.0))
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new(t.credits_author_lbl)
                                        .size(11.5)
                                        .color(p.text_muted),
                                );
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new("Matheus de Paula Wolf")
                                        .strong()
                                        .size(14.0)
                                        .color(p.accent),
                                );
                            });
                        });

                    ui.add_space(14.0);
                    let close_btn = egui::Button::new(RichText::new(t.close).strong().size(12.0))
                        .fill(p.accent_soft)
                        .stroke(Stroke::new(1.0_f32, p.accent));
                    if ui.add_sized([110.0, 28.0], close_btn).clicked() {
                        self.show_credits_modal = false;
                    }
                });
            });
        if !open {
            self.show_credits_modal = false;
        }
    }

    fn render_plugins_modal(&mut self, ctx: &egui::Context, p: &AppPalette) {
        if !self.show_plugins_modal {
            return;
        }
        let t = tr(self.language);

        let screen_rect = ctx.screen_rect();
        let backdrop = egui::Area::new(egui::Id::new("plugins_backdrop"))
            .order(egui::Order::Middle)
            .fixed_pos(screen_rect.min)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen_rect.size(), Sense::click());
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 125));
                resp.clicked()
            });
        if backdrop.inner {
            self.show_plugins_modal = false;
            self.pending_hook_approval = None;
            return;
        }

        let mut open = self.show_plugins_modal;
        egui::Window::new(t.plugins_title)
            .id(egui::Id::new("astrocap_plugins_modal"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .max_width(640.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(p.bg_panel)
                    .stroke(Stroke::new(1.3_f32, p.accent))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(egui::Margin::same(14.0)),
            )
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(self.plugin_mgr.plugins_dir.to_string_lossy().to_string())
                        .monospace()
                        .size(10.5)
                        .color(p.text_muted),
                );
                ui.add_space(6.0);

                // Top Action Bar: Install (.zip), Open Folder, Reload, Generate Example Plugins
                ui.horizontal_wrapped(|ui| {
                    let install_btn = egui::Button::new(RichText::new(t.plugins_install_zip).strong().size(11.5))
                        .fill(p.accent_soft)
                        .stroke(Stroke::new(1.0_f32, p.accent));
                    if ui.add(install_btn).clicked() {
                        let chosen = if !self.plugin_zip_path_edit.trim().is_empty() {
                            Some(PathBuf::from(self.plugin_zip_path_edit.trim()))
                        } else {
                            pick_zip_file_dialog()
                        };
                        if let Some(zp) = chosen {
                            match self.plugin_mgr.install_plugin_zip(&zp) {
                                Ok(msg) => {
                                    self.plugin_zip_path_edit.clear();
                                    self.sync_plugin_profiles();
                                    self.persist_app_config();
                                    self.show_toast(msg);
                                }
                                Err(e) => self.show_toast(e),
                            }
                        } else {
                            self.show_toast("Enter a .zip path or select a plugin .zip archive");
                        }
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.plugin_zip_path_edit)
                            .desired_width(175.0)
                            .hint_text(t.plugins_zip_hint),
                    );
                });

                ui.horizontal_wrapped(|ui| {
                    if ui.small_button(t.plugins_open_folder).clicked() {
                        self.plugin_mgr.open_plugins_folder();
                    }
                    if ui.small_button(t.plugins_reload).clicked() {
                        let map = self.plugin_mgr.enabled_map();
                        self.plugin_mgr.reload(&map);
                        self.sync_plugin_profiles();
                        self.show_toast(t.plugins_reload);
                    }
                    if ui.small_button(t.plugins_gen_example).clicked() {
                        match self.plugin_mgr.generate_example_plugins() {
                            Ok(n) => {
                                self.persist_app_config();
                                self.show_toast(format!("Generated {} example plugins", n));
                            }
                            Err(e) => self.show_toast(e),
                        }
                    }
                });

                // One-Time Third-Party Post-Capture Hook Script Security Confirmation Notice
                if let Some((ref pid, ref pname)) = self.pending_hook_approval.clone() {
                    ui.add_space(6.0);
                    egui::Frame::none()
                        .fill(Color32::from_rgba_unmultiplied(245, 158, 11, 38))
                        .rounding(Rounding::same(6.0))
                        .stroke(Stroke::new(1.2_f32, p.warn))
                        .inner_margin(egui::Margin::same(10.0))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("{} — {}", t.plugins_hook_sec_title, pname))
                                    .strong()
                                    .size(12.0)
                                    .color(p.warn),
                            );
                            ui.label(RichText::new(t.plugins_hook_sec_body).size(11.0).color(p.text_primary));
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                let ok_btn = egui::Button::new(
                                    RichText::new(t.plugins_approve_enable).strong().size(11.0),
                                )
                                .fill(p.accent_soft)
                                .stroke(Stroke::new(1.0_f32, p.accent));
                                if ui.add(ok_btn).clicked() {
                                    self.plugin_mgr.approve_hook(pid);
                                    if let Some(pl) = self.plugin_mgr.plugins.iter_mut().find(|x| x.manifest.id == *pid) {
                                        pl.enabled = true;
                                    }
                                    self.pending_hook_approval = None;
                                    self.persist_app_config();
                                }
                                if ui.button(t.plugins_cancel).clicked() {
                                    self.pending_hook_approval = None;
                                }
                            });
                        });
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                // Discovered Plugins List
                let mut config_dirty = false;
                let mut profiles_dirty = false;
                let mut hook_prompt: Option<(String, String)> = None;

                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    if self.plugin_mgr.plugins.is_empty() {
                        ui.label(RichText::new(t.plugins_empty).size(11.5).color(p.text_muted));
                    } else {
                        let approved_copy = self.plugin_mgr.approved_hooks.clone();
                        for pl in &mut self.plugin_mgr.plugins {
                            let badge_col = match pl.manifest.plugin_type {
                                PluginType::Theme => p.accent,
                                PluginType::Overlay => p.good,
                                PluginType::Profile => Color32::from_rgb(168, 85, 247),
                                PluginType::PostCaptureHook => p.warn,
                            };
                            egui::Frame::none()
                                .fill(p.bg_card)
                                .rounding(Rounding::same(6.0))
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if pl.enabled { p.accent } else { p.border },
                                ))
                                .inner_margin(egui::Margin::same(8.0))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        egui::Frame::none()
                                            .fill(Color32::from_rgba_unmultiplied(
                                                badge_col.r(),
                                                badge_col.g(),
                                                badge_col.b(),
                                                38,
                                            ))
                                            .rounding(Rounding::same(4.0))
                                            .stroke(Stroke::new(0.8_f32, badge_col))
                                            .inner_margin(egui::Margin::symmetric(5.0, 1.0))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(pl.manifest.plugin_type.badge())
                                                        .monospace()
                                                        .strong()
                                                        .size(9.5)
                                                        .color(badge_col),
                                                );
                                            });
                                        ui.label(
                                            RichText::new(&pl.manifest.name)
                                                .strong()
                                                .size(12.0)
                                                .color(p.text_primary),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "v{}  •  {} {}",
                                                pl.manifest.version, t.plugins_by, pl.manifest.author
                                            ))
                                            .size(10.5)
                                            .color(p.text_muted),
                                        );

                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            let mut en = pl.enabled;
                                            if ui.checkbox(&mut en, RichText::new(t.plugins_enable).size(11.0)).changed() {
                                                if en
                                                    && pl.manifest.plugin_type == PluginType::PostCaptureHook
                                                    && !approved_copy.iter().any(|a| a == &pl.manifest.id)
                                                {
                                                    hook_prompt = Some((
                                                        pl.manifest.id.clone(),
                                                        pl.manifest.name.clone(),
                                                    ));
                                                } else {
                                                    pl.enabled = en;
                                                    if pl.manifest.plugin_type == PluginType::Overlay {
                                                        pl.overlay_active = en;
                                                    }
                                                    config_dirty = true;
                                                    if pl.manifest.plugin_type == PluginType::Profile {
                                                        profiles_dirty = true;
                                                    }
                                                }
                                            }
                                        });
                                    });
                                    ui.label(
                                        RichText::new(&pl.manifest.description)
                                            .size(11.0)
                                            .color(p.text_muted),
                                    );
                                    if let Some(ref err) = pl.load_error {
                                        ui.label(RichText::new(err).size(10.0).color(p.danger));
                                    }
                                });
                            ui.add_space(4.0);
                        }
                    }
                });

                if let Some(hp) = hook_prompt {
                    self.pending_hook_approval = Some(hp);
                }
                if config_dirty {
                    if let Some(ref tid) = self.plugin_mgr.active_theme_plugin_id {
                        let ok = self.plugin_mgr.plugins.iter().any(|pl| pl.enabled && pl.manifest.id == *tid);
                        if !ok {
                            self.plugin_mgr.active_theme_plugin_id = None;
                        }
                    }
                    if profiles_dirty {
                        self.sync_plugin_profiles();
                    }
                    self.persist_app_config();
                }

                // Non-blocking Post-Capture Hook Output Log
                let logs = self.plugin_mgr.recent_hook_logs();
                if !logs.is_empty() {
                    ui.add_space(4.0);
                    ui.separator();
                    ui.label(RichText::new(t.plugins_hook_log_hdr).strong().size(10.5).color(p.accent));
                    egui::Frame::none()
                        .fill(p.bg_input)
                        .rounding(Rounding::same(4.0))
                        .stroke(Stroke::new(0.8_f32, p.border))
                        .inner_margin(egui::Margin::same(6.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for line in logs.iter().rev().take(4) {
                                ui.label(RichText::new(line).monospace().size(10.0).color(p.text_primary));
                            }
                        });
                }

                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(t.close).clicked() {
                        self.show_plugins_modal = false;
                        self.pending_hook_approval = None;
                    }
                });
            });
        if !open {
            self.show_plugins_modal = false;
            self.pending_hook_approval = None;
        }
    }
}

impl eframe::App for AstroCapApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let palette = apply_palette(ctx, self.active_app_palette());

        // Keep rendering continuously for live camera stream and unfocused --screenshot mode
        ctx.request_repaint();

        if self.brand_textures.is_none() {
            self.brand_textures = Some(BrandTextures::load(ctx));
        }

        self.handle_keyboard_shortcuts(ctx);
        self.process_incoming_frame(ctx);
        self.update_telemetry();

        // 1. Top Control Bar
        egui::TopBottomPanel::top("top_toolbar")
            .exact_height(46.0)
            .frame(
                egui::Frame::none()
                    .fill(palette.bg_panel)
                    .inner_margin(egui::Margin::symmetric(10.0, 6.0))
                    .stroke(Stroke::new(1.0_f32, palette.border)),
            )
            .show(ctx, |ui| {
                self.render_top_bar(ui, &palette);
            });

        // 2. Bottom Live Telemetry HUD Bar
        egui::TopBottomPanel::bottom("telemetry_hud")
            .exact_height(32.0)
            .frame(
                egui::Frame::none()
                    .fill(palette.bg_panel)
                    .inner_margin(egui::Margin::symmetric(10.0, 4.0))
                    .stroke(Stroke::new(1.0_f32, palette.border)),
            )
            .show(ctx, |ui| {
                self.render_telemetry_hud(ui, &palette);
            });

        // 3. Collapsible Right Sidebar (~20-23% of viewport width)
        if self.sidebar_open {
            egui::SidePanel::right("right_sidebar")
                .resizable(true)
                .default_width(336.0)
                .min_width(290.0)
                .max_width(430.0)
                .frame(
                    egui::Frame::none()
                        .fill(palette.bg_panel)
                        .inner_margin(egui::Margin::symmetric(8.0, 8.0))
                        .stroke(Stroke::new(1.0_f32, palette.border)),
                )
                .show(ctx, |ui| {
                    self.render_sidebar(ui, &palette);
                });
        }

        // 4. Main GPU-Accelerated Live Preview Canvas (or Dual-Monitor Detached Viewport)
        if !self.preview_detached {
            egui::CentralPanel::default()
                .frame(egui::Frame::none().fill(palette.bg_deep))
                .show(ctx, |ui| {
                    self.render_preview_canvas(ui, &palette);
                });
        } else {
            let t = tr(self.language);
            egui::CentralPanel::default()
                .frame(egui::Frame::none().fill(palette.bg_deep))
                .show(ctx, |ui| {
                    ui.centered_and_justified(|ui| {
                        egui::Frame::none()
                            .fill(palette.bg_card)
                            .rounding(Rounding::same(10.0))
                            .stroke(Stroke::new(1.2_f32, palette.accent))
                            .inner_margin(egui::Margin::same(22.0))
                            .show(ui, |ui| {
                                ui.set_max_width(420.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new(t.preview_detached_title)
                                            .strong()
                                            .size(15.0)
                                            .color(palette.accent),
                                    );
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(t.preview_detached_sub)
                                            .size(11.5)
                                            .color(palette.text_muted),
                                    );
                                    ui.add_space(12.0);
                                    let btn = egui::Button::new(
                                        RichText::new(t.reattach_preview_btn).strong().size(12.5),
                                    )
                                    .fill(palette.accent_soft)
                                    .stroke(Stroke::new(1.2_f32, palette.accent));
                                    if ui.add_sized([190.0, 32.0], btn).clicked() {
                                        self.preview_detached = false;
                                    }
                                });
                            });
                    });
                });

            // Render live preview seamlessly inside a separate resizable second-monitor window!
            let vp_id = egui::ViewportId::from_hash_of("astrocap_detached_preview");
            let mut vp_builder = egui::ViewportBuilder::default()
                .with_app_id("astrocap")
                .with_title("ASTROCAP — Live Preview (Dual Monitor)")
                .with_inner_size([1024.0, 768.0])
                .with_min_inner_size([480.0, 360.0])
                .with_resizable(true);
            if let Some(icon) = load_window_icon() {
                vp_builder = vp_builder.with_icon(Arc::new(icon));
            }
            let detached_pal = self.active_app_palette();
            ctx.show_viewport_immediate(vp_id, vp_builder, |vctx, _class| {
                let vp = apply_palette(vctx, detached_pal);
                vctx.request_repaint();
                egui::CentralPanel::default()
                    .frame(egui::Frame::none().fill(vp.bg_deep))
                    .show(vctx, |ui| {
                        self.render_preview_canvas(ui, &vp);
                    });
                if vctx.input(|i| i.viewport().close_requested()) {
                    self.preview_detached = false;
                }
            });
        }

        self.render_shortcuts_modal(ctx, &palette);
        self.render_credits_modal(ctx, &palette);
        self.render_plugins_modal(ctx, &palette);
        self.handle_screenshot_mode(ctx);
    }
}

impl AstroCapApp {
    fn select_camera_safely(&mut self, new_cam_idx: usize) {
        if new_cam_idx == self.camera_mgr.selected_idx {
            return;
        }
        // Prepare compatible controls (ROI & pixel format) BEFORE spawning the new camera stream.
        // Default V4L2 UVC cameras to YUYV 640x480 for rock-solid USB stability on open!
        if let Some(target_cam) = self.camera_mgr.cameras.get(new_cam_idx).cloned() {
            if target_cam.connection == ConnectionType::V4L2 {
                let (def_cs, (w, h)) = crate::camera::v4l2::default_v4l2_controls_for(&target_cam);
                self.controls.color_space = def_cs;
                self.controls.roi = RoiRect::centered(w, h, target_cam.max_width, target_cam.max_height);
            } else {
                self.controls.roi = RoiRect::centered(
                    self.controls.roi.width.min(target_cam.max_width),
                    self.controls.roi.height.min(target_cam.max_height),
                    target_cam.max_width,
                    target_cam.max_height,
                );
                if !target_cam.capabilities.supported_formats.is_empty()
                    && !target_cam.capabilities.supported_formats.contains(&self.controls.color_space)
                {
                    self.controls.color_space = target_cam.capabilities.supported_formats[0];
                }
            }
            self.camera_mgr.update_controls(&self.controls);
            self.camera_mgr.select_camera(new_cam_idx);
            self.telemetry.sensor_temp_c = None;
            self.show_toast(format!("[{}] {}", target_cam.connection.badge(), target_cam.name));
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui, p: &AppPalette) {
        let t = tr(self.language);
        ui.spacing_mut().item_spacing.x = 7.0;
        ui.horizontal_centered(|ui| {
            // 1. Horizontal ASTROCAP Brand Logo Only (square app icon is reserved exclusively for the OS window/taskbar icon)
            let brand_tint = if p.night_vision { p.text_primary } else { Color32::WHITE };
            ui.add_space(2.0);
            if let Some(ref bt) = self.brand_textures {
                let logo_tex = if p.night_vision { &bt.logo_mono } else { &bt.logo_color };
                if let Some(tex) = logo_tex {
                    let h = 27.0f32;
                    let w = (h * bt.logo_aspect).clamp(80.0, 136.0);
                    ui.add(egui::Image::new((tex.id(), Vec2::new(w, h))).tint(brand_tint));
                } else {
                    ui.label(RichText::new("ASTROCAP").strong().size(14.5).color(p.accent));
                }
            } else {
                ui.label(RichText::new("ASTROCAP").strong().size(14.5).color(p.accent));
            }
            ui.add_space(4.0);
            ui.separator();

            // 2. Classic "Tools" Dropdown Menu (Camera, Alignment & Overlays, Night Vision, Language)
            let tools_btn = egui::Button::new(
                RichText::new(format!("{} ▼", t.menu_tools))
                    .strong()
                    .size(12.0)
                    .color(p.text_primary),
            )
            .fill(p.bg_card)
            .stroke(Stroke::new(1.0_f32, p.border))
            .rounding(Rounding::same(6.0));

            egui::menu::menu_custom_button(ui, tools_btn, |ui| {
                style_classic_menu(ui, p, 228.0);

                // Camera Selection Submenu
                let mut pick_cam: Option<usize> = None;
                let mut do_refresh = false;
                ui.menu_button(
                    RichText::new(format!("▶  {}", t.menu_camera)).size(12.0),
                    |ui| {
                        style_classic_menu(ui, p, 275.0);
                        let mut sim_header_shown = false;
                        let has_real_hw = self.camera_mgr.cameras.iter().any(|c| !c.connection.is_simulator());
                        if has_real_hw {
                            ui.label(RichText::new(t.connected_hw_hdr).strong().size(10.0).color(p.accent));
                        }
                        for (idx, cam) in self.camera_mgr.cameras.iter().enumerate() {
                            if cam.connection.is_simulator() && !sim_header_shown {
                                sim_header_shown = true;
                                if has_real_hw {
                                    ui.separator();
                                }
                                ui.label(RichText::new(t.fallback_sim_hdr).strong().size(10.0).color(p.text_muted));
                            }
                            let active = idx == self.camera_mgr.selected_idx;
                            let lbl = format!("[{}] {}", cam.connection.badge(), cam.name);
                            if classic_menu_row(ui, p, MenuGlyph::Check(active), &lbl, "", active) {
                                pick_cam = Some(idx);
                                ui.close_menu();
                            }
                        }
                        ui.separator();
                        if classic_menu_row(ui, p, MenuGlyph::Refresh, t.menu_refresh_cameras, "", false) {
                            do_refresh = true;
                            ui.close_menu();
                        }
                    },
                );
                if let Some(idx) = pick_cam {
                    self.select_camera_safely(idx);
                }
                if do_refresh {
                    self.camera_mgr.refresh_cameras();
                    let real_cnt = self
                        .camera_mgr
                        .cameras
                        .iter()
                        .filter(|c| !c.connection.is_simulator())
                        .count();
                    self.show_toast(format!(
                        "V4L2: {} • DSLR: {} • INDI: {} • Total: {}",
                        self.camera_mgr.v4l2_count,
                        self.camera_mgr.dslr_status.detected_count,
                        self.camera_mgr.indi.discovered_cameras().len(),
                        real_cnt
                    ));
                }

                ui.separator();

                // Alignment & Overlays Submenu
                ui.menu_button(
                    RichText::new(format!("+  {}", t.menu_alignment)).size(12.0),
                    |ui| {
                        style_classic_menu(ui, p, 240.0);
                        if classic_menu_row(
                            ui,
                            p,
                            MenuGlyph::Check(self.auto_center.auto_align),
                            t.auto_align,
                            "A",
                            self.auto_center.auto_align,
                        ) {
                            self.auto_center.auto_align = !self.auto_center.auto_align;
                        }
                        if classic_menu_row(
                            ui,
                            p,
                            MenuGlyph::Check(self.auto_center.cutout_enabled),
                            t.cutout,
                            "C",
                            self.auto_center.cutout_enabled,
                        ) {
                            self.auto_center.cutout_enabled = !self.auto_center.cutout_enabled;
                        }
                        ui.separator();
                        let ch_on = self.overlays.enabled && self.overlays.crosshair;
                        if classic_menu_row(ui, p, MenuGlyph::Check(ch_on), t.ov_crosshair, "", ch_on) {
                            self.overlays.enabled = true;
                            self.overlays.crosshair = !self.overlays.crosshair;
                        }
                        let be_on = self.overlays.enabled && self.overlays.bullseye;
                        if classic_menu_row(ui, p, MenuGlyph::Check(be_on), t.ov_bullseye, "", be_on) {
                            self.overlays.enabled = true;
                            self.overlays.bullseye = !self.overlays.bullseye;
                        }
                        let gr_on = self.overlays.enabled && self.overlays.grid;
                        if classic_menu_row(ui, p, MenuGlyph::Check(gr_on), t.ov_grid, "", gr_on) {
                            self.overlays.enabled = true;
                            self.overlays.grid = !self.overlays.grid;
                        }
                        ui.separator();
                        let st_on = self.display_stretch.auto_stretch;
                        if classic_menu_row(ui, p, MenuGlyph::Check(st_on), t.auto_stretch_btn, "", st_on) {
                            if st_on {
                                self.display_stretch.reset();
                            } else {
                                self.display_stretch.auto_stretch = true;
                                self.display_stretch.enabled = true;
                            }
                        }
                        // Enabled Overlay Plugins (preview-only)
                        let has_ov_plugins = self
                            .plugin_mgr
                            .plugins
                            .iter()
                            .any(|pl| pl.enabled && matches!(pl.payload, Some(PluginPayload::Overlay(_))));
                        if has_ov_plugins {
                            ui.separator();
                            for pl in &mut self.plugin_mgr.plugins {
                                if pl.enabled && matches!(pl.payload, Some(PluginPayload::Overlay(_))) {
                                    let on = pl.overlay_active;
                                    if classic_menu_row(ui, p, MenuGlyph::Check(on), &pl.manifest.name, "", on) {
                                        pl.overlay_active = !on;
                                    }
                                }
                            }
                        }
                    },
                );

                // Planetary Live Stack quick toggle (also in Assist tab)
                let ls_on = self.live_stacker.enabled;
                if classic_menu_row(ui, p, MenuGlyph::Check(ls_on), t.enable_live_stack, "", ls_on) {
                    self.live_stacker.enabled = !ls_on;
                    if self.live_stacker.enabled {
                        self.live_stacker.reset();
                        self.sidebar_open = true;
                        self.active_tab = SidebarTab::Assist;
                    }
                    ui.close_menu();
                }

                // Guided Polar Alignment Assistant quick launcher (also in Assist tab)
                let pa_on = self.polar_align.enabled;
                if classic_menu_row(ui, p, MenuGlyph::Check(pa_on), t.menu_polar_align, "", pa_on) {
                    self.polar_align.enabled = !pa_on;
                    if self.polar_align.enabled {
                        self.sidebar_open = true;
                        self.active_tab = SidebarTab::Assist;
                    }
                    ui.close_menu();
                }

                // Optical Collimation Assistant quick launcher (Newtonian / Mak / SCT)
                let coll_on = self.collimation.enabled;
                if classic_menu_row(ui, p, MenuGlyph::Check(coll_on), t.menu_collimation, "", coll_on) {
                    self.collimation.enabled = !coll_on;
                    if self.collimation.enabled {
                        self.sidebar_open = true;
                        self.active_tab = SidebarTab::Assist;
                    }
                    ui.close_menu();
                }

                // Lunar & Solar Mosaic Planner quick launcher (also in Capture tab)
                let mo_on = self.mosaic.open || self.mosaic.is_active();
                if classic_menu_row(ui, p, MenuGlyph::Check(mo_on), t.menu_mosaic_planner, "", mo_on) {
                    self.mosaic.open = !self.mosaic.open;
                    if self.mosaic.open {
                        self.sidebar_open = true;
                        self.active_tab = SidebarTab::Capture;
                    }
                    ui.close_menu();
                }

                // Dual-Monitor Detachable Live Preview toggle
                if classic_menu_row(
                    ui,
                    p,
                    MenuGlyph::Check(self.preview_detached),
                    t.menu_detach_preview,
                    "",
                    self.preview_detached,
                ) {
                    self.preview_detached = !self.preview_detached;
                    ui.close_menu();
                }

                ui.separator();

                // Night Vision Submenu (Off / Red / Amber / Purple + Enabled Theme Plugins + shortcut N)
                let theme_plugins = self.plugin_mgr.enabled_theme_plugins();
                ui.menu_button(
                    RichText::new(format!("*  {}  [N]", t.menu_night_vision)).size(12.0),
                    |ui| {
                        style_classic_menu(ui, p, 230.0);
                        for mode in NightVisionMode::ALL {
                            let active = self.plugin_mgr.active_theme_plugin_id.is_none()
                                && self.night_vision_mode == mode;
                            if classic_menu_row(
                                ui,
                                p,
                                MenuGlyph::Radio(active),
                                t.night_mode_label(mode),
                                if mode == NightVisionMode::Off { "" } else { "N" },
                                active,
                            ) {
                                self.plugin_mgr.active_theme_plugin_id = None;
                                self.night_vision_mode = mode;
                                self.persist_app_config();
                                self.show_toast(t.night_mode_label(mode));
                                ui.close_menu();
                            }
                        }
                        if !theme_plugins.is_empty() {
                            ui.separator();
                            for (tid, tname) in &theme_plugins {
                                let active = self.plugin_mgr.active_theme_plugin_id.as_deref() == Some(tid.as_str());
                                if classic_menu_row(ui, p, MenuGlyph::Radio(active), tname, "", active) {
                                    self.plugin_mgr.active_theme_plugin_id = Some(tid.clone());
                                    self.persist_app_config();
                                    self.show_toast(tname.clone());
                                    ui.close_menu();
                                }
                            }
                        }
                    },
                );

                // Language Submenu (EN / PT-BR / JA)
                ui.menu_button(
                    RichText::new(format!("A  {}", t.menu_language)).size(12.0),
                    |ui| {
                        style_classic_menu(ui, p, 200.0);
                        for lang in Language::ALL {
                            let active = self.language == lang;
                            if classic_menu_row(
                                ui,
                                p,
                                MenuGlyph::Radio(active),
                                lang.full_label(),
                                lang.short_label(),
                                active,
                            ) {
                                self.language = lang;
                                self.persist_app_config();
                                self.show_toast(lang.full_label());
                                ui.close_menu();
                            }
                        }
                    },
                );

                ui.separator();

                // Keyboard Shortcuts Modal launcher
                if classic_menu_row(ui, p, MenuGlyph::Help, t.menu_shortcuts, "?", self.show_shortcuts_modal) {
                    self.show_shortcuts_modal = !self.show_shortcuts_modal;
                    ui.close_menu();
                }

                // Community Plugin Manager launcher (above Credits)
                if classic_menu_row(ui, p, MenuGlyph::Refresh, t.menu_plugins, "", self.show_plugins_modal) {
                    self.show_plugins_modal = true;
                    ui.close_menu();
                }

                ui.separator();

                // Credits Modal launcher (very bottom of Tools dropdown)
                if classic_menu_row(ui, p, MenuGlyph::Info, t.menu_credits, "", self.show_credits_modal) {
                    self.show_credits_modal = true;
                    ui.close_menu();
                }
            });

            // 3. Classic "Zoom / Fit" Dropdown Menu
            let zoom_btn_label = match self.zoom_mode {
                ZoomMode::Fit => format!("{} ▼", t.fit),
                ZoomMode::Pct50 => "50% ▼".into(),
                ZoomMode::Pct100 => "100% ▼".into(),
                ZoomMode::Pct200 => "200% ▼".into(),
                ZoomMode::Pct400 => "400% ▼".into(),
                ZoomMode::Custom => format!("{:.0}% ▼", self.zoom_custom * 100.0),
            };
            let zoom_btn = egui::Button::new(
                RichText::new(zoom_btn_label)
                    .strong()
                    .size(12.0)
                    .color(if self.roi_edit_mode { p.accent } else { p.text_primary }),
            )
            .fill(if self.roi_edit_mode { p.accent_soft } else { p.bg_card })
            .stroke(Stroke::new(1.0_f32, if self.roi_edit_mode { p.accent } else { p.border }))
            .rounding(Rounding::same(6.0));

            egui::menu::menu_custom_button(ui, zoom_btn, |ui| {
                style_classic_menu(ui, p, 205.0);
                let is_fit = self.zoom_mode == ZoomMode::Fit;
                if classic_menu_row(ui, p, MenuGlyph::Radio(is_fit), t.menu_fit_window, "F", is_fit) {
                    self.zoom_mode = ZoomMode::Fit;
                    self.pan_offset = Vec2::ZERO;
                    ui.close_menu();
                }
                ui.separator();
                for (lbl, zm, sc) in [
                    ("50%", ZoomMode::Pct50, ""),
                    ("100%", ZoomMode::Pct100, "1"),
                    ("200%", ZoomMode::Pct200, "2"),
                    ("400%", ZoomMode::Pct400, ""),
                ] {
                    let active = self.zoom_mode == zm;
                    if classic_menu_row(ui, p, MenuGlyph::Radio(active), lbl, sc, active) {
                        self.zoom_mode = zm;
                        ui.close_menu();
                    }
                }
                ui.separator();
                if classic_menu_row(
                    ui,
                    p,
                    MenuGlyph::Check(self.roi_edit_mode),
                    t.menu_roi_box,
                    "",
                    self.roi_edit_mode,
                ) {
                    self.roi_edit_mode = !self.roi_edit_mode;
                    if self.roi_edit_mode {
                        self.focus_roi_edit_mode = false;
                        self.surface_tracker.pick_mode = false;
                        self.collimation.click_to_center_mode = false;
                    }
                    ui.close_menu();
                }
            });

            ui.separator();

            // 4. High-Frequency Capture Essentials: REC & Snap
            let is_rec = self.capture_engine.is_recording();
            let batch_active = self.capture_engine.batch_active;
            let rec_btn = if is_rec {
                egui::Button::new(RichText::new(t.stop_rec).strong().color(Color32::WHITE))
                    .fill(p.rec_red)
            } else if batch_active {
                egui::Button::new(RichText::new(t.stop_batch_short).strong().color(Color32::WHITE))
                    .fill(p.rec_red)
            } else {
                egui::Button::new(RichText::new(t.rec).strong().color(Color32::WHITE))
                    .fill(p.rec_red)
            };
            if ui
                .add_sized([if is_rec || batch_active { 88.0 } else { 68.0 }, 28.0], rec_btn)
                .on_hover_text(t.rec_tip)
                .clicked()
            {
                self.toggle_recording();
            }

            if ui
                .add_sized([58.0, 28.0], egui::Button::new(RichText::new(t.snap).size(12.0)))
                .on_hover_text(t.snap_tip)
                .clicked()
            {
                self.take_snapshot();
            }

            ui.separator();

            // 5. Active Target Selector & Capture Limit Indicator
            let mut chosen_profile: Option<TargetProfile> = None;
            let sel_txt = if self.is_custom_target {
                t.target_hint.to_string()
            } else {
                self.active_profile_name.clone()
            };
            egui::ComboBox::from_id_salt("top_target_profile")
                .width(92.0)
                .selected_text(RichText::new(sel_txt).strong().size(12.0))
                .show_ui(ui, |ui| {
                    for prof in &self.profiles {
                        let is_sel = !self.is_custom_target && self.active_profile_name == prof.name;
                        if ui.selectable_label(is_sel, &prof.name).clicked() {
                            chosen_profile = Some(prof.clone());
                        }
                    }
                    ui.separator();
                    if ui.selectable_label(self.is_custom_target, t.custom_ellipsis).clicked() {
                        self.is_custom_target = true;
                    }
                });
            if let Some(p_sel) = chosen_profile {
                self.apply_target_profile(p_sel);
            }
            if self.is_custom_target {
                ui.add(
                    egui::TextEdit::singleline(&mut self.capture_settings.target_name)
                        .desired_width(80.0)
                        .hint_text(t.target_hint),
                );
            }

            // Capture Limit Indicator Pill (click to jump directly to Capture tab!)
            let limit_lbl = match self.capture_settings.limit {
                CaptureLimit::Unlimited => t.unlimited.to_string(),
                CaptureLimit::Seconds(s) => format!("{}s", s),
                CaptureLimit::Frames(f) => format!("{}f", f),
            };
            let limit_pill = egui::Button::new(
                RichText::new(format!("{} • {}", self.capture_settings.format.short_label(), limit_lbl))
                    .monospace()
                    .size(11.0)
                    .color(p.accent),
            )
            .fill(p.bg_input)
            .stroke(Stroke::new(1.0_f32, p.border))
            .rounding(Rounding::same(5.0));
            if ui
                .add(limit_pill)
                .on_hover_text(t.card_capture_limit)
                .clicked()
            {
                self.sidebar_open = true;
                self.active_tab = SidebarTab::Capture;
            }

            if ui
                .small_button(t.save)
                .on_hover_text(t.save_profile_tip)
                .clicked()
            {
                let name = if self.is_custom_target {
                    let tn = self.capture_settings.target_name.trim().to_string();
                    if tn.is_empty() { "Custom".into() } else { tn }
                } else {
                    self.active_profile_name.clone()
                };
                self.save_current_to_profile(name);
            }

            // 6. Right-aligned Active Camera Pill + Side Panel Toggle
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let sb_lbl = if self.sidebar_open { t.panel_hide } else { t.panel_show };
                let sb_btn = egui::Button::new(RichText::new(sb_lbl).strong().size(11.5))
                    .fill(if self.sidebar_open { p.accent_soft } else { p.bg_card })
                    .stroke(Stroke::new(1.0_f32, if self.sidebar_open { p.accent } else { p.border }));
                if ui.add(sb_btn).clicked() {
                    self.sidebar_open = !self.sidebar_open;
                }

                if let Some(cam) = self.camera_mgr.selected_camera() {
                    let badge_txt = format!("[{}] {}", cam.connection.badge(), cam.name);
                    egui::Frame::none()
                        .fill(p.bg_input)
                        .rounding(Rounding::same(5.0))
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .inner_margin(egui::Margin::symmetric(8.0, 3.0))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(badge_txt)
                                    .size(11.0)
                                    .color(p.text_muted),
                            );
                        });
                }
            });
        });
    }

    fn render_preview_canvas(&mut self, ui: &mut egui::Ui, p: &AppPalette) {
        let avail_rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(avail_rect, Sense::click_and_drag());
        let painter = ui.painter_at(avail_rect);

        // Background
        painter.rect_filled(avail_rect, 0.0, p.bg_deep);

        let (img_w, img_h) = (self.preview_size.0.max(1) as f32, self.preview_size.1.max(1) as f32);

        // Mouse wheel smooth digital zoom
        if response.hovered() {
            let scroll = ui.input(|i| i.raw_scroll_delta.y);
            if scroll.abs() > 0.5 {
                let cur_scale = self.effective_zoom(avail_rect, img_w, img_h);
                let factor = if scroll > 0.0 { 1.12 } else { 1.0 / 1.12 };
                self.zoom_custom = (cur_scale * factor).clamp(0.2, 8.0);
                self.zoom_mode = ZoomMode::Custom;
            }
        }

        let scale = self.effective_zoom(avail_rect, img_w, img_h);
        let disp_size = Vec2::new(img_w * scale, img_h * scale);

        // Auto-Align (Preview Stabilization): shift canvas so tracked planet stays dead-center!
        let align_shift = if self.auto_center.auto_align && self.auto_center.has_valid_centroid {
            Vec2::new(
                (img_w * 0.5 - self.auto_center.centroid_x) * scale,
                (img_h * 0.5 - self.auto_center.centroid_y) * scale,
            )
        } else {
            Vec2::ZERO
        };

        let center = avail_rect.center() + self.pan_offset + align_shift;
        let img_rect = Rect::from_center_size(center, disp_size);

        // Handle Canvas Interaction: Pan vs Interactive ROI Draw / Drag
        let max_sensor = self
            .camera_mgr
            .selected_camera()
            .map(|c| (c.max_width, c.max_height))
            .unwrap_or((1280, 960));

        if !self.roi_edit_mode
            && !self.focus_roi_edit_mode
            && !self.surface_tracker.pick_mode
            && !self.collimation.click_to_center_mode
        {
            if response.dragged() {
                self.pan_offset += response.drag_delta();
            }
            if response.double_clicked() {
                self.zoom_mode = ZoomMode::Fit;
                self.pan_offset = Vec2::ZERO;
            }
        } else if self.collimation.click_to_center_mode {
            if response.clicked() {
                if let Some(pos) = response.interact_pointer_pos() {
                    if img_rect.contains(pos) {
                        let px = (pos.x - img_rect.min.x) / scale;
                        let py = (pos.y - img_rect.min.y) / scale;
                        self.collimation.center_offset_x = px - img_w * 0.5;
                        self.collimation.center_offset_y = py - img_h * 0.5;
                        self.collimation.click_to_center_mode = false;
                        self.show_toast(format!(
                            "Collimation center set ({:+.0}, {:+.0} px)",
                            self.collimation.center_offset_x, self.collimation.center_offset_y
                        ));
                    }
                }
            }
        } else if self.surface_tracker.pick_mode {
            // Interactive Lunar Crater / Sunspot Surface Anchor click or box-drag
            let (dw, dh) = self.last_decoded_dims;
            if response.drag_started() {
                if let Some(pos) = response.interact_pointer_pos() {
                    self.surface_drag_start = Some(pos);
                    self.surface_drag_current = Some(pos);
                }
            } else if response.dragged() {
                if let Some(pos) = response.interact_pointer_pos() {
                    self.surface_drag_current = Some(pos);
                }
            } else if response.drag_stopped() {
                if let (Some(p0), Some(p1)) = (self.surface_drag_start.take(), self.surface_drag_current.take()) {
                    let r = Rect::from_two_pos(p0, p1).intersect(img_rect);
                    if dw > 24 && dh > 24 && r.width() > 6.0 && r.height() > 6.0 {
                        let cx = ((r.center().x - img_rect.min.x) / scale).clamp(0.0, dw as f32 - 1.0);
                        let cy = ((r.center().y - img_rect.min.y) / scale).clamp(0.0, dh as f32 - 1.0);
                        let pw = (r.width() / scale).round().clamp(16.0, 64.0) as usize;
                        let ph = (r.height() / scale).round().clamp(16.0, 64.0) as usize;
                        if self.surface_tracker.set_anchor_from_rgb(&self.last_decoded_rgb, dw, dh, cx, cy, pw, ph) {
                            self.surface_tracker.mode = TrackingMode::SurfaceFeature;
                            self.surface_tracker.pick_mode = false;
                            self.show_toast(format!("Surface anchor locked @ ({:.0}, {:.0})", cx, cy));
                        } else {
                            self.show_toast("Low contrast area — pick a crater rim or sunspot");
                        }
                    }
                }
            } else if response.clicked() {
                if let Some(pos) = response.interact_pointer_pos() {
                    if dw > 24 && dh > 24 && img_rect.contains(pos) {
                        let cx = ((pos.x - img_rect.min.x) / scale).clamp(0.0, dw as f32 - 1.0);
                        let cy = ((pos.y - img_rect.min.y) / scale).clamp(0.0, dh as f32 - 1.0);
                        if self.surface_tracker.set_anchor_from_rgb(&self.last_decoded_rgb, dw, dh, cx, cy, 32, 32) {
                            self.surface_tracker.mode = TrackingMode::SurfaceFeature;
                            self.surface_tracker.pick_mode = false;
                            self.show_toast(format!("Surface anchor locked @ ({:.0}, {:.0})", cx, cy));
                        } else {
                            self.show_toast("Low contrast area — click a crater rim or sunspot");
                        }
                    }
                }
            }
        } else if self.focus_roi_edit_mode {
            // Interactive Focus ROI box draw on live preview canvas
            if response.drag_started() {
                if let Some(pos) = response.interact_pointer_pos() {
                    self.focus_drag_start = Some(pos);
                    self.focus_drag_current = Some(pos);
                }
            } else if response.dragged() {
                if let Some(pos) = response.interact_pointer_pos() {
                    self.focus_drag_current = Some(pos);
                }
            } else if response.drag_stopped() {
                if let (Some(p0), Some(p1)) = (self.focus_drag_start.take(), self.focus_drag_current.take()) {
                    let r = Rect::from_two_pos(p0, p1).intersect(img_rect);
                    if r.width() > 12.0 && r.height() > 12.0 {
                        let fw = self.preview_size.0.max(16) as u32;
                        let fh = self.preview_size.1.max(16) as u32;
                        let fx = ((r.min.x - img_rect.min.x) / scale).clamp(0.0, (fw - 16) as f32) as u32;
                        let fy = ((r.min.y - img_rect.min.y) / scale).clamp(0.0, (fh - 16) as f32) as u32;
                        let rw = (r.width() / scale).clamp(16.0, (fw - fx) as f32) as u32;
                        let rh = (r.height() / scale).clamp(16.0, (fh - fy) as f32) as u32;
                        self.focus_roi = Some(RoiRect { x: fx, y: fy, width: rw, height: rh });
                        reset_focus_peak(&mut self.focus_metrics);
                        self.focus_roi_edit_mode = false;
                        self.show_toast(format!("Focus ROI set to {}x{} @ ({},{})", rw, rh, fx, fy));
                    }
                }
            }
        } else {
            // Interactive ROI draw or drag-to-pan ROI across sensor
            if response.drag_started() {
                if let Some(pos) = response.interact_pointer_pos() {
                    if ui.input(|i| i.modifiers.shift) {
                        self.roi_panning = true;
                        self.roi_pan_origin = Some((pos, self.controls.roi));
                    } else {
                        self.roi_drag_start = Some(pos);
                        self.roi_drag_current = Some(pos);
                    }
                }
            } else if response.dragged() {
                if let Some(pos) = response.interact_pointer_pos() {
                    if self.roi_panning {
                        if let Some((orig_pos, orig_roi)) = self.roi_pan_origin {
                            let d = (pos - orig_pos) / scale.max(0.1);
                            let nx = (orig_roi.x as f32 + d.x).max(0.0) as u32;
                            let ny = (orig_roi.y as f32 + d.y).max(0.0) as u32;
                            self.controls.roi = RoiRect {
                                x: nx,
                                y: ny,
                                width: orig_roi.width,
                                height: orig_roi.height,
                            }
                            .clamped(max_sensor.0, max_sensor.1);
                            self.camera_mgr.update_controls(&self.controls);
                        }
                    } else {
                        self.roi_drag_current = Some(pos);
                    }
                }
            } else if response.drag_stopped() {
                if self.roi_panning {
                    self.roi_panning = false;
                    self.roi_pan_origin = None;
                } else if let (Some(p0), Some(p1)) = (self.roi_drag_start.take(), self.roi_drag_current.take()) {
                    let r = Rect::from_two_pos(p0, p1).intersect(img_rect);
                    if r.width() > 16.0 && r.height() > 16.0 {
                        let bin = self.controls.binning.max(1) as f32;
                        let rel_x = ((r.min.x - img_rect.min.x) / scale) * bin;
                        let rel_y = ((r.min.y - img_rect.min.y) / scale) * bin;
                        let rel_w = (r.width() / scale) * bin;
                        let rel_h = (r.height() / scale) * bin;
                        self.controls.roi = RoiRect {
                            x: self.controls.roi.x + rel_x.max(0.0) as u32,
                            y: self.controls.roi.y + rel_y.max(0.0) as u32,
                            width: rel_w.max(64.0) as u32,
                            height: rel_h.max(64.0) as u32,
                        }
                        .clamped(max_sensor.0, max_sensor.1);
                        self.camera_mgr.update_controls(&self.controls);
                        self.show_toast(format!(
                            "ROI set to {}x{} @ ({},{})",
                            self.controls.roi.width,
                            self.controls.roi.height,
                            self.controls.roi.x,
                            self.controls.roi.y
                        ));
                    }
                }
            }
        }

        // Draw Live Frame Texture or Clear Hardware/GVFS Error State
        let t = tr(self.language);
        if let Some(ref err_msg) = self.camera_mgr.stream_error() {
            let box_r = Rect::from_center_size(avail_rect.center(), Vec2::new(620.0, 128.0));
            painter.rect_filled(box_r, Rounding::same(8.0), p.bg_card);
            painter.rect_stroke(box_r, Rounding::same(8.0), Stroke::new(1.5_f32, p.danger));
            let err_copy = err_msg.clone();
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(box_r.shrink(14.0)), |ui| {
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(t.hw_notice_title).strong().size(14.0).color(p.danger));
                    ui.add_space(6.0);
                    ui.label(RichText::new(&err_copy).size(11.5).color(p.text_primary));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(t.retry_camera).clicked() {
                            self.camera_mgr.open_selected();
                        }
                        if ui.button(t.release_gvfs).clicked() {
                            let m = crate::camera::dslr::release_gvfs_gphoto2();
                            self.camera_mgr.refresh_cameras();
                            self.show_toast(m);
                        }
                    });
                });
            });
        } else if let Some(ref tex) = self.preview_tex {
            painter.image(
                tex.id(),
                img_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
            painter.rect_stroke(img_rect, 0.0, Stroke::new(1.0_f32, p.border));
        } else {
            painter.text(
                avail_rect.center(),
                egui::Align2::CENTER_CENTER,
                t.waiting_stream,
                egui::FontId::proportional(16.0),
                p.text_muted,
            );
        }

        // Alignment & Collimation Overlays (strictly preview-only — never written to disk!)
        if self.overlays.enabled {
            let alpha = ((self.overlays.opacity_pct / 100.0).clamp(0.10, 1.0) * 255.0) as u8;
            let (or, og, ob) = if p.night_vision {
                (p.accent.r(), p.accent.g(), p.accent.b())
            } else {
                self.overlays.color.rgb()
            };
            let ov_col = Color32::from_rgba_unmultiplied(or, og, ob, alpha);

            // Grid / Rule of Thirds (3x3 primary lines + subtle 6x6 mosaic subdivisions)
            if self.overlays.grid {
                let sub_col = Color32::from_rgba_unmultiplied(or, og, ob, (alpha as f32 * 0.40) as u8);
                for c in 1..6 {
                    let x = img_rect.min.x + img_rect.width() * (c as f32 / 6.0);
                    let is_third = c == 2 || c == 4;
                    painter.line_segment(
                        [Pos2::new(x, img_rect.min.y), Pos2::new(x, img_rect.max.y)],
                        Stroke::new(if is_third { 1.1_f32 } else { 0.7_f32 }, if is_third { ov_col } else { sub_col }),
                    );
                }
                for r in 1..6 {
                    let y = img_rect.min.y + img_rect.height() * (r as f32 / 6.0);
                    let is_third = r == 2 || r == 4;
                    painter.line_segment(
                        [Pos2::new(img_rect.min.x, y), Pos2::new(img_rect.max.x, y)],
                        Stroke::new(if is_third { 1.1_f32 } else { 0.7_f32 }, if is_third { ov_col } else { sub_col }),
                    );
                }
            }
            // Center Crosshair (classic reticle lines)
            if self.overlays.crosshair {
                let c = img_rect.center();
                let gap = 14.0;
                painter.line_segment([Pos2::new(img_rect.min.x, c.y), Pos2::new(c.x - gap, c.y)], Stroke::new(1.1_f32, ov_col));
                painter.line_segment([Pos2::new(c.x + gap, c.y), Pos2::new(img_rect.max.x, c.y)], Stroke::new(1.1_f32, ov_col));
                painter.line_segment([Pos2::new(c.x, img_rect.min.y), Pos2::new(c.x, c.y - gap)], Stroke::new(1.1_f32, ov_col));
                painter.line_segment([Pos2::new(c.x, c.y + gap), Pos2::new(c.x, img_rect.max.y)], Stroke::new(1.1_f32, ov_col));
                painter.circle_stroke(c, 8.0, Stroke::new(1.1_f32, ov_col));
            }
            // Concentric Bullseye Circles (centering & collimation checks)
            if self.overlays.bullseye {
                let c = img_rect.center();
                let base = img_rect.width().min(img_rect.height()) * 0.085;
                for ring in 1..=5 {
                    painter.circle_stroke(c, base * ring as f32, Stroke::new(1.0_f32, ov_col));
                }
            }
        }

        // Phase 10: Preview-Only Community Overlay Plugins (SVG / Geometric JSON — never recorded!)
        let active_plugin_overlays = self.plugin_mgr.active_overlay_shapes();
        if !active_plugin_overlays.is_empty() {
            let min_dim = img_rect.width().min(img_rect.height());
            for shapes in active_plugin_overlays {
                for shape in shapes {
                    let resolve_col = |c: Option<Color32>| -> Color32 {
                        if p.night_vision {
                            p.accent
                        } else {
                            c.unwrap_or(p.accent)
                        }
                    };
                    match shape {
                        OverlayShape::Line { x1, y1, x2, y2, color, stroke } => {
                            let a = Pos2::new(img_rect.min.x + x1 * img_rect.width(), img_rect.min.y + y1 * img_rect.height());
                            let b = Pos2::new(img_rect.min.x + x2 * img_rect.width(), img_rect.min.y + y2 * img_rect.height());
                            painter.line_segment([a, b], Stroke::new(*stroke, resolve_col(*color)));
                        }
                        OverlayShape::Circle { cx, cy, r, color, stroke } => {
                            let c = Pos2::new(img_rect.min.x + cx * img_rect.width(), img_rect.min.y + cy * img_rect.height());
                            painter.circle_stroke(c, r * min_dim, Stroke::new(*stroke, resolve_col(*color)));
                        }
                        OverlayShape::Rect { x, y, w, h, color, stroke } => {
                            let r = Rect::from_min_size(
                                Pos2::new(img_rect.min.x + x * img_rect.width(), img_rect.min.y + y * img_rect.height()),
                                Vec2::new(w * img_rect.width(), h * img_rect.height()),
                            );
                            painter.rect_stroke(r, 0.0, Stroke::new(*stroke, resolve_col(*color)));
                        }
                        OverlayShape::Text { x, y, label, color } => {
                            let pos = Pos2::new(img_rect.min.x + x * img_rect.width(), img_rect.min.y + y * img_rect.height());
                            painter.text(pos, egui::Align2::LEFT_TOP, label, egui::FontId::monospace(11.0), resolve_col(*color));
                        }
                    }
                }
            }
        }

        // Planet Auto-Align / CutOut Subtle Dashed Tracking Box Overlay
        if self.auto_center.tracking_active() && (self.auto_center.locked || self.auto_center.holding_last || self.auto_center.cutout_enabled) {
            if let Some(cut) = self.auto_center.cutout_rect {
                let r = Rect::from_min_size(
                    Pos2::new(
                        img_rect.min.x + cut.x as f32 * scale,
                        img_rect.min.y + cut.y as f32 * scale,
                    ),
                    Vec2::new(cut.width as f32 * scale, cut.height as f32 * scale),
                );
                let col = if self.auto_center.holding_last {
                    p.warn
                } else if p.night_vision {
                    p.danger
                } else {
                    p.good
                };
                draw_dashed_rect(&painter, r, 7.0, 5.0, Stroke::new(1.4_f32, col.linear_multiply(0.9)));
                let cp = Pos2::new(
                    img_rect.min.x + self.auto_center.centroid_x * scale,
                    img_rect.min.y + self.auto_center.centroid_y * scale,
                );
                painter.line_segment([cp - Vec2::new(8.0, 0.0), cp + Vec2::new(8.0, 0.0)], Stroke::new(1.2_f32, col));
                painter.line_segment([cp - Vec2::new(0.0, 8.0), cp + Vec2::new(0.0, 8.0)], Stroke::new(1.2_f32, col));
                let mode_tag = match (self.auto_center.auto_align, self.auto_center.cutout_enabled, self.auto_center.holding_last) {
                    (_, true, true) => format!("CUTOUT {}x{} (HOLD)", cut.width, cut.height),
                    (true, true, false) => format!("ALIGN + CUTOUT {}x{}", cut.width, cut.height),
                    (false, true, false) => format!("CUTOUT {}x{}", cut.width, cut.height),
                    (true, false, true) => "AUTO-ALIGN (HOLD)".into(),
                    (true, false, false) => "AUTO-ALIGN LOCKED".into(),
                    _ => String::new(),
                };
                if !mode_tag.is_empty() {
                    painter.text(
                        r.min + Vec2::new(4.0, -14.0),
                        egui::Align2::LEFT_TOP,
                        mode_tag,
                        egui::FontId::monospace(10.5),
                        col,
                    );
                }
            }
        }

        // Multi-Star FWHM Overlay
        if self.focus_mode == FocusAssistMode::MultiStarFwhm && self.overlays.show_fwhm_boxes {
            let col = if p.night_vision { p.warn } else { Color32::from_rgb(250, 204, 21) };
            for s in &self.focus_metrics.stars {
                let sp = Pos2::new(img_rect.min.x + s.x * scale, img_rect.min.y + s.y * scale);
                let rad = (s.fwhm_px * 2.2 * scale).clamp(8.0, 32.0);
                painter.circle_stroke(sp, rad, Stroke::new(1.1_f32, col));
                painter.text(
                    sp + Vec2::new(rad + 3.0, -6.0),
                    egui::Align2::LEFT_TOP,
                    format!("{:.2}", s.fwhm_px),
                    egui::FontId::monospace(10.0),
                    col,
                );
            }
        }

        // Bahtinov Mask Overlay (draws all 3 detected diffraction spikes!)
        if self.focus_mode == FocusAssistMode::BahtinovMask && self.overlays.show_bahtinov_lines {
            if let Some((bx, by)) = self.focus_metrics.bahtinov_center {
                let sp = Pos2::new(img_rect.min.x + bx * scale, img_rect.min.y + by * scale);
                let col = if self.focus_metrics.bahtinov_in_focus { p.good } else { p.warn };
                let len = 78.0 * scale.clamp(0.5, 2.0);
                let [a0, a_mid, a2] = self.focus_metrics.bahtinov_angles_deg;
                // Outer X-spikes
                for deg in [a0, a2] {
                    let a = deg.to_radians();
                    let dv = Vec2::new(a.cos() * len, a.sin() * len);
                    painter.line_segment([sp - dv, sp + dv], Stroke::new(1.2_f32, p.accent));
                }
                // Central moving spike shifted perpendicular by detected focus error
                let am = a_mid.to_radians();
                let dir = Vec2::new(am.cos(), am.sin());
                let normal = Vec2::new(-am.sin(), am.cos());
                let shift = normal * (self.focus_metrics.bahtinov_error_px * 2.2 * scale);
                painter.line_segment(
                    [sp + shift - dir * len, sp + shift + dir * len],
                    Stroke::new(1.7_f32, col),
                );
                painter.circle_stroke(sp, 6.0, Stroke::new(1.0_f32, col));
            }
        }

        // Guided Polar Alignment On-Screen Adjustment Arrows Overlay
        if self.polar_align.enabled
            && matches!(self.polar_align.step, PolarAlignStep::Step2Solved | PolarAlignStep::Aligned)
        {
            if let (Some((cx, cy)), Some((tx, ty))) =
                (self.polar_align.ref_star_cur, self.polar_align.ref_star_target)
            {
                let cur_p = Pos2::new(img_rect.min.x + cx * scale, img_rect.min.y + cy * scale);
                let tgt_p = Pos2::new(img_rect.min.x + tx * scale, img_rect.min.y + ty * scale);
                let aligned = self.polar_align.total_err_arcmin < 1.0;
                let col = if aligned { p.good } else { p.warn };

                // Target circle (where the star should end up after Alt/Az knob adjustment)
                painter.circle_stroke(tgt_p, 11.0, Stroke::new(1.6_f32, p.good));
                painter.line_segment([tgt_p - Vec2::new(15.0, 0.0), tgt_p + Vec2::new(15.0, 0.0)], Stroke::new(1.0_f32, p.good));
                painter.line_segment([tgt_p - Vec2::new(0.0, 15.0), tgt_p + Vec2::new(0.0, 15.0)], Stroke::new(1.0_f32, p.good));

                // Current tracked reference star circle
                painter.circle_stroke(cur_p, 8.0, Stroke::new(1.5_f32, col));

                // Bold directional vector arrow from current star to target
                let dv = tgt_p - cur_p;
                let len = dv.length();
                if len > 4.0 {
                    let u = dv / len;
                    let perp = Vec2::new(-u.y, u.x);
                    painter.line_segment([cur_p, tgt_p], Stroke::new(2.2_f32, col));
                    let head = tgt_p - u * 11.0;
                    painter.line_segment([tgt_p, head + perp * 6.0], Stroke::new(2.2_f32, col));
                    painter.line_segment([tgt_p, head - perp * 6.0], Stroke::new(2.2_f32, col));
                }

                // Clear top-right Polar Alignment guidance banner on canvas
                let alt_dir = if self.polar_align.alt_err_arcmin >= 0.0 { t.pa_move_up } else { t.pa_move_down };
                let az_dir = if self.polar_align.az_err_arcmin >= 0.0 { t.pa_move_right } else { t.pa_move_left };
                let pa_banner = if aligned {
                    format!("POLAR ALIGN: {} ({:.2}')", t.pa_aligned_badge, self.polar_align.total_err_arcmin)
                } else {
                    format!(
                        "ALT {} {:.1}'  •  AZ {} {:.1}'  (Err {:.1}')",
                        alt_dir,
                        self.polar_align.alt_err_arcmin.abs(),
                        az_dir,
                        self.polar_align.az_err_arcmin.abs(),
                        self.polar_align.total_err_arcmin
                    )
                };
                let bw = (pa_banner.len() as f32 * 7.2 + 20.0).min(avail_rect.width() - 24.0);
                let br = Rect::from_min_size(
                    Pos2::new(avail_rect.max.x - bw - 10.0, avail_rect.min.y + 10.0),
                    Vec2::new(bw, 26.0),
                );
                painter.rect_filled(br, Rounding::same(6.0), Color32::from_rgba_unmultiplied(p.bg_panel.r(), p.bg_panel.g(), p.bg_panel.b(), 225));
                painter.rect_stroke(br, Rounding::same(6.0), Stroke::new(1.4_f32, col));
                painter.text(
                    br.center(),
                    egui::Align2::CENTER_CENTER,
                    pa_banner,
                    egui::FontId::monospace(11.5),
                    col,
                );
            }
        }

        // Planetary Auto-Guiding Lock Reticle & Drift Vector Overlay (preview only)
        if self.planetary_guide.enabled {
            let (tx, ty) = self
                .planetary_guide
                .lock_point
                .unwrap_or((img_w * 0.5, img_h * 0.5));
            let tp = Pos2::new(img_rect.min.x + tx * scale, img_rect.min.y + ty * scale);
            let gcol = if self.auto_center.locked { p.good } else { p.warn };
            painter.circle_stroke(tp, (self.planetary_guide.deadzone_px * scale).clamp(5.0, 28.0), Stroke::new(1.1_f32, gcol));
            if self.auto_center.locked {
                let cp = Pos2::new(
                    img_rect.min.x + self.auto_center.centroid_x * scale,
                    img_rect.min.y + self.auto_center.centroid_y * scale,
                );
                painter.line_segment([tp, cp], Stroke::new(1.5_f32, p.accent));
            }
        }

        // Lunar & Solar Surface Feature Tracking Target Reticle Overlay
        if self.surface_tracker.mode == TrackingMode::SurfaceFeature
            && self.surface_tracker.has_template()
        {
            let sp = Pos2::new(
                img_rect.min.x + self.surface_tracker.cur_x * scale,
                img_rect.min.y + self.surface_tracker.cur_y * scale,
            );
            let bw = (self.surface_tracker.template_w as f32 * scale).max(14.0);
            let bh = (self.surface_tracker.template_h as f32 * scale).max(14.0);
            let srect = Rect::from_center_size(sp, Vec2::new(bw, bh));
            let scol = if self.surface_tracker.holding_last {
                p.warn
            } else if p.night_vision {
                p.accent
            } else {
                p.good
            };
            painter.rect_stroke(srect, 2.0, Stroke::new(1.4_f32, scol));
            painter.line_segment([sp - Vec2::new(10.0, 0.0), sp - Vec2::new(3.0, 0.0)], Stroke::new(1.2_f32, scol));
            painter.line_segment([sp + Vec2::new(3.0, 0.0), sp + Vec2::new(10.0, 0.0)], Stroke::new(1.2_f32, scol));
            painter.line_segment([sp - Vec2::new(0.0, 10.0), sp - Vec2::new(0.0, 3.0)], Stroke::new(1.2_f32, scol));
            painter.line_segment([sp + Vec2::new(0.0, 3.0), sp + Vec2::new(0.0, 10.0)], Stroke::new(1.2_f32, scol));
            let stag = if self.surface_tracker.holding_last {
                "SURFACE HOLD".to_string()
            } else {
                format!("SURFACE {:.0}%", self.surface_tracker.confidence * 100.0)
            };
            painter.text(
                srect.min + Vec2::new(2.0, -13.0),
                egui::Align2::LEFT_TOP,
                stag,
                egui::FontId::monospace(10.0),
                scol,
            );
        }

        // Interactive Surface Anchor drag preview
        if let (Some(p0), Some(p1)) = (self.surface_drag_start, self.surface_drag_current) {
            let drag_r = Rect::from_two_pos(p0, p1);
            painter.rect_filled(drag_r, 0.0, Color32::from_rgba_unmultiplied(p.good.r(), p.good.g(), p.good.b(), 35));
            painter.rect_stroke(drag_r, 0.0, Stroke::new(1.5_f32, p.good));
        }

        // Phase 9: Optical Collimation Assistant Preview-Only Overlays (Newtonian / Mak / SCT)
        if self.collimation.enabled {
            let base_col = if p.night_vision { p.accent } else { Color32::from_rgb(56, 189, 248) };
            let guide_center_img = (
                img_w * 0.5 + self.collimation.center_offset_x,
                img_h * 0.5 + self.collimation.center_offset_y,
            );
            let guide_center_ui = Pos2::new(
                img_rect.min.x + guide_center_img.0 * scale,
                img_rect.min.y + guide_center_img.1 * scale,
            );

            let mut screw_anchor_ui = guide_center_ui;
            let mut screw_radius_ui = (self.collimation.outer_radius_px * scale).max(28.0);

            // A. Newtonian Concentric Geometry, 4-Vane Spider Guide & Fast Optical Offset
            if self.collimation.telescope == TelescopeType::Newtonian {
                let r_in = self.collimation.inner_radius_px.min(self.collimation.outer_radius_px - 4.0).max(4.0);
                let r_out = self.collimation.outer_radius_px.max(r_in + 4.0);
                let rings = self.collimation.ring_count.clamp(2, 6);
                for i in 0..rings {
                    let frac = i as f32 / (rings - 1).max(1) as f32;
                    let rad_ui = (r_in + (r_out - r_in) * frac) * scale;
                    let stroke_w = if i == 0 || i == rings - 1 { 1.6_f32 } else { 1.1_f32 };
                    painter.circle_stroke(guide_center_ui, rad_ui, Stroke::new(stroke_w, base_col));
                }

                if self.collimation.show_center_dot {
                    painter.circle_filled(guide_center_ui, 3.0, base_col);
                    painter.circle_stroke(guide_center_ui, 7.0, Stroke::new(1.0_f32, base_col));
                }

                if self.collimation.spider_enabled {
                    let vane_len = r_out * scale * 1.18;
                    for base_deg in [0.0f32, 90.0f32] {
                        let a = (base_deg + self.collimation.spider_angle_deg).to_radians();
                        let dv = Vec2::new(a.cos() * vane_len, a.sin() * vane_len);
                        painter.line_segment(
                            [guide_center_ui - dv, guide_center_ui + dv],
                            Stroke::new(1.1_f32, base_col.linear_multiply(0.85)),
                        );
                    }
                }

                if self.collimation.fast_newtonian_offset {
                    let off_a = self.collimation.spider_angle_deg.to_radians();
                    let off_v = Vec2::new(off_a.cos(), off_a.sin()) * (self.collimation.fast_offset_px * scale);
                    let off_p = guide_center_ui + off_v;
                    painter.circle_stroke(off_p, (r_in * 0.92) * scale, Stroke::new(1.1_f32, p.warn));
                    painter.line_segment([off_p - Vec2::new(5.0, 0.0), off_p + Vec2::new(5.0, 0.0)], Stroke::new(1.2_f32, p.warn));
                    painter.line_segment([off_p - Vec2::new(0.0, 5.0), off_p + Vec2::new(0.0, 5.0)], Stroke::new(1.2_f32, p.warn));
                    painter.text(
                        off_p + Vec2::new(8.0, -8.0),
                        egui::Align2::LEFT_BOTTOM,
                        format!("f/4-5 OFFSET ({:.0}px)", self.collimation.fast_offset_px),
                        egui::FontId::monospace(9.5),
                        p.warn,
                    );
                }
            }

            // B. Mak & SCT (and optional Newtonian star test) Defocused Star Concentricity Overlay
            if self.collimation.donut.valid {
                let d = &self.collimation.donut;
                let out_c = Pos2::new(
                    img_rect.min.x + d.outer_cx * scale,
                    img_rect.min.y + d.outer_cy * scale,
                );
                let in_c = Pos2::new(
                    img_rect.min.x + d.inner_cx * scale,
                    img_rect.min.y + d.inner_cy * scale,
                );
                let out_r = d.outer_r * scale;
                let in_r = d.inner_r * scale;
                let status_col = if d.collimated { p.good } else { p.warn };

                if self.collimation.telescope != TelescopeType::Newtonian {
                    screw_anchor_ui = out_c;
                    screw_radius_ui = out_r.max(26.0);
                }

                painter.circle_stroke(out_c, out_r, Stroke::new(1.7_f32, base_col));
                painter.line_segment([out_c - Vec2::new(7.0, 0.0), out_c + Vec2::new(7.0, 0.0)], Stroke::new(1.1_f32, base_col));
                painter.line_segment([out_c - Vec2::new(0.0, 7.0), out_c + Vec2::new(0.0, 7.0)], Stroke::new(1.1_f32, base_col));

                painter.circle_stroke(in_c, in_r, Stroke::new(1.6_f32, status_col));
                painter.circle_filled(in_c, 3.0, status_col);

                let dv = in_c - out_c;
                let len = dv.length();
                if len > 1.5 {
                    let u = dv / len;
                    let arrow_end = out_c + u * len.max(22.0);
                    let perp = Vec2::new(-u.y, u.x);
                    painter.line_segment([out_c, arrow_end], Stroke::new(2.0_f32, status_col));
                    let head = arrow_end - u * 8.0;
                    painter.line_segment([arrow_end, head + perp * 4.5], Stroke::new(2.0_f32, status_col));
                    painter.line_segment([arrow_end, head - perp * 4.5], Stroke::new(2.0_f32, status_col));
                }

                let lbl = if d.collimated {
                    format!("{} ({:.1}%)", t.coll_collimated_badge, d.error_pct)
                } else {
                    format!(
                        "{}: ΔX {:+.1}px ΔY {:+.1}px ({:.1}%)",
                        t.coll_adjust_badge, d.dx_px, d.dy_px, d.error_pct
                    )
                };
                painter.text(
                    Pos2::new(out_c.x, out_c.y - out_r - 12.0),
                    egui::Align2::CENTER_BOTTOM,
                    lbl,
                    egui::FontId::monospace(11.0),
                    status_col,
                );
            } else if self.collimation.telescope != TelescopeType::Newtonian {
                painter.circle_stroke(guide_center_ui, (self.collimation.outer_radius_px * 0.65) * scale, Stroke::new(1.0_f32, base_col.linear_multiply(0.55)));
                painter.circle_stroke(guide_center_ui, (self.collimation.inner_radius_px * 0.65) * scale, Stroke::new(1.0_f32, base_col.linear_multiply(0.55)));
            }

            // C. Interactive 3-Screw Collimation Map Overlay (1, 2, 3 spaced 120° around outer ring)
            if self.collimation.screw_guide_enabled {
                let marker_r = screw_radius_ui + 22.0;
                let screws = self.collimation.screw_positions(screw_anchor_ui.x, screw_anchor_ui.y, marker_r);
                let rim_pts = self.collimation.screw_positions(screw_anchor_ui.x, screw_anchor_ui.y, screw_radius_ui);
                let screw_col = if p.night_vision { p.accent } else { Color32::from_rgb(250, 204, 21) };
                for idx in 0..3 {
                    let (num, sx, sy) = screws[idx];
                    let (_, rx, ry) = rim_pts[idx];
                    let sp = Pos2::new(sx, sy);
                    let rp = Pos2::new(rx, ry);
                    painter.line_segment([rp, sp], Stroke::new(1.2_f32, screw_col.linear_multiply(0.75)));
                    painter.circle_filled(sp, 11.0, Color32::from_rgba_unmultiplied(p.bg_panel.r(), p.bg_panel.g(), p.bg_panel.b(), 230));
                    painter.circle_stroke(sp, 11.0, Stroke::new(1.5_f32, screw_col));
                    painter.text(
                        sp,
                        egui::Align2::CENTER_CENTER,
                        format!("{}", num),
                        egui::FontId::monospace(11.5),
                        screw_col,
                    );
                }
            }
        }

        // Focus ROI Box Overlay (User-Draggable Planetary / Lunar Focus Region)
        if let Some(froi) = self.focus_roi {
            let r = Rect::from_min_size(
                Pos2::new(
                    img_rect.min.x + froi.x as f32 * scale,
                    img_rect.min.y + froi.y as f32 * scale,
                ),
                Vec2::new(froi.width as f32 * scale, froi.height as f32 * scale),
            );
            let fcol = if p.night_vision { p.danger } else { p.warn };
            draw_dashed_rect(&painter, r, 6.0, 4.0, Stroke::new(1.5_f32, fcol));
            painter.text(
                r.min + Vec2::new(4.0, -14.0),
                egui::Align2::LEFT_TOP,
                format!("FOCUS ROI {}x{}", froi.width, froi.height),
                egui::FontId::monospace(10.5),
                fcol,
            );
        }

        // Interactive Focus ROI drag box preview
        if let (Some(p0), Some(p1)) = (self.focus_drag_start, self.focus_drag_current) {
            let drag_r = Rect::from_two_pos(p0, p1);
            let fcol = if p.night_vision { p.danger } else { p.warn };
            painter.rect_filled(drag_r, 0.0, Color32::from_rgba_unmultiplied(fcol.r(), fcol.g(), fcol.b(), 35));
            painter.rect_stroke(drag_r, 0.0, Stroke::new(1.5_f32, fcol));
        }

        // Interactive ROI drag box preview
        if let (Some(p0), Some(p1)) = (self.roi_drag_start, self.roi_drag_current) {
            let drag_r = Rect::from_two_pos(p0, p1);
            painter.rect_filled(drag_r, 0.0, p.accent_soft);
            painter.rect_stroke(drag_r, 0.0, Stroke::new(1.5_f32, p.accent));
        }

        // Top-Left Subtle Canvas HUD Pill
        let cam_sensor = self
            .camera_mgr
            .selected_camera()
            .map(|c| c.sensor_info.as_str())
            .unwrap_or("");
        let hud_text = format!(
            "Zoom {:.0}%  •  {}x{} {}  •  {}",
            scale * 100.0,
            self.preview_size.0,
            self.preview_size.1,
            self.controls.color_space.label(),
            cam_sensor
        );
        let pill_w = (hud_text.len() as f32 * 6.9 + 18.0).min(avail_rect.width() - 24.0);
        let pill_rect = Rect::from_min_size(avail_rect.min + Vec2::new(10.0, 10.0), Vec2::new(pill_w, 24.0));
        painter.rect_filled(
            pill_rect,
            Rounding::same(6.0),
            Color32::from_rgba_unmultiplied(p.bg_panel.r(), p.bg_panel.g(), p.bg_panel.b(), 205),
        );
        painter.text(
            pill_rect.left_center() + Vec2::new(8.0, 0.0),
            egui::Align2::LEFT_CENTER,
            hud_text,
            egui::FontId::monospace(11.0),
            p.text_primary,
        );

        // ROI / Focus Box Edit Hint Pill
        if self.roi_edit_mode {
            let hint_rect = Rect::from_min_size(avail_rect.min + Vec2::new(10.0, 40.0), Vec2::new(380.0, 22.0));
            painter.rect_filled(hint_rect, Rounding::same(5.0), p.accent_soft);
            painter.rect_stroke(hint_rect, Rounding::same(5.0), Stroke::new(1.0_f32, p.accent));
            painter.text(
                hint_rect.left_center() + Vec2::new(8.0, 0.0),
                egui::Align2::LEFT_CENTER,
                t.roi_edit_hint,
                egui::FontId::proportional(11.0),
                p.text_primary,
            );
        } else if self.collimation.click_to_center_mode {
            let hint_rect = Rect::from_min_size(avail_rect.min + Vec2::new(10.0, 40.0), Vec2::new(455.0, 22.0));
            let ccol = if p.night_vision { p.accent } else { Color32::from_rgb(56, 189, 248) };
            painter.rect_filled(
                hint_rect,
                Rounding::same(5.0),
                Color32::from_rgba_unmultiplied(ccol.r(), ccol.g(), ccol.b(), 45),
            );
            painter.rect_stroke(hint_rect, Rounding::same(5.0), Stroke::new(1.0_f32, ccol));
            painter.text(
                hint_rect.left_center() + Vec2::new(8.0, 0.0),
                egui::Align2::LEFT_CENTER,
                t.coll_click_center_hint,
                egui::FontId::proportional(11.0),
                p.text_primary,
            );
        } else if self.surface_tracker.pick_mode {
            let hint_rect = Rect::from_min_size(avail_rect.min + Vec2::new(10.0, 40.0), Vec2::new(450.0, 22.0));
            let scol = if p.night_vision { p.accent } else { p.good };
            painter.rect_filled(
                hint_rect,
                Rounding::same(5.0),
                Color32::from_rgba_unmultiplied(scol.r(), scol.g(), scol.b(), 45),
            );
            painter.rect_stroke(hint_rect, Rounding::same(5.0), Stroke::new(1.0_f32, scol));
            painter.text(
                hint_rect.left_center() + Vec2::new(8.0, 0.0),
                egui::Align2::LEFT_CENTER,
                t.surface_pick_hint,
                egui::FontId::proportional(11.0),
                p.text_primary,
            );
        } else if self.focus_roi_edit_mode {
            let hint_rect = Rect::from_min_size(avail_rect.min + Vec2::new(10.0, 40.0), Vec2::new(400.0, 22.0));
            let fcol = if p.night_vision { p.danger } else { p.warn };
            painter.rect_filled(
                hint_rect,
                Rounding::same(5.0),
                Color32::from_rgba_unmultiplied(fcol.r(), fcol.g(), fcol.b(), 45),
            );
            painter.rect_stroke(hint_rect, Rounding::same(5.0), Stroke::new(1.0_f32, fcol));
            painter.text(
                hint_rect.left_center() + Vec2::new(8.0, 0.0),
                egui::Align2::LEFT_CENTER,
                t.focus_edit_hint,
                egui::FontId::proportional(11.0),
                p.text_primary,
            );
        }

        // Bottom-Left Live Cursor Coordinate Readout
        if let Some(pos) = response.hover_pos() {
            if img_rect.contains(pos) {
                let px = ((pos.x - img_rect.min.x) / scale) as u32;
                let py = ((pos.y - img_rect.min.y) / scale) as u32;
                let coord_rect = Rect::from_min_size(
                    Pos2::new(avail_rect.min.x + 10.0, avail_rect.max.y - 30.0),
                    Vec2::new(138.0, 20.0),
                );
                painter.rect_filled(
                    coord_rect,
                    Rounding::same(4.0),
                    Color32::from_rgba_unmultiplied(p.bg_panel.r(), p.bg_panel.g(), p.bg_panel.b(), 195),
                );
                painter.text(
                    coord_rect.left_center() + Vec2::new(6.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    format!("X:{:4}  Y:{:4}", px, py),
                    egui::FontId::monospace(10.5),
                    p.text_muted,
                );
            }
        }

        // Top-Right Compact Pop-Out / Re-attach Preview Button (Dual-Monitor Mode)
        let pop_y = if self.polar_align.enabled
            && matches!(self.polar_align.step, PolarAlignStep::Step2Solved | PolarAlignStep::Aligned)
        {
            42.0
        } else {
            10.0
        };
        let pop_w = if self.preview_detached { 126.0 } else { 78.0 };
        let pop_rect = Rect::from_min_size(
            Pos2::new(avail_rect.max.x - pop_w - 10.0, avail_rect.min.y + pop_y),
            Vec2::new(pop_w, 24.0),
        );
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(pop_rect), |ui| {
            let lbl = if self.preview_detached {
                t.reattach_preview_btn
            } else {
                t.detach_preview_btn
            };
            let btn = egui::Button::new(RichText::new(lbl).size(11.0).color(p.text_primary))
                .fill(Color32::from_rgba_unmultiplied(p.bg_panel.r(), p.bg_panel.g(), p.bg_panel.b(), 210))
                .stroke(Stroke::new(1.0_f32, p.border))
                .rounding(Rounding::same(5.0));
            if ui
                .add_sized(pop_rect.size(), btn)
                .on_hover_text(t.menu_detach_preview)
                .clicked()
            {
                self.preview_detached = !self.preview_detached;
            }
        });

        // Toast Notification Banner
        if let Some((ref msg, when)) = self.toast_msg {
            if when.elapsed().as_secs_f32() < 4.5 {
                let r = Rect::from_center_size(
                    Pos2::new(avail_rect.center().x, avail_rect.max.y - 26.0),
                    Vec2::new((msg.len() as f32 * 7.2 + 28.0).clamp(180.0, 540.0), 26.0),
                );
                painter.rect_filled(r, Rounding::same(6.0), p.bg_card);
                painter.rect_stroke(r, Rounding::same(6.0), Stroke::new(1.0_f32, p.accent));
                painter.text(r.center(), egui::Align2::CENTER_CENTER, msg, egui::FontId::proportional(12.0), p.text_primary);
            }
        }
    }

    fn effective_zoom(&self, avail: Rect, img_w: f32, img_h: f32) -> f32 {
        match self.zoom_mode {
            ZoomMode::Fit => ((avail.width() - 24.0) / img_w)
                .min((avail.height() - 24.0) / img_h)
                .clamp(0.15, 6.0),
            ZoomMode::Custom => self.zoom_custom,
            other => other.scale().unwrap_or(1.0),
        }
    }

    fn render_sidebar(&mut self, ui: &mut egui::Ui, p: &AppPalette) {
        let t = tr(self.language);
        // Segmented Navigation Tabs
        ui.horizontal(|ui| {
            let tab_w = (ui.available_width() - 18.0) / 4.0;
            for (lbl, tab) in [
                (t.tab_camera, SidebarTab::Camera),
                (t.tab_capture, SidebarTab::Capture),
                (t.tab_assist, SidebarTab::Assist),
                (t.tab_hardware, SidebarTab::Hardware),
            ] {
                let active = self.active_tab == tab;
                let btn = egui::Button::new(
                    RichText::new(lbl)
                        .strong()
                        .size(11.5)
                        .color(if active { p.text_primary } else { p.text_muted }),
                )
                .fill(if active { p.accent_soft } else { p.bg_card })
                .stroke(Stroke::new(
                    if active { 1.5_f32 } else { 1.0_f32 },
                    if active { p.accent } else { p.border },
                ));
                if ui.add_sized([tab_w, 28.0], btn).clicked() {
                    self.active_tab = tab;
                }
            }
        });
        ui.add_space(4.0);

        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| match self.active_tab {
            SidebarTab::Camera => self.render_tab_camera(ui, p),
            SidebarTab::Capture => self.render_tab_capture(ui, p),
            SidebarTab::Assist => self.render_tab_assist(ui, p),
            SidebarTab::Hardware => self.render_tab_hardware(ui, p),
        });
    }

    fn render_tab_camera(&mut self, ui: &mut egui::Ui, p: &AppPalette) {
        let t = tr(self.language);
        let mut ctrl_changed = false;

        // Compact Live Histogram right at the top of Camera tab so exposure tuning is effortless!
        section_card(ui, p, t.card_live_hist, |ui| {
            self.render_histogram_widget(ui, p, 74.0);
        });

        // Folder Monitor Virtual Camera Controls (visible whenever [SIM] Folder Monitor is active)
        let is_folder_mon = self
            .camera_mgr
            .selected_camera()
            .map(|c| c.id == FOLDER_MONITOR_CAM_ID)
            .unwrap_or(false);
        if is_folder_mon {
            section_card(ui, p, t.card_folder_monitor, |ui| {
                let mut cfg = self.camera_mgr.folder_monitor.lock().unwrap();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.fm_folder_lbl).size(11.0));
                    if ui
                        .add(egui::TextEdit::singleline(&mut cfg.folder_path).desired_width(175.0))
                        .lost_focus()
                    {
                        cfg.rescan_requested = true;
                    }
                    if ui.small_button(t.fm_rescan_btn).clicked() {
                        cfg.rescan_requested = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.fm_fps_lbl).size(11.0));
                    ui.add(
                        egui::Slider::new(&mut cfg.playback_fps, 0.5..=30.0)
                            .fixed_decimals(1)
                            .suffix(" fps"),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut cfg.loop_playback, t.fm_loop_chk);
                    ui.checkbox(&mut cfg.watch_new_files, t.fm_watch_chk);
                });
                ui.label(
                    RichText::new(&cfg.status_line)
                        .monospace()
                        .size(10.0)
                        .color(if cfg.file_count > 0 { p.good } else { p.warn }),
                );
            });
        }

        // Deep-Sky Display Stretch (STF — Preview Only)
        section_card(ui, p, t.card_display_stretch, |ui| {
            ui.horizontal(|ui| {
                let auto_btn = egui::Button::new(
                    RichText::new(if self.display_stretch.auto_stretch {
                        format!("{} (ON)", t.auto_stretch_btn)
                    } else {
                        t.auto_stretch_btn.into()
                    })
                    .strong()
                    .size(11.0),
                )
                .fill(if self.display_stretch.auto_stretch { p.accent_soft } else { p.bg_control })
                .stroke(Stroke::new(
                    1.2_f32,
                    if self.display_stretch.auto_stretch { p.accent } else { p.border },
                ));
                if ui.add(auto_btn).on_hover_text(t.auto_stretch_tip).clicked() {
                    self.display_stretch.auto_stretch = !self.display_stretch.auto_stretch;
                    if self.display_stretch.auto_stretch {
                        self.display_stretch.enabled = true;
                    }
                }
                if ui.small_button(t.reset_btn).clicked() {
                    self.display_stretch.reset();
                }
            });
            if fine_slider_f32(ui, t.black_point, &mut self.display_stretch.black_point, 0.0..=0.95, 0.01, "", 2) {
                self.display_stretch.auto_stretch = false;
                self.display_stretch.enabled = true;
                if self.display_stretch.white_point <= self.display_stretch.black_point + 0.02 {
                    self.display_stretch.white_point = (self.display_stretch.black_point + 0.05).min(1.0);
                }
            }
            if fine_slider_f32(ui, t.midtones, &mut self.display_stretch.midtones, 0.01..=0.99, 0.01, "", 2) {
                self.display_stretch.auto_stretch = false;
                self.display_stretch.enabled = true;
            }
            if fine_slider_f32(ui, t.white_point, &mut self.display_stretch.white_point, 0.05..=1.0, 0.01, "", 2) {
                self.display_stretch.auto_stretch = false;
                self.display_stretch.enabled = true;
                if self.display_stretch.black_point >= self.display_stretch.white_point - 0.02 {
                    self.display_stretch.black_point = (self.display_stretch.white_point - 0.05).max(0.0);
                }
            }
            ui.label(RichText::new(t.stretch_preview_only).size(9.8).color(p.text_muted));
        });

        let (cam_conn, hw_caps) = self
            .camera_mgr
            .selected_camera()
            .map(|c| (c.connection, c.capabilities.clone()))
            .unwrap_or((ConnectionType::Simulator, HardwareCapabilities::default()));

        // Dedicated DSLR Camera Controls when a Canon EOS / libgphoto2 DSLR is selected
        if cam_conn == ConnectionType::Dslr {
            section_card(ui, p, t.card_dslr, |ui| {
                ui.horizontal(|ui| {
                    ui.label(t.iso);
                    egui::ComboBox::from_id_salt("dslr_iso_cb")
                        .selected_text(&self.controls.dslr.iso)
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for ch in self.controls.dslr.iso_choices.clone() {
                                if ui.selectable_value(&mut self.controls.dslr.iso, ch.clone(), ch).clicked() {
                                    ctrl_changed = true;
                                }
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label(t.shutter);
                    egui::ComboBox::from_id_salt("dslr_shutter_cb")
                        .selected_text(&self.controls.dslr.shutter_speed)
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for ch in self.controls.dslr.shutter_choices.clone() {
                                if ui
                                    .selectable_value(&mut self.controls.dslr.shutter_speed, ch.clone(), ch)
                                    .clicked()
                                {
                                    ctrl_changed = true;
                                }
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label(t.aperture);
                    egui::ComboBox::from_id_salt("dslr_ap_cb")
                        .selected_text(&self.controls.dslr.aperture)
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for ch in self.controls.dslr.aperture_choices.clone() {
                                if ui
                                    .selectable_value(&mut self.controls.dslr.aperture, ch.clone(), ch)
                                    .clicked()
                                {
                                    ctrl_changed = true;
                                }
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label(t.white_bal_short);
                    egui::ComboBox::from_id_salt("dslr_wb_cb")
                        .selected_text(&self.controls.dslr.white_balance)
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for ch in self.controls.dslr.wb_choices.clone() {
                                if ui
                                    .selectable_value(&mut self.controls.dslr.white_balance, ch.clone(), ch)
                                    .clicked()
                                {
                                    ctrl_changed = true;
                                }
                            }
                        });
                });
                ui.add_space(3.0);
                if ui
                    .add_sized(
                        [ui.available_width(), 28.0],
                        egui::Button::new(RichText::new(t.capture_still_btn).strong()),
                    )
                    .clicked()
                {
                    self.camera_mgr.request_dslr_still(
                        self.capture_settings.output_dir.clone(),
                        self.capture_settings.target_name.clone(),
                    );
                    self.show_toast(t.capture_still_btn);
                }
                if let Some(ref w) = self.camera_mgr.dslr_status.usb_busy_warning {
                    ui.label(RichText::new(w).size(10.5).color(p.danger));
                }
            });
        }

        // Exposure & Sensor Controls (dynamically bound to real V4L2 / INDI min-max-step ranges!)
        section_card(ui, p, t.card_exp_gain, |ui| {
            ui.horizontal(|ui| {
                if hw_caps.auto_exposure_supported {
                    if ui.checkbox(&mut self.controls.auto_exposure, t.auto_exp).changed() {
                        ctrl_changed = true;
                    }
                }
                if ui
                    .checkbox(&mut self.controls.long_exposure_mode, t.long_exp)
                    .on_hover_text(t.long_exp_tip)
                    .changed()
                {
                    if self.controls.long_exposure_mode && self.controls.exposure_us < 1_000_000.0 {
                        self.controls.exposure_us = 2_000_000.0;
                    } else if !self.controls.long_exposure_mode && self.controls.exposure_us > 1_000_000.0 {
                        self.controls.exposure_us = 15_000.0;
                    }
                    ctrl_changed = true;
                }
            });

            if !self.controls.long_exposure_mode {
                let min_ms = hw_caps.exposure_ms.min.clamp(0.001, 500.0);
                let max_ms = hw_caps.exposure_ms.max.clamp(min_ms + 0.1, 1000.0);
                let mut exp_ms = ((self.controls.exposure_us / 1000.0) as f32).clamp(min_ms, max_ms);
                if fine_slider_log_f32(ui, t.exposure, &mut exp_ms, min_ms..=max_ms, hw_caps.exposure_ms.step, " ms", 3) {
                    self.controls.exposure_us = (exp_ms as f64) * 1000.0;
                    self.controls.auto_exposure = false;
                    ctrl_changed = true;
                }
            } else {
                let max_s = (hw_caps.exposure_ms.max / 1000.0).clamp(2.0, 600.0);
                let mut exp_s = ((self.controls.exposure_us / 1_000_000.0) as f32).clamp(1.0, max_s);
                if fine_slider_log_f32(ui, t.exposure, &mut exp_s, 1.0..=max_s, 0.5, " s", 2) {
                    self.controls.exposure_us = (exp_s as f64) * 1_000_000.0;
                    self.controls.auto_exposure = false;
                    ctrl_changed = true;
                }
            }

            if fine_slider_f32(ui, t.gain, &mut self.controls.gain, hw_caps.gain.min..=hw_caps.gain.max, hw_caps.gain.step, "", 0) {
                ctrl_changed = true;
            }
            if fine_slider_f32(ui, t.brightness, &mut self.controls.offset, hw_caps.brightness.min..=hw_caps.brightness.max, hw_caps.brightness.step, "", 0) {
                ctrl_changed = true;
            }
            if fine_slider_f32(ui, t.gamma, &mut self.controls.gamma, hw_caps.gamma.min..=hw_caps.gamma.max, hw_caps.gamma.step, "", 2) {
                ctrl_changed = true;
            }
            if fine_slider_f32(ui, t.contrast, &mut self.controls.contrast, hw_caps.contrast.min..=hw_caps.contrast.max, hw_caps.contrast.step, "", 0) {
                ctrl_changed = true;
            }
            if fine_slider_f32(ui, t.saturation, &mut self.controls.saturation, hw_caps.saturation.min..=hw_caps.saturation.max, hw_caps.saturation.step, "", 0) {
                ctrl_changed = true;
            }
            if fine_slider_f32(ui, t.sharpness, &mut self.controls.sharpness, hw_caps.sharpness.min..=hw_caps.sharpness.max, hw_caps.sharpness.step, "", 0) {
                ctrl_changed = true;
            }
            if fine_slider_f32(ui, t.fps_limit, &mut self.controls.fps_limit, 0.0..=120.0, 5.0, " fps", 0) {
                ctrl_changed = true;
            }
        });

        // White Balance (includes hardware V4L2 Kelvin temp + software RGB fine-tune)
        section_card(ui, p, t.card_wb, |ui| {
            ui.horizontal(|ui| {
                if ui.checkbox(&mut self.controls.auto_wb, t.auto_wb).changed() {
                    ctrl_changed = true;
                }
                if ui.small_button(t.reset_wb).clicked() {
                    self.controls.auto_wb = false;
                    self.controls.wb_r = 1.0;
                    self.controls.wb_g = 1.0;
                    self.controls.wb_b = 1.0;
                    self.controls.wb_temp = hw_caps.wb_temp.default;
                    ctrl_changed = true;
                }
            });
            if cam_conn == ConnectionType::V4L2 && hw_caps.wb_temp.supported {
                if fine_slider_f32(
                    ui,
                    t.wb_temp,
                    &mut self.controls.wb_temp,
                    hw_caps.wb_temp.min..=hw_caps.wb_temp.max,
                    hw_caps.wb_temp.step,
                    " K",
                    0,
                ) {
                    self.controls.auto_wb = false;
                    ctrl_changed = true;
                }
            }
            if fine_slider_f32(ui, t.wb_red, &mut self.controls.wb_r, 0.4..=2.2, 0.02, "", 2) {
                self.controls.auto_wb = false;
                ctrl_changed = true;
            }
            if fine_slider_f32(ui, t.wb_green, &mut self.controls.wb_g, 0.4..=2.2, 0.02, "", 2) {
                self.controls.auto_wb = false;
                ctrl_changed = true;
            }
            if fine_slider_f32(ui, t.wb_blue, &mut self.controls.wb_b, 0.4..=2.2, 0.02, "", 2) {
                self.controls.auto_wb = false;
                ctrl_changed = true;
            }
        });

        // Sensor Format, Debayer, Binning & Flip/Rotate
        section_card(ui, p, t.card_sensor_debayer, |ui| {
            ui.horizontal(|ui| {
                ui.label(t.color_space);
                egui::ComboBox::from_id_salt("color_space_cb")
                    .selected_text(self.controls.color_space.label())
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        let formats: &[ColorSpace] = if hw_caps.supported_formats.is_empty() {
                            &ColorSpace::ALL
                        } else {
                            &hw_caps.supported_formats
                        };
                        for &cs in formats {
                            if ui.selectable_value(&mut self.controls.color_space, cs, cs.label()).clicked() {
                                ctrl_changed = true;
                            }
                        }
                    });
            });

            ui.horizontal(|ui| {
                ui.label(t.debayer);
                egui::ComboBox::from_id_salt("bayer_cb")
                    .selected_text(self.controls.bayer_mode.label())
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        for b in BayerPattern::ALL {
                            if ui.selectable_value(&mut self.controls.bayer_mode, b, b.label()).clicked() {
                                ctrl_changed = true;
                            }
                        }
                    });
            });

            if self.controls.color_space.is_raw_bayer() {
                if ui
                    .checkbox(
                        &mut self.controls.record_raw_preview_color,
                        t.preview_debayer_record_raw,
                    )
                    .on_hover_text(t.preview_debayer_tip)
                    .changed()
                {
                    ctrl_changed = true;
                }
                let native_bayer = self
                    .camera_mgr
                    .selected_camera()
                    .map(|c| c.native_bayer)
                    .unwrap_or(BayerPattern::Rggb);
                let ser_id = self.controls.bayer_mode.ser_color_id(native_bayer);
                let status_line = if self.controls.record_raw_preview_color {
                    format!(
                        "RGB ({}) • .SER RAW ColorID {} (3x)",
                        self.controls.bayer_mode.label(),
                        ser_id
                    )
                } else {
                    "RGB • .SER RGB24 (ColorID 100)".into()
                };
                ui.label(
                    RichText::new(status_line)
                        .size(10.0)
                        .color(if self.controls.record_raw_preview_color { p.good } else { p.text_muted }),
                );
            }

            ui.horizontal(|ui| {
                ui.label(t.binning);
                for b in [1u32, 2, 3, 4] {
                    if ui.selectable_label(self.controls.binning == b, format!("{}x{}", b, b)).clicked() {
                        self.controls.binning = b;
                        ctrl_changed = true;
                    }
                }
            });

            ui.horizontal(|ui| {
                ui.checkbox(&mut self.controls.flip_h, t.flip_h);
                ui.checkbox(&mut self.controls.flip_v, t.flip_v);
                if ui.small_button(format!("{} {}°", t.rot, self.controls.rotate_deg)).clicked() {
                    self.controls.rotate_deg = (self.controls.rotate_deg + 90) % 360;
                }
            });
        });

        // Interactive ROI Presets
        let max_sensor = self
            .camera_mgr
            .selected_camera()
            .map(|c| (c.max_width, c.max_height))
            .unwrap_or((1280, 960));
        section_card(ui, p, t.card_roi, |ui| {
            ui.horizontal_wrapped(|ui| {
                if cam_conn == ConnectionType::V4L2 && !hw_caps.supported_resolutions.is_empty() {
                    for &(w, h) in hw_caps.supported_resolutions.iter().rev() {
                        let is_cur = self.controls.roi.width == w && self.controls.roi.height == h;
                        if ui.selectable_label(is_cur, format!("{}x{}", w, h)).clicked() {
                            self.controls.roi = RoiRect::centered(w, h, max_sensor.0, max_sensor.1);
                            ctrl_changed = true;
                        }
                    }
                } else {
                    for (name, dims) in ROI_PRESETS {
                        let is_cur = match dims {
                            None => self.controls.roi.width == max_sensor.0 && self.controls.roi.height == max_sensor.1,
                            Some((w, h)) => self.controls.roi.width == w && self.controls.roi.height == h,
                        };
                        if ui.selectable_label(is_cur, name).clicked() {
                            self.controls.roi = match dims {
                                None => RoiRect::full(max_sensor.0, max_sensor.1),
                                Some((w, h)) => RoiRect::centered(w, h, max_sensor.0, max_sensor.1),
                            };
                            ctrl_changed = true;
                        }
                    }
                }
            });
            ui.horizontal(|ui| {
                if ui.selectable_label(self.roi_edit_mode, t.draw_pan_roi).clicked() {
                    self.roi_edit_mode = !self.roi_edit_mode;
                }
                if ui.small_button(t.center_roi).clicked() {
                    self.controls.roi = RoiRect::centered(
                        self.controls.roi.width,
                        self.controls.roi.height,
                        max_sensor.0,
                        max_sensor.1,
                    );
                    ctrl_changed = true;
                }
            });
        });

        // Target Profiles (Persistent JSON)
        section_card(ui, p, t.card_profiles, |ui| {
            let mut apply_prof: Option<TargetProfile> = None;
            ui.horizontal_wrapped(|ui| {
                for prof in &self.profiles {
                    let is_act = !self.is_custom_target && self.active_profile_name == prof.name;
                    if ui.selectable_label(is_act, &prof.name).clicked() {
                        apply_prof = Some(prof.clone());
                    }
                }
            });
            if let Some(prof) = apply_prof {
                self.apply_target_profile(prof);
            }

            ui.checkbox(&mut self.auto_save_profile, t.auto_save_profile);

            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_profile_name)
                        .desired_width(145.0)
                        .hint_text(t.save_profile_hint),
                );
                if ui.button(t.save).clicked() {
                    let name = if !self.new_profile_name.trim().is_empty() {
                        let n = self.new_profile_name.trim().to_string();
                        self.new_profile_name.clear();
                        n
                    } else {
                        self.active_profile_name.clone()
                    };
                    self.save_current_to_profile(name);
                }
            });
        });

        if ctrl_changed {
            self.camera_mgr.update_controls(&self.controls);
            if self.auto_save_profile && !self.is_custom_target {
                let n = self.active_profile_name.clone();
                self.save_current_to_profile(n);
            }
        }
    }

    fn render_tab_capture(&mut self, ui: &mut egui::Ui, p: &AppPalette) {
        let t = tr(self.language);
        section_card(ui, p, t.card_output_dest, |ui| {
            ui.horizontal(|ui| {
                ui.label(t.format);
                egui::ComboBox::from_id_salt("cap_fmt_cb")
                    .selected_text(self.capture_settings.format.label())
                    .width(205.0)
                    .show_ui(ui, |ui| {
                        for f in CaptureFormat::ALL {
                            ui.selectable_value(&mut self.capture_settings.format, f, f.label());
                        }
                    });
            });
            ui.horizontal(|ui| {
                ui.label(t.target);
                ui.text_edit_singleline(&mut self.capture_settings.target_name);
            });
            ui.horizontal(|ui| {
                ui.label(t.folder);
                ui.text_edit_singleline(&mut self.capture_settings.output_dir);
            });
            ui.checkbox(
                &mut self.capture_settings.winjupos_naming,
                t.winjupos_naming,
            );
            ui.checkbox(
                &mut self.capture_settings.write_sidecar_txt,
                t.sidecar_txt,
            );
        });

        section_card(ui, p, t.card_capture_limit, |ui| {
            ui.horizontal(|ui| {
                if ui.selectable_label(matches!(self.capture_settings.limit, CaptureLimit::Unlimited), t.unlimited).clicked() {
                    self.capture_settings.limit = CaptureLimit::Unlimited;
                }
                if ui.selectable_label(matches!(self.capture_settings.limit, CaptureLimit::Seconds(_)), t.by_time).clicked() {
                    self.capture_settings.limit = CaptureLimit::Seconds(self.capture_settings.custom_seconds);
                }
                if ui.selectable_label(matches!(self.capture_settings.limit, CaptureLimit::Frames(_)), t.by_frames).clicked() {
                    self.capture_settings.limit = CaptureLimit::Frames(self.capture_settings.custom_frames);
                }
            });

            match self.capture_settings.limit {
                CaptureLimit::Seconds(cur) => {
                    ui.horizontal_wrapped(|ui| {
                        for s in [30u64, 60, 120, 180, 300] {
                            if ui.selectable_label(cur == s, format!("{}s", s)).clicked() {
                                self.capture_settings.limit = CaptureLimit::Seconds(s);
                                self.capture_settings.custom_seconds = s;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(t.custom_secs);
                        if ui.add(egui::DragValue::new(&mut self.capture_settings.custom_seconds).range(5..=3600)).changed() {
                            self.capture_settings.limit = CaptureLimit::Seconds(self.capture_settings.custom_seconds);
                        }
                    });
                }
                CaptureLimit::Frames(cur) => {
                    ui.horizontal_wrapped(|ui| {
                        for f in [1000u64, 3000, 5000, 10000] {
                            if ui.selectable_label(cur == f, format!("{}f", f)).clicked() {
                                self.capture_settings.limit = CaptureLimit::Frames(f);
                                self.capture_settings.custom_frames = f;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(t.custom_frames);
                        if ui.add(egui::DragValue::new(&mut self.capture_settings.custom_frames).range(10..=200_000).speed(50)).changed() {
                            self.capture_settings.limit = CaptureLimit::Frames(self.capture_settings.custom_frames);
                        }
                    });
                }
                CaptureLimit::Unlimited => {
                    ui.label(RichText::new(t.unlimited_hint).size(11.5).color(p.text_muted));
                }
            }
        });

        section_card(ui, p, t.card_autorun, |ui| {
            ui.horizontal(|ui| {
                ui.label(t.captures_n);
                ui.add(egui::DragValue::new(&mut self.capture_settings.batch_count).range(1..=50));
                for n in [3u32, 5, 10, 20] {
                    if ui.selectable_label(self.capture_settings.batch_count == n, format!("{}", n)).clicked() {
                        self.capture_settings.batch_count = n;
                    }
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(t.delay);
                for d in [0u64, 5, 10, 30, 60] {
                    if ui.selectable_label(self.capture_settings.batch_delay_secs == d, format!("{}s", d)).clicked() {
                        self.capture_settings.batch_delay_secs = d;
                    }
                }
                ui.add(
                    egui::DragValue::new(&mut self.capture_settings.batch_delay_secs)
                        .range(0..=600)
                        .suffix("s"),
                );
            });

            ui.checkbox(
                &mut self.capture_settings.batch_enabled,
                t.autorun_with_rec,
            );

            ui.add_space(3.0);
            let is_running = self.capture_engine.is_recording() || self.capture_engine.batch_active;
            ui.horizontal(|ui| {
                if !is_running {
                    let btn_txt_col = if p.night_mode == NightVisionMode::Amber {
                        Color32::from_rgb(0x0B, 0x05, 0x01)
                    } else {
                        Color32::WHITE
                    };
                    let start_btn = egui::Button::new(
                        RichText::new(format!("{} ({}x)", t.start_autorun, self.capture_settings.batch_count))
                            .strong()
                            .color(btn_txt_col),
                    )
                    .fill(p.accent);
                    if ui.add_sized([ui.available_width(), 28.0], start_btn).clicked() {
                        if matches!(self.capture_settings.limit, CaptureLimit::Unlimited)
                            && self.capture_settings.batch_count > 1
                        {
                            let secs = self.capture_settings.custom_seconds.max(10);
                            self.capture_settings.limit = CaptureLimit::Seconds(secs);
                            self.show_toast(format!("{} -> {}s", t.card_capture_limit, secs));
                        }
                        if let Some(cam) = self.camera_mgr.selected_camera().cloned() {
                            match self.capture_engine.start_autorun(
                                self.capture_settings.clone(),
                                cam,
                                self.controls.clone(),
                            ) {
                                Ok(_) => self.show_toast(format!(
                                    "{}: {}x ({}s)",
                                    t.batch_word,
                                    self.capture_settings.batch_count,
                                    self.capture_settings.batch_delay_secs
                                )),
                                Err(e) => self.show_toast(e),
                            }
                        }
                    }
                } else {
                    let stop_btn = egui::Button::new(
                        RichText::new(t.stop_batch_btn)
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(p.rec_red);
                    if ui.add_sized([ui.available_width(), 28.0], stop_btn).clicked() {
                        self.capture_engine.stop_recording();
                        self.show_toast(t.stop_batch_btn);
                    }
                }
            });

            if self.telemetry.batch_active {
                let status = if self.telemetry.is_recording {
                    format!(
                        "{} {} / {} — {} ({:02}:{:02}, {}f)",
                        t.batch_word,
                        self.telemetry.batch_current,
                        self.telemetry.batch_total,
                        t.batch_recording,
                        (self.telemetry.record_elapsed_s as u64) / 60,
                        (self.telemetry.record_elapsed_s as u64) % 60,
                        self.telemetry.recorded_frames
                    )
                } else {
                    format!(
                        "{} {} / {} — {} {:.0}s",
                        t.batch_word,
                        self.telemetry.batch_current,
                        self.telemetry.batch_total,
                        t.batch_next_in,
                        self.telemetry.batch_wait_remaining_s.ceil()
                    )
                };
                ui.label(RichText::new(status).strong().size(11.5).color(p.accent));
            }
        });

        section_card(ui, p, t.card_ring_tags, |ui| {
            ui.horizontal(|ui| {
                ui.label(t.ring_buffer_mb);
                ui.add(egui::Slider::new(&mut self.capture_settings.ring_buffer_mb, 64..=1024).step_by(64.0));
            });
            ui.horizontal(|ui| {
                ui.label(t.observer);
                ui.text_edit_singleline(&mut self.capture_settings.observer);
            });
            ui.horizontal(|ui| {
                ui.label(t.telescope);
                ui.text_edit_singleline(&mut self.capture_settings.telescope);
            });
            if let Some(ref last) = self.telemetry.last_saved_file {
                ui.label(RichText::new(format!("{} {}", t.last_file, last)).size(10.5).color(p.text_muted));
            }
        });

        // INDI Filter Wheel Control inside Capture tab (syncs active filter into WinJUPOS & FITS)
        let indi_snap = self.camera_mgr.indi.state.lock().unwrap().clone();
        self.render_filter_wheel_panel(ui, p, &indi_snap);

        // Lunar & Solar Mosaic Planner (also accessible from Tools dropdown)
        self.render_mosaic_planner_panel(ui, p, &indi_snap);

        // Advanced Session Sequencer (JSON save/load, multi-step automated imaging)
        self.render_sequencer_panel(ui, p, &indi_snap);
    }

    fn tick_mosaic_automation(&mut self) {
        if !self.mosaic.is_active() {
            return;
        }
        match self.mosaic.phase {
            MosaicPhase::SlewingWaitSettle => {
                if self.mosaic.settle_remaining_s() <= 0.01 {
                    self.start_current_mosaic_panel_capture();
                }
            }
            MosaicPhase::CapturingPanel => {
                if !self.capture_engine.is_recording() {
                    let idx = self.mosaic.current_idx;
                    if idx < self.mosaic.panels.len() {
                        self.mosaic.panels[idx] = MosaicPanelStatus::Done;
                    }
                    self.capture_settings.panel_tag = None;

                    if let Some(next_idx) = self.mosaic.next_pending_panel() {
                        let mount_live = self
                            .camera_mgr
                            .indi
                            .state
                            .lock()
                            .map(|s| s.connected && s.mount_live)
                            .unwrap_or(false);
                        if let Some((dra, ddec)) =
                            self.mosaic.select_panel_for_capture(next_idx, mount_live)
                        {
                            self.camera_mgr.indi.nudge_mount(dra, ddec);
                        }
                    } else {
                        self.mosaic.phase = MosaicPhase::Finished;
                        self.mosaic.status_msg = format!(
                            "Mosaic complete ({}/{} panels)",
                            self.mosaic.done_count(),
                            self.mosaic.total_panels()
                        );
                        self.show_toast(self.mosaic.status_msg.clone());
                    }
                }
            }
            _ => {}
        }
    }

    fn start_current_mosaic_panel_capture(&mut self) {
        let idx = self.mosaic.current_idx;
        if idx >= self.mosaic.panels.len() {
            self.mosaic.phase = MosaicPhase::Finished;
            return;
        }
        let Some(cam) = self.camera_mgr.selected_camera().cloned() else {
            self.mosaic.panels[idx] = MosaicPanelStatus::Failed;
            self.mosaic.phase = MosaicPhase::Idle;
            return;
        };
        let tag = self.mosaic.panel_tag(idx);
        let mut settings = self.capture_settings.clone();
        settings.panel_tag = Some(tag.clone());
        // Ensure a bounded limit so mosaic automatically advances after each panel
        if matches!(settings.limit, CaptureLimit::Unlimited) {
            settings.limit = CaptureLimit::Seconds(settings.custom_seconds.max(10));
        }
        match self.capture_engine.start_recording(settings, cam, self.controls.clone(), false) {
            Ok(_) => {
                self.mosaic.panels[idx] = MosaicPanelStatus::Capturing;
                self.mosaic.phase = MosaicPhase::CapturingPanel;
                self.mosaic.status_msg = format!("Capturing {}...", tag);
            }
            Err(e) => {
                self.mosaic.panels[idx] = MosaicPanelStatus::Failed;
                self.mosaic.phase = MosaicPhase::Idle;
                self.show_toast(e);
            }
        }
    }

    fn tick_session_sequencer(&mut self) {
        if !self.sequencer.is_running() {
            return;
        }
        let Some(action) = self.sequencer.steps.get(self.sequencer.current_step).cloned() else {
            self.sequencer.state = SequenceRunState::Completed;
            return;
        };

        match action {
            SequenceAction::SwitchFilter { slot } => {
                self.camera_mgr.indi.set_filter_slot(slot);
                let fname = self.camera_mgr.indi.active_filter_name();
                if !fname.is_empty() {
                    self.capture_settings.active_filter = fname;
                }
                self.sequencer.advance_step();
            }
            SequenceAction::RunAutoFocus => {
                if !self.sequencer.step_started {
                    let cur_pos = self.camera_mgr.indi.state.lock().unwrap().focuser_pos;
                    let use_fwhm = self.focus_mode == FocusAssistMode::MultiStarFwhm;
                    let first_pos = self.autofocus.start(cur_pos, use_fwhm);
                    self.camera_mgr.indi.move_focuser_to(first_pos);
                    self.sequencer.step_started = true;
                    self.sequencer.status_line = format!(
                        "Step {}/{}: Auto-Focus running...",
                        self.sequencer.current_step + 1,
                        self.sequencer.steps.len()
                    );
                } else if !self.autofocus.is_running() {
                    self.sequencer.advance_step();
                }
            }
            SequenceAction::SetExposureGain { exposure_ms, gain } => {
                self.controls.exposure_us = (exposure_ms * 1000.0).clamp(1.0, 600_000_000.0);
                self.controls.gain = gain.clamp(0.0, 600.0);
                self.camera_mgr.update_controls(&self.controls);
                self.sequencer.advance_step();
            }
            SequenceAction::WaitDelay { seconds } => {
                if !self.sequencer.step_started {
                    self.sequencer.wait_until =
                        Some(Instant::now() + std::time::Duration::from_secs(seconds));
                    self.sequencer.step_started = true;
                }
                if let Some(until) = self.sequencer.wait_until {
                    let rem = until.saturating_duration_since(Instant::now()).as_secs_f32();
                    self.sequencer.status_line = format!(
                        "Step {}/{}: Waiting {:.0}s...",
                        self.sequencer.current_step + 1,
                        self.sequencer.steps.len(),
                        rem.ceil()
                    );
                    if rem <= 0.01 {
                        self.sequencer.advance_step();
                    }
                }
            }
            SequenceAction::Capture {
                count,
                limit_seconds,
                limit_frames,
                use_frames,
            } => {
                if !self.capture_engine.is_recording() {
                    if self.sequencer.step_started {
                        self.sequencer.capture_sub_done += 1;
                    }
                    if self.sequencer.capture_sub_done >= count.max(1) {
                        self.sequencer.advance_step();
                    } else if let Some(cam) = self.camera_mgr.selected_camera().cloned() {
                        let mut s = self.capture_settings.clone();
                        s.limit = if use_frames {
                            CaptureLimit::Frames(limit_frames.max(1))
                        } else {
                            CaptureLimit::Seconds(limit_seconds.max(1))
                        };
                        match self.capture_engine.start_recording(s, cam, self.controls.clone(), false) {
                            Ok(_) => {
                                self.sequencer.step_started = true;
                                self.sequencer.status_line = format!(
                                    "Step {}/{}: Capture {}/{}",
                                    self.sequencer.current_step + 1,
                                    self.sequencer.steps.len(),
                                    self.sequencer.capture_sub_done + 1,
                                    count.max(1)
                                );
                            }
                            Err(e) => {
                                self.sequencer.stop();
                                self.show_toast(e);
                            }
                        }
                    }
                }
            }
            SequenceAction::ParkMount => {
                let already_parked = self.camera_mgr.indi.state.lock().unwrap().mount_parked;
                if !already_parked {
                    self.camera_mgr.indi.toggle_park_mount();
                }
                self.sequencer.advance_step();
            }
        }
    }

    fn render_mosaic_planner_panel(
        &mut self,
        ui: &mut egui::Ui,
        p: &AppPalette,
        indi_snap: &crate::camera::indi::IndiState,
    ) {
        let t = tr(self.language);
        section_card(ui, p, t.card_mosaic_planner, |ui| {
            self.mosaic.ensure_grid_size();
            let mount_live = indi_snap.connected && indi_snap.mount_live;

            // Quick Grid Presets + Rows x Cols
            ui.horizontal_wrapped(|ui| {
                for (r, c) in [(2usize, 2usize), (3, 3), (4, 3)] {
                    let active = self.mosaic.rows == r && self.mosaic.cols == c;
                    if ui.selectable_label(active, format!("{}x{}", r, c)).clicked() {
                        self.mosaic.set_grid(r, c);
                    }
                }
                ui.label(RichText::new(t.mosaic_rows).size(10.5));
                if ui.add(egui::DragValue::new(&mut self.mosaic.rows).range(1..=8)).changed() {
                    self.mosaic.ensure_grid_size();
                }
                ui.label(RichText::new(t.mosaic_cols).size(10.5));
                if ui.add(egui::DragValue::new(&mut self.mosaic.cols).range(1..=8)).changed() {
                    self.mosaic.ensure_grid_size();
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.mosaic_overlap).size(10.5));
                ui.add(
                    egui::DragValue::new(&mut self.mosaic.overlap_pct)
                        .range(5.0..=50.0)
                        .fixed_decimals(0)
                        .suffix("%"),
                );
                ui.label(RichText::new(t.mosaic_settle).size(10.5));
                ui.add(
                    egui::DragValue::new(&mut self.mosaic.settle_delay_secs)
                        .range(0.5..=15.0)
                        .speed(0.2)
                        .fixed_decimals(1)
                        .suffix("s"),
                );
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.mosaic_fov).size(10.5));
                ui.add(
                    egui::DragValue::new(&mut self.mosaic.fov_w_arcmin)
                        .range(1.0..=120.0)
                        .fixed_decimals(1),
                );
                ui.label("x");
                ui.add(
                    egui::DragValue::new(&mut self.mosaic.fov_h_arcmin)
                        .range(1.0..=120.0)
                        .fixed_decimals(1),
                );
                ui.checkbox(&mut self.mosaic.manual_mode, RichText::new(t.mosaic_manual_chk).size(10.5));
            });

            // Interactive Mosaic Panel Grid Map (click any panel to jump/re-capture!)
            let mut clicked_panel: Option<usize> = None;
            let cols = self.mosaic.cols.max(1);
            let cell_w = ((ui.available_width() - (cols as f32 * 5.0)) / cols as f32).clamp(32.0, 68.0);
            for r in 0..self.mosaic.rows {
                ui.horizontal(|ui| {
                    for c in 0..cols {
                        let idx = r * cols + c;
                        let st = self.mosaic.panels[idx];
                        let is_cur = self.mosaic.is_active() && self.mosaic.current_idx == idx;
                        let (fill, border, txt_col) = match st {
                            MosaicPanelStatus::Done => (
                                Color32::from_rgba_unmultiplied(34, 197, 94, 48),
                                p.good,
                                p.good,
                            ),
                            MosaicPanelStatus::Capturing => (p.accent_soft, p.accent, p.accent),
                            MosaicPanelStatus::Failed => (
                                Color32::from_rgba_unmultiplied(220, 38, 38, 48),
                                p.danger,
                                p.danger,
                            ),
                            MosaicPanelStatus::Pending => (
                                p.bg_input,
                                if is_cur { p.warn } else { p.border },
                                p.text_primary,
                            ),
                        };
                        let btn = egui::Button::new(
                            RichText::new(format!("R{}C{}", r + 1, c + 1))
                                .monospace()
                                .size(10.0)
                                .color(txt_col),
                        )
                        .fill(fill)
                        .stroke(Stroke::new(if is_cur { 1.6_f32 } else { 1.0_f32 }, border));
                        if ui.add_sized([cell_w, 24.0], btn).clicked() {
                            clicked_panel = Some(idx);
                        }
                    }
                });
            }
            if let Some(idx) = clicked_panel {
                self.mosaic.panels[idx] = MosaicPanelStatus::Pending;
                if let Some((dra, ddec)) = self.mosaic.select_panel_for_capture(idx, mount_live) {
                    self.camera_mgr.indi.nudge_mount(dra, ddec);
                }
            }
            ui.label(RichText::new(t.mosaic_panel_hint).size(9.5).color(p.text_muted));

            // Start / Stop / Manual Assisted Next Panel Controls
            ui.horizontal_wrapped(|ui| {
                if !self.mosaic.is_active() {
                    let start_btn = egui::Button::new(RichText::new(t.mosaic_start_btn).strong())
                        .fill(p.accent_soft)
                        .stroke(Stroke::new(1.0_f32, p.accent));
                    if ui.add(start_btn).clicked() {
                        let first = self.mosaic.next_pending_panel().unwrap_or(0);
                        if first == 0 && self.mosaic.done_count() == self.mosaic.total_panels() {
                            self.mosaic.reset();
                        }
                        if let Some((dra, ddec)) = self.mosaic.select_panel_for_capture(first, mount_live) {
                            self.camera_mgr.indi.nudge_mount(dra, ddec);
                        }
                    }
                } else {
                    let stop_btn = egui::Button::new(RichText::new(t.mosaic_stop_btn).strong().color(Color32::WHITE))
                        .fill(p.rec_red);
                    if ui.add(stop_btn).clicked() {
                        self.capture_engine.stop_recording();
                        self.capture_settings.panel_tag = None;
                        self.mosaic.phase = MosaicPhase::Idle;
                        self.mosaic.status_msg = "Mosaic stopped".into();
                    }
                }
                if self.mosaic.phase == MosaicPhase::WaitingManualSlew {
                    if ui.button(t.mosaic_capture_panel_btn).clicked() {
                        self.start_current_mosaic_panel_capture();
                    }
                    if ui.small_button(t.mosaic_next_panel_btn).clicked() {
                        let cur = self.mosaic.current_idx;
                        if cur < self.mosaic.panels.len() {
                            self.mosaic.panels[cur] = MosaicPanelStatus::Done;
                        }
                        if let Some(next_i) = self.mosaic.next_pending_panel() {
                            self.mosaic.select_panel_for_capture(next_i, false);
                        } else {
                            self.mosaic.phase = MosaicPhase::Finished;
                        }
                    }
                }
                if ui.small_button(t.reset_btn).clicked() {
                    self.mosaic.reset();
                }
            });

            if !self.mosaic.status_msg.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "{} ({}/{})",
                        self.mosaic.status_msg,
                        self.mosaic.done_count(),
                        self.mosaic.total_panels()
                    ))
                    .monospace()
                    .size(10.0)
                    .color(p.accent),
                );
            }
        });
    }

    fn render_sequencer_panel(
        &mut self,
        ui: &mut egui::Ui,
        p: &AppPalette,
        indi_snap: &crate::camera::indi::IndiState,
    ) {
        let t = tr(self.language);
        section_card(ui, p, t.card_sequencer, |ui| {
            // Sequence Name + Save / Load .json
            ui.horizontal(|ui| {
                ui.label(RichText::new(t.seq_name_lbl).size(10.5));
                ui.add(egui::TextEdit::singleline(&mut self.sequencer.name).desired_width(120.0));
                if ui.small_button(t.save).clicked() {
                    let path = self.sequencer.sequence_file_path(&self.capture_settings.output_dir);
                    match self.sequencer.save_to_path(&path) {
                        Ok(()) => self.show_toast(format!(
                            "Saved {}",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        )),
                        Err(e) => self.show_toast(e),
                    }
                }
                if ui.small_button(t.load).clicked() {
                    let path = self.sequencer.sequence_file_path(&self.capture_settings.output_dir);
                    match self.sequencer.load_from_path(&path) {
                        Ok(()) => self.show_toast(format!(
                            "Loaded {}",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        )),
                        Err(e) => self.show_toast(e),
                    }
                }
            });

            // Add Step dropdown menu
            ui.menu_button(RichText::new(t.seq_add_step).size(11.0).color(p.accent), |ui| {
                if ui.button(t.seq_step_filter).clicked() {
                    self.sequencer.add_step(SequenceAction::SwitchFilter { slot: indi_snap.filter_slot });
                    ui.close_menu();
                }
                if ui.button(t.seq_step_autofocus).clicked() {
                    self.sequencer.add_step(SequenceAction::RunAutoFocus);
                    ui.close_menu();
                }
                if ui.button(t.seq_step_exp_gain).clicked() {
                    self.sequencer.add_step(SequenceAction::SetExposureGain {
                        exposure_ms: self.controls.exposure_us / 1000.0,
                        gain: self.controls.gain,
                    });
                    ui.close_menu();
                }
                if ui.button(t.seq_step_wait).clicked() {
                    self.sequencer.add_step(SequenceAction::WaitDelay { seconds: 10 });
                    ui.close_menu();
                }
                if ui.button(t.seq_step_capture).clicked() {
                    self.sequencer.add_step(SequenceAction::Capture {
                        count: 1,
                        limit_seconds: 60,
                        limit_frames: 1500,
                        use_frames: false,
                    });
                    ui.close_menu();
                }
                if ui.button(t.seq_step_park).clicked() {
                    self.sequencer.add_step(SequenceAction::ParkMount);
                    ui.close_menu();
                }
            });

            // Ordered Step List with inline editing + Up / Down / Duplicate / Delete
            let mut op: Option<(usize, u8)> = None; // 0=up, 1=down, 2=dup, 3=del
            let n_steps = self.sequencer.steps.len();
            let active_idx = if self.sequencer.is_active() {
                Some(self.sequencer.current_step)
            } else {
                None
            };
            let filter_names = &indi_snap.filter_names;

            for idx in 0..n_steps {
                let is_cur = active_idx == Some(idx);
                let is_done = active_idx.map(|a| idx < a).unwrap_or(false)
                    || self.sequencer.state == SequenceRunState::Completed;
                egui::Frame::none()
                    .fill(if is_cur { p.accent_soft } else { p.bg_input })
                    .rounding(Rounding::same(4.0))
                    .stroke(Stroke::new(
                        if is_cur { 1.2_f32 } else { 0.8_f32 },
                        if is_cur { p.accent } else if is_done { p.good } else { p.border },
                    ))
                    .inner_margin(egui::Margin::symmetric(5.0, 3.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let badge_col = if is_cur { p.accent } else if is_done { p.good } else { p.text_muted };
                            ui.label(RichText::new(format!("{}.", idx + 1)).monospace().strong().size(10.5).color(badge_col));
                            ui.label(
                                RichText::new(self.sequencer.steps[idx].summary(filter_names))
                                    .size(10.5)
                                    .color(p.text_primary),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("x").clicked() {
                                    op = Some((idx, 3));
                                }
                                if ui.small_button("+").clicked() {
                                    op = Some((idx, 2));
                                }
                                if ui.small_button("▼").clicked() {
                                    op = Some((idx, 1));
                                }
                                if ui.small_button("▲").clicked() {
                                    op = Some((idx, 0));
                                }
                            });
                        });

                        // Compact inline parameter editors for mutable steps
                        if !self.sequencer.is_active() {
                            match &mut self.sequencer.steps[idx] {
                                SequenceAction::SwitchFilter { slot } => {
                                    ui.horizontal_wrapped(|ui| {
                                        for (fi, fnm) in filter_names.iter().enumerate() {
                                            if ui.selectable_label(*slot == fi, fnm).clicked() {
                                                *slot = fi;
                                            }
                                        }
                                    });
                                }
                                SequenceAction::SetExposureGain { exposure_ms, gain } => {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("ms:").size(10.0));
                                        ui.add(egui::DragValue::new(exposure_ms).range(0.1..=60000.0).speed(1.0));
                                        ui.label(RichText::new("G:").size(10.0));
                                        ui.add(egui::DragValue::new(gain).range(0.0..=500.0).speed(1.0));
                                    });
                                }
                                SequenceAction::WaitDelay { seconds } => {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("s:").size(10.0));
                                        ui.add(egui::DragValue::new(seconds).range(1..=3600));
                                    });
                                }
                                SequenceAction::Capture {
                                    count,
                                    limit_seconds,
                                    limit_frames,
                                    use_frames,
                                } => {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(RichText::new("N:").size(10.0));
                                        ui.add(egui::DragValue::new(count).range(1..=50));
                                        if *use_frames {
                                            ui.add(egui::DragValue::new(limit_frames).range(1..=50000).suffix("f"));
                                        } else {
                                            ui.add(egui::DragValue::new(limit_seconds).range(1..=3600).suffix("s"));
                                        }
                                        ui.checkbox(use_frames, RichText::new("f").size(10.0));
                                    });
                                }
                                SequenceAction::RunAutoFocus | SequenceAction::ParkMount => {}
                            }
                        }
                    });
            }
            if let Some((idx, kind)) = op {
                if !self.sequencer.is_active() {
                    match kind {
                        0 => self.sequencer.move_up(idx),
                        1 => self.sequencer.move_down(idx),
                        2 => self.sequencer.duplicate(idx),
                        _ => self.sequencer.delete(idx),
                    }
                }
            }

            ui.add_space(3.0);

            // Start / Pause / Clean Stop Controls + Elapsed / Remaining Time
            ui.horizontal_wrapped(|ui| {
                if !self.sequencer.is_active() {
                    let btn = egui::Button::new(RichText::new(t.seq_start_btn).strong())
                        .fill(p.accent_soft)
                        .stroke(Stroke::new(1.0_f32, p.accent));
                    if ui.add(btn).clicked() {
                        if let Err(e) = self.sequencer.start() {
                            self.show_toast(e);
                        }
                    }
                } else {
                    let p_lbl = if self.sequencer.state == SequenceRunState::Paused {
                        t.seq_resume_btn
                    } else {
                        t.seq_pause_btn
                    };
                    if ui.button(p_lbl).clicked() {
                        self.sequencer.toggle_pause();
                    }
                    let stop_btn = egui::Button::new(
                        RichText::new(t.seq_stop_btn).strong().color(Color32::WHITE),
                    )
                    .fill(p.rec_red);
                    if ui.add(stop_btn).clicked() {
                        // Cleanly finalize any in-progress .SER or .FITS capture before stopping!
                        self.capture_engine.stop_recording();
                        self.autofocus.abort();
                        self.sequencer.stop();
                        self.show_toast(t.seq_stop_btn);
                    }
                }
            });

            if self.sequencer.is_active() || !self.sequencer.status_line.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "{}  •  {} {:.0}s  •  {} {:.0}s",
                        self.sequencer.status_line,
                        t.seq_elapsed_lbl,
                        self.sequencer.elapsed_secs(),
                        t.seq_remaining_lbl,
                        self.sequencer.estimated_remaining_secs()
                    ))
                    .monospace()
                    .size(10.0)
                    .color(if self.sequencer.is_running() { p.good } else { p.text_muted }),
                );
            }
        });
    }

    fn render_tab_assist(&mut self, ui: &mut egui::Ui, p: &AppPalette) {
        let t = tr(self.language);
        // 1. Full Live Histogram
        section_card(ui, p, t.card_hist_guide, |ui| {
            self.render_histogram_widget(ui, p, 110.0);
        });

        // 2. Focus Assist (Planetary / Lunar Edge-Contrast + Star FWHM/HFD + Bahtinov Mask)
        section_card(ui, p, t.card_focus_assist, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (short, m) in [
                    (t.focus_edge, FocusAssistMode::EdgeContrast),
                    (t.focus_fwhm_hfd, FocusAssistMode::MultiStarFwhm),
                    (t.focus_bahtinov, FocusAssistMode::BahtinovMask),
                ] {
                    if ui.selectable_label(self.focus_mode == m, short).clicked() {
                        self.focus_mode = m;
                        self.camera_mgr.set_bahtinov_sim(m == FocusAssistMode::BahtinovMask);
                    }
                }
            });

            // Focus Region Controls (User-Draggable Focus ROI Box or Active CutOut Box)
            ui.horizontal(|ui| {
                let draw_btn = egui::Button::new(RichText::new(
                    if self.focus_roi_edit_mode { t.drawing_focus_box } else { t.draw_focus_box }
                ).size(11.0))
                .fill(if self.focus_roi_edit_mode { p.accent_soft } else { p.bg_input });
                if ui.add(draw_btn).on_hover_text(t.focus_edit_hint).clicked() {
                    self.focus_roi_edit_mode = !self.focus_roi_edit_mode;
                    if self.focus_roi_edit_mode {
                        self.roi_edit_mode = false;
                        self.surface_tracker.pick_mode = false;
                        self.collimation.click_to_center_mode = false;
                    }
                }
                if self.focus_roi.is_some() {
                    if ui.small_button(t.clear_box).clicked() {
                        self.focus_roi = None;
                        self.focus_roi_edit_mode = false;
                        reset_focus_peak(&mut self.focus_metrics);
                    }
                }
            });

            let region_lbl = if let Some(fr) = self.focus_roi {
                format!("{} ROI {}x{} @ ({},{})", t.region_lbl, fr.width, fr.height, fr.x, fr.y)
            } else if self.auto_center.cutout_enabled {
                if let Some(cr) = self.auto_center.cutout_rect {
                    format!("{} CutOut ({}x{})", t.region_lbl, cr.width, cr.height)
                } else {
                    format!("{} CutOut (...)", t.region_lbl)
                }
            } else {
                format!("{} {}", t.region_lbl, t.region_full)
            };
            ui.label(RichText::new(region_lbl).size(10.5).color(p.text_muted));

            match self.focus_mode {
                FocusAssistMode::EdgeContrast => {
                    let pct_peak = if self.focus_metrics.edge_peak > 0.01 {
                        (self.focus_metrics.edge_score / self.focus_metrics.edge_peak * 100.0).clamp(0.0, 100.0)
                    } else {
                        0.0
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!("{} {:.1}", t.score_lbl, self.focus_metrics.edge_score))
                                .strong()
                                .color(p.accent),
                        );
                        ui.label(
                            RichText::new(format!("{} {:.1} ({:.0}%)", t.peak_lbl, self.focus_metrics.edge_peak, pct_peak))
                                .color(p.good),
                        );
                        if ui.small_button(t.reset_peak).clicked() {
                            reset_focus_peak(&mut self.focus_metrics);
                        }
                    });
                    self.render_focus_graph(ui, p, 78.0);
                    ui.label(RichText::new(t.focus_tip).size(10.5).color(p.text_muted));
                }
                FocusAssistMode::MultiStarFwhm => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{} {}", t.stars_lbl, self.focus_metrics.stars.len()));
                        ui.label(
                            RichText::new(format!("{} {:.2} px", t.mean_fwhm, self.focus_metrics.mean_fwhm))
                                .strong()
                                .color(p.accent),
                        );
                        ui.label(
                            RichText::new(format!("{} {:.2} px", t.hfd_lbl, self.focus_metrics.mean_hfd))
                                .color(p.text_primary),
                        );
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!("{} {:.2} px", t.best_fwhm_lbl, self.focus_metrics.best_fwhm))
                                .strong()
                                .color(p.good),
                        );
                        if ui.small_button(t.reset_best).clicked() {
                            reset_focus_peak(&mut self.focus_metrics);
                        }
                    });
                    self.render_fwhm_graph(ui, p, 78.0);
                    ui.checkbox(&mut self.overlays.show_fwhm_boxes, t.show_fwhm_ov);
                }
                FocusAssistMode::BahtinovMask => {
                    let err_px = self.focus_metrics.bahtinov_error_px;
                    let err_as = self.focus_metrics.bahtinov_error_arcsec;
                    let col = if self.focus_metrics.bahtinov_in_focus { p.good } else { p.warn };
                    ui.horizontal_wrapped(|ui| {
                        if self.focus_metrics.bahtinov_in_focus {
                            egui::Frame::none()
                                .fill(Color32::from_rgba_unmultiplied(34, 197, 94, 45))
                                .rounding(Rounding::same(4.0))
                                .stroke(Stroke::new(1.0_f32, p.good))
                                .inner_margin(egui::Margin::symmetric(6.0, 2.0))
                                .show(ui, |ui| {
                                    ui.label(RichText::new(t.bahtinov_in_focus_badge).strong().size(11.0).color(p.good));
                                });
                        } else {
                            let dir = if err_px > 0.0 { t.bahtinov_in } else { t.bahtinov_out };
                            ui.label(RichText::new(dir).strong().size(11.0).color(col));
                        }
                        ui.label(
                            RichText::new(format!("{} {:+.2} px ({:+.2}\")", t.bahtinov_meter_lbl, err_px, err_as))
                                .monospace()
                                .size(10.5)
                                .color(col),
                        );
                    });
                    self.render_bahtinov_meter(ui, p, 28.0);
                    ui.checkbox(&mut self.overlays.show_bahtinov_lines, t.show_bahtinov_ov);
                }
            }
        });

        // 2b. INDI Motorized Focuser & V-Curve Auto-Focus (also in Hardware tab)
        let indi_snap_assist = self.camera_mgr.indi.state.lock().unwrap().clone();
        self.render_focuser_panel(ui, p, &indi_snap_assist);

        // 2c. Guided Polar Alignment Assistant (also accessible from Tools dropdown)
        self.render_polar_align_panel(ui, p);

        // 2d. Optical Collimation Assistant (Newtonian, Mak & SCT — also in Tools dropdown)
        self.render_collimation_panel(ui, p);

        // 3. Real-Time Planet Auto-Align, Lunar/Solar Surface Tracking, CutOut Box & Auto-Guide
        section_card(ui, p, t.card_auto_align_cutout, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.tracking_mode_lbl).size(11.0));
                if ui
                    .selectable_label(
                        self.surface_tracker.mode == TrackingMode::PlanetaryCentroid,
                        t.track_planet_centroid,
                    )
                    .clicked()
                {
                    self.surface_tracker.mode = TrackingMode::PlanetaryCentroid;
                    self.surface_tracker.pick_mode = false;
                }
                if ui
                    .selectable_label(
                        self.surface_tracker.mode == TrackingMode::SurfaceFeature,
                        t.track_surface_feature,
                    )
                    .clicked()
                {
                    self.surface_tracker.mode = TrackingMode::SurfaceFeature;
                }
            });

            if self.surface_tracker.mode == TrackingMode::SurfaceFeature {
                ui.horizontal_wrapped(|ui| {
                    let pick_btn = egui::Button::new(
                        RichText::new(if self.surface_tracker.pick_mode {
                            t.picking_surface_anchor
                        } else {
                            t.pick_surface_anchor
                        })
                        .size(11.0),
                    )
                    .fill(if self.surface_tracker.pick_mode { p.accent_soft } else { p.bg_input });
                    if ui.add(pick_btn).on_hover_text(t.surface_pick_hint).clicked() {
                        self.surface_tracker.pick_mode = !self.surface_tracker.pick_mode;
                        if self.surface_tracker.pick_mode {
                            self.roi_edit_mode = false;
                            self.focus_roi_edit_mode = false;
                            self.collimation.click_to_center_mode = false;
                        }
                    }
                    if self.surface_tracker.has_template() {
                        if ui.small_button(t.clear_anchor).clicked() {
                            self.surface_tracker.clear();
                            self.surface_tracker.pick_mode = false;
                        }
                        ui.label(
                            RichText::new(format!(
                                "{} {:.0}%",
                                t.surface_confidence,
                                self.surface_tracker.confidence * 100.0
                            ))
                            .monospace()
                            .size(10.5)
                            .color(if self.surface_tracker.locked { p.good } else { p.warn }),
                        );
                    }
                });
            }

            ui.checkbox(&mut self.auto_center.auto_align, t.auto_align_chk);
            ui.checkbox(&mut self.planetary_guide.enabled, t.planetary_guide_chk);
            ui.checkbox(&mut self.auto_center.cutout_enabled, t.cutout_chk);
            ui.horizontal_wrapped(|ui| {
                ui.label(t.box_lbl);
                for (lbl, cw, ch) in CUTOUT_PRESETS {
                    let is_cur = self.auto_center.cutout_w == cw && self.auto_center.cutout_h == ch;
                    if ui.selectable_label(is_cur, lbl).clicked() {
                        self.auto_center.cutout_w = cw;
                        self.auto_center.cutout_h = ch;
                    }
                }
            });
            if self.surface_tracker.mode == TrackingMode::PlanetaryCentroid {
                ui.horizontal(|ui| {
                    ui.label(t.threshold_lbl);
                    ui.add(egui::Slider::new(&mut self.auto_center.threshold_pct, 5.0..=60.0).suffix("%"));
                });
            }
            if self.auto_center.tracking_active()
                || (self.surface_tracker.mode == TrackingMode::SurfaceFeature
                    && self.surface_tracker.has_template())
            {
                let (txt, col) = if self.auto_center.locked {
                    (
                        format!(
                            "{} • ({:.1}, {:.1}) • {}x{}",
                            t.locked_lbl,
                            self.auto_center.centroid_x,
                            self.auto_center.centroid_y,
                            self.auto_center.cutout_w,
                            self.auto_center.cutout_h
                        ),
                        p.good,
                    )
                } else if self.auto_center.holding_last {
                    (
                        format!(
                            "{} • ({:.1}, {:.1})",
                            t.holding_last_lbl, self.auto_center.centroid_x, self.auto_center.centroid_y
                        ),
                        p.warn,
                    )
                } else {
                    (t.searching_planet.into(), p.warn)
                };
                ui.label(RichText::new(txt).size(11.0).color(col));
            }
        });

        // 4. Real-Time Seeing Monitor & Seeing-Triggered Auto-Capture Gate
        section_card(ui, p, t.card_seeing_monitor, |ui| {
            let q_col = if self.seeing_monitor.current_pct >= 70.0 {
                p.good
            } else if self.seeing_monitor.current_pct >= 45.0 {
                p.warn
            } else {
                p.danger
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} {:.0}%",
                        t.seeing_quality_lbl, self.seeing_monitor.current_pct
                    ))
                    .strong()
                    .color(q_col),
                );
                ui.label(
                    RichText::new(format!(
                        "{} {:.0}%",
                        t.seeing_avg_lbl, self.seeing_monitor.average_pct
                    ))
                    .size(11.0)
                    .color(p.text_muted),
                );
                ui.checkbox(&mut self.seeing_show_hud, RichText::new(t.seeing_show_hud).size(10.5));
                if ui.small_button(t.reset_btn).clicked() {
                    self.seeing_monitor.reset();
                }
            });
            self.render_seeing_graph(ui, p, 64.0);
            ui.checkbox(&mut self.seeing_monitor.gate_enabled, t.seeing_gate_chk);
            if self.seeing_monitor.gate_enabled {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.seeing_min_quality).size(11.0));
                    ui.add(
                        egui::Slider::new(&mut self.seeing_monitor.threshold_pct, 10.0..=95.0)
                            .fixed_decimals(0)
                            .suffix("%"),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    if self.seeing_monitor.paused_waiting {
                        ui.label(
                            RichText::new(t.seeing_waiting_hud)
                                .strong()
                                .size(11.0)
                                .color(p.warn),
                        );
                    }
                    ui.label(
                        RichText::new(format!(
                            "{} {}",
                            t.seeing_skipped, self.seeing_monitor.skipped_frames
                        ))
                        .monospace()
                        .size(10.5)
                        .color(p.text_muted),
                    );
                });
            }
        });

        // 5. Planetary & Lunar Live Stacking (Preview-Only with Wavelet Sharpening)
        section_card(ui, p, t.card_live_stack, |ui| {
            ui.horizontal_wrapped(|ui| {
                let was_on = self.live_stacker.enabled;
                if ui.checkbox(&mut self.live_stacker.enabled, t.enable_live_stack).changed()
                    && self.live_stacker.enabled
                    && !was_on
                {
                    self.live_stacker.reset();
                }
                ui.label(
                    RichText::new(format!(
                        "{} {}  •  {} {}",
                        t.stacked_lbl,
                        self.live_stacker.stacked_count,
                        t.rejected_lbl,
                        self.live_stacker.rejected_count
                    ))
                    .monospace()
                    .size(10.5)
                    .color(if self.live_stacker.enabled { p.good } else { p.text_muted }),
                );
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.keep_best_lbl).size(11.0));
                for pct in [20.0f32, 50.0, 100.0] {
                    if ui
                        .selectable_label(
                            (self.live_stacker.keep_best_pct - pct).abs() < 1.0,
                            format!("{:.0}%", pct),
                        )
                        .clicked()
                    {
                        self.live_stacker.keep_best_pct = pct;
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new(t.fine_detail_lbl).size(10.5));
                ui.add(
                    egui::Slider::new(&mut self.live_stacker.fine_detail, 0.0..=2.5)
                        .fixed_decimals(2),
                );
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new(t.medium_detail_lbl).size(10.5));
                ui.add(
                    egui::Slider::new(&mut self.live_stacker.medium_detail, 0.0..=2.5)
                        .fixed_decimals(2),
                );
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new(t.denoise_lbl).size(10.5));
                ui.add(
                    egui::Slider::new(&mut self.live_stacker.denoise, 0.0..=1.0)
                        .fixed_decimals(2),
                );
            });
            ui.horizontal_wrapped(|ui| {
                if ui.small_button(t.reset_stack).clicked() {
                    self.live_stacker.reset();
                }
                if ui.small_button(t.save_png).clicked() {
                    if let Some(cam) = self.camera_mgr.selected_camera().cloned() {
                        let (w, h) = self.live_stacker.dims();
                        match save_rgb_snapshot(
                            &self.live_stacker.last_output_rgb,
                            w,
                            h,
                            CaptureFormat::Png,
                            &self.capture_settings,
                            &cam,
                            &self.controls,
                        ) {
                            Ok(path) => self.show_toast(format!(
                                "Stack PNG: {}",
                                path.file_name().unwrap_or_default().to_string_lossy()
                            )),
                            Err(e) => self.show_toast(e),
                        }
                    }
                }
                if ui.small_button(t.save_fits).clicked() {
                    if let Some(cam) = self.camera_mgr.selected_camera().cloned() {
                        let (w, h) = self.live_stacker.dims();
                        match save_rgb_snapshot(
                            &self.live_stacker.last_output_rgb,
                            w,
                            h,
                            CaptureFormat::Fits,
                            &self.capture_settings,
                            &cam,
                            &self.controls,
                        ) {
                            Ok(path) => self.show_toast(format!(
                                "Stack FITS: {}",
                                path.file_name().unwrap_or_default().to_string_lossy()
                            )),
                            Err(e) => self.show_toast(e),
                        }
                    }
                }
            });
            ui.label(RichText::new(t.live_stack_preview_only).size(10.0).color(p.text_muted));
        });

        // 6. ADC (Atmospheric Dispersion Corrector) Alignment Assistant
        section_card(ui, p, t.card_adc_tuning, |ui| {
            ui.checkbox(&mut self.adc_analyzer.enabled, t.enable_adc_chk);
            if self.adc_analyzer.enabled {
                if self.adc_analyzer.valid {
                    ui.horizontal(|ui| {
                        self.render_adc_bullseye(ui, p, 96.0);
                        ui.vertical(|ui| {
                            if self.adc_analyzer.aligned {
                                egui::Frame::none()
                                    .fill(Color32::from_rgba_unmultiplied(34, 197, 94, 45))
                                    .rounding(Rounding::same(4.0))
                                    .stroke(Stroke::new(1.0_f32, p.good))
                                    .inner_margin(egui::Margin::symmetric(6.0, 2.0))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(t.adc_aligned)
                                                .strong()
                                                .size(11.5)
                                                .color(p.good),
                                        );
                                    });
                            }
                            ui.label(
                                RichText::new(format!(
                                    "{} {:.2} px",
                                    t.adc_dispersion, self.adc_analyzer.dispersion_px
                                ))
                                .monospace()
                                .strong()
                                .size(11.0)
                                .color(if self.adc_analyzer.aligned { p.good } else { p.warn }),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{} {:+.2}, {:+.2} px",
                                    t.adc_red_vs_green,
                                    self.adc_analyzer.dx_r,
                                    self.adc_analyzer.dy_r
                                ))
                                .monospace()
                                .size(10.0)
                                .color(p.hist_r),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{} {:+.2}, {:+.2} px",
                                    t.adc_blue_vs_green,
                                    self.adc_analyzer.dx_b,
                                    self.adc_analyzer.dy_b
                                ))
                                .monospace()
                                .size(10.0)
                                .color(p.hist_b),
                            );
                        });
                    });
                } else {
                    ui.label(RichText::new(t.adc_no_planet).size(10.5).color(p.text_muted));
                }
            }
        });

        // 4. Preprocessing / Calibration (Live Dark & Flat)
        let cur_w = self.preview_size.0.max(1) as u32;
        let cur_h = self.preview_size.1.max(1) as u32;
        section_card(ui, p, t.card_calibration, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.dark_frames).size(11.0));
                for n in [10u32, 20, 50] {
                    if ui.selectable_label(self.calibration.dark_target_frames == n, format!("{}", n)).clicked() {
                        self.calibration.dark_target_frames = n;
                    }
                }
                if ui.button(t.capture_dark).clicked() {
                    let n = self.calibration.dark_target_frames;
                    self.calibration.start_dark_capture(n);
                    self.show_toast(format!("{} ({} {})", t.capture_dark, n, t.frames_unit));
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.calibration.apply_dark, t.apply_live_dark);
                if ui.small_button(t.save).clicked() {
                    let path = self.calibration_path("dark", self.calibration.dark_w.max(cur_w), self.calibration.dark_h.max(cur_h));
                    match self.calibration.save_dark(&path) {
                        Ok(()) => self.show_toast(format!("{} {}", t.save, path.file_name().unwrap_or_default().to_string_lossy())),
                        Err(e) => self.show_toast(e),
                    }
                }
                if ui.small_button(t.load).clicked() {
                    let path = self.calibration_path("dark", cur_w, cur_h);
                    match self.calibration.load_dark(&path) {
                        Ok(()) => self.show_toast(format!("{} {}", t.load, path.file_name().unwrap_or_default().to_string_lossy())),
                        Err(e) => self.show_toast(e),
                    }
                }
                if ui.small_button(t.clear).clicked() {
                    self.calibration.clear_dark();
                }
            });
            if self.calibration.capturing_dark_remaining > 0 {
                ui.label(RichText::new(format!("{} ({})", t.averaging_dark, self.calibration.capturing_dark_remaining)).size(10.5).color(p.accent));
            } else if self.calibration.master_dark.is_some() {
                ui.label(
                    RichText::new(format!(
                        "{} {}x{} ({}-bit, {} {})",
                        t.master_dark_lbl,
                        self.calibration.dark_w,
                        self.calibration.dark_h,
                        self.calibration.dark_bit_depth,
                        self.calibration.dark_frames_count,
                        t.frames_unit
                    ))
                    .size(10.5)
                    .color(p.good),
                );
            }

            ui.separator();

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.flat_frames).size(11.0));
                for n in [10u32, 20, 50] {
                    if ui.selectable_label(self.calibration.flat_target_frames == n, format!("{}", n)).clicked() {
                        self.calibration.flat_target_frames = n;
                    }
                }
                if ui.button(t.capture_flat).clicked() {
                    let n = self.calibration.flat_target_frames;
                    self.calibration.start_flat_capture(n);
                    self.show_toast(format!("{} ({} {})", t.capture_flat, n, t.frames_unit));
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.calibration.apply_flat, t.apply_live_flat);
                if ui.small_button(t.save).clicked() {
                    let path = self.calibration_path("flat", self.calibration.flat_w.max(cur_w), self.calibration.flat_h.max(cur_h));
                    match self.calibration.save_flat(&path) {
                        Ok(()) => self.show_toast(format!("{} {}", t.save, path.file_name().unwrap_or_default().to_string_lossy())),
                        Err(e) => self.show_toast(e),
                    }
                }
                if ui.small_button(t.load).clicked() {
                    let path = self.calibration_path("flat", cur_w, cur_h);
                    match self.calibration.load_flat(&path) {
                        Ok(()) => self.show_toast(format!("{} {}", t.load, path.file_name().unwrap_or_default().to_string_lossy())),
                        Err(e) => self.show_toast(e),
                    }
                }
                if ui.small_button(t.clear).clicked() {
                    self.calibration.clear_flat();
                }
            });
            if self.calibration.capturing_flat_remaining > 0 {
                ui.label(RichText::new(format!("{} ({})", t.averaging_flat, self.calibration.capturing_flat_remaining)).size(10.5).color(p.accent));
            } else if self.calibration.master_flat.is_some() {
                ui.label(
                    RichText::new(format!(
                        "{} {}x{} ({}-bit, {} {})",
                        t.master_flat_lbl,
                        self.calibration.flat_w,
                        self.calibration.flat_h,
                        self.calibration.flat_bit_depth,
                        self.calibration.flat_frames_count,
                        t.frames_unit
                    ))
                    .size(10.5)
                    .color(p.good),
                );
            }

            if let Some(ref warn) = self.calibration.mismatch_warning {
                ui.add_space(2.0);
                ui.label(RichText::new(warn).size(10.0).color(p.warn));
            }

            ui.separator();

            // Live Horizontal Banding Suppression Filter (CMOS Row-Bias Correction)
            ui.checkbox(&mut self.banding_filter.enabled, t.banding_reduce_chk);
            if self.banding_filter.enabled {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.banding_strength).size(11.0));
                    let mut pct = self.banding_filter.strength * 100.0;
                    if ui
                        .add(
                            egui::Slider::new(&mut pct, 0.0..=100.0)
                                .fixed_decimals(0)
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.banding_filter.strength = (pct / 100.0).clamp(0.0, 1.0);
                    }
                });
                ui.checkbox(&mut self.banding_filter.apply_to_recording, t.banding_apply_rec)
                    .on_hover_text(t.banding_apply_rec_tip);
            }
        });

        // 5. Alignment & Collimation Overlays (Preview-Only)
        section_card(ui, p, t.card_overlays, |ui| {
            ui.checkbox(&mut self.overlays.enabled, t.enable_overlays);
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.overlays.crosshair, t.ov_crosshair);
                ui.checkbox(&mut self.overlays.bullseye, t.ov_bullseye);
                ui.checkbox(&mut self.overlays.grid, t.ov_grid);
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(t.ov_color);
                for col in OverlayColor::ALL {
                    if ui.selectable_label(self.overlays.color == col, t.overlay_color_label(col)).clicked() {
                        self.overlays.color = col;
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label(t.ov_opacity);
                ui.add(
                    egui::Slider::new(&mut self.overlays.opacity_pct, 10.0..=100.0)
                        .fixed_decimals(0)
                        .suffix("%"),
                );
            });
            ui.label(RichText::new(t.ov_preview_only).size(10.0).color(p.text_muted));

            let has_ov_plugins = self
                .plugin_mgr
                .plugins
                .iter()
                .any(|pl| pl.enabled && matches!(pl.payload, Some(PluginPayload::Overlay(_))));
            if has_ov_plugins {
                ui.separator();
                ui.label(RichText::new(t.plugins_custom_overlays_hdr).strong().size(10.5).color(p.accent));
                for pl in &mut self.plugin_mgr.plugins {
                    if pl.enabled && matches!(pl.payload, Some(PluginPayload::Overlay(_))) {
                        ui.checkbox(&mut pl.overlay_active, &pl.manifest.name);
                    }
                }
            }
        });

        // 6. INDI Mount Control & Planetary Auto-Guiding
        let indi_snap = self.camera_mgr.indi.state.lock().unwrap().clone();
        self.render_mount_panel(ui, p, &indi_snap);
    }

    /// Reusable INDI Mount Slew Pad (press-and-hold N/S/E/W + STOP, Slew Rate, RA/Dec, Sync/Park)
    /// and Planetary Auto-Guiding (`TELESCOPE_TIMED_GUIDE_NS/WE`) panel.
    fn render_mount_panel(
        &mut self,
        ui: &mut egui::Ui,
        p: &AppPalette,
        indi_snap: &crate::camera::indi::IndiState,
    ) {
        let t = tr(self.language);
        section_card(ui, p, t.card_mount_guide, |ui| {
            // Connection status & live RA / Dec
            let (st_txt, st_col) = if indi_snap.connected && indi_snap.mount_live {
                (format!("{}: {}", t.mount_connected, indi_snap.mount_name), p.good)
            } else {
                (t.mount_offline.into(), p.text_muted)
            };
            ui.label(RichText::new(st_txt).size(10.5).color(st_col));

            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("RA: {}", format_hms(indi_snap.ra_hours)))
                        .monospace()
                        .size(11.0)
                        .color(p.text_primary),
                );
                ui.label(
                    RichText::new(format!("Dec: {}", format_dms(indi_snap.dec_deg)))
                        .monospace()
                        .size(11.0)
                        .color(p.text_primary),
                );
            });

            // Track, Sync, Park/Unpark controls
            ui.horizontal_wrapped(|ui| {
                let mut trk = indi_snap.tracking;
                if ui.checkbox(&mut trk, t.track_chk).changed() {
                    self.camera_mgr.indi.state.lock().unwrap().tracking = trk;
                }
                if ui.small_button(t.sync_btn).clicked() {
                    self.camera_mgr.indi.sync_mount();
                    self.show_toast(format!("{} RA/Dec", t.sync_btn));
                }
                let park_lbl = if indi_snap.mount_parked { t.unpark_btn } else { t.park_btn };
                if ui.small_button(park_lbl).clicked() {
                    self.camera_mgr.indi.toggle_park_mount();
                    self.show_toast(park_lbl);
                }
            });

            ui.add_space(3.0);

            // Slew Rate Selector: Guide / Center / Find / Max
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.slew_rate_lbl).size(11.0));
                for (idx, lbl) in [
                    (0u8, t.rate_guide),
                    (1u8, t.rate_center),
                    (2u8, t.rate_find),
                    (3u8, t.rate_max),
                ] {
                    if ui.selectable_label(indi_snap.slew_rate == idx, lbl).clicked() {
                        self.camera_mgr.indi.set_slew_rate(idx);
                    }
                }
            });

            ui.add_space(3.0);

            // Press-and-Hold Directional Pad (N / S / E / W + central STOP)
            let mut held_ns = 0i8;
            let mut held_we = 0i8;
            let btn_sz = Vec2::new(56.0, 26.0);
            ui.vertical_centered(|ui| {
                let n_resp = ui.add_sized(btn_sz, egui::Button::new(RichText::new("▲ N").strong()));
                if n_resp.is_pointer_button_down_on() {
                    held_ns = 1;
                }
                ui.horizontal(|ui| {
                    let pad = ((ui.available_width() - 186.0) * 0.5).max(0.0);
                    ui.add_space(pad);
                    let w_resp = ui.add_sized(btn_sz, egui::Button::new(RichText::new("◀ W").strong()));
                    if w_resp.is_pointer_button_down_on() {
                        held_we = 1;
                    }
                    let stop_btn = egui::Button::new(RichText::new(t.stop_btn).strong().color(Color32::WHITE))
                        .fill(p.rec_red);
                    if ui.add_sized(Vec2::new(62.0, 26.0), stop_btn).clicked() {
                        self.camera_mgr.indi.stop_mount();
                        self.mount_held_ns = 0;
                        self.mount_held_we = 0;
                    }
                    let e_resp = ui.add_sized(btn_sz, egui::Button::new(RichText::new("E ▶").strong()));
                    if e_resp.is_pointer_button_down_on() {
                        held_we = -1;
                    }
                });
                let s_resp = ui.add_sized(btn_sz, egui::Button::new(RichText::new("▼ S").strong()));
                if s_resp.is_pointer_button_down_on() {
                    held_ns = -1;
                }
            });

            if held_ns != self.mount_held_ns || held_we != self.mount_held_we || held_ns != 0 || held_we != 0 {
                self.camera_mgr.indi.set_mount_motion(held_ns, held_we);
                self.mount_held_ns = held_ns;
                self.mount_held_we = held_we;
            }

            ui.separator();

            // Planetary Auto-Guiding (INDI Timed Pulse Guiding)
            ui.checkbox(&mut self.planetary_guide.enabled, t.planetary_guide_chk);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.deadzone_lbl).size(10.5));
                ui.add(
                    egui::DragValue::new(&mut self.planetary_guide.deadzone_px)
                        .range(0.2..=15.0)
                        .speed(0.1)
                        .fixed_decimals(1)
                        .suffix(" px"),
                );
                if ui.small_button(t.lock_here_btn).clicked() && self.auto_center.has_valid_centroid {
                    self.planetary_guide.lock_point =
                        Some((self.auto_center.centroid_x, self.auto_center.centroid_y));
                }
                if ui.small_button(t.lock_center_btn).clicked() {
                    self.planetary_guide.lock_point = None;
                }
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new(t.aggressiveness_lbl).size(10.5));
                ui.add(
                    egui::Slider::new(&mut self.planetary_guide.aggressiveness_pct, 10.0..=100.0)
                        .fixed_decimals(0)
                        .suffix("%"),
                );
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new(t.max_pulse_lbl).size(10.5));
                ui.add(
                    egui::DragValue::new(&mut self.planetary_guide.max_pulse_ms)
                        .range(50..=3000)
                        .speed(10)
                        .suffix(" ms"),
                );
                ui.checkbox(&mut self.planetary_guide.invert_ra, t.invert_ra);
                ui.checkbox(&mut self.planetary_guide.invert_dec, t.invert_dec);
            });

            if self.planetary_guide.enabled {
                let g_txt = format!(
                    "{}: ΔX {:+.1}px ΔY {:+.1}px • RA {}ms Dec {}ms (#{})",
                    t.guiding_hud,
                    self.planetary_guide.last_dx,
                    self.planetary_guide.last_dy,
                    self.planetary_guide.last_ra_pulse_ms,
                    self.planetary_guide.last_dec_pulse_ms,
                    indi_snap.total_guide_pulses
                );
                ui.label(
                    RichText::new(g_txt)
                        .monospace()
                        .size(10.5)
                        .color(if self.auto_center.locked { p.good } else { p.warn }),
                );
            }
        });
    }

    fn render_tab_hardware(&mut self, ui: &mut egui::Ui, p: &AppPalette) {
        let t = tr(self.language);
        let indi_snap = self.camera_mgr.indi.state.lock().unwrap().clone();

        // Language Selector Card (EN / PT-BR / 日本語)
        section_card(ui, p, t.card_language, |ui| {
            let prev = self.language;
            ui.horizontal(|ui| {
                for lang in Language::ALL {
                    let active = self.language == lang;
                    let btn = egui::Button::new(
                        RichText::new(lang.short_label())
                            .strong()
                            .size(11.5)
                            .color(if active { p.text_primary } else { p.text_muted }),
                    )
                    .fill(if active { p.accent_soft } else { p.bg_control })
                    .stroke(Stroke::new(
                        if active { 1.4_f32 } else { 1.0_f32 },
                        if active { p.accent } else { p.border },
                    ));
                    if ui.add(btn).clicked() {
                        self.language = lang;
                    }
                }
            });
            if self.language != prev {
                self.persist_app_config();
                self.show_toast(self.language.full_label());
            }
        });

        // 0. Native Linux Backends & Sensor Database Status Matrix
        section_card(ui, p, t.card_hw_matrix, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("V4L2:").strong().size(11.5));
                let (txt, col) = if self.camera_mgr.v4l2_count > 0 {
                    (format!("{} ({} /dev/video*)", t.hw_active, self.camera_mgr.v4l2_count), p.good)
                } else {
                    (format!("{} (0 /dev/video*)", t.hw_ready), p.text_muted)
                };
                ui.label(RichText::new(txt).size(10.5).color(col));
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("libgphoto2:").strong().size(11.5));
                let lib_col = if self.camera_mgr.dslr_status.libgphoto2_loaded || self.camera_mgr.dslr_status.cli_available {
                    p.good
                } else {
                    p.warn
                };
                ui.label(RichText::new(&self.camera_mgr.dslr_status.library_line).size(10.5).color(lib_col));
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("DSLR:").strong().size(11.0));
                let st_col = if self.camera_mgr.dslr_status.usb_busy_warning.is_some()
                    || self.camera_mgr.dslr_status.status_msg.contains("USB busy")
                {
                    p.danger
                } else if self.camera_mgr.dslr_status.detected_count > 0 {
                    p.good
                } else {
                    p.text_muted
                };
                ui.label(RichText::new(&self.camera_mgr.dslr_status.status_msg).size(10.5).color(st_col));
            });

            ui.horizontal(|ui| {
                ui.label(RichText::new("INDI:").strong().size(11.5));
                let (itxt, icol) = if indi_snap.connected {
                    (
                        format!(
                            "{} ({}:{} • {} cam)",
                            t.hw_active,
                            indi_snap.host,
                            indi_snap.port,
                            indi_snap.cameras.len()
                        ),
                        p.good,
                    )
                } else {
                    (t.hw_inactive.into(), p.text_muted)
                };
                ui.label(RichText::new(itxt).size(10.5).color(icol));
            });

            ui.separator();

            let db = &self.camera_mgr.sensor_db;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.sensor_db_lbl).strong().size(11.5));
                let (s_txt, s_col) = if db.refs_profiles_loaded > 0 {
                    (
                        format!(
                            "{} sharpcap_refs/ ({} files) + {} built-in",
                            db.refs_profiles_loaded, db.refs_files_parsed, db.builtin_profiles_loaded
                        ),
                        p.good,
                    )
                } else {
                    (
                        format!("0 sharpcap_refs/ + {} built-in", db.builtin_profiles_loaded),
                        p.accent,
                    )
                };
                ui.label(RichText::new(s_txt).size(10.5).color(s_col));
            });

            if let Some(cam) = self.camera_mgr.selected_camera() {
                let sname = cam.sensor_name.as_deref().unwrap_or("Generic");
                ui.label(
                    RichText::new(format!(
                        "{} {} • {:.2}µm • Bayer: {} • {}-bit",
                        t.active_sensor_lbl,
                        sname,
                        cam.pixel_size_um,
                        cam.native_bayer.label(),
                        cam.max_bit_depth
                    ))
                    .size(10.0)
                    .color(p.text_muted),
                );
            }

            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button(t.rescan_all).clicked() {
                    self.camera_mgr.refresh_cameras();
                    self.show_toast(t.rescan_all);
                }
                if ui.button(t.release_gvfs).clicked() {
                    let msg = crate::camera::dslr::release_gvfs_gphoto2();
                    self.camera_mgr.refresh_cameras();
                    self.show_toast(msg);
                }
            });
        });

        // 1. Native Linux .so Vendor SDK Status Matrix (libloading)
        section_card(ui, p, t.card_sdks, |ui| {
            for st in &self.camera_mgr.sdk_statuses {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(st.vendor).strong().size(11.0));
                    ui.label(RichText::new(st.so_name).monospace().size(10.0).color(p.text_muted));
                });
                let (lbl, col) = if st.loaded {
                    let path_str = st.loaded_path.as_deref().unwrap_or(st.so_name);
                    (
                        format!("  {}: {} ({} cam)", t.sdk_loaded, path_str, st.detected_cameras),
                        p.good,
                    )
                } else {
                    (format!("  {}", t.sdk_not_installed), p.text_muted)
                };
                ui.label(RichText::new(lbl).size(10.0).color(col));
            }
        });

        // 2. Real INDI Server Connection (Universal Auto-Discovery)
        section_card(ui, p, t.card_indi, |ui| {
            ui.horizontal(|ui| {
                ui.label(t.host_lbl);
                ui.add(egui::TextEdit::singleline(&mut self.indi_host_edit).desired_width(110.0));
                ui.label(t.port_lbl);
                ui.add(egui::DragValue::new(&mut self.indi_port_edit).range(1..=65535));
            });
            ui.horizontal(|ui| {
                if !indi_snap.connected {
                    if ui.button(t.connect_indi).clicked() {
                        self.camera_mgr.indi.connect(self.indi_host_edit.clone(), self.indi_port_edit);
                    }
                } else if ui.button(t.disconnect_indi).clicked() {
                    self.camera_mgr.indi.disconnect();
                    self.camera_mgr.refresh_cameras();
                }
                if ui.small_button(t.refresh_devices).clicked() {
                    self.camera_mgr.refresh_cameras();
                }
            });
            ui.label(
                RichText::new(&indi_snap.status_msg)
                    .size(11.0)
                    .color(if indi_snap.connected { p.good } else { p.text_muted }),
            );
            if indi_snap.connected && !indi_snap.cameras.is_empty() {
                let summary: Vec<String> = indi_snap
                    .cameras
                    .values()
                    .map(|c| match &c.driver_name {
                        Some(d) => format!("{} ({})", c.device, d),
                        None => c.device.clone(),
                    })
                    .collect();
                ui.label(
                    RichText::new(format!(
                        "INDI: {} (BLOB: {})",
                        summary.join(", "),
                        indi_snap.last_blob_frames
                    ))
                    .size(10.5)
                    .color(p.accent),
                );
            }
        });

        // 3. INDI Focuser Control & V-Curve Auto-Focus
        self.render_focuser_panel(ui, p, &indi_snap);

        // 4. Mount Control & Planetary Auto-Guiding
        self.render_mount_panel(ui, p, &indi_snap);

        // 5. INDI Filter Wheel Control
        self.render_filter_wheel_panel(ui, p, &indi_snap);
    }

    /// Reusable INDI Motorized Focuser Control + V-Curve Auto-Focus Panel (Hardware & Assist tabs).
    fn render_focuser_panel(
        &mut self,
        ui: &mut egui::Ui,
        p: &AppPalette,
        indi_snap: &crate::camera::indi::IndiState,
    ) {
        let t = tr(self.language);
        section_card(ui, p, t.card_focuser_vcurve, |ui| {
            let (st_txt, st_col) = if indi_snap.connected && indi_snap.focuser_live {
                (format!("{}: {}", t.mount_connected, indi_snap.focuser_name), p.good)
            } else {
                (format!("{} — {}", indi_snap.focuser_name, t.mount_offline), p.text_muted)
            };
            ui.label(RichText::new(st_txt).size(10.5).color(st_col));

            ui.horizontal_wrapped(|ui| {
                ui.label(t.position_lbl);
                ui.label(
                    RichText::new(format!("{} {}", indi_snap.focuser_pos, t.steps_unit))
                        .monospace()
                        .strong()
                        .color(p.accent),
                );
                if ui.small_button(t.stop_btn).clicked() {
                    self.autofocus.abort();
                    self.camera_mgr.indi.stop_focuser();
                    self.show_toast("Focuser stopped");
                }
            });

            // Configurable Step Size: 10 / 50 / 200 / 1000
            let mut step = indi_snap.focuser_step;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.step_lbl).size(11.0));
                for s in [10, 50, 200, 1000] {
                    if ui.selectable_label(step == s, format!("{}", s)).clicked() {
                        step = s;
                        self.camera_mgr.indi.state.lock().unwrap().focuser_step = s;
                    }
                }
            });

            ui.horizontal_wrapped(|ui| {
                if ui.button(format!("◀ {} (-{})", t.focus_in, step)).clicked() {
                    self.camera_mgr.indi.step_focuser(-step);
                    self.focuser_goto_edit = self.camera_mgr.indi.state.lock().unwrap().focuser_pos;
                }
                if ui.button(format!("{} (+{}) ▶", t.focus_out, step)).clicked() {
                    self.camera_mgr.indi.step_focuser(step);
                    self.focuser_goto_edit = self.camera_mgr.indi.state.lock().unwrap().focuser_pos;
                }
            });

            // Go To Position + Backlash Compensation (steps)
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.focuser_goto_lbl).size(10.5));
                ui.add(
                    egui::DragValue::new(&mut self.focuser_goto_edit)
                        .range(0..=indi_snap.focuser_max_pos.max(1000))
                        .speed(10),
                );
                if ui.small_button(t.go_btn).clicked() {
                    self.camera_mgr.indi.move_focuser_to(self.focuser_goto_edit);
                }
                ui.label(RichText::new(t.backlash_lbl).size(10.5));
                let mut bl = indi_snap.focuser_backlash;
                if ui
                    .add(egui::DragValue::new(&mut bl).range(0..=2000).speed(5))
                    .changed()
                {
                    self.camera_mgr.indi.state.lock().unwrap().focuser_backlash = bl;
                }
            });

            ui.separator();

            // V-Curve Auto-Focus Controls & Plot
            ui.horizontal_wrapped(|ui| {
                if self.autofocus.is_running() {
                    let btn = egui::Button::new(RichText::new(t.abort_af_btn).strong().color(Color32::WHITE))
                        .fill(p.rec_red);
                    if ui.add(btn).clicked() {
                        self.autofocus.abort();
                        self.camera_mgr.indi.stop_focuser();
                    }
                } else {
                    let btn = egui::Button::new(RichText::new(t.autofocus_vcurve_btn).strong())
                        .fill(p.accent_soft)
                        .stroke(Stroke::new(1.0_f32, p.accent));
                    if ui.add(btn).clicked() {
                        let use_fwhm = self.focus_mode == FocusAssistMode::MultiStarFwhm;
                        let first_pos = self.autofocus.start(indi_snap.focuser_pos, use_fwhm);
                        self.camera_mgr.indi.move_focuser_to(first_pos);
                        self.focuser_goto_edit = first_pos;
                    }
                }
                ui.label(RichText::new(t.af_step_size).size(10.5));
                ui.add(egui::DragValue::new(&mut self.autofocus.step_size).range(10..=1000).speed(10));
                ui.label(RichText::new(t.af_range_steps).size(10.5));
                ui.add(egui::DragValue::new(&mut self.autofocus.num_steps).range(5..=13).speed(1));
            });

            if !self.autofocus.status_detail.is_empty() {
                let col = match self.autofocus.status {
                    AutoFocusStatus::Completed => p.good,
                    AutoFocusStatus::Running => p.accent,
                    AutoFocusStatus::Failed => p.danger,
                    AutoFocusStatus::Idle => p.text_muted,
                };
                ui.label(RichText::new(&self.autofocus.status_detail).monospace().size(10.5).color(col));
            }
            if !self.autofocus.samples.is_empty() {
                self.render_vcurve_graph(ui, p, 72.0);
            }
        });
    }

    /// Reusable INDI Filter Wheel Control Panel (Capture & Hardware tabs).
    fn render_filter_wheel_panel(
        &mut self,
        ui: &mut egui::Ui,
        p: &AppPalette,
        indi_snap: &crate::camera::indi::IndiState,
    ) {
        let t = tr(self.language);
        section_card(ui, p, t.card_filter_wheel, |ui| {
            let (st_txt, st_col) = if indi_snap.connected && indi_snap.wheel_live {
                (format!("{}: {}", t.mount_connected, indi_snap.wheel_name), p.good)
            } else {
                (format!("{} — {}", indi_snap.wheel_name, t.mount_offline), p.text_muted)
            };
            ui.label(RichText::new(st_txt).size(10.5).color(st_col));

            // One-click filter slot buttons
            ui.horizontal_wrapped(|ui| {
                for (i, fname) in indi_snap.filter_names.iter().enumerate() {
                    let active = indi_snap.filter_slot == i;
                    let btn = egui::Button::new(
                        RichText::new(format!("{}: {}", i + 1, fname))
                            .strong()
                            .size(11.0)
                            .color(if active { p.text_primary } else { p.text_muted }),
                    )
                    .fill(if active { p.accent_soft } else { p.bg_control })
                    .stroke(Stroke::new(
                        if active { 1.4_f32 } else { 1.0_f32 },
                        if active { p.accent } else { p.border },
                    ));
                    if ui.add(btn).clicked() {
                        self.camera_mgr.indi.set_filter_slot(i);
                        self.capture_settings.active_filter = fname.clone();
                        self.filter_rename_edit = fname.clone();
                        self.show_toast(format!("{} {}", t.active_filter_lbl, fname));
                    }
                }
            });

            // Customizable active slot name + filename tag toggle
            ui.horizontal(|ui| {
                ui.label(RichText::new(t.rename_slot_lbl).size(10.5));
                if self.filter_rename_edit.is_empty() {
                    if let Some(cur) = indi_snap.filter_names.get(indi_snap.filter_slot) {
                        self.filter_rename_edit = cur.clone();
                    }
                }
                ui.add(egui::TextEdit::singleline(&mut self.filter_rename_edit).desired_width(96.0));
                if ui.small_button(t.save).clicked() {
                    let name = self.filter_rename_edit.trim().to_string();
                    if !name.is_empty() {
                        self.camera_mgr.indi.rename_filter_slot(indi_snap.filter_slot, name.clone());
                        self.capture_settings.active_filter = name;
                    }
                }
            });
            ui.checkbox(
                &mut self.capture_settings.append_filter_to_filename,
                t.append_filter_filename_chk,
            );
        });
    }

    /// Phase 9: Optical Collimation Assistant Card (Newtonian, Maksutov-Cassegrain, Schmidt-Cassegrain).
    fn render_collimation_panel(&mut self, ui: &mut egui::Ui, p: &AppPalette) {
        let t = tr(self.language);
        section_card(ui, p, t.card_collimation, |ui| {
            ui.checkbox(&mut self.collimation.enabled, t.enable_collimation_chk);
            if !self.collimation.enabled {
                return;
            }

            // Telescope Type Selector: Newtonian | Mak | SCT
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.scope_type_lbl).size(10.5));
                for (lbl, stype) in [
                    (t.scope_newtonian, TelescopeType::Newtonian),
                    (t.scope_mak, TelescopeType::MaksutovCassegrain),
                    (t.scope_sct, TelescopeType::SchmidtCassegrain),
                ] {
                    if ui.selectable_label(self.collimation.telescope == stype, lbl).clicked() {
                        self.collimation.set_telescope(stype);
                    }
                }
            });

            ui.separator();

            if self.collimation.telescope == TelescopeType::Newtonian {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.coll_outer_radius).size(10.5));
                    ui.add(
                        egui::Slider::new(&mut self.collimation.outer_radius_px, 24.0..=520.0)
                            .fixed_decimals(0)
                            .suffix(" px"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.coll_inner_radius).size(10.5));
                    let max_in = (self.collimation.outer_radius_px - 6.0).max(12.0);
                    ui.add(
                        egui::Slider::new(&mut self.collimation.inner_radius_px, 6.0..=max_in)
                            .fixed_decimals(0)
                            .suffix(" px"),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(t.coll_rings).size(10.5));
                    for n in 2u8..=6 {
                        if ui.selectable_label(self.collimation.ring_count == n, format!("{}", n)).clicked() {
                            self.collimation.ring_count = n;
                        }
                    }
                    ui.checkbox(&mut self.collimation.show_center_dot, RichText::new(t.coll_center_dot).size(10.5));
                });

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(t.coll_offset_xy).size(10.5));
                    ui.add(egui::DragValue::new(&mut self.collimation.center_offset_x).range(-400.0..=400.0).speed(1.0).prefix("X:"));
                    ui.add(egui::DragValue::new(&mut self.collimation.center_offset_y).range(-400.0..=400.0).speed(1.0).prefix("Y:"));
                });
                ui.horizontal_wrapped(|ui| {
                    let c_btn = egui::Button::new(
                        RichText::new(if self.collimation.click_to_center_mode {
                            t.coll_clicking_center
                        } else {
                            t.coll_click_center
                        })
                        .size(10.5),
                    )
                    .fill(if self.collimation.click_to_center_mode { p.accent_soft } else { p.bg_input });
                    if ui.add(c_btn).clicked() {
                        self.collimation.click_to_center_mode = !self.collimation.click_to_center_mode;
                        if self.collimation.click_to_center_mode {
                            self.roi_edit_mode = false;
                            self.focus_roi_edit_mode = false;
                            self.surface_tracker.pick_mode = false;
                        }
                    }
                    if ui.small_button(t.coll_reset_center).clicked() {
                        self.collimation.reset_center();
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.collimation.spider_enabled, RichText::new(t.coll_spider_chk).size(10.5));
                    if self.collimation.spider_enabled {
                        ui.label(RichText::new(t.coll_spider_angle).size(10.5));
                        ui.add(
                            egui::Slider::new(&mut self.collimation.spider_angle_deg, 0.0..=90.0)
                                .fixed_decimals(0)
                                .suffix("°"),
                        );
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.collimation.fast_newtonian_offset, RichText::new(t.coll_fast_offset_chk).size(10.5));
                    if self.collimation.fast_newtonian_offset {
                        ui.add(
                            egui::DragValue::new(&mut self.collimation.fast_offset_px)
                                .range(1.0..=40.0)
                                .speed(0.5)
                                .suffix(" px"),
                        );
                    }
                });

                ui.checkbox(&mut self.collimation.auto_analyze_donut, RichText::new(t.coll_donut_auto_chk).size(10.5));
            }

            // Defocused Star Concentricity Analyzer + Seeing Frame Averaging (Mak, SCT, or Newtonian Star Test)
            if self.collimation.telescope != TelescopeType::Newtonian || self.collimation.auto_analyze_donut {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.coll_smooth_seeing).size(10.5));
                    let mut sf = self.collimation.smooth_frames;
                    if ui.add(egui::Slider::new(&mut sf, 1..=30).suffix(" f")).changed() {
                        self.collimation.smooth_frames = sf;
                        if sf <= 1 {
                            self.collimation.clear_averaging();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.coll_tolerance).size(10.5));
                    ui.add(
                        egui::Slider::new(&mut self.collimation.tolerance_pct, 1.0..=15.0)
                            .fixed_decimals(1)
                            .suffix("%"),
                    );
                });

                if self.collimation.donut.valid {
                    let d = &self.collimation.donut;
                    ui.horizontal_wrapped(|ui| {
                        let (badge, col) = if d.collimated {
                            (t.coll_collimated_badge, p.good)
                        } else {
                            (t.coll_adjust_badge, p.warn)
                        };
                        egui::Frame::none()
                            .fill(Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 42))
                            .rounding(Rounding::same(4.0))
                            .stroke(Stroke::new(1.0_f32, col))
                            .inner_margin(egui::Margin::symmetric(6.0, 2.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new(badge).strong().size(11.0).color(col));
                            });
                        ui.label(
                            RichText::new(format!(
                                "ΔX {:+.1}px  ΔY {:+.1}px  •  {:.1}%",
                                d.dx_px, d.dy_px, d.error_pct
                            ))
                            .monospace()
                            .size(10.5)
                            .color(col),
                        );
                    });
                } else {
                    ui.label(RichText::new(t.coll_no_donut).size(10.0).color(p.text_muted));
                }
            }

            ui.separator();

            // Interactive 3-Screw Collimation Map Overlay (120° apart, 0-360° rotation, Mirror/Flip)
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.collimation.screw_guide_enabled, RichText::new(t.coll_three_screw_chk).size(10.5));
                if self.collimation.screw_guide_enabled {
                    ui.checkbox(&mut self.collimation.screw_mirror_flip, RichText::new(t.coll_screw_mirror).size(10.5));
                }
            });
            if self.collimation.screw_guide_enabled {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t.coll_screw_angle).size(10.5));
                    ui.add(
                        egui::Slider::new(&mut self.collimation.screw_angle_deg, 0.0..=360.0)
                            .fixed_decimals(0)
                            .suffix("°"),
                    );
                });
            }

            ui.label(RichText::new(t.coll_preview_only).size(10.0).color(p.text_muted));
        });
    }

    /// Guided 3-Step Polar Alignment Assistant Panel (Assist tab & Tools dropdown).
    fn render_polar_align_panel(&mut self, ui: &mut egui::Ui, p: &AppPalette) {
        let t = tr(self.language);
        section_card(ui, p, t.card_polar_align, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.polar_align.enabled, t.menu_polar_align);
                ui.label(RichText::new(t.pa_hemisphere).size(10.5));
                if ui.selectable_label(self.polar_align.hemisphere == Hemisphere::North, t.pa_north).clicked() {
                    self.polar_align.hemisphere = Hemisphere::North;
                }
                if ui.selectable_label(self.polar_align.hemisphere == Hemisphere::South, t.pa_south).clicked() {
                    self.polar_align.hemisphere = Hemisphere::South;
                }
            });

            if !self.polar_align.enabled {
                return;
            }

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t.pa_plate_scale).size(10.5));
                ui.add(
                    egui::DragValue::new(&mut self.polar_align.arcsec_per_px)
                        .range(0.1..=30.0)
                        .speed(0.1)
                        .fixed_decimals(2)
                        .suffix("\"/px"),
                );
                ui.label(
                    RichText::new(format!("{} {}", t.pa_solver_lbl, self.polar_align.solver_used))
                        .size(10.0)
                        .color(p.text_muted),
                );
            });

            // Step instructions + action buttons
            let prompt = match self.polar_align.step {
                PolarAlignStep::Idle => t.pa_step1_prompt,
                PolarAlignStep::Step1Captured => t.pa_step2_prompt,
                PolarAlignStep::Step2Solved | PolarAlignStep::Aligned => t.pa_step3_prompt,
            };
            ui.label(RichText::new(prompt).size(10.5).color(p.text_primary));

            ui.horizontal_wrapped(|ui| {
                if ui.button(t.pa_step1_btn).clicked() {
                    let (w, h) = self.last_decoded_dims;
                    match self.polar_align.capture_step1(&self.last_decoded_rgb, w, h) {
                        Ok(n) => self.show_toast(format!("Polar Step 1: {} stars captured", n)),
                        Err(e) => self.show_toast(e),
                    }
                }
                if self.polar_align.step == PolarAlignStep::Step1Captured {
                    if ui.small_button(t.pa_slew_ra60_btn).clicked() {
                        // Slew RA +60° (+4 hours = +216,000 arcsec) via INDI Mount
                        self.camera_mgr.indi.nudge_mount(54_000.0, 0.0);
                        self.show_toast(t.pa_slew_ra60_btn);
                    }
                    if ui.button(t.pa_step2_btn).clicked() {
                        let (w, h) = self.last_decoded_dims;
                        match self.polar_align.capture_step2(&self.last_decoded_rgb, w, h) {
                            Ok(()) => self.show_toast(format!(
                                "Polar error: {:.1}'",
                                self.polar_align.total_err_arcmin
                            )),
                            Err(e) => self.show_toast(e),
                        }
                    }
                }
                if self.polar_align.step != PolarAlignStep::Idle {
                    if ui.small_button(t.reset_btn).clicked() {
                        self.polar_align.reset();
                    }
                }
            });

            if matches!(self.polar_align.step, PolarAlignStep::Step2Solved | PolarAlignStep::Aligned) {
                let aligned = self.polar_align.total_err_arcmin < 1.0;
                if aligned {
                    egui::Frame::none()
                        .fill(Color32::from_rgba_unmultiplied(34, 197, 94, 45))
                        .rounding(Rounding::same(4.0))
                        .stroke(Stroke::new(1.0_f32, p.good))
                        .inner_margin(egui::Margin::symmetric(6.0, 2.0))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} ({:.2}')",
                                    t.pa_aligned_badge, self.polar_align.total_err_arcmin
                                ))
                                .strong()
                                .size(11.5)
                                .color(p.good),
                            );
                        });
                }
                let alt_dir = if self.polar_align.alt_err_arcmin >= 0.0 { t.pa_move_up } else { t.pa_move_down };
                let az_dir = if self.polar_align.az_err_arcmin >= 0.0 { t.pa_move_right } else { t.pa_move_left };
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} {:.1}' ({})",
                            t.pa_alt_err,
                            self.polar_align.alt_err_arcmin.abs(),
                            alt_dir
                        ))
                        .monospace()
                        .size(10.5)
                        .color(if aligned { p.good } else { p.warn }),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{} {:.1}' ({})",
                            t.pa_az_err,
                            self.polar_align.az_err_arcmin.abs(),
                            az_dir
                        ))
                        .monospace()
                        .size(10.5)
                        .color(if aligned { p.good } else { p.warn }),
                    );
                });
                ui.label(
                    RichText::new(format!(
                        "{} {:.2}' ({:.0}\")",
                        t.pa_total_err,
                        self.polar_align.total_err_arcmin,
                        self.polar_align.total_err_arcmin * 60.0
                    ))
                    .monospace()
                    .strong()
                    .size(11.0)
                    .color(if aligned { p.good } else { p.accent }),
                );
            }
        });
    }

    fn render_histogram_widget(&mut self, ui: &mut egui::Ui, p: &AppPalette, height: f32) {
        let t = tr(self.language);
        ui.horizontal(|ui| {
            let fill = self.histogram.peak_fill_pct;
            if self.histogram.is_clipping {
                let clip_txt = if self.histogram.clipped_pct >= 0.1 {
                    format!("{} {:.1}% (255)", t.hist_clipping, self.histogram.clipped_pct)
                } else {
                    format!("{} {:.2}% (255)", t.hist_clipping, self.histogram.clipped_pct)
                };
                egui::Frame::none()
                    .fill(Color32::from_rgba_unmultiplied(220, 38, 38, 45))
                    .rounding(Rounding::same(3.0))
                    .stroke(Stroke::new(1.0_f32, p.danger))
                    .inner_margin(egui::Margin::symmetric(5.0, 1.0))
                    .show(ui, |ui| {
                        ui.label(RichText::new(clip_txt).strong().size(10.5).color(p.danger));
                    });
            } else if self.histogram.in_ideal_range {
                ui.label(RichText::new(format!("{} {:.1}%", t.hist_ideal, fill)).strong().size(11.5).color(p.good));
            } else {
                ui.label(RichText::new(format!("{} {:.1}%", t.hist_peak, fill)).strong().size(11.5).color(p.warn));
            }

            if self.histogram.roi_active {
                ui.label(RichText::new("[CutOut]").size(10.0).color(p.accent));
            } else {
                ui.label(RichText::new(format!("{} {:.0}", t.hist_mean, self.histogram.mean_luma)).size(10.0).color(p.text_muted));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.selectable_label(self.hist_log_scale, t.hist_log).clicked() {
                    self.hist_log_scale = true;
                }
                if ui.selectable_label(!self.hist_log_scale, t.hist_lin).clicked() {
                    self.hist_log_scale = false;
                }
            });
        });

        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, p.bg_input);

        // Ideal 50%–75% Planetary Exposure Guide Band
        let ideal_rect = Rect::from_min_max(
            Pos2::new(rect.min.x + rect.width() * 0.50, rect.min.y),
            Pos2::new(rect.min.x + rect.width() * 0.75, rect.max.y),
        );
        painter.rect_filled(ideal_rect, 0.0, p.ideal_band);
        painter.text(
            Pos2::new(ideal_rect.center().x, rect.min.y + 8.0),
            egui::Align2::CENTER_CENTER,
            "50-75%",
            egui::FontId::monospace(9.0),
            p.good.linear_multiply(0.85),
        );

        let max_v = (self.histogram.max_bin as f32).max(1.0);
        let log_max = (max_v + 1.0).ln().max(1.0);

        let plot_channel = |bins: &[u32; 256], col: Color32, width: f32| {
            let mut pts = Vec::with_capacity(128);
            for i in (0..256).step_by(2) {
                let v = bins[i].max(bins[i + 1]) as f32;
                let norm = if self.hist_log_scale {
                    ((v + 1.0).ln() / log_max).clamp(0.0, 1.0)
                } else {
                    (v / max_v).clamp(0.0, 1.0)
                };
                let x = rect.min.x + (i as f32 / 255.0) * rect.width();
                let y = rect.max.y - norm * (rect.height() - 4.0) - 2.0;
                pts.push(Pos2::new(x, y));
            }
            painter.add(Shape::line(pts, Stroke::new(width, col)));
        };

        if self.hist_show_rgb {
            plot_channel(&self.histogram.bins_r, p.hist_r, 1.2);
            plot_channel(&self.histogram.bins_g, p.hist_g, 1.2);
            plot_channel(&self.histogram.bins_b, p.hist_b, 1.2);
        }
        if self.hist_show_luma {
            plot_channel(&self.histogram.bins_luma, p.hist_luma, 1.1);
        }

        // Peak Fill Vertical Marker
        let px = rect.min.x + (self.histogram.peak_fill_pct / 100.0).clamp(0.0, 1.0) * rect.width();
        painter.line_segment(
            [Pos2::new(px, rect.min.y), Pos2::new(px, rect.max.y)],
            Stroke::new(1.2_f32, if self.histogram.is_clipping { p.danger } else { p.accent }),
        );
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0_f32, p.border));

        // Channel toggles (RGB / Luma) + Highlight Clipping Overlay toggle (preview only!)
        ui.horizontal(|ui| {
            if ui.selectable_label(self.hist_show_rgb, RichText::new("RGB").size(10.5)).clicked() {
                self.hist_show_rgb = !self.hist_show_rgb;
            }
            if ui.selectable_label(self.hist_show_luma, RichText::new(t.hist_luma).size(10.5)).clicked() {
                self.hist_show_luma = !self.hist_show_luma;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.checkbox(
                    &mut self.overlays.highlight_overexposed,
                    RichText::new(t.hist_clip_overlay).size(10.5),
                )
                .on_hover_text(t.hist_clip_overlay_tip);
            });
        });
    }

    fn render_focus_graph(&self, ui: &mut egui::Ui, p: &AppPalette, height: f32) {
        let t = tr(self.language);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, p.bg_input);

        let max_v = self.focus_metrics.edge_peak.max(10.0) * 1.12;
        if self.focus_metrics.history.len() >= 2 {
            let n = self.focus_metrics.history.len();
            let mut pts = Vec::with_capacity(n);
            for (i, &val) in self.focus_metrics.history.iter().enumerate() {
                let x = rect.min.x + (i as f32 / (n - 1).max(1) as f32) * rect.width();
                let y = rect.max.y - (val / max_v).clamp(0.0, 1.0) * (rect.height() - 6.0) - 3.0;
                pts.push(Pos2::new(x, y));
            }
            painter.add(Shape::line(pts, Stroke::new(1.6_f32, p.accent)));
        }

        // Peak-Hold Dashed Horizontal Marker Line + Label
        let peak_y = rect.max.y - (self.focus_metrics.edge_peak / max_v).clamp(0.0, 1.0) * (rect.height() - 6.0) - 3.0;
        let mut x = rect.min.x;
        while x < rect.max.x {
            let x_end = (x + 6.0).min(rect.max.x);
            painter.line_segment([Pos2::new(x, peak_y), Pos2::new(x_end, peak_y)], Stroke::new(1.1_f32, p.good));
            x += 10.0;
        }
        painter.text(
            Pos2::new(rect.max.x - 4.0, (peak_y - 2.0).max(rect.min.y + 8.0)),
            egui::Align2::RIGHT_BOTTOM,
            format!("{} {:.1}", t.hist_peak, self.focus_metrics.edge_peak),
            egui::FontId::monospace(9.0),
            p.good,
        );
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0_f32, p.border));
    }

    /// Live scrolling Star FWHM graph with a green dashed Best (Minimum) FWHM marker.
    fn render_fwhm_graph(&self, ui: &mut egui::Ui, p: &AppPalette, height: f32) {
        let t = tr(self.language);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, p.bg_input);

        let max_v = self
            .focus_metrics
            .fwhm_history
            .iter()
            .copied()
            .fold(6.0f32, f32::max)
            * 1.15;

        if self.focus_metrics.fwhm_history.len() >= 2 {
            let n = self.focus_metrics.fwhm_history.len();
            let mut pts = Vec::with_capacity(n);
            for (i, &val) in self.focus_metrics.fwhm_history.iter().enumerate() {
                let x = rect.min.x + (i as f32 / (n - 1).max(1) as f32) * rect.width();
                let y = rect.max.y - (val / max_v).clamp(0.0, 1.0) * (rect.height() - 6.0) - 3.0;
                pts.push(Pos2::new(x, y));
            }
            painter.add(Shape::line(pts, Stroke::new(1.6_f32, p.accent)));
        }

        if self.focus_metrics.best_fwhm > 0.01 {
            let best_y = rect.max.y
                - (self.focus_metrics.best_fwhm / max_v).clamp(0.0, 1.0) * (rect.height() - 6.0)
                - 3.0;
            let mut x = rect.min.x;
            while x < rect.max.x {
                let x_end = (x + 6.0).min(rect.max.x);
                painter.line_segment(
                    [Pos2::new(x, best_y), Pos2::new(x_end, best_y)],
                    Stroke::new(1.1_f32, p.good),
                );
                x += 10.0;
            }
            painter.text(
                Pos2::new(rect.max.x - 4.0, (best_y - 2.0).max(rect.min.y + 8.0)),
                egui::Align2::RIGHT_BOTTOM,
                format!("{} {:.2}", t.best_fwhm_lbl, self.focus_metrics.best_fwhm),
                egui::FontId::monospace(9.0),
                p.good,
            );
        }
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0_f32, p.border));
    }

    /// Real-time Bahtinov Mask horizontal Focus Error Meter showing LEFT / IN FOCUS / RIGHT.
    fn render_bahtinov_meter(&self, ui: &mut egui::Ui, p: &AppPalette, height: f32) {
        let t = tr(self.language);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, p.bg_input);

        let cx = rect.center().x;
        let cy = rect.center().y;
        // Center green deadband ("IN FOCUS")
        let dead_w = (rect.width() * 0.14).max(14.0);
        let dead_r = Rect::from_center_size(Pos2::new(cx, cy), Vec2::new(dead_w, rect.height() - 4.0));
        painter.rect_filled(dead_r, 3.0, Color32::from_rgba_unmultiplied(34, 197, 94, 42));
        painter.line_segment(
            [Pos2::new(cx, rect.min.y + 2.0), Pos2::new(cx, rect.max.y - 2.0)],
            Stroke::new(1.2_f32, p.good),
        );

        // Moving error indicator needle (-6 px .. +6 px full scale)
        let norm = (self.focus_metrics.bahtinov_error_px / 6.0).clamp(-1.0, 1.0);
        let nx = cx + norm * (rect.width() * 0.44);
        let ncol = if self.focus_metrics.bahtinov_in_focus { p.good } else { p.warn };
        painter.line_segment([Pos2::new(cx, cy), Pos2::new(nx, cy)], Stroke::new(2.0_f32, ncol));
        painter.circle_filled(Pos2::new(nx, cy), 5.0, ncol);

        painter.text(
            Pos2::new(rect.min.x + 6.0, cy),
            egui::Align2::LEFT_CENTER,
            t.bahtinov_shift_left,
            egui::FontId::monospace(9.5),
            p.text_muted,
        );
        painter.text(
            Pos2::new(rect.max.x - 6.0, cy),
            egui::Align2::RIGHT_CENTER,
            t.bahtinov_shift_right,
            egui::FontId::monospace(9.5),
            p.text_muted,
        );
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0_f32, if self.focus_metrics.bahtinov_in_focus { p.good } else { p.border }));
    }

    /// Compact V-Curve Auto-Focus plot showing sampled focus points, fitted parabola, and best focus line.
    fn render_vcurve_graph(&self, ui: &mut egui::Ui, p: &AppPalette, height: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, p.bg_input);

        let samples = &self.autofocus.samples;
        if samples.is_empty() {
            painter.rect_stroke(rect, 4.0, Stroke::new(1.0_f32, p.border));
            return;
        }
        let min_x = samples.iter().map(|s| s.0).min().unwrap() as f32;
        let max_x = samples.iter().map(|s| s.0).max().unwrap().max(min_x as i32 + 1) as f32;
        let mut min_y = samples.iter().map(|s| s.1).fold(f32::INFINITY, f32::min);
        let mut max_y = samples.iter().map(|s| s.1).fold(f32::NEG_INFINITY, f32::max);
        if (max_y - min_y).abs() < 0.01 {
            min_y -= 1.0;
            max_y += 1.0;
        }
        let map_pt = |px: f32, py: f32| -> Pos2 {
            let nx = ((px - min_x) / (max_x - min_x).max(1.0)).clamp(0.0, 1.0);
            let ny = ((py - min_y) / (max_y - min_y).max(0.01)).clamp(0.0, 1.0);
            Pos2::new(
                rect.min.x + 8.0 + nx * (rect.width() - 16.0),
                rect.max.y - 6.0 - ny * (rect.height() - 12.0),
            )
        };

        // Plot fitted V-curve parabola if available
        if self.autofocus.fit_coeffs.is_some() {
            let mut curve_pts = Vec::with_capacity(32);
            for i in 0..32 {
                let fx = min_x + (max_x - min_x) * (i as f32 / 31.0);
                if let Some(fy) = self.autofocus.eval_fit(fx as f64) {
                    curve_pts.push(map_pt(fx, fy));
                }
            }
            if curve_pts.len() >= 2 {
                painter.add(Shape::line(curve_pts, Stroke::new(1.4_f32, p.accent)));
            }
        }

        // Plot sampled points
        for &(sx, sy) in samples {
            painter.circle_filled(map_pt(sx as f32, sy), 3.0, p.warn);
        }

        // Plot optimal best-focus vertical line
        if let Some(bp) = self.autofocus.best_pos {
            let bx = map_pt(bp as f32, min_y).x;
            painter.line_segment(
                [Pos2::new(bx, rect.min.y + 2.0), Pos2::new(bx, rect.max.y - 2.0)],
                Stroke::new(1.5_f32, p.good),
            );
            painter.text(
                Pos2::new((bx + 4.0).min(rect.max.x - 42.0), rect.min.y + 4.0),
                egui::Align2::LEFT_TOP,
                format!("{}", bp),
                egui::FontId::monospace(9.5),
                p.good,
            );
        }
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0_f32, p.border));
    }

    fn render_seeing_graph(&self, ui: &mut egui::Ui, p: &AppPalette, height: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, p.bg_input);

        if self.seeing_monitor.history.len() >= 2 {
            let n = self.seeing_monitor.history.len();
            let mut pts = Vec::with_capacity(n);
            for (i, &val) in self.seeing_monitor.history.iter().enumerate() {
                let x = rect.min.x + (i as f32 / (n - 1).max(1) as f32) * rect.width();
                let y = rect.max.y - (val / 100.0).clamp(0.0, 1.0) * (rect.height() - 6.0) - 3.0;
                pts.push(Pos2::new(x, y));
            }
            painter.add(Shape::line(pts, Stroke::new(1.6_f32, p.good)));
        }

        // Dashed horizontal Seeing-Triggered Capture Threshold line
        if self.seeing_monitor.gate_enabled {
            let ty = rect.max.y
                - (self.seeing_monitor.threshold_pct / 100.0).clamp(0.0, 1.0) * (rect.height() - 6.0)
                - 3.0;
            let mut x = rect.min.x;
            while x < rect.max.x {
                let x_end = (x + 6.0).min(rect.max.x);
                painter.line_segment(
                    [Pos2::new(x, ty), Pos2::new(x_end, ty)],
                    Stroke::new(1.1_f32, p.warn),
                );
                x += 10.0;
            }
            painter.text(
                Pos2::new(rect.max.x - 4.0, (ty - 2.0).max(rect.min.y + 8.0)),
                egui::Align2::RIGHT_BOTTOM,
                format!("{:.0}%", self.seeing_monitor.threshold_pct),
                egui::FontId::monospace(9.0),
                p.warn,
            );
        }
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0_f32, p.border));
    }

    fn render_adc_bullseye(&self, ui: &mut egui::Ui, p: &AppPalette, size: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(size, size), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 6.0, p.bg_input);

        let c = rect.center();
        let max_r = size * 0.44;
        // Concentric scale rings representing 0.5px, 1.5px, 3.0px dispersion
        for frac in [0.18f32, 0.52, 0.95] {
            painter.circle_stroke(c, max_r * frac, Stroke::new(0.9_f32, p.border));
        }
        // Centered Green reference crosshair
        painter.line_segment(
            [Pos2::new(rect.min.x + 6.0, c.y), Pos2::new(rect.max.x - 6.0, c.y)],
            Stroke::new(0.9_f32, p.hist_g.linear_multiply(0.75)),
        );
        painter.line_segment(
            [Pos2::new(c.x, rect.min.y + 6.0), Pos2::new(c.x, rect.max.y - 6.0)],
            Stroke::new(0.9_f32, p.hist_g.linear_multiply(0.75)),
        );
        painter.circle_filled(c, 3.0, p.hist_g);

        // Plot Red and Blue displacement vectors relative to Green (3.0 px full-scale)
        let px_to_ui = max_r / 3.0;
        let clamp_vec = |dx: f32, dy: f32| -> Pos2 {
            let v = Vec2::new(dx * px_to_ui, dy * px_to_ui);
            let len = v.length();
            let capped = if len > max_r { v * (max_r / len) } else { v };
            c + capped
        };
        let pr = clamp_vec(self.adc_analyzer.dx_r, self.adc_analyzer.dy_r);
        let pb = clamp_vec(self.adc_analyzer.dx_b, self.adc_analyzer.dy_b);

        painter.line_segment([c, pr], Stroke::new(1.5_f32, p.hist_r));
        painter.circle_filled(pr, 4.2, p.hist_r);
        painter.line_segment([c, pb], Stroke::new(1.5_f32, p.hist_b));
        painter.circle_filled(pb, 4.2, p.hist_b);

        painter.rect_stroke(
            rect,
            6.0,
            Stroke::new(1.0_f32, if self.adc_analyzer.aligned { p.good } else { p.border }),
        );
    }

    fn render_telemetry_hud(&self, ui: &mut egui::Ui, p: &AppPalette) {
        let t = tr(self.language);
        ui.horizontal_centered(|ui| {
            hud_kv(ui, p, "FPS", &format!("{:.1}", self.telemetry.acq_fps), p.accent);
            ui.separator();

            let drop_col = if self.telemetry.dropped_frames == 0 { p.good } else { p.danger };
            hud_kv(ui, p, t.hud_drop, &format!("{}", self.telemetry.dropped_frames), drop_col);
            ui.separator();

            // RAM Ring Buffer Fill Gauge
            let frac = (self.telemetry.ring_used_mb / self.telemetry.ring_cap_mb.max(1.0)).clamp(0.0, 1.0);
            ui.label(RichText::new(t.hud_ram_buf).size(11.0).color(p.text_muted));
            let (bar_r, _) = ui.allocate_exact_size(Vec2::new(56.0, 10.0), Sense::hover());
            let bp = ui.painter_at(bar_r);
            bp.rect_filled(bar_r, 3.0, p.bg_input);
            let fill_r = Rect::from_min_size(bar_r.min, Vec2::new(bar_r.width() * frac, bar_r.height()));
            bp.rect_filled(fill_r, 3.0, if frac > 0.8 { p.danger } else { p.accent });
            bp.rect_stroke(bar_r, 3.0, Stroke::new(0.8_f32, p.border));
            ui.label(
                RichText::new(format!("{:.0}/{:.0}MB", self.telemetry.ring_used_mb, self.telemetry.ring_cap_mb))
                    .monospace()
                    .size(11.0),
            );
            ui.separator();

            hud_kv(ui, p, t.hud_disk, &format!("{:.1} MB/s", self.telemetry.disk_write_mb_s), p.text_primary);
            ui.separator();

            hud_kv(
                ui,
                p,
                "ROI",
                &format!(
                    "{}x{} @ {},{}",
                    self.controls.roi.width, self.controls.roi.height, self.controls.roi.x, self.controls.roi.y
                ),
                p.text_primary,
            );
            ui.separator();

            hud_kv(
                ui,
                p,
                t.hud_depth,
                &format!("{} ({}-bit)", self.controls.color_space.label(), self.controls.color_space.bit_depth()),
                p.text_primary,
            );

            ui.separator();
            if let Some(temp) = self.telemetry.sensor_temp_c {
                hud_kv(ui, p, t.hud_temp, &format!("{:.1}°C", temp), p.text_primary);
            } else {
                hud_kv(ui, p, t.hud_temp, "N/A", p.text_muted);
            }

            if self.seeing_monitor.enabled && self.seeing_show_hud {
                ui.separator();
                let s_col = if self.seeing_monitor.current_pct >= 70.0 {
                    p.good
                } else if self.seeing_monitor.current_pct >= 45.0 {
                    p.warn
                } else {
                    p.danger
                };
                hud_kv(
                    ui,
                    p,
                    t.seeing_hud,
                    &format!("{:.0}%", self.seeing_monitor.current_pct),
                    s_col,
                );
            }

            if self.planetary_guide.enabled {
                ui.separator();
                let g_col = if self.auto_center.locked { p.good } else { p.warn };
                hud_kv(
                    ui,
                    p,
                    t.guiding_hud,
                    &format!(
                        "ΔX {:+.1}px ΔY {:+.1}px",
                        self.planetary_guide.last_dx, self.planetary_guide.last_dy
                    ),
                    g_col,
                );
            }

            // Right-aligned Recording Timer, Batch Status & Progress Bar
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.telemetry.is_recording {
                    let progress = match self.capture_settings.limit {
                        CaptureLimit::Seconds(s) => (self.telemetry.record_elapsed_s / s.max(1) as f64).clamp(0.0, 1.0) as f32,
                        CaptureLimit::Frames(f) => (self.telemetry.recorded_frames as f32 / f.max(1) as f32).clamp(0.0, 1.0),
                        CaptureLimit::Unlimited => 1.0,
                    };
                    let txt = if self.telemetry.batch_active {
                        format!(
                            "{} {}/{} • REC {:02}:{:02} • {}f",
                            t.batch_word,
                            self.telemetry.batch_current,
                            self.telemetry.batch_total,
                            (self.telemetry.record_elapsed_s as u64) / 60,
                            (self.telemetry.record_elapsed_s as u64) % 60,
                            self.telemetry.recorded_frames
                        )
                    } else {
                        format!(
                            "REC {:02}:{:02} • {}f",
                            (self.telemetry.record_elapsed_s as u64) / 60,
                            (self.telemetry.record_elapsed_s as u64) % 60,
                            self.telemetry.recorded_frames
                        )
                    };
                    ui.add(
                        egui::ProgressBar::new(progress)
                            .desired_width(if self.telemetry.batch_active { 235.0 } else { 175.0 })
                            .text(RichText::new(txt).strong().size(11.0)),
                    );
                    if self.seeing_monitor.paused_waiting {
                        egui::Frame::none()
                            .fill(Color32::from_rgba_unmultiplied(245, 158, 11, 50))
                            .rounding(Rounding::same(4.0))
                            .stroke(Stroke::new(1.0_f32, p.warn))
                            .inner_margin(egui::Margin::symmetric(6.0, 1.0))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(t.seeing_waiting_hud)
                                        .strong()
                                        .size(10.5)
                                        .color(p.warn),
                                );
                            });
                    }
                } else if self.telemetry.batch_active {
                    ui.label(
                        RichText::new(format!(
                            "{} {} / {} — {} {:.0}s",
                            t.batch_word,
                            self.telemetry.batch_current,
                            self.telemetry.batch_total,
                            t.batch_next_in,
                            self.telemetry.batch_wait_remaining_s.ceil()
                        ))
                        .strong()
                        .color(p.warn),
                    );
                } else {
                    ui.label(RichText::new(t.hud_standby).size(11.0).color(p.good));
                }
            });
        });
    }
}

#[derive(Clone, Copy)]
enum MenuGlyph {
    Check(bool),
    Radio(bool),
    Refresh,
    Help,
    Info,
}

fn style_classic_menu(ui: &mut egui::Ui, p: &AppPalette, min_w: f32) {
    ui.set_min_width(min_w);
    ui.spacing_mut().item_spacing = Vec2::new(6.0, 3.0);
    ui.spacing_mut().button_padding = Vec2::new(8.0, 5.0);
    ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
    ui.visuals_mut().widgets.hovered.weak_bg_fill = p.bg_hover;
    ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::new(0.8_f32, p.border);
}

/// Render a clean classic desktop menu row with vector-drawn check/radio glyph,
/// crisp label, and right-aligned keyboard shortcut hint (adapts to all Night Vision themes).
fn classic_menu_row(
    ui: &mut egui::Ui,
    p: &AppPalette,
    glyph: MenuGlyph,
    label: &str,
    shortcut: &str,
    active: bool,
) -> bool {
    let desired = Vec2::new(ui.available_width().max(180.0), 24.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    let painter = ui.painter_at(rect);

    if resp.hovered() {
        painter.rect_filled(rect, Rounding::same(4.0), p.bg_hover);
    } else if active {
        painter.rect_filled(rect, Rounding::same(4.0), p.accent_soft.linear_multiply(0.55));
    }

    // Left-aligned crisp vector icon (zero font dependency!)
    let ic = Pos2::new(rect.min.x + 12.0, rect.center().y);
    match glyph {
        MenuGlyph::Check(true) => {
            let st = Stroke::new(1.8_f32, p.accent);
            painter.line_segment([ic + Vec2::new(-4.0, 0.2), ic + Vec2::new(-1.0, 3.4)], st);
            painter.line_segment([ic + Vec2::new(-1.0, 3.4), ic + Vec2::new(4.5, -3.2)], st);
        }
        MenuGlyph::Check(false) => {}
        MenuGlyph::Radio(true) => {
            painter.circle_stroke(ic, 4.5, Stroke::new(1.2_f32, p.accent));
            painter.circle_filled(ic, 2.5, p.accent);
        }
        MenuGlyph::Radio(false) => {
            painter.circle_stroke(ic, 4.5, Stroke::new(1.0_f32, p.text_muted));
        }
        MenuGlyph::Refresh => {
            painter.circle_stroke(ic, 4.2, Stroke::new(1.2_f32, p.accent));
        }
        MenuGlyph::Help => {
            painter.text(
                ic,
                egui::Align2::CENTER_CENTER,
                "?",
                egui::FontId::proportional(12.0),
                p.accent,
            );
        }
        MenuGlyph::Info => {
            painter.circle_stroke(ic, 5.2, Stroke::new(1.1_f32, p.accent));
            painter.text(
                ic,
                egui::Align2::CENTER_CENTER,
                "i",
                egui::FontId::proportional(10.5),
                p.accent,
            );
        }
    }

    // Main label
    let txt_col = if active { p.accent } else { p.text_primary };
    painter.text(
        Pos2::new(rect.min.x + 26.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.0),
        txt_col,
    );

    // Right-aligned keyboard shortcut hint
    if !shortcut.is_empty() {
        painter.text(
            Pos2::new(rect.max.x - 8.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            shortcut,
            egui::FontId::monospace(10.5),
            p.text_muted,
        );
    }

    resp.clicked()
}

fn draw_dashed_rect(painter: &egui::Painter, r: Rect, dash: f32, gap: f32, stroke: Stroke) {
    let draw_edge = |a: Pos2, b: Pos2| {
        let delta = b - a;
        let len = delta.length();
        if len < 1.0 {
            return;
        }
        let dir = delta / len;
        let mut t = 0.0f32;
        while t < len {
            let t_end = (t + dash).min(len);
            painter.line_segment([a + dir * t, a + dir * t_end], stroke);
            t += dash + gap;
        }
    };
    draw_edge(r.left_top(), r.right_top());
    draw_edge(r.right_top(), r.right_bottom());
    draw_edge(r.right_bottom(), r.left_bottom());
    draw_edge(r.left_bottom(), r.left_top());
}

fn format_hms(hours: f64) -> String {
    let h_wrap = hours.rem_euclid(24.0);
    let total_s = (h_wrap * 3600.0).round() as u32;
    let h = (total_s / 3600) % 24;
    let m = (total_s % 3600) / 60;
    let s = total_s % 60;
    format!("{:02}h {:02}m {:02}s", h, m, s)
}

fn format_dms(deg: f64) -> String {
    let sign = if deg < 0.0 { '-' } else { '+' };
    let total_s = (deg.abs() * 3600.0).round() as u32;
    let d = total_s / 3600;
    let m = (total_s % 3600) / 60;
    let s = total_s % 60;
    format!("{}{:02}° {:02}' {:02}\"", sign, d, m, s)
}

fn hud_kv(ui: &mut egui::Ui, p: &AppPalette, k: &str, v: &str, v_col: Color32) {
    ui.label(RichText::new(format!("{}:", k)).size(11.0).color(p.text_muted));
    ui.label(RichText::new(v).monospace().strong().size(11.5).color(v_col));
}

fn section_card(ui: &mut egui::Ui, p: &AppPalette, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(p.bg_card)
        .rounding(egui::Rounding::same(7.0))
        .stroke(Stroke::new(1.0_f32, p.border))
        .inner_margin(egui::Margin::same(8.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().size(12.0).color(p.accent));
            ui.add_space(3.0);
            body(ui);
        });
    ui.add_space(5.0);
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct AppConfig {
    #[serde(default)]
    night_vision_mode: NightVisionMode,
    #[serde(default)]
    language: Language,
    #[serde(default)]
    plugin_enabled: std::collections::HashMap<String, bool>,
    #[serde(default)]
    approved_hook_plugins: Vec<String>,
    #[serde(default)]
    active_theme_plugin_id: Option<String>,
}

fn app_config_path() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config/astrocap/config.json"))
}

fn load_app_config() -> AppConfig {
    app_config_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_app_config(cfg: &AppConfig) {
    if let Some(p) = app_config_path() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(cfg) {
            let _ = std::fs::write(p, json);
        }
    }
}

fn profiles_path() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config/astrocap/profiles.json"))
}

fn load_user_profiles() -> Option<Vec<TargetProfile>> {
    let p = profiles_path()?;
    let data = std::fs::read_to_string(p).ok()?;
    serde_json::from_str(&data).ok()
}

fn save_user_profiles(profiles: &[TargetProfile]) {
    if let Some(p) = profiles_path() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(profiles) {
            let _ = std::fs::write(p, json);
        }
    }
}
