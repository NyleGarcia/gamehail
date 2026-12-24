//! Wait time, CPU time and memory of the real engines; plays and records nothing.
//!
//! ```text
//! measure stt <module.toml> <16 kHz wav>...
//! measure tts <voice file> <sentence>...
//! ```
//!
//! Two passes, one JSON line per input. The Python numbers beside these come from
//! `rust/spikes/py_reference.py` and `py_tts_reference.py`.

use std::{env, fs, path::Path, time::Instant};

use gamehail_audio::{Audio, stt, synth::Renderer};
use gamehail_control::config::{SttConfig, TtsConfig};

/// A field of /proc/self/status in MiB.
fn memory(field: &str) -> f64 {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find(|line| line.starts_with(field));
    line.and_then(|line| line.split_whitespace().nth(1)?.parse::<f64>().ok())
        .map_or(0.0, |kib| kib / 1024.0)
}

/// CPU seconds used by this process, all threads.
fn cpu() -> f64 {
    let stat = fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let fields = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
    let ticks = fields.split_whitespace().skip(11).take(2);
    ticks.filter_map(|t| t.parse::<f64>().ok()).sum::<f64>() / 100.0
}

fn measure(name: &str, mut run: impl FnMut() -> String) {
    let (started, before) = (Instant::now(), cpu());
    let result = run();
    println!(
        "{name}: wall {:.3}s cpu {:.2}s rss {:.0} MiB peak {:.0} MiB {result}",
        started.elapsed().as_secs_f64(),
        cpu() - before,
        memory("VmRSS:"),
        memory("VmHWM:"),
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let [mode, first, inputs @ ..] = args.as_slice() else {
        eprintln!("usage: measure stt <module.toml> <wav>... | tts <voice> <sentence>...");
        std::process::exit(2);
    };
    if mode == "stt" {
        let module: toml::Table = fs::read_to_string(first).unwrap().parse().unwrap();
        let words = ["vocabulary", "vocabulary_static", "vocabulary_generated"];
        let vocabulary = words
            .iter()
            .filter_map(|key| module["game"].get(*key))
            .filter_map(toml::Value::as_array)
            .flatten()
            .filter_map(|term| term.as_str().map(str::to_owned))
            .collect();
        let cfg = SttConfig {
            vocabulary,
            ..SttConfig::default()
        };
        let mut stt = stt::open(&cfg).unwrap();
        measure("load", || {
            stt.warmup().unwrap();
            String::new()
        });
        for path in inputs.iter().chain(inputs) {
            let mut wav = hound::WavReader::open(path).unwrap();
            let samples = wav
                .samples::<i16>()
                .map(|s| f32::from(s.unwrap()) / 32768.0);
            let audio = Audio {
                samples: samples.collect(),
                rate: wav.spec().sample_rate,
            };
            let name = Path::new(path).file_stem().unwrap().to_string_lossy();
            measure(&name, || stt.transcribe(&audio).unwrap());
        }
    } else {
        let voice = Path::new(first);
        let cfg = TtsConfig::default();
        let mut renderer = Renderer::with_voices_dir(voice.parent().unwrap().to_owned());
        let mut speak = |text: &str| {
            let pcm = renderer.render(text, voice, &cfg).unwrap();
            let seconds = pcm.samples.len() as f64 / f64::from(pcm.rate);
            format!("audio {seconds:.2}s {text:.40}")
        };
        measure("load", || speak("Ready."));
        for text in inputs.iter().chain(inputs) {
            measure("synth", || speak(text));
        }
    }
}
