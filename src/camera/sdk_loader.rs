use crate::types::{
    BayerPattern, CameraControls, CameraInfo, ColorSpace, ConnectionType, ControlRange,
    HardwareCapabilities, RawFrame,
};
use chrono::Utc;
use libloading::{Library, Symbol};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_double, c_int, c_long, c_uchar, c_uint, c_ushort, c_void};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// Runtime status of a dynamically probed native Linux vendor `.so` camera SDK.
#[derive(Debug, Clone)]
pub struct SdkVendorStatus {
    pub vendor: &'static str,
    pub so_name: &'static str,
    pub loaded: bool,
    pub loaded_path: Option<String>,
    pub detected_cameras: usize,
}

// ============================================================================
// Vendor C-ABI Structs (strictly dynamic runtime loading via libloading)
// ============================================================================

/// ZWO ASI `ASI_CAMERA_INFO` from `ASICamera2.h` (`libASICamera2.so`)
#[repr(C)]
struct AsiCameraInfoC {
    name: [c_char; 64],
    camera_id: c_int,
    max_height: c_long,
    max_width: c_long,
    is_color_cam: c_int,
    bayer_pattern: c_int,
    supported_bins: [c_int; 16],
    supported_video_format: [c_int; 8],
    pixel_size: f64,
    mechanical_shutter: c_int,
    st4_port: c_int,
    is_cooler_cam: c_int,
    is_usb3_host: c_int,
    is_usb3_camera: c_int,
    elec_per_adu: f32,
    bit_depth: c_int,
    is_trigger_cam: c_int,
    unused: [c_char; 16],
}

/// Svbony `SVB_CAMERA_INFO` from `SVBCameraSDK.h` (`libSVBCameraSDK.so`)
#[repr(C)]
struct SvbCameraInfoC {
    friendly_name: [c_char; 32],
    camera_sn: [c_char; 32],
    port_type: [c_char; 32],
    device_id: u32,
    camera_id: c_int,
}

/// Svbony `SVB_CAMERA_PROPERTY`
#[repr(C)]
struct SvbCameraPropertyC {
    max_height: c_long,
    max_width: c_long,
    is_color_cam: c_int,
    bayer_pattern: c_int,
    supported_bins: [c_int; 16],
    supported_video_format: [c_int; 8],
    max_bit_depth: c_int,
    is_trigger_cam: c_int,
}

/// Player One `POACameraProperties` (`libPlayerOneCamera.so`)
#[repr(C)]
struct PoaCameraPropertiesC {
    camera_id: c_int,
    camera_model_name: [c_char; 256],
    user_custom_id: [c_char; 16],
    max_width: c_int,
    max_height: c_int,
    bit_depth: c_int,
    is_color_camera: c_int,
    is_has_st4_port: c_int,
    is_has_cooler: c_int,
    is_usb3_speed: c_int,
    bayer_pattern: c_int,
    pixel_size: f64,
    sn: [c_char; 64],
    sensor_model_name: [c_char; 32],
    local_path: [c_char; 256],
    bins: [c_int; 8],
    img_formats: [c_int; 8],
    is_support_hard_bin: c_int,
    p_st4_port: c_int,
    reserved: [c_char; 248],
}

/// Player One `POAConfigValue` union
#[repr(C)]
#[derive(Copy, Clone)]
union PoaConfigValueC {
    int_val: c_long,
    float_val: f64,
    bool_val: c_int,
}

/// ToupTek `ToupcamDeviceV2` (`libtoupcam.so`)
#[repr(C)]
struct ToupcamDeviceV2C {
    displayname: [c_char; 64],
    id: [c_char; 64],
    model: *const c_void,
}

/// Standard Linux library directories probed at runtime (plus local `./sdks/`).
pub fn sdk_search_directories() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("./sdks"),
        PathBuf::from("../sdks"),
        PathBuf::from("/usr/lib"),
        PathBuf::from("/usr/local/lib"),
        PathBuf::from("/usr/lib/x86_64-linux-gnu"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            dirs.push(p.join("sdks"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/lib"));
    }
    dirs
}

/// Process-lifetime cache of dynamically loaded vendor camera SDK libraries.
/// Vendor SDKs (`libqhyccd.so`, `libSVBCameraSDK.so`, `libASICamera2.so`, etc.) spawn
/// internal libusb/SDK background threads that crash with SIGSEGV if `dlclose()` unmaps
/// the shared object while those threads are still alive, so handles are intentionally
/// leaked via `Box::leak` and kept alive for the full process lifetime.
static LOADED_SDK_LIBS: OnceLock<Mutex<HashMap<String, &'static Library>>> = OnceLock::new();

fn load_sdk_library_permanent(path: &str) -> Result<&'static Library, String> {
    let map_mtx = LOADED_SDK_LIBS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_mtx.lock().unwrap();
    if let Some(&existing) = map.get(path) {
        return Ok(existing);
    }
    let lib = unsafe { Library::new(path) }
        .map_err(|e| format!("Failed to load native SDK {}: {}", path, e))?;
    let leaked: &'static Library = Box::leak(Box::new(lib));
    map.insert(path.to_string(), leaked);
    Ok(leaked)
}

fn probe_library(candidates: &[&str]) -> Option<(&'static Library, String)> {
    let dirs = sdk_search_directories();

    // 1. Check explicit Linux directories (prioritizing local ./sdks/ and standard /usr/lib paths)
    for &name in candidates {
        for dir in &dirs {
            let full = dir.join(name);
            if full.exists() {
                let full_str = full.to_string_lossy().to_string();
                if let Ok(lib) = load_sdk_library_permanent(&full_str) {
                    return Some((lib, full_str));
                }
            }
        }
    }

    // 2. Fallback to dynamic linker default search path (LD_LIBRARY_PATH / ld.so.cache)
    for &name in candidates {
        if let Ok(lib) = load_sdk_library_permanent(name) {
            return Some((lib, name.to_string()));
        }
    }
    None
}

fn map_bayer_code(code: c_int) -> BayerPattern {
    match code {
        0 => BayerPattern::Rggb,
        1 => BayerPattern::Bggr,
        2 => BayerPattern::Grbg,
        3 => BayerPattern::Gbrg,
        _ => BayerPattern::Off,
    }
}

fn default_sdk_capabilities(max_w: u32, max_h: u32, bit_depth: u32) -> HardwareCapabilities {
    let mut caps = HardwareCapabilities::default();
    caps.supported_formats = if bit_depth > 8 {
        vec![ColorSpace::Raw8, ColorSpace::Raw16, ColorSpace::Rgb24, ColorSpace::Mono8]
    } else {
        vec![ColorSpace::Raw8, ColorSpace::Rgb24, ColorSpace::Mono8]
    };
    caps.supported_resolutions = vec![
        (max_w, max_h),
        (1280.min(max_w), 960.min(max_h)),
        (800.min(max_w), 600.min(max_h)),
        (640.min(max_w), 480.min(max_h)),
        (320.min(max_w), 240.min(max_h)),
    ];
    caps.supported_resolutions.dedup();
    caps.exposure_ms = ControlRange::range(0.032, 600_000.0, 0.5, 15.0);
    caps.gain = ControlRange::range(0.0, 600.0, 1.0, 100.0);
    caps.brightness = ControlRange::range(0.0, 255.0, 1.0, 10.0);
    caps
}

/// Dynamically probe all 5 official Linux astro-camera `.so` SDKs via `libloading`.
/// Returns enumerated `[SDK]` cameras and per-vendor status rows without failing if absent.
pub fn probe_native_sdks() -> (Vec<CameraInfo>, Vec<SdkVendorStatus>) {
    let mut cameras = Vec::new();
    let mut statuses = Vec::new();

    // 1. ZWO ASI (libASICamera2.so)
    if let Some((lib, path)) = probe_library(&["libASICamera2.so", "libASICamera2.so.1"]) {
        let mut count = 0usize;
        unsafe {
            if let Ok(get_num) = lib.get::<Symbol<unsafe extern "C" fn() -> c_int>>(b"ASIGetNumOfConnectedCameras\0") {
                let n = get_num().max(0) as usize;
                count = n;
                if let Ok(get_prop) = lib.get::<Symbol<unsafe extern "C" fn(*mut AsiCameraInfoC, c_int) -> c_int>>(b"ASIGetCameraProperty\0") {
                    for i in 0..n {
                        let mut info: AsiCameraInfoC = std::mem::zeroed();
                        if get_prop(&mut info, i as c_int) == 0 {
                            let cname = CStr::from_ptr(info.name.as_ptr()).to_string_lossy().to_string();
                            let w = info.max_width.max(640) as u32;
                            let h = info.max_height.max(480) as u32;
                            let bits = info.bit_depth.clamp(8, 16) as u32;
                            let bayer = if info.is_color_cam != 0 {
                                map_bayer_code(info.bayer_pattern)
                            } else {
                                BayerPattern::Off
                            };
                            cameras.push(CameraInfo {
                                id: format!("sdk:zwo:{}", info.camera_id),
                                name: cname,
                                sensor_info: format!(
                                    "ZWO ASI SDK • {}x{} • {:.2}µm • {}-bit",
                                    w, h, info.pixel_size, bits
                                ),
                                max_width: w,
                                max_height: h,
                                pixel_size_um: info.pixel_size.max(0.5) as f32,
                                is_color: info.is_color_cam != 0,
                                native_bayer: bayer,
                                max_bit_depth: bits,
                                connection: ConnectionType::SdkZwo,
                                device_path: Some(path.clone()),
                                capabilities: default_sdk_capabilities(w, h, bits),
                                sensor_name: None,
                                recommended_gain: None,
                                recommended_offset: None,
                            });
                        }
                    }
                }
            }
        }
        statuses.push(SdkVendorStatus {
            vendor: "ZWO ASI",
            so_name: "libASICamera2.so",
            loaded: true,
            loaded_path: Some(path),
            detected_cameras: count,
        });
    } else {
        statuses.push(SdkVendorStatus {
            vendor: "ZWO ASI",
            so_name: "libASICamera2.so",
            loaded: false,
            loaded_path: None,
            detected_cameras: 0,
        });
    }

    // 2. Svbony Dedicated Astro (libSVBCameraSDK.so)
    if let Some((lib, path)) = probe_library(&["libSVBCameraSDK.so", "libSVBCameraSDK.so.1"]) {
        let mut count = 0usize;
        unsafe {
            if let Ok(get_num) = lib.get::<Symbol<unsafe extern "C" fn() -> c_int>>(b"SVBGetNumOfConnectedCameras\0") {
                let n = get_num().max(0) as usize;
                count = n;
                if let Ok(get_info) = lib.get::<Symbol<unsafe extern "C" fn(*mut SvbCameraInfoC, c_int) -> c_int>>(b"SVBGetCameraInfo\0") {
                    for i in 0..n {
                        let mut info: SvbCameraInfoC = std::mem::zeroed();
                        if get_info(&mut info, i as c_int) == 0 {
                            let cname = CStr::from_ptr(info.friendly_name.as_ptr()).to_string_lossy().to_string();
                            let w = 1920u32;
                            let h = 1080u32;
                            let bits = 12u32;
                            cameras.push(CameraInfo {
                                id: format!("sdk:svb:{}", info.camera_id),
                                name: cname,
                                sensor_info: "Svbony Native SDK • RAW8/RAW16".into(),
                                max_width: w,
                                max_height: h,
                                pixel_size_um: 2.9,
                                is_color: true,
                                native_bayer: BayerPattern::Grbg,
                                max_bit_depth: bits,
                                connection: ConnectionType::SdkSvbony,
                                device_path: Some(path.clone()),
                                capabilities: default_sdk_capabilities(w, h, bits),
                                sensor_name: None,
                                recommended_gain: None,
                                recommended_offset: None,
                            });
                        }
                    }
                }
            }
        }
        statuses.push(SdkVendorStatus {
            vendor: "Svbony",
            so_name: "libSVBCameraSDK.so",
            loaded: true,
            loaded_path: Some(path),
            detected_cameras: count,
        });
    } else {
        statuses.push(SdkVendorStatus {
            vendor: "Svbony",
            so_name: "libSVBCameraSDK.so",
            loaded: false,
            loaded_path: None,
            detected_cameras: 0,
        });
    }

    // 3. Player One Astronomy (libPlayerOneCamera.so)
    if let Some((lib, path)) = probe_library(&["libPlayerOneCamera.so", "libPlayerOneCamera.so.3"]) {
        let mut count = 0usize;
        unsafe {
            if let Ok(get_cnt) = lib.get::<Symbol<unsafe extern "C" fn() -> c_int>>(b"POAGetCameraCount\0") {
                count = get_cnt().max(0) as usize;
                let get_prop = lib
                    .get::<Symbol<unsafe extern "C" fn(c_int, *mut PoaCameraPropertiesC) -> c_int>>(
                        b"POAGetCameraProperties\0",
                    )
                    .ok();
                for i in 0..count {
                    let mut prop: PoaCameraPropertiesC = std::mem::zeroed();
                    let ok = get_prop
                        .as_ref()
                        .map(|f| f(i as c_int, &mut prop) == 0)
                        .unwrap_or(false);
                    let (cam_id, cname, sensor, w, h, px, bits, is_color, bayer) = if ok {
                        let name = CStr::from_ptr(prop.camera_model_name.as_ptr())
                            .to_string_lossy()
                            .to_string();
                        let sname = CStr::from_ptr(prop.sensor_model_name.as_ptr())
                            .to_string_lossy()
                            .to_string();
                        let col = prop.is_color_camera != 0;
                        (
                            prop.camera_id,
                            if name.is_empty() { format!("Player One Camera #{}", i + 1) } else { name },
                            if sname.is_empty() { None } else { Some(sname) },
                            prop.max_width.max(640) as u32,
                            prop.max_height.max(480) as u32,
                            prop.pixel_size.max(0.5) as f32,
                            prop.bit_depth.clamp(8, 16) as u32,
                            col,
                            if col { map_bayer_code(prop.bayer_pattern) } else { BayerPattern::Off },
                        )
                    } else {
                        (
                            i as c_int,
                            format!("Player One Camera #{}", i + 1),
                            None,
                            1920,
                            1080,
                            2.9,
                            12,
                            true,
                            BayerPattern::Rggb,
                        )
                    };
                    cameras.push(CameraInfo {
                        id: format!("sdk:poa:{}", cam_id),
                        name: cname,
                        sensor_info: format!("Player One SDK • {}x{} • {:.2}µm • {}-bit", w, h, px, bits),
                        max_width: w,
                        max_height: h,
                        pixel_size_um: px,
                        is_color,
                        native_bayer: bayer,
                        max_bit_depth: bits,
                        connection: ConnectionType::SdkPlayerOne,
                        device_path: Some(path.clone()),
                        capabilities: default_sdk_capabilities(w, h, bits),
                        sensor_name: sensor,
                        recommended_gain: None,
                        recommended_offset: None,
                    });
                }
            }
        }
        statuses.push(SdkVendorStatus {
            vendor: "Player One",
            so_name: "libPlayerOneCamera.so",
            loaded: true,
            loaded_path: Some(path),
            detected_cameras: count,
        });
    } else {
        statuses.push(SdkVendorStatus {
            vendor: "Player One",
            so_name: "libPlayerOneCamera.so",
            loaded: false,
            loaded_path: None,
            detected_cameras: 0,
        });
    }

    // 4. QHYCCD (libqhyccd.so)
    if let Some((lib, path)) = probe_library(&["libqhyccd.so", "libqhyccd.so.20"]) {
        let mut count = 0usize;
        unsafe {
            if let Ok(init_fn) = lib.get::<Symbol<unsafe extern "C" fn() -> u32>>(b"InitQHYCCDResource\0") {
                let _ = init_fn();
            }
            if let Ok(scan_fn) = lib.get::<Symbol<unsafe extern "C" fn() -> u32>>(b"ScanQHYCCD\0") {
                let n = scan_fn() as usize;
                count = n;
                if let Ok(get_id) = lib.get::<Symbol<unsafe extern "C" fn(u32, *mut c_char) -> u32>>(b"GetQHYCCDId\0") {
                    for i in 0..n {
                        let mut id_buf = [0 as c_char; 64];
                        if get_id(i as u32, id_buf.as_mut_ptr()) == 0 {
                            let cname = CStr::from_ptr(id_buf.as_ptr()).to_string_lossy().to_string();
                            let w = 1920u32;
                            let h = 1080u32;
                            let bits = 16u32;
                            cameras.push(CameraInfo {
                                id: format!("sdk:qhy:{}", cname),
                                name: cname,
                                sensor_info: "QHYCCD Native SDK • RAW8/RAW16".into(),
                                max_width: w,
                                max_height: h,
                                pixel_size_um: 2.9,
                                is_color: true,
                                native_bayer: BayerPattern::Rggb,
                                max_bit_depth: bits,
                                connection: ConnectionType::SdkQhy,
                                device_path: Some(path.clone()),
                                capabilities: default_sdk_capabilities(w, h, bits),
                                sensor_name: None,
                                recommended_gain: None,
                                recommended_offset: None,
                            });
                        }
                    }
                }
            }
        }
        statuses.push(SdkVendorStatus {
            vendor: "QHYCCD",
            so_name: "libqhyccd.so",
            loaded: true,
            loaded_path: Some(path),
            detected_cameras: count,
        });
    } else {
        statuses.push(SdkVendorStatus {
            vendor: "QHYCCD",
            so_name: "libqhyccd.so",
            loaded: false,
            loaded_path: None,
            detected_cameras: 0,
        });
    }

    // 5. Touptek / RisingCam (libtoupcam.so)
    if let Some((lib, path)) = probe_library(&["libtoupcam.so", "libtoupcam.so.1"]) {
        let mut count = 0usize;
        unsafe {
            if let Ok(enum_v2) = lib.get::<Symbol<unsafe extern "C" fn(*mut ToupcamDeviceV2C) -> c_uint>>(b"Toupcam_EnumV2\0") {
                let mut devs: [ToupcamDeviceV2C; 16] = std::mem::zeroed();
                count = (enum_v2(devs.as_mut_ptr()) as usize).min(16);
                for dev in devs.iter().take(count) {
                    let dname = CStr::from_ptr(dev.displayname.as_ptr()).to_string_lossy().to_string();
                    let did = CStr::from_ptr(dev.id.as_ptr()).to_string_lossy().to_string();
                    let w = 1920u32;
                    let h = 1080u32;
                    let bits = 12u32;
                    cameras.push(CameraInfo {
                        id: format!("sdk:touptek:{}", did),
                        name: if dname.is_empty() { format!("Touptek {}", did) } else { dname },
                        sensor_info: "Touptek / RisingCam SDK • RAW8/RAW16".into(),
                        max_width: w,
                        max_height: h,
                        pixel_size_um: 2.9,
                        is_color: true,
                        native_bayer: BayerPattern::Rggb,
                        max_bit_depth: bits,
                        connection: ConnectionType::SdkToupTek,
                        device_path: Some(path.clone()),
                        capabilities: default_sdk_capabilities(w, h, bits),
                        sensor_name: None,
                        recommended_gain: None,
                        recommended_offset: None,
                    });
                }
            }
        }
        statuses.push(SdkVendorStatus {
            vendor: "Touptek / RisingCam",
            so_name: "libtoupcam.so",
            loaded: true,
            loaded_path: Some(path),
            detected_cameras: count,
        });
    } else {
        statuses.push(SdkVendorStatus {
            vendor: "Touptek / RisingCam",
            so_name: "libtoupcam.so",
            loaded: false,
            loaded_path: None,
            detected_cameras: 0,
        });
    }

    (cameras, statuses)
}

// ============================================================================
// Native High-FPS C-ABI Video Streaming Engine (`SdkStream`)
// ============================================================================

enum SdkHandle {
    Zwo {
        camera_id: c_int,
    },
    Svbony {
        camera_id: c_int,
    },
    PlayerOne {
        camera_id: c_int,
    },
    Qhy {
        handle: *mut c_void,
    },
    ToupTek {
        handle: *mut c_void,
    },
}

unsafe impl Send for SdkHandle {}

/// Direct native Rust C-ABI camera stream backed by a dynamically loaded vendor `.so` library.
pub struct SdkStream {
    lib: &'static Library,
    handle: SdkHandle,
    width: u32,
    height: u32,
    roi_x: u32,
    roi_y: u32,
    binning: u32,
    color_space: ColorSpace,
    native_bayer: BayerPattern,
    max_width: u32,
    max_height: u32,
    buf: Vec<u8>,
    seq: u64,
    last_exp_us: f64,
    last_gain: f32,
    last_offset: f32,
}

impl SdkStream {
    pub fn open(cam: &CameraInfo, controls: &CameraControls) -> Result<Self, String> {
        let so_path = cam
            .device_path
            .as_deref()
            .ok_or_else(|| format!("SDK library path missing for {}", cam.name))?;
        let lib = load_sdk_library_permanent(so_path)?;

        let roi = controls.roi.clamped(cam.max_width, cam.max_height);
        let bin = controls.binning.clamp(1, 4);
        let eff_w = ((roi.width / bin) & !7).max(64);
        let eff_h = ((roi.height / bin) & !1).max(64);
        let cs = match controls.color_space {
            ColorSpace::Raw16 | ColorSpace::Mono16 => controls.color_space,
            ColorSpace::Rgb24 => ColorSpace::Rgb24,
            ColorSpace::Mono8 => ColorSpace::Mono8,
            _ => ColorSpace::Raw8,
        };
        let bpp = cs.bytes_per_pixel_approx();
        let buf = vec![0u8; (eff_w as usize) * (eff_h as usize) * bpp];

        let handle = match cam.connection {
            ConnectionType::SdkZwo => {
                let id: c_int = cam
                    .id
                    .strip_prefix("sdk:zwo:")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                unsafe {
                    let open_fn: Symbol<unsafe extern "C" fn(c_int) -> c_int> = lib
                        .get(b"ASIOpenCamera\0")
                        .map_err(|e| format!("ASIOpenCamera symbol missing: {}", e))?;
                    let init_fn: Symbol<unsafe extern "C" fn(c_int) -> c_int> = lib
                        .get(b"ASIInitCamera\0")
                        .map_err(|e| format!("ASIInitCamera symbol missing: {}", e))?;
                    let set_roi: Symbol<unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_int) -> c_int> = lib
                        .get(b"ASISetROIFormat\0")
                        .map_err(|e| format!("ASISetROIFormat symbol missing: {}", e))?;
                    let set_pos: Symbol<unsafe extern "C" fn(c_int, c_int, c_int) -> c_int> = lib
                        .get(b"ASISetStartPos\0")
                        .map_err(|e| format!("ASISetStartPos symbol missing: {}", e))?;
                    let start_fn: Symbol<unsafe extern "C" fn(c_int) -> c_int> = lib
                        .get(b"ASIStartVideoCapture\0")
                        .map_err(|e| format!("ASIStartVideoCapture symbol missing: {}", e))?;

                    let rc = open_fn(id);
                    if rc != 0 {
                        return Err(format!("ZWO ASIOpenCamera({}) failed (code {})", id, rc));
                    }
                    let rc = init_fn(id);
                    if rc != 0 {
                        return Err(format!("ZWO ASIInitCamera({}) failed (code {})", id, rc));
                    }
                    let asi_img_type = match cs {
                        ColorSpace::Raw8 | ColorSpace::Mono8 => 0,
                        ColorSpace::Rgb24 => 1,
                        ColorSpace::Raw16 | ColorSpace::Mono16 => 2,
                        _ => 0,
                    };
                    let _ = set_roi(id, eff_w as c_int, eff_h as c_int, bin as c_int, asi_img_type);
                    let _ = set_pos(id, (roi.x / bin) as c_int, (roi.y / bin) as c_int);
                    let rc = start_fn(id);
                    if rc != 0 {
                        return Err(format!("ZWO ASIStartVideoCapture({}) failed (code {})", id, rc));
                    }
                }
                SdkHandle::Zwo { camera_id: id }
            }
            ConnectionType::SdkSvbony => {
                let id: c_int = cam
                    .id
                    .strip_prefix("sdk:svb:")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                unsafe {
                    let open_fn: Symbol<unsafe extern "C" fn(c_int) -> c_int> = lib
                        .get(b"SVBOpenCamera\0")
                        .map_err(|e| format!("SVBOpenCamera symbol missing: {}", e))?;
                    let set_roi: Symbol<unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_int, c_int) -> c_int> = lib
                        .get(b"SVBSetROIFormat\0")
                        .map_err(|e| format!("SVBSetROIFormat symbol missing: {}", e))?;
                    let set_type: Symbol<unsafe extern "C" fn(c_int, c_int) -> c_int> = lib
                        .get(b"SVBSetOutputImageType\0")
                        .map_err(|e| format!("SVBSetOutputImageType symbol missing: {}", e))?;
                    let start_fn: Symbol<unsafe extern "C" fn(c_int) -> c_int> = lib
                        .get(b"SVBStartVideoCapture\0")
                        .map_err(|e| format!("SVBStartVideoCapture symbol missing: {}", e))?;

                    let rc = open_fn(id);
                    if rc != 0 {
                        return Err(format!("Svbony SVBOpenCamera({}) failed (code {})", id, rc));
                    }
                    let svb_type = match cs {
                        ColorSpace::Raw8 | ColorSpace::Mono8 => 0,
                        ColorSpace::Raw16 | ColorSpace::Mono16 => 3,
                        ColorSpace::Rgb24 => 4,
                        _ => 0,
                    };
                    let _ = set_type(id, svb_type);
                    let _ = set_roi(
                        id,
                        (roi.x / bin) as c_int,
                        (roi.y / bin) as c_int,
                        eff_w as c_int,
                        eff_h as c_int,
                        bin as c_int,
                    );
                    let rc = start_fn(id);
                    if rc != 0 {
                        return Err(format!("Svbony SVBStartVideoCapture({}) failed (code {})", id, rc));
                    }
                }
                SdkHandle::Svbony { camera_id: id }
            }
            ConnectionType::SdkPlayerOne => {
                let id: c_int = cam
                    .id
                    .strip_prefix("sdk:poa:")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                unsafe {
                    let open_fn: Symbol<unsafe extern "C" fn(c_int) -> c_int> = lib
                        .get(b"POAOpenCamera\0")
                        .map_err(|e| format!("POAOpenCamera symbol missing: {}", e))?;
                    let init_fn: Symbol<unsafe extern "C" fn(c_int) -> c_int> = lib
                        .get(b"POAInitCamera\0")
                        .map_err(|e| format!("POAInitCamera symbol missing: {}", e))?;
                    let set_fmt: Symbol<unsafe extern "C" fn(c_int, c_int) -> c_int> = lib
                        .get(b"POASetImageFormat\0")
                        .map_err(|e| format!("POASetImageFormat symbol missing: {}", e))?;
                    let set_sz: Symbol<unsafe extern "C" fn(c_int, c_int, c_int) -> c_int> = lib
                        .get(b"POASetImageSize\0")
                        .map_err(|e| format!("POASetImageSize symbol missing: {}", e))?;
                    let set_pos: Symbol<unsafe extern "C" fn(c_int, c_int, c_int) -> c_int> = lib
                        .get(b"POASetImageStartPos\0")
                        .map_err(|e| format!("POASetImageStartPos symbol missing: {}", e))?;
                    let start_fn: Symbol<unsafe extern "C" fn(c_int, c_int) -> c_int> = lib
                        .get(b"POAStartExposure\0")
                        .map_err(|e| format!("POAStartExposure symbol missing: {}", e))?;

                    let rc = open_fn(id);
                    if rc != 0 {
                        return Err(format!("Player One POAOpenCamera({}) failed (code {})", id, rc));
                    }
                    let rc = init_fn(id);
                    if rc != 0 {
                        return Err(format!("Player One POAInitCamera({}) failed (code {})", id, rc));
                    }
                    let poa_fmt = match cs {
                        ColorSpace::Raw8 => 0,
                        ColorSpace::Raw16 | ColorSpace::Mono16 => 1,
                        ColorSpace::Rgb24 => 2,
                        ColorSpace::Mono8 => 3,
                        _ => 0,
                    };
                    let _ = set_fmt(id, poa_fmt);
                    let _ = set_sz(id, eff_w as c_int, eff_h as c_int);
                    let _ = set_pos(id, roi.x as c_int, roi.y as c_int);
                    let rc = start_fn(id, 0); // 0 = continuous video stream
                    if rc != 0 {
                        return Err(format!("Player One POAStartExposure({}) failed (code {})", id, rc));
                    }
                }
                SdkHandle::PlayerOne { camera_id: id }
            }
            ConnectionType::SdkQhy => {
                let qhy_id = cam.id.strip_prefix("sdk:qhy:").unwrap_or(&cam.name);
                let c_id = CString::new(qhy_id).map_err(|e| e.to_string())?;
                unsafe {
                    let open_fn: Symbol<unsafe extern "C" fn(*const c_char) -> *mut c_void> = lib
                        .get(b"OpenQHYCCD\0")
                        .map_err(|e| format!("OpenQHYCCD symbol missing: {}", e))?;
                    let set_mode: Symbol<unsafe extern "C" fn(*mut c_void, u8) -> u32> = lib
                        .get(b"SetQHYCCDStreamMode\0")
                        .map_err(|e| format!("SetQHYCCDStreamMode symbol missing: {}", e))?;
                    let init_fn: Symbol<unsafe extern "C" fn(*mut c_void) -> u32> = lib
                        .get(b"InitQHYCCD\0")
                        .map_err(|e| format!("InitQHYCCD symbol missing: {}", e))?;
                    let set_bits: Symbol<unsafe extern "C" fn(*mut c_void, u32) -> u32> = lib
                        .get(b"SetQHYCCDBitsMode\0")
                        .map_err(|e| format!("SetQHYCCDBitsMode symbol missing: {}", e))?;
                    let set_res: Symbol<unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32) -> u32> = lib
                        .get(b"SetQHYCCDResolution\0")
                        .map_err(|e| format!("SetQHYCCDResolution symbol missing: {}", e))?;
                    let begin_live: Symbol<unsafe extern "C" fn(*mut c_void) -> u32> = lib
                        .get(b"BeginQHYCCDLive\0")
                        .map_err(|e| format!("BeginQHYCCDLive symbol missing: {}", e))?;

                    let h = open_fn(c_id.as_ptr());
                    if h.is_null() {
                        return Err(format!("QHYCCD OpenQHYCCD({}) returned null", qhy_id));
                    }
                    let _ = set_mode(h, 1); // 1 = live video stream mode
                    let _ = init_fn(h);
                    let _ = set_bits(h, if cs.bit_depth() > 8 { 16 } else { 8 });
                    let _ = set_res(h, roi.x, roi.y, eff_w, eff_h);
                    let rc = begin_live(h);
                    if rc != 0 {
                        return Err(format!("QHYCCD BeginQHYCCDLive failed (code {})", rc));
                    }
                    SdkHandle::Qhy { handle: h }
                }
            }
            ConnectionType::SdkToupTek => {
                let tt_id = cam.id.strip_prefix("sdk:touptek:").unwrap_or("");
                let c_id = CString::new(tt_id).ok();
                unsafe {
                    let open_fn: Symbol<unsafe extern "C" fn(*const c_char) -> *mut c_void> = lib
                        .get(b"Toupcam_Open\0")
                        .map_err(|e| format!("Toupcam_Open symbol missing: {}", e))?;
                    let h = open_fn(c_id.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null()));
                    if h.is_null() {
                        return Err(format!("Toupcam_Open({}) returned null", tt_id));
                    }
                    if let Ok(put_roi) = lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, c_uint, c_uint, c_uint, c_uint) -> c_int>>(b"Toupcam_put_Roi\0") {
                        let _ = put_roi(h, roi.x, roi.y, eff_w, eff_h);
                    }
                    if let Ok(start_pull) = lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> c_int>>(b"Toupcam_StartPullModeWithCallback\0") {
                        let _ = start_pull(h, std::ptr::null(), std::ptr::null_mut());
                    }
                    SdkHandle::ToupTek { handle: h }
                }
            }
            other => {
                return Err(format!("Unsupported SDK connection type {:?}", other));
            }
        };

        let mut stream = Self {
            lib,
            handle,
            width: eff_w,
            height: eff_h,
            roi_x: roi.x,
            roi_y: roi.y,
            binning: bin,
            color_space: cs,
            native_bayer: cam.native_bayer,
            max_width: cam.max_width,
            max_height: cam.max_height,
            buf,
            seq: 0,
            last_exp_us: -1.0,
            last_gain: -1.0,
            last_offset: -999.0,
        };
        stream.sync_controls(controls);
        Ok(stream)
    }

    /// Push live exposure, gain, offset, and ROI changes directly over vendor C-ABI calls.
    pub fn sync_controls(&mut self, controls: &CameraControls) {
        let exp_changed = (controls.exposure_us - self.last_exp_us).abs() > 1.0;
        let gain_changed = (controls.gain - self.last_gain).abs() > 0.25;
        let offset_changed = (controls.offset - self.last_offset).abs() > 0.5;
        let roi = controls.roi.clamped(self.max_width, self.max_height);
        let bin = controls.binning.clamp(1, 4);
        let eff_w = ((roi.width / bin) & !7).max(64);
        let eff_h = ((roi.height / bin) & !1).max(64);
        let roi_changed =
            eff_w != self.width || eff_h != self.height || roi.x != self.roi_x || roi.y != self.roi_y || bin != self.binning;

        unsafe {
            match self.handle {
                SdkHandle::Zwo { camera_id } => {
                    if let Ok(set_ctrl) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int, c_int, c_long, c_int) -> c_int>>(b"ASISetControlValue\0") {
                        if gain_changed {
                            let _ = set_ctrl(camera_id, 0, controls.gain.round() as c_long, 0);
                        }
                        if exp_changed {
                            let _ = set_ctrl(camera_id, 1, controls.exposure_us.round() as c_long, 0);
                        }
                        if offset_changed {
                            let _ = set_ctrl(camera_id, 5, controls.offset.round() as c_long, 0);
                        }
                    }
                    if roi_changed {
                        if let (Ok(stop_fn), Ok(set_roi), Ok(set_pos), Ok(start_fn)) = (
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"ASIStopVideoCapture\0"),
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_int) -> c_int>>(b"ASISetROIFormat\0"),
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int, c_int, c_int) -> c_int>>(b"ASISetStartPos\0"),
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"ASIStartVideoCapture\0"),
                        ) {
                            let asi_type = match self.color_space {
                                ColorSpace::Rgb24 => 1,
                                ColorSpace::Raw16 | ColorSpace::Mono16 => 2,
                                _ => 0,
                            };
                            let _ = stop_fn(camera_id);
                            let _ = set_roi(camera_id, eff_w as c_int, eff_h as c_int, bin as c_int, asi_type);
                            let _ = set_pos(camera_id, (roi.x / bin) as c_int, (roi.y / bin) as c_int);
                            let _ = start_fn(camera_id);
                            self.resize_buf(eff_w, eff_h, roi.x, roi.y, bin);
                        }
                    }
                }
                SdkHandle::Svbony { camera_id } => {
                    if let Ok(set_ctrl) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int, c_int, c_long, c_int) -> c_int>>(b"SVBSetControlValue\0") {
                        if gain_changed {
                            let _ = set_ctrl(camera_id, 0, controls.gain.round() as c_long, 0);
                        }
                        if exp_changed {
                            let _ = set_ctrl(camera_id, 1, controls.exposure_us.round() as c_long, 0);
                        }
                        if offset_changed {
                            let _ = set_ctrl(camera_id, 8, controls.offset.round() as c_long, 0);
                        }
                    }
                    if roi_changed {
                        if let (Ok(stop_fn), Ok(set_roi), Ok(start_fn)) = (
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"SVBStopVideoCapture\0"),
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_int, c_int) -> c_int>>(b"SVBSetROIFormat\0"),
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"SVBStartVideoCapture\0"),
                        ) {
                            let _ = stop_fn(camera_id);
                            let _ = set_roi(
                                camera_id,
                                (roi.x / bin) as c_int,
                                (roi.y / bin) as c_int,
                                eff_w as c_int,
                                eff_h as c_int,
                                bin as c_int,
                            );
                            let _ = start_fn(camera_id);
                            self.resize_buf(eff_w, eff_h, roi.x, roi.y, bin);
                        }
                    }
                }
                SdkHandle::PlayerOne { camera_id } => {
                    if let Ok(set_cfg) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int, c_int, PoaConfigValueC, c_int) -> c_int>>(b"POASetConfig\0") {
                        if exp_changed {
                            let _ = set_cfg(camera_id, 0, PoaConfigValueC { int_val: controls.exposure_us.round() as c_long }, 0);
                        }
                        if gain_changed {
                            let _ = set_cfg(camera_id, 1, PoaConfigValueC { int_val: controls.gain.round() as c_long }, 0);
                        }
                        if offset_changed {
                            let _ = set_cfg(camera_id, 13, PoaConfigValueC { int_val: controls.offset.round() as c_long }, 0);
                        }
                    }
                    if roi_changed {
                        if let (Ok(stop_fn), Ok(set_sz), Ok(set_pos), Ok(start_fn)) = (
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"POAStopExposure\0"),
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int, c_int, c_int) -> c_int>>(b"POASetImageSize\0"),
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int, c_int, c_int) -> c_int>>(b"POASetImageStartPos\0"),
                            self.lib.get::<Symbol<unsafe extern "C" fn(c_int, c_int) -> c_int>>(b"POAStartExposure\0"),
                        ) {
                            let _ = stop_fn(camera_id);
                            let _ = set_sz(camera_id, eff_w as c_int, eff_h as c_int);
                            let _ = set_pos(camera_id, roi.x as c_int, roi.y as c_int);
                            let _ = start_fn(camera_id, 0);
                            self.resize_buf(eff_w, eff_h, roi.x, roi.y, bin);
                        }
                    }
                }
                SdkHandle::Qhy { handle } => {
                    if let Ok(set_param) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, c_int, c_double) -> u32>>(b"SetQHYCCDParam\0") {
                        if gain_changed {
                            let _ = set_param(handle, 6, controls.gain as c_double);
                        }
                        if offset_changed {
                            let _ = set_param(handle, 7, controls.offset as c_double);
                        }
                        if exp_changed {
                            let _ = set_param(handle, 8, controls.exposure_us as c_double);
                        }
                    }
                    if roi_changed {
                        if let (Ok(stop_fn), Ok(set_res), Ok(start_fn)) = (
                            self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void) -> u32>>(b"StopQHYCCDLive\0"),
                            self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32) -> u32>>(b"SetQHYCCDResolution\0"),
                            self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void) -> u32>>(b"BeginQHYCCDLive\0"),
                        ) {
                            let _ = stop_fn(handle);
                            let _ = set_res(handle, roi.x, roi.y, eff_w, eff_h);
                            let _ = start_fn(handle);
                            self.resize_buf(eff_w, eff_h, roi.x, roi.y, bin);
                        }
                    }
                }
                SdkHandle::ToupTek { handle } => {
                    if exp_changed {
                        if let Ok(put_exp) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, c_uint) -> c_int>>(b"Toupcam_put_ExpoTime\0") {
                            let _ = put_exp(handle, controls.exposure_us.clamp(100.0, 600_000_000.0) as c_uint);
                        }
                    }
                    if gain_changed {
                        if let Ok(put_gain) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, c_ushort) -> c_int>>(b"Toupcam_put_ExpoAGain\0") {
                            let _ = put_gain(handle, (controls.gain.clamp(100.0, 5000.0)) as c_ushort);
                        }
                    }
                    if roi_changed {
                        if let Ok(put_roi) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, c_uint, c_uint, c_uint, c_uint) -> c_int>>(b"Toupcam_put_Roi\0") {
                            let _ = put_roi(handle, roi.x, roi.y, eff_w, eff_h);
                            self.resize_buf(eff_w, eff_h, roi.x, roi.y, bin);
                        }
                    }
                }
            }
        }

        self.last_exp_us = controls.exposure_us;
        self.last_gain = controls.gain;
        self.last_offset = controls.offset;
    }

    fn resize_buf(&mut self, w: u32, h: u32, rx: u32, ry: u32, bin: u32) {
        self.width = w;
        self.height = h;
        self.roi_x = rx;
        self.roi_y = ry;
        self.binning = bin;
        let bpp = self.color_space.bytes_per_pixel_approx();
        self.buf.resize((w as usize) * (h as usize) * bpp, 0);
    }

    /// Grab the next high-FPS raw frame directly from the native vendor SDK buffer.
    pub fn next_frame(&mut self, controls: &CameraControls) -> Option<RawFrame> {
        let timeout_ms = ((controls.exposure_us / 1000.0) as c_int * 2 + 500).clamp(150, 5000);
        let mut temp_c: Option<f32> = None;

        let got = unsafe {
            match self.handle {
                SdkHandle::Zwo { camera_id } => {
                    let ok = if let Ok(get_vid) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int, *mut c_uchar, c_long, c_int) -> c_int>>(b"ASIGetVideoData\0") {
                        get_vid(camera_id, self.buf.as_mut_ptr(), self.buf.len() as c_long, timeout_ms) == 0
                    } else {
                        false
                    };
                    if ok && self.seq % 30 == 0 {
                        if let Ok(get_ctrl) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int, c_int, *mut c_long, *mut c_int) -> c_int>>(b"ASIGetControlValue\0") {
                            let mut t10: c_long = 0;
                            let mut auto: c_int = 0;
                            if get_ctrl(camera_id, 8, &mut t10, &mut auto) == 0 {
                                temp_c = Some(t10 as f32 / 10.0);
                            }
                        }
                    }
                    ok
                }
                SdkHandle::Svbony { camera_id } => {
                    if let Ok(get_vid) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int, *mut c_uchar, c_long, c_int) -> c_int>>(b"SVBGetVideoData\0") {
                        get_vid(camera_id, self.buf.as_mut_ptr(), self.buf.len() as c_long, timeout_ms) == 0
                    } else {
                        false
                    }
                }
                SdkHandle::PlayerOne { camera_id } => {
                    if let Ok(get_img) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int, *mut c_uchar, c_long, c_int) -> c_int>>(b"POAGetImageData\0") {
                        get_img(camera_id, self.buf.as_mut_ptr(), self.buf.len() as c_long, timeout_ms) == 0
                    } else {
                        false
                    }
                }
                SdkHandle::Qhy { handle } => {
                    if let Ok(get_live) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32, *mut u32, *mut u32, *mut c_uchar) -> u32>>(b"GetQHYCCDLiveFrame\0") {
                        let (mut w, mut h, mut bpp, mut ch) = (0u32, 0u32, 0u32, 0u32);
                        let rc = get_live(handle, &mut w, &mut h, &mut bpp, &mut ch, self.buf.as_mut_ptr());
                        if rc == 0 && w > 0 && h > 0 {
                            self.width = w;
                            self.height = h;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                SdkHandle::ToupTek { handle } => {
                    if let Ok(pull_v2) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, *mut c_void) -> c_int>>(b"Toupcam_PullImageV2\0") {
                        let bits = (self.color_space.bytes_per_pixel_approx() * 8) as c_int;
                        pull_v2(handle, self.buf.as_mut_ptr() as *mut c_void, bits, std::ptr::null_mut()) >= 0
                    } else {
                        false
                    }
                }
            }
        };

        if !got {
            return None;
        }

        self.seq += 1;
        Some(RawFrame {
            width: self.width,
            height: self.height,
            color_space: self.color_space,
            native_bayer: self.native_bayer,
            timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
            data: self.buf.clone(),
            exposure_us: controls.exposure_us,
            gain: controls.gain,
            sensor_temp_c: temp_c,
            seq_num: self.seq,
        })
    }
}

impl Drop for SdkStream {
    fn drop(&mut self) {
        unsafe {
            match self.handle {
                SdkHandle::Zwo { camera_id } => {
                    if let Ok(f) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"ASIStopVideoCapture\0") {
                        let _ = f(camera_id);
                    }
                    if let Ok(f) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"ASICloseCamera\0") {
                        let _ = f(camera_id);
                    }
                }
                SdkHandle::Svbony { camera_id } => {
                    if let Ok(f) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"SVBStopVideoCapture\0") {
                        let _ = f(camera_id);
                    }
                    if let Ok(f) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"SVBCloseCamera\0") {
                        let _ = f(camera_id);
                    }
                }
                SdkHandle::PlayerOne { camera_id } => {
                    if let Ok(f) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"POAStopExposure\0") {
                        let _ = f(camera_id);
                    }
                    if let Ok(f) = self.lib.get::<Symbol<unsafe extern "C" fn(c_int) -> c_int>>(b"POACloseCamera\0") {
                        let _ = f(camera_id);
                    }
                }
                SdkHandle::Qhy { handle } => {
                    if let Ok(f) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void) -> u32>>(b"StopQHYCCDLive\0") {
                        let _ = f(handle);
                    }
                    if let Ok(f) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void) -> u32>>(b"CloseQHYCCD\0") {
                        let _ = f(handle);
                    }
                }
                SdkHandle::ToupTek { handle } => {
                    if let Ok(f) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void) -> c_int>>(b"Toupcam_Stop\0") {
                        let _ = f(handle);
                    }
                    if let Ok(f) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void)>>(b"Toupcam_Close\0") {
                        f(handle);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sdk_loader_probes_all_five_vendors_without_crashing() {
        let dirs = sdk_search_directories();
        assert!(dirs.iter().any(|d| d.ends_with("sdks")));
        assert!(dirs.iter().any(|d| d == &PathBuf::from("/usr/lib")));
        assert!(dirs.iter().any(|d| d == &PathBuf::from("/usr/local/lib")));
        assert!(dirs.iter().any(|d| d == &PathBuf::from("/usr/lib/x86_64-linux-gnu")));

        let (_cams, statuses) = probe_native_sdks();
        assert_eq!(statuses.len(), 5);
        let names: Vec<&str> = statuses.iter().map(|s| s.so_name).collect();
        assert_eq!(
            names,
            vec![
                "libASICamera2.so",
                "libSVBCameraSDK.so",
                "libPlayerOneCamera.so",
                "libqhyccd.so",
                "libtoupcam.so",
            ]
        );
    }
}
