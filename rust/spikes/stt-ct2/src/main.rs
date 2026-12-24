//! Spike: CTranslate2 through ct2rs, CPU int8, with the same model files faster-whisper uses.
//!
//! ```text
//! stt-ct2 <model-dir> [--threads N] [--vocab-toml F] <wav>...
//! ```
//!
//! Uses ct2rs's low-level `sys::Whisper`, not `ct2rs::Whisper`: the high-level wrapper
//! always sends `<|startoftranscript|><|lang|><|transcribe|>` (wrong for `.en` models, which
//! have no language tokens), has no initial prompt, and normalises the mel per frame instead
//! of per clip. So the mel, the prompt and the decoding of ids are ours here, as they would
//! be in gamehail-audio.

use std::{env, fs, path::PathBuf};

use ct2rs_sys as sys;
use ct2rs_sys::{ComputeType, Config, Device};
use mel_spec::{mel::{log_mel_spectrogram, mel}, stft::Spectrogram};
use ndarray::Array3;
use spike_common::{read_wav, rss_mib, timed};
use tokenizers::Tokenizer;

const PROMPT_TOKEN_BUDGET: usize = 220;
const N_FFT: usize = 400;
const HOP: usize = 160;
const N_MELS: usize = 80;
const N_FRAMES: usize = 3000;

fn vocabulary(module: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in ["vocabulary", "vocabulary_static", "vocabulary_generated"] {
        let Some(start) = module.find(&format!("\n{key} = [")) else { continue };
        let body = &module[start..];
        let end = body.find("\n]").unwrap_or(body.len());
        for line in body[..end].lines().skip(2) {
            let line = line.split('#').next().unwrap_or("");
            for term in line.split('"').skip(1).step_by(2) {
                if !out.iter().any(|t| t == term) {
                    out.push(term.to_owned());
                }
            }
        }
    }
    out
}

/// Whisper's log-mel for one 30 s window: frames past the audio are silence, and the clamp
/// is against the clip's maximum, as in OpenAI's reference.
fn log_mel(samples: &[f32], filters: &ndarray::Array2<f64>) -> Array3<f32> {
    let mut out = Array3::<f32>::from_elem((1, N_MELS, N_FRAMES), -10.0);
    let mut stft = Spectrogram::new(N_FFT, HOP);
    let mut padded = samples.to_vec();
    padded.resize(samples.len().next_multiple_of(HOP) + N_FFT, 0.0);
    let mut frame = 0;
    for chunk in padded.chunks(HOP) {
        if let Some(fft) = stft.add(chunk) {
            if frame >= N_FRAMES {
                break;
            }
            let col = log_mel_spectrogram(&fft, filters);
            for m in 0..N_MELS {
                out[[0, m, frame]] = col[[m, 0]] as f32;
            }
            frame += 1;
        }
    }
    let max = out.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    out.mapv_inplace(|v| (v.max(max - 8.0) + 4.0) / 4.0);
    out
}

fn main() {
    let mut args = env::args().skip(1);
    let model: PathBuf = args.next().expect("model dir").into();
    let mut threads = 4;
    let mut vocab_toml: Option<String> = None;
    let mut wavs: Vec<PathBuf> = Vec::new();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--threads" => threads = args.next().expect("n").parse().expect("int"),
            "--vocab-toml" => vocab_toml = Some(fs::read_to_string(args.next().expect("f")).expect("read")),
            _ => wavs.push(a.into()),
        }
    }

    let config = Config {
        device: Device::CPU,
        compute_type: ComputeType::INT8,
        num_threads_per_replica: threads,
        ..Config::default()
    };
    let (whisper, load_s, load_cpu) = timed(|| sys::Whisper::new(&model, config).expect("load"));
    let tokenizer = Tokenizer::from_file(model.join("tokenizer.json")).expect("tokenizer");
    let filters = mel(16000.0, N_FFT, N_MELS, None, None, false, true);

    let mut prompt: Vec<String> = Vec::new();
    if let Some(module) = vocab_toml {
        let terms = vocabulary(&module);
        let count = |t: &str| tokenizer.encode(t, false).map_or(64, |e| e.len());
        let (mut kept, mut used) = (Vec::new(), 1);
        for term in &terms {
            let cost = count(&format!(" {term},"));
            if used + cost > PROMPT_TOKEN_BUDGET {
                break;
            }
            kept.push(term.as_str());
            used += cost;
        }
        eprintln!("prompt: {} of {} terms, {used} tokens", kept.len(), terms.len());
        let text = format!(" {}.", kept.join(", "));
        prompt.push("<|startofprev|>".into());
        prompt.extend(tokenizer.encode(text, false).expect("encode").get_tokens().iter().cloned());
    }
    // English-only models have no language or task tokens.
    prompt.push("<|startoftranscript|>".into());
    prompt.push("<|notimestamps|>".into());

    let (rss, _) = rss_mib();
    println!(
        "{{\"event\":\"load\",\"threads\":{threads},\"load_s\":{load_s:.3},\"load_cpu_s\":{load_cpu:.2},\"rss_mib\":{rss:.0},\"prompt_tokens\":{}}}",
        prompt.len()
    );

    let options = sys::WhisperOptions { beam_size: 1, ..Default::default() };
    for pass in 0..2 {
        for wav in &wavs {
            let (audio, rate) = read_wav(wav);
            assert_eq!(rate, 16000);
            let (text, wall, cpu) = timed(|| {
                let mut features = log_mel(&audio, &filters);
                let shape = features.shape().to_vec();
                let view = sys::StorageView::new(&shape, features.as_slice_mut().unwrap(), Default::default())
                    .expect("storage view");
                let result = whisper.generate(&view, &[prompt.clone()], &options).expect("generate");
                let ids: Vec<u32> = result[0].sequences_ids[0].iter().map(|i| *i as u32).collect();
                tokenizer.decode(&ids, true).expect("decode").trim().to_owned()
            });
            let (rss, hwm) = rss_mib();
            println!(
                "{{\"event\":\"transcribe\",\"pass\":{pass},\"wav\":\"{}\",\"audio_s\":{:.2},\"wall_s\":{wall:.3},\"cpu_s\":{cpu:.2},\"rss_mib\":{rss:.0},\"hwm_mib\":{hwm:.0},\"vram_mib\":0,\"text\":{:?}}}",
                wav.file_name().unwrap().to_string_lossy(),
                audio.len() as f64 / 16000.0,
                text
            );
        }
    }
}
