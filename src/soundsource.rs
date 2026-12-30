#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::fs;
use std::path::{Path, PathBuf};

use plist::{Dictionary, Value};

use crate::apo::{ActiveRuneEqInfo, ApoMode, ApoStatus};
use crate::eq::{BiquadFilter, EqSolution, FilterType};
use crate::history::{ParsedApoMetadata, compute_eq_fingerprint, parse_target_curve_label};

pub const SOUNDSOURCE_APP_PATH: &str = "/Applications/SoundSource.app";
pub const MODELS_FILENAME: &str = "Models.plist";
pub const PRESETS_FILENAME: &str = "Presets.plist";
pub const BACKUP_MODELS_FILENAME: &str = "Models.backup.before_rune.plist";
pub const BACKUP_PRESETS_FILENAME: &str = "Presets.backup.before_rune.plist";
pub const META_FILENAME: &str = "silent_room_eq_meta.txt";
pub const LAST_SETTINGS_FILENAME: &str = "silent_room_eq_last.plist";
pub const LIVE_CONFIG_FILENAME: &str = "silent_room_eq_live.txt";

pub const HEADPHONE_EQ_DESCRIPTOR: &str = "com.rogueamoeba.Headphone EQ";
pub const LIVE_AU_DESCRIPTOR: &str = "aufx.Slnt.sreq";
pub const LIVE_AU_BUNDLE_NAME: &str = "SilentRoomEQ.component";
pub const RUNE_PROFILE_UUID: &str = "511E47E0-500D-4E00-8000-511E47E00001";
pub const RUNE_EFFECT_UUID: &str = "511E47E0-500D-4E00-8000-511E47E00002";
pub const LIVE_AU_EFFECT_UUID: &str = "511E47E0-500D-4E00-8000-511E47E00003";

pub const RUNE_EQ_NAME_PREFIX: &str = "Silent Room EQ";
pub const RUNE_BYPASS_NAME: &str = "Silent Room EQ (Bypass)";
pub const RUNE_FLAT_NAME: &str = "Silent Room EQ (Flat)";

pub struct SoundSourceManager {
    pub data_dir: PathBuf,
    #[allow(dead_code)]
    pub manage_process: bool,
    pub prefer_live_au: bool,
}

impl Default for SoundSourceManager {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
            manage_process: cfg!(target_os = "macos"),
            prefer_live_au: cfg!(target_os = "macos"),
        }
    }
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join("Library/Application Support/SoundSource")
    } else {
        PathBuf::from("SoundSource")
    }
}

#[derive(Debug, Default)]
struct SidecarMeta {
    history_id: Option<String>,
    target_curve: Option<String>,
    name: Option<String>,
    source_label: Option<String>,
    preamp_db: Option<f64>,
    filter_count: Option<usize>,
}

impl SidecarMeta {
    fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut meta = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            if v.is_empty() {
                continue;
            }
            match k.trim() {
                "history_id" => meta.history_id = Some(v.to_string()),
                "target_curve" => meta.target_curve = Some(v.to_string()),
                "name" => meta.name = Some(v.to_string()),
                "source_label" => meta.source_label = Some(v.to_string()),
                "preamp_db" => meta.preamp_db = v.parse::<f64>().ok(),
                "filter_count" => meta.filter_count = v.parse::<usize>().ok(),
                _ => {}
            }
        }
        meta
    }

    fn format(&self) -> String {
        let mut out = String::new();
        if let Some(ref v) = self.history_id {
            out.push_str(&format!("history_id={v}\n"));
        }
        if let Some(ref v) = self.target_curve {
            out.push_str(&format!("target_curve={v}\n"));
        }
        if let Some(ref v) = self.name {
            out.push_str(&format!("name={v}\n"));
        }
        if let Some(ref v) = self.source_label {
            out.push_str(&format!("source_label={v}\n"));
        }
        if let Some(v) = self.preamp_db {
            out.push_str(&format!("preamp_db={v:.2}\n"));
        }
        if let Some(v) = self.filter_count {
            out.push_str(&format!("filter_count={v}\n"));
        }
        out
    }
}

impl SoundSourceManager {
    #[allow(dead_code)]
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            manage_process: false,
            prefer_live_au: false,
        }
    }

    #[allow(dead_code)]
    pub fn new_with_live_au(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            manage_process: false,
            prefer_live_au: true,
        }
    }

    pub fn models_path(&self) -> PathBuf {
        self.data_dir.join(MODELS_FILENAME)
    }

    pub fn presets_path(&self) -> PathBuf {
        self.data_dir.join(PRESETS_FILENAME)
    }

    pub fn backup_models_path(&self) -> PathBuf {
        self.data_dir.join(BACKUP_MODELS_FILENAME)
    }

    pub fn backup_presets_path(&self) -> PathBuf {
        self.data_dir.join(BACKUP_PRESETS_FILENAME)
    }

    pub fn meta_path(&self) -> PathBuf {
        self.data_dir.join(META_FILENAME)
    }

    pub fn last_settings_path(&self) -> PathBuf {
        self.data_dir.join(LAST_SETTINGS_FILENAME)
    }

    pub fn live_config_path(&self) -> PathBuf {
        self.data_dir.join(LIVE_CONFIG_FILENAME)
    }

    fn au_available(&self) -> bool {
        if !self.prefer_live_au {
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            if !self.manage_process {
                // Unit test mode with prefer_live_au = true
                return true;
            }
            ensure_live_au_component_installed()
        }
        #[cfg(not(target_os = "macos"))]
        {
            true
        }
    }

    fn is_live_au_attached_in_models(&self) -> bool {
        let Ok(root) = Value::from_file(self.models_path()) else {
            return false;
        };
        let Some(au_eff) = find_live_au_effect(&root) else {
            return false;
        };
        let au_enabled = au_eff
            .get("enabled")
            .and_then(Value::as_boolean)
            .unwrap_or(false);
        if !au_enabled {
            return false;
        }
        // Make sure Headphone EQ is not also enabled on top of the Live AU
        if let Some(hpeq) = find_headphone_eq_effect(&root) {
            if hpeq.get("enabled").and_then(Value::as_boolean).unwrap_or(false) {
                return false;
            }
        }
        true
    }

    fn is_installed(&self) -> bool {
        Path::new(SOUNDSOURCE_APP_PATH).exists() || self.models_path().is_file()
    }

    fn check_writable(&self) -> bool {
        let probe = self.data_dir.join(".rune_write_probe.tmp");
        if fs::write(&probe, b"ok").is_ok() {
            let _ = fs::remove_file(&probe);
            true
        } else {
            false
        }
    }

    fn ensure_backup(&self) -> Result<(), String> {
        let backup_models = self.backup_models_path();
        if !backup_models.exists() && self.models_path().is_file() {
            fs::copy(self.models_path(), &backup_models)
                .map_err(|e| format!("Failed to back up Models.plist: {e}"))?;
        }
        let backup_presets = self.backup_presets_path();
        if !backup_presets.exists() && self.presets_path().is_file() {
            fs::copy(self.presets_path(), &backup_presets)
                .map_err(|e| format!("Failed to back up Presets.plist: {e}"))?;
        }
        Ok(())
    }

    pub fn status(&self) -> ApoStatus {
        let installed = self.is_installed();
        if !installed {
            return ApoStatus {
                config_dir: self.data_dir.clone(),
                installed: false,
                writable: false,
                mode: ApoMode::NotInstalled,
                has_backup: false,
                has_peace: false,
                peace_filter_count: 0,
                active_rune_eq: None,
                active_config_preview: String::new(),
                backend_name: "SoundSource",
                short_name: "SoundSource",
                external_eq_name: None,
            };
        }

        let writable = self.check_writable();
        let has_backup = self.backup_models_path().is_file();

        let Ok(root) = Value::from_file(self.models_path()) else {
            return ApoStatus {
                config_dir: self.data_dir.clone(),
                installed: true,
                writable,
                mode: ApoMode::Bypass,
                has_backup,
                has_peace: false,
                peace_filter_count: 0,
                active_rune_eq: None,
                active_config_preview: String::new(),
                backend_name: "SoundSource",
                short_name: "SoundSource",
                external_eq_name: None,
            };
        };

        // Fast-path: Live SilentRoomEQ Audio Unit is attached & enabled in SoundSource!
        if let Some(au_eff) = find_live_au_effect(&root) {
            if au_eff.get("enabled").and_then(Value::as_boolean).unwrap_or(false) {
                let live = LiveAuConfig::load(&self.live_config_path());
                let (mode, active_rune_eq, preview) = if live.enabled && live.mode == "eq" {
                    let sidecar = SidecarMeta::load(&self.meta_path());
                    let display_name = sidecar
                        .name
                        .clone()
                        .unwrap_or_else(|| RUNE_EQ_NAME_PREFIX.to_string());
                    let target_curve_str = sidecar.target_curve.clone();
                    let target_curve = target_curve_str
                        .as_deref()
                        .and_then(parse_target_curve_label);
                    let target_for_fp = target_curve_str.as_deref().unwrap_or("unknown");
                    let fingerprint =
                        compute_eq_fingerprint(target_for_fp, live.preamp_db, &live.bands);
                    let filter_count = if live.bands.is_empty() {
                        sidecar.filter_count.unwrap_or(0)
                    } else {
                        live.bands.len()
                    };
                    let metadata = ParsedApoMetadata {
                        history_id: sidecar.history_id.clone(),
                        name: Some(display_name.clone()),
                        created_unix: None,
                        source_label: sidecar.source_label.clone(),
                        profile_name: Some("SoundSource (macOS Live AU)".into()),
                        target_curve: target_curve_str,
                        before_rms_db: None,
                        after_rms_db: None,
                        preamp_db: live.preamp_db,
                        filters: live.bands,
                        fingerprint: fingerprint.clone(),
                    };
                    let preview = format!(
                        "{display_name} · Live AU · Preamp {:.1} dB",
                        live.preamp_db
                    );
                    let info = ActiveRuneEqInfo {
                        history_id: sidecar.history_id,
                        name: display_name,
                        target_curve,
                        preamp_db: live.preamp_db,
                        filter_count,
                        fingerprint,
                        metadata,
                    };
                    (ApoMode::RuneEq, Some(info), preview)
                } else {
                    let preview = if live.preamp_db < -0.05 && live.enabled {
                        format!("Bypassed (Live AU · Auto-Gain {:.1} dB)", live.preamp_db)
                    } else {
                        "Bypassed (Live AU · 0.0 dB)".to_string()
                    };
                    (ApoMode::Bypass, None, preview)
                };

                return ApoStatus {
                    config_dir: self.data_dir.clone(),
                    installed: true,
                    writable,
                    mode,
                    has_backup,
                    has_peace: false,
                    peace_filter_count: 0,
                    active_rune_eq,
                    active_config_preview: preview,
                    backend_name: "SoundSource",
                    short_name: "SoundSource",
                    external_eq_name: None,
                };
            }
        }

        let Some(effect) = find_headphone_eq_effect(&root) else {
            return ApoStatus {
                config_dir: self.data_dir.clone(),
                installed: true,
                writable,
                mode: ApoMode::Bypass,
                has_backup,
                has_peace: false,
                peace_filter_count: 0,
                active_rune_eq: None,
                active_config_preview: String::new(),
                backend_name: "SoundSource",
                short_name: "SoundSource",
                external_eq_name: None,
            };
        };

        let enabled = effect
            .get("enabled")
            .and_then(Value::as_boolean)
            .unwrap_or(false);
        let settings = effect.get("nodeSettings").and_then(Value::as_dictionary);
        let profile_name = settings
            .and_then(|s| s.get("name"))
            .and_then(Value::as_string)
            .unwrap_or("")
            .trim()
            .to_string();
        let bands = settings
            .map(parse_bands_from_settings)
            .unwrap_or_default();
        let preamp_db = settings
            .and_then(|s| s.get("preamp"))
            .and_then(value_as_f64)
            .unwrap_or(0.0);

        let is_bypass_or_flat = profile_name.starts_with(RUNE_BYPASS_NAME)
            || profile_name.starts_with(RUNE_FLAT_NAME);
        let is_rune_eq = profile_name.starts_with(RUNE_EQ_NAME_PREFIX) && !is_bypass_or_flat;

        let (mode, external_eq_name, has_peace, peace_filter_count, active_rune_eq) =
            if !enabled || is_bypass_or_flat {
                (ApoMode::Bypass, None, false, 0, None)
            } else if is_rune_eq {
                let sidecar = SidecarMeta::load(&self.meta_path());
                let display_name = sidecar.name.clone().unwrap_or_else(|| {
                    profile_name
                        .strip_prefix(&format!("{RUNE_EQ_NAME_PREFIX} · "))
                        .unwrap_or(&profile_name)
                        .to_string()
                });
                let target_curve_str = sidecar.target_curve.clone();
                let target_curve = target_curve_str
                    .as_deref()
                    .and_then(parse_target_curve_label);
                let target_for_fp = target_curve_str.as_deref().unwrap_or("unknown");
                let fingerprint = compute_eq_fingerprint(target_for_fp, preamp_db, &bands);
                let filter_count = if bands.is_empty() {
                    sidecar.filter_count.unwrap_or(0)
                } else {
                    bands.len()
                };
                let metadata = ParsedApoMetadata {
                    history_id: sidecar.history_id.clone(),
                    name: Some(display_name.clone()),
                    created_unix: None,
                    source_label: sidecar.source_label.clone(),
                    profile_name: Some("SoundSource (macOS)".into()),
                    target_curve: target_curve_str,
                    before_rms_db: None,
                    after_rms_db: None,
                    preamp_db,
                    filters: bands,
                    fingerprint: fingerprint.clone(),
                };
                let info = ActiveRuneEqInfo {
                    history_id: sidecar.history_id,
                    name: display_name,
                    target_curve,
                    preamp_db,
                    filter_count,
                    fingerprint,
                    metadata,
                };
                (ApoMode::RuneEq, None, false, 0, Some(info))
            } else {
                let ext_name = if profile_name.is_empty() {
                    "Headphone EQ".to_string()
                } else {
                    profile_name.clone()
                };
                (ApoMode::PeaceEq, Some(ext_name), true, bands.len(), None)
            };

        let preview = if enabled {
            format!("{profile_name} · Preamp {preamp_db:.1} dB")
        } else {
            "Bypassed (Headphone EQ Off)".to_string()
        };

        ApoStatus {
            config_dir: self.data_dir.clone(),
            installed: true,
            writable,
            mode,
            has_backup,
            has_peace,
            peace_filter_count,
            active_rune_eq,
            active_config_preview: preview,
            backend_name: "SoundSource",
            short_name: "SoundSource",
            external_eq_name,
        }
    }

    pub fn apply_rune_eq_with_meta(
        &self,
        solution: &EqSolution,
        _profile_name: &str,
        target_name: &str,
        history_id: Option<&str>,
        name: Option<&str>,
        source_label: Option<&str>,
    ) -> Result<String, String> {
        if !self.is_installed() {
            return Err(format!(
                "SoundSource not found (data dir: {})",
                self.data_dir.display()
            ));
        }
        self.ensure_backup()?;

        let label = name.unwrap_or(target_name);
        let profile_display_name = format!("{RUNE_EQ_NAME_PREFIX} · {label}");
        let node_settings =
            build_node_settings(&profile_display_name, solution.preamp_db, &solution.filters);

        let sidecar = SidecarMeta {
            history_id: history_id.map(str::to_string),
            target_curve: Some(target_name.to_string()),
            name: Some(label.to_string()),
            source_label: source_label.map(str::to_string),
            preamp_db: Some(solution.preamp_db),
            filter_count: Some(solution.filters.len()),
        };

        if self.au_available() {
            let live = LiveAuConfig {
                mode: "eq".into(),
                enabled: true,
                preamp_db: solution.preamp_db,
                bands: solution.filters.clone(),
            };
            self.write_meta(&sidecar)?;
            write_plist_xml_atomic(
                &self.last_settings_path(),
                &Value::Dictionary(node_settings.clone()),
            )?;
            self.write_live_au_config(&live)?;

            if !self.is_live_au_attached_in_models() {
                self.with_soundsource_stopped(|| {
                    self.upsert_preset_if_present(&node_settings)?;
                    self.attach_live_au_in_models()
                })?;
            }

            return Ok(format!(
                "Aktiviert: {label} ({} Filter · Live in SoundSource)",
                solution.filters.len()
            ));
        }

        self.with_soundsource_stopped(|| {
            self.write_meta(&sidecar)?;
            write_plist_xml_atomic(
                &self.last_settings_path(),
                &Value::Dictionary(node_settings.clone()),
            )?;
            self.upsert_preset_if_present(&node_settings)?;
            self.update_models_effect(true, &node_settings)
        })?;

        Ok(format!(
            "Aktiviert: {label} ({} Filter in SoundSource)",
            solution.filters.len()
        ))
    }

    pub fn set_measurement_flat(&self) -> Result<String, String> {
        if !self.is_installed() {
            return Err("SoundSource not found".into());
        }
        self.ensure_backup()?;

        if self.au_available() {
            let live = LiveAuConfig {
                mode: "flat".into(),
                enabled: true,
                preamp_db: 0.0,
                bands: Vec::new(),
            };
            self.write_live_au_config(&live)?;
            if !self.is_live_au_attached_in_models() {
                self.with_soundsource_stopped(|| self.attach_live_au_in_models())?;
            }
            return Ok("SoundSource live auf Flat (0 dB) gesetzt für saubere Rohmessung…".into());
        }

        let node_settings = build_node_settings(RUNE_FLAT_NAME, 0.0, &[]);
        self.with_soundsource_stopped(|| self.update_models_effect(true, &node_settings))?;

        Ok("SoundSource temporär auf Flat (0 dB) gesetzt für saubere Rohmessung…".into())
    }

    pub fn reactivate_rune_eq(&self) -> Result<(), String> {
        if !self.is_installed() {
            return Ok(());
        }

        let settings = self.load_last_rune_settings();
        let Some(node_settings) = settings else {
            return Ok(());
        };

        if self.au_available() {
            let bands = parse_bands_from_settings(&node_settings);
            let preamp_db = node_settings
                .get("preamp")
                .and_then(value_as_f64)
                .unwrap_or(0.0);
            let live = LiveAuConfig {
                mode: "eq".into(),
                enabled: true,
                preamp_db,
                bands,
            };
            self.write_live_au_config(&live)?;
            if !self.is_live_au_attached_in_models() {
                self.with_soundsource_stopped(|| self.attach_live_au_in_models())?;
            }
            return Ok(());
        }

        self.with_soundsource_stopped(|| self.update_models_effect(true, &node_settings))
    }

    pub fn set_bypass(&self, preamp_db: Option<f64>) -> Result<String, String> {
        if !self.is_installed() {
            return Err("SoundSource not found".into());
        }
        self.ensure_backup()?;

        let (enabled, matched_preamp, msg) = match preamp_db {
            Some(db) if db < -0.05 => (
                true,
                db,
                format!("Bypassed (Auto-Gain matched at {db:.1} dB)"),
            ),
            _ => (
                false,
                0.0,
                "SoundSource bypassed (all filters off, 0.0 dB)".to_string(),
            ),
        };

        if self.au_available() {
            let live = LiveAuConfig {
                mode: "bypass".into(),
                enabled,
                preamp_db: matched_preamp,
                bands: Vec::new(),
            };
            self.write_live_au_config(&live)?;
            if !self.is_live_au_attached_in_models() {
                self.with_soundsource_stopped(|| self.attach_live_au_in_models())?;
            }
            return Ok(msg);
        }

        let node_settings = build_node_settings(RUNE_BYPASS_NAME, matched_preamp, &[]);
        self.with_soundsource_stopped(|| self.update_models_effect(enabled, &node_settings))?;

        Ok(msg)
    }

    pub fn restore_previous(&self) -> Result<String, String> {
        if !self.is_installed() {
            return Err("SoundSource not found".into());
        }
        let backup_models = self.backup_models_path();
        if !backup_models.is_file() {
            return Err("No SoundSource backup found to restore".into());
        }
        let backup_presets = self.backup_presets_path();

        let _ = self.write_live_au_config(&LiveAuConfig {
            mode: "bypass".into(),
            enabled: false,
            preamp_db: 0.0,
            bands: Vec::new(),
        });

        self.with_soundsource_stopped(|| {
            let models_bytes = fs::read(&backup_models)
                .map_err(|e| format!("Failed to read Models.plist backup: {e}"))?;
            write_file_atomic(&self.models_path(), &models_bytes)?;

            if backup_presets.is_file() {
                let presets_bytes = fs::read(&backup_presets)
                    .map_err(|e| format!("Failed to read Presets.plist backup: {e}"))?;
                write_file_atomic(&self.presets_path(), &presets_bytes)?;
            }
            Ok(())
        })?;

        Ok("Vorheriges SoundSource-EQ wiederhergestellt".into())
    }

    fn write_live_au_config(&self, cfg: &LiveAuConfig) -> Result<(), String> {
        write_file_atomic(&self.live_config_path(), cfg.format().as_bytes())
    }

    /// Attach SilentRoomEQ.component (aufx.Slnt.sreq) to SoundSource System Output
    /// and disable any competing Headphone EQ effect (its profile stays backed up).
    fn attach_live_au_in_models(&self) -> Result<(), String> {
        let mut root = Value::from_file(self.models_path())
            .map_err(|e| format!("Failed to parse {}: {e}", self.models_path().display()))?;

        let root_dict = root
            .as_dictionary_mut()
            .ok_or_else(|| "Models.plist root is not a dictionary".to_string())?;
        let models = root_dict
            .get_mut("models")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "Models.plist missing 'models' array".to_string())?;

        let model_idx = find_output_device_model_index(models)
            .ok_or_else(|| "No SSOutputDeviceModelSource found in Models.plist".to_string())?;

        let model_dict = models[model_idx]
            .as_dictionary_mut()
            .ok_or_else(|| "Output device model is not a dictionary".to_string())?;

        if !model_dict.contains_key("effects") {
            model_dict.insert("effects".into(), Value::Array(Vec::new()));
        }
        let effects = model_dict
            .get_mut("effects")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "Output device model 'effects' is not an array".to_string())?;

        // Disable Headphone EQ so it never double-EQs alongside our Live AU
        for item in effects.iter_mut() {
            if let Some(d) = item.as_dictionary_mut() {
                if d.get("nodeDescriptor").and_then(Value::as_string) == Some(HEADPHONE_EQ_DESCRIPTOR)
                    || d.get("type").and_then(Value::as_string) == Some("SSHeadphoneEQModel")
                {
                    d.insert("enabled".into(), Value::Boolean(false));
                }
            }
        }

        let existing_au_idx = effects.iter().position(|item| {
            item.as_dictionary().is_some_and(|d| {
                d.get("nodeDescriptor").and_then(Value::as_string) == Some(LIVE_AU_DESCRIPTOR)
                    || d.get("uuid").and_then(Value::as_string) == Some(LIVE_AU_EFFECT_UUID)
            })
        });

        if let Some(idx) = existing_au_idx {
            let effect = effects[idx]
                .as_dictionary_mut()
                .ok_or_else(|| "Live AU effect is not a dictionary".to_string())?;
            effect.insert("enabled".into(), Value::Boolean(true));
            effect.insert("name".into(), Value::String(RUNE_EQ_NAME_PREFIX.into()));
            effect.insert(
                "nodeDescriptor".into(),
                Value::String(LIVE_AU_DESCRIPTOR.into()),
            );
            effect.insert("type".into(), Value::String("SSAudioUnitEffectModel".into()));
        } else {
            let mut effect = Dictionary::new();
            effect.insert("enabled".into(), Value::Boolean(true));
            effect.insert("name".into(), Value::String(RUNE_EQ_NAME_PREFIX.into()));
            effect.insert(
                "nodeDescriptor".into(),
                Value::String(LIVE_AU_DESCRIPTOR.into()),
            );
            effect.insert("nodeSettings".into(), Value::Dictionary(Dictionary::new()));
            effect.insert("type".into(), Value::String("SSAudioUnitEffectModel".into()));
            effect.insert("uuid".into(), Value::String(LIVE_AU_EFFECT_UUID.into()));
            effect.insert("version".into(), Value::Integer(1.into()));
            effects.push(Value::Dictionary(effect));
        }

        write_plist_xml_atomic(&self.models_path(), &root)
    }

    fn write_meta(&self, meta: &SidecarMeta) -> Result<(), String> {
        write_file_atomic(&self.meta_path(), meta.format().as_bytes())
    }

    fn load_last_rune_settings(&self) -> Option<Dictionary> {
        if let Ok(Value::Dictionary(dict)) = Value::from_file(self.last_settings_path()) {
            return Some(dict);
        }
        if let Ok(Value::Array(groups)) = Value::from_file(self.presets_path()) {
            for group in groups {
                let Some(gdict) = group.as_dictionary() else {
                    continue;
                };
                if gdict.get("uuid").and_then(Value::as_string) != Some(HEADPHONE_EQ_DESCRIPTOR) {
                    continue;
                }
                let Some(presets) = gdict.get("presets").and_then(Value::as_array) else {
                    continue;
                };
                for preset in presets {
                    let Some(pdict) = preset.as_dictionary() else {
                        continue;
                    };
                    if pdict.get("uuid").and_then(Value::as_string) == Some(RUNE_PROFILE_UUID) {
                        if let Some(settings) =
                            pdict.get("settings").and_then(Value::as_dictionary)
                        {
                            return Some(settings.clone());
                        }
                    }
                }
            }
        }
        None
    }

    fn update_models_effect(
        &self,
        enabled: bool,
        node_settings: &Dictionary,
    ) -> Result<(), String> {
        let mut root = Value::from_file(self.models_path())
            .map_err(|e| format!("Failed to parse {}: {e}", self.models_path().display()))?;

        let root_dict = root
            .as_dictionary_mut()
            .ok_or_else(|| "Models.plist root is not a dictionary".to_string())?;
        let models = root_dict
            .get_mut("models")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "Models.plist missing 'models' array".to_string())?;

        let model_idx = find_output_device_model_index(models)
            .ok_or_else(|| "No SSOutputDeviceModelSource found in Models.plist".to_string())?;

        let model_dict = models[model_idx]
            .as_dictionary_mut()
            .ok_or_else(|| "Output device model is not a dictionary".to_string())?;

        if !model_dict.contains_key("effects") {
            model_dict.insert("effects".into(), Value::Array(Vec::new()));
        }
        let effects = model_dict
            .get_mut("effects")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "Output device model 'effects' is not an array".to_string())?;

        let existing_idx = effects.iter().position(|item| {
            item.as_dictionary().is_some_and(|d| {
                d.get("nodeDescriptor").and_then(Value::as_string) == Some(HEADPHONE_EQ_DESCRIPTOR)
                    || d.get("type").and_then(Value::as_string) == Some("SSHeadphoneEQModel")
            })
        });

        if let Some(idx) = existing_idx {
            let effect = effects[idx]
                .as_dictionary_mut()
                .ok_or_else(|| "Headphone EQ effect is not a dictionary".to_string())?;
            effect.insert("enabled".into(), Value::Boolean(enabled));
            effect.insert(
                "nodeSettings".into(),
                Value::Dictionary(node_settings.clone()),
            );
        } else {
            let mut effect = Dictionary::new();
            effect.insert("enabled".into(), Value::Boolean(enabled));
            effect.insert("name".into(), Value::String("Headphone EQ".into()));
            effect.insert(
                "nodeDescriptor".into(),
                Value::String(HEADPHONE_EQ_DESCRIPTOR.into()),
            );
            effect.insert("type".into(), Value::String("SSHeadphoneEQModel".into()));
            effect.insert("uuid".into(), Value::String(RUNE_EFFECT_UUID.into()));
            effect.insert("version".into(), Value::Integer(1.into()));
            effect.insert(
                "nodeSettings".into(),
                Value::Dictionary(node_settings.clone()),
            );
            effects.push(Value::Dictionary(effect));
        }

        write_plist_xml_atomic(&self.models_path(), &root)
    }

    fn upsert_preset_if_present(&self, node_settings: &Dictionary) -> Result<(), String> {
        let path = self.presets_path();
        if !path.is_file() {
            return Ok(());
        }
        let mut root = Value::from_file(&path)
            .map_err(|e| format!("Failed to parse {}: {e}", path.display()))?;
        let Some(groups) = root.as_array_mut() else {
            return Ok(());
        };

        let Some(group_idx) = groups.iter().position(|g| {
            g.as_dictionary().is_some_and(|d| {
                d.get("uuid").and_then(Value::as_string) == Some(HEADPHONE_EQ_DESCRIPTOR)
            })
        }) else {
            return Ok(());
        };

        let group_dict = groups[group_idx]
            .as_dictionary_mut()
            .ok_or_else(|| "Preset group is not a dictionary".to_string())?;
        if !group_dict.contains_key("presets") {
            group_dict.insert("presets".into(), Value::Array(Vec::new()));
        }
        let presets = group_dict
            .get_mut("presets")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "Preset group 'presets' is not an array".to_string())?;

        let mut profile = Dictionary::new();
        profile.insert("locked".into(), Value::Boolean(false));
        profile.insert("name".into(), Value::String(RUNE_EQ_NAME_PREFIX.into()));
        profile.insert("settings".into(), Value::Dictionary(node_settings.clone()));
        profile.insert("type".into(), Value::String("HPEQProfile".into()));
        profile.insert("uuid".into(), Value::String(RUNE_PROFILE_UUID.into()));
        profile.insert("version".into(), Value::Integer(1.into()));

        if let Some(existing_idx) = presets.iter().position(|p| {
            p.as_dictionary()
                .is_some_and(|d| d.get("uuid").and_then(Value::as_string) == Some(RUNE_PROFILE_UUID))
        }) {
            presets[existing_idx] = Value::Dictionary(profile);
        } else {
            presets.push(Value::Dictionary(profile));
        }

        write_plist_xml_atomic(&path, &root)
    }

    fn with_soundsource_stopped<F>(&self, f: F) -> Result<(), String>
    where
        F: FnOnce() -> Result<(), String>,
    {
        #[cfg(target_os = "macos")]
        {
            if self.manage_process {
                let was_running = is_soundsource_running();
                if was_running {
                    quit_soundsource();
                }
                let res = f();
                if was_running {
                    relaunch_soundsource();
                }
                return res;
            }
        }
        f()
    }
}

#[cfg(target_os = "macos")]
fn is_soundsource_running() -> bool {
    std::process::Command::new("pgrep")
        .args(["-x", "SoundSource"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn quit_soundsource() {
    use std::time::{Duration, Instant};

    let osa_ok = std::process::Command::new("osascript")
        .args(["-e", "tell application \"SoundSource\" to quit"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if osa_ok {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1500) {
            if !is_soundsource_running() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    let _ = std::process::Command::new("pkill")
        .args(["-TERM", "-x", "SoundSource"])
        .status();

    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1000) {
        if !is_soundsource_running() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(target_os = "macos")]
fn relaunch_soundsource() {
    let _ = std::process::Command::new("open")
        .args(["-g", "-a", "SoundSource"])
        .status();
}

#[cfg(target_os = "macos")]
fn ensure_live_au_component_installed() -> bool {
    let Ok(home) = std::env::var("HOME") else {
        return false;
    };
    let installed_dir = PathBuf::from(&home)
        .join("Library/Audio/Plug-Ins/Components")
        .join(LIVE_AU_BUNDLE_NAME);
    let installed_bin = installed_dir.join("Contents/MacOS/SilentRoomEQ");

    // Check bundled copy inside Silent Room EQ.app/Contents/Resources or repo target/au
    let bundled_src = std::env::current_exe().ok().and_then(|exe| {
        let exe_dir = exe.parent()?;
        let in_app = exe_dir
            .parent()
            .map(|c| c.join("Resources").join(LIVE_AU_BUNDLE_NAME));
        if let Some(ref p) = in_app {
            if p.join("Contents/MacOS/SilentRoomEQ").is_file() {
                return in_app;
            }
        }
        let in_target = exe_dir
            .parent()
            .map(|t| t.join("au").join(LIVE_AU_BUNDLE_NAME));
        if let Some(ref p) = in_target {
            if p.join("Contents/MacOS/SilentRoomEQ").is_file() {
                return in_target;
            }
        }
        None
    });

    if let Some(src) = bundled_src {
        let needs_copy = if !installed_bin.is_file() {
            true
        } else {
            let src_m = fs::metadata(src.join("Contents/MacOS/SilentRoomEQ"))
                .and_then(|m| m.modified())
                .ok();
            let dst_m = fs::metadata(&installed_bin).and_then(|m| m.modified()).ok();
            matches!((src_m, dst_m), (Some(s), Some(d)) if s > d)
        };
        if needs_copy {
            if let Some(parent) = installed_dir.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::remove_dir_all(&installed_dir);
            let _ = std::process::Command::new("cp")
                .args(["-R"])
                .arg(&src)
                .arg(&installed_dir)
                .status();
            let _ = std::process::Command::new("killall")
                .args(["-9", "AudioComponentRegistrar"])
                .status();
        }
    }

    installed_bin.is_file()
}

#[derive(Debug, Default, Clone)]
struct LiveAuConfig {
    mode: String,
    enabled: bool,
    preamp_db: f64,
    bands: Vec<BiquadFilter>,
}

impl LiveAuConfig {
    fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut cfg = Self::default();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "mode" => cfg.mode = v.to_string(),
                "enabled" => cfg.enabled = v != "0" && !v.eq_ignore_ascii_case("false"),
                "preamp_db" => {
                    if let Ok(p) = v.parse::<f64>() {
                        cfg.preamp_db = p;
                    }
                }
                "band" => {
                    let parts: Vec<&str> = v.split(',').collect();
                    if parts.len() >= 4 {
                        let type_code = parts[0].trim().parse::<i64>().unwrap_or(2);
                        let freq_hz = parts[1].trim().parse::<f64>().unwrap_or(0.0);
                        let gain_db = parts[2].trim().parse::<f64>().unwrap_or(0.0);
                        let q = parts[3].trim().parse::<f64>().unwrap_or(1.0);
                        let enabled = parts
                            .get(4)
                            .and_then(|s| s.trim().parse::<i32>().ok())
                            .map(|n| n != 0)
                            .unwrap_or(true);
                        if freq_hz > 0.0 {
                            let filter_type = match type_code {
                                1 => FilterType::LowShelf,
                                3 => FilterType::HighShelf,
                                _ => FilterType::Peaking,
                            };
                            cfg.bands.push(BiquadFilter {
                                enabled,
                                filter_type,
                                freq_hz,
                                gain_db,
                                q,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    fn format(&self) -> String {
        let mut out = String::new();
        let mode = if self.mode.is_empty() {
            "bypass"
        } else {
            self.mode.as_str()
        };
        out.push_str(&format!("mode={mode}\n"));
        out.push_str(&format!("enabled={}\n", if self.enabled { 1 } else { 0 }));
        out.push_str(&format!("preamp_db={:.4}\n", self.preamp_db));
        for b in &self.bands {
            let tc = match b.filter_type {
                FilterType::LowShelf => 1,
                FilterType::Peaking => 2,
                FilterType::HighShelf => 3,
            };
            out.push_str(&format!(
                "band={},{:.3},{:.4},{:.4},{}\n",
                tc,
                b.freq_hz,
                b.gain_db,
                b.q,
                if b.enabled { 1 } else { 0 }
            ));
        }
        out
    }
}

fn find_live_au_effect(root: &Value) -> Option<&Dictionary> {
    let models = root.as_dictionary()?.get("models")?.as_array()?;
    let idx = find_output_device_model_index(models)?;
    let effects = models[idx].as_dictionary()?.get("effects")?.as_array()?;
    effects.iter().find_map(|item| {
        let d = item.as_dictionary()?;
        if d.get("nodeDescriptor").and_then(Value::as_string) == Some(LIVE_AU_DESCRIPTOR)
            || d.get("uuid").and_then(Value::as_string) == Some(LIVE_AU_EFFECT_UUID)
        {
            Some(d)
        } else {
            None
        }
    })
}

fn find_output_device_model_index(models: &[Value]) -> Option<usize> {
    let mut first_output: Option<usize> = None;
    for (idx, item) in models.iter().enumerate() {
        let Some(dict) = item.as_dictionary() else {
            continue;
        };
        if dict.get("type").and_then(Value::as_string) != Some("SSOutputDeviceModelSource") {
            continue;
        }
        if dict.get("uuid").and_then(Value::as_string) == Some("SystemOutputUUID") {
            return Some(idx);
        }
        if first_output.is_none() {
            first_output = Some(idx);
        }
    }
    first_output
}

fn find_headphone_eq_effect(root: &Value) -> Option<&Dictionary> {
    let models = root.as_dictionary()?.get("models")?.as_array()?;
    let idx = find_output_device_model_index(models)?;
    let effects = models[idx].as_dictionary()?.get("effects")?.as_array()?;
    effects.iter().find_map(|item| {
        let d = item.as_dictionary()?;
        if d.get("nodeDescriptor").and_then(Value::as_string) == Some(HEADPHONE_EQ_DESCRIPTOR)
            || d.get("type").and_then(Value::as_string) == Some("SSHeadphoneEQModel")
        {
            Some(d)
        } else {
            None
        }
    })
}

fn build_node_settings(name: &str, preamp_db: f64, filters: &[BiquadFilter]) -> Dictionary {
    let mut bands = Vec::with_capacity(filters.len());
    for f in filters {
        let type_code: i64 = match f.filter_type {
            FilterType::LowShelf => 1,
            FilterType::Peaking => 2,
            FilterType::HighShelf => 3,
        };
        let mut band = Dictionary::new();
        band.insert("enabled".into(), Value::Boolean(f.enabled));
        band.insert("freq".into(), Value::Real(f.freq_hz));
        band.insert("gain".into(), Value::Real(f.gain_db));
        band.insert("q".into(), Value::Real(f.q));
        band.insert("slope".into(), Value::Real(0.0_f64));
        band.insert("type".into(), Value::Integer(type_code.into()));
        bands.push(Value::Dictionary(band));
    }

    let mut settings = Dictionary::new();
    settings.insert("bands".into(), Value::Array(bands));
    settings.insert("custom".into(), Value::Boolean(false));
    settings.insert("name".into(), Value::String(name.to_string()));
    settings.insert("preamp".into(), Value::Real(preamp_db));
    settings.insert("provider".into(), Value::String("Manual".into()));
    settings
}

fn parse_bands_from_settings(settings: &Dictionary) -> Vec<BiquadFilter> {
    let Some(bands) = settings.get("bands").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(bands.len());
    for b in bands {
        let Some(d) = b.as_dictionary() else {
            continue;
        };
        let enabled = d.get("enabled").and_then(Value::as_boolean).unwrap_or(true);
        let freq_hz = d.get("freq").and_then(value_as_f64).unwrap_or(0.0);
        let gain_db = d.get("gain").and_then(value_as_f64).unwrap_or(0.0);
        let q = d.get("q").and_then(value_as_f64).unwrap_or(1.0);
        let filter_type = match d.get("type").and_then(Value::as_signed_integer).unwrap_or(2) {
            1 => FilterType::LowShelf,
            3 => FilterType::HighShelf,
            _ => FilterType::Peaking,
        };
        if freq_hz > 0.0 {
            out.push(BiquadFilter {
                enabled,
                filter_type,
                freq_hz,
                gain_db,
                q,
            });
        }
    }
    out
}

fn value_as_f64(v: &Value) -> Option<f64> {
    v.as_real()
        .or_else(|| v.as_signed_integer().map(|i| i as f64))
        .or_else(|| v.as_unsigned_integer().map(|u| u as f64))
}

fn write_plist_xml_atomic(path: &Path, value: &Value) -> Result<(), String> {
    let mut buf = Vec::new();
    plist::to_writer_xml(&mut buf, value)
        .map_err(|e| format!("Failed to serialize plist {}: {e}", path.display()))?;
    write_file_atomic(path, &buf)
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)
        .map_err(|e| format!("Failed to write temp file {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path)
        .map_err(|e| format!("Failed to rename {} -> {}: {e}", tmp.display(), path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{SmoothingMode, simulate_room_measurement};
    use crate::eq::{DeviceProfile, TargetCurve, optimize_eq};

    fn write_fixture_soundsource_dir(dir: &Path, existing_profile_name: &str) {
        let _ = fs::remove_dir_all(dir);
        fs::create_dir_all(dir).unwrap();

        let existing_settings = build_node_settings(
            existing_profile_name,
            -2.0,
            &[
                BiquadFilter {
                    enabled: true,
                    filter_type: FilterType::LowShelf,
                    freq_hz: 100.0,
                    gain_db: 1.5,
                    q: 0.71,
                },
                BiquadFilter {
                    enabled: true,
                    filter_type: FilterType::Peaking,
                    freq_hz: 63.0,
                    gain_db: -5.0,
                    q: 4.5,
                },
                BiquadFilter {
                    enabled: true,
                    filter_type: FilterType::HighShelf,
                    freq_hz: 8000.0,
                    gain_db: -1.5,
                    q: 0.71,
                },
            ],
        );

        let mut effect = Dictionary::new();
        effect.insert("enabled".into(), Value::Boolean(true));
        effect.insert("name".into(), Value::String("Headphone EQ".into()));
        effect.insert(
            "nodeDescriptor".into(),
            Value::String(HEADPHONE_EQ_DESCRIPTOR.into()),
        );
        effect.insert("type".into(), Value::String("SSHeadphoneEQModel".into()));
        effect.insert("uuid".into(), Value::String("EXISTING-EFFECT-UUID".into()));
        effect.insert("version".into(), Value::Integer(1.into()));
        effect.insert("nodeSettings".into(), Value::Dictionary(existing_settings));

        let mut model = Dictionary::new();
        model.insert("type".into(), Value::String("SSOutputDeviceModelSource".into()));
        model.insert("uuid".into(), Value::String("SystemOutputUUID".into()));
        model.insert("effects".into(), Value::Array(vec![Value::Dictionary(effect)]));

        let mut models_root = Dictionary::new();
        models_root.insert("models".into(), Value::Array(vec![Value::Dictionary(model)]));
        write_plist_xml_atomic(&dir.join(MODELS_FILENAME), &Value::Dictionary(models_root))
            .unwrap();

        let mut group = Dictionary::new();
        group.insert("type".into(), Value::String("SSPresetGroup".into()));
        group.insert("uuid".into(), Value::String(HEADPHONE_EQ_DESCRIPTOR.into()));
        group.insert("presets".into(), Value::Array(Vec::new()));
        write_plist_xml_atomic(&dir.join(PRESETS_FILENAME), &Value::Array(vec![Value::Dictionary(group)]))
            .unwrap();
    }

    #[test]
    fn detects_existing_third_party_profile_as_external_eq() {
        let dir = std::env::temp_dir().join("silent_room_eq_ss_external_test");
        write_fixture_soundsource_dir(&dir, "room correct");

        let mgr = SoundSourceManager::new(&dir);
        let status = mgr.status();
        assert!(status.installed);
        assert_eq!(status.backend_name, "SoundSource");
        assert_eq!(status.short_name, "SoundSource");
        assert_eq!(status.mode, ApoMode::PeaceEq);
        assert_eq!(status.external_eq_name.as_deref(), Some("room correct"));
        assert_eq!(status.peace_filter_count, 3);
        assert_eq!(status.mode_label(), "room correct Active");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_rune_eq_pk_lsc_hsc_and_detect_after_restart() {
        let dir = std::env::temp_dir().join("silent_room_eq_ss_apply_test");
        write_fixture_soundsource_dir(&dir, "room correct");

        let mgr = SoundSourceManager::new(&dir);
        let sol = EqSolution {
            filters: vec![
                BiquadFilter {
                    enabled: true,
                    filter_type: FilterType::LowShelf,
                    freq_hz: 110.0,
                    gain_db: 2.0,
                    q: 0.71,
                },
                BiquadFilter {
                    enabled: true,
                    filter_type: FilterType::Peaking,
                    freq_hz: 64.0,
                    gain_db: -6.5,
                    q: 4.2,
                },
                BiquadFilter {
                    enabled: true,
                    filter_type: FilterType::HighShelf,
                    freq_hz: 4500.0,
                    gain_db: -1.8,
                    q: 0.71,
                },
            ],
            preamp_db: -2.5,
            auto_gain: crate::eq::AutoGainMatch {
                eq_loudness_delta_db: 0.0,
                matched_bypass_preamp_db: -2.5,
                eq_preamp_db: -2.5,
            },
            target_curve_db: Vec::new(),
            eq_curve_db: Vec::new(),
            predicted_db: Vec::new(),
            before_rms_db: 4.0,
            after_rms_db: 1.5,
            effective_min_freq_hz: 30.0,
            target_level_db: 75.0,
        };

        let msg = mgr
            .apply_rune_eq_with_meta(
                &sol,
                "SoundSource (macOS)",
                "Studio House",
                Some("measurement_12345_combined"),
                Some("Studio House · Kombiniert"),
                Some("Kombiniert"),
            )
            .unwrap();
        assert!(msg.contains("SoundSource"));
        assert!(mgr.backup_models_path().is_file());
        assert!(mgr.backup_presets_path().is_file());

        // Verify exact band type integers (1=LSC, 2=PK, 3=HSC)
        let models = Value::from_file(mgr.models_path()).unwrap();
        let effect = find_headphone_eq_effect(&models).unwrap();
        assert_eq!(effect.get("enabled").and_then(Value::as_boolean), Some(true));
        let bands = effect
            .get("nodeSettings")
            .and_then(Value::as_dictionary)
            .unwrap()
            .get("bands")
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(bands.len(), 3);
        assert_eq!(
            bands[0].as_dictionary().unwrap().get("type").and_then(Value::as_signed_integer),
            Some(1)
        );
        assert_eq!(
            bands[1].as_dictionary().unwrap().get("type").and_then(Value::as_signed_integer),
            Some(2)
        );
        assert_eq!(
            bands[2].as_dictionary().unwrap().get("type").and_then(Value::as_signed_integer),
            Some(3)
        );

        // Verify Presets.plist upsert
        let presets_root = Value::from_file(mgr.presets_path()).unwrap();
        let presets = presets_root.as_array().unwrap()[0]
            .as_dictionary()
            .unwrap()
            .get("presets")
            .and_then(Value::as_array)
            .unwrap();
        assert!(presets.iter().any(|p| {
            p.as_dictionary()
                .is_some_and(|d| d.get("uuid").and_then(Value::as_string) == Some(RUNE_PROFILE_UUID))
        }));

        // Simulate restart
        let restarted = SoundSourceManager::new(&dir);
        let status = restarted.status();
        assert_eq!(status.mode, ApoMode::RuneEq);
        let active = status.active_rune_eq.expect("active EQ must be present");
        assert_eq!(active.history_id.as_deref(), Some("measurement_12345_combined"));
        assert_eq!(active.name, "Studio House · Kombiniert");
        assert_eq!(active.target_curve, Some(TargetCurve::StudioHouse));
        assert_eq!(active.filter_count, 3);
        assert!((active.preamp_db - (-2.5)).abs() < 1e-6);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loudness_matched_bypass_flat_reactivate_and_restore() {
        let dir = std::env::temp_dir().join("silent_room_eq_ss_lifecycle_test");
        write_fixture_soundsource_dir(&dir, "room correct");

        let mgr = SoundSourceManager::new(&dir);
        let meas = simulate_room_measurement(None);
        let smoothed = meas.raw_response.smoothed(SmoothingMode::Var);
        let profile = DeviceProfile::soundsource_default();
        let sol = optimize_eq(&smoothed, TargetCurve::HarmanRoom, &profile, 48_000.0);

        mgr.apply_rune_eq_with_meta(
            &sol,
            &profile.name,
            "Harman Room",
            Some("id_99"),
            Some("Harman · Test"),
            Some("Test"),
        )
        .unwrap();
        assert_eq!(mgr.status().mode, ApoMode::RuneEq);

        // Loudness-matched bypass
        let bypass_msg = mgr.set_bypass(Some(-4.8)).unwrap();
        assert!(bypass_msg.contains("-4.8 dB"));
        assert_eq!(mgr.status().mode, ApoMode::Bypass);
        let models = Value::from_file(mgr.models_path()).unwrap();
        let eff = find_headphone_eq_effect(&models).unwrap();
        assert_eq!(eff.get("enabled").and_then(Value::as_boolean), Some(true));
        let preamp = eff
            .get("nodeSettings")
            .and_then(Value::as_dictionary)
            .unwrap()
            .get("preamp")
            .and_then(value_as_f64)
            .unwrap();
        assert!((preamp - (-4.8)).abs() < 1e-6);

        // Flat for measurement
        mgr.set_measurement_flat().unwrap();
        assert_eq!(mgr.status().mode, ApoMode::Bypass);

        // Reactivate last Rune EQ
        mgr.reactivate_rune_eq().unwrap();
        let status = mgr.status();
        assert_eq!(status.mode, ApoMode::RuneEq);
        assert_eq!(
            status.active_rune_eq.as_ref().unwrap().filter_count,
            sol.filters.len()
        );

        // 0 dB bypass disables effect
        mgr.set_bypass(None).unwrap();
        assert_eq!(mgr.status().mode, ApoMode::Bypass);
        let models = Value::from_file(mgr.models_path()).unwrap();
        let eff = find_headphone_eq_effect(&models).unwrap();
        assert_eq!(eff.get("enabled").and_then(Value::as_boolean), Some(false));

        // Restore original backup ("room correct")
        mgr.restore_previous().unwrap();
        let restored = mgr.status();
        assert_eq!(restored.mode, ApoMode::PeaceEq);
        assert_eq!(restored.external_eq_name.as_deref(), Some("room correct"));
        assert_eq!(restored.peace_filter_count, 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_au_attaches_once_then_ab_switches_without_touching_models_plist() {
        let dir = std::env::temp_dir().join("silent_room_eq_ss_live_au_test");
        write_fixture_soundsource_dir(&dir, "room correct");

        let mgr = SoundSourceManager::new_with_live_au(&dir);
        let meas = simulate_room_measurement(None);
        let smoothed = meas.raw_response.smoothed(SmoothingMode::Var);
        let profile = DeviceProfile::soundsource_default();
        let sol = optimize_eq(&smoothed, TargetCurve::HarmanRoom, &profile, 48_000.0);

        // 1. First apply attaches aufx.Slnt.sreq and disables Headphone EQ
        let msg = mgr
            .apply_rune_eq_with_meta(
                &sol,
                &profile.name,
                "Harman Room",
                Some("id_live_1"),
                Some("Harman · Live"),
                Some("Kombi-Messung"),
            )
            .unwrap();
        assert!(msg.contains("Live in SoundSource"));
        assert!(mgr.is_live_au_attached_in_models());
        assert_eq!(mgr.status().mode, ApoMode::RuneEq);
        assert_eq!(
            mgr.status().active_rune_eq.as_ref().unwrap().filter_count,
            sol.filters.len()
        );

        let models_before = fs::read(mgr.models_path()).unwrap();
        let mtime_before = fs::metadata(mgr.models_path()).unwrap().modified().unwrap();

        // 2. A/B Bypass with Auto-Gain -> MUST NOT modify Models.plist!
        mgr.set_bypass(Some(-3.9)).unwrap();
        assert_eq!(mgr.status().mode, ApoMode::Bypass);
        let live_bypass = LiveAuConfig::load(&mgr.live_config_path());
        assert_eq!(live_bypass.mode, "bypass");
        assert!(live_bypass.enabled);
        assert!((live_bypass.preamp_db - (-3.9)).abs() < 1e-3);
        assert!(live_bypass.bands.is_empty());

        // 3. Re-apply Studio curve -> MUST NOT modify Models.plist!
        let sol_studio = optimize_eq(&smoothed, TargetCurve::StudioHouse, &profile, 48_000.0);
        mgr.apply_rune_eq_with_meta(
            &sol_studio,
            &profile.name,
            "Studio House",
            Some("id_live_1"),
            Some("Studio · Live"),
            Some("Kombi-Messung"),
        )
        .unwrap();
        assert_eq!(mgr.status().mode, ApoMode::RuneEq);
        assert_eq!(
            mgr.status().active_rune_eq.as_ref().unwrap().target_curve,
            Some(TargetCurve::StudioHouse)
        );

        // 4. Flat & Reactivate -> MUST NOT modify Models.plist!
        mgr.set_measurement_flat().unwrap();
        assert_eq!(mgr.status().mode, ApoMode::Bypass);
        mgr.reactivate_rune_eq().unwrap();
        assert_eq!(mgr.status().mode, ApoMode::RuneEq);

        // Verify Models.plist was completely untouched after initial attach
        assert_eq!(fs::read(mgr.models_path()).unwrap(), models_before);
        assert_eq!(
            fs::metadata(mgr.models_path()).unwrap().modified().unwrap(),
            mtime_before
        );

        // 5. Restore brings back original "room correct" Headphone EQ
        mgr.restore_previous().unwrap();
        let restored = mgr.status();
        assert_eq!(restored.mode, ApoMode::PeaceEq);
        assert_eq!(restored.external_eq_name.as_deref(), Some("room correct"));

        let _ = fs::remove_dir_all(&dir);
    }
}
