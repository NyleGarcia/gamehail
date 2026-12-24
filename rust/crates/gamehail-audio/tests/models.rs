//! The real engines against what the Python daemon makes of the same input
//! (`tests/data/make_reference.py`). They need the downloaded models, so they are ignored by
//! default:
//!
//! ```text
//! nice -n 19 cargo test --release -p gamehail-audio --test models -- --ignored --nocapture
//! ```

use std::path::{Path, PathBuf};

use gamehail_audio::{
    Audio, Pcm, stt,
    synth::{Kokoro, Piper, Renderer, Synth},
};
use gamehail_control::config::{SttConfig, TtsConfig};
use serde_json::Value;

fn voices_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap();
    Path::new(&home).join(".local/share/gamehail/voices")
}

/// The Star Citizen vocabulary in prompt order, as `gamemodules` builds it.
fn vocabulary() -> Vec<String> {
    let module = include_str!("../../../../src/gamehail/games/star-citizen.toml");
    let module: toml::Table = module.parse().unwrap();
    let game = module.get("game").and_then(toml::Value::as_table);
    let game = game.unwrap_or(&module);
    let mut terms: Vec<String> = Vec::new();
    for key in ["vocabulary", "vocabulary_static", "vocabulary_generated"] {
        for term in game
            .get(key)
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
        {
            let term = term.as_str().unwrap();
            if !terms.iter().any(|known| known == term) {
                terms.push(term.to_owned());
            }
        }
    }
    terms
}

#[test]
fn star_citizen_prompt_starts_with_the_words_that_must_be_heard() {
    let terms = vocabulary();
    assert!(terms.len() > 2000);
    assert!(terms.iter().any(|t| t == "Quantainium"));
    assert!(!terms.iter().any(|t| t == "quantanium"));
    // Python's estimate while no model is loaded.
    let estimate = |text: &str| text.chars().count() / 2 + 1;
    let (kept, used) = stt::fit_vocabulary(&terms, &estimate, stt::PROMPT_TOKEN_BUDGET);
    assert!(used <= stt::PROMPT_TOKEN_BUDGET);
    let prompt = stt::prompt_text(&kept).unwrap();
    assert!(prompt.len() < 2000);
    assert!(prompt.starts_with("Quantainium, "));
    for word in ["Ouratite", "Sadaryx", "Pouchweed"] {
        assert!(prompt.contains(word), "{word} was cut");
    }
}

#[test]
#[ignore = "needs the small.en speech model"]
fn transcripts_match_python() {
    let reference: Value = serde_json::from_str(include_str!("data/transcripts.json")).unwrap();
    let mut stt = stt::open(&SttConfig {
        vocabulary: vocabulary(),
        ..SttConfig::default()
    })
    .unwrap();
    let mut different = Vec::new();
    // "FS-9" against "FS9" is a coin toss for the model: it flips between CTranslate2's
    // AVX2 and AVX-512 code on the same recording.
    let same = |text: &str| text.replace('-', "");
    for (name, expected) in reference["commands"].as_object().unwrap() {
        let path = format!(
            "{}/tests/data/commands/{name}.wav",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut wav = hound::WavReader::open(path).unwrap();
        let samples = wav
            .samples::<i16>()
            .map(|s| f32::from(s.unwrap()) / 32768.0);
        let audio = Audio {
            samples: samples.collect(),
            rate: 16_000,
        };
        let text = stt.transcribe(&audio).unwrap();
        println!("{name}: {text}");
        if same(&text) != same(expected["python"].as_str().unwrap()) {
            different.push(format!("{name}: {text:?}, python {}", expected["python"]));
        }
    }
    assert!(different.is_empty(), "{different:#?}");

    let silence = Audio {
        samples: vec![0.0; 48_000],
        rate: 16_000,
    };
    assert_eq!(stt.transcribe(&silence).unwrap(), "");
}

#[test]
#[ignore = "needs the small.en speech model"]
fn vocabulary_prompt_matches_python() {
    let reference: Value = serde_json::from_str(include_str!("data/transcripts.json")).unwrap();
    let model = stt::model_path(&SttConfig::default()).unwrap();
    let tokenizer = tokenizers::Tokenizer::from_file(model.join("tokenizer.json")).unwrap();
    let count = |text: &str| tokenizer.encode(text, false).unwrap().len();
    let (kept, used) = stt::fit_vocabulary(&vocabulary(), &count, stt::PROMPT_TOKEN_BUDGET);
    println!("{} terms, {used} tokens", kept.len());
    assert_eq!(
        stt::prompt_text(&kept).as_deref(),
        reference["prompt"].as_str()
    );
}

fn level(pcm: &Pcm) -> (f64, f64) {
    let samples = pcm.samples.iter().map(|s| f64::from(*s) / 32768.0);
    let peak = samples.clone().fold(0.0, |m: f64, s| m.max(s.abs()));
    let power = samples.map(|s| s * s).sum::<f64>() / pcm.samples.len() as f64;
    (peak, power.sqrt())
}

#[test]
#[ignore = "needs the Kokoro model"]
fn kokoro_length_and_level_match_python() {
    let reference: Value = serde_json::from_str(include_str!("data/kokoro.json")).unwrap();
    let mut kokoro = Kokoro::new(&voices_dir(), "int8", 4);
    for (voice, sentences) in reference.as_object().unwrap() {
        for (text, python) in sentences.as_object().unwrap() {
            let marker = format!("{voice}.kokoro");
            let pcm = kokoro.synth(text, Path::new(&marker), None).unwrap();
            let (peak, rms) = level(&pcm);
            let want = |key: &str| python[key].as_f64().unwrap();
            let seconds = |samples: f64| samples / 24_000.0;
            let (got_s, want_s) = (seconds(pcm.samples.len() as f64), seconds(want("samples")));
            println!(
                "{voice}: {got_s:.2}s peak {peak:.3} rms {rms:.4} | python {want_s:.2}s peak \
                 {:.3} rms {:.4} | {:.40}",
                want("peak"),
                want("rms"),
                text
            );
            assert!((got_s - want_s).abs() <= 0.05 * want_s, "length");
            assert!((20.0 * (rms / want("rms")).log10()).abs() < 1.0, "level");
        }
    }
}

#[test]
#[ignore = "needs a piper voice"]
fn piper_speaks_when_kokoro_cannot() {
    let dir = tempfile::tempdir().unwrap(); // no Kokoro model here
    let voice = voices_dir().join("en_US-amy-medium.onnx");
    let cfg = TtsConfig {
        fallback_voice: Some(voice.clone()),
        ..TtsConfig::default()
    };
    let text = "Ouratite spawns on the surfaces of Hurston, Arial and Aberdeen.";
    let pcm = Renderer::with_voices_dir(dir.path().into())
        .render(text, Path::new("af_heart.kokoro"), &cfg)
        .unwrap();
    assert_eq!(pcm.rate, 22_050);
    let seconds = pcm.samples.len() as f64 / 22_050.0;
    println!("piper: {seconds:.2}s, peak {:.3}", level(&pcm).0);
    assert!((3.0..7.0).contains(&seconds), "{seconds}");
    assert!(level(&pcm).0 > 0.99, "full scale, like the piper program");

    let slow = Piper::new(None, 4).synth(text, &voice, Some(1.5)).unwrap();
    assert!(slow.samples.len() as f64 > 1.2 * pcm.samples.len() as f64);
}
