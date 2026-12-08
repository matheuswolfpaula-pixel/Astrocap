pub mod dslr;
pub mod folder_monitor;
pub mod indi;
pub mod sdk_loader;
pub mod sim;
pub mod v4l2;

use crate::sensor_db::SensorDatabase;
use crate::types::{CameraControls, CameraInfo, ConnectionType, DslrControls, RawFrame};
use dslr::{DslrBackendStatus, DslrSession};
use folder_monitor::{
    empty_folder_placeholder_frame, folder_monitor_camera_info, load_image_as_raw_frame,
    scan_supported_images, FolderMonitorConfig, FOLDER_MONITOR_CAM_ID,
};
use indi::IndiClient;
use sdk_loader::{SdkStream, SdkVendorStatus};
use sim::SimGenerator;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use v4l2::V4l2Stream;

struct StillRequest {
    output_dir: String,
    target_name: String,
}

pub struct CameraManager {
    pub cameras: Vec<CameraInfo>,
    pub selected_idx: usize,
    pub sdk_statuses: Vec<SdkVendorStatus>,
    pub dslr_status: DslrBackendStatus,
    pub v4l2_count: usize,
    pub indi: Arc<IndiClient>,
    pub sensor_db: SensorDatabase,
    pub folder_monitor: Arc<Mutex<FolderMonitorConfig>>,

    controls_shared: Arc<Mutex<CameraControls>>,
    latest_frame: Arc<Mutex<Option<Arc<RawFrame>>>>,
    acq_fps: Arc<Mutex<f32>>,
    bahtinov_sim: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    stream_error: Arc<Mutex<Option<String>>>,
    dslr_queried_cfg: Arc<Mutex<Option<DslrControls>>>,
    dslr_still_req: Arc<Mutex<Option<StillRequest>>>,
    dslr_still_result: Arc<Mutex<Option<Result<PathBuf, String>>>>,
}

impl CameraManager {
    pub fn new(initial_controls: CameraControls) -> Self {
        let indi = Arc::new(IndiClient::new());
        let sensor_db = SensorDatabase::load();
        let mut mgr = Self {
            cameras: Vec::new(),
            selected_idx: 0,
            sdk_statuses: Vec::new(),
            dslr_status: DslrBackendStatus::default(),
            v4l2_count: 0,
            indi,
            sensor_db,
            folder_monitor: Arc::new(Mutex::new(FolderMonitorConfig::default())),
            controls_shared: Arc::new(Mutex::new(initial_controls)),
            latest_frame: Arc::new(Mutex::new(None)),
            acq_fps: Arc::new(Mutex::new(0.0)),
            bahtinov_sim: Arc::new(AtomicBool::new(false)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            worker: None,
            stream_error: Arc::new(Mutex::new(None)),
            dslr_queried_cfg: Arc::new(Mutex::new(None)),
            dslr_still_req: Arc::new(Mutex::new(None)),
            dslr_still_result: Arc::new(Mutex::new(None)),
        };
        mgr.refresh_cameras();
        // Sync initial controls: default V4L2 UVC cameras to YUYV 640x480 for rock-solid USB stability
        if let Some(cam) = mgr.selected_camera().cloned() {
            if let Ok(mut ctrl) = mgr.controls_shared.lock() {
                if cam.connection == ConnectionType::V4L2 {
                    let (def_cs, (w, h)) = v4l2::default_v4l2_controls_for(&cam);
                    ctrl.color_space = def_cs;
                    ctrl.roi = crate::types::RoiRect::centered(w, h, cam.max_width, cam.max_height);
                } else if !cam.capabilities.supported_formats.is_empty()
                    && !cam.capabilities.supported_formats.contains(&ctrl.color_space)
                {
                    ctrl.color_space = cam.capabilities.supported_formats[0];
                }
            }
        }
        mgr.open_selected();
        mgr
    }

    pub fn current_controls(&self) -> CameraControls {
        self.controls_shared.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Re-scan ALL real Linux hardware camera backends in strict priority order:
    /// 1. [V4L2] native /dev/video* UVC & planetary cameras (top)
    /// 2. [DSLR] native libgphoto2 / gphoto2 Canon EOS & USB DSLRs
    /// 3. [INDI] real connected INDI TCP server CCD/DSLR cameras
    /// 4. Native Linux .so SDK cameras (ZWO, Svbony, QHY, Player One, ToupTek)
    /// 5. [SIM] fallback simulator cameras at the bottom
    pub fn refresh_cameras(&mut self) {
        let prev_id = self.selected_camera().map(|c| c.id.clone());
        let mut list = Vec::new();

        // 1. Native Linux V4L2 devices (top of selector)
        let v4l2_cams = v4l2::enumerate_v4l2_cameras();
        self.v4l2_count = v4l2_cams.len();
        list.extend(v4l2_cams);

        // 2. Native Linux DSLR cameras via libgphoto2 / gphoto2
        let (dslr_cams, dslr_st) = dslr::enumerate_dslr_cameras();
        self.dslr_status = dslr_st;
        list.extend(dslr_cams);

        // 3. Real INDI TCP server cameras (request fresh property dump if connected)
        if self.indi.state.lock().map(|s| s.connected).unwrap_or(false) {
            self.indi.request_properties();
        }
        list.extend(self.indi.discovered_cameras());

        // 4. Native Linux .so SDK cameras (dynamically probed via libloading)
        let (sdk_cams, statuses) = sdk_loader::probe_native_sdks();
        self.sdk_statuses = statuses;
        list.extend(sdk_cams);

        // Enrich all detected real hardware cameras with SensorDatabase metadata
        // (sensor model, pixel size in µm, native Bayer pattern, recommended gain/offset)
        for cam in &mut list {
            self.sensor_db.enrich_camera(cam);
        }

        // 5. Fallback [SIM] cameras + Folder Monitor virtual camera at the very bottom
        list.extend(sim::simulator_cameras());
        list.push(folder_monitor_camera_info());

        self.cameras = list;
        if let Some(pid) = prev_id {
            if let Some(pos) = self.cameras.iter().position(|c| c.id == pid) {
                self.selected_idx = pos;
                return;
            }
        }
        // Automatically select the first detected REAL hardware camera if available, else fallback SIM
        self.selected_idx = 0;
    }

    pub fn selected_camera(&self) -> Option<&CameraInfo> {
        self.cameras.get(self.selected_idx)
    }

    pub fn update_controls(&self, controls: &CameraControls) {
        if let Ok(mut guard) = self.controls_shared.lock() {
            *guard = controls.clone();
        }
    }

    pub fn set_bahtinov_sim(&self, enabled: bool) {
        self.bahtinov_sim.store(enabled, Ordering::Relaxed);
    }

    pub fn stream_error(&self) -> Option<String> {
        self.stream_error.lock().ok().and_then(|g| g.clone())
    }

    pub fn take_dslr_queried_controls(&self) -> Option<DslrControls> {
        self.dslr_queried_cfg.lock().ok().and_then(|mut g| g.take())
    }

    pub fn request_dslr_still(&self, output_dir: String, target_name: String) {
        if let Ok(mut g) = self.dslr_still_req.lock() {
            *g = Some(StillRequest { output_dir, target_name });
        }
    }

    pub fn take_dslr_still_result(&self) -> Option<Result<PathBuf, String>> {
        self.dslr_still_result.lock().ok().and_then(|mut g| g.take())
    }

    pub fn stop_stream(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        self.stop_flag.store(false, Ordering::Relaxed);
    }

    pub fn open_selected(&mut self) {
        self.stop_stream();
        let Some(cam) = self.selected_camera().cloned() else {
            return;
        };
        if let Ok(mut e) = self.stream_error.lock() {
            *e = None;
        }
        if let Ok(mut lf) = self.latest_frame.lock() {
            *lf = None;
        }

        let controls_arc = Arc::clone(&self.controls_shared);
        let latest_arc = Arc::clone(&self.latest_frame);
        let fps_arc = Arc::clone(&self.acq_fps);
        let stop_arc = Arc::clone(&self.stop_flag);
        let indi_arc = Arc::clone(&self.indi);
        let bahtinov_arc = Arc::clone(&self.bahtinov_sim);
        let err_arc = Arc::clone(&self.stream_error);
        let dslr_cfg_arc = Arc::clone(&self.dslr_queried_cfg);
        let still_req_arc = Arc::clone(&self.dslr_still_req);
        let still_res_arc = Arc::clone(&self.dslr_still_result);
        let fm_arc = Arc::clone(&self.folder_monitor);

        let handle = thread::Builder::new()
            .name("astrocap-camera-acq".into())
            .spawn(move || {
                let mut frame_counter = 0u32;
                let mut fps_timer = Instant::now();
                let mut record_frame = |f: RawFrame| {
                    *latest_arc.lock().unwrap() = Some(Arc::new(f));
                    frame_counter += 1;
                    let dt = fps_timer.elapsed().as_secs_f32();
                    if dt >= 0.4 {
                        *fps_arc.lock().unwrap() = frame_counter as f32 / dt;
                        frame_counter = 0;
                        fps_timer = Instant::now();
                    }
                };

                match cam.connection {
                    ConnectionType::V4L2 => {
                        let path = cam.device_path.as_deref().unwrap_or("/dev/video0");
                        let init_ctrl = controls_arc.lock().unwrap().clone();
                        let mut v4l2 = match V4l2Stream::open(path, &init_ctrl) {
                            Ok(s) => s,
                            Err(e) => {
                                *err_arc.lock().unwrap() = Some(e);
                                return;
                            }
                        };
                        let mut last_ctrl_sync = Instant::now();
                        while !stop_arc.load(Ordering::Relaxed) {
                            let ctrl = controls_arc.lock().unwrap().clone();
                            if last_ctrl_sync.elapsed() > Duration::from_millis(120) {
                                if let Err(e) = v4l2.sync_controls(&ctrl) {
                                    *err_arc.lock().unwrap() = Some(e);
                                    break;
                                }
                                last_ctrl_sync = Instant::now();
                            }
                            if let Some(f) = v4l2.next_frame(&ctrl) {
                                record_frame(f);
                            }
                        }
                        // Strict V4L2 teardown before thread exits:
                        // STREAMOFF -> munmap -> REQBUFS(0) -> close(fd) -> 150ms settle
                        v4l2.close_and_settle();
                    }
                    ConnectionType::Dslr => {
                        let port = cam.device_path.as_deref().unwrap_or("usb:");
                        let mut dslr = match DslrSession::open(port) {
                            Ok(s) => s,
                            Err(e) => {
                                *err_arc.lock().unwrap() = Some(e);
                                return;
                            }
                        };
                        *dslr_cfg_arc.lock().unwrap() = Some(dslr.queried_controls.clone());

                        while !stop_arc.load(Ordering::Relaxed) {
                            // Handle pending full-res RAW/JPG still capture cleanly on the USB owner thread
                            let pending_still = still_req_arc.lock().unwrap().take();
                            if let Some(req) = pending_still {
                                let res = dslr.capture_still(&req.output_dir, &req.target_name);
                                *still_res_arc.lock().unwrap() = Some(res);
                            }

                            let ctrl = controls_arc.lock().unwrap().clone();
                            dslr.sync_controls(&ctrl.dslr);

                            match dslr.next_live_view_frame() {
                                Ok(Some(f)) => record_frame(f),
                                Ok(None) => thread::sleep(Duration::from_millis(10)),
                                Err(e) => {
                                    *err_arc.lock().unwrap() = Some(e);
                                    break;
                                }
                            }
                        }
                    }
                    ConnectionType::Indi => {
                        let dev = cam.device_path.as_deref().unwrap_or(&cam.name);
                        indi_arc.enable_camera_stream(dev);
                        let mut last_expose = Instant::now() - Duration::from_secs(10);
                        let mut waiting_blob = false;

                        while !stop_arc.load(Ordering::Relaxed) {
                            if !indi_arc.state.lock().map(|s| s.connected).unwrap_or(false) {
                                *err_arc.lock().unwrap() =
                                    Some("INDI server disconnected. Reconnect in the Hardware tab.".into());
                                break;
                            }
                            if let Some(f) = indi_arc.take_latest_blob_frame() {
                                record_frame(f);
                                waiting_blob = false;
                            }
                            let ctrl = controls_arc.lock().unwrap().clone();
                            // Readout timeout margin of 10.0s matches SharpCap.Cameras.ASCOMCamera.dll GrabFrame (rva 0x005AE0)
                            let exp_timeout = Duration::from_secs_f64((ctrl.exposure_us / 1_000_000.0).max(0.05) + 10.0);
                            if !waiting_blob || last_expose.elapsed() > exp_timeout {
                                indi_arc.apply_camera_controls_and_expose(dev, &ctrl);
                                last_expose = Instant::now();
                                waiting_blob = true;
                            }
                            thread::sleep(Duration::from_millis(15));
                        }
                    }
                    ConnectionType::SdkZwo
                    | ConnectionType::SdkSvbony
                    | ConnectionType::SdkQhy
                    | ConnectionType::SdkPlayerOne
                    | ConnectionType::SdkToupTek => {
                        let init_ctrl = controls_arc.lock().unwrap().clone();
                        let mut stream = match SdkStream::open(&cam, &init_ctrl) {
                            Ok(s) => s,
                            Err(e) => {
                                *err_arc.lock().unwrap() = Some(e);
                                return;
                            }
                        };
                        let mut last_ctrl_sync = Instant::now();
                        while !stop_arc.load(Ordering::Relaxed) {
                            let ctrl = controls_arc.lock().unwrap().clone();
                            if last_ctrl_sync.elapsed() > Duration::from_millis(80) {
                                stream.sync_controls(&ctrl);
                                last_ctrl_sync = Instant::now();
                            }
                            if let Some(f) = stream.next_frame(&ctrl) {
                                record_frame(f);
                            } else {
                                thread::sleep(Duration::from_millis(5));
                            }
                        }
                    }
                    ConnectionType::Simulator if cam.id == FOLDER_MONITOR_CAM_ID => {
                        let mut files: Vec<PathBuf> = Vec::new();
                        let mut idx: usize = 0;
                        let mut seq: u64 = 0;
                        let mut last_scan = Instant::now() - Duration::from_secs(10);
                        let mut last_dir = String::new();

                        while !stop_arc.load(Ordering::Relaxed) {
                            let t_loop = Instant::now();
                            let (dir, fps, do_loop, watch, force_rescan) = {
                                let mut cfg = fm_arc.lock().unwrap();
                                let fr = cfg.rescan_requested;
                                cfg.rescan_requested = false;
                                (
                                    cfg.folder_path.clone(),
                                    cfg.playback_fps.clamp(0.5, 30.0),
                                    cfg.loop_playback,
                                    cfg.watch_new_files,
                                    fr,
                                )
                            };

                            if force_rescan
                                || dir != last_dir
                                || (watch && last_scan.elapsed() > Duration::from_millis(1200))
                            {
                                let prev_len = files.len();
                                files = scan_supported_images(&dir);
                                last_dir = dir.clone();
                                last_scan = Instant::now();
                                if files.len() != prev_len && idx >= files.len() {
                                    idx = 0;
                                }
                                if let Ok(mut cfg) = fm_arc.lock() {
                                    cfg.file_count = files.len();
                                }
                            }

                            if files.is_empty() {
                                seq += 1;
                                record_frame(empty_folder_placeholder_frame(seq));
                                if let Ok(mut cfg) = fm_arc.lock() {
                                    cfg.current_idx = 0;
                                    cfg.current_file.clear();
                                    cfg.status_line = format!(
                                        "No PNG/JPG/BMP/FITS found in {}",
                                        dir
                                    );
                                }
                            } else {
                                if idx >= files.len() {
                                    if do_loop {
                                        idx = 0;
                                    } else {
                                        idx = files.len() - 1;
                                    }
                                }
                                let path = &files[idx];
                                seq += 1;
                                match load_image_as_raw_frame(path, seq) {
                                    Ok(frame) => {
                                        record_frame(frame);
                                        let fname = path
                                            .file_name()
                                            .unwrap_or_default()
                                            .to_string_lossy()
                                            .to_string();
                                        if let Ok(mut cfg) = fm_arc.lock() {
                                            cfg.current_idx = idx + 1;
                                            cfg.current_file = fname.clone();
                                            cfg.status_line = format!(
                                                "Frame {}/{}: {}",
                                                idx + 1,
                                                files.len(),
                                                fname
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        if let Ok(mut cfg) = fm_arc.lock() {
                                            cfg.status_line = format!("Skip error: {}", e);
                                        }
                                    }
                                }
                                if idx + 1 < files.len() {
                                    idx += 1;
                                } else if do_loop {
                                    idx = 0;
                                }
                            }

                            let target_dur = Duration::from_secs_f32(1.0 / fps);
                            let spent = t_loop.elapsed();
                            if target_dur > spent {
                                thread::sleep((target_dur - spent).min(Duration::from_millis(200)));
                            }
                        }
                    }
                    ConnectionType::Simulator => {
                        let mut sim_gen = SimGenerator::new(&cam.id);
                        while !stop_arc.load(Ordering::Relaxed) {
                            let t_loop = Instant::now();
                            let ctrl = controls_arc.lock().unwrap().clone();
                            let defocus = indi_arc.simulator_defocus_offset();
                            let b_sim = bahtinov_arc.load(Ordering::Relaxed);
                            let f = sim_gen.generate_frame(
                                &ctrl,
                                cam.max_width,
                                cam.max_height,
                                defocus,
                                b_sim,
                            );
                            record_frame(f);

                            let roi_pixels = (ctrl.roi.width * ctrl.roi.height) as f64;
                            let readout_ms = (roi_pixels / (1280.0 * 960.0)) * 22.0 + 4.0;
                            let exp_ms = (ctrl.exposure_us / 1000.0).min(120.0);
                            let mut target_ms = exp_ms.max(readout_ms);
                            if ctrl.fps_limit > 0.5 {
                                target_ms = target_ms.max(1000.0 / ctrl.fps_limit as f64);
                            }
                            let target_dur = Duration::from_secs_f64(target_ms / 1000.0);
                            let spent = t_loop.elapsed();
                            if target_dur > spent {
                                thread::sleep(target_dur - spent);
                            }
                        }
                    }
                }
            })
            .ok();

        self.worker = handle;
    }

    pub fn select_camera(&mut self, idx: usize) {
        if idx < self.cameras.len() && idx != self.selected_idx {
            self.selected_idx = idx;
            self.open_selected();
        }
    }

    pub fn latest_frame(&self) -> Option<Arc<RawFrame>> {
        self.latest_frame.lock().ok().and_then(|g| g.clone())
    }

    pub fn acq_fps(&self) -> f32 {
        self.acq_fps.lock().map(|v| *v).unwrap_or(0.0)
    }
}

impl Drop for CameraManager {
    fn drop(&mut self) {
        self.stop_stream();
    }
}
