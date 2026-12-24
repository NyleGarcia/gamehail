//! Spike: whisper.cpp through whisper-rs, CPU and (with `--features vulkan`) Vulkan.
//!
//! ```text
//! stt-whisper <ggml-model> [--gpu] [--threads N] [--audio-ctx N] [--prompt-file F]
//!             [--vocab-toml F] <wav>...
//! ```
//!
//! Prints load time, per-wav transcribe time (wall and CPU), RSS and VRAM as JSON lines.
//! `--vocab-toml` takes a game module file and builds the initial prompt the way
//! `stt.fit_vocabulary` does: the longest prefix of the vocabulary within 220 tokens,
//! counted with whisper.cpp's own tokenizer.

use std::{env, fs, path::PathBuf};

use spike_common::{read_wav, rss_mib, timed, vram_mib};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

const PROMPT_TOKEN_BUDGET: usize = 220;

/// Terms from `vocabulary`, `vocabulary_static` and `vocabulary_generated`, in that order,
/// duplicates dropped. A line-based read is enough for the spike: one quoted term per item.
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

fn fit(ctx: &WhisperContext, terms: &[String]) -> (String, usize, usize) {
    let mut kept = Vec::new();
    let mut used = 1;
    for term in terms {
        let cost = ctx.tokenize(&format!(" {term},"), 64).map_or(64, |t| t.len());
        if used + cost > PROMPT_TOKEN_BUDGET {
            break;
        }
        kept.push(term.as_str());
        used += cost;
    }
    (format!("{}.", kept.join(", ")), kept.len(), used)
}

fn main() {
    let mut args = env::args().skip(1);
    let model = args.next().expect("model path");
    let (mut gpu, mut threads, mut audio_ctx) = (false, 4, 0);
    let (mut prompt, mut vocab_toml): (Option<String>, Option<String>) = (None, None);
    let mut wavs: Vec<PathBuf> = Vec::new();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--gpu" => gpu = true,
            "--threads" => threads = args.next().expect("n").parse().expect("int"),
            "--audio-ctx" => audio_ctx = args.next().expect("n").parse().expect("int"),
            "--prompt-file" => prompt = Some(fs::read_to_string(args.next().expect("f")).expect("read")),
            "--vocab-toml" => vocab_toml = Some(fs::read_to_string(args.next().expect("f")).expect("read")),
            _ => wavs.push(a.into()),
        }
    }

    let mut cparams = WhisperContextParameters::default();
    cparams.use_gpu(gpu);
    let (ctx, load_s, load_cpu) =
        timed(|| WhisperContext::new_with_params(&model, cparams).expect("load model"));
    let mut state = ctx.create_state().expect("state");

    let mut prompt_tokens = 0;
    if let Some(module) = vocab_toml {
        let terms = vocabulary(&module);
        let (text, kept, used) = fit(&ctx, &terms);
        eprintln!("prompt: {kept} of {} terms, {used} tokens", terms.len());
        prompt_tokens = used;
        prompt = Some(text);
    } else if let Some(p) = &prompt {
        prompt_tokens = ctx.tokenize(p, 1024).map_or(0, |t| t.len());
    }
    let (rss, _) = rss_mib();
    println!(
        "{{\"event\":\"load\",\"gpu\":{gpu},\"threads\":{threads},\"audio_ctx\":{audio_ctx},\"load_s\":{load_s:.3},\"load_cpu_s\":{load_cpu:.2},\"rss_mib\":{rss:.0},\"vram_mib\":{},\"prompt_tokens\":{prompt_tokens}}}",
        vram_mib()
    );

    // Each wav twice: the first pass of the run also pays one-off warm-up (shader
    // compilation on Vulkan, page faults on CPU).
    for pass in 0..2 {
        for wav in &wavs {
            let (audio, rate) = read_wav(wav);
            assert_eq!(rate, 16000, "16 kHz wavs only");
            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            params.set_n_threads(threads);
            params.set_language(Some("en"));
            params.set_no_context(true);
            params.set_no_timestamps(true);
            params.set_single_segment(true);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            params.set_print_timestamps(false);
            params.set_print_special(false);
            params.set_temperature_inc(0.0);
            if audio_ctx > 0 {
                params.set_audio_ctx(audio_ctx);
            }
            if let Some(p) = &prompt {
                params.set_initial_prompt(p);
            }
            let (_, wall, cpu) = timed(|| state.full(params, &audio).expect("transcribe"));
            let text: String = state
                .as_iter()
                .map(|s| s.to_str_lossy().map(|c| c.trim().to_owned()).unwrap_or_default())
                .collect::<Vec<_>>()
                .join(" ");
            let (rss, hwm) = rss_mib();
            println!(
                "{{\"event\":\"transcribe\",\"pass\":{pass},\"wav\":\"{}\",\"audio_s\":{:.2},\"wall_s\":{wall:.3},\"cpu_s\":{cpu:.2},\"rss_mib\":{rss:.0},\"hwm_mib\":{hwm:.0},\"vram_mib\":{},\"text\":{:?}}}",
                wav.file_name().unwrap().to_string_lossy(),
                audio.len() as f64 / 16000.0,
                vram_mib(),
                text
            );
        }
    }
}
