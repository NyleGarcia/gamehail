//! Text to PCM (`src/gamehail/kokoro.py`, `tts.Speaker._render` / `_synth`).
//!
//! Two engines behind one trait. [`Renderer`] is what the speaker uses: it picks the engine
//! from the voice path and falls back from Kokoro to piper when Kokoro fails.

use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::Instant,
};

use gamehail_control::{config::TtsConfig, paths};
use ort::{session::Session, value::Tensor};
use unicode_normalization::UnicodeNormalization;

use crate::{
    AudioError, Pcm, lock, onnx,
    voices::{
        KOKORO_SAMPLE_RATE, installed, is_kokoro, kokoro_model_path, kokoro_voices_path,
        piper_sample_rate, sidecar,
    },
};

const KOKORO: &str = "kokoro";
const PIPER: &str = "piper";
const ESPEAK: &str = "espeak-ng";

/// One synthesis engine.
pub trait Synth: Send {
    /// Speak `text` (already respelled and stripped) in `voice`.
    ///
    /// `length_scale` is piper's pace: above 1.0 is slower. Kokoro takes a speed, so its
    /// engine uses `clamp(1.0 / length_scale, 0.5, 2.0)`.
    fn synth(
        &mut self,
        text: &str,
        voice: &Path,
        length_scale: Option<f64>,
    ) -> Result<Pcm, AudioError>;
}

// -- grapheme to phoneme ---------------------------------------------------

/// Grapheme-to-phoneme for both engines: IPA with stress marks and punctuation kept, as
/// `phonemizer.phonemize(text, lang, preserve_punctuation=True, with_stress=True)` returns
/// it. `lang` is an espeak-ng voice name: `en-us` or `en-gb` for Kokoro (voices starting
/// with `b` are British), the sidecar's `espeak.voice` for piper.
///
/// espeak-ng keeps process-global state: implementations serialise calls.
pub trait Phonemizer: Send {
    fn phonemize(&mut self, text: &str, lang: &str) -> Result<String, AudioError>;
}

/// The phonemizer phase 1 ships: espeak-ng, linked statically. See the spec's TTS spike
/// section for what that does to the licence of the binary, and for its data directory,
/// which must be beside the executable or named in `PIPER_ESPEAKNG_DATA_DIRECTORY`.
pub fn open_phonemizer() -> Result<Box<dyn Phonemizer>, AudioError> {
    let mut phonemizer = Espeak;
    phonemizer.phonemize("a", "en-us")?; // finds out now whether the data is there
    Ok(Box::new(phonemizer))
}

struct Espeak;

static ESPEAK_LOCK: Mutex<()> = Mutex::new(());

/// phonemizer's punctuation marks. The inline ones do not end an utterance: the words on
/// both sides are pronounced together.
const MARKS: &str = ";:,.!?¡¿—…";
const INLINE_MARKS: &str = "\"«»“”(){}[]";

#[derive(Debug, PartialEq)]
enum Part {
    Words(String),
    Mark(String),
}

impl Part {
    fn is_inline_mark(&self) -> bool {
        matches!(self, Part::Mark(m) if m.chars().all(|c| c.is_whitespace() || INLINE_MARKS.contains(c)))
    }
}

/// Cut text into words and the punctuation between them, with the spaces around a mark
/// belonging to the mark. A comma or point between two digits is part of the number:
/// "7,029" must reach espeak-ng whole.
fn split_punctuation(text: &str) -> Vec<Part> {
    let chars: Vec<char> = text.chars().collect();
    let is_digit = |at: Option<usize>| {
        at.and_then(|at| chars.get(at))
            .is_some_and(char::is_ascii_digit)
    };
    let is_mark = |at: usize| {
        let c = chars[at];
        let in_number =
            matches!(c, ',' | '.') && is_digit(at.checked_sub(1)) && is_digit(Some(at + 1));
        (MARKS.contains(c) || INLINE_MARKS.contains(c)) && !in_number
    };
    let mut parts = Vec::new();
    let mut words = String::new();
    let mut at = 0;
    while at < chars.len() {
        // A run of marks and spaces with at least one mark in it.
        let end = (at..chars.len())
            .find(|&i| !chars[i].is_whitespace() && !is_mark(i))
            .unwrap_or(chars.len());
        if (at..end).any(is_mark) {
            if !words.is_empty() {
                parts.push(Part::Words(std::mem::take(&mut words)));
            }
            parts.push(Part::Mark(chars[at..end].iter().collect()));
            at = end;
        } else {
            words.push(chars[at]);
            at += 1;
        }
    }
    if !words.is_empty() {
        parts.push(Part::Words(words));
    }
    parts
}

fn espeak(text: &str, voice: &str) -> Result<String, AudioError> {
    let lines = espeak_rs::text_to_phonemes(text, voice, None)
        .map_err(|e| AudioError::engine(ESPEAK, e))?;
    Ok(collapse_spaces(&lines.join(" ")))
}

fn collapse_spaces(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Phonemizer for Espeak {
    fn phonemize(&mut self, text: &str, lang: &str) -> Result<String, AudioError> {
        // espeak-ng has no voice *named* en-gb: British English is `en`. phonemizer
        // resolves that through the voice list.
        let voice = if lang == "en-gb" { "en" } else { lang };
        let text = collapse_spaces(&text.replace('\0', " "));
        let _guard = lock(&ESPEAK_LOCK);

        // espeak-ng drops punctuation, and Kokoro needs it for its pauses, so phonemize the
        // words between the marks and put the marks back.
        let mut parts = split_punctuation(&text);
        let mut spoken: Vec<String> = Vec::with_capacity(parts.len());
        for part in &parts {
            spoken.push(match part {
                Part::Words(words) => espeak(words, voice)?,
                Part::Mark(mark) => mark.clone(),
            });
        }
        // Words separated by quotes or brackets only: phonemized together they come out as
        // they sound in context. Usable if every word can still be told apart.
        let mut at = 0;
        while at < parts.len() {
            let mut end = at + 1;
            while end + 1 < parts.len() && parts[end].is_inline_mark() {
                end += 2;
            }
            if end > at + 1 && matches!(parts[at], Part::Words(_)) {
                let group: Vec<&str> = parts[at..end]
                    .iter()
                    .filter_map(|part| match part {
                        Part::Words(words) => Some(words.as_str()),
                        Part::Mark(_) => None,
                    })
                    .collect();
                let together = espeak(&group.join(" "), voice)?;
                let words: Vec<&str> = together.split(' ').collect();
                let counts: Vec<usize> = (at..end)
                    .step_by(2)
                    .map(|i| spoken[i].split_whitespace().count())
                    .collect();
                if counts.iter().all(|c| *c > 0) && counts.iter().sum::<usize>() == words.len() {
                    let mut from = 0;
                    for (i, count) in (at..end).step_by(2).zip(counts) {
                        spoken[i] = words[from..from + count].join(" ");
                        from += count;
                    }
                }
                at = end;
            } else {
                at += 1;
            }
        }
        parts.clear();
        Ok(spoken.concat().trim().to_owned())
    }
}

// -- Kokoro ----------------------------------------------------------------

/// The model's phoneme alphabet, as shipped with kokoro-onnx.
static KOKORO_VOCABULARY: LazyLock<HashMap<char, i64>> = LazyLock::new(|| {
    let entries: HashMap<char, i64> =
        serde_json::from_str(include_str!("../assets/kokoro_vocab.json")).expect("valid asset");
    entries
});

/// The most phonemes the model takes at once, and the rows of a voice's style table.
const MAX_PHONEMES: usize = 510;
const STYLE_WIDTH: usize = 256;

/// The silence between two batches of a long text, after a sentence and after a clause.
const SENTENCE_PAUSE_S: f64 = 0.25;
const CLAUSE_PAUSE_S: f64 = 0.1;

/// Kokoro v1.0 through ONNX Runtime, on the CPU only: the GPU belongs to the game.
///
/// The session is created on first use and kept. Threads: `intra_op = kokoro_threads`,
/// `inter_op = 1`, and `session.intra_op.allow_spinning = 0`, without which the pool
/// busy-waits between operators and burns the game's cores.
pub struct Kokoro {
    model: PathBuf,
    voices: PathBuf,
    threads: u32,
    loaded: Option<(Session, Box<dyn Phonemizer>)>,
    styles: HashMap<String, Vec<f32>>,
}

impl Kokoro {
    /// `precision` is `int8` or `full`. Nothing is loaded yet.
    pub fn new(voices_dir: &Path, precision: &str, threads: u32) -> Self {
        Self {
            model: kokoro_model_path(voices_dir, precision),
            voices: kokoro_voices_path(voices_dir),
            threads,
            loaded: None,
            styles: HashMap::new(),
        }
    }

    fn load(&self) -> Result<(Session, Box<dyn Phonemizer>), AudioError> {
        for file in [&self.model, &self.voices] {
            if !file.is_file() {
                let message = format!("{} is missing; run `gamehail get-kokoro`", file.display());
                return Err(AudioError::Unavailable(message));
            }
        }
        let started = Instant::now();
        let phonemizer = open_phonemizer()?;
        let session = onnx::from_file(&self.model, self.threads)
            .map_err(|e| AudioError::engine(KOKORO, e))?;
        log::info!(
            "{} loaded on cpu, {} threads, in {:.1}s",
            self.model.display(),
            self.threads,
            started.elapsed().as_secs_f64()
        );
        Ok((session, phonemizer))
    }
}

/// One voice's style table from the `.npz`: 510 rows of 256 floats, row n-1 for n phonemes.
fn load_style(voices: &Path, voice: &str) -> Result<Vec<f32>, AudioError> {
    let failed = |e: &dyn std::fmt::Display| {
        AudioError::engine(KOKORO, format!("voice {voice}: {e} ({})", voices.display()))
    };
    let mut archive = zip::ZipArchive::new(std::fs::File::open(voices)?).map_err(|e| failed(&e))?;
    let mut entry = archive
        .by_name(&format!("{voice}.npy"))
        .map_err(|e| failed(&e))?;
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes)?;
    // .npy version 1: magic (6), version (2), header length (u16), header, then the data.
    let data = bytes
        .strip_prefix(b"\x93NUMPY\x01\x00")
        .and_then(|rest| rest.split_first_chunk::<2>())
        .and_then(|(length, rest)| rest.split_at_checked(u16::from_le_bytes(*length).into()))
        .filter(|(header, _)| String::from_utf8_lossy(header).contains("'<f4'"))
        .map(|(_, data)| data)
        .filter(|data| data.len() == MAX_PHONEMES * STYLE_WIDTH * 4)
        .ok_or_else(|| failed(&"not a 510 x 1 x 256 float table"))?;
    let (floats, _) = data.as_chunks::<4>();
    Ok(floats.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

impl Synth for Kokoro {
    /// `voice` is the `.kokoro` marker; its stem names the style in the voices file.
    /// Output is clipped to -1..1 and scaled by 32767, at 24 kHz.
    fn synth(
        &mut self,
        text: &str,
        voice: &Path,
        length_scale: Option<f64>,
    ) -> Result<Pcm, AudioError> {
        let name = voice.file_stem().unwrap_or_default().to_string_lossy();
        if self.loaded.is_none() {
            self.loaded = Some(self.load()?);
        }
        if !self.styles.contains_key(name.as_ref()) {
            let style = load_style(&self.voices, &name)?;
            self.styles.insert(name.clone().into_owned(), style);
        }
        let (Some((session, phonemizer)), Some(styles)) =
            (&mut self.loaded, self.styles.get(name.as_ref()))
        else {
            unreachable!("both were just loaded");
        };

        let scale = length_scale.filter(|s| *s > 0.0).unwrap_or(1.0);
        let speed = (1.0 / scale).clamp(0.5, 2.0) as f32;
        let lang = if name.starts_with('b') {
            "en-gb"
        } else {
            "en-us"
        };
        let known: String = phonemizer
            .phonemize(text, lang)?
            .chars()
            .filter(|c| KOKORO_VOCABULARY.contains_key(c))
            .collect();
        let batches = split_phonemes(&collapse_spaces(&known), MAX_PHONEMES);

        let mut samples: Vec<f32> = Vec::new();
        for (i, batch) in batches.iter().enumerate() {
            let audio =
                infer(session, styles, batch, speed).map_err(|e| AudioError::engine(KOKORO, e))?;
            samples.extend_from_slice(trim_silence(&audio));
            if i + 1 < batches.len() {
                let pause = pause_after(batch) * f64::from(KOKORO_SAMPLE_RATE);
                samples.resize(samples.len() + pause as usize, 0.0);
            }
        }
        Ok(Pcm {
            samples: samples.into_iter().map(to_i16).collect(),
            rate: KOKORO_SAMPLE_RATE,
        })
    }
}

fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0) as i16
}

/// Run the model on one batch of phonemes.
fn infer(
    session: &mut Session,
    styles: &[f32],
    phonemes: &str,
    speed: f32,
) -> ort::Result<Vec<f32>> {
    let mut tokens = vec![0i64];
    tokens.extend(phonemes.chars().filter_map(|c| KOKORO_VOCABULARY.get(&c)));
    let row = (tokens.len() - 1).clamp(1, MAX_PHONEMES) - 1;
    tokens.push(0);
    let style = styles[row * STYLE_WIDTH..(row + 1) * STYLE_WIDTH].to_vec();
    let inputs = ort::inputs![
        "tokens" => Tensor::from_array(([1usize, tokens.len()], tokens))?,
        "style" => Tensor::from_array(([1usize, STYLE_WIDTH], style))?,
        "speed" => Tensor::from_array(([1usize], vec![speed]))?,
    ];
    let options = onnx::run_options()?;
    let outputs = session.run_with_options(inputs, &options)?;
    let (_, audio) = outputs["audio"].try_extract_tensor::<f32>()?;
    Ok(audio.to_vec())
}

/// Cut the silence the model leaves at both ends: everything before the first and after the
/// last frame within 60 dB of the loudest one (librosa's `trim` with its defaults).
fn trim_silence(audio: &[f32]) -> &[f32] {
    const FRAME: usize = 2048;
    const HOP: usize = 512;
    /// 60 dB below, as a power ratio; and librosa's floor for a frame's power.
    const RATIO: f64 = 1e-6;
    const FLOOR: f64 = 1e-10;

    let mut energy = Vec::with_capacity(audio.len() + 1);
    let mut sum = 0.0f64;
    energy.push(sum);
    for sample in audio {
        sum += f64::from(*sample) * f64::from(*sample);
        energy.push(sum);
    }
    let power: Vec<f64> = (0..=audio.len() / HOP)
        .map(|frame| {
            let centre = frame * HOP;
            let from = centre.saturating_sub(FRAME / 2);
            let to = (centre + FRAME / 2).min(audio.len());
            ((energy[to] - energy[from]) / FRAME as f64).max(FLOOR)
        })
        .collect();
    let threshold = power.iter().copied().fold(0.0, f64::max) * RATIO;
    let first = power.iter().position(|p| *p > threshold).unwrap_or(0);
    let last = power.iter().rposition(|p| *p > threshold).unwrap_or(0);
    let end = ((last + 1) * HOP).min(audio.len());
    &audio[(first * HOP).min(end)..end]
}

const SENTENCE_MARKS: &str = ".!?…";
const CLAUSE_MARKS: &str = ",;:";

/// Seconds of silence owed after a batch, from the punctuation it ends with.
fn pause_after(phonemes: &str) -> f64 {
    match phonemes.chars().next_back() {
        Some(mark) if SENTENCE_MARKS.contains(mark) => SENTENCE_PAUSE_S,
        Some(mark) if CLAUSE_MARKS.contains(mark) => CLAUSE_PAUSE_S,
        _ => 0.0,
    }
}

/// Split phonemes into evenly filled batches of at most `max`, cut at the least disruptive
/// place: sentence, clause, word, and only as a last resort inside a word
/// (`kokoro_onnx/chunker.py`). Even, because a short leftover batch is spoken at a
/// different pace and loudness than its neighbours.
fn split_phonemes(phonemes: &str, max: usize) -> Vec<String> {
    let mut pieces = Vec::new();
    collect_pieces(phonemes.trim(), max, 0, &mut pieces);
    let lengths: Vec<usize> = pieces.iter().map(|p| p.chars().count()).collect();
    let Some(&longest) = lengths.iter().max() else {
        return Vec::new();
    };
    // The smallest limit that needs no more batches than the largest one.
    let fewest = pack(&lengths, max).len();
    let limit = (longest..max)
        .find(|limit| pack(&lengths, *limit).len() <= fewest)
        .unwrap_or(max);
    pack(&lengths, limit)
        .into_iter()
        .map(|range| pieces[range].join(" "))
        .collect()
}

/// Cut `text` at boundaries of rising disruptiveness until every piece fits.
fn collect_pieces(text: &str, max: usize, level: usize, out: &mut Vec<String>) {
    if text.is_empty() {
        return;
    }
    if text.chars().count() <= max {
        out.push(text.to_owned());
        return;
    }
    for (level, marks) in [Some(SENTENCE_MARKS), Some(CLAUSE_MARKS), None]
        .into_iter()
        .enumerate()
        .skip(level)
    {
        let mut parts: Vec<String> = Vec::new();
        let mut open = false;
        // Phonemes have single spaces between words.
        for word in text.split(' ') {
            match parts.last_mut() {
                Some(part) if open => {
                    part.push(' ');
                    part.push_str(word);
                }
                _ => parts.push(word.to_owned()),
            }
            open = marks.is_some_and(|marks| !word.ends_with(|c| marks.contains(c)));
        }
        if parts.len() > 1 {
            for part in parts {
                collect_pieces(&part, max, level + 1, out);
            }
            return;
        }
    }
    let chars: Vec<char> = text.chars().collect();
    out.extend(
        chars
            .chunks(max)
            .map(|chunk| chunk.iter().collect::<String>()),
    );
}

/// Group consecutive pieces into batches within `limit`, counting the spaces that join them.
fn pack(lengths: &[usize], limit: usize) -> Vec<std::ops::Range<usize>> {
    let mut batches = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (i, &length) in lengths.iter().enumerate() {
        let joined = if i == start {
            length
        } else {
            size + 1 + length
        };
        if joined > limit && i > start {
            batches.push(start..i);
            (start, size) = (i, length);
        } else {
            size = joined;
        }
    }
    if !lengths.is_empty() {
        batches.push(start..lengths.len());
    }
    batches
}

// -- piper -----------------------------------------------------------------

/// How many piper voices stay loaded: one per channel in the usual two-channel setup.
const PIPER_VOICES_KEPT: usize = 2;

/// Piper voices (`.onnx` + `.onnx.json`), run in this process and kept loaded. Python starts
/// the `piper` program for every sentence.
pub struct Piper {
    speaker: Option<u32>,
    threads: u32,
    phonemizer: Option<Box<dyn Phonemizer>>,
    /// Most recently used last.
    loaded: Vec<PiperVoice>,
}

struct PiperVoice {
    path: PathBuf,
    session: Session,
    rate: u32,
    espeak_voice: String,
    ids: HashMap<char, Vec<i64>>,
    /// noise, length and noise-width scales.
    scales: [f32; 3],
    multi_speaker: bool,
}

impl Piper {
    /// `speaker` is `tts.speaker`, for multi-speaker voices.
    pub fn new(speaker: Option<u32>, threads: u32) -> Self {
        Self {
            speaker,
            threads,
            phonemizer: None,
            loaded: Vec::new(),
        }
    }
}

impl PiperVoice {
    fn load(path: &Path, threads: u32) -> Result<Self, AudioError> {
        let description = sidecar(path);
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&description)?)
            .map_err(|e| AudioError::engine(PIPER, format!("{}: {e}", description.display())))?;
        let ids = json["phoneme_id_map"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(phoneme, ids)| {
                let mut chars = phoneme.chars();
                let only = chars.next().filter(|_| chars.next().is_none())?;
                let ids = ids.as_array()?.iter().filter_map(|id| id.as_i64());
                Some((only, ids.collect()))
            })
            .collect::<HashMap<char, Vec<i64>>>();
        if !['^', '_', '$'].iter().all(|mark| ids.contains_key(mark)) {
            let message = format!("{}: no phoneme ids", description.display());
            return Err(AudioError::engine(PIPER, message));
        }
        let scale =
            |name: &str, default: f64| json["inference"][name].as_f64().unwrap_or(default) as f32;
        Ok(Self {
            path: path.to_owned(),
            session: onnx::from_file(path, threads).map_err(|e| AudioError::engine(PIPER, e))?,
            rate: piper_sample_rate(path),
            espeak_voice: json["espeak"]["voice"]
                .as_str()
                .unwrap_or("en-us")
                .to_owned(),
            ids,
            scales: [
                scale("noise_scale", 0.667),
                scale("length_scale", 1.0),
                scale("noise_w", 0.8),
            ],
            multi_speaker: json["num_speakers"].as_u64().unwrap_or(1) > 1,
        })
    }

    /// Start, then every phoneme followed by padding, then end; unknown ones are skipped.
    fn sequence(&self, phonemes: &str) -> Vec<i64> {
        let pad = &self.ids[&'_'];
        let mut sequence = [self.ids[&'^'].as_slice(), pad].concat();
        for ids in phonemes.chars().filter_map(|c| self.ids.get(&c)) {
            sequence.extend(ids);
            sequence.extend(pad);
        }
        sequence.extend(&self.ids[&'$']);
        sequence
    }

    fn infer(
        &mut self,
        phonemes: &str,
        speaker: u32,
        length_scale: Option<f64>,
    ) -> ort::Result<Vec<f32>> {
        let sequence = self.sequence(phonemes);
        let length = sequence.len();
        let mut scales = self.scales.to_vec();
        if let Some(scale) = length_scale {
            scales[1] = scale as f32;
        }
        let mut inputs = ort::inputs![
            "input" => Tensor::from_array(([1usize, length], sequence))?,
            "input_lengths" => Tensor::from_array(([1usize], vec![length as i64]))?,
            "scales" => Tensor::from_array(([3usize], scales))?,
        ];
        if self.multi_speaker {
            let speaker = Tensor::from_array(([1usize], vec![i64::from(speaker)]))?;
            inputs.push(("sid".into(), speaker.into()));
        }
        let options = onnx::run_options()?;
        let outputs = self.session.run_with_options(inputs, &options)?;
        let (_, audio) = outputs["output"].try_extract_tensor::<f32>()?;
        Ok(audio.to_vec())
    }
}

/// The phonemes as piper's own espeak-ng bridge returns them: no quotes or brackets, a
/// dash read as a clause break, accents as separate characters.
fn piper_phonemes(phonemes: &str) -> String {
    let kept: String = phonemes
        .replace(" —", ";")
        .replace('—', ";")
        .chars()
        .filter(|c| !INLINE_MARKS.contains(*c) && *c != '…')
        .collect();
    kept.nfd().collect()
}

impl Synth for Piper {
    /// Output is at the voice's own rate ([`piper_sample_rate`](crate::voices::piper_sample_rate)).
    fn synth(
        &mut self,
        text: &str,
        voice: &Path,
        length_scale: Option<f64>,
    ) -> Result<Pcm, AudioError> {
        let phonemizer = match &mut self.phonemizer {
            Some(phonemizer) => phonemizer,
            empty => empty.insert(open_phonemizer()?),
        };
        // The voice about to speak goes to the end; the oldest one makes room.
        let mut loaded = match self.loaded.iter().position(|v| v.path == voice) {
            Some(at) => self.loaded.remove(at),
            None => PiperVoice::load(voice, self.threads)?,
        };
        let phonemes = phonemizer.phonemize(text, &loaded.espeak_voice);
        let audio = phonemes.and_then(|phonemes| {
            let phonemes = piper_phonemes(&phonemes);
            if phonemes.is_empty() {
                return Ok(Vec::new());
            }
            loaded
                .infer(&phonemes, self.speaker.unwrap_or(0), length_scale)
                .map_err(|e| AudioError::engine(PIPER, e))
        });
        let rate = loaded.rate;
        self.loaded.push(loaded);
        if self.loaded.len() > PIPER_VOICES_KEPT {
            self.loaded.remove(0);
        }

        // piper renders every sentence at full scale; the limiter brings it down.
        let audio = audio?;
        let peak = audio.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let gain = if peak < 1e-8 { 0.0 } else { 1.0 / peak };
        Ok(Pcm {
            samples: audio.into_iter().map(|s| to_i16(s * gain)).collect(),
            rate,
        })
    }
}

// -- choosing an engine ----------------------------------------------------

/// Builds an engine for the current settings.
pub type MakeEngine = Box<dyn Fn(&TtsConfig) -> Box<dyn Synth> + Send>;

/// An engine and the settings it was built with; rebuilt when they change.
struct Slot<K> {
    make: MakeEngine,
    built: Option<(K, Box<dyn Synth>)>,
}

impl<K: PartialEq> Slot<K> {
    fn new(make: MakeEngine) -> Self {
        Self { make, built: None }
    }

    fn get(&mut self, key: K, cfg: &TtsConfig) -> &mut dyn Synth {
        if self.built.as_ref().is_some_and(|(built, _)| *built != key) {
            self.built = None; // free the old model before loading the new one
        }
        let (_, engine) = self.built.get_or_insert_with(|| (key, (self.make)(cfg)));
        engine.as_mut()
    }
}

/// Picks the engine for a voice and never goes silent mid-flight.
pub struct Renderer {
    voices_dir: PathBuf,
    kokoro: Slot<(String, u32)>,
    piper: Slot<(Option<u32>, u32)>,
}

impl Renderer {
    /// The real engines, with the voices in the user's voices directory. Loads nothing.
    pub fn new(_cfg: &TtsConfig) -> Self {
        Self::with_voices_dir(paths::voices_dir())
    }

    /// The real engines, with the voices in `dir`.
    pub fn with_voices_dir(dir: PathBuf) -> Self {
        let voices_dir = dir.clone();
        Self::with_engines(
            dir,
            Box::new(move |cfg| {
                let engine = Kokoro::new(&voices_dir, &cfg.kokoro_model, cfg.kokoro_threads);
                Box::new(engine)
            }),
            Box::new(|cfg| Box::new(Piper::new(cfg.speaker, cfg.kokoro_threads))),
        )
    }

    /// Other engines behind the same rules, for tests.
    pub fn with_engines(voices_dir: PathBuf, kokoro: MakeEngine, piper: MakeEngine) -> Self {
        Self {
            voices_dir,
            kokoro: Slot::new(kokoro),
            piper: Slot::new(piper),
        }
    }

    fn fallback_voice(&self, cfg: &TtsConfig) -> Option<PathBuf> {
        cfg.fallback_voice
            .clone()
            .filter(|voice| voice.exists() && !is_kokoro(voice))
            .or_else(|| {
                installed(&self.voices_dir)
                    .into_iter()
                    .find(|voice| !is_kokoro(voice))
            })
    }

    /// PCM for one sentence in `voice`.
    ///
    /// A Kokoro voice that fails is spoken by piper instead, at piper's sample rate: with
    /// `cfg.fallback_voice` if it exists and is not itself a Kokoro voice, else the first
    /// installed piper voice. With no piper voice at all the result is empty PCM and a
    /// warning, not an error. (`Speaker._render`, `_fallback_voice`.)
    pub fn render(&mut self, text: &str, voice: &Path, cfg: &TtsConfig) -> Result<Pcm, AudioError> {
        let error = match self.render_exactly(text, voice, cfg) {
            Err(error) if is_kokoro(voice) => error,
            rendered => return rendered,
        };
        let Some(fallback) = self.fallback_voice(cfg) else {
            log::warn!("kokoro failed ({error}); not speaking: no piper voice");
            return Ok(Pcm {
                samples: Vec::new(),
                rate: KOKORO_SAMPLE_RATE,
            });
        };
        log::warn!(
            "kokoro failed ({error}); speaking with {}",
            fallback.display()
        );
        self.render_exactly(text, &fallback, cfg)
    }

    /// [`render`](Self::render) in this voice or not at all.
    pub fn render_exactly(
        &mut self,
        text: &str,
        voice: &Path,
        cfg: &TtsConfig,
    ) -> Result<Pcm, AudioError> {
        let engine = if is_kokoro(voice) {
            let key = (cfg.kokoro_model.clone(), cfg.kokoro_threads);
            self.kokoro.get(key, cfg)
        } else {
            self.piper.get((cfg.speaker, cfg.kokoro_threads), cfg)
        };
        engine.synth(text, voice, cfg.length_scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_stay_whole_and_marks_keep_their_spaces() {
        let words = |s: &str| Part::Words(s.into());
        let mark = |s: &str| Part::Mark(s.into());
        assert_eq!(
            split_punctuation("FS-9 is 7,029.5, ok (new)."),
            [
                words("FS-9 is 7,029.5"),
                mark(", "),
                words("ok"),
                mark(" ("),
                words("new"),
                mark(")."),
            ]
        );
        assert_eq!(split_punctuation("..."), [mark("...")]);
        assert_eq!(split_punctuation("a  b"), [words("a  b")]);
    }

    #[test]
    fn phonemes_match_python() {
        let reference: serde_json::Value =
            serde_json::from_str(include_str!("../tests/data/phonemes.json")).unwrap();
        let mut phonemizer = open_phonemizer().unwrap();
        let mut compared = 0;
        for (lang, sentences) in reference["kokoro"].as_object().unwrap() {
            for (text, want) in sentences.as_object().unwrap() {
                let got: String = phonemizer
                    .phonemize(text, lang)
                    .unwrap()
                    .chars()
                    .filter(|c| KOKORO_VOCABULARY.contains_key(c))
                    .collect();
                assert_eq!(
                    collapse_spaces(&got),
                    want.as_str().unwrap(),
                    "{lang}: {text}"
                );
                compared += 1;
            }
        }
        for (voice, sentences) in reference["piper"].as_object().unwrap() {
            for (text, want) in sentences.as_object().unwrap() {
                let got = piper_phonemes(&phonemizer.phonemize(text, voice).unwrap());
                let want = want.as_str().unwrap();
                // The piper wheel bundles a newer espeak-ng: it writes a glide between two
                // vowels and spaces some words differently.
                let same = |s: &str| s.replace(['ʲ', ' '], "");
                assert_eq!(same(&got), same(want), "piper {voice}: {text}");
                compared += 1;
            }
        }
        assert_eq!(compared, 24);
    }

    #[test]
    fn long_phonemes_are_split_evenly_at_sentences() {
        assert!(split_phonemes("  ", 10).is_empty());
        assert_eq!(split_phonemes("a b.", 10), ["a b."]);
        // The outputs of kokoro_onnx.chunker.split_phonemes for the same input.
        assert_eq!(
            split_phonemes("aaa bbb. ccc, ddd eee. fff ggg hhh iii", 16),
            ["aaa bbb.", "ccc, ddd eee.", "fff ggg hhh iii"]
        );
        assert_eq!(split_phonemes("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(
            split_phonemes("one two three four five six", 14),
            ["one two three", "four five six"]
        );
    }

    #[test]
    fn silence_is_trimmed_at_both_ends_only() {
        let mut audio = vec![0.0f32; 20_000];
        for (i, sample) in audio.iter_mut().enumerate().take(12_000).skip(8_000) {
            *sample = if i % 2 == 0 { 0.5 } else { -0.5 };
        }
        let trimmed = trim_silence(&audio);
        // The first frame that reaches into the sound is centred at 14 * 512, the last at
        // 25 * 512.
        assert_eq!(trimmed.len(), (26 - 14) * 512);
        assert!(trim_silence(&[]).is_empty());
    }

    #[test]
    fn missing_models_are_explained() {
        let dir = tempfile::tempdir().unwrap();
        let error = Kokoro::new(dir.path(), "int8", 1)
            .synth("Hi.", Path::new("af_heart.kokoro"), None)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("kokoro-v1.0.int8.onnx is missing"),
            "{error}"
        );
    }
}
