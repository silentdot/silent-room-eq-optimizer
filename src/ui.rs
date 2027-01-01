use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use rune_kit_core::SelectState;

use crate::apo::{ApoMode, ApoStatus, EqManager};
use crate::audio::{
    AudioDeviceList, LevelCheckConfig, LevelCheckEvent, LiveMeterConfig, LiveMeterEvent,
    MeasureEvent, OutputChannelMode, SweepConfig, TruePlayConfig, TruePlayEvent,
    list_audio_devices, spawn_level_check, spawn_live_spl_meter, spawn_sweep_measurement,
    spawn_trueplay_scan,
};
use crate::calibration::CalibrationFile;
use crate::dsp::{
    FrequencyResponse, LiveSplReading, MeasurementResult, SmoothingMode, blend_listening_and_room,
    simulate_room_measurement,
};
use crate::eq::{
    DeviceProfile, EqSolution, TargetCurve, compute_auto_gain_match, evaluate_filter_bank,
    optimize_eq,
};
use crate::history::{MeasurementHistoryEntry, MeasurementHistoryStore};

pub use crate::ui_view::{TITLEBAR_HEIGHT, view};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    Prepare,
    Measuring,
    Review,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanZone {
    ListeningPosition,
    RoomScan,
    Combined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveEqSource {
    ListeningPosition,
    RoomScan,
    Combined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreqRangePreset {
    BassSchroeder,
    FullRange,
}

impl FreqRangePreset {
    pub fn max_hz(self) -> f64 {
        match self {
            Self::BassSchroeder => 500.0,
            Self::FullRange => 18_000.0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum MeasurePhase {
    Idle,
    Running {
        fraction: f32,
        rms_dbfs: f32,
        stage: String,
    },
    TruePlayRunning {
        elapsed_sec: f32,
        max_sec: f32,
        frames_captured: usize,
        stability_pct: f32,
        rms_dbfs: f32,
    },
}

#[derive(Debug, Clone)]
pub enum Notice {
    Info(String),
    Success(String),
    Error(String),
}

pub struct AppState {
    // Wizard UI state
    pub step: WizardStep,
    pub selected_scan_zone: ScanZone,
    pub current_scan_zone: ScanZone,
    pub pending_room_phase: bool,
    pub show_settings: bool,
    pub show_filter_details: bool,
    pub confirmed_permanent: bool,

    // Hardware & calibration
    pub devices: AudioDeviceList,
    pub selected_input: Option<String>,
    pub selected_output: Option<String>,
    pub input_select: SelectState,
    pub output_select: SelectState,

    pub calibrations: Vec<CalibrationFile>,
    pub selected_cal_idx: Option<usize>,
    pub cal_select: SelectState,

    // Sweep settings
    pub channel_mode: OutputChannelMode,
    pub duration_idx: usize, // 0=3s, 1=5s, 2=8s
    pub level_idx: usize,    // 0=-18dB, 1=-12dB, 2=-6dB

    // Live measurement worker state
    pub measure_phase: MeasurePhase,
    pub measure_rx: Option<Receiver<MeasureEvent>>,
    pub measure_cancel: Option<Arc<AtomicBool>>,
    pub trueplay_rx: Option<Receiver<TruePlayEvent>>,
    pub trueplay_stop: Option<Arc<AtomicBool>>,
    pub level_check_running: bool,
    pub level_check_has_result: bool,
    pub level_check_rms: f32,
    pub level_check_peak: f32,
    pub level_check_reading: Option<LiveSplReading>,
    pub level_check_elapsed: f32,
    pub level_check_max: f32,
    pub level_check_restore_apo: bool,
    pub level_check_rx: Option<Receiver<LevelCheckEvent>>,
    pub level_check_stop: Option<Arc<AtomicBool>>,
    pub live_meter_active: bool,
    pub show_spl_iso_panel: bool,
    pub live_spl: Option<LiveSplReading>,
    pub live_meter_rx: Option<Receiver<LiveMeterEvent>>,
    pub live_meter_stop: Option<Arc<AtomicBool>>,
    pub live_meter_reset: Option<Arc<AtomicBool>>,
    pub waker: Option<Arc<dyn Fn() + Send + Sync>>,
    pub init_rx: Option<Receiver<(AudioDeviceList, Vec<CalibrationFile>)>>,
    pub content_rev: u64,

    // Two-zone measurements & EQ optimization
    pub listening_measurement: Option<MeasurementResult>,
    pub room_measurement: Option<MeasurementResult>,
    pub active_eq_source: ActiveEqSource,
    pub measurement: Option<MeasurementResult>,
    pub smoothing: SmoothingMode,
    pub target_curve: TargetCurve,
    pub freq_preset: FreqRangePreset,
    pub profile: DeviceProfile,
    pub solution: Option<EqSolution>,
    cached_review_smoothed: Option<FrequencyResponse>,
    cached_history_smoothed: Option<FrequencyResponse>,

    // Chart hover state
    pub fr_hover: Option<usize>,
    pub eq_hover: Option<usize>,
    pub history_fr_hover: Option<usize>,
    pub history_eq_hover: Option<usize>,

    // Measurement History state
    pub current_measurement_id: Option<String>,
    pub history_store: MeasurementHistoryStore,
    pub history_entries: Vec<MeasurementHistoryEntry>,
    pub selected_history_id: Option<String>,
    pub active_history_id: Option<String>,
    pub active_history_target: TargetCurve,
    pub history_target_curve: TargetCurve,
    pub history_solution: Option<EqSolution>,
    pub show_history_filters: bool,

    // EQ backend state (Equalizer APO on Windows, SoundSource on macOS)
    pub auto_gain_match: bool,
    pub apo: EqManager,
    pub apo_status: ApoStatus,
    pub notice: Option<Notice>,
}

pub(crate) const DURATIONS: [f64; 3] = [3.0, 5.0, 8.0];
pub(crate) const DURATION_LABELS: [&str; 3] = ["3s", "5s", "8s"];
pub(crate) const LEVELS: [f64; 3] = [-18.0, -12.0, -6.0];
pub(crate) const LEVEL_LABELS: [&str; 3] = ["-18 dB", "-12 dB", "-6 dB"];

impl AppState {
    pub fn new() -> Self {
        let devices = AudioDeviceList {
            inputs: vec![],
            outputs: vec![],
            recommended_input: None,
            recommended_output: None,
        };
        let calibrations = Vec::new();

        let apo = EqManager::default();
        let apo_status = apo.status();
        let history_store = MeasurementHistoryStore::default();

        let mut state = Self {
            step: WizardStep::Prepare,
            selected_scan_zone: ScanZone::Combined,
            current_scan_zone: ScanZone::ListeningPosition,
            pending_room_phase: false,
            show_settings: false,
            show_filter_details: false,
            confirmed_permanent: false,
            devices,
            selected_input: None,
            selected_output: None,
            input_select: SelectState::default(),
            output_select: SelectState::default(),
            calibrations,
            selected_cal_idx: None,
            cal_select: SelectState::default(),
            channel_mode: OutputChannelMode::Stereo,
            duration_idx: 1, // 5s default
            level_idx: 1,    // -12 dBFS default
            measure_phase: MeasurePhase::Idle,
            measure_rx: None,
            measure_cancel: None,
            trueplay_rx: None,
            trueplay_stop: None,
            level_check_running: false,
            level_check_has_result: false,
            level_check_rms: -60.0,
            level_check_peak: -60.0,
            level_check_reading: None,
            level_check_elapsed: 0.0,
            level_check_max: 60.0,
            level_check_restore_apo: false,
            level_check_rx: None,
            level_check_stop: None,
            live_meter_active: false,
            show_spl_iso_panel: false,
            live_spl: None,
            live_meter_rx: None,
            live_meter_stop: None,
            live_meter_reset: None,
            waker: None,
            init_rx: None,
            content_rev: 0,
            listening_measurement: None,
            room_measurement: None,
            active_eq_source: ActiveEqSource::Combined,
            measurement: None,
            smoothing: SmoothingMode::Var,
            target_curve: TargetCurve::HarmanRoom,
            freq_preset: FreqRangePreset::FullRange,
            profile: DeviceProfile::platform_default(),
            solution: None,
            cached_review_smoothed: None,
            cached_history_smoothed: None,
            fr_hover: None,
            eq_hover: None,
            history_fr_hover: None,
            history_eq_hover: None,
            current_measurement_id: None,
            history_store,
            history_entries: Vec::new(),
            selected_history_id: None,
            active_history_id: None,
            active_history_target: TargetCurve::HarmanRoom,
            history_target_curve: TargetCurve::HarmanRoom,
            history_solution: None,
            show_history_filters: false,
            auto_gain_match: true,
            apo,
            apo_status,
            notice: None,
        };
        state.sync_history_with_apo();
        state
    }

    pub fn bump_content_rev(&mut self) {
        self.content_rev = self.content_rev.wrapping_add(1);
    }

    pub fn review_smoothed_cached(&self) -> Option<&FrequencyResponse> {
        self.cached_review_smoothed.as_ref()
    }

    pub fn history_smoothed_cached(&self) -> Option<&FrequencyResponse> {
        self.cached_history_smoothed.as_ref()
    }

    pub fn refresh_review_smoothed_cache(&mut self) {
        self.cached_review_smoothed = self
            .measurement
            .as_ref()
            .map(|m| m.raw_response.smoothed(self.smoothing));
    }

    pub fn refresh_history_smoothed_cache(&mut self) {
        self.cached_history_smoothed = self
            .selected_history_entry()
            .map(|e| e.smoothed(self.smoothing));
    }

    pub fn start_background_init(&mut self) {
        if self.init_rx.is_some() || !self.devices.inputs.is_empty() {
            self.start_live_meter();
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.init_rx = Some(rx);
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let devices = list_audio_devices();
            let calibrations = CalibrationFile::discover_umik_files();
            let _ = tx.send((devices, calibrations));
            if let Some(ref w) = waker {
                w();
            }
        });
    }

    pub fn ensure_devices_loaded_sync(&mut self) {
        if !self.devices.inputs.is_empty() || !self.devices.outputs.is_empty() {
            return;
        }
        let devices = list_audio_devices();
        let calibrations = CalibrationFile::discover_umik_files();
        self.apply_discovered_hardware(devices, calibrations);
    }

    fn apply_discovered_hardware(
        &mut self,
        devices: AudioDeviceList,
        calibrations: Vec<CalibrationFile>,
    ) {
        self.devices = devices;
        if self.selected_input.is_none() {
            self.selected_input = self.devices.recommended_input.clone();
        }
        if self.selected_output.is_none() {
            self.selected_output = self.devices.recommended_output.clone();
        }
        self.calibrations = calibrations;
        if self.selected_cal_idx.is_none() && !self.calibrations.is_empty() {
            self.selected_cal_idx = Some(0);
        }
        self.bump_content_rev();
    }

    pub fn current_source_label(&self) -> &'static str {
        match self.active_eq_source {
            ActiveEqSource::ListeningPosition => "Hörposition",
            ActiveEqSource::RoomScan => "Raum-EQ",
            ActiveEqSource::Combined => "Kombi-Messung",
        }
    }

    /// Load measurement history from `recordings/` and match which measurement + target curve
    /// is currently active in Equalizer APO (`rune_room_eq.txt`).
    pub fn sync_history_with_apo(&mut self) {
        self.apo_status = self.apo.status();
        self.history_entries = self.history_store.load_all();

        let mut matched_id: Option<String> = None;
        let mut active_target = self.active_history_target;

        if self.apo_status.mode == ApoMode::RuneEq {
            if let Some(ref active) = self.apo_status.active_rune_eq {
                if let Some(tc) = active.target_curve {
                    active_target = tc;
                }
                if let Some(ref hid) = active.history_id {
                    if let Some(found) = self.history_entries.iter().find(|e| e.id == *hid) {
                        matched_id = Some(found.id.clone());
                    } else if let Some(ts_str) = hid.strip_prefix("room_eq_") {
                        if let Ok(ts) = ts_str.split('_').next().unwrap_or("").parse::<u64>() {
                            if let Some(found) =
                                self.history_entries.iter().find(|e| e.created_unix == ts)
                            {
                                matched_id = Some(found.id.clone());
                            }
                        }
                    }
                }
            }
        }

        self.active_history_id = matched_id;
        self.active_history_target = active_target;

        let still_exists = self
            .selected_history_id
            .as_deref()
            .map(|sid| self.history_entries.iter().any(|e| e.id == sid))
            .unwrap_or(false);
        if !still_exists {
            self.selected_history_id = self
                .active_history_id
                .clone()
                .or_else(|| self.history_entries.first().map(|e| e.id.clone()));
            self.history_target_curve = self.active_history_target;
        }
        self.recompute_history_solution();
        self.bump_content_rev();
    }

    pub fn recompute_history_solution(&mut self) {
        self.profile.max_freq_hz = self.freq_preset.max_hz();
        let entry = self.selected_history_entry().cloned();
        self.history_solution = entry.map(|e| {
            e.compute_solution(self.history_target_curve, self.smoothing, &self.profile)
        });
        self.refresh_history_smoothed_cache();
        self.bump_content_rev();
    }

    pub fn active_history_entry(&self) -> Option<&MeasurementHistoryEntry> {
        let id = self.active_history_id.as_deref()?;
        self.history_entries.iter().find(|e| e.id == id)
    }

    pub fn selected_history_entry(&self) -> Option<&MeasurementHistoryEntry> {
        let id = self.selected_history_id.as_deref()?;
        self.history_entries.iter().find(|e| e.id == id)
    }

    pub fn active_eq_summary_label(&self) -> String {
        match self.apo_status.mode {
            ApoMode::RuneEq => {
                if let Some(entry) = self.active_history_entry() {
                    entry.eq_display_name(self.active_history_target)
                } else if let Some(ref info) = self.apo_status.active_rune_eq {
                    info.name.clone()
                } else {
                    "Silent Room EQ".into()
                }
            }
            ApoMode::Bypass => "Bypass (EQ Aus)".into(),
            ApoMode::PeaceEq | ApoMode::Custom | ApoMode::NotInstalled => {
                self.apo_status.mode_label()
            }
        }
    }

    pub fn open_history(&mut self) {
        self.sync_history_with_apo();
        if let Some(ref aid) = self.active_history_id {
            self.selected_history_id = Some(aid.clone());
            self.history_target_curve = self.active_history_target;
            self.recompute_history_solution();
        }
        self.step = WizardStep::History;
        self.bump_content_rev();
    }

    pub fn select_and_try_measurement(&mut self, id: &str) {
        self.selected_history_id = Some(id.to_string());
        if self.active_history_id.as_deref() == Some(id) {
            self.history_target_curve = self.active_history_target;
        }
        self.recompute_history_solution();
        self.apply_selected_history_to_apo();
    }

    pub fn set_history_target_curve(&mut self, tc: TargetCurve) {
        self.history_target_curve = tc;
        self.recompute_history_solution();
        self.apply_selected_history_to_apo();
    }

    pub fn apply_selected_history_to_apo(&mut self) {
        let Some(entry) = self.selected_history_entry().cloned() else {
            return;
        };
        if self.history_solution.is_none() {
            self.recompute_history_solution();
        }
        let Some(sol) = self.history_solution.clone() else {
            return;
        };
        let target = self.history_target_curve;
        let display_name = entry.eq_display_name(target);

        if !self.apo_status.installed || !self.apo_status.writable {
            self.notice = Some(Notice::Info(format!(
                "Vorschau geladen: {display_name} ({} nicht schreibbar)",
                self.apo.backend_name()
            )));
            self.bump_content_rev();
            return;
        }
        match self.apo.apply_rune_eq_with_meta(
            &sol,
            &self.profile.name,
            target.label(),
            Some(&entry.id),
            Some(&display_name),
            Some(&entry.name),
        ) {
            Ok(msg) => {
                self.sync_history_with_apo();
                self.notice = Some(Notice::Success(msg));
            }
            Err(err) => {
                self.notice = Some(Notice::Error(err));
            }
        }
        self.bump_content_rev();
    }

    pub fn bypass_from_history(&mut self) {
        let preamp = if self.auto_gain_match {
            self.history_solution
                .as_ref()
                .map(|s| s.auto_gain.matched_bypass_preamp_db)
                .or_else(|| self.matched_bypass_preamp())
        } else {
            None
        };
        match self.apo.set_bypass(preamp) {
            Ok(msg) => {
                self.sync_history_with_apo();
                self.notice = Some(Notice::Info(msg));
            }
            Err(err) => {
                self.notice = Some(Notice::Error(err));
            }
        }
        self.bump_content_rev();
    }

    pub fn delete_history_entry(&mut self, id: &str) {
        let Some(entry) = self.history_entries.iter().find(|e| e.id == id).cloned() else {
            return;
        };
        let was_active = self.active_history_id.as_deref() == Some(id);
        match self.history_store.delete_entry(&entry) {
            Ok(()) => {
                if self.selected_history_id.as_deref() == Some(id) {
                    self.selected_history_id = None;
                }
                self.history_entries = self.history_store.load_all();
                if was_active {
                    self.active_history_id = None;
                }
                if self.selected_history_id.is_none() {
                    self.selected_history_id = self
                        .active_history_id
                        .clone()
                        .or_else(|| self.history_entries.first().map(|e| e.id.clone()));
                }
                self.recompute_history_solution();
                self.notice = Some(Notice::Info(format!(
                    "Messung aus Verlauf gelöscht: {}",
                    entry.name
                )));
            }
            Err(err) => {
                self.notice = Some(Notice::Error(err));
            }
        }
        self.bump_content_rev();
    }

    pub fn reset_spl_integrator(&mut self) {
        if let Some(ref flag) = self.live_meter_reset {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn restart_live_meter_if_idle(&mut self) {
        if matches!(self.measure_phase, MeasurePhase::Idle) && !self.level_check_running {
            self.stop_live_meter();
            self.start_live_meter();
        }
    }

    pub fn active_calibration(&self) -> Option<&CalibrationFile> {
        self.selected_cal_idx
            .and_then(|i| self.calibrations.get(i))
    }

    pub fn smoothed_response(&self) -> Option<FrequencyResponse> {
        self.measurement
            .as_ref()
            .map(|m| m.raw_response.smoothed(self.smoothing))
    }

    fn sync_active_measurement(&mut self) {
        let chosen = match self.active_eq_source {
            ActiveEqSource::ListeningPosition => self
                .listening_measurement
                .clone()
                .or_else(|| self.room_measurement.clone()),
            ActiveEqSource::RoomScan => self
                .room_measurement
                .clone()
                .or_else(|| self.listening_measurement.clone()),
            ActiveEqSource::Combined => match (&self.listening_measurement, &self.room_measurement) {
                (Some(l), Some(r)) => {
                    let blended = blend_listening_and_room(&l.raw_response, &r.raw_response);
                    Some(MeasurementResult {
                        raw_response: blended,
                        sample_rate: l.sample_rate,
                        latency_ms: l.latency_ms,
                        peak_snr_db: l.peak_snr_db.max(r.peak_snr_db),
                        calibration_used: l.calibration_used.clone(),
                        is_simulated: l.is_simulated && r.is_simulated,
                    })
                }
                (Some(l), None) => Some(l.clone()),
                (None, Some(r)) => Some(r.clone()),
                (None, None) => None,
            },
        };
        self.measurement = chosen;
        self.refresh_review_smoothed_cache();
        self.bump_content_rev();
    }

    pub fn run_simulated_measurement(&mut self) {
        let cal = self.active_calibration().cloned();
        let listen = simulate_room_measurement(cal.as_ref());
        // Slightly smoother bass average & subtle comb shift for simulated room scan
        let mut room = listen.clone();
        room.raw_response.label = "Simulierter Raum-Scan".into();
        for (i, &f) in room.raw_response.freqs.iter().enumerate() {
            let delta = if f > 400.0 {
                -0.8 * (f.ln() * 9.0).sin()
            } else {
                -0.4 * (f.ln() * 5.0).cos()
            };
            room.raw_response.spl_db[i] += delta;
        }
        self.listening_measurement = Some(listen);
        self.room_measurement = Some(room);
        self.active_eq_source = ActiveEqSource::Combined;
        self.sync_active_measurement();
        self.recompute_eq();
        self.step = WizardStep::Review;
        self.pending_room_phase = false;
        self.confirmed_permanent = false;
        self.live_spl = Some(LiveSplReading {
            rms_dbfs: -43.2,
            peak_dbfs: -36.8,
            dba_fast: 71.8,
            dbb_fast: 74.1,
            dbc_fast: 76.4,
            dba_slow: 71.2,
            dbb_slow: 73.6,
            dbc_slow: 75.9,
            laeq_short: 71.5,
            lbeq_short: 73.9,
            lceq_short: 76.1,
            laeq_long: 70.9,
            lbeq_long: 73.2,
            lceq_long: 75.5,
            lc_peak: 83.4,
            elapsed_sec: 142,
        });
        self.notice = Some(Notice::Info(format!(
            "Demo geladen (Hörposition + Raum-EQ kombiniert) — {} wurde nicht verändert.",
            self.apo.backend_name()
        )));
        self.bump_content_rev();
    }

    pub fn load_demo_level_check_scene(&mut self) {
        self.step = WizardStep::Prepare;
        self.selected_scan_zone = ScanZone::Combined;
        self.level_check_running = true;
        self.level_check_has_result = true;
        self.level_check_rms = -41.4;
        self.level_check_peak = -31.2;
        let reading = LiveSplReading {
            rms_dbfs: -41.4,
            peak_dbfs: -31.2,
            dba_fast: 73.8,
            dbb_fast: 76.2,
            dbc_fast: 78.6,
            dba_slow: 73.5,
            dbb_slow: 75.9,
            dbc_slow: 78.4,
            laeq_short: 73.6,
            lbeq_short: 76.0,
            lceq_short: 78.5,
            laeq_long: 73.5,
            lbeq_long: 75.9,
            lceq_long: 78.4,
            lc_peak: 86.2,
            elapsed_sec: 8,
        };
        self.level_check_reading = Some(reading);
        self.live_spl = Some(reading);
        self.level_check_elapsed = 8.4;
        self.level_check_max = 60.0;
        self.notice = None;
        self.bump_content_rev();
    }

    pub fn load_demo_measuring_scene(&mut self) {
        let cal = self.active_calibration().cloned();
        let meas = simulate_room_measurement(cal.as_ref());
        self.measurement = Some(meas);
        self.recompute_eq();
        self.step = WizardStep::Measuring;
        self.current_scan_zone = ScanZone::ListeningPosition;
        self.selected_scan_zone = ScanZone::Combined;
        self.pending_room_phase = false;
        self.measure_phase = MeasurePhase::TruePlayRunning {
            elapsed_sec: 11.4,
            max_sec: 15.0,
            frames_captured: 38,
            stability_pct: 92.0,
            rms_dbfs: -24.5,
        };
        self.notice = Some(Notice::Info(
            "Phase: Hörposition — Bewege das UMIK-1 langsam ca. ±25 cm um deinen Kopf.".into(),
        ));
        self.bump_content_rev();
    }

    pub fn ensure_flat_for_measurement(&mut self) -> Option<String> {
        if self.apo_status.installed
            && self.apo_status.writable
            && self.apo_status.mode != ApoMode::Bypass
        {
            if let Ok(msg) = self.apo.set_measurement_flat() {
                self.apo_status = self.apo.status();
                return Some(msg);
            }
        }
        None
    }

    pub fn start_live_meter(&mut self) {
        if self.live_meter_active
            || !matches!(self.measure_phase, MeasurePhase::Idle)
            || self.level_check_running
            || self.waker.is_none()
        {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let reset = Arc::new(AtomicBool::new(false));
        let cfg = LiveMeterConfig {
            input_device: self.selected_input.clone(),
            calibration: self.active_calibration().cloned(),
        };
        self.live_meter_active = true;
        self.live_meter_rx = Some(rx);
        self.live_meter_stop = Some(Arc::clone(&stop));
        self.live_meter_reset = Some(Arc::clone(&reset));

        let waker = self.waker.clone();
        let (raw_tx, raw_rx) = mpsc::channel();
        spawn_live_spl_meter(cfg, raw_tx, stop, reset);
        std::thread::spawn(move || {
            while let Ok(ev) = raw_rx.recv() {
                let done = matches!(ev, LiveMeterEvent::Failed(_));
                if tx.send(ev).is_err() {
                    break;
                }
                if let Some(ref w) = waker {
                    w();
                }
                if done {
                    break;
                }
            }
        });
    }

    pub fn stop_live_meter(&mut self) {
        if let Some(ref stop) = self.live_meter_stop {
            stop.store(true, Ordering::Relaxed);
        }
        self.live_meter_active = false;
        self.live_meter_rx = None;
        self.live_meter_stop = None;
        self.live_meter_reset = None;
    }

    #[allow(dead_code)]
    pub fn toggle_live_meter(&mut self) {
        if self.live_meter_active {
            self.stop_live_meter();
        } else {
            self.start_live_meter();
        }
    }

    pub fn start_level_check(&mut self) {
        self.stop_live_meter();
        if self.level_check_running || !matches!(self.measure_phase, MeasurePhase::Idle) {
            return;
        }
        self.level_check_restore_apo = self.apo_status.mode == ApoMode::RuneEq;
        let flat_notice = self.ensure_flat_for_measurement();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let max_sec = 60.0_f64;
        let cfg = LevelCheckConfig {
            input_device: self.selected_input.clone(),
            output_device: self.selected_output.clone(),
            max_duration_sec: max_sec,
            level_dbfs: LEVELS[self.level_idx],
            channel_mode: self.channel_mode,
            calibration: self.active_calibration().cloned(),
        };
        self.level_check_running = true;
        self.level_check_has_result = true;
        self.level_check_rms = -60.0;
        self.level_check_peak = -60.0;
        self.level_check_reading = None;
        self.level_check_elapsed = 0.0;
        self.level_check_max = max_sec as f32;
        self.level_check_rx = Some(rx);
        self.level_check_stop = Some(Arc::clone(&stop));
        if let Some(msg) = flat_notice {
            self.notice = Some(Notice::Info(msg));
        }
        self.bump_content_rev();

        let waker = self.waker.clone();
        let (raw_tx, raw_rx) = mpsc::channel();
        spawn_level_check(cfg, raw_tx, stop);
        std::thread::spawn(move || {
            while let Ok(ev) = raw_rx.recv() {
                let done = matches!(ev, LevelCheckEvent::Finished | LevelCheckEvent::Failed(_));
                if tx.send(ev).is_err() {
                    break;
                }
                if let Some(ref w) = waker {
                    w();
                }
                if done {
                    break;
                }
            }
        });
    }

    pub fn stop_level_check(&mut self) {
        self.stop_level_check_internal(true, true);
    }

    fn stop_level_check_internal(&mut self, restore_apo: bool, restart_live_meter: bool) {
        if let Some(ref stop) = self.level_check_stop {
            stop.store(true, Ordering::Release);
        }
        self.level_check_running = false;
        self.level_check_has_result = false;
        self.level_check_rx = None;
        self.level_check_stop = None;
        if restore_apo && self.level_check_restore_apo {
            self.level_check_restore_apo = false;
            let _ = self.apo.reactivate_rune_eq();
            self.sync_history_with_apo();
        }
        self.bump_content_rev();
        if restart_live_meter {
            self.start_live_meter();
        }
    }

    pub fn reset_all(&mut self) {
        self.stop_live_meter();
        self.stop_level_check();
        if let Some(ref cancel) = self.measure_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(ref stop) = self.trueplay_stop {
            stop.store(true, Ordering::Relaxed);
        }
        self.measure_phase = MeasurePhase::Idle;
        self.measure_rx = None;
        self.measure_cancel = None;
        self.trueplay_rx = None;
        self.trueplay_stop = None;
        self.pending_room_phase = false;

        if self.apo_status.installed && self.apo_status.writable {
            let _ = self.apo.restore_previous();
            self.sync_history_with_apo();
        }

        self.listening_measurement = None;
        self.room_measurement = None;
        self.measurement = None;
        self.solution = None;
        self.active_eq_source = ActiveEqSource::Combined;
        self.selected_scan_zone = ScanZone::Combined;
        self.profile = DeviceProfile::platform_default();
        self.freq_preset = FreqRangePreset::FullRange;
        self.target_curve = TargetCurve::HarmanRoom;
        self.smoothing = SmoothingMode::Var;
        self.auto_gain_match = true;
        self.show_filter_details = false;
        self.confirmed_permanent = false;
        self.level_check_has_result = false;
        self.level_check_rms = -60.0;
        self.level_check_peak = -60.0;
        self.level_check_reading = None;
        self.level_check_elapsed = 0.0;
        self.current_measurement_id = None;
        self.step = WizardStep::Prepare;
        self.notice = Some(Notice::Info(format!(
            "Alles zurückgesetzt — ursprüngliche {}-Einstellung wiederhergestellt.",
            self.apo.backend_name()
        )));
        self.bump_content_rev();
        self.start_live_meter();
    }

    pub fn start_selected_measurement(&mut self) {
        self.stop_level_check_internal(false, false);
        self.stop_live_meter();
        self.pending_room_phase = false;
        match self.selected_scan_zone {
            ScanZone::ListeningPosition => {
                self.current_scan_zone = ScanZone::ListeningPosition;
                self.start_trueplay_scan(15.0);
            }
            ScanZone::RoomScan => {
                self.current_scan_zone = ScanZone::RoomScan;
                self.start_trueplay_scan(20.0);
            }
            ScanZone::Combined => {
                self.current_scan_zone = ScanZone::ListeningPosition;
                self.start_trueplay_scan(15.0);
            }
        }
    }

    pub fn start_additional_zone(&mut self, zone: ScanZone) {
        self.stop_level_check_internal(false, false);
        self.stop_live_meter();
        self.pending_room_phase = false;
        self.current_scan_zone = zone;
        let max_sec = if zone == ScanZone::ListeningPosition {
            15.0
        } else {
            20.0
        };
        self.start_trueplay_scan(max_sec);
    }

    pub fn start_real_measurement(&mut self) {
        self.stop_level_check_internal(false, false);
        self.stop_live_meter();
        if !matches!(self.measure_phase, MeasurePhase::Idle) {
            return;
        }
        self.pending_room_phase = false;
        self.current_scan_zone = ScanZone::ListeningPosition;
        let flat_notice = self.ensure_flat_for_measurement();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cfg = SweepConfig {
            input_device: self.selected_input.clone(),
            output_device: self.selected_output.clone(),
            duration_sec: DURATIONS[self.duration_idx],
            level_dbfs: LEVELS[self.level_idx],
            channel_mode: self.channel_mode,
            calibration: self.active_calibration().cloned(),
            label: format!("Hörposition Sweep ({})", self.channel_mode.label()),
        };

        self.step = WizardStep::Measuring;
        self.measure_phase = MeasurePhase::Running {
            fraction: 0.01,
            rms_dbfs: -90.0,
            stage: "Audio-Streams werden geöffnet…".into(),
        };
        self.measure_rx = Some(rx);
        self.measure_cancel = Some(Arc::clone(&cancel));
        self.notice = flat_notice.map(Notice::Info);
        self.bump_content_rev();

        let waker = self.waker.clone();
        let (raw_tx, raw_rx) = mpsc::channel();
        spawn_sweep_measurement(cfg, raw_tx, cancel);

        std::thread::spawn(move || {
            while let Ok(ev) = raw_rx.recv() {
                let done = matches!(ev, MeasureEvent::Completed(_) | MeasureEvent::Failed(_));
                if tx.send(ev).is_err() {
                    break;
                }
                if let Some(ref w) = waker {
                    w();
                }
                if done {
                    break;
                }
            }
        });
    }

    pub fn cancel_active_measurement(&mut self) {
        if let Some(ref cancel) = self.measure_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(ref stop) = self.trueplay_stop {
            stop.store(true, Ordering::Release);
        }
        self.measure_phase = MeasurePhase::Idle;
        self.measure_rx = None;
        self.measure_cancel = None;
        self.trueplay_rx = None;
        self.trueplay_stop = None;
        self.pending_room_phase = false;
        self.step = WizardStep::Prepare;
        self.notice = Some(Notice::Info("Messung abgebrochen.".into()));
        self.bump_content_rev();
        self.start_live_meter();
    }

    pub fn start_trueplay_scan(&mut self, max_sec: f64) {
        if !matches!(self.measure_phase, MeasurePhase::Idle) {
            return;
        }
        let flat_notice = self.ensure_flat_for_measurement();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cfg = TruePlayConfig {
            input_device: self.selected_input.clone(),
            output_device: self.selected_output.clone(),
            max_duration_sec: max_sec,
            level_dbfs: LEVELS[self.level_idx],
            channel_mode: self.channel_mode,
            calibration: self.active_calibration().cloned(),
        };

        let zone_guide = match self.current_scan_zone {
            ScanZone::ListeningPosition => {
                "Phase: Hörposition — Bewege das UMIK-1 langsam ca. ±25 cm um deinen Kopf."
            }
            ScanZone::RoomScan | ScanZone::Combined => {
                "Phase: Raum-EQ — Bewege das UMIK-1 langsam durch den gesamten Sitz- und Raumbereich."
            }
        };

        self.step = WizardStep::Measuring;
        self.measure_phase = MeasurePhase::TruePlayRunning {
            elapsed_sec: 0.0,
            max_sec: max_sec as f32,
            frames_captured: 0,
            stability_pct: 0.0,
            rms_dbfs: -90.0,
        };
        self.trueplay_rx = Some(rx);
        self.trueplay_stop = Some(Arc::clone(&stop));
        self.notice = Some(Notice::Info(match flat_notice {
            Some(msg) => format!("{msg} {zone_guide}"),
            None => zone_guide.into(),
        }));
        self.bump_content_rev();

        let waker = self.waker.clone();
        let (raw_tx, raw_rx) = mpsc::channel();
        spawn_trueplay_scan(cfg, raw_tx, stop);

        std::thread::spawn(move || {
            while let Ok(ev) = raw_rx.recv() {
                let done = matches!(
                    ev,
                    TruePlayEvent::Completed { .. } | TruePlayEvent::Failed(_)
                );
                if tx.send(ev).is_err() {
                    break;
                }
                if let Some(ref w) = waker {
                    w();
                }
                if done {
                    break;
                }
            }
        });
    }

    pub fn stop_trueplay_scan(&mut self) {
        if let Some(ref stop) = self.trueplay_stop {
            stop.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn finish_and_go_review(&mut self, msg: String) {
        self.sync_active_measurement();
        self.recompute_eq();
        let mode_tag = match self.active_eq_source {
            ActiveEqSource::Combined => "combined",
            ActiveEqSource::ListeningPosition => "listening",
            ActiveEqSource::RoomScan => "room",
        };
        self.save_last_measurement_csv(mode_tag);
        self.pending_room_phase = false;
        self.confirmed_permanent = false;
        self.step = WizardStep::Review;
        if self.apo_status.installed && self.apo_status.writable {
            self.apply_to_apo();
            self.notice = Some(Notice::Success(msg));
        } else {
            self.notice = Some(Notice::Success(msg));
        }
        self.bump_content_rev();
        self.start_live_meter();
    }

    pub fn poll_measurement(&mut self) -> bool {
        let mut changed = false;
        let mut content_changed = false;

        // Poll async startup hardware discovery
        let discovered = if let Some(ref rx) = self.init_rx {
            match rx.try_recv() {
                Ok(pair) => Some(pair),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.init_rx = None;
                    None
                }
                Err(mpsc::TryRecvError::Empty) => None,
            }
        } else {
            None
        };
        if let Some((devices, calibrations)) = discovered {
            self.init_rx = None;
            self.apply_discovered_hardware(devices, calibrations);
            changed = true;
            content_changed = true;
            self.start_live_meter();
        }

        let mut finished = false;
        let mut completed_meas = None;
        let mut failed_msg = None;

        if let Some(ref rx) = self.measure_rx {
            while let Ok(ev) = rx.try_recv() {
                changed = true;
                content_changed = true;
                match ev {
                    MeasureEvent::Progress {
                        fraction,
                        input_rms_dbfs,
                        stage,
                    } => {
                        self.measure_phase = MeasurePhase::Running {
                            fraction,
                            rms_dbfs: input_rms_dbfs,
                            stage,
                        };
                    }
                    MeasureEvent::Completed(res) => {
                        completed_meas = Some(res);
                        finished = true;
                    }
                    MeasureEvent::Failed(err) => {
                        failed_msg = Some(err);
                        finished = true;
                    }
                }
            }
        }

        if finished {
            self.measure_phase = MeasurePhase::Idle;
            self.measure_rx = None;
            self.measure_cancel = None;
        }
        if let Some(res) = completed_meas {
            let snr = res.peak_snr_db;
            self.listening_measurement = Some(res);
            self.active_eq_source = if self.room_measurement.is_some() {
                ActiveEqSource::Combined
            } else {
                ActiveEqSource::ListeningPosition
            };
            self.sync_active_measurement();
            self.recompute_eq();
            self.save_last_measurement_csv("sweep");
            self.confirmed_permanent = false;
            self.step = WizardStep::Review;
            if self.apo_status.installed && self.apo_status.writable {
                self.apply_to_apo();
                self.notice = Some(Notice::Success(format!(
                    "Sweep abgeschlossen (SNR {:.1} dB) — neuer EQ wurde direkt zum Probehören aktiviert!",
                    snr
                )));
            } else {
                self.notice = Some(Notice::Success(format!(
                    "Sweep abgeschlossen (SNR {:.1} dB) — EQ wurde berechnet!",
                    snr
                )));
            }
            self.start_live_meter();
        } else if let Some(err) = failed_msg {
            self.step = WizardStep::Prepare;
            self.notice = Some(Notice::Error(err));
            self.start_live_meter();
        }

        // Poll TruePlay continuous scan events
        let mut tp_finished = false;
        let mut tp_completed: Option<(MeasurementResult, usize)> = None;
        let mut tp_failed: Option<String> = None;
        let mut tp_live_frame: Option<(f32, f32, usize, f32, f32, FrequencyResponse)> = None;

        if let Some(ref rx) = self.trueplay_rx {
            while let Ok(ev) = rx.try_recv() {
                changed = true;
                content_changed = true;
                match ev {
                    TruePlayEvent::Frame {
                        elapsed_sec,
                        max_sec,
                        frames_captured,
                        stability_pct,
                        rms_dbfs,
                        live_response,
                    } => {
                        tp_live_frame = Some((
                            elapsed_sec,
                            max_sec,
                            frames_captured,
                            stability_pct,
                            rms_dbfs,
                            live_response,
                        ));
                    }
                    TruePlayEvent::Completed {
                        result,
                        frames_captured,
                    } => {
                        tp_completed = Some((result, frames_captured));
                        tp_finished = true;
                    }
                    TruePlayEvent::Failed(err) => {
                        tp_failed = Some(err);
                        tp_finished = true;
                    }
                }
            }
        }

        if let Some((elapsed_sec, max_sec, frames_captured, stability_pct, rms_dbfs, live_resp)) =
            tp_live_frame
        {
            self.measure_phase = MeasurePhase::TruePlayRunning {
                elapsed_sec,
                max_sec,
                frames_captured,
                stability_pct,
                rms_dbfs,
            };
            self.measurement = Some(MeasurementResult {
                raw_response: live_resp,
                sample_rate: self.measurement.as_ref().map_or(48_000, |m| m.sample_rate),
                latency_ms: 0.0,
                peak_snr_db: 40.0,
                calibration_used: self.active_calibration().map(|c| c.display_name.clone()),
                is_simulated: false,
            });
            // Keep live chart calm during motion; full 20-band EQ runs cleanly on completion
            self.solution = None;
            self.refresh_review_smoothed_cache();
        }

        if tp_finished {
            self.measure_phase = MeasurePhase::Idle;
            self.trueplay_rx = None;
            self.trueplay_stop = None;
        }
        if let Some((res, frames)) = tp_completed {
            match self.current_scan_zone {
                ScanZone::ListeningPosition => {
                    self.listening_measurement = Some(res);
                    self.measurement = self.listening_measurement.clone();
                    self.refresh_review_smoothed_cache();

                    if self.selected_scan_zone == ScanZone::Combined && self.room_measurement.is_none() {
                        self.pending_room_phase = true;
                        self.active_eq_source = ActiveEqSource::ListeningPosition;
                        self.recompute_eq();
                        self.notice = Some(Notice::Success(format!(
                            "Hörposition erfasst ({frames} Frames)! Bewege das UMIK-1 gleich durch den Raum für Phase 2."
                        )));
                    } else {
                        self.active_eq_source = if self.room_measurement.is_some() {
                            ActiveEqSource::Combined
                        } else {
                            ActiveEqSource::ListeningPosition
                        };
                        self.finish_and_go_review(format!(
                            "Hörposition abgeschlossen ({frames} Frames) — neuer EQ wurde direkt aktiviert!"
                        ));
                    }
                }
                ScanZone::RoomScan | ScanZone::Combined => {
                    self.room_measurement = Some(res);
                    self.measurement = self.room_measurement.clone();
                    self.refresh_review_smoothed_cache();

                    self.active_eq_source = if self.listening_measurement.is_some() {
                        ActiveEqSource::Combined
                    } else {
                        ActiveEqSource::RoomScan
                    };
                    self.finish_and_go_review(format!(
                        "Raum-EQ abgeschlossen ({frames} Frames) — neuer EQ wurde direkt zum Probehören aktiviert!"
                    ));
                }
            }
        } else if let Some(err) = tp_failed {
            self.step = WizardStep::Prepare;
            self.notice = Some(Notice::Error(err));
            self.start_live_meter();
        }

        // Poll pre-measurement level check events
        let mut lc_finished = false;
        let mut lc_failed: Option<String> = None;
        if let Some(ref rx) = self.level_check_rx {
            while let Ok(ev) = rx.try_recv() {
                changed = true;
                content_changed = true;
                match ev {
                    LevelCheckEvent::Level {
                        reading,
                        elapsed_sec,
                        max_sec,
                    } => {
                        self.level_check_rms = reading.rms_dbfs;
                        self.level_check_peak = reading.peak_dbfs;
                        self.level_check_reading = Some(reading);
                        self.live_spl = Some(reading);
                        self.level_check_elapsed = elapsed_sec;
                        self.level_check_max = max_sec;
                        self.level_check_has_result = true;
                    }
                    LevelCheckEvent::Finished => {
                        lc_finished = true;
                    }
                    LevelCheckEvent::Failed(err) => {
                        lc_failed = Some(err);
                        lc_finished = true;
                    }
                }
            }
        }
        if lc_finished {
            self.level_check_running = false;
            self.level_check_rx = None;
            self.level_check_stop = None;
            if self.level_check_restore_apo {
                self.level_check_restore_apo = false;
                let _ = self.apo.reactivate_rune_eq();
                self.sync_history_with_apo();
            }
            self.start_live_meter();
        }
        if let Some(err) = lc_failed {
            content_changed = true;
            self.notice = Some(Notice::Error(err));
        }

        // Poll live RMS & dB(A/B/C) SPL meter events
        let mut lm_failed: Option<String> = None;
        if let Some(ref rx) = self.live_meter_rx {
            while let Ok(ev) = rx.try_recv() {
                changed = true;
                match ev {
                    LiveMeterEvent::Reading(reading) => {
                        self.live_spl = Some(reading);
                    }
                    LiveMeterEvent::Failed(err) => {
                        lm_failed = Some(err);
                    }
                }
            }
        }
        if let Some(err) = lm_failed {
            content_changed = true;
            self.stop_live_meter();
            self.notice = Some(Notice::Error(err));
        }

        if content_changed {
            self.bump_content_rev();
        }
        changed
    }

    pub fn save_last_measurement_csv(&mut self, mode_tag: &str) {
        let (Some(meas), Some(smoothed), Some(sol)) = (
            self.measurement.as_ref(),
            self.smoothed_response(),
            self.solution.as_ref(),
        ) else {
            return;
        };
        match self
            .history_store
            .save_measurement(meas, mode_tag, &smoothed, sol)
        {
            Ok(entry) => {
                self.current_measurement_id = Some(entry.id.clone());
                self.history_entries = self.history_store.load_all();
                self.selected_history_id = Some(entry.id);
                self.refresh_history_smoothed_cache();
                self.bump_content_rev();
            }
            Err(err) => {
                self.notice = Some(Notice::Error(format!(
                    "Messung konnte nicht im Verlauf gespeichert werden: {err}"
                )));
                self.bump_content_rev();
            }
        }
    }

    pub fn recompute_eq(&mut self) {
        self.profile.max_freq_hz = self.freq_preset.max_hz();
        let Some(meas) = &self.measurement else {
            self.solution = None;
            self.cached_review_smoothed = None;
            self.bump_content_rev();
            return;
        };
        let smoothed = meas.raw_response.smoothed(self.smoothing);
        let sol = optimize_eq(
            &smoothed,
            self.target_curve,
            &self.profile,
            meas.sample_rate as f64,
        );
        self.cached_review_smoothed = Some(smoothed);
        self.solution = Some(sol);
        self.bump_content_rev();
    }

    pub fn set_active_eq_source(&mut self, src: ActiveEqSource) {
        self.active_eq_source = src;
        self.sync_active_measurement();
        self.recompute_and_live_apply();
    }

    pub fn recompute_and_live_apply(&mut self) {
        self.recompute_eq();
        self.recompute_history_solution();
        if self.step == WizardStep::Review
            && self.apo_status.mode == ApoMode::RuneEq
            && self.apo_status.installed
            && self.apo_status.writable
        {
            self.apply_to_apo();
        } else if self.step == WizardStep::History
            && self.apo_status.mode == ApoMode::RuneEq
            && self.apo_status.installed
            && self.apo_status.writable
        {
            self.apply_selected_history_to_apo();
        }
    }

    pub fn toggle_filter(&mut self, index: usize) {
        let Some(meas) = &self.measurement else {
            return;
        };
        let smoothed = meas.raw_response.smoothed(self.smoothing);
        let sr = meas.sample_rate as f64;
        if let Some(ref mut sol) = self.solution {
            if let Some(f) = sol.filters.get_mut(index) {
                f.enabled = !f.enabled;
            }
            sol.eq_curve_db = evaluate_filter_bank(&sol.filters, &smoothed.freqs, sr);
            let max_boost = sol
                .eq_curve_db
                .iter()
                .copied()
                .fold(0.0_f64, |acc, v| acc.max(v));
            let raw_preamp_db = if max_boost > 0.05 {
                -(((max_boost + 0.5) * 10.0).ceil() / 10.0)
            } else {
                -0.5
            };
            sol.auto_gain = compute_auto_gain_match(&smoothed.freqs, &sol.eq_curve_db, raw_preamp_db);
            sol.preamp_db = sol.auto_gain.eq_preamp_db;
            sol.predicted_db = smoothed
                .spl_db
                .iter()
                .zip(sol.eq_curve_db.iter())
                .map(|(&m, &eq)| m + eq)
                .collect();

            let mut sq = 0.0;
            let mut cnt = 0usize;
            for ((&hz, &pred), &targ) in smoothed
                .freqs
                .iter()
                .zip(sol.predicted_db.iter())
                .zip(sol.target_curve_db.iter())
            {
                if hz >= sol.effective_min_freq_hz && hz <= self.profile.max_freq_hz {
                    let e = pred - targ;
                    sq += e * e;
                    cnt += 1;
                }
            }
            sol.after_rms_db = if cnt > 0 {
                (sq / cnt as f64).sqrt()
            } else {
                0.0
            };
        }
        if self.step == WizardStep::Review
            && self.apo_status.mode == ApoMode::RuneEq
            && self.apo_status.installed
            && self.apo_status.writable
        {
            self.apply_to_apo();
        }
        self.bump_content_rev();
    }

    pub fn matched_bypass_preamp(&self) -> Option<f64> {
        if self.auto_gain_match {
            self.solution
                .as_ref()
                .map(|sol| sol.auto_gain.matched_bypass_preamp_db)
        } else {
            None
        }
    }

    #[allow(dead_code)]
    pub fn toggle_ab(&mut self) {
        if self.apo_status.mode == ApoMode::RuneEq {
            self.bypass_apo();
        } else {
            self.apply_to_apo();
        }
    }

    pub fn toggle_auto_gain_match(&mut self) {
        self.auto_gain_match = !self.auto_gain_match;
        if self.apo_status.mode == ApoMode::Bypass
            && self.apo_status.installed
            && self.apo_status.writable
        {
            if self.step == WizardStep::History {
                self.bypass_from_history();
            } else {
                self.bypass_apo();
            }
        }
        self.bump_content_rev();
    }

    pub fn apply_to_apo(&mut self) {
        let Some(ref sol) = self.solution else {
            self.notice = Some(Notice::Error("Bitte zuerst messen oder Demo testen.".into()));
            self.bump_content_rev();
            return;
        };
        let source = self.current_source_label();
        let meas_id = self.current_measurement_id.as_deref();
        let name = format!("{source} · {}", self.target_curve.label());

        match self.apo.apply_rune_eq_with_meta(
            sol,
            &self.profile.name,
            self.target_curve.label(),
            meas_id,
            Some(&name),
            Some(source),
        ) {
            Ok(msg) => {
                self.sync_history_with_apo();
                self.notice = Some(Notice::Success(msg));
            }
            Err(err) => {
                self.notice = Some(Notice::Error(err));
            }
        }
        self.bump_content_rev();
    }

    pub fn confirm_permanent(&mut self) {
        if self.apo_status.mode != ApoMode::RuneEq {
            self.apply_to_apo();
        }
        if self.apo_status.mode == ApoMode::RuneEq {
            self.confirmed_permanent = true;
            self.notice = Some(Notice::Success(format!(
                "Equalizer dauerhaft in {} übernommen!",
                self.apo.backend_name()
            )));
        }
        self.bump_content_rev();
    }

    pub fn bypass_apo(&mut self) {
        let preamp = self.matched_bypass_preamp();
        match self.apo.set_bypass(preamp) {
            Ok(msg) => {
                self.sync_history_with_apo();
                self.notice = Some(Notice::Info(msg));
            }
            Err(err) => {
                self.notice = Some(Notice::Error(err));
            }
        }
        self.bump_content_rev();
    }

    pub fn restore_apo(&mut self) {
        match self.apo.restore_previous() {
            Ok(msg) => {
                self.sync_history_with_apo();
                self.confirmed_permanent = false;
                self.notice = Some(Notice::Info(msg));
            }
            Err(err) => {
                self.notice = Some(Notice::Error(err));
            }
        }
        self.bump_content_rev();
    }

    pub fn toggle_master_eq(&mut self) {
        if self.apo_status.mode == ApoMode::RuneEq {
            self.bypass_from_history();
        } else if let Some(id) = self
            .active_history_id
            .clone()
            .or_else(|| self.selected_history_id.clone())
            .or_else(|| self.history_entries.first().map(|e| e.id.clone()))
        {
            self.select_and_try_measurement(&id);
        } else if self.solution.is_some() {
            self.apply_to_apo();
        }
    }

    pub fn refresh_devices(&mut self) {
        self.devices = list_audio_devices();
        if self.selected_input.is_none() {
            self.selected_input = self.devices.recommended_input.clone();
        }
        if self.selected_output.is_none() {
            self.selected_output = self.devices.recommended_output.clone();
        }
        self.apo_status = self.apo.status();
        self.notice = Some(Notice::Info(format!(
            "Aktualisiert: {} Eingänge, {} Ausgänge erkannt.",
            self.devices.inputs.len(),
            self.devices.outputs.len()
        )));
        self.bump_content_rev();
    }
}
