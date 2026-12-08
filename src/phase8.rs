use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// ============================================================================
// 1. Lunar & Solar Mosaic Planner (INDI Auto-Slew + Manual Assisted Mode)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MosaicPanelStatus {
    Pending,
    Capturing,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MosaicPhase {
    Idle,
    SlewingWaitSettle,
    WaitingManualSlew,
    CapturingPanel,
    Finished,
}

#[derive(Debug, Clone)]
pub struct MosaicPlanner {
    pub open: bool,
    pub rows: usize,
    pub cols: usize,
    pub overlap_pct: f32,
    pub settle_delay_secs: f32,
    /// Approximate sensor FOV width & height in arcminutes (used for INDI RA/Dec step offsets)
    pub fov_w_arcmin: f32,
    pub fov_h_arcmin: f32,
    pub manual_mode: bool,
    pub phase: MosaicPhase,
    pub panels: Vec<MosaicPanelStatus>,
    pub current_idx: usize,
    pub prev_grid_pos: Option<(usize, usize)>,
    pub settle_until: Option<Instant>,
    pub status_msg: String,
}

impl Default for MosaicPlanner {
    fn default() -> Self {
        Self {
            open: false,
            rows: 2,
            cols: 2,
            overlap_pct: 20.0,
            settle_delay_secs: 2.0,
            fov_w_arcmin: 12.0,
            fov_h_arcmin: 9.0,
            manual_mode: false,
            phase: MosaicPhase::Idle,
            panels: vec![MosaicPanelStatus::Pending; 4],
            current_idx: 0,
            prev_grid_pos: None,
            settle_until: None,
            status_msg: String::new(),
        }
    }
}

impl MosaicPlanner {
    pub fn total_panels(&self) -> usize {
        self.rows.max(1) * self.cols.max(1)
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.phase, MosaicPhase::Idle | MosaicPhase::Finished)
    }

    pub fn ensure_grid_size(&mut self) {
        self.rows = self.rows.clamp(1, 8);
        self.cols = self.cols.clamp(1, 8);
        let n = self.total_panels();
        if self.panels.len() != n {
            self.panels = vec![MosaicPanelStatus::Pending; n];
            self.current_idx = 0;
            self.prev_grid_pos = None;
            if self.is_active() {
                self.phase = MosaicPhase::Idle;
            }
        }
    }

    pub fn set_grid(&mut self, rows: usize, cols: usize) {
        self.rows = rows.clamp(1, 8);
        self.cols = cols.clamp(1, 8);
        self.panels = vec![MosaicPanelStatus::Pending; self.rows * self.cols];
        self.current_idx = 0;
        self.prev_grid_pos = None;
        self.phase = MosaicPhase::Idle;
    }

    pub fn reset(&mut self) {
        for p in &mut self.panels {
            *p = MosaicPanelStatus::Pending;
        }
        self.current_idx = 0;
        self.prev_grid_pos = None;
        self.settle_until = None;
        self.phase = MosaicPhase::Idle;
        self.status_msg.clear();
    }

    pub fn index_to_rc(&self, idx: usize) -> (usize, usize) {
        let c = self.cols.max(1);
        (idx / c, idx % c)
    }

    /// Standard 1-based panel tag appended to capture filenames, e.g. `Panel_R1C2`.
    pub fn panel_tag(&self, idx: usize) -> String {
        let (r, c) = self.index_to_rc(idx);
        format!("Panel_R{}C{}", r + 1, c + 1)
    }

    /// Compute RA and Dec step offsets (arcseconds) needed to move from `from_rc` to `to_rc`.
    pub fn slew_offset_arcsec(&self, from_rc: (usize, usize), to_rc: (usize, usize)) -> (f64, f64) {
        let eff = (1.0 - (self.overlap_pct / 100.0).clamp(0.0, 0.75)) as f64;
        let step_ra = self.fov_w_arcmin.max(0.5) as f64 * 60.0 * eff;
        let step_dec = self.fov_h_arcmin.max(0.5) as f64 * 60.0 * eff;
        let dc = to_rc.1 as f64 - from_rc.1 as f64;
        let dr = to_rc.0 as f64 - from_rc.0 as f64;
        (dc * step_ra, -dr * step_dec)
    }

    pub fn done_count(&self) -> usize {
        self.panels
            .iter()
            .filter(|&&s| s == MosaicPanelStatus::Done)
            .count()
    }

    /// Prepare to move to panel `idx`. Returns `Some((d_ra_arcsec, d_dec_arcsec))` if INDI mount should slew.
    pub fn select_panel_for_capture(
        &mut self,
        idx: usize,
        indi_mount_live: bool,
    ) -> Option<(f64, f64)> {
        self.ensure_grid_size();
        if idx >= self.panels.len() {
            self.phase = MosaicPhase::Finished;
            return None;
        }
        self.current_idx = idx;
        let target_rc = self.index_to_rc(idx);
        let use_manual = self.manual_mode || !indi_mount_live;

        let slew = if let Some(prev_rc) = self.prev_grid_pos {
            if prev_rc != target_rc {
                Some(self.slew_offset_arcsec(prev_rc, target_rc))
            } else {
                None
            }
        } else {
            None
        };
        self.prev_grid_pos = Some(target_rc);

        if use_manual {
            self.phase = MosaicPhase::WaitingManualSlew;
            self.status_msg = format!(
                "Manual: Slew to R{}C{} then click Capture Panel",
                target_rc.0 + 1,
                target_rc.1 + 1
            );
            None
        } else {
            self.phase = MosaicPhase::SlewingWaitSettle;
            let delay = if slew.is_some() {
                self.settle_delay_secs.max(0.1)
            } else {
                0.2
            };
            self.settle_until = Some(Instant::now() + Duration::from_secs_f32(delay));
            self.status_msg = format!(
                "Settling R{}C{} ({:.1}s)...",
                target_rc.0 + 1,
                target_rc.1 + 1,
                delay
            );
            slew
        }
    }

    pub fn next_pending_panel(&self) -> Option<usize> {
        self.panels
            .iter()
            .position(|&s| s == MosaicPanelStatus::Pending)
    }

    pub fn settle_remaining_s(&self) -> f32 {
        self.settle_until
            .map(|u| u.saturating_duration_since(Instant::now()).as_secs_f32())
            .unwrap_or(0.0)
    }
}

// ============================================================================
// 2. Advanced Session Sequencer (JSON Save / Load + Step Execution Engine)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum SequenceAction {
    SwitchFilter {
        slot: usize,
    },
    RunAutoFocus,
    SetExposureGain {
        exposure_ms: f64,
        gain: f32,
    },
    WaitDelay {
        seconds: u64,
    },
    Capture {
        count: u32,
        limit_seconds: u64,
        limit_frames: u64,
        use_frames: bool,
    },
    ParkMount,
}

impl SequenceAction {
    pub fn summary(&self, filter_names: &[String]) -> String {
        match self {
            Self::SwitchFilter { slot } => {
                let name = filter_names
                    .get(*slot)
                    .map(|s| s.as_str())
                    .unwrap_or("Slot");
                format!("Filter -> {}: {}", slot + 1, name)
            }
            Self::RunAutoFocus => "Auto-Focus (V-Curve)".into(),
            Self::SetExposureGain { exposure_ms, gain } => {
                format!("Exp {:.1}ms • Gain {:.0}", exposure_ms, gain)
            }
            Self::WaitDelay { seconds } => format!("Wait {}s", seconds),
            Self::Capture {
                count,
                limit_seconds,
                limit_frames,
                use_frames,
            } => {
                if *use_frames {
                    format!("Capture {}x {} frames", count, limit_frames)
                } else {
                    format!("Capture {}x {}s", count, limit_seconds)
                }
            }
            Self::ParkMount => "Park Mount (INDI)".into(),
        }
    }

    pub fn estimated_secs(&self) -> f64 {
        match self {
            Self::SwitchFilter { .. } => 2.0,
            Self::RunAutoFocus => 15.0,
            Self::SetExposureGain { .. } => 0.5,
            Self::WaitDelay { seconds } => *seconds as f64,
            Self::Capture {
                count,
                limit_seconds,
                limit_frames,
                use_frames,
            } => {
                let per = if *use_frames {
                    (*limit_frames as f64 / 30.0).max(2.0)
                } else {
                    *limit_seconds as f64
                };
                (*count as f64) * per
            }
            Self::ParkMount => 3.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SequenceFile {
    pub name: String,
    pub steps: Vec<SequenceAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceRunState {
    Idle,
    Running,
    Paused,
    Completed,
}

#[derive(Debug, Clone)]
pub struct SessionSequencer {
    pub name: String,
    pub steps: Vec<SequenceAction>,
    pub state: SequenceRunState,
    pub current_step: usize,
    pub step_started: bool,
    pub capture_sub_done: u32,
    pub wait_until: Option<Instant>,
    pub run_started_at: Option<Instant>,
    pub status_line: String,
}

impl Default for SessionSequencer {
    fn default() -> Self {
        Self {
            name: "RGB_Planetary_Session".into(),
            steps: vec![
                SequenceAction::SwitchFilter { slot: 0 },
                SequenceAction::SetExposureGain {
                    exposure_ms: 12.0,
                    gain: 65.0,
                },
                SequenceAction::Capture {
                    count: 1,
                    limit_seconds: 60,
                    limit_frames: 1500,
                    use_frames: false,
                },
                SequenceAction::SwitchFilter { slot: 4 },
                SequenceAction::Capture {
                    count: 1,
                    limit_seconds: 60,
                    limit_frames: 1500,
                    use_frames: false,
                },
            ],
            state: SequenceRunState::Idle,
            current_step: 0,
            step_started: false,
            capture_sub_done: 0,
            wait_until: None,
            run_started_at: None,
            status_line: String::new(),
        }
    }
}

impl SessionSequencer {
    pub fn is_running(&self) -> bool {
        self.state == SequenceRunState::Running
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state, SequenceRunState::Running | SequenceRunState::Paused)
    }

    pub fn add_step(&mut self, action: SequenceAction) {
        self.steps.push(action);
    }

    pub fn move_up(&mut self, idx: usize) {
        if idx > 0 && idx < self.steps.len() {
            self.steps.swap(idx, idx - 1);
        }
    }

    pub fn move_down(&mut self, idx: usize) {
        if idx + 1 < self.steps.len() {
            self.steps.swap(idx, idx + 1);
        }
    }

    pub fn duplicate(&mut self, idx: usize) {
        if let Some(s) = self.steps.get(idx).cloned() {
            self.steps.insert(idx + 1, s);
        }
    }

    pub fn delete(&mut self, idx: usize) {
        if idx < self.steps.len() {
            self.steps.remove(idx);
        }
    }

    pub fn start(&mut self) -> Result<(), String> {
        if self.steps.is_empty() {
            return Err("Add at least one step to the sequence first".into());
        }
        self.state = SequenceRunState::Running;
        self.current_step = 0;
        self.step_started = false;
        self.capture_sub_done = 0;
        self.wait_until = None;
        self.run_started_at = Some(Instant::now());
        self.status_line = format!("Running step 1/{}", self.steps.len());
        Ok(())
    }

    pub fn toggle_pause(&mut self) {
        match self.state {
            SequenceRunState::Running => {
                self.state = SequenceRunState::Paused;
                self.status_line = format!("Paused at step {}/{}", self.current_step + 1, self.steps.len());
            }
            SequenceRunState::Paused => {
                self.state = SequenceRunState::Running;
                self.status_line = format!("Resumed step {}/{}", self.current_step + 1, self.steps.len());
            }
            _ => {}
        }
    }

    pub fn stop(&mut self) {
        self.state = SequenceRunState::Idle;
        self.step_started = false;
        self.wait_until = None;
        self.status_line = "Stopped cleanly".into();
    }

    pub fn advance_step(&mut self) {
        self.current_step += 1;
        self.step_started = false;
        self.capture_sub_done = 0;
        self.wait_until = None;
        if self.current_step >= self.steps.len() {
            self.state = SequenceRunState::Completed;
            self.status_line = "Sequence completed".into();
        } else {
            self.status_line = format!("Step {}/{}", self.current_step + 1, self.steps.len());
        }
    }

    pub fn elapsed_secs(&self) -> f64 {
        self.run_started_at
            .map(|t| t.elapsed().as_secs_f64())
            .unwrap_or(0.0)
    }

    pub fn estimated_remaining_secs(&self) -> f64 {
        if self.current_step >= self.steps.len() {
            return 0.0;
        }
        self.steps[self.current_step..]
            .iter()
            .map(|s| s.estimated_secs())
            .sum()
    }

    pub fn sequence_file_path(&self, base_dir: &str) -> PathBuf {
        let clean: String = self
            .name
            .trim()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .collect();
        let fname = if clean.is_empty() { "sequence".into() } else { clean };
        PathBuf::from(base_dir)
            .join("sequences")
            .join(format!("{}.json", fname))
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let payload = SequenceFile {
            name: self.name.clone(),
            steps: self.steps.clone(),
        };
        let json = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
        fs::write(path, json).map_err(|e| e.to_string())
    }

    pub fn load_from_path(&mut self, path: &Path) -> Result<(), String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("Load sequence failed: {}", e))?;
        let parsed: SequenceFile = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        self.name = parsed.name;
        self.steps = parsed.steps;
        self.state = SequenceRunState::Idle;
        self.current_step = 0;
        self.step_started = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_phase8_mosaic_planner_grid_offsets_and_panel_tags() {
        let mut mp = MosaicPlanner::default();
        mp.set_grid(3, 4);
        mp.overlap_pct = 25.0;
        mp.fov_w_arcmin = 12.0; // 720" -> 75% = 540"
        mp.fov_h_arcmin = 8.0;  // 480" -> 75% = 360"
        assert_eq!(mp.total_panels(), 12);
        assert_eq!(mp.panel_tag(0), "Panel_R1C1");
        assert_eq!(mp.panel_tag(5), "Panel_R2C2");

        let (dra, ddec) = mp.slew_offset_arcsec((0, 0), (1, 2));
        assert!((dra - 1080.0).abs() < 0.01);
        assert!((ddec - (-360.0)).abs() < 0.01);

        // First panel has no slew delta; second panel slews +540" RA when INDI mount is live
        assert!(mp.select_panel_for_capture(0, true).is_none());
        assert_eq!(mp.phase, MosaicPhase::SlewingWaitSettle);
        let slew2 = mp.select_panel_for_capture(1, true).unwrap();
        assert!((slew2.0 - 540.0).abs() < 0.01);
        assert!(slew2.1.abs() < 0.01);

        // Manual fallback when INDI mount is offline
        assert!(mp.select_panel_for_capture(2, false).is_none());
        assert_eq!(mp.phase, MosaicPhase::WaitingManualSlew);
    }

    #[test]
    fn test_phase8_sequencer_reorder_duplicate_and_json_persistence() {
        let mut seq = SessionSequencer::default();
        let initial_len = seq.steps.len();
        seq.add_step(SequenceAction::ParkMount);
        assert_eq!(seq.steps.len(), initial_len + 1);
        seq.move_up(initial_len);
        assert_eq!(seq.steps[initial_len - 1], SequenceAction::ParkMount);
        seq.duplicate(initial_len - 1);
        assert_eq!(seq.steps[initial_len], SequenceAction::ParkMount);
        seq.delete(initial_len);
        assert_eq!(seq.steps.len(), initial_len + 1);

        let tmp = std::env::temp_dir().join("astrocap_phase8_seq_test.json");
        seq.save_to_path(&tmp).unwrap();
        let mut loaded = SessionSequencer::default();
        loaded.steps.clear();
        loaded.load_from_path(&tmp).unwrap();
        assert_eq!(loaded.steps, seq.steps);
        let _ = fs::remove_file(&tmp);
    }
}
