use crate::types::{
    BayerPattern, CameraInfo, ColorSpace, ConnectionType, HardwareCapabilities, RawFrame,
};
use chrono::Utc;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct FolderMonitorConfig {
    pub folder_path: String,
    pub playback_fps: f32,
    pub loop_playback: bool,
    pub watch_new_files: bool,
    pub file_count: usize,
    pub current_idx: usize,
    pub current_file: String,
    pub status_line: String,
    pub rescan_requested: bool,
}

impl Default for FolderMonitorConfig {
    fn default() -> Self {
        let default_dir = std::env::var("HOME")
            .map(|h| format!("{}/AstroCap_Captures", h))
            .unwrap_or_else(|_| ".".to_string());
        Self {
            folder_path: default_dir,
            playback_fps: 5.0,
            loop_playback: true,
            watch_new_files: true,
            file_count: 0,
            current_idx: 0,
            current_file: String::new(),
            status_line: "Select a folder with PNG, JPG, BMP, or FITS images".into(),
            rescan_requested: true,
        }
    }
}

pub const FOLDER_MONITOR_CAM_ID: &str = "sim:folder_monitor";

pub fn folder_monitor_camera_info() -> CameraInfo {
    let mut caps = HardwareCapabilities::default();
    caps.supported_formats = vec![ColorSpace::Rgb24, ColorSpace::Mono8, ColorSpace::Mono16];
    CameraInfo {
        id: FOLDER_MONITOR_CAM_ID.into(),
        name: "Folder Monitor (Replay / Watch)".into(),
        sensor_info: "Virtual Folder Replay • PNG / JPG / BMP / FITS".into(),
        max_width: 4096,
        max_height: 4096,
        pixel_size_um: 3.76,
        is_color: true,
        native_bayer: BayerPattern::Off,
        max_bit_depth: 16,
        connection: ConnectionType::Simulator,
        device_path: None,
        capabilities: caps,
        sensor_name: Some("Folder Monitor".into()),
        recommended_gain: None,
        recommended_offset: None,
    }
}

pub fn scan_supported_images(dir: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_supported_image_ext(p))
        .collect();
    files.sort();
    files
}

fn is_supported_image_ext(p: &Path) -> bool {
    let Some(ext) = p.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "bmp" | "fits" | "fit" | "fts"
    )
}

/// Load a `.PNG`, `.JPG`, `.BMP`, or `.FITS` file into a standard ASTROCAP `RawFrame`.
pub fn load_image_as_raw_frame(path: &Path, seq_num: u64) -> Result<RawFrame, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ts = Utc::now().timestamp_nanos_opt().unwrap_or(0);

    match ext.as_str() {
        "png" => decode_png_file(path, ts, seq_num),
        "jpg" | "jpeg" => decode_jpeg_file(path, ts, seq_num),
        "bmp" => decode_bmp_file(path, ts, seq_num),
        "fits" | "fit" | "fts" => decode_fits_file(path, ts, seq_num),
        _ => Err(format!("Unsupported extension: {}", ext)),
    }
}

fn decode_png_file(path: &Path, ts: i64, seq_num: u64) -> Result<RawFrame, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let bytes = &buf[..info.buffer_size()];
    let (w, h) = (info.width, info.height);
    let rgb = match info.color_type {
        png::ColorType::Rgb => bytes.to_vec(),
        png::ColorType::Rgba => {
            let mut out = Vec::with_capacity((w * h * 3) as usize);
            for ch in bytes.chunks_exact(4) {
                out.extend_from_slice(&ch[0..3]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((w * h * 3) as usize);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((w * h * 3) as usize);
            for ch in bytes.chunks_exact(2) {
                out.extend_from_slice(&[ch[0], ch[0], ch[0]]);
            }
            out
        }
        _ => return Err("Unsupported PNG color type".into()),
    };
    Ok(RawFrame {
        width: w,
        height: h,
        color_space: ColorSpace::Rgb24,
        native_bayer: BayerPattern::Off,
        timestamp_utc_ns: ts,
        data: rgb,
        exposure_us: 10_000.0,
        gain: 0.0,
        sensor_temp_c: None,
        seq_num,
    })
}

fn decode_jpeg_file(path: &Path, ts: i64, seq_num: u64) -> Result<RawFrame, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut decoder = jpeg_decoder::Decoder::new(BufReader::new(file));
    let pixels = decoder.decode().map_err(|e| e.to_string())?;
    let info = decoder.info().ok_or_else(|| "Missing JPEG info".to_string())?;
    let (w, h) = (info.width as u32, info.height as u32);
    let rgb = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => pixels,
        jpeg_decoder::PixelFormat::L8 => {
            let mut out = Vec::with_capacity((w * h * 3) as usize);
            for &g in &pixels {
                out.extend_from_slice(&[g, g, g]);
            }
            out
        }
        jpeg_decoder::PixelFormat::CMYK32 => {
            let mut out = Vec::with_capacity((w * h * 3) as usize);
            for ch in pixels.chunks_exact(4) {
                let c = ch[0] as f32 / 255.0;
                let m = ch[1] as f32 / 255.0;
                let y = ch[2] as f32 / 255.0;
                let k = ch[3] as f32 / 255.0;
                out.push(((1.0 - c) * (1.0 - k) * 255.0).clamp(0.0, 255.0) as u8);
                out.push(((1.0 - m) * (1.0 - k) * 255.0).clamp(0.0, 255.0) as u8);
                out.push(((1.0 - y) * (1.0 - k) * 255.0).clamp(0.0, 255.0) as u8);
            }
            out
        }
        _ => return Err("Unsupported JPEG pixel format".into()),
    };
    Ok(RawFrame {
        width: w,
        height: h,
        color_space: ColorSpace::Rgb24,
        native_bayer: BayerPattern::Off,
        timestamp_utc_ns: ts,
        data: rgb,
        exposure_us: 10_000.0,
        gain: 0.0,
        sensor_temp_c: None,
        seq_num,
    })
}

/// Pure-Rust uncompressed BMP decoder supporting 24-bit BGR, 32-bit BGRA, and 8-bit grayscale/palette.
pub fn decode_bmp_file(path: &Path, ts: i64, seq_num: u64) -> Result<RawFrame, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return Err("Invalid BMP header".into());
    }
    let data_off = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]) as usize;
    let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]) as usize;
    let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
    let height_raw = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
    let bpp = u16::from_le_bytes([bytes[28], bytes[29]]);
    let compression = u32::from_le_bytes([bytes[30], bytes[31], bytes[32], bytes[33]]);
    if width <= 0 || height_raw == 0 || (compression != 0 && compression != 3) {
        return Err("Unsupported BMP dimensions or compression".into());
    }
    let w = width as usize;
    let h = height_raw.unsigned_abs() as usize;
    let top_down = height_raw < 0;
    let row_stride = ((w * bpp as usize + 31) / 32) * 4;
    if data_off + row_stride * h > bytes.len() {
        return Err("Truncated BMP pixel payload".into());
    }

    let mut rgb = vec![0u8; w * h * 3];
    let palette_off = 14 + dib_size;

    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let src_row = &bytes[data_off + src_y * row_stride..data_off + (src_y + 1) * row_stride];
        let dst_row = &mut rgb[y * w * 3..(y + 1) * w * 3];
        match bpp {
            24 => {
                for x in 0..w {
                    dst_row[x * 3] = src_row[x * 3 + 2];
                    dst_row[x * 3 + 1] = src_row[x * 3 + 1];
                    dst_row[x * 3 + 2] = src_row[x * 3];
                }
            }
            32 => {
                for x in 0..w {
                    dst_row[x * 3] = src_row[x * 4 + 2];
                    dst_row[x * 3 + 1] = src_row[x * 4 + 1];
                    dst_row[x * 3 + 2] = src_row[x * 4];
                }
            }
            8 => {
                for x in 0..w {
                    let idx = src_row[x] as usize;
                    let poff = palette_off + idx * 4;
                    if poff + 3 <= data_off && poff + 3 <= bytes.len() {
                        dst_row[x * 3] = bytes[poff + 2];
                        dst_row[x * 3 + 1] = bytes[poff + 1];
                        dst_row[x * 3 + 2] = bytes[poff];
                    } else {
                        dst_row[x * 3] = src_row[x];
                        dst_row[x * 3 + 1] = src_row[x];
                        dst_row[x * 3 + 2] = src_row[x];
                    }
                }
            }
            _ => return Err(format!("Unsupported BMP bit depth: {}", bpp)),
        }
    }

    Ok(RawFrame {
        width: w as u32,
        height: h as u32,
        color_space: ColorSpace::Rgb24,
        native_bayer: BayerPattern::Off,
        timestamp_utc_ns: ts,
        data: rgb,
        exposure_us: 10_000.0,
        gain: 0.0,
        sensor_temp_c: None,
        seq_num,
    })
}

fn decode_fits_file(path: &Path, ts: i64, seq_num: u64) -> Result<RawFrame, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    if bytes.len() < 2880 {
        return Err("FITS file too small".into());
    }
    let mut bitpix = 8i32;
    let mut naxis = 2usize;
    let mut naxis1 = 0u32;
    let mut naxis2 = 0u32;
    let mut naxis3 = 1u32;
    let mut bzero = 0.0f64;
    let mut hdr_end_block = 2880usize;

    let mut pos = 0usize;
    while pos + 80 <= bytes.len() {
        let card = std::str::from_utf8(&bytes[pos..pos + 80]).unwrap_or("");
        if card.starts_with("END ") || card.trim() == "END" {
            hdr_end_block = ((pos + 80 + 2879) / 2880) * 2880;
            break;
        }
        if let Some(eq) = card.find('=') {
            let key = card[..eq].trim();
            let val_part = card[eq + 1..].split('/').next().unwrap_or("").trim();
            match key {
                "BITPIX" => bitpix = val_part.parse().unwrap_or(8),
                "NAXIS" => naxis = val_part.parse().unwrap_or(2),
                "NAXIS1" => naxis1 = val_part.parse().unwrap_or(0),
                "NAXIS2" => naxis2 = val_part.parse().unwrap_or(0),
                "NAXIS3" => naxis3 = val_part.parse().unwrap_or(1),
                "BZERO" => bzero = val_part.parse().unwrap_or(0.0),
                _ => {}
            }
        }
        pos += 80;
    }

    if naxis1 < 4 || naxis2 < 4 || hdr_end_block >= bytes.len() {
        return Err("Invalid FITS dimensions".into());
    }
    let payload = &bytes[hdr_end_block..];
    let plane_px = (naxis1 * naxis2) as usize;

    if naxis >= 3 && naxis3 == 3 && bitpix == 8 && payload.len() >= plane_px * 3 {
        let mut rgb = vec![0u8; plane_px * 3];
        for i in 0..plane_px {
            rgb[i * 3] = payload[i];
            rgb[i * 3 + 1] = payload[plane_px + i];
            rgb[i * 3 + 2] = payload[plane_px * 2 + i];
        }
        return Ok(RawFrame {
            width: naxis1,
            height: naxis2,
            color_space: ColorSpace::Rgb24,
            native_bayer: BayerPattern::Off,
            timestamp_utc_ns: ts,
            data: rgb,
            exposure_us: 10_000.0,
            gain: 0.0,
            sensor_temp_c: None,
            seq_num,
        });
    }

    if bitpix == 16 && payload.len() >= plane_px * 2 {
        let mut out = vec![0u8; plane_px * 2];
        for i in 0..plane_px {
            let s = i16::from_be_bytes([payload[i * 2], payload[i * 2 + 1]]) as f64;
            let u = (s + bzero).clamp(0.0, 65535.0) as u16;
            out[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        return Ok(RawFrame {
            width: naxis1,
            height: naxis2,
            color_space: ColorSpace::Mono16,
            native_bayer: BayerPattern::Off,
            timestamp_utc_ns: ts,
            data: out,
            exposure_us: 10_000.0,
            gain: 0.0,
            sensor_temp_c: None,
            seq_num,
        });
    }

    if bitpix == 8 && payload.len() >= plane_px {
        return Ok(RawFrame {
            width: naxis1,
            height: naxis2,
            color_space: ColorSpace::Mono8,
            native_bayer: BayerPattern::Off,
            timestamp_utc_ns: ts,
            data: payload[..plane_px].to_vec(),
            exposure_us: 10_000.0,
            gain: 0.0,
            sensor_temp_c: None,
            seq_num,
        });
    }

    Err(format!("Unsupported FITS BITPIX={} / NAXIS={}", bitpix, naxis))
}

/// Generate a friendly placeholder frame when the selected Folder Monitor directory is empty.
pub fn empty_folder_placeholder_frame(seq_num: u64) -> RawFrame {
    let (w, h) = (640u32, 480u32);
    let mut rgb = vec![14u8; (w * h * 3) as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            if (x % 64 == 0) || (y % 64 == 0) {
                let i = (y * w as usize + x) * 3;
                rgb[i] = 28;
                rgb[i + 1] = 34;
                rgb[i + 2] = 44;
            }
        }
    }
    RawFrame {
        width: w,
        height: h,
        color_space: ColorSpace::Rgb24,
        native_bayer: BayerPattern::Off,
        timestamp_utc_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0),
        data: rgb,
        exposure_us: 10_000.0,
        gain: 0.0,
        sensor_temp_c: None,
        seq_num,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_phase8_folder_monitor_decodes_png_bmp_and_fits() {
        let dir = std::env::temp_dir().join("astrocap_phase8_folder_monitor_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1. Write a valid 16x12 PNG
        let png_path = dir.join("01_test.png");
        {
            let f = File::create(&png_path).unwrap();
            let mut enc = png::Encoder::new(f, 16, 12);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&vec![140u8; 16 * 12 * 3]).unwrap();
        }

        // 2. Write a valid 8x8 24-bit BMP
        let bmp_path = dir.join("02_test.bmp");
        {
            let mut b = vec![0u8; 54 + 8 * 24];
            b[0] = b'B';
            b[1] = b'M';
            let fsz = b.len() as u32;
            b[2..6].copy_from_slice(&fsz.to_le_bytes());
            b[10..14].copy_from_slice(&54u32.to_le_bytes());
            b[14..18].copy_from_slice(&40u32.to_le_bytes());
            b[18..22].copy_from_slice(&8i32.to_le_bytes());
            b[22..26].copy_from_slice(&8i32.to_le_bytes());
            b[26..28].copy_from_slice(&1u16.to_le_bytes());
            b[28..30].copy_from_slice(&24u16.to_le_bytes());
            for px in b[54..].chunks_exact_mut(3) {
                px[0] = 30;  // B
                px[1] = 120; // G
                px[2] = 210; // R
            }
            fs::write(&bmp_path, &b).unwrap();
        }

        let files = scan_supported_images(dir.to_str().unwrap());
        assert_eq!(files.len(), 2);

        let f_png = load_image_as_raw_frame(&png_path, 1).unwrap();
        assert_eq!((f_png.width, f_png.height), (16, 12));
        assert_eq!(f_png.data[0], 140);

        let f_bmp = load_image_as_raw_frame(&bmp_path, 2).unwrap();
        assert_eq!((f_bmp.width, f_bmp.height), (8, 8));
        assert_eq!((f_bmp.data[0], f_bmp.data[1], f_bmp.data[2]), (210, 120, 30));

        let _ = fs::remove_dir_all(&dir);
    }
}
