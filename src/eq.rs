use std::f64::consts::PI;

use crate::dsp::FrequencyResponse;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ExportFormat {
    EqualizerApo,
    SoundSource,
    // Extensible for future hardware/software targets:
    // MiniDsp,
    // CamillaDsp,
    // Qudelix5k,
}

#[derive(Debug, Clone)]
pub struct DeviceProfile {
    #[allow(dead_code)]
    pub id: String,
    pub name: String,
    pub format: ExportFormat,
    pub max_bands: usize,
    pub min_freq_hz: f64,
    pub max_freq_hz: f64,
    pub max_boost_db: f64,
    pub max_cut_db: f64,
    pub min_q: f64,
    pub max_q: f64,
}

impl DeviceProfile {
    #[allow(dead_code)]
    pub fn equalizer_apo_default() -> Self {
        Self {
            id: "equalizer-apo-win".into(),
            name: "Equalizer APO (Windows)".into(),
            format: ExportFormat::EqualizerApo,
            max_bands: 20,
            min_freq_hz: 24.0,
            max_freq_hz: 18_000.0,
            max_boost_db: 3.0,
            max_cut_db: -15.0,
            min_q: 0.5,
            max_q: 12.0,
        }
    }

    #[allow(dead_code)]
    pub fn soundsource_default() -> Self {
        Self {
            id: "soundsource-macos".into(),
            name: "SoundSource (macOS)".into(),
            format: ExportFormat::SoundSource,
            max_bands: 20,
            min_freq_hz: 24.0,
            max_freq_hz: 18_000.0,
            max_boost_db: 3.0,
            max_cut_db: -15.0,
            min_q: 0.5,
            max_q: 12.0,
        }
    }

    pub fn platform_default() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::soundsource_default()
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::equalizer_apo_default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetCurve {
    HarmanRoom,
    StudioHouse,
    Flat,
}

impl TargetCurve {
    pub fn label(self) -> &'static str {
        match self {
            Self::HarmanRoom => "Harman Room",
            Self::StudioHouse => "Studio House",
            Self::Flat => "Flat (0 dB)",
        }
    }

    pub const ALL: [Self; 3] = [Self::HarmanRoom, Self::StudioHouse, Self::Flat];

    /// Relative target offset in dB at a given frequency (centered around 0 dB at 1 kHz).
    pub fn offset_db(self, freq_hz: f64) -> f64 {
        let f = freq_hz.clamp(20.0, 20_000.0);
        match self {
            Self::Flat => 0.0,
            Self::HarmanRoom => {
                // Smooth +4.0 dB bass shelf below ~150 Hz, gentle downward slope to -2.0 dB at 20 kHz
                let bass = if f < 200.0 {
                    let t = (200.0_f64.ln() - f.ln()) / (200.0_f64.ln() - 35.0_f64.ln());
                    let s = t.clamp(0.0, 1.0);
                    4.0 * (s * s * (3.0 - 2.0 * s))
                } else {
                    0.0
                };
                let tilt = -1.4 * (f / 1000.0).log10();
                bass + tilt.clamp(-2.2, 1.2)
            }
            Self::StudioHouse => {
                // Gentle +2.0 dB bass warmth below 120 Hz, -1.0 dB at 20 kHz
                let bass = if f < 160.0 {
                    let t = (160.0_f64.ln() - f.ln()) / (160.0_f64.ln() - 35.0_f64.ln());
                    let s = t.clamp(0.0, 1.0);
                    2.0 * (s * s * (3.0 - 2.0 * s))
                } else {
                    0.0
                };
                let tilt = -0.75 * (f / 1000.0).log10();
                bass + tilt.clamp(-1.2, 0.8)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterType {
    Peaking,
    LowShelf,
    HighShelf,
}

impl FilterType {
    pub fn apo_code(self) -> &'static str {
        match self {
            Self::Peaking => "PK",
            Self::LowShelf => "LSC",
            Self::HighShelf => "HSC",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BiquadFilter {
    pub enabled: bool,
    pub filter_type: FilterType,
    pub freq_hz: f64,
    pub gain_db: f64,
    pub q: f64,
}

/// Exact Audio EQ Cookbook digital biquad magnitude response in dB for
/// Equalizer APO `PK` (Peaking), `LSC` (Low-Shelf Q), and `HSC` (High-Shelf Q).
pub fn biquad_magnitude_db(filter: &BiquadFilter, freq_hz: f64, sample_rate: f64) -> f64 {
    if !filter.enabled || filter.gain_db.abs() < 1e-4 {
        return 0.0;
    }
    let w0 = 2.0 * PI * filter.freq_hz / sample_rate;
    let cos_w0 = w0.cos();
    let a = 10.0_f64.powf(filter.gain_db / 40.0);
    let sqrt_a = a.sqrt();
    let alpha = w0.sin() / (2.0 * filter.q.max(0.1));

    let (b0, b1, b2, a0, a1, a2) = match filter.filter_type {
        FilterType::Peaking => (
            1.0 + alpha * a,
            -2.0 * cos_w0,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos_w0,
            1.0 - alpha / a,
        ),
        FilterType::LowShelf => (
            a * ((a + 1.0) - (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha),
            2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
            a * ((a + 1.0) - (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha),
            (a + 1.0) + (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha,
            -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
            (a + 1.0) + (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha,
        ),
        FilterType::HighShelf => (
            a * ((a + 1.0) + (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
            a * ((a + 1.0) + (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha),
            (a + 1.0) - (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha,
            2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
            (a + 1.0) - (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha,
        ),
    };

    let w = 2.0 * PI * freq_hz / sample_rate;
    let cos_w = w.cos();
    let cos_2w = (2.0 * w).cos();
    let sin_w = w.sin();
    let sin_2w = (2.0 * w).sin();

    let num_re = b0 + b1 * cos_w + b2 * cos_2w;
    let num_im = -(b1 * sin_w + b2 * sin_2w);
    let den_re = a0 + a1 * cos_w + a2 * cos_2w;
    let den_im = -(a1 * sin_w + a2 * sin_2w);

    let num_sq = num_re * num_re + num_im * num_im;
    let den_sq = (den_re * den_re + den_im * den_im).max(1e-24);
    10.0 * (num_sq / den_sq).log10()
}

pub fn evaluate_filter_bank(filters: &[BiquadFilter], freqs: &[f64], sample_rate: f64) -> Vec<f64> {
    let mut curve = vec![0.0; freqs.len()];
    for filter in filters {
        if !filter.enabled {
            continue;
        }
        for (i, &f) in freqs.iter().enumerate() {
            curve[i] += biquad_magnitude_db(filter, f, sample_rate);
        }
    }
    curve
}

#[derive(Debug, Clone, Copy)]
pub struct AutoGainMatch {
    #[allow(dead_code)]
    pub eq_loudness_delta_db: f64,
    pub matched_bypass_preamp_db: f64,
    pub eq_preamp_db: f64,
}

/// Compute perceptual loudness delta of an EQ curve relative to flat bypass and
/// return matched preamp values so EQ ON and Bypass sound equally loud.
///
/// Assumes `freqs` is approximately log-spaced (equal points per octave = pink-noise weighting).
pub fn compute_auto_gain_match(
    freqs: &[f64],
    eq_curve_db: &[f64],
    preamp_db: f64,
) -> AutoGainMatch {
    let mut weighted_power_sum = 0.0_f64;
    let mut weight_sum = 0.0_f64;

    for (&hz, &eq_db) in freqs.iter().zip(eq_curve_db.iter()) {
        if !(40.0..=16_000.0).contains(&hz) {
            continue;
        }
        let weight = if (120.0..=6_000.0).contains(&hz) {
            1.0
        } else {
            0.5
        };
        weighted_power_sum += weight * 10.0_f64.powf(eq_db / 10.0);
        weight_sum += weight;
    }

    let eq_loudness_delta_db = if weight_sum > 0.0 && weighted_power_sum > 0.0 {
        10.0 * (weighted_power_sum / weight_sum).log10()
    } else {
        0.0
    };

    let effective_eq_db = preamp_db + eq_loudness_delta_db;
    if effective_eq_db <= 0.0 {
        AutoGainMatch {
            eq_loudness_delta_db,
            matched_bypass_preamp_db: ((effective_eq_db * 10.0).round() / 10.0).clamp(-24.0, 0.0),
            eq_preamp_db: preamp_db,
        }
    } else {
        let eq_preamp_db = ((preamp_db - effective_eq_db) * 10.0).floor() / 10.0;
        AutoGainMatch {
            eq_loudness_delta_db,
            matched_bypass_preamp_db: 0.0,
            eq_preamp_db,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EqSolution {
    pub filters: Vec<BiquadFilter>,
    pub preamp_db: f64,
    pub auto_gain: AutoGainMatch,
    pub target_curve_db: Vec<f64>,
    pub eq_curve_db: Vec<f64>,
    pub predicted_db: Vec<f64>,
    pub before_rms_db: f64,
    pub after_rms_db: f64,
    pub effective_min_freq_hz: f64,
    #[allow(dead_code)]
    pub target_level_db: f64,
}

fn compute_weighted_error(
    freqs: &[f64],
    residual: &[f64],
    bin_weights: &[f64],
    min_freq: f64,
    max_freq: f64,
) -> (f64, f64) {
    let mut weighted_sq = 0.0;
    let mut plain_sq = 0.0;
    let mut count = 0usize;
    for ((&f, &err), &bw) in freqs.iter().zip(residual.iter()).zip(bin_weights.iter()) {
        if f >= min_freq && f <= max_freq {
            plain_sq += err * err;
            // Nearly symmetric weighting eliminates systematic downward bass bias,
            // while per-bin `bw` protects narrow raw acoustic nulls.
            let sign_w = if err > 0.0 { 1.04 } else { 0.96 };
            weighted_sq += sign_w * bw * err * err;
            count += 1;
        }
    }
    if count == 0 {
        return (0.0, 0.0);
    }
    (weighted_sq / count as f64, (plain_sq / count as f64).sqrt())
}

/// Precomputed per-bin trigonometric constants for fast inner-loop biquad evaluation.
struct ActiveGrid {
    indices: Vec<usize>,
    cos_w: Vec<f64>,
    sin_w: Vec<f64>,
    cos_2w: Vec<f64>,
    sin_2w: Vec<f64>,
}

impl ActiveGrid {
    fn new(freqs: &[f64], min_freq: f64, max_freq: f64, sample_rate: f64) -> Self {
        let mut indices = Vec::with_capacity(freqs.len());
        let mut cos_w = Vec::with_capacity(freqs.len());
        let mut sin_w = Vec::with_capacity(freqs.len());
        let mut cos_2w = Vec::with_capacity(freqs.len());
        let mut sin_2w = Vec::with_capacity(freqs.len());
        for (i, &f) in freqs.iter().enumerate() {
            if f >= min_freq && f <= max_freq {
                let w = 2.0 * PI * f / sample_rate;
                indices.push(i);
                cos_w.push(w.cos());
                sin_w.push(w.sin());
                cos_2w.push((2.0 * w).cos());
                sin_2w.push((2.0 * w).sin());
            }
        }
        Self {
            indices,
            cos_w,
            sin_w,
            cos_2w,
            sin_2w,
        }
    }
}

#[inline]
fn biquad_coeffs(filter: &BiquadFilter, sample_rate: f64) -> (f64, f64, f64, f64, f64, f64) {
    let w0 = 2.0 * PI * filter.freq_hz / sample_rate;
    let cos_w0 = w0.cos();
    let a = 10.0_f64.powf(filter.gain_db / 40.0);
    let sqrt_a = a.sqrt();
    let alpha = w0.sin() / (2.0 * filter.q.max(0.1));

    match filter.filter_type {
        FilterType::Peaking => (
            1.0 + alpha * a,
            -2.0 * cos_w0,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos_w0,
            1.0 - alpha / a,
        ),
        FilterType::LowShelf => (
            a * ((a + 1.0) - (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha),
            2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
            a * ((a + 1.0) - (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha),
            (a + 1.0) + (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha,
            -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
            (a + 1.0) + (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha,
        ),
        FilterType::HighShelf => (
            a * ((a + 1.0) + (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
            a * ((a + 1.0) + (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha),
            (a + 1.0) - (a - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha,
            2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
            (a + 1.0) - (a - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha,
        ),
    }
}

#[inline]
fn eval_filter_cost_fast(
    filter: &BiquadFilter,
    grid: &ActiveGrid,
    base_residual: &[f64],
    base_eq: &[f64],
    base_pos_pk: &[f64],
    bin_weights: &[f64],
    boost_ceiling: f64,
    pos_pk_ceiling: f64,
    sample_rate: f64,
) -> f64 {
    let count = grid.indices.len();
    if count == 0 {
        return 0.0;
    }
    let active_filter = filter.enabled && filter.gain_db.abs() >= 1e-4;
    let is_pos_pk = filter.filter_type == FilterType::Peaking && filter.gain_db > 0.0;
    let (b0, b1, b2, a0, a1, a2) = if active_filter {
        biquad_coeffs(filter, sample_rate)
    } else {
        (1.0, 0.0, 0.0, 1.0, 0.0, 0.0)
    };

    let mut weighted_sq = 0.0_f64;
    let mut max_cum_boost = 0.0_f64;
    let mut max_pos_pk = 0.0_f64;

    for idx_pos in 0..count {
        let i = grid.indices[idx_pos];
        let d = if active_filter {
            let cw = grid.cos_w[idx_pos];
            let sw = grid.sin_w[idx_pos];
            let c2w = grid.cos_2w[idx_pos];
            let s2w = grid.sin_2w[idx_pos];
            let num_re = b0 + b1 * cw + b2 * c2w;
            let num_im = -(b1 * sw + b2 * s2w);
            let den_re = a0 + a1 * cw + a2 * c2w;
            let den_im = -(a1 * sw + a2 * s2w);
            let num_sq = num_re * num_re + num_im * num_im;
            let den_sq = (den_re * den_re + den_im * den_im).max(1e-24);
            10.0 * (num_sq / den_sq).log10()
        } else {
            0.0
        };

        let err = base_residual[i] + d;
        let sign_w = if err > 0.0 { 1.04 } else { 0.96 };
        weighted_sq += sign_w * bin_weights[i] * err * err;

        let total_eq = base_eq[i] + d;
        if total_eq > max_cum_boost {
            max_cum_boost = total_eq;
        }
        if is_pos_pk {
            let pos_pk = base_pos_pk[i] + d.max(0.0);
            if pos_pk > max_pos_pk {
                max_pos_pk = pos_pk;
            }
        }
    }

    // Strong cumulative-boost barrier prevents stacked boosts burning headroom or fighting a shelf
    let boost_pen = if max_cum_boost > boost_ceiling {
        let excess = max_cum_boost - boost_ceiling;
        4.5 * excess * excess
    } else {
        0.0
    };
    let pos_pk_pen = if is_pos_pk && max_pos_pk > pos_pk_ceiling {
        let excess = max_pos_pk - pos_pk_ceiling;
        4.5 * excess * excess
    } else {
        0.0
    };
    let q_reg = if is_pos_pk && filter.q > 2.2 {
        0.03 * filter.gain_db * filter.q
    } else {
        0.0
    };

    weighted_sq / count as f64 + boost_pen + pos_pk_pen + q_reg
}

/// Optimize a parametric EQ bank to match the target curve within the device profile's constraints.
pub fn optimize_eq(
    measured: &FrequencyResponse,
    target: TargetCurve,
    profile: &DeviceProfile,
    sample_rate: f64,
) -> EqSolution {
    let freqs = &measured.freqs;
    let n = freqs.len();

    // Align target curve level to the measured response in the upper-bass/midrange (250 Hz - 2 kHz)
    let mut diff_sum = 0.0;
    let mut diff_cnt = 0usize;
    for (&f, &m) in freqs.iter().zip(measured.spl_db.iter()) {
        if (250.0..=2000.0).contains(&f) {
            diff_sum += m - target.offset_db(f);
            diff_cnt += 1;
        }
    }
    let target_level_db = if diff_cnt > 0 {
        diff_sum / diff_cnt as f64
    } else {
        75.0
    };

    let target_curve_db: Vec<f64> = freqs
        .iter()
        .map(|&f| target_level_db + target.offset_db(f))
        .collect();

    let raw_residual: Vec<f64> = measured
        .spl_db
        .iter()
        .zip(target_curve_db.iter())
        .map(|(&m, &t)| m - t)
        .collect();
    let mut residual = raw_residual.clone();

    // Target-aware speaker low-frequency roll-off detection so we never waste bands or
    // headroom trying to boost a steep physical port roll-off.
    let mut effective_min_freq = profile.min_freq_hz;
    if profile.min_freq_hz < 80.0 {
        let detected = freqs
            .iter()
            .zip(measured.spl_db.iter())
            .zip(target_curve_db.iter())
            .find_map(|((&f, &m), &t)| {
                if f >= profile.min_freq_hz
                    && f <= 80.0
                    && m >= target_level_db.min(t) - 6.5
                    && m >= t - 8.5
                {
                    Some(f)
                } else {
                    None
                }
            })
            .or_else(|| {
                freqs.iter().zip(measured.spl_db.iter()).find_map(|(&f, &m)| {
                    if f >= profile.min_freq_hz && f <= 80.0 && m >= target_level_db - 8.0 {
                        Some(f)
                    } else {
                        None
                    }
                })
            });
        if let Some(f_low) = detected {
            effective_min_freq = f_low.clamp(profile.min_freq_hz, 80.0);
        }
    }

    // Localized protection for genuine narrow, deep raw acoustic nulls (SBIR / phase cancellations)
    let mut bin_weights = vec![1.0_f64; n];
    for i in 0..n {
        if raw_residual[i] < -5.0 {
            let q_null = estimate_peak_q(freqs, &raw_residual, i, false, 0.5, 12.0);
            if q_null > 2.5 {
                bin_weights[i] = 0.45;
            }
        }
    }

    let grid = ActiveGrid::new(freqs, effective_min_freq, profile.max_freq_hz, sample_rate);
    let (_, before_rms_db) = compute_weighted_error(
        freqs,
        &residual,
        &bin_weights,
        effective_min_freq,
        profile.max_freq_hz,
    );

    let mut filters: Vec<BiquadFilter> = Vec::with_capacity(profile.max_bands);
    let mut eq_accum = vec![0.0_f64; n];
    let mut pos_pk_accum = vec![0.0_f64; n];
    let max_shelf_boost = (profile.max_boost_db + 0.5).min(3.5);
    let boost_ceiling = profile.max_boost_db + 0.5;
    let pos_pk_ceiling = profile.max_boost_db + 0.35;

    let try_add_lsc = |filters: &mut Vec<BiquadFilter>,
                       residual: &mut Vec<f64>,
                       eq_accum: &mut [f64],
                       pos_pk_accum: &[f64]| {
        if !matches!(profile.format, ExportFormat::EqualizerApo | ExportFormat::SoundSource)
            || profile.max_freq_hz < 4000.0
            || filters.len() >= profile.max_bands
        {
            return;
        }
        let mut lf_sum = 0.0_f64;
        let mut lf_cnt = 0usize;
        for (&f, &r) in freqs.iter().zip(residual.iter()) {
            if f >= effective_min_freq && f <= 250.0 {
                lf_sum += r;
                lf_cnt += 1;
            }
        }
        if lf_cnt == 0 {
            return;
        }
        let lf_mean = lf_sum / lf_cnt as f64;
        if lf_mean.abs() <= 1.0 {
            return;
        }
        let mut lsc = BiquadFilter {
            enabled: true,
            filter_type: FilterType::LowShelf,
            freq_hz: 130.0_f64.clamp(effective_min_freq.max(40.0), 260.0),
            gain_db: (-lf_mean).clamp(profile.max_cut_db, max_shelf_boost),
            q: 0.71,
        };
        let base_cost = eval_filter_cost_fast(
            &BiquadFilter {
                enabled: false,
                ..lsc.clone()
            },
            &grid,
            residual,
            eq_accum,
            pos_pk_accum,
            &bin_weights,
            boost_ceiling,
            pos_pk_ceiling,
            sample_rate,
        );
        let new_cost = refine_single_filter(
            &mut lsc,
            &grid,
            residual,
            eq_accum,
            pos_pk_accum,
            &bin_weights,
            effective_min_freq,
            profile,
            sample_rate,
        );
        if new_cost < base_cost * 0.95 && lsc.gain_db.abs() >= 0.5 {
            for i in 0..n {
                let d = biquad_magnitude_db(&lsc, freqs[i], sample_rate);
                residual[i] += d;
                eq_accum[i] += d;
            }
            filters.push(lsc);
        }
    };

    // STAGE 1: Broad High-Shelf (HSC) for treble tilt in Full Range mode.
    // Note: Low-Shelf (LSC) is intentionally deferred until after top discrete bass modes are cut
    // so it never slams sub-bass roll-off & nulls into a shelf-vs-PK tug-of-war.
    if matches!(profile.format, ExportFormat::EqualizerApo | ExportFormat::SoundSource)
        && profile.max_freq_hz >= 4000.0
        && profile.max_bands >= 6
    {
        let mut hf_sum = 0.0_f64;
        let mut hf_cnt = 0usize;
        for (&f, &r) in freqs.iter().zip(residual.iter()) {
            if (2_500.0..=16_000.0).contains(&f) {
                hf_sum += r;
                hf_cnt += 1;
            }
        }
        if hf_cnt > 0 {
            let hf_mean = hf_sum / hf_cnt as f64;
            if hf_mean.abs() > 0.6 {
                let mut hsc = BiquadFilter {
                    enabled: true,
                    filter_type: FilterType::HighShelf,
                    freq_hz: 3500.0,
                    gain_db: (-hf_mean).clamp(profile.max_cut_db, max_shelf_boost),
                    q: 0.71,
                };
                let base_cost = eval_filter_cost_fast(
                    &BiquadFilter {
                        enabled: false,
                        ..hsc.clone()
                    },
                    &grid,
                    &residual,
                    &eq_accum,
                    &pos_pk_accum,
                    &bin_weights,
                    boost_ceiling,
                    pos_pk_ceiling,
                    sample_rate,
                );
                let new_cost = refine_single_filter(
                    &mut hsc,
                    &grid,
                    &residual,
                    &eq_accum,
                    &pos_pk_accum,
                    &bin_weights,
                    effective_min_freq,
                    profile,
                    sample_rate,
                );
                if new_cost < base_cost * 0.985 && hsc.gain_db.abs() >= 0.45 {
                    for i in 0..n {
                        let d = biquad_magnitude_db(&hsc, freqs[i], sample_rate);
                        residual[i] += d;
                        eq_accum[i] += d;
                    }
                    filters.push(hsc);
                }
            }
        }
    }

    // STAGE 2: Top-K Diverse Multi-Q Peaking Placement (with deferred post-modal LSC check)
    let mut lsc_checked = false;
    let mut pk_placed = 0usize;

    while filters.len() < profile.max_bands {
        // After cutting the first 6 discrete modes, test whether a broad Low-Shelf still helps
        if !lsc_checked && pk_placed >= 6 && profile.max_bands >= 8 {
            lsc_checked = true;
            try_add_lsc(&mut filters, &mut residual, &mut eq_accum, &pos_pk_accum);
            if filters.len() >= profile.max_bands {
                break;
            }
        }

        let base_cost = eval_filter_cost_fast(
            &BiquadFilter {
                enabled: false,
                filter_type: FilterType::Peaking,
                freq_hz: 1000.0,
                gain_db: 0.0,
                q: 1.0,
            },
            &grid,
            &residual,
            &eq_accum,
            &pos_pk_accum,
            &bin_weights,
            boost_ceiling,
            pos_pk_ceiling,
            sample_rate,
        );

        // Score every active bin using blended point + 5-bin local average error
        // so broad midrange/treble deviations compete fairly against narrow bass spikes.
        let mut scored: Vec<(f64, usize)> = Vec::with_capacity(grid.indices.len());
        for &i in &grid.indices {
            let f = freqs[i];
            let err = residual[i];
            if err < 0.0 && profile.max_boost_db <= 0.1 {
                continue;
            }
            let is_cut = err > 0.0;

            // Prevent stacking same-sign PK filters within 5.5% frequency spacing
            let too_close = filters.iter().any(|existing| {
                existing.filter_type == FilterType::Peaking
                    && (existing.gain_db < 0.0) == is_cut
                    && (f / existing.freq_hz.max(1.0))
                        .max(existing.freq_hz / f.max(1.0))
                        < 1.055
            });
            if too_close {
                continue;
            }
            if !is_cut && pos_pk_accum[i] >= profile.max_boost_db - 0.15 {
                continue;
            }

            let lo = i.saturating_sub(2);
            let hi = (i + 2).min(n - 1);
            let mut local_sum = 0.0;
            for v in &residual[lo..=hi] {
                local_sum += *v;
            }
            let local_mean = local_sum / (hi - lo + 1) as f64;
            let blended = if is_cut {
                0.65 * err + 0.35 * local_mean.max(0.0)
            } else {
                let raw_b = 0.65 * (-err) + 0.35 * (-local_mean).max(0.0);
                raw_b.min(profile.max_boost_db) * 0.90
            };
            let score = blended * bin_weights[i];
            if score > 0.30 {
                scored.push((score, i));
            }
        }
        if scored.is_empty() {
            break;
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));

        // Select up to 6 diverse candidate frequencies separated by >= 1/4 octave (~1.19x)
        let mut seeds: Vec<usize> = Vec::with_capacity(6);
        for &(_, idx) in &scored {
            let f = freqs[idx];
            let diverse = seeds.iter().all(|&s_idx| {
                let sf = freqs[s_idx];
                (f / sf).max(sf / f) >= 1.19
            });
            if diverse {
                seeds.push(idx);
                if seeds.len() >= 6 {
                    break;
                }
            }
        }
        if seeds.is_empty() {
            seeds.push(scored[0].1);
        }

        // Evaluate each diverse seed with multi-Q initialization and pick the best true cost drop
        let mut best_cand: Option<(f64, BiquadFilter)> = None;
        for idx in seeds {
            let fc0 = freqs[idx];
            let err0 = residual[idx];
            let is_cut = err0 > 0.0;
            let q_cap = freq_dep_max_q_limit(fc0, is_cut, profile.max_q);
            let q_est = estimate_peak_q(freqs, &residual, idx, is_cut, profile.min_q, q_cap);
            let gain0 = (-err0).clamp(profile.max_cut_db, profile.max_boost_db);

            let q_probes: &[f64] = if is_cut && fc0 < 350.0 {
                &[q_est, 1.5, 4.5, 8.5]
            } else {
                &[q_est, 1.1, 2.4]
            };

            let mut seed_best: Option<(f64, BiquadFilter)> = None;
            for &q_try in q_probes {
                let trial = BiquadFilter {
                    enabled: true,
                    filter_type: FilterType::Peaking,
                    freq_hz: fc0,
                    gain_db: gain0,
                    q: q_try.clamp(profile.min_q, q_cap),
                };
                let c = eval_filter_cost_fast(
                    &trial,
                    &grid,
                    &residual,
                    &eq_accum,
                    &pos_pk_accum,
                    &bin_weights,
                    boost_ceiling,
                    pos_pk_ceiling,
                    sample_rate,
                );
                if seed_best.as_ref().map_or(true, |(bc, _)| c < *bc) {
                    seed_best = Some((c, trial));
                }
            }

            if let Some((_, mut cand)) = seed_best {
                let refined_cost = refine_single_filter(
                    &mut cand,
                    &grid,
                    &residual,
                    &eq_accum,
                    &pos_pk_accum,
                    &bin_weights,
                    effective_min_freq,
                    profile,
                    sample_rate,
                );
                if cand.gain_db.abs() >= 0.25
                    && best_cand.as_ref().map_or(true, |(bc, _)| refined_cost < *bc)
                {
                    best_cand = Some((refined_cost, cand));
                }
            }
        }

        if let Some((new_cost, cand)) = best_cand {
            if new_cost < base_cost - 0.002 {
                let is_pos_pk = cand.gain_db > 0.0;
                for i in 0..n {
                    let d = biquad_magnitude_db(&cand, freqs[i], sample_rate);
                    residual[i] += d;
                    eq_accum[i] += d;
                    if is_pos_pk {
                        pos_pk_accum[i] += d.max(0.0);
                    }
                }
                filters.push(cand);
                pk_placed += 1;
                continue;
            }
        }
        break;
    }

    // STAGE 3: Up to 6-pass global joint refinement with early-stopping
    let mut prev_pass_cost = f64::INFINITY;
    for _pass in 0..6 {
        let mut last_cost = prev_pass_cost;
        for k in 0..filters.len() {
            let old_f = filters[k].clone();
            let old_pos_pk = old_f.filter_type == FilterType::Peaking && old_f.gain_db > 0.0;
            for i in 0..n {
                let d = biquad_magnitude_db(&old_f, freqs[i], sample_rate);
                residual[i] -= d;
                eq_accum[i] -= d;
                if old_pos_pk {
                    pos_pk_accum[i] = (pos_pk_accum[i] - d.max(0.0)).max(0.0);
                }
            }
            last_cost = refine_single_filter(
                &mut filters[k],
                &grid,
                &residual,
                &eq_accum,
                &pos_pk_accum,
                &bin_weights,
                effective_min_freq,
                profile,
                sample_rate,
            );
            let new_pos_pk =
                filters[k].filter_type == FilterType::Peaking && filters[k].gain_db > 0.0;
            for i in 0..n {
                let d = biquad_magnitude_db(&filters[k], freqs[i], sample_rate);
                residual[i] += d;
                eq_accum[i] += d;
                if new_pos_pk {
                    pos_pk_accum[i] += d.max(0.0);
                }
            }
        }
        if prev_pass_cost - last_cost < 1e-4 {
            break;
        }
        prev_pass_cost = last_cost;
    }

    // Prune negligible bands (< 0.25 dB), sort by frequency, and only merge adjacent PK bands
    // if combined gain stays unclamped AND post-merge RMS does not regress.
    filters.retain(|f| f.gain_db.abs() >= 0.25);
    filters.sort_by(|a, b| a.freq_hz.total_cmp(&b.freq_hz));

    let pre_merge_eq = evaluate_filter_bank(&filters, freqs, sample_rate);
    let pre_merge_res: Vec<f64> = raw_residual
        .iter()
        .zip(pre_merge_eq.iter())
        .map(|(&r, &e)| r + e)
        .collect();
    let (_, pre_merge_rms) = compute_weighted_error(
        freqs,
        &pre_merge_res,
        &bin_weights,
        effective_min_freq,
        profile.max_freq_hz,
    );

    let mut merged: Vec<BiquadFilter> = Vec::with_capacity(filters.len());
    let mut did_merge = false;
    for f in &filters {
        if let Some(prev) = merged.last_mut() {
            let both_pk = prev.filter_type == FilterType::Peaking
                && f.filter_type == FilterType::Peaking;
            let same_sign = (prev.gain_db >= 0.0) == (f.gain_db >= 0.0);
            let sum_gain = prev.gain_db + f.gain_db;
            let fits_bounds =
                sum_gain >= profile.max_cut_db && sum_gain <= profile.max_boost_db;
            if both_pk && same_sign && fits_bounds && f.freq_hz / prev.freq_hz.max(1.0) < 1.035 {
                prev.freq_hz = (prev.freq_hz + f.freq_hz) * 0.5;
                prev.gain_db = sum_gain;
                let q_cap = freq_dep_max_q_limit(prev.freq_hz, prev.gain_db < 0.0, profile.max_q);
                prev.q = ((prev.q + f.q) * 0.5).clamp(profile.min_q, q_cap);
                did_merge = true;
                continue;
            }
        }
        merged.push(f.clone());
    }

    let mut filters = if did_merge {
        let post_merge_eq = evaluate_filter_bank(&merged, freqs, sample_rate);
        let post_merge_res: Vec<f64> = raw_residual
            .iter()
            .zip(post_merge_eq.iter())
            .map(|(&r, &e)| r + e)
            .collect();
        let (_, post_merge_rms) = compute_weighted_error(
            freqs,
            &post_merge_res,
            &bin_weights,
            effective_min_freq,
            profile.max_freq_hz,
        );
        if post_merge_rms <= pre_merge_rms + 0.03 {
            merged
        } else {
            filters
        }
    } else {
        filters
    };

    for f in &mut filters {
        f.freq_hz = (f.freq_hz * 10.0).round() / 10.0;
        f.gain_db = (f.gain_db * 10.0).round() / 10.0;
        f.q = (f.q * 100.0).round() / 100.0;
    }

    let eq_curve_db = evaluate_filter_bank(&filters, freqs, sample_rate);
    let max_boost = eq_curve_db
        .iter()
        .copied()
        .fold(0.0_f64, |acc, v| acc.max(v));
    // Safe preamp headroom to prevent clipping in Equalizer APO
    let raw_preamp_db = if max_boost > 0.05 {
        -(((max_boost + 0.5) * 10.0).ceil() / 10.0)
    } else {
        -0.5
    };
    let auto_gain = compute_auto_gain_match(freqs, &eq_curve_db, raw_preamp_db);
    let preamp_db = auto_gain.eq_preamp_db;

    let predicted_db: Vec<f64> = measured
        .spl_db
        .iter()
        .zip(eq_curve_db.iter())
        .map(|(&m, &eq)| m + eq)
        .collect();

    let final_residual: Vec<f64> = predicted_db
        .iter()
        .zip(target_curve_db.iter())
        .map(|(&p, &t)| p - t)
        .collect();
    let (_, after_rms_db) = compute_weighted_error(
        freqs,
        &final_residual,
        &bin_weights,
        effective_min_freq,
        profile.max_freq_hz,
    );

    EqSolution {
        filters,
        preamp_db,
        auto_gain,
        target_curve_db,
        eq_curve_db,
        predicted_db,
        before_rms_db,
        after_rms_db,
        effective_min_freq_hz: effective_min_freq,
        target_level_db,
    }
}

/// Estimate initial biquad Q from the local half-maximum bandwidth (FWHM) around `idx`.
fn estimate_peak_q(
    freqs: &[f64],
    residual: &[f64],
    idx: usize,
    is_cut: bool,
    min_q: f64,
    max_q: f64,
) -> f64 {
    let peak = residual[idx].abs();
    let half = peak * 0.5;
    if half < 0.25 {
        return if is_cut { 3.5_f64 } else { 2.0_f64 }.clamp(min_q, max_q);
    }
    let sign = if residual[idx] >= 0.0 { 1.0 } else { -1.0 };

    let mut lo_idx = idx;
    while lo_idx > 0 && residual[lo_idx] * sign > half {
        lo_idx -= 1;
    }
    let mut hi_idx = idx;
    while hi_idx + 1 < freqs.len() && residual[hi_idx] * sign > half {
        hi_idx += 1;
    }
    let bw = (freqs[hi_idx] - freqs[lo_idx]).max(1.0);
    let est_q = freqs[idx] / bw;
    // Slightly gentler cap for boosts to avoid unnatural ringing
    let cap = if is_cut { max_q } else { max_q.min(4.0) };
    est_q.clamp(min_q, cap)
}

/// Psychoacoustic frequency-dependent Q limit:
/// - Below 350 Hz: sharp cuts allowed up to `base_max_q` (minimum-phase modal peaks);
///   boosts capped at Q <= 3.0 to avoid ringing in modal/SBIR nulls.
/// - Above 500 Hz (above Schroeder transition): tapered down to Q <= 3.5 so we never
///   chase position-dependent comb-filtering.
fn freq_dep_max_q_limit(freq_hz: f64, is_cut: bool, base_max_q: f64) -> f64 {
    let low_cap = if is_cut {
        base_max_q
    } else {
        base_max_q.min(3.0)
    };
    let high_cap = base_max_q.min(3.5);
    if freq_hz <= 350.0 {
        low_cap
    } else if freq_hz >= 500.0 {
        high_cap
    } else {
        let t = (freq_hz.ln() - 350.0_f64.ln()) / (500.0_f64.ln() - 350.0_f64.ln());
        low_cap + t * (high_cap - low_cap)
    }
}

#[allow(clippy::too_many_arguments)]
fn refine_single_filter(
    filter: &mut BiquadFilter,
    grid: &ActiveGrid,
    base_residual: &[f64],
    base_eq: &[f64],
    base_pos_pk: &[f64],
    bin_weights: &[f64],
    effective_min_freq: f64,
    profile: &DeviceProfile,
    sample_rate: f64,
) -> f64 {
    let max_shelf_boost = (profile.max_boost_db + 0.5).min(3.5);
    let boost_ceiling = profile.max_boost_db + 0.5;
    let pos_pk_ceiling = profile.max_boost_db + 0.35;
    let (f_min, f_max, q_min, max_boost) = match filter.filter_type {
        FilterType::LowShelf => (
            effective_min_freq.max(40.0),
            300.0_f64.min(profile.max_freq_hz),
            0.45,
            max_shelf_boost,
        ),
        FilterType::HighShelf => (
            1_200.0_f64.max(effective_min_freq),
            10_000.0_f64.min(profile.max_freq_hz),
            0.45,
            max_shelf_boost,
        ),
        FilterType::Peaking => (
            effective_min_freq,
            profile.max_freq_hz,
            profile.min_q,
            profile.max_boost_db,
        ),
    };

    let q_max_for = |f: &BiquadFilter| -> f64 {
        match f.filter_type {
            FilterType::LowShelf | FilterType::HighShelf => 1.4,
            FilterType::Peaking => {
                freq_dep_max_q_limit(f.freq_hz, f.gain_db <= 0.0, profile.max_q)
            }
        }
    };

    filter.q = filter.q.clamp(q_min, q_max_for(filter));

    let eval = |f: &BiquadFilter| -> f64 {
        eval_filter_cost_fast(
            f,
            grid,
            base_residual,
            base_eq,
            base_pos_pk,
            bin_weights,
            boost_ceiling,
            pos_pk_ceiling,
            sample_rate,
        )
    };

    let mut best_cost = eval(filter);
    let mut step_f = 0.10; // fractional log-freq step
    let mut step_g = 2.0;  // dB
    let mut step_q = if filter.filter_type == FilterType::Peaking {
        0.35 // multiplicative log-Q step (uniform precision at Q=0.6 and Q=10.0)
    } else {
        0.20
    };

    for _ in 0..18 {
        let mut improved = false;

        // Frequency search (log-proportional)
        for dir in [-1.0_f64, 1.0] {
            let mut trial = filter.clone();
            trial.freq_hz = (trial.freq_hz * (1.0 + dir * step_f)).clamp(f_min, f_max);
            trial.q = trial.q.clamp(q_min, q_max_for(&trial));
            let c = eval(&trial);
            if c < best_cost {
                best_cost = c;
                *filter = trial;
                improved = true;
            }
        }

        // Gain search
        for dir in [-1.0_f64, 1.0] {
            let mut trial = filter.clone();
            trial.gain_db = (trial.gain_db + dir * step_g).clamp(profile.max_cut_db, max_boost);
            trial.q = trial.q.clamp(q_min, q_max_for(&trial));
            let c = eval(&trial);
            if c < best_cost {
                best_cost = c;
                *filter = trial;
                improved = true;
            }
        }

        // Q search (multiplicative log-space)
        for dir in [-1.0_f64, 1.0] {
            let mut trial = filter.clone();
            let q_cap = q_max_for(&trial);
            let factor = if dir > 0.0 {
                1.0 + step_q
            } else {
                1.0 / (1.0 + step_q)
            };
            trial.q = (trial.q * factor).clamp(q_min, q_cap);
            let c = eval(&trial);
            if c < best_cost {
                best_cost = c;
                *filter = trial;
                improved = true;
            }
        }

        if !improved {
            step_f = (step_f * 0.5).max(0.004);
            step_g = (step_g * 0.5).max(0.04);
            step_q = (step_q * 0.5).max(0.015);
            if step_f <= 0.0045 && step_g <= 0.045 && step_q <= 0.016 {
                break;
            }
        }
    }

    best_cost
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{simulate_room_measurement, SmoothingMode};

    #[test]
    fn optimizer_significantly_reduces_room_mode_error() {
        let meas = simulate_room_measurement(None);
        let smoothed = meas.raw_response.smoothed(SmoothingMode::Var);
        let profile = DeviceProfile::equalizer_apo_default();
        let sol = optimize_eq(&smoothed, TargetCurve::HarmanRoom, &profile, 48_000.0);

        assert!(!sol.filters.is_empty());
        assert!(sol.filters.len() <= profile.max_bands);
        assert!(
            sol.after_rms_db < sol.before_rms_db * 0.55,
            "Expected RMS error to drop significantly: before={:.2} dB, after={:.2} dB",
            sol.before_rms_db,
            sol.after_rms_db
        );
        assert!(sol.preamp_db <= -0.5);
    }

    #[test]
    fn auto_gain_match_handles_flat_and_room_cut_eq() {
        let freqs = crate::dsp::FrequencyResponse::log_grid();
        let flat_eq = vec![0.0_f64; freqs.len()];
        let flat_match = compute_auto_gain_match(&freqs, &flat_eq, -0.5);
        assert!(
            (flat_match.matched_bypass_preamp_db - (-0.5)).abs() < 1e-6,
            "Flat 0 dB EQ with -0.5 dB preamp should match bypass at -0.5 dB, got {}",
            flat_match.matched_bypass_preamp_db
        );

        let cut_eq: Vec<f64> = freqs
            .iter()
            .map(|&f| if f < 300.0 { -4.0 } else { -1.0 })
            .collect();
        let preamp_db = -0.5;
        let cut_match = compute_auto_gain_match(&freqs, &cut_eq, preamp_db);
        assert!(
            cut_match.matched_bypass_preamp_db < preamp_db,
            "Room-cut EQ should further attenuate bypass: bypass={}, eq_preamp={}",
            cut_match.matched_bypass_preamp_db,
            preamp_db
        );
    }

    fn make_archetype(label: &str, modes: &[(f64, f64, f64)], tilt_slope: f64) -> FrequencyResponse {
        let freqs = FrequencyResponse::log_grid();
        let spl_db = freqs
            .iter()
            .map(|&f| {
                let mut db = 75.0 + tilt_slope * (f / 1000.0).log10();
                for &(fc, gain, q) in modes {
                    let r = f / fc;
                    let bw = r - 1.0 / r;
                    db += gain / (1.0 + (q * bw).powi(2));
                }
                db
            })
            .collect();
        FrequencyResponse {
            freqs,
            spl_db,
            label: label.into(),
        }
    }

    #[test]
    fn benchmark_optimizer_three_rooms() {
        let rooms = [
            (
                "Nearfield Desk",
                make_archetype(
                    "Nearfield Desk",
                    &[(42.0, 7.5, 6.0), (85.0, 10.0, 4.5), (160.0, -5.0, 5.0), (240.0, 5.5, 5.0)],
                    -0.6,
                ),
            ),
            (
                "Boomy Bass Room",
                make_archetype(
                    "Boomy Bass Room",
                    &[(32.0, 12.0, 7.0), (48.0, 9.5, 7.5), (76.0, 11.0, 4.0), (112.0, -7.5, 6.0), (145.0, 7.0, 7.0)],
                    -0.8,
                ),
            ),
            (
                "Bright Room",
                make_archetype(
                    "Bright Room",
                    &[(55.0, 5.0, 5.5), (120.0, 4.0, 4.5), (380.0, -4.0, 4.0), (2400.0, 5.5, 3.0), (5200.0, 4.0, 3.5)],
                    0.8,
                ),
            ),
        ];

        let mut profile = DeviceProfile::equalizer_apo_default();
        profile.max_bands = 12;
        profile.max_freq_hz = 500.0;
        println!("\n=== OPTIMIZER BENCHMARK (3 Room Archetypes, Bass 24-500 Hz) ===");
        println!(
            "{:<18} | {:>10} | {:>10} | {:>9} | {:>5} | {:>8}",
            "Room", "Before RMS", "After RMS", "Reduction", "Bands", "Preamp"
        );
        println!("{}", "-".repeat(76));
        for (name, resp) in &rooms {
            let sol = optimize_eq(resp, TargetCurve::HarmanRoom, &profile, 48_000.0);
            let red = if sol.before_rms_db > 0.01 {
                (1.0 - sol.after_rms_db / sol.before_rms_db) * 100.0
            } else {
                0.0
            };
            println!(
                "{:<18} | {:>7.2} dB | {:>7.2} dB | {:>8.1}% | {:>5} | {:>+5.1} dB",
                name, sol.before_rms_db, sol.after_rms_db, red, sol.filters.len(), sol.preamp_db
            );
            assert!(sol.after_rms_db < sol.before_rms_db * 0.6);
        }
        println!();
    }

    #[test]
    fn optimizer_handles_real_sub_bass_rolloff_in_full_range() {
        let freqs = FrequencyResponse::log_grid();
        let spl_db: Vec<f64> = freqs
            .iter()
            .map(|&f| {
                // Modeled after real recordings/last_measurement.csv:
                // steep sub-bass rolloff below 36 Hz, +143 Hz & +280 Hz peaks, -3 dB treble above 3.5 kHz
                let sub = if f < 38.0 {
                    -32.0 * ((38.0_f64.ln() - f.ln()) / (38.0_f64.ln() - 20.0_f64.ln())).powf(1.3)
                } else {
                    0.0
                };
                let treble = if f > 2500.0 {
                    -3.2 * ((f / 2500.0).log2() / (12000.0_f64 / 2500.0).log2()).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let mut db = 75.5 + sub + treble;
                for &(fc, g, q) in &[
                    (52.0, -7.0, 3.0),
                    (89.0, 6.5, 5.0),
                    (143.0, 8.0, 5.5),
                    (280.0, 6.0, 4.5),
                    (1450.0, -4.0, 3.5),
                ] {
                    let r = f / fc;
                    let bw = r - 1.0 / r;
                    db += g / (1.0 + (q * bw).powi(2));
                }
                db
            })
            .collect();
        let resp = FrequencyResponse {
            freqs,
            spl_db,
            label: "Real-Shape Roll-off".into(),
        };
        let mut profile = DeviceProfile::equalizer_apo_default();
        profile.max_freq_hz = 18_000.0;
        let sol = optimize_eq(&resp, TargetCurve::HarmanRoom, &profile, 48_000.0);
        let red = (1.0 - sol.after_rms_db / sol.before_rms_db) * 100.0;
        println!(
            "\n=== REAL SUB-BASS ROLLOFF TEST (Full Range) ===\nF_low={:.1} Hz | Bands={} | RMS: {:.2} -> {:.2} dB (-{:.1}%) | Preamp: {:+.1} dB\n",
            sol.effective_min_freq_hz,
            sol.filters.len(),
            sol.before_rms_db,
            sol.after_rms_db,
            red,
            sol.preamp_db
        );
        assert!(
            sol.effective_min_freq_hz >= 30.0,
            "Expected auto-detected effective_min_freq >= 30 Hz, got {:.1} Hz",
            sol.effective_min_freq_hz
        );
        assert!(
            sol.filters.len() >= 5,
            "Expected >= 5 filters in Full Range mode, got {}",
            sol.filters.len()
        );
        assert!(
            sol.filters.iter().all(|f| f.freq_hz >= 30.0),
            "Should not place filters below speaker rolloff"
        );
        assert!(
            sol.after_rms_db <= sol.before_rms_db * 0.60,
            "Expected >= 40% RMS reduction: before={:.2}, after={:.2}",
            sol.before_rms_db,
            sol.after_rms_db
        );
    }

    #[test]
    fn shelf_filters_hit_dc_and_nyquist_targets() {
        let sr = 48_000.0;
        let ls = BiquadFilter {
            enabled: true,
            filter_type: FilterType::LowShelf,
            freq_hz: 200.0,
            gain_db: 6.0,
            q: 0.7071,
        };
        let ls_low = biquad_magnitude_db(&ls, 20.0, sr);
        let ls_high = biquad_magnitude_db(&ls, 12_000.0, sr);
        assert!((ls_low - 6.0).abs() < 0.25, "LowShelf @20Hz={ls_low:.2} dB");
        assert!(ls_high.abs() < 0.25, "LowShelf @12kHz={ls_high:.2} dB");

        let hs = BiquadFilter {
            enabled: true,
            filter_type: FilterType::HighShelf,
            freq_hz: 3000.0,
            gain_db: -5.0,
            q: 0.7071,
        };
        let hs_low = biquad_magnitude_db(&hs, 30.0, sr);
        let hs_high = biquad_magnitude_db(&hs, 18_000.0, sr);
        assert!(hs_low.abs() < 0.25, "HighShelf @30Hz={hs_low:.2} dB");
        assert!((hs_high - (-5.0)).abs() < 0.4, "HighShelf @18kHz={hs_high:.2} dB");
    }

    fn load_real_measurement_csv() -> Option<FrequencyResponse> {
        let text = std::fs::read_to_string("recordings/last_measurement.csv").ok()?;
        let mut lines = text.lines();
        let header = lines.next()?;
        let cols: Vec<&str> = header.split(',').map(|s| s.trim()).collect();
        let val_col = cols
            .iter()
            .position(|&c| c == "raw_db")
            .or_else(|| cols.iter().position(|&c| c == "measured_db"))
            .unwrap_or(1);

        let mut freqs = Vec::new();
        let mut spl_db = Vec::new();
        for line in lines {
            let parts: Vec<&str> = line.split(',').collect();
            if parts.len() > val_col {
                if let (Ok(f), Ok(m)) = (
                    parts[0].trim().parse::<f64>(),
                    parts[val_col].trim().parse::<f64>(),
                ) {
                    freqs.push(f);
                    spl_db.push(m);
                }
            }
        }
        if freqs.len() >= 20 {
            Some(FrequencyResponse {
                freqs,
                spl_db,
                label: "Real Room (last_measurement.csv)".into(),
            })
        } else {
            None
        }
    }

    fn band_rms_and_max(freqs: &[f64], pred: &[f64], target: &[f64], f_lo: f64, f_hi: f64) -> (f64, f64) {
        let mut sq = 0.0_f64;
        let mut max_abs = 0.0_f64;
        let mut cnt = 0usize;
        for ((&f, &p), &t) in freqs.iter().zip(pred.iter()).zip(target.iter()) {
            if f >= f_lo && f <= f_hi {
                let d = p - t;
                sq += d * d;
                max_abs = max_abs.max(d.abs());
                cnt += 1;
            }
        }
        let rms = if cnt > 0 { (sq / cnt as f64).sqrt() } else { 0.0 };
        (rms, max_abs)
    }

    fn fmt_f64_array(vals: &[f64]) -> String {
        let inner: Vec<String> = vals.iter().map(|v| format!("{v:.3}")).collect();
        format!("[{}]", inner.join(","))
    }

    #[test]
    fn verify_real_room_and_high_end_improvement() {
        let resp = load_real_measurement_csv().unwrap_or_else(|| {
            crate::dsp::simulate_room_measurement(None).raw_response
        });

        // Old peaking-only 12-band profile (simulated without shelves by using non-APO format)
        let old_profile = DeviceProfile {
            id: "legacy-pk-12".into(),
            name: "Legacy PK-Only 12".into(),
            format: ExportFormat::EqualizerApo,
            max_bands: 12,
            min_freq_hz: 24.0,
            max_freq_hz: 18_000.0,
            max_boost_db: 3.0,
            max_cut_db: -15.0,
            min_q: 0.7,
            max_q: 12.0,
        };
        let new_profile = DeviceProfile::equalizer_apo_default(); // 20 bands, 18 kHz, min_q 0.5, LSC/HSC/PK

        let old_sol = optimize_eq(&resp, TargetCurve::HarmanRoom, &old_profile, 48_000.0);
        let new_sol = optimize_eq(&resp, TargetCurve::HarmanRoom, &new_profile, 48_000.0);

        let f_low = new_sol.effective_min_freq_hz;
        let (base_full, _) = band_rms_and_max(&resp.freqs, &resp.spl_db, &new_sol.target_curve_db, f_low, 18_000.0);
        let (base_bass, _) = band_rms_and_max(&resp.freqs, &resp.spl_db, &new_sol.target_curve_db, f_low, 500.0);
        let (base_hf, base_hf_max) = band_rms_and_max(&resp.freqs, &resp.spl_db, &new_sol.target_curve_db, 2_000.0, 18_000.0);

        let (old_full, _) = band_rms_and_max(&resp.freqs, &old_sol.predicted_db, &new_sol.target_curve_db, f_low, 18_000.0);
        let (old_bass, _) = band_rms_and_max(&resp.freqs, &old_sol.predicted_db, &new_sol.target_curve_db, f_low, 500.0);
        let (old_hf, old_hf_max) = band_rms_and_max(&resp.freqs, &old_sol.predicted_db, &new_sol.target_curve_db, 2_000.0, 18_000.0);

        let (new_full, _) = band_rms_and_max(&resp.freqs, &new_sol.predicted_db, &new_sol.target_curve_db, f_low, 18_000.0);
        let (new_bass, _) = band_rms_and_max(&resp.freqs, &new_sol.predicted_db, &new_sol.target_curve_db, f_low, 500.0);
        let (new_hf, new_hf_max) = band_rms_and_max(&resp.freqs, &new_sol.predicted_db, &new_sol.target_curve_db, 2_000.0, 18_000.0);

        println!("\n=== REAL ROOM VERIFICATION REPORT ({}) ===", resp.label);
        println!("Effective low cutoff: {:.1} Hz", f_low);
        println!(
            "{:<22} | {:>10} | {:>10} | {:>10} | {:>10} | {:>6}",
            "Config", "Full RMS", "Bass RMS", "HF RMS", "HF MaxErr", "Bands"
        );
        println!("{}", "-".repeat(82));
        println!(
            "{:<22} | {:>7.2} dB | {:>7.2} dB | {:>7.2} dB | {:>7.2} dB | {:>6}",
            "Baseline (No EQ)", base_full, base_bass, base_hf, base_hf_max, 0
        );
        println!(
            "{:<22} | {:>7.2} dB | {:>7.2} dB | {:>7.2} dB | {:>7.2} dB | {:>6}",
            "12-Band (LSC/HSC/PK)", old_full, old_bass, old_hf, old_hf_max, old_sol.filters.len()
        );
        println!(
            "{:<22} | {:>7.2} dB | {:>7.2} dB | {:>7.2} dB | {:>7.2} dB | {:>6}",
            "20-Band (LSC/HSC/PK)", new_full, new_bass, new_hf, new_hf_max, new_sol.filters.len()
        );
        println!("New Preamp: {:+.1} dB | Filters:", new_sol.preamp_db);
        for (i, f) in new_sol.filters.iter().enumerate() {
            println!(
                "  F{}: {} Fc {:>7.1} Hz  Gain {:>+5.1} dB  Q {:>4.2}",
                i + 1,
                f.filter_type.apo_code(),
                f.freq_hz,
                f.gain_db,
                f.q
            );
        }

        // Write verification_report.json for external charting/analysis
        let _ = std::fs::create_dir_all("recordings");
        let filters_json: Vec<String> = new_sol
            .filters
            .iter()
            .map(|f| {
                format!(
                    r#"{{"type":"{}","freq_hz":{:.1},"gain_db":{:.1},"q":{:.2}}}"#,
                    f.filter_type.apo_code(),
                    f.freq_hz,
                    f.gain_db,
                    f.q
                )
            })
            .collect();
        let json = format!(
            r#"{{
  "source": "{}",
  "effective_min_freq_hz": {:.2},
  "metrics": {{
    "baseline": {{"full_rms": {:.3}, "bass_rms": {:.3}, "hf_rms": {:.3}, "hf_max": {:.3}, "bands": 0}},
    "old_12":   {{"full_rms": {:.3}, "bass_rms": {:.3}, "hf_rms": {:.3}, "hf_max": {:.3}, "bands": {}}},
    "new_20":   {{"full_rms": {:.3}, "bass_rms": {:.3}, "hf_rms": {:.3}, "hf_max": {:.3}, "bands": {}, "preamp_db": {:.1}}}
  }},
  "filters": [{}],
  "freqs": {},
  "measured_db": {},
  "target_db": {},
  "old_predicted_db": {},
  "new_predicted_db": {},
  "new_eq_db": {}
}}
"#,
            resp.label,
            f_low,
            base_full,
            base_bass,
            base_hf,
            base_hf_max,
            old_full,
            old_bass,
            old_hf,
            old_hf_max,
            old_sol.filters.len(),
            new_full,
            new_bass,
            new_hf,
            new_hf_max,
            new_sol.filters.len(),
            new_sol.preamp_db,
            filters_json.join(","),
            fmt_f64_array(&resp.freqs),
            fmt_f64_array(&resp.spl_db),
            fmt_f64_array(&new_sol.target_curve_db),
            fmt_f64_array(&old_sol.predicted_db),
            fmt_f64_array(&new_sol.predicted_db),
            fmt_f64_array(&new_sol.eq_curve_db),
        );
        let _ = std::fs::write("recordings/verification_report.json", json);

        assert!(
            new_full <= old_full + 0.05,
            "New 20-band optimizer should beat or match 12-band: new={new_full:.2}, old={old_full:.2}"
        );
        assert!(
            new_hf <= old_hf + 0.05,
            "New 20-band optimizer should beat or match 12-band in HF: new={new_hf:.2}, old={old_hf:.2}"
        );
        assert!(new_full < base_full * 0.60, "Expected >=40% full-range RMS reduction");
    }

    fn freq_dep_max_q(freq_hz: f64) -> f64 {
        if freq_hz <= 350.0 {
            10.0
        } else if freq_hz >= 500.0 {
            3.5
        } else {
            let t = (freq_hz.ln() - 350.0_f64.ln()) / (500.0_f64.ln() - 350.0_f64.ln());
            10.0 + t * (3.5 - 10.0)
        }
    }

    fn apply_freq_dep_q_cap(filters: &[BiquadFilter]) -> Vec<BiquadFilter> {
        filters
            .iter()
            .map(|f| {
                let mut c = f.clone();
                if c.filter_type == FilterType::Peaking {
                    c.q = c.q.min(freq_dep_max_q(c.freq_hz));
                }
                c
            })
            .collect()
    }

    fn shift_comb_response(base: &FrequencyResponse, shift_cm: f64) -> FrequencyResponse {
        // Above ~400 Hz, moving the head by ±15 cm shifts desk/wall comb-filter path lengths
        // (λ = c / f; 15 cm shift = ~0.44 ms delay shift -> phase shifts linearly with frequency).
        let delay_s = shift_cm / 34_300.0;
        let spl_db = base
            .freqs
            .iter()
            .zip(base.spl_db.iter())
            .map(|(&f, &db)| {
                if f < 400.0 {
                    db
                } else {
                    let blend = ((f - 400.0) / 800.0).clamp(0.0, 1.0);
                    let comb_delta = 3.2 * blend * (2.0 * PI * f * delay_s).sin();
                    db + comb_delta
                }
            })
            .collect();
        FrequencyResponse {
            freqs: base.freqs.clone(),
            spl_db,
            label: format!("Shift {shift_cm:+.0}cm"),
        }
    }

    #[test]
    fn benchmark_parameter_grid_and_spatial_robustness() {
        let boosts = [0.0_f64, 2.0, 3.0, 4.5, 6.0];
        let real_resp = load_real_measurement_csv().unwrap_or_else(|| {
            crate::dsp::simulate_room_measurement(None).raw_response
        });
        let shifts = [-15.0_f64, -7.5, 0.0, 7.5, 15.0];

        println!("\n=== PARAMETER GRID: REAL ROOM (recordings/last_measurement.csv, 20 bands, Full Range) ===");
        println!(
            "{:<10} | {:<11} | {:>9} | {:>9} | {:>9} | {:>8} | {:>5}",
            "MaxBoost", "Q Policy", "Full RMS", "Bass RMS", "HF RMS", "Preamp", "Bands"
        );
        println!("{}", "-".repeat(78));

        for &max_boost in &boosts {
            let mut profile = DeviceProfile::equalizer_apo_default();
            profile.max_boost_db = max_boost;
            profile.max_q = 12.0;

            let sol = optimize_eq(&real_resp, TargetCurve::HarmanRoom, &profile, 48_000.0);
            let f_low = sol.effective_min_freq_hz;

            // 1. Flat Q (max_q = 12.0 everywhere)
            let (full_flat, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, f_low, 18_000.0);
            let (bass_flat, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, f_low, 500.0);
            let (hf_flat, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, 2_000.0, 18_000.0);
            println!(
                "{:>6.1} dB  | {:<11} | {:>6.2} dB | {:>6.2} dB | {:>6.2} dB | {:>+5.1} dB | {:>5}",
                max_boost, "Flat (Q12)", full_flat, bass_flat, hf_flat, sol.preamp_db, sol.filters.len()
            );

            // 2. Frequency-Dependent Q (Q<=10 <350Hz, taper 350..500Hz, Q<=3.5 >500Hz)
            let capped_filters = apply_freq_dep_q_cap(&sol.filters);
            let capped_eq = evaluate_filter_bank(&capped_filters, &real_resp.freqs, 48_000.0);
            let capped_pred: Vec<f64> = real_resp
                .spl_db
                .iter()
                .zip(capped_eq.iter())
                .map(|(&m, &e)| m + e)
                .collect();
            let capped_max_boost = capped_eq.iter().copied().fold(0.0_f64, f64::max);
            let capped_preamp = if capped_max_boost > 0.05 {
                -(((capped_max_boost + 0.5) * 10.0).ceil() / 10.0)
            } else {
                -0.5
            };
            let (full_fq, _) = band_rms_and_max(&real_resp.freqs, &capped_pred, &sol.target_curve_db, f_low, 18_000.0);
            let (bass_fq, _) = band_rms_and_max(&real_resp.freqs, &capped_pred, &sol.target_curve_db, f_low, 500.0);
            let (hf_fq, _) = band_rms_and_max(&real_resp.freqs, &capped_pred, &sol.target_curve_db, 2_000.0, 18_000.0);
            println!(
                "{:>6.1} dB  | {:<11} | {:>6.2} dB | {:>6.2} dB | {:>6.2} dB | {:>+5.1} dB | {:>5}",
                max_boost, "FreqDep Q", full_fq, bass_fq, hf_fq, capped_preamp, capped_filters.len()
            );
        }

        // Spatial Head-Movement Robustness (±15 cm across 5 positions)
        let sim_rooms = [
            ("Nearfield Desk", crate::dsp::simulate_room_measurement(None).raw_response),
            ("Boomy Bass Room", make_archetype("Boomy", &[(32.0, 12.0, 7.0), (48.0, 9.5, 7.5), (76.0, 11.0, 4.0), (112.0, -7.5, 6.0), (145.0, 7.0, 7.0), (920.0, 4.0, 7.0), (2400.0, -5.0, 8.0)], -0.8)),
            ("Bright Room", make_archetype("Bright", &[(55.0, 5.0, 5.5), (120.0, 4.0, 4.5), (380.0, -4.0, 4.0), (1800.0, 5.5, 8.5), (5200.0, 4.0, 6.0)], 0.8)),
        ];

        println!("\n=== SPATIAL HEAD-MOVEMENT ROBUSTNESS (±15 cm, 5 positions, comb shift > 400 Hz) ===");
        println!(
            "{:<16} | {:<10} | {:<11} | {:>9} | {:>12} | {:>8}",
            "Room", "MaxBoost", "Q Policy", "OnAxis", "OffCtr(5pos)", "Preamp"
        );
        println!("{}", "-".repeat(82));

        for (rname, base) in &sim_rooms {
            let shifted_positions: Vec<FrequencyResponse> =
                shifts.iter().map(|&cm| shift_comb_response(base, cm)).collect();
            for &max_boost in &[0.0_f64, 3.0, 6.0] {
                let mut profile = DeviceProfile::equalizer_apo_default();
                profile.max_boost_db = max_boost;
                profile.max_q = 12.0;

                // Optimize at center position (0 cm)
                let sol = optimize_eq(base, TargetCurve::HarmanRoom, &profile, 48_000.0);
                let f_low = sol.effective_min_freq_hz;

                for (pol_name, flts) in [
                    ("Flat (Q12)", sol.filters.clone()),
                    ("FreqDep Q", apply_freq_dep_q_cap(&sol.filters)),
                ] {
                    let eq_curve = evaluate_filter_bank(&flts, &base.freqs, 48_000.0);
                    let max_b = eq_curve.iter().copied().fold(0.0_f64, f64::max);
                    let preamp = if max_b > 0.05 { -(((max_b + 0.5) * 10.0).ceil() / 10.0) } else { -0.5 };

                    let on_pred: Vec<f64> = base.spl_db.iter().zip(eq_curve.iter()).map(|(&m, &e)| m + e).collect();
                    let (on_rms, _) = band_rms_and_max(&base.freqs, &on_pred, &sol.target_curve_db, f_low, 18_000.0);

                    let mut off_sum = 0.0_f64;
                    for sh in &shifted_positions {
                        let sp: Vec<f64> = sh.spl_db.iter().zip(eq_curve.iter()).map(|(&m, &e)| m + e).collect();
                        let (r, _) = band_rms_and_max(&sh.freqs, &sp, &sol.target_curve_db, f_low, 18_000.0);
                        off_sum += r;
                    }
                    let off_rms = off_sum / shifted_positions.len() as f64;
                    println!(
                        "{:<16} | {:>6.1} dB  | {:<11} | {:>6.2} dB | {:>9.2} dB | {:>+5.1} dB",
                        rname, max_boost, pol_name, on_rms, off_rms, preamp
                    );
                }
            }
        }
        println!();
    }

    #[test]
    fn benchmark_all_settings_matrix() {
        let real_resp = load_real_measurement_csv().unwrap_or_else(|| {
            crate::dsp::simulate_room_measurement(None).raw_response
        });
        let eval_ref = real_resp.smoothed(SmoothingMode::Oct1_12);
        let base_profile = DeviceProfile::equalizer_apo_default();
        let ref_sol = optimize_eq(&eval_ref, TargetCurve::HarmanRoom, &base_profile, 48_000.0);
        let f_low = ref_sol.effective_min_freq_hz;

        let mut json = String::from("{\n");

        // 1. SmoothingMode sweep (optimize on smoothed, evaluate against high-res 1/12 Oct)
        println!("\n=== 1. SMOOTHING MODE MATRIX (Real Room, eval on 1/12 Oct, 20 bands, Full Range) ===");
        println!(
            "{:<12} | {:>9} | {:>9} | {:>9} | {:>8} | {:>5}",
            "Smoothing", "Full RMS", "Bass RMS", "HF RMS", "Preamp", "Bands"
        );
        println!("{}", "-".repeat(66));
        json.push_str("  \"smoothing\": [");
        let mut sm_entries = Vec::new();
        for mode in SmoothingMode::ALL {
            let opt_in = real_resp.smoothed(mode);
            let sol = optimize_eq(&opt_in, TargetCurve::HarmanRoom, &base_profile, 48_000.0);
            let eq_curve = evaluate_filter_bank(&sol.filters, &eval_ref.freqs, 48_000.0);
            let eval_pred: Vec<f64> = eval_ref.spl_db.iter().zip(eq_curve.iter()).map(|(&m, &e)| m + e).collect();
            let (full_rms, _) = band_rms_and_max(&eval_ref.freqs, &eval_pred, &sol.target_curve_db, f_low, 18_000.0);
            let (bass_rms, _) = band_rms_and_max(&eval_ref.freqs, &eval_pred, &sol.target_curve_db, f_low, 500.0);
            let (hf_rms, _) = band_rms_and_max(&eval_ref.freqs, &eval_pred, &sol.target_curve_db, 2_000.0, 18_000.0);
            println!(
                "{:<12} | {:>6.2} dB | {:>6.2} dB | {:>6.2} dB | {:>+5.1} dB | {:>5}",
                mode.label(), full_rms, bass_rms, hf_rms, sol.preamp_db, sol.filters.len()
            );
            sm_entries.push(format!(
                r#"{{"mode":"{}","full_rms":{:.3},"bass_rms":{:.3},"hf_rms":{:.3},"preamp_db":{:.1},"bands":{}}}"#,
                mode.label(), full_rms, bass_rms, hf_rms, sol.preamp_db, sol.filters.len()
            ));
        }
        json.push_str(&sm_entries.join(","));
        json.push_str("],\n");

        // 2. max_bands sweep
        println!("\n=== 2. MAX BANDS MATRIX (Real Room, Full Range, Harman) ===");
        println!(
            "{:<12} | {:>9} | {:>9} | {:>9} | {:>8} | {:>5}",
            "MaxBands", "Full RMS", "Bass RMS", "HF RMS", "Preamp", "Used"
        );
        println!("{}", "-".repeat(66));
        json.push_str("  \"max_bands\": [");
        let mut mb_entries = Vec::new();
        for bands in [8usize, 12, 16, 20] {
            let mut p = base_profile.clone();
            p.max_bands = bands;
            let sol = optimize_eq(&real_resp, TargetCurve::HarmanRoom, &p, 48_000.0);
            let (full_rms, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, f_low, 18_000.0);
            let (bass_rms, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, f_low, 500.0);
            let (hf_rms, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, 2_000.0, 18_000.0);
            println!(
                "{:<12} | {:>6.2} dB | {:>6.2} dB | {:>6.2} dB | {:>+5.1} dB | {:>5}",
                bands, full_rms, bass_rms, hf_rms, sol.preamp_db, sol.filters.len()
            );
            mb_entries.push(format!(
                r#"{{"max_bands":{},"full_rms":{:.3},"bass_rms":{:.3},"hf_rms":{:.3},"preamp_db":{:.1},"used":{}}}"#,
                bands, full_rms, bass_rms, hf_rms, sol.preamp_db, sol.filters.len()
            ));
        }
        json.push_str(&mb_entries.join(","));
        json.push_str("],\n");

        // 3. TargetCurve sweep
        println!("\n=== 3. TARGET CURVE MATRIX (Real Room, 20 bands, Full Range) ===");
        println!(
            "{:<14} | {:>9} | {:>9} | {:>9} | {:>8} | {:>11}",
            "Target", "Base RMS", "After RMS", "HF RMS", "Preamp", "BypassMatch"
        );
        println!("{}", "-".repeat(74));
        json.push_str("  \"target_curve\": [");
        let mut tc_entries = Vec::new();
        for tc in TargetCurve::ALL {
            let sol = optimize_eq(&real_resp, tc, &base_profile, 48_000.0);
            let (base_rms, _) = band_rms_and_max(&real_resp.freqs, &real_resp.spl_db, &sol.target_curve_db, f_low, 18_000.0);
            let (after_rms, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, f_low, 18_000.0);
            let (hf_rms, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, 2_000.0, 18_000.0);
            println!(
                "{:<14} | {:>6.2} dB | {:>6.2} dB | {:>6.2} dB | {:>+5.1} dB | {:>+8.1} dB",
                tc.label(), base_rms, after_rms, hf_rms, sol.preamp_db, sol.auto_gain.matched_bypass_preamp_db
            );
            tc_entries.push(format!(
                r#"{{"target":"{}","base_rms":{:.3},"after_rms":{:.3},"hf_rms":{:.3},"preamp_db":{:.1},"bypass_match_db":{:.1}}}"#,
                tc.label(), base_rms, after_rms, hf_rms, sol.preamp_db, sol.auto_gain.matched_bypass_preamp_db
            ));
        }
        json.push_str(&tc_entries.join(","));
        json.push_str("],\n");

        // 4. FreqRangePreset sweep
        println!("\n=== 4. FREQ RANGE MATRIX (Real Room, 20 bands, Harman) ===");
        println!(
            "{:<18} | {:>9} | {:>9} | {:>9} | {:>8} | {:>5}",
            "Range", "Full RMS", "Bass RMS", "HF RMS", "Preamp", "Bands"
        );
        println!("{}", "-".repeat(72));
        json.push_str("  \"freq_range\": [");
        let mut fr_entries = Vec::new();
        for (name, max_hz) in [("Bass (24-500 Hz)", 500.0_f64), ("Full (24-18k Hz)", 18_000.0)] {
            let mut p = base_profile.clone();
            p.max_freq_hz = max_hz;
            let sol = optimize_eq(&real_resp, TargetCurve::HarmanRoom, &p, 48_000.0);
            let (full_rms, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, f_low, 18_000.0);
            let (bass_rms, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, f_low, 500.0);
            let (hf_rms, _) = band_rms_and_max(&real_resp.freqs, &sol.predicted_db, &sol.target_curve_db, 2_000.0, 18_000.0);
            println!(
                "{:<18} | {:>6.2} dB | {:>6.2} dB | {:>6.2} dB | {:>+5.1} dB | {:>5}",
                name, full_rms, bass_rms, hf_rms, sol.preamp_db, sol.filters.len()
            );
            fr_entries.push(format!(
                r#"{{"range":"{}","full_rms":{:.3},"bass_rms":{:.3},"hf_rms":{:.3},"preamp_db":{:.1},"bands":{}}}"#,
                name, full_rms, bass_rms, hf_rms, sol.preamp_db, sol.filters.len()
            ));
        }
        json.push_str(&fr_entries.join(","));
        json.push_str("]\n}\n");

        let _ = std::fs::create_dir_all("recordings");
        let _ = std::fs::write("recordings/all_settings_verification.json", json);
        println!();
    }

    #[test]
    fn real_recordings_flat_harman_studio_bass_accuracy_benchmark() {
        let store = crate::history::MeasurementHistoryStore::default();
        let entries = store.load_all();
        if entries.is_empty() {
            return;
        }
        let profile = DeviceProfile::equalizer_apo_default();
        println!("\n=== REAL RECORDINGS OPTIMIZER BENCHMARK (20-Band Full Range, VAR) ===");
        println!(
            "{:<36} | {:<7} | {:>6} | {:>6} | {:>9} | {:>8} | {:>6} | {:>4}",
            "Recording", "Target", "Before", "After", "Bass RMS", "BassMean", "MaxEQ+", "Bnds"
        );
        println!("{}", "-".repeat(104));

        for entry in &entries {
            let smoothed = entry.smoothed(SmoothingMode::Var);
            for target in TargetCurve::ALL {
                let sol = optimize_eq(&smoothed, target, &profile, entry.sample_rate as f64);
                let mut bass_sq = 0.0;
                let mut bass_sum = 0.0;
                let mut bass_cnt = 0usize;
                for ((&f, &p), &t) in smoothed
                    .freqs
                    .iter()
                    .zip(sol.predicted_db.iter())
                    .zip(sol.target_curve_db.iter())
                {
                    if f >= sol.effective_min_freq_hz && f <= 250.0 {
                        let e = p - t;
                        bass_sq += e * e;
                        bass_sum += e;
                        bass_cnt += 1;
                    }
                }
                let bass_rms = if bass_cnt > 0 {
                    (bass_sq / bass_cnt as f64).sqrt()
                } else {
                    0.0
                };
                let bass_mean = if bass_cnt > 0 {
                    bass_sum / bass_cnt as f64
                } else {
                    0.0
                };
                let max_eq = sol
                    .eq_curve_db
                    .iter()
                    .copied()
                    .fold(0.0_f64, |a, b| a.max(b));
                let tc_short = match target {
                    TargetCurve::HarmanRoom => "Harman",
                    TargetCurve::StudioHouse => "Studio",
                    TargetCurve::Flat => "Flat",
                };
                println!(
                    "{:<36} | {:<7} | {:>5.2}d | {:>5.2}d | {:>7.2} dB | {:>+6.2} dB | {:>+5.2}d | {:>4}",
                    entry.id,
                    tc_short,
                    sol.before_rms_db,
                    sol.after_rms_db,
                    bass_rms,
                    bass_mean,
                    max_eq,
                    sol.filters.len()
                );

                // Specifically enforce the user's latest measurement Flat bass accuracy
                if entry.id == "measurement_1798633624_combined" && target == TargetCurve::Flat {
                    assert!(
                        sol.after_rms_db < 1.50,
                        "Expected Flat full-range RMS < 1.50 dB on latest recording, got {:.2}",
                        sol.after_rms_db
                    );
                    assert!(
                        bass_mean.abs() < 0.80,
                        "Expected Flat bass mean within ±0.80 dB of target, got {:+.2}",
                        bass_mean
                    );
                }
                // Enforce safe cumulative boost ceiling across ALL recordings (even severe HF roll-off)
                assert!(
                    max_eq <= profile.max_boost_db + 1.2,
                    "Cumulative EQ boost exceeded safe limit on {} {:?}: {:+.2} dB",
                    entry.id,
                    target,
                    max_eq
                );
            }
        }
    }
}
