use crate::types::{
    BayerPattern, CameraControls, CameraInfo, ColorSpace, ConnectionType, ControlRange,
    HardwareCapabilities, RawFrame,
};
use chrono::Utc;
use std::ffi::CString;
use std::os::raw::{c_int, c_uint, c_ulong, c_void};
use std::ptr;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

// Linux V4L2 ioctl definitions (x86_64)
const VIDIOC_QUERYCAP: c_ulong = 0x8068_5600;
const VIDIOC_ENUM_FMT: c_ulong = 0xC040_5602;
const VIDIOC_S_FMT: c_ulong = 0xC0D0_5605;
const VIDIOC_REQBUFS: c_ulong = 0xC014_5608;
const VIDIOC_QUERYBUF: c_ulong = 0xC058_5609;
const VIDIOC_QBUF: c_ulong = 0xC058_560F;
const VIDIOC_DQBUF: c_ulong = 0xC058_5611;
const VIDIOC_STREAMON: c_ulong = 0x4004_5612;
const VIDIOC_STREAMOFF: c_ulong = 0x4004_5613;
const VIDIOC_S_PARM: c_ulong = 0xC0CC_5616;
const VIDIOC_G_CTRL: c_ulong = 0xC008_561B;
const VIDIOC_S_CTRL: c_ulong = 0xC008_561C;
const VIDIOC_QUERYCTRL: c_ulong = 0xC044_5624;
const VIDIOC_ENUM_FRAMESIZES: c_ulong = 0xC02C_564A;

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
pub const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
pub const V4L2_CAP_META_CAPTURE: u32 = 0x0080_0000;
pub const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
pub const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;
const V4L2_CTRL_FLAG_DISABLED: u32 = 0x0001;

// Standard V4L2 CIDs (UVC planetary cameras such as Svbony SV105 & webcams)
pub const V4L2_CID_BRIGHTNESS: u32 = 0x0098_0900;
pub const V4L2_CID_CONTRAST: u32 = 0x0098_0901;
pub const V4L2_CID_SATURATION: u32 = 0x0098_0902;
pub const V4L2_CID_AUTO_WHITE_BALANCE: u32 = 0x0098_090C;
pub const V4L2_CID_GAMMA: u32 = 0x0098_0910;
pub const V4L2_CID_GAIN: u32 = 0x0098_0913;
pub const V4L2_CID_WHITE_BALANCE_TEMPERATURE: u32 = 0x0098_091A;
pub const V4L2_CID_SHARPNESS: u32 = 0x0098_091B;
pub const V4L2_CID_EXPOSURE_AUTO: u32 = 0x009A_0901;
pub const V4L2_CID_EXPOSURE_ABSOLUTE: u32 = 0x009A_0902;

/// Minimum USB UVC settle cooldown after closing a V4L2 file descriptor before re-opening.
const V4L2_REOPEN_COOLDOWN: Duration = Duration::from_millis(160);
static LAST_V4L2_CLOSE: Mutex<Option<Instant>> = Mutex::new(None);

fn record_v4l2_close() {
    if let Ok(mut g) = LAST_V4L2_CLOSE.lock() {
        *g = Some(Instant::now());
    }
}

fn wait_v4l2_reopen_cooldown() {
    let wait_dur = LAST_V4L2_CLOSE
        .lock()
        .ok()
        .and_then(|g| *g)
        .and_then(|t| V4L2_REOPEN_COOLDOWN.checked_sub(t.elapsed()));
    if let Some(d) = wait_dur {
        thread::sleep(d);
    }
}

pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

#[repr(C)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct V4l2FmtDesc {
    index: u32,
    type_: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct V4l2FrmSizeEnum {
    index: u32,
    pixel_format: u32,
    type_: u32,
    d0: u32,
    d1: u32,
    d2: u32,
    d3: u32,
    d4: u32,
    d5: u32,
    reserved: [u32; 2],
}

#[repr(C)]
struct V4l2QueryCtrl {
    id: u32,
    type_: u32,
    name: [u8; 32],
    minimum: i32,
    maximum: i32,
    step: i32,
    default_value: i32,
    flags: u32,
    reserved: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
struct V4l2Format {
    type_: u32,
    _pad: u32,
    pix: V4l2PixFormat,
    _raw_tail: [u8; 200 - std::mem::size_of::<V4l2PixFormat>()],
}

#[repr(C)]
struct V4l2Fract {
    numerator: u32,
    denominator: u32,
}

#[repr(C)]
struct V4l2CaptureParm {
    capability: u32,
    capturemode: u32,
    timeperframe: V4l2Fract,
    extendedmode: u32,
    readbuffers: u32,
    reserved: [u32; 4],
}

#[repr(C)]
struct V4l2StreamParm {
    type_: u32,
    capture: V4l2CaptureParm,
    _pad: [u8; 200 - std::mem::size_of::<V4l2CaptureParm>()],
}

#[repr(C)]
struct V4l2RequestBuffers {
    count: u32,
    type_: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
struct V4l2Timeval {
    tv_sec: i64,
    tv_usec: i64,
}

#[repr(C)]
struct V4l2Timecode {
    type_: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

#[repr(C)]
struct V4l2Buffer {
    index: u32,
    type_: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    _pad0: u32,
    timestamp: V4l2Timeval,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    m_offset: u32,
    _m_pad: u32,
    length: u32,
    reserved2: u32,
    request_fd: i32,
    _pad1: u32,
}

#[repr(C)]
struct V4l2Control {
    id: u32,
    value: i32,
}

fn cstr_from_buf(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

pub fn fourcc_to_colorspace(fcc: u32) -> Option<(ColorSpace, BayerPattern)> {
    match fcc {
        x if x == fourcc(b'Y', b'U', b'Y', b'V') => Some((ColorSpace::Yuyv, BayerPattern::Off)),
        x if x == fourcc(b'M', b'J', b'P', b'G') => Some((ColorSpace::Mjpg, BayerPattern::Off)),
        x if x == fourcc(b'R', b'G', b'B', b'3') => Some((ColorSpace::Rgb24, BayerPattern::Off)),
        x if x == fourcc(b'G', b'R', b'E', b'Y') => Some((ColorSpace::Mono8, BayerPattern::Off)),
        x if x == fourcc(b'Y', b'1', b'6', b' ') => Some((ColorSpace::Mono16, BayerPattern::Off)),
        x if x == fourcc(b'R', b'G', b'G', b'B') => Some((ColorSpace::Raw8, BayerPattern::Rggb)),
        x if x == fourcc(b'B', b'A', b'8', b'1') => Some((ColorSpace::Raw8, BayerPattern::Bggr)),
        x if x == fourcc(b'G', b'R', b'B', b'G') => Some((ColorSpace::Raw8, BayerPattern::Grbg)),
        x if x == fourcc(b'G', b'B', b'R', b'G') => Some((ColorSpace::Raw8, BayerPattern::Gbrg)),
        _ => None,
    }
}

pub fn colorspace_to_fourcc(cs: ColorSpace, bayer: BayerPattern) -> u32 {
    match cs {
        ColorSpace::Yuyv => fourcc(b'Y', b'U', b'Y', b'V'),
        ColorSpace::Mjpg => fourcc(b'M', b'J', b'P', b'G'),
        ColorSpace::Rgb24 => fourcc(b'R', b'G', b'B', b'3'),
        ColorSpace::Mono8 => fourcc(b'G', b'R', b'E', b'Y'),
        ColorSpace::Mono16 => fourcc(b'Y', b'1', b'6', b' '),
        ColorSpace::Raw8 | ColorSpace::Raw16 => match bayer {
            BayerPattern::Bggr => fourcc(b'B', b'A', b'8', b'1'),
            BayerPattern::Grbg => fourcc(b'G', b'R', b'B', b'G'),
            BayerPattern::Gbrg => fourcc(b'G', b'B', b'R', b'G'),
            _ => fourcc(b'R', b'G', b'G', b'B'),
        },
    }
}

/// Strictly verify a `/dev/video*` node is a real video capture device (not a metadata-only node).
pub fn is_valid_v4l2_capture_node(capabilities: u32, device_caps: u32) -> bool {
    let caps = if (capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
        device_caps
    } else if device_caps != 0 {
        device_caps
    } else {
        capabilities
    };
    (caps & V4L2_CAP_VIDEO_CAPTURE) != 0
        && (caps & V4L2_CAP_STREAMING) != 0
        && (caps & V4L2_CAP_META_CAPTURE) == 0
}

/// Safe initial V4L2 UVC defaults: YUYV 640x480 for rock-solid USB stability on cameras like SV105C.
/// Higher resolutions or MJPG are only used when explicitly selected by the user.
pub fn default_v4l2_controls_for(cam: &CameraInfo) -> (ColorSpace, (u32, u32)) {
    let cs = if cam.capabilities.supported_formats.contains(&ColorSpace::Yuyv) {
        ColorSpace::Yuyv
    } else {
        cam.capabilities
            .supported_formats
            .first()
            .copied()
            .unwrap_or(ColorSpace::Yuyv)
    };
    let res = cam
        .capabilities
        .supported_resolutions
        .iter()
        .copied()
        .find(|&(w, h)| w == 640 && h == 480)
        .or_else(|| {
            cam.capabilities
                .supported_resolutions
                .iter()
                .copied()
                .rev()
                .find(|&(w, h)| w >= 320 && h >= 240)
        })
        .unwrap_or((640, 480));
    (cs, res)
}

/// Strictly honor the user's selected Color Space dropdown:
/// - If YUYV is selected, ONLY try YUYV (never silently force MJPG!).
/// - If MJPG is explicitly selected, try MJPG first, falling back only to YUYV if MJPG fails.
/// - If another supported format is selected, honor it strictly (with YUYV fallback only if supported).
/// - If the requested format is unsupported on this UVC camera, default to YUYV (never forcing MJPG).
pub fn build_format_candidates(requested: ColorSpace, supported: &[ColorSpace]) -> Vec<ColorSpace> {
    if requested == ColorSpace::Yuyv {
        if supported.is_empty() || supported.contains(&ColorSpace::Yuyv) {
            return vec![ColorSpace::Yuyv];
        }
    }
    let mut out = Vec::new();
    if supported.is_empty() || supported.contains(&requested) {
        out.push(requested);
    }
    if requested != ColorSpace::Yuyv && (supported.is_empty() || supported.contains(&ColorSpace::Yuyv)) {
        out.push(ColorSpace::Yuyv);
    }
    if out.is_empty() {
        out.push(supported.first().copied().unwrap_or(ColorSpace::Yuyv));
    }
    out
}

fn query_ctrl_range(fd: c_int, id: u32, scale: f32, fallback: ControlRange) -> ControlRange {
    let mut qc: V4l2QueryCtrl = unsafe { std::mem::zeroed() };
    qc.id = id;
    if unsafe { libc::ioctl(fd, VIDIOC_QUERYCTRL as _, &mut qc) } == 0
        && (qc.flags & V4L2_CTRL_FLAG_DISABLED) == 0
        && qc.maximum > qc.minimum
    {
        ControlRange::range(
            qc.minimum as f32 * scale,
            qc.maximum as f32 * scale,
            (qc.step.max(1) as f32) * scale,
            qc.default_value as f32 * scale,
        )
    } else {
        ControlRange::unsupported(fallback.min, fallback.max, fallback.step, fallback.default)
    }
}

fn query_device_capabilities(fd: c_int) -> (HardwareCapabilities, u32, u32, BayerPattern) {
    let mut formats = Vec::new();
    let mut native_bayer = BayerPattern::Rggb;
    let mut resolutions: Vec<(u32, u32)> = Vec::new();
    let mut max_w = 0u32;
    let mut max_h = 0u32;

    for idx in 0..32u32 {
        let mut fdesc: V4l2FmtDesc = unsafe { std::mem::zeroed() };
        fdesc.index = idx;
        fdesc.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        if unsafe { libc::ioctl(fd, VIDIOC_ENUM_FMT as _, &mut fdesc) } < 0 {
            break;
        }
        if let Some((cs, bayer)) = fourcc_to_colorspace(fdesc.pixelformat) {
            if !formats.contains(&cs) {
                formats.push(cs);
            }
            if bayer != BayerPattern::Off {
                native_bayer = bayer;
            }
        }
        for sidx in 0..32u32 {
            let mut fse: V4l2FrmSizeEnum = unsafe { std::mem::zeroed() };
            fse.index = sidx;
            fse.pixel_format = fdesc.pixelformat;
            if unsafe { libc::ioctl(fd, VIDIOC_ENUM_FRAMESIZES as _, &mut fse) } < 0 {
                break;
            }
            if fse.type_ == 1 {
                let (w, h) = (fse.d0, fse.d1);
                if w >= 160 && h >= 120 {
                    if !resolutions.contains(&(w, h)) {
                        resolutions.push((w, h));
                    }
                    if w * h > max_w * max_h {
                        max_w = w;
                        max_h = h;
                    }
                }
            } else if fse.type_ == 2 || fse.type_ == 3 {
                let (w, h) = (fse.d1, fse.d4);
                if w * h > max_w * max_h {
                    max_w = w;
                    max_h = h;
                }
                break;
            }
        }
    }

    if formats.is_empty() {
        formats = vec![ColorSpace::Yuyv, ColorSpace::Mjpg, ColorSpace::Rgb24];
    }
    if max_w == 0 || max_h == 0 {
        max_w = 1920;
        max_h = 1080;
    }
    resolutions.sort_by(|a, b| (b.0 * b.1).cmp(&(a.0 * a.1)));

    let def = HardwareCapabilities::default();
    let exposure_ms = query_ctrl_range(fd, V4L2_CID_EXPOSURE_ABSOLUTE, 0.1, def.exposure_ms);
    let mut qc_ae: V4l2QueryCtrl = unsafe { std::mem::zeroed() };
    qc_ae.id = V4L2_CID_EXPOSURE_AUTO;
    let auto_exposure_supported = unsafe { libc::ioctl(fd, VIDIOC_QUERYCTRL as _, &mut qc_ae) } == 0;

    let mut qc_awb: V4l2QueryCtrl = unsafe { std::mem::zeroed() };
    qc_awb.id = V4L2_CID_AUTO_WHITE_BALANCE;
    let auto_wb_supported = unsafe { libc::ioctl(fd, VIDIOC_QUERYCTRL as _, &mut qc_awb) } == 0;

    let caps = HardwareCapabilities {
        exposure_ms,
        auto_exposure_supported,
        gain: query_ctrl_range(fd, V4L2_CID_GAIN, 1.0, def.gain),
        brightness: query_ctrl_range(fd, V4L2_CID_BRIGHTNESS, 1.0, def.brightness),
        contrast: query_ctrl_range(fd, V4L2_CID_CONTRAST, 1.0, def.contrast),
        gamma: query_ctrl_range(fd, V4L2_CID_GAMMA, 0.01, def.gamma),
        saturation: query_ctrl_range(fd, V4L2_CID_SATURATION, 1.0, def.saturation),
        sharpness: query_ctrl_range(fd, V4L2_CID_SHARPNESS, 1.0, def.sharpness),
        wb_temp: query_ctrl_range(fd, V4L2_CID_WHITE_BALANCE_TEMPERATURE, 1.0, def.wb_temp),
        auto_wb_supported,
        supported_formats: formats,
        supported_resolutions: resolutions,
    };

    (caps, max_w, max_h, native_bayer)
}

/// Enumerate real connected Linux Video4Linux2 capture devices (`/dev/video0..63`).
pub fn enumerate_v4l2_cameras() -> Vec<CameraInfo> {
    let mut found = Vec::new();
    for idx in 0..64u32 {
        let path = format!("/dev/video{}", idx);
        let Ok(cpath) = CString::new(path.clone()) else { continue };
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
        if fd < 0 {
            continue;
        }
        let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
        let res = unsafe { libc::ioctl(fd, VIDIOC_QUERYCAP as _, &mut cap) };
        if res == 0 && is_valid_v4l2_capture_node(cap.capabilities, cap.device_caps) {
            // Confirm at least one real V4L2_BUF_TYPE_VIDEO_CAPTURE format exists on this node
            let mut fdesc: V4l2FmtDesc = unsafe { std::mem::zeroed() };
            fdesc.index = 0;
            fdesc.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            if unsafe { libc::ioctl(fd, VIDIOC_ENUM_FMT as _, &mut fdesc) } == 0 {
                let card = cstr_from_buf(&cap.card);
                let driver = cstr_from_buf(&cap.driver);
                let bus = cstr_from_buf(&cap.bus_info);
                let (hw_caps, max_w, max_h, native_bayer) = query_device_capabilities(fd);
                let fmt_summary: String = hw_caps
                    .supported_formats
                    .iter()
                    .map(|f| f.label())
                    .collect::<Vec<_>>()
                    .join("/");
                found.push(CameraInfo {
                    id: format!("v4l2:{}", path),
                    name: if card.is_empty() { format!("V4L2 Camera {}", idx) } else { card },
                    sensor_info: format!("{} ({}) • {}x{} • {}", driver, bus, max_w, max_h, fmt_summary),
                    max_width: max_w,
                    max_height: max_h,
                    pixel_size_um: 3.0,
                    is_color: true,
                    native_bayer,
                    max_bit_depth: if hw_caps.supported_formats.contains(&ColorSpace::Mono16) { 16 } else { 8 },
                    connection: ConnectionType::V4L2,
                    device_path: Some(path),
                    capabilities: hw_caps,
                    sensor_name: None,
                    recommended_gain: None,
                    recommended_offset: None,
                });
            }
        }
        unsafe { libc::close(fd) };
    }
    found
}

struct MappedBuf {
    ptr: *mut c_void,
    len: usize,
}

unsafe impl Send for MappedBuf {}

pub struct V4l2Stream {
    fd: c_int,
    path: String,
    pub width: u32,
    pub height: u32,
    pub color_space: ColorSpace,
    pub native_bayer: BayerPattern,
    pub caps: HardwareCapabilities,
    buffers: Vec<MappedBuf>,
    streaming: bool,
    closed: bool,
    seq: u64,
    last_req_w: u32,
    last_req_h: u32,
    last_req_cs: ColorSpace,
    last_fps_limit: f32,
}

impl V4l2Stream {
    pub fn open(path: &str, controls: &CameraControls) -> Result<Self, String> {
        // Strictly enforce >=150ms UVC kernel/USB settle cooldown after any prior V4L2 close
        wait_v4l2_reopen_cooldown();

        let cpath = CString::new(path).map_err(|e| e.to_string())?;
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR) };
        if fd < 0 {
            return Err(format!(
                "Cannot open V4L2 device {} ({}). Check video group permissions or if another app is using it.",
                path,
                std::io::Error::last_os_error()
            ));
        }

        let (caps, _, _, native_bayer) = query_device_capabilities(fd);
        let mut stream = Self {
            fd,
            path: path.to_string(),
            width: 0,
            height: 0,
            color_space: ColorSpace::Yuyv,
            native_bayer,
            caps,
            buffers: Vec::new(),
            streaming: false,
            closed: false,
            seq: 0,
            last_req_w: 0,
            last_req_h: 0,
            last_req_cs: controls.color_space,
            last_fps_limit: 0.0,
        };
        stream.configure_and_start(controls)?;
        stream.apply_controls(controls);
        Ok(stream)
    }

    /// Strict V4L2 buffer teardown sequence:
    /// 1) VIDIOC_STREAMOFF
    /// 2) munmap all mapped buffers
    /// 3) VIDIOC_REQBUFS with count = 0 to release driver buffers
    fn stop_and_release_buffers(&mut self) {
        if self.fd < 0 {
            return;
        }
        // Step 1: Always call VIDIOC_STREAMOFF if streaming (or defensively if buffers exist)
        if self.streaming || !self.buffers.is_empty() {
            let mut buf_type: c_uint = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            unsafe { libc::ioctl(self.fd, VIDIOC_STREAMOFF as _, &mut buf_type) };
            self.streaming = false;
        }
        // Step 2: munmap every mapped buffer
        for b in self.buffers.drain(..) {
            unsafe { libc::munmap(b.ptr, b.len) };
        }
        // Step 3: VIDIOC_REQBUFS with count = 0 to release all kernel driver buffers
        let mut req: V4l2RequestBuffers = unsafe { std::mem::zeroed() };
        req.count = 0;
        req.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        req.memory = V4L2_MEMORY_MMAP;
        unsafe { libc::ioctl(self.fd, VIDIOC_REQBUFS as _, &mut req) };
    }

    /// Attempt to negotiate pixel format, allocate mmap buffers, queue all buffers, and start streaming.
    fn try_start_format(
        &mut self,
        cs: ColorSpace,
        req_w: u32,
        req_h: u32,
        bayer_mode: BayerPattern,
        fps_limit: f32,
    ) -> Result<(), String> {
        self.stop_and_release_buffers();

        let mut fmt: V4l2Format = unsafe { std::mem::zeroed() };
        fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        fmt.pix.width = req_w.clamp(160, 4096);
        fmt.pix.height = req_h.clamp(120, 3072);
        fmt.pix.pixelformat = colorspace_to_fourcc(cs, bayer_mode);
        fmt.pix.field = 1; // V4L2_FIELD_NONE

        if unsafe { libc::ioctl(self.fd, VIDIOC_S_FMT as _, &mut fmt) } < 0 {
            return Err(format!(
                "VIDIOC_S_FMT ({} {}x{}) failed: {}",
                cs.label(),
                req_w,
                req_h,
                std::io::Error::last_os_error()
            ));
        }

        let (actual_cs, bayer) = fourcc_to_colorspace(fmt.pix.pixelformat)
            .unwrap_or((ColorSpace::Yuyv, BayerPattern::Off));
        self.width = fmt.pix.width;
        self.height = fmt.pix.height;
        self.color_space = actual_cs;
        if bayer != BayerPattern::Off {
            self.native_bayer = bayer;
        }

        // Only send VIDIOC_S_PARM when the user explicitly requests a non-zero FPS cap
        // (avoids UVC bandwidth rejection from overly high synthetic FPS values).
        if fps_limit > 0.5 {
            self.apply_fps(fps_limit);
        }

        let mut req: V4l2RequestBuffers = unsafe { std::mem::zeroed() };
        req.count = 4;
        req.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        req.memory = V4L2_MEMORY_MMAP;
        if unsafe { libc::ioctl(self.fd, VIDIOC_REQBUFS as _, &mut req) } < 0 || req.count == 0 {
            let err = std::io::Error::last_os_error();
            self.stop_and_release_buffers();
            return Err(format!("VIDIOC_REQBUFS failed on {}: {}", self.path, err));
        }

        for i in 0..req.count {
            let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
            buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            buf.memory = V4L2_MEMORY_MMAP;
            buf.index = i;
            if unsafe { libc::ioctl(self.fd, VIDIOC_QUERYBUF as _, &mut buf) } < 0 {
                let err = std::io::Error::last_os_error();
                self.stop_and_release_buffers();
                return Err(format!("VIDIOC_QUERYBUF[{}] failed: {}", i, err));
            }
            let ptr = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    buf.length as usize,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    self.fd,
                    buf.m_offset as libc::off_t,
                )
            };
            if ptr == libc::MAP_FAILED {
                let err = std::io::Error::last_os_error();
                self.stop_and_release_buffers();
                return Err(format!("mmap[{}] failed: {}", i, err));
            }
            self.buffers.push(MappedBuf { ptr, len: buf.length as usize });
            if unsafe { libc::ioctl(self.fd, VIDIOC_QBUF as _, &mut buf) } < 0 {
                let err = std::io::Error::last_os_error();
                self.stop_and_release_buffers();
                return Err(format!("VIDIOC_QBUF[{}] failed: {}", i, err));
            }
        }

        let mut buf_type: c_uint = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        if unsafe { libc::ioctl(self.fd, VIDIOC_STREAMON as _, &mut buf_type) } < 0 {
            let err = std::io::Error::last_os_error();
            self.stop_and_release_buffers();
            return Err(format!(
                "VIDIOC_STREAMON ({} {}x{}) failed on {}: {}",
                actual_cs.label(),
                self.width,
                self.height,
                self.path,
                err
            ));
        }

        self.streaming = true;
        Ok(())
    }

    fn configure_and_start(&mut self, controls: &CameraControls) -> Result<(), String> {
        let candidates = build_format_candidates(controls.color_space, &self.caps.supported_formats);
        let mut last_err = String::new();

        // Pass 1: Try requested resolution across candidate formats (falling back to YUYV if MJPG fails)
        for &cs in &candidates {
            match self.try_start_format(
                cs,
                controls.roi.width,
                controls.roi.height,
                controls.bayer_mode,
                controls.fps_limit,
            ) {
                Ok(()) => {
                    self.last_req_w = controls.roi.width;
                    self.last_req_h = controls.roi.height;
                    self.last_req_cs = controls.color_space;
                    return Ok(());
                }
                Err(e) => {
                    last_err = e;
                    thread::sleep(Duration::from_millis(40));
                }
            }
        }

        // Pass 2: Safe UVC fallback at 640x480 YUYV only when requested size wasn't already 640x480
        // (strictly never switches to MJPG!)
        if controls.roi.width != 640 || controls.roi.height != 480 {
            let fallback_dims = self
                .caps
                .supported_resolutions
                .iter()
                .copied()
                .find(|&(w, h)| w == 640 && h == 480)
                .or_else(|| self.caps.supported_resolutions.last().copied())
                .unwrap_or((640, 480));

            if let Ok(()) = self.try_start_format(
                ColorSpace::Yuyv,
                fallback_dims.0,
                fallback_dims.1,
                BayerPattern::Off,
                0.0,
            ) {
                self.last_req_w = controls.roi.width;
                self.last_req_h = controls.roi.height;
                self.last_req_cs = controls.color_space;
                return Ok(());
            }
        }

        if last_err.contains("Protocol error") || last_err.contains("os error 71") {
            return Err(format!(
                "V4L2: {} — USB UVC firmware stall (EPROTO). Unplug and replug {}, then click Refresh.",
                last_err, self.path
            ));
        }

        Err(format!("V4L2: {} (all format fallbacks exhausted)", last_err))
    }

    fn apply_fps(&mut self, fps_limit: f32) {
        if (fps_limit - self.last_fps_limit).abs() < 0.2 {
            return;
        }
        self.last_fps_limit = fps_limit;
        if fps_limit <= 0.5 {
            return;
        }
        let target_fps = fps_limit.round() as u32;
        let mut parm: V4l2StreamParm = unsafe { std::mem::zeroed() };
        parm.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        parm.capture.timeperframe = V4l2Fract {
            numerator: 1,
            denominator: target_fps.clamp(1, 120),
        };
        unsafe { libc::ioctl(self.fd, VIDIOC_S_PARM as _, &mut parm) };
    }

    pub fn sync_controls(&mut self, c: &CameraControls) -> Result<(), String> {
        if c.roi.width != self.last_req_w
            || c.roi.height != self.last_req_h
            || c.color_space != self.last_req_cs
        {
            self.configure_and_start(c)?;
        } else if c.fps_limit > 0.5 {
            self.apply_fps(c.fps_limit);
        }
        self.apply_controls(c);
        Ok(())
    }

    pub fn apply_controls(&self, c: &CameraControls) {
        if self.fd < 0 {
            return;
        }
        let set_ctrl = |id: u32, val: i32| {
            let mut ctrl = V4l2Control { id, value: val };
            unsafe {
                libc::ioctl(self.fd, VIDIOC_S_CTRL as _, &mut ctrl);
            }
        };
        if self.caps.auto_exposure_supported {
            set_ctrl(V4L2_CID_EXPOSURE_AUTO, if c.auto_exposure { 3 } else { 1 });
        }
        if !c.auto_exposure && self.caps.exposure_ms.supported {
            let min_u = (self.caps.exposure_ms.min * 10.0).round() as i32;
            let max_u = (self.caps.exposure_ms.max * 10.0).round() as i32;
            let val = ((c.exposure_us / 100.0).round() as i32).clamp(min_u.max(1), max_u.max(1));
            set_ctrl(V4L2_CID_EXPOSURE_ABSOLUTE, val);
        }
        if self.caps.gain.supported {
            let v = (c.gain.round() as i32).clamp(self.caps.gain.min as i32, self.caps.gain.max as i32);
            set_ctrl(V4L2_CID_GAIN, v);
        }
        if self.caps.brightness.supported {
            let v = (c.offset.round() as i32).clamp(self.caps.brightness.min as i32, self.caps.brightness.max as i32);
            set_ctrl(V4L2_CID_BRIGHTNESS, v);
        }
        if self.caps.contrast.supported {
            let v = (c.contrast.round() as i32).clamp(self.caps.contrast.min as i32, self.caps.contrast.max as i32);
            set_ctrl(V4L2_CID_CONTRAST, v);
        }
        if self.caps.saturation.supported {
            let v = (c.saturation.round() as i32).clamp(self.caps.saturation.min as i32, self.caps.saturation.max as i32);
            set_ctrl(V4L2_CID_SATURATION, v);
        }
        if self.caps.gamma.supported {
            let v = ((c.gamma * 100.0).round() as i32)
                .clamp((self.caps.gamma.min * 100.0) as i32, (self.caps.gamma.max * 100.0) as i32);
            set_ctrl(V4L2_CID_GAMMA, v);
        }
        if self.caps.sharpness.supported {
            let v = (c.sharpness.round() as i32).clamp(self.caps.sharpness.min as i32, self.caps.sharpness.max as i32);
            set_ctrl(V4L2_CID_SHARPNESS, v);
        }
        if self.caps.auto_wb_supported {
            set_ctrl(V4L2_CID_AUTO_WHITE_BALANCE, if c.auto_wb { 1 } else { 0 });
        }
        if !c.auto_wb && self.caps.wb_temp.supported {
            let v = (c.wb_temp.round() as i32).clamp(self.caps.wb_temp.min as i32, self.caps.wb_temp.max as i32);
            set_ctrl(V4L2_CID_WHITE_BALANCE_TEMPERATURE, v);
        }
        let _ = VIDIOC_G_CTRL;
    }

    pub fn next_frame(&mut self, controls: &CameraControls) -> Option<RawFrame> {
        if !self.streaming || self.fd < 0 {
            return None;
        }
        // Short 100ms poll timeout so switching cameras stops the acquisition thread promptly
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let pr = unsafe { libc::poll(&mut pfd, 1, 100) };
        if pr <= 0 {
            return None;
        }

        let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        if unsafe { libc::ioctl(self.fd, VIDIOC_DQBUF as _, &mut buf) } < 0 {
            return None;
        }
        let idx = buf.index as usize;
        let data = if idx < self.buffers.len() {
            let n = (buf.bytesused as usize).min(self.buffers[idx].len);
            let slice = unsafe { std::slice::from_raw_parts(self.buffers[idx].ptr as *const u8, n) };
            slice.to_vec()
        } else {
            Vec::new()
        };
        unsafe { libc::ioctl(self.fd, VIDIOC_QBUF as _, &mut buf) };
        if data.is_empty() {
            return None;
        }
        self.seq += 1;
        Some(RawFrame {
            width: self.width,
            height: self.height,
            color_space: self.color_space,
            native_bayer: self.native_bayer,
            timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
            data,
            exposure_us: controls.exposure_us,
            gain: controls.gain,
            sensor_temp_c: None,
            seq_num: self.seq,
        })
    }

    /// Strict complete V4L2 teardown: STREAMOFF -> munmap -> REQBUFS(0) -> close(fd) -> 150ms settle.
    pub fn close_and_settle(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.stop_and_release_buffers();
        if self.fd >= 0 {
            unsafe { libc::close(self.fd) };
            self.fd = -1;
        }
        record_v4l2_close();
        thread::sleep(Duration::from_millis(150));
    }
}

impl Drop for V4l2Stream {
    fn drop(&mut self) {
        self.close_and_settle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_v4l2_format_honors_yuyv_strictly_and_falls_back_from_mjpg() {
        let supported = vec![ColorSpace::Mjpg, ColorSpace::Yuyv, ColorSpace::Rgb24];
        // Selecting YUYV MUST strictly honor YUYV and NEVER force MJPG!
        let cands_yuyv = build_format_candidates(ColorSpace::Yuyv, &supported);
        assert_eq!(cands_yuyv, vec![ColorSpace::Yuyv]);

        // Explicitly selecting MJPG tries MJPG first, with YUYV fallback if MJPG fails
        let cands_mjpg = build_format_candidates(ColorSpace::Mjpg, &supported);
        assert_eq!(cands_mjpg, vec![ColorSpace::Mjpg, ColorSpace::Yuyv]);

        // Unsupported RAW8 on UVC defaults to YUYV (never MJPG)
        let cands_raw = build_format_candidates(ColorSpace::Raw8, &supported);
        assert_eq!(cands_raw, vec![ColorSpace::Yuyv]);
    }

    #[test]
    fn test_v4l2_filters_metadata_only_nodes() {
        // Real SVBONY SV105C /dev/video0: capabilities=0x84a00001, device_caps=0x04200001 (VIDEO_CAPTURE | STREAMING)
        assert!(is_valid_v4l2_capture_node(0x84a0_0001, 0x0420_0001));
        // Real SVBONY SV105C /dev/video1: capabilities=0x84a00001, device_caps=0x04a00000 (META_CAPTURE | STREAMING)
        assert!(!is_valid_v4l2_capture_node(0x84a0_0001, 0x04a0_0000));
    }
}
