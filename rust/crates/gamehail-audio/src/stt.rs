//! Speech-to-text (`src/gamehail/stt.py`).
//!
//! The engine is behind [`Transcriber`] so the pipeline, and its tests, never see it.
//!
//! Phase 1 engine (spike table in `docs/plans/specs/rust-port.md`): CTranslate2 on the CPU,
//! int8, through `ct2rs-sys`, reading the faster-whisper model directory the Python daemon
//! already downloaded. The binding only runs the network; the features ([`crate::mel`]),
//! the silence filter ([`crate::vad`]) and the decoding loop here do what faster-whisper
//! does around it, with the options `stt.Transcriber._run` passes.

use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Instant,
};

use ct2rs_sys::{ComputeType, Config, Device, StorageView, Whisper, WhisperOptions};
use gamehail_control::config::SttConfig;
use tokenizers::Tokenizer;

use crate::{Audio, AudioError, mel::Extractor, vad::Vad};

/// Whisper's decoder context is 448 tokens and the prompt gets half of it; faster-whisper
/// keeps only the last 223 tokens of whatever it is handed, whisper.cpp the last 224. A
/// 2,700-term vocabulary joined whole would lose everything but its tail.
pub const PROMPT_TOKEN_BUDGET: usize = 220;

/// Recordings shorter than this are a mis-tap and transcribe to `""` without running the
/// model (`Transcriber.transcribe`: `audio.size < samplerate * 0.25`).
pub const MIN_SECONDS: f64 = 0.25;

const ENGINE: &str = "whisper";

/// What Whisper takes: 16 kHz, in windows of 3000 frames of 10 ms.
const RATE: u32 = 16_000;
const WINDOW_FRAMES: usize = 3000;

/// CPU threads per question, faster-whisper's own default.
const THREADS: usize = 4;

/// Feature frames per timestamp token (20 ms).
const FRAMES_PER_TIMESTAMP: usize = 2;

/// A decode is retried at the next temperature when it repeats itself (zlib ratio above) or
/// is unlikely (mean log probability below).
const TEMPERATURES: [f32; 6] = [0.0, 0.2, 0.4, 0.6, 0.8, 1.0];
const MAX_COMPRESSION_RATIO: f32 = 2.4;
const MIN_LOG_PROBABILITY: f32 = -1.0;
const NO_SPEECH_THRESHOLD: f32 = 0.6;

/// The leading terms that fit the prompt window, and the tokens they use.
///
/// Order is priority. Stops at the first term that does not fit instead of skipping ahead,
/// so what is kept is always a prefix of the list. Each term costs
/// `count_tokens(" {term},")`, and the count starts at 1.
pub fn fit_vocabulary(
    terms: &[String],
    count_tokens: &dyn Fn(&str) -> usize,
    budget: usize,
) -> (Vec<String>, usize) {
    let mut used = 1; // the leading space the prompt starts with
    let kept = terms
        .iter()
        .take_while(|term| {
            let total = used + count_tokens(&format!(" {term},"));
            let fits = total <= budget;
            if fits {
                used = total;
            }
            fits
        })
        .cloned()
        .collect();
    (kept, used)
}

/// The prompt text for the kept terms: `"a, b, c."`, or `None` when nothing was kept.
pub fn prompt_text(kept: &[String]) -> Option<String> {
    (!kept.is_empty()).then(|| format!("{}.", kept.join(", ")))
}

/// Turns a recording into text.
pub trait Transcriber: Send {
    /// Load the model now instead of on the first question. Idempotent.
    fn warmup(&mut self) -> Result<(), AudioError>;

    /// The words spoken, trimmed; `""` for silence or a recording under [`MIN_SECONDS`].
    ///
    /// Must behave as faster-whisper is called today: the configured language, greedy
    /// decoding, no conditioning on previous text, the vocabulary prompt, and leading and
    /// trailing silence not transcribed as words (Python: `vad_filter=True`).
    fn transcribe(&mut self, audio: &Audio) -> Result<String, AudioError>;

    /// Replace the vocabulary (a game module switch). The prompt is rebuilt lazily and
    /// cached until the vocabulary changes again.
    fn set_vocabulary(&mut self, terms: Vec<String>);

    /// Where the model is running, for the log line and the settings window: `cpu`.
    fn device(&self) -> &str;
}

const MODEL_FILES: [&str; 3] = ["model.bin", "tokenizer.json", "config.json"];

fn is_model(dir: &Path) -> bool {
    MODEL_FILES.iter().all(|file| dir.join(file).is_file())
}

/// The CTranslate2 model directory for `cfg.model` (a faster-whisper name such as
/// `small.en`), or why there is none: `model.bin`, `tokenizer.json`, `config.json`.
///
/// Looks where faster-whisper put it, so nothing is downloaded twice:
/// `$HF_HOME/hub/models--Systran--faster-whisper-<model>/snapshots/<rev>/` (default
/// `~/.cache/huggingface`), then `$XDG_DATA_HOME/gamehail/models/<model>/`. A path in
/// `cfg.model` is used as given. Never downloads.
pub fn model_path(cfg: &SttConfig) -> Result<PathBuf, AudioError> {
    let variable = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let home = variable("HOME").unwrap_or_default();
    let hub = variable("HF_HUB_CACHE").unwrap_or_else(|| {
        variable("HF_HOME")
            .unwrap_or_else(|| home.join(".cache/huggingface"))
            .join("hub")
    });
    let data = variable("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
    find_model(&cfg.model, &hub, &data.join("gamehail/models"))
}

fn find_model(name: &str, hub: &Path, models: &Path) -> Result<PathBuf, AudioError> {
    let given = Path::new(name);
    if is_model(given) {
        return Ok(given.to_owned());
    }
    // An `organisation/repository` id is accepted like a bare name, as in faster-whisper.
    let repository = if name.contains('/') {
        name.to_owned()
    } else {
        format!("Systran/faster-whisper-{name}")
    };
    let cached = hub.join(format!("models--{}", repository.replace('/', "--")));
    let snapshots = cached.join("snapshots");
    let current = std::fs::read_to_string(cached.join("refs/main"))
        .map(|revision| snapshots.join(revision.trim()))
        .ok();
    let others = std::fs::read_dir(&snapshots)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path());
    current
        .into_iter()
        .chain(others)
        .chain([models.join(name)])
        .find(|dir| is_model(dir))
        .ok_or_else(|| {
            AudioError::Unavailable(format!(
                "speech model {name:?} is not downloaded (looked in {} and {})",
                cached.display(),
                models.display()
            ))
        })
}

/// The transcriber phase 1 ships, configured from `[stt]`. Nothing is loaded, or even
/// looked for, until [`Transcriber::warmup`] or the first question, so a missing model
/// costs voice questions and not the daemon.
///
/// `device` and `compute_type` are accepted and logged, not obeyed: the Rust engine is
/// CPU int8 whatever they say (`cuda` cannot be built here, see the spec). That also
/// retires Python's "GPU failed on the first transcription, rebuild on CPU and transcribe
/// the same audio again" path: there is no second device to fall back from. If a GPU
/// engine is added later, that rule comes back with it.
pub fn open(cfg: &SttConfig) -> Result<Box<dyn Transcriber>, AudioError> {
    if cfg.samplerate != RATE {
        return Err(AudioError::Unavailable(format!(
            "stt.samplerate is {}; speech recognition needs {RATE}",
            cfg.samplerate
        )));
    }
    if cfg.device != "cpu" || !matches!(cfg.compute_type.as_str(), "auto" | "int8") {
        log::info!(
            "stt.device = {:?}, compute_type = {:?}: this engine always runs on cpu/int8",
            cfg.device,
            cfg.compute_type
        );
    }
    Ok(Box::new(LocalWhisper {
        cfg: cfg.clone(),
        model: None,
        prompt: None,
    }))
}

struct LocalWhisper {
    cfg: SttConfig,
    model: Option<Model>,
    /// The vocabulary prompt as tokens; `None` until it is built for this vocabulary.
    prompt: Option<Vec<String>>,
}

impl Transcriber for LocalWhisper {
    fn warmup(&mut self) -> Result<(), AudioError> {
        if self.model.is_none() {
            let started = Instant::now();
            self.model = Some(Model::load(&model_path(&self.cfg)?, &self.cfg.language)?);
            log::info!(
                "whisper {} loaded on cpu/int8 in {:.1}s",
                self.cfg.model,
                started.elapsed().as_secs_f64()
            );
        }
        Ok(())
    }

    fn transcribe(&mut self, audio: &Audio) -> Result<String, AudioError> {
        if audio.seconds() < MIN_SECONDS {
            return Ok(String::new());
        }
        if audio.rate != RATE {
            return Err(AudioError::engine(
                ENGINE,
                format!("recording is at {} Hz, not {RATE}", audio.rate),
            ));
        }
        self.warmup()?;
        let Some(model) = &mut self.model else {
            return Ok(String::new()); // unreachable: warmup loaded it or failed
        };
        let prompt = match &mut self.prompt {
            Some(prompt) => prompt,
            empty => empty.insert(model.prompt(&self.cfg.vocabulary)?),
        };
        model.transcribe(&audio.samples, prompt)
    }

    fn set_vocabulary(&mut self, terms: Vec<String>) {
        if terms != self.cfg.vocabulary {
            self.cfg.vocabulary = terms;
            self.prompt = None;
        }
    }

    fn device(&self) -> &str {
        "cpu"
    }
}

/// One decode of a window.
struct Decoded {
    tokens: Vec<u32>,
    log_probability: f32,
    compression_ratio: f32,
    no_speech: f32,
}

struct Model {
    whisper: Whisper,
    tokenizer: Tokenizer,
    extractor: Extractor,
    vad: Vad,
    /// `<|startoftranscript|>`, and language and task for multilingual models.
    start: Vec<String>,
    end_of_text: u32,
    first_timestamp: u32,
}

impl Model {
    fn load(dir: &Path, language: &str) -> Result<Self, AudioError> {
        let config = Config {
            device: Device::CPU,
            compute_type: ComputeType::INT8,
            num_threads_per_replica: THREADS,
            ..Config::default()
        };
        let whisper = Whisper::new(dir, config).map_err(|e| AudioError::engine(ENGINE, e))?;
        let tokenizer = Tokenizer::from_file(dir.join("tokenizer.json"))
            .map_err(|e| AudioError::engine(ENGINE, e))?;
        let id = |token: &str| {
            tokenizer
                .token_to_id(token)
                .ok_or_else(|| AudioError::engine(ENGINE, format!("the model has no {token}")))
        };

        let mut start = vec!["<|startoftranscript|>".to_owned()];
        if whisper.is_multilingual() {
            start.push(format!("<|{language}|>"));
            start.push("<|transcribe|>".to_owned());
        } else if language != "en" {
            log::warn!("the speech model is English-only; ignoring language {language:?}");
        }
        for token in &start {
            id(token)?;
        }
        Ok(Self {
            extractor: Extractor::new(whisper.n_mels()),
            vad: Vad::load()?,
            start,
            end_of_text: id("<|endoftext|>")?,
            first_timestamp: id("<|notimestamps|>")? + 1,
            whisper,
            tokenizer,
        })
    }

    /// The prompt tokens for as much of the vocabulary as fits; empty for none.
    fn prompt(&self, vocabulary: &[String]) -> Result<Vec<String>, AudioError> {
        let count = |text: &str| {
            self.tokenizer
                .encode(text, false)
                .map_or(PROMPT_TOKEN_BUDGET, |encoding| encoding.len())
        };
        let (kept, used) = fit_vocabulary(vocabulary, &count, PROMPT_TOKEN_BUDGET);
        let Some(text) = prompt_text(&kept) else {
            return Ok(Vec::new());
        };
        log::info!(
            "whisper prompt: {} of {} vocabulary terms fit ({used}/{PROMPT_TOKEN_BUDGET} tokens)",
            kept.len(),
            vocabulary.len()
        );
        let encoding = self
            .tokenizer
            .encode(format!(" {text}"), false)
            .map_err(|e| AudioError::engine(ENGINE, e))?;
        let mut tokens = vec!["<|startofprev|>".to_owned()];
        tokens.extend_from_slice(encoding.get_tokens());
        Ok(tokens)
    }

    /// `WhisperModel.transcribe` with `vad_filter`, `beam_size=1` and
    /// `condition_on_previous_text=False`.
    fn transcribe(&mut self, samples: &[f32], prompt: &[String]) -> Result<String, AudioError> {
        let speech = self.vad.speech(samples)?;
        if speech.is_empty() {
            return Ok(String::new());
        }
        let features = self.extractor.features(&speech);
        let content = features.frames - 1; // the last frame is padding
        let mut texts: Vec<String> = Vec::new();
        // The vocabulary biases the first window that has speech; later ones start clean.
        let mut prompt = prompt;
        let mut seek = 0;
        while seek < content {
            let size = WINDOW_FRAMES.min(content - seek);
            let decoded = self.decode(features.window(seek, size, WINDOW_FRAMES), prompt)?;
            if decoded.no_speech > NO_SPEECH_THRESHOLD
                && decoded.log_probability <= MIN_LOG_PROBABILITY
            {
                seek += size;
                continue;
            }
            prompt = &[];
            let (segments, advance) = split_segments(&decoded.tokens, self.first_timestamp);
            for segment in segments {
                let text = self.text(segment)?;
                if !text.is_empty() {
                    texts.push(text);
                }
            }
            // A decode that ends on its first timestamp must not be repeated for ever.
            seek += advance.filter(|frames| *frames > 0).unwrap_or(size);
        }
        Ok(texts.join(" "))
    }

    fn text(&self, tokens: &[u32]) -> Result<String, AudioError> {
        let words: Vec<u32> = tokens
            .iter()
            .copied()
            .filter(|token| *token < self.end_of_text)
            .collect();
        let text = self
            .tokenizer
            .decode(&words, true)
            .map_err(|e| AudioError::engine(ENGINE, e))?;
        Ok(text.trim().to_owned())
    }

    /// Decode one window, raising the temperature while the result looks wrong.
    fn decode(&self, mut mel: Vec<f32>, prompt: &[String]) -> Result<Decoded, AudioError> {
        let failed = |e: &dyn std::fmt::Display| AudioError::engine(ENGINE, e);
        let shape = [1, self.whisper.n_mels(), WINDOW_FRAMES];
        let view = StorageView::new(&shape, &mut mel, Device::CPU).map_err(|e| failed(&e))?;
        let encoded = self.whisper.encode(&view, false).map_err(|e| failed(&e))?;
        let prompts = [[prompt, &self.start].concat()];

        let mut attempts: Vec<Decoded> = Vec::new();
        for temperature in TEMPERATURES {
            let mut options = WhisperOptions {
                beam_size: 1,
                return_scores: true,
                return_no_speech_prob: true,
                ..WhisperOptions::default()
            };
            if temperature > 0.0 {
                options.num_hypotheses = 5;
                options.sampling_topk = 0;
                options.sampling_temperature = temperature;
            }
            let mut results = self
                .whisper
                .generate(&encoded, &prompts, &options)
                .map_err(|e| failed(&e))?;
            let result = results.pop().ok_or_else(|| failed(&"no result"))?;
            let tokens: Vec<u32> = result
                .sequences_ids
                .first()
                .map(|ids| {
                    ids.iter()
                        .filter_map(|id| u32::try_from(*id).ok())
                        .collect()
                })
                .unwrap_or_default();
            // The score is a mean over the tokens; count the end token as well.
            let count = tokens.len() as f32;
            let score = result.scores.first().copied().unwrap_or(0.0);
            let decoded = Decoded {
                log_probability: score * count / (count + 1.0),
                compression_ratio: compression_ratio(&self.text(&tokens)?)?,
                no_speech: result.no_speech_prob,
                tokens,
            };
            let unlikely = decoded.log_probability < MIN_LOG_PROBABILITY;
            let silence = unlikely && decoded.no_speech > NO_SPEECH_THRESHOLD;
            let repetitive = decoded.compression_ratio > MAX_COMPRESSION_RATIO;
            if silence || !(unlikely || repetitive) {
                return Ok(decoded);
            }
            log::debug!(
                "decode rejected at temperature {temperature}: log probability {:.2}, \
                 compression ratio {:.2}",
                decoded.log_probability,
                decoded.compression_ratio
            );
            attempts.push(decoded);
        }
        // All rejected: the likeliest one, repetitive ones only if there is nothing else.
        attempts
            .into_iter()
            .max_by(|a, b| {
                let rank = |d: &Decoded| d.compression_ratio <= MAX_COMPRESSION_RATIO;
                rank(a)
                    .cmp(&rank(b))
                    .then(a.log_probability.total_cmp(&b.log_probability))
            })
            .ok_or_else(|| failed(&"no result"))
    }
}

/// How well zlib packs the text: high for "the the the the".
fn compression_ratio(text: &str) -> Result<f32, AudioError> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(text.as_bytes())?;
    Ok(text.len() as f32 / encoder.finish()?.len() as f32)
}

/// Cut a window's tokens where two timestamps meet, and say how many frames were used up:
/// `None` for the whole window. After an unfinished last segment the next window starts at
/// the last timestamp instead. (`_split_segments_by_timestamps`.)
fn split_segments(tokens: &[u32], first_timestamp: u32) -> (Vec<&[u32]>, Option<usize>) {
    let is_time = |i: usize| tokens[i] >= first_timestamp;
    let mut cuts: Vec<usize> = (1..tokens.len())
        .filter(|&i| is_time(i) && is_time(i - 1))
        .collect();
    if cuts.is_empty() {
        return (vec![tokens], None);
    }
    let last = tokens.len() - 1;
    let finished = is_time(last) && !is_time(last - 1);
    if finished {
        cuts.push(tokens.len());
    }
    let mut segments = Vec::new();
    let mut from = 0;
    for cut in cuts {
        segments.push(&tokens[from..cut]);
        from = cut;
    }
    let advance =
        (!finished).then(|| (tokens[from - 1] - first_timestamp) as usize * FRAMES_PER_TIMESTAMP);
    (segments, advance)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    fn words(text: &str) -> usize {
        text.split_whitespace().count()
    }

    #[test]
    fn keeps_a_prefix_that_fits_the_budget() {
        // 1 for the leading space and one token per term.
        let (kept, used) = fit_vocabulary(&terms(&["a", "b", "c", "d"]), &words, 3);
        assert_eq!((kept, used), (terms(&["a", "b"]), 3));
    }

    /// A prefix, never a pick-and-mix: a short term after a long one is not pulled forward,
    /// so what is heard can be read straight off the module file.
    #[test]
    fn stops_at_the_first_term_that_does_not_fit() {
        let vocabulary = terms(&["one", "a very long term indeed", "two"]);
        let (kept, used) = fit_vocabulary(&vocabulary, &words, 3);
        assert_eq!((kept, used), (terms(&["one"]), 2));
    }

    #[test]
    fn prompt_text_is_a_sentence_or_nothing() {
        assert_eq!(prompt_text(&terms(&["a", "b c"])).unwrap(), "a, b c.");
        assert_eq!(prompt_text(&[]), None);
    }

    #[test]
    fn segments_are_cut_between_timestamps() {
        const T: u32 = 100;
        // One finished sentence: the whole window is used up.
        let one = [T, 1, 2, T + 50];
        assert_eq!(split_segments(&one, T), (vec![&one[..]], None));
        // Two finished sentences.
        let two = [T, 1, T + 50, T + 50, 2, T + 90];
        assert_eq!(split_segments(&two, T), (vec![&two[..3], &two[3..]], None));
        // The second is unfinished: go on from the end of the first.
        let cut = [T, 1, T + 50, T + 50, 2, 3];
        assert_eq!(split_segments(&cut, T), (vec![&cut[..3]], Some(100)));
        assert_eq!(split_segments(&[], T), (vec![&[][..]], None));
    }

    #[test]
    fn repetition_compresses_well() {
        assert!(compression_ratio(&"the ".repeat(50)).unwrap() > MAX_COMPRESSION_RATIO);
        assert!(compression_ratio("Where can I mine Quantainium?").unwrap() < 1.0);
        assert!(compression_ratio("").unwrap() < 1.0);
    }

    #[test]
    fn a_mis_tap_never_loads_the_model() {
        let cfg = SttConfig {
            model: "no-such-model".into(),
            ..SttConfig::default()
        };
        let mut stt = open(&cfg).unwrap();
        let mut audio = Audio {
            samples: vec![0.5; 3999],
            rate: RATE,
        };
        assert_eq!(stt.transcribe(&audio).unwrap(), "");
        audio.samples.push(0.5);
        let error = stt.transcribe(&audio).unwrap_err().to_string();
        assert!(error.contains("no-such-model"), "{error}");
    }

    #[test]
    fn finds_models_where_faster_whisper_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, models) = (dir.path().join("hub"), dir.path().join("models"));
        assert!(find_model("small.en", &hub, &models).is_err());

        let install = |target: &Path| {
            std::fs::create_dir_all(target).unwrap();
            for file in MODEL_FILES {
                std::fs::write(target.join(file), "x").unwrap();
            }
        };
        let own = models.join("small.en");
        install(&own);
        assert_eq!(find_model("small.en", &hub, &models).unwrap(), own);

        let cached = hub.join("models--Systran--faster-whisper-small.en");
        for revision in ["aaa", "bbb", "ccc"] {
            install(&cached.join("snapshots").join(revision));
        }
        std::fs::create_dir_all(cached.join("refs")).unwrap();
        std::fs::write(cached.join("refs/main"), "bbb").unwrap();
        let found = find_model("small.en", &hub, &models).unwrap();
        assert_eq!(found, cached.join("snapshots/bbb"));
        let path = own.to_str().unwrap();
        assert_eq!(find_model(path, &hub, &models).unwrap(), own);
    }
}
