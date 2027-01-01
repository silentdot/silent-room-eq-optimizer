use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::apo::parse_apo_filters;
use crate::dsp::{FrequencyResponse, MeasurementResult, SmoothingMode};
use crate::eq::{BiquadFilter, DeviceProfile, EqSolution, TargetCurve, optimize_eq};

pub const DEFAULT_RECORDINGS_DIR: &str = "recordings";

fn has_measurement_csv(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.path().is_file()
            && e.file_name()
                .to_str()
                .map(|n| n.starts_with("measurement_") && n.ends_with(".csv"))
                .unwrap_or(false)
    })
}

pub fn default_recordings_dir() -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let local = PathBuf::from(DEFAULT_RECORDINGS_DIR);
    candidates.push(local.clone());

    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent();
        for _ in 0..4 {
            let Some(parent) = dir else { break };
            let candidate = parent.join(DEFAULT_RECORDINGS_DIR);
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
            dir = parent.parent();
        }
    }

    #[cfg(target_os = "windows")]
    let app_data_dir = std::env::var("LOCALAPPDATA")
        .ok()
        .map(|d| PathBuf::from(d).join("SilentRoomEQ").join(DEFAULT_RECORDINGS_DIR));

    #[cfg(target_os = "macos")]
    let app_data_dir = std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join("Library/Application Support/SilentRoomEQ/recordings"));

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let app_data_dir: Option<PathBuf> = None;

    if let Some(ref d) = app_data_dir {
        if !candidates.contains(d) {
            candidates.push(d.clone());
        }
    }

    // 1. Prefer a candidate directory that already contains saved measurements.
    if let Some(found) = candidates.iter().find(|d| d.is_dir() && has_measurement_csv(d)) {
        return found.clone();
    }
    // 2. Otherwise prefer an existing recordings directory (e.g. repo root or install dir).
    if let Some(found) = candidates.iter().find(|d| d.is_dir()) {
        return found.clone();
    }
    // 3. Fall back to the persistent per-user app data directory (created on first save).
    app_data_dir.unwrap_or(local)
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ParsedApoMetadata {
    pub history_id: Option<String>,
    pub name: Option<String>,
    pub created_unix: Option<u64>,
    pub source_label: Option<String>,
    pub profile_name: Option<String>,
    pub target_curve: Option<String>,
    pub before_rms_db: Option<f64>,
    pub after_rms_db: Option<f64>,
    pub preamp_db: f64,
    pub filters: Vec<BiquadFilter>,
    pub fingerprint: String,
}

#[derive(Debug, Clone)]
pub struct MeasurementHistoryEntry {
    pub id: String,
    pub name: String,
    pub mode_tag: String,
    pub created_unix: u64,
    pub sample_rate: u32,
    pub calibration_used: Option<String>,
    pub raw_response: FrequencyResponse,
    pub file_path: PathBuf,
}

impl MeasurementHistoryEntry {
    pub fn formatted_timestamp(&self) -> String {
        if self.created_unix == 0 {
            return "Unbekanntes Datum".into();
        }
        format_unix_timestamp_de(self.created_unix)
    }

    pub fn smoothed(&self, smoothing: SmoothingMode) -> FrequencyResponse {
        self.raw_response.smoothed(smoothing)
    }

    pub fn compute_solution(
        &self,
        target: TargetCurve,
        smoothing: SmoothingMode,
        profile: &DeviceProfile,
    ) -> EqSolution {
        let smoothed = self.smoothed(smoothing);
        optimize_eq(&smoothed, target, profile, self.sample_rate as f64)
    }

    pub fn eq_display_name(&self, target: TargetCurve) -> String {
        format!("{} · {}", self.name, target.label())
    }
}

pub fn parse_target_curve_label(label: &str) -> Option<TargetCurve> {
    let lower = label.trim().to_ascii_lowercase();
    if lower.contains("harman") {
        Some(TargetCurve::HarmanRoom)
    } else if lower.contains("studio") {
        Some(TargetCurve::StudioHouse)
    } else if lower.contains("flat") {
        Some(TargetCurve::Flat)
    } else {
        None
    }
}

pub fn mode_tag_display_name(mode_tag: &str) -> &'static str {
    match mode_tag.trim().to_ascii_lowercase().as_str() {
        "combined" => "Kombi-Messung",
        "listening" => "Hörposition",
        "room" => "Raum-EQ",
        "sweep" => "5s Sweep",
        "trueplay" => "Raum-Scan",
        _ => "Messung",
    }
}

pub fn compute_eq_fingerprint(
    target_curve: &str,
    preamp_db: f64,
    filters: &[BiquadFilter],
) -> String {
    let mut s = format!("{}|{:.1}", target_curve.trim().to_ascii_lowercase(), preamp_db);
    for f in filters {
        s.push_str(&format!(
            "|{}:{}:{:.1}:{:.1}:{:.2}",
            if f.enabled { "1" } else { "0" },
            f.filter_type.apo_code(),
            f.freq_hz,
            f.gain_db,
            f.q
        ));
    }
    s
}

pub fn parse_apo_metadata(text: &str) -> ParsedApoMetadata {
    let mut history_id = None;
    let mut name = None;
    let mut created_unix = None;
    let mut source_label = None;
    let mut profile_name = None;
    let mut target_curve = None;
    let mut before_rms_db = None;
    let mut after_rms_db = None;
    let mut preamp_db = 0.0_f64;

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('#') {
            let rest = rest.trim();
            if let Some(val) = strip_prefix_ci(rest, "History ID:")
                .or_else(|| strip_prefix_ci(rest, "Measurement ID:"))
            {
                let v = val.trim();
                if !v.is_empty() {
                    history_id = Some(v.to_string());
                }
            } else if let Some(val) = strip_prefix_ci(rest, "Name:") {
                let v = val.trim();
                if !v.is_empty() {
                    name = Some(v.to_string());
                }
            } else if let Some(val) = strip_prefix_ci(rest, "Created At:") {
                created_unix = val.trim().parse::<u64>().ok();
            } else if let Some(val) = strip_prefix_ci(rest, "Source Mode:") {
                let v = val.trim();
                if !v.is_empty() {
                    source_label = Some(v.to_string());
                }
            } else if let Some(val) = strip_prefix_ci(rest, "Device Profile:") {
                let v = val.trim();
                if !v.is_empty() {
                    profile_name = Some(v.to_string());
                }
            } else if let Some(val) = strip_prefix_ci(rest, "Target Curve:") {
                let v = val.trim();
                if !v.is_empty() {
                    target_curve = Some(v.to_string());
                }
            } else if let Some(val) = strip_prefix_ci(rest, "RMS Error:") {
                if let Some((b, a)) = parse_rms_arrow(val) {
                    before_rms_db = Some(b);
                    after_rms_db = Some(a);
                }
            }
        } else if let Some(val) = strip_prefix_ci(trimmed, "Preamp:") {
            let token = val.split_whitespace().next().unwrap_or("");
            if let Ok(db) = token.parse::<f64>() {
                preamp_db = db;
            }
        }
    }

    let filters = parse_apo_filters(text);
    let target_for_fp = target_curve.as_deref().unwrap_or("unknown");
    let fingerprint = compute_eq_fingerprint(target_for_fp, preamp_db, &filters);

    ParsedApoMetadata {
        history_id,
        name,
        created_unix,
        source_label,
        profile_name,
        target_curve,
        before_rms_db,
        after_rms_db,
        preamp_db,
        filters,
        fingerprint,
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn parse_rms_arrow(val: &str) -> Option<(f64, f64)> {
    let mut parts = val.split("->");
    let left = parts.next()?.trim();
    let right = parts.next()?.trim();
    let b = left.split_whitespace().next()?.parse::<f64>().ok()?;
    let a = right.split_whitespace().next()?.parse::<f64>().ok()?;
    Some((b, a))
}

fn infer_from_filename(path: &Path) -> (u64, String) {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("measurement");
    let parts: Vec<&str> = stem.split('_').collect();
    let mut ts = 0u64;
    let mut mode = "measurement".to_string();
    for (i, part) in parts.iter().enumerate() {
        if part.len() >= 9 && part.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(parsed) = part.parse::<u64>() {
                ts = parsed;
                if let Some(next) = parts.get(i + 1) {
                    mode = (*next).to_string();
                }
                break;
            }
        }
    }
    if ts == 0 {
        ts = fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
    }
    (ts, mode)
}

pub struct MeasurementHistoryStore {
    pub dir: PathBuf,
}

impl Default for MeasurementHistoryStore {
    fn default() -> Self {
        Self {
            dir: default_recordings_dir(),
        }
    }
}

impl MeasurementHistoryStore {
    #[allow(dead_code)]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn load_all(&self) -> Vec<MeasurementHistoryEntry> {
        let Ok(read_dir) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };

        let mut raw_entries = Vec::new();
        let mut combined_timestamps = HashSet::new();

        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !fname.starts_with("measurement_") || !fname.ends_with(".csv") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                if let Some(parsed) = Self::parse_measurement_csv(&path, &text) {
                    if parsed.mode_tag == "combined" {
                        combined_timestamps.insert(parsed.created_unix);
                    }
                    raw_entries.push(parsed);
                }
            }
        }

        // Hide redundant companion `*_room.csv` files written in the same second as a `*_combined.csv`
        let mut entries: Vec<MeasurementHistoryEntry> = raw_entries
            .into_iter()
            .filter(|e| !(e.mode_tag == "room" && combined_timestamps.contains(&e.created_unix)))
            .collect();

        entries.sort_by(|a, b| {
            b.created_unix
                .cmp(&a.created_unix)
                .then_with(|| b.id.cmp(&a.id))
        });
        entries
    }

    fn parse_measurement_csv(path: &Path, text: &str) -> Option<MeasurementHistoryEntry> {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("measurement")
            .to_string();
        let (inferred_ts, inferred_mode) = infer_from_filename(path);

        let mut id: Option<String> = None;
        let mut name: Option<String> = None;
        let mut created_unix: Option<u64> = None;
        let mut mode_tag: Option<String> = None;
        let mut sample_rate: u32 = 48_000;
        let mut calibration_used: Option<String> = None;

        let mut freqs = Vec::new();
        let mut spl_db = Vec::new();

        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix('#') {
                let rest = rest.trim();
                if let Some(v) = strip_prefix_ci(rest, "Measurement ID:") {
                    let v = v.trim();
                    if !v.is_empty() {
                        id = Some(v.to_string());
                    }
                } else if let Some(v) = strip_prefix_ci(rest, "Name:") {
                    let v = v.trim();
                    if !v.is_empty() {
                        name = Some(v.to_string());
                    }
                } else if let Some(v) = strip_prefix_ci(rest, "Created At:") {
                    created_unix = v.trim().parse::<u64>().ok();
                } else if let Some(v) = strip_prefix_ci(rest, "Mode:") {
                    let v = v.trim();
                    if !v.is_empty() {
                        mode_tag = Some(v.to_string());
                    }
                } else if let Some(v) = strip_prefix_ci(rest, "Sample Rate:") {
                    if let Ok(sr) = v.trim().parse::<u32>() {
                        sample_rate = sr;
                    }
                } else if let Some(v) = strip_prefix_ci(rest, "Calibration:") {
                    let v = v.trim();
                    if !v.is_empty() {
                        calibration_used = Some(v.to_string());
                    }
                }
                continue;
            }
            if trimmed.starts_with("freq_hz") {
                continue;
            }
            let mut cols = trimmed.split(',');
            let Some(f_str) = cols.next() else {
                continue;
            };
            let Some(raw_str) = cols.next() else {
                continue;
            };
            if let (Ok(f), Ok(db)) = (f_str.trim().parse::<f64>(), raw_str.trim().parse::<f64>()) {
                if f.is_finite() && db.is_finite() && f >= 10.0 {
                    freqs.push(f);
                    spl_db.push(db);
                }
            }
        }

        if freqs.len() < 16 {
            return None;
        }

        let mode_tag = mode_tag.unwrap_or(inferred_mode);
        let name = name.unwrap_or_else(|| mode_tag_display_name(&mode_tag).to_string());
        let created_unix = created_unix.unwrap_or(inferred_ts);
        let id = id.unwrap_or(stem);

        Some(MeasurementHistoryEntry {
            id,
            name: name.clone(),
            mode_tag,
            created_unix,
            sample_rate,
            calibration_used,
            raw_response: FrequencyResponse {
                freqs,
                spl_db,
                label: name,
            },
            file_path: path.to_path_buf(),
        })
    }

    pub fn save_measurement(
        &self,
        meas: &MeasurementResult,
        mode_tag: &str,
        smoothed: &FrequencyResponse,
        sol: &EqSolution,
    ) -> Result<MeasurementHistoryEntry, String> {
        fs::create_dir_all(&self.dir)
            .map_err(|e| format!("Ordner {} konnte nicht erstellt werden: {e}", self.dir.display()))?;

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let (id, path) = self.allocate_unique_id_and_path(ts, mode_tag);
        let name = mode_tag_display_name(mode_tag).to_string();

        let mut out = String::new();
        out.push_str(&format!("# Measurement ID: {id}\n"));
        out.push_str(&format!("# Name: {name}\n"));
        out.push_str(&format!("# Created At: {ts}\n"));
        out.push_str(&format!("# Mode: {mode_tag}\n"));
        out.push_str(&format!("# Sample Rate: {}\n", meas.sample_rate));
        if let Some(ref cal) = meas.calibration_used {
            out.push_str(&format!("# Calibration: {cal}\n"));
        }
        out.push_str("freq_hz,raw_db,measured_db,target_db,predicted_db,eq_db\n");
        for i in 0..smoothed.freqs.len() {
            let f = smoothed.freqs[i];
            let raw = meas
                .raw_response
                .spl_db
                .get(i)
                .copied()
                .unwrap_or(smoothed.spl_db[i]);
            let m = smoothed.spl_db[i];
            let t = sol.target_curve_db.get(i).copied().unwrap_or(0.0);
            let p = sol.predicted_db.get(i).copied().unwrap_or(0.0);
            let e = sol.eq_curve_db.get(i).copied().unwrap_or(0.0);
            out.push_str(&format!("{f:.2},{raw:.3},{m:.3},{t:.3},{p:.3},{e:.3}\n"));
        }

        fs::write(&path, &out)
            .map_err(|e| format!("Messung konnte nicht gespeichert werden: {e}"))?;
        let _ = fs::write(self.dir.join("last_measurement.csv"), &out);

        Ok(MeasurementHistoryEntry {
            id,
            name: name.clone(),
            mode_tag: mode_tag.to_string(),
            created_unix: ts,
            sample_rate: meas.sample_rate,
            calibration_used: meas.calibration_used.clone(),
            raw_response: FrequencyResponse {
                freqs: smoothed.freqs.clone(),
                spl_db: meas.raw_response.spl_db.clone(),
                label: name,
            },
            file_path: path,
        })
    }

    pub fn delete_entry(&self, entry: &MeasurementHistoryEntry) -> Result<(), String> {
        if entry.file_path.is_file() {
            fs::remove_file(&entry.file_path)
                .map_err(|e| format!("Löschen fehlgeschlagen: {e}"))?;
        }
        Ok(())
    }

    fn allocate_unique_id_and_path(&self, ts: u64, mode_tag: &str) -> (String, PathBuf) {
        let base_id = format!("measurement_{ts}_{mode_tag}");
        let base_path = self.dir.join(format!("{base_id}.csv"));
        if !base_path.exists() {
            return (base_id, base_path);
        }
        for suffix in 2..1000 {
            let id = format!("measurement_{ts}_{mode_tag}_{suffix}");
            let path = self.dir.join(format!("{id}.csv"));
            if !path.exists() {
                return (id, path);
            }
        }
        (base_id, base_path)
    }
}

/// Pure-Rust civil date/time formatter (Howard Hinnant algorithm) returning `DD.MM.YYYY · HH:MM`.
pub fn format_unix_timestamp_de(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    format!("{d:02}.{m:02}.{year:04} · {hour:02}:{minute:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::simulate_room_measurement;

    #[test]
    fn saves_loads_computes_all_three_eq_profiles_and_deletes_measurement() {
        let dir = std::env::temp_dir().join("silent_room_eq_meas_history_test");
        let _ = fs::remove_dir_all(&dir);

        let store = MeasurementHistoryStore::new(&dir);
        let meas = simulate_room_measurement(None);
        let smoothed = meas.raw_response.smoothed(SmoothingMode::Var);
        let profile = DeviceProfile::equalizer_apo_default();
        let sol = optimize_eq(&smoothed, TargetCurve::HarmanRoom, &profile, 48_000.0);

        let saved = store
            .save_measurement(&meas, "combined", &smoothed, &sol)
            .unwrap();
        assert_eq!(saved.name, "Kombi-Messung");

        let loaded = store.load_all();
        assert_eq!(loaded.len(), 1);
        let entry = &loaded[0];
        assert_eq!(entry.id, saved.id);
        assert_eq!(entry.raw_response.freqs.len(), smoothed.freqs.len());

        // Switching across all 3 EQ target curves from the same saved measurement works
        let sol_harman = entry.compute_solution(TargetCurve::HarmanRoom, SmoothingMode::Var, &profile);
        let sol_studio = entry.compute_solution(TargetCurve::StudioHouse, SmoothingMode::Var, &profile);
        let sol_flat = entry.compute_solution(TargetCurve::Flat, SmoothingMode::Var, &profile);
        assert!(!sol_harman.filters.is_empty());
        assert!(!sol_studio.filters.is_empty());
        assert!(!sol_flat.filters.is_empty());
        assert_ne!(
            format!("{:.2}", sol_harman.preamp_db),
            format!("{:.2}", sol_flat.preamp_db)
        );

        store.delete_entry(entry).unwrap();
        assert!(store.load_all().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_legacy_recording_csv_without_metadata_headers() {
        let dir = std::env::temp_dir().join("silent_room_eq_legacy_csv_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut csv = String::from("freq_hz,raw_db,measured_db,target_db,predicted_db,eq_db\n");
        for i in 0..40 {
            let f = 20.0 * (1000.0_f64).powf(i as f64 / 39.0);
            csv.push_str(&format!("{f:.2},75.000,75.000,75.000,75.000,0.000\n"));
        }
        fs::write(dir.join("measurement_1798585655_combined.csv"), &csv).unwrap();
        // Companion room file at exact same timestamp should be hidden when combined exists
        fs::write(dir.join("measurement_1798585655_room.csv"), &csv).unwrap();

        let store = MeasurementHistoryStore::new(&dir);
        let loaded = store.load_all();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "measurement_1798585655_combined");
        assert_eq!(loaded[0].name, "Kombi-Messung");
        assert_eq!(loaded[0].created_unix, 1798585655);

        let _ = fs::remove_dir_all(&dir);
    }
}
