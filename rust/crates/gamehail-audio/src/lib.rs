//! gamehail audio: everything between a microphone and a loudspeaker.
//!
//! - [`capture`]: push-to-talk recording (`capture/audio.py`)
//! - [`stt`]: speech-to-text and the vocabulary prompt (`stt.py`)
//! - [`text`]: sentence splitting, markup stripping, respelling (`tts.py`, top half)
//! - [`synth`]: text to PCM with Kokoro or piper (`kokoro.py`, `tts.Speaker._render`)
//! - [`playback`]: the peak limiter and the fan-out to one player per channel
//! - [`speaker`]: the streaming speech queue the pipeline feeds (`tts.Speaker`)
//! - [`voices`]: what is installed in the voices directory (`voices.py`)
//!
//! This crate never plays to a device or opens a microphone in its tests: the player and
//! the recorder are external commands (`pw-play`, `pw-record`) and tests substitute fakes,
//! as `tests/test_tts_fanout.py` does.

use std::sync::{Mutex, MutexGuard, PoisonError};

pub mod capture;
mod mel;
mod onnx;
pub mod playback;
pub mod speaker;
pub mod stt;
pub mod synth;
pub mod text;
mod vad;
pub mod voices;

/// Recordings whose loudest sample is below this never carried a voice at all: the wrong
/// input device, or a muted microphone (`Pipeline._handle`).
pub const DEAD_MIC_PEAK: f32 = 0.01;

/// Lock, and carry on if another thread panicked while holding it: one failed sentence must
/// not silence every later one.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Mono float audio in -1.0..=1.0, as recorded and as handed to speech-to-text.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Audio {
    pub samples: Vec<f32>,
    pub rate: u32,
}

impl Audio {
    /// Length in seconds.
    pub fn seconds(&self) -> f64 {
        if self.rate == 0 {
            0.0
        } else {
            self.samples.len() as f64 / f64::from(self.rate)
        }
    }

    /// Largest absolute sample; 0.0 when empty.
    pub fn peak(&self) -> f32 {
        self.samples.iter().fold(0.0, |m, s| m.max(s.abs()))
    }

    /// Whether the microphone delivered nothing audible ([`DEAD_MIC_PEAK`]), as opposed to
    /// the user saying nothing. The pipeline answers "wrong input device?" on this.
    pub fn is_dead(&self) -> bool {
        self.peak() < DEAD_MIC_PEAK
    }
}

/// Mono signed 16-bit PCM, as synthesised and as written to a player.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pcm {
    pub samples: Vec<i16>,
    pub rate: u32,
}

/// Anything in this crate that can fail.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    /// A model, voice or helper is missing; the text is fit for a settings window.
    #[error("{0}")]
    Unavailable(String),
    /// An engine failed on this input.
    #[error("{engine}: {message}")]
    Engine {
        engine: &'static str,
        message: String,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl AudioError {
    /// Wrap an engine library's error.
    pub(crate) fn engine(engine: &'static str, error: impl std::fmt::Display) -> Self {
        Self::Engine {
            engine,
            message: error.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(samples: &[f32]) -> Audio {
        Audio {
            samples: samples.to_vec(),
            rate: 16_000,
        }
    }

    #[test]
    fn a_dead_microphone_is_told_from_a_quiet_one() {
        assert!(audio(&[]).is_dead());
        assert!(audio(&[0.0, -0.009, 0.002]).is_dead());
        assert!(!audio(&[0.0, -0.02]).is_dead());
        assert_eq!(audio(&[0.1, -0.4]).peak(), 0.4);
    }
}
