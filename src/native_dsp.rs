//! Original conditional M10 dual-rate DSP design. This module performs no I/O.
//! It models a complementary high path plus two M=4 down/up sampling stages.
//! Firmware deriving the same complement from SetCommonDRFIR is UNVERIFIED.
//! No proprietary coefficients or optimization algorithms are included.
use crate::dsp::{self, Point};
use anyhow::{ensure, Context, Result};
use rustfft::{num_complex::Complex, FftPlanner};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

const M: usize = 4;
const PHASES: usize = 16;
// Additional sample-peak margin for refitted filters, on top of f32 rounding.
const REFIT_MARGIN_DB: f64 = 0.1;
const STAGE_TAPS: usize = 75;
const COMMON_DELAY: usize = 370;
const HIGH_ACTIVE_TAPS: usize = 1023;
const LOW_ACTIVE_TAPS: usize = 129;
const HIGH_DELAY: usize = 513;
/// Unity/reference delay. Minimum-phase correction adds frequency-dependent phase,
/// so this is not a claim of constant group delay for every corrected frequency.
pub const TOTAL_DELAY_SAMPLES: usize = 1394;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NativeCell {
    pub variant: i32,
    pub sample_rate: u32,
    pub sub_sampling_factor: u32,
    pub cascade_number: u32,
    pub fir_hi: Vec<f32>,
    pub fir_lo: Vec<f32>,
    pub delay_hi: u32,
    /// Conservative upper bound on the actual modeled gain, in dB (not linear).
    pub max_gain_db: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RateDesign {
    pub common_lowpass: Vec<f32>,
    pub diagonal: NativeCell,
    pub zero_cross: NativeCell,
    pub model: ModelCheck,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelCheck {
    /// Upper curtain after applying the bandwidth limit of this rate.
    #[serde(default)]
    pub upper_hz: f64,
    pub max_shape_error_db: f64,
    /// Phase difference where both modeled complementary paths contribute materially.
    #[serde(default)]
    pub max_crossover_phase_error_deg: f64,
    #[serde(default)]
    pub worst_shape_hz: f64,
    /// Requested correction shape before the shared headroom attenuation.
    #[serde(default)]
    pub requested_response: Vec<Point>,
    /// Complete modeled correction with uniform headroom attenuation removed.
    /// Compare directly with requested_response; this is simulation, not acoustic data.
    #[serde(default)]
    pub achieved_response: Vec<Point>,
    /// Full user target and predicted room shape, before uniform attenuation.
    /// Only frequencies supported by the measured room response are included.
    #[serde(default)]
    pub target_response: Vec<Point>,
    #[serde(default)]
    pub predicted_room_response: Vec<Point>,
    /// Residual against the full room target within the correction curtains.
    /// May remain large because intentional boost/cut limits cannot fill deep nulls.
    #[serde(default)]
    pub max_target_error_db: f64,
    #[serde(default)]
    pub worst_target_hz: f64,
    #[serde(default)]
    pub max_full_band_target_error_db: f64,
    pub max_alias_amplitude_db: f64,
    /// Induced peak bound: |output| <= this * max |input| in the modeled system.
    pub induced_peak_bound: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NativeDesign {
    pub rates: Vec<RateDesign>,
    /// Shared attenuation, applied identically to both branches and all three rates.
    pub attenuation_db: f64,
    pub hardware_validated: bool,
    pub topology_assumption: String,
    #[serde(default)]
    pub design_strategy: String,
    #[serde(default)]
    pub linear_phase_rejection: Option<String>,
}

/// Match overall level across independently designed speakers by adding cuts.
/// Never increase the gain of a design whose peak bound already sets its headroom.
pub fn align_speaker_headroom(designs: &mut [NativeDesign]) -> Result<f64> {
    ensure!(!designs.is_empty(), "no native speaker designs");
    ensure!(
        designs
            .iter()
            .all(|d| d.attenuation_db.is_finite() && d.attenuation_db >= 0.),
        "invalid speaker attenuation"
    );
    let common = designs
        .iter()
        .map(|d| d.attenuation_db)
        .fold(0_f64, f64::max);
    for design in designs {
        let additional = common - design.attenuation_db;
        if additional > 0. {
            let scale = 10_f64.powf(-additional / 20.);
            for rate in &mut design.rates {
                for tap in rate
                    .diagonal
                    .fir_hi
                    .iter_mut()
                    .chain(&mut rate.diagonal.fir_lo)
                {
                    *tap = (*tap as f64 * scale) as f32;
                }
                rate.model.induced_peak_bound =
                    induced_peak_bound(&all_phase_impulses(&rate.diagonal, &rate.common_lowpass)?);
                ensure!(
                    rate.model.induced_peak_bound <= 1.000001,
                    "speaker headroom alignment failed"
                );
                rate.model.max_alias_amplitude_db -= additional;
            }
        }
        design.attenuation_db = common;
    }
    Ok(common)
}

/// Leave room for the high curtain to reach unity before each variant's Nyquist.
/// The 32 kHz variant ends at 15,680 Hz. Both higher rates can reach 20 kHz.
pub fn upper_limit(requested_hz: f64, rate: u32) -> f64 {
    requested_hz.min(0.49 * f64::from(rate))
}

pub fn validate_range(low_hz: f64, high_hz: f64, max_boost_db: f64) -> Result<()> {
    ensure!(
        low_hz >= 20. && high_hz <= 20000. && low_hz < high_hz,
        "Choose a correction range between 20 Hz and 20 kHz in Shape sound."
    );
    ensure!(
        low_hz < upper_limit(high_hz, 32000),
        "The lower limit must be below 15,680 Hz for the 32 kHz M10 filter."
    );
    ensure!(
        (0. ..=6.).contains(&max_boost_db),
        "Set maximum boost between 0 and 6 dB in Shape sound."
    );
    Ok(())
}

/// Design and validate every diagonal variant plus its silent cross variant.
pub fn design(
    measured: &[Point],
    target: &[Point],
    low_hz: f64,
    high_hz: f64,
    max_boost_db: f64,
) -> Result<NativeDesign> {
    dsp::interpolate(measured, 1000.)?;
    dsp::interpolate(target, 1000.)?;
    validate_range(low_hz, high_hz, max_boost_db)?;
    ensure!(
        low_hz >= measured[0].hz && high_hz <= measured[measured.len() - 1].hz,
        "native correction curtains exceed measured support"
    );
    design_with_limit(
        measured,
        target,
        low_hz,
        high_hz,
        GainCurve::new(max_boost_db),
        false,
    )
}

// Limit the gain curve, never individual audio samples. Positive lifts
// roll into the user's ceiling. A shared strength retains relative depth
// across the spectrum when a lower budget requires less correction.
#[derive(Clone, Copy)]
struct GainCurve {
    boost: f64,
    strength: Option<f64>,
}
impl GainCurve {
    fn new(boost: f64) -> Self {
        Self {
            boost,
            strength: None,
        }
    }
    fn apply(self, request: f64) -> f64 {
        let Some(strength) = self.strength else {
            return request.clamp(-24., self.boost);
        };
        let knee = self.boost * 0.6;
        let bounded = if request <= knee || self.boost == 0. {
            request.clamp(-24., self.boost)
        } else {
            let width = self.boost - knee;
            knee + width * ((request - knee) / width).tanh()
        };
        strength * bounded
    }
}

fn design_with_limit(
    measured: &[Point],
    target: &[Point],
    low: f64,
    high: f64,
    gain: GainCurve,
    prefer_long: bool,
) -> Result<NativeDesign> {
    if prefer_long {
        return design_impl(measured, target, low, high, gain, true);
    }
    match design_impl(measured, target, low, high, gain, false) {
        Ok(design) => Ok(design),
        Err(linear_error) => {
            let mut design = design_impl(measured, target, low, high, gain, true)?;
            design.linear_phase_rejection = Some(linear_error.to_string());
            Ok(design)
        }
    }
}

/// How the chosen stereo trim compares with full-strength correction.
/// The maximum is a budget for uniform attenuation, not an SPL prediction.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LevelReport {
    pub full_attenuation_db: f64,
    pub budget_db: f64,
    pub correction_strength: f64,
}

pub(crate) fn stereo_design(
    stereo: &[(&str, Vec<Point>); 2],
    target: &[Point],
    low: f64,
    high: f64,
    boost: f64,
    budget: Option<f64>,
) -> Result<(Vec<NativeDesign>, Option<LevelReport>)> {
    let mut full = Vec::with_capacity(2);
    for (name, m) in stereo {
        full.push(
            design(m, target, low, high, boost)
                .with_context(|| format!("{name} speaker filter"))?,
        );
    }
    let Some(budget_db) = budget else {
        return Ok((full, None));
    };
    ensure!(
        (3. ..=12.).contains(&budget_db),
        "Invalid M10 attenuation budget"
    );
    let full_attenuation_db = full.iter().map(|d| d.attenuation_db).fold(0., f64::max);
    let mut report = LevelReport {
        budget_db,
        full_attenuation_db,
        correction_strength: 1.,
    };
    if full_attenuation_db <= budget_db {
        return Ok((full, Some(report)));
    }
    let long = full
        .iter()
        .map(|d| d.linear_phase_rejection.is_some())
        .collect::<Vec<_>>();
    let common = original_lowpass();
    let processed = stereo.each_ref().map(|(_, m)| {
        if high > 500. {
            smooth_upper_band(m)
        } else {
            m.clone()
        }
    });
    // Phase zero only guides the search. Actual normalization always uses all
    // 16 phases, including resampling effects, for every rate on both channels.
    let estimate = |strength: f64| -> Result<f64> {
        let mut peak = 1_f64;
        for (m, &long) in processed.iter().zip(&long) {
            for (i, rate) in RATES.into_iter().enumerate() {
                let cell = make_cell(
                    m,
                    target,
                    (low, upper_limit(high, rate)),
                    GainCurve {
                        boost,
                        strength: Some(strength),
                    },
                    long,
                    i,
                );
                let h = simulate(&cell, &common, &[1.])?;
                peak = peak.max(h.iter().map(|v| v.abs()).sum());
            }
        }
        Ok(20. * peak.log10())
    };
    let (mut left, mut right) = (0., 1.);
    let search_limit = budget_db - REFIT_MARGIN_DB - 0.03;
    if estimate(1.)? <= search_limit {
        left = 1.;
    } else {
        for _ in 0..8 {
            let mid = (left + right) * 0.5;
            if estimate(mid)? <= search_limit {
                left = mid;
            } else {
                right = mid;
            }
        }
    }
    // The estimate is neither a proof nor guaranteed monotonic. Only a fully
    // checked result may leave this function. Back off if fitting changed it.
    for factor in [1., 0.90, 0.75, 0.5] {
        let strength = left * factor;
        if strength < 0.1 {
            break;
        }
        let designs = stereo
            .iter()
            .zip(&long)
            .map(|((_, m), &use_long)| {
                design_with_limit(
                    m,
                    target,
                    low,
                    high,
                    GainCurve {
                        boost,
                        strength: Some(strength),
                    },
                    use_long,
                )
            })
            .collect::<Result<Vec<_>>>();
        if let Ok(pair) = designs {
            if pair.iter().all(|d| d.attenuation_db <= budget_db) {
                report.correction_strength = strength;
                return Ok((pair, Some(report)));
            }
        }
    }
    anyhow::bail!("Cannot meet the M10 level budget within filter limits. Allow more attenuation or choose full correction.")
}

/// Average the *measured level* in dB on a log-frequency grid. A Gaussian
/// with 1/6-octave full width at half maximum suppresses narrow spatial
/// ripples in the mids/treble. Do not smooth the target or the bass.
/// Sample a fixed grid so adding knots to the input does not overweight them.
fn smooth_upper_band(measured: &[Point]) -> Vec<Point> {
    measured
        .iter()
        .map(|p| {
            if p.hz <= 400. {
                return p.clone();
            }
            let mut total = 0.;
            let mut weight = 0.;
            for i in -6..=6 {
                let octaves = f64::from(i) / 24.;
                let hz = p.hz * 2_f64.powf(octaves);
                if hz < measured[0].hz || hz > measured[measured.len() - 1].hz {
                    continue;
                }
                let w = 2_f64.powf(-4. * (6. * octaves).powi(2));
                total += w * at(measured, hz);
                weight += w;
            }
            let blend = ((p.hz - 400.) / 200.).min(1.);
            Point {
                hz: p.hz,
                db: p.db + blend * (total / weight - p.db),
            }
        })
        .collect()
}

/// Reduce ringing before normalization. ADMM alternates a time-domain L1
/// penalty with projection near the original complex frequency response.
/// This is a candidate generator only. Acceptance checks the actual 16-phase
/// transfer, not the optimization objective or a frequency-only peak.
fn compact_fir(taps: &mut [f64], start: usize, rate: f64, main_rate: f64, (low, high): (f64, f64)) {
    const N: usize = 4096;
    let mut planner = FftPlanner::new();
    let forward = planner.plan_fft_forward(N);
    let inverse = planner.plan_fft_inverse(N);
    let mut z = vec![Complex::default(); N];
    for (v, &tap) in z.iter_mut().zip(taps.iter()) {
        v.re = tap;
    }
    let mut base = z.clone();
    forward.process(&mut base);
    let mut dual = vec![0.; N];
    let mut work = vec![Complex::default(); N];
    let limits = (0..=N / 2)
        .map(|i| {
            let f = rate * i as f64 / N as f64;
            let overlap = (0.19..=0.44).contains(&(f * 16. / main_rate));
            let radius = if f < low || f > high { 0.012 } else { 0.063 };
            (radius, if overlap { 0.002 } else { radius })
        })
        .collect::<Vec<_>>();
    for _ in 0..40 {
        for i in 0..N {
            let v = z[i].re - dual[i];
            let x = if (start..taps.len()).contains(&i) {
                let shrunk = v.signum() * (v.abs() - 0.001).max(0.);
                taps[i] = shrunk;
                shrunk
            } else {
                0.
            };
            work[i] = Complex::new(x + dual[i], 0.);
        }
        forward.process(&mut work);
        for (i, &(radius, phase)) in limits.iter().enumerate() {
            let reference = base[i];
            let power = reference.norm_sqr();
            let mut error = (work[i] - reference) * reference.conj() / power.max(1e-20);
            error.im = error.im.clamp(-phase, phase);
            error *= radius / error.norm().max(radius);
            work[i] = reference * (1. + error);
            if i > 0 && i < N / 2 {
                work[N - i] = work[i].conj();
            }
        }
        inverse.process(&mut work);
        for i in 0..N {
            z[i].re = work[i].re / N as f64;
            dual[i] += taps.get(i).copied().unwrap_or(0.) - z[i].re;
        }
    }
}

const RATES: [u32; 3] = [32000, 44100, 48000];
fn make_cell(
    measured: &[Point],
    target: &[Point],
    (low_hz, high_hz): (f64, f64),
    curve: GainCurve,
    minimum_phase: bool,
    i: usize,
) -> NativeCell {
    let rate = RATES[i];
    let (mut hi, mut lo) = if minimum_phase {
        matched_minimum_phase(measured, target, rate as f64, (low_hz, high_hz), curve)
    } else {
        (
            original_fir(
                measured,
                target,
                rate as f64,
                HIGH_ACTIVE_TAPS,
                (low_hz, high_hz),
                curve,
            ),
            original_fir(
                measured,
                target,
                rate as f64 / PHASES as f64,
                LOW_ACTIVE_TAPS,
                (low_hz, high_hz),
                curve,
            ),
        )
    };
    if curve.strength.is_some() {
        compact_fir(&mut hi, 0, rate as f64, rate as f64, (low_hz, high_hz));
        compact_fir(
            &mut lo,
            if minimum_phase { 64 } else { 0 },
            rate as f64 / 16.,
            rate as f64,
            (low_hz, high_hz),
        );
    }
    let mut high = hi.iter().map(|&h| h as f32).collect::<Vec<_>>();
    high.resize(1024, 0.);
    let mut low = lo.iter().map(|&h| h as f32).collect::<Vec<_>>();
    low.resize(1024, 0.);
    NativeCell {
        variant: (i * 2) as i32,
        sample_rate: rate,
        sub_sampling_factor: M as u32,
        cascade_number: 2,
        fir_hi: high,
        fir_lo: low,
        delay_hi: HIGH_DELAY as u32,
        max_gain_db: 0.,
    }
}

fn design_impl(
    measured: &[Point],
    target: &[Point],
    low_hz: f64,
    high_hz: f64,
    curve: GainCurve,
    minimum_phase: bool,
) -> Result<NativeDesign> {
    let raw = measured;
    let smooth = (high_hz > 500.).then(|| smooth_upper_band(raw));
    let measured = smooth.as_deref().unwrap_or(raw);
    let common = original_lowpass();
    let mut rates = Vec::new();
    let mut maximum_peak_bound = 1_f64;
    for (i, rate) in RATES.into_iter().enumerate() {
        let high_hz = upper_limit(high_hz, rate);
        let cell = make_cell(measured, target, (low_hz, high_hz), curve, minimum_phase, i);
        let impulses = all_phase_impulses(&cell, &common)?;
        let bound = induced_peak_bound(&impulses);
        maximum_peak_bound = maximum_peak_bound.max(bound);
        let mut check = check_model(
            &impulses,
            (raw, measured),
            target,
            rate,
            (low_hz, high_hz),
            curve,
            0.,
        );
        check.max_crossover_phase_error_deg = crossover_phase_error(&cell, &common);
        ensure!(check.max_shape_error_db <= 1.,
            "native {} Hz modeled shape error {:.2} dB at {:.1} Hz exceeds 1 dB; this correction exceeds the available FIR resolution", rate, check.max_shape_error_db,check.worst_shape_hz);
        ensure!(
            check.max_alias_amplitude_db <= -70.,
            "native {} Hz model alias amplitude {:.1} dB exceeds -70 dB",
            rate,
            check.max_alias_amplitude_db
        );
        ensure!(
            check.max_crossover_phase_error_deg <= 5.,
            "native {} Hz crossover phase error {:.2}° exceeds 5°",
            rate,
            check.max_crossover_phase_error_deg
        );
        let cross = NativeCell {
            variant: cell.variant + 1,
            sample_rate: rate,
            sub_sampling_factor: 4,
            cascade_number: 2,
            fir_hi: vec![],
            fir_lo: vec![0.; 1024],
            delay_hi: 0,
            max_gain_db: 0.,
        };
        rates.push(RateDesign {
            common_lowpass: common.clone(),
            diagonal: cell,
            zero_cross: cross,
            model: ModelCheck {
                induced_peak_bound: bound,
                ..check
            },
        });
    }
    // A time-domain peak bound avoids independently normalizing the two branches,
    // which would break their complement and alter the crossover response.
    // Reserve a tiny conversion margin for the final float32 coefficients.
    maximum_peak_bound *= 1.000001;
    if curve.strength.is_some() {
        maximum_peak_bound *= 10_f64.powf(REFIT_MARGIN_DB / 20.);
    }
    let scale = 1. / maximum_peak_bound;
    let attenuation_db = 20. * maximum_peak_bound.log10();
    for rate in &mut rates {
        for tap in rate
            .diagonal
            .fir_hi
            .iter_mut()
            .chain(&mut rate.diagonal.fir_lo)
        {
            *tap = (*tap as f64 * scale) as f32;
        }
        let impulses = all_phase_impulses(&rate.diagonal, &rate.common_lowpass)?;
        let final_bound = induced_peak_bound(&impulses);
        ensure!(
            final_bound <= 1.000001,
            "joint native gain normalization failed"
        );
        let mut check = check_model(
            &impulses,
            (raw, measured),
            target,
            rate.diagonal.sample_rate,
            (low_hz, upper_limit(high_hz, rate.diagonal.sample_rate)),
            curve,
            attenuation_db,
        );
        check.max_crossover_phase_error_deg =
            crossover_phase_error(&rate.diagonal, &rate.common_lowpass);
        ensure!(
            check.max_shape_error_db <= 1.
                && check.max_crossover_phase_error_deg <= 5.
                && check.max_alias_amplitude_db <= -70.,
            "normalized native response exceeds accuracy/phase gate"
        );
        rate.model = ModelCheck {
            induced_peak_bound: final_bound,
            ..check
        };
    }
    Ok(NativeDesign {rates,attenuation_db,hardware_validated:false,
        design_strategy: if minimum_phase {"matched_minimum_phase_1023_960"} else {"linear_phase_1023_129"}.into(),linear_phase_rejection:None,
        topology_assumption:"Firmware must construct the same complementary high path from the supplied original 75-tap common low-pass, use phase-zero M=4 decimation twice with gain 4 at each decimation, and apply delay_hi in full-rate samples. These firmware behaviors remain unverified.".into()})
}

/// Preserve the bass branch through the crossover, then smoothly hand off
/// to full-rate synthesis before the decimated grid ends.
fn bass_weight(hz: f64, low_rate: f64) -> f64 {
    let t = ((hz / low_rate - 0.39) / 0.10).clamp(0., 1.);
    0.5 + 0.5 * (PI * t).cos()
}

/// Original real-cepstrum minimum-phase low FIR. The matched high spectrum uses
/// this SAME truncated low transfer at physical frequencies, avoiding the phase
/// mismatch of independently minimizing the two branches at different rates.
fn matched_minimum_phase(
    measured: &[Point],
    target: &[Point],
    rate: f64,
    curtains: (f64, f64),
    boost: GainCurve,
) -> (Vec<f64>, Vec<f64>) {
    let n = 65536;
    let low_rate = rate / PHASES as f64;
    let mut planner = FftPlanner::new();
    let forward = planner.plan_fft_forward(n);
    let inverse = planner.plan_fft_inverse(n);
    let mut spectrum = vec![Complex::new(0., 0.); n];
    for i in 0..=n / 2 {
        let hz = i as f64 * low_rate / n as f64;
        spectrum[i].re = desired(measured, target, hz, curtains.0, curtains.1, boost)
            * bass_weight(hz, low_rate)
            * 10_f64.ln()
            / 20.;
        if i > 0 && i < n / 2 {
            spectrum[n - i] = spectrum[i];
        }
    }
    inverse.process(&mut spectrum);
    for (i, c) in spectrum.iter_mut().enumerate() {
        c.re = if i == 0 || i == n / 2 {
            c.re / n as f64
        } else if i < n / 2 {
            2. * c.re / n as f64
        } else {
            0.
        };
        c.im = 0.;
    }
    forward.process(&mut spectrum);
    for value in &mut spectrum {
        *value = Complex::from_polar(value.re.exp(), value.im);
    }
    inverse.process(&mut spectrum);
    let mut active_low = spectrum[..960]
        .iter()
        .map(|z| z.re / n as f64)
        .collect::<Vec<_>>();
    for (i, v) in active_low[896..].iter_mut().enumerate() {
        *v *= 0.5 + 0.5 * (PI * i as f64 / 63.).cos();
    }
    spectrum.fill(Complex::new(0., 0.));
    for (z, &tap) in spectrum.iter_mut().zip(&active_low) {
        z.re = tap;
    }
    forward.process(&mut spectrum);
    let mut high_spectrum = vec![Complex::new(0., 0.); n];
    for i in 0..=n / 2 {
        let hz = i as f64 * rate / n as f64;
        let w = bass_weight(hz, low_rate);
        // Same Hz at index 16*i in the decimated FFT. Match the actual low
        // branch in the overlap. Above it synthesize the requested magnitude
        // independently, including treble unavailable on the decimated grid.
        let gain = desired(measured, target, hz, curtains.0, curtains.1, boost);
        let response = if w == 0. {
            Complex::new(10_f64.powf(gain / 20.), 0.)
        } else {
            let low = spectrum[i * PHASES];
            // The low design already tapered its dB contribution by w.
            let residual = 10_f64.powf(gain * (1. - w) / 20.);
            Complex::from_polar(low.norm() * residual, low.arg() * w)
        };
        high_spectrum[i] =
            response * Complex::from_polar(1., -2. * PI * i as f64 * 511. / n as f64);
        if i > 0 && i < n / 2 {
            high_spectrum[n - i] = high_spectrum[i].conj();
        }
    }
    high_spectrum[n / 2].im = 0.;
    inverse.process(&mut high_spectrum);
    // A flat central window retains crossover phase detail. Taper only the
    // last 128 samples on either side to limit time truncation ripple.
    let hi = (0..HIGH_ACTIVE_TAPS)
        .map(|i| {
            let edge = i.min(HIGH_ACTIVE_TAPS - 1 - i);
            let window = if curtains.1 <= 500. {
                kaiser(i, HIGH_ACTIVE_TAPS, 6.)
            } else if edge >= 128 {
                1.
            } else {
                0.5 - 0.5 * (PI * edge as f64 / 128.).cos()
            };
            high_spectrum[i].re / n as f64 * window
        })
        .collect();
    let mut lo = vec![0.; 64];
    lo.extend(active_low);
    (hi, lo)
}

fn at(points: &[Point], frequency: f64) -> f64 {
    let i = points.partition_point(|p| p.hz < frequency);
    if i == 0 {
        return points[0].db;
    }
    if i == points.len() {
        return points[i - 1].db;
    }
    let (a, b) = (&points[i - 1], &points[i]);
    a.db + (b.db - a.db) * (frequency / a.hz).ln() / (b.hz / a.hz).ln()
}
fn desired(
    measured: &[Point],
    target: &[Point],
    hz: f64,
    low: f64,
    high: f64,
    boost: GainCurve,
) -> f64 {
    if hz <= low || hz >= high {
        return 0.;
    }
    let edge = (hz / low).log2().min((high / hz).log2());
    let curtain = 0.5 - 0.5 * (PI * (edge * 6.).clamp(0., 1.)).cos();
    boost.apply(at(target, hz) - at(measured, hz)) * curtain
}
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.;
    let mut term = 1.;
    for k in 1..80 {
        term *= x * x / (4. * (k * k) as f64);
        sum += term;
        if term < sum * 1e-15 {
            break;
        }
    }
    sum
}
fn kaiser(position: usize, length: usize, beta: f64) -> f64 {
    let x = 2. * position as f64 / (length - 1) as f64 - 1.;
    bessel_i0(beta * (1. - x * x).max(0.).sqrt()) / bessel_i0(beta)
}
fn original_lowpass() -> Vec<f32> {
    // Original Kaiser-sinc: 0.08 cycles/stage sample, unit DC. Never reads a client table.
    let mut p = (0..STAGE_TAPS)
        .map(|i| {
            let x = i as f64 - 37.;
            let sinc = if x == 0. {
                0.16
            } else {
                (2. * PI * 0.08 * x).sin() / (PI * x)
            };
            sinc * kaiser(i, STAGE_TAPS, 9.)
        })
        .collect::<Vec<_>>();
    let sum = p.iter().sum::<f64>();
    for v in &mut p {
        *v /= sum;
    }
    p.into_iter().map(|v| v as f32).collect()
}
fn original_fir(
    measured: &[Point],
    target: &[Point],
    rate: f64,
    taps: usize,
    curtains: (f64, f64),
    boost: GainCurve,
) -> Vec<f64> {
    let (low, high) = curtains;
    let n = 65536;
    let delay = (taps - 1) as f64 / 2.;
    let mut s = vec![Complex::new(0., 0.); n];
    for i in 0..=n / 2 {
        let hz = i as f64 * rate / n as f64;
        s[i] = Complex::from_polar(
            10_f64.powf(desired(measured, target, hz, low, high, boost) / 20.),
            -2. * PI * i as f64 * delay / n as f64,
        );
        if i > 0 && i < n / 2 {
            s[n - i] = s[i].conj();
        }
    }
    s[n / 2].im = 0.;
    FftPlanner::new().plan_fft_inverse(n).process(&mut s);
    (0..taps)
        .map(|i| s[i].re / n as f64 * kaiser(i, taps, 6.))
        .collect()
}
fn active(values: &[f32]) -> Vec<f64> {
    let end = values.iter().rposition(|v| *v != 0.).map_or(1, |i| i + 1);
    values.iter().take(end).map(|&v| v as f64).collect()
}
fn convolve(a: &[f64], b: &[f64]) -> Vec<f64> {
    let mut out = vec![0.; a.len() + b.len() - 1];
    for (i, &x) in a.iter().enumerate() {
        if x != 0. {
            for (j, &y) in b.iter().enumerate() {
                out[i + j] += x * y;
            }
        }
    }
    out
}
fn low_path(signal: &[f64], lo: &[f64], p: &[f64]) -> Vec<f64> {
    let mut x = signal.to_vec();
    for _ in 0..2 {
        x = convolve(&x, p)
            .into_iter()
            .step_by(M)
            .map(|v| v * M as f64)
            .collect();
    }
    x = convolve(&x, lo);
    for _ in 0..2 {
        let mut up = vec![0.; (x.len() - 1) * M + 1];
        for (i, &v) in x.iter().enumerate() {
            up[i * M] = v;
        }
        x = convolve(&up, p);
    }
    x
}
/// Simulate the complete conditional topology, including multirate alias terms.
pub fn simulate(cell: &NativeCell, common_lowpass: &[f32], signal: &[f64]) -> Result<Vec<f64>> {
    ensure!(
        !signal.is_empty() && signal.iter().all(|x| x.is_finite()),
        "invalid simulation signal"
    );
    ensure!((0..=5).contains(&cell.variant), "unknown native variant");
    let (expected_rate, max_delay) =
        [(32000, 638), (44100, 759), (48000, 798)][cell.variant as usize / 2];
    ensure!(
        cell.sample_rate == expected_rate
            && cell.delay_hi <= max_delay
            && cell.max_gain_db.is_finite(),
        "invalid native rate/delay/gain metadata"
    );
    ensure!(
        cell.variant % 2 == 0 || cell.delay_hi == 0,
        "cross cells do not support high delay"
    );
    ensure!(
        cell.sub_sampling_factor == 4 && cell.cascade_number == 2 && common_lowpass.len() == 75,
        "unsupported modeled topology"
    );
    ensure!(
        common_lowpass
            .iter()
            .chain(&cell.fir_hi)
            .chain(&cell.fir_lo)
            .all(|x| x.is_finite()),
        "invalid modeled coefficients"
    );
    ensure!(
        cell.fir_lo.len() == 1024
            && ((cell.variant % 2 == 0 && cell.fir_hi.len() == 1024)
                || (cell.variant % 2 == 1 && cell.fir_hi.is_empty())),
        "invalid modeled tap dimensions"
    );
    let p = common_lowpass.iter().map(|&x| x as f64).collect::<Vec<_>>();
    let low = low_path(signal, &active(&cell.fir_lo), &p);
    let mut complement = low_path(&[1.], &[1.], &p);
    complement.resize(2 * COMMON_DELAY + 1, 0.);
    for v in &mut complement {
        *v = -*v;
    }
    complement[COMMON_DELAY] += 1.;
    let hi = if cell.fir_hi.is_empty() {
        vec![0.]
    } else {
        convolve(&convolve(signal, &complement), &active(&cell.fir_hi))
    };
    let mut output = vec![0.; low.len().max(hi.len() + cell.delay_hi as usize)];
    for (i, v) in low.into_iter().enumerate() {
        output[i] += v;
    }
    for (i, v) in hi.into_iter().enumerate() {
        output[i + cell.delay_hi as usize] += v;
    }
    Ok(output)
}
fn all_phase_impulses(cell: &NativeCell, p: &[f32]) -> Result<Vec<Vec<f64>>> {
    (0..PHASES)
        .map(|r| {
            let mut signal = vec![0.; r + 1];
            signal[r] = 1.;
            simulate(cell, p, &signal)
        })
        .collect()
}
fn induced_peak_bound(impulses: &[Vec<f64>]) -> f64 {
    (0..PHASES)
        .map(|phase| {
            impulses
                .iter()
                .map(|h| {
                    h.iter()
                        .skip(phase)
                        .step_by(PHASES)
                        .map(|v| v.abs())
                        .sum::<f64>()
                })
                .sum()
        })
        .fold(0., f64::max)
}

fn crossover_phase_error(cell: &NativeCell, common: &[f32]) -> f64 {
    let p = common.iter().map(|&v| v as f64).collect::<Vec<_>>();
    let baseline = low_path(&[1.], &[1.], &p);
    let rate = cell.sample_rate as f64;
    let mut maximum = 0_f64;
    for i in 1..=96 {
        let hz = rate / PHASES as f64 * 0.49 * i as f64 / 96.;
        let omega = 2. * PI * hz / rate;
        let low_weight = baseline
            .iter()
            .enumerate()
            .map(|(n, &v)| Complex::from_polar(v, -omega * n as f64))
            .sum::<Complex<f64>>();
        let high_weight = Complex::from_polar(1., -omega * COMMON_DELAY as f64) - low_weight;
        if low_weight.norm() < 0.1 || high_weight.norm() < 0.1 {
            continue;
        }
        let hi = cell
            .fir_hi
            .iter()
            .enumerate()
            .map(|(n, &v)| {
                Complex::from_polar(v as f64, -omega * (n as f64 + cell.delay_hi as f64))
            })
            .sum::<Complex<f64>>();
        let lo = cell
            .fir_lo
            .iter()
            .enumerate()
            .map(|(n, &v)| Complex::from_polar(v as f64, -omega * PHASES as f64 * n as f64))
            .sum::<Complex<f64>>();
        maximum = maximum.max((hi * lo.conj()).arg().to_degrees().abs());
    }
    maximum
}
fn check_model(
    impulses: &[Vec<f64>],
    (raw, measured): (&[Point], &[Point]),
    target: &[Point],
    rate: u32,
    curtains: (f64, f64),
    boost: GainCurve,
    attenuation: f64,
) -> ModelCheck {
    let (low, high) = curtains;
    let mut shape = 0_f64;
    let mut worst_shape_hz = 0.;
    let mut alias = 1e-20_f64;
    let mut requested_response = Vec::new();
    let mut achieved_response = Vec::new();
    let mut target_response = Vec::new();
    let mut predicted_room_response = Vec::new();
    let mut max_target_error_db = 0_f64;
    let mut max_full_band_target_error_db = 0_f64;
    let mut worst_target_hz = 0.;
    let mut frequencies = (0..=120)
        .map(|i| 20. * ((rate as f64 * 0.475) / 20.).powf(i as f64 / 120.))
        .collect::<Vec<_>>();
    frequencies.extend([low, high, f64::from(rate) * 0.5]);
    // Sample the raised cosine skirts even if the supplied curve has few knots.
    for step in 1..=8 {
        let ratio = 2_f64.powf(step as f64 / 48.);
        frequencies.extend([(low * ratio).min(high), (high / ratio).max(low)]);
    }
    frequencies.extend(
        measured
            .iter()
            .chain(target)
            .filter(|p| p.hz >= 20. && p.hz <= high)
            .map(|p| p.hz),
    );
    frequencies.sort_by(f64::total_cmp);
    frequencies.dedup();
    for hz in frequencies {
        // Horner evaluation at the exact test frequency. Avoid a trigonometric
        // call per tap while preserving the phase offset of each input impulse.
        let omega = 2. * PI * hz / f64::from(rate);
        let (sin, cos) = omega.sin_cos();
        let phase_values = impulses
            .iter()
            .enumerate()
            .map(|(r, h)| {
                let (mut re, mut im) = (0., 0.);
                for &v in h.iter().rev() {
                    (re, im) = (v + re * cos + im * sin, im * cos - re * sin);
                }
                Complex::new(re, im) * Complex::from_polar(1., omega * r as f64)
            })
            .collect::<Vec<_>>();
        let main = phase_values.iter().sum::<Complex<f64>>() / PHASES as f64;
        let image = (phase_values
            .iter()
            .map(|v| (*v - main).norm_sqr())
            .sum::<f64>()
            / PHASES as f64)
            .sqrt();
        let requested = desired(measured, target, hz, low, high, boost);
        let achieved = 20. * main.norm().max(1e-20).log10() + attenuation;
        let error = (achieved - requested).abs();
        if error > shape {
            shape = error;
            worst_shape_hz = hz;
        }
        requested_response.push(Point { hz, db: requested });
        achieved_response.push(Point { hz, db: achieved });
        if hz >= measured[0].hz && hz <= measured[measured.len() - 1].hz {
            let target_db = at(target, hz);
            let predicted_db = at(raw, hz) + achieved;
            let residual = (predicted_db - target_db).abs();
            max_full_band_target_error_db = max_full_band_target_error_db.max(residual);
            if hz >= low && hz <= high && residual > max_target_error_db {
                max_target_error_db = residual;
                worst_target_hz = hz;
            }
            target_response.push(Point { hz, db: target_db });
            predicted_room_response.push(Point {
                hz,
                db: predicted_db,
            });
        }
        alias = alias.max(image);
    }
    ModelCheck {
        upper_hz: high,
        max_shape_error_db: shape,
        max_crossover_phase_error_deg: 0.,
        worst_shape_hz,
        requested_response,
        achieved_response,
        target_response,
        predicted_room_response,
        max_target_error_db,
        worst_target_hz,
        max_full_band_target_error_db,
        max_alias_amplitude_db: 20. * alias.log10(),
        induced_peak_bound: induced_peak_bound(impulses),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn flat(db: f64) -> Vec<Point> {
        vec![Point { hz: 20., db }, Point { hz: 20000., db }]
    }
    fn bump(center: f64, width: f64, gain: f64) -> Vec<Point> {
        (0..=240)
            .map(|i| {
                let hz = 20. * 1000_f64.powf(i as f64 / 240.);
                Point {
                    hz,
                    db: gain * (-((hz / center).log2() / width).powi(2)).exp(),
                }
            })
            .collect()
    }
    #[test]
    fn level_curve_never_expands_boost_or_overrides_zero_boost() {
        for boost in [0., 2., 6.] {
            let curve = GainCurve {
                boost,
                strength: Some(0.8),
            };
            let mut prev = -24.;
            for i in -300..=300 {
                let request = i as f64 * 0.1;
                let gain = curve.apply(request);
                assert!(gain >= prev && gain <= boost && gain.abs() <= request.abs());
                prev = gain;
            }
            assert_eq!(curve.apply(-10.), -8.);
            assert_eq!(curve.apply(0.), 0.);
        }
    }

    #[test]
    fn flat_stereo_below_budget_stays_bit_identical() -> Result<()> {
        let stereo = [("Left", flat(0.)), ("Right", flat(0.))];
        let build = |budget| stereo_design(&stereo, &flat(0.), 30., 500., 0., budget);
        let (legacy, report) = build(None)?;
        assert!(report.is_none());
        let (limited, report) = build(Some(3.))?;
        assert_eq!(report.unwrap().correction_strength, 1.);
        for (a, b) in legacy.iter().zip(limited.iter()) {
            assert_eq!(a.attenuation_db, b.attenuation_db);
            for (a, b) in a.rates.iter().zip(&b.rates) {
                assert_eq!(a.diagonal.fir_hi, b.diagonal.fir_hi);
                assert_eq!(a.diagonal.fir_lo, b.diagonal.fir_lo);
            }
        }
        Ok(())
    }

    #[test]
    fn asymmetric_stereo_refit_protects_all_output_phases() -> Result<()> {
        let stereo = [
            ("Left", bump(80., 0.55, -6.)),
            ("Right", bump(180., 0.42, 8.)),
        ];
        let (mut pair, report) = stereo_design(&stereo, &flat(0.), 30., 20000., 6., Some(5.))?;
        let r = report.unwrap();
        assert!(r.full_attenuation_db > 5. && (0.1..1.).contains(&r.correction_strength));
        let trim = align_speaker_headroom(&mut pair)?;
        assert!(trim <= 5.);
        for d in pair {
            assert_eq!(d.attenuation_db, trim);
            for rate in d.rates {
                let responses = all_phase_impulses(&rate.diagonal, &rate.common_lowpass)?;
                for k in 0..PHASES {
                    // Align the signs of all inputs contributing to one output.
                    let peak = responses
                        .iter()
                        .flat_map(|h| h[k..].iter().step_by(PHASES))
                        .map(|v| v * v.signum())
                        .sum::<f64>();
                    assert!(peak <= 10_f64.powf(-REFIT_MARGIN_DB / 20.));
                }
                assert!(rate.model.max_shape_error_db <= 1.);
                assert_eq!(rate.diagonal.max_gain_db, 0.);
            }
        }
        Ok(())
    }

    #[test]
    fn unity_reconstructs_every_phase_all_rates_and_cross_is_silent() {
        let d = design(&flat(0.), &flat(0.), 30., 500., 0.).unwrap();
        assert!(!d.hardware_validated);
        assert!(d.attenuation_db < 0.001);
        let expected = 10_f64.powf(-d.attenuation_db / 20.);
        for (i, r) in d.rates.iter().enumerate() {
            assert_eq!(r.diagonal.variant, (i * 2) as i32);
            assert_eq!(r.zero_cross.variant, (i * 2 + 1) as i32);
            assert_eq!(r.diagonal.fir_hi.len(), 1024);
            assert_eq!(r.diagonal.fir_lo.len(), 1024);
            assert_eq!(r.diagonal.delay_hi, 513);
            for phase in 0..16 {
                let mut x = vec![0.; phase + 1];
                x[phase] = 1.;
                let y = simulate(&r.diagonal, &r.common_lowpass, &x).unwrap();
                assert!(
                    (y[TOTAL_DELAY_SAMPLES + phase] - expected).abs() < 2e-6,
                    "rate {}, phase {}, actual {}, expected {}",
                    r.diagonal.sample_rate,
                    phase,
                    y[TOTAL_DELAY_SAMPLES + phase],
                    expected
                );
                assert!(y
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != TOTAL_DELAY_SAMPLES + phase)
                    .all(|(_, v)| v.abs() < 2e-6));
            }
            assert!(simulate(&r.zero_cross, &r.common_lowpass, &[1., -0.2, 0.7])
                .unwrap()
                .iter()
                .all(|v| *v == 0.));
        }
    }
    #[test]
    fn broad_bass_cut_matches_complete_response_with_shared_headroom() {
        let d = design(&bump(200., 0.6, 6.), &flat(0.), 30., 500., 0.).unwrap();
        assert!(d.attenuation_db > 0.);
        for r in d.rates {
            assert!(r.model.max_shape_error_db < 1.);
            assert!(r.model.max_alias_amplitude_db < -70.);
            assert!(r.model.induced_peak_bound <= 1.000001);
            assert_eq!(r.diagonal.max_gain_db, 0.);
        }
    }
    #[test]
    fn broad_boost_is_bounded_by_joint_time_domain_headroom() {
        let d = design(&bump(200., 0.6, -6.), &flat(0.), 30., 500., 6.).unwrap();
        assert!(d.attenuation_db >= 6.);
        for r in d.rates {
            assert!(r.model.max_shape_error_db < 1.);
            assert!(r.model.induced_peak_bound <= 1.000001);
            assert_eq!(r.diagonal.max_gain_db, 0.);
        }
    }
    #[test]
    fn longer_low_branch_preserves_narrow_request_and_reports_achieved_response() {
        let measured = bump(60., 0.08, 12.);
        assert!(design_impl(&measured, &flat(0.), 30., 500., GainCurve::new(0.), false).is_err());
        let d = design(&measured, &flat(0.), 30., 500., 0.).unwrap();
        assert_eq!(d.design_strategy, "matched_minimum_phase_1023_960");
        assert!(d.linear_phase_rejection.is_some());
        assert!(!d.hardware_validated);
        for r in d.rates {
            assert_eq!(r.diagonal.fir_lo.len(), 1024);
            assert_eq!(&r.diagonal.fir_lo[..64], &[0.; 64]);
            assert!(r.model.max_shape_error_db <= 1.);
            assert!(r.model.max_crossover_phase_error_deg <= 5.);
            let error = r
                .model
                .requested_response
                .iter()
                .zip(&r.model.achieved_response)
                .map(|(a, b)| {
                    assert_eq!(a.hz, b.hz);
                    (a.db - b.db).abs()
                })
                .fold(0_f64, f64::max);
            assert!((error - r.model.max_shape_error_db).abs() < 1e-10);
        }
    }
    #[test]
    fn unresolved_sub_hertz_feature_and_invalid_curtains_are_rejected() {
        let measured = vec![
            Point { hz: 20., db: 0. },
            Point { hz: 59.9, db: 0. },
            Point { hz: 60., db: 24. },
            Point { hz: 60.1, db: 0. },
            Point { hz: 20000., db: 0. },
        ];
        assert!(design(&measured, &flat(0.), 30., 500., 0.).is_err());
        assert!(design(&flat(0.), &flat(0.), 30., 20001., 0.).is_err());
    }
    #[test]
    fn narrow_bass_and_treble_survive_the_long_design_at_each_rate() {
        let mut measured = bump(60., 0.08, 12.);
        for (p, dip) in measured.iter_mut().zip(bump(8000., 0.6, -5.)) {
            p.db += dip.db;
        }
        let d = design(&measured, &flat(0.), 30., 20000., 3.).unwrap();
        assert!(d.linear_phase_rejection.is_some());
        for r in d.rates {
            let m = r.model;
            let rate = r.diagonal.sample_rate;
            assert_eq!(m.upper_hz, if rate == 32000 { 15680. } else { 20000. });
            assert!(m
                .requested_response
                .iter()
                .all(|p| p.hz <= f64::from(rate) / 2.));
            assert!(m.max_crossover_phase_error_deg <= 5.);
            assert!(m.max_alias_amplitude_db <= -70.);
            assert!(m.induced_peak_bound <= 1.000001);
            assert!((at(&m.achieved_response, 8000.) - 3.).abs() < 0.25);
            assert!(at(&m.achieved_response, 60.) < -10.);
            assert!(at(&m.achieved_response, m.upper_hz).abs() < 0.2);
        }
    }

    #[test]
    fn variant_ceiling_rejects_impossible_bands_and_preserves_custom_limits() {
        assert_eq!(upper_limit(15554.1123, 32000), 15554.1123);
        for (low, high, boost) in [
            (19., 20000., 0.),
            (30., 20001., 0.),
            (16000., 19000., 0.),
            (500., 500., 0.),
            (30., 20000., 6.01),
            (30., f64::NAN, 0.),
        ] {
            assert!(validate_range(low, high, boost).is_err());
        }
        assert!(validate_range(20., 20000., 6.).is_ok());
        assert!(design(&flat(0.), &flat(0.), 30., 1000., 0.).is_ok());
    }

    #[test]
    fn upper_smoothing_keeps_bass_and_reports_raw_room_residual() {
        let mut m = bump(150., 0.5, 2.);
        let k = 200;
        m[k].db = 12.;
        let smooth = smooth_upper_band(&m);
        assert_eq!(smooth[60].db, m[60].db);
        assert!(smooth[k].db < 4.);
        let d = design(&m, &flat(0.), 30., 20000., 0.).unwrap();
        for r in d.rates {
            let check = r.model;
            let hz = m[k].hz;
            assert!((at(&check.requested_response, hz) + smooth[k].db).abs() < 1e-6);
            assert!(
                (at(&check.predicted_room_response, hz) - at(&check.achieved_response, hz) - 12.)
                    .abs()
                    < 1e-6
            );
        }
    }

    #[test]
    fn high_only_does_not_pass_bass() {
        let mut d = design(&flat(0.), &flat(0.), 30., 500., 0.).unwrap();
        let r = &mut d.rates[2];
        r.diagonal.fir_lo.fill(0.);
        let y = simulate(&r.diagonal, &r.common_lowpass, &[1.]).unwrap();
        assert!(y.iter().sum::<f64>().abs() < 1e-4);
    }

    #[test]
    fn crossover_phase_check_detects_misaligned_branches() {
        let d = design(&flat(0.), &flat(0.), 30., 500., 0.).unwrap();
        let r = &d.rates[2];
        assert!(crossover_phase_error(&r.diagonal, &r.common_lowpass) < 0.001);
        let mut cell = r.diagonal.clone();
        cell.delay_hi += 16;
        assert!(crossover_phase_error(&cell, &r.common_lowpass) > 5.);
    }

    #[test]
    fn reports_full_target_residual_separately_from_filter_accuracy() {
        let d = design(&flat(-10.), &flat(0.), 30., 500., 3.).unwrap();
        for r in d.rates {
            assert!(r.model.max_shape_error_db <= 1.);
            assert!(r.model.max_target_error_db > 6.);
            let predicted = r
                .model
                .predicted_room_response
                .iter()
                .find(|p| p.hz > 80. && p.hz < 200.)
                .unwrap();
            assert!((predicted.db + 7.).abs() < 1.);
            assert!(r.model.target_response.iter().all(|p| p.db == 0.));
        }
    }

    #[test]
    fn speaker_levels_are_aligned_by_extra_attenuation() {
        let a = design(&flat(0.), &flat(0.), 30., 500., 0.).unwrap();
        let mut b = a.clone();
        b.attenuation_db += 20_f64 * 2_f64.log10();
        for rate in &mut b.rates {
            for tap in rate
                .diagonal
                .fir_hi
                .iter_mut()
                .chain(&mut rate.diagonal.fir_lo)
            {
                *tap *= 0.5;
            }
        }
        let mut designs = [a, b];
        align_speaker_headroom(&mut designs).unwrap();
        assert_eq!(designs[0].attenuation_db, designs[1].attenuation_db);
        for (left, right) in designs[0].rates.iter().zip(&designs[1].rates) {
            for (a, b) in left.diagonal.fir_hi.iter().zip(&right.diagonal.fir_hi) {
                assert!((a - b).abs() < 1e-7);
            }
            for (a, b) in left.diagonal.fir_lo.iter().zip(&right.diagonal.fir_lo) {
                assert!((a - b).abs() < 1e-7);
            }
            assert!(left.model.induced_peak_bound < 0.500001);
        }
    }
}
