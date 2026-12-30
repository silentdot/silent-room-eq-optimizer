use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct CalibrationFile {
    pub path: PathBuf,
    pub display_name: String,
    #[allow(dead_code)]
    pub serial_number: Option<String>,
    pub sens_factor_db: f64,
    pub is_90deg: bool,
    /// Sorted by frequency ascending: (freq_hz, correction_db)
    pub points: Vec<(f64, f64)>,
}

impl CalibrationFile {
    #[allow(dead_code)]
    pub fn load(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read calibration file {}: {e}", path.display()))?;
        Self::parse(&content, path)
    }

    pub fn parse(content: &str, path: &Path) -> Result<Self, String> {
        let mut sens_factor_db = 0.0;
        let mut serial_number = None;
        let mut is_90deg = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase().contains("90deg"))
            .unwrap_or(false);
        let mut points = Vec::new();

        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            if lower.contains("90-degree") || lower.contains("90 deg") || lower.contains("90deg") {
                is_90deg = true;
            }
            if lower.contains("sens factor") {
                if let Some(after_eq) = line.split('=').nth(1) {
                    let num_part: String = after_eq
                        .trim()
                        .chars()
                        .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '+' || *c == '.')
                        .collect();
                    if let Ok(val) = num_part.parse::<f64>() {
                        sens_factor_db = val;
                    }
                }
                if let Some(idx) = line.to_ascii_uppercase().find("SERNO:") {
                    let ser: String = line[idx + 6..]
                        .trim()
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                        .collect();
                    if !ser.is_empty() {
                        serial_number = Some(ser);
                    }
                }
                continue;
            }

            // Skip header/comment lines
            if line.starts_with('*') || line.starts_with('#') || line.starts_with('"') {
                continue;
            }

            let mut cols = line.split_whitespace();
            if let (Some(f_str), Some(db_str)) = (cols.next(), cols.next()) {
                if let (Ok(freq), Ok(db)) = (f_str.parse::<f64>(), db_str.parse::<f64>()) {
                    if freq > 0.0 && freq.is_finite() && db.is_finite() {
                        points.push((freq, db));
                    }
                }
            }
        }

        if points.len() < 5 {
            return Err(format!(
                "Calibration file {} has too few frequency points ({})",
                path.display(),
                points.len()
            ));
        }

        points.sort_by(|a, b| a.0.total_cmp(&b.0));

        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("calibration.txt");
        let orientation = if is_90deg { "90° Room" } else { "0° On-Axis" };
        let display_name = match &serial_number {
            Some(sn) => format!("UMIK-1 #{sn} ({orientation}) — {file_name}"),
            None => format!("{file_name} ({orientation})"),
        };

        Ok(Self {
            path: path.to_path_buf(),
            display_name,
            serial_number,
            sens_factor_db,
            is_90deg,
            points,
        })
    }

    /// Log-frequency linear interpolation of the microphone's own sensitivity deviation (dB).
    /// miniDSP UMIK-1 calibration files list the mic's response deviation relative to flat
    /// (e.g. `-3.6 dB` at 10 Hz means the mic rolls off by 3.6 dB), so `correction_db()`
    /// negates this value (`true_SPL = measured_dB - mic_response_db`).
    pub fn mic_response_db(&self, freq_hz: f64) -> f64 {
        if self.points.is_empty() {
            return 0.0;
        }
        if freq_hz <= self.points[0].0 {
            return self.points[0].1;
        }
        let last = self.points[self.points.len() - 1];
        if freq_hz >= last.0 {
            return last.1;
        }

        let idx = self.points.partition_point(|&(f, _)| f < freq_hz);
        if idx == 0 {
            return self.points[0].1;
        }
        let (f0, db0) = self.points[idx - 1];
        let (f1, db1) = self.points[idx];
        let lf0 = f0.ln();
        let lf1 = f1.ln();
        let lf = freq_hz.ln();
        let t = if (lf1 - lf0).abs() > 1e-12 {
            (lf - lf0) / (lf1 - lf0)
        } else {
            0.0
        };
        db0 + t * (db1 - db0)
    }

    /// Returns the correction to ADD to a raw measurement to obtain calibrated SPL.
    /// Since miniDSP cal files represent the microphone's own frequency response
    /// (e.g. -3.64 dB at 10 Hz, +1.5 dB around 10 kHz), we subtract the mic's
    /// deviation so that a roll-off is compensated upward.
    pub fn correction_db(&self, freq_hz: f64) -> f64 {
        -self.mic_response_db(freq_hz)
    }

    /// Auto-discover UMIK-1 calibration files in common user folders (Windows & macOS).
    pub fn discover_umik_files() -> Vec<Self> {
        let mut found = Vec::new();
        let mut search_dirs = Vec::new();

        for var in ["USERPROFILE", "HOME"] {
            if let Ok(profile) = std::env::var(var) {
                let base = PathBuf::from(profile);
                search_dirs.push(base.join("Downloads"));
                search_dirs.push(base.join("Documents"));
                search_dirs.push(base.join("Desktop"));
                search_dirs.push(base.join("REW"));
                #[cfg(target_os = "macos")]
                search_dirs.push(base.join("Library/Application Support/REW"));
            }
        }

        for dir in search_dirs {
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    let is_txt = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("txt"))
                        .unwrap_or(false);
                    if !is_txt {
                        continue;
                    }
                    if let Ok(meta) = entry.metadata() {
                        if meta.len() > 512_000 || meta.len() < 100 {
                            continue;
                        }
                    }
                    if let Ok(content) = fs::read_to_string(&path) {
                        let head: String = content.lines().take(5).collect::<Vec<_>>().join("\n");
                        let lower = head.to_ascii_lowercase();
                        if lower.contains("sens factor")
                            || lower.contains("umik")
                            || lower.contains("90-degree calibration")
                        {
                            if let Ok(cal) = Self::parse(&content, &path) {
                                found.push(cal);
                            }
                        }
                    }
                }
            }
        }

        // Prefer 90-degree calibration file first (standard for room measurements at listening position)
        found.sort_by(|a, b| b.is_90deg.cmp(&a.is_90deg).then_with(|| a.path.cmp(&b.path)));
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_umik_90deg_format_and_interpolates() {
        let sample = r#""Sens Factor =-1.771dB, SERNO: 7167223"
"Auto-generated 90-degree calibration file"
10.0	-3.6
20.0	-1.0
100.0	0.0
1000.0	0.5
10000.0	1.5
20000.0	-2.0
"#;
        let cal = CalibrationFile::parse(sample, Path::new("7167223_90deg.txt")).unwrap();
        assert_eq!(cal.serial_number.as_deref(), Some("7167223"));
        assert!((cal.sens_factor_db - (-1.771)).abs() < 1e-6);
        assert!(cal.is_90deg);
        // At 100 Hz mic response is 0.0 dB
        assert!(cal.correction_db(100.0).abs() < 1e-6);
        // At 10 Hz mic response is -3.6 dB, so correction adds +3.6 dB
        assert!((cal.correction_db(10.0) - 3.6).abs() < 1e-6);
        // Midpoint in log space between 100 and 1000 is ~316.23 Hz -> mic response 0.25 dB
        assert!((cal.mic_response_db(316.227766) - 0.25).abs() < 1e-3);
    }
}
