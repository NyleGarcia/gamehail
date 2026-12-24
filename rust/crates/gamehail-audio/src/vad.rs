//! Voice activity detection: Silero VAD as faster-whisper runs it with `vad_filter=True`
//! (`faster_whisper/vad.py`), so silence never reaches Whisper, which would answer it with
//! an invented "Thank you."

use std::ops::Range;

use ort::{session::Session, value::Tensor};

use crate::{AudioError, onnx};

/// The model file faster-whisper ships (Silero VAD v6, MIT), compiled in.
static MODEL: &[u8] = include_bytes!("../assets/silero_vad_v6.onnx");

const ENGINE: &str = "voice activity detection";

/// Samples per decision, and how many of the previous ones the model sees with them.
const WINDOW: usize = 512;
const CONTEXT: usize = 64;

/// Speech starts at this probability and ends below the second.
const THRESHOLD: f32 = 0.5;
const NEGATIVE_THRESHOLD: f32 = 0.35;

/// At 16 kHz: 2 s of silence separate two stretches of speech, each kept with 400 ms
/// around it.
const MIN_SILENCE: usize = 32_000;
const PAD: usize = 6_400;

pub(crate) struct Vad {
    session: Session,
}

impl Vad {
    pub(crate) fn load() -> Result<Self, AudioError> {
        let session = onnx::from_memory(MODEL, 1).map_err(|e| AudioError::engine(ENGINE, e))?;
        Ok(Self { session })
    }

    /// Only the parts of a 16 kHz recording that hold speech, joined; empty for silence.
    pub(crate) fn speech(&mut self, samples: &[f32]) -> Result<Vec<f32>, AudioError> {
        let probabilities = self
            .probabilities(samples)
            .map_err(|e| AudioError::engine(ENGINE, e))?;
        let ranges = speech_ranges(&probabilities, samples.len());
        Ok(ranges
            .into_iter()
            .flat_map(|r| &samples[r])
            .copied()
            .collect())
    }

    /// The probability of speech in each window of the zero-padded recording.
    fn probabilities(&mut self, samples: &[f32]) -> ort::Result<Vec<f32>> {
        let windows = samples.len() / WINDOW + 1;
        // Zeros in front are the first window's context.
        let mut padded = vec![0.0f32; CONTEXT];
        padded.extend_from_slice(samples);
        padded.resize(CONTEXT + windows * WINDOW, 0.0);
        let mut input = Vec::with_capacity(windows * (CONTEXT + WINDOW));
        for window in 0..windows {
            let start = window * WINDOW;
            input.extend_from_slice(&padded[start..start + CONTEXT + WINDOW]);
        }
        let state = || Tensor::from_array(([1usize, 1, 128], vec![0.0f32; 128]));
        let inputs = ort::inputs![
            "input" => Tensor::from_array(([windows, CONTEXT + WINDOW], input))?,
            "h" => state()?,
            "c" => state()?,
        ];
        let options = onnx::run_options()?;
        let outputs = self.session.run_with_options(inputs, &options)?;
        let (_, probabilities) = outputs["speech_probs"].try_extract_tensor::<f32>()?;
        Ok(probabilities.to_vec())
    }
}

/// `get_speech_timestamps` with the default options.
fn speech_ranges(probabilities: &[f32], length: usize) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut start = None;
    let mut silent_since = None;
    for (window, &probability) in probabilities.iter().enumerate() {
        let at = window * WINDOW;
        if probability >= THRESHOLD {
            silent_since = None;
            start.get_or_insert(at);
        } else if probability < NEGATIVE_THRESHOLD
            && let Some(from) = start
        {
            let end = *silent_since.get_or_insert(at);
            if at - end >= MIN_SILENCE {
                ranges.push(from..end);
                (start, silent_since) = (None, None);
            }
        }
    }
    if let Some(from) = start
        && from < length
    {
        ranges.push(from..length);
    }

    // Pad each stretch, meeting halfway where two are close.
    let mut previous_end = None;
    for i in 0..ranges.len() {
        let next = ranges.get(i + 1).map(|r| r.start);
        let range = &mut ranges[i];
        range.start = match previous_end {
            None => range.start.saturating_sub(PAD),
            Some(end) => range.start - PAD.min((range.start - end) / 2),
        };
        previous_end = Some(range.end);
        range.end = match next {
            Some(next) => range.end + PAD.min((next - range.end) / 2),
            None => (range.end + PAD).min(length),
        };
    }
    ranges
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)] // one range is what is expected
mod tests {
    use super::*;

    /// Probabilities from (value, windows) runs.
    fn runs(runs: &[(f32, usize)]) -> Vec<f32> {
        runs.iter()
            .flat_map(|(value, count)| std::iter::repeat_n(*value, *count))
            .collect()
    }

    #[test]
    fn silence_has_no_speech_ranges() {
        assert!(speech_ranges(&runs(&[(0.1, 50)]), 50 * WINDOW).is_empty());
    }

    #[test]
    fn speech_is_kept_with_padding() {
        let quiet_speech_quiet = runs(&[(0.1, 40), (0.9, 20), (0.1, 100)]);
        let start = 40 * WINDOW;
        assert_eq!(
            speech_ranges(&quiet_speech_quiet, 160 * WINDOW),
            vec![start - PAD..start + 20 * WINDOW + PAD]
        );
    }

    #[test]
    fn a_short_pause_does_not_split_and_a_long_one_does() {
        let short = runs(&[(0.9, 10), (0.1, 30), (0.9, 10)]);
        assert_eq!(speech_ranges(&short, 50 * WINDOW), vec![0..50 * WINDOW]);
        let long = runs(&[(0.9, 10), (0.1, 70), (0.9, 10)]);
        assert_eq!(
            speech_ranges(&long, 90 * WINDOW),
            [0..10 * WINDOW + PAD, 80 * WINDOW - PAD..90 * WINDOW]
        );
    }

    #[test]
    fn the_model_hears_nothing_in_silence() {
        let mut vad = Vad::load().unwrap();
        assert!(vad.speech(&vec![0.0; 32_000]).unwrap().is_empty());
        assert!(vad.speech(&[]).unwrap().is_empty());
    }
}
