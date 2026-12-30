use std::collections::VecDeque;
use std::f64::consts::PI;

use rustfft::num_complex::Complex;
use rustfft::FftPlanner;

use crate::calibration::CalibrationFile;

pub const GRID_MIN_HZ: f64 = 20.0;
pub const GRID_MAX_HZ: f64 = 20_000.0;
pub const GRID_POINTS: usize = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmoothingMode {
    Var,
    Oct1_12,
    Oct1_6,
    Oct1_3,
    None,
}

impl SmoothingMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Var => "VAR (REW)",
            Self::Oct1_12 => "1/12 Oct",
            Self::Oct1_6 => "1/6 Oct",
            Self::Oct1_3 => "1/3 Oct",
            Self::None => "Raw",
        }
    }

    pub const ALL: [Self; 5] = [
        Self::Var,
        Self::Oct1_12,
        Self::Oct1_6,
        Self::Oct1_3,
        Self::None,
    ];
}

#[derive(Debug, Clone)]
pub struct FrequencyResponse {
    pub freqs: Vec<f64>,
    pub spl_db: Vec<f64>,
    pub label: String,
}

impl FrequencyResponse {
    pub fn log_grid() -> Vec<f64> {
        let log_min = GRID_MIN_HZ.ln();
        let log_max = GRID_MAX_HZ.ln();
        (0..GRID_POINTS)
            .map(|i| {
                let t = i as f64 / (GRID_POINTS - 1) as f64;
                (log_min + t * (log_max - log_min)).exp()
            })
            .collect()
    }

    pub fn mean_db_in_range(&self, f_lo: f64, f_hi: f64) -> f64 {
        let mut sum = 0.0;
        let mut count = 0usize;
        for (&f, &db) in self.freqs.iter().zip(self.spl_db.iter()) {
            if f >= f_lo && f <= f_hi && db.is_finite() {
                sum += db;
                count += 1;
            }
        }
        if count > 0 {
            sum / count as f64
        } else {
            0.0
        }
    }

    pub fn smoothed(&self, mode: SmoothingMode) -> Self {
        if mode == SmoothingMode::None || self.freqs.len() < 2 {
            return self.clone();
        }
        let n = self.freqs.len();
        let log_f: Vec<f64> = self.freqs.iter().map(|&f| f.max(1.0).ln()).collect();
        let power: Vec<f64> = self
            .spl_db
            .iter()
            .map(|&db| 10.0_f64.powf(db / 10.0))
            .collect();

        // Helper: interpolate linear power at an arbitrary log-frequency point
        let sample_power = |lf: f64| -> f64 {
            if lf <= log_f[0] {
                return power[0];
            }
            if lf >= log_f[n - 1] {
                return power[n - 1];
            }
            let idx = log_f.partition_point(|&x| x < lf);
            let i0 = idx.saturating_sub(1);
            let i1 = idx.min(n - 1);
            if i0 == i1 {
                return power[i0];
            }
            let span = (log_f[i1] - log_f[i0]).max(1e-12);
            let t = ((lf - log_f[i0]) / span).clamp(0.0, 1.0);
            power[i0] * (1.0 - t) + power[i1] * t
        };

        let mut out = vec![0.0; n];
        for i in 0..n {
            let fc = self.freqs[i];
            let frac_oct = match mode {
                SmoothingMode::Var => {
                    // REW-style variable smoothing: 1/48 oct <= 100 Hz, smoothly widening to 1/6 oct >= 1000 Hz
                    if fc <= 100.0 {
                        1.0 / 48.0
                    } else if fc >= 1000.0 {
                        1.0 / 6.0
                    } else {
                        let t = (fc.ln() - 100.0_f64.ln()) / (1000.0_f64.ln() - 100.0_f64.ln());
                        (1.0 / 48.0) + t * ((1.0 / 6.0) - (1.0 / 48.0))
                    }
                }
                SmoothingMode::Oct1_12 => 1.0 / 12.0,
                SmoothingMode::Oct1_6 => 1.0 / 6.0,
                SmoothingMode::Oct1_3 => 1.0 / 3.0,
                SmoothingMode::None => 0.0,
            };

            let half_span = (2.0_f64.powf(frac_oct * 0.5)).ln().max(1e-6);
            // Continuous sub-grid Hann integration guarantees smooth, non-degenerate smoothing
            // even when frac_oct (e.g. 1/48 or 1/12 oct) is narrower than the 240-pt grid step.
            let grid_step = (log_f[n - 1] - log_f[0]) / (n - 1) as f64;
            let approx_bins = ((2.0 * half_span) / grid_step.max(1e-6)).ceil() as usize;
            let steps = (approx_bins * 2 + 1).max(11).min(65);
            let center_lf = log_f[i];

            let mut w_sum = 0.0;
            let mut p_sum = 0.0;
            for s in 0..steps {
                let u = -1.0 + 2.0 * (s as f64 + 0.5) / steps as f64; // (-1, 1)
                let w = 0.5 * (1.0 + (PI * u).cos());
                let lf = center_lf + u * half_span;
                p_sum += w * sample_power(lf);
                w_sum += w;
            }
            out[i] = if w_sum > 0.0 && p_sum > 0.0 {
                10.0 * (p_sum / w_sum).log10()
            } else {
                self.spl_db[i]
            };
        }

        Self {
            freqs: self.freqs.clone(),
            spl_db: out,
            label: format!("{} ({})", self.label, mode.label()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MeasurementResult {
    pub raw_response: FrequencyResponse,
    pub sample_rate: u32,
    #[allow(dead_code)]
    pub latency_ms: f64,
    pub peak_snr_db: f64,
    #[allow(dead_code)]
    pub calibration_used: Option<String>,
    #[allow(dead_code)]
    pub is_simulated: bool,
}

/// Exact IEC 61672-1 A-weighting filter response in dB (normalized so `1000 Hz == 0.0 dB`).
pub fn iec_a_weighting_db(f: f64) -> f64 {
    fn ra(freq: f64) -> f64 {
        let f2 = freq * freq;
        let num = 12194.0_f64.powi(2) * f2 * f2;
        let den = (f2 + 20.6_f64.powi(2))
            * ((f2 + 107.7_f64.powi(2)) * (f2 + 737.9_f64.powi(2))).sqrt()
            * (f2 + 12194.0_f64.powi(2));
        num / den.max(1e-30)
    }
    let f = f.max(1.0);
    20.0 * (ra(f) / ra(1000.0)).max(1e-18).log10()
}

/// Exact ANSI/IEC B-weighting filter response in dB (normalized so `1000 Hz == 0.0 dB`).
pub fn iec_b_weighting_db(f: f64) -> f64 {
    fn rb(freq: f64) -> f64 {
        let f2 = freq * freq;
        let num = 12194.0_f64.powi(2) * f2 * freq;
        let den = (f2 + 20.6_f64.powi(2))
            * (f2 + 158.5_f64.powi(2)).sqrt()
            * (f2 + 12194.0_f64.powi(2));
        num / den.max(1e-30)
    }
    let f = f.max(1.0);
    20.0 * (rb(f) / rb(1000.0)).max(1e-18).log10()
}

/// Exact IEC 61672-1 C-weighting filter response in dB (normalized so `1000 Hz == 0.0 dB`).
pub fn iec_c_weighting_db(f: f64) -> f64 {
    fn rc(freq: f64) -> f64 {
        let f2 = freq * freq;
        let num = 12194.0_f64.powi(2) * f2;
        let den = (f2 + 20.6_f64.powi(2)) * (f2 + 12194.0_f64.powi(2));
        num / den.max(1e-30)
    }
    let f = f.max(1.0);
    20.0 * (rc(f) / rc(1000.0)).max(1e-18).log10()
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LiveSplReading {
    pub rms_dbfs: f32,
    pub peak_dbfs: f32,
    /// IEC 61672-1 Fast (125 ms — "Kurz")
    pub dba_fast: f32,
    pub dbb_fast: f32,
    pub dbc_fast: f32,
    /// IEC 61672-1 Slow (1000 ms — "Lang")
    pub dba_slow: f32,
    pub dbb_slow: f32,
    pub dbc_slow: f32,
    /// ISO 1996 / DIN 15905-5 Short-term Leq (15 s energy average)
    pub laeq_short: f32,
    pub lbeq_short: f32,
    pub lceq_short: f32,
    /// ISO 1996 / DIN 15905-5 Long-term Leq (up to 30 min club norm energy average)
    pub laeq_long: f32,
    pub lbeq_long: f32,
    pub lceq_long: f32,
    /// Calibrated C-weighted / wideband peak hold (DIN 15905-5 LCpeak)
    pub lc_peak: f32,
    /// Elapsed integration duration in seconds
    pub elapsed_sec: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct RawSplFrame {
    pub rms_dbfs: f32,
    pub peak_dbfs: f32,
    /// Linear calibrated SPL energy `10^(L_spl / 10)` for A, B, C weightings
    pub energy_a: f64,
    pub energy_b: f64,
    pub energy_c: f64,
    pub lc_peak_inst: f32,
}

/// IEC 61672-1 Fast (125 ms) / Slow (1000 ms) + ISO 1996 / DIN 15905-5 Leq (Short 15 s & Long 30 min)
/// sound level integrator operating strictly in the linear sound-energy domain.
pub struct SplIntegrator {
    dt_sec: f64,
    alpha_fast: f64,
    alpha_slow: f64,
    fast_a: f64,
    fast_b: f64,
    fast_c: f64,
    slow_a: f64,
    slow_b: f64,
    slow_c: f64,
    rms_dbfs: f32,
    peak_dbfs: f32,
    lc_peak: f32,
    short_cap: usize,
    long_cap: usize,
    short_buf: VecDeque<(f64, f64, f64)>,
    long_buf: VecDeque<(f64, f64, f64)>,
    short_sum: (f64, f64, f64),
    long_sum: (f64, f64, f64),
    initialized: bool,
    frames: usize,
}

impl SplIntegrator {
    pub fn new(dt_sec: f64) -> Self {
        let dt = dt_sec.max(0.01);
        let alpha_fast = 1.0 - (-dt / 0.125).exp();
        let alpha_slow = 1.0 - (-dt / 1.000).exp();
        let short_cap = (15.0 / dt).round().max(1.0) as usize;
        let long_cap = (1800.0 / dt).round().max(1.0) as usize; // 30 min DIN 15905-5 window
        Self {
            dt_sec: dt,
            alpha_fast,
            alpha_slow,
            fast_a: 0.0,
            fast_b: 0.0,
            fast_c: 0.0,
            slow_a: 0.0,
            slow_b: 0.0,
            slow_c: 0.0,
            rms_dbfs: -90.0,
            peak_dbfs: -90.0,
            lc_peak: 20.0,
            short_cap,
            long_cap,
            short_buf: VecDeque::with_capacity(short_cap + 1),
            long_buf: VecDeque::with_capacity(long_cap.min(2048)),
            short_sum: (0.0, 0.0, 0.0),
            long_sum: (0.0, 0.0, 0.0),
            initialized: false,
            frames: 0,
        }
    }

    pub fn reset(&mut self) {
        self.short_buf.clear();
        self.long_buf.clear();
        self.short_sum = (0.0, 0.0, 0.0);
        self.long_sum = (0.0, 0.0, 0.0);
        self.lc_peak = 20.0;
        self.frames = 0;
        self.initialized = false;
    }

    pub fn push(&mut self, frame: RawSplFrame) -> LiveSplReading {
        if !self.initialized {
            self.fast_a = frame.energy_a;
            self.fast_b = frame.energy_b;
            self.fast_c = frame.energy_c;
            self.slow_a = frame.energy_a;
            self.slow_b = frame.energy_b;
            self.slow_c = frame.energy_c;
            self.rms_dbfs = frame.rms_dbfs;
            self.peak_dbfs = frame.peak_dbfs;
            self.lc_peak = frame.lc_peak_inst;
            self.initialized = true;
        } else {
            self.fast_a += self.alpha_fast * (frame.energy_a - self.fast_a);
            self.fast_b += self.alpha_fast * (frame.energy_b - self.fast_b);
            self.fast_c += self.alpha_fast * (frame.energy_c - self.fast_c);

            self.slow_a += self.alpha_slow * (frame.energy_a - self.slow_a);
            self.slow_b += self.alpha_slow * (frame.energy_b - self.slow_b);
            self.slow_c += self.alpha_slow * (frame.energy_c - self.slow_c);

            self.rms_dbfs += self.alpha_fast as f32 * (frame.rms_dbfs - self.rms_dbfs);
            self.peak_dbfs = frame.peak_dbfs.max(self.peak_dbfs - 1.2);
            self.lc_peak = self.lc_peak.max(frame.lc_peak_inst);
        }

        let tuple = (frame.energy_a, frame.energy_b, frame.energy_c);
        self.short_buf.push_back(tuple);
        self.short_sum.0 += tuple.0;
        self.short_sum.1 += tuple.1;
        self.short_sum.2 += tuple.2;
        if self.short_buf.len() > self.short_cap {
            if let Some(old) = self.short_buf.pop_front() {
                self.short_sum.0 = (self.short_sum.0 - old.0).max(0.0);
                self.short_sum.1 = (self.short_sum.1 - old.1).max(0.0);
                self.short_sum.2 = (self.short_sum.2 - old.2).max(0.0);
            }
        }

        self.long_buf.push_back(tuple);
        self.long_sum.0 += tuple.0;
        self.long_sum.1 += tuple.1;
        self.long_sum.2 += tuple.2;
        if self.long_buf.len() > self.long_cap {
            if let Some(old) = self.long_buf.pop_front() {
                self.long_sum.0 = (self.long_sum.0 - old.0).max(0.0);
                self.long_sum.1 = (self.long_sum.1 - old.1).max(0.0);
                self.long_sum.2 = (self.long_sum.2 - old.2).max(0.0);
            }
        }

        self.frames += 1;
        let sn = self.short_buf.len().max(1) as f64;
        let ln = self.long_buf.len().max(1) as f64;
        let to_db = |e: f64| -> f32 { (10.0 * e.max(100.0).log10()).max(20.0) as f32 };

        LiveSplReading {
            rms_dbfs: self.rms_dbfs,
            peak_dbfs: self.peak_dbfs,
            dba_fast: to_db(self.fast_a),
            dbb_fast: to_db(self.fast_b),
            dbc_fast: to_db(self.fast_c),
            dba_slow: to_db(self.slow_a),
            dbb_slow: to_db(self.slow_b),
            dbc_slow: to_db(self.slow_c),
            laeq_short: to_db(self.short_sum.0 / sn),
            lbeq_short: to_db(self.short_sum.1 / sn),
            lceq_short: to_db(self.short_sum.2 / sn),
            laeq_long: to_db(self.long_sum.0 / ln),
            lbeq_long: to_db(self.long_sum.1 / ln),
            lceq_long: to_db(self.long_sum.2 / ln),
            lc_peak: self.lc_peak,
            elapsed_sec: (self.frames as f64 * self.dt_sec).floor() as u32,
        }
    }
}

/// Precomputed zero-allocation FFT analyzer for live IEC 61672-1 A/B/C-weighted SPL frames.
pub struct LiveSplAnalyzer {
    n: usize,
    fft: std::sync::Arc<dyn rustfft::Fft<f64>>,
    window: Vec<f64>,
    norm_factor: f64,
    buf: Vec<Complex<f64>>,
    bin_w_a: Vec<f64>,
    bin_w_b: Vec<f64>,
    bin_w_c: Vec<f64>,
    spl_offset: f64,
}

impl LiveSplAnalyzer {
    pub fn new(sample_rate: u32, calibration: Option<&CalibrationFile>) -> Self {
        let n = 4096usize;
        let mut planner = FftPlanner::<f64>::new();
        let fft = planner.plan_fft_forward(n);

        let denom = (n.saturating_sub(1)).max(1) as f64;
        let mut window = Vec::with_capacity(n);
        let mut win_sq_sum = 0.0_f64;
        for i in 0..n {
            let w = 0.5 * (1.0 - (2.0 * PI * i as f64 / denom).cos());
            window.push(w);
            win_sq_sum += w * w;
        }
        let norm_factor = (n as f64 * win_sq_sum).max(1e-18);

        let bin_hz = sample_rate as f64 / n as f64;
        let nyquist_bins = n / 2;
        let mut bin_w_a = vec![0.0_f64; nyquist_bins];
        let mut bin_w_b = vec![0.0_f64; nyquist_bins];
        let mut bin_w_c = vec![0.0_f64; nyquist_bins];

        for k in 1..nyquist_bins {
            let f = k as f64 * bin_hz;
            if !(20.0..=20_000.0).contains(&f) {
                continue;
            }
            let cal_db = calibration.map(|c| c.correction_db(f)).unwrap_or(0.0);
            let cal_pow = 10.0_f64.powf(cal_db / 10.0);
            let base = (2.0 / norm_factor) * cal_pow;
            bin_w_a[k] = base * 10.0_f64.powf(iec_a_weighting_db(f) / 10.0);
            bin_w_b[k] = base * 10.0_f64.powf(iec_b_weighting_db(f) / 10.0);
            bin_w_c[k] = base * 10.0_f64.powf(iec_c_weighting_db(f) / 10.0);
        }

        // miniDSP UMIK-1 reference: 0 dBFS ≈ 120 dB SPL + sens_factor_db
        let spl_offset = 120.0 + calibration.map(|c| c.sens_factor_db).unwrap_or(0.0);

        Self {
            n,
            fft,
            window,
            norm_factor,
            buf: vec![Complex::new(0.0_f64, 0.0_f64); n],
            bin_w_a,
            bin_w_b,
            bin_w_c,
            spl_offset,
        }
    }

    pub fn analyze(&mut self, samples: &[f32]) -> RawSplFrame {
        if samples.is_empty() {
            return RawSplFrame {
                rms_dbfs: -90.0,
                peak_dbfs: -90.0,
                energy_a: 100.0,
                energy_b: 100.0,
                energy_c: 100.0,
                lc_peak_inst: 20.0,
            };
        }

        let n = self.n;
        let slice = if samples.len() > n {
            &samples[samples.len() - n..]
        } else {
            samples
        };

        let mut sum_sq = 0.0_f64;
        let mut peak = 1e-6_f64;
        for &s in slice {
            let v = s as f64;
            sum_sq += v * v;
            let a = v.abs();
            if a > peak {
                peak = a;
            }
        }
        let rms = (sum_sq / slice.len() as f64).sqrt().max(1e-6);
        let rms_dbfs = (20.0 * rms.log10()) as f32;
        let peak_dbfs = (20.0 * peak.log10()) as f32;

        let copy_len = slice.len().min(n);
        for i in 0..copy_len {
            self.buf[i] = Complex::new(slice[i] as f64 * self.window[i], 0.0);
        }
        for i in copy_len..n {
            self.buf[i] = Complex::new(0.0, 0.0);
        }

        self.fft.process(&mut self.buf);

        let mut p_a = 0.0_f64;
        let mut p_b = 0.0_f64;
        let mut p_c = 0.0_f64;
        let nyquist_bins = n / 2;

        for k in 1..nyquist_bins {
            let wa = self.bin_w_a[k];
            if wa == 0.0 {
                continue;
            }
            let power = self.buf[k].norm_sqr();
            p_a += power * wa;
            p_b += power * self.bin_w_b[k];
            p_c += power * self.bin_w_c[k];
        }

        let partial_scale = if copy_len == n {
            1.0
        } else {
            let partial_win_sq: f64 = self.window[..copy_len].iter().map(|&w| w * w).sum();
            let partial_norm = (n as f64 * partial_win_sq).max(1e-18);
            self.norm_factor / partial_norm
        };

        let spl_offset = self.spl_offset;
        let to_energy = |p: f64| -> f64 {
            let spl_db = (10.0 * p.max(1e-12).log10() + spl_offset).max(20.0);
            10.0_f64.powf(spl_db / 10.0)
        };
        let lc_peak_inst = (peak_dbfs as f64 + spl_offset).max(20.0) as f32;

        RawSplFrame {
            rms_dbfs,
            peak_dbfs,
            energy_a: to_energy(p_a * partial_scale),
            energy_b: to_energy(p_b * partial_scale),
            energy_c: to_energy(p_c * partial_scale),
            lc_peak_inst,
        }
    }
}

/// Compute instantaneous Parseval-normalized IEC 61672-1 A/B/C-weighted linear SPL energies
/// from a sample buffer for feeding into [`SplIntegrator`].
pub fn compute_raw_spl_frame(
    samples: &[f32],
    sample_rate: u32,
    calibration: Option<&CalibrationFile>,
) -> RawSplFrame {
    LiveSplAnalyzer::new(sample_rate, calibration).analyze(samples)
}

/// Compute a single-frame calibrated SPL reading (convenience wrapper over [`compute_raw_spl_frame`]).
#[allow(dead_code)]
pub fn compute_live_spl(
    samples: &[f32],
    sample_rate: u32,
    calibration: Option<&CalibrationFile>,
) -> LiveSplReading {
    let mut integ = SplIntegrator::new(0.1);
    integ.push(compute_raw_spl_frame(samples, sample_rate, calibration))
}

/// Generate a steady, seamlessly loopable, band-limited (20 Hz – 20 kHz) Pink Noise signal
/// with uniform random phase and constant RMS energy for accurate acoustic level calibration.
pub fn generate_pink_noise_loop(sample_rate: u32, loop_sec: f64, level_dbfs: f64) -> Vec<f32> {
    let target_len = (sample_rate as f64 * loop_sec.max(2.0)).round() as usize;
    let n = target_len.next_power_of_two().clamp(32768, 262_144);
    let bin_hz = sample_rate as f64 / n as f64;
    let k_min = (20.0 / bin_hz).ceil().max(1.0) as usize;
    let k_max = (20_000.0 / bin_hz).floor().min((n / 2 - 1) as f64) as usize;

    let mut spec = vec![Complex::new(0.0_f64, 0.0_f64); n];
    // Deterministic xorshift64* PRNG for smooth, stationary random-phase pink noise
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || -> u64 {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        seed.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };

    for k in k_min..=k_max {
        let f = k as f64 * bin_hz;
        let amp = 1.0 / f.sqrt();
        let u = (next_u64() >> 11) as f64 / ((1u64 << 53) as f64);
        let phase = 2.0 * PI * u;
        let c = Complex::new(amp * phase.cos(), amp * phase.sin());
        spec[k] = c;
        spec[n - k] = c.conj();
    }

    let mut planner = FftPlanner::<f64>::new();
    let ifft = planner.plan_fft_inverse(n);
    ifft.process(&mut spec);

    let mut sum_sq = 0.0_f64;
    let mut peak = 1e-12_f64;
    let mut raw = Vec::with_capacity(n);
    for c in &spec {
        let v = c.re / n as f64;
        sum_sq += v * v;
        peak = peak.max(v.abs());
        raw.push(v);
    }

    let cur_rms = (sum_sq / n as f64).sqrt().max(1e-12);
    let target_rms = 10.0_f64.powf(level_dbfs / 20.0);
    // Scale to exact target RMS while keeping peaks safely below 0.95 full-scale
    let scale = (target_rms / cur_rms).min(0.95 / peak);
    raw.into_iter().map(|v| (v * scale) as f32).collect()
}

/// Generate a Farina logarithmic sine sweep with smooth cosine fade-in/out.
pub fn generate_log_sweep(
    sample_rate: u32,
    duration_sec: f64,
    f_start: f64,
    f_end: f64,
    level_dbfs: f64,
) -> Vec<f32> {
    let n = (sample_rate as f64 * duration_sec).round() as usize;
    let amp = 10.0_f64.powf(level_dbfs / 20.0).min(0.95);
    let ln_ratio = (f_end / f_start).ln();
    let k = duration_sec / ln_ratio;

    let fade_in = ((sample_rate as f64) * 0.04) as usize;
    let fade_out = ((sample_rate as f64) * 0.04) as usize;

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f64 / sample_rate as f64;
        let phase = 2.0 * PI * f_start * k * ((t / k).exp() - 1.0);
        let mut s = phase.sin() * amp;

        if i < fade_in {
            let u = i as f64 / fade_in as f64;
            s *= 0.5 * (1.0 - (PI * u).cos());
        } else if i + fade_out >= n {
            let rem = n - 1 - i;
            let u = rem as f64 / fade_out as f64;
            s *= 0.5 * (1.0 - (PI * u).cos());
        }
        out.push(s as f32);
    }
    out
}

/// Deconvolve a recorded logarithmic sine sweep into a calibrated frequency response.
pub fn deconvolve_sweep(
    recorded: &[f32],
    sample_rate: u32,
    duration_sec: f64,
    f_start: f64,
    f_end: f64,
    calibration: Option<&CalibrationFile>,
    label: impl Into<String>,
) -> Result<MeasurementResult, String> {
    let sweep_len = (sample_rate as f64 * duration_sec).round() as usize;
    if recorded.len() < sweep_len / 2 {
        return Err("Recording is too short for deconvolution".into());
    }

    // Build Farina inverse filter: time-reversed sweep with -6 dB/octave decay envelope
    let sweep = generate_log_sweep(sample_rate, duration_sec, f_start, f_end, 0.0);
    let ln_ratio = (f_end / f_start).ln();
    let mut inverse = vec![0.0_f64; sweep_len];
    for i in 0..sweep_len {
        let t = i as f64 / sample_rate as f64;
        let decay = (-t * ln_ratio / duration_sec).exp();
        inverse[i] = (sweep[sweep_len - 1 - i] as f64) * decay;
    }

    let fft_len = (recorded.len() + sweep_len).next_power_of_two();
    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(fft_len);
    let ifft = planner.plan_fft_inverse(fft_len);

    let mut rec_buf: Vec<Complex<f64>> = vec![Complex::new(0.0, 0.0); fft_len];
    for (i, &s) in recorded.iter().enumerate() {
        rec_buf[i].re = s as f64;
    }
    let mut inv_buf: Vec<Complex<f64>> = vec![Complex::new(0.0, 0.0); fft_len];
    for (i, &s) in inverse.iter().enumerate() {
        inv_buf[i].re = s;
    }

    fft.process(&mut rec_buf);
    fft.process(&mut inv_buf);

    for i in 0..fft_len {
        rec_buf[i] *= inv_buf[i];
    }
    ifft.process(&mut rec_buf);

    let norm = 1.0 / (fft_len as f64);
    let ir: Vec<f64> = rec_buf.iter().map(|c| c.re * norm).collect();

    // Locate main impulse peak (direct arrival)
    let mut peak_idx = 0usize;
    let mut peak_val = 0.0_f64;
    for (i, &v) in ir.iter().enumerate() {
        let a = v.abs();
        if a > peak_val {
            peak_val = a;
            peak_idx = i;
        }
    }

    if peak_val < 1e-9 {
        return Err("No measurable acoustic signal detected (check mic/output routing)".into());
    }

    // Estimate noise floor from quiet region far from peak
    let noise_start = (peak_idx + (sample_rate as usize / 2)).min(ir.len().saturating_sub(2048));
    let noise_end = (noise_start + 2048).min(ir.len());
    let noise_rms = if noise_end > noise_start {
        let sum_sq: f64 = ir[noise_start..noise_end].iter().map(|v| v * v).sum();
        (sum_sq / (noise_end - noise_start) as f64).sqrt().max(1e-12)
    } else {
        1e-9
    };
    let peak_snr_db = 20.0 * (peak_val / noise_rms).log10();

    // Window the impulse response: 15 ms before peak, 350 ms after peak (captures room modes down to 20 Hz)
    let pre_samples = ((sample_rate as f64) * 0.015) as usize;
    let post_samples = ((sample_rate as f64) * 0.350) as usize;
    let win_len = (pre_samples + post_samples).next_power_of_two().max(32768);
    let mut ir_win = vec![Complex::new(0.0, 0.0); win_len];

    let start = peak_idx.saturating_sub(pre_samples);
    let end = (peak_idx + post_samples).min(ir.len());

    let pre_taper = ((sample_rate as f64) * 0.005) as usize;
    let post_taper = ((sample_rate as f64) * 0.050) as usize;

    for idx in start..end {
        let rel = idx - start;
        if rel >= win_len {
            break;
        }
        let mut w = 1.0;
        if rel < pre_taper && pre_taper > 0 {
            let u = rel as f64 / pre_taper as f64;
            w = 0.5 * (1.0 - (PI * u).cos());
        } else if end - idx < post_taper && post_taper > 0 {
            let u = (end - idx) as f64 / post_taper as f64;
            w = 0.5 * (1.0 - (PI * u).cos());
        }
        ir_win[rel].re = ir[idx] * w;
    }

    let ir_fft = planner.plan_fft_forward(win_len);
    ir_fft.process(&mut ir_win);

    // Compute magnitude spectrum on log grid
    let freqs = FrequencyResponse::log_grid();
    let bin_hz = sample_rate as f64 / win_len as f64;
    let nyquist_bins = win_len / 2;

    let mut spl_db = Vec::with_capacity(freqs.len());
    for &f in &freqs {
        let bin_f = f / bin_hz;
        let b0 = (bin_f.floor() as usize).clamp(1, nyquist_bins - 2);
        let b1 = b0 + 1;
        let frac = (bin_f - b0 as f64).clamp(0.0, 1.0);
        let m0 = ir_win[b0].norm();
        let m1 = ir_win[b1].norm();
        let mag = (m0 * (1.0 - frac) + m1 * frac).max(1e-12);
        let mut db = 20.0 * mag.log10();

        if let Some(cal) = calibration {
            db += cal.correction_db(f) + cal.sens_factor_db;
        }
        spl_db.push(db);
    }

    // Normalize display level around ~75 dB SPL in the midrange (300 Hz - 2 kHz) for readable charting
    let raw = FrequencyResponse {
        freqs,
        spl_db,
        label: label.into(),
    };
    let mid_mean = raw.mean_db_in_range(300.0, 2000.0);
    let offset = 75.0 - mid_mean;
    let normalized = FrequencyResponse {
        freqs: raw.freqs,
        spl_db: raw.spl_db.into_iter().map(|v| v + offset).collect(),
        label: raw.label,
    };

    // Peak index relative to expected sweep_len offset gives round-trip latency
    let expected_zero = sweep_len.saturating_sub(1);
    let latency_samples = peak_idx.saturating_sub(expected_zero);
    let latency_ms = (latency_samples as f64 / sample_rate as f64) * 1000.0;

    Ok(MeasurementResult {
        raw_response: normalized,
        sample_rate,
        latency_ms,
        peak_snr_db,
        calibration_used: calibration.map(|c| c.display_name.clone()),
        is_simulated: false,
    })
}

/// Acoustically optimal frequency-dependent power-domain blend between a head-zone
/// (`listening`, ±25 cm) measurement and a wider spatial (`room`) measurement:
/// - Below 350 Hz (modal bass): `0.40 * listening + 0.60 * room`
/// - 350..600 Hz: smooth log-linear crossfade
/// - Above 600 Hz (direct sound & tonal balance): `0.80 * listening + 0.20 * room`
pub fn blend_listening_and_room(
    listening: &FrequencyResponse,
    room: &FrequencyResponse,
) -> FrequencyResponse {
    let n = listening.freqs.len().min(room.freqs.len());
    let mut freqs = Vec::with_capacity(n);
    let mut spl_db = Vec::with_capacity(n);

    for i in 0..n {
        let f = listening.freqs[i];
        let w_listen = if f <= 350.0 {
            0.40
        } else if f >= 600.0 {
            0.80
        } else {
            let t = (f.ln() - 350.0_f64.ln()) / (600.0_f64.ln() - 350.0_f64.ln());
            0.40 + t * (0.80 - 0.40)
        };
        let w_room = 1.0 - w_listen;
        let p_listen = 10.0_f64.powf(listening.spl_db[i] / 10.0);
        let p_room = 10.0_f64.powf(room.spl_db[i] / 10.0);
        let p_blend = (w_listen * p_listen + w_room * p_room).max(1e-18);
        freqs.push(f);
        spl_db.push(10.0 * p_blend.log10());
    }

    FrequencyResponse {
        freqs,
        spl_db,
        label: "Kombiniert (Hörposition + Raum-EQ)".into(),
    }
}

/// Generate a realistic simulated room measurement from the listening position
/// (modeled after typical untreated desk/nearfield + room modes) for instant testing.
pub fn simulate_room_measurement(calibration: Option<&CalibrationFile>) -> MeasurementResult {
    let freqs = FrequencyResponse::log_grid();
    let mut spl_db = Vec::with_capacity(freqs.len());

    // Typical room modes + SBIR + natural downward in-room tilt
    let modes: &[(f64, f64, f64)] = &[
        (33.5, 9.2, 7.5),     // Primary axial length mode
        (43.0, 7.8, 9.0),     // Secondary axial mode
        (68.0, 5.4, 8.5),     // Harmonic mode
        (81.5, 11.5, 4.2),    // Strong desk/floor bounce + width mode
        (112.0, -5.8, 6.0),   // SBIR cancellation dip
        (144.0, 6.6, 8.0),    // Upper bass room mode
        (215.0, 4.2, 5.5),    // Lower mid desk reflection
        (330.0, -3.2, 4.0),   // Midrange dip
        (760.0, 2.6, 4.5),    // Desk comb resonance
        (2250.0, 3.8, 3.2),   // Tweeter crossover / baffle peak
    ];

    for &f in &freqs {
        // Base speaker response: sub-bass rolloff below 30 Hz + slight natural room tilt
        let sub_rolloff = if f < 30.0 {
            -18.0 * (30.0 / f).log2().powi(2)
        } else {
            0.0
        };
        let tilt = -0.8 * (f / 1000.0).log10().max(-1.5);
        let hf_rolloff = if f > 14_000.0 {
            -4.0 * (f / 14_000.0).log2()
        } else {
            0.0
        };

        let mut db = 75.0 + sub_rolloff + tilt + hf_rolloff;
        for &(fc, gain, q) in modes {
            let ratio = f / fc;
            let bw = ratio - 1.0 / ratio;
            let response = gain / (1.0 + (q * bw).powi(2));
            db += response;
        }
        // Subtle deterministic room comb-filtering ripple
        let ripple = 0.7 * (f.ln() * 23.0).sin() * (1.0 - (f / 20_000.0).min(0.6));
        db += ripple;

        spl_db.push(db);
    }

    MeasurementResult {
        raw_response: FrequencyResponse {
            freqs,
            spl_db,
            label: "Simulated Listening Position".into(),
        },
        sample_rate: 48_000,
        latency_ms: 14.2,
        peak_snr_db: 58.4,
        calibration_used: calibration.map(|c| c.display_name.clone()),
        is_simulated: true,
    }
}

    const TRUEPLAY_FFT_LEN: usize = 16384;

/// Compute Hann-windowed power spectrum mapped onto the 240-point log grid.
/// Averages all FFT bins falling inside each log-frequency cell so high-frequency
/// comb-filter jitter is integrated instead of point-sampled at 2 bins.
fn hann_power_on_grid(
    samples: &[f32],
    sample_rate: u32,
    freqs: &[f64],
    planner: &mut FftPlanner<f64>,
) -> Vec<f64> {
    let n = TRUEPLAY_FFT_LEN;
    let fft = planner.plan_fft_forward(n);
    let mut buf = vec![Complex::new(0.0_f64, 0.0_f64); n];
    let copy_len = samples.len().min(n);
    let denom = (n.saturating_sub(1)).max(1) as f64;
    for i in 0..copy_len {
        let w = 0.5 * (1.0 - (2.0 * PI * i as f64 / denom).cos());
        buf[i].re = samples[i] as f64 * w;
    }
    fft.process(&mut buf);

    let bin_hz = sample_rate as f64 / n as f64;
    let nyquist_bins = n / 2;
    let m = freqs.len();
    let mut out = Vec::with_capacity(m);
    for i in 0..m {
        let f = freqs[i];
        let f_lo = if i > 0 {
            (freqs[i - 1] * f).sqrt()
        } else {
            f / (freqs[1] / f).sqrt()
        };
        let f_hi = if i + 1 < m {
            (f * freqs[i + 1]).sqrt()
        } else {
            f * (f / freqs[m - 2]).sqrt()
        };

        let k_lo = (f_lo / bin_hz).ceil().max(1.0) as usize;
        let k_hi = (f_hi / bin_hz).floor().min((nyquist_bins - 1) as f64) as usize;

        if k_hi >= k_lo && k_lo < nyquist_bins {
            let mut sum = 0.0_f64;
            for k in k_lo..=k_hi {
                sum += buf[k].norm_sqr();
            }
            out.push((sum / (k_hi - k_lo + 1) as f64).max(1e-18));
        } else {
            let bin_f = f / bin_hz;
            let b0 = (bin_f.floor() as usize).clamp(1, nyquist_bins - 2);
            let b1 = b0 + 1;
            let frac = (bin_f - b0 as f64).clamp(0.0, 1.0);
            let p0 = buf[b0].norm_sqr();
            let p1 = buf[b1].norm_sqr();
            out.push((p0 * (1.0 - frac) + p1 * frac).max(1e-18));
        }
    }
    out
}

/// Synthesize a pleasant Sonos TruePlay-style FFT-synchronized periodic Schroeder-phase
/// bass-weighted pink-noise loop and compute its exact reference power spectrum on
/// `FrequencyResponse::log_grid()`.
///
/// Compared to white noise or random pink noise, this signal delivers:
/// - Ultra-low crest factor (Schroeder phase) for much higher RMS SNR at the same peak level
/// - Gentle +4 dB sub-bass shelf below 120 Hz to overcome 1/f ambient room rumble
/// - Exact periodicity over `TRUEPLAY_FFT_LEN` (16384 samples) for minimal spectral leakage
/// - Soft 0.75 Hz breathing modulation so it sounds warm and sonar-like
pub fn generate_trueplay_loop(
    sample_rate: u32,
    loop_sec: f64,
    level_dbfs: f64,
) -> (Vec<f32>, Vec<f64>) {
    let n = TRUEPLAY_FFT_LEN;
    let bin_hz = sample_rate as f64 / n as f64;
    let k_min = (20.0 / bin_hz).ceil().max(1.0) as usize;
    let k_max = (20_000.0 / bin_hz).floor().min((n / 2 - 1) as f64) as usize;

    let mut amps = Vec::with_capacity(k_max.saturating_sub(k_min) + 1);
    let mut total_power = 0.0_f64;
    for k in k_min..=k_max {
        let f = k as f64 * bin_hz;
        // Pink power envelope (amplitude ~ 1/sqrt(f))
        let mut amp = 1.0 / f.sqrt();
        // Smooth +4.0 dB sub-bass shelf below 120 Hz (extra SNR against room rumble)
        if f < 120.0 {
            let t = ((120.0_f64.ln() - f.ln()) / (120.0_f64.ln() - 40.0_f64.ln())).clamp(0.0, 1.0);
            let boost_db = 4.0 * 0.5 * (1.0 - (PI * t).cos());
            amp *= 10.0_f64.powf(boost_db / 20.0);
        }
        amps.push(amp);
        total_power += amp * amp;
    }

    // True power-weighted Schroeder (1970) phase for non-uniform spectra:
    //   phi_k = -2*pi * sum_{l=0}^{k-1} (k - l) * p_l
    // where p_l = amp_l^2 / sum(amp^2).
    // Incrementally: cum_p += p_prev; phase -= 2*pi * cum_p.
    let mut spec = vec![Complex::new(0.0_f64, 0.0_f64); n];
    let mut cum_power = 0.0_f64;
    let mut phase = 0.0_f64;
    for (idx, &amp) in amps.iter().enumerate() {
        let k = k_min + idx;
        let c = Complex::new(amp * phase.cos(), amp * phase.sin());
        spec[k] = c;
        spec[n - k] = c.conj();
        cum_power += (amp * amp) / total_power.max(1e-18);
        phase -= 2.0 * PI * cum_power;
    }

    let mut planner = FftPlanner::<f64>::new();
    let ifft = planner.plan_fft_inverse(n);
    ifft.process(&mut spec);

    let period: Vec<f64> = spec.iter().map(|c| c.re / n as f64).collect();
    let num_periods = ((sample_rate as f64 * loop_sec) / n as f64).round().max(2.0) as usize;
    let total_len = num_periods * n;

    let mut raw = Vec::with_capacity(total_len);
    for i in 0..total_len {
        let t = i as f64 / sample_rate as f64;
        // Gentle TruePlay breathing modulation (0.78 ..= 1.0) preserves low crest factor
        let mod_env = 0.89 + 0.11 * (2.0 * PI * 0.75 * t).sin();
        raw.push(period[i % n] * mod_env);
    }

    // Peak-safe RMS normalization to level_dbfs (capped at 0.95 peak)
    let sum_sq: f64 = raw.iter().map(|v| v * v).sum();
    let rms = (sum_sq / raw.len().max(1) as f64).sqrt().max(1e-12);
    let target_rms = 10.0_f64.powf(level_dbfs / 20.0);
    let mut gain = target_rms / rms;
    let peak = raw.iter().fold(0.0_f64, |acc, v| acc.max(v.abs()));
    if peak * gain > 0.95 {
        gain = 0.95 / peak;
    }

    let loop_samples: Vec<f32> = raw.into_iter().map(|v| (v * gain) as f32).collect();

    // Exact reference power spectrum via Welch-averaged 16384-sample Hann FFT frames
    let freqs = FrequencyResponse::log_grid();
    let hop = TRUEPLAY_FFT_LEN / 4;
    let mut ref_power = vec![0.0_f64; freqs.len()];
    let mut frames = 0usize;
    let mut pos = 0usize;
    while pos + TRUEPLAY_FFT_LEN <= loop_samples.len() {
        let p = hann_power_on_grid(
            &loop_samples[pos..pos + TRUEPLAY_FFT_LEN],
            sample_rate,
            &freqs,
            &mut planner,
        );
        for (acc, v) in ref_power.iter_mut().zip(p.iter()) {
            *acc += *v;
        }
        frames += 1;
        pos += hop;
    }
    if frames > 0 {
        for acc in &mut ref_power {
            *acc = (*acc / frames as f64).max(1e-18);
        }
    } else {
        ref_power.fill(1.0);
    }

    (loop_samples, ref_power)
}

/// Accumulates continuous spatial power averages during a TruePlay scan with
/// per-frame level normalization and handling-noise outlier protection so late
/// closer/louder frames can never hijack the spatial average.
pub struct TruePlayAccumulator {
    pub sample_rate: u32,
    pub fft_len: usize,
    ref_power_grid: Vec<f64>,
    accum_power_grid: Vec<f64>,
    pub frames_captured: usize,
    ema_rms_dbfs: Option<f64>,
    prev_response_db: Option<Vec<f64>>,
    pub stability_pct: f32,
    freqs: Vec<f64>,
    planner: FftPlanner<f64>,
}

impl TruePlayAccumulator {
    pub fn new(sample_rate: u32, ref_power_grid: Vec<f64>) -> Self {
        let freqs = FrequencyResponse::log_grid();
        let n = freqs.len();
        Self {
            sample_rate,
            fft_len: TRUEPLAY_FFT_LEN,
            ref_power_grid,
            accum_power_grid: vec![0.0_f64; n],
            frames_captured: 0,
            ema_rms_dbfs: None,
            prev_response_db: None,
            stability_pct: 0.0,
            freqs,
            planner: FftPlanner::<f64>::new(),
        }
    }

    /// Analyze a new frame of length >= `fft_len`. Rejects silent, clipped, or sudden
    /// handling-noise outlier frames and normalizes each frame's midrange power before
    /// accumulation so every spatial position receives equal `1/N` weight.
    pub fn push_frame(
        &mut self,
        samples: &[f32],
        calibration: Option<&CalibrationFile>,
    ) -> Option<FrequencyResponse> {
        if samples.len() < self.fft_len {
            return None;
        }
        let slice = &samples[samples.len() - self.fft_len..];

        // Reject silent (< -65 dBFS) or clipped (> 0.98) frames
        let mut sum_sq = 0.0_f64;
        let mut peak = 0.0_f32;
        for &s in slice {
            let v = s as f64;
            sum_sq += v * v;
            let a = s.abs();
            if a > peak {
                peak = a;
            }
        }
        let rms = (sum_sq / slice.len() as f64).sqrt().max(1e-12);
        let rms_dbfs = 20.0 * rms.log10();
        if rms_dbfs < -65.0 || peak > 0.98 {
            return None;
        }

        // Reject sudden loud transient / drop-out frames once warmup has settled
        if let Some(ema_rms) = self.ema_rms_dbfs {
            if self.frames_captured >= 4 && (rms_dbfs > ema_rms + 10.0 || rms_dbfs < ema_rms - 14.0)
            {
                return None;
            }
            self.ema_rms_dbfs = Some(ema_rms * 0.85 + rms_dbfs * 0.15);
        } else {
            self.ema_rms_dbfs = Some(rms_dbfs);
        }

        let frame_power = hann_power_on_grid(slice, self.sample_rate, &self.freqs, &mut self.planner);

        // Normalize each frame by its own broadband power (rms^2) BEFORE summing so every
        // spatial position gets equal 1/N weight regardless of mic distance or breathing envelope,
        // WITHOUT distorting Schroeder-phase bass-vs-mid timing across Hann window offsets!
        let frame_energy = (rms * rms).max(1e-18);
        let prev_n = self.frames_captured as f64;
        for (i, &fp) in frame_power.iter().enumerate() {
            let ref_p = self.ref_power_grid.get(i).copied().unwrap_or(1.0).max(1e-18);
            let mut norm_r = ((fp / ref_p) / frame_energy).max(1e-12);
            if self.frames_captured >= 8 {
                let running_avg = (self.accum_power_grid[i] / prev_n).max(1e-12);
                // Guard against extreme non-clipping sub-bass handling thumps (> +16 dB above avg)
                norm_r = norm_r.clamp(running_avg * 0.025, running_avg * 40.0);
            }
            self.accum_power_grid[i] += norm_r;
        }
        self.frames_captured += 1;

        let denom = self.frames_captured as f64;
        let mut spl_db = Vec::with_capacity(self.freqs.len());
        for (i, &f) in self.freqs.iter().enumerate() {
            let avg_ratio = (self.accum_power_grid[i] / denom).max(1e-18);
            let mut db = 10.0 * avg_ratio.log10();
            if let Some(cal) = calibration {
                db += cal.correction_db(f) + cal.sens_factor_db;
            }
            spl_db.push(db);
        }

        let raw = FrequencyResponse {
            freqs: self.freqs.clone(),
            spl_db,
            label: "TruePlay Spatial Average".into(),
        };
        let mid_mean = raw.mean_db_in_range(300.0, 2000.0);
        let offset = 75.0 - mid_mean;
        let norm_db: Vec<f64> = raw.spl_db.into_iter().map(|v| v + offset).collect();

        // Update stability % from RMS delta between consecutive averaged responses
        if let Some(ref prev) = self.prev_response_db {
            let mut sq = 0.0_f64;
            let mut cnt = 0usize;
            for ((&f, &cur), &old) in self.freqs.iter().zip(norm_db.iter()).zip(prev.iter()) {
                if (60.0..=12_000.0).contains(&f) {
                    let d = cur - old;
                    sq += d * d;
                    cnt += 1;
                }
            }
            let rms_delta = if cnt > 0 { (sq / cnt as f64).sqrt() } else { 0.0 };
            let instant_stability = ((1.0 - rms_delta / 1.5) * 100.0).clamp(0.0, 100.0) as f32;
            self.stability_pct = if self.frames_captured <= 2 {
                instant_stability * 0.6
            } else {
                self.stability_pct * 0.55 + instant_stability * 0.45
            };
        } else {
            self.stability_pct = 10.0;
        }
        self.prev_response_db = Some(norm_db.clone());

        Some(FrequencyResponse {
            freqs: self.freqs.clone(),
            spl_db: norm_db,
            label: "TruePlay Spatial Average".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perfect_loopback_sweep_deconvolves_flat() {
        let sr = 48_000;
        let dur = 1.5;
        let sweep = generate_log_sweep(sr, dur, 20.0, 20_000.0, -12.0);
        // Add 2400 samples (~50ms) of silence before and 24000 samples after
        let mut recorded = vec![0.0_f32; 2400];
        recorded.extend_from_slice(&sweep);
        recorded.extend(vec![0.0_f32; 24_000]);

        let res = deconvolve_sweep(&recorded, sr, dur, 20.0, 20_000.0, None, "Loopback").unwrap();
        let smoothed = res.raw_response.smoothed(SmoothingMode::Oct1_6);
        // Between 80 Hz and 10 kHz, a perfect loopback should be within ±1.5 dB of 75 dB
        for (&f, &db) in smoothed.freqs.iter().zip(smoothed.spl_db.iter()) {
            if (80.0..=10_000.0).contains(&f) {
                assert!(
                    (db - 75.0).abs() < 1.5,
                    "Expected flat ~75 dB at {f:.1} Hz, got {db:.2} dB"
                );
            }
        }
        assert!(res.peak_snr_db > 30.0);
    }

    #[test]
    fn trueplay_loopback_recovers_flat_response() {
        let sr = 48_000;
        let (loop_buf, ref_power) = generate_trueplay_loop(sr, 4.0, -12.0);
        let mut acc = TruePlayAccumulator::new(sr, ref_power);
        let hop = TRUEPLAY_FFT_LEN / 4;
        let mut last = None;
        let mut pos = 0usize;
        while pos + TRUEPLAY_FFT_LEN <= loop_buf.len() {
            if let Some(resp) = acc.push_frame(&loop_buf[pos..pos + TRUEPLAY_FFT_LEN], None) {
                last = Some(resp);
            }
            pos += hop;
        }

        let resp = last.expect("expected accumulated response");
        let smoothed = resp.smoothed(SmoothingMode::Oct1_6);
        for (&f, &db) in smoothed.freqs.iter().zip(smoothed.spl_db.iter()) {
            if (60.0..=12_000.0).contains(&f) {
                assert!(
                    (db - 75.0).abs() < 1.5,
                    "Expected flat TruePlay loopback ~75 dB at {f:.1} Hz, got {db:.2} dB"
                );
            }
        }
        assert!(
            acc.stability_pct > 80.0,
            "Expected stability > 80%, got {:.1}%",
            acc.stability_pct
        );
    }

    fn normalize_to_peak_dbfs(mut raw: Vec<f64>, peak_dbfs: f64) -> Vec<f32> {
        let target_peak = 10.0_f64.powf(peak_dbfs / 20.0);
        let peak = raw.iter().fold(1e-12_f64, |a, v| a.max(v.abs()));
        let g = target_peak / peak;
        raw.drain(..).map(|v| (v * g) as f32).collect()
    }

    fn compute_ref_power(samples: &[f32], sr: u32) -> Vec<f64> {
        let freqs = FrequencyResponse::log_grid();
        let mut planner = FftPlanner::<f64>::new();
        let hop = TRUEPLAY_FFT_LEN / 4;
        let mut ref_power = vec![0.0_f64; freqs.len()];
        let mut frames = 0usize;
        let mut pos = 0usize;
        while pos + TRUEPLAY_FFT_LEN <= samples.len() {
            let p = hann_power_on_grid(&samples[pos..pos + TRUEPLAY_FFT_LEN], sr, &freqs, &mut planner);
            for (acc, v) in ref_power.iter_mut().zip(p.iter()) {
                *acc += *v;
            }
            frames += 1;
            pos += hop;
        }
        for acc in &mut ref_power {
            *acc = (*acc / frames.max(1) as f64).max(1e-18);
        }
        ref_power
    }

    fn make_white_noise_signal(sr: u32, loop_sec: f64, peak_dbfs: f64) -> (Vec<f32>, Vec<f64>) {
        let n = (sr as f64 * loop_sec) as usize;
        let mut state: u64 = 0x1234_5678_9ABC_DEF0;
        let raw: Vec<f64> = (0..n)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                ((state >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
            })
            .collect();
        let samples = normalize_to_peak_dbfs(raw, peak_dbfs);
        let ref_power = compute_ref_power(&samples, sr);
        (samples, ref_power)
    }

    fn make_random_pink_signal(sr: u32, loop_sec: f64, peak_dbfs: f64) -> (Vec<f32>, Vec<f64>) {
        let n = (sr as f64 * loop_sec) as usize;
        let mut state: u64 = 0x5452_5545_504C_4159;
        let (mut b0, mut b1, mut b2, mut b3, mut b4, mut b5, mut b6) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        let mut raw = Vec::with_capacity(n);
        for i in 0..n {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let white = ((state >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0;
            b0 = 0.99886 * b0 + white * 0.0555179;
            b1 = 0.99332 * b1 + white * 0.0750759;
            b2 = 0.96900 * b2 + white * 0.1538520;
            b3 = 0.86650 * b3 + white * 0.3104856;
            b4 = 0.55000 * b4 + white * 0.5329522;
            b5 = -0.7616 * b5 - white * 0.0168980;
            let pink = (b0 + b1 + b2 + b3 + b4 + b5 + b6 + white * 0.5362) * 0.11;
            b6 = white * 0.115926;
            let t = i as f64 / sr as f64;
            let mod_env = 0.825 + 0.175 * (2.0 * PI * 0.75 * t).sin();
            raw.push(pink * mod_env);
        }
        let samples = normalize_to_peak_dbfs(raw, peak_dbfs);
        let ref_power = compute_ref_power(&samples, sr);
        (samples, ref_power)
    }

    fn apply_room_mode_filter(input: &[f32], sr: f64, pos_idx: usize) -> Vec<f32> {
        // 8 spatial positions shift the desk comb notch slightly while bass room modes stay anchored
        let comb_fc = 680.0 + (pos_idx as f64 - 3.5) * 38.0;
        let modes: &[(f64, f64, f64)] = &[
            (32.0, 10.0, 7.0),
            (45.0, 8.0, 8.0),
            (82.0, 12.0, 4.5),
            (112.0, -7.0, 6.0),
            (145.0, 6.0, 7.5),
            (comb_fc, 3.5, 4.0),
            (2250.0, 3.2, 3.0),
        ];

        let mut buf: Vec<f64> = input.iter().map(|&v| v as f64).collect();
        for &(fc, gain_db, q) in modes {
            let a = 10.0_f64.powf(gain_db / 40.0);
            let w0 = 2.0 * PI * fc / sr;
            let alpha = w0.sin() / (2.0 * q);
            let cos_w0 = w0.cos();
            let b0 = (1.0 + alpha * a) / (1.0 + alpha / a);
            let b1 = (-2.0 * cos_w0) / (1.0 + alpha / a);
            let b2 = (1.0 - alpha * a) / (1.0 + alpha / a);
            let a1 = (-2.0 * cos_w0) / (1.0 + alpha / a);
            let a2 = (1.0 - alpha / a) / (1.0 + alpha / a);
            let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
            for s in &mut buf {
                let x = *s;
                let y = b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
                x2 = x1;
                x1 = x;
                y2 = y1;
                y1 = y;
                *s = y;
            }
        }

        // Propagation delay ~12 ms
        let delay = (sr * 0.012) as usize;
        let mut out = vec![0.0_f32; buf.len()];
        for i in delay..buf.len() {
            out[i] = buf[i - delay] as f32;
        }
        out
    }

    fn true_room_spatial_avg_db(sr: f64, freqs: &[f64]) -> Vec<f64> {
        let mut avg_power = vec![0.0_f64; freqs.len()];
        let positions = 8usize;
        for pos in 0..positions {
            let comb_fc = 680.0 + (pos as f64 - 3.5) * 38.0;
            let modes: &[(f64, f64, f64)] = &[
                (32.0, 10.0, 7.0),
                (45.0, 8.0, 8.0),
                (82.0, 12.0, 4.5),
                (112.0, -7.0, 6.0),
                (145.0, 6.0, 7.5),
                (comb_fc, 3.5, 4.0),
                (2250.0, 3.2, 3.0),
            ];
            for (i, &f) in freqs.iter().enumerate() {
                let mut db = 0.0;
                for &(fc, gain_db, q) in modes {
                    let a = 10.0_f64.powf(gain_db / 40.0);
                    let w0 = 2.0 * PI * fc / sr;
                    let alpha = w0.sin() / (2.0 * q);
                    let cos_w0 = w0.cos();
                    let w = 2.0 * PI * f / sr;
                    let z1 = Complex::new(w.cos(), -w.sin());
                    let z2 = z1 * z1;
                    let num = Complex::new(1.0 + alpha * a, 0.0)
                        + Complex::new(-2.0 * cos_w0, 0.0) * z1
                        + Complex::new(1.0 - alpha * a, 0.0) * z2;
                    let den = Complex::new(1.0 + alpha / a, 0.0)
                        + Complex::new(-2.0 * cos_w0, 0.0) * z1
                        + Complex::new(1.0 - alpha / a, 0.0) * z2;
                    db += 20.0 * (num / den).norm().max(1e-12).log10();
                }
                avg_power[i] += 10.0_f64.powf(db / 10.0);
            }
        }
        let raw_db: Vec<f64> = avg_power
            .into_iter()
            .map(|p| 10.0 * (p / positions as f64).max(1e-18).log10())
            .collect();
        let resp = FrequencyResponse {
            freqs: freqs.to_vec(),
            spl_db: raw_db,
            label: "Truth".into(),
        };
        let mid = resp.mean_db_in_range(300.0, 2000.0);
        let offset = 75.0 - mid;
        resp.spl_db.into_iter().map(|v| v + offset).collect()
    }

    fn add_room_noise(sig: &mut [f32], noise_rms_dbfs: f64, seed: u64) {
        let mut state = seed;
        let target_rms = 10.0_f64.powf(noise_rms_dbfs / 20.0);
        let mut rumble = 0.0_f64;
        for s in sig.iter_mut() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let w = ((state >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0;
            // 1/f low-frequency rumble + white mic self-noise
            rumble = 0.992 * rumble + 0.08 * w;
            let n = (rumble * 2.8 + w * 0.35) * target_rms * 1.732;
            *s = (*s + n as f32).clamp(-0.97, 0.97);
        }
    }

    fn rmse_band(freqs: &[f64], est: &[f64], truth: &[f64], f_lo: f64, f_hi: f64) -> f64 {
        let mut sq = 0.0;
        let mut cnt = 0usize;
        for ((&f, &e), &t) in freqs.iter().zip(est.iter()).zip(truth.iter()) {
            if f >= f_lo && f <= f_hi {
                let d = e - t;
                sq += d * d;
                cnt += 1;
            }
        }
        if cnt > 0 { (sq / cnt as f64).sqrt() } else { 0.0 }
    }

    #[test]
    fn benchmark_trueplay_signals_and_optimizer() {
        let sr = 48_000_u32;
        let peak_dbfs = -12.0;
        let freqs = FrequencyResponse::log_grid();
        let truth_db = true_room_spatial_avg_db(sr as f64, &freqs);

        // Normalize upgraded Schroeder signal to the exact same peak ceiling (-12 dBFS) for apples-to-apples test
        let (schroeder_raw, _) = generate_trueplay_loop(sr, 4.1, -12.0);
        let schroeder_f64: Vec<f64> = schroeder_raw.iter().map(|&v| v as f64).collect();
        let schroeder_eq_peak = normalize_to_peak_dbfs(schroeder_f64, peak_dbfs);
        let schroeder_ref = compute_ref_power(&schroeder_eq_peak, sr);

        let signals = [
            ("White Noise (-12 dBFS pk)", make_white_noise_signal(sr, 4.1, peak_dbfs)),
            ("Random Pink (-12 dBFS pk)", make_random_pink_signal(sr, 4.1, peak_dbfs)),
            ("Schroeder Pink+Bass (Upgraded)", (schroeder_eq_peak, schroeder_ref)),
        ];

        println!("\n=== TRUEPLAY SIGNAL BENCHMARK (8 spatial positions, 1/f rumble + -42 dBFS noise) ===");
        println!(
            "{:<32} | {:>10} | {:>11} | {:>10} | {:>10} | {:>8}",
            "Signal", "Bass RMSE", "Full RMSE", "Stab @5s", "Stab @15s", "Crest"
        );
        println!("{}", "-".repeat(96));

        let mut results = Vec::new();
        for (name, (loop_sig, ref_power)) in &signals {
            let rms = (loop_sig.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>()
                / loop_sig.len() as f64)
                .sqrt();
            let peak = loop_sig.iter().fold(0.0_f64, |a, &v| a.max((v as f64).abs()));
            let crest = peak / rms.max(1e-12);

            let mut acc = TruePlayAccumulator::new(sr, ref_power.clone());
            let mut stab_5s = 0.0_f32;
            let mut stab_15s = 0.0_f32;
            let mut last_resp = None;

            // Simulate 15 seconds (~83 frames @ 180ms) moving across 8 listening-zone positions
            let total_frames = 83usize;
            for frame_i in 0..total_frames {
                let pos_idx = (frame_i * 8) / total_frames;
                let offset = (frame_i * 8640) % (loop_sig.len() - TRUEPLAY_FFT_LEN);
                let chunk = &loop_sig[offset..offset + TRUEPLAY_FFT_LEN];
                let mut room_chunk = apply_room_mode_filter(chunk, sr as f64, pos_idx);
                add_room_noise(&mut room_chunk, -42.0, 0xCAFE_0000 + frame_i as u64 * 997);
                if let Some(resp) = acc.push_frame(&room_chunk, None) {
                    last_resp = Some(resp);
                }
                if frame_i == 27 {
                    stab_5s = acc.stability_pct;
                }
                if frame_i == 82 {
                    stab_15s = acc.stability_pct;
                }
            }

            let smoothed = last_resp.unwrap().smoothed(SmoothingMode::Oct1_12);
            let bass_rmse = rmse_band(&freqs, &smoothed.spl_db, &truth_db, 25.0, 200.0);
            let full_rmse = rmse_band(&freqs, &smoothed.spl_db, &truth_db, 25.0, 16_000.0);
            println!(
                "{:<32} | {:>7.2} dB | {:>8.2} dB | {:>9.1}% | {:>9.1}% | {:>7.2}x",
                name, bass_rmse, full_rmse, stab_5s, stab_15s, crest
            );
            results.push((name.to_string(), bass_rmse, full_rmse));
        }
        println!();

        // Sanity check: upgraded Schroeder signal should beat plain White Noise in bass accuracy
        assert!(
            results[2].1 < results[0].1,
            "Expected Schroeder Pink+Bass bass RMSE ({:.2} dB) < White Noise bass RMSE ({:.2} dB)",
            results[2].1,
            results[0].1
        );
    }

    #[test]
    fn benchmark_measurement_settings_matrix() {
        let sr = 48_000_u32;
        let freqs = FrequencyResponse::log_grid();
        let truth_db = true_room_spatial_avg_db(sr as f64, &freqs);

        // 5a. Sweep Duration (3s, 5s, 8s) at -12 dBFS
        println!("\n=== 5A. SWEEP DURATION MATRIX (at -12 dBFS, -42 dBFS 1/f noise) ===");
        println!("{:<12} | {:>10} | {:>10}", "Duration", "Peak SNR", "Bass RMSE");
        println!("{}", "-".repeat(40));
        for dur in [3.0_f64, 5.0, 8.0] {
            let sweep = generate_log_sweep(sr, dur, 20.0, 20_000.0, -12.0);
            let mut rec = vec![0.0_f32; 2400];
            rec.extend_from_slice(&apply_room_mode_filter(&sweep, sr as f64, 3));
            rec.extend(vec![0.0_f32; 24_000]);
            add_room_noise(&mut rec, -42.0, 0xBEEF_0001 + (dur as u64) * 31);
            let res = deconvolve_sweep(&rec, sr, dur, 20.0, 20_000.0, None, "Sweep").unwrap();
            let sm = res.raw_response.smoothed(SmoothingMode::Oct1_12);
            let bass_rmse = rmse_band(&freqs, &sm.spl_db, &truth_db, 25.0, 200.0);
            println!("{:>8.0} s   | {:>7.1} dB | {:>7.2} dB", dur, res.peak_snr_db, bass_rmse);
        }

        // 5b. Sweep Level (-18, -12, -6 dBFS) at 5s
        println!("\n=== 5B. SWEEP LEVEL MATRIX (5s sweep, -42 dBFS 1/f noise) ===");
        println!("{:<12} | {:>10} | {:>10} | {:>10}", "Level", "Peak SNR", "Bass RMSE", "Headroom");
        println!("{}", "-".repeat(52));
        for lvl in [-18.0_f64, -12.0, -6.0] {
            let sweep = generate_log_sweep(sr, 5.0, 20.0, 20_000.0, lvl);
            let mut rec = vec![0.0_f32; 2400];
            rec.extend_from_slice(&apply_room_mode_filter(&sweep, sr as f64, 3));
            rec.extend(vec![0.0_f32; 24_000]);
            add_room_noise(&mut rec, -42.0, 0xCAFE_0002 + ((-lvl) as u64) * 17);
            let peak = rec.iter().fold(1e-6_f64, |a, &v| a.max((v as f64).abs()));
            let headroom = -20.0 * peak.log10();
            let res = deconvolve_sweep(&rec, sr, 5.0, 20.0, 20_000.0, None, "Sweep").unwrap();
            let sm = res.raw_response.smoothed(SmoothingMode::Oct1_12);
            let bass_rmse = rmse_band(&freqs, &sm.spl_db, &truth_db, 25.0, 200.0);
            println!("{:>+7.0} dBFS | {:>7.1} dB | {:>7.2} dB | {:>7.1} dB", lvl, res.peak_snr_db, bass_rmse, headroom);
        }

        // 5c. TruePlay Duration (10s, 15s, 20s, 30s) at -12 dBFS
        println!("\n=== 5C. TRUEPLAY DURATION MATRIX (-12 dBFS, 8 spatial positions, -42 dBFS 1/f noise) ===");
        println!("{:<12} | {:>10} | {:>10} | {:>10}", "Duration", "Bass RMSE", "Full RMSE", "Stability");
        println!("{}", "-".repeat(52));
        let (loop_sig, ref_power) = generate_trueplay_loop(sr, 4.1, -12.0);
        for sec in [10.0_f64, 15.0, 20.0, 30.0] {
            let total_frames = (sec / 0.18).round() as usize;
            let mut acc = TruePlayAccumulator::new(sr, ref_power.clone());
            let mut last_resp = None;
            for frame_i in 0..total_frames {
                let pos_idx = (frame_i * 8) / total_frames.max(1);
                let offset = (frame_i * 8640) % (loop_sig.len() - TRUEPLAY_FFT_LEN);
                let chunk = &loop_sig[offset..offset + TRUEPLAY_FFT_LEN];
                let mut room_chunk = apply_room_mode_filter(chunk, sr as f64, pos_idx);
                add_room_noise(&mut room_chunk, -42.0, 0xD00D_0000 + frame_i as u64 * 997);
                if let Some(resp) = acc.push_frame(&room_chunk, None) {
                    last_resp = Some(resp);
                }
            }
            let sm = last_resp.unwrap().smoothed(SmoothingMode::Oct1_12);
            let bass_rmse = rmse_band(&freqs, &sm.spl_db, &truth_db, 25.0, 200.0);
            let full_rmse = rmse_band(&freqs, &sm.spl_db, &truth_db, 25.0, 16_000.0);
            println!("{:>8.0} s   | {:>7.2} dB | {:>7.2} dB | {:>9.1}%", sec, bass_rmse, full_rmse, acc.stability_pct);
        }
        println!();
    }

    #[test]
    fn blend_listening_and_room_weights_bass_and_treble_correctly() {
        let freqs = FrequencyResponse::log_grid();
        let listening = FrequencyResponse {
            freqs: freqs.clone(),
            spl_db: vec![80.0; freqs.len()],
            label: "Listening".into(),
        };
        let room = FrequencyResponse {
            freqs: freqs.clone(),
            spl_db: vec![70.0; freqs.len()],
            label: "Room".into(),
        };
        let blended = blend_listening_and_room(&listening, &room);

        let idx_80 = freqs
            .iter()
            .enumerate()
            .min_by(|a, b| (a.1 - 80.0).abs().total_cmp(&(b.1 - 80.0).abs()))
            .unwrap()
            .0;
        let idx_4k = freqs
            .iter()
            .enumerate()
            .min_by(|a, b| (a.1 - 4000.0).abs().total_cmp(&(b.1 - 4000.0).abs()))
            .unwrap()
            .0;

        let expected_80 = 10.0 * (0.40 * 10.0_f64.powf(8.0) + 0.60 * 10.0_f64.powf(7.0)).log10();
        let expected_4k = 10.0 * (0.80 * 10.0_f64.powf(8.0) + 0.20 * 10.0_f64.powf(7.0)).log10();

        assert!(
            (blended.spl_db[idx_80] - expected_80).abs() < 0.05,
            "At 80 Hz expected {expected_80:.2} dB (60% room), got {:.2} dB",
            blended.spl_db[idx_80]
        );
        assert!(
            (blended.spl_db[idx_4k] - expected_4k).abs() < 0.05,
            "At 4 kHz expected {expected_4k:.2} dB (80% listening), got {:.2} dB",
            blended.spl_db[idx_4k]
        );
    }

    #[test]
    fn iec_weightings_and_live_spl_1khz_calibration() {
        assert!((iec_a_weighting_db(1000.0)).abs() < 0.02);
        assert!((iec_b_weighting_db(1000.0)).abs() < 0.02);
        assert!((iec_c_weighting_db(1000.0)).abs() < 0.02);

        let a_100 = iec_a_weighting_db(100.0);
        let b_100 = iec_b_weighting_db(100.0);
        let c_100 = iec_c_weighting_db(100.0);
        assert!((a_100 - (-19.1)).abs() < 0.2, "A(100 Hz)={a_100:.2} dB");
        assert!((b_100 - (-5.6)).abs() < 0.2, "B(100 Hz)={b_100:.2} dB");
        assert!((c_100 - (-0.3)).abs() < 0.2, "C(100 Hz)={c_100:.2} dB");

        // -20 dBFS RMS 1 kHz sine -> peak amplitude = sqrt(2) * 10^(-20/20)
        let sr = 48_000_u32;
        let amp = std::f64::consts::SQRT_2 * 10.0_f64.powf(-20.0 / 20.0);
        let sine: Vec<f32> = (0..4096)
            .map(|i| (amp * (2.0 * PI * 1000.0 * i as f64 / sr as f64).sin()) as f32)
            .collect();
        let spl = compute_live_spl(&sine, sr, None);
        assert!(
            (spl.rms_dbfs - (-20.0)).abs() < 0.5,
            "rms_dbfs={}, expected ~-20.0",
            spl.rms_dbfs
        );
        assert!((spl.dba_fast - 100.0).abs() < 0.5, "dba_fast={}, expected ~100.0", spl.dba_fast);
        assert!((spl.dbb_fast - 100.0).abs() < 0.5, "dbb_fast={}, expected ~100.0", spl.dbb_fast);
        assert!((spl.dbc_fast - 100.0).abs() < 0.5, "dbc_fast={}, expected ~100.0", spl.dbc_fast);
        assert!((spl.laeq_short - 100.0).abs() < 0.5);
        assert!((spl.laeq_long - 100.0).abs() < 0.5);
    }

    #[test]
    fn spl_integrator_fast_slow_and_din_leq_energy_averaging() {
        let mut integ = SplIntegrator::new(0.1);
        let loud = RawSplFrame {
            rms_dbfs: -30.0,
            peak_dbfs: -24.0,
            energy_a: 10.0_f64.powf(90.0 / 10.0),
            energy_b: 10.0_f64.powf(92.0 / 10.0),
            energy_c: 10.0_f64.powf(95.0 / 10.0),
            lc_peak_inst: 102.0,
        };
        let quiet = RawSplFrame {
            rms_dbfs: -80.0,
            peak_dbfs: -75.0,
            energy_a: 10.0_f64.powf(30.0 / 10.0),
            energy_b: 10.0_f64.powf(30.0 / 10.0),
            energy_c: 10.0_f64.powf(30.0 / 10.0),
            lc_peak_inst: 35.0,
        };

        // 50 frames loud (5 s) + 50 frames quiet (5 s) -> true energy Leq must be 90 - 3.01 = 86.99 dB(A)
        let mut last = LiveSplReading::default();
        for _ in 0..50 {
            last = integ.push(loud);
        }
        for _ in 0..50 {
            last = integ.push(quiet);
        }
        assert!(
            (last.laeq_short - 87.0).abs() < 0.15,
            "50% duty cycle Leq should be ~87.0 dB(A), got {:.2}",
            last.laeq_short
        );
        assert!(
            (last.lceq_long - 92.0).abs() < 0.15,
            "50% duty cycle LCeq should be ~92.0 dB(C), got {:.2}",
            last.lceq_long
        );
        // After 5 s of quiet, Fast (125 ms) must have decayed far below Slow (1 s)
        assert!(
            last.dba_fast < last.dba_slow,
            "Fast ({:.1}) should decay faster than Slow ({:.1})",
            last.dba_fast,
            last.dba_slow
        );
        assert!((last.lc_peak - 102.0).abs() < 0.1);
    }

    #[test]
    fn pink_noise_loop_has_steady_rms_across_time() {
        let noise = generate_pink_noise_loop(48_000, 4.0, -14.0);
        assert!(noise.len() >= 131_072);
        let chunk_rms: Vec<f64> = noise
            .chunks(16_384)
            .map(|c| {
                let ms = c.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / c.len() as f64;
                10.0 * ms.max(1e-12).log10()
            })
            .collect();
        let min_r = chunk_rms.iter().copied().fold(f64::INFINITY, f64::min);
        let max_r = chunk_rms.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        assert!(
            (max_r - min_r) < 1.5,
            "Pink noise must be stationary (spread {:.2} dB)",
            max_r - min_r
        );
        assert!(
            (min_r - (-14.0)).abs() < 2.0,
            "Pink noise RMS should match target -14 dBFS, got {min_r:.2}..{max_r:.2}"
        );
    }

    #[test]
    fn smoothing_oct1_12_and_var_low_freq_actually_smooth() {
        let freqs = FrequencyResponse::log_grid();
        let mut spl_db = vec![75.0_f64; freqs.len()];
        // Inject a sharp single-bin +10 dB spike at ~60 Hz and ~1 kHz
        let i_60 = freqs.iter().position(|&f| f >= 60.0).unwrap();
        let i_1k = freqs.iter().position(|&f| f >= 1000.0).unwrap();
        spl_db[i_60] = 85.0;
        spl_db[i_1k] = 85.0;
        let resp = FrequencyResponse {
            freqs,
            spl_db,
            label: "spike".into(),
        };

        let s12 = resp.smoothed(SmoothingMode::Oct1_12);
        let svar = resp.smoothed(SmoothingMode::Var);
        assert!(
            s12.spl_db[i_60] < 84.0 && s12.spl_db[i_1k] < 84.0,
            "1/12 oct must actually smooth spikes (60Hz={:.2}, 1kHz={:.2})",
            s12.spl_db[i_60],
            s12.spl_db[i_1k]
        );
        assert!(
            svar.spl_db[i_60] < 84.8,
            "VAR smoothing must not be a no-op below 268 Hz (60Hz={:.2})",
            svar.spl_db[i_60]
        );
    }

    #[test]
    fn trueplay_accumulator_resists_late_loud_frame_and_handling_thump() {
        let sr = 48_000_u32;
        let (loop_samples, ref_power) = generate_trueplay_loop(sr, 4.0, -14.0);
        let mut acc = TruePlayAccumulator::new(sr, ref_power);
        let n = acc.fft_len;

        // Feed 30 normal frames (scaled by 0.25 -> ~-26 dBFS)
        let normal: Vec<f32> = loop_samples[..n].iter().map(|&s| s * 0.25).collect();
        let mut baseline = None;
        for _ in 0..30 {
            baseline = acc.push_frame(&normal, None);
        }
        let base_resp = baseline.expect("baseline response");

        // Inject 4 late frames at +8 dB louder (2.5x amplitude) AND a +20 dB 40 Hz handling thump
        let mut thump_frame: Vec<f32> = loop_samples[..n].iter().map(|&s| s * 0.62).collect();
        for (i, s) in thump_frame.iter_mut().enumerate() {
            let t = i as f64 / sr as f64;
            *s = (*s + 0.35 * (2.0 * PI * 40.0 * t).sin() as f32).clamp(-0.95, 0.95);
        }
        let mut after = base_resp.clone();
        for _ in 0..4 {
            if let Some(r) = acc.push_frame(&thump_frame, None) {
                after = r;
            }
        }

        // Sub-bass at 40 Hz must not be hijacked by > 4 dB (previously jumped +10..+15 dB!)
        let i_40 = after.freqs.iter().position(|&f| f >= 40.0).unwrap();
        let delta_40 = (after.spl_db[i_40] - base_resp.spl_db[i_40]).abs();
        assert!(
            delta_40 < 4.0,
            "40 Hz handling thump hijacked late TruePlay average by {delta_40:.2} dB!"
        );
    }
}
