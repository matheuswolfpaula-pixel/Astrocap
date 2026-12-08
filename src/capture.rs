use crate::image_proc::decode_to_rgb24;
use crate::types::{
    CameraControls, CameraInfo, CaptureFormat, CaptureLimit, CaptureSettings, ColorSpace, RawFrame,
};
use chrono::{DateTime, Timelike, Utc};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Standard SER v3 epoch offset: 100-ns ticks from 0001-01-01 to 1970-01-01.
const SER_UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

fn utc_ns_to_ser_ticks(utc_ns: i64) -> i64 {
    SER_UNIX_EPOCH_TICKS + (utc_ns / 100)
}

fn utc_now_ns() -> i64 {
    Utc::now().timestamp_nanos_opt().unwrap_or(0)
}

fn format_utc_iso(utc_ns: i64) -> String {
    let secs = utc_ns.div_euclid(1_000_000_000);
    let nanos = utc_ns.rem_euclid(1_000_000_000) as u32;
    DateTime::<Utc>::from_timestamp(secs, nanos)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_string())
}

/// Map common Solar System target names to standard WinJUPOS 3-letter codes (`Jup`, `Sat`, `Mar`, etc.).
pub fn winjupos_target_code(target_name: &str) -> String {
    match target_name.trim().to_lowercase().as_str() {
        "jupiter" | "jup" => "Jup".into(),
        "saturn" | "sat" => "Sat".into(),
        "mars" | "mar" => "Mar".into(),
        "venus" | "ven" => "Ven".into(),
        "mercury" | "mer" => "Mer".into(),
        "uranus" | "ura" => "Ura".into(),
        "neptune" | "nep" => "Nep".into(),
        "moon" | "lunar" => "Moon".into(),
        "sun" | "solar" => "Sun".into(),
        _ => {
            let clean: String = target_name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
                .collect();
            if clean.is_empty() { "Target".into() } else { clean }
        }
    }
}

/// Generate WinJUPOS-standard or standard UTC capture file stem from a UTC timestamp.
/// WinJUPOS format: `YYYY-MM-DD-HHMM_d-Target` (where `_d` is tenths of a minute 0..9, e.g. `2026-11-21-2230_5-Jup`).
pub fn make_capture_stem(settings: &CaptureSettings, utc_ns: i64, run_idx: Option<u32>) -> String {
    let secs = utc_ns.div_euclid(1_000_000_000);
    let nanos = utc_ns.rem_euclid(1_000_000_000) as u32;
    let dt = DateTime::<Utc>::from_timestamp(secs, nanos).unwrap_or_else(Utc::now);

    let filter_suffix = if settings.append_filter_to_filename {
        let clean_f: String = settings
            .active_filter
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if clean_f.is_empty() {
            String::new()
        } else {
            format!("-{}", clean_f)
        }
    } else {
        String::new()
    };

    let panel_suffix = settings
        .panel_tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("_{}", s))
        .unwrap_or_default();

    if settings.winjupos_naming {
        let target = winjupos_target_code(&settings.target_name);
        let tenths = ((dt.second() as f32 + dt.nanosecond() as f32 * 1e-9) / 6.0).floor() as u32;
        let base = format!(
            "{}_{:01}-{}{}{}",
            dt.format("%Y-%m-%d-%H%M"),
            tenths.min(9),
            target,
            filter_suffix,
            panel_suffix
        );
        if let Some(i) = run_idx {
            format!("{}_R{:02}", base, i)
        } else {
            base
        }
    } else {
        let clean_target: String = settings
            .target_name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .collect();
        let target = if clean_target.is_empty() { "Target" } else { &clean_target };
        let base = format!(
            "{}_{}{}{}",
            dt.format("%Y%m%d_%H%M%S"),
            target,
            filter_suffix,
            panel_suffix
        );
        if let Some(i) = run_idx {
            format!("{}_run{:02}", base, i)
        } else {
            base
        }
    }
}

struct RingQueue {
    frames: VecDeque<Arc<RawFrame>>,
    used_bytes: usize,
    cap_bytes: usize,
    closed: bool,
    dropped: u64,
}

#[derive(Debug, Clone, Default)]
pub struct CaptureStatus {
    pub active: bool,
    pub recorded_frames: u64,
    pub dropped_frames: u64,
    pub ring_used_frames: usize,
    pub ring_cap_frames: usize,
    pub ring_used_mb: f32,
    pub ring_cap_mb: f32,
    pub disk_write_mb_s: f32,
    pub elapsed_s: f64,
    pub last_file: Option<String>,
    pub last_error: Option<String>,
    pub finished_run: bool,
}

/// Multithreaded asynchronous capture engine with an in-memory RAM Ring Buffer.
pub struct CaptureEngine {
    queue: Arc<(Mutex<RingQueue>, Condvar)>,
    status: Arc<Mutex<CaptureStatus>>,
    worker: Option<JoinHandle<()>>,
    start_instant: Option<Instant>,
    limit: CaptureLimit,
    enqueued_frames: u64,
    // Batch / Repeat state (WinJUPOS derotation)
    pub batch_active: bool,
    pub batch_current: u32,
    pub batch_total: u32,
    pub batch_delay_secs: u64,
    pub batch_wait_until: Option<Instant>,
}

impl CaptureEngine {
    pub fn new() -> Self {
        Self {
            queue: Arc::new((
                Mutex::new(RingQueue {
                    frames: VecDeque::new(),
                    used_bytes: 0,
                    cap_bytes: 256 * 1024 * 1024,
                    closed: true,
                    dropped: 0,
                }),
                Condvar::new(),
            )),
            status: Arc::new(Mutex::new(CaptureStatus::default())),
            worker: None,
            start_instant: None,
            limit: CaptureLimit::Unlimited,
            enqueued_frames: 0,
            batch_active: false,
            batch_current: 0,
            batch_total: 1,
            batch_delay_secs: 0,
            batch_wait_until: None,
        }
    }

    pub fn is_recording(&self) -> bool {
        self.worker.is_some() && self.status.lock().map(|s| s.active).unwrap_or(false)
    }

    /// Start an Autorun / Batch sequence of N consecutive captures (1..=50) with configurable delay.
    pub fn start_autorun(
        &mut self,
        mut settings: CaptureSettings,
        camera: CameraInfo,
        controls: CameraControls,
    ) -> Result<PathBuf, String> {
        settings.batch_enabled = true;
        settings.batch_count = settings.batch_count.clamp(1, 50);
        self.stop_recording();
        if settings.batch_count > 1 {
            self.batch_active = true;
            self.batch_current = 1;
            self.batch_total = settings.batch_count;
            self.batch_delay_secs = settings.batch_delay_secs;
            self.batch_wait_until = None;
        }
        self.start_recording_internal(settings, camera, controls)
    }

    pub fn start_recording(
        &mut self,
        settings: CaptureSettings,
        camera: CameraInfo,
        controls: CameraControls,
        start_batch: bool,
    ) -> Result<PathBuf, String> {
        if start_batch {
            self.stop_recording();
            if settings.batch_enabled && settings.batch_count > 1 {
                self.batch_active = true;
                self.batch_current = 1;
                self.batch_total = settings.batch_count.clamp(1, 50);
                self.batch_delay_secs = settings.batch_delay_secs;
                self.batch_wait_until = None;
            } else {
                self.batch_current = 1;
                self.batch_total = 1;
                self.batch_wait_until = None;
            }
        } else {
            // Continuing a queued Autorun/Batch run (or plain single capture): stop only the prior worker
            // without clearing active batch counters!
            self.stop_worker_only();
            if !self.batch_active {
                self.batch_current = 1;
                self.batch_total = 1;
                self.batch_wait_until = None;
            }
        }

        self.start_recording_internal(settings, camera, controls)
    }

    fn start_recording_internal(
        &mut self,
        settings: CaptureSettings,
        camera: CameraInfo,
        controls: CameraControls,
    ) -> Result<PathBuf, String> {
        fs::create_dir_all(&settings.output_dir)
            .map_err(|e| format!("Failed to create capture folder: {}", e))?;

        let start_ns = utc_now_ns();
        let run_idx = if self.batch_active { Some(self.batch_current) } else { None };
        let use_midpoint_rename = settings.winjupos_naming
            && matches!(settings.format, CaptureFormat::Ser | CaptureFormat::Avi);
        let write_path = if use_midpoint_rename {
            // Write to temporary file during capture, then rename atomically to exact midpoint UTC on stop!
            PathBuf::from(&settings.output_dir)
                .join(format!(".astrocap_tmp_{}.{}", start_ns, settings.format.ext()))
        } else {
            let stem = make_capture_stem(&settings, start_ns, run_idx);
            PathBuf::from(&settings.output_dir)
                .join(format!("{}.{}", stem, settings.format.ext()))
        };

        let cap_bytes = settings.ring_buffer_mb.clamp(32, 2048) * 1024 * 1024;
        {
            let (lock, _) = &*self.queue;
            let mut q = lock.lock().unwrap();
            q.frames.clear();
            q.used_bytes = 0;
            q.cap_bytes = cap_bytes;
            q.closed = false;
            q.dropped = 0;
        }
        {
            let mut st = self.status.lock().unwrap();
            *st = CaptureStatus {
                active: true,
                ring_cap_mb: settings.ring_buffer_mb as f32,
                last_file: Some(write_path.to_string_lossy().to_string()),
                ..Default::default()
            };
        }

        self.start_instant = Some(Instant::now());
        self.limit = settings.limit;
        self.enqueued_frames = 0;

        let q_clone = Arc::clone(&self.queue);
        let st_clone = Arc::clone(&self.status);
        let out_path_worker = write_path.clone();

        let handle = thread::Builder::new()
            .name("astrocap-disk-writer".into())
            .spawn(move || {
                writer_thread(
                    q_clone,
                    st_clone,
                    out_path_worker,
                    use_midpoint_rename,
                    run_idx,
                    settings,
                    camera,
                    controls,
                    start_ns,
                );
            })
            .map_err(|e| format!("Failed to spawn capture writer thread: {}", e))?;

        self.worker = Some(handle);
        Ok(write_path)
    }

    fn stop_worker_only(&mut self) {
        {
            let (lock, cv) = &*self.queue;
            let mut q = lock.lock().unwrap();
            q.closed = true;
            cv.notify_all();
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        if let Ok(mut st) = self.status.lock() {
            st.active = false;
        }
    }

    pub fn push_frame(&mut self, frame: Arc<RawFrame>) {
        if !self.is_recording() {
            return;
        }

        // Check capture limits before pushing
        let limit_hit = match self.limit {
            CaptureLimit::Unlimited => false,
            CaptureLimit::Frames(max_f) => self.enqueued_frames >= max_f,
            CaptureLimit::Seconds(max_s) => self
                .start_instant
                .map(|t| t.elapsed().as_secs_f64() >= max_s as f64)
                .unwrap_or(false),
        };
        if limit_hit {
            self.finish_current_run();
            return;
        }

        let frame_bytes = frame.data.len().max(1);
        let (lock, cv) = &*self.queue;
        {
            let mut q = lock.lock().unwrap();
            if q.closed {
                return;
            }
            if q.used_bytes + frame_bytes > q.cap_bytes && !q.frames.is_empty() {
                q.dropped += 1;
                if let Ok(mut st) = self.status.lock() {
                    st.dropped_frames = q.dropped;
                }
                return;
            }
            q.used_bytes += frame_bytes;
            q.frames.push_back(frame);
            self.enqueued_frames += 1;
            let used_f = q.frames.len();
            let used_mb = q.used_bytes as f32 / (1024.0 * 1024.0);
            let cap_f = (q.cap_bytes / frame_bytes).max(1);
            if let Ok(mut st) = self.status.lock() {
                st.ring_used_frames = used_f;
                st.ring_cap_frames = cap_f;
                st.ring_used_mb = used_mb;
                st.elapsed_s = self
                    .start_instant
                    .map(|t| t.elapsed().as_secs_f64())
                    .unwrap_or(0.0);
            }
            cv.notify_one();
        }

        // If a frame-count limit was just reached on this exact frame, finalize immediately
        if let CaptureLimit::Frames(max_f) = self.limit {
            if self.enqueued_frames >= max_f {
                self.finish_current_run();
            }
        }
    }

    pub fn finish_current_run(&mut self) {
        self.stop_worker_only();
        if let Ok(mut st) = self.status.lock() {
            st.active = false;
            st.finished_run = true;
        }
        if self.batch_active {
            if self.batch_current < self.batch_total {
                self.batch_current += 1;
                self.batch_wait_until =
                    Some(Instant::now() + Duration::from_secs(self.batch_delay_secs));
            } else {
                self.batch_active = false;
                self.batch_wait_until = None;
            }
        }
    }

    pub fn stop_recording(&mut self) {
        self.batch_active = false;
        self.batch_wait_until = None;
        self.finish_current_run();
    }

    /// Tick batch/repeat capture timer; returns true if the next queued capture should start now.
    pub fn poll_batch_ready(&mut self) -> bool {
        if self.is_recording() {
            // Check time limit even if no frame just pushed
            if let CaptureLimit::Seconds(max_s) = self.limit {
                if self
                    .start_instant
                    .map(|t| t.elapsed().as_secs_f64() >= max_s as f64)
                    .unwrap_or(false)
                {
                    self.finish_current_run();
                }
            }
            return false;
        }
        if self.batch_active {
            if let Some(until) = self.batch_wait_until {
                if Instant::now() >= until {
                    self.batch_wait_until = None;
                    return true;
                }
            }
        }
        false
    }

    pub fn batch_wait_remaining_s(&self) -> f64 {
        self.batch_wait_until
            .map(|u| u.saturating_duration_since(Instant::now()).as_secs_f64())
            .unwrap_or(0.0)
    }

    pub fn snapshot_status(&self) -> CaptureStatus {
        let mut st = self.status.lock().map(|s| s.clone()).unwrap_or_default();
        if st.active {
            if let Some(t) = self.start_instant {
                st.elapsed_s = t.elapsed().as_secs_f64();
            }
        }
        st
    }
}

/// Save a single still snapshot (.FITS, .PNG, or .TIFF) + sidecar .txt metadata.
pub fn save_snapshot(
    frame: &RawFrame,
    settings: &CaptureSettings,
    camera: &CameraInfo,
    controls: &CameraControls,
) -> Result<PathBuf, String> {
    fs::create_dir_all(&settings.output_dir)
        .map_err(|e| format!("Failed to create capture folder: {}", e))?;
    let format = match settings.format {
        CaptureFormat::Fits | CaptureFormat::Png | CaptureFormat::Tiff => settings.format,
        _ => CaptureFormat::Fits,
    };
    let stem = make_capture_stem(settings, frame.timestamp_utc_ns, None);
    let path = PathBuf::from(&settings.output_dir)
        .join(format!("{}_snap.{}", stem, format.ext()));

    write_single_image(
        &path,
        format,
        frame,
        camera,
        controls,
        &settings.target_name,
        &settings.active_filter,
    )?;
    if settings.write_sidecar_txt {
        let _ = write_sidecar_txt(
            &path,
            settings,
            camera,
            controls,
            frame.width,
            frame.height,
            frame.color_space,
            frame.timestamp_utc_ns,
            frame.timestamp_utc_ns,
            1,
            0,
            0.0,
        );
    }
    Ok(path)
}

/// Save a preview-processed RGB24 image (e.g., Planetary Live Stack result) as PNG or FITS.
pub fn save_rgb_snapshot(
    rgb: &[u8],
    width: u32,
    height: u32,
    format: CaptureFormat,
    settings: &CaptureSettings,
    camera: &CameraInfo,
    controls: &CameraControls,
) -> Result<PathBuf, String> {
    if width == 0 || height == 0 || rgb.len() < (width * height * 3) as usize {
        return Err("No stacked image available to save yet".into());
    }
    fs::create_dir_all(&settings.output_dir)
        .map_err(|e| format!("Failed to create capture folder: {}", e))?;
    let out_fmt = match format {
        CaptureFormat::Png | CaptureFormat::Fits | CaptureFormat::Tiff => format,
        _ => CaptureFormat::Png,
    };
    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    let stem = make_capture_stem(settings, now_ns, None);
    let path = PathBuf::from(&settings.output_dir)
        .join(format!("{}_stack.{}", stem, out_fmt.ext()));

    let raw = RawFrame {
        width,
        height,
        color_space: ColorSpace::Rgb24,
        native_bayer: crate::types::BayerPattern::Off,
        data: rgb[..(width * height * 3) as usize].to_vec(),
        timestamp_utc_ns: now_ns,
        exposure_us: controls.exposure_us,
        gain: controls.gain,
        seq_num: 0,
        sensor_temp_c: None,
    };
    write_single_image(
        &path,
        out_fmt,
        &raw,
        camera,
        controls,
        &settings.target_name,
        &settings.active_filter,
    )?;
    if settings.write_sidecar_txt {
        let _ = write_sidecar_txt(
            &path,
            settings,
            camera,
            controls,
            width,
            height,
            ColorSpace::Rgb24,
            now_ns,
            now_ns,
            1,
            0,
            0.0,
        );
    }
    Ok(path)
}

#[allow(clippy::too_many_arguments)]
fn writer_thread(
    queue: Arc<(Mutex<RingQueue>, Condvar)>,
    status: Arc<Mutex<CaptureStatus>>,
    out_path: PathBuf,
    use_midpoint_rename: bool,
    run_idx: Option<u32>,
    settings: CaptureSettings,
    camera: CameraInfo,
    controls: CameraControls,
    start_ns: i64,
) {
    let mut first_frame_ns: Option<i64> = None;
    let mut last_frame_ns: i64 = start_ns;
    let mut frames_written: u64 = 0;
    let mut bytes_written_window: u64 = 0;
    let mut window_start = Instant::now();
    let run_start = Instant::now();
    let mut last_w = controls.roi.width;
    let mut last_h = controls.roi.height;
    let mut last_cs = controls.color_space;

    let mut ser_writer: Option<SerWriter> = None;
    let mut avi_writer: Option<AviWriter> = None;

    let single_still_file = matches!(
        settings.format,
        CaptureFormat::Fits | CaptureFormat::Png | CaptureFormat::Tiff
    ) && matches!(settings.limit, CaptureLimit::Frames(1));

    let seq_dir = if matches!(
        settings.format,
        CaptureFormat::Fits | CaptureFormat::Png | CaptureFormat::Tiff
    ) && !single_still_file
    {
        let dir = out_path.with_extension("");
        let _ = fs::create_dir_all(&dir);
        Some(dir)
    } else {
        None
    };

    loop {
        let frame_opt = {
            let (lock, cv) = &*queue;
            let mut q = lock.lock().unwrap();
            while q.frames.is_empty() && !q.closed {
                q = cv.wait(q).unwrap();
            }
            if let Some(f) = q.frames.pop_front() {
                q.used_bytes = q.used_bytes.saturating_sub(f.data.len());
                let used_f = q.frames.len();
                let used_mb = q.used_bytes as f32 / (1024.0 * 1024.0);
                if let Ok(mut st) = status.lock() {
                    st.ring_used_frames = used_f;
                    st.ring_used_mb = used_mb;
                }
                Some(f)
            } else {
                None
            }
        };

        let Some(frame) = frame_opt else {
            break;
        };

        if first_frame_ns.is_none() {
            first_frame_ns = Some(frame.timestamp_utc_ns);
        }
        last_frame_ns = frame.timestamp_utc_ns;
        last_w = frame.width;
        last_h = frame.height;
        last_cs = frame.color_space;

        let write_res: Result<usize, String> = match settings.format {
            CaptureFormat::Ser => {
                if ser_writer.is_none() {
                    let record_raw =
                        controls.record_raw_preview_color && frame.color_space.is_raw_bayer();
                    let (color_id, bpp_plane) = if record_raw {
                        (
                            controls.bayer_mode.ser_color_id(frame.native_bayer),
                            frame.color_space.bit_depth() as i32,
                        )
                    } else if frame.color_space.is_mono() {
                        (0, frame.color_space.bit_depth() as i32)
                    } else {
                        (100, 8) // RGB24
                    };
                    match SerWriter::create(
                        &out_path,
                        frame.width as i32,
                        frame.height as i32,
                        color_id,
                        bpp_plane,
                        &settings.observer,
                        &camera.name,
                        &settings.telescope,
                        frame.timestamp_utc_ns,
                    ) {
                        Ok(w) => ser_writer = Some(w),
                        Err(e) => {
                            if let Ok(mut st) = status.lock() {
                                st.last_error = Some(e);
                            }
                            break;
                        }
                    }
                }
                let sw = ser_writer.as_mut().unwrap();
                if sw.color_id == 100 && frame.color_space != ColorSpace::Rgb24 {
                    let rgb = decode_to_rgb24(&frame, controls.bayer_mode);
                    sw.write_frame(&rgb, frame.timestamp_utc_ns)
                } else {
                    sw.write_frame(&frame.data, frame.timestamp_utc_ns)
                }
            }
            CaptureFormat::Avi => {
                if avi_writer.is_none() {
                    match AviWriter::create(&out_path, frame.width, frame.height, 30) {
                        Ok(w) => avi_writer = Some(w),
                        Err(e) => {
                            if let Ok(mut st) = status.lock() {
                                st.last_error = Some(e);
                            }
                            break;
                        }
                    }
                }
                let rgb = decode_to_rgb24(&frame, controls.bayer_mode);
                avi_writer.as_mut().unwrap().write_rgb24_frame(&rgb)
            }
            CaptureFormat::Fits | CaptureFormat::Png | CaptureFormat::Tiff => {
                let frame_path = if let Some(ref dir) = seq_dir {
                    dir.join(format!(
                        "{}_{:06}.{}",
                        settings.target_name,
                        frames_written + 1,
                        settings.format.ext()
                    ))
                } else {
                    out_path.clone()
                };
                write_single_image(
                    &frame_path,
                    settings.format,
                    &frame,
                    &camera,
                    &controls,
                    &settings.target_name,
                    &settings.active_filter,
                )
            }
        };

        match write_res {
            Ok(0) => {
                // Skipped frame with mismatched stride/dimensions during hardware reconfigure
            }
            Ok(bytes) => {
                frames_written += 1;
                bytes_written_window += bytes as u64;
                let dt = window_start.elapsed().as_secs_f32();
                if dt >= 0.35 {
                    let mb_s = (bytes_written_window as f32 / (1024.0 * 1024.0)) / dt;
                    bytes_written_window = 0;
                    window_start = Instant::now();
                    if let Ok(mut st) = status.lock() {
                        st.disk_write_mb_s = mb_s;
                    }
                }
                if let Ok(mut st) = status.lock() {
                    st.recorded_frames = frames_written;
                }
            }
            Err(e) => {
                if let Ok(mut st) = status.lock() {
                    st.last_error = Some(e);
                }
                break;
            }
        }
    }

    if let Some(sw) = ser_writer {
        let _ = sw.finalize();
    }
    if let Some(aw) = avi_writer {
        let elapsed = run_start.elapsed().as_secs_f64().max(0.05);
        let avg_fps = (frames_written as f64 / elapsed).clamp(1.0, 240.0).round() as u32;
        let _ = aw.finalize(avg_fps);
    }

    let dropped = queue.0.lock().map(|q| q.dropped).unwrap_or(0);
    let elapsed_s = run_start.elapsed().as_secs_f64();
    let s_ns = first_frame_ns.unwrap_or(start_ns);
    let mid_ns = s_ns + (last_frame_ns - s_ns) / 2;

    // Immediately rename temporary WinJUPOS file to exact UTC midpoint filename upon stop!
    let mut final_path = out_path.clone();
    if use_midpoint_rename {
        if frames_written > 0 && out_path.exists() {
            let base_stem = make_capture_stem(&settings, mid_ns, run_idx);
            let mut candidate = PathBuf::from(&settings.output_dir)
                .join(format!("{}.{}", base_stem, settings.format.ext()));
            let mut suffix = 1u32;
            while candidate.exists() && candidate != out_path {
                candidate = PathBuf::from(&settings.output_dir)
                    .join(format!("{}_{}.{}", base_stem, suffix, settings.format.ext()));
                suffix += 1;
            }
            if fs::rename(&out_path, &candidate).is_ok() {
                final_path = candidate;
            }
        } else if frames_written == 0 && out_path.exists() {
            let _ = fs::remove_file(&out_path);
        }
    }

    if settings.write_sidecar_txt && frames_written > 0 {
        let _ = write_sidecar_txt(
            &final_path,
            &settings,
            &camera,
            &controls,
            last_w,
            last_h,
            last_cs,
            s_ns,
            last_frame_ns,
            frames_written,
            dropped,
            elapsed_s,
        );
    }

    if let Ok(mut st) = status.lock() {
        st.active = false;
        st.disk_write_mb_s = 0.0;
        st.ring_used_frames = 0;
        st.ring_used_mb = 0.0;
        if frames_written > 0 {
            st.last_file = Some(final_path.to_string_lossy().to_string());
        }
    }
}

/// Lossless SER v3 Astronomical Video Writer (178-byte header + raw payloads + UTC trailer).
/// Validated for AutoStakkert! (AS!3/AS!4) and PIPP across V4L2, DSLR Live View, and INDI streams.
struct SerWriter {
    file: BufWriter<File>,
    color_id: i32,
    expected_payload_bytes: usize,
    frame_count: i32,
    timestamps: Vec<i64>,
}

impl SerWriter {
    #[allow(clippy::too_many_arguments)]
    fn create(
        path: &Path,
        width: i32,
        height: i32,
        color_id: i32,
        bit_depth: i32,
        observer: &str,
        instrument: &str,
        telescope: &str,
        start_utc_ns: i64,
    ) -> Result<Self, String> {
        let f = File::create(path).map_err(|e| format!("SER create error: {}", e))?;
        let mut w = BufWriter::with_capacity(4 * 1024 * 1024, f);

        let planes = if color_id == 100 || color_id == 101 { 3usize } else { 1usize };
        let bps = if bit_depth > 8 { 2usize } else { 1usize };
        let expected_payload_bytes = (width.max(1) as usize) * (height.max(1) as usize) * planes * bps;

        let mut hdr = [0u8; 178];
        hdr[0..14].copy_from_slice(b"LUCAM-RECORDER");
        hdr[14..18].copy_from_slice(&0i32.to_le_bytes()); // LuID
        hdr[18..22].copy_from_slice(&color_id.to_le_bytes());
        hdr[22..26].copy_from_slice(&1i32.to_le_bytes()); // LittleEndian = 1
        hdr[26..30].copy_from_slice(&width.to_le_bytes());
        hdr[30..34].copy_from_slice(&height.to_le_bytes());
        hdr[34..38].copy_from_slice(&bit_depth.to_le_bytes());
        hdr[38..42].copy_from_slice(&0i32.to_le_bytes()); // FrameCount placeholder
        write_fixed_ascii(&mut hdr[42..82], observer);
        write_fixed_ascii(&mut hdr[82..122], instrument);
        write_fixed_ascii(&mut hdr[122..162], telescope);
        let ticks = utc_ns_to_ser_ticks(start_utc_ns);
        hdr[162..170].copy_from_slice(&ticks.to_le_bytes()); // DateTime
        hdr[170..178].copy_from_slice(&ticks.to_le_bytes()); // DateTimeUTC

        w.write_all(&hdr).map_err(|e| format!("SER header write error: {}", e))?;
        Ok(Self {
            file: w,
            color_id,
            expected_payload_bytes,
            frame_count: 0,
            timestamps: Vec::new(),
        })
    }

    fn write_frame(&mut self, payload: &[u8], utc_ns: i64) -> Result<usize, String> {
        // Guard against corrupt/resized hardware frames breaking SER v3 frame stride in AutoStakkert!/PIPP
        if payload.len() != self.expected_payload_bytes {
            return Ok(0);
        }
        self.file
            .write_all(payload)
            .map_err(|e| format!("SER frame write error: {}", e))?;
        self.frame_count += 1;
        self.timestamps.push(utc_ns_to_ser_ticks(utc_ns));
        Ok(payload.len())
    }

    fn finalize(mut self) -> Result<(), String> {
        // Write SER v3 per-frame UTC timestamp trailer
        for t in &self.timestamps {
            self.file
                .write_all(&t.to_le_bytes())
                .map_err(|e| format!("SER trailer error: {}", e))?;
        }
        self.file.flush().map_err(|e| e.to_string())?;
        let mut inner = self.file.into_inner().map_err(|e| e.to_string())?;
        inner.seek(SeekFrom::Start(38)).map_err(|e| e.to_string())?;
        inner
            .write_all(&self.frame_count.to_le_bytes())
            .map_err(|e| e.to_string())?;
        inner.flush().map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn write_fixed_ascii(dst: &mut [u8], s: &str) {
    let bytes = s.as_bytes();
    let n = bytes.len().min(dst.len());
    dst[..n].copy_from_slice(&bytes[..n]);
}

/// Uncompressed 24-bit BGR RIFF/AVI Writer with idx1 index.
struct AviWriter {
    file: BufWriter<File>,
    width: u32,
    height: u32,
    frame_size: u32,
    frame_count: u32,
    movi_data_start: u64,
    offsets: Vec<u32>,
    bgr_scratch: Vec<u8>,
}

impl AviWriter {
    fn create(path: &Path, width: u32, height: u32, fps: u32) -> Result<Self, String> {
        let f = File::create(path).map_err(|e| format!("AVI create error: {}", e))?;
        let mut w = BufWriter::with_capacity(4 * 1024 * 1024, f);
        let stride = ((width * 3) + 3) & !3;
        let frame_size = stride * height;

        // Write 224-byte RIFF/AVI header skeleton (patched on finalize)
        let hdr = build_avi_header(width, height, fps, 0, frame_size, 0);
        w.write_all(&hdr).map_err(|e| e.to_string())?;
        let movi_data_start = hdr.len() as u64;
        Ok(Self {
            file: w,
            width,
            height,
            frame_size,
            frame_count: 0,
            movi_data_start,
            offsets: Vec::new(),
            bgr_scratch: vec![0u8; frame_size as usize],
        })
    }

    fn write_rgb24_frame(&mut self, rgb: &[u8]) -> Result<usize, String> {
        let w = self.width as usize;
        let h = self.height as usize;
        let stride = ((w * 3) + 3) & !3;
        // AVI DIB is bottom-up BGR
        for y in 0..h {
            let src_y = h - 1 - y;
            let dst_row = y * stride;
            let src_row = src_y * w * 3;
            for x in 0..w {
                let s = src_row + x * 3;
                let d = dst_row + x * 3;
                self.bgr_scratch[d] = rgb[s + 2];
                self.bgr_scratch[d + 1] = rgb[s + 1];
                self.bgr_scratch[d + 2] = rgb[s];
            }
        }
        let rel_offset = 4 + self.frame_count * (8 + self.frame_size);
        self.offsets.push(rel_offset);
        self.file.write_all(b"00db").map_err(|e| e.to_string())?;
        self.file
            .write_all(&self.frame_size.to_le_bytes())
            .map_err(|e| e.to_string())?;
        self.file
            .write_all(&self.bgr_scratch)
            .map_err(|e| e.to_string())?;
        self.frame_count += 1;
        Ok(8 + self.frame_size as usize)
    }

    fn finalize(mut self, fps: u32) -> Result<(), String> {
        let movi_payload_size = 4 + self.frame_count * (8 + self.frame_size);
        let idx1_size = self.frame_count * 16;
        self.file.write_all(b"idx1").map_err(|e| e.to_string())?;
        self.file
            .write_all(&idx1_size.to_le_bytes())
            .map_err(|e| e.to_string())?;
        for &off in &self.offsets {
            self.file.write_all(b"00db").map_err(|e| e.to_string())?;
            self.file.write_all(&0x10u32.to_le_bytes()).map_err(|e| e.to_string())?; // AVIIF_KEYFRAME
            self.file.write_all(&off.to_le_bytes()).map_err(|e| e.to_string())?;
            self.file
                .write_all(&self.frame_size.to_le_bytes())
                .map_err(|e| e.to_string())?;
        }
        self.file.flush().map_err(|e| e.to_string())?;
        let mut inner = self.file.into_inner().map_err(|e| e.to_string())?;
        let total_size = self.movi_data_start as u32 + (movi_payload_size - 4) + 8 + idx1_size;
        let hdr = build_avi_header(
            self.width,
            self.height,
            fps.max(1),
            self.frame_count,
            self.frame_size,
            total_size,
        );
        inner.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        inner.write_all(&hdr).map_err(|e| e.to_string())?;
        inner.flush().map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn build_avi_header(
    width: u32,
    height: u32,
    fps: u32,
    frames: u32,
    frame_size: u32,
    total_file_size: u32,
) -> Vec<u8> {
    let mut b = Vec::with_capacity(256);
    let riff_size = total_file_size.saturating_sub(8);
    let us_per_frame = 1_000_000 / fps.max(1);
    let max_bps = frame_size.saturating_mul(fps);

    // strl chunk: strh (56+8=64) + strf (40+8=48) + "strl"(4) = 116
    let strl_size: u32 = 4 + 64 + 48;
    // hdrl chunk: "hdrl"(4) + avih(56+8=64) + LIST strl(strl_size+8)
    let hdrl_size: u32 = 4 + 64 + strl_size + 8;
    let movi_size: u32 = 4 + frames.saturating_mul(8 + frame_size);

    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&riff_size.to_le_bytes());
    b.extend_from_slice(b"AVI ");

    // LIST hdrl
    b.extend_from_slice(b"LIST");
    b.extend_from_slice(&hdrl_size.to_le_bytes());
    b.extend_from_slice(b"hdrl");

    // avih (56 bytes)
    b.extend_from_slice(b"avih");
    b.extend_from_slice(&56u32.to_le_bytes());
    b.extend_from_slice(&us_per_frame.to_le_bytes());
    b.extend_from_slice(&max_bps.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes()); // padding
    b.extend_from_slice(&0x10u32.to_le_bytes()); // AVIF_HASINDEX
    b.extend_from_slice(&frames.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes()); // initial frames
    b.extend_from_slice(&1u32.to_le_bytes()); // streams
    b.extend_from_slice(&frame_size.to_le_bytes());
    b.extend_from_slice(&width.to_le_bytes());
    b.extend_from_slice(&height.to_le_bytes());
    b.extend_from_slice(&[0u8; 16]);

    // LIST strl
    b.extend_from_slice(b"LIST");
    b.extend_from_slice(&strl_size.to_le_bytes());
    b.extend_from_slice(b"strl");

    // strh (56 bytes)
    b.extend_from_slice(b"strh");
    b.extend_from_slice(&56u32.to_le_bytes());
    b.extend_from_slice(b"vids");
    b.extend_from_slice(b"DIB ");
    b.extend_from_slice(&0u32.to_le_bytes()); // flags
    b.extend_from_slice(&0u32.to_le_bytes()); // priority/lang
    b.extend_from_slice(&0u32.to_le_bytes()); // initial frames
    b.extend_from_slice(&1u32.to_le_bytes()); // scale
    b.extend_from_slice(&fps.max(1).to_le_bytes()); // rate
    b.extend_from_slice(&0u32.to_le_bytes()); // start
    b.extend_from_slice(&frames.to_le_bytes()); // length
    b.extend_from_slice(&frame_size.to_le_bytes());
    b.extend_from_slice(&0xFFFFFFFFu32.to_le_bytes()); // quality
    b.extend_from_slice(&0u32.to_le_bytes()); // sample size
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&(width as u16).to_le_bytes());
    b.extend_from_slice(&(height as u16).to_le_bytes());

    // strf BITMAPINFOHEADER (40 bytes)
    b.extend_from_slice(b"strf");
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&(width as i32).to_le_bytes());
    b.extend_from_slice(&(height as i32).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // planes
    b.extend_from_slice(&24u16.to_le_bytes()); // bpp
    b.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    b.extend_from_slice(&frame_size.to_le_bytes());
    b.extend_from_slice(&0i32.to_le_bytes());
    b.extend_from_slice(&0i32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());

    // LIST movi
    b.extend_from_slice(b"LIST");
    b.extend_from_slice(&movi_size.to_le_bytes());
    b.extend_from_slice(b"movi");
    b
}

/// Write a single frame as .FITS, .PNG, or .TIFF.
fn write_single_image(
    path: &Path,
    format: CaptureFormat,
    frame: &RawFrame,
    camera: &CameraInfo,
    controls: &CameraControls,
    target_name: &str,
    filter_name: &str,
) -> Result<usize, String> {
    match format {
        CaptureFormat::Fits => write_fits_file(path, frame, camera, controls, target_name, filter_name),
        CaptureFormat::Png => {
            let file = File::create(path).map_err(|e| format!("PNG create error: {}", e))?;
            let w = BufWriter::new(file);
            let mut enc = png::Encoder::new(w, frame.width, frame.height);
            let rgb = decode_to_rgb24(frame, controls.bayer_mode);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().map_err(|e| e.to_string())?;
            writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
            Ok(rgb.len())
        }
        CaptureFormat::Tiff => {
            let file = File::create(path).map_err(|e| format!("TIFF create error: {}", e))?;
            let mut enc = tiff::encoder::TiffEncoder::new(BufWriter::new(file))
                .map_err(|e| e.to_string())?;
            if frame.color_space == ColorSpace::Mono16 || (frame.color_space == ColorSpace::Raw16 && controls.record_raw_preview_color) {
                let mut u16_buf = Vec::with_capacity((frame.width * frame.height) as usize);
                for ch in frame.data.chunks_exact(2) {
                    u16_buf.push(u16::from_le_bytes([ch[0], ch[1]]));
                }
                enc.write_image::<tiff::encoder::colortype::Gray16>(frame.width, frame.height, &u16_buf)
                    .map_err(|e| e.to_string())?;
                Ok(u16_buf.len() * 2)
            } else {
                let rgb = decode_to_rgb24(frame, controls.bayer_mode);
                enc.write_image::<tiff::encoder::colortype::RGB8>(frame.width, frame.height, &rgb)
                    .map_err(|e| e.to_string())?;
                Ok(rgb.len())
            }
        }
        _ => Err("Unsupported still image format".into()),
    }
}

/// Spec-compliant NASA/IAU FITS writer (2880-byte blocks, 80-char cards, BITPIX 8/16).
fn write_fits_file(
    path: &Path,
    frame: &RawFrame,
    camera: &CameraInfo,
    controls: &CameraControls,
    target_name: &str,
    filter_name: &str,
) -> Result<usize, String> {
    let mut f = BufWriter::new(File::create(path).map_err(|e| format!("FITS create error: {}", e))?);
    let save_raw = controls.record_raw_preview_color && frame.color_space.is_raw_bayer();
    let is_16 = matches!(frame.color_space, ColorSpace::Raw16 | ColorSpace::Mono16);
    let is_2d = save_raw || frame.color_space.is_mono();

    let mut cards: Vec<String> = Vec::new();
    let push_card = |cards: &mut Vec<String>, s: String| {
        let mut padded = s;
        if padded.len() > 80 {
            padded.truncate(80);
        }
        while padded.len() < 80 {
            padded.push(' ');
        }
        cards.push(padded);
    };

    push_card(&mut cards, "SIMPLE  =                    T / Standard FITS format".into());
    push_card(&mut cards, format!("BITPIX  = {:20} / Bits per pixel", if is_16 && is_2d { 16 } else { 8 }));
    push_card(&mut cards, format!("NAXIS   = {:20} / Number of axes", if is_2d { 2 } else { 3 }));
    push_card(&mut cards, format!("NAXIS1  = {:20} / Image width", frame.width));
    push_card(&mut cards, format!("NAXIS2  = {:20} / Image height", frame.height));
    if !is_2d {
        push_card(&mut cards, "NAXIS3  =                    3 / RGB planes".into());
    }
    if is_16 && is_2d {
        push_card(&mut cards, "BZERO   =                32768 / Offset for unsigned 16-bit".into());
        push_card(&mut cards, "BSCALE  =                    1 / Physical scaling".into());
    }
    push_card(&mut cards, format!("DATE-OBS= '{}' / UTC observation start", format_utc_iso(frame.timestamp_utc_ns)));
    push_card(&mut cards, format!("EXPTIME = {:20.6} / Exposure time in seconds", frame.exposure_us / 1_000_000.0));
    push_card(&mut cards, format!("GAIN    = {:20.2} / Camera gain", frame.gain));
    push_card(&mut cards, format!("XBINNING= {:20} / Horizontal binning", controls.binning));
    push_card(&mut cards, format!("YBINNING= {:20} / Vertical binning", controls.binning));
    push_card(&mut cards, format!("INSTRUME= '{:<18}' / Camera model", &camera.name.chars().take(18).collect::<String>()));
    push_card(&mut cards, format!("OBJECT  = '{:<18}' / Target name", &target_name.chars().take(18).collect::<String>()));
    let clean_filter = filter_name.trim();
    if !clean_filter.is_empty() {
        push_card(&mut cards, format!("FILTER  = '{:<18}' / Active optical filter", &clean_filter.chars().take(18).collect::<String>()));
    }
    if save_raw {
        if let Some(bp) = controls.bayer_mode.fits_str(frame.native_bayer) {
            push_card(&mut cards, format!("BAYERPAT= '{:<8}' / Bayer mosaic pattern", bp));
        }
    }
    if let Some(t) = frame.sensor_temp_c {
        push_card(&mut cards, format!("CCD-TEMP= {:20.2} / Sensor temperature (C)", t));
    }
    push_card(&mut cards, "SWCREATE= 'ASTROCAP'           / Capture software".into());
    push_card(&mut cards, "END".into());

    let mut hdr_bytes = Vec::with_capacity(cards.len() * 80);
    for c in cards {
        hdr_bytes.extend_from_slice(c.as_bytes());
    }
    while hdr_bytes.len() % 2880 != 0 {
        hdr_bytes.push(b' ');
    }
    f.write_all(&hdr_bytes).map_err(|e| e.to_string())?;

    let data_len: usize;
    if is_2d && is_16 {
        let mut be = Vec::with_capacity(frame.data.len());
        for ch in frame.data.chunks_exact(2) {
            let u = u16::from_le_bytes([ch[0], ch[1]]);
            let s = (u ^ 0x8000) as i16;
            be.extend_from_slice(&s.to_be_bytes());
        }
        f.write_all(&be).map_err(|e| e.to_string())?;
        data_len = be.len();
    } else if is_2d {
        f.write_all(&frame.data).map_err(|e| e.to_string())?;
        data_len = frame.data.len();
    } else {
        // Planar RGB (NAXIS3 = 3)
        let rgb = decode_to_rgb24(frame, controls.bayer_mode);
        let plane_sz = (frame.width * frame.height) as usize;
        let mut planar = vec![0u8; plane_sz * 3];
        for i in 0..plane_sz {
            planar[i] = rgb[i * 3];
            planar[plane_sz + i] = rgb[i * 3 + 1];
            planar[plane_sz * 2 + i] = rgb[i * 3 + 2];
        }
        f.write_all(&planar).map_err(|e| e.to_string())?;
        data_len = planar.len();
    }

    let rem = data_len % 2880;
    if rem != 0 {
        let pad = vec![0u8; 2880 - rem];
        f.write_all(&pad).map_err(|e| e.to_string())?;
    }
    f.flush().map_err(|e| e.to_string())?;
    Ok(hdr_bytes.len() + data_len)
}

#[allow(clippy::too_many_arguments)]
fn write_sidecar_txt(
    capture_path: &Path,
    settings: &CaptureSettings,
    camera: &CameraInfo,
    controls: &CameraControls,
    width: u32,
    height: u32,
    color_space: ColorSpace,
    start_ns: i64,
    end_ns: i64,
    total_frames: u64,
    dropped_frames: u64,
    duration_s: f64,
) -> Result<(), String> {
    let mid_ns = start_ns + (end_ns - start_ns) / 2;
    let avg_fps = if duration_s > 0.01 {
        total_frames as f64 / duration_s
    } else {
        0.0
    };
    // Companion .txt metadata file with the EXACT same base filename (e.g. 2026-11-21-2230_5-Jup.txt)
    let sidecar_path = capture_path.with_extension("txt");
    let is_cutout = width != controls.roi.width || height != controls.roi.height;
    let res_label = if is_cutout {
        format!("{}x{} (CutOut from {}x{})", width, height, controls.roi.width, controls.roi.height)
    } else {
        format!("{}x{}", width, height)
    };
    let sensor_model = camera.sensor_name.as_deref().unwrap_or("Unknown");
    let content = format!(
        "[AstroCap Linux Capture Metadata]\n\
         Target={}\n\
         Camera Name={} ({})\n\
         Sensor={}\n\
         Sensor Model={}\n\
         Pixel Size={:.2} um\n\
         Native Bayer Pattern={}\n\
         Start UTC={}\n\
         Midpoint UTC={}\n\
         End UTC={}\n\
         Duration={:.3} s\n\
         Total Frames={}\n\
         Dropped Frames={}\n\
         Average FPS={:.2}\n\
         Resolution / CutOut Size={}\n\
         Color Space / Bit Depth={} / {}-bit\n\
         Exposure={:.4} ms ({:.6} s)\n\
         Gain={:.1}\n\
         Gamma={:.2}\n\
         Brightness/Offset={:.1}\n\
         White Balance R/G/B={:.2} / {:.2} / {:.2}\n\
         Debayer Mode={}\n\
         Binning={}x{}\n\
         Output Format={}\n\
         Filter={}\n\
         Observer={}\n\
         Telescope={}\n",
        settings.target_name,
        camera.name,
        camera.connection.badge(),
        camera.sensor_info,
        sensor_model,
        camera.pixel_size_um,
        camera.native_bayer.label(),
        format_utc_iso(start_ns),
        format_utc_iso(mid_ns),
        format_utc_iso(end_ns),
        duration_s,
        total_frames,
        dropped_frames,
        avg_fps,
        res_label,
        color_space.label(),
        color_space.bit_depth(),
        controls.exposure_us / 1000.0,
        controls.exposure_us / 1_000_000.0,
        controls.gain,
        controls.gamma,
        controls.offset,
        controls.wb_r,
        controls.wb_g,
        controls.wb_b,
        controls.bayer_mode.label(),
        controls.binning,
        controls.binning,
        settings.format.label(),
        if settings.active_filter.trim().is_empty() { "None" } else { settings.active_filter.trim() },
        settings.observer,
        settings.telescope,
    );
    fs::write(sidecar_path, content).map_err(|e| format!("Sidecar write error: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::sim::SimGenerator;
    use crate::types::{BayerPattern, ConnectionType, HardwareCapabilities};

    fn test_camera() -> CameraInfo {
        CameraInfo {
            id: "sim:jupiter".into(),
            name: "Test Sim Camera".into(),
            sensor_info: "1280x960 • 2.9µm • RGGB".into(),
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
        }
    }

    #[test]
    fn test_ser_avi_fits_png_tiff_and_sidecar_pipeline() {
        let tmp_dir = std::env::temp_dir().join("astrocap_unit_tests");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let cam = test_camera();
        let mut ctrl = CameraControls::default();
        ctrl.roi = crate::types::RoiRect { x: 0, y: 0, width: 128, height: 96 };
        let mut sim = SimGenerator::new("sim:jupiter");

        // 1. Test async SER v3 capture via RAM ring buffer + WinJUPOS naming + .txt sidecar
        let mut settings = CaptureSettings::default();
        settings.output_dir = tmp_dir.to_string_lossy().to_string();
        settings.target_name = "Jupiter".into();
        settings.format = CaptureFormat::Ser;
        settings.limit = CaptureLimit::Frames(4);
        settings.winjupos_naming = true;
        settings.write_sidecar_txt = true;

        let mut engine = CaptureEngine::new();
        let _tmp_path = engine.start_recording(settings.clone(), cam.clone(), ctrl.clone(), false).unwrap();
        for _ in 0..4 {
            let f = Arc::new(sim.generate_frame(&ctrl, 1280, 960, 0.0, false));
            engine.push_frame(f);
        }
        engine.stop_recording();

        // WinJUPOS renames the temporary file on stop to exact midpoint UTC: YYYY-MM-DD-HHMM_d-Jup.ser
        let final_ser = PathBuf::from(engine.snapshot_status().last_file.expect("final ser path"));
        assert!(final_ser.exists());
        let fname = final_ser.file_name().unwrap().to_string_lossy();
        assert!(fname.ends_with("-Jup.ser"), "Expected WinJUPOS -Jup.ser name, got {}", fname);
        assert!(fname.contains('_'), "Expected tenths-of-minute underscore in {}", fname);

        let ser_bytes = fs::read(&final_ser).unwrap();
        assert_eq!(&ser_bytes[0..14], b"LUCAM-RECORDER");
        let fc = i32::from_le_bytes(ser_bytes[38..42].try_into().unwrap());
        assert_eq!(fc, 4);
        // 178 header + 4 * (128*96) raw8 + 4 * 8 trailer timestamps
        assert_eq!(ser_bytes.len(), 178 + 4 * (128 * 96) + 4 * 8);

        let sidecar = final_ser.with_extension("txt");
        let txt = fs::read_to_string(&sidecar).unwrap();
        assert!(txt.contains("Start UTC=") && txt.contains("Midpoint UTC=") && txt.contains("End UTC="));
        assert!(txt.contains("Total Frames=4") && txt.contains("Gamma="));

        // 2. Test AVI uncompressed writer with WinJUPOS midpoint rename
        settings.format = CaptureFormat::Avi;
        let _tmp_avi = engine.start_recording(settings.clone(), cam.clone(), ctrl.clone(), false).unwrap();
        for _ in 0..2 {
            engine.push_frame(Arc::new(sim.generate_frame(&ctrl, 1280, 960, 0.0, false)));
        }
        engine.stop_recording();
        let final_avi = PathBuf::from(engine.snapshot_status().last_file.expect("final avi path"));
        let avi_bytes = fs::read(&final_avi).unwrap();
        assert_eq!(&avi_bytes[0..4], b"RIFF");
        assert_eq!(&avi_bytes[8..12], b"AVI ");

        // 3. Test FITS (RAW16 2880-byte aligned), PNG, and TIFF snapshots
        ctrl.color_space = ColorSpace::Raw16;
        let f16 = sim.generate_frame(&ctrl, 1280, 960, 0.0, false);
        for fmt in [CaptureFormat::Fits, CaptureFormat::Png, CaptureFormat::Tiff] {
            settings.format = fmt;
            let snap = save_snapshot(&f16, &settings, &cam, &ctrl).unwrap();
            let data = fs::read(&snap).unwrap();
            if fmt == CaptureFormat::Fits {
                assert_eq!(data.len() % 2880, 0);
                assert!(std::str::from_utf8(&data[0..80]).unwrap().starts_with("SIMPLE  ="));
            } else if fmt == CaptureFormat::Png {
                assert_eq!(&data[0..4], b"\x89PNG");
            } else {
                assert!(data.len() > 100);
            }
        }

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_winjupos_midpoint_and_cutout_ser_recording() {
        let tmp_dir = std::env::temp_dir().join("astrocap_phase2_tests");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let mut cam = test_camera();
        cam.connection = ConnectionType::V4L2;
        cam.name = "SVBONY SV105C".into();

        let mut ctrl = CameraControls::default();
        ctrl.color_space = ColorSpace::Yuyv;
        ctrl.roi = crate::types::RoiRect { x: 0, y: 0, width: 640, height: 480 };

        let mut settings = CaptureSettings::default();
        settings.output_dir = tmp_dir.to_string_lossy().to_string();
        settings.target_name = "Jupiter".into();
        settings.format = CaptureFormat::Ser;
        settings.winjupos_naming = true;
        settings.write_sidecar_txt = true;

        // Exact timestamps: start = 2026-11-21 22:30:00 UTC, end = 2026-11-21 22:31:00 UTC
        // Midpoint = 2026-11-21 22:30:30 UTC -> 2026-11-21-2230_5-Jup.ser !
        let start_dt = DateTime::parse_from_rfc3339("2026-11-21T22:30:00Z").unwrap().with_timezone(&Utc);
        let end_dt = DateTime::parse_from_rfc3339("2026-11-21T22:31:00Z").unwrap().with_timezone(&Utc);
        let start_ns = start_dt.timestamp_nanos_opt().unwrap();
        let end_ns = end_dt.timestamp_nanos_opt().unwrap();

        // Crop a 640x480 YUYV frame down to a 200x200 CutOut box and record into .SER
        let full_yuyv = RawFrame {
            width: 640,
            height: 480,
            color_space: ColorSpace::Yuyv,
            native_bayer: BayerPattern::Off,
            timestamp_utc_ns: start_ns,
            data: vec![128u8; 640 * 480 * 2],
            exposure_us: 12_000.0,
            gain: 65.0,
            sensor_temp_c: None,
            seq_num: 1,
        };
        let cut_rect = crate::types::RoiRect { x: 220, y: 140, width: 200, height: 200 };
        let mut f1 = crate::image_proc::crop_raw_frame(&full_yuyv, cut_rect);
        f1.timestamp_utc_ns = start_ns;
        let mut f2 = f1.clone();
        f2.seq_num = 2;
        f2.timestamp_utc_ns = end_ns;

        let mut engine = CaptureEngine::new();
        let _ = engine.start_recording(settings.clone(), cam.clone(), ctrl.clone(), false).unwrap();
        engine.push_frame(Arc::new(f1));
        engine.push_frame(Arc::new(f2));
        engine.stop_recording();

        let final_ser = PathBuf::from(engine.snapshot_status().last_file.expect("final ser path"));
        assert_eq!(final_ser.file_name().unwrap().to_string_lossy(), "2026-11-21-2230_5-Jup.ser");
        let ser_bytes = fs::read(&final_ser).unwrap();
        // Verify SER v3 header width & height strictly match CutOut 200x200!
        assert_eq!(i32::from_le_bytes(ser_bytes[26..30].try_into().unwrap()), 200);
        assert_eq!(i32::from_le_bytes(ser_bytes[30..34].try_into().unwrap()), 200);
        assert_eq!(i32::from_le_bytes(ser_bytes[38..42].try_into().unwrap()), 2);
        assert_eq!(ser_bytes.len(), 178 + 2 * (200 * 200 * 3) + 2 * 8);

        let sidecar = final_ser.with_extension("txt");
        assert_eq!(sidecar.file_name().unwrap().to_string_lossy(), "2026-11-21-2230_5-Jup.txt");
        let txt = fs::read_to_string(&sidecar).unwrap();
        assert!(txt.contains("Midpoint UTC=2026-11-21T22:30:30.000Z"));
        assert!(txt.contains("200x200 (CutOut from 640x480)"));

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ser_v3_from_v4l2_yuyv_and_dslr_rgb24_streams() {
        let tmp_dir = std::env::temp_dir().join("astrocap_hw_ser_tests");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let mut cam = test_camera();
        cam.connection = ConnectionType::V4L2;
        cam.name = "SVBONY SV105 UVC".into();

        let mut ctrl = CameraControls::default();
        ctrl.color_space = ColorSpace::Yuyv;
        ctrl.roi = crate::types::RoiRect { x: 0, y: 0, width: 160, height: 120 };

        let mut settings = CaptureSettings::default();
        settings.output_dir = tmp_dir.to_string_lossy().to_string();
        settings.target_name = "Moon_SV105".into();
        settings.format = CaptureFormat::Ser;
        settings.limit = CaptureLimit::Frames(3);
        settings.winjupos_naming = false;

        // 1. V4L2 YUYV stream -> decoded RGB24 SER v3 (ColorID = 100, 8-bit, 178B header + 3*W*H*3 + 3*8B trailer)
        let mut engine = CaptureEngine::new();
        let path = engine.start_recording(settings.clone(), cam.clone(), ctrl.clone(), false).unwrap();
        let yuyv_frame = RawFrame {
            width: 160,
            height: 120,
            color_space: ColorSpace::Yuyv,
            native_bayer: BayerPattern::Off,
            timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
            data: vec![128u8; 160 * 120 * 2],
            exposure_us: 10_000.0,
            gain: 30.0,
            sensor_temp_c: None,
            seq_num: 1,
        };
        for seq in 1..=3 {
            let mut f = yuyv_frame.clone();
            f.seq_num = seq;
            engine.push_frame(Arc::new(f));
        }
        engine.stop_recording();

        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[0..14], b"LUCAM-RECORDER");
        assert_eq!(i32::from_le_bytes(bytes[18..22].try_into().unwrap()), 100); // RGB ColorID
        assert_eq!(i32::from_le_bytes(bytes[26..30].try_into().unwrap()), 160);
        assert_eq!(i32::from_le_bytes(bytes[30..34].try_into().unwrap()), 120);
        assert_eq!(i32::from_le_bytes(bytes[34..38].try_into().unwrap()), 8);
        assert_eq!(i32::from_le_bytes(bytes[38..42].try_into().unwrap()), 3);
        assert_eq!(bytes.len(), 178 + 3 * (160 * 120 * 3) + 3 * 8);

        // 2. DSLR Live View RGB24 stream -> SER v3 + AVI
        cam.connection = ConnectionType::Dslr;
        cam.name = "Canon EOS 1200D".into();
        ctrl.color_space = ColorSpace::Rgb24;
        settings.target_name = "Jupiter_T5".into();
        let dslr_path = engine.start_recording(settings.clone(), cam.clone(), ctrl.clone(), false).unwrap();
        let rgb_frame = RawFrame {
            width: 320,
            height: 240,
            color_space: ColorSpace::Rgb24,
            native_bayer: BayerPattern::Off,
            timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
            data: vec![64u8; 320 * 240 * 3],
            exposure_us: 4_000.0,
            gain: 800.0,
            sensor_temp_c: None,
            seq_num: 1,
        };
        for seq in 1..=2 {
            let mut f = rgb_frame.clone();
            f.seq_num = seq;
            engine.push_frame(Arc::new(f));
        }
        engine.stop_recording();
        let dbytes = fs::read(&dslr_path).unwrap();
        assert_eq!(&dbytes[0..14], b"LUCAM-RECORDER");
        assert_eq!(i32::from_le_bytes(dbytes[26..30].try_into().unwrap()), 320);
        assert_eq!(i32::from_le_bytes(dbytes[30..34].try_into().unwrap()), 240);
        assert_eq!(dbytes.len(), 178 + 2 * (320 * 240 * 3) + 2 * 8);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_phase3_nondestructive_raw_bayer_ser_color_ids() {
        let tmp_dir = std::env::temp_dir().join("astrocap_phase3_bayer_tests");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let cam = test_camera();
        let mut settings = CaptureSettings::default();
        settings.output_dir = tmp_dir.to_string_lossy().to_string();
        settings.format = CaptureFormat::Ser;
        settings.winjupos_naming = false;
        settings.write_sidecar_txt = false;

        let mut engine = CaptureEngine::new();

        // 1. Verify all 4 SER v3 Bayer ColorIDs with RAW8 + record_raw_preview_color = true (3x smaller than RGB24!)
        for (pattern, expected_id) in [
            (BayerPattern::Rggb, 8),
            (BayerPattern::Grbg, 9),
            (BayerPattern::Gbrg, 10),
            (BayerPattern::Bggr, 11),
        ] {
            let mut ctrl = CameraControls::default();
            ctrl.color_space = ColorSpace::Raw8;
            ctrl.bayer_mode = pattern;
            ctrl.record_raw_preview_color = true;
            settings.target_name = format!("Jup_{}", pattern.label());

            let path = engine.start_recording(settings.clone(), cam.clone(), ctrl.clone(), false).unwrap();
            let raw_frame = RawFrame {
                width: 64,
                height: 48,
                color_space: ColorSpace::Raw8,
                native_bayer: BayerPattern::Rggb,
                timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
                data: vec![120u8; 64 * 48],
                exposure_us: 10_000.0,
                gain: 50.0,
                sensor_temp_c: None,
                seq_num: 1,
            };
            engine.push_frame(Arc::new(raw_frame));
            engine.stop_recording();

            let bytes = fs::read(&path).unwrap();
            assert_eq!(&bytes[0..14], b"LUCAM-RECORDER");
            assert_eq!(i32::from_le_bytes(bytes[18..22].try_into().unwrap()), expected_id);
            assert_eq!(i32::from_le_bytes(bytes[34..38].try_into().unwrap()), 8);
            // Un-debayered raw 1B/px (3x smaller than RGB24)
            assert_eq!(bytes.len(), 178 + (64 * 48) + 8);
        }

        // 2. Verify RAW16 with record_raw_preview_color = true -> 16-bit Bayer ColorID=11 (BGGR), 2B/px
        let mut ctrl16 = CameraControls::default();
        ctrl16.color_space = ColorSpace::Raw16;
        ctrl16.bayer_mode = BayerPattern::Auto;
        ctrl16.record_raw_preview_color = true;
        settings.target_name = "Sun_RAW16".into();
        let p16 = engine.start_recording(settings.clone(), cam.clone(), ctrl16.clone(), false).unwrap();
        let raw16_frame = RawFrame {
            width: 64,
            height: 48,
            color_space: ColorSpace::Raw16,
            native_bayer: BayerPattern::Bggr,
            timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
            data: vec![0x42u8; 64 * 48 * 2],
            exposure_us: 2_000.0,
            gain: 10.0,
            sensor_temp_c: None,
            seq_num: 1,
        };
        engine.push_frame(Arc::new(raw16_frame));
        engine.stop_recording();
        let b16 = fs::read(&p16).unwrap();
        assert_eq!(i32::from_le_bytes(b16[18..22].try_into().unwrap()), 11);
        assert_eq!(i32::from_le_bytes(b16[34..38].try_into().unwrap()), 16);
        assert_eq!(b16.len(), 178 + (64 * 48 * 2) + 8);

        // 3. When record_raw_preview_color = false, writes debayered RGB24 (ColorID = 100, 3B/px)
        let mut ctrl_rgb = CameraControls::default();
        ctrl_rgb.color_space = ColorSpace::Raw8;
        ctrl_rgb.bayer_mode = BayerPattern::Rggb;
        ctrl_rgb.record_raw_preview_color = false;
        settings.target_name = "Jup_Debayered".into();
        let prgb = engine.start_recording(settings.clone(), cam.clone(), ctrl_rgb.clone(), false).unwrap();
        let raw_frame = RawFrame {
            width: 64,
            height: 48,
            color_space: ColorSpace::Raw8,
            native_bayer: BayerPattern::Rggb,
            timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
            data: vec![120u8; 64 * 48],
            exposure_us: 10_000.0,
            gain: 50.0,
            sensor_temp_c: None,
            seq_num: 1,
        };
        engine.push_frame(Arc::new(raw_frame));
        engine.stop_recording();
        let brgb = fs::read(&prgb).unwrap();
        assert_eq!(i32::from_le_bytes(brgb[18..22].try_into().unwrap()), 100);
        assert_eq!(brgb.len(), 178 + (64 * 48 * 3) + 8);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_phase3_autorun_batch_and_clean_stop() {
        let tmp_dir = std::env::temp_dir().join("astrocap_phase3_batch_tests");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let cam = test_camera();
        let mut ctrl = CameraControls::default();
        ctrl.color_space = ColorSpace::Raw8;
        ctrl.bayer_mode = BayerPattern::Rggb;
        ctrl.record_raw_preview_color = true;

        let mut settings = CaptureSettings::default();
        settings.output_dir = tmp_dir.to_string_lossy().to_string();
        settings.target_name = "Jupiter".into();
        settings.format = CaptureFormat::Ser;
        settings.limit = CaptureLimit::Frames(2);
        settings.winjupos_naming = true;
        settings.write_sidecar_txt = true;
        settings.batch_count = 3;
        settings.batch_delay_secs = 0;

        let make_frame = |seq: u64| {
            Arc::new(RawFrame {
                width: 64,
                height: 48,
                color_space: ColorSpace::Raw8,
                native_bayer: BayerPattern::Rggb,
                timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
                data: vec![99u8; 64 * 48],
                exposure_us: 12_000.0,
                gain: 65.0,
                sensor_temp_c: None,
                seq_num: seq,
            })
        };

        let mut engine = CaptureEngine::new();
        // Start Autorun of 3 consecutive captures (2 frames each)
        let _ = engine.start_autorun(settings.clone(), cam.clone(), ctrl.clone()).unwrap();
        assert!(engine.batch_active);
        assert_eq!(engine.batch_current, 1);
        assert_eq!(engine.batch_total, 3);

        // Run 1: push 2 frames -> finishes immediately & queues Run 2
        engine.push_frame(make_frame(1));
        engine.push_frame(make_frame(2));
        assert!(!engine.is_recording());
        assert!(engine.batch_active);
        assert_eq!(engine.batch_current, 2);
        let run1_file = PathBuf::from(engine.snapshot_status().last_file.unwrap());
        assert!(run1_file.exists());
        assert!(run1_file.file_name().unwrap().to_string_lossy().contains("_R01"));

        // Poll triggers Run 2
        assert!(engine.poll_batch_ready());
        let _ = engine.start_recording(settings.clone(), cam.clone(), ctrl.clone(), false).unwrap();
        assert!(engine.batch_active);
        assert_eq!(engine.batch_current, 2);
        engine.push_frame(make_frame(3));
        engine.push_frame(make_frame(4));
        assert!(!engine.is_recording());
        assert!(engine.batch_active);
        assert_eq!(engine.batch_current, 3);
        let run2_file = PathBuf::from(engine.snapshot_status().last_file.unwrap());
        assert!(run2_file.exists());
        assert!(run2_file.file_name().unwrap().to_string_lossy().contains("_R02"));

        // Poll triggers Run 3, then user hits "Stop Batch" after 1 frame -> cleanly finalizes SER without corruption!
        assert!(engine.poll_batch_ready());
        let _ = engine.start_recording(settings.clone(), cam.clone(), ctrl.clone(), false).unwrap();
        engine.push_frame(make_frame(5));
        engine.stop_recording();

        assert!(!engine.is_recording());
        assert!(!engine.batch_active);
        let run3_file = PathBuf::from(engine.snapshot_status().last_file.unwrap());
        assert!(run3_file.exists());
        let bytes3 = fs::read(&run3_file).unwrap();
        assert_eq!(&bytes3[0..14], b"LUCAM-RECORDER");
        assert_eq!(i32::from_le_bytes(bytes3[38..42].try_into().unwrap()), 1);
        assert_eq!(bytes3.len(), 178 + (64 * 48) + 8);
        assert!(run3_file.with_extension("txt").exists());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_phase5_fits_header_and_autorun_subframe_sequence() {
        let tmp_dir = std::env::temp_dir().join("astrocap_phase5_fits_tests");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let cam = test_camera();
        let mut ctrl = CameraControls::default();
        ctrl.color_space = ColorSpace::Raw16;
        ctrl.bayer_mode = BayerPattern::Rggb;
        ctrl.record_raw_preview_color = true;

        let mut settings = CaptureSettings::default();
        settings.output_dir = tmp_dir.to_string_lossy().to_string();
        settings.target_name = "M42_Orion".into();
        settings.format = CaptureFormat::Fits;
        settings.limit = CaptureLimit::Frames(1);
        settings.winjupos_naming = false;
        settings.write_sidecar_txt = false;
        settings.batch_count = 3;
        settings.batch_delay_secs = 0;

        let make_sub = |seq: u64| {
            Arc::new(RawFrame {
                width: 32,
                height: 24,
                color_space: ColorSpace::Raw16,
                native_bayer: BayerPattern::Rggb,
                timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
                data: vec![0x34u8; 32 * 24 * 2],
                exposure_us: 10_000_000.0, // 10s DSO sub-frame
                gain: 100.0,
                sensor_temp_c: Some(-10.0),
                seq_num: seq,
            })
        };

        let mut engine = CaptureEngine::new();
        let f1_path = engine.start_autorun(settings.clone(), cam.clone(), ctrl.clone()).unwrap();
        engine.push_frame(make_sub(1));
        assert!(f1_path.exists());

        assert!(engine.poll_batch_ready());
        let f2_path = engine.start_recording(settings.clone(), cam.clone(), ctrl.clone(), false).unwrap();
        engine.push_frame(make_sub(2));
        assert!(f2_path.exists());

        assert!(engine.poll_batch_ready());
        let f3_path = engine.start_recording(settings.clone(), cam.clone(), ctrl.clone(), false).unwrap();
        engine.push_frame(make_sub(3));
        assert!(f3_path.exists());
        assert!(!engine.batch_active);

        // Verify full standard FITS header keywords on sub-frame 1
        let data = fs::read(&f1_path).unwrap();
        assert_eq!(data.len() % 2880, 0);
        let hdr = std::str::from_utf8(&data[0..2880]).unwrap();
        for kw in [
            "SIMPLE  =",
            "BITPIX  =",
            "NAXIS   =",
            "NAXIS1  =",
            "NAXIS2  =",
            "DATE-OBS=",
            "EXPTIME =",
            "GAIN    =",
            "INSTRUME=",
            "OBJECT  =",
            "BAYERPAT=",
            "SWCREATE= 'ASTROCAP'",
        ] {
            assert!(hdr.contains(kw), "Missing FITS keyword: {}", kw);
        }

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_phase7_filter_wheel_filename_fits_header_and_sidecar() {
        let tmp_dir = std::env::temp_dir().join("astrocap_phase7_filter_test");
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let cam = test_camera();
        let ctrl = CameraControls::default();
        let mut settings = CaptureSettings::default();
        settings.output_dir = tmp_dir.to_string_lossy().to_string();
        settings.target_name = "Jupiter".into();
        settings.winjupos_naming = true;
        settings.active_filter = "IR685".into();
        settings.append_filter_to_filename = true;
        settings.format = CaptureFormat::Fits;
        settings.write_sidecar_txt = true;

        // Verify WinJUPOS stem appends active filter tag
        let stem = make_capture_stem(&settings, 1_796_682_630_000_000_000, None);
        assert!(stem.ends_with("-Jup-IR685"), "Unexpected WinJUPOS stem: {}", stem);

        // Verify FITS FILTER header keyword and .txt sidecar Filter= line
        let raw = RawFrame {
            width: 32,
            height: 24,
            color_space: ColorSpace::Mono8,
            native_bayer: BayerPattern::Off,
            timestamp_utc_ns: 1_796_682_630_000_000_000,
            data: vec![120u8; 32 * 24],
            exposure_us: 10_000.0,
            gain: 80.0,
            sensor_temp_c: None,
            seq_num: 1,
        };
        let snap = save_snapshot(&raw, &settings, &cam, &ctrl).unwrap();
        let fname = snap.file_name().unwrap().to_string_lossy();
        assert!(fname.contains("-Jup-IR685_snap.fits"), "Bad snap name: {}", fname);

        let fits_bytes = fs::read(&snap).unwrap();
        let hdr = std::str::from_utf8(&fits_bytes[0..2880]).unwrap();
        assert!(hdr.contains("FILTER  = 'IR685"), "Missing FITS FILTER card");

        let sidecar = fs::read_to_string(snap.with_extension("txt")).unwrap();
        assert!(sidecar.contains("Filter=IR685"), "Missing Filter= in sidecar .txt");

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
