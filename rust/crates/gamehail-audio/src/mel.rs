//! Whisper's log-mel features, computed as faster-whisper does
//! (`faster_whisper/feature_extractor.py`): the model was trained on exactly these.

use std::{f64::consts::PI, sync::Arc};

use rustfft::{Fft, FftPlanner, num_complex::Complex32};

const RATE: f64 = 16_000.0;
const N_FFT: usize = 400;
const HOP: usize = 160;
const BINS: usize = N_FFT / 2 + 1;

/// `n_mels` rows of `frames` values, row after row.
pub(crate) struct Features {
    pub(crate) values: Vec<f32>,
    pub(crate) n_mels: usize,
    pub(crate) frames: usize,
}

pub(crate) struct Extractor {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// Per mel band: the first FFT bin it covers and the weights from there on.
    bands: Vec<(usize, Vec<f32>)>,
}

/// Slaney's mel scale: linear to 1 kHz, logarithmic above. Maps a mel value to Hz.
fn mel_to_hz(mel: f64) -> f64 {
    let (step, break_hz) = (200.0 / 3.0, 1000.0);
    let break_mel = break_hz / step;
    if mel >= break_mel {
        break_hz * ((6.4f64.ln() / 27.0) * (mel - break_mel)).exp()
    } else {
        step * mel
    }
}

/// The triangular filter bank, each band scaled to the same energy.
fn bands(n_mels: usize) -> Vec<(usize, Vec<f32>)> {
    const MAX_MEL: f64 = 45.245_640_471_924_965; // 8 kHz
    let hz: Vec<f64> = (0..n_mels + 2)
        .map(|i| mel_to_hz(MAX_MEL * i as f64 / (n_mels + 1) as f64))
        .collect();
    hz.windows(3)
        .map(|edges| {
            let (low, centre, high) = (edges[0], edges[1], edges[2]);
            let weights: Vec<f32> = (0..BINS)
                .map(|bin| {
                    let at = bin as f64 * RATE / N_FFT as f64;
                    let rise = (at - low) / (centre - low);
                    let fall = (high - at) / (high - centre);
                    (rise.min(fall).max(0.0) * 2.0 / (high - low)) as f32
                })
                .collect();
            let first = weights.iter().position(|w| *w > 0.0).unwrap_or(0);
            let last = weights.iter().rposition(|w| *w > 0.0).unwrap_or(0);
            (first, weights[first..=last].to_vec())
        })
        .collect()
}

/// The index `at` lands on when a signal of `length` is mirrored at both ends.
fn reflect(at: isize, length: usize) -> usize {
    let period = 2 * (length as isize - 1);
    if period == 0 {
        return 0;
    }
    let at = at.rem_euclid(period);
    at.min(period - at) as usize
}

impl Extractor {
    pub(crate) fn new(n_mels: usize) -> Self {
        Self {
            fft: FftPlanner::new().plan_fft_forward(N_FFT),
            window: (0..N_FFT)
                .map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / N_FFT as f64).cos()) as f32)
                .collect(),
            bands: bands(n_mels),
        }
    }

    /// Features of a 16 kHz clip: one frame per 10 ms plus one of trailing silence.
    pub(crate) fn features(&self, samples: &[f32]) -> Features {
        let mut signal = samples.to_vec();
        signal.resize(samples.len() + HOP, 0.0);
        let frames = signal.len() / HOP;
        let n_mels = self.bands.len();
        let mut values = vec![0.0f32; n_mels * frames];
        let mut spectrum = vec![Complex32::default(); N_FFT];
        let mut scratch = vec![Complex32::default(); self.fft.get_inplace_scratch_len()];

        for frame in 0..frames {
            let start = (frame * HOP) as isize - (N_FFT / 2) as isize;
            for (i, (slot, weight)) in spectrum.iter_mut().zip(&self.window).enumerate() {
                let sample = signal[reflect(start + i as isize, signal.len())];
                *slot = Complex32::new(sample * weight, 0.0);
            }
            self.fft.process_with_scratch(&mut spectrum, &mut scratch);
            for (band, (first, weights)) in self.bands.iter().enumerate() {
                let energy: f32 = weights
                    .iter()
                    .zip(&spectrum[*first..])
                    .map(|(weight, bin)| weight * bin.norm_sqr())
                    .sum();
                values[band * frames + frame] = energy.max(1e-10).log10();
            }
        }

        let loudest = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        for value in &mut values {
            *value = (value.max(loudest - 8.0) + 4.0) / 4.0;
        }
        Features {
            values,
            n_mels,
            frames,
        }
    }
}

impl Features {
    /// `count` frames from `from` on, padded with zeros to the `width` the model takes.
    pub(crate) fn window(&self, from: usize, count: usize, width: usize) -> Vec<f32> {
        let mut out = vec![0.0; self.n_mels * width];
        for (row, target) in self
            .values
            .chunks_exact(self.frames)
            .zip(out.chunks_exact_mut(width))
        {
            target[..count].copy_from_slice(&row[from..from + count]);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrors_like_numpy() {
        // np.pad([0, 1, 2, 3], (5, 5), mode="reflect")
        let padded: Vec<_> = (-5..9).map(|at| reflect(at, 4)).collect();
        assert_eq!(padded, [1, 2, 3, 2, 1, 0, 1, 2, 3, 2, 1, 0, 1, 2]);
    }

    #[test]
    fn features_match_faster_whisper() {
        let reference: serde_json::Value =
            serde_json::from_str(include_str!("../tests/data/mel.json")).unwrap();
        // The generator's signal: a chirp with a step in loudness, 0.5 s.
        let samples: Vec<f32> = (0..8000)
            .map(|i| {
                let t = f64::from(i) / RATE;
                let gain = if i < 4000 { 0.5 } else { 0.05 };
                (gain * (2.0 * PI * (200.0 + 3000.0 * t) * t).sin()) as f32
            })
            .collect();
        let features = Extractor::new(80).features(&samples);
        assert_eq!((features.n_mels, features.frames), (80, 51));
        let expected = reference.as_array().unwrap();
        assert_eq!(expected.len(), features.values.len());
        for (i, (got, want)) in features.values.iter().zip(expected).enumerate() {
            let want = want.as_f64().unwrap() as f32;
            assert!((got - want).abs() < 2e-3, "value {i}: {got} != {want}");
        }
    }
}
