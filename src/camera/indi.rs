use crate::types::{
    BayerPattern, CameraControls, CameraInfo, ColorSpace, ConnectionType, ControlRange,
    HardwareCapabilities, RawFrame,
};
use chrono::Utc;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct IndiCameraRecord {
    pub device: String,
    pub driver_name: Option<String>,
    pub max_w: u32,
    pub max_h: u32,
    pub pixel_size_um: f32,
    pub bit_depth: u32,
    pub is_color: bool,
    pub native_bayer: BayerPattern,
    pub exp_min_s: f64,
    pub exp_max_s: f64,
    pub gain_min: f32,
    pub gain_max: f32,
    pub has_gain: bool,
    pub gain_prop_name: String,
    pub gain_elem_name: String,
    pub offset_min: f32,
    pub offset_max: f32,
    pub has_offset: bool,
    pub offset_prop_name: String,
    pub offset_elem_name: String,
    pub has_frame: bool,
    pub has_binning: bool,
    pub blob_prop_name: String,
    pub temp_c: Option<f32>,
    pub has_blob: bool,
}

impl IndiCameraRecord {
    fn new(device: String) -> Self {
        Self {
            device,
            driver_name: None,
            max_w: 1920,
            max_h: 1080,
            pixel_size_um: 3.76,
            bit_depth: 16,
            is_color: true,
            native_bayer: BayerPattern::Rggb,
            exp_min_s: 0.0001,
            exp_max_s: 600.0,
            gain_min: 0.0,
            gain_max: 450.0,
            has_gain: false,
            gain_prop_name: "CCD_GAIN".into(),
            gain_elem_name: "GAIN".into(),
            offset_min: 0.0,
            offset_max: 255.0,
            has_offset: false,
            offset_prop_name: "CCD_OFFSET".into(),
            offset_elem_name: "OFFSET".into(),
            has_frame: false,
            has_binning: false,
            blob_prop_name: "CCD1".into(),
            temp_c: None,
            has_blob: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct IndiState {
    pub host: String,
    pub port: u16,
    pub connected: bool,
    pub status_msg: String,
    pub discovered_devices: Vec<String>,
    pub cameras: HashMap<String, IndiCameraRecord>,
    pub active_camera_device: Option<String>,
    pub last_blob_frames: u64,
    // Mount state (real INDI when connected; local sim fallback for [SIM] testing)
    pub mount_name: String,
    pub mount_live: bool,
    pub ra_hours: f64,
    pub dec_deg: f64,
    pub tracking: bool,
    pub mount_parked: bool,
    /// Slew rate index: 0=Guide, 1=Center, 2=Find, 3=Max
    pub slew_rate: u8,
    /// Active press-and-hold motion: -1=South/East, 0=Idle, +1=North/West
    pub mount_motion_ns: i8,
    pub mount_motion_we: i8,
    pub total_guide_pulses: u64,
    // Focuser state
    pub focuser_name: String,
    pub focuser_live: bool,
    pub focuser_pos: i32,
    pub focuser_step: i32,
    pub focuser_backlash: i32,
    pub focuser_last_dir: i8,
    pub focuser_max_pos: i32,
    // Filter wheel state
    pub wheel_name: String,
    pub wheel_live: bool,
    pub filter_slot: usize,
    pub filter_names: Vec<String>,
}

impl Default for IndiState {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 7624,
            connected: false,
            status_msg: "Disconnected — run indiserver (e.g. indi_svbony_ccd / indi_canon_ccd) and click Connect".into(),
            discovered_devices: Vec::new(),
            cameras: HashMap::new(),
            active_camera_device: None,
            last_blob_frames: 0,
            mount_name: "Sim EQ Mount (Offline)".into(),
            mount_live: false,
            ra_hours: 5.588,
            dec_deg: 22.014,
            tracking: true,
            mount_parked: false,
            slew_rate: 1,
            mount_motion_ns: 0,
            mount_motion_we: 0,
            total_guide_pulses: 0,
            focuser_name: "Sim Focuser (Offline)".into(),
            focuser_live: false,
            focuser_pos: 25000,
            focuser_step: 50,
            focuser_backlash: 0,
            focuser_last_dir: 0,
            focuser_max_pos: 100_000,
            wheel_name: "Sim Filter Wheel (Offline)".into(),
            wheel_live: false,
            filter_slot: 0,
            filter_names: vec![
                "L".into(),
                "R".into(),
                "G".into(),
                "B".into(),
                "IR685".into(),
                "CH4".into(),
                "UV".into(),
            ],
        }
    }
}

pub struct IndiClient {
    pub state: Arc<Mutex<IndiState>>,
    tx_stream: Arc<Mutex<Option<TcpStream>>>,
    latest_blob_frame: Arc<Mutex<Option<RawFrame>>>,
}

impl IndiClient {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(IndiState::default())),
            tx_stream: Arc::new(Mutex::new(None)),
            latest_blob_frame: Arc::new(Mutex::new(None)),
        }
    }

    pub fn connect(&self, host: String, port: u16) {
        self.disconnect();
        {
            let mut st = self.state.lock().unwrap();
            st.host = host.clone();
            st.port = port;
            st.status_msg = format!("Connecting to INDI server {}:{}...", host, port);
        }

        let state_arc = Arc::clone(&self.state);
        let tx_arc = Arc::clone(&self.tx_stream);
        let blob_arc = Arc::clone(&self.latest_blob_frame);

        thread::Builder::new()
            .name("astrocap-indi-rx".into())
            .spawn(move || {
                let addr_str = format!("{}:{}", host, port);
                let sock = addr_str
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut it| it.next())
                    .ok_or_else(|| format!("Invalid INDI address {}", addr_str))
                    .and_then(|sa| {
                        TcpStream::connect_timeout(&sa, Duration::from_secs(2))
                            .map_err(|e| format!("INDI server {}:{} unreachable ({})", host, port, e))
                    });

                match sock {
                    Ok(mut stream) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                        let _ = stream.write_all(b"<getProperties version='1.7'/>\n");
                        let _ = stream.flush();
                        let mut rx_stream = match stream.try_clone() {
                            Ok(s) => s,
                            Err(_) => return,
                        };
                        *tx_arc.lock().unwrap() = Some(stream);
                        {
                            let mut st = state_arc.lock().unwrap();
                            st.connected = true;
                            st.status_msg = format!("Connected to INDI {}:{}", host, port);
                            st.discovered_devices.clear();
                            st.cameras.clear();
                            st.mount_live = false;
                            st.focuser_live = false;
                            st.wheel_live = false;
                        }

                        // Streaming XML reader that handles multi-line vectors & large base64 BLOBs
                        let mut xml_buf = String::with_capacity(64 * 1024);
                        let mut raw_chunk = [0u8; 16384];
                        let mut parser = IndiXmlParser::default();

                        loop {
                            match rx_stream.read(&mut raw_chunk) {
                                Ok(0) => break,
                                Ok(n) => {
                                    let s = String::from_utf8_lossy(&raw_chunk[..n]);
                                    xml_buf.push_str(&s);
                                    parser.feed(&mut xml_buf, &state_arc, &blob_arc);
                                }
                                Err(ref e)
                                    if e.kind() == std::io::ErrorKind::WouldBlock
                                        || e.kind() == std::io::ErrorKind::TimedOut =>
                                {
                                    if !state_arc.lock().unwrap().connected {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }

                        *tx_arc.lock().unwrap() = None;
                        let mut st = state_arc.lock().unwrap();
                        if st.connected {
                            st.connected = false;
                            st.status_msg = format!("Disconnected from INDI {}:{}", host, port);
                        }
                    }
                    Err(msg) => {
                        let mut st = state_arc.lock().unwrap();
                        st.connected = false;
                        st.status_msg = msg;
                    }
                }
            })
            .ok();
    }

    pub fn disconnect(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.connected = false;
            st.cameras.clear();
            st.discovered_devices.clear();
            st.mount_live = false;
            st.focuser_live = false;
            st.wheel_live = false;
            st.status_msg = "Disconnected — run indiserver (e.g. indi_svbony_ccd / indi_canon_ccd) and click Connect".into();
        }
        if let Ok(mut tx) = self.tx_stream.lock() {
            *tx = None;
        }
    }

    pub fn request_properties(&self) {
        self.send_xml("<getProperties version='1.7'/>\n");
    }

    fn send_xml(&self, xml: &str) {
        if let Ok(mut guard) = self.tx_stream.lock() {
            if let Some(ref mut stream) = *guard {
                let _ = stream.write_all(xml.as_bytes());
                let _ = stream.flush();
            }
        }
    }

    /// Enable BLOB transfer for any INDI camera device (dynamically using its negotiated BLOB property).
    pub fn enable_camera_stream(&self, device: &str) {
        let blob_prop = {
            let mut st = self.state.lock().unwrap();
            st.active_camera_device = Some(device.to_string());
            st.cameras
                .get(device)
                .map(|r| r.blob_prop_name.clone())
                .unwrap_or_else(|| "CCD1".into())
        };
        let xml = format!(
            "<newSwitchVector device='{}' name='CONNECTION'><oneSwitch name='CONNECT'>On</oneSwitch></newSwitchVector>\n\
             <enableBLOB device='{}' name='{}'>Also</enableBLOB>\n\
             <enableBLOB device='{}'>Also</enableBLOB>\n",
            device, device, blob_prop, device
        );
        self.send_xml(&xml);
    }

    /// Send dynamically negotiated exposure/gain/offset/ROI/binning controls and trigger an INDI exposure.
    pub fn apply_camera_controls_and_expose(&self, device: &str, c: &CameraControls) {
        let rec_opt = self.state.lock().ok().and_then(|st| st.cameras.get(device).cloned());
        if let Some(rec) = rec_opt {
            if rec.has_gain {
                let g = c.gain.clamp(rec.gain_min, rec.gain_max.max(rec.gain_min));
                let xml = format!(
                    "<newNumberVector device='{}' name='{}'>\
                     <oneNumber name='{}'>{:.2}</oneNumber>\
                     </newNumberVector>\n",
                    device, rec.gain_prop_name, rec.gain_elem_name, g
                );
                self.send_xml(&xml);
            }
            if rec.has_offset {
                let off = c.offset.clamp(rec.offset_min, rec.offset_max.max(rec.offset_min));
                let xml = format!(
                    "<newNumberVector device='{}' name='{}'>\
                     <oneNumber name='{}'>{:.2}</oneNumber>\
                     </newNumberVector>\n",
                    device, rec.offset_prop_name, rec.offset_elem_name, off
                );
                self.send_xml(&xml);
            }
            if rec.has_binning {
                let b = c.binning.clamp(1, 4);
                let xml = format!(
                    "<newNumberVector device='{}' name='CCD_BINNING'>\
                     <oneNumber name='HOR_BIN'>{}</oneNumber>\
                     <oneNumber name='VER_BIN'>{}</oneNumber>\
                     </newNumberVector>\n",
                    device, b, b
                );
                self.send_xml(&xml);
            }
            if rec.has_frame {
                let roi = c.roi.clamped(rec.max_w, rec.max_h);
                let xml = format!(
                    "<newNumberVector device='{}' name='CCD_FRAME'>\
                     <oneNumber name='X'>{}</oneNumber>\
                     <oneNumber name='Y'>{}</oneNumber>\
                     <oneNumber name='WIDTH'>{}</oneNumber>\
                     <oneNumber name='HEIGHT'>{}</oneNumber>\
                     </newNumberVector>\n",
                    device, roi.x, roi.y, roi.width, roi.height
                );
                self.send_xml(&xml);
            }
            let exp_s = (c.exposure_us / 1_000_000.0).clamp(rec.exp_min_s.max(0.0001), rec.exp_max_s.max(0.1));
            let xml = format!(
                "<newNumberVector device='{}' name='CCD_EXPOSURE'>\
                 <oneNumber name='CCD_EXPOSURE_VALUE'>{:.6}</oneNumber>\
                 </newNumberVector>\n",
                device, exp_s
            );
            self.send_xml(&xml);
        } else {
            let exp_s = (c.exposure_us / 1_000_000.0).clamp(0.0001, 600.0);
            let xml = format!(
                "<newNumberVector device='{}' name='CCD_EXPOSURE'>\
                 <oneNumber name='CCD_EXPOSURE_VALUE'>{:.6}</oneNumber>\
                 </newNumberVector>\n",
                device, exp_s
            );
            self.send_xml(&xml);
        }
    }

    pub fn take_latest_blob_frame(&self) -> Option<RawFrame> {
        self.latest_blob_frame.lock().ok().and_then(|mut g| g.take())
    }

    /// Move INDI focuser to an absolute step position, applying Backlash Compensation
    /// whenever reversing travel direction (overshoots and approaches from final direction).
    pub fn move_focuser_to(&self, target_pos: i32) {
        let (live, dev, overshoot, final_pos) = {
            let mut st = self.state.lock().unwrap();
            let clamped = target_pos.clamp(0, st.focuser_max_pos.max(1000));
            let delta = clamped - st.focuser_pos;
            let new_dir: i8 = if delta > 0 { 1 } else if delta < 0 { -1 } else { 0 };
            let mut ov: Option<i32> = None;
            if new_dir != 0 && st.focuser_last_dir != 0 && new_dir != st.focuser_last_dir && st.focuser_backlash > 0 {
                // Reverse direction detected: overshoot by backlash steps, then settle onto target
                let bl = st.focuser_backlash.clamp(0, 5000);
                ov = Some((clamped + new_dir as i32 * bl).clamp(0, st.focuser_max_pos.max(1000)));
            }
            if new_dir != 0 {
                st.focuser_last_dir = new_dir;
            }
            st.focuser_pos = clamped;
            (st.connected && st.focuser_live, st.focuser_name.clone(), ov, clamped)
        };
        if live {
            if let Some(ov_pos) = overshoot {
                let xml_ov = format!(
                    "<newNumberVector device='{}' name='ABS_FOCUS_POSITION'>\
                     <oneNumber name='FOCUS_ABSOLUTE_POSITION'>{}</oneNumber>\
                     </newNumberVector>\n",
                    dev, ov_pos
                );
                self.send_xml(&xml_ov);
            }
            let xml = format!(
                "<newNumberVector device='{}' name='ABS_FOCUS_POSITION'>\
                 <oneNumber name='FOCUS_ABSOLUTE_POSITION'>{}</oneNumber>\
                 </newNumberVector>\n",
                dev, final_pos
            );
            self.send_xml(&xml);
        }
    }

    pub fn step_focuser(&self, delta: i32) {
        let cur = self.state.lock().unwrap().focuser_pos;
        self.move_focuser_to(cur + delta);
    }

    /// Immediately halt focuser travel (`FOCUS_ABORT_MOTION`).
    pub fn stop_focuser(&self) {
        let (live, dev) = {
            let st = self.state.lock().unwrap();
            (st.connected && st.focuser_live, st.focuser_name.clone())
        };
        if live {
            let xml = format!(
                "<newSwitchVector device='{}' name='FOCUS_ABORT_MOTION'>\
                 <oneSwitch name='ABORT'>On</oneSwitch>\
                 </newSwitchVector>\n",
                dev
            );
            self.send_xml(&xml);
        }
    }

    /// Set INDI mount slew rate: 0=Guide, 1=Center, 2=Find, 3=Max (`TELESCOPE_SLEW_RATE`).
    pub fn set_slew_rate(&self, rate: u8) {
        let clamped = rate.min(3);
        let (live, dev) = {
            let mut st = self.state.lock().unwrap();
            st.slew_rate = clamped;
            (st.connected && st.mount_live, st.mount_name.clone())
        };
        if live {
            let sw = match clamped {
                0 => "SLEW_GUIDE",
                1 => "SLEW_CENTERING",
                2 => "SLEW_FIND",
                _ => "SLEW_MAX",
            };
            let xml = format!(
                "<newSwitchVector device='{}' name='TELESCOPE_SLEW_RATE'>\
                 <oneSwitch name='{}'>On</oneSwitch>\
                 </newSwitchVector>\n",
                dev, sw
            );
            self.send_xml(&xml);
        }
    }

    /// Press-and-hold directional slewing (`TELESCOPE_MOTION_NS` / `TELESCOPE_MOTION_WE`).
    /// `ns`: +1=North, -1=South, 0=Off. `we`: +1=West, -1=East, 0=Off.
    pub fn set_mount_motion(&self, ns: i8, we: i8) {
        let (live, dev, prev_ns, prev_we, rate) = {
            let mut st = self.state.lock().unwrap();
            let p_ns = st.mount_motion_ns;
            let p_we = st.mount_motion_we;
            st.mount_motion_ns = ns;
            st.mount_motion_we = we;
            if ns != 0 || we != 0 {
                st.mount_parked = false;
            }
            (st.connected && st.mount_live, st.mount_name.clone(), p_ns, p_we, st.slew_rate)
        };

        if live {
            if ns != prev_ns {
                let n_st = if ns > 0 { "On" } else { "Off" };
                let s_st = if ns < 0 { "On" } else { "Off" };
                let xml = format!(
                    "<newSwitchVector device='{}' name='TELESCOPE_MOTION_NS'>\
                     <oneSwitch name='MOTION_NORTH'>{}</oneSwitch>\
                     <oneSwitch name='MOTION_SOUTH'>{}</oneSwitch>\
                     </newSwitchVector>\n",
                    dev, n_st, s_st
                );
                self.send_xml(&xml);
            }
            if we != prev_we {
                let w_st = if we > 0 { "On" } else { "Off" };
                let e_st = if we < 0 { "On" } else { "Off" };
                let xml = format!(
                    "<newSwitchVector device='{}' name='TELESCOPE_MOTION_WE'>\
                     <oneSwitch name='MOTION_WEST'>{}</oneSwitch>\
                     <oneSwitch name='MOTION_EAST'>{}</oneSwitch>\
                     </newSwitchVector>\n",
                    dev, w_st, e_st
                );
                self.send_xml(&xml);
            }
        } else if ns != 0 || we != 0 {
            // Smooth offline coordinate simulation while button is held
            let mult = match rate {
                0 => 0.15,
                1 => 0.6,
                2 => 2.5,
                _ => 10.0,
            };
            let mut st = self.state.lock().unwrap();
            st.ra_hours = (st.ra_hours + (we as f64 * 4.0 * mult) / 54000.0).rem_euclid(24.0);
            st.dec_deg = (st.dec_deg + (ns as f64 * 4.0 * mult) / 3600.0).clamp(-90.0, 90.0);
        }
    }

    /// Immediately halt all mount slewing (`TELESCOPE_ABORT_MOTION` + clear NS/WE switches).
    pub fn stop_mount(&self) {
        let (live, dev) = {
            let mut st = self.state.lock().unwrap();
            st.mount_motion_ns = 0;
            st.mount_motion_we = 0;
            (st.connected && st.mount_live, st.mount_name.clone())
        };
        if live {
            let xml = format!(
                "<newSwitchVector device='{}' name='TELESCOPE_ABORT_MOTION'>\
                 <oneSwitch name='ABORT'>On</oneSwitch>\
                 </newSwitchVector>\n\
                 <newSwitchVector device='{}' name='TELESCOPE_MOTION_NS'>\
                 <oneSwitch name='MOTION_NORTH'>Off</oneSwitch>\
                 <oneSwitch name='MOTION_SOUTH'>Off</oneSwitch>\
                 </newSwitchVector>\n\
                 <newSwitchVector device='{}' name='TELESCOPE_MOTION_WE'>\
                 <oneSwitch name='MOTION_WEST'>Off</oneSwitch>\
                 <oneSwitch name='MOTION_EAST'>Off</oneSwitch>\
                 </newSwitchVector>\n",
                dev, dev, dev
            );
            self.send_xml(&xml);
        }
    }

    /// Sync mount coordinates to current RA/Dec (`ON_COORD_SET=SYNC` + `EQUATORIAL_EOD_COORD`).
    pub fn sync_mount(&self) {
        let (live, dev, ra, dec) = {
            let st = self.state.lock().unwrap();
            (st.connected && st.mount_live, st.mount_name.clone(), st.ra_hours, st.dec_deg)
        };
        if live {
            let xml = format!(
                "<newSwitchVector device='{}' name='ON_COORD_SET'>\
                 <oneSwitch name='SYNC'>On</oneSwitch>\
                 </newSwitchVector>\n\
                 <newNumberVector device='{}' name='EQUATORIAL_EOD_COORD'>\
                 <oneNumber name='RA'>{:.6}</oneNumber>\
                 <oneNumber name='DEC'>{:.6}</oneNumber>\
                 </newNumberVector>\n",
                dev, dev, ra, dec
            );
            self.send_xml(&xml);
        }
    }

    /// Toggle mount Park / Unpark (`TELESCOPE_PARK`).
    pub fn toggle_park_mount(&self) {
        let (live, dev, now_parked) = {
            let mut st = self.state.lock().unwrap();
            st.mount_parked = !st.mount_parked;
            if st.mount_parked {
                st.mount_motion_ns = 0;
                st.mount_motion_we = 0;
                st.tracking = false;
            }
            (st.connected && st.mount_live, st.mount_name.clone(), st.mount_parked)
        };
        if live {
            let sw = if now_parked { "PARK" } else { "UNPARK" };
            let xml = format!(
                "<newSwitchVector device='{}' name='TELESCOPE_PARK'>\
                 <oneSwitch name='{}'>On</oneSwitch>\
                 </newSwitchVector>\n",
                dev, sw
            );
            self.send_xml(&xml);
        }
    }

    /// Send INDI timed pulse-guide corrections (`TELESCOPE_TIMED_GUIDE_WE` / `TELESCOPE_TIMED_GUIDE_NS`).
    /// Positive `ra_ms` -> West (`TIMED_GUIDE_W`), negative -> East (`TIMED_GUIDE_E`).
    /// Positive `dec_ms` -> North (`TIMED_GUIDE_N`), negative -> South (`TIMED_GUIDE_S`).
    pub fn send_pulse_guide(&self, ra_ms: i32, dec_ms: i32) {
        if ra_ms == 0 && dec_ms == 0 {
            return;
        }
        let (live, dev) = {
            let mut st = self.state.lock().unwrap();
            st.total_guide_pulses += 1;
            if !st.connected || !st.mount_live {
                // Gently reflect pulse correction on local sim RA/Dec
                st.ra_hours = (st.ra_hours + (ra_ms as f64 * 0.002) / 54000.0).rem_euclid(24.0);
                st.dec_deg = (st.dec_deg + (dec_ms as f64 * 0.002) / 3600.0).clamp(-90.0, 90.0);
            }
            (st.connected && st.mount_live, st.mount_name.clone())
        };
        if live {
            if ra_ms != 0 {
                let (w_ms, e_ms) = if ra_ms > 0 { (ra_ms, 0) } else { (0, -ra_ms) };
                let xml = format!(
                    "<newNumberVector device='{}' name='TELESCOPE_TIMED_GUIDE_WE'>\
                     <oneNumber name='TIMED_GUIDE_W'>{}</oneNumber>\
                     <oneNumber name='TIMED_GUIDE_E'>{}</oneNumber>\
                     </newNumberVector>\n",
                    dev, w_ms, e_ms
                );
                self.send_xml(&xml);
            }
            if dec_ms != 0 {
                let (n_ms, s_ms) = if dec_ms > 0 { (dec_ms, 0) } else { (0, -dec_ms) };
                let xml = format!(
                    "<newNumberVector device='{}' name='TELESCOPE_TIMED_GUIDE_NS'>\
                     <oneNumber name='TIMED_GUIDE_N'>{}</oneNumber>\
                     <oneNumber name='TIMED_GUIDE_S'>{}</oneNumber>\
                     </newNumberVector>\n",
                    dev, n_ms, s_ms
                );
                self.send_xml(&xml);
            }
        }
    }

    pub fn nudge_mount(&self, d_ra_arcsec: f64, d_dec_arcsec: f64) {
        let (live, dev, ra, dec) = {
            let mut st = self.state.lock().unwrap();
            let mult = match st.slew_rate {
                1 => 0.25,
                2 => 1.0,
                3 => 4.0,
                _ => 16.0,
            };
            st.ra_hours = (st.ra_hours + (d_ra_arcsec * mult) / 54000.0).rem_euclid(24.0);
            st.dec_deg = (st.dec_deg + (d_dec_arcsec * mult) / 3600.0).clamp(-90.0, 90.0);
            (st.connected && st.mount_live, st.mount_name.clone(), st.ra_hours, st.dec_deg)
        };
        if live {
            let xml = format!(
                "<newNumberVector device='{}' name='EQUATORIAL_EOD_COORD'>\
                 <oneNumber name='RA'>{:.6}</oneNumber>\
                 <oneNumber name='DEC'>{:.6}</oneNumber>\
                 </newNumberVector>\n",
                dev, ra, dec
            );
            self.send_xml(&xml);
        }
    }

    pub fn set_filter_slot(&self, slot: usize) {
        let (live, dev) = {
            let mut st = self.state.lock().unwrap();
            if slot < st.filter_names.len() {
                st.filter_slot = slot;
            }
            (st.connected && st.wheel_live, st.wheel_name.clone())
        };
        if live {
            let xml = format!(
                "<newNumberVector device='{}' name='FILTER_SLOT'>\
                 <oneNumber name='FILTER_SLOT_VALUE'>{}</oneNumber>\
                 </newNumberVector>\n",
                dev,
                slot + 1
            );
            self.send_xml(&xml);
        }
    }

    /// Rename a filter wheel slot locally and push `FILTER_NAME` to the connected INDI driver.
    pub fn rename_filter_slot(&self, slot: usize, new_name: String) {
        let clean = new_name.trim().to_string();
        if clean.is_empty() {
            return;
        }
        let (live, dev, all_names) = {
            let mut st = self.state.lock().unwrap();
            if slot < st.filter_names.len() {
                st.filter_names[slot] = clean;
            }
            (st.connected && st.wheel_live, st.wheel_name.clone(), st.filter_names.clone())
        };
        if live {
            let mut body = String::new();
            for (i, nm) in all_names.iter().enumerate() {
                body.push_str(&format!(
                    "<oneText name='FILTER_SLOT_NAME_{}'>{}</oneText>",
                    i + 1,
                    nm
                ));
            }
            let xml = format!(
                "<newTextVector device='{}' name='FILTER_NAME'>{}</newTextVector>\n",
                dev, body
            );
            self.send_xml(&xml);
        }
    }

    pub fn active_filter_name(&self) -> String {
        let st = self.state.lock().unwrap();
        st.filter_names
            .get(st.filter_slot)
            .cloned()
            .unwrap_or_default()
    }

    pub fn discovered_cameras(&self) -> Vec<CameraInfo> {
        let st = self.state.lock().unwrap();
        if !st.connected {
            return Vec::new();
        }
        let mut out = Vec::new();
        for rec in st.cameras.values() {
            let mut caps = HardwareCapabilities::default();
            caps.exposure_ms = ControlRange::range(
                (rec.exp_min_s * 1000.0) as f32,
                (rec.exp_max_s * 1000.0) as f32,
                1.0,
                100.0,
            );
            if rec.has_gain {
                caps.gain = ControlRange::range(rec.gain_min, rec.gain_max, 1.0, rec.gain_min);
            }
            if rec.has_offset {
                caps.brightness = ControlRange::range(rec.offset_min, rec.offset_max, 1.0, rec.offset_min);
            }
            let drv_part = rec
                .driver_name
                .as_deref()
                .map(|d| format!(" [{}]", d))
                .unwrap_or_default();
            out.push(CameraInfo {
                id: format!("indi:{}", rec.device),
                name: rec.device.clone(),
                sensor_info: format!(
                    "INDI {}:{}{} • {}x{} • {:.2}µm • {}-bit",
                    st.host, st.port, drv_part, rec.max_w, rec.max_h, rec.pixel_size_um, rec.bit_depth
                ),
                max_width: rec.max_w,
                max_height: rec.max_h,
                pixel_size_um: rec.pixel_size_um,
                is_color: rec.is_color,
                native_bayer: rec.native_bayer,
                max_bit_depth: rec.bit_depth,
                connection: ConnectionType::Indi,
                device_path: Some(rec.device.clone()),
                capabilities: caps,
                sensor_name: None,
                recommended_gain: None,
                recommended_offset: None,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    pub fn simulator_defocus_offset(&self) -> f32 {
        let pos = self.state.lock().map(|s| s.focuser_pos).unwrap_or(25000);
        (pos - 25000) as f32 / 120.0
    }
}

/// Streaming INDI XML protocol parser handling `<defNumberVector>`, `<setNumberVector>`,
/// `<defBLOBVector>`, `<setBLOBVector>`, `<oneNumber>`, and `<oneBLOB>`.
#[derive(Default)]
struct IndiXmlParser {
    cur_vec_tag: String,
    cur_device: String,
    cur_prop: String,
    device_drivers: HashMap<String, String>,
    seq: u64,
}

impl IndiXmlParser {
    fn feed(
        &mut self,
        buf: &mut String,
        state: &Arc<Mutex<IndiState>>,
        blob_out: &Arc<Mutex<Option<RawFrame>>>,
    ) {
        loop {
            let Some(lt) = buf.find('<') else {
                buf.clear();
                return;
            };
            if lt > 0 {
                buf.drain(..lt);
            }
            let Some(gt) = buf.find('>') else {
                return;
            };

            let tag = buf[1..gt].to_string();

            // Check if this is an opening `<oneNumber>`, `<oneText>`, or `<oneBLOB>` needing its closing tag
            if tag.starts_with("oneNumber") && !tag.ends_with('/') {
                let Some(close_pos) = buf[gt + 1..].find("</oneNumber>") else {
                    return; // wait for more TCP bytes
                };
                let body = buf[gt + 1..gt + 1 + close_pos].trim().to_string();
                let consume = gt + 1 + close_pos + "</oneNumber>".len();
                buf.drain(..consume);
                self.handle_one_number(&tag, &body, state);
                continue;
            }
            if tag.starts_with("oneText") && !tag.ends_with('/') {
                let Some(close_pos) = buf[gt + 1..].find("</oneText>") else {
                    return; // wait for more TCP bytes
                };
                let body = buf[gt + 1..gt + 1 + close_pos].trim().to_string();
                let consume = gt + 1 + close_pos + "</oneText>".len();
                buf.drain(..consume);
                self.handle_one_text(&tag, &body, state);
                continue;
            }
            if tag.starts_with("oneBLOB") && !tag.ends_with('/') {
                let Some(close_pos) = buf[gt + 1..].find("</oneBLOB>") else {
                    return; // wait for complete base64 BLOB payload
                };
                let body = buf[gt + 1..gt + 1 + close_pos].to_string();
                let consume = gt + 1 + close_pos + "</oneBLOB>".len();
                buf.drain(..consume);
                self.handle_one_blob(&tag, &body, state, blob_out);
                continue;
            }

            // Consume single tag
            buf.drain(..gt + 1);
            let trimmed = tag.trim();
            if trimmed.starts_with('/') {
                if trimmed.contains("Vector") {
                    self.cur_vec_tag.clear();
                    self.cur_device.clear();
                    self.cur_prop.clear();
                }
                continue;
            }

            if let (Some(dev), Some(name)) = (extract_attr(trimmed, "device"), extract_attr(trimmed, "name")) {
                if trimmed.starts_with("def") || trimmed.starts_with("set") {
                    self.cur_vec_tag = trimmed.split_whitespace().next().unwrap_or("").to_string();
                    self.cur_device = dev.to_string();
                    self.cur_prop = name.to_string();
                    self.register_device_property(dev, name, trimmed, state);
                }
            }
        }
    }

    fn register_device_property(&self, dev: &str, prop: &str, tag: &str, state: &Arc<Mutex<IndiState>>) {
        let mut st = state.lock().unwrap();
        if !st.discovered_devices.iter().any(|d| d == dev) {
            st.discovered_devices.push(dev.to_string());
        }
        // Universal INDI camera auto-discovery based strictly on standard INDI CCD properties
        // (works for ZWO, QHY, Svbony, Player One, Touptek, Canon, Nikon, Sony, GPhoto, V4L2-INDI, etc.)
        if matches!(
            prop,
            "CCD_EXPOSURE"
                | "CCD_INFO"
                | "CCD_FRAME"
                | "CCD_BINNING"
                | "CCD_CFA"
                | "CCD_GAIN"
                | "CCD_OFFSET"
                | "CCD_ISO"
                | "CCD1"
        ) || tag.starts_with("defBLOBVector")
        {
            let rec = st
                .cameras
                .entry(dev.to_string())
                .or_insert_with(|| IndiCameraRecord::new(dev.to_string()));
            if rec.driver_name.is_none() {
                if let Some(drv) = self.device_drivers.get(dev) {
                    rec.driver_name = Some(drv.clone());
                }
            }
            if prop == "CCD_FRAME" {
                rec.has_frame = true;
            }
            if prop == "CCD_BINNING" {
                rec.has_binning = true;
            }
            if prop == "CCD1" || tag.starts_with("defBLOBVector") {
                rec.has_blob = true;
                rec.blob_prop_name = prop.to_string();
            }
        } else if matches!(
            prop,
            "ABS_FOCUS_POSITION" | "REL_FOCUS_POSITION" | "FOCUS_MOTION" | "FOCUS_ABORT_MOTION"
        ) {
            st.focuser_name = dev.to_string();
            st.focuser_live = true;
        } else if matches!(
            prop,
            "EQUATORIAL_EOD_COORD"
                | "TELESCOPE_MOTION_NS"
                | "TELESCOPE_MOTION_WE"
                | "TELESCOPE_TIMED_GUIDE_NS"
                | "TELESCOPE_TIMED_GUIDE_WE"
                | "TELESCOPE_PARK"
        ) {
            st.mount_name = dev.to_string();
            st.mount_live = true;
        } else if prop == "FILTER_SLOT" || prop == "FILTER_NAME" {
            st.wheel_name = dev.to_string();
            st.wheel_live = true;
        }
    }

    fn handle_one_text(&mut self, tag: &str, body: &str, state: &Arc<Mutex<IndiState>>) {
        let Some(elem) = extract_attr(tag, "name") else { return };
        let val = body.trim();
        if val.is_empty() {
            return;
        }
        let mut st = state.lock().unwrap();
        if self.cur_prop == "CCD_CFA" && elem == "CFA_TYPE" {
            let rec = st
                .cameras
                .entry(self.cur_device.clone())
                .or_insert_with(|| IndiCameraRecord::new(self.cur_device.clone()));
            let up = val.to_ascii_uppercase();
            if up.contains("RGGB") {
                rec.is_color = true;
                rec.native_bayer = BayerPattern::Rggb;
            } else if up.contains("BGGR") {
                rec.is_color = true;
                rec.native_bayer = BayerPattern::Bggr;
            } else if up.contains("GRBG") {
                rec.is_color = true;
                rec.native_bayer = BayerPattern::Grbg;
            } else if up.contains("GBRG") {
                rec.is_color = true;
                rec.native_bayer = BayerPattern::Gbrg;
            } else if up.contains("MONO") || up == "NONE" {
                rec.is_color = false;
                rec.native_bayer = BayerPattern::Off;
            }
        } else if self.cur_prop == "FILTER_NAME" {
            if let Some(num_str) = elem.strip_prefix("FILTER_SLOT_NAME_") {
                if let Ok(slot_1based) = num_str.parse::<usize>() {
                    if slot_1based >= 1 && slot_1based <= 16 {
                        if st.filter_names.len() < slot_1based {
                            st.filter_names.resize(slot_1based, format!("Slot {}", slot_1based));
                        }
                        st.filter_names[slot_1based - 1] = val.to_string();
                        st.wheel_name = self.cur_device.clone();
                        st.wheel_live = true;
                    }
                }
            }
        } else if self.cur_prop == "DRIVER_INFO" {
            if elem == "DRIVER_INTERFACE" {
                // INDI standard bitmask: 0x01=TELESCOPE, 0x02=CCD, 0x08=FOCUSER, 0x10=FILTER
                if let Ok(mask) = val.parse::<u32>() {
                    if (mask & 0x01) != 0 {
                        st.mount_name = self.cur_device.clone();
                        st.mount_live = true;
                    }
                    if (mask & 0x08) != 0 {
                        st.focuser_name = self.cur_device.clone();
                        st.focuser_live = true;
                    }
                    if (mask & 0x10) != 0 {
                        st.wheel_name = self.cur_device.clone();
                        st.wheel_live = true;
                    }
                    if (mask & 0x02) != 0 {
                        let rec = st
                            .cameras
                            .entry(self.cur_device.clone())
                            .or_insert_with(|| IndiCameraRecord::new(self.cur_device.clone()));
                        if rec.driver_name.is_none() {
                            if let Some(drv) = self.device_drivers.get(&self.cur_device) {
                                rec.driver_name = Some(drv.clone());
                            }
                        }
                    }
                }
            } else if elem == "DRIVER_EXEC" || elem == "DRIVER_NAME" {
                if elem == "DRIVER_EXEC" || !self.device_drivers.contains_key(&self.cur_device) {
                    self.device_drivers.insert(self.cur_device.clone(), val.to_string());
                }
                if let Some(rec) = st.cameras.get_mut(&self.cur_device) {
                    if rec.driver_name.is_none() || elem == "DRIVER_EXEC" {
                        rec.driver_name = Some(val.to_string());
                    }
                }
            }
        }
    }

    fn handle_one_number(&self, tag: &str, body: &str, state: &Arc<Mutex<IndiState>>) {
        let Some(elem) = extract_attr(tag, "name") else { return };
        let val = body.parse::<f64>().ok();
        let min_v = extract_attr(tag, "min").and_then(|s| s.parse::<f64>().ok());
        let max_v = extract_attr(tag, "max").and_then(|s| s.parse::<f64>().ok());

        let mut st = state.lock().unwrap();
        if self.cur_prop == "CCD_INFO" {
            let rec = st
                .cameras
                .entry(self.cur_device.clone())
                .or_insert_with(|| IndiCameraRecord::new(self.cur_device.clone()));
            if let Some(v) = val {
                match elem {
                    "CCD_MAX_X" => rec.max_w = (v as u32).max(64),
                    "CCD_MAX_Y" => rec.max_h = (v as u32).max(64),
                    "CCD_PIXEL_SIZE" => rec.pixel_size_um = v as f32,
                    "CCD_BITSPERPIXEL" => rec.bit_depth = (v as u32).clamp(8, 16),
                    _ => {}
                }
            }
        } else if self.cur_prop == "CCD_EXPOSURE" && elem == "CCD_EXPOSURE_VALUE" {
            let rec = st
                .cameras
                .entry(self.cur_device.clone())
                .or_insert_with(|| IndiCameraRecord::new(self.cur_device.clone()));
            if let Some(mn) = min_v { rec.exp_min_s = mn; }
            if let Some(mx) = max_v { rec.exp_max_s = mx; }
        } else if self.cur_prop == "CCD_GAIN"
            || (self.cur_prop == "CCD_CONTROLS" && elem.eq_ignore_ascii_case("gain"))
            || elem.eq_ignore_ascii_case("CCD_GAIN")
        {
            let rec = st
                .cameras
                .entry(self.cur_device.clone())
                .or_insert_with(|| IndiCameraRecord::new(self.cur_device.clone()));
            rec.has_gain = true;
            rec.gain_prop_name = self.cur_prop.clone();
            rec.gain_elem_name = elem.to_string();
            if let Some(mn) = min_v { rec.gain_min = mn as f32; }
            if let Some(mx) = max_v { rec.gain_max = mx as f32; }
        } else if self.cur_prop == "CCD_OFFSET"
            || (self.cur_prop == "CCD_CONTROLS"
                && (elem.eq_ignore_ascii_case("offset") || elem.eq_ignore_ascii_case("brightness")))
        {
            let rec = st
                .cameras
                .entry(self.cur_device.clone())
                .or_insert_with(|| IndiCameraRecord::new(self.cur_device.clone()));
            rec.has_offset = true;
            rec.offset_prop_name = self.cur_prop.clone();
            rec.offset_elem_name = elem.to_string();
            if let Some(mn) = min_v { rec.offset_min = mn as f32; }
            if let Some(mx) = max_v { rec.offset_max = mx as f32; }
        } else if self.cur_prop == "CCD_TEMPERATURE" && elem == "CCD_TEMPERATURE_VALUE" {
            if let (Some(rec), Some(v)) = (st.cameras.get_mut(&self.cur_device), val) {
                rec.temp_c = Some(v as f32);
            }
        } else if self.cur_prop == "ABS_FOCUS_POSITION" && elem == "FOCUS_ABSOLUTE_POSITION" {
            if let Some(v) = val {
                st.focuser_pos = v.round() as i32;
            }
            if let Some(mx) = max_v {
                st.focuser_max_pos = (mx.round() as i32).max(1000);
            }
        } else if self.cur_prop == "EQUATORIAL_EOD_COORD" {
            if let Some(v) = val {
                if elem == "RA" { st.ra_hours = v; }
                if elem == "DEC" { st.dec_deg = v; }
            }
        } else if self.cur_prop == "FILTER_SLOT" && elem == "FILTER_SLOT_VALUE" {
            if let Some(v) = val {
                st.filter_slot = (v.round() as usize).saturating_sub(1);
            }
        }
    }

    fn handle_one_blob(
        &mut self,
        tag: &str,
        body: &str,
        state: &Arc<Mutex<IndiState>>,
        blob_out: &Arc<Mutex<Option<RawFrame>>>,
    ) {
        let fmt = extract_attr(tag, "format").unwrap_or(".fits").to_lowercase();
        let bytes = decode_base64(body);
        if bytes.is_empty() {
            return;
        }
        let temp_c = state
            .lock()
            .ok()
            .and_then(|st| st.cameras.get(&self.cur_device).and_then(|c| c.temp_c));

        let frame_opt = if fmt.contains("fit") {
            decode_fits_blob(&bytes, temp_c, self.seq + 1)
        } else if fmt.contains("jpg") || fmt.contains("jpeg") {
            decode_jpeg_blob(&bytes, temp_c, self.seq + 1)
        } else {
            None
        };

        if let Some(f) = frame_opt {
            self.seq += 1;
            if let Ok(mut g) = blob_out.lock() {
                *g = Some(f);
            }
            if let Ok(mut st) = state.lock() {
                st.last_blob_frames += 1;
            }
        }
    }
}

fn extract_attr<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let pat = format!("{}={}", key, quote);
        if let Some(pos) = tag.find(&pat) {
            let rest = &tag[pos + pat.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(&rest[..end]);
            }
        }
    }
    None
}

/// Pure-Rust base64 decoder for INDI `<oneBLOB>` payloads.
pub fn decode_base64(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut vals = [0u8; 4];
    let mut n = 0usize;
    for b in input.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                if n == 2 {
                    out.push((vals[0] << 2) | (vals[1] >> 4));
                } else if n == 3 {
                    out.push((vals[0] << 2) | (vals[1] >> 4));
                    out.push((vals[1] << 4) | (vals[2] >> 2));
                }
                break;
            }
            _ => continue,
        };
        vals[n] = v;
        n += 1;
        if n == 4 {
            out.push((vals[0] << 2) | (vals[1] >> 4));
            out.push((vals[1] << 4) | (vals[2] >> 2));
            out.push((vals[2] << 6) | vals[3]);
            n = 0;
        }
    }
    out
}

/// Parse an incoming INDI FITS BLOB into a native `RawFrame` (8/16-bit mono, Bayer RAW, or planar RGB).
pub fn decode_fits_blob(bytes: &[u8], temp_c: Option<f32>, seq: u64) -> Option<RawFrame> {
    if bytes.len() < 2880 || !bytes.starts_with(b"SIMPLE") {
        return None;
    }
    let mut bitpix = 8i32;
    let mut naxis = 2u32;
    let mut w = 0u32;
    let mut h = 0u32;
    let mut planes = 1u32;
    let mut bzero = 0.0f64;
    let mut exptime_s = 0.015f64;
    let mut gain = 0.0f32;
    let mut bayer = BayerPattern::Off;

    let mut hdr_end = 2880usize;
    let mut card_off = 0usize;
    while card_off + 80 <= bytes.len() {
        let card = std::str::from_utf8(&bytes[card_off..card_off + 80]).unwrap_or("");
        card_off += 80;
        if card.starts_with("END ") || card.trim() == "END" {
            hdr_end = ((card_off + 2879) / 2880) * 2880;
            break;
        }
        if let Some((k, rest)) = card.split_once('=') {
            let key = k.trim();
            let val = rest.split('/').next().unwrap_or("").trim().trim_matches('\'').trim();
            match key {
                "BITPIX" => bitpix = val.parse().unwrap_or(8),
                "NAXIS" => naxis = val.parse().unwrap_or(2),
                "NAXIS1" => w = val.parse().unwrap_or(0),
                "NAXIS2" => h = val.parse().unwrap_or(0),
                "NAXIS3" => planes = val.parse().unwrap_or(1),
                "BZERO" => bzero = val.parse().unwrap_or(0.0),
                "EXPTIME" => exptime_s = val.parse().unwrap_or(0.015),
                "GAIN" => gain = val.parse().unwrap_or(0.0),
                "BAYERPAT" => {
                    bayer = match val {
                        "RGGB" => BayerPattern::Rggb,
                        "BGGR" => BayerPattern::Bggr,
                        "GRBG" => BayerPattern::Grbg,
                        "GBRG" => BayerPattern::Gbrg,
                        _ => BayerPattern::Off,
                    };
                }
                _ => {}
            }
        }
    }

    if w == 0 || h == 0 || hdr_end >= bytes.len() {
        return None;
    }
    let payload = &bytes[hdr_end..];
    let npix = (w * h) as usize;

    let (cs, data) = if naxis == 3 && planes == 3 && bitpix == 8 && payload.len() >= npix * 3 {
        // Planar RGB -> interleaved RGB24
        let mut rgb = vec![0u8; npix * 3];
        for i in 0..npix {
            rgb[i * 3] = payload[i];
            rgb[i * 3 + 1] = payload[npix + i];
            rgb[i * 3 + 2] = payload[npix * 2 + i];
        }
        (ColorSpace::Rgb24, rgb)
    } else if bitpix == 16 && payload.len() >= npix * 2 {
        let mut out = vec![0u8; npix * 2];
        let signed_shift = (bzero - 32768.0).abs() < 1.0;
        for i in 0..npix {
            let be = i16::from_be_bytes([payload[i * 2], payload[i * 2 + 1]]);
            let u = if signed_shift {
                (be as u16) ^ 0x8000
            } else {
                be.max(0) as u16
            };
            out[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        let cs = if bayer != BayerPattern::Off { ColorSpace::Raw16 } else { ColorSpace::Mono16 };
        (cs, out)
    } else if payload.len() >= npix {
        let cs = if bayer != BayerPattern::Off { ColorSpace::Raw8 } else { ColorSpace::Mono8 };
        (cs, payload[..npix].to_vec())
    } else {
        return None;
    };

    Some(RawFrame {
        width: w,
        height: h,
        color_space: cs,
        native_bayer: bayer,
        timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
        data,
        exposure_us: exptime_s * 1_000_000.0,
        gain,
        sensor_temp_c: temp_c,
        seq_num: seq,
    })
}

fn decode_jpeg_blob(bytes: &[u8], temp_c: Option<f32>, seq: u64) -> Option<RawFrame> {
    let mut dec = jpeg_decoder::Decoder::new(bytes);
    let pixels = dec.decode().ok()?;
    let info = dec.info()?;
    let w = info.width as u32;
    let h = info.height as u32;
    let rgb = if info.pixel_format == jpeg_decoder::PixelFormat::RGB24 {
        pixels
    } else {
        let mut out = Vec::with_capacity((w * h * 3) as usize);
        for v in pixels {
            out.push(v);
            out.push(v);
            out.push(v);
        }
        out
    };
    Some(RawFrame {
        width: w,
        height: h,
        color_space: ColorSpace::Rgb24,
        native_bayer: BayerPattern::Off,
        timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
        data: rgb,
        exposure_us: 15_000.0,
        gain: 0.0,
        sensor_temp_c: temp_c,
        seq_num: seq,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn encode_base64(data: &[u8]) -> String {
        const TBL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
        for ch in data.chunks(3) {
            let b0 = ch[0];
            let b1 = *ch.get(1).unwrap_or(&0);
            let b2 = *ch.get(2).unwrap_or(&0);
            out.push(TBL[(b0 >> 2) as usize] as char);
            out.push(TBL[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
            out.push(if ch.len() > 1 { TBL[(((b1 & 15) << 2) | (b2 >> 6)) as usize] as char } else { '=' });
            out.push(if ch.len() > 2 { TBL[(b2 & 63) as usize] as char } else { '=' });
        }
        out
    }

    #[test]
    fn test_real_indi_tcp_discovery_and_fits_blob_streaming() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        // Build a minimal valid 64x64 8-bit RGGB FITS BLOB
        let mut fits = Vec::new();
        for card in [
            "SIMPLE  =                    T",
            "BITPIX  =                    8",
            "NAXIS   =                    2",
            "NAXIS1  =                   64",
            "NAXIS2  =                   64",
            "BAYERPAT= 'RGGB    '",
            "EXPTIME =                0.025",
            "END",
        ] {
            let mut c = format!("{:<80}", card);
            c.truncate(80);
            fits.extend_from_slice(c.as_bytes());
        }
        while fits.len() % 2880 != 0 { fits.push(b' '); }
        let pixels = vec![128u8; 64 * 64];
        fits.extend_from_slice(&pixels);
        while fits.len() % 2880 != 0 { fits.push(0); }
        let b64 = encode_base64(&fits);

        let srv = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut rx = [0u8; 512];
            let _ = sock.read(&mut rx);
            let xml = format!(
                "<defNumberVector device='SVBONY CCD SV305' name='CCD_INFO'>\
                 <oneNumber name='CCD_MAX_X'>1920</oneNumber>\
                 <oneNumber name='CCD_MAX_Y'>1080</oneNumber>\
                 <oneNumber name='CCD_PIXEL_SIZE'>2.9</oneNumber>\
                 <oneNumber name='CCD_BITSPERPIXEL'>12</oneNumber>\
                 </defNumberVector>\n\
                 <defNumberVector device='SVBONY CCD SV305' name='CCD_EXPOSURE'>\
                 <oneNumber name='CCD_EXPOSURE_VALUE' min='0.0001' max='300'>0.025</oneNumber>\
                 </defNumberVector>\n\
                 <defNumberVector device='SVBONY CCD SV305' name='CCD_GAIN'>\
                 <oneNumber name='GAIN' min='0' max='300'>60</oneNumber>\
                 </defNumberVector>\n\
                 <setBLOBVector device='SVBONY CCD SV305' name='CCD1'>\
                 <oneBLOB name='CCD1' format='.fits'>{}</oneBLOB>\
                 </setBLOBVector>\n",
                b64
            );
            let _ = sock.write_all(xml.as_bytes());
            let _ = sock.flush();
            thread::sleep(Duration::from_millis(400));
        });

        let client = IndiClient::new();
        client.connect("127.0.0.1".into(), port);

        // Wait up to 1.5s for TCP discovery & BLOB decode
        for _ in 0..30 {
            if !client.discovered_cameras().is_empty() && client.state.lock().unwrap().last_blob_frames > 0 {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }

        let cams = client.discovered_cameras();
        assert_eq!(cams.len(), 1);
        assert_eq!(cams[0].name, "SVBONY CCD SV305");
        assert_eq!(cams[0].max_width, 1920);
        assert_eq!(cams[0].connection, ConnectionType::Indi);

        let frame = client.take_latest_blob_frame().expect("Expected decoded INDI FITS BLOB frame");
        assert_eq!(frame.width, 64);
        assert_eq!(frame.height, 64);
        assert_eq!(frame.color_space, ColorSpace::Raw8);
        assert_eq!(frame.native_bayer, BayerPattern::Rggb);
        assert_eq!(frame.data.len(), 64 * 64);

        client.disconnect();
        let _ = srv.join();
    }

    #[test]
    fn test_universal_indi_driver_discovery_and_property_negotiation() {
        let state = Arc::new(Mutex::new(IndiState { connected: true, ..Default::default() }));
        let blob_out = Arc::new(Mutex::new(None));
        let mut parser = IndiXmlParser::default();

        let mut stream = String::from(
            // ZWO ASI with CCD_CONTROLS Gain/Offset + CCD_CFA BGGR
            "<defTextVector device='ZWO CCD ASI585MC' name='DRIVER_INFO'>\
             <oneText name='DRIVER_EXEC'>indi_asi_ccd</oneText>\
             <oneText name='DRIVER_INTERFACE'>2</oneText>\
             </defTextVector>\n\
             <defNumberVector device='ZWO CCD ASI585MC' name='CCD_CONTROLS'>\
             <oneNumber name='Gain' min='0' max='600'>252</oneNumber>\
             <oneNumber name='Offset' min='0' max='100'>10</oneNumber>\
             </defNumberVector>\n\
             <defTextVector device='ZWO CCD ASI585MC' name='CCD_CFA'>\
             <oneText name='CFA_TYPE'>BGGR</oneText>\
             </defTextVector>\n\
             // Sony / Nikon / Canon DSLR via DRIVER_INTERFACE=2 + CCD_INFO\n\
             <defTextVector device='Sony DSLR ILCE-7M3' name='DRIVER_INFO'>\
             <oneText name='DRIVER_EXEC'>indi_sony_ccd</oneText>\
             <oneText name='DRIVER_INTERFACE'>2</oneText>\
             </defTextVector>\n\
             <defNumberVector device='Sony DSLR ILCE-7M3' name='CCD_INFO'>\
             <oneNumber name='CCD_MAX_X'>6000</oneNumber>\
             <oneNumber name='CCD_MAX_Y'>4000</oneNumber>\
             <oneNumber name='CCD_PIXEL_SIZE'>5.94</oneNumber>\
             </defNumberVector>\n\
             // Player One / QHY / Touptek with CCD_GAIN + CCD_OFFSET + CCD_CFA GRBG\n\
             <defNumberVector device='PlayerOne CCD Uranus-C' name='CCD_GAIN'>\
             <oneNumber name='GAIN' min='0' max='500'>180</oneNumber>\
             </defNumberVector>\n\
             <defNumberVector device='PlayerOne CCD Uranus-C' name='CCD_OFFSET'>\
             <oneNumber name='OFFSET' min='0' max='200'>15</oneNumber>\
             </defNumberVector>\n\
             <defTextVector device='PlayerOne CCD Uranus-C' name='CCD_CFA'>\
             <oneText name='CFA_TYPE'>GRBG</oneText>\
             </defTextVector>\n",
        );

        parser.feed(&mut stream, &state, &blob_out);

        let st = state.lock().unwrap();
        assert_eq!(st.cameras.len(), 3);

        let zwo = st.cameras.get("ZWO CCD ASI585MC").expect("ZWO discovered");
        assert_eq!(zwo.driver_name.as_deref(), Some("indi_asi_ccd"));
        assert!(zwo.has_gain && zwo.gain_prop_name == "CCD_CONTROLS" && zwo.gain_elem_name == "Gain");
        assert!(zwo.has_offset && zwo.offset_prop_name == "CCD_CONTROLS" && zwo.offset_elem_name == "Offset");
        assert_eq!(zwo.native_bayer, BayerPattern::Bggr);

        let sony = st.cameras.get("Sony DSLR ILCE-7M3").expect("Sony DSLR discovered");
        assert_eq!(sony.driver_name.as_deref(), Some("indi_sony_ccd"));
        assert_eq!(sony.max_w, 6000);
        assert!((sony.pixel_size_um - 5.94).abs() < 0.01);

        let poa = st.cameras.get("PlayerOne CCD Uranus-C").expect("PlayerOne discovered");
        assert!(poa.has_gain && poa.has_offset);
        assert_eq!(poa.native_bayer, BayerPattern::Grbg);
    }

    #[test]
    fn test_phase5_indi_mount_slew_and_pulse_guiding_xml() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let captured = Arc::new(Mutex::new(String::new()));
        let cap_srv = Arc::clone(&captured);

        let srv = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
            let mount_def = "<defNumberVector device='EQMod Mount' name='EQUATORIAL_EOD_COORD'>\
                             <oneNumber name='RA'>12.500</oneNumber>\
                             <oneNumber name='DEC'>+15.250</oneNumber>\
                             </defNumberVector>\n";
            let _ = sock.write_all(mount_def.as_bytes());
            let _ = sock.flush();

            let mut buf = [0u8; 4096];
            for _ in 0..15 {
                match sock.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        cap_srv.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
                    }
                    Err(_) => {}
                }
            }
        });

        let client = IndiClient::new();
        client.connect("127.0.0.1".into(), port);

        for _ in 0..30 {
            if client.state.lock().unwrap().mount_live {
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
        assert!(client.state.lock().unwrap().mount_live);
        assert_eq!(client.state.lock().unwrap().mount_name, "EQMod Mount");

        client.set_slew_rate(2); // Find -> SLEW_FIND
        client.set_mount_motion(1, 0); // North On
        client.stop_mount(); // Abort + Off
        client.sync_mount(); // SYNC
        client.toggle_park_mount(); // PARK
        client.send_pulse_guide(180, -95); // West 180ms, South 95ms

        thread::sleep(Duration::from_millis(250));
        client.disconnect();
        let _ = srv.join();

        let wire = captured.lock().unwrap().clone();
        assert!(wire.contains("TELESCOPE_SLEW_RATE") && wire.contains("SLEW_FIND"));
        assert!(wire.contains("TELESCOPE_MOTION_NS") && wire.contains("MOTION_NORTH"));
        assert!(wire.contains("TELESCOPE_ABORT_MOTION"));
        assert!(wire.contains("ON_COORD_SET") && wire.contains("SYNC"));
        assert!(wire.contains("TELESCOPE_PARK") && wire.contains("PARK"));
        assert!(wire.contains("TELESCOPE_TIMED_GUIDE_WE") && wire.contains("<oneNumber name='TIMED_GUIDE_W'>180</oneNumber>"));
        assert!(wire.contains("TELESCOPE_TIMED_GUIDE_NS") && wire.contains("<oneNumber name='TIMED_GUIDE_S'>95</oneNumber>"));
    }
}
