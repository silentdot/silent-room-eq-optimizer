#![cfg_attr(target_os = "macos", allow(dead_code))]

use std::fs;
use std::path::{Path, PathBuf};

use crate::eq::{BiquadFilter, EqSolution, FilterType, TargetCurve};
use crate::history::{ParsedApoMetadata, parse_apo_metadata, parse_target_curve_label};

pub const DEFAULT_APO_CONFIG_DIR: &str = r"C:\Program Files\EqualizerAPO\config";
pub const RUNE_EQ_FILENAME: &str = "rune_room_eq.txt";
pub const BACKUP_CONFIG_FILENAME: &str = "config.backup.before_rune.txt";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApoMode {
    RuneEq,
    PeaceEq,
    Bypass,
    Custom,
    NotInstalled,
}

impl ApoMode {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::RuneEq => "Rune Room EQ Active",
            Self::PeaceEq => "Peace EQ Active",
            Self::Bypass => "Bypassed (EQ Off)",
            Self::Custom => "Custom config.txt",
            Self::NotInstalled => "Equalizer APO Not Found",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActiveRuneEqInfo {
    pub history_id: Option<String>,
    pub name: String,
    pub target_curve: Option<TargetCurve>,
    pub preamp_db: f64,
    pub filter_count: usize,
    #[allow(dead_code)]
    pub fingerprint: String,
    #[allow(dead_code)]
    pub metadata: ParsedApoMetadata,
}

#[derive(Debug, Clone)]
pub struct ApoStatus {
    #[allow(dead_code)]
    pub config_dir: PathBuf,
    pub installed: bool,
    pub writable: bool,
    pub mode: ApoMode,
    pub has_backup: bool,
    pub has_peace: bool,
    pub peace_filter_count: usize,
    pub active_rune_eq: Option<ActiveRuneEqInfo>,
    #[allow(dead_code)]
    pub active_config_preview: String,
    pub backend_name: &'static str,
    pub short_name: &'static str,
    pub external_eq_name: Option<String>,
}

impl ApoStatus {
    pub fn mode_label(&self) -> String {
        match self.mode {
            ApoMode::RuneEq => "Rune Room EQ Active".to_string(),
            ApoMode::PeaceEq => match &self.external_eq_name {
                Some(name) => format!("{name} Active"),
                None => "Peace EQ Active".to_string(),
            },
            ApoMode::Bypass => "Bypassed (EQ Off)".to_string(),
            ApoMode::Custom => format!("Custom {} Config", self.short_name),
            ApoMode::NotInstalled => format!("{} Not Found", self.backend_name),
        }
    }
}

pub enum EqManager {
    #[cfg(target_os = "macos")]
    SoundSource(crate::soundsource::SoundSourceManager),
    #[cfg(not(target_os = "macos"))]
    EqualizerApo(ApoManager),
}

impl Default for EqManager {
    fn default() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::SoundSource(crate::soundsource::SoundSourceManager::default())
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::EqualizerApo(ApoManager::default())
        }
    }
}

impl EqManager {
    pub fn status(&self) -> ApoStatus {
        match self {
            #[cfg(target_os = "macos")]
            Self::SoundSource(m) => m.status(),
            #[cfg(not(target_os = "macos"))]
            Self::EqualizerApo(m) => m.status(),
        }
    }

    pub fn apply_rune_eq_with_meta(
        &self,
        solution: &EqSolution,
        profile_name: &str,
        target_name: &str,
        history_id: Option<&str>,
        name: Option<&str>,
        source_label: Option<&str>,
    ) -> Result<String, String> {
        match self {
            #[cfg(target_os = "macos")]
            Self::SoundSource(m) => m.apply_rune_eq_with_meta(
                solution,
                profile_name,
                target_name,
                history_id,
                name,
                source_label,
            ),
            #[cfg(not(target_os = "macos"))]
            Self::EqualizerApo(m) => m.apply_rune_eq_with_meta(
                solution,
                profile_name,
                target_name,
                history_id,
                name,
                source_label,
            ),
        }
    }

    pub fn set_measurement_flat(&self) -> Result<String, String> {
        match self {
            #[cfg(target_os = "macos")]
            Self::SoundSource(m) => m.set_measurement_flat(),
            #[cfg(not(target_os = "macos"))]
            Self::EqualizerApo(m) => m.set_measurement_flat(),
        }
    }

    pub fn reactivate_rune_eq(&self) -> Result<(), String> {
        match self {
            #[cfg(target_os = "macos")]
            Self::SoundSource(m) => m.reactivate_rune_eq(),
            #[cfg(not(target_os = "macos"))]
            Self::EqualizerApo(m) => m.reactivate_rune_eq(),
        }
    }

    pub fn set_bypass(&self, preamp_db: Option<f64>) -> Result<String, String> {
        match self {
            #[cfg(target_os = "macos")]
            Self::SoundSource(m) => m.set_bypass(preamp_db),
            #[cfg(not(target_os = "macos"))]
            Self::EqualizerApo(m) => m.set_bypass(preamp_db),
        }
    }

    pub fn restore_previous(&self) -> Result<String, String> {
        match self {
            #[cfg(target_os = "macos")]
            Self::SoundSource(m) => m.restore_previous(),
            #[cfg(not(target_os = "macos"))]
            Self::EqualizerApo(m) => m.restore_previous(),
        }
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::SoundSource(_) => "SoundSource",
            #[cfg(not(target_os = "macos"))]
            Self::EqualizerApo(_) => "Equalizer APO",
        }
    }

    #[allow(dead_code)]
    pub fn short_name(&self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::SoundSource(_) => "SoundSource",
            #[cfg(not(target_os = "macos"))]
            Self::EqualizerApo(_) => "APO",
        }
    }

    pub fn restore_label(&self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::SoundSource(_) => "Vorheriges SoundSource-EQ wiederherstellen",
            #[cfg(not(target_os = "macos"))]
            Self::EqualizerApo(_) => "Peace-EQ wiederherstellen",
        }
    }
}

pub struct ApoManager {
    pub config_dir: PathBuf,
}

impl Default for ApoManager {
    fn default() -> Self {
        Self {
            config_dir: PathBuf::from(DEFAULT_APO_CONFIG_DIR),
        }
    }
}

impl ApoManager {
    #[allow(dead_code)]
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
        }
    }

    pub fn config_txt_path(&self) -> PathBuf {
        self.config_dir.join("config.txt")
    }

    pub fn rune_eq_path(&self) -> PathBuf {
        self.config_dir.join(RUNE_EQ_FILENAME)
    }

    pub fn backup_path(&self) -> PathBuf {
        self.config_dir.join(BACKUP_CONFIG_FILENAME)
    }

    pub fn peace_path(&self) -> PathBuf {
        self.config_dir.join("peace.txt")
    }

    pub fn status(&self) -> ApoStatus {
        let installed = self.config_dir.is_dir();
        if !installed {
            return ApoStatus {
                config_dir: self.config_dir.clone(),
                installed: false,
                writable: false,
                mode: ApoMode::NotInstalled,
                has_backup: false,
                has_peace: false,
                peace_filter_count: 0,
                active_rune_eq: None,
                active_config_preview: String::new(),
                backend_name: "Equalizer APO",
                short_name: "APO",
                external_eq_name: None,
            };
        }

        let writable = self.check_writable();
        let active_config = fs::read_to_string(self.config_txt_path()).unwrap_or_default();
        let lower = active_config.to_ascii_lowercase();

        let mode = if lower.contains(&RUNE_EQ_FILENAME.to_ascii_lowercase()) {
            ApoMode::RuneEq
        } else if lower.contains("peace.txt") {
            ApoMode::PeaceEq
        } else if lower.contains("# bypassed")
            || active_config
                .lines()
                .all(|l| l.trim().is_empty() || l.trim().starts_with('#'))
        {
            ApoMode::Bypass
        } else {
            ApoMode::Custom
        };

        let has_peace = self.peace_path().is_file();
        let peace_filter_count = if has_peace {
            fs::read_to_string(self.peace_path())
                .map(|t| parse_apo_filters(&t).len())
                .unwrap_or(0)
        } else {
            0
        };

        let active_rune_eq = if mode == ApoMode::RuneEq {
            fs::read_to_string(self.rune_eq_path()).ok().map(|text| {
                let meta = parse_apo_metadata(&text);
                let name = meta.name.clone().unwrap_or_else(|| {
                    match (&meta.target_curve, &meta.source_label) {
                        (Some(tc), Some(src)) => format!("{tc} · {src}"),
                        (Some(tc), None) => tc.clone(),
                        _ => "Silent Room EQ".into(),
                    }
                });
                ActiveRuneEqInfo {
                    history_id: meta.history_id.clone(),
                    name,
                    target_curve: meta
                        .target_curve
                        .as_deref()
                        .and_then(parse_target_curve_label),
                    preamp_db: meta.preamp_db,
                    filter_count: meta.filters.len(),
                    fingerprint: meta.fingerprint.clone(),
                    metadata: meta,
                }
            })
        } else {
            None
        };

        ApoStatus {
            config_dir: self.config_dir.clone(),
            installed: true,
            writable,
            mode,
            has_backup: self.backup_path().is_file(),
            has_peace,
            peace_filter_count,
            active_rune_eq,
            active_config_preview: active_config.trim().to_string(),
            backend_name: "Equalizer APO",
            short_name: "APO",
            external_eq_name: if mode == ApoMode::PeaceEq {
                Some("Peace EQ".to_string())
            } else {
                None
            },
        }
    }

    fn check_writable(&self) -> bool {
        let probe = self.config_dir.join(".rune_write_probe.tmp");
        if fs::write(&probe, b"ok").is_ok() {
            let _ = fs::remove_file(&probe);
            true
        } else {
            false
        }
    }

    fn ensure_backup(&self) -> Result<(), String> {
        let backup = self.backup_path();
        if !backup.exists() && self.config_txt_path().is_file() {
            fs::copy(self.config_txt_path(), &backup)
                .map_err(|e| format!("Failed to back up config.txt: {e}"))?;
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub fn format_apo_config(solution: &EqSolution, profile_name: &str, target_name: &str) -> String {
        Self::format_apo_config_with_meta(solution, profile_name, target_name, None, None, None)
    }

    pub fn format_apo_config_with_meta(
        solution: &EqSolution,
        profile_name: &str,
        target_name: &str,
        history_id: Option<&str>,
        name: Option<&str>,
        source_label: Option<&str>,
    ) -> String {
        let mut out = String::new();
        out.push_str("# Generated by Silent Room EQ Optimizer (Rune)\n");
        if let Some(hid) = history_id {
            out.push_str(&format!("# History ID:     {hid}\n"));
        }
        if let Some(n) = name {
            out.push_str(&format!("# Name:           {n}\n"));
        }
        if let Some(src) = source_label {
            out.push_str(&format!("# Source Mode:    {src}\n"));
        }
        out.push_str(&format!("# Device Profile: {profile_name}\n"));
        out.push_str(&format!("# Target Curve:   {target_name}\n"));
        out.push_str(&format!(
            "# RMS Error:      {:.2} dB -> {:.2} dB\n",
            solution.before_rms_db, solution.after_rms_db
        ));
        out.push_str("Device: all\n");
        out.push_str("Channel: all\n");
        out.push_str(&format!("Preamp: {:.1} dB\n", solution.preamp_db));

        for (i, f) in solution.filters.iter().enumerate() {
            let state = if f.enabled { "ON" } else { "OFF" };
            out.push_str(&format!(
                "Filter {}: {} {} Fc {:.1} Hz Gain {:.1} dB Q {:.2}\n",
                i + 1,
                state,
                f.filter_type.apo_code(),
                f.freq_hz,
                f.gain_db,
                f.q
            ));
        }
        out
    }

    /// Write `rune_room_eq.txt` and activate it in `config.txt` (Equalizer APO reloads automatically).
    #[allow(dead_code)]
    pub fn apply_rune_eq(
        &self,
        solution: &EqSolution,
        profile_name: &str,
        target_name: &str,
    ) -> Result<String, String> {
        self.apply_rune_eq_with_meta(solution, profile_name, target_name, None, None, None)
    }

    pub fn apply_rune_eq_with_meta(
        &self,
        solution: &EqSolution,
        profile_name: &str,
        target_name: &str,
        history_id: Option<&str>,
        name: Option<&str>,
        source_label: Option<&str>,
    ) -> Result<String, String> {
        let eq_text = Self::format_apo_config_with_meta(
            solution,
            profile_name,
            target_name,
            history_id,
            name,
            source_label,
        );
        self.apply_raw_rune_eq(&eq_text, solution.filters.len(), name.unwrap_or(target_name))
    }

    fn apply_raw_rune_eq(
        &self,
        eq_text: &str,
        filter_count: usize,
        label: &str,
    ) -> Result<String, String> {
        if !self.config_dir.is_dir() {
            return Err(format!(
                "Equalizer APO config folder not found: {}",
                self.config_dir.display()
            ));
        }
        self.ensure_backup()?;

        fs::write(self.rune_eq_path(), eq_text)
            .map_err(|e| format!("Failed to write {}: {e}", self.rune_eq_path().display()))?;

        let root_cfg = format!("Include: {RUNE_EQ_FILENAME}\n");
        fs::write(self.config_txt_path(), root_cfg)
            .map_err(|e| format!("Failed to update config.txt: {e}"))?;

        Ok(format!(
            "Aktiviert: {label} ({filter_count} Filter in Equalizer APO)"
        ))
    }

    /// Temporarily set Equalizer APO to a clean Flat (0 dB) configuration before a raw
    /// sweep or TruePlay scan so active EQ never corrupts the room measurement.
    pub fn set_measurement_flat(&self) -> Result<String, String> {
        if !self.config_dir.is_dir() {
            return Err("Equalizer APO config folder not found".into());
        }
        self.ensure_backup()?;
        fs::write(
            self.config_txt_path(),
            "# Bypassed (Temporary Flat 0 dB EQ for clean measurement) by Silent Room EQ Optimizer\nDevice: all\nChannel: all\nPreamp: 0.0 dB\n",
        )
        .map_err(|e| format!("Failed to write temporary flat config.txt: {e}"))?;
        Ok("Equalizer APO temporär auf Flat (0 dB) gesetzt für saubere Rohmessung…".into())
    }

    /// Re-enable an existing `rune_room_eq.txt` after a temporary Flat level-check.
    pub fn reactivate_rune_eq(&self) -> Result<(), String> {
        if !self.rune_eq_path().is_file() {
            return Ok(());
        }
        let root_cfg = format!("Include: {RUNE_EQ_FILENAME}\n");
        fs::write(self.config_txt_path(), root_cfg)
            .map_err(|e| format!("Failed to restore config.txt: {e}"))
    }

    /// Temporarily bypass all Equalizer APO filters for A/B listening or raw verification sweep.
    /// When `preamp_db` is `Some(db)` with `db < -0.05`, writes a loudness-matched preamp so
    /// bypass matches the perceived loudness of the EQ-enabled state.
    pub fn set_bypass(&self, preamp_db: Option<f64>) -> Result<String, String> {
        if !self.config_dir.is_dir() {
            return Err("Equalizer APO config folder not found".into());
        }
        self.ensure_backup()?;
        let (body, msg) = match preamp_db {
            Some(db) if db < -0.05 => {
                let text = format!(
                    "# Bypassed (Auto-Gain Loudness Matched) by Silent Room EQ Optimizer\nDevice: all\nChannel: all\nPreamp: {db:.1} dB\n"
                );
                let msg = format!("Bypassed (Auto-Gain matched at {db:.1} dB)");
                (text, msg)
            }
            _ => (
                "# Bypassed by Silent Room EQ Optimizer (for A/B test or raw measurement)\n"
                    .to_string(),
                "Equalizer APO bypassed (all filters off, 0.0 dB)".to_string(),
            ),
        };
        fs::write(self.config_txt_path(), body)
            .map_err(|e| format!("Failed to write bypass config.txt: {e}"))?;
        Ok(msg)
    }

    /// Restore previous `config.txt` from backup (e.g., `Include: peace.txt`).
    pub fn restore_previous(&self) -> Result<String, String> {
        if !self.config_dir.is_dir() {
            return Err("Equalizer APO config folder not found".into());
        }
        let backup = self.backup_path();
        if backup.is_file() {
            fs::copy(&backup, self.config_txt_path())
                .map_err(|e| format!("Failed to restore backup: {e}"))?;
            Ok("Restored original config.txt (Peace EQ)".into())
        } else if self.peace_path().is_file() {
            fs::write(self.config_txt_path(), "Include: peace.txt\n")
                .map_err(|e| format!("Failed to restore peace.txt include: {e}"))?;
            Ok("Restored Include: peace.txt".into())
        } else {
            Err("No backup or peace.txt found to restore".into())
        }
    }

    /// Load filters from an Equalizer APO file (e.g. peace.txt).
    #[allow(dead_code)]
    pub fn load_filters_from(&self, path: &Path) -> Result<Vec<BiquadFilter>, String> {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        Ok(parse_apo_filters(&text))
    }
}

pub fn parse_apo_filters(text: &str) -> Vec<BiquadFilter> {
    let mut filters = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !(trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case("filter")) {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        let enabled = tokens.iter().any(|&t| t.eq_ignore_ascii_case("ON"));
        let filter_type = if tokens.iter().any(|&t| t.eq_ignore_ascii_case("LSC")) {
            FilterType::LowShelf
        } else if tokens.iter().any(|&t| t.eq_ignore_ascii_case("HSC")) {
            FilterType::HighShelf
        } else {
            FilterType::Peaking
        };
        let mut fc = None;
        let mut gain = None;
        let mut q = None;

        for w in tokens.windows(2) {
            if w[0].eq_ignore_ascii_case("Fc") {
                fc = w[1].parse::<f64>().ok();
            } else if w[0].eq_ignore_ascii_case("Gain") {
                gain = w[1].parse::<f64>().ok();
            } else if w[0].eq_ignore_ascii_case("Q") {
                q = w[1].parse::<f64>().ok();
            }
        }
        if let (Some(freq_hz), Some(gain_db), Some(q_val)) = (fc, gain, q) {
            filters.push(BiquadFilter {
                enabled,
                filter_type,
                freq_hz,
                gain_db,
                q: q_val,
            });
        }
    }
    filters
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{simulate_room_measurement, SmoothingMode};
    use crate::eq::{optimize_eq, DeviceProfile, TargetCurve};

    #[test]
    fn formats_and_parses_equalizer_apo_roundtrip() {
        let meas = simulate_room_measurement(None);
        let smoothed = meas.raw_response.smoothed(SmoothingMode::Var);
        let profile = DeviceProfile::equalizer_apo_default();
        let sol = optimize_eq(&smoothed, TargetCurve::HarmanRoom, &profile, 48_000.0);

        let text = ApoManager::format_apo_config(&sol, &profile.name, "Harman Room");
        assert!(text.contains("Preamp:"));
        assert!(text.contains("Filter 1: ON PK Fc"));

        let parsed = parse_apo_filters(&text);
        assert_eq!(parsed.len(), sol.filters.len());
    }

    #[test]
    fn loudness_matched_bypass_is_detected_as_bypass_with_preamp() {
        let dir = std::env::temp_dir().join("silent_room_eq_bypass_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.txt"), "Include: peace.txt\n").unwrap();

        let mgr = ApoManager::new(&dir);
        let msg = mgr.set_bypass(Some(-4.8)).unwrap();
        assert!(msg.contains("-4.8 dB"));

        let cfg = fs::read_to_string(mgr.config_txt_path()).unwrap();
        assert!(cfg.contains("Preamp: -4.8 dB"));

        let status = mgr.status();
        assert_eq!(status.mode, ApoMode::Bypass);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_detects_active_rune_eq_identity_after_restart() {
        let dir = std::env::temp_dir().join("silent_room_eq_active_detect_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.txt"), "Include: peace.txt\n").unwrap();

        let meas = simulate_room_measurement(None);
        let smoothed = meas.raw_response.smoothed(SmoothingMode::Var);
        let profile = DeviceProfile::equalizer_apo_default();
        let sol = optimize_eq(&smoothed, TargetCurve::StudioHouse, &profile, 48_000.0);

        let mgr = ApoManager::new(&dir);
        mgr.apply_rune_eq_with_meta(
            &sol,
            &profile.name,
            "Studio House",
            Some("room_eq_1234567890"),
            Some("Studio House · Kombiniert"),
            Some("Kombiniert"),
        )
        .unwrap();

        // Simulate app restart with a fresh ApoManager instance
        let restarted = ApoManager::new(&dir);
        let status = restarted.status();
        assert_eq!(status.mode, ApoMode::RuneEq);
        let active = status.active_rune_eq.expect("active EQ info must be present");
        assert_eq!(active.history_id.as_deref(), Some("room_eq_1234567890"));
        assert_eq!(active.name, "Studio House · Kombiniert");
        assert_eq!(active.filter_count, sol.filters.len());

        let _ = fs::remove_dir_all(&dir);
    }
}
