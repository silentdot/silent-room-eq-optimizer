use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, StreamConfig};

use crate::calibration::CalibrationFile;
use crate::dsp::{
    deconvolve_sweep, generate_log_sweep, generate_pink_noise_loop, generate_trueplay_loop,
    FrequencyResponse, LiveSplAnalyzer, LiveSplReading, MeasurementResult, SplIntegrator,
    TruePlayAccumulator,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputChannelMode {
    Stereo,
    Left,
    Right,
}

impl OutputChannelMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stereo => "L + R",
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }

    pub const ALL: [Self; 3] = [Self::Stereo, Self::Left, Self::Right];
}

#[derive(Debug, Clone)]
pub struct AudioDeviceList {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub recommended_input: Option<String>,
    pub recommended_output: Option<String>,
}

pub fn list_audio_devices() -> AudioDeviceList {
    let host = cpal::default_host();
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();

    if let Ok(devs) = host.input_devices() {
        for d in devs {
            if let Ok(name) = d.name() {
                if !inputs.contains(&name) {
                    inputs.push(name);
                }
            }
        }
    }
    if let Ok(devs) = host.output_devices() {
        for d in devs {
            if let Ok(name) = d.name() {
                if !outputs.contains(&name) {
                    outputs.push(name);
                }
            }
        }
    }

    // Prefer UMIK-1 or USB microphone automatically
    let recommended_input = inputs
        .iter()
        .find(|n| {
            let l = n.to_ascii_lowercase();
            l.contains("umik") || l.contains("minidsp")
        })
        .or_else(|| {
            inputs
                .iter()
                .find(|n| n.to_ascii_lowercase().contains("usb"))
        })
        .or_else(|| {
            host.default_input_device()
                .and_then(|d| d.name().ok())
                .and_then(|def| inputs.iter().find(|n| *n == &def))
        })
        .or_else(|| inputs.first())
        .cloned();

    let recommended_output = host
        .default_output_device()
        .and_then(|d| d.name().ok())
        .and_then(|def| outputs.iter().find(|n| *n == &def))
        .or_else(|| {
            outputs
                .iter()
                .find(|n| n.to_ascii_lowercase().contains("audient"))
        })
        .or_else(|| outputs.first())
        .cloned();

    AudioDeviceList {
        inputs,
        outputs,
        recommended_input,
        recommended_output,
    }
}

#[derive(Debug, Clone)]
pub struct SweepConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub duration_sec: f64,
    pub level_dbfs: f64,
    pub channel_mode: OutputChannelMode,
    pub calibration: Option<CalibrationFile>,
    pub label: String,
}

#[derive(Debug, Clone)]
pub enum MeasureEvent {
    Progress {
        fraction: f32,
        input_rms_dbfs: f32,
        stage: String,
    },
    Completed(MeasurementResult),
    Failed(String),
}

fn find_input_device(host: &cpal::Host, name: Option<&str>) -> Option<Device> {
    if let Some(target) = name {
        if let Ok(devs) = host.input_devices() {
            for d in devs {
                if d.name().ok().as_deref() == Some(target) {
                    return Some(d);
                }
            }
        }
    }
    host.default_input_device()
}

fn find_output_device(host: &cpal::Host, name: Option<&str>) -> Option<Device> {
    if let Some(target) = name {
        if let Ok(devs) = host.output_devices() {
            for d in devs {
                if d.name().ok().as_deref() == Some(target) {
                    return Some(d);
                }
            }
        }
    }
    host.default_output_device()
}

/// Spawn a background thread that plays a logarithmic sine sweep while recording
/// from the measurement microphone, then deconvolves and applies calibration.
pub fn spawn_sweep_measurement(
    config: SweepConfig,
    tx: Sender<MeasureEvent>,
    cancel: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        if let Err(err) = run_sweep_blocking(config, &tx, &cancel) {
            let _ = tx.send(MeasureEvent::Failed(err));
        }
    });
}

fn run_sweep_blocking(
    config: SweepConfig,
    tx: &Sender<MeasureEvent>,
    cancel: &Arc<AtomicBool>,
) -> Result<(), String> {
    let host = cpal::default_host();
    let in_dev = find_input_device(&host, config.input_device.as_deref())
        .ok_or_else(|| "No audio input device (UMIK-1) found".to_string())?;
    let out_dev = find_output_device(&host, config.output_device.as_deref())
        .ok_or_else(|| "No audio output device found".to_string())?;

    let in_cfg = in_dev
        .default_input_config()
        .map_err(|e| format!("Failed to get input config: {e}"))?;
    let out_cfg = out_dev
        .default_output_config()
        .map_err(|e| format!("Failed to get output config: {e}"))?;

    let in_sr = in_cfg.sample_rate().0;
    let out_sr = out_cfg.sample_rate().0;
    let in_channels = in_cfg.channels() as usize;
    let out_channels = out_cfg.channels() as usize;

    let _ = tx.send(MeasureEvent::Progress {
        fraction: 0.02,
        input_rms_dbfs: -90.0,
        stage: format!("Preparing sweep ({out_sr} Hz out / {in_sr} Hz in)…"),
    });

    // Generate sweep at output sample rate with 0.35s pre-roll and 0.65s post-roll
    let pre_roll_sec = 0.35;
    let post_roll_sec = 0.65;
    let total_sec = pre_roll_sec + config.duration_sec + post_roll_sec;

    let sweep = generate_log_sweep(out_sr, config.duration_sec, 20.0, 20_000.0, config.level_dbfs);
    let pre_samples = (out_sr as f64 * pre_roll_sec) as usize;
    let post_samples = (out_sr as f64 * post_roll_sec) as usize;
    let mut playback_mono = Vec::with_capacity(pre_samples + sweep.len() + post_samples);
    playback_mono.resize(pre_samples, 0.0_f32);
    playback_mono.extend_from_slice(&sweep);
    playback_mono.resize(pre_samples + sweep.len() + post_samples, 0.0_f32);

    let recorded = Arc::new(Mutex::new(Vec::<f32>::with_capacity(
        (in_sr as f64 * (total_sec + 0.5)) as usize,
    )));
    let latest_rms = Arc::new(Mutex::new(-90.0_f32));

    let rec_clone = Arc::clone(&recorded);
    let rms_clone = Arc::clone(&latest_rms);

    let in_stream_cfg: StreamConfig = in_cfg.clone().into();
    let in_stream = match in_cfg.sample_format() {
        SampleFormat::F32 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[f32], _| {
                    record_mono_chunk(data, in_channels, &rec_clone, &rms_clone);
                },
                |err| eprintln!("Input stream error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        SampleFormat::I16 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[i16], _| {
                    let f32s: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                    record_mono_chunk(&f32s, in_channels, &rec_clone, &rms_clone);
                },
                |err| eprintln!("Input stream error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        SampleFormat::I32 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[i32], _| {
                    let f32s: Vec<f32> = data.iter().map(|&s| s as f32 / 2_147_483_648.0).collect();
                    record_mono_chunk(&f32s, in_channels, &rec_clone, &rms_clone);
                },
                |err| eprintln!("Input stream error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        SampleFormat::U16 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[u16], _| {
                    let f32s: Vec<f32> =
                        data.iter().map(|&s| (s as f32 - 32768.0) / 32768.0).collect();
                    record_mono_chunk(&f32s, in_channels, &rec_clone, &rms_clone);
                },
                |err| eprintln!("Input stream error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        other => {
            return Err(format!("Unsupported input sample format: {other:?}"));
        }
    };

    let play_pos = Arc::new(Mutex::new(0usize));
    let play_buf = Arc::new(playback_mono);
    let play_pos_cb = Arc::clone(&play_pos);
    let play_buf_cb = Arc::clone(&play_buf);
    let ch_mode = config.channel_mode;

    let out_stream_cfg: StreamConfig = out_cfg.clone().into();
    let out_stream = match out_cfg.sample_format() {
        SampleFormat::F32 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [f32], _| {
                    write_output_chunk(data, out_channels, ch_mode, &play_buf_cb, &play_pos_cb);
                },
                |err| eprintln!("Output stream error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        SampleFormat::I16 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [i16], _| {
                    let mut tmp = vec![0.0_f32; data.len()];
                    write_output_chunk(&mut tmp, out_channels, ch_mode, &play_buf_cb, &play_pos_cb);
                    for (dst, &src) in data.iter_mut().zip(tmp.iter()) {
                        *dst = (src.clamp(-1.0, 1.0) * 32767.0) as i16;
                    }
                },
                |err| eprintln!("Output stream error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        SampleFormat::I32 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [i32], _| {
                    let mut tmp = vec![0.0_f32; data.len()];
                    write_output_chunk(&mut tmp, out_channels, ch_mode, &play_buf_cb, &play_pos_cb);
                    for (dst, &src) in data.iter_mut().zip(tmp.iter()) {
                        *dst = (src.clamp(-1.0, 1.0) * i32::MAX as f32) as i32;
                    }
                },
                |err| eprintln!("Output stream error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        SampleFormat::U16 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [u16], _| {
                    let mut tmp = vec![0.0_f32; data.len()];
                    write_output_chunk(&mut tmp, out_channels, ch_mode, &play_buf_cb, &play_pos_cb);
                    for (dst, &src) in data.iter_mut().zip(tmp.iter()) {
                        *dst = (src.clamp(-1.0, 1.0) * 32767.0 + 32768.0).clamp(0.0, 65535.0) as u16;
                    }
                },
                |err| eprintln!("Output stream error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        other => {
            return Err(format!("Unsupported output sample format: {other:?}"));
        }
    };

    // Ensure the system EQ backend has reloaded flat (0 dB) before playing sweep audio
    // (SoundSource on macOS relaunches in the background, so give it a bit more settle time).
    #[cfg(target_os = "macos")]
    thread::sleep(Duration::from_millis(1200));
    #[cfg(not(target_os = "macos"))]
    thread::sleep(Duration::from_millis(250));

    in_stream
        .play()
        .map_err(|e| format!("Failed to start input stream: {e}"))?;
    out_stream
        .play()
        .map_err(|e| format!("Failed to start output stream: {e}"))?;

    let started = Instant::now();
    while started.elapsed().as_secs_f64() < total_sec + 0.15 {
        if cancel.load(Ordering::Acquire) {
            let _ = out_stream.pause();
            let _ = in_stream.pause();
            drop(out_stream);
            drop(in_stream);
            return Err("Measurement cancelled".into());
        }
        let elapsed = started.elapsed().as_secs_f64();
        let frac = (elapsed / total_sec).clamp(0.0, 0.95) as f32;
        let rms = *latest_rms.lock().unwrap();
        let stage = if elapsed < pre_roll_sec {
            "Measuring ambient noise floor…".to_string()
        } else if elapsed < pre_roll_sec + config.duration_sec {
            format!("Sweeping 20 Hz → 20 kHz ({:.1}s)…", elapsed - pre_roll_sec)
        } else {
            "Capturing room decay…".to_string()
        };
        let _ = tx.send(MeasureEvent::Progress {
            fraction: frac,
            input_rms_dbfs: rms,
            stage,
        });
        thread::sleep(Duration::from_millis(50));
    }

    drop(out_stream);
    drop(in_stream);

    let _ = tx.send(MeasureEvent::Progress {
        fraction: 0.97,
        input_rms_dbfs: -90.0,
        stage: "Deconvolving impulse response & applying UMIK-1 calibration…".into(),
    });

    let mut raw_samples = recorded.lock().unwrap().clone();
    // If input and output sample rates differ (e.g. 48 kHz UMIK-1 vs 44.1 kHz Audient iD14),
    // resample using a 16-tap Hann-windowed sinc anti-aliasing kernel.
    if in_sr != out_sr && !raw_samples.is_empty() {
        raw_samples = resample_sinc(&raw_samples, in_sr, out_sr);
    }

    let result = deconvolve_sweep(
        &raw_samples,
        out_sr,
        config.duration_sec,
        20.0,
        20_000.0,
        config.calibration.as_ref(),
        config.label,
    )?;

    let _ = tx.send(MeasureEvent::Completed(result));
    Ok(())
}

#[derive(Debug, Clone)]
pub struct LiveMeterConfig {
    pub input_device: Option<String>,
    pub calibration: Option<CalibrationFile>,
}

#[derive(Debug, Clone)]
pub enum LiveMeterEvent {
    Reading(LiveSplReading),
    Failed(String),
}

/// Spawn a lightweight mic-only monitor streaming calibrated IEC 61672 Fast/Slow &
/// ISO 1996 / DIN 15905-5 Leq (Short 15 s & Long 30 min) SPL readings.
pub fn spawn_live_spl_meter(
    config: LiveMeterConfig,
    tx: Sender<LiveMeterEvent>,
    stop: Arc<AtomicBool>,
    reset: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        if let Err(err) = run_live_meter_blocking(config, &tx, &stop, &reset) {
            let _ = tx.send(LiveMeterEvent::Failed(err));
        }
    });
}

fn run_live_meter_blocking(
    config: LiveMeterConfig,
    tx: &Sender<LiveMeterEvent>,
    stop: &Arc<AtomicBool>,
    reset: &Arc<AtomicBool>,
) -> Result<(), String> {
    let host = cpal::default_host();
    let in_dev = find_input_device(&host, config.input_device.as_deref())
        .ok_or_else(|| "Kein Mikrofon (UMIK-1) für Live-Meter gefunden".to_string())?;
    let in_cfg = in_dev
        .default_input_config()
        .map_err(|e| format!("Failed to get input config: {e}"))?;
    let in_sr = in_cfg.sample_rate().0;
    let in_channels = in_cfg.channels() as usize;

    let max_ring = 8192usize;
    let ring = Arc::new(Mutex::new(Vec::<f32>::with_capacity(max_ring)));
    let dummy_rms = Arc::new(Mutex::new(-90.0_f32));
    let ring_cb = Arc::clone(&ring);
    let rms_cb = Arc::clone(&dummy_rms);

    let in_stream_cfg: StreamConfig = in_cfg.clone().into();
    let in_stream = match in_cfg.sample_format() {
        SampleFormat::F32 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[f32], _| {
                    record_mono_ring(data, in_channels, max_ring, &ring_cb, &rms_cb);
                },
                |err| eprintln!("Live meter input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open live meter input stream: {e}"))?,
        SampleFormat::I16 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[i16], _| {
                    let f32s: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                    record_mono_ring(&f32s, in_channels, max_ring, &ring_cb, &rms_cb);
                },
                |err| eprintln!("Live meter input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open live meter input stream: {e}"))?,
        SampleFormat::I32 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[i32], _| {
                    let f32s: Vec<f32> = data.iter().map(|&s| s as f32 / 2_147_483_648.0).collect();
                    record_mono_ring(&f32s, in_channels, max_ring, &ring_cb, &rms_cb);
                },
                |err| eprintln!("Live meter input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open live meter input stream: {e}"))?,
        SampleFormat::U16 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[u16], _| {
                    let f32s: Vec<f32> =
                        data.iter().map(|&s| (s as f32 - 32768.0) / 32768.0).collect();
                    record_mono_ring(&f32s, in_channels, max_ring, &ring_cb, &rms_cb);
                },
                |err| eprintln!("Live meter input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open live meter input stream: {e}"))?,
        other => {
            return Err(format!("Unsupported input sample format: {other:?}"));
        }
    };

    in_stream
        .play()
        .map_err(|e| format!("Failed to start live meter input stream: {e}"))?;

    let mut analyzer = LiveSplAnalyzer::new(in_sr, config.calibration.as_ref());
    let mut integrator = SplIntegrator::new(0.125);
    let mut last_sent: Option<LiveSplReading> = None;

    while !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(125));
        if reset.swap(false, Ordering::Relaxed) {
            integrator.reset();
            last_sent = None;
        }
        let snapshot = ring.lock().unwrap().clone();
        if snapshot.len() < 1024 {
            continue;
        }
        let frame = analyzer.analyze(&snapshot);
        let reading = integrator.push(frame);
        let changed = match last_sent {
            None => true,
            Some(prev) => {
                reading.elapsed_sec != prev.elapsed_sec
                    || (reading.dba_fast - prev.dba_fast).abs() >= 0.05
                    || (reading.dbb_fast - prev.dbb_fast).abs() >= 0.05
                    || (reading.dbc_fast - prev.dbc_fast).abs() >= 0.05
                    || (reading.dba_slow - prev.dba_slow).abs() >= 0.05
                    || (reading.dbb_slow - prev.dbb_slow).abs() >= 0.05
                    || (reading.dbc_slow - prev.dbc_slow).abs() >= 0.05
                    || (reading.laeq_short - prev.laeq_short).abs() >= 0.05
                    || (reading.laeq_long - prev.laeq_long).abs() >= 0.05
                    || (reading.lc_peak - prev.lc_peak).abs() >= 0.05
                    || (reading.rms_dbfs - prev.rms_dbfs).abs() >= 0.05
            }
        };
        if changed {
            last_sent = Some(reading);
            if tx.send(LiveMeterEvent::Reading(reading)).is_err() {
                break;
            }
        }
    }

    drop(in_stream);
    Ok(())
}

#[derive(Debug, Clone)]
pub struct LevelCheckConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub max_duration_sec: f64,
    pub level_dbfs: f64,
    pub channel_mode: OutputChannelMode,
    pub calibration: Option<CalibrationFile>,
}

#[derive(Debug, Clone)]
pub enum LevelCheckEvent {
    Level {
        reading: LiveSplReading,
        elapsed_sec: f32,
        max_sec: f32,
    },
    Finished,
    Failed(String),
}

/// Spawn a pre-measurement volume/level check playing continuous stationary band-limited
/// Pink Noise (20 Hz – 20 kHz) while streaming IEC 61672 calibrated SPL and dBFS levels.
pub fn spawn_level_check(
    config: LevelCheckConfig,
    tx: Sender<LevelCheckEvent>,
    stop_flag: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        if let Err(err) = run_level_check_blocking(config, &tx, &stop_flag) {
            let _ = tx.send(LevelCheckEvent::Failed(err));
        }
    });
}

fn run_level_check_blocking(
    config: LevelCheckConfig,
    tx: &Sender<LevelCheckEvent>,
    stop_flag: &Arc<AtomicBool>,
) -> Result<(), String> {
    if stop_flag.load(Ordering::Acquire) {
        let _ = tx.send(LevelCheckEvent::Finished);
        return Ok(());
    }
    let host = cpal::default_host();
    let in_dev = find_input_device(&host, config.input_device.as_deref())
        .ok_or_else(|| "Kein Mikrofon (UMIK-1) gefunden".to_string())?;
    let out_dev = find_output_device(&host, config.output_device.as_deref())
        .ok_or_else(|| "Kein Ausgabegerät gefunden".to_string())?;

    let in_cfg = in_dev
        .default_input_config()
        .map_err(|e| format!("Failed to get input config: {e}"))?;
    let out_cfg = out_dev
        .default_output_config()
        .map_err(|e| format!("Failed to get output config: {e}"))?;

    let in_sr = in_cfg.sample_rate().0;
    let out_sr = out_cfg.sample_rate().0;
    let in_channels = in_cfg.channels() as usize;
    let out_channels = out_cfg.channels() as usize;

    // Continuous stationary pink noise (zero periodic sweeping or breathing) for accurate SPL check
    let loop_samples = generate_pink_noise_loop(out_sr, 4.0, config.level_dbfs);

    let max_ring = 8192usize;
    let ring = Arc::new(Mutex::new(Vec::<f32>::with_capacity(max_ring)));
    let dummy_rms = Arc::new(Mutex::new(-90.0_f32));
    let ring_cb = Arc::clone(&ring);
    let rms_cb = Arc::clone(&dummy_rms);

    let in_stream_cfg: StreamConfig = in_cfg.clone().into();
    let in_stream = match in_cfg.sample_format() {
        SampleFormat::F32 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[f32], _| {
                    record_mono_ring(data, in_channels, max_ring, &ring_cb, &rms_cb);
                },
                |err| eprintln!("Level check input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        SampleFormat::I16 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[i16], _| {
                    let f32s: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                    record_mono_ring(&f32s, in_channels, max_ring, &ring_cb, &rms_cb);
                },
                |err| eprintln!("Level check input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        SampleFormat::I32 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[i32], _| {
                    let f32s: Vec<f32> = data.iter().map(|&s| s as f32 / 2_147_483_648.0).collect();
                    record_mono_ring(&f32s, in_channels, max_ring, &ring_cb, &rms_cb);
                },
                |err| eprintln!("Level check input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        SampleFormat::U16 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[u16], _| {
                    let f32s: Vec<f32> =
                        data.iter().map(|&s| (s as f32 - 32768.0) / 32768.0).collect();
                    record_mono_ring(&f32s, in_channels, max_ring, &ring_cb, &rms_cb);
                },
                |err| eprintln!("Level check input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        other => {
            return Err(format!("Unsupported input sample format: {other:?}"));
        }
    };

    let play_pos = Arc::new(Mutex::new(0usize));
    let play_buf = Arc::new(loop_samples);
    let play_pos_cb = Arc::clone(&play_pos);
    let play_buf_cb = Arc::clone(&play_buf);
    let stop_cb = Arc::clone(stop_flag);
    let ch_mode = config.channel_mode;

    let out_stream_cfg: StreamConfig = out_cfg.clone().into();
    let out_stream = match out_cfg.sample_format() {
        SampleFormat::F32 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [f32], _| {
                    write_output_loop_chunk(
                        data,
                        out_channels,
                        ch_mode,
                        &play_buf_cb,
                        &play_pos_cb,
                        &stop_cb,
                    );
                },
                |err| eprintln!("Level check output error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        SampleFormat::I16 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [i16], _| {
                    let mut tmp = vec![0.0_f32; data.len()];
                    write_output_loop_chunk(
                        &mut tmp,
                        out_channels,
                        ch_mode,
                        &play_buf_cb,
                        &play_pos_cb,
                        &stop_cb,
                    );
                    for (dst, &src) in data.iter_mut().zip(tmp.iter()) {
                        *dst = (src.clamp(-1.0, 1.0) * 32767.0) as i16;
                    }
                },
                |err| eprintln!("Level check output error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        SampleFormat::I32 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [i32], _| {
                    let mut tmp = vec![0.0_f32; data.len()];
                    write_output_loop_chunk(
                        &mut tmp,
                        out_channels,
                        ch_mode,
                        &play_buf_cb,
                        &play_pos_cb,
                        &stop_cb,
                    );
                    for (dst, &src) in data.iter_mut().zip(tmp.iter()) {
                        *dst = (src.clamp(-1.0, 1.0) * i32::MAX as f32) as i32;
                    }
                },
                |err| eprintln!("Level check output error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        SampleFormat::U16 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [u16], _| {
                    let mut tmp = vec![0.0_f32; data.len()];
                    write_output_loop_chunk(
                        &mut tmp,
                        out_channels,
                        ch_mode,
                        &play_buf_cb,
                        &play_pos_cb,
                        &stop_cb,
                    );
                    for (dst, &src) in data.iter_mut().zip(tmp.iter()) {
                        *dst = (src.clamp(-1.0, 1.0) * 32767.0 + 32768.0).clamp(0.0, 65535.0) as u16;
                    }
                },
                |err| eprintln!("Level check output error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        other => {
            return Err(format!("Unsupported output sample format: {other:?}"));
        }
    };

    // Wait briefly for the EQ backend to settle on Flat 0 dB before emitting test noise
    if wait_or_stop(Duration::from_millis(250), stop_flag) {
        drop(out_stream);
        drop(in_stream);
        let _ = tx.send(LevelCheckEvent::Finished);
        return Ok(());
    }

    in_stream
        .play()
        .map_err(|e| format!("Failed to start input stream: {e}"))?;
    out_stream
        .play()
        .map_err(|e| format!("Failed to start output stream: {e}"))?;

    let mut analyzer = LiveSplAnalyzer::new(in_sr, config.calibration.as_ref());
    let mut integrator = SplIntegrator::new(0.080);
    let started = Instant::now();
    let max_sec = config.max_duration_sec.max(5.0);
    let mut last_send = Instant::now();
    while !stop_flag.load(Ordering::Acquire) && started.elapsed().as_secs_f64() < max_sec {
        if wait_or_stop(Duration::from_millis(80), stop_flag) {
            break;
        }
        if last_send.elapsed() < Duration::from_millis(70) {
            continue;
        }
        last_send = Instant::now();
        let snapshot = ring.lock().unwrap().clone();
        if snapshot.len() < 1024 {
            continue;
        }
        let frame = analyzer.analyze(&snapshot);
        let reading = integrator.push(frame);
        let _ = tx.send(LevelCheckEvent::Level {
            reading,
            elapsed_sec: started.elapsed().as_secs_f64() as f32,
            max_sec: max_sec as f32,
        });
    }

    let _ = out_stream.pause();
    let _ = in_stream.pause();
    drop(out_stream);
    drop(in_stream);
    let _ = tx.send(LevelCheckEvent::Finished);
    Ok(())
}

#[derive(Debug, Clone)]
pub struct TruePlayConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub max_duration_sec: f64,
    pub level_dbfs: f64,
    pub channel_mode: OutputChannelMode,
    pub calibration: Option<CalibrationFile>,
}

#[derive(Debug, Clone)]
pub enum TruePlayEvent {
    Frame {
        elapsed_sec: f32,
        max_sec: f32,
        frames_captured: usize,
        stability_pct: f32,
        rms_dbfs: f32,
        live_response: FrequencyResponse,
    },
    Completed {
        result: MeasurementResult,
        frames_captured: usize,
    },
    Failed(String),
}

/// Spawn a continuous TruePlay-style spatial room-scan worker.
pub fn spawn_trueplay_scan(
    config: TruePlayConfig,
    tx: Sender<TruePlayEvent>,
    stop_flag: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        if let Err(err) = run_trueplay_blocking(config, &tx, &stop_flag) {
            let _ = tx.send(TruePlayEvent::Failed(err));
        }
    });
}

fn run_trueplay_blocking(
    config: TruePlayConfig,
    tx: &Sender<TruePlayEvent>,
    stop_flag: &Arc<AtomicBool>,
) -> Result<(), String> {
    let host = cpal::default_host();
    let in_dev = find_input_device(&host, config.input_device.as_deref())
        .ok_or_else(|| "No audio input device (UMIK-1) found".to_string())?;
    let out_dev = find_output_device(&host, config.output_device.as_deref())
        .ok_or_else(|| "No audio output device found".to_string())?;

    let in_cfg = in_dev
        .default_input_config()
        .map_err(|e| format!("Failed to get input config: {e}"))?;
    let out_cfg = out_dev
        .default_output_config()
        .map_err(|e| format!("Failed to get output config: {e}"))?;

    let in_sr = in_cfg.sample_rate().0;
    let out_sr = out_cfg.sample_rate().0;
    let in_channels = in_cfg.channels() as usize;
    let out_channels = out_cfg.channels() as usize;

    let (loop_samples, ref_power_grid) =
        generate_trueplay_loop(out_sr, 4.0, config.level_dbfs);
    let mut acc = TruePlayAccumulator::new(out_sr, ref_power_grid);

    let max_ring = ((in_sr as f64) * 2.0) as usize;
    let recorded = Arc::new(Mutex::new(Vec::<f32>::with_capacity(max_ring)));
    let latest_rms = Arc::new(Mutex::new(-90.0_f32));
    let rec_clone = Arc::clone(&recorded);
    let rms_clone = Arc::clone(&latest_rms);

    let in_stream_cfg: StreamConfig = in_cfg.clone().into();
    let in_stream = match in_cfg.sample_format() {
        SampleFormat::F32 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[f32], _| {
                    record_mono_ring(data, in_channels, max_ring, &rec_clone, &rms_clone);
                },
                |err| eprintln!("TruePlay input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        SampleFormat::I16 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[i16], _| {
                    let f32s: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                    record_mono_ring(&f32s, in_channels, max_ring, &rec_clone, &rms_clone);
                },
                |err| eprintln!("TruePlay input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        SampleFormat::I32 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[i32], _| {
                    let f32s: Vec<f32> = data.iter().map(|&s| s as f32 / 2_147_483_648.0).collect();
                    record_mono_ring(&f32s, in_channels, max_ring, &rec_clone, &rms_clone);
                },
                |err| eprintln!("TruePlay input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        SampleFormat::U16 => in_dev
            .build_input_stream(
                &in_stream_cfg,
                move |data: &[u16], _| {
                    let f32s: Vec<f32> =
                        data.iter().map(|&s| (s as f32 - 32768.0) / 32768.0).collect();
                    record_mono_ring(&f32s, in_channels, max_ring, &rec_clone, &rms_clone);
                },
                |err| eprintln!("TruePlay input error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open input stream: {e}"))?,
        other => {
            return Err(format!("Unsupported input sample format: {other:?}"));
        }
    };

    let play_pos = Arc::new(Mutex::new(0usize));
    let play_buf = Arc::new(loop_samples);
    let play_pos_cb = Arc::clone(&play_pos);
    let play_buf_cb = Arc::clone(&play_buf);
    let stop_cb = Arc::clone(stop_flag);
    let ch_mode = config.channel_mode;

    let out_stream_cfg: StreamConfig = out_cfg.clone().into();
    let out_stream = match out_cfg.sample_format() {
        SampleFormat::F32 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [f32], _| {
                    write_output_loop_chunk(
                        data,
                        out_channels,
                        ch_mode,
                        &play_buf_cb,
                        &play_pos_cb,
                        &stop_cb,
                    );
                },
                |err| eprintln!("TruePlay output error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        SampleFormat::I16 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [i16], _| {
                    let mut tmp = vec![0.0_f32; data.len()];
                    write_output_loop_chunk(
                        &mut tmp,
                        out_channels,
                        ch_mode,
                        &play_buf_cb,
                        &play_pos_cb,
                        &stop_cb,
                    );
                    for (dst, &src) in data.iter_mut().zip(tmp.iter()) {
                        *dst = (src.clamp(-1.0, 1.0) * 32767.0) as i16;
                    }
                },
                |err| eprintln!("TruePlay output error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        SampleFormat::I32 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [i32], _| {
                    let mut tmp = vec![0.0_f32; data.len()];
                    write_output_loop_chunk(
                        &mut tmp,
                        out_channels,
                        ch_mode,
                        &play_buf_cb,
                        &play_pos_cb,
                        &stop_cb,
                    );
                    for (dst, &src) in data.iter_mut().zip(tmp.iter()) {
                        *dst = (src.clamp(-1.0, 1.0) * i32::MAX as f32) as i32;
                    }
                },
                |err| eprintln!("TruePlay output error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        SampleFormat::U16 => out_dev
            .build_output_stream(
                &out_stream_cfg,
                move |data: &mut [u16], _| {
                    let mut tmp = vec![0.0_f32; data.len()];
                    write_output_loop_chunk(
                        &mut tmp,
                        out_channels,
                        ch_mode,
                        &play_buf_cb,
                        &play_pos_cb,
                        &stop_cb,
                    );
                    for (dst, &src) in data.iter_mut().zip(tmp.iter()) {
                        *dst = (src.clamp(-1.0, 1.0) * 32767.0 + 32768.0).clamp(0.0, 65535.0) as u16;
                    }
                },
                |err| eprintln!("TruePlay output error: {err}"),
                None,
            )
            .map_err(|e| format!("Failed to open output stream: {e}"))?,
        other => {
            return Err(format!("Unsupported output sample format: {other:?}"));
        }
    };

    // Ensure the system EQ backend has reloaded Flat 0 dB before playing test audio
    if wait_or_stop(Duration::from_millis(250), stop_flag) {
        drop(out_stream);
        drop(in_stream);
        return Ok(());
    }

    in_stream
        .play()
        .map_err(|e| format!("Failed to start input stream: {e}"))?;
    out_stream
        .play()
        .map_err(|e| format!("Failed to start output stream: {e}"))?;

    let started = Instant::now();
    let mut last_resp: Option<FrequencyResponse> = None;
    let max_sec = config.max_duration_sec.max(3.0);

    while !stop_flag.load(Ordering::Acquire) && started.elapsed().as_secs_f64() < max_sec {
        if wait_or_stop(Duration::from_millis(180), stop_flag) {
            break;
        }
        let elapsed = started.elapsed().as_secs_f64() as f32;
        let rms = *latest_rms.lock().unwrap();

        let snapshot = recorded.lock().unwrap().clone();
        if snapshot.is_empty() {
            continue;
        }
        let samples = if in_sr != out_sr {
            // Only resample the trailing slice needed for `acc.fft_len` plus 32 guard samples
            let needed_in =
                ((acc.fft_len as f64) * (in_sr as f64 / out_sr as f64)).ceil() as usize + 32;
            let start = snapshot.len().saturating_sub(needed_in);
            resample_sinc(&snapshot[start..], in_sr, out_sr)
        } else {
            snapshot
        };
        if samples.len() >= acc.fft_len {
            if let Some(live_response) = acc.push_frame(&samples, config.calibration.as_ref()) {
                last_resp = Some(live_response.clone());
                let _ = tx.send(TruePlayEvent::Frame {
                    elapsed_sec: elapsed,
                    max_sec: max_sec as f32,
                    frames_captured: acc.frames_captured,
                    stability_pct: acc.stability_pct,
                    rms_dbfs: rms,
                    live_response,
                });
            }
        }
    }

    let _ = out_stream.pause();
    let _ = in_stream.pause();
    drop(out_stream);
    drop(in_stream);

    if acc.frames_captured >= 3 {
        if let Some(resp) = last_resp {
            let result = MeasurementResult {
                raw_response: resp,
                sample_rate: out_sr,
                latency_ms: 0.0,
                peak_snr_db: 40.0,
                calibration_used: config.calibration.map(|c| c.display_name),
                is_simulated: false,
            };
            let _ = tx.send(TruePlayEvent::Completed {
                result,
                frames_captured: acc.frames_captured,
            });
            return Ok(());
        }
    }

    Err(format!(
        "Too few valid TruePlay frames captured ({}) — check UMIK-1 level and try again.",
        acc.frames_captured
    ))
}

fn record_mono_ring(
    data: &[f32],
    channels: usize,
    max_len: usize,
    rec: &Arc<Mutex<Vec<f32>>>,
    rms_out: &Arc<Mutex<f32>>,
) {
    let ch = channels.max(1);
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    if let Ok(mut buf) = rec.lock() {
        for frame in data.chunks(ch) {
            let s = frame[0];
            buf.push(s);
            sum_sq += (s as f64) * (s as f64);
            count += 1;
        }
        if buf.len() > max_len {
            let drop_n = buf.len() - max_len;
            buf.drain(0..drop_n);
        }
    }
    if count > 0 {
        let rms = (sum_sq / count as f64).sqrt().max(1e-6);
        let db = (20.0 * rms.log10()) as f32;
        if let Ok(mut r) = rms_out.lock() {
            *r = db;
        }
    }
}

fn wait_or_stop(duration: Duration, stop_flag: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if stop_flag.load(Ordering::Acquire) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let step = (deadline - now).min(Duration::from_millis(15));
        thread::sleep(step);
    }
}

fn write_output_loop_chunk(
    data: &mut [f32],
    channels: usize,
    mode: OutputChannelMode,
    buf: &Arc<Vec<f32>>,
    pos: &Arc<Mutex<usize>>,
    stop_flag: &AtomicBool,
) {
    let ch = channels.max(1);
    if stop_flag.load(Ordering::Acquire) || buf.is_empty() {
        data.fill(0.0);
        return;
    }
    let mut idx = pos.lock().unwrap();
    for frame in data.chunks_mut(ch) {
        let sample = buf[*idx % buf.len()];
        *idx = (*idx + 1) % buf.len();
        for (c, out) in frame.iter_mut().enumerate() {
            *out = match mode {
                OutputChannelMode::Stereo => {
                    if c < 2 { sample } else { 0.0 }
                }
                OutputChannelMode::Left => {
                    if c == 0 { sample } else { 0.0 }
                }
                OutputChannelMode::Right => {
                    if c == 1 { sample } else { 0.0 }
                }
            };
        }
    }
}

fn record_mono_chunk(
    data: &[f32],
    channels: usize,
    rec: &Arc<Mutex<Vec<f32>>>,
    rms_out: &Arc<Mutex<f32>>,
) {
    let ch = channels.max(1);
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    if let Ok(mut buf) = rec.lock() {
        for frame in data.chunks(ch) {
            // UMIK-1 is mono (or duplicated on L/R), take channel 0
            let s = frame[0];
            buf.push(s);
            sum_sq += (s as f64) * (s as f64);
            count += 1;
        }
    }
    if count > 0 {
        let rms = (sum_sq / count as f64).sqrt().max(1e-6);
        let db = (20.0 * rms.log10()) as f32;
        if let Ok(mut r) = rms_out.lock() {
            *r = db;
        }
    }
}

fn write_output_chunk(
    data: &mut [f32],
    channels: usize,
    mode: OutputChannelMode,
    buf: &Arc<Vec<f32>>,
    pos: &Arc<Mutex<usize>>,
) {
    let ch = channels.max(1);
    let mut idx = pos.lock().unwrap();
    for frame in data.chunks_mut(ch) {
        let sample = if *idx < buf.len() {
            let s = buf[*idx];
            *idx += 1;
            s
        } else {
            0.0
        };
        for (c, out) in frame.iter_mut().enumerate() {
            *out = match mode {
                OutputChannelMode::Stereo => {
                    if c < 2 { sample } else { 0.0 }
                }
                OutputChannelMode::Left => {
                    if c == 0 { sample } else { 0.0 }
                }
                OutputChannelMode::Right => {
                    if c == 1 { sample } else { 0.0 }
                }
            };
        }
    }
}

/// High-quality 16-tap Hann-windowed sinc anti-aliasing resampler.
/// Preserves high-frequency response up to 18 kHz (unlike linear interpolation which
/// introduces severe sinc² HF droop when resampling 48 kHz UMIK-1 ↔ 44.1 kHz interfaces).
fn resample_sinc(input: &[f32], src_sr: u32, dst_sr: u32) -> Vec<f32> {
    if src_sr == dst_sr || input.len() < 2 {
        return input.to_vec();
    }
    let ratio = src_sr as f64 / dst_sr as f64;
    let out_len = ((input.len() as f64) / ratio).round() as usize;
    let half_width: isize = 8; // 16-tap kernel
    let fc = 0.94 * (dst_sr as f64 / src_sr as f64).min(1.0);
    let pi = std::f64::consts::PI;
    let len_isize = input.len() as isize;

    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let center = i as f64 * ratio;
        let base = center.floor() as isize;
        let mut acc = 0.0_f64;
        let mut wsum = 0.0_f64;

        for k in (1 - half_width)..=half_width {
            let idx = base + k;
            if idx < 0 || idx >= len_isize {
                continue;
            }
            let x = center - idx as f64;
            if x.abs() >= half_width as f64 {
                continue;
            }
            let arg = fc * x;
            let sinc = if arg.abs() < 1e-8 {
                1.0
            } else {
                (pi * arg).sin() / (pi * arg)
            };
            // Symmetric Hann window centered on x = 0 over [-half_width, +half_width]
            let win = 0.5 * (1.0 + (pi * x / half_width as f64).cos());
            let w = sinc * win;
            acc += input[idx as usize] as f64 * w;
            wsum += w;
        }

        let sample = if wsum.abs() > 1e-12 { acc / wsum } else { 0.0 };
        out.push(sample as f32);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sinc_resampler_preserves_high_freq_sine_48k_to_44k1() {
        let src_sr = 48_000_u32;
        let dst_sr = 44_100_u32;
        let freq = 16_000.0_f64;
        let n = 4800usize; // 100 ms
        let input: Vec<f32> = (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / src_sr as f64).sin() as f32)
            .collect();

        let output = resample_sinc(&input, src_sr, dst_sr);
        assert!(output.len() > 4000);

        // Compare steady-state RMS (skipping 64 edge samples on each end)
        let trim = 64;
        let in_rms = (input[trim..input.len() - trim]
            .iter()
            .map(|&v| (v as f64) * (v as f64))
            .sum::<f64>()
            / (input.len() - 2 * trim) as f64)
            .sqrt();
        let out_rms = (output[trim..output.len() - trim]
            .iter()
            .map(|&v| (v as f64) * (v as f64))
            .sum::<f64>()
            / (output.len() - 2 * trim) as f64)
            .sqrt();
        let diff_db = 20.0 * (out_rms / in_rms).log10();
        assert!(
            diff_db.abs() < 0.25,
            "Expected 16 kHz sine 48k -> 44.1k amplitude within ±0.25 dB, got {diff_db:+.3} dB"
        );
    }
}
