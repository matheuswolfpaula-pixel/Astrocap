use crate::sensor_db::{SensorSource, SensorSpec};
use crate::theme::AppPalette;
use crate::types::{
    BayerPattern, CameraControls, CaptureFormat, CaptureLimit, NightVisionMode, TargetProfile,
};
use egui::Color32;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginType {
    Theme,
    Overlay,
    Profile,
    PostCaptureHook,
}

impl PluginType {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Theme => "THEME",
            Self::Overlay => "OVERLAY",
            Self::Profile => "PROFILE",
            Self::PostCaptureHook => "HOOK",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    #[serde(rename = "type")]
    pub plugin_type: PluginType,
    pub entry: String,
}

#[derive(Debug, Clone)]
pub enum OverlayShape {
    /// Normalized coordinates in `0.0..=1.0` relative to the live preview frame.
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: Option<Color32>,
        stroke: f32,
    },
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
        color: Option<Color32>,
        stroke: f32,
    },
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: Option<Color32>,
        stroke: f32,
    },
    Text {
        x: f32,
        y: f32,
        label: String,
        color: Option<Color32>,
    },
}

#[derive(Debug, Clone)]
pub enum PluginPayload {
    Theme(AppPalette),
    Overlay(Vec<OverlayShape>),
    Profile {
        targets: Vec<TargetProfile>,
        sensors: Vec<SensorSpec>,
    },
    PostCaptureHook(PathBuf),
}

#[derive(Debug, Clone)]
pub struct LoadedPlugin {
    pub manifest: PluginManifest,
    pub dir: PathBuf,
    pub entry_path: PathBuf,
    pub enabled: bool,
    pub overlay_active: bool,
    pub payload: Option<PluginPayload>,
    pub load_error: Option<String>,
}

pub struct PluginManager {
    pub plugins_dir: PathBuf,
    pub plugins: Vec<LoadedPlugin>,
    pub approved_hooks: Vec<String>,
    pub active_theme_plugin_id: Option<String>,
    pub hook_logs: Arc<Mutex<VecDeque<String>>>,
}

impl PluginManager {
    pub fn default_plugins_dir() -> PathBuf {
        std::env::var("HOME")
            .map(|h| PathBuf::from(h).join(".config/astrocap/plugins"))
            .unwrap_or_else(|_| PathBuf::from("./plugins"))
    }

    pub fn init(
        enabled_map: &HashMap<String, bool>,
        approved_hooks: Vec<String>,
        active_theme_plugin_id: Option<String>,
    ) -> Self {
        let dir = Self::default_plugins_dir();
        let _ = fs::create_dir_all(&dir);
        // Seed one lightweight disabled-by-default example plugin if directory is completely empty
        let is_empty = fs::read_dir(&dir)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if is_empty {
            let _ = seed_single_example_theme(&dir);
        }

        let mut mgr = Self {
            plugins_dir: dir,
            plugins: Vec::new(),
            approved_hooks,
            active_theme_plugin_id,
            hook_logs: Arc::new(Mutex::new(VecDeque::with_capacity(64))),
        };
        mgr.reload(enabled_map);
        mgr
    }

    pub fn reload(&mut self, enabled_map: &HashMap<String, bool>) {
        let _ = fs::create_dir_all(&self.plugins_dir);
        let prev_state: HashMap<String, (bool, bool)> = self
            .plugins
            .iter()
            .map(|p| (p.manifest.id.clone(), (p.enabled, p.overlay_active)))
            .collect();

        let mut loaded = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.plugins_dir) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                let manifest_path = dir.join("manifest.json");
                if !manifest_path.is_file() {
                    continue;
                }
                let Ok(raw) = fs::read_to_string(&manifest_path) else {
                    continue;
                };
                let Ok(manifest) = serde_json::from_str::<PluginManifest>(&raw) else {
                    continue;
                };
                let entry_path = safe_join(&dir, &manifest.entry);
                let enabled = enabled_map
                    .get(&manifest.id)
                    .copied()
                    .unwrap_or(false);
                // Enforce one-time approval for post-capture hook scripts
                let effective_enabled = if manifest.plugin_type == PluginType::PostCaptureHook {
                    enabled && self.is_hook_approved(&manifest.id)
                } else {
                    enabled
                };
                let (payload, load_error) = match entry_path {
                    Some(ref ep) => match load_plugin_payload(manifest.plugin_type, ep) {
                        Ok(p) => (Some(p), None),
                        Err(e) => (None, Some(e)),
                    },
                    None => (None, Some("Invalid plugin entry path".into())),
                };
                let overlay_active = match prev_state.get(&manifest.id).copied() {
                    Some((was_enabled, was_ov)) => {
                        if !was_enabled && effective_enabled {
                            true
                        } else {
                            was_ov && effective_enabled
                        }
                    }
                    None => effective_enabled,
                };

                loaded.push(LoadedPlugin {
                    manifest,
                    dir,
                    entry_path: entry_path.unwrap_or_default(),
                    enabled: effective_enabled,
                    overlay_active,
                    payload,
                    load_error,
                });
            }
        }
        self.plugins = loaded;

        // If active theme plugin was disabled or removed, fall back cleanly to built-in theme
        if let Some(ref tid) = self.active_theme_plugin_id {
            let still_valid = self.plugins.iter().any(|p| {
                p.enabled
                    && p.manifest.id == *tid
                    && matches!(p.payload, Some(PluginPayload::Theme(_)))
            });
            if !still_valid {
                self.active_theme_plugin_id = None;
            }
        }
    }

    pub fn enabled_map(&self) -> HashMap<String, bool> {
        self.plugins
            .iter()
            .map(|p| (p.manifest.id.clone(), p.enabled))
            .collect()
    }

    pub fn is_hook_approved(&self, id: &str) -> bool {
        self.approved_hooks.iter().any(|a| a == id)
    }

    pub fn approve_hook(&mut self, id: &str) {
        if !self.is_hook_approved(id) {
            self.approved_hooks.push(id.to_string());
        }
    }

    pub fn active_theme_palette(&self) -> Option<AppPalette> {
        let tid = self.active_theme_plugin_id.as_deref()?;
        for p in &self.plugins {
            if p.enabled && p.manifest.id == tid {
                if let Some(PluginPayload::Theme(pal)) = &p.payload {
                    return Some(*pal);
                }
            }
        }
        None
    }

    pub fn enabled_theme_plugins(&self) -> Vec<(String, String)> {
        self.plugins
            .iter()
            .filter(|p| p.enabled && matches!(p.payload, Some(PluginPayload::Theme(_))))
            .map(|p| (p.manifest.id.clone(), p.manifest.name.clone()))
            .collect()
    }

    pub fn active_overlay_shapes(&self) -> Vec<&[OverlayShape]> {
        self.plugins
            .iter()
            .filter(|p| p.enabled && p.overlay_active)
            .filter_map(|p| match &p.payload {
                Some(PluginPayload::Overlay(shapes)) => Some(shapes.as_slice()),
                _ => None,
            })
            .collect()
    }

    pub fn collect_enabled_profiles(&self) -> (Vec<TargetProfile>, Vec<SensorSpec>) {
        let mut targets = Vec::new();
        let mut sensors = Vec::new();
        for p in &self.plugins {
            if !p.enabled {
                continue;
            }
            if let Some(PluginPayload::Profile {
                targets: t,
                sensors: s,
            }) = &p.payload
            {
                targets.extend(t.iter().cloned());
                sensors.extend(s.iter().cloned());
            }
        }
        (targets, sensors)
    }

    /// Trigger all enabled & approved `post_capture_hook` plugins asynchronously without blocking UI/capture.
    pub fn trigger_post_capture_hooks(
        &self,
        file_path: &str,
        target: &str,
        camera: &str,
        filter: &str,
    ) {
        let ext = Path::new(file_path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "ser" | "avi" | "fits" | "fit") {
            return;
        }

        let hooks: Vec<(String, PathBuf)> = self
            .plugins
            .iter()
            .filter(|p| p.enabled && self.is_hook_approved(&p.manifest.id))
            .filter_map(|p| match &p.payload {
                Some(PluginPayload::PostCaptureHook(script)) => {
                    Some((p.manifest.name.clone(), script.clone()))
                }
                _ => None,
            })
            .collect();

        if hooks.is_empty() {
            return;
        }

        let file_s = file_path.to_string();
        let target_s = target.to_string();
        let camera_s = camera.to_string();
        let filter_s = filter.to_string();
        let log_arc = Arc::clone(&self.hook_logs);

        thread::Builder::new()
            .name("astrocap-plugin-hooks".into())
            .spawn(move || {
                for (name, script) in hooks {
                    let res = run_hook_script(&script, &file_s, &target_s, &camera_s, &filter_s);
                    let line = match res {
                        Ok(out) => {
                            let trim = out.trim();
                            if trim.is_empty() {
                                format!("[OK] {}: completed", name)
                            } else {
                                format!("[OK] {}: {}", name, trim.lines().next().unwrap_or(""))
                            }
                        }
                        Err(e) => format!("[ERR] {}: {}", name, e),
                    };
                    if let Ok(mut logs) = log_arc.lock() {
                        while logs.len() >= 40 {
                            logs.pop_front();
                        }
                        logs.push_back(line);
                    }
                }
            })
            .ok();
    }

    pub fn recent_hook_logs(&self) -> Vec<String> {
        self.hook_logs
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Generate lightweight disabled-by-default example templates for all 4 plugin types!
    pub fn generate_example_plugins(&mut self) -> Result<usize, String> {
        let _ = fs::create_dir_all(&self.plugins_dir);
        let mut created = 0usize;
        if seed_single_example_theme(&self.plugins_dir).is_ok() {
            created += 1;
        }
        if seed_example_overlay(&self.plugins_dir).is_ok() {
            created += 1;
        }
        if seed_example_profile(&self.plugins_dir).is_ok() {
            created += 1;
        }
        if seed_example_post_hook(&self.plugins_dir).is_ok() {
            created += 1;
        }
        let map = self.enabled_map();
        self.reload(&map);
        Ok(created)
    }

    /// Safely extract a community `.zip` plugin archive directly into `~/.config/astrocap/plugins/`
    /// and reload plugins immediately without restarting ASTROCAP.
    pub fn install_plugin_zip(&mut self, zip_path: &Path) -> Result<String, String> {
        if !zip_path.is_file() {
            return Err(format!("ZIP file not found: {}", zip_path.display()));
        }
        let staging = std::env::temp_dir().join(format!(
            "astrocap_zip_install_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

        // Extract using system `unzip` (or python3 zipfile fallback) into isolated staging dir first
        let unzip_ok = Command::new("unzip")
            .args(["-oq", zip_path.to_str().unwrap_or(""), "-d", staging.to_str().unwrap_or("")])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if !unzip_ok {
            let py_ok = Command::new("python3")
                .args([
                    "-c",
                    "import sys, zipfile, os; z=zipfile.ZipFile(sys.argv[1]); \
                     [z.extract(m, sys.argv[2]) for m in z.namelist() if not os.path.isabs(m) and '..' not in m.split('/')]",
                    zip_path.to_str().unwrap_or(""),
                    staging.to_str().unwrap_or(""),
                ])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !py_ok {
                let _ = fs::remove_dir_all(&staging);
                return Err("Could not extract .zip archive (install 'unzip' or verify archive)".into());
            }
        }

        // Locate manifest.json either at root of staging or inside a single top-level subfolder
        let plugin_root = if staging.join("manifest.json").is_file() {
            Some(staging.clone())
        } else {
            fs::read_dir(&staging).ok().and_then(|it| {
                it.flatten()
                    .map(|e| e.path())
                    .find(|p| p.is_dir() && p.join("manifest.json").is_file())
            })
        };

        let Some(src_dir) = plugin_root else {
            let _ = fs::remove_dir_all(&staging);
            return Err("Invalid plugin archive: missing manifest.json".into());
        };

        let raw = fs::read_to_string(src_dir.join("manifest.json")).map_err(|e| e.to_string())?;
        let manifest: PluginManifest =
            serde_json::from_str(&raw).map_err(|e| format!("Invalid manifest.json: {}", e))?;

        let folder_name: String = manifest
            .id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        if folder_name.is_empty() {
            let _ = fs::remove_dir_all(&staging);
            return Err("Plugin manifest has empty id".into());
        }

        let dest_dir = self.plugins_dir.join(&folder_name);
        let _ = fs::remove_dir_all(&dest_dir);
        copy_dir_recursive(&src_dir, &dest_dir)?;
        let _ = fs::remove_dir_all(&staging);

        let mut map = self.enabled_map();
        // Auto-enable safe non-script plugins on install; keep post_capture_hook disabled until user approves!
        if manifest.plugin_type != PluginType::PostCaptureHook {
            map.insert(manifest.id.clone(), true);
        }
        self.reload(&map);
        Ok(format!("Installed '{}' v{}", manifest.name, manifest.version))
    }

    pub fn open_plugins_folder(&self) {
        let _ = fs::create_dir_all(&self.plugins_dir);
        let _ = Command::new("xdg-open").arg(&self.plugins_dir).spawn();
    }
}

/// Optional native Linux file dialog helper for picking a `.zip` plugin file via `zenity` or `kdialog`.
pub fn pick_zip_file_dialog() -> Option<PathBuf> {
    if let Ok(out) = Command::new("zenity")
        .args([
            "--file-selection",
            "--title=Install ASTROCAP Plugin (.zip)",
            "--file-filter=Plugin archives (*.zip) | *.zip",
        ])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
    }
    if let Ok(out) = Command::new("kdialog")
        .args(["--getopenfilename", ".", "*.zip|ASTROCAP Plugin (*.zip)"])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
    }
    None
}

fn safe_join(base: &Path, rel: &str) -> Option<PathBuf> {
    let rel_p = Path::new(rel);
    if rel_p.is_absolute() {
        return None;
    }
    for comp in rel_p.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return None;
        }
    }
    Some(base.join(rel_p))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_dir() {
            copy_dir_recursive(&p, &target)?;
        } else {
            fs::copy(&p, &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn load_plugin_payload(ptype: PluginType, entry: &Path) -> Result<PluginPayload, String> {
    if !entry.is_file() {
        return Err(format!("Entry file not found: {}", entry.display()));
    }
    match ptype {
        PluginType::Theme => {
            let raw = fs::read_to_string(entry).map_err(|e| e.to_string())?;
            Ok(PluginPayload::Theme(parse_theme_json(&raw)?))
        }
        PluginType::Overlay => {
            let raw = fs::read_to_string(entry).map_err(|e| e.to_string())?;
            let ext = entry
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let shapes = if ext == "svg" {
                parse_svg_overlay(&raw)
            } else {
                parse_json_overlay(&raw)?
            };
            Ok(PluginPayload::Overlay(shapes))
        }
        PluginType::Profile => {
            let raw = fs::read_to_string(entry).map_err(|e| e.to_string())?;
            let (targets, sensors) = parse_profile_json(&raw)?;
            Ok(PluginPayload::Profile { targets, sensors })
        }
        PluginType::PostCaptureHook => Ok(PluginPayload::PostCaptureHook(entry.to_path_buf())),
    }
}

#[derive(Deserialize)]
struct ThemePluginJson {
    #[serde(default)]
    night_vision: Option<bool>,
    bg_deep: Option<String>,
    bg_panel: Option<String>,
    bg_card: Option<String>,
    bg_input: Option<String>,
    bg_control: Option<String>,
    bg_hover: Option<String>,
    bg_active: Option<String>,
    border: Option<String>,
    text_primary: Option<String>,
    text_muted: Option<String>,
    accent: Option<String>,
    good: Option<String>,
    warn: Option<String>,
    danger: Option<String>,
}

fn parse_hex_color(hex: &str) -> Option<Color32> {
    let s = hex.trim().trim_start_matches('#');
    if s.len() == 6 {
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        Some(Color32::from_rgb(r, g, b))
    } else if s.len() == 8 {
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        let a = u8::from_str_radix(&s[6..8], 16).ok()?;
        Some(Color32::from_rgba_unmultiplied(r, g, b, a))
    } else {
        None
    }
}

pub fn parse_theme_json(raw: &str) -> Result<AppPalette, String> {
    let spec: ThemePluginJson =
        serde_json::from_str(raw).map_err(|e| format!("Invalid theme JSON: {}", e))?;
    let mut p = AppPalette::for_mode(NightVisionMode::Off);
    p.night_vision = spec.night_vision.unwrap_or(true);
    if let Some(c) = spec.bg_deep.as_deref().and_then(parse_hex_color) {
        p.bg_deep = c;
    }
    if let Some(c) = spec.bg_panel.as_deref().and_then(parse_hex_color) {
        p.bg_panel = c;
    }
    if let Some(c) = spec.bg_card.as_deref().and_then(parse_hex_color) {
        p.bg_card = c;
    }
    if let Some(c) = spec.bg_input.as_deref().and_then(parse_hex_color) {
        p.bg_input = c;
    }
    if let Some(c) = spec.bg_control.as_deref().and_then(parse_hex_color) {
        p.bg_control = c;
    }
    if let Some(c) = spec.bg_hover.as_deref().and_then(parse_hex_color) {
        p.bg_hover = c;
    }
    if let Some(c) = spec.bg_active.as_deref().and_then(parse_hex_color) {
        p.bg_active = c;
    }
    if let Some(c) = spec.border.as_deref().and_then(parse_hex_color) {
        p.border = c;
    }
    if let Some(c) = spec.text_primary.as_deref().and_then(parse_hex_color) {
        p.text_primary = c;
    }
    if let Some(c) = spec.text_muted.as_deref().and_then(parse_hex_color) {
        p.text_muted = c;
    }
    if let Some(c) = spec.accent.as_deref().and_then(parse_hex_color) {
        p.accent = c;
        p.accent_soft = Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 64);
        p.hist_luma = c;
    }
    if let Some(c) = spec.good.as_deref().and_then(parse_hex_color) {
        p.good = c;
        p.ideal_band = Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 36);
    }
    if let Some(c) = spec.warn.as_deref().and_then(parse_hex_color) {
        p.warn = c;
    }
    if let Some(c) = spec.danger.as_deref().and_then(parse_hex_color) {
        p.danger = c;
        p.rec_red = c;
    }
    Ok(p)
}

#[derive(Deserialize)]
struct OverlayFileJson {
    #[serde(default)]
    shapes: Vec<OverlayShapeJson>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum OverlayShapeJson {
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: Option<String>,
        #[serde(default = "default_stroke")]
        stroke: f32,
    },
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
        color: Option<String>,
        #[serde(default = "default_stroke")]
        stroke: f32,
    },
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: Option<String>,
        #[serde(default = "default_stroke")]
        stroke: f32,
    },
    Text {
        x: f32,
        y: f32,
        label: String,
        color: Option<String>,
    },
}

fn default_stroke() -> f32 {
    1.2
}

pub fn parse_json_overlay(raw: &str) -> Result<Vec<OverlayShape>, String> {
    let parsed: OverlayFileJson =
        serde_json::from_str(raw).map_err(|e| format!("Invalid overlay JSON: {}", e))?;
    let mut out = Vec::with_capacity(parsed.shapes.len());
    for s in parsed.shapes {
        match s {
            OverlayShapeJson::Line { x1, y1, x2, y2, color, stroke } => out.push(OverlayShape::Line {
                x1,
                y1,
                x2,
                y2,
                color: color.as_deref().and_then(parse_hex_color),
                stroke: stroke.clamp(0.5, 6.0),
            }),
            OverlayShapeJson::Circle { cx, cy, r, color, stroke } => out.push(OverlayShape::Circle {
                cx,
                cy,
                r,
                color: color.as_deref().and_then(parse_hex_color),
                stroke: stroke.clamp(0.5, 6.0),
            }),
            OverlayShapeJson::Rect { x, y, w, h, color, stroke } => out.push(OverlayShape::Rect {
                x,
                y,
                w,
                h,
                color: color.as_deref().and_then(parse_hex_color),
                stroke: stroke.clamp(0.5, 6.0),
            }),
            OverlayShapeJson::Text { x, y, label, color } => out.push(OverlayShape::Text {
                x,
                y,
                label,
                color: color.as_deref().and_then(parse_hex_color),
            }),
        }
    }
    Ok(out)
}

/// Lightweight pure-Rust SVG parser for preview overlays (`<line>`, `<circle>`, `<rect>`).
pub fn parse_svg_overlay(svg: &str) -> Vec<OverlayShape> {
    let mut vb_w = 100.0f32;
    let mut vb_h = 100.0f32;
    if let Some(vb) = extract_xml_attr(svg, "viewBox") {
        let nums: Vec<f32> = vb
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            vb_w = nums[2];
            vb_h = nums[3];
        }
    }

    let mut shapes = Vec::new();
    let mut rest = svg;
    while let Some(lt) = rest.find('<') {
        let after = &rest[lt + 1..];
        let Some(gt) = after.find('>') else { break };
        let tag = &after[..gt];
        rest = &after[gt + 1..];
        let trimmed = tag.trim();
        let col = extract_xml_attr(trimmed, "stroke").and_then(parse_hex_color);
        let sw = extract_xml_attr(trimmed, "stroke-width")
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(1.2)
            .clamp(0.5, 6.0);

        if trimmed.starts_with("line") {
            let x1 = xml_f32(trimmed, "x1", 0.0) / vb_w;
            let y1 = xml_f32(trimmed, "y1", 0.0) / vb_h;
            let x2 = xml_f32(trimmed, "x2", vb_w) / vb_w;
            let y2 = xml_f32(trimmed, "y2", vb_h) / vb_h;
            shapes.push(OverlayShape::Line { x1, y1, x2, y2, color: col, stroke: sw });
        } else if trimmed.starts_with("circle") {
            let cx = xml_f32(trimmed, "cx", vb_w * 0.5) / vb_w;
            let cy = xml_f32(trimmed, "cy", vb_h * 0.5) / vb_h;
            let r = xml_f32(trimmed, "r", vb_w * 0.1) / vb_w.min(vb_h);
            shapes.push(OverlayShape::Circle { cx, cy, r, color: col, stroke: sw });
        } else if trimmed.starts_with("rect") {
            let x = xml_f32(trimmed, "x", 0.0) / vb_w;
            let y = xml_f32(trimmed, "y", 0.0) / vb_h;
            let w = xml_f32(trimmed, "width", 0.0) / vb_w;
            let h = xml_f32(trimmed, "height", 0.0) / vb_h;
            if w > 0.0 && h > 0.0 {
                shapes.push(OverlayShape::Rect { x, y, w, h, color: col, stroke: sw });
            }
        }
    }
    shapes
}

fn extract_xml_attr<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    for q in ['"', '\''] {
        let pat = format!("{}={}", key, q);
        if let Some(pos) = tag.find(&pat) {
            let rest = &tag[pos + pat.len()..];
            if let Some(end) = rest.find(q) {
                return Some(&rest[..end]);
            }
        }
    }
    None
}

fn xml_f32(tag: &str, key: &str, default: f32) -> f32 {
    extract_xml_attr(tag, key)
        .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok())
        .unwrap_or(default)
}

#[derive(Deserialize)]
struct ProfilePluginJson {
    #[serde(default)]
    targets: Vec<PluginTargetSpec>,
    #[serde(default)]
    sensors: Vec<PluginSensorSpec>,
}

#[derive(Deserialize)]
struct PluginTargetSpec {
    name: String,
    target_name: Option<String>,
    exposure_ms: Option<f64>,
    gain: Option<f32>,
    cutout_w: Option<u32>,
    cutout_h: Option<u32>,
    winjupos_naming: Option<bool>,
    limit_seconds: Option<u64>,
}

#[derive(Deserialize)]
struct PluginSensorSpec {
    model_name: String,
    sensor_name: Option<String>,
    pixel_size_um: Option<f32>,
    max_width: Option<u32>,
    max_height: Option<u32>,
    bit_depth: Option<u32>,
    bayer: Option<String>,
    recommended_gain: Option<f32>,
    recommended_offset: Option<f32>,
}

pub fn parse_profile_json(raw: &str) -> Result<(Vec<TargetProfile>, Vec<SensorSpec>), String> {
    let spec: ProfilePluginJson =
        serde_json::from_str(raw).map_err(|e| format!("Invalid profile JSON: {}", e))?;
    let mut targets = Vec::new();
    for t in spec.targets {
        let mut ctrl = CameraControls::default();
        if let Some(ms) = t.exposure_ms {
            ctrl.exposure_us = (ms * 1000.0).clamp(1.0, 600_000_000.0);
        }
        if let Some(g) = t.gain {
            ctrl.gain = g.clamp(0.0, 600.0);
        }
        targets.push(TargetProfile {
            name: t.name.clone(),
            target_name: t.target_name.unwrap_or(t.name),
            controls: ctrl,
            cutout_w: t.cutout_w.unwrap_or(320),
            cutout_h: t.cutout_h.unwrap_or(320),
            cutout_enabled: false,
            winjupos_naming: t.winjupos_naming.unwrap_or(true),
            format: CaptureFormat::Ser,
            limit: CaptureLimit::Seconds(t.limit_seconds.unwrap_or(120)),
        });
    }

    let mut sensors = Vec::new();
    for s in spec.sensors {
        let bayer = match s
            .bayer
            .as_deref()
            .unwrap_or("RGGB")
            .to_ascii_uppercase()
            .as_str()
        {
            "BGGR" => BayerPattern::Bggr,
            "GRBG" => BayerPattern::Grbg,
            "GBRG" => BayerPattern::Gbrg,
            "MONO" | "OFF" | "NONE" => BayerPattern::Off,
            _ => BayerPattern::Rggb,
        };
        sensors.push(SensorSpec {
            model_name: s.model_name.clone(),
            sensor_name: s.sensor_name.unwrap_or(s.model_name),
            pixel_size_um: s.pixel_size_um.unwrap_or(2.9),
            max_width: s.max_width.unwrap_or(1920),
            max_height: s.max_height.unwrap_or(1080),
            bit_depth: s.bit_depth.unwrap_or(12),
            is_color: bayer != BayerPattern::Off,
            native_bayer: bayer,
            recommended_gain: s.recommended_gain,
            recommended_offset: s.recommended_offset,
            source: SensorSource::Plugin,
        });
    }
    Ok((targets, sensors))
}

fn run_hook_script(
    script: &Path,
    file_path: &str,
    target: &str,
    camera: &str,
    filter: &str,
) -> Result<String, String> {
    let ext = script
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut cmd = match ext.as_str() {
        "sh" => {
            let mut c = Command::new("sh");
            c.arg(script);
            c
        }
        "py" => {
            let mut c = Command::new("python3");
            c.arg(script);
            c
        }
        "js" => {
            let mut c = Command::new("node");
            c.arg(script);
            c
        }
        _ => Command::new(script),
    };
    cmd.env("ASTROCAP_FILE", file_path)
        .env("ASTROCAP_TARGET", target)
        .env("ASTROCAP_CAMERA", camera)
        .env("ASTROCAP_FILTER", filter);
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("Exit code {:?}", out.status.code())
        } else {
            stderr
        })
    }
}

fn seed_single_example_theme(base: &Path) -> Result<(), String> {
    let dir = base.join("example-emerald-theme");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let manifest = r#"{
  "id": "example-emerald-theme",
  "name": "Emerald Starlight Theme",
  "version": "1.0.0",
  "author": "ASTROCAP Community",
  "description": "Example custom low-glare emerald theme plugin (disabled by default).",
  "type": "theme",
  "entry": "theme.json"
}
"#;
    let theme = r##"{
  "night_vision": true,
  "bg_deep": "#020B06",
  "bg_panel": "#05170D",
  "bg_card": "#092415",
  "bg_input": "#04120A",
  "bg_control": "#0E3520",
  "bg_hover": "#154A2D",
  "bg_active": "#1D613B",
  "border": "#195A36",
  "text_primary": "#6BFFAD",
  "text_muted": "#3BC97A",
  "accent": "#22E57A",
  "good": "#4ADE80",
  "warn": "#FACC15",
  "danger": "#F87171"
}
"##;
    fs::write(dir.join("manifest.json"), manifest).map_err(|e| e.to_string())?;
    fs::write(dir.join("theme.json"), theme).map_err(|e| e.to_string())?;
    Ok(())
}

fn seed_example_overlay(base: &Path) -> Result<(), String> {
    let dir = base.join("example-reticle-overlay");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let manifest = r#"{
  "id": "example-reticle-overlay",
  "name": "Solar/Lunar Framing Box (SVG)",
  "version": "1.0.0",
  "author": "ASTROCAP Community",
  "description": "Example SVG preview-only framing overlay plugin.",
  "type": "overlay",
  "entry": "overlay.svg"
}
"#;
    let svg = r##"<svg viewBox="0 0 100 100" xmlns="http://www.w3.org/2000/svg">
  <rect x="20" y="20" width="60" height="60" stroke="#38BDF8" stroke-width="1.2" fill="none"/>
  <circle cx="50" cy="50" r="24" stroke="#FACC15" stroke-width="1.1" fill="none"/>
  <line x1="50" y1="10" x2="50" y2="90" stroke="#38BDF8" stroke-width="0.9"/>
  <line x1="10" y1="50" x2="90" y2="50" stroke="#38BDF8" stroke-width="0.9"/>
</svg>
"##;
    fs::write(dir.join("manifest.json"), manifest).map_err(|e| e.to_string())?;
    fs::write(dir.join("overlay.svg"), svg).map_err(|e| e.to_string())?;
    Ok(())
}

fn seed_example_profile(base: &Path) -> Result<(), String> {
    let dir = base.join("example-target-profile");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let manifest = r#"{
  "id": "example-target-profile",
  "name": "Community Planetary Presets",
  "version": "1.0.0",
  "author": "ASTROCAP Community",
  "description": "Adds Venus UV and Uranus IR presets without overwriting built-in targets.",
  "type": "profile",
  "entry": "profiles.json"
}
"#;
    let profiles = r#"{
  "targets": [
    {
      "name": "Venus (UV)",
      "target_name": "Venus",
      "exposure_ms": 8.0,
      "gain": 120.0,
      "cutout_w": 240,
      "cutout_h": 240,
      "winjupos_naming": true,
      "limit_seconds": 180
    },
    {
      "name": "Uranus (IR685)",
      "target_name": "Uranus",
      "exposure_ms": 60.0,
      "gain": 280.0,
      "cutout_w": 200,
      "cutout_h": 200,
      "winjupos_naming": true,
      "limit_seconds": 300
    }
  ],
  "sensors": [
    {
      "model_name": "Community IMX678 Planetary",
      "sensor_name": "IMX678",
      "pixel_size_um": 2.0,
      "max_width": 3840,
      "max_height": 2160,
      "bit_depth": 12,
      "bayer": "RGGB",
      "recommended_gain": 180.0
    }
  ]
}
"#;
    fs::write(dir.join("manifest.json"), manifest).map_err(|e| e.to_string())?;
    fs::write(dir.join("profiles.json"), profiles).map_err(|e| e.to_string())?;
    Ok(())
}

fn seed_example_post_hook(base: &Path) -> Result<(), String> {
    let dir = base.join("example-post-hook");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let manifest = r#"{
  "id": "example-post-hook",
  "name": "Capture Logger Hook (.sh)",
  "version": "1.0.0",
  "author": "ASTROCAP Community",
  "description": "Example post-capture script logging ASTROCAP_FILE, TARGET, CAMERA, and FILTER.",
  "type": "post_capture_hook",
  "entry": "on_capture.sh"
}
"#;
    let script = r#"#!/bin/sh
echo "Captured $ASTROCAP_TARGET ($ASTROCAP_FILTER) on $ASTROCAP_CAMERA -> $ASTROCAP_FILE"
"#;
    fs::write(dir.join("manifest.json"), manifest).map_err(|e| e.to_string())?;
    fs::write(dir.join("on_capture.sh"), script).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_phase10_plugin_system_theme_overlay_profile_and_post_capture_hook() {
        let tmp = std::env::temp_dir().join("astrocap_phase10_plugins_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let mut mgr = PluginManager {
            plugins_dir: tmp.clone(),
            plugins: Vec::new(),
            approved_hooks: vec!["example-post-hook".into()],
            active_theme_plugin_id: Some("example-emerald-theme".into()),
            hook_logs: Arc::new(Mutex::new(VecDeque::new())),
        };

        assert_eq!(mgr.generate_example_plugins().unwrap(), 4);

        let mut enable_all = HashMap::new();
        enable_all.insert("example-emerald-theme".into(), true);
        enable_all.insert("example-reticle-overlay".into(), true);
        enable_all.insert("example-target-profile".into(), true);
        enable_all.insert("example-post-hook".into(), true);
        mgr.reload(&enable_all);
        mgr.active_theme_plugin_id = Some("example-emerald-theme".into());

        assert_eq!(mgr.plugins.len(), 4);
        assert!(mgr.plugins.iter().all(|p| p.load_error.is_none()));

        // 1. Theme plugin produces custom AppPalette
        let pal = mgr.active_theme_palette().expect("Theme palette loaded");
        assert_eq!(pal.bg_deep, Color32::from_rgb(0x02, 0x0B, 0x06));
        assert_eq!(pal.accent, Color32::from_rgb(0x22, 0xE5, 0x7A));

        // 2. SVG overlay plugin parses shapes cleanly
        let ov = mgr.active_overlay_shapes();
        assert_eq!(ov.len(), 1);
        assert_eq!(ov[0].len(), 4);

        // 3. Profile plugin loads community targets & sensors
        let (targets, sensors) = mgr.collect_enabled_profiles();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].name, "Venus (UV)");
        assert_eq!(sensors.len(), 1);
        assert_eq!(sensors[0].sensor_name, "IMX678");

        // 4. Post-capture hook script runs cleanly with ASTROCAP_* env vars
        let hook_script = tmp.join("example-post-hook/on_capture.sh");
        let out = run_hook_script(
            &hook_script,
            "/tmp/2026-12-07-2300_0-Jup.ser",
            "Jupiter",
            "SV105C",
            "IR685",
        )
        .unwrap();
        assert!(out.contains("Jupiter"));
        assert!(out.contains("IR685"));
        assert!(out.contains("SV105C"));
        assert!(out.contains("2026-12-07-2300_0-Jup.ser"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
