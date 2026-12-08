use crate::types::{
    BayerPattern, CameraInfo, ColorSpace, ConnectionType, DslrControls, HardwareCapabilities,
    RawFrame,
};
use chrono::Utc;
use libloading::{Library, Symbol};
use std::ffi::{CStr, CString};
use std::fs;
use std::io::Read;
use std::os::raw::{c_char, c_int, c_uint, c_ulong, c_void};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::thread;
use std::time::Duration;

// Standard libgphoto2 return codes
const GP_OK: c_int = 0;
const GP_ERROR_IO_USB_CLAIM: c_int = -53;
const GP_ERROR_IO_LOCK: c_int = -60;
const GP_ERROR_CAMERA_BUSY: c_int = -110;
const GP_CAPTURE_IMAGE: c_int = 0;
const GP_FILE_TYPE_NORMAL: c_int = 1;

// Linux USBFS ioctl constants (x86_64)
const USBDEVFS_BULK: c_ulong = 0xC018_5502;
const USBDEVFS_CLAIMINTERFACE: c_ulong = 0x8004_550F;
const USBDEVFS_RELEASEINTERFACE: c_ulong = 0x8004_5510;

// PTP / Canon EOS Opcodes
const PTP_TYPE_CMD: u16 = 1;
const PTP_TYPE_DATA: u16 = 2;
const PTP_TYPE_RESP: u16 = 3;

const PTP_OP_GET_DEVICE_INFO: u16 = 0x1001;
const PTP_OP_OPEN_SESSION: u16 = 0x1002;
const PTP_OP_CLOSE_SESSION: u16 = 0x1003;
const PTP_OP_GET_OBJECT: u16 = 0x1009;
const PTP_OP_INITIATE_CAPTURE: u16 = 0x100E;

const EOS_OP_SET_PROP_EX: u16 = 0x9110;
const EOS_OP_SET_REMOTE_MODE: u16 = 0x9114;
const EOS_OP_SET_EVENT_MODE: u16 = 0x9115;
const EOS_OP_GET_EVENT: u16 = 0x9116;
const EOS_OP_REMOTE_RELEASE_ON: u16 = 0x9128;
const EOS_OP_REMOTE_RELEASE_OFF: u16 = 0x9129;
const EOS_OP_GET_VIEWFINDER_DATA: u16 = 0x9153;

const EOS_PROP_APERTURE: u32 = 0xD101;
const EOS_PROP_SHUTTER: u32 = 0xD102;
const EOS_PROP_ISO: u32 = 0xD103;
const EOS_PROP_WB: u32 = 0xD109;
const EOS_PROP_EVF_OUTPUT: u32 = 0xD1B0;

#[repr(C)]
struct UsbBulkTransfer {
    ep: c_uint,
    len: c_uint,
    timeout: c_uint,
    data: *mut c_void,
}

#[repr(C)]
struct CameraFilePathC {
    name: [c_char; 128],
    folder: [c_char; 1024],
}

#[derive(Debug, Clone)]
pub struct DslrBackendStatus {
    pub libgphoto2_loaded: bool,
    pub libgphoto2_path: Option<String>,
    pub cli_available: bool,
    pub cli_path: Option<String>,
    pub native_ptp_available: bool,
    pub detected_count: usize,
    pub detected_models: Vec<String>,
    pub usb_sysfs_dslrs: Vec<String>,
    pub library_line: String,
    pub status_msg: String,
    pub usb_busy_warning: Option<String>,
}

impl Default for DslrBackendStatus {
    fn default() -> Self {
        Self {
            libgphoto2_loaded: false,
            libgphoto2_path: None,
            cli_available: false,
            cli_path: None,
            native_ptp_available: true,
            detected_count: 0,
            detected_models: Vec::new(),
            usb_sysfs_dslrs: Vec::new(),
            library_line: "libgphoto2 not checked".into(),
            status_msg: "Ready — click Refresh to scan USB DSLRs".into(),
            usb_busy_warning: None,
        }
    }
}

#[derive(Debug, Clone)]
struct SysfsUsbPtpDevice {
    vid: String,
    pid: String,
    bus: u32,
    dev: u32,
    dev_path: String,
    product: String,
    ep_out: u8,
    ep_in: u8,
}

/// Dynamically probe libgphoto2 on the host Linux system without linking at compile time.
/// Keeps the loaded `Library` handle alive for the entire process lifetime (never calls `dlclose`).
fn load_libgphoto2() -> Option<(&'static Library, String)> {
    static LOADED_GPHOTO: std::sync::OnceLock<std::sync::Mutex<Option<(&'static Library, String)>>> =
        std::sync::OnceLock::new();
    let mtx = LOADED_GPHOTO.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = mtx.lock().unwrap();
    if let Some((lib, ref path)) = *guard {
        return Some((lib, path.clone()));
    }
    let candidates = [
        "libgphoto2.so.6",
        "libgphoto2.so",
        "/usr/lib/x86_64-linux-gnu/libgphoto2.so.6",
        "/usr/lib/x86_64-linux-gnu/libgphoto2.so",
        "/usr/lib64/libgphoto2.so.6",
        "/usr/lib64/libgphoto2.so",
        "/usr/lib/libgphoto2.so.6",
        "/usr/lib/libgphoto2.so",
        "/usr/local/lib/libgphoto2.so.6",
    ];
    for c in candidates {
        if let Ok(lib) = unsafe { Library::new(c) } {
            let leaked: &'static Library = Box::leak(Box::new(lib));
            let p = c.to_string();
            *guard = Some((leaked, p.clone()));
            return Some((leaked, p));
        }
    }
    None
}

fn find_gphoto2_cli() -> Option<String> {
    for bin in ["gphoto2", "/usr/bin/gphoto2", "/usr/local/bin/gphoto2"] {
        if Command::new(bin)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Some(bin.to_string());
        }
    }
    None
}

/// Scan Linux `/sys/bus/usb/devices/*` for USB PTP (Still Image Class 0x06) DSLRs
/// such as Canon EOS Rebel T5 / 1200D (`04a9:327f`), Nikon (`04b0`), Sony (`054c`), etc.
fn scan_sysfs_ptp_dslrs() -> Vec<SysfsUsbPtpDevice> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") else {
        return found;
    };
    for ent in entries.flatten() {
        let dir = ent.path();
        let Ok(vid) = fs::read_to_string(dir.join("idVendor")) else { continue };
        let vid = vid.trim().to_lowercase();
        if !matches!(vid.as_str(), "04a9" | "04b0" | "054c" | "04cb" | "0a17" | "07b4") {
            continue;
        }
        let pid = fs::read_to_string(dir.join("idProduct"))
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_default();
        let Ok(bus) = fs::read_to_string(dir.join("busnum")).and_then(|s| {
            s.trim().parse::<u32>().map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, ""))
        }) else {
            continue;
        };
        let Ok(dev) = fs::read_to_string(dir.join("devnum")).and_then(|s| {
            s.trim().parse::<u32>().map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, ""))
        }) else {
            continue;
        };
        let product = fs::read_to_string(dir.join("product"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| format!("USB Camera {}:{}", vid, pid));

        // Find interface 0 (or any child interface with bInterfaceClass == 06 = PTP Still Image)
        let mut is_ptp = false;
        let mut ep_out = 0x02u8;
        let mut ep_in = 0x81u8;
        if let Ok(sub) = fs::read_dir(&dir) {
            for s in sub.flatten() {
                let sp = s.path();
                if let Ok(cls) = fs::read_to_string(sp.join("bInterfaceClass")) {
                    if cls.trim() == "06" {
                        is_ptp = true;
                        if let Ok(eps) = fs::read_dir(&sp) {
                            for ep in eps.flatten() {
                                let ep_name = ep.file_name().to_string_lossy().to_string();
                                if !ep_name.starts_with("ep_") {
                                    continue;
                                }
                                let ep_path = ep.path();
                                let etype = fs::read_to_string(ep_path.join("type")).unwrap_or_default();
                                if etype.trim().eq_ignore_ascii_case("Bulk") {
                                    if let Ok(addr_s) = fs::read_to_string(ep_path.join("bEndpointAddress")) {
                                        if let Ok(addr) = u8::from_str_radix(addr_s.trim(), 16) {
                                            if (addr & 0x80) != 0 {
                                                ep_in = addr;
                                            } else {
                                                ep_out = addr;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        break;
                    }
                }
            }
        }
        if !is_ptp {
            continue;
        }

        let dev_path = format!("/dev/bus/usb/{:03}/{:03}", bus, dev);
        found.push(SysfsUsbPtpDevice {
            vid,
            pid,
            bus,
            dev,
            dev_path,
            product,
            ep_out,
            ep_in,
        });
    }
    found
}

/// Probe a USB PTP device with a safe, read-only `GetDeviceInfo` (`0x1001`) query to obtain
/// the exact camera model name (e.g. `"Canon EOS REBEL T5"`) and check for GVFS USB lock.
fn probe_usbfs_ptp_model(dev: &SysfsUsbPtpDevice) -> Result<String, (bool, String)> {
    let cpath = CString::new(dev.dev_path.clone()).map_err(|e| (false, e.to_string()))?;
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR) };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        let busy = err.raw_os_error() == Some(libc::EBUSY);
        return Err((busy, format!("Cannot open {}: {}", dev.dev_path, err)));
    }
    let mut iface: c_int = 0;
    if unsafe { libc::ioctl(fd, USBDEVFS_CLAIMINTERFACE as _, &mut iface) } < 0 {
        let err = std::io::Error::last_os_error();
        let busy = err.raw_os_error() == Some(libc::EBUSY);
        unsafe { libc::close(fd) };
        return Err((busy, format!("{}", err)));
    }

    let model = {
        let mut tx = 1u32;
        match usbfs_ptp_transaction(fd, dev.ep_out, dev.ep_in, PTP_OP_GET_DEVICE_INFO, &[], None, &mut tx) {
            Ok((_code, data)) => parse_ptp_device_info_model(&data).unwrap_or_else(|| dev.product.clone()),
            Err(_) => dev.product.clone(),
        }
    };

    unsafe {
        libc::ioctl(fd, USBDEVFS_RELEASEINTERFACE as _, &mut iface);
        libc::close(fd);
    }
    Ok(model)
}

fn parse_ptp_device_info_model(data: &[u8]) -> Option<String> {
    // Extract UTF-16LE strings from PTP DeviceInfo dataset: [Manufacturer, Model, Version, Serial]
    let mut strings = Vec::new();
    let mut i = 0usize;
    while i + 2 <= data.len() {
        let ch = u16::from_le_bytes([data[i], data[i + 1]]);
        if (0x20..=0x7E).contains(&ch) {
            let mut s = String::new();
            let mut j = i;
            while j + 2 <= data.len() {
                let c = u16::from_le_bytes([data[j], data[j + 1]]);
                if (0x20..=0x7E).contains(&c) {
                    s.push(c as u8 as char);
                    j += 2;
                } else {
                    break;
                }
            }
            if s.len() >= 4 {
                strings.push(s);
            }
            i = j + 2;
        } else {
            i += 1;
        }
    }
    strings
        .iter()
        .find(|s| s.contains("EOS") || s.contains("Rebel") || s.contains("REBEL") || s.contains("Nikon") || s.contains("ILCE"))
        .cloned()
        .or_else(|| strings.get(1).cloned())
        .or_else(|| strings.first().cloned())
}

fn usbfs_bulk_out(fd: c_int, ep: u8, payload: &[u8], timeout_ms: u32) -> Result<(), String> {
    let mut buf = payload.to_vec();
    let mut bt = UsbBulkTransfer {
        ep: ep as c_uint,
        len: buf.len() as c_uint,
        timeout: timeout_ms,
        data: buf.as_mut_ptr() as *mut c_void,
    };
    let rc = unsafe { libc::ioctl(fd, USBDEVFS_BULK as _, &mut bt) };
    if rc < 0 {
        return Err(format!("USB bulk OUT failed: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

fn usbfs_bulk_in(fd: c_int, ep: u8, max_len: usize, timeout_ms: u32) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; max_len];
    let mut bt = UsbBulkTransfer {
        ep: ep as c_uint,
        len: max_len as c_uint,
        timeout: timeout_ms,
        data: buf.as_mut_ptr() as *mut c_void,
    };
    let n = unsafe { libc::ioctl(fd, USBDEVFS_BULK as _, &mut bt) };
    if n < 0 {
        return Err(format!("USB bulk IN failed: {}", std::io::Error::last_os_error()));
    }
    buf.truncate(n as usize);
    Ok(buf)
}

/// Execute a complete USB PTP command -> optional data OUT/IN -> response container transaction.
fn usbfs_ptp_transaction(
    fd: c_int,
    ep_out: u8,
    ep_in: u8,
    opcode: u16,
    params: &[u32],
    data_out: Option<&[u8]>,
    tx_id: &mut u32,
) -> Result<(u16, Vec<u8>), String> {
    let tid = *tx_id;
    *tx_id = tx_id.wrapping_add(1).max(1);

    let cmd_len = (12 + params.len() * 4) as u32;
    let mut cmd = Vec::with_capacity(cmd_len as usize);
    cmd.extend_from_slice(&cmd_len.to_le_bytes());
    cmd.extend_from_slice(&PTP_TYPE_CMD.to_le_bytes());
    cmd.extend_from_slice(&opcode.to_le_bytes());
    cmd.extend_from_slice(&tid.to_le_bytes());
    for &p in params {
        cmd.extend_from_slice(&p.to_le_bytes());
    }
    usbfs_bulk_out(fd, ep_out, &cmd, 2500)?;

    if let Some(payload) = data_out {
        let dlen = (12 + payload.len()) as u32;
        let mut dcont = Vec::with_capacity(dlen as usize);
        dcont.extend_from_slice(&dlen.to_le_bytes());
        dcont.extend_from_slice(&PTP_TYPE_DATA.to_le_bytes());
        dcont.extend_from_slice(&opcode.to_le_bytes());
        dcont.extend_from_slice(&tid.to_le_bytes());
        dcont.extend_from_slice(payload);
        usbfs_bulk_out(fd, ep_out, &dcont, 2500)?;
    }

    let mut data_in = Vec::new();
    let resp_code: u16;
    loop {
        let first = usbfs_bulk_in(fd, ep_in, 65536, 3000)?;
        if first.len() < 12 {
            return Err("Truncated PTP USB response".into());
        }
        let total_len = u32::from_le_bytes(first[0..4].try_into().unwrap()) as usize;
        let ctype = u16::from_le_bytes(first[4..6].try_into().unwrap());
        let code = u16::from_le_bytes(first[6..8].try_into().unwrap());

        if ctype == PTP_TYPE_DATA {
            data_in.reserve(total_len.saturating_sub(12));
            data_in.extend_from_slice(&first[12..]);
            let mut got = first.len();
            while got < total_len {
                let rem = (total_len - got).min(262_144);
                let chunk = usbfs_bulk_in(fd, ep_in, rem, 3000)?;
                if chunk.is_empty() {
                    break;
                }
                got += chunk.len();
                data_in.extend_from_slice(&chunk);
            }
            // Now loop once more to read the trailing PTP_TYPE_RESP container
        } else if ctype == PTP_TYPE_RESP {
            resp_code = code;
            break;
        } else {
            return Err(format!("Unexpected PTP container type {}", ctype));
        }
    }

    Ok((resp_code, data_in))
}

/// Attempt to unmount GVFS gphoto2 auto-mount via `gio mount -s gphoto2` when requested by the user.
pub fn release_gvfs_gphoto2() -> String {
    match Command::new("gio").args(["mount", "-s", "gphoto2"]).output() {
        Ok(out) if out.status.success() => "Released GVFS gphoto2 mount — rescanning cameras.".into(),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if err.is_empty() {
                "gio mount -s gphoto2 completed — rescanning cameras.".into()
            } else {
                format!("gio mount -s gphoto2: {}", err)
            }
        }
        Err(_) => "Run `gio mount -s gphoto2` in a terminal to release Linux GVFS USB lock.".into(),
    }
}

pub fn format_usb_busy_help(detail: &str) -> String {
    format!(
        "USB busy — run `gio mount -s gphoto2` (Linux GVFS auto-mounted the camera: {})",
        detail
    )
}

fn is_usb_busy_err(code: c_int) -> bool {
    code == GP_ERROR_IO_USB_CLAIM || code == GP_ERROR_IO_LOCK || code == GP_ERROR_CAMERA_BUSY
}

pub fn parse_gphoto2_autodetect_output(stdout: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Model") || trimmed.starts_with("---") {
            continue;
        }
        let port_idx = trimmed.rfind("usb:").or_else(|| trimmed.rfind("ptpip:"));
        if let Some(pos) = port_idx {
            let model = trimmed[..pos].trim().to_string();
            let port = trimmed[pos..].trim().to_string();
            if !model.is_empty() && !port.is_empty() {
                out.push((model, port));
            }
        }
    }
    out
}

/// Auto-detect connected USB DSLRs (Canon EOS Rebel T5 / 1200D, Nikon, Sony, etc.)
/// across 3 tiers:
///   1) Native `libgphoto2.so.6` dynamic library
///   2) `gphoto2 --auto-detect` CLI fallback
///   3) Built-in Pure-Rust Linux USBFS PTP / Canon EOS driver (works even inside Flatpak without libgphoto2!)
pub fn enumerate_dslr_cameras() -> (Vec<CameraInfo>, DslrBackendStatus) {
    let mut cams = Vec::new();
    let mut status = DslrBackendStatus::default();
    status.cli_path = find_gphoto2_cli();
    status.cli_available = status.cli_path.is_some();
    let sysfs_ptp = scan_sysfs_ptp_dslrs();
    status.usb_sysfs_dslrs = sysfs_ptp
        .iter()
        .map(|d| format!("{} ({}:{})", d.product, d.vid, d.pid))
        .collect();

    // Tier 1: Native libgphoto2.so.6 direct C ABI detection
    if let Some((lib, lib_path)) = load_libgphoto2() {
        status.libgphoto2_loaded = true;
        status.libgphoto2_path = Some(lib_path);
        unsafe {
            let ctx_new: Result<Symbol<unsafe extern "C" fn() -> *mut c_void>, _> =
                lib.get(b"gp_context_new\0");
            let ctx_unref: Result<Symbol<unsafe extern "C" fn(*mut c_void)>, _> =
                lib.get(b"gp_context_unref\0");
            let list_new: Result<Symbol<unsafe extern "C" fn(*mut *mut c_void) -> c_int>, _> =
                lib.get(b"gp_list_new\0");
            let list_free: Result<Symbol<unsafe extern "C" fn(*mut c_void) -> c_int>, _> =
                lib.get(b"gp_list_free\0");
            let list_count: Result<Symbol<unsafe extern "C" fn(*mut c_void) -> c_int>, _> =
                lib.get(b"gp_list_count\0");
            let list_name: Result<
                Symbol<unsafe extern "C" fn(*mut c_void, c_int, *mut *const c_char) -> c_int>,
                _,
            > = lib.get(b"gp_list_get_name\0");
            let list_val: Result<
                Symbol<unsafe extern "C" fn(*mut c_void, c_int, *mut *const c_char) -> c_int>,
                _,
            > = lib.get(b"gp_list_get_value\0");
            let autodetect: Result<
                Symbol<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
                _,
            > = lib.get(b"gp_camera_autodetect\0");

            if let (
                Ok(ctx_new),
                Ok(ctx_unref),
                Ok(list_new),
                Ok(list_free),
                Ok(list_count),
                Ok(list_name),
                Ok(list_val),
                Ok(autodetect),
            ) = (
                ctx_new, ctx_unref, list_new, list_free, list_count, list_name, list_val,
                autodetect,
            ) {
                let ctx = ctx_new();
                let mut list: *mut c_void = ptr::null_mut();
                if list_new(&mut list) == GP_OK && !list.is_null() {
                    let rc = autodetect(list, ctx);
                    if rc >= 0 {
                        let n = list_count(list).max(0);
                        for i in 0..n {
                            let mut nm_ptr: *const c_char = ptr::null();
                            let mut port_ptr: *const c_char = ptr::null();
                            if list_name(list, i, &mut nm_ptr) == GP_OK
                                && list_val(list, i, &mut port_ptr) == GP_OK
                                && !nm_ptr.is_null()
                                && !port_ptr.is_null()
                            {
                                let model = CStr::from_ptr(nm_ptr).to_string_lossy().to_string();
                                let port = CStr::from_ptr(port_ptr).to_string_lossy().to_string();
                                status.detected_models.push(format!("{} ({})", model, port));
                                cams.push(make_dslr_camera_info(model, port, "libgphoto2"));
                            }
                        }
                    } else if is_usb_busy_err(rc) {
                        status.usb_busy_warning = Some(format_usb_busy_help(&format!("libgphoto2 err {}", rc)));
                    }
                    list_free(list);
                }
                if !ctx.is_null() {
                    ctx_unref(ctx);
                }
            }
        }
    }

    // Tier 2: Fallback to `gphoto2 --auto-detect` CLI
    if cams.is_empty() {
        if let Some(ref cli_bin) = status.cli_path {
            if let Ok(out) = Command::new(cli_bin).arg("--auto-detect").output() {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                if stderr.contains("Could not claim")
                    || stderr.contains("gvfs")
                    || stderr.contains("busy")
                    || stderr.contains("-53")
                {
                    status.usb_busy_warning = Some(format_usb_busy_help(stderr.trim()));
                }
                for (model, port) in parse_gphoto2_autodetect_output(&stdout) {
                    status.detected_models.push(format!("{} ({})", model, port));
                    cams.push(make_dslr_camera_info(model, port, "gphoto2 CLI"));
                }
            }
        }
    }

    // Tier 3: Built-in Pure-Rust Native Linux USBFS PTP / Canon EOS enumeration!
    if cams.is_empty() {
        for dev in &sysfs_ptp {
            match probe_usbfs_ptp_model(dev) {
                Ok(model) => {
                    let port = format!(
                        "usbfs:{}|{:02x}|{:02x}",
                        dev.dev_path, dev.ep_out, dev.ep_in
                    );
                    let display_port = format!("usb:{:03},{:03}", dev.bus, dev.dev);
                    status.detected_models.push(format!("{} ({})", model, display_port));
                    cams.push(make_dslr_camera_info(model, port, "Native USB PTP"));
                }
                Err((true, detail)) => {
                    status.usb_busy_warning = Some(format_usb_busy_help(&detail));
                }
                Err((false, _detail)) => {
                    // Still report device in status below
                }
            }
        }
    }

    status.detected_count = cams.len();
    status.library_line = match (&status.libgphoto2_path, &status.cli_path) {
        (Some(lp), Some(_)) => format!("libgphoto2 loaded ({}) + gphoto2 CLI", lp),
        (Some(lp), None) => format!("libgphoto2 loaded ({})", lp),
        (None, Some(cp)) => format!("libgphoto2 not found — using {} CLI + Native USB PTP", cp),
        (None, None) => "libgphoto2 not found — using built-in Native USB PTP".into(),
    };

    status.status_msg = if let Some(ref w) = status.usb_busy_warning {
        w.clone()
    } else if !status.detected_models.is_empty() {
        format!("Detected: {}", status.detected_models.join(", "))
    } else if !status.usb_sysfs_dslrs.is_empty() {
        format!(
            "USB DSLR seen ({}) — check USB permissions or run: gio mount -s gphoto2",
            status.usb_sysfs_dslrs.join(", ")
        )
    } else {
        "No USB DSLR connected".into()
    };

    (cams, status)
}

fn make_dslr_camera_info(model: String, port: String, backend: &str) -> CameraInfo {
    let mut caps = HardwareCapabilities::default();
    caps.supported_formats = vec![ColorSpace::Mjpg, ColorSpace::Rgb24];
    caps.supported_resolutions = vec![(1056, 704), (960, 640)];
    let clean_port = port.split('|').next().unwrap_or(&port);
    CameraInfo {
        id: format!("dslr:{}", clean_port),
        name: model,
        sensor_info: format!("{} ({}) • Live View MJPEG + Still RAW/JPG", backend, clean_port),
        max_width: 1056,
        max_height: 704,
        pixel_size_um: 4.3, // Canon APS-C (e.g. EOS Rebel T5 / 1200D)
        is_color: true,
        native_bayer: BayerPattern::Rggb,
        max_bit_depth: 14,
        connection: ConnectionType::Dslr,
        device_path: Some(port),
        capabilities: caps,
        sensor_name: None,
        recommended_gain: None,
        recommended_offset: None,
    }
}

/// Active DSLR Live View session supporting:
/// 1) Native `libgphoto2.so.6`
/// 2) `gphoto2 --capture-movie --stdout` CLI
/// 3) Built-in Pure-Rust Native Linux USBFS PTP / Canon EOS Live View
pub struct DslrSession {
    port: String,
    cli_bin: Option<String>,
    native_gp: Option<NativeGphotoHandle>,
    cli_movie: Option<CliMovieStream>,
    native_ptp: Option<NativeUsbPtpHandle>,
    seq: u64,
    last_dslr_cfg: DslrControls,
    pub queried_controls: DslrControls,
}

struct NativeGphotoHandle {
    lib: &'static Library,
    ctx: *mut c_void,
    cam: *mut c_void,
}

unsafe impl Send for NativeGphotoHandle {}

impl Drop for NativeGphotoHandle {
    fn drop(&mut self) {
        unsafe {
            if let Ok(exit_fn) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>>(b"gp_camera_exit\0") {
                let _ = exit_fn(self.cam, self.ctx);
            }
            if let Ok(unref_fn) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void) -> c_int>>(b"gp_camera_unref\0") {
                let _ = unref_fn(self.cam);
            }
            if let Ok(ctx_unref) = self.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void)>>(b"gp_context_unref\0") {
                ctx_unref(self.ctx);
            }
        }
    }
}

struct CliMovieStream {
    child: Child,
    buf: Vec<u8>,
}

impl Drop for CliMovieStream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct NativeUsbPtpHandle {
    fd: c_int,
    ep_out: u8,
    ep_in: u8,
    tx_id: u32,
    live_view_on: bool,
}

impl NativeUsbPtpHandle {
    fn open(spec: &str) -> Result<Self, String> {
        let rest = spec.strip_prefix("usbfs:").unwrap_or(spec);
        let parts: Vec<&str> = rest.split('|').collect();
        let dev_path = parts[0];
        let ep_out = parts.get(1).and_then(|s| u8::from_str_radix(s, 16).ok()).unwrap_or(0x02);
        let ep_in = parts.get(2).and_then(|s| u8::from_str_radix(s, 16).ok()).unwrap_or(0x81);

        let cpath = CString::new(dev_path).map_err(|e| e.to_string())?;
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR) };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!("Cannot open USB DSLR {}: {}", dev_path, err));
        }

        let mut iface: c_int = 0;
        if unsafe { libc::ioctl(fd, USBDEVFS_CLAIMINTERFACE as _, &mut iface) } < 0 {
            let err = std::io::Error::last_os_error();
            let busy = err.raw_os_error() == Some(libc::EBUSY);
            unsafe { libc::close(fd) };
            if busy {
                return Err(format_usb_busy_help(&format!("usbfs EBUSY on {}", dev_path)));
            }
            return Err(format!("USB claim failed on {}: {}", dev_path, err));
        }

        let mut h = Self {
            fd,
            ep_out,
            ep_in,
            tx_id: 1,
            live_view_on: false,
        };

        // Open PTP session (ignore 0x201E = SessionAlreadyOpen)
        let _ = h.cmd(PTP_OP_OPEN_SESSION, &[1], None);
        // Enable Canon EOS PC remote & event mode + EVF PC Live View output
        let _ = h.cmd(EOS_OP_SET_REMOTE_MODE, &[1], None);
        let _ = h.cmd(EOS_OP_SET_EVENT_MODE, &[1], None);
        h.set_eos_prop(EOS_PROP_EVF_OUTPUT, 2); // 2 = PC Live View output
        h.live_view_on = true;
        thread::sleep(Duration::from_millis(120));
        Ok(h)
    }

    fn cmd(&mut self, op: u16, params: &[u32], data_out: Option<&[u8]>) -> Result<(u16, Vec<u8>), String> {
        usbfs_ptp_transaction(self.fd, self.ep_out, self.ep_in, op, params, data_out, &mut self.tx_id)
    }

    fn set_eos_prop(&mut self, prop_id: u32, val: u32) {
        let mut payload = [0u8; 12];
        payload[0..4].copy_from_slice(&12u32.to_le_bytes());
        payload[4..8].copy_from_slice(&prop_id.to_le_bytes());
        payload[8..12].copy_from_slice(&val.to_le_bytes());
        let _ = self.cmd(EOS_OP_SET_PROP_EX, &[], Some(&payload));
    }

    fn grab_evf_jpeg(&mut self) -> Result<Option<Vec<u8>>, String> {
        // Drain pending EOS events occasionally so camera buffer stays clear
        if self.tx_id % 15 == 0 {
            let _ = self.cmd(EOS_OP_GET_EVENT, &[], None);
        }
        let (code, data) = self.cmd(EOS_OP_GET_VIEWFINDER_DATA, &[0x0010_0000], None)?;
        if code == 0xA102 {
            // EOS ObjectNotReady — EVF frame still being read out, retry shortly
            thread::sleep(Duration::from_millis(15));
            return Ok(None);
        }
        if data.len() > 16 {
            let mut tmp = data;
            if let Some(jpeg) = extract_jpeg_from_buffer(&mut tmp) {
                return Ok(Some(jpeg));
            }
        }
        Ok(None)
    }

    fn capture_still(&mut self, output_dir: &str, target_name: &str) -> Result<PathBuf, String> {
        // Temporarily pause EVF, release shutter, wait for EOS ObjectAddedEx event, download full image
        self.set_eos_prop(EOS_PROP_EVF_OUTPUT, 0);
        thread::sleep(Duration::from_millis(80));
        let _ = self.cmd(EOS_OP_REMOTE_RELEASE_ON, &[1, 0], None);
        let _ = self.cmd(EOS_OP_REMOTE_RELEASE_ON, &[2, 0], None);
        thread::sleep(Duration::from_millis(60));
        let _ = self.cmd(EOS_OP_REMOTE_RELEASE_OFF, &[2], None);
        let _ = self.cmd(EOS_OP_REMOTE_RELEASE_OFF, &[1], None);

        // Poll EOS_GetEvent for new object handle (0xC181 = ObjectAddedEx)
        let mut obj_handle: Option<u32> = None;
        for _ in 0..35 {
            thread::sleep(Duration::from_millis(100));
            if let Ok((_, ev)) = self.cmd(EOS_OP_GET_EVENT, &[], None) {
                let mut pos = 0usize;
                while pos + 12 <= ev.len() {
                    let rec_len = u32::from_le_bytes(ev[pos..pos + 4].try_into().unwrap()) as usize;
                    let ev_type = u32::from_le_bytes(ev[pos + 4..pos + 8].try_into().unwrap());
                    if rec_len < 8 || pos + rec_len > ev.len() {
                        break;
                    }
                    if (ev_type == 0xC181 || ev_type == 0xC1A7) && rec_len >= 12 {
                        obj_handle = Some(u32::from_le_bytes(ev[pos + 8..pos + 12].try_into().unwrap()));
                        break;
                    }
                    pos += rec_len;
                }
                if obj_handle.is_some() {
                    break;
                }
            }
        }

        // Fallback standard PTP capture if EOS event didn't report handle
        if obj_handle.is_none() {
            let _ = self.cmd(PTP_OP_INITIATE_CAPTURE, &[0, 0], None);
        }

        let result = if let Some(handle) = obj_handle {
            let (_, img_bytes) = self.cmd(PTP_OP_GET_OBJECT, &[handle], None)?;
            let ext = if img_bytes.starts_with(b"II*\0") { "cr2" } else { "jpg" };
            let ts = Utc::now().format("%Y%m%d_%H%M%S");
            let dst = PathBuf::from(output_dir).join(format!("{}_{}_still.{}", ts, target_name, ext));
            fs::write(&dst, &img_bytes).map_err(|e| format!("Failed saving DSLR still: {}", e))?;
            Ok(dst)
        } else {
            Err("Shutter triggered (saved to camera SD card — set Canon image destination to PC/Host for direct download).".into())
        };

        // Re-enable PC Live View
        self.set_eos_prop(EOS_PROP_EVF_OUTPUT, 2);
        thread::sleep(Duration::from_millis(100));
        result
    }
}

impl Drop for NativeUsbPtpHandle {
    fn drop(&mut self) {
        if self.live_view_on {
            self.set_eos_prop(EOS_PROP_EVF_OUTPUT, 0);
            thread::sleep(Duration::from_millis(60));
        }
        let _ = self.cmd(EOS_OP_SET_REMOTE_MODE, &[0], None);
        let _ = self.cmd(PTP_OP_CLOSE_SESSION, &[], None);
        let mut iface: c_int = 0;
        unsafe {
            libc::ioctl(self.fd, USBDEVFS_RELEASEINTERFACE as _, &mut iface);
            libc::close(self.fd);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

impl DslrSession {
    pub fn open(port: &str) -> Result<Self, String> {
        let cli_bin = find_gphoto2_cli();

        // Direct Native Linux USBFS PTP / Canon EOS mode when detected via usbfs
        if port.starts_with("usbfs:") {
            let ptp = NativeUsbPtpHandle::open(port)?;
            let queried = DslrControls::default();
            return Ok(Self {
                port: port.to_string(),
                cli_bin,
                native_gp: None,
                cli_movie: None,
                native_ptp: Some(ptp),
                seq: 0,
                last_dslr_cfg: queried.clone(),
                queried_controls: queried,
            });
        }

        // Tier 1: Native libgphoto2
        if let Some((lib, _)) = load_libgphoto2() {
            unsafe {
                let ctx_new: Symbol<unsafe extern "C" fn() -> *mut c_void> =
                    lib.get(b"gp_context_new\0").map_err(|e| e.to_string())?;
                let cam_new: Symbol<unsafe extern "C" fn(*mut *mut c_void) -> c_int> =
                    lib.get(b"gp_camera_new\0").map_err(|e| e.to_string())?;
                let cam_init: Symbol<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int> =
                    lib.get(b"gp_camera_init\0").map_err(|e| e.to_string())?;

                let ctx = ctx_new();
                let mut cam: *mut c_void = ptr::null_mut();
                let rc = cam_new(&mut cam);
                if rc != GP_OK || cam.is_null() {
                    return Err(format!("libgphoto2 gp_camera_new failed ({})", rc));
                }
                let init_rc = cam_init(cam, ctx);
                if init_rc != GP_OK {
                    if is_usb_busy_err(init_rc) {
                        return Err(format_usb_busy_help(&format!("libgphoto2 error {}", init_rc)));
                    }
                    return Err(format!(
                        "Failed to open DSLR on {} (libgphoto2 error {}). Verify camera is ON and run `gio mount -s gphoto2`.",
                        port, init_rc
                    ));
                }
                let handle = NativeGphotoHandle { lib, ctx, cam };
                let queried = read_native_dslr_config(&handle);
                return Ok(Self {
                    port: port.to_string(),
                    cli_bin,
                    native_gp: Some(handle),
                    cli_movie: None,
                    native_ptp: None,
                    seq: 0,
                    last_dslr_cfg: queried.clone(),
                    queried_controls: queried,
                });
            }
        }

        // Tier 2: gphoto2 CLI continuous MJPEG Live View stream
        if let Some(ref bin) = cli_bin {
            let child = Command::new(bin)
                .args(["--port", port, "--capture-movie", "--stdout"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("Failed to spawn gphoto2 Live View: {}", e))?;

            let queried = DslrControls::default();
            return Ok(Self {
                port: port.to_string(),
                cli_bin,
                native_gp: None,
                cli_movie: Some(CliMovieStream { child, buf: Vec::with_capacity(256 * 1024) }),
                native_ptp: None,
                seq: 0,
                last_dslr_cfg: queried.clone(),
                queried_controls: queried,
            });
        }

        Err("Neither libgphoto2.so.6, gphoto2 CLI, nor USBFS PTP port is available.".into())
    }

    pub fn sync_controls(&mut self, cfg: &DslrControls) {
        if let Some(ref h) = self.native_gp {
            if cfg.iso != self.last_dslr_cfg.iso {
                set_native_widget_str(h, "iso", &cfg.iso);
                self.last_dslr_cfg.iso = cfg.iso.clone();
            }
            if cfg.shutter_speed != self.last_dslr_cfg.shutter_speed {
                set_native_widget_str(h, "shutterspeed", &cfg.shutter_speed);
                self.last_dslr_cfg.shutter_speed = cfg.shutter_speed.clone();
            }
            if cfg.aperture != self.last_dslr_cfg.aperture {
                set_native_widget_str(h, "aperture", &cfg.aperture);
                self.last_dslr_cfg.aperture = cfg.aperture.clone();
            }
            if cfg.white_balance != self.last_dslr_cfg.white_balance {
                set_native_widget_str(h, "whitebalance", &cfg.white_balance);
                self.last_dslr_cfg.white_balance = cfg.white_balance.clone();
            }
        } else if let Some(ref mut ptp) = self.native_ptp {
            if cfg.iso != self.last_dslr_cfg.iso {
                if let Some(code) = canon_iso_code(&cfg.iso) {
                    ptp.set_eos_prop(EOS_PROP_ISO, code);
                }
                self.last_dslr_cfg.iso = cfg.iso.clone();
            }
            if cfg.shutter_speed != self.last_dslr_cfg.shutter_speed {
                if let Some(code) = canon_shutter_code(&cfg.shutter_speed) {
                    ptp.set_eos_prop(EOS_PROP_SHUTTER, code);
                }
                self.last_dslr_cfg.shutter_speed = cfg.shutter_speed.clone();
            }
            if cfg.aperture != self.last_dslr_cfg.aperture {
                if let Some(code) = canon_aperture_code(&cfg.aperture) {
                    ptp.set_eos_prop(EOS_PROP_APERTURE, code);
                }
                self.last_dslr_cfg.aperture = cfg.aperture.clone();
            }
            if cfg.white_balance != self.last_dslr_cfg.white_balance {
                if let Some(code) = canon_wb_code(&cfg.white_balance) {
                    ptp.set_eos_prop(EOS_PROP_WB, code);
                }
                self.last_dslr_cfg.white_balance = cfg.white_balance.clone();
            }
        }
    }

    pub fn next_live_view_frame(&mut self) -> Result<Option<RawFrame>, String> {
        let jpeg_opt = if let Some(ref mut ptp) = self.native_ptp {
            ptp.grab_evf_jpeg()?
        } else if let Some(ref h) = self.native_gp {
            capture_native_preview_jpeg(h)?
        } else if let Some(ref mut cli) = self.cli_movie {
            read_next_jpeg_from_pipe(cli)?
        } else {
            None
        };

        let Some(jpeg_bytes) = jpeg_opt else {
            return Ok(None);
        };

        let mut dec = jpeg_decoder::Decoder::new(&jpeg_bytes[..]);
        let pixels = dec.decode().map_err(|e| format!("DSLR JPEG decode error: {}", e))?;
        let info = dec.info().ok_or_else(|| "Missing DSLR JPEG header info".to_string())?;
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

        self.seq += 1;
        Ok(Some(RawFrame {
            width: w,
            height: h,
            color_space: ColorSpace::Rgb24,
            native_bayer: BayerPattern::Off,
            timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
            data: rgb,
            exposure_us: parse_shutter_to_us(&self.last_dslr_cfg.shutter_speed),
            gain: self.last_dslr_cfg.iso.parse::<f32>().unwrap_or(800.0),
            sensor_temp_c: None,
            seq_num: self.seq,
        }))
    }

    pub fn capture_still(&mut self, output_dir: &str, target_name: &str) -> Result<PathBuf, String> {
        fs::create_dir_all(output_dir).map_err(|e| format!("Cannot create capture folder: {}", e))?;
        let ts = Utc::now().format("%Y%m%d_%H%M%S");

        if let Some(ref mut ptp) = self.native_ptp {
            return ptp.capture_still(output_dir, target_name);
        }

        if let Some(ref h) = self.native_gp {
            unsafe {
                let cap_fn: Symbol<
                    unsafe extern "C" fn(*mut c_void, c_int, *mut CameraFilePathC, *mut c_void) -> c_int,
                > = h.lib.get(b"gp_camera_capture\0").map_err(|e| e.to_string())?;
                let file_new: Symbol<unsafe extern "C" fn(*mut *mut c_void) -> c_int> =
                    h.lib.get(b"gp_file_new\0").map_err(|e| e.to_string())?;
                let file_get: Symbol<
                    unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, c_int, *mut c_void, *mut c_void) -> c_int,
                > = h.lib.get(b"gp_camera_file_get\0").map_err(|e| e.to_string())?;
                let file_data: Symbol<
                    unsafe extern "C" fn(*mut c_void, *mut *const c_char, *mut c_ulong) -> c_int,
                > = h.lib.get(b"gp_file_get_data_and_size\0").map_err(|e| e.to_string())?;
                let file_unref: Symbol<unsafe extern "C" fn(*mut c_void) -> c_int> =
                    h.lib.get(b"gp_file_unref\0").map_err(|e| e.to_string())?;

                let mut cpath: CameraFilePathC = std::mem::zeroed();
                let rc = cap_fn(h.cam, GP_CAPTURE_IMAGE, &mut cpath, h.ctx);
                if rc != GP_OK {
                    if is_usb_busy_err(rc) {
                        return Err(format_usb_busy_help(&format!("capture err {}", rc)));
                    }
                    return Err(format!("DSLR still capture failed (libgphoto2 error {})", rc));
                }

                let mut gp_file: *mut c_void = ptr::null_mut();
                if file_new(&mut gp_file) != GP_OK || gp_file.is_null() {
                    return Err("gp_file_new failed".into());
                }
                let grc = file_get(
                    h.cam,
                    cpath.folder.as_ptr(),
                    cpath.name.as_ptr(),
                    GP_FILE_TYPE_NORMAL,
                    gp_file,
                    h.ctx,
                );
                if grc != GP_OK {
                    file_unref(gp_file);
                    return Err(format!("DSLR file download failed ({})", grc));
                }

                let mut ptr_data: *const c_char = ptr::null();
                let mut len: c_ulong = 0;
                let drc = file_data(gp_file, &mut ptr_data, &mut len);
                let orig_name = CStr::from_ptr(cpath.name.as_ptr()).to_string_lossy().to_string();
                let ext = Path::new(&orig_name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("jpg");
                let dst = PathBuf::from(output_dir).join(format!("{}_{}_still.{}", ts, target_name, ext));

                if drc == GP_OK && !ptr_data.is_null() && len > 0 {
                    let bytes = std::slice::from_raw_parts(ptr_data as *const u8, len as usize);
                    fs::write(&dst, bytes).map_err(|e| format!("Write still failed: {}", e))?;
                }
                file_unref(gp_file);
                return Ok(dst);
            }
        }

        // CLI fallback
        self.cli_movie = None;
        let bin = self.cli_bin.as_deref().unwrap_or("gphoto2");
        let dst = PathBuf::from(output_dir).join(format!("{}_{}_still.%C", ts, target_name));
        let out = Command::new(bin)
            .args([
                "--port",
                &self.port,
                "--capture-image-and-download",
                "--filename",
                &dst.to_string_lossy(),
            ])
            .output()
            .map_err(|e| format!("gphoto2 still failed: {}", e))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            if err.contains("Could not claim") || err.contains("gvfs") || err.contains("-53") {
                return Err(format_usb_busy_help(err.trim()));
            }
            return Err(format!("gphoto2 still capture failed: {}", err.trim()));
        }
        Ok(dst)
    }
}

fn canon_iso_code(s: &str) -> Option<u32> {
    match s {
        "Auto" => Some(0x00),
        "100" => Some(0x48),
        "200" => Some(0x50),
        "400" => Some(0x58),
        "800" => Some(0x60),
        "1600" => Some(0x68),
        "3200" => Some(0x70),
        "6400" => Some(0x78),
        _ => None,
    }
}

fn canon_shutter_code(s: &str) -> Option<u32> {
    match s {
        "Bulb" => Some(0x0C),
        "30" => Some(0x10),
        "10" => Some(0x1D),
        "4" => Some(0x28),
        "2" => Some(0x30),
        "1" => Some(0x38),
        "1/2" => Some(0x40),
        "1/4" => Some(0x48),
        "1/8" => Some(0x50),
        "1/15" => Some(0x58),
        "1/30" => Some(0x60),
        "1/60" => Some(0x68),
        "1/125" => Some(0x70),
        "1/250" => Some(0x78),
        "1/500" => Some(0x80),
        "1/1000" => Some(0x88),
        "1/2000" => Some(0x90),
        "1/4000" => Some(0x98),
        _ => None,
    }
}

fn canon_aperture_code(s: &str) -> Option<u32> {
    match s {
        "1.8" => Some(0x15),
        "2.8" => Some(0x20),
        "4" => Some(0x28),
        "5.6" => Some(0x30),
        "8" => Some(0x38),
        "11" => Some(0x40),
        "16" => Some(0x48),
        _ => None,
    }
}

fn canon_wb_code(s: &str) -> Option<u32> {
    match s {
        "Auto" => Some(0),
        "Daylight" => Some(1),
        "Cloudy" => Some(2),
        "Tungsten" => Some(3),
        "Fluorescent" => Some(4),
        "Flash" => Some(5),
        "Shadow" => Some(8),
        _ => None,
    }
}

fn capture_native_preview_jpeg(h: &NativeGphotoHandle) -> Result<Option<Vec<u8>>, String> {
    unsafe {
        let file_new: Symbol<unsafe extern "C" fn(*mut *mut c_void) -> c_int> =
            h.lib.get(b"gp_file_new\0").map_err(|e| e.to_string())?;
        let cap_prev: Symbol<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> c_int> =
            h.lib.get(b"gp_camera_capture_preview\0").map_err(|e| e.to_string())?;
        let file_data: Symbol<
            unsafe extern "C" fn(*mut c_void, *mut *const c_char, *mut c_ulong) -> c_int,
        > = h.lib.get(b"gp_file_get_data_and_size\0").map_err(|e| e.to_string())?;
        let file_unref: Symbol<unsafe extern "C" fn(*mut c_void) -> c_int> =
            h.lib.get(b"gp_file_unref\0").map_err(|e| e.to_string())?;

        let mut gp_file: *mut c_void = ptr::null_mut();
        if file_new(&mut gp_file) != GP_OK || gp_file.is_null() {
            return Ok(None);
        }
        let rc = cap_prev(h.cam, gp_file, h.ctx);
        if rc != GP_OK {
            file_unref(gp_file);
            if is_usb_busy_err(rc) {
                return Err(format_usb_busy_help(&format!("preview err {}", rc)));
            }
            return Ok(None);
        }
        let mut ptr_data: *const c_char = ptr::null();
        let mut len: c_ulong = 0;
        let out = if file_data(gp_file, &mut ptr_data, &mut len) == GP_OK && !ptr_data.is_null() && len > 0 {
            Some(std::slice::from_raw_parts(ptr_data as *const u8, len as usize).to_vec())
        } else {
            None
        };
        file_unref(gp_file);
        Ok(out)
    }
}

fn read_native_dslr_config(h: &NativeGphotoHandle) -> DslrControls {
    let mut cfg = DslrControls::default();
    if let Some((cur, choices)) = get_native_widget_choices(h, "iso") {
        cfg.iso = cur;
        if !choices.is_empty() { cfg.iso_choices = choices; }
    }
    if let Some((cur, choices)) = get_native_widget_choices(h, "shutterspeed") {
        cfg.shutter_speed = cur;
        if !choices.is_empty() { cfg.shutter_choices = choices; }
    }
    if let Some((cur, choices)) = get_native_widget_choices(h, "aperture") {
        cfg.aperture = cur;
        if !choices.is_empty() { cfg.aperture_choices = choices; }
    }
    if let Some((cur, choices)) = get_native_widget_choices(h, "whitebalance") {
        cfg.white_balance = cur;
        if !choices.is_empty() { cfg.wb_choices = choices; }
    }
    cfg
}

fn get_native_widget_choices(h: &NativeGphotoHandle, widget_name: &str) -> Option<(String, Vec<String>)> {
    let cname = CString::new(widget_name).ok()?;
    unsafe {
        let get_cfg: Symbol<unsafe extern "C" fn(*mut c_void, *mut *mut c_void, *mut c_void) -> c_int> =
            h.lib.get(b"gp_camera_get_config\0").ok()?;
        let get_child: Symbol<unsafe extern "C" fn(*mut c_void, *const c_char, *mut *mut c_void) -> c_int> =
            h.lib.get(b"gp_widget_get_child_by_name\0").ok()?;
        let get_val: Symbol<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int> =
            h.lib.get(b"gp_widget_get_value\0").ok()?;
        let cnt_ch: Symbol<unsafe extern "C" fn(*mut c_void) -> c_int> =
            h.lib.get(b"gp_widget_count_choices\0").ok()?;
        let get_ch: Symbol<unsafe extern "C" fn(*mut c_void, c_int, *mut *const c_char) -> c_int> =
            h.lib.get(b"gp_widget_get_choice\0").ok()?;
        let free_w: Symbol<unsafe extern "C" fn(*mut c_void) -> c_int> =
            h.lib.get(b"gp_widget_free\0").ok()?;

        let mut root: *mut c_void = ptr::null_mut();
        if get_cfg(h.cam, &mut root, h.ctx) != GP_OK || root.is_null() {
            return None;
        }
        let mut child: *mut c_void = ptr::null_mut();
        let mut res = None;
        if get_child(root, cname.as_ptr(), &mut child) == GP_OK && !child.is_null() {
            let mut val_ptr: *const c_char = ptr::null();
            let cur = if get_val(child, &mut val_ptr as *mut _ as *mut c_void) == GP_OK && !val_ptr.is_null() {
                CStr::from_ptr(val_ptr).to_string_lossy().to_string()
            } else {
                String::new()
            };
            let n = cnt_ch(child).max(0);
            let mut choices = Vec::with_capacity(n as usize);
            for i in 0..n {
                let mut ch_ptr: *const c_char = ptr::null();
                if get_ch(child, i, &mut ch_ptr) == GP_OK && !ch_ptr.is_null() {
                    choices.push(CStr::from_ptr(ch_ptr).to_string_lossy().to_string());
                }
            }
            if !cur.is_empty() {
                res = Some((cur, choices));
            }
        }
        free_w(root);
        res
    }
}

fn set_native_widget_str(h: &NativeGphotoHandle, widget_name: &str, value: &str) {
    let (Ok(cname), Ok(cval)) = (CString::new(widget_name), CString::new(value)) else {
        return;
    };
    unsafe {
        let Ok(get_cfg) = h.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, *mut *mut c_void, *mut c_void) -> c_int>>(b"gp_camera_get_config\0") else { return };
        let Ok(set_cfg) = h.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> c_int>>(b"gp_camera_set_config\0") else { return };
        let Ok(get_child) = h.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, *const c_char, *mut *mut c_void) -> c_int>>(b"gp_widget_get_child_by_name\0") else { return };
        let Ok(set_val) = h.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int>>(b"gp_widget_set_value\0") else { return };
        let Ok(free_w) = h.lib.get::<Symbol<unsafe extern "C" fn(*mut c_void) -> c_int>>(b"gp_widget_free\0") else { return };

        let mut root: *mut c_void = ptr::null_mut();
        if get_cfg(h.cam, &mut root, h.ctx) == GP_OK && !root.is_null() {
            let mut child: *mut c_void = ptr::null_mut();
            if get_child(root, cname.as_ptr(), &mut child) == GP_OK && !child.is_null() {
                if set_val(child, cval.as_ptr() as *const c_void) == GP_OK {
                    let _ = set_cfg(h.cam, root, h.ctx);
                }
            }
            free_w(root);
        }
    }
}

fn read_next_jpeg_from_pipe(cli: &mut CliMovieStream) -> Result<Option<Vec<u8>>, String> {
    let Some(ref mut stdout) = cli.child.stdout else {
        return Ok(None);
    };
    let mut chunk = [0u8; 16384];
    for _ in 0..32 {
        if let Some(frame) = extract_jpeg_from_buffer(&mut cli.buf) {
            return Ok(Some(frame));
        }
        match stdout.read(&mut chunk) {
            Ok(0) => return Err("gphoto2 Live View stream ended (USB busy — run `gio mount -s gphoto2`).".into()),
            Ok(n) => cli.buf.extend_from_slice(&chunk[..n]),
            Err(e) => return Err(format!("gphoto2 stream read error: {}", e)),
        }
    }
    Ok(extract_jpeg_from_buffer(&mut cli.buf))
}

pub fn extract_jpeg_from_buffer(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let soi = buf.windows(2).position(|w| w == [0xFF, 0xD8])?;
    if soi > 0 {
        buf.drain(..soi);
    }
    let eoi_rel = buf[2..].windows(2).position(|w| w == [0xFF, 0xD9])?;
    let end = 2 + eoi_rel + 2;
    let frame = buf[..end].to_vec();
    buf.drain(..end);
    Some(frame)
}

pub fn parse_shutter_to_us(s: &str) -> f64 {
    if let Some((num, den)) = s.split_once('/') {
        let n = num.trim().parse::<f64>().unwrap_or(1.0);
        let d = den.trim().parse::<f64>().unwrap_or(250.0).max(1.0);
        (n / d) * 1_000_000.0
    } else if let Ok(sec) = s.trim().parse::<f64>() {
        sec * 1_000_000.0
    } else {
        15_000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_canon_eos_1200d_autodetect_output() {
        let sample = "\
Model                          Port                                            \n\
----------------------------------------------------------                     \n\
Canon EOS 1200D                usb:001,007                                     \n";
        let found = parse_gphoto2_autodetect_output(sample);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "Canon EOS 1200D");
        assert_eq!(found[0].1, "usb:001,007");
    }

    #[test]
    fn test_extract_jpeg_frame_boundaries() {
        let mut buf = vec![0x00, 0x11, 0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9, 0x99];
        let frame = extract_jpeg_from_buffer(&mut buf).unwrap();
        assert_eq!(frame, vec![0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9]);
        assert_eq!(buf, vec![0x99]);
    }

    #[test]
    fn test_enumerate_dslr_runs_cleanly_and_reports_status() {
        let (cams, st) = enumerate_dslr_cameras();
        println!("DSLR library_line: {}", st.library_line);
        println!("DSLR status_msg: {}", st.status_msg);
        for c in &cams {
            println!("DSLR detected: [{}] {} -> {}", c.connection.badge(), c.name, c.sensor_info);
        }
        assert!(!st.library_line.is_empty());
        assert!(!st.status_msg.is_empty());
    }
}
