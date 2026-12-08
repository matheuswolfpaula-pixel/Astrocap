use crate::types::{BayerPattern, CameraInfo};
use std::fs;
use std::path::{Path, PathBuf};

/// Native Rust representation of a camera/sensor specification imported from
/// `sharpcap_refs/` (`.json`, `.xml`, `.ini`, `.csv`) or the built-in astro-camera catalog.
#[derive(Debug, Clone)]
pub struct SensorSpec {
    pub model_name: String,
    pub sensor_name: String,
    pub pixel_size_um: f32,
    pub max_width: u32,
    pub max_height: u32,
    pub bit_depth: u32,
    pub is_color: bool,
    pub native_bayer: BayerPattern,
    pub recommended_gain: Option<f32>,
    pub recommended_offset: Option<f32>,
    pub source: SensorSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensorSource {
    SharpCapRefs,
    BuiltIn,
    Plugin,
}

/// Native Rust sensor & profile database populated from `sharpcap_refs/` (if present)
/// plus a built-in catalog of common planetary, lunar, deep-sky, and DSLR astrophotography cameras.
#[derive(Debug, Clone)]
pub struct SensorDatabase {
    pub entries: Vec<SensorSpec>,
    pub refs_dir: Option<PathBuf>,
    pub refs_files_parsed: usize,
    pub refs_profiles_loaded: usize,
    pub builtin_profiles_loaded: usize,
}

impl SensorDatabase {
    /// Load sensor profiles from local `sharpcap_refs/` (checking CWD, parent, and executable dir)
    /// while completely ignoring any Windows `.dll` or `.exe` binaries.
    pub fn load() -> Self {
        let refs_dir = find_sharpcap_refs_dir();
        if let Some(dir) = refs_dir {
            Self::load_from_dir(Some(&dir))
        } else {
            Self::load_from_dir(None)
        }
    }

    /// Load sensor database from a specific directory (if `Some`), merged with built-in specs.
    /// Entries imported from `sharpcap_refs/` take priority over built-in defaults.
    pub fn load_from_dir(refs_dir: Option<&Path>) -> Self {
        let mut entries = Vec::new();
        let mut refs_files_parsed = 0usize;
        let mut refs_profiles_loaded = 0usize;

        if let Some(dir) = refs_dir {
            if dir.is_dir() {
                let mut files = Vec::new();
                collect_allowed_ref_files(dir, 0, &mut files);
                files.sort();
                for file in files {
                    let parsed = parse_ref_file(&file);
                    if !parsed.is_empty() {
                        refs_files_parsed += 1;
                        refs_profiles_loaded += parsed.len();
                        entries.extend(parsed);
                    }
                }
            }
        }

        let builtins = built_in_sensor_specs();
        let builtin_profiles_loaded = builtins.len();
        entries.extend(builtins);

        Self {
            entries,
            refs_dir: refs_dir.map(|p| p.to_path_buf()),
            refs_files_parsed,
            refs_profiles_loaded,
            builtin_profiles_loaded,
        }
    }

    /// Merge community plugin sensor specs without overwriting built-in or sharpcap_refs defaults.
    pub fn merge_plugin_sensors(&mut self, specs: Vec<SensorSpec>) {
        self.entries.retain(|e| e.source != SensorSource::Plugin);
        for spec in specs {
            let key = normalize_model_key(&spec.model_name);
            let exists = self
                .entries
                .iter()
                .any(|e| normalize_model_key(&e.model_name) == key);
            if !exists {
                self.entries.push(spec);
            }
        }
    }

    /// Look up the best-matching sensor specification for a connected camera model string.
    /// `sharpcap_refs/` entries appear earlier in `self.entries`, so they win ties over built-ins.
    pub fn lookup(&self, camera_name: &str) -> Option<&SensorSpec> {
        let q = normalize_model_key(camera_name);
        if q.is_empty() {
            return None;
        }

        // 1. Exact normalized match
        if let Some(spec) = self
            .entries
            .iter()
            .find(|e| normalize_model_key(&e.model_name) == q)
        {
            return Some(spec);
        }

        // 2. Substring match (prefer longest model name match, then refs over built-in)
        let mut best: Option<(usize, bool, &SensorSpec)> = None;
        for spec in &self.entries {
            let k = normalize_model_key(&spec.model_name);
            if k.len() < 3 {
                continue;
            }
            let matched = q.contains(&k) || k.contains(&q);
            if matched {
                let score = k.len();
                let is_ref = spec.source == SensorSource::SharpCapRefs;
                let replace = match best {
                    None => true,
                    Some((b_score, b_ref, _)) => {
                        (is_ref && !b_ref && score + 2 >= b_score)
                            || (is_ref == b_ref && score > b_score)
                            || (!is_ref && b_ref && score > b_score + 4)
                    }
                };
                if replace {
                    best = Some((score, is_ref, spec));
                }
            }
        }
        if let Some((_, _, spec)) = best {
            return Some(spec);
        }

        // 3. Sensor chip name match (e.g. "IMX585", "IMX462", "IMX290", "OV2710")
        for spec in &self.entries {
            let sk = normalize_model_key(&spec.sensor_name);
            if sk.len() >= 4 && q.contains(&sk) {
                return Some(spec);
            }
        }

        None
    }

    /// Populate sensor metadata (sensor name, pixel size, native Bayer pattern, bit depth,
    /// recommended gain/offset) onto a connected `CameraInfo` without clobbering real hardware
    /// resolution or V4L2 pixel format lists.
    pub fn enrich_camera(&self, cam: &mut CameraInfo) {
        let Some(spec) = self.lookup(&cam.name) else {
            return;
        };

        if spec.pixel_size_um > 0.2 {
            cam.pixel_size_um = spec.pixel_size_um;
        }
        if !spec.sensor_name.is_empty() {
            cam.sensor_name = Some(spec.sensor_name.clone());
        }
        cam.is_color = spec.is_color;
        if spec.native_bayer != BayerPattern::Auto {
            cam.native_bayer = spec.native_bayer;
        }
        if spec.bit_depth >= 8 && cam.max_bit_depth <= 8 && spec.bit_depth > 8 {
            cam.max_bit_depth = spec.bit_depth;
        }
        if cam.recommended_gain.is_none() {
            cam.recommended_gain = spec.recommended_gain;
        }
        if cam.recommended_offset.is_none() {
            cam.recommended_offset = spec.recommended_offset;
        }

        // Append sensor model / pixel size cleanly to sensor_info if not already shown
        if !spec.sensor_name.is_empty() && !cam.sensor_info.contains(&spec.sensor_name) {
            let bayer_tag = if spec.is_color {
                spec.native_bayer.label()
            } else {
                "Mono"
            };
            cam.sensor_info = format!(
                "{} • {} ({:.2}µm {})",
                cam.sensor_info, spec.sensor_name, spec.pixel_size_um, bayer_tag
            );
        }
    }
}

fn find_sharpcap_refs_dir() -> Option<PathBuf> {
    let mut candidates = vec![
        PathBuf::from("sharpcap_refs"),
        PathBuf::from("../sharpcap_refs"),
        PathBuf::from("./app/sharpcap_refs"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            candidates.push(p.join("sharpcap_refs"));
            if let Some(pp) = p.parent() {
                candidates.push(pp.join("sharpcap_refs"));
                if let Some(ppp) = pp.parent() {
                    candidates.push(ppp.join("sharpcap_refs"));
                    if let Some(pppp) = ppp.parent() {
                        candidates.push(pppp.join("sharpcap_refs"));
                    }
                }
            }
        }
    }
    candidates.into_iter().find(|p| p.is_dir())
}

/// Recursively collect ONLY `.json`, `.xml`, `.ini`, and `.csv` files.
/// Completely ignores `.dll`, `.exe`, `.pdb`, `.dat`, or any other binary artifacts.
fn collect_allowed_ref_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_allowed_ref_files(&path, depth + 1, out);
        } else if path.is_file() {
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            // Explicitly ignore Windows binaries (.dll, .exe) and only accept config/sensor formats
            if matches!(ext.as_str(), "json" | "xml" | "ini" | "csv") {
                out.push(path);
            }
        }
    }
}

fn parse_ref_file(path: &Path) -> Vec<SensorSpec> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown")
        .to_string();

    match ext.as_str() {
        "json" => parse_json_refs(&text, &stem),
        "ini" => parse_ini_ref(&text, &stem),
        "csv" => parse_csv_refs(&text),
        "xml" => parse_xml_refs(&text),
        _ => Vec::new(),
    }
}

fn parse_bayer_str(s: &str) -> (bool, BayerPattern) {
    let up = s.trim().to_ascii_uppercase();
    if up.contains("MONO") || up == "Y8" || up == "Y16" || up == "OFF" || up == "NONE" {
        return (false, BayerPattern::Off);
    }
    if up.contains("RGGB") {
        return (true, BayerPattern::Rggb);
    }
    if up.contains("BGGR") {
        return (true, BayerPattern::Bggr);
    }
    if up.contains("GRBG") {
        return (true, BayerPattern::Grbg);
    }
    if up.contains("GBRG") {
        return (true, BayerPattern::Gbrg);
    }
    (true, BayerPattern::Auto)
}

fn parse_json_refs(text: &str, file_stem: &str) -> Vec<SensorSpec> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match val {
        serde_json::Value::Array(arr) => {
            for item in arr {
                if let Some(spec) = json_obj_to_spec(&item, None) {
                    out.push(spec);
                }
            }
        }
        serde_json::Value::Object(map) => {
            // Check for wrapper array keys ("cameras", "sensors", "profiles")
            let mut found_wrapper = false;
            for key in ["cameras", "sensors", "profiles", "Cameras", "Sensors"] {
                if let Some(serde_json::Value::Array(arr)) = map.get(key) {
                    found_wrapper = true;
                    for item in arr {
                        if let Some(spec) = json_obj_to_spec(item, None) {
                            out.push(spec);
                        }
                    }
                }
            }
            if !found_wrapper {
                // Either a single camera spec object or a map of { "CameraName": { ... } }
                let single_val = serde_json::Value::Object(map.clone());
                if let Some(spec) = json_obj_to_spec(&single_val, Some(file_stem)) {
                    out.push(spec);
                } else {
                    for (k, v) in &map {
                        if v.is_object() {
                            if let Some(spec) = json_obj_to_spec(v, Some(k)) {
                                out.push(spec);
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn json_obj_to_spec(val: &serde_json::Value, fallback_name: Option<&str>) -> Option<SensorSpec> {
    let obj = val.as_object()?;

    let get_str = |keys: &[&str]| -> Option<String> {
        for &k in keys {
            for (ok, ov) in obj {
                if ok.eq_ignore_ascii_case(k) {
                    if let Some(s) = ov.as_str() {
                        let t = s.trim();
                        if !t.is_empty() {
                            return Some(t.to_string());
                        }
                    }
                }
            }
        }
        None
    };
    let get_f32 = |keys: &[&str]| -> Option<f32> {
        for &k in keys {
            for (ok, ov) in obj {
                if ok.eq_ignore_ascii_case(k) {
                    if let Some(n) = ov.as_f64() {
                        return Some(n as f32);
                    }
                    if let Some(s) = ov.as_str() {
                        if let Ok(n) = s.trim().trim_end_matches("um").trim_end_matches("µm").trim().parse::<f32>() {
                            return Some(n);
                        }
                    }
                }
            }
        }
        None
    };

    let model_name = get_str(&["model", "camera", "camera_name", "name", "id"])
        .or_else(|| fallback_name.map(|s| s.to_string()))?;
    let sensor_name = get_str(&["sensor", "sensor_name", "chip"]).unwrap_or_default();
    let pixel_size_um = get_f32(&["pixel_size_um", "pixel_size", "pixelsize", "pixel_pitch"])
        .unwrap_or(0.0);
    let max_width = get_f32(&["max_width", "width", "res_x", "sensor_width"])
        .map(|v| v.round() as u32)
        .unwrap_or(0);
    let max_height = get_f32(&["max_height", "height", "res_y", "sensor_height"])
        .map(|v| v.round() as u32)
        .unwrap_or(0);
    let bit_depth = get_f32(&["bit_depth", "bits", "adc_bits", "max_bit_depth"])
        .map(|v| v.round() as u32)
        .unwrap_or(12);
    let bayer_str = get_str(&["bayer", "bayer_pattern", "cfa", "color_filter"]).unwrap_or_default();
    let (mut is_color, native_bayer) = parse_bayer_str(&bayer_str);
    if let Some(mono_v) = obj.iter().find(|(k, _)| k.eq_ignore_ascii_case("is_mono") || k.eq_ignore_ascii_case("mono")) {
        if mono_v.1.as_bool() == Some(true) {
            is_color = false;
        }
    }
    if let Some(col_v) = obj.iter().find(|(k, _)| k.eq_ignore_ascii_case("is_color") || k.eq_ignore_ascii_case("color")) {
        if let Some(b) = col_v.1.as_bool() {
            is_color = b;
        }
    }
    let recommended_gain = get_f32(&["recommended_gain", "default_gain", "gain", "unity_gain"]);
    let recommended_offset = get_f32(&["recommended_offset", "default_offset", "offset", "brightness"]);

    // Must contain at least one meaningful camera/sensor field so random JSON files aren't misparsed
    if pixel_size_um <= 0.0 && sensor_name.is_empty() && max_width == 0 && recommended_gain.is_none() {
        return None;
    }

    Some(SensorSpec {
        model_name,
        sensor_name,
        pixel_size_um: if pixel_size_um > 0.0 { pixel_size_um } else { 2.9 },
        max_width,
        max_height,
        bit_depth: bit_depth.clamp(8, 16),
        is_color,
        native_bayer: if is_color { native_bayer } else { BayerPattern::Off },
        recommended_gain,
        recommended_offset,
        source: SensorSource::SharpCapRefs,
    })
}

/// Parse SharpCap `.ini` camera/capture profile files (`Key=Value`, `[Section]` headers).
fn parse_ini_ref(text: &str, file_stem: &str) -> Vec<SensorSpec> {
    let mut model_name = String::new();
    let mut sensor_name = String::new();
    let mut pixel_size_um = 0.0f32;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 12u32;
    let mut is_color = true;
    let mut bayer = BayerPattern::Auto;
    let mut rec_gain: Option<f32> = None;
    let mut rec_offset: Option<f32> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim();
            if model_name.is_empty()
                && !sec.eq_ignore_ascii_case("Capture")
                && !sec.eq_ignore_ascii_case("Camera")
                && !sec.eq_ignore_ascii_case("Settings")
            {
                model_name = sec.to_string();
            }
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "camera" | "cameraname" | "camera name" | "model" => model_name = val.to_string(),
            "sensor" | "sensorname" | "sensor name" => sensor_name = val.to_string(),
            "pixelsize" | "pixel size" | "pixel_size" | "pixel_size_um" => {
                if let Ok(n) = val.trim_end_matches("um").trim_end_matches("µm").trim().parse::<f32>() {
                    pixel_size_um = n;
                }
            }
            "capture area" | "resolution" | "framesize" => {
                if let Some((ws, hs)) = val.to_ascii_lowercase().split_once('x') {
                    if let (Ok(w), Ok(h)) = (ws.trim().parse::<u32>(), hs.trim().parse::<u32>()) {
                        width = w;
                        height = h;
                    }
                }
            }
            "width" | "maxwidth" => {
                if let Ok(w) = val.parse::<u32>() { width = w; }
            }
            "height" | "maxheight" => {
                if let Ok(h) = val.parse::<u32>() { height = h; }
            }
            "bitdepth" | "bit depth" | "bits" => {
                if let Ok(b) = val.parse::<u32>() { bit_depth = b.clamp(8, 16); }
            }
            "bayer" | "bayerpattern" | "bayer pattern" | "debayer" | "cfa" => {
                let (c, bp) = parse_bayer_str(val);
                is_color = c;
                bayer = bp;
            }
            "gain" | "defaultgain" | "unitygain" => {
                if let Ok(g) = val.parse::<f32>() { rec_gain = Some(g); }
            }
            "offset" | "brightness" | "blacklevel" => {
                if let Ok(o) = val.parse::<f32>() { rec_offset = Some(o); }
            }
            _ => {}
        }
    }

    if pixel_size_um <= 0.0 && sensor_name.is_empty() && width == 0 && rec_gain.is_none() {
        return Vec::new();
    }
    if model_name.is_empty() {
        model_name = file_stem.to_string();
    }
    vec![SensorSpec {
        model_name,
        sensor_name,
        pixel_size_um: if pixel_size_um > 0.0 { pixel_size_um } else { 2.9 },
        max_width: width,
        max_height: height,
        bit_depth,
        is_color,
        native_bayer: if is_color { bayer } else { BayerPattern::Off },
        recommended_gain: rec_gain,
        recommended_offset: rec_offset,
        source: SensorSource::SharpCapRefs,
    }]
}

/// Parse header-driven `.csv` sensor database files.
fn parse_csv_refs(text: &str) -> Vec<SensorSpec> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    let Some(header_line) = lines.next() else {
        return Vec::new();
    };
    let headers: Vec<String> = split_csv_row(header_line)
        .into_iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();

    let col_idx = |names: &[&str]| -> Option<usize> {
        headers.iter().position(|h| names.iter().any(|&n| h == n))
    };

    let i_model = col_idx(&["model", "camera", "camera_name", "name"]);
    let i_sensor = col_idx(&["sensor", "sensor_name", "chip"]);
    let i_pixel = col_idx(&["pixel_size", "pixel_size_um", "pixelsize", "pixel_um", "pitch"]);
    let i_w = col_idx(&["width", "max_width", "res_x"]);
    let i_h = col_idx(&["height", "max_height", "res_y"]);
    let i_bits = col_idx(&["bit_depth", "bits", "adc"]);
    let i_bayer = col_idx(&["bayer", "bayer_pattern", "cfa", "color"]);
    let i_gain = col_idx(&["gain", "default_gain", "recommended_gain", "unity_gain"]);
    let i_offset = col_idx(&["offset", "default_offset", "recommended_offset", "brightness"]);

    if i_model.is_none() && i_sensor.is_none() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for line in lines {
        let cols = split_csv_row(line);
        let cell = |idx: Option<usize>| -> Option<&str> {
            idx.and_then(|i| cols.get(i)).map(|s| s.trim()).filter(|s| !s.is_empty())
        };
        let model_name = cell(i_model)
            .or_else(|| cell(i_sensor))
            .unwrap_or("")
            .to_string();
        if model_name.is_empty() {
            continue;
        }
        let sensor_name = cell(i_sensor).unwrap_or("").to_string();
        let pixel_size_um = cell(i_pixel)
            .and_then(|s| s.trim_end_matches("um").trim_end_matches("µm").trim().parse::<f32>().ok())
            .unwrap_or(2.9);
        let max_width = cell(i_w).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let max_height = cell(i_h).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let bit_depth = cell(i_bits).and_then(|s| s.parse::<u32>().ok()).unwrap_or(12).clamp(8, 16);
        let (is_color, native_bayer) = cell(i_bayer)
            .map(parse_bayer_str)
            .unwrap_or((true, BayerPattern::Auto));
        let recommended_gain = cell(i_gain).and_then(|s| s.parse::<f32>().ok());
        let recommended_offset = cell(i_offset).and_then(|s| s.parse::<f32>().ok());

        out.push(SensorSpec {
            model_name,
            sensor_name,
            pixel_size_um,
            max_width,
            max_height,
            bit_depth,
            is_color,
            native_bayer: if is_color { native_bayer } else { BayerPattern::Off },
            recommended_gain,
            recommended_offset,
            source: SensorSource::SharpCapRefs,
        });
    }
    out
}

fn split_csv_row(line: &str) -> Vec<String> {
    let mut cols = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in line.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                cols.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    cols.push(cur);
    cols
}

/// Lightweight native Rust XML parser for `<camera ...>` / `<sensor ...>` entries.
fn parse_xml_refs(text: &str) -> Vec<SensorSpec> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(lt) = text[pos..].find('<') {
        let start = pos + lt;
        let Some(gt_rel) = text[start..].find('>') else {
            break;
        };
        let end = start + gt_rel;
        let tag_body = text[start + 1..end].trim();
        pos = end + 1;

        if tag_body.starts_with('/') || tag_body.starts_with('?') || tag_body.starts_with('!') {
            continue;
        }
        let tag_name = tag_body
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();

        if matches!(tag_name.as_str(), "camera" | "sensor" | "profile" | "device") {
            let is_self_closing = tag_body.ends_with('/');
            let inner = if !is_self_closing {
                let close_pat = format!("</{}", tag_name);
                if let Some(c_rel) = text[pos..].to_ascii_lowercase().find(&close_pat) {
                    let slice = &text[pos..pos + c_rel];
                    pos += c_rel + close_pat.len();
                    slice
                } else {
                    ""
                }
            } else {
                ""
            };

            let get_field = |names: &[&str]| -> Option<String> {
                for &n in names {
                    if let Some(v) = xml_attr(tag_body, n) {
                        return Some(v);
                    }
                    if let Some(v) = xml_child_text(inner, n) {
                        return Some(v);
                    }
                }
                None
            };

            let Some(model_name) = get_field(&["name", "model", "camera"]) else {
                continue;
            };
            let sensor_name = get_field(&["sensor", "chip", "sensorName"]).unwrap_or_default();
            let pixel_size_um = get_field(&["pixelSize", "pixel_size", "pixel_size_um", "pitch"])
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(0.0);
            let max_width = get_field(&["width", "maxWidth", "max_width"])
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let max_height = get_field(&["height", "maxHeight", "max_height"])
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let bit_depth = get_field(&["bitDepth", "bit_depth", "bits"])
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(12)
                .clamp(8, 16);
            let (is_color, native_bayer) = get_field(&["bayer", "bayerPattern", "cfa"])
                .map(|s| parse_bayer_str(&s))
                .unwrap_or((true, BayerPattern::Auto));
            let recommended_gain = get_field(&["gain", "defaultGain", "recommended_gain"])
                .and_then(|s| s.parse::<f32>().ok());
            let recommended_offset = get_field(&["offset", "defaultOffset", "recommended_offset"])
                .and_then(|s| s.parse::<f32>().ok());

            if pixel_size_um <= 0.0 && sensor_name.is_empty() && max_width == 0 {
                continue;
            }
            out.push(SensorSpec {
                model_name,
                sensor_name,
                pixel_size_um: if pixel_size_um > 0.0 { pixel_size_um } else { 2.9 },
                max_width,
                max_height,
                bit_depth,
                is_color,
                native_bayer: if is_color { native_bayer } else { BayerPattern::Off },
                recommended_gain,
                recommended_offset,
                source: SensorSource::SharpCapRefs,
            });
        }
    }
    out
}

fn xml_attr(tag: &str, name: &str) -> Option<String> {
    let lower_tag = tag.to_ascii_lowercase();
    let needle = format!("{}=", name.to_ascii_lowercase());
    let mut search_from = 0usize;
    while let Some(rel) = lower_tag[search_from..].find(&needle) {
        let idx = search_from + rel;
        let ok_boundary = idx == 0
            || tag.as_bytes()[idx - 1].is_ascii_whitespace();
        let after = idx + needle.len();
        if ok_boundary && after < tag.len() {
            let q = tag.as_bytes()[after] as char;
            if q == '"' || q == '\'' {
                if let Some(end_rel) = tag[after + 1..].find(q) {
                    let val = tag[after + 1..after + 1 + end_rel].trim();
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
            }
        }
        search_from = after;
    }
    None
}

fn xml_child_text(inner: &str, tag: &str) -> Option<String> {
    let low = inner.to_ascii_lowercase();
    let open = format!("<{}>", tag.to_ascii_lowercase());
    let close = format!("</{}>", tag.to_ascii_lowercase());
    let s = low.find(&open)? + open.len();
    let e = low[s..].find(&close)?;
    let val = inner[s..s + e].trim();
    if val.is_empty() { None } else { Some(val.to_string()) }
}

fn normalize_model_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Built-in reference database of widely used Linux planetary, lunar, solar, deep-sky, and DSLR cameras.
fn built_in_sensor_specs() -> Vec<SensorSpec> {
    let entry = |model: &str,
                 sensor: &str,
                 px: f32,
                 w: u32,
                 h: u32,
                 bits: u32,
                 color: bool,
                 bayer: BayerPattern,
                 gain: Option<f32>,
                 offset: Option<f32>| SensorSpec {
        model_name: model.into(),
        sensor_name: sensor.into(),
        pixel_size_um: px,
        max_width: w,
        max_height: h,
        bit_depth: bits,
        is_color: color,
        native_bayer: bayer,
        recommended_gain: gain,
        recommended_offset: offset,
        source: SensorSource::BuiltIn,
    };

    vec![
        // SVBONY Planetary & Astro Cameras
        entry("SVBONY SV105C", "OV2710", 3.00, 1920, 1080, 8, true, BayerPattern::Off, Some(40.0), Some(0.0)),
        entry("SVBONY SV105", "OV2710", 3.00, 1920, 1080, 8, true, BayerPattern::Off, Some(40.0), Some(0.0)),
        entry("SVBONY SV205", "IMX179", 1.40, 3264, 2448, 8, true, BayerPattern::Off, Some(50.0), Some(0.0)),
        entry("SVBONY SV305 Pro", "IMX290", 2.90, 1920, 1080, 12, true, BayerPattern::Grbg, Some(120.0), Some(10.0)),
        entry("SVBONY SV305M Pro", "IMX290M", 2.90, 1920, 1080, 12, false, BayerPattern::Off, Some(120.0), Some(10.0)),
        entry("SVBONY SV305", "IMX290", 2.90, 1920, 1080, 12, true, BayerPattern::Grbg, Some(120.0), Some(10.0)),
        entry("SVBONY SV405CC", "IMX294", 4.63, 4144, 2822, 14, true, BayerPattern::Rggb, Some(120.0), Some(30.0)),
        entry("SVBONY SV505C", "IMX464", 2.90, 2712, 1538, 12, true, BayerPattern::Rggb, Some(150.0), Some(10.0)),
        entry("SVBONY SV605CC", "IMX533", 3.76, 3008, 3008, 14, true, BayerPattern::Rggb, Some(100.0), Some(30.0)),
        entry("SVBONY SV705C", "IMX585", 2.90, 3856, 2180, 12, true, BayerPattern::Rggb, Some(180.0), Some(10.0)),
        // ZWO ASI Cameras
        entry("ASI120MC", "AR0130CS", 3.75, 1280, 960, 12, true, BayerPattern::Grbg, Some(50.0), Some(0.0)),
        entry("ASI120MM", "AR0130CS", 3.75, 1280, 960, 12, false, BayerPattern::Off, Some(50.0), Some(0.0)),
        entry("ASI224MC", "IMX224", 3.75, 1304, 976, 12, true, BayerPattern::Rggb, Some(135.0), Some(10.0)),
        entry("ASI290MC", "IMX290", 2.90, 1936, 1096, 12, true, BayerPattern::Rggb, Some(110.0), Some(10.0)),
        entry("ASI290MM", "IMX290M", 2.90, 1936, 1096, 12, false, BayerPattern::Off, Some(110.0), Some(10.0)),
        entry("ASI385MC", "IMX385", 3.75, 1936, 1096, 12, true, BayerPattern::Rggb, Some(120.0), Some(10.0)),
        entry("ASI462MC", "IMX462", 2.90, 1936, 1096, 12, true, BayerPattern::Rggb, Some(120.0), Some(10.0)),
        entry("ASI585MC", "IMX585", 2.90, 3840, 2160, 12, true, BayerPattern::Rggb, Some(252.0), Some(10.0)),
        entry("ASI662MC", "IMX662", 2.90, 1920, 1080, 12, true, BayerPattern::Rggb, Some(252.0), Some(10.0)),
        entry("ASI678MC", "IMX678", 2.00, 3840, 2160, 12, true, BayerPattern::Rggb, Some(182.0), Some(10.0)),
        entry("ASI533MC", "IMX533", 3.76, 3008, 3008, 14, true, BayerPattern::Rggb, Some(100.0), Some(50.0)),
        entry("ASI2600MC", "IMX571", 3.76, 6248, 4176, 16, true, BayerPattern::Rggb, Some(100.0), Some(50.0)),
        // Player One Astronomy
        entry("Mars-C", "IMX290", 2.90, 1936, 1096, 12, true, BayerPattern::Rggb, Some(120.0), Some(10.0)),
        entry("Mars-C II", "IMX662", 2.90, 1936, 1096, 12, true, BayerPattern::Rggb, Some(180.0), Some(10.0)),
        entry("Neptune-C II", "IMX464", 2.90, 2712, 1538, 12, true, BayerPattern::Rggb, Some(150.0), Some(10.0)),
        entry("Uranus-C", "IMX585", 2.90, 3856, 2180, 12, true, BayerPattern::Rggb, Some(210.0), Some(10.0)),
        entry("Saturn-C", "IMX533", 3.76, 3008, 3008, 14, true, BayerPattern::Rggb, Some(125.0), Some(30.0)),
        entry("Poseidon-C", "IMX571", 3.76, 6252, 4176, 16, true, BayerPattern::Rggb, Some(125.0), Some(30.0)),
        // QHYCCD
        entry("QHY5III178C", "IMX178", 2.40, 3072, 2048, 14, true, BayerPattern::Rggb, Some(50.0), Some(10.0)),
        entry("QHY5III224C", "IMX224", 3.75, 1304, 976, 12, true, BayerPattern::Rggb, Some(80.0), Some(10.0)),
        entry("QHY5III462C", "IMX462", 2.90, 1920, 1080, 12, true, BayerPattern::Rggb, Some(80.0), Some(10.0)),
        entry("QHY5III585C", "IMX585", 2.90, 3840, 2160, 12, true, BayerPattern::Rggb, Some(100.0), Some(10.0)),
        entry("QHY5III678C", "IMX678", 2.00, 3840, 2160, 12, true, BayerPattern::Rggb, Some(100.0), Some(10.0)),
        entry("QHY268C", "IMX571", 3.76, 6280, 4210, 16, true, BayerPattern::Rggb, Some(56.0), Some(30.0)),
        // Touptek / RisingCam
        entry("ATR3CMOS26000KPA", "IMX571", 3.76, 6224, 4168, 16, true, BayerPattern::Rggb, Some(100.0), Some(50.0)),
        entry("G3M678C", "IMX678", 2.00, 3840, 2160, 12, true, BayerPattern::Rggb, Some(100.0), Some(10.0)),
        entry("G3M585C", "IMX585", 2.90, 3840, 2160, 12, true, BayerPattern::Rggb, Some(100.0), Some(10.0)),
        // Canon / Nikon / Sony DSLRs
        entry("Canon EOS REBEL T5", "APS-C 18MP CMOS", 4.29, 5184, 3456, 14, true, BayerPattern::Rggb, None, None),
        entry("Canon EOS 1200D", "APS-C 18MP CMOS", 4.29, 5184, 3456, 14, true, BayerPattern::Rggb, None, None),
        entry("Canon EOS 1300D", "APS-C 18MP CMOS", 4.29, 5184, 3456, 14, true, BayerPattern::Rggb, None, None),
        entry("Canon EOS 600D", "APS-C 18MP CMOS", 4.29, 5184, 3456, 14, true, BayerPattern::Rggb, None, None),
        entry("Canon EOS 700D", "APS-C 18MP CMOS", 4.29, 5184, 3456, 14, true, BayerPattern::Rggb, None, None),
        entry("Canon EOS 6D", "Full-Frame 20MP CMOS", 6.54, 5472, 3648, 14, true, BayerPattern::Rggb, None, None),
        entry("Nikon D5300", "APS-C 24MP CMOS", 3.89, 6000, 4000, 14, true, BayerPattern::Rggb, None, None),
        entry("Sony ILCE-7M3", "IMX410 Full-Frame", 5.94, 6000, 4000, 14, true, BayerPattern::Rggb, None, None),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ConnectionType, HardwareCapabilities};

    #[test]
    fn test_sensor_db_imports_json_xml_ini_csv_and_ignores_dll_exe() {
        let tmp = std::env::temp_dir().join("astrocap_sensor_db_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        // 1. JSON sensor catalog
        fs::write(
            tmp.join("sensors.json"),
            r#"{"cameras":[
                {"model":"ZWO ASI999MC","sensor":"IMX999","pixel_size_um":2.4,"width":3840,"height":2160,"bit_depth":14,"bayer":"BGGR","default_gain":140,"default_offset":20}
            ]}"#,
        )
        .unwrap();

        // 2. INI SharpCap-style profile
        fs::write(
            tmp.join("SVBONY_SV905C.ini"),
            "[SVBONY SV905C]\nSensor=IMX225\nPixelSize=3.75\nCapture Area=1280x960\nBitDepth=12\nBayer=GRBG\nGain=95\nOffset=12\n",
        )
        .unwrap();

        // 3. CSV sensor list
        fs::write(
            tmp.join("extra_sensors.csv"),
            "model,sensor,pixel_size_um,width,height,bit_depth,bayer,gain,offset\n\
             Player One Ceres-C,IMX224,3.75,1280,960,12,RGGB,115,8\n",
        )
        .unwrap();

        // 4. XML sensor table
        fs::write(
            tmp.join("touptek.xml"),
            r#"<cameras>
                <camera name="RisingCam IMX462" sensor="IMX462" pixelSize="2.9" width="1920" height="1080" bitDepth="12" bayer="GBRG" gain="105" offset="5"/>
            </cameras>"#,
        )
        .unwrap();

        // 5. Windows binaries that MUST be completely ignored
        fs::write(tmp.join("SharpCap.exe"), b"MZ\x90\x00fake-pe-binary").unwrap();
        fs::write(tmp.join("ASICamera2.dll"), b"MZ\x90\x00fake-dll-binary").unwrap();

        let db = SensorDatabase::load_from_dir(Some(&tmp));
        assert_eq!(db.refs_files_parsed, 4);
        assert_eq!(db.refs_profiles_loaded, 4);

        let asi = db.lookup("ZWO ASI999MC").expect("JSON camera");
        assert_eq!(asi.sensor_name, "IMX999");
        assert!((asi.pixel_size_um - 2.4).abs() < 0.01);
        assert_eq!(asi.native_bayer, BayerPattern::Bggr);
        assert_eq!(asi.recommended_gain, Some(140.0));

        let svb = db.lookup("SVBONY SV905C").expect("INI camera");
        assert_eq!(svb.sensor_name, "IMX225");
        assert_eq!(svb.native_bayer, BayerPattern::Grbg);
        assert_eq!(svb.recommended_offset, Some(12.0));

        let poa = db.lookup("Player One Ceres-C").expect("CSV camera");
        assert_eq!(poa.sensor_name, "IMX224");
        assert_eq!(poa.native_bayer, BayerPattern::Rggb);

        let tt = db.lookup("RisingCam IMX462").expect("XML camera");
        assert_eq!(tt.native_bayer, BayerPattern::Gbrg);

        // Verify enrich_camera populates CameraInfo accurately (including real V4L2 SV105C built-in)
        let mut cam = CameraInfo {
            id: "v4l2:/dev/video0".into(),
            name: "SVBONY SV105C: SVBONY SV105C".into(),
            sensor_info: "V4L2 /dev/video0 • 1920x1080".into(),
            max_width: 1920,
            max_height: 1080,
            pixel_size_um: 3.75,
            is_color: true,
            native_bayer: BayerPattern::Off,
            max_bit_depth: 8,
            connection: ConnectionType::V4L2,
            device_path: Some("/dev/video0".into()),
            capabilities: HardwareCapabilities::default(),
            sensor_name: None,
            recommended_gain: None,
            recommended_offset: None,
        };
        db.enrich_camera(&mut cam);
        assert_eq!(cam.sensor_name.as_deref(), Some("OV2710"));
        assert!((cam.pixel_size_um - 3.0).abs() < 0.01);

        let _ = fs::remove_dir_all(&tmp);
    }
}
